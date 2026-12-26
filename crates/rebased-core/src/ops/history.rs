//! History rewriting: merge / rebase / interactive rebase (both the
//! replace and the `--rebase-merges` transform mode), reset HEAD,
//! cherry-pick, revert, undo / reword / fixup / squash / drop (port of the
//! reference `src/features/ops/history.ts` + the rebase parts of
//! `engine.ts`).
//!
//! Interactive rebase never opens an editor: the todo is produced by
//! [`crate::ops::rebase_editor::build_todo`] (or a transform map) and
//! applied by the host binary's `--rebase-editor` submode; reword and
//! squash messages travel as `exec git commit --amend --allow-empty
//! --no-verify -F <msg-file>` lines.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rebased_types::ops::RebaseTodoAction;
use rebased_types::OngoingOperation;

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::git_args;
use crate::ops::engine::{
    self, is_ancestor, rev_parse, run_conflict_aware, with_smart_operation, OperationOutcome,
    RunOptions, SmartPolicy,
};
use crate::ops::rebase_editor::{
    self, build_todo, make_transform_map, sequence_editor_command, EditorSpec, RebaseEntry,
};

/// A temporary directory that removes itself on drop.
struct RebaseDir(PathBuf);

impl RebaseDir {
    fn new() -> Result<RebaseDir, CoreError> {
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-rebase-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(RebaseDir(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RebaseDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One commit of the rebase dialog / squash dialog list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseCommit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub date: i64,
    pub subject: String,
    pub body: String,
}

/// Loads commits from `base` (exclusive) to HEAD in todo order (oldest
/// first), `--topo-order --reverse`.
pub async fn load_rebase_commits(
    exec: &GitExecutor,
    root: &Path,
    base: Option<&str>,
) -> Result<Vec<RebaseCommit>, CoreError> {
    if let Some(base) = base {
        git_args::positional(base)?;
    }
    let range = match base {
        Some(base) => format!("{base}..HEAD"),
        None => "HEAD".to_string(),
    };
    let out = exec
        .run_with(
            Some(root),
            &[
                "log",
                "--reverse",
                "--topo-order",
                "--format=%H%x00%P%x00%an%x00%at%x00%s%x00%B%x01",
                &range,
            ],
            quiet_allow(),
        )
        .await?;
    let mut commits = Vec::new();
    for rec in out.stdout_utf8().split('\u{1}') {
        let rec = rec.strip_prefix('\n').unwrap_or(rec);
        if rec.is_empty() {
            continue;
        }
        let f: Vec<&str> = rec.split('\0').collect();
        if f.len() < 6 {
            continue;
        }
        commits.push(RebaseCommit {
            hash: f[0].to_string(),
            parents: if f[1].is_empty() {
                Vec::new()
            } else {
                f[1].split(' ').map(str::to_string).collect()
            },
            author: f[2].to_string(),
            date: f[3].trim().parse().unwrap_or(0),
            subject: f[4].to_string(),
            body: f[5].trim_end_matches('\n').to_string(),
        });
    }
    Ok(commits)
}

/// Finds the rebase base for editing commits: the parent of the oldest one
/// (`None` means `--root`).
pub async fn rebase_base_for(exec: &GitExecutor, root: &Path, oldest: &str) -> Option<String> {
    let spec = format!("{oldest}^");
    let out = exec
        .run_with(
            Some(root),
            &["rev-parse", "-q", "--verify", &spec],
            quiet_allow(),
        )
        .await
        .ok()?;
    if out.exit_code == 0 {
        Some(out.stdout_utf8().trim().to_string())
    } else {
        None
    }
}

/// Oldest of the given commits (the one that is an ancestor of the others).
pub async fn oldest_of(exec: &GitExecutor, root: &Path, hashes: &[String]) -> String {
    let mut oldest = hashes[0].clone();
    for h in &hashes[1..] {
        if is_ancestor(exec, root, h, &oldest).await {
            oldest = h.clone();
        }
    }
    oldest
}

/// Sorts commits oldest first: by commit date, then fixed up by ancestry.
pub async fn sort_oldest_first(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
) -> Result<Vec<String>, CoreError> {
    git_args::revisions(hashes)?;
    if hashes.len() < 2 {
        return Ok(hashes.to_vec());
    }
    let mut args: Vec<String> = vec![
        "log".into(),
        "--no-walk=unsorted".into(),
        "--format=%H %ct".into(),
    ];
    args.extend(hashes.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = exec.run_with(Some(root), &arg_refs, quiet_allow()).await?;
    let mut dates: HashMap<String, i64> = HashMap::new();
    for line in out.stdout_utf8().lines() {
        if let Some((hash, ct)) = line.split_once(' ') {
            dates.insert(hash.to_string(), ct.trim().parse().unwrap_or(0));
        }
    }
    let mut list = hashes.to_vec();
    list.sort_by_key(|h| dates.get(h).copied().unwrap_or(0));
    for i in 0..list.len() {
        for j in i + 1..list.len() {
            if is_ancestor(exec, root, &list[j], &list[i]).await {
                list.swap(i, j);
            }
        }
    }
    Ok(list)
}

/// Commit messages of the given commits, oldest first (for the squash
/// dialog).
pub async fn commit_messages(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
) -> Result<Vec<RebaseCommit>, CoreError> {
    git_args::revisions(hashes)?;
    let mut args: Vec<String> = vec![
        "log".into(),
        "--no-walk=unsorted".into(),
        "--format=%H%x00%an%x00%at%x00%s%x00%B%x01".into(),
    ];
    args.extend(hashes.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = exec.run_with(Some(root), &arg_refs, quiet_allow()).await?;
    let mut commits = Vec::new();
    for rec in out.stdout_utf8().split('\u{1}') {
        let rec = rec.strip_prefix('\n').unwrap_or(rec);
        if rec.is_empty() {
            continue;
        }
        let f: Vec<&str> = rec.split('\0').collect();
        if f.len() < 5 {
            continue;
        }
        commits.push(RebaseCommit {
            hash: f[0].to_string(),
            parents: Vec::new(),
            author: f[1].to_string(),
            date: f[2].trim().parse().unwrap_or(0),
            subject: f[3].to_string(),
            body: f[4].trim_end_matches('\n').to_string(),
        });
    }
    commits.sort_by_key(|c| c.date);
    Ok(commits)
}

/// IntelliJ's `GitSquashedCommitsMessage.prettySquash`: messages joined by
/// blank lines, `fixup!` / `squash!` / `amend!` prefixes removed,
/// duplicates dropped.
pub fn pretty_squash(messages: &[String]) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for message in messages {
        let clean = strip_autosquash_prefix(message.trim());
        if !seen.contains(&clean) {
            seen.push(clean.clone());
            out.push(clean);
        }
    }
    out.join("\n\n\n")
}

fn strip_autosquash_prefix(message: &str) -> String {
    for prefix in ["fixup! ", "squash! ", "amend! "] {
        if let Some(rest) = message.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    message.to_string()
}

// ------------------------------------------------------------------ interactive rebase

/// Options of an interactive rebase.
#[derive(Default)]
pub struct InteractiveRebaseOptions {
    /// `--rebase-merges`: edit git's own todo (transform mode) so merge
    /// commits and the topology survive.
    pub rebase_merges: bool,
    /// `--autostash` (default true).
    pub autostash: bool,
    /// Do not reuse the repository's saved conflict resolution while replaying.
    pub disable_rerere: bool,
    /// Extra args (`--onto <x>`, `--update-refs`, …).
    pub extra_args: Vec<String>,
    /// Explicit base args (`--onto x <upstream> <branch>`); default is
    /// `[base]` or `["--root"]`.
    pub base_args: Vec<String>,
    /// Optional check of the branch/range Git will use before the todo is replaced.
    pub pin: Option<rebase_editor::RebasePin>,
    /// Pre-built `GIT_SEQUENCE_EDITOR` command (tests inject a wrapper
    /// around the same spec format); the default re-enters the host binary
    /// through `--rebase-editor`.
    pub sequence_editor: Option<String>,
}

/// Runs an interactive rebase onto `base` (or `--root`) with the given
/// entries (oldest first). Without `rebase_merges` the whole todo is
/// replaced, so every commit of the range must be passed; with
/// `rebase_merges` git's todo is edited in place (order changes ignored).
pub async fn interactive_rebase(
    exec: &GitExecutor,
    root: &Path,
    base: Option<&str>,
    entries: Vec<RebaseEntry>,
    opts: &InteractiveRebaseOptions,
) -> Result<OperationOutcome, CoreError> {
    let dir = RebaseDir::new()?;
    let spec = if opts.rebase_merges {
        let map = make_transform_map(&entries, dir.path())?;
        EditorSpec::Transform { map }
    } else {
        let todo = build_todo(entries, dir.path())?;
        match opts.pin.clone() {
            Some(pin) => EditorSpec::ReplacePinned { todo, pin },
            None => EditorSpec::Replace { todo },
        }
    };
    run_rebase_spec(exec, root, base, opts, dir.path(), &spec).await
}

async fn run_rebase_spec(
    exec: &GitExecutor,
    root: &Path,
    base: Option<&str>,
    opts: &InteractiveRebaseOptions,
    dir: &Path,
    spec: &EditorSpec,
) -> Result<OperationOutcome, CoreError> {
    let spec_path = rebase_editor::write_spec(dir, spec)?;
    let editor = match &opts.sequence_editor {
        // A template with a `{spec}` placeholder receives the spec path
        // (tests use it to point a wrapper script at this spec).
        Some(template) => template.replace(
            "{spec}",
            &rebase_editor::shell_quote(&spec_path.to_string_lossy()),
        ),
        None => {
            let exe = std::env::current_exe().map_err(CoreError::Io)?;
            sequence_editor_command(&exe, &spec_path)
        }
    };
    let mut args: Vec<String> = if opts.disable_rerere {
        vec!["-c".into(), "rerere.enabled=false".into()]
    } else {
        Vec::new()
    };
    args.extend(["rebase", "--interactive", "--no-autosquash"].map(str::to_owned));
    if opts.autostash {
        args.push("--autostash".into());
    }
    if opts.rebase_merges {
        args.push("--rebase-merges".into());
    }
    args.extend(opts.extra_args.iter().cloned());
    if opts.base_args.is_empty() {
        args.push(base.map(str::to_string).unwrap_or_else(|| "--root".into()));
    } else {
        args.extend(opts.base_args.iter().cloned());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut env = engine::non_interactive_env();
    env.insert("GIT_SEQUENCE_EDITOR".to_string(), editor);
    let run_opts = RunOptions {
        env,
        ..RunOptions::default()
    };
    run_conflict_aware(exec, root, &arg_refs, &run_opts).await
}

/// Commits from the base to HEAD as pick entries, plus the base and the
/// "has merge commits" flag (port of `entriesFrom`).
async fn entries_from(
    exec: &GitExecutor,
    root: &Path,
    oldest: &str,
) -> Result<(Option<String>, Vec<RebaseEntry>, bool), CoreError> {
    let base = rebase_base_for(exec, root, oldest).await;
    let commits = load_rebase_commits(exec, root, base.as_deref()).await?;
    let has_merges = commits.iter().any(|c| c.parents.len() > 1);
    let entries = commits
        .iter()
        .map(|c| RebaseEntry {
            hash: c.hash.clone(),
            subject: c.subject.clone(),
            action: RebaseTodoAction::Pick,
            message: None,
        })
        .collect();
    Ok((base, entries, has_merges))
}

/// Rewords one commit of the current branch. HEAD is amended directly;
/// older commits go through an interactive rebase (`--rebase-merges` when
/// the range contains merge commits).
pub async fn reword_commit(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    message: &str,
    opts: &InteractiveRebaseOptions,
) -> Result<OperationOutcome, CoreError> {
    let head = rev_parse(exec, root, "HEAD").await;
    let full = rev_parse(exec, root, hash)
        .await
        .unwrap_or_else(|| hash.to_string());
    if head.as_deref() == Some(full.as_str()) {
        return run_conflict_aware(
            exec,
            root,
            &[
                "commit",
                "--amend",
                "--only",
                "--allow-empty",
                "--no-verify",
                "-m",
                message,
            ],
            &RunOptions::default(),
        )
        .await;
    }
    let (base, mut entries, has_merges) = entries_from(exec, root, &full).await?;
    for entry in &mut entries {
        if entry.hash == full {
            entry.message = Some(message.to_string());
        }
    }
    let mut rebase_opts = opts.clone_default();
    rebase_opts.rebase_merges = has_merges;
    interactive_rebase(exec, root, base.as_deref(), entries, &rebase_opts).await
}

impl InteractiveRebaseOptions {
    fn clone_default(&self) -> InteractiveRebaseOptions {
        InteractiveRebaseOptions {
            rebase_merges: self.rebase_merges,
            autostash: self.autostash,
            disable_rerere: self.disable_rerere,
            extra_args: self.extra_args.clone(),
            base_args: self.base_args.clone(),
            sequence_editor: self.sequence_editor.clone(),
            pin: self.pin.clone(),
        }
    }
}

/// Drops the given commits of the current branch (merge-preserving when
/// the range contains merge commits).
pub async fn drop_commits(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    opts: &InteractiveRebaseOptions,
) -> Result<OperationOutcome, CoreError> {
    let full: Vec<String> = resolve_all(exec, root, hashes).await;
    let oldest = oldest_of(exec, root, &full).await;
    let (base, mut entries, has_merges) = entries_from(exec, root, &oldest).await?;
    for entry in &mut entries {
        if full.contains(&entry.hash) {
            entry.action = RebaseTodoAction::Drop;
        }
    }
    let mut rebase_opts = opts.clone_default();
    rebase_opts.rebase_merges = has_merges;
    interactive_rebase(exec, root, base.as_deref(), entries, &rebase_opts).await
}

/// Squashes the commits into the oldest one, with a new message: the
/// selected commits are moved together to the position of the oldest one.
pub async fn squash_commits(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    message: &str,
    opts: &InteractiveRebaseOptions,
) -> Result<OperationOutcome, CoreError> {
    let full: Vec<String> = resolve_all(exec, root, hashes).await;
    let oldest = oldest_of(exec, root, &full).await;
    let (base, entries, has_merges) = entries_from(exec, root, &oldest).await?;
    let selected: Vec<RebaseEntry> = entries
        .iter()
        .filter(|e| full.contains(&e.hash))
        .cloned()
        .collect();
    let rest: Vec<RebaseEntry> = entries
        .iter()
        .filter(|e| !full.contains(&e.hash))
        .cloned()
        .collect();
    let idx = entries
        .iter()
        .position(|e| e.hash == oldest)
        .ok_or_else(|| CoreError::Invalid("commit not in current branch".into()))?;
    let before: Vec<RebaseEntry> = entries[..idx]
        .iter()
        .filter(|e| !full.contains(&e.hash))
        .cloned()
        .collect();
    let after: Vec<RebaseEntry> = rest
        .iter()
        .filter(|e| !before.iter().any(|b| b.hash == e.hash))
        .cloned()
        .collect();
    let mut group: Vec<RebaseEntry> = selected
        .iter()
        .enumerate()
        .map(|(i, e)| RebaseEntry {
            hash: e.hash.clone(),
            subject: e.subject.clone(),
            action: if i == 0 {
                RebaseTodoAction::Pick
            } else {
                RebaseTodoAction::Fixup
            },
            message: None,
        })
        .collect();
    if let Some(last) = group.last_mut() {
        last.message = Some(message.to_string());
    }
    let mut order = before;
    order.append(&mut group);
    order.extend(after);
    let mut rebase_opts = opts.clone_default();
    rebase_opts.rebase_merges = has_merges;
    interactive_rebase(exec, root, base.as_deref(), order, &rebase_opts).await
}

/// Raw entries include modes and full blob IDs, so even re-staging the same path
/// with different content invalidates a confirmation. No index/tree writes.
pub async fn staged_rewrite_diff(
    exec: &GitExecutor,
    root: &Path,
    head: &str,
    staged: bool,
) -> Result<Vec<u8>, CoreError> {
    let mut args = vec![
        "--no-optional-locks",
        "-c",
        "diff.autoRefreshIndex=false",
        "diff",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--no-ext-diff",
        "--ignore-submodules=none",
    ];
    if staged {
        args.push("--cached");
    }
    args.push(head);
    if !staged {
        args.push("HEAD");
    }
    args.push("--");
    Ok(exec
        .run_with(
            Some(root),
            &args,
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?
        .stdout)
}

/// Replay only the reviewed range, placing our temporary commit immediately
/// after its target. Never ask Git to match subjects via global autosquash.
pub async fn fixup_into(
    exec: &GitExecutor,
    root: &Path,
    range: &[String],
    squash: bool,
    opts: &InteractiveRebaseOptions,
    reviewed: &[u8],
) -> Result<OperationOutcome, CoreError> {
    let pin = opts
        .pin
        .as_ref()
        .ok_or_else(|| CoreError::Invalid("Missing staged rewrite review".into()))?;
    let valid = |h: &str| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit());
    if range.last() != Some(&pin.head)
        || !range.iter().all(|h| valid(h))
        || reviewed.is_empty()
        || staged_rewrite_diff(exec, root, &pin.head, true).await? != reviewed
    {
        return Err(CoreError::Invalid(
            "Staged changes or commits no longer match the review".into(),
        ));
    }
    let dir = RebaseDir::new()?;
    let kind = if squash { "squash" } else { "fixup" };
    let target = &range[0];
    let message = format!("{kind}! {target}");
    let commit = run_conflict_aware(
        exec,
        root,
        &["commit", "-m", &message],
        &RunOptions::default(),
    )
    .await?;
    if !commit.is_success() {
        return Ok(commit);
    }

    // Respect commit hooks but never replay a different patch or parent.
    let tip = exec
        .run(
            Some(root),
            &["log", "-1", "--format=%H%x00%P%x00%s", "HEAD", "--"],
        )
        .await?
        .stdout_utf8();
    let parts: Vec<_> = tip.trim_end().split('\0').collect();
    if parts.len() != 3
        || !valid(parts[0])
        || parts[1] != pin.head
        || parts[2] != message
        || staged_rewrite_diff(exec, root, &pin.head, false).await? != reviewed
    {
        return Err(CoreError::Invalid(
            "The new commit differs from the review. Inspect HEAD and the index before continuing."
                .into(),
        ));
    }
    let temporary = parts[0];
    let mut todo = format!("pick {target}\n{kind} {temporary}\n");
    for hash in &range[1..] {
        todo.push_str(&format!("pick {hash}\n"));
    }
    let spec = EditorSpec::ReplacePinned {
        todo,
        pin: rebase_editor::RebasePin {
            head: temporary.to_owned(),
            ..pin.clone()
        },
    };
    let rebase = InteractiveRebaseOptions {
        autostash: true,
        extra_args: vec!["--no-update-refs".into(), "--no-rebase-merges".into()],
        sequence_editor: opts.sequence_editor.clone(),
        ..Default::default()
    };
    run_rebase_spec(exec, root, pin.base.as_deref(), &rebase, dir.path(), &spec).await
}

async fn resolve_all(exec: &GitExecutor, root: &Path, hashes: &[String]) -> Vec<String> {
    let mut full = Vec::new();
    for h in hashes {
        full.push(rev_parse(exec, root, h).await.unwrap_or_else(|| h.clone()));
    }
    full
}

// ------------------------------------------------------------------ merge / rebase

/// Options of `merge_branch`.
pub struct MergeBranchOptions {
    /// Custom merge commit message.
    pub message: Option<String>,
    /// `--no-commit`.
    pub no_commit: bool,
    /// `--squash`.
    pub squash: bool,
    /// `--no-ff`.
    pub no_ff: bool,
    /// `--ff-only`.
    pub ff_only: bool,
    /// `--no-verify`.
    pub no_verify: bool,
    /// `--allow-unrelated-histories`.
    pub allow_unrelated_histories: bool,
    /// How local changes blocking the merge are handled.
    pub smart_policy: SmartPolicy,
}

impl Default for MergeBranchOptions {
    fn default() -> MergeBranchOptions {
        MergeBranchOptions {
            message: None,
            no_commit: false,
            squash: false,
            no_ff: false,
            ff_only: false,
            no_verify: false,
            allow_unrelated_histories: false,
            smart_policy: SmartPolicy::Smart,
        }
    }
}

fn merge_branch_args(branch: &str, options: &MergeBranchOptions) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "merge".into(),
        "--no-autostash".into(),
        "--no-overwrite-ignore".into(),
    ];
    if let Some(message) = &options.message {
        args.push("-m".into());
        args.push(message.clone());
    } else {
        args.push("--no-edit".into());
    }
    if options.no_commit {
        args.push("--no-commit".into());
    }
    if options.squash {
        args.push("--squash".into());
    }
    if options.no_ff {
        args.push("--no-ff".into());
    }
    if options.ff_only {
        args.push("--ff-only".into());
    }
    if options.no_verify {
        args.push("--no-verify".into());
    }
    if options.allow_unrelated_histories {
        args.push("--allow-unrelated-histories".into());
    }
    args.push(branch.to_string());
    args
}

/// Saving tracked changes can put an older .gitignore back on disk.
/// A currently visible untracked file may then become invisible to Git.
pub async fn ensure_stable_stash_paths(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    checked_stash_status(exec, root).await.map(|_| ())
}

async fn checked_stash_status(exec: &GitExecutor, root: &Path) -> Result<Vec<u8>, CoreError> {
    engine::ensure_no_ignored_files(exec, root).await?;
    let status = exec
        .run_with(
            Some(root),
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--untracked-files=all",
            ],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    let entries = status.stdout.split(|b| *b == 0);
    let untracked = entries.clone().any(|row| row.starts_with(b"?? "));
    if untracked
        && entries.filter_map(|row| row.get(3..)).any(|path| {
            path.rsplit(|b| *b == b'/')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(b".gitignore"))
        })
    {
        return Err(CoreError::Invalid(
            "Saving .gitignore changes could hide untracked files. Commit the ignore rules or move untracked files out of the worktree first.".into(),
        ));
    }
    Ok(status.stdout)
}

/// Merges `branch` into the current branch (Smart Merge on local changes).
pub async fn merge_branch(
    exec: &GitExecutor,
    root: &Path,
    branch: &str,
    options: &MergeBranchOptions,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(branch)?;
    if options.smart_policy == SmartPolicy::Force {
        return Err(CoreError::Other(
            "Force merge is unavailable because it could discard unrelated changes. Use Smart Merge or preserve your changes first.".into(),
        ));
    }
    // Non-FF merges can overwrite ignored paths despite Git's flag.
    // Smart also saves/restores work outside the merge itself.
    if options.smart_policy == SmartPolicy::Smart {
        ensure_stable_stash_paths(exec, root).await?;
    } else if !options.ff_only {
        engine::ensure_no_ignored_files(exec, root).await?;
    }
    let args = merge_branch_args(branch, options);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run_opts = RunOptions::default();
    with_smart_operation(
        exec,
        root,
        options.smart_policy,
        |_force| {
            let arg_refs = arg_refs.clone();
            let run_opts = run_opts.clone();
            async move {
                if options.smart_policy == SmartPolicy::Smart {
                    engine::ensure_no_ignored_files(exec, root).await?;
                }
                run_conflict_aware(exec, root, &arg_refs, &run_opts).await
            }
        },
        saver,
    )
    .await
}

/// Options of `rebase_branch`.
#[derive(Default)]
pub struct RebaseBranchOptions {
    /// `--onto <commit>`.
    pub onto: Option<String>,
    /// Rebase the given branch instead of the current one (checked out
    /// first when `switch_branch` is set).
    pub switch_branch: Option<String>,
    /// `--interactive` (the caller supplies the todo entries).
    pub interactive: bool,
    /// `--update-refs`.
    pub update_refs: bool,
    /// `--rebase-merges`.
    pub rebase_merges: bool,
    /// Explicitly keep commits that started empty. Omission leaves Git's
    /// normal default intact; never infer --no-keep-empty from an unchecked box.
    pub keep_empty: bool,
    /// `--autosquash`.
    pub autosquash: bool,
    /// Rebase the root (`--root`, no upstream).
    pub root: bool,
    /// Todo entries for `--interactive`.
    pub entries: Vec<RebaseEntry>,
    /// Pre-built `GIT_SEQUENCE_EDITOR` (tests).
    pub sequence_editor: Option<String>,
}

/// Rebases the current branch (or `switch_branch`) onto `upstream`
/// (`--autostash`, non-interactive unless `interactive` is set).
pub async fn rebase_branch(
    exec: &GitExecutor,
    root: &Path,
    upstream: &str,
    options: &RebaseBranchOptions,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    validate_rebase_destination(upstream, options)?;
    // This legacy route only stashes tracked files. A later replay step
    // may install new ignore rules before re-creating an untracked path.
    let status = checked_stash_status(exec, root).await?;
    let rows = status.split(|b| *b == 0).filter(|row| row.len() > 3);
    if rows.clone().any(|row| row.starts_with(b"?? ")) {
        // Report tracked blockers first for an attempted checkout.
        let switching_dirty =
            options.switch_branch.is_some() && rows.clone().any(|row| !row.starts_with(b"?? "));
        return Ok(OperationOutcome::LocalChanges {
            output: "Rebase could overwrite local files. Preserve edits and move untracked files outside the worktree first.".into(),
            untracked: !switching_dirty,
            files: rows.filter(|row| row.starts_with(b"?? ") != switching_dirty)
                .map(|row| String::from_utf8_lossy(&row[3..]).into_owned()).collect(),
        });
    }
    engine::ensure_no_untracked_files(exec, root).await?;
    // A different branch is checked out first (interactive mode keeps the
    // branch checked out via the todo's base args).
    if !options.interactive {
        if let Some(branch) = &options.switch_branch {
            let checkout = run_conflict_aware(
                exec,
                root,
                &["checkout", branch, "--"],
                &RunOptions::default(),
            )
            .await?;
            if !checkout.is_success() {
                return Ok(checkout);
            }
        }
    }
    let mut extra_args: Vec<String> = Vec::new();
    if options.update_refs {
        extra_args.push("--update-refs".into());
    }
    if options.autosquash {
        extra_args.push("--autosquash".into());
    }
    if options.interactive {
        let mut base_args: Vec<String> = Vec::new();
        if let Some(onto) = &options.onto {
            base_args.push("--onto".into());
            base_args.push(onto.clone());
        }
        if options.root {
            base_args.push("--root".into());
        } else {
            base_args.push(upstream.to_string());
        }
        if let Some(branch) = &options.switch_branch {
            base_args.push(branch.clone());
        }
        let entries = if options.entries.is_empty() {
            // Default: everything from the base to HEAD as picks.
            let base = if options.root {
                None
            } else {
                merge_base(exec, root, upstream).await
            };
            let commits = load_rebase_commits(exec, root, base.as_deref()).await?;
            commits
                .iter()
                .filter(|c| c.parents.len() <= 1)
                .map(|c| RebaseEntry {
                    hash: c.hash.clone(),
                    subject: c.subject.clone(),
                    action: RebaseTodoAction::Pick,
                    message: None,
                })
                .collect()
        } else {
            options.entries.clone()
        };
        return interactive_rebase(
            exec,
            root,
            None,
            entries,
            &InteractiveRebaseOptions {
                rebase_merges: options.rebase_merges,
                autostash: true,
                disable_rerere: false,
                extra_args,
                base_args,
                sequence_editor: options.sequence_editor.clone(),
                pin: None,
            },
        )
        .await;
    }
    let mut args: Vec<String> = vec!["rebase".into()];
    args.extend(extra_args);
    append_rebase_destination(&mut args, upstream, options);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = saver;
    // Save only tracked + staged changes (never untracked files) and restore
    // with `git stash apply --index`, because `git rebase --autostash` drops
    // staged index status when restoring after an untracked-file failure.
    let mut tracked_saver = engine::StashSaver::new(false);
    let saved = engine::ChangesSaver::save(&mut tracked_saver, exec, root, "rebase").await?;
    // Do not bypass checkpoint restoration if the post-save check fails.
    let result = match engine::ensure_no_untracked_files(exec, root).await {
        Ok(()) => run_conflict_aware(exec, root, &arg_refs, &RunOptions::default()).await,
        Err(error) => Err(error),
    };
    engine::finish_saved_operation(exec, root, &mut tracked_saver, saved, result).await
}

// Check before either the preliminary checkout or the interactive path.
fn validate_rebase_destination(
    upstream: &str,
    options: &RebaseBranchOptions,
) -> Result<(), CoreError> {
    if !options.root || !upstream.is_empty() {
        git_args::positional(upstream)?;
    }
    for value in options.onto.iter().chain(&options.switch_branch) {
        git_args::positional(value)?;
    }
    Ok(())
}

fn append_rebase_destination(
    args: &mut Vec<String>,
    upstream: &str,
    options: &RebaseBranchOptions,
) {
    if options.keep_empty {
        args.push("--keep-empty".into());
    }
    if let Some(onto) = &options.onto {
        args.push("--onto".into());
        args.push(onto.clone());
    }
    if options.root {
        args.push("--root".into());
    } else {
        args.push(upstream.to_string());
    }
    if let Some(branch) = &options.switch_branch {
        args.push(branch.clone());
    }
}

/// Only the Rebase dialog uses this route. Unchecked options must override
/// ambient Git config, and only the explicit Smart choice may save local work.
/// Git handles the optional source branch in this same invocation.
pub async fn rebase_dialog_branch(
    exec: &GitExecutor,
    root: &Path,
    upstream: &str,
    options: &RebaseBranchOptions,
) -> Result<OperationOutcome, CoreError> {
    validate_rebase_destination(upstream, options)?;
    // Check again after Smart's include-untracked checkpoint, or directly
    // before replay for the ordinary path. Upstream can introduce ignores.
    engine::ensure_no_untracked_files(exec, root).await?;
    let mut args: Vec<String> = [
        "rebase",
        "--no-autostash",
        if options.update_refs {
            "--update-refs"
        } else {
            "--no-update-refs"
        },
        if options.rebase_merges {
            "--rebase-merges"
        } else {
            "--no-rebase-merges"
        },
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    append_rebase_destination(&mut args, upstream, options);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_conflict_aware(exec, root, &arg_refs, &RunOptions::default()).await
}

/// `git merge-base HEAD <ref>`.
pub async fn merge_base(exec: &GitExecutor, root: &Path, other: &str) -> Option<String> {
    let out = exec
        .run_with(Some(root), &["merge-base", "HEAD", other], quiet_allow())
        .await
        .ok()?;
    if out.exit_code == 0 {
        Some(out.stdout_utf8().trim().to_string())
    } else {
        None
    }
}

// ------------------------------------------------------------------ reset / undo / cherry-pick / revert

/// Reset mode of `reset_head`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
    Keep,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
            ResetMode::Keep => "--keep",
        }
    }
}

/// `git reset --<mode> <target>` with conflict classification.
pub async fn reset_head(
    exec: &GitExecutor,
    root: &Path,
    mode: ResetMode,
    target: &str,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(target)?;
    run_conflict_aware(
        exec,
        root,
        &["reset", mode.flag(), target],
        &RunOptions::default(),
    )
    .await
}

/// Creates a (possibly annotated and forced) tag.
pub async fn create_tag(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    message: Option<&str>,
    commit: Option<&str>,
    force: bool,
) -> Result<(), CoreError> {
    git_args::positional(name)?;
    if let Some(commit) = commit {
        git_args::positional(commit)?;
    }
    let mut args: Vec<String> = vec!["tag".into()];
    if force {
        args.push("-f".into());
    }
    // The message file must outlive the git invocation (RebaseDir cleans
    // up on drop at the end of this function).
    let message_dir = message.map(|_| RebaseDir::new()).transpose()?;
    if let (Some(dir), Some(message)) = (message_dir.as_ref(), message) {
        let file = rebase_editor::write_message_file(dir.path(), 0, message)?;
        args.push("-a".into());
        args.push("-F".into());
        args.push(file.to_string_lossy().into_owned());
    }
    args.push("--".into());
    args.push(name.to_string());
    if let Some(commit) = commit {
        args.push(commit.to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    exec.run(Some(root), &arg_refs).await?;
    Ok(())
}

/// Checks out an arbitrary revision (Smart Checkout on local changes).
pub async fn checkout_revision(
    exec: &GitExecutor,
    root: &Path,
    revision: &str,
    policy: SmartPolicy,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(revision)?;
    let run_opts = RunOptions::default();
    with_smart_operation(
        exec,
        root,
        policy,
        |force| {
            let run_opts = run_opts.clone();
            async move {
                let spec = engine::CheckoutSpec {
                    force,
                    ..Default::default()
                };
                engine::checkout(exec, root, revision, &spec, &run_opts).await
            }
        },
        saver,
    )
    .await
}

/// Cherry-picks the commits (oldest first, `--allow-empty`) with Smart
/// Checkout semantics on local changes.
pub async fn cherry_pick(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    policy: SmartPolicy,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    let sorted = sort_oldest_first(exec, root, hashes).await?;
    let arg_refs: Vec<&str> = std::iter::once("cherry-pick")
        .chain(["--allow-empty"])
        .chain(sorted.iter().map(String::as_str))
        .collect();
    let run_opts = RunOptions::default();
    with_smart_operation(
        exec,
        root,
        policy,
        |_force| run_conflict_aware(exec, root, &arg_refs, &run_opts),
        saver,
    )
    .await
}

/// Reverts the commits (newest first, `--no-edit`, `-m 1` when a merge is
/// among them) with Smart Checkout semantics.
pub async fn revert_commits(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    policy: SmartPolicy,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    let sorted = sort_oldest_first(exec, root, hashes).await?;
    let mut hashes: Vec<String> = sorted;
    hashes.reverse();
    let mut args: Vec<String> = vec!["revert".into(), "--no-edit".into()];
    let mut mainline = false;
    for h in &hashes {
        let parents = parent_count(exec, root, h).await;
        if parents > 1 {
            mainline = true;
            break;
        }
    }
    if mainline {
        args.push("-m".into());
        args.push("1".into());
    }
    args.extend(hashes);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run_opts = RunOptions::default();
    with_smart_operation(
        exec,
        root,
        policy,
        |_force| run_conflict_aware(exec, root, &arg_refs, &run_opts),
        saver,
    )
    .await
}

async fn parent_count(exec: &GitExecutor, root: &Path, hash: &str) -> usize {
    let out = exec
        .run_with(
            Some(root),
            &["rev-list", "--parents", "-n", "1", hash],
            quiet_allow(),
        )
        .await
        .ok();
    match out {
        Some(o) if o.exit_code == 0 => o.stdout_utf8().trim().split(' ').count().saturating_sub(1),
        _ => 0,
    }
}

/// Result of [`undo_commit`]: the reset performed plus the original commit
/// message for the commit dialog draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoResult {
    /// The undone commit (full hash).
    pub hash: String,
    /// The commit's full message body, restored into the commit dialog.
    pub message: String,
}

/// IntelliJ's "Undo Commit": soft-resets the last commit of the current
/// branch (or deletes HEAD for a root commit), returning the original
/// message. Fails on a merge commit or a non-HEAD selection.
pub async fn undo_commit(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
) -> Result<UndoResult, CoreError> {
    let full = rev_parse(exec, root, hash)
        .await
        .unwrap_or_else(|| hash.to_string());
    let head = rev_parse(exec, root, "HEAD").await;
    if head.as_deref() != Some(full.as_str()) {
        return Err(CoreError::Invalid(
            "Cannot Undo Commit: The selected commit is not the last in the current branch".into(),
        ));
    }
    let parents = parent_count(exec, root, &full).await;
    if parents > 1 {
        return Err(CoreError::Invalid(
            "Cannot Undo Commit: Selected commit is a merge commit".into(),
        ));
    }
    // Capture the message before the commit disappears.
    let messages = commit_messages(exec, root, &[full.clone()]).await?;
    let message = messages.first().map(|c| c.body.clone()).unwrap_or_default();
    if parents == 1 {
        exec.run(Some(root), &["reset", "--soft", "HEAD~1"]).await?;
    } else {
        exec.run(Some(root), &["update-ref", "-d", "HEAD"]).await?;
    }
    Ok(UndoResult {
        hash: full,
        message,
    })
}

// ------------------------------------------------------------------ guards

/// Checks the preconditions of an in-log commit edit (port of
/// `ensureInCurrentBranch`): no operation in progress, a current branch,
/// and all commits contained in it. The "already pushed" warning stays a
/// host-side dialog.
pub async fn ensure_in_current_branch(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
) -> Result<(), CoreError> {
    if engine::detect_operation(exec, root).await != OngoingOperation::None {
        return Err(CoreError::Invalid(
            "Cannot edit commits: an operation is in progress".into(),
        ));
    }
    if engine::current_branch(exec, root).await.is_none() {
        return Err(CoreError::Invalid(
            "Cannot edit commits in detached HEAD state".into(),
        ));
    }
    for h in hashes {
        if !is_ancestor(exec, root, h, "HEAD").await {
            return Err(CoreError::Invalid(format!(
                "The commit {} is not in the current branch",
                &h[..h.len().min(8)]
            )));
        }
    }
    Ok(())
}

/// Remote branches that contain the first commit (the "already pushed"
/// warning of the host).
pub async fn pushed_remotes(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
) -> Result<Vec<String>, CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &["branch", "-r", "--contains", hash],
            quiet_allow(),
        )
        .await?;
    Ok(out
        .stdout_utf8()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn quiet_allow() -> ExecOptions {
    ExecOptions {
        quiet: true,
        allow_failure: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::engine::StashSaver;
    use crate::ops::test_support::*;

    #[tokio::test]
    async fn force_merge_refuses_without_losing_unrelated_changes() {
        let (dir, exec) = make_repo("force-merge-safe", &["a", "b", "c"]).await;
        let root = dir.path();
        sh(&exec, root, &["checkout", "-qb", "side"]).await;
        std::fs::write(root.join("a.txt"), b"side\n").unwrap();
        sh(&exec, root, &["add", "a.txt"]).await;
        sh(&exec, root, &["commit", "-qm", "side"]).await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        std::fs::write(root.join("a.txt"), b"blocked\n").unwrap();
        std::fs::write(root.join("b.txt"), b"staged\n").unwrap();
        sh(&exec, root, &["add", "b.txt"]).await;
        std::fs::write(root.join("c.txt"), b"unstaged\n").unwrap();
        let before = sh(&exec, root, &["status", "--porcelain=v2"]).await;
        let index = sh(&exec, root, &["ls-files", "--stage"]).await;
        let mut saver = StashSaver::new(true);
        let options = MergeBranchOptions {
            smart_policy: SmartPolicy::Force,
            ..Default::default()
        };
        let error = merge_branch(&exec, root, "side", &options, &mut saver)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Force merge is unavailable"));
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"blocked\n");
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"staged\n");
        assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), b"unstaged\n");
        assert_eq!(sh(&exec, root, &["status", "--porcelain=v2"]).await, before);
        assert_eq!(sh(&exec, root, &["ls-files", "--stage"]).await, index);
    }

    #[tokio::test]
    async fn force_merge_refuses_to_remove_untracked_blocker() {
        let (dir, exec) = make_repo("force-merge-untracked", &["a"]).await;
        let root = dir.path();
        sh(&exec, root, &["checkout", "-qb", "side"]).await;
        commit_file(&exec, root, "new", "add new").await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        std::fs::write(root.join("new.txt"), b"keep untracked\n").unwrap();
        let before = sh(&exec, root, &["status", "--porcelain=v2"]).await;
        let mut saver = StashSaver::new(true);
        let options = MergeBranchOptions {
            smart_policy: SmartPolicy::Force,
            ..Default::default()
        };
        let error = merge_branch(&exec, root, "side", &options, &mut saver)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Force merge is unavailable"));
        assert_eq!(
            std::fs::read(root.join("new.txt")).unwrap(),
            b"keep untracked\n"
        );
        assert_eq!(sh(&exec, root, &["status", "--porcelain=v2"]).await, before);
    }

    #[tokio::test]
    async fn rebase_switch_branch_and_untracked_blocker_preserve_unrelated_changes() {
        let (dir, exec) = make_repo("rebase-safe", &["a", "b", "c"]).await;
        let root = dir.path();
        sh(&exec, root, &["checkout", "-qb", "side"]).await;
        std::fs::write(root.join("a.txt"), b"side\n").unwrap();
        sh(&exec, root, &["add", "a.txt"]).await;
        sh(&exec, root, &["commit", "-qm", "side a"]).await;
        commit_file(&exec, root, "new", "add new").await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        commit_file(&exec, root, "m", "master m").await;

        std::fs::write(root.join("a.txt"), b"blocked\n").unwrap();
        std::fs::write(root.join("b.txt"), b"staged\n").unwrap();
        sh(&exec, root, &["add", "b.txt"]).await;
        std::fs::write(root.join("c.txt"), b"unstaged\n").unwrap();
        std::fs::write(root.join("new.txt"), b"keep untracked\n").unwrap();

        let before = sh(&exec, root, &["status", "--porcelain=v2"]).await;
        let index = sh(&exec, root, &["ls-files", "--stage"]).await;
        let mut saver = StashSaver::new(true);

        // Switching to another branch with a colliding tracked file reports LocalChanges without dropping anything.
        let switch_outcome = rebase_branch(
            &exec,
            root,
            "master",
            &RebaseBranchOptions {
                switch_branch: Some("side".into()),
                ..Default::default()
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(
            matches!(
                switch_outcome,
                OperationOutcome::LocalChanges {
                    untracked: false,
                    ..
                }
            ),
            "{switch_outcome:?}"
        );
        assert_eq!(
            sh(&exec, root, &["rev-parse", "--abbrev-ref", "HEAD"]).await,
            "master"
        );
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"blocked\n");
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"staged\n");
        assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), b"unstaged\n");
        assert_eq!(
            std::fs::read(root.join("new.txt")).unwrap(),
            b"keep untracked\n"
        );
        assert_eq!(sh(&exec, root, &["status", "--porcelain=v2"]).await, before);
        assert_eq!(sh(&exec, root, &["ls-files", "--stage"]).await, index);

        // Rebasing onto `side` with a colliding untracked file leaves the untracked blocker and unrelated edits intact.
        let untracked_outcome = rebase_branch(
            &exec,
            root,
            "side",
            &RebaseBranchOptions::default(),
            &mut saver,
        )
        .await
        .unwrap();
        assert!(!untracked_outcome.is_success(), "{untracked_outcome:?}");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"blocked\n");
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"staged\n");
        assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), b"unstaged\n");
        assert_eq!(
            std::fs::read(root.join("new.txt")).unwrap(),
            b"keep untracked\n"
        );
        assert_eq!(sh(&exec, root, &["status", "--porcelain=v2"]).await, before);
        assert_eq!(sh(&exec, root, &["ls-files", "--stage"]).await, index);
    }

    /// Interactive rebase options with the test sequence-editor wrapper.
    /// The returned `TempDir` keeps the wrapper script alive.
    fn editor_opts(tag: &str) -> (InteractiveRebaseOptions, TempDir) {
        let dir = TempDir::new(tag);
        (
            InteractiveRebaseOptions {
                sequence_editor: Some(sequence_editor_template(dir.path())),
                ..Default::default()
            },
            dir,
        )
    }

    #[tokio::test]
    async fn reword_head_and_an_older_commit() {
        let (dir, exec) = make_repo("reword", &["a", "b", "c", "d"]).await;
        let (opts, _editor_dir) = editor_opts("ed");
        let tree = sh(&exec, dir.path(), &["rev-parse", "HEAD^{tree}"]).await;
        let d = hash_of(&exec, dir.path(), "commit d").await;
        let r = reword_commit(&exec, dir.path(), &d, "commit D!", &opts)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        let b = hash_of(&exec, dir.path(), "commit b").await;
        let r = reword_commit(&exec, dir.path(), &b, "commit B!\n\nbody", &opts)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit D!", "commit c", "commit B!", "commit a"]
        );
        assert!(
            sh(&exec, dir.path(), &["log", "-1", "--format=%B", "HEAD~2"])
                .await
                .contains("body")
        );
        assert_eq!(
            sh(&exec, dir.path(), &["rev-parse", "HEAD^{tree}"]).await,
            tree
        );
    }

    #[tokio::test]
    async fn dropping_a_commit_preserves_unrelated_staged_and_unstaged_changes() {
        let (dir, exec) = make_repo("drop-index", &["a", "b", "c", "d"]).await;
        let root = dir.path();
        let (mut opts, _editor_dir) = editor_opts("drop-index-editor");
        opts.autostash = true;
        std::fs::write(root.join("staged.txt"), b"staged contents\n").unwrap();
        sh(&exec, root, &["add", "staged.txt"]).await;
        std::fs::write(root.join("d.txt"), b"unstaged contents\n").unwrap();
        let staged_blob = sh(&exec, root, &["rev-parse", ":staged.txt"]).await;
        let target = hash_of(&exec, root, "commit b").await;

        let outcome = drop_commits(&exec, root, &[target], &opts).await.unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            sh(&exec, root, &["rev-parse", ":staged.txt"]).await,
            staged_blob
        );
        assert_eq!(
            std::fs::read(root.join("staged.txt")).unwrap(),
            b"staged contents\n"
        );
        assert_eq!(
            std::fs::read(root.join("d.txt")).unwrap(),
            b"unstaged contents\n"
        );
        let status = exec
            .run(Some(root), &["status", "--porcelain=v1"])
            .await
            .unwrap();
        assert_eq!(status.stdout_utf8(), " M d.txt\nA  staged.txt\n");
        assert_eq!(
            subjects(&exec, root).await,
            vec!["commit d", "commit c", "commit a"]
        );
    }

    #[tokio::test]
    async fn drop_and_squash_commits() {
        let (dir, exec) = make_repo("dropsq", &["a", "b", "c", "d", "e"]).await;
        let (opts, _editor_dir) = editor_opts("ed");
        let c = hash_of(&exec, dir.path(), "commit c").await;
        let r = drop_commits(&exec, dir.path(), &[c], &opts).await.unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit e", "commit d", "commit b", "commit a"]
        );
        let b = hash_of(&exec, dir.path(), "commit b").await;
        let e = hash_of(&exec, dir.path(), "commit e").await;
        let r = squash_commits(&exec, dir.path(), &[b, e], "b and e", &opts)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit d", "b and e", "commit a"]
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD~1:e.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "e\n"
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:d.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "d\n"
        );
        assert_eq!(
            sh(&exec, dir.path(), &["ls-tree", "--name-only", "HEAD"]).await,
            "a.txt\nb.txt\nd.txt\ne.txt"
        );
    }

    #[tokio::test]
    async fn pick_root_squash_group_keeps_the_edited_message() {
        // The web dialog squashes by leaving the group root a `pick` and
        // storing the combined message on it (`Pick` + `Squash` items). The
        // edited message must reach the final commit unchanged.
        let (dir, exec) = make_repo("squashmsg", &["a", "b", "c", "d"]).await;
        let (opts, _editor_dir) = editor_opts("sqmsg");
        let a = hash_of(&exec, dir.path(), "commit a").await;
        let b = hash_of(&exec, dir.path(), "commit b").await;
        let c = hash_of(&exec, dir.path(), "commit c").await;
        let items = vec![
            rebased_types::ops::RebaseTodoItem {
                action: RebaseTodoAction::Pick,
                hash: Some(b.clone()),
                message: Some("merged title\n\nmerged body".into()),
            },
            rebased_types::ops::RebaseTodoItem {
                action: RebaseTodoAction::Squash,
                hash: Some(c.clone()),
                message: None,
            },
            rebased_types::ops::RebaseTodoItem {
                action: RebaseTodoAction::Pick,
                hash: Some(hash_of(&exec, dir.path(), "commit d").await),
                message: None,
            },
        ];
        let entries = crate::ops::rebase_editor::entries_from_todo_items(&items);
        let r = interactive_rebase(&exec, dir.path(), Some(&a), entries, &opts)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit d", "merged title", "commit a"]
        );
        // The whole message (title + body) survived, not just its subject.
        let body = sh(&exec, dir.path(), &["log", "-1", "--format=%B", "HEAD~1"]).await;
        assert_eq!(body, "merged title\n\nmerged body");
        assert_eq!(
            sh(&exec, dir.path(), &["ls-tree", "--name-only", "HEAD~1"]).await,
            "a.txt\nb.txt\nc.txt"
        );
        for file in ["a", "b", "c"] {
            assert_eq!(
                exec.run(Some(dir.path()), &["show", &format!("HEAD~1:{file}.txt")])
                    .await
                    .unwrap()
                    .stdout_utf8(),
                format!("{file}\n")
            );
        }
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:d.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "d\n"
        );
    }

    #[tokio::test]
    async fn reword_and_drop_keep_merge_commits_with_rebase_merges() {
        let (dir, exec) = make_repo("merges", &["a", "b"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "side"]).await;
        commit_file(&exec, dir.path(), "s", "commit s").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        commit_file(&exec, dir.path(), "c", "commit c").await;
        sh(
            &exec,
            dir.path(),
            &["merge", "-q", "--no-ff", "side", "-m", "merge side"],
        )
        .await;
        commit_file(&exec, dir.path(), "d", "commit d").await;
        let (opts, _editor_dir) = editor_opts("merges");

        let b = hash_of(&exec, dir.path(), "commit b").await;
        let r = reword_commit(&exec, dir.path(), &b, "commit B!", &opts)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        let c = hash_of(&exec, dir.path(), "commit c").await;
        let r = drop_commits(&exec, dir.path(), &[c], &opts).await.unwrap();
        assert!(r.is_success(), "{}", r.output());
        let log = subjects(&exec, dir.path()).await;
        assert!(log.contains(&"merge side".to_string()), "{log:?}");
        assert!(log.contains(&"commit B!".to_string()), "{log:?}");
        assert!(!log.contains(&"commit c".to_string()), "{log:?}");
        assert_eq!(
            sh(
                &exec,
                dir.path(),
                &["rev-list", "--merges", "--count", "HEAD"]
            )
            .await,
            "1"
        );
        let merge = sh(&exec, dir.path(), &["rev-parse", "HEAD^1"]).await;
        let parents = sh(&exec, dir.path(), &["rev-list", "--parents", "-1", &merge]).await;
        let p: Vec<_> = parents.split_whitespace().collect();
        assert_eq!(p.len(), 3);
        assert_eq!(
            sh(&exec, dir.path(), &["log", "-1", "--format=%s", p[1]]).await,
            "commit B!"
        );
        assert_eq!(
            sh(&exec, dir.path(), &["log", "-1", "--format=%s", p[2]]).await,
            "commit s"
        );
        assert_eq!(
            sh(&exec, dir.path(), &["rev-parse", &format!("{}^", p[2])]).await,
            p[1]
        );
        assert_eq!(
            sh(&exec, dir.path(), &["ls-tree", "--name-only", &merge]).await,
            "a.txt\nb.txt\ns.txt"
        );
        for (file, expected) in [("a", "a\n"), ("b", "b\n"), ("s", "s\n")] {
            assert_eq!(
                exec.run(Some(dir.path()), &["show", &format!("{merge}:{file}.txt")])
                    .await
                    .unwrap()
                    .stdout_utf8(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn drop_the_root_commit() {
        let (dir, exec) = make_repo("root", &["a", "b"]).await;
        let (opts, _editor_dir) = editor_opts("ed");
        let a = hash_of(&exec, dir.path(), "commit a").await;
        let r = drop_commits(&exec, dir.path(), &[a], &opts).await.unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(subjects(&exec, dir.path()).await, vec!["commit b"]);
        assert_eq!(
            sh(&exec, dir.path(), &["rev-list", "--parents", "-1", "HEAD"])
                .await
                .split_whitespace()
                .count(),
            1
        );
        assert_eq!(
            sh(&exec, dir.path(), &["ls-tree", "--name-only", "HEAD"]).await,
            "b.txt"
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:b.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "b\n"
        );
    }

    #[tokio::test]
    async fn interactive_rebase_with_edit_stops() {
        let (dir, exec) = make_repo("editstop", &["a", "b", "c", "d"]).await;
        let (opts, _editor_dir) = editor_opts("ed");
        let a = hash_of(&exec, dir.path(), "commit a").await;
        let commits = load_rebase_commits(&exec, dir.path(), Some(&a))
            .await
            .unwrap();
        let entries: Vec<RebaseEntry> = commits
            .iter()
            .map(|c| RebaseEntry {
                hash: c.hash.clone(),
                subject: c.subject.clone(),
                action: if c.subject == "commit c" {
                    RebaseTodoAction::Edit
                } else {
                    RebaseTodoAction::Pick
                },
                message: None,
            })
            .collect();
        let r = interactive_rebase(&exec, dir.path(), Some(&a), entries, &opts)
            .await
            .unwrap();
        assert!(
            matches!(r, OperationOutcome::Stopped { .. }),
            "{}",
            r.output()
        );
        assert_eq!(
            sh(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "commit c"
        );
        std::fs::write(dir.path().join("c.txt"), b"edited\n").unwrap();
        sh(&exec, dir.path(), &["add", "c.txt"]).await;
        sh(&exec, dir.path(), &["commit", "-q", "--amend", "--no-edit"]).await;
        let continued = engine::continue_operation(&exec, dir.path()).await.unwrap();
        assert!(continued.is_success(), "{}", continued.output());
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:c.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "edited\n"
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:d.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "d\n"
        );
        assert!(matches!(
            engine::detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        ));
    }

    #[tokio::test]
    async fn edit_stop_can_abort_to_original_commit_and_tree() {
        let (dir, exec) = make_repo("edit-abort", &["a", "b", "c"]).await;
        let (opts, _editor_dir) = editor_opts("edit-abort");
        let head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let tree = sh(&exec, dir.path(), &["rev-parse", "HEAD^{tree}"]).await;
        let a = hash_of(&exec, dir.path(), "commit a").await;
        let mut entries = load_rebase_commits(&exec, dir.path(), Some(&a))
            .await
            .unwrap()
            .iter()
            .map(|c| RebaseEntry {
                hash: c.hash.clone(),
                subject: c.subject.clone(),
                action: RebaseTodoAction::Pick,
                message: None,
            })
            .collect::<Vec<_>>();
        entries[0].action = RebaseTodoAction::Edit;
        assert!(matches!(
            interactive_rebase(&exec, dir.path(), Some(&a), entries, &opts)
                .await
                .unwrap(),
            OperationOutcome::Stopped { .. }
        ));
        engine::abort_operation(&exec, dir.path()).await.unwrap();
        assert_eq!(sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            sh(&exec, dir.path(), &["rev-parse", "HEAD^{tree}"]).await,
            tree
        );
        assert_eq!(sh(&exec, dir.path(), &["status", "--porcelain"]).await, "");
    }

    #[tokio::test]
    async fn aborting_stopped_rebase_restores_saved_changes() {
        let (dir, exec) = make_repo("edit-abort-dirty", &["a", "b", "c"]).await;
        let root = dir.path();
        let (mut opts, _editor_dir) = editor_opts("edit-abort-dirty");
        opts.autostash = true;
        let head = sh(&exec, root, &["rev-parse", "HEAD"]).await;
        std::fs::write(root.join("staged.txt"), b"staged\n").unwrap();
        sh(&exec, root, &["add", "staged.txt"]).await;
        std::fs::write(root.join("c.txt"), b"unstaged\n").unwrap();
        std::fs::write(root.join("untracked.txt"), b"untracked\n").unwrap();
        let index = sh(&exec, root, &["rev-parse", ":staged.txt"]).await;
        let a = hash_of(&exec, root, "commit a").await;
        let mut entries = load_rebase_commits(&exec, root, Some(&a))
            .await
            .unwrap()
            .iter()
            .map(|c| RebaseEntry {
                hash: c.hash.clone(),
                subject: c.subject.clone(),
                action: RebaseTodoAction::Pick,
                message: None,
            })
            .collect::<Vec<_>>();
        entries[0].action = RebaseTodoAction::Edit;
        assert!(matches!(
            interactive_rebase(&exec, root, Some(&a), entries, &opts)
                .await
                .unwrap(),
            OperationOutcome::Stopped { .. }
        ));
        engine::abort_operation(&exec, root).await.unwrap();
        assert_eq!(sh(&exec, root, &["rev-parse", "HEAD"]).await, head);
        assert_eq!(sh(&exec, root, &["rev-parse", ":staged.txt"]).await, index);
        assert_eq!(std::fs::read(root.join("staged.txt")).unwrap(), b"staged\n");
        assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), b"unstaged\n");
        assert_eq!(
            std::fs::read(root.join("untracked.txt")).unwrap(),
            b"untracked\n"
        );
        assert_eq!(
            engine::detect_operation(&exec, root).await,
            OngoingOperation::None
        );
    }

    #[tokio::test]
    async fn fixup_into_an_older_commit() {
        let (dir, exec) = make_repo("fixup", &["a", "b", "c", "d"]).await;
        std::fs::write(dir.path().join("b.txt"), "b\nfix\n").unwrap();
        exec.run(Some(dir.path()), &["add", "b.txt"]).await.unwrap();
        std::fs::write(dir.path().join("d.txt"), b"unrelated dirty\n").unwrap();
        std::fs::write(dir.path().join("untracked"), b"untracked\n").unwrap();
        let b = hash_of(&exec, dir.path(), "commit b").await;
        let tip = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let staged = staged_rewrite_diff(&exec, dir.path(), &tip, true)
            .await
            .unwrap();
        let (mut opts, _editor_dir) = editor_opts("fixup");
        let base = rebase_base_for(&exec, dir.path(), &b).await;
        let range: Vec<_> = load_rebase_commits(&exec, dir.path(), base.as_deref())
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.hash)
            .collect();
        opts.pin = Some(rebase_editor::RebasePin {
            worktree: rebase_editor::RebaseWorktreePin::capture(
                dir.path(),
                &dir.path().join(".git"),
            )
            .unwrap(),
            branch: "refs/heads/master".into(),
            head: tip,
            base,
        });
        let r = fixup_into(&exec, dir.path(), &range, false, &opts, &staged)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit d", "commit c", "commit b", "commit a"]
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD~2:b.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "b\nfix\n"
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:d.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "d\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join("d.txt")).unwrap(),
            b"unrelated dirty\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join("untracked")).unwrap(),
            b"untracked\n"
        );
    }

    #[tokio::test]
    async fn cherry_pick_revert_undo_reset_and_tag() {
        let (dir, exec) = make_repo("history", &["a", "b"]).await;
        // A side branch with one commit.
        sh(&exec, dir.path(), &["checkout", "-qb", "side"]).await;
        commit_file(&exec, dir.path(), "s", "commit s").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;

        // Cherry-pick the side commit.
        let s = hash_of(&exec, dir.path(), "commit s").await;
        let mut saver = StashSaver::new(true);
        let r = cherry_pick(
            &exec,
            dir.path(),
            &[s.clone()],
            SmartPolicy::Smart,
            &mut saver,
        )
        .await
        .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit s", "commit b", "commit a"]
        );

        // Revert it again.
        let picked = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let r = revert_commits(&exec, dir.path(), &[picked], SmartPolicy::Smart, &mut saver)
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["Revert \"commit s\"", "commit s", "commit b", "commit a"]
        );

        // Undo Commit: soft reset, message returned.
        let head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let undo = undo_commit(&exec, dir.path(), &head).await.unwrap();
        assert!(undo.message.contains("Revert"));
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit s", "commit b", "commit a"]
        );
        // The undone change (the revert's deletion of s.txt) is staged
        // again (soft reset).
        assert!(sh(&exec, dir.path(), &["status", "--porcelain"])
            .await
            .contains("D  s.txt"));
        // Undoing a non-HEAD commit fails.
        let a = hash_of(&exec, dir.path(), "commit a").await;
        assert!(undo_commit(&exec, dir.path(), &a).await.is_err());

        // Undo Commit of a merge commit is refused (side2 adds a commit so
        // the merge really happens).
        sh(&exec, dir.path(), &["reset", "-q", "--hard", "HEAD"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "side2"]).await;
        commit_file(&exec, dir.path(), "s2", "commit s2").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        sh(
            &exec,
            dir.path(),
            &["merge", "-q", "--no-ff", "side2", "-m", "merge side2"],
        )
        .await;
        let merge_head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let err = undo_commit(&exec, dir.path(), &merge_head)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("merge commit"));

        // Reset HEAD keep.
        let r = reset_head(&exec, dir.path(), ResetMode::Keep, "HEAD~1")
            .await
            .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit s", "commit b", "commit a"]
        );

        // Annotated tag + tag guards.
        create_tag(&exec, dir.path(), "v1", Some("release one"), None, false)
            .await
            .unwrap();
        assert!(sh(&exec, dir.path(), &["tag", "-l"]).await.contains("v1"));
        assert!(sh(&exec, dir.path(), &["cat-file", "tag", "v1"])
            .await
            .contains("release one"));
        // Guards: a non-HEAD commit is rejected.
        let b = hash_of(&exec, dir.path(), "commit b").await;
        assert!(ensure_in_current_branch(&exec, dir.path(), &[b.clone()])
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn merge_and_rebase_branch() {
        let (dir, exec) = make_repo("mr", &["a", "b"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "side"]).await;
        commit_file(&exec, dir.path(), "s", "commit s").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        commit_file(&exec, dir.path(), "m", "commit m").await;
        let mut saver = StashSaver::new(true);

        // Merge with the default message.
        let r = merge_branch(
            &exec,
            dir.path(),
            "side",
            &MergeBranchOptions::default(),
            &mut saver,
        )
        .await
        .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert!(sh(&exec, dir.path(), &["log", "-1", "--format=%s"])
            .await
            .starts_with("Merge branch"));

        // Rebase master content onto side in a fresh branch.
        sh(&exec, dir.path(), &["checkout", "-qb", "other", "master"]).await;
        let r = rebase_branch(
            &exec,
            dir.path(),
            "side",
            &RebaseBranchOptions::default(),
            &mut saver,
        )
        .await
        .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit m", "commit s", "commit b", "commit a"]
        );

        // Rebase with --onto moves only the local commits.
        sh(&exec, dir.path(), &["checkout", "-qb", "topic", "side"]).await;
        commit_file(&exec, dir.path(), "t", "commit t").await;
        let m = hash_of(&exec, dir.path(), "commit m").await;
        let r = rebase_branch(
            &exec,
            dir.path(),
            "side",
            &RebaseBranchOptions {
                onto: Some("side".into()),
                ..Default::default()
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(r.is_success(), "{}", r.output());
        assert_eq!(
            subjects(&exec, dir.path()).await,
            vec!["commit t", "commit s", "commit b", "commit a"]
        );
        let _ = m;
    }

    #[test]
    fn pretty_squash_joins_messages() {
        // fixup!/squash! prefixes are removed, duplicates dropped, bodies
        // joined by blank lines (three newlines).
        assert_eq!(
            pretty_squash(&[
                "one".into(),
                "fixup! one".into(),
                "two\n\nbody".into(),
                "two\n\nbody".into()
            ]),
            "one\n\n\ntwo\n\nbody"
        );
        assert_eq!(pretty_squash(&["squash! x".into()]), "x");
    }

    #[test]
    fn merge_branch_args_include_extended_flags() {
        let args = merge_branch_args(
            "feature",
            &MergeBranchOptions {
                message: Some("merge feature".into()),
                no_commit: true,
                squash: true,
                no_ff: true,
                ff_only: true,
                no_verify: true,
                allow_unrelated_histories: true,
                smart_policy: SmartPolicy::Fail,
            },
        );
        assert_eq!(
            args,
            vec![
                "merge",
                "--no-autostash",
                "--no-overwrite-ignore",
                "-m",
                "merge feature",
                "--no-commit",
                "--squash",
                "--no-ff",
                "--ff-only",
                "--no-verify",
                "--allow-unrelated-histories",
                "feature",
            ]
        );
    }

    #[tokio::test]
    async fn merge_branch_supports_ff_only_and_unrelated_histories() {
        let (dir, exec) = make_repo("merge-flags", &["base"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "side"]).await;
        commit_file(&exec, dir.path(), "s", "side commit").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;

        let mut saver = StashSaver::new(true);
        let ff_ok = merge_branch(
            &exec,
            dir.path(),
            "side",
            &MergeBranchOptions {
                ff_only: true,
                ..Default::default()
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(ff_ok.is_success(), "{}", ff_ok.output());

        // Diverge with an orphan branch and merge with --allow-unrelated-histories.
        sh(&exec, dir.path(), &["checkout", "--orphan", "orphan"]).await;
        sh(&exec, dir.path(), &["rm", "-rf", "."]).await;
        commit_file(&exec, dir.path(), "o", "orphan commit").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;

        let unrelated_ok = merge_branch(
            &exec,
            dir.path(),
            "orphan",
            &MergeBranchOptions {
                allow_unrelated_histories: true,
                no_verify: true,
                ..Default::default()
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(unrelated_ok.is_success(), "{}", unrelated_ok.output());
    }
}
