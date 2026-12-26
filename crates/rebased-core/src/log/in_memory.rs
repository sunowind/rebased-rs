//! In-memory commit editing — port of `features/log/inMemory.ts`
//! (Wave 2, P1-C): "Drop Selected Changes", "Extract Selected Changes to
//! Separate Commit…" and "Add Commits to Remote Branch…" build new commits
//! with `commit-tree` and `merge-tree` (Git 2.38+) without touching the
//! working tree, then move HEAD.
//!
//! The working tree is only updated by the final `move_head` step (a
//! two-way `read-tree -m -u` + `update-ref`, with a stash fallback).

use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_types::Change;

use crate::error::CoreError;
use crate::exec::{split_nul, ExecOptions, GitExecutor};

/// Reflog suffix marking commits written by this editor.
pub const REFLOG_SUFFIX: &str = "by Rebased";

/// Errors of the in-memory editing operations. `Conflict` carries the
/// conflicted paths (the reference's `MergeConflictError`) so the host can
/// route to conflict resolution.
#[derive(Debug)]
pub enum InMemoryError {
    Error(String),
    Conflict(Vec<String>),
}

impl std::fmt::Display for InMemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InMemoryError::Error(msg) => write!(f, "{msg}"),
            InMemoryError::Conflict(files) => {
                write!(f, "Merge conflict in {}", files.join(", "))
            }
        }
    }
}

impl std::error::Error for InMemoryError {}

impl From<CoreError> for InMemoryError {
    fn from(e: CoreError) -> Self {
        InMemoryError::Error(e.to_string())
    }
}

/// One commit's raw description, as `commit-tree` needs it.
#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub hash: String,
    pub tree: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    /// Raw author date (`"<unix> <tz>"`, `--date=raw`).
    pub author_date: String,
    pub message: String,
}

/// Result of a completed edit: HEAD moved from `old_head` to `new_head`,
/// `focus` is the commit to select in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditResult {
    pub old_head: String,
    pub new_head: String,
    /// Commit to select in the log.
    pub focus: String,
    /// Whether the working tree was updated (reset) or only refs moved.
    pub working_tree: bool,
}

fn quiet() -> ExecOptions {
    ExecOptions {
        quiet: true,
        ..Default::default()
    }
}

fn quiet_fail() -> ExecOptions {
    ExecOptions {
        quiet: true,
        allow_failure: true,
        ..Default::default()
    }
}

async fn run_text(exec: &GitExecutor, root: &Path, args: &[&str]) -> Result<String, CoreError> {
    let out = exec.run_with(Some(root), args, quiet()).await?;
    Ok(out.stdout_utf8())
}

/// `git show -s --date=raw --format=%H%x00%T%x00%P%x00%an%x00%ae%x00%ad%x00%B`.
pub async fn commit_info(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
) -> Result<CommitInfo, InMemoryError> {
    let out = run_text(
        exec,
        root,
        &[
            "show",
            "-s",
            "--date=raw",
            "--format=%H%x00%T%x00%P%x00%an%x00%ae%x00%ad%x00%B",
            hash,
            "--",
        ],
    )
    .await?;
    let f: Vec<&str> = out.split('\0').collect();
    if f.len() < 7 {
        return Err(InMemoryError::Error(format!(
            "malformed commit info of {hash}"
        )));
    }
    let message = f[6..].join("\0");
    Ok(CommitInfo {
        hash: f[0].to_string(),
        tree: f[1].to_string(),
        parents: if f[2].is_empty() {
            Vec::new()
        } else {
            f[2].split(' ').map(String::from).collect()
        },
        author_name: f[3].to_string(),
        author_email: f[4].to_string(),
        author_date: f[5].to_string(),
        message: message.strip_suffix('\n').unwrap_or(&message).to_string(),
    })
}

/// Creates a commit object keeping the author of `base`
/// (`GitObjectRepository.commitTreeWithOverrides`).
pub async fn commit_tree(
    exec: &GitExecutor,
    root: &Path,
    tree: &str,
    parents: &[String],
    message: &str,
    author: &CommitInfo,
) -> Result<String, InMemoryError> {
    let mut args: Vec<String> = vec!["commit-tree".into(), tree.into()];
    for p in parents {
        args.push("-p".into());
        args.push(p.clone());
    }
    args.push("-F".into());
    args.push("-".into());
    let input = if message.ends_with('\n') || message.is_empty() {
        message.to_string()
    } else {
        format!("{message}\n")
    };
    let out = exec
        .run_with(
            Some(root),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            ExecOptions {
                input: Some(input.into_bytes()),
                env: HashMap::from([
                    ("GIT_AUTHOR_NAME".to_string(), author.author_name.clone()),
                    ("GIT_AUTHOR_EMAIL".to_string(), author.author_email.clone()),
                    ("GIT_AUTHOR_DATE".to_string(), author.author_date.clone()),
                ]),
                ..quiet()
            },
        )
        .await?;
    Ok(out.stdout_utf8().trim().to_string())
}

pub async fn tree_of(exec: &GitExecutor, root: &Path, rev: &str) -> Result<String, InMemoryError> {
    let spec = format!("{rev}^{{tree}}");
    Ok(run_text(exec, root, &["rev-parse", &spec])
        .await?
        .trim()
        .to_string())
}

