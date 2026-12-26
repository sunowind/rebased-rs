//! No-staging-area commit engine — port of
//! `src/features/commit/gitOps.ts`, strictly aligned with docs/PLAN.md §2.2
//! decision C: checked paths are committed via
//! `git commit --only --pathspec-from-file=- --pathspec-file-nul`; the
//! real index is never copied or synced back. During a merge /
//! cherry-pick / revert the paths are staged and the whole index is
//! committed instead (a partial commit is impossible then).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use rebased_types::{Change, ChangeStatus, OngoingOperation};
use serde::Serialize;

use crate::commit::{arg_refs, change_paths, nul_list, TempPath};
use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::repo::Repository;

/// Options of one commit (port of `CommitOptions`).
#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub amend: bool,
    /// `"Name <email>"` override.
    pub author: Option<String>,
    pub sign_off: bool,
    pub gpg_sign: bool,
    /// Run git hooks (`false` → `--no-verify`).
    pub run_hooks: bool,
    /// Commit renames separately first ("Create extra commit with file
    /// movements").
    pub extra_move_commit: bool,
}

/// One entry of the "Commit to Amend" candidates list.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AmendCandidate {
    pub hash: String,
    pub subject: String,
    pub author: String,
    /// Unix seconds.
    pub date: i64,
    pub root: String,
}

/// Whose side wins a conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

impl Side {
    fn as_flag(self) -> &'static str {
        match self {
            Side::Ours => "--ours",
            Side::Theirs => "--theirs",
        }
    }
}

/// Conflict type of an unmerged index entry (port of `ConflictKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    BothDeleted,
    BothAdded,
    BothModified,
    DeletedByYou,
    DeletedByThem,
    AddedByYou,
    AddedByThem,
}

/// Conflict kind from the porcelain XY of an unmerged entry.
pub fn conflict_kind(xy: &str) -> ConflictKind {
    match xy {
        "DD" => ConflictKind::BothDeleted,
        "AU" => ConflictKind::AddedByYou,
        "UD" => ConflictKind::DeletedByThem,
        "UA" => ConflictKind::AddedByThem,
        "DU" => ConflictKind::DeletedByYou,
        "AA" => ConflictKind::BothAdded,
        _ => ConflictKind::BothModified,
    }
}

/// Quiet `ExecOptions` with extra env overrides.
fn quiet_env(env: HashMap<String, String>) -> ExecOptions {
    ExecOptions {
        quiet: true,
        env,
        ..ExecOptions::default()
    }
}

/// Quiet `ExecOptions` that keeps a non-zero exit as `Ok`.
fn quiet_allow_failure() -> ExecOptions {
    ExecOptions {
        quiet: true,
        allow_failure: true,
        ..ExecOptions::default()
    }
}

pub(super) async fn has_head(exec: &GitExecutor, repo: &Repository) -> Result<bool, CoreError> {
    let out = exec
        .run_with(
            Some(repo.root()),
            &["rev-parse", "-q", "--verify", "HEAD"],
            quiet_allow_failure(),
        )
        .await?;
    Ok(out.exit_code == 0)
}

/// Adds files to git (Add to VCS):
/// `git add [--force] --pathspec-from-file=- --pathspec-file-nul`.
pub async fn add_files(
    exec: &GitExecutor,
    repo: &Repository,
    paths: &[String],
    force: bool,
) -> Result<(), CoreError> {
    if paths.is_empty() {
        return Ok(());
    }
    // NUL delimiters preserve file names, but Git still interprets glob metacharacters.
    let mut args: Vec<String> = vec!["--literal-pathspecs".into(), "add".into()];
    if force {
        args.push("-f".into());
    }
    args.push("--pathspec-from-file=-".into());
    args.push("--pathspec-file-nul".into());
    exec.run_with(
        Some(repo.root()),
        &arg_refs(&args),
        ExecOptions {
            input: Some(nul_list(paths)),
            ..ExecOptions::default()
        },
    )
    .await?;
    Ok(())
}