/// Applies the changes of `commit` (relative to its first parent) on top of
/// `onto` with `merge-tree --write-tree --merge-base`. Returns the new
/// commit, or `None` when the changes are already present (empty result).
pub async fn cherry_pick_in_memory(
    exec: &GitExecutor,
    root: &Path,
    commit: &CommitInfo,
    onto: &str,
) -> Result<Option<String>, InMemoryError> {
    if commit.parents.len() > 1 {
        return Err(InMemoryError::Error(format!(
            "Commit {} is a merge commit",
            &commit.hash[..8.min(commit.hash.len())]
        )));
    }
    let onto_tree = tree_of(exec, root, onto).await?;
    let tree = if commit.parents.is_empty() {
        commit.tree.clone()
    } else if tree_of(exec, root, &commit.parents[0]).await? == onto_tree {
        // Same base: the result is the commit's own tree.
        commit.tree.clone()
    } else {
        let merge_base = format!("--merge-base={}", commit.parents[0]);
        let out = exec
            .run_with(
                Some(root),
                &[
                    "merge-tree",
                    "--write-tree",
                    "--name-only",
                    "-z",
                    &merge_base,
                    onto,
                    &commit.hash,
                ],
                quiet_fail(),
            )
            .await?;
        if out.exit_code == 1 {
            let stdout = out.stdout_utf8();
            let parts = split_nul(&stdout);
            // Conflicted file names after the tree OID. Git >= 2.39 appends
            // informational messages after an empty separator entry; the
            // reference's filter (non-empty, no newline) stops there too.
            let mut files: Vec<String> = Vec::new();
            for part in parts.iter().skip(1) {
                if part.is_empty() || part.contains('\n') {
                    break;
                }
                files.push(part.to_string());
            }
            return Err(InMemoryError::Conflict(files));
        }
        if out.exit_code != 0 {
            return Err(InMemoryError::Error(if out.stderr.trim().is_empty() {
                "merge-tree failed".to_string()
            } else {
                out.stderr.trim().to_string()
            }));
        }
        split_nul(&out.stdout_utf8())[0].trim().to_string()
    };
    if tree == onto_tree {
        return Ok(None);
    }
    let hash = commit_tree(
        exec,
        root,
        &tree,
        &[onto.to_string()],
        &commit.message,
        commit,
    )
    .await?;
    Ok(Some(hash))
}

async fn head_hash(exec: &GitExecutor, root: &Path) -> Result<String, InMemoryError> {
    let out = exec
        .run_with(Some(root), &["rev-parse", "HEAD"], quiet_fail())
        .await?;
    if out.exit_code != 0 {
        return Err(InMemoryError::Error("The repository has no commits".into()));
    }
    Ok(out.stdout_utf8().trim().to_string())
}

/// Commits from `base` (inclusive) to HEAD, oldest first. Fails when the
/// range is not linear or `base` is not in the current branch.
pub async fn range_to_head(
    exec: &GitExecutor,
    root: &Path,
    base: &str,
) -> Result<Vec<CommitInfo>, InMemoryError> {
    head_hash(exec, root).await?;
    let ancestor = exec
        .run_with(
            Some(root),
            &["merge-base", "--is-ancestor", base, "HEAD"],
            quiet_fail(),
        )
        .await?;
    if ancestor.exit_code != 0 {
        return Err(InMemoryError::Error(format!(
            "Commit {} is not in the current branch",
            &base[..8.min(base.len())]
        )));
    }
    let mut out = vec![commit_info(exec, root, base).await?];
    let rest = run_text(
        exec,
        root,
        &[
            "rev-list",
            "--reverse",
            "--parents",
            &format!("{base}..HEAD"),
        ],
    )
    .await?;
    let mut prev = out[0].hash.clone();
    for line in rest.split('\n').filter(|l| !l.is_empty()) {
        let mut it = line.split(' ');
        let h = it.next().expect("non-empty line");
        let parents: Vec<&str> = it.collect();
        if parents.len() != 1 || parents[0] != prev {
            return Err(InMemoryError::Error(
                "Commits after the selected one contain merges, so they can not be rewritten in memory"
                    .into(),
            ));
        }
        out.push(commit_info(exec, root, h).await?);
        prev = h.to_string();
    }
    Ok(out)
}

/// Tree of `tree` with `paths` reverted to their state in `from` (or removed
/// when `from` lacks them). Uses a temporary index, so the real index is
/// not touched.
pub async fn tree_with_paths_from(
    exec: &GitExecutor,
    root: &Path,
    tree: &str,
    from: Option<&str>,
    paths: &[String],
) -> Result<String, InMemoryError> {
    // Unique temp index dir (std::env::temp_dir + pid + nanos + a
    // process-local sequence); removed again in the teardown below.
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "rebased-core-inmem-index-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).map_err(CoreError::Io)?;
    let index = dir.join("index");
    let env = HashMap::from([(
        "GIT_INDEX_FILE".to_string(),
        index.to_string_lossy().into_owned(),
    )]);
    let with_env = |mut o: ExecOptions| {
        o.env = env.clone();
        o
    };
    let result: Result<String, InMemoryError> = async {
        exec.run_with(Some(root), &["read-tree", tree], with_env(quiet()))
            .await?;
        let mut entries: HashMap<String, String> = HashMap::new();
        if let Some(from) = from {
            let ls = run_text(
                exec,
                root,
                &["ls-tree", "-r", "-z", "--full-tree", from, "--"],
            )
            .await?;
            for e in split_nul(&ls) {
                if let Some(tab) = e.find('\t') {
                    let meta: Vec<&str> = e[..tab].split(' ').collect();
                    if meta.len() >= 3 {
                        entries
                            .insert(e[tab + 1..].to_string(), format!("{} {}", meta[0], meta[2]));
                    }
                }
            }
        }
        let mut input = String::new();
        for p in paths {
            let entry = entries
                .get(p)
                .cloned()
                .unwrap_or_else(|| "0 0000000000000000000000000000000000000000".to_string());
            input.push_str(&entry);
            input.push('\t');
            input.push_str(p);
            input.push('\0');
        }
        exec.run_with(
            Some(root),
            &["update-index", "-z", "--index-info"],
            ExecOptions {
                input: Some(input.into_bytes()),
                ..with_env(quiet())
            },
        )
        .await?;
        let out = exec
            .run_with(Some(root), &["write-tree"], with_env(quiet()))
            .await?
            .stdout_utf8();
        Ok::<String, InMemoryError>(out.trim().to_string())
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Re-creates `commits` on top of `base`, oldest first. Returns the new head
/// and old -> new pairs. A commit that becomes empty is kept (the user did
/// not ask to drop it), like the reference.
pub async fn chain_commits(
    exec: &GitExecutor,
    root: &Path,
    base: &str,
    commits: &[CommitInfo],
) -> Result<(String, Vec<(String, String)>), InMemoryError> {
    let mut head = base.to_string();
    let mut rewritten = Vec::new();
    for c in commits {
        let n = cherry_pick_in_memory(exec, root, c, &head).await?;
        head = match n {
            Some(h) => h,
            None => {
                let tree = tree_of(exec, root, &head).await?;
                commit_tree(exec, root, &tree, &[head.clone()], &c.message, c).await?
            }
        };
        rewritten.push((c.hash.clone(), head.clone()));
    }
    Ok((head, rewritten))
}

async fn rev_parse_optional(
    exec: &GitExecutor,
    root: &Path,
    rev: &str,
) -> Result<Option<String>, InMemoryError> {
    let r = exec
        .run_with(
            Some(root),
            &["rev-parse", "--verify", "-q", rev],
            quiet_fail(),
        )
        .await?;
    if r.exit_code == 0 {
        let oid = String::from_utf8_lossy(&r.stdout).trim().to_string();
        if !oid.is_empty() {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

async fn has_unmerged_entries(exec: &GitExecutor, root: &Path) -> Result<bool, InMemoryError> {
    let r = exec
        .run_with(Some(root), &["ls-files", "--unmerged", "-z"], quiet())
        .await?;
    Ok(!r.stdout.is_empty())
}

/// Moves the current branch from `old_head` to `new_head`. With
/// `working_tree`, `read-tree -m -u` + `update-ref` updates only the paths
/// that changed between `old_head` and `new_head`, preserving unrelated
/// staged, unstaged, and untracked changes; overlapping local changes fall
/// back to an identified temporary stash.
pub async fn move_head(
    exec: &GitExecutor,
    root: &Path,
    old_head: &str,
    new_head: &str,
    operation: &str,
    working_tree: bool,
) -> Result<(), InMemoryError> {
    move_head_inner(
        exec,
        root,
        old_head,
        new_head,
        operation,
        working_tree,
        true,
    )
    .await
}

/// Publish a reviewed path-limited edit without ever stashing/resetting unrelated files.
pub async fn publish_selected_edit(
    exec: &GitExecutor,
    root: &Path,
    edit: &EditResult,
) -> Result<(), InMemoryError> {
    let operation = if edit.working_tree {
        "drop selected changes"
    } else {
        "extract selected changes"
    };
    move_head_inner(
        exec,
        root,
        &edit.old_head,
        &edit.new_head,
        operation,
        edit.working_tree,
        false,
    )
    .await
}

async fn move_head_inner(
    exec: &GitExecutor,
    root: &Path,
    old_head: &str,
    new_head: &str,
    operation: &str,
    working_tree: bool,
    allow_stash: bool,
) -> Result<(), InMemoryError> {
    let current = run_text(exec, root, &["rev-parse", "HEAD"])
        .await?
        .trim()
        .to_string();
    if current != old_head {
        return Err(InMemoryError::Error(
            "HEAD moved during the commit editing operation".into(),
        ));
    }
    let reflog = format!("{operation} {REFLOG_SUFFIX}");
    if !working_tree {
        exec.run_with(
            Some(root),
            &["update-ref", "-m", &reflog, "HEAD", new_head, old_head],
            quiet(),
        )
        .await?;
        return Ok(());
    }
    if has_unmerged_entries(exec, root).await? {
        return Err(InMemoryError::Error(
            "Cannot update working tree while the index has unmerged entries; resolve conflicts first"
                .into(),
        ));
    }
    let read_tree = exec
        .run_with(
            Some(root),
            &["read-tree", "-m", "-u", old_head, new_head],
            quiet_fail(),
        )
        .await?;
    if read_tree.exit_code == 0 {
        let update = exec
            .run_with(
                Some(root),
                &["update-ref", "-m", &reflog, "HEAD", new_head, old_head],
                quiet_fail(),
            )
            .await?;
        if update.exit_code == 0 {
            return Ok(());
        }
        let _ = exec
            .run_with(
                Some(root),
                &["read-tree", "-m", "-u", new_head, old_head],
                quiet_fail(),
            )
            .await;
        return Err(InMemoryError::Error(if update.stderr.trim().is_empty() {
            "HEAD moved during the commit editing operation".into()
        } else {
            update.stderr.trim().to_string()
        }));
    }
    if !allow_stash {
        return Err(InMemoryError::Error("Could not update the selected files safely. No automatic stash or reset was attempted.".into()));
    }
    // Local changes touch the rewritten files: stash only if we create a new
    // stash object, so a pre-existing user stash is never popped by mistake.
    let prev_stash = rev_parse_optional(exec, root, "refs/stash").await?;
    let message = format!("Uncommitted changes before {operation}");
    let stash = exec
        .run_with(
            Some(root),
            &["stash", "push", "--include-untracked", "-m", &message],
            quiet_fail(),
        )
        .await?;
    if stash.exit_code != 0 {
        return Err(InMemoryError::Error(
            if read_tree.stderr.trim().is_empty() {
                stash.stderr.trim().to_string()
            } else {
                read_tree.stderr.trim().to_string()
            },
        ));
    }
    let new_stash = rev_parse_optional(exec, root, "refs/stash").await?;
    let Some(stash_oid) = new_stash.filter(|oid| prev_stash.as_ref() != Some(oid)) else {
        return Err(InMemoryError::Error(
            if read_tree.stderr.trim().is_empty() {
                "Could not update working tree without overwriting local changes".into()
            } else {
                read_tree.stderr.trim().to_string()
            },
        ));
    };
    let reset = exec
        .run_with(
            Some(root),
            &["reset", "--hard", new_head],
            ExecOptions {
                allow_failure: true,
                env: HashMap::from([("GIT_REFLOG_ACTION".to_string(), reflog)]),
                ..Default::default()
            },
        )
        .await?;
    if reset.exit_code != 0 {
        let current_head = run_text(exec, root, &["rev-parse", "HEAD"])
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| old_head.to_string());
        return Err(InMemoryError::Error(format!(
            "Failed to move HEAD to {new_head} (HEAD is at {current_head}). Local changes were saved in stash@{{0}} ({stash_oid}): {}",
            reset.stderr.trim()
        )));
    }
    let apply = exec
        .run_with(
            Some(root),
            &["stash", "apply", "--index", &stash_oid],
            ExecOptions {
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if apply.exit_code != 0 {
        return Err(InMemoryError::Error(format!(
            "HEAD moved to {new_head}, but local changes saved in stash@{{0}} ({stash_oid}) could not be restored automatically: {}",
            apply.stderr.trim()
        )));
    }
    if rev_parse_optional(exec, root, "refs/stash")
        .await?
        .as_deref()
        == Some(stash_oid.as_str())
    {
        exec.run_with(Some(root), &["stash", "drop", "-q", "stash@{0}"], quiet())
            .await?;
    }
    Ok(())
}

fn paths_of(changes: &[Change]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for c in changes {
        for p in [c.old_path.as_deref(), Some(c.path.as_str())]
            .into_iter()
            .flatten()
        {
            if !paths.iter().any(|x| x == p) {
                paths.push(p.to_string());
            }
        }
    }
    paths
}

/// "Drop Selected Changes": removes the changes of some files from a commit
/// of the current branch.
pub async fn drop_selected_changes(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    changes: &[Change],
) -> Result<EditResult, InMemoryError> {
    let edit = prepare_drop_selected_changes(exec, root, hash, changes).await?;
    move_head(
        exec,
        root,
        &edit.old_head,
        &edit.new_head,
        "drop selected changes",
        true,
    )
    .await?;
    Ok(edit)
}

/// Build the candidate objects only. The caller must verify the resulting trees before publication.
pub async fn prepare_drop_selected_changes(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    changes: &[Change],
) -> Result<EditResult, InMemoryError> {
    let old_head = head_hash(exec, root).await?;
    let range = range_to_head(exec, root, hash).await?;
    let (target, rest) = split_range(range, "Changes of a merge commit can not be dropped")?;
    let from = target.parents.first().map(String::as_str);
    let tree = tree_with_paths_from(exec, root, &target.tree, from, &paths_of(changes)).await?;
    let rewritten =
        commit_tree(exec, root, &tree, &target.parents, &target.message, &target).await?;
    let (head, _) = chain_commits(exec, root, &rewritten, &rest).await?;
    Ok(EditResult {
        old_head,
        new_head: head,
        focus: rewritten,
        working_tree: true,
    })
}

/// "Extract Selected Changes to Separate Commit…": the commit keeps the
/// other changes and its message; a new commit with `message` and the
/// selected changes follows it. The final tree does not change.
pub async fn extract_selected_changes(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    changes: &[Change],
    message: &str,
) -> Result<EditResult, InMemoryError> {
    let edit = prepare_extract_selected_changes(exec, root, hash, changes, message).await?;
    move_head(
        exec,
        root,
        &edit.old_head,
        &edit.new_head,
        "extract selected changes",
        false,
    )
    .await?;
    Ok(edit)
}

/// Build the candidate objects only. The caller must verify the resulting trees before publication.
pub async fn prepare_extract_selected_changes(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    changes: &[Change],
    message: &str,
) -> Result<EditResult, InMemoryError> {
    let old_head = head_hash(exec, root).await?;
    let range = range_to_head(exec, root, hash).await?;
    let (target, rest) = split_range(range, "Changes of a merge commit can not be extracted")?;
    let from = target.parents.first().map(String::as_str);
    let remaining =
        tree_with_paths_from(exec, root, &target.tree, from, &paths_of(changes)).await?;
    let first = commit_tree(
        exec,
        root,
        &remaining,
        &target.parents,
        &target.message,
        &target,
    )
    .await?;
    let second = commit_tree(
        exec,
        root,
        &target.tree,
        std::slice::from_ref(&first),
        message,
        &target,
    )
    .await?;
    let mut head = second.clone();
    for c in &rest {
        head = commit_tree(exec, root, &c.tree, &[head], &c.message, c).await?;
    }
    Ok(EditResult {
        old_head,
        new_head: head,
        focus: second,
        working_tree: false,
    })
}

/// Splits a `range_to_head` result into the target commit and the rest,
/// rejecting merge targets.
fn split_range(
    range: Vec<CommitInfo>,
    merge_message: &str,
) -> Result<(CommitInfo, Vec<CommitInfo>), InMemoryError> {
    let mut it = range.into_iter();
    let target = it
        .next()
        .ok_or_else(|| InMemoryError::Error("The repository has no commits".into()))?;
    if target.parents.len() > 1 {
        return Err(InMemoryError::Error(merge_message.to_string()));
    }
    Ok((target, it.collect()))
}

/// Undo of an in-memory edit, while HEAD still points at the result.
pub async fn undo_edit(
    exec: &GitExecutor,
    root: &Path,
    r: &EditResult,
    operation: &str,
) -> Result<(), InMemoryError> {
    move_head(
        exec,
        root,
        &r.new_head,
        &r.old_head,
        &format!("undo {operation}"),
        r.working_tree,
    )
    .await
}

/// "Add Commits to Remote Branch…": fetches the branch, cherry-picks the
/// commits (oldest first) onto it in memory and returns the new tip, or
/// `None` when all commits are already present.
pub async fn add_commits_to_remote_branch(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    remote: &str,
    branch: &str,
    mut progress: Option<&mut dyn FnMut(&str)>,
) -> Result<Option<String>, InMemoryError> {
    if let Some(f) = progress.as_mut() {
        f("Fetching remote branch…");
    }
    let refspec = format!("refs/heads/{branch}:refs/remotes/{remote}/{branch}");
    exec.run_with(
        Some(root),
        &["fetch", remote, &refspec],
        ExecOptions::default(),
    )
    .await?;
    let verify = format!("refs/remotes/{remote}/{branch}^{{commit}}");
    let tip = run_text(exec, root, &["rev-parse", "--verify", &verify])
        .await?
        .trim()
        .to_string();
    if let Some(f) = progress.as_mut() {
        f("Cherry-picking commits in memory…");
    }
    let mut base = tip.clone();
    for h in hashes {
        let info = commit_info(exec, root, h).await?;
        if let Some(n) = cherry_pick_in_memory(exec, root, &info, &base).await? {
            base = n;
        }
    }
    Ok(if base == tip { None } else { Some(base) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::testutil::test_executor as test_exec;
    use std::fs;
    use std::path::PathBuf;

    use rebased_types::ChangeStatus;

    /// Unique temp dir (pid + nanos + process-local sequence — no extra
    /// deps; the sequence keeps parallel tests from colliding on the same
    /// nanosecond).
    fn temp_dir(tag: &str) -> PathBuf {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-inmem-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The shell of the reference fixture, as a plain std process.
    fn sh(dir: &Path, cmd: &str) -> String {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .output()
            .expect("spawn sh");
        assert!(
            out.status.success(),
            "sh {cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn make_repo() -> PathBuf {
        let dir = temp_dir("repo");
        sh(
            &dir,
            "git init -q -b main && git config user.name a && git config user.email a@x",
        );
        fs::write(dir.join("a.txt"), "a1\n").unwrap();
        fs::write(dir.join("b.txt"), "b1\n").unwrap();
        sh(&dir, "git add -A && git commit -qm base");
        fs::write(dir.join("a.txt"), "a2\n").unwrap();
        fs::write(dir.join("b.txt"), "b2\n").unwrap();
        fs::write(dir.join("c.txt"), "c2\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'change a b c'");
        fs::write(dir.join("d.txt"), "d3\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'add d'");
        dir
    }

    fn change(path: &str) -> Change {
        Change {
            root: String::new(),
            path: path.to_string(),
            old_path: None,
            status: ChangeStatus::Modified,
            index: None,
            work_tree: None,
            additions: None,
            deletions: None,
            binary: None,
        }
    }

    #[tokio::test]
    async fn drop_selected_changes_rewrites_the_commit_and_updates_the_files() {
        let dir = make_repo();
        fs::write(dir.join("local.txt"), "untracked\n").unwrap();
        let exec = test_exec();
        let before = sh(&dir, "git rev-parse HEAD");
        let refs = sh(&dir, "git show-ref --heads");
        let index = sh(&dir, "git ls-files --stage");
        let base = sh(&dir, "git rev-parse HEAD~2");
        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let result =
            drop_selected_changes(&exec, &dir, &target, &[change("b.txt"), change("c.txt")])
                .await
                .unwrap();
        // Independent expectation: the subject line of HEAD~1 loses b/c.
        assert_eq!(
            sh(&dir, "git log --format=%s").trim().replace('\n', "|"),
            "add d|change a b c|base"
        );
        assert_eq!(
            sh(&dir, "git show --name-only --format= HEAD~1").trim(),
            "a.txt"
        );
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "b1\n");
        assert!(!dir.join("c.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.join("local.txt")).unwrap(),
            "untracked\n"
        );
        assert_eq!(
            sh(&dir, "git rev-parse main"),
            sh(&dir, "git rev-parse HEAD")
        );
        assert_eq!(sh(&dir, "git rev-parse HEAD~2"), base);
        assert_eq!(sh(&dir, "git show HEAD~1:a.txt"), "a2\n");
        assert_eq!(sh(&dir, "git show HEAD~1:b.txt"), "b1\n");
        assert_eq!(sh(&dir, "git show HEAD:d.txt"), "d3\n");
        undo_edit(&exec, &dir, &result, "drop selected changes")
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "b2\n");
        assert_eq!(fs::read(dir.join("c.txt")).unwrap(), b"c2\n");
        assert_eq!(sh(&dir, "git rev-parse HEAD"), before);
        assert_eq!(sh(&dir, "git show-ref --heads"), refs);
        assert_eq!(sh(&dir, "git ls-files --stage"), index);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drop_preserves_unrelated_staged_and_worktree_changes() {
        let dir = make_repo();
        let exec = test_exec();
        fs::write(dir.join("staged.txt"), b"staged\n").unwrap();
        sh(&dir, "git add staged.txt");
        fs::write(dir.join("staged.txt"), b"staged plus worktree\n").unwrap();
        fs::write(dir.join("untracked.txt"), b"untracked\n").unwrap();
        let staged_index_before = sh(&dir, "git ls-files --stage -z staged.txt");
        let original_head = sh(&dir, "git rev-parse HEAD");
        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let result =
            drop_selected_changes(&exec, &dir, &target, &[change("b.txt"), change("c.txt")])
                .await
                .unwrap();
        assert_eq!(
            sh(&dir, "git ls-files --stage -z staged.txt"),
            staged_index_before,
            "unrelated staged entry must stay in the index"
        );
        assert_eq!(
            fs::read(dir.join("staged.txt")).unwrap(),
            b"staged plus worktree\n"
        );
        assert_eq!(fs::read(dir.join("untracked.txt")).unwrap(), b"untracked\n");
        undo_edit(&exec, &dir, &result, "drop selected changes")
            .await
            .unwrap();
        assert_eq!(sh(&dir, "git rev-parse HEAD"), original_head);
        assert_eq!(
            sh(&dir, "git ls-files --stage -z staged.txt"),
            staged_index_before,
            "unrelated staged entry must survive undo"
        );
        assert_eq!(
            fs::read(dir.join("staged.txt")).unwrap(),
            b"staged plus worktree\n"
        );
        assert_eq!(fs::read(dir.join("untracked.txt")).unwrap(), b"untracked\n");
        assert_eq!(fs::read(dir.join("c.txt")).unwrap(), b"c2\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn extract_selected_changes_splits_a_commit_without_changing_the_final_tree() {
        let dir = make_repo();
        let exec = test_exec();
        let old_head = sh(&dir, "git rev-parse HEAD");
        let old_index = sh(&dir, "git ls-files --stage");
        let base = sh(&dir, "git rev-parse HEAD~2");
        let tree_before = sh(&dir, "git rev-parse 'HEAD^{tree}'").trim().to_string();
        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let result = extract_selected_changes(&exec, &dir, &target, &[change("c.txt")], "add c")
            .await
            .unwrap();
        assert_eq!(
            sh(&dir, "git rev-parse 'HEAD^{tree}'").trim(),
            tree_before,
            "the final tree must not change"
        );
        assert_eq!(
            sh(&dir, "git log --format=%s").trim().replace('\n', "|"),
            "add d|add c|change a b c|base"
        );
        assert_eq!(
            sh(&dir, "git show --name-only --format= HEAD~1").trim(),
            "c.txt"
        );
        assert_eq!(
            sh(&dir, "git show --name-only --format= HEAD~2")
                .trim()
                .replace('\n', ","),
            "a.txt,b.txt"
        );
        assert_eq!(
            sh(&dir, &format!("git log -1 --format=%s {}", result.focus)).trim(),
            "add c"
        );
        assert_eq!(sh(&dir, "git status --porcelain").trim(), "");
        assert_eq!(
            sh(&dir, "git rev-parse main"),
            sh(&dir, "git rev-parse HEAD")
        );
        assert_eq!(sh(&dir, "git rev-parse HEAD~3"), base);
        assert_eq!(sh(&dir, "git show HEAD~2:a.txt"), "a2\n");
        assert_eq!(sh(&dir, "git show HEAD~1:c.txt"), "c2\n");
        undo_edit(&exec, &dir, &result, "extract selected changes")
            .await
            .unwrap();
        assert_eq!(sh(&dir, "git rev-parse HEAD"), old_head);
        assert_eq!(sh(&dir, "git rev-parse main"), old_head);
        assert_eq!(sh(&dir, "git ls-files --stage"), old_index);
        assert_eq!(fs::read(dir.join("c.txt")).unwrap(), b"c2\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn add_commits_to_a_remote_branch_cherry_picks_in_memory() {
        let dir = make_repo();
        let bare = temp_dir("bare");
        sh(&bare, "git init -q --bare -b main");
        sh(
            &dir,
            &format!(
                "git remote add origin {bare:?} && git push -q origin HEAD~2:refs/heads/release"
            ),
        );
        let exec = test_exec();
        let hash = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let before_refs = sh(&dir, "git show-ref --heads");
        let before_index = sh(&dir, "git ls-files --stage");
        let remote_before = sh(&bare, "git rev-parse refs/heads/release");
        let tip = add_commits_to_remote_branch(
            &exec,
            &dir,
            std::slice::from_ref(&hash),
            "origin",
            "release",
            None,
        )
        .await
        .unwrap()
        .expect("new tip");
        assert_eq!(
            sh(&dir, &format!("git log -1 --format=%s {tip}")).trim(),
            "add d"
        );
        assert_eq!(
            sh(&dir, &format!("git show --name-only --format= {tip}")).trim(),
            "d.txt"
        );
        assert_eq!(sh(&dir, &format!("git rev-parse {tip}^")), remote_before);
        assert_eq!(sh(&dir, &format!("git show {tip}:a.txt")), "a1\n");
        assert_eq!(sh(&dir, &format!("git show {tip}:b.txt")), "b1\n");
        assert_eq!(sh(&dir, &format!("git show {tip}:d.txt")), "d3\n");
        assert_eq!(sh(&dir, "git show-ref --heads"), before_refs);
        assert_eq!(sh(&dir, "git ls-files --stage"), before_index);
        assert_eq!(sh(&dir, "git rev-parse HEAD").trim(), hash);
        assert_eq!(sh(&bare, "git rev-parse refs/heads/release"), remote_before);
        assert_eq!(sh(&dir, "git status --porcelain"), "");
        // Already present: nothing to add.
        sh(
            &dir,
            &format!("git push -q origin {tip}:refs/heads/release"),
        );
        let again = add_commits_to_remote_branch(&exec, &dir, &[hash], "origin", "release", None)
            .await
            .unwrap();
        assert_eq!(again, None);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&bare);
    }

    #[tokio::test]
    async fn cherry_picking_a_merge_commit_is_rejected() {
        let dir = make_repo();
        let exec = test_exec();
        // A real merge commit: side branch with its own commit, merged in.
        sh(&dir, "git checkout -q -b side HEAD~1");
        fs::write(dir.join("side.txt"), "side\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'side work'");
        sh(&dir, "git checkout -q main");
        sh(&dir, "git merge -q --no-ff -m merged side");
        let merge = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let tip = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let err = cherry_pick_in_memory(
            &exec,
            &dir,
            &commit_info(&exec, &dir, &merge).await.unwrap(),
            &tip,
        )
        .await
        .unwrap_err();
        match err {
            InMemoryError::Error(msg) => {
                assert!(msg.contains("merge commit"), "{msg}");
                assert!(msg.contains(&merge[..8]), "{msg}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn conflicting_cherry_pick_reports_the_files() {
        let dir = make_repo();
        let exec = test_exec();
        // Move main ahead with a conflicting edit of a.txt…
        fs::write(dir.join("a.txt"), "conflict\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'conflicting main'");
        let onto = sh(&dir, "git rev-parse HEAD").trim().to_string();
        // …and cherry-pick the old "change a b c" commit (also touches a.txt):
        // with the conflicting commit on top it sits at HEAD~2.
        let hash = sh(&dir, "git rev-parse HEAD~2").trim().to_string();
        fs::write(dir.join("staged.txt"), b"staged\n").unwrap();
        sh(&dir, "git add staged.txt");
        fs::write(dir.join("unstaged.txt"), b"unstaged\n").unwrap();
        let before_head = sh(&dir, "git rev-parse HEAD");
        let before_refs = sh(&dir, "git show-ref --heads");
        let before_index = sh(&dir, "git ls-files --stage");
        let before_status = sh(&dir, "git status --porcelain");
        let err = cherry_pick_in_memory(
            &exec,
            &dir,
            &commit_info(&exec, &dir, &hash).await.unwrap(),
            &onto,
        )
        .await
        .unwrap_err();
        match err {
            InMemoryError::Conflict(files) => assert_eq!(files, vec!["a.txt".to_string()]),
            other => panic!("expected Conflict, got {other:?}"),
        }
        assert_eq!(sh(&dir, "git rev-parse HEAD"), before_head);
        assert_eq!(sh(&dir, "git show-ref --heads"), before_refs);
        assert_eq!(sh(&dir, "git ls-files --stage"), before_index);
        assert_eq!(sh(&dir, "git status --porcelain"), before_status);
        assert_eq!(fs::read(dir.join("staged.txt")).unwrap(), b"staged\n");
        assert_eq!(fs::read(dir.join("unstaged.txt")).unwrap(), b"unstaged\n");
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"conflict\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn range_to_head_rejects_non_linear_history_and_foreign_commits() {
        let dir = make_repo();
        let exec = test_exec();
        // A commit of another branch is not in the current branch.
        sh(&dir, "git checkout -q -b side HEAD~2");
        fs::write(dir.join("side.txt"), "side\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'side work'");
        let side_head = sh(&dir, "git rev-parse HEAD").trim().to_string();
        sh(&dir, "git checkout -q main");
        let err = range_to_head(&exec, &dir, &side_head).await.unwrap_err();
        match err {
            InMemoryError::Error(msg) => {
                assert!(msg.contains("not in the current branch"), "{msg}")
            }
            other => panic!("expected Error, got {other:?}"),
        }
        // A merge after the target makes the range non-rewritable.
        sh(&dir, "git checkout -q main");
        sh(&dir, "git checkout -q -b side2 HEAD~1");
        fs::write(dir.join("side2.txt"), "side2\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'side2 work'");
        sh(&dir, "git checkout -q main");
        sh(&dir, "git merge -q --no-ff -m merged side2");
        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let err = range_to_head(&exec, &dir, &target).await.unwrap_err();
        match err {
            InMemoryError::Error(msg) => {
                assert!(msg.contains("contain merges"), "{msg}")
            }
            other => panic!("expected Error, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drop_of_a_merge_commit_is_rejected() {
        let dir = make_repo();
        let exec = test_exec();
        sh(&dir, "git checkout -q -b side HEAD~1");
        fs::write(dir.join("side.txt"), "side\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'side work'");
        sh(&dir, "git checkout -q main");
        sh(&dir, "git merge -q --no-ff -m merged side");
        let merge = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let err = drop_selected_changes(&exec, &dir, &merge, &[change("a.txt")])
            .await
            .unwrap_err();
        match err {
            InMemoryError::Error(msg) => assert!(msg.contains("merge commit"), "{msg}"),
            other => panic!("expected Error, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn move_head_refuses_when_head_moved() {
        let dir = make_repo();
        let exec = test_exec();
        let old = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let err = move_head(&exec, &dir, &old, &old, "test", false).await;
        assert!(err.is_ok());
        // A bogus old_head does not match HEAD.
        let err = move_head(&exec, &dir, &"0".repeat(40), &old, "test", false)
            .await
            .unwrap_err();
        match err {
            InMemoryError::Error(msg) => assert!(msg.contains("HEAD moved"), "{msg}"),
            other => panic!("expected Error, got {other:?}"),
        }
        // And HEAD did not move in between.
        assert_eq!(sh(&dir, "git rev-parse HEAD").trim(), old);
        let _ = fs::remove_dir_all(&dir);
    }

    fn ls_stage_map(dir: &Path) -> std::collections::BTreeMap<String, String> {
        let raw = sh(dir, "git ls-files --stage -z");
        let mut map = std::collections::BTreeMap::new();
        for entry in raw.split('\0').filter(|s| !s.is_empty()) {
            let (meta, path) = entry.split_once('\t').expect("ls-files --stage -z tab");
            map.insert(path.to_string(), meta.to_string());
        }
        map
    }

    #[tokio::test]
    async fn drop_and_undo_preserve_diverse_unrelated_index_and_worktree_states() {
        let dir = make_repo();
        let exec = test_exec();

        // Tracked files for staged-modify, staged-delete, and unstaged-modify.
        fs::write(dir.join("tracked.txt"), b"t1\n").unwrap();
        fs::write(dir.join("deleted.txt"), b"del1\n").unwrap();
        fs::write(dir.join("unstaged.txt"), b"u1\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'add extra tracked'");

        // 1. Staged new file with spaces + different worktree bytes (partial stage).
        fs::write(dir.join("staged new.txt"), b"staged new v1\n").unwrap();
        sh(&dir, "git add 'staged new.txt'");
        fs::write(dir.join("staged new.txt"), b"worktree new v2\n").unwrap();

        // 2. Staged modified tracked file + different worktree bytes.
        fs::write(dir.join("tracked.txt"), b"t2 staged\n").unwrap();
        sh(&dir, "git add tracked.txt");
        fs::write(dir.join("tracked.txt"), b"t3 worktree\n").unwrap();

        // 3. Staged deleted tracked file.
        sh(&dir, "git rm -q deleted.txt");

        // 4. Non-ASCII staged file.
        fs::write(dir.join("中文 路径.txt"), "非ASCII\n".as_bytes()).unwrap();
        sh(&dir, "git add '中文 路径.txt'");

        // 5. Executable script staged.
        fs::write(dir.join("run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        sh(&dir, "git add run.sh");

        // 6. Binary file staged.
        let bin_bytes: Vec<u8> = vec![0, 1, 2, 255, 254, 10, 0, 42];
        fs::write(dir.join("bin.dat"), &bin_bytes).unwrap();
        sh(&dir, "git add bin.dat");

        // 7. Unstaged modification and untracked file.
        fs::write(dir.join("unstaged.txt"), b"u2 unstaged\n").unwrap();
        fs::write(dir.join("untracked.txt"), b"untracked\n").unwrap();

        let before_head = sh(&dir, "git rev-parse HEAD");
        let before_index = ls_stage_map(&dir);
        assert!(!before_index.contains_key("deleted.txt"));

        // Drop b.txt and c.txt from the "change a b c" commit (now HEAD~2).
        let target = sh(&dir, "git rev-parse HEAD~2").trim().to_string();
        let result =
            drop_selected_changes(&exec, &dir, &target, &[change("b.txt"), change("c.txt")])
                .await
                .unwrap();

        // Target paths updated properly.
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "b1\n");
        assert!(!dir.join("c.txt").exists());

        // Every unrelated index entry (mode, blob OID, stage) is preserved.
        let after_index = ls_stage_map(&dir);
        for path in [
            "staged new.txt",
            "tracked.txt",
            "中文 路径.txt",
            "run.sh",
            "bin.dat",
            "unstaged.txt",
            "a.txt",
        ] {
            assert_eq!(
                after_index.get(path),
                before_index.get(path),
                "index entry changed for {path}"
            );
        }
        assert!(!after_index.contains_key("deleted.txt"));
        assert!(!dir.join("deleted.txt").exists());
        assert_eq!(
            fs::read(dir.join("staged new.txt")).unwrap(),
            b"worktree new v2\n"
        );
        assert_eq!(fs::read(dir.join("tracked.txt")).unwrap(), b"t3 worktree\n");
        assert_eq!(fs::read(dir.join("bin.dat")).unwrap(), bin_bytes);
        assert_eq!(
            fs::read(dir.join("unstaged.txt")).unwrap(),
            b"u2 unstaged\n"
        );
        assert_eq!(fs::read(dir.join("untracked.txt")).unwrap(), b"untracked\n");

        // Undo restores HEAD and target paths while still preserving unrelated states.
        undo_edit(&exec, &dir, &result, "drop selected changes")
            .await
            .unwrap();
        assert_eq!(sh(&dir, "git rev-parse HEAD"), before_head);
        assert_eq!(ls_stage_map(&dir), before_index);
        assert_eq!(fs::read(dir.join("b.txt")).unwrap(), b"b2\n");
        assert_eq!(fs::read(dir.join("c.txt")).unwrap(), b"c2\n");
        assert_eq!(
            fs::read(dir.join("staged new.txt")).unwrap(),
            b"worktree new v2\n"
        );
        assert_eq!(fs::read(dir.join("tracked.txt")).unwrap(), b"t3 worktree\n");
        assert_eq!(fs::read(dir.join("untracked.txt")).unwrap(), b"untracked\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn move_head_rejects_unmerged_index_without_touching_head_or_stash() {
        let dir = make_repo();
        let exec = test_exec();

        // Create a pre-existing user stash.
        fs::write(dir.join("a.txt"), "user stash\n").unwrap();
        sh(&dir, "git stash push -m 'user existing stash'");
        let user_stash = sh(&dir, "git rev-parse refs/stash").trim().to_string();

        // Inject an unmerged stage-1 entry for an unrelated path.
        let blob = sh(&dir, "git rev-parse HEAD:a.txt").trim().to_string();
        sh(
            &dir,
            &format!("printf '100644 {blob} 1\\tconflict.txt\\n' | git update-index --index-info"),
        );

        let before_head = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let err = drop_selected_changes(&exec, &dir, &target, &[change("b.txt")])
            .await
            .unwrap_err();
        match err {
            InMemoryError::Error(msg) => assert!(msg.contains("unmerged"), "{msg}"),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(sh(&dir, "git rev-parse HEAD").trim(), before_head);
        assert_eq!(sh(&dir, "git rev-parse refs/stash").trim(), user_stash);
        assert!(!sh(&dir, "git ls-files --unmerged -z").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drop_overlapping_conflict_preserves_stash_and_reports_recovery_info() {
        let dir = make_repo();
        let exec = test_exec();

        // Pre-existing user stash must remain untouched.
        fs::write(dir.join("a.txt"), "user stash\n").unwrap();
        sh(&dir, "git stash push -m 'user existing stash'");
        let user_stash = sh(&dir, "git rev-parse refs/stash").trim().to_string();

        // Unrelated staged file + overlapping local edit on b.txt (which will conflict
        // when replayed onto the dropped commit where b.txt is b1).
        fs::write(dir.join("staged.txt"), "keep staged\n").unwrap();
        sh(&dir, "git add staged.txt");
        fs::write(dir.join("b.txt"), "local b conflict\n").unwrap();

        let target = sh(&dir, "git rev-parse HEAD~1").trim().to_string();
        let err = drop_selected_changes(&exec, &dir, &target, &[change("b.txt")])
            .await
            .unwrap_err();
        let msg = match err {
            InMemoryError::Error(msg) => msg,
            other => panic!("expected Error, got {other:?}"),
        };

        let new_head = sh(&dir, "git rev-parse HEAD").trim().to_string();
        let top_stash = sh(&dir, "git rev-parse refs/stash").trim().to_string();
        assert_ne!(top_stash, user_stash, "a new recovery stash must be kept");
        assert_eq!(
            sh(&dir, "git rev-parse 'stash@{1}'").trim(),
            user_stash,
            "user's pre-existing stash must not be consumed"
        );
        assert!(
            msg.contains(&new_head) && msg.contains(&top_stash),
            "error must report current HEAD and recovery stash OID: {msg}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drop_overlapping_non_conflicting_edit_restores_and_drops_temp_stash() {
        let dir = temp_dir("overlap-ok");
        let exec = test_exec();
        sh(
            &dir,
            "git init -q -b main && git config user.name a && git config user.email a@x",
        );
        fs::write(dir.join("b.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n").unwrap();
        sh(&dir, "git add -A && git commit -qm base");
        fs::write(dir.join("b.txt"), "1-changed\n2\n3\n4\n5\n6\n7\n8\n").unwrap();
        sh(&dir, "git add -A && git commit -qm 'edit line 1'");

        // Pre-existing user stash.
        fs::write(dir.join("b.txt"), "user stash\n").unwrap();
        sh(&dir, "git stash push -m 'user stash'");
        let user_stash = sh(&dir, "git rev-parse refs/stash").trim().to_string();

        // Unrelated staged file + local edit to line 8 of b.txt (overlaps path, not hunk).
        fs::write(dir.join("staged.txt"), "staged\n").unwrap();
        sh(&dir, "git add staged.txt");
        fs::write(dir.join("b.txt"), "1-changed\n2\n3\n4\n5\n6\n7\n8-local\n").unwrap();

        let target = sh(&dir, "git rev-parse HEAD").trim().to_string();
        drop_selected_changes(&exec, &dir, &target, &[change("b.txt")])
            .await
            .unwrap();

        assert_eq!(
            fs::read_to_string(dir.join("b.txt")).unwrap(),
            "1\n2\n3\n4\n5\n6\n7\n8-local\n"
        );
        assert_ne!(sh(&dir, "git ls-files --stage -z staged.txt"), "");
        assert_eq!(
            sh(&dir, "git rev-parse refs/stash").trim(),
            user_stash,
            "temporary stash must be dropped while keeping user's stash"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