/// Commits exactly the given changes, like IntelliJ with the staging area
/// disabled: unversioned files are added, then `git commit --only` takes
/// the work tree state of the checked paths — the rest of the index and
/// the unchecked local changes stay untouched. During a merge /
/// cherry-pick / revert the paths are staged (`git add -A`) and the whole
/// index is committed.
pub async fn commit_changes(
    exec: &GitExecutor,
    repo: &Repository,
    changes: &[Change],
    message: &str,
    opts: &CommitOptions,
) -> Result<Option<String>, CoreError> {
    let to_add: Vec<String> = changes
        .iter()
        .filter(|c| matches!(c.status, ChangeStatus::Unversioned | ChangeStatus::Unmerged))
        .map(|c| c.path.clone())
        .collect();
    let mut paths = change_paths(changes);
    let merging = matches!(
        repo.detect_operation(),
        OngoingOperation::Merge | OngoingOperation::CherryPick | OngoingOperation::Revert
    );
    let has_rename = changes.iter().any(|c| c.status == ChangeStatus::Renamed);
    if has_rename {
        // A literal path can still match a directory, including a stale
        // rename endpoint. Check the entire selection before staging anything.
        require_file_targets(exec, repo, &paths, true).await?;
    }
    add_files(exec, repo, &to_add, true).await?;
    let movement = if opts.extra_move_commit && has_rename && !merging && !opts.amend {
        commit_movements(exec, repo, changes).await?
    } else {
        None
    };
    if movement.is_some() {
        // The selected old names have already been removed by the move.
        paths = changes.iter().map(|c| c.path.clone()).collect();
    }
    let mut args: Vec<String> = vec![
        "--literal-pathspecs".into(),
        "-c".into(),
        // Request the full object ID without exceeding the SHA-1 limit on older Git.
        "core.abbrev=no".into(),
        "commit".into(),
        "-m".into(),
        message.into(),
    ];
    if opts.amend {
        args.push("--amend".into());
    }
    if let Some(author) = opts.author.as_deref().filter(|a| !a.is_empty()) {
        args.push(format!("--author={author}"));
    }
    if opts.sign_off {
        args.push("--signoff".into());
    }
    if opts.gpg_sign {
        args.push("-S".into());
    }
    if !opts.run_hooks {
        args.push("--no-verify".into());
    }
    let output = if merging {
        if !paths.is_empty() {
            exec.run_with(
                Some(repo.root()),
                &[
                    "--literal-pathspecs",
                    "add",
                    "-A",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                ExecOptions {
                    input: Some(nul_list(&paths)),
                    ..ExecOptions::default()
                },
            )
            .await?;
        }
        exec.run(Some(repo.root()), &arg_refs(&args)).await
    } else if !paths.is_empty() {
        args.push("--only".into());
        args.push("--pathspec-from-file=-".into());
        args.push("--pathspec-file-nul".into());
        exec.run_with(
            Some(repo.root()),
            &arg_refs(&args),
            ExecOptions {
                input: Some(nul_list(&paths)),
                ..ExecOptions::default()
            },
        )
        .await
    } else {
        // Amend of the message only (or an intentional empty commit).
        args.push("--only".into());
        if !opts.amend {
            args.push("--allow-empty".into());
        }
        exec.run(Some(repo.root()), &arg_refs(&args)).await
    }
    .map_err(|source| match movement {
        Some(oid) => CoreError::MovementCommitted {
            oid,
            source: Box::new(source),
        },
        None => source,
    })?;
    Ok(commit_output_id(&output.stdout_utf8()))
}

fn commit_output_id(output: &str) -> Option<String> {
    output.lines().rev().find_map(|line| {
        let header = line.strip_prefix('[')?.split_once(']')?.0;
        let hash = header.split_whitespace().last()?;
        ((hash.len() == 40 || hash.len() == 64)
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
    })
}

/// Commits only the file movements (old content at the new path), so that
/// history follows renames even when the moved files were also changed.
/// Use a temporary index. Return the exact commit that landed so a
/// subsequent rejection of the content edits is reported as a partial write.
async fn commit_movements(
    exec: &GitExecutor,
    repo: &Repository,
    changes: &[Change],
) -> Result<Option<String>, CoreError> {
    let renames: Vec<&Change> = changes
        .iter()
        .filter(|c| c.status == ChangeStatus::Renamed)
        .collect();
    let index = TempPath::file("rebased-move-index")?;
    let env = HashMap::from([("GIT_INDEX_FILE".to_string(), index.to_string())]);
    let head = exec
        .run(Some(repo.root()), &["rev-parse", "--verify", "HEAD"])
        .await?
        .stdout_utf8()
        .trim()
        .to_string();
    exec.run_with(
        Some(repo.root()),
        &["read-tree", &head],
        quiet_env(env.clone()),
    )
    .await?;
    let mut info = String::new();
    let mut endpoints = HashSet::new();
    let invalid = || CoreError::Invalid("File movement changed. Refresh and try again.".into());
    for c in &renames {
        let old_path = c.old_path.as_deref().ok_or_else(invalid)?;
        if !endpoints.insert(old_path) || !endpoints.insert(&c.path) {
            return Err(invalid());
        }
        let out = exec
            .run_with(
                Some(repo.root()),
                &[
                    "--literal-pathspecs",
                    "ls-tree",
                    "-z",
                    &head,
                    "--",
                    old_path,
                ],
                quiet_env(env.clone()),
            )
            .await?;
        let row = std::str::from_utf8(&out.stdout)
            .ok()
            .and_then(|s| s.strip_suffix('\0'))
            .ok_or_else(invalid)?;
        let (mode, blob) = parse_ls_blob(row, old_path).ok_or_else(invalid)?;
        info.push_str(&format!(
            "0 {}\t{}\0{} {}\t{}\0",
            "0".repeat(blob.len()),
            old_path,
            mode,
            blob,
            c.path
        ));
    }
    exec.run_with(
        Some(repo.root()),
        &["update-index", "-z", "--index-info"],
        ExecOptions {
            quiet: true,
            env: env.clone(),
            input: Some(info.into_bytes()),
            ..ExecOptions::default()
        },
    )
    .await?;
    // The synthetic index now holds just the moves at their original
    // contents. For a pure move there would be no second commit, so use
    // the normal single commit (including the user's hooks and message).
    if renames.len() == changes.len() {
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--",
        ];
        args.extend(renames.iter().map(|change| change.path.as_str()));
        let diff = exec
            .run_with(
                Some(repo.root()),
                &args,
                ExecOptions {
                    env: env.clone(),
                    ..quiet_allow_failure()
                },
            )
            .await?;
        match diff.exit_code {
            0 => return Ok(None),
            1 => {}
            _ => {
                return Err(CoreError::Other(format!(
                    "Cannot verify file movements: {}",
                    diff.stderr.trim()
                )))
            }
        }
    }
    let tree = exec
        .run_with(Some(repo.root()), &["write-tree"], quiet_env(env.clone()))
        .await?
        .stdout_utf8()
        .trim()
        .to_string();
    let n = renames.len();
    let message = if n == 1 {
        "Move 1 file".to_string()
    } else {
        format!("Move {n} files")
    };
    let tree_arg = tree;
    let commit = exec
        .run(
            Some(repo.root()),
            &["commit-tree", &tree_arg, "-p", &head, "-m", &message],
        )
        .await?
        .stdout_utf8()
        .trim()
        .to_string();
    exec.run(
        Some(repo.root()),
        &[
            "update-ref",
            "-m",
            "commit: move files",
            "HEAD",
            &commit,
            &head,
        ],
    )
    .await?;
    Ok(Some(commit))
}

/// Amends an older commit of the current branch: `amend!` commit +
/// autosquash rebase (port of `amendSpecificCommit`, `gitOps.ts:94-100`).
pub async fn amend_specific_commit(
    exec: &GitExecutor,
    repo: &Repository,
    hash: &str,
    changes: &[Change],
    message: &str,
    opts: &CommitOptions,
) -> Result<(), CoreError> {
    let amend_message = format!("amend! {hash}\n\n{message}");
    let mut opts = opts.clone();
    opts.amend = false;
    commit_changes(exec, repo, changes, &amend_message, &opts).await?;
    let onto = format!("{hash}~1");
    exec.run_with(
        Some(repo.root()),
        &[
            "-c",
            "sequence.editor=:",
            "rebase",
            "-i",
            "--autosquash",
            "--autostash",
            &onto,
        ],
        ExecOptions {
            env: HashMap::from([
                ("GIT_SEQUENCE_EDITOR".to_string(), ":".to_string()),
                ("GIT_EDITOR".to_string(), ":".to_string()),
            ]),
            ..ExecOptions::default()
        },
    )
    .await?;
    Ok(())
}

/// A failed read is not a successfully loaded empty commit message.
pub async fn last_commit_message(
    exec: &GitExecutor,
    repo: &Repository,
    hash: Option<&str>,
) -> Result<String, CoreError> {
    let hash = hash.unwrap_or("HEAD");
    let out = exec
        .run_with(
            Some(repo.root()),
            &["log", "-1", "--format=%B", hash, "--"],
            quiet_env(HashMap::new()),
        )
        .await?;
    Ok(out.stdout_utf8().trim_end().to_string())
}

/// Autosquash would also fold these pre-existing commits, not just our new one.
pub fn is_autosquash_directive(subject: &str) -> bool {
    ["fixup!", "squash!", "amend!"].iter().any(|prefix| {
        subject
            .trim_start()
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// HEAD can be amended directly. Historical autosquash requires a parent
/// and a linear path back from HEAD, otherwise it fails or flattens merges.
pub async fn amend_candidates(
    exec: &GitExecutor,
    repo: &Repository,
) -> Result<Vec<AmendCandidate>, CoreError> {
    if repo.info().empty {
        return Ok(Vec::new());
    }
    let out = exec
        .run_with(
            Some(repo.root()),
            &[
                "log",
                "--first-parent",
                "-10",
                "--format=%H%x00%P%x00%s%x00%an%x00%at",
                "HEAD",
                "--",
            ],
            quiet_env(HashMap::new()),
        )
        .await?;
    let root = repo.root().to_string_lossy().into_owned();
    let mut out_vec = Vec::new();
    for line in out.stdout_utf8().lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(5, '\0');
        let (Some(hash), Some(parents), Some(subject), Some(author), Some(date)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            break;
        };
        // Autosquash scans the entire selected range, not just our newly
        // generated amend! commit. Stop before any existing directive, even
        // one with leading whitespace. HEAD remains directly amendable.
        let directive = is_autosquash_directive(subject);
        let can_replay = parents.split_whitespace().count() == 1 && !directive;
        if !can_replay && !out_vec.is_empty() {
            break;
        }
        out_vec.push(AmendCandidate {
            hash: hash.to_string(),
            subject: subject.to_string(),
            author: author.to_string(),
            date: date.parse().unwrap_or(0),
            root: root.clone(),
        });
        if !can_replay {
            break;
        }
    }
    Ok(out_vec)
}

/// Literal pathspecs still match a whole directory. Reject a changed file
/// shape before *any* checkout, restore, unstage or delete in the selection.
pub(super) async fn require_file_targets(
    exec: &GitExecutor,
    repo: &Repository,
    paths: &[String],
    check_head: bool,
) -> Result<HashMap<String, Vec<String>>, CoreError> {
    // Preserve exact stage/mode/object records for a dialog that must verify the
    // same targets again. No worktree content is loaded into the snapshot.
    let mut entries: HashMap<String, Vec<String>> = HashMap::new();
    let changed = || {
        CoreError::Invalid("A selected file or directory changed. Refresh and try again.".into())
    };
    let selected: HashSet<_> = paths.iter().map(Path::new).collect();
    for path in paths {
        validate_rel_path(path)?;
        if Path::new(path)
            .ancestors()
            .skip(1)
            .any(|p| selected.contains(p))
        {
            return Err(changed());
        }
        let mut components = Path::new(path).components().peekable();
        let mut current = repo.root().to_owned();
        while let Some(component) = components.next() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(m) if components.peek().is_some() && m.is_dir() => {}
                Ok(m) if components.peek().is_none() && (m.is_file() || m.is_symlink()) => {}
                Ok(_) => return Err(changed()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
    }
    // A staged descendant can still exist after its directory disappeared.
    // Check both sides of a restore, including the old path of a rename.
    for chunk in paths.chunks(64) {
        let names = arg_refs(chunk);
        let mut commands = vec![vec![
            "--literal-pathspecs",
            "ls-files",
            "--stage",
            "-z",
            "--",
        ]];
        if check_head {
            commands.push(vec!["--literal-pathspecs", "ls-tree", "-z", "HEAD", "--"]);
        }
        for mut args in commands {
            args.extend_from_slice(&names);
            let result = exec.run(Some(repo.root()), &args).await?;
            let output = std::str::from_utf8(&result.stdout).map_err(|_| changed())?;
            for row in crate::exec::split_nul(output) {
                let (metadata, path) = row.split_once('\t').ok_or_else(changed)?;
                let mode = metadata.split_once(' ').ok_or_else(changed)?.0;
                if !matches!(mode, "100644" | "100755" | "120000") || !names.contains(&path) {
                    return Err(changed());
                }
                entries
                    .entry(path.to_owned())
                    .or_default()
                    .push(metadata.to_owned());
            }
        }
    }
    Ok(entries)
}

/// A new untracked file at a renamed or staged-deleted source isn't selected.
/// Run after validating all involved paths, before any shelf or restore writes.
pub(super) fn require_unoccupied_rollback_sources(
    repo: &Repository,
    changes: &[Change],
) -> Result<(), CoreError> {
    let missing = changes.iter().filter_map(|change| {
        if matches!(
            change.status,
            ChangeStatus::Unversioned | ChangeStatus::Ignored
        ) {
            None
        } else if change.status == ChangeStatus::Renamed && change.old_path.is_some() {
            change.old_path.as_deref()
        } else if change.index.as_deref() == Some("D") {
            Some(change.path.as_str())
        } else {
            None
        }
    });
    for path in missing {
        match std::fs::symlink_metadata(repo.root().join(path)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => {
                return Err(CoreError::Invalid(format!(
                    "Another file now exists at {path}."
                )))
            }
        }
    }
    Ok(())
}

/// Reverts changes to HEAD (Rollback): modified files are restored,
/// added files are unversioned again (deleted from disk when
/// `delete_added`), moved files go back to their old path.
pub async fn rollback_changes(
    exec: &GitExecutor,
    repo: &Repository,
    changes: &[Change],
    delete_added: bool,
) -> Result<(), CoreError> {
    let head = has_head(exec, repo).await?;
    let mut restore: Vec<String> = Vec::new();
    let mut unstage: Vec<String> = Vec::new();
    let mut remove: Vec<String> = Vec::new();
    for c in changes {
        if matches!(c.status, ChangeStatus::Unversioned | ChangeStatus::Ignored) {
            continue;
        }
        let added = !head
            || matches!(c.status, ChangeStatus::Added | ChangeStatus::Copied)
            || (c.status == ChangeStatus::Unmerged
                && (c.index.as_deref() == Some("A") || c.work_tree.as_deref() == Some("A"))
                && c.index.as_deref() != Some("U"));
        if let (ChangeStatus::Renamed, Some(old)) = (&c.status, &c.old_path) {
            restore.push(old.clone());
            unstage.push(c.path.clone());
            remove.push(c.path.clone());
        } else if added {
            unstage.push(c.path.clone());
            if delete_added {
                remove.push(c.path.clone());
            }
        } else {
            restore.push(c.path.clone());
        }
    }
    let targets: Vec<_> = restore.iter().chain(&unstage).cloned().collect();
    require_file_targets(exec, repo, &targets, head).await?;
    require_unoccupied_rollback_sources(repo, changes)?;
    #[cfg(not(unix))]
    if !remove.is_empty() {
        return Err(CoreError::Invalid(
            "safe deletion is not supported on this platform".into(),
        ));
    }
    if !unstage.is_empty() {
        exec.run_with(
            Some(repo.root()),
            &[
                "--literal-pathspecs",
                "rm",
                "--cached",
                "-q",
                "-f",
                "--ignore-unmatch",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            ExecOptions {
                input: Some(nul_list(&unstage)),
                ..ExecOptions::default()
            },
        )
        .await?;
    }
    if !restore.is_empty() {
        exec.run_with(
            Some(repo.root()),
            &[
                "--literal-pathspecs",
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            ExecOptions {
                input: Some(nul_list(&restore)),
                ..ExecOptions::default()
            },
        )
        .await?;
    }
    delete_files_only(repo, &remove)?;
    Ok(())
}

/// Shelf cleanup can explicitly request recursive removal of unversioned directories.
pub fn delete_paths(repo: &Repository, paths: &[String]) -> Result<(), CoreError> {
    delete_paths_with_scope(repo, paths, DeleteScope::Recursive)
}

/// A file confirmation never authorizes removing a directory or its children.
pub(super) fn delete_files_only(repo: &Repository, paths: &[String]) -> Result<(), CoreError> {
    delete_paths_with_scope(repo, paths, DeleteScope::LeafOnly)
}

#[derive(Clone, Copy)]
enum DeleteScope {
    Recursive,
    LeafOnly,
}

fn delete_paths_with_scope(
    repo: &Repository,
    paths: &[String],
    scope: DeleteScope,
) -> Result<(), CoreError> {
    let mut failures = Vec::new();
    for p in paths {
        let result = (|| -> Result<(), CoreError> {
            validate_rel_path(p)?;
            if p.ends_with('/') || p.ends_with("/.") {
                return Err(CoreError::Invalid(format!(
                    "ambiguous directory path is not allowed: {p}"
                )));
            }
            let rel = Path::new(p);
            let names: Vec<_> = rel
                .components()
                .filter_map(|component| match component {
                    Component::Normal(name) => Some(name),
                    _ => None,
                })
                .collect();
            if names.is_empty() {
                return Err(CoreError::Invalid(format!(
                    "repository root cannot be deleted: {p}"
                )));
            }
            delete_relative(repo.root(), &names, scope)?;
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("{p}: {error}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(CoreError::Invalid(failures.join("; ")))
    }
}

#[cfg(unix)]
fn delete_relative(
    root: &Path,
    names: &[&std::ffi::OsStr],
    scope: DeleteScope,
) -> std::io::Result<()> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    fn remove_at(parent: impl AsFd, name: &std::ffi::OsStr) -> std::io::Result<()> {
        use rustix::fs::{openat, unlinkat, AtFlags, Dir, Mode, OFlags};
        match unlinkat(&parent, name, AtFlags::empty()) {
            Ok(()) => return Ok(()),
            Err(err) if err == rustix::io::Errno::ISDIR || err == rustix::io::Errno::PERM => {}
            Err(err) => return Err(err.into()),
        }
        let child = openat(
            &parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for entry in Dir::read_from(&child)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            if bytes.eq_ignore_ascii_case(b".git") {
                return Err(std::io::Error::other("refusing to delete Git metadata"));
            }
            remove_at(&child, std::ffi::OsStr::from_bytes(bytes))?;
        }
        unlinkat(parent, name, AtFlags::REMOVEDIR)?;
        Ok(())
    }

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = open(root, flags, Mode::empty())?;
    for name in &names[..names.len() - 1] {
        parent = openat(&parent, *name, flags, Mode::empty())?;
    }
    let leaf = names[names.len() - 1];
    match scope {
        DeleteScope::Recursive => remove_at(&parent, leaf),
        DeleteScope::LeafOnly => {
            // No directory fallback, even if a path changed after the last metadata check.
            rustix::fs::unlinkat(&parent, leaf, rustix::fs::AtFlags::empty())?;
            Ok(())
        }
    }
}

#[cfg(not(unix))]
fn delete_relative(
    _root: &Path,
    _names: &[&std::ffi::OsStr],
    _scope: DeleteScope,
) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "safe deletion is not supported on this platform",
    ))
}

/// Rejects a repository-relative path that must never reach git or the
/// filesystem: empty, absolute / drive-prefixed, lexically escaping (`..`),
/// naming the git metadata directory (any case, so a case-insensitive
/// filesystem cannot be tricked with `.GIT`) or containing NUL / control
/// characters.
pub(crate) fn validate_rel_path(path: &str) -> Result<(), CoreError> {
    if path.is_empty() {
        return Err(CoreError::Invalid(
            "an empty repository path is not allowed".into(),
        ));
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        return Err(CoreError::Invalid(format!(
            "the path contains forbidden characters: {path:?}"
        )));
    }
    let rel = Path::new(path);
    if rel.is_absolute() || path.starts_with('\\') {
        return Err(CoreError::Invalid(format!(
            "the path must be repository-relative: {path}"
        )));
    }
    for component in rel.components() {
        match component {
            Component::Normal(seg) => {
                if seg.eq_ignore_ascii_case(".git") {
                    return Err(CoreError::Invalid(format!(
                        "the git metadata directory is not accessible: {path}"
                    )));
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::Invalid(format!(
                    "the path leaves the repository: {path}"
                )));
            }
        }
    }
    Ok(())
}

/// [`validate_rel_path`] plus the pathspec guard: a leading `-` would be read
/// as an option by git invocations that do not honour (or older versions that
/// did not honour) the `--` separator.
pub(crate) fn validate_pathspec(path: &str) -> Result<(), CoreError> {
    validate_rel_path(path)?;
    if path.starts_with('-') {
        return Err(CoreError::Invalid(format!(
            "the path must not look like a git option: {path}"
        )));
    }
    Ok(())
}

/// Removes files from version control (`git rm --cached`); the files stay
/// on disk and become unversioned.
pub async fn remove_from_vcs(
    exec: &GitExecutor,
    repo: &Repository,
    paths: &[String],
) -> Result<(), CoreError> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        validate_pathspec(path)?;
    }
    let mut args: Vec<String> = vec![
        "rm".into(),
        "--cached".into(),
        "-r".into(),
        "-q".into(),
        "--ignore-unmatch".into(),
        "--".into(),
    ];
    args.extend(paths.iter().cloned());
    exec.run(Some(repo.root()), &arg_refs(&args)).await?;
    Ok(())
}

/// Adds patterns to the `.gitignore` of the repository root.
pub fn add_to_gitignore(repo: &Repository, rel_paths: &[String]) -> Result<(), CoreError> {
    let file = repo.root().join(".gitignore");
    use std::io::{Read, Write};
    for path in rel_paths {
        validate_rel_path(path)?;
    }
    if rel_paths.is_empty() {
        return Ok(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut handle = options.open(&file)?;
    if !handle.metadata()?.is_file() {
        return Err(CoreError::Invalid(
            "Expected a regular .gitignore file".into(),
        ));
    }
    let mut text = String::new();
    handle.read_to_string(&mut text)?;
    let original_len = text.len();
    let lines: HashSet<String> = text.lines().map(String::from).collect();
    let add: Vec<String> = rel_paths
        .iter()
        .map(|p| format!("/{}", p.trim_start_matches('/')))
        .filter(|p| !lines.contains(p))
        .collect();
    if add.is_empty() {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for (i, p) in add.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(p);
    }
    text.push('\n');
    handle.write_all(&text.as_bytes()[original_len..])?;
    Ok(())
}

/// Files resolved during the ongoing operation that still have
/// resolve-undo information (port of `revertableResolvedFiles`).
pub async fn revertable_resolved_files(exec: &GitExecutor, repo: &Repository) -> Vec<String> {
    let Ok(out) = exec
        .run_with(
            Some(repo.root()),
            &["ls-files", "--resolve-undo", "-z"],
            quiet_allow_failure(),
        )
        .await
    else {
        return Vec::new();
    };
    if out.exit_code != 0 {
        return Vec::new();
    }
    let unresolved: std::collections::HashSet<String> = repo
        .status()
        .conflicts
        .iter()
        .map(|c| c.path.clone())
        .collect();
    let mut paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rec in crate::exec::split_nul(&out.stdout_utf8()) {
        if let Some(tab) = rec.find('\t') {
            if tab > 0 {
                paths.insert(rec[tab + 1..].to_string());
            }
        }
    }
    paths
        .into_iter()
        .filter(|p| !unresolved.contains(p))
        .collect()
}

/// Accepts one side for conflicted files (`checkout --ours/--theirs` +
/// `add`; wholly deleted sides are `git rm`-ed instead).
pub async fn accept_side(
    exec: &GitExecutor,
    repo: &Repository,
    conflicts: &[Change],
    side: Side,
) -> Result<(), CoreError> {
    let mut del: Vec<String> = Vec::new();
    let mut take: Vec<String> = Vec::new();
    for c in conflicts {
        let xy = format!(
            "{}{}",
            c.index.as_deref().unwrap_or(""),
            c.work_tree.as_deref().unwrap_or("")
        );
        let deleted = match side {
            Side::Ours => xy == "DU" || xy == "DD",
            Side::Theirs => xy == "UD" || xy == "DD",
        };
        if deleted {
            del.push(c.path.clone());
        } else {
            take.push(c.path.clone());
        }
    }
    let targets: Vec<_> = take.iter().chain(&del).cloned().collect();
    require_file_targets(exec, repo, &targets, false).await?;
    if !take.is_empty() {
        exec.run_with(
            Some(repo.root()),
            &[
                "--literal-pathspecs",
                "checkout",
                side.as_flag(),
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            ExecOptions {
                input: Some(nul_list(&take)),
                ..ExecOptions::default()
            },
        )
        .await?;
        add_files(exec, repo, &take, true).await?;
    }
    if !del.is_empty() {
        exec.run_with(
            Some(repo.root()),
            &[
                "--literal-pathspecs",
                "rm",
                "-q",
                "-f",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            ExecOptions {
                input: Some(nul_list(&del)),
                ..ExecOptions::default()
            },
        )
        .await?;
    }
    Ok(())
}

/// Parses one `ls-tree` line: `<mode> blob <sha>\t<path>`.
fn parse_ls_blob(line: &str, expected: &str) -> Option<(String, String)> {
    let (metadata, path) = line.split_once('\t')?;
    let mut parts = metadata.splitn(3, ' ');
    let mode = parts.next()?;
    if path != expected
        || !matches!(mode, "100644" | "100755" | "120000")
        || parts.next()? != "blob"
    {
        return None;
    }
    let sha = parts.next()?;
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((mode.to_string(), sha.to_string()))
}

// ---------------------------------------------------------------- hook failures

/// Hook files Git runs before / around a commit.
const HOOK_NAMES: &[&str] = &["pre-commit", "commit-msg", "prepare-commit-msg"];

/// Lower-case fragments that name a hook (Git itself or a hook manager).
const HOOK_HINTS: &[&str] = &[
    "pre-commit",
    "commit-msg",
    "prepare-commit-msg",
    "husky",
    "lefthook",
    "lint-staged",
    "hook declined",
    "hook failed",
];

/// Lower-case fragments of failures that come from Git itself — a hook is
/// never the reason when one of these is present.
const NON_HOOK_HINTS: &[&str] = &[
    "nothing to commit",
    "merge conflict",
    "gpg failed",
    "author identity unknown",
    "unable to create",
    "index.lock",
];

/// Whether a failed commit was rejected by a Git hook (`pre-commit`,
/// `commit-msg`, `prepare-commit-msg` or a hook manager driving them).
///
/// The host shows a "Skip Hooks & Retry (--no-verify)" action only then, so
/// the check is deliberately conservative: an explicit hook name in the
/// error wins, known Git failures are excluded, and the remaining errors
/// count as hook failures only when the repository really has an active
/// executable hook.
pub fn is_hook_failure(repo_root: &Path, error_text: &str) -> bool {
    let text = error_text.to_lowercase();
    if HOOK_HINTS.iter().any(|hint| text.contains(hint)) {
        return true;
    }
    if NON_HOOK_HINTS.iter().any(|hint| text.contains(hint)) {
        return false;
    }
    has_active_hooks(repo_root)
}

/// Whether one of the commit hooks exists and is executable.
fn has_active_hooks(repo_root: &Path) -> bool {
    let hooks_dir = match hooks_path_override(repo_root) {
        Some(dir) => dir,
        None => git_dir(repo_root).join("hooks"),
    };
    HOOK_NAMES
        .iter()
        .any(|name| is_executable(&hooks_dir.join(name)))
}

/// The Git directory of `repo_root` (`.git` is a file for worktrees / submodules).
fn git_dir(repo_root: &Path) -> PathBuf {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return dot_git;
    }
    if let Ok(text) = std::fs::read_to_string(&dot_git) {
        if let Some(rest) = text.trim().strip_prefix("gitdir:") {
            let path = PathBuf::from(rest.trim());
            return if path.is_absolute() {
                path
            } else {
                repo_root.join(path)
            };
        }
    }
    dot_git
}

/// `core.hooksPath` of the repository config, resolved against the root.
fn hooks_path_override(repo_root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(git_dir(repo_root).join("config")).ok()?;
    let mut in_core = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_core = line.to_lowercase().starts_with("[core");
            continue;
        }
        if !in_core {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("hookspath") {
            continue;
        }
        let value = value.trim().trim_matches('"');
        if value.is_empty() {
            return None;
        }
        let path = PathBuf::from(value);
        return Some(if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        });
    }
    None
}

/// Whether `path` is a non-empty executable file.
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn ignore_validates_before_writing_and_preserves_existing_bytes() {
        let dir = TempDir::new("ignore-invalid");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let repo = open_repo(&exec, dir.path());
        let path = dir.path().join(".gitignore");
        fs::write(&path, "existing").unwrap();
        for bad in ["a\nb", "a\rb", "a\0b", "../a", ".GiT/config"] {
            assert!(add_to_gitignore(&repo, &["ok".into(), bad.into()]).is_err());
        }
        add_to_gitignore(&repo, &["valid".into()]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing\n/valid\n");
        fs::write(&path, [0xff]).unwrap();
        assert!(add_to_gitignore(&repo, &["x".into()]).is_err());
        assert_eq!(fs::read(&path).unwrap(), [0xff]);
        #[cfg(unix)]
        {
            let outside = TempDir::new("outside-ignore");
            let target = outside.path().join("target");
            fs::rename(&path, &target).unwrap();
            fs::write(&target, "safe").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(add_to_gitignore(&repo, &["x".into()]).is_err());
            assert_eq!(fs::read_to_string(target).unwrap(), "safe");
        }
    }

    use super::*;
    use crate::commit::testutil::{
        commit_all, find, init_repo, open_repo, out, test_executor, TempDir,
    };
    use crate::error::CoreError;
    use rebased_types::ChangeStatus;
    use std::fs;
    use std::path::Path as P;

    fn opts() -> CommitOptions {
        CommitOptions {
            run_hooks: true,
            ..CommitOptions::default()
        }
    }

    /// The status letters of one path (`git status --porcelain` line), or
    /// `None` when the path is clean.
    async fn porcelain(exec: &GitExecutor, dir: &P, path: &str) -> Option<String> {
        // Raw output (trim_end only): the leading XY space is significant.
        let text = exec
            .run(Some(dir), &["status", "--porcelain", "--", path])
            .await
            .unwrap()
            .stdout_utf8()
            .trim_end()
            .to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    #[test]
    fn commit_output_id_uses_final_valid_header_and_ignores_other_lines() {
        let earlier = "a".repeat(40);
        let final_id = "B".repeat(64);
        let output = format!(
            "[topic {earlier}] move file\n[topic {final_id}] remaining edits\n[topic too-short] note\nsummary\n"
        );
        assert_eq!(commit_output_id(&output), Some("b".repeat(64)));
        assert_eq!(commit_output_id("[topic short] note\nsummary"), None);
    }

    #[tokio::test]
    async fn commits_only_the_selected_files_including_unversioned_and_deleted() {
        // Port of `commit.test.ts` "commits only the selected files…" plus
        // the docs/PLAN.md §2.2 blocking item: a pre-existing staged file
        // and an unchecked modification must survive untouched.
        let dir = TempDir::new("commit-only");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        for (name, content) in [
            ("a.txt", "a\n"),
            ("b.txt", "b\n"),
            ("c.txt", "c\n"),
            ("s.txt", "s\n"),
        ] {
            fs::write(dir.path().join(name), content).unwrap();
        }
        commit_all(&exec, dir.path(), "init").await;

        fs::write(dir.path().join("a.txt"), "a2\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b2\n").unwrap();
        fs::remove_file(dir.path().join("c.txt")).unwrap();
        fs::write(dir.path().join("new.txt"), "n\n").unwrap();
        // A pre-existing staged modification of an unchecked file.
        fs::write(dir.path().join("s.txt"), "staged\n").unwrap();
        exec.run(Some(dir.path()), &["add", "s.txt"]).await.unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let sel = vec![
            find(&snap.changes, "a.txt").clone(),
            find(&snap.changes, "c.txt").clone(),
            find(&snap.unversioned, "new.txt").clone(),
        ];
        let committed = commit_changes(&exec, &repo, &sel, "my commit\n\nbody", &opts())
            .await
            .unwrap();
        assert_eq!(
            committed.as_deref(),
            Some(
                out(&exec, dir.path(), &["rev-parse", "HEAD"])
                    .await
                    .as_str()
            )
        );

        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%B"]).await,
            "my commit\n\nbody"
        );
        let mut changed: Vec<String> = out(
            &exec,
            dir.path(),
            &["show", "--name-status", "--format=", "HEAD"],
        )
        .await
        .lines()
        .map(str::to_string)
        .collect();
        changed.sort();
        assert_eq!(changed, vec!["A\tnew.txt", "D\tc.txt", "M\ta.txt"]);

        // The unchecked modification is still there, uncommitted.
        assert_eq!(
            porcelain(&exec, dir.path(), "b.txt").await,
            Some(" M b.txt".into())
        );
        // The pre-existing staged file is still staged, untouched.
        assert_eq!(
            porcelain(&exec, dir.path(), "s.txt").await,
            Some("M  s.txt".into())
        );
        // The checked paths are gone from the status.
        assert_eq!(porcelain(&exec, dir.path(), "a.txt").await, None);
        assert_eq!(porcelain(&exec, dir.path(), "new.txt").await, None);
        assert_eq!(porcelain(&exec, dir.path(), "c.txt").await, None);
    }

    // A path-limited commit must use worktree bytes without absorbing an
    // unchecked staged blob, even when that blob also has unstaged edits.
    #[tokio::test]
    async fn selected_special_paths_preserve_unselected_index_bytes() {
        let dir = TempDir::new("selected-special");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        for name in ["space 名.txt", "-leading.txt", "literal[1].txt", "keep.bin"] {
            fs::write(dir.path().join(name), b"base\0bytes\n").unwrap();
        }
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("keep.bin"), b"staged\0value\xff").unwrap();
        exec.run(Some(dir.path()), &["add", "--", "keep.bin"])
            .await
            .unwrap();
        fs::write(dir.path().join("keep.bin"), b"worktree\0value\xfe").unwrap();
        for name in ["space 名.txt", "-leading.txt", "literal[1].txt"] {
            fs::write(dir.path().join(name), b"chosen\0value\xff").unwrap();
        }
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let selected: Vec<_> = ["space 名.txt", "-leading.txt", "literal[1].txt"]
            .iter()
            .map(|name| find(&snap.changes, name).clone())
            .collect();
        commit_changes(&exec, &repo, &selected, "selected", &opts())
            .await
            .unwrap();
        for name in ["space 名.txt", "-leading.txt", "literal[1].txt"] {
            let output = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["show", &format!("HEAD:{name}")])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, b"chosen\0value\xff");
        }
        let index = std::process::Command::new("git")
            .current_dir(dir.path())
            .args(["show", ":keep.bin"])
            .output()
            .unwrap();
        assert!(index.status.success());
        assert_eq!(index.stdout, b"staged\0value\xff");
        assert_eq!(
            fs::read(dir.path().join("keep.bin")).unwrap(),
            b"worktree\0value\xfe"
        );
        let head = std::process::Command::new("git")
            .current_dir(dir.path())
            .args(["show", "HEAD:keep.bin"])
            .output()
            .unwrap();
        assert_eq!(head.stdout, b"base\0bytes\n");
    }

    // A rejected commit must leave both staged and unstaged bytes recoverable.
    #[cfg(unix)]
    #[tokio::test]
    async fn failing_hook_preserves_head_index_and_worktree() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("hook-preserve");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a"), b"base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        let head = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        fs::write(dir.path().join("a"), b"index\n").unwrap();
        exec.run(Some(dir.path()), &["add", "a"]).await.unwrap();
        fs::write(dir.path().join("a"), b"worktree\n").unwrap();
        let hook = dir.path().join(".git/hooks/pre-commit");
        fs::write(&hook, b"#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let selected = repo.status().changes.clone();
        assert!(commit_changes(&exec, &repo, &selected, "fails", &opts())
            .await
            .is_err());
        assert_eq!(out(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(out(&exec, dir.path(), &["show", ":a"]).await, "index");
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"worktree\n");
    }

    // Rolling back selected additions must not touch an unrelated staged blob.
    #[tokio::test]
    async fn partial_rollback_obeys_delete_added_and_preserves_other_index() {
        let dir = TempDir::new("rollback-partial");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("keep"), b"base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("keep"), b"staged\n").unwrap();
        fs::write(dir.path().join("remove"), b"remove\n").unwrap();
        fs::write(dir.path().join("retain"), b"retain\n").unwrap();
        exec.run(Some(dir.path()), &["add", "keep", "remove", "retain"])
            .await
            .unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        rollback_changes(&exec, &repo, &[find(&snap.changes, "remove").clone()], true)
            .await
            .unwrap();
        rollback_changes(
            &exec,
            &repo,
            &[find(&snap.changes, "retain").clone()],
            false,
        )
        .await
        .unwrap();
        assert!(!dir.path().join("remove").exists());
        assert_eq!(fs::read(dir.path().join("retain")).unwrap(), b"retain\n");
        assert_eq!(out(&exec, dir.path(), &["show", ":keep"]).await, "staged");
        assert_eq!(
            out(
                &exec,
                dir.path(),
                &["status", "--porcelain", "--", "retain"]
            )
            .await,
            "?? retain"
        );
    }

    #[tokio::test]
    async fn amend_message_only() {
        let dir = TempDir::new("amend-msg");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();

        let mut o = opts();
        o.amend = true;
        commit_changes(&exec, &repo, &[], "reworded", &o)
            .await
            .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "reworded"
        );
        assert_eq!(
            out(&exec, dir.path(), &["rev-list", "--count", "HEAD"]).await,
            "1"
        );
    }

    #[tokio::test]
    async fn rollback_restores_modified_deleted_and_added_files() {
        let dir = TempDir::new("rollback");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        fs::write(dir.path().join("added.txt"), "x\n").unwrap();
        exec.run(Some(dir.path()), &["add", "added.txt"])
            .await
            .unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        rollback_changes(&exec, &repo, &repo.status().changes, true)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "a\n");
        assert!(dir.path().join("b.txt").exists());
        assert!(!dir.path().join("added.txt").exists());
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");
    }

    #[tokio::test]
    async fn rollback_moves_renamed_files_back_to_the_old_path() {
        let dir = TempDir::new("rollback-rename");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        exec.run(Some(dir.path()), &["mv", "a.txt", "moved.txt"])
            .await
            .unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        rollback_changes(&exec, &repo, &repo.status().changes, true)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "a\n");
        assert!(!dir.path().join("moved.txt").exists());
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");
    }

    #[tokio::test]
    async fn extra_commit_with_file_movements_keeps_rename_history() {
        let dir = TempDir::new("move-commit");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("other.bin"), b"base\0").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("other.bin"), b"staged\0\xff").unwrap();
        exec.run(Some(dir.path()), &["add", "other.bin"])
            .await
            .unwrap();
        fs::write(dir.path().join("other.bin"), b"unstaged\0\xfe").unwrap();
        exec.run(Some(dir.path()), &["mv", "a.txt", "moved.txt"])
            .await
            .unwrap();
        fs::write(dir.path().join("moved.txt"), "a\nmore\n").unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let r = find(&snap.changes, "moved.txt");
        assert_eq!(r.status, ChangeStatus::Renamed);

        let mut o = opts();
        o.extra_move_commit = true;
        commit_changes(&exec, &repo, std::slice::from_ref(r), "edit moved", &o)
            .await
            .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["log", "--format=%s", "-2"]).await,
            "edit moved\nMove 1 file"
        );
        let name_status = out(
            &exec,
            dir.path(),
            &["show", "--name-status", "--format=", "HEAD~1"],
        )
        .await;
        assert_eq!(
            name_status.replace(|c: char| c.is_ascii_digit(), ""),
            "R\ta.txt\tmoved.txt"
        );
        // Both commit trees must preserve exact bytes across the split.
        for (rev, expected) in [
            ("HEAD~1:moved.txt", &b"a\n"[..]),
            ("HEAD:moved.txt", &b"a\nmore\n"[..]),
        ] {
            let blob = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["show", rev])
                .output()
                .unwrap();
            assert!(blob.status.success());
            assert_eq!(blob.stdout, expected);
        }
        // The move commit carries the old content at the new path
        // (`out` trims the trailing newline).
        assert_eq!(
            out(&exec, dir.path(), &["show", "HEAD~1:moved.txt"]).await,
            "a"
        );
        // Neither move nor edit commit absorbs the unrelated index entry.
        for rev in ["HEAD~1:other.bin", "HEAD:other.bin"] {
            let blob = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(["show", rev])
                .output()
                .unwrap();
            assert_eq!(blob.stdout, b"base\0");
        }
        let blob = std::process::Command::new("git")
            .current_dir(dir.path())
            .args(["show", ":other.bin"])
            .output()
            .unwrap();
        assert_eq!(blob.stdout, b"staged\0\xff");
        assert_eq!(
            fs::read(dir.path().join("other.bin")).unwrap(),
            b"unstaged\0\xfe"
        );
    }

    #[tokio::test]
    async fn merge_commit_degrades_to_the_whole_index() {
        let dir = TempDir::new("merge-commit");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        let main = out(&exec, dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).await;

        exec.run(Some(dir.path()), &["checkout", "-qb", "other"])
            .await
            .unwrap();
        fs::write(dir.path().join("a.txt"), "other\n").unwrap();
        commit_all(&exec, dir.path(), "other").await;
        exec.run(Some(dir.path()), &["checkout", "-q", &main])
            .await
            .unwrap();
        fs::write(dir.path().join("a.txt"), "mine\n").unwrap();
        commit_all(&exec, dir.path(), "mine").await;
        // The merge conflicts.
        exec.run_with(
            Some(dir.path()),
            &["merge", "other"],
            ExecOptions {
                allow_failure: true,
                ..ExecOptions::default()
            },
        )
        .await
        .unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        assert_eq!(repo.status().conflicts.len(), 1);

        // Take their side, then commit during the merge: the whole index
        // is committed and the merge commit gets two parents.
        accept_side(&exec, &repo, &repo.status().conflicts, Side::Theirs)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "other\n"
        );
        repo.refresh().await.unwrap();
        assert!(repo.status().conflicts.is_empty());
        commit_changes(&exec, &repo, &repo.status().changes, "merge", &opts())
            .await
            .unwrap();
        let parents = out(&exec, dir.path(), &["log", "-1", "--format=%P"]).await;
        assert_eq!(parents.split(' ').count(), 2);
    }

    #[tokio::test]
    async fn amend_specific_commit_rewrites_the_history() {
        let dir = TempDir::new("amend-specific");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await; // root commit
        fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        commit_all(&exec, dir.path(), "one").await;
        let target = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "second").await;

        // New work-tree content for the target commit's file.
        fs::write(dir.path().join("a.txt"), "one fixed\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let change = find(&snap.changes, "a.txt").clone();

        amend_specific_commit(
            &exec,
            &repo,
            &target,
            std::slice::from_ref(&change),
            "fix: one",
            &opts(),
        )
        .await
        .unwrap();
        repo.refresh().await.unwrap();

        // Same number of commits; the older one was rewritten in place.
        assert_eq!(
            out(&exec, dir.path(), &["rev-list", "--count", "HEAD"]).await,
            "3"
        );
        let log = out(&exec, dir.path(), &["log", "--format=%s", "-3"]).await;
        assert_eq!(log, "second\nfix: one\nbase");
        assert_eq!(
            out(&exec, dir.path(), &["show", "HEAD~1:a.txt"]).await,
            "one fixed"
        );
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");
    }

    #[tokio::test]
    async fn unmerged_index_conflict_state_and_accept_ours() {
        // Rewritten port of the `git merge-file` test scenario of
        // `commit.test.ts` (the merge-file resolver is not used in
        // production): build an unmerged index entry by hand and assert
        // the detected conflict state + a side acceptance.
        let dir = TempDir::new("unmerged");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        async fn blob(exec: &GitExecutor, dir: &P, content: &str) -> String {
            let out = exec
                .run_with(
                    Some(dir),
                    &["hash-object", "-w", "--stdin"],
                    ExecOptions {
                        input: Some(content.as_bytes().to_vec()),
                        ..ExecOptions::default()
                    },
                )
                .await
                .unwrap();
            out.stdout_utf8().trim().to_string()
        }
        let base = blob(&exec, dir.path(), "1\n2\n3\n4\n5\n6\n").await;
        let ours = blob(&exec, dir.path(), "1\n2\n3\n4\n5\nsix\n").await;
        let theirs = blob(&exec, dir.path(), "one\n2\n3\n4\n5\n6\n").await;
        let info = format!(
            "0 {}\ta.txt\n100644 {base} 1\ta.txt\n100644 {ours} 2\ta.txt\n100644 {theirs} 3\ta.txt\n",
            "0".repeat(40)
        );
        exec.run_with(
            Some(dir.path()),
            &["update-index", "--index-info"],
            ExecOptions {
                input: Some(info.into_bytes()),
                ..ExecOptions::default()
            },
        )
        .await
        .unwrap();
        fs::write(dir.path().join("a.txt"), "conflict markers\n").unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        assert_eq!(snap.conflicts.len(), 1);
        let c = &snap.conflicts[0];
        assert_eq!(c.index.as_deref(), Some("U"));
        assert_eq!(c.work_tree.as_deref(), Some("U"));
        assert_eq!(conflict_kind("UU"), ConflictKind::BothModified);
        assert_eq!(conflict_kind("DD"), ConflictKind::BothDeleted);
        assert_eq!(conflict_kind("AU"), ConflictKind::AddedByYou);
        assert_eq!(conflict_kind("UA"), ConflictKind::AddedByThem);

        // Taking "ours" writes stage 2 and resolves the conflict.
        accept_side(&exec, &repo, &snap.conflicts, Side::Ours)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "1\n2\n3\n4\n5\nsix\n"
        );
        repo.refresh().await.unwrap();
        assert!(repo.status().conflicts.is_empty());
    }

    #[tokio::test]
    async fn last_commit_message_and_amend_candidates() {
        let dir = TempDir::new("last-msg");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "first\n\nbody").await;
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "second").await;

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        assert_eq!(
            last_commit_message(&exec, &repo, None).await.unwrap(),
            "second"
        );
        let first = out(&exec, dir.path(), &["rev-parse", "HEAD~1"]).await;
        assert_eq!(
            last_commit_message(&exec, &repo, Some(&first))
                .await
                .unwrap(),
            "first\n\nbody"
        );
        assert!(last_commit_message(&exec, &repo, Some("deadbeef"))
            .await
            .is_err());

        let candidates = amend_candidates(&exec, &repo).await.unwrap();
        assert_eq!(candidates.len(), 1, "historical root has no parent");
        assert_eq!(candidates[0].subject, "second");
        assert_eq!(candidates[0].author, "Test");
        assert!(candidates[0].date > 0);
        assert_eq!(candidates[0].root, dir.path().to_string_lossy());
    }

    #[tokio::test]
    async fn add_to_gitignore_and_remove_from_vcs() {
        let dir = TempDir::new("ignore");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("build.artifact"), "x\n").unwrap();
        fs::write(dir.path().join("sub"), b"").ok(); // placeholder
        let _ = fs::remove_file(dir.path().join("sub"));

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        assert_eq!(repo.status().unversioned.len(), 1);

        add_to_gitignore(&repo, &["build.artifact".to_string()]).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
            "/build.artifact\n"
        );
        repo.refresh().await.unwrap();
        // build.artifact is gone from the untracked list (the fresh
        // .gitignore itself is untracked now).
        assert!(!repo
            .status()
            .unversioned
            .iter()
            .any(|c| c.path == "build.artifact"));
        // Adding it twice does not duplicate the entry.
        add_to_gitignore(&repo, &["build.artifact".to_string()]).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
            "/build.artifact\n"
        );

        // Remove from VCS: the file stays on disk, unversioned again.
        remove_from_vcs(&exec, &repo, &["a.txt".to_string()])
            .await
            .unwrap();
        repo.refresh().await.unwrap();
        assert!(dir.path().join("a.txt").exists());
        let snap = repo.status();
        assert!(snap.unversioned.iter().any(|c| c.path == "a.txt"));
    }

    #[tokio::test]
    async fn commit_options_flags_reach_git() {
        let dir = TempDir::new("flags");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let repo = open_repo(&exec, dir.path());
        fs::write(dir.path().join("a.txt"), "a2\n").unwrap();
        repo.refresh().await.unwrap();
        let change = find(&repo.status().changes, "a.txt").clone();
        let mut o = opts();
        o.author = Some("Over Rider <over@example.com>".into());
        o.sign_off = true;
        o.run_hooks = false; // --no-verify: no hooks exist, still accepted
        commit_changes(&exec, &repo, std::slice::from_ref(&change), "by other", &o)
            .await
            .unwrap();
        let body = out(&exec, dir.path(), &["log", "-1", "--format=%an <%ae>:%B"]).await;
        assert_eq!(
            body,
            "Over Rider <over@example.com>:by other\n\nSigned-off-by: Test <test@example.com>"
        );
    }

    #[tokio::test]
    async fn empty_commit_path_is_allowed_when_explicit() {
        let dir = TempDir::new("empty");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());

        // No changes, no amend: --allow-empty keeps the flow going.
        commit_changes(&exec, &repo, &[], "empty marker", &opts())
            .await
            .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "empty marker"
        );
        assert_eq!(
            out(&exec, dir.path(), &["rev-list", "--count", "HEAD"]).await,
            "2"
        );
    }

    #[tokio::test]
    async fn commit_failure_surfaces_as_git_error() {
        let dir = TempDir::new("fail");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());

        // A bogus author is rejected by git.
        let mut o = opts();
        o.author = Some("not an author".into());
        let err = commit_changes(&exec, &repo, &[], "msg", &o).await;
        assert!(matches!(err, Err(CoreError::Git(_))));
    }

    /// A hook named in the error is a hook failure, even without hooks on disk.
    #[test]
    fn hook_names_in_the_error_are_hook_failures() {
        let dir = TempDir::new("hook-hints");
        let root = dir.path();
        assert!(is_hook_failure(root, "pre-commit hook declined the commit"));
        assert!(is_hook_failure(root, ".git/hooks/commit-msg exited with 1"));
        assert!(is_hook_failure(root, "PRE-COMMIT: lint failed"));
        assert!(is_hook_failure(root, "husky - pre-push hook failed"));
        assert!(is_hook_failure(root, "lefthook: exit status 1"));
        assert!(is_hook_failure(root, "lint-staged finished with errors"));
        assert!(is_hook_failure(
            root,
            "Prepare-Commit-Msg hook exited with 1"
        ));
    }

    /// Failures of git itself are never blamed on a hook.
    #[test]
    fn git_failures_are_not_hook_failures() {
        let dir = TempDir::new("hook-git-errors");
        let root = dir.path();
        assert!(!is_hook_failure(root, "Author identity unknown"));
        assert!(!is_hook_failure(root, "fatal: gpg failed to sign the data"));
        assert!(!is_hook_failure(
            root,
            "nothing to commit, working tree clean"
        ));
        assert!(!is_hook_failure(root, "unable to create '.git/index.lock'"));
        // No hooks on disk and no hook name: not a hook failure.
        assert!(!is_hook_failure(root, "git commit failed with exit code 1"));
    }

    /// An executable `pre-commit` hook (or a `core.hooksPath` one) makes a
    /// silent failure a hook failure.
    #[test]
    fn active_hooks_turn_a_silent_failure_into_a_hook_failure() {
        let dir = TempDir::new("hook-active");
        let root = dir.path();
        fs::create_dir_all(root.join(".git/hooks")).unwrap();
        assert!(!is_hook_failure(root, "git commit failed with exit code 1"));

        let hook = root.join(".git/hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        // Not executable yet: git ignores it.
        assert!(!is_hook_failure(root, "git commit failed with exit code 1"));

        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_hook_failure(root, "git commit failed with exit code 1"));
        // Git's own errors stay non-hook even with the hook in place.
        assert!(!is_hook_failure(
            root,
            "nothing to commit, working tree clean"
        ));

        // `core.hooksPath` points elsewhere: the repository hooks no longer run.
        std::fs::write(root.join(".git/config"), "[core]\n\thooksPath = my-hooks\n").unwrap();
        assert!(!is_hook_failure(root, "git commit failed with exit code 1"));
        fs::create_dir_all(root.join("my-hooks")).unwrap();
        let custom = root.join("my-hooks/commit-msg");
        fs::write(&custom, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&custom, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_hook_failure(root, "git commit failed with exit code 1"));
    }

    /// Deleting a symlink unlinks the link itself: a link to a directory
    /// outside the repository must never wipe its target recursively.
    #[tokio::test]
    async fn delete_paths_unlinks_symlinks_without_following_them() {
        let exec = test_executor();
        let parent = TempDir::new("del-symlink-parent");
        let dir = parent.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        init_repo(&exec, &dir).await;

        let outside = parent.path().join("outside");
        fs::create_dir_all(outside.join("nested")).unwrap();
        fs::write(outside.join("nested/keep.txt"), "keep\n").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        // A real directory is still removed recursively.
        fs::create_dir_all(dir.join("real/nested")).unwrap();
        fs::write(dir.join("real/nested/a.txt"), "a\n").unwrap();

        let repo = open_repo(&exec, &dir);
        assert!(delete_files_only(&repo, &["real".to_string()]).is_err());
        assert_eq!(fs::read(dir.join("real/nested/a.txt")).unwrap(), b"a\n");
        delete_paths(&repo, &["link".to_string(), "real".to_string()]).unwrap();

        assert!(!dir.join("link").exists(), "the link itself is unlinked");
        assert!(outside.join("nested/keep.txt").exists(), "target intact");
        assert!(outside.is_dir(), "the target directory is untouched");
        assert!(!dir.join("real").exists(), "a real directory is removed");
    }

    /// `delete_paths` never acts on a path that escapes the repository or
    /// names its metadata directory.
    #[tokio::test]
    async fn delete_paths_skips_unsafe_paths() {
        let exec = test_executor();
        let parent = TempDir::new("del-unsafe-parent");
        let dir = parent.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        init_repo(&exec, &dir).await;
        fs::write(parent.path().join("outside.txt"), "outside\n").unwrap();
        fs::write(dir.join("a.txt"), "a\n").unwrap();

        let repo = open_repo(&exec, &dir);
        assert!(delete_paths(
            &repo,
            &[
                "../outside.txt".to_string(),
                ".git/config".to_string(),
                ".GIT/config".to_string(),
                "/etc/hosts-does-not-matter".to_string(),
            ],
        )
        .is_err());

        assert!(parent.path().join("outside.txt").exists());
        assert!(dir.join("a.txt").exists());
        assert!(dir.join(".git/config").exists());
    }

    #[tokio::test]
    async fn delete_paths_rejects_root_and_symlink_parents() {
        let exec = test_executor();
        let parent = TempDir::new("del-parent-links");
        let dir = parent.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        init_repo(&exec, &dir).await;
        let outside = parent.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("sentinel"), "keep").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("outside-link")).unwrap();
        std::os::unix::fs::symlink(dir.join(".git"), dir.join("metadata-link")).unwrap();
        let repo = open_repo(&exec, &dir);
        for path in [
            "outside-link/sentinel",
            "metadata-link/config",
            "outside-link/.",
            "outside-link/./",
            "metadata-link/.",
            "metadata-link/./",
            ".",
            "./",
        ] {
            assert!(delete_paths(&repo, &[path.to_owned()]).is_err(), "{path}");
        }
        assert_eq!(
            fs::read_to_string(outside.join("sentinel")).unwrap(),
            "keep"
        );
        assert!(dir.join(".git/config").exists());
        fs::write(dir.join("ordinary"), "x").unwrap();
        delete_paths(&repo, &["ordinary".into(), "outside-link".into()]).unwrap();
        assert!(!dir.join("ordinary").exists());
        assert!(outside.join("sentinel").exists());
    }

    #[tokio::test]
    async fn delete_paths_reports_each_failure_and_continues() {
        let exec = test_executor();
        let dir = TempDir::new("delete-errors");
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("ordinary"), "x").unwrap();
        let repo = open_repo(&exec, dir.path());
        let err = delete_paths(
            &repo,
            &["missing-a".into(), "ordinary".into(), "missing-b".into()],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("missing-a"));
        assert!(err.contains("missing-b"));
        assert!(!dir.path().join("ordinary").exists());
    }

    /// `remove_from_vcs` rejects escaping, metadata and option-like pathspecs
    /// before git ever runs; a normal path still works.
    #[tokio::test]
    async fn remove_from_vcs_rejects_unsafe_paths() {
        let dir = TempDir::new("rm-unsafe");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());

        for bad in [
            "",
            "../a.txt",
            ".git/config",
            ".GIT/config",
            "/tmp/a.txt",
            "-rf",
            "a\0.txt",
            "a\u{1}b",
        ] {
            let err = remove_from_vcs(&exec, &repo, &[bad.to_string()])
                .await
                .expect_err(bad);
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
        }

        remove_from_vcs(&exec, &repo, &["a.txt".to_string()])
            .await
            .unwrap();
        assert!(!out(&exec, dir.path(), &["ls-files", "a.txt"])
            .await
            .contains("a.txt"));
        assert!(dir.path().join("a.txt").exists());
    }
}
