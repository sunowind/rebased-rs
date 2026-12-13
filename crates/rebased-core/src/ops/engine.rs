//! Conflict-aware git operation engine (port of the reference
//! `src/features/ops/engine.ts`, minus the UI-dependent parts).
//!
//! Everything here is headless: operations that may stop with conflicts
//! return a structured [`OperationOutcome`] instead of showing a dialog,
//! and the "Smart Checkout / Smart Merge" flow saves and restores local
//! changes through the [`ChangesSaver`] abstraction (stash-based by
//! default, shelve via the host-provided [`update::ShelfBackend`]).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use rebased_types::merge::TitlePart;
use rebased_types::ops::ConflictContext;
use rebased_types::{OngoingOperation, Ref, RefType};
use tokio::sync::watch;

use crate::error::{CoreError, GitError};
use crate::exec::{ExecOptions, GitExecutor, GitOutput};
use crate::repo::parse_for_each_ref;

/// A boxed future (async-trait emulation without extra dependencies).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Environment for non-interactive git: never open an editor.
pub fn non_interactive_env() -> HashMap<String, String> {
    HashMap::from([
        ("GIT_EDITOR".to_string(), ":".to_string()),
        ("GIT_MERGE_AUTOEDIT".to_string(), "no".to_string()),
        ("GIT_SEQUENCE_EDITOR".to_string(), ":".to_string()),
    ])
}

/// A merge, rebase or Smart save can replace ignored files without Git
/// reporting a conflict. Checking only status, or only the final tree,
/// misses paths installed by intermediate commits during replay.
pub async fn ensure_no_ignored_files(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    reject_other_files(
        exec,
        root,
        &["--ignored", "--exclude-standard"],
        "ignored files",
    )
    .await
}

/// A tracked-only autostash can restore an older .gitignore. Check all
/// untracked paths, including those *not* currently ignored, before saving.
pub async fn ensure_no_untracked_files(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    reject_other_files(exec, root, &[], "untracked or ignored files").await
}

async fn reject_other_files(
    exec: &GitExecutor,
    root: &Path,
    filters: &[&str],
    kind: &str,
) -> Result<(), CoreError> {
    let mut args = vec!["--no-optional-locks", "ls-files", "--others", "-z"];
    args.extend_from_slice(filters);
    let others = exec
        .run_with(
            Some(root),
            &args,
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    if !others.stdout.is_empty() {
        return Err(CoreError::Other(format!(
            "Git may overwrite {kind}. Back them up and move them out of the worktree before retrying."
        )));
    }
    Ok(())
}

/// Extra options of one conflict-aware git invocation.
#[derive(Default, Clone)]
pub struct RunOptions {
    /// Extra environment overrides applied last (usually merged over
    /// [`non_interactive_env`]).
    pub env: HashMap<String, String>,
    /// Cancellation token; when it flips the child is killed.
    pub cancel: Option<watch::Receiver<bool>>,
}

/// Result of an operation that may stop with conflicts (port of
/// `OperationOutcome`).
#[derive(Debug, Clone)]
pub enum OperationOutcome {
    Success {
        output: String,
    },
    /// The operation stopped with conflicts in `files`.
    Conflicts {
        output: String,
        files: Vec<String>,
        /// The operation stopped mid-way, so the changes saved by a smart
        /// operation were not restored (kept in the stash / shelf).
        saved_changes_kept: bool,
    },
    /// Local changes (or untracked files) would be overwritten.
    LocalChanges {
        output: String,
        files: Vec<String>,
        untracked: bool,
    },
    /// A rebase stopped at an `edit` entry.
    Stopped {
        output: String,
    },
    Error {
        output: String,
        error: GitError,
    },
}

impl OperationOutcome {
    pub fn success() -> OperationOutcome {
        OperationOutcome::Success {
            output: String::new(),
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, OperationOutcome::Success { .. })
    }

    pub fn output(&self) -> &str {
        match self {
            OperationOutcome::Success { output }
            | OperationOutcome::Conflicts { output, .. }
            | OperationOutcome::LocalChanges { output, .. }
            | OperationOutcome::Stopped { output }
            | OperationOutcome::Error { output, .. } => output,
        }
    }
}

/// Quiet `allow_failure` exec options.
fn allow_opts(opts: &RunOptions) -> ExecOptions {
    ExecOptions {
        allow_failure: true,
        quiet: false,
        env: opts.env.clone(),
        cancel: opts.cancel.clone(),
        ..ExecOptions::default()
    }
}

fn quiet_allow_opts() -> ExecOptions {
    ExecOptions {
        allow_failure: true,
        quiet: true,
        ..ExecOptions::default()
    }
}

async fn run_args(
    exec: &GitExecutor,
    root: &Path,
    args: &[&str],
    opts: &RunOptions,
) -> Result<GitOutput, CoreError> {
    exec.run_with(Some(root), args, allow_opts(opts)).await
}

/// Detects an in-progress merge / rebase / cherry-pick / revert / bisect /
/// am from the marker files of the git dir (same rules as
/// `Repository::detect_operation`).
pub async fn detect_operation(exec: &GitExecutor, root: &Path) -> OngoingOperation {
    let git_dir = match exec
        .run_with(
            Some(root),
            &["rev-parse", "--absolute-git-dir"],
            quiet_allow_opts(),
        )
        .await
    {
        Ok(out) if out.exit_code == 0 => PathBuf::from(out.stdout_utf8().trim()),
        _ => return OngoingOperation::None,
    };
    let has = |rel: &str| git_dir.join(rel).exists();
    if has("rebase-merge") || has("rebase-apply/rebasing") {
        OngoingOperation::Rebase
    } else if has("rebase-apply/applying") {
        OngoingOperation::Am
    } else if has("MERGE_HEAD") {
        OngoingOperation::Merge
    } else if has("CHERRY_PICK_HEAD") {
        OngoingOperation::CherryPick
    } else if has("REVERT_HEAD") {
        OngoingOperation::Revert
    } else if has("BISECT_LOG") {
        OngoingOperation::Bisect
    } else {
        OngoingOperation::None
    }
}

/// Conflicted (unmerged) files of the repository.
pub async fn conflicted_files(exec: &GitExecutor, root: &Path) -> Vec<String> {
    let out = exec
        .run_with(
            Some(root),
            &["diff", "--name-only", "--diff-filter=U", "-z"],
            quiet_allow_opts(),
        )
        .await;
    match out {
        Ok(o) if o.exit_code == 0 => o
            .stdout_utf8()
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Parses the "Your local changes to the following files would be
/// overwritten by …" / "The following untracked working tree files would be
/// overwritten/removed by …" lists of a git error (hand-rolled port of the
/// reference regex).
pub fn parse_overwritten_files(stderr: &str) -> Option<(Vec<String>, bool)> {
    const TRACKED: &str = "Your local changes to the following files would be overwritten by ";
    const UNTRACKED_OVERWRITTEN: &str =
        "The following untracked working tree files would be overwritten by ";
    const UNTRACKED_REMOVED: &str =
        "The following untracked working tree files would be removed by ";
    for (prefix, untracked) in [
        (TRACKED, false),
        (UNTRACKED_OVERWRITTEN, true),
        (UNTRACKED_REMOVED, true),
    ] {
        if let Some(start) = stderr.find(prefix) {
            let after = &stderr[start + prefix.len()..];
            // Skip the reason up to the colon that ends the sentence.
            if let Some(colon) = after.find(':') {
                if !after[..colon].contains('\n') {
                    let mut files = Vec::new();
                    let mut started = false;
                    for line in after[colon + 1..].split('\n') {
                        match line.strip_prefix('\t').or_else(|| line.strip_prefix("  ")) {
                            Some(file) => {
                                started = true;
                                files.push(file.trim().to_string());
                            }
                            None if started || !line.is_empty() => break,
                            None => {}
                        }
                    }
                    if !files.is_empty() {
                        return Some((files, untracked));
                    }
                }
            }
        }
    }
    None
}

fn contains_any_ci(haystack: &str, needles: &[&str]) -> bool {
    let lower = haystack.to_lowercase();
    needles.iter().any(|n| lower.contains(n))
}

/// Runs an operation that may stop with conflicts (merge, rebase,
/// cherry-pick, revert, pull, stash pop) and classifies the result.
pub async fn run_conflict_aware(
    exec: &GitExecutor,
    root: &Path,
    args: &[&str],
    opts: &RunOptions,
) -> Result<OperationOutcome, CoreError> {
    let mut env = non_interactive_env();
    env.extend(opts.env.clone());
    let run_opts = RunOptions {
        env,
        ..RunOptions::default()
    };
    let r = run_args(exec, root, args, &run_opts).await?;
    let output = format!("{}\n{}", r.stdout_utf8(), r.stderr);
    let output = output.trim().to_string();
    if r.exit_code == 0 {
        // A scoped `git -c key=value pull` can pause for editing too.
        let mut command = args;
        while let ["-c", _, rest @ ..] = command {
            command = rest;
        }
        if matches!(command.first(), Some(&"rebase" | &"pull"))
            && detect_operation(exec, root).await == OngoingOperation::Rebase
        {
            return Ok(OperationOutcome::Stopped { output });
        }
        return Ok(OperationOutcome::Success { output });
    }
    if let Some((files, untracked)) = parse_overwritten_files(&r.stderr) {
        return Ok(OperationOutcome::LocalChanges {
            output,
            files,
            untracked,
        });
    }
    let files = conflicted_files(exec, root).await;
    if !files.is_empty()
        || contains_any_ci(
            &output,
            &[
                "CONFLICT",
                "Merge conflict",
                "could not apply",
                "after resolving the conflicts",
            ],
        )
    {
        return Ok(OperationOutcome::Conflicts {
            output,
            files,
            saved_changes_kept: false,
        });
    }
    if detect_operation(exec, root).await == OngoingOperation::Rebase
        && output.contains("Stopped at")
    {
        return Ok(OperationOutcome::Stopped { output });
    }
    let message = {
        let stderr = r.stderr.trim();
        let stdout = r.stdout_utf8();
        let stdout = stdout.trim();
        if !stderr.is_empty() {
            stderr.to_string()
        } else if !stdout.is_empty() {
            stdout.to_string()
        } else {
            format!("git {} failed", args.first().copied().unwrap_or(""))
        }
    };
    Ok(OperationOutcome::Error {
        output,
        error: GitError {
            repo_root: Some(root.to_string_lossy().into_owned()),
            args: args.iter().map(|s| s.to_string()).collect(),
            exit_code: Some(r.exit_code),
            stdout: r.stdout_utf8(),
            stderr: r.stderr,
            message,
        },
    })
}

// ------------------------------------------------------------------ refs helpers

/// The `for-each-ref` format of the reference repository walk.
const REF_FORMAT: &str = "%(refname)%00%(objectname)%00%(*objectname)%00%(upstream:short)\
%00%(upstream:track,nobracket)%00%(committerdate:unix)%00%(HEAD)%00%(creatordate:unix)";

/// All branches / remote branches / tags of the repository, parsed like
/// `Repository::load_refs` (favorites marked).
pub async fn list_refs(
    exec: &GitExecutor,
    root: &Path,
    favorites: &HashSet<String>,
) -> Result<Vec<Ref>, CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &[
                "for-each-ref",
                &format!("--format={REF_FORMAT}"),
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
            quiet_allow_opts(),
        )
        .await?;
    Ok(parse_for_each_ref(favorites, &out.stdout_utf8()))
}

/// Full hash of `rev`, or `None` when it does not resolve to a commit.
pub async fn rev_parse(exec: &GitExecutor, root: &Path, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let out = exec
        .run_with(
            Some(root),
            &["rev-parse", "--verify", "-q", &spec],
            quiet_allow_opts(),
        )
        .await
        .ok()?;
    if out.exit_code == 0 {
        Some(out.stdout_utf8().trim().to_string())
    } else {
        None
    }
}

/// Commit count of a `git rev-list --count` range (0 on failure).
pub async fn count_commits(exec: &GitExecutor, root: &Path, range: &str) -> u32 {
    let out = exec
        .run_with(
            Some(root),
            &["rev-list", "--count", range],
            quiet_allow_opts(),
        )
        .await;
    match out {
        Ok(o) if o.exit_code == 0 => o.stdout_utf8().trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// True when `a` is an ancestor of `b`.
pub async fn is_ancestor(exec: &GitExecutor, root: &Path, a: &str, b: &str) -> bool {
    let out = exec
        .run_with(
            Some(root),
            &["merge-base", "--is-ancestor", a, b],
            quiet_allow_opts(),
        )
        .await;
    matches!(out, Ok(o) if o.exit_code == 0)
}

/// Local branch name without refs/heads/. Git --short adds heads/ on tag collisions.
pub async fn current_branch(exec: &GitExecutor, root: &Path) -> Option<String> {
    let out = exec
        .run_with(
            Some(root),
            &["symbolic-ref", "-q", "HEAD"],
            quiet_allow_opts(),
        )
        .await
        .ok()?;
    if out.exit_code == 0 {
        out.stdout_utf8()
            .trim_end()
            .strip_prefix("refs/heads/")
            .map(str::to_owned)
    } else {
        None
    }
}

/// One `git config` value of the repository.
pub async fn get_config(exec: &GitExecutor, root: &Path, key: &str) -> Option<String> {
    let out = exec
        .run_with(Some(root), &["config", "--get", key], quiet_allow_opts())
        .await
        .ok()?;
    if out.exit_code == 0 {
        Some(out.stdout_utf8().trim().to_string())
    } else {
        None
    }
}

// ------------------------------------------------------------------ name validation

/// git check-ref-format rules, port of `isValidBranchName`.
pub fn is_valid_branch_name(name: &str) -> Option<String> {
    if name.trim().is_empty() {
        return Some("Specify name for the new branch".into());
    }
    if name == "HEAD" {
        return Some("HEAD is a reserved keyword".into());
    }
    let bad_char = |c: char| {
        matches!(c, '\0'..=' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\') || (c as u32) == 0x7f
    };
    if name.starts_with('/')
        || name.starts_with('-')
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name.ends_with('.')
        || name == "@"
        || name.split('/').any(|c| c.starts_with('.'))
        || name.chars().any(bad_char)
    {
        return Some(format!("Branch name {name} is not valid"));
    }
    None
}

/// Validates a new branch name against the existing refs, like
/// GitNewBranchDialog (port of `validateNewBranch`).
pub fn validate_new_branch(refs: &[Ref], name: &str, overwrite: bool) -> Result<(), String> {
    if let Some(err) = is_valid_branch_name(name) {
        return Err(err);
    }
    let locals: Vec<&Ref> = refs
        .iter()
        .filter(|r| r.ref_type == RefType::Local)
        .collect();
    if !overwrite && locals.iter().any(|r| r.name == name) {
        return Err(format!("Branch name {name} already exists"));
    }
    if refs
        .iter()
        .any(|r| r.ref_type == RefType::Remote && r.name == name)
    {
        return Err(format!(
            "Branch name {name} conflicts with remote branch with the same name"
        ));
    }
    let dir_prefix = format!("{name}/");
    if locals.iter().any(|r| r.name.starts_with(&dir_prefix)) {
        return Err(format!(
            "Branch name {name} conflicts with local branch directory with the same name"
        ));
    }
    let local_prefix: Vec<&Ref> = locals
        .iter()
        .copied()
        .filter(|r| name.starts_with(&format!("{}/", r.name)))
        .collect();
    if !local_prefix.is_empty() {
        return Err(format!(
            "Branch name {name} conflicts with local branch with the same name"
        ));
    }
    Ok(())
}

// ------------------------------------------------------------------ checkout

/// Options of a `git checkout` (port of the reference `checkout` options).
#[derive(Default, Clone)]
pub struct CheckoutSpec {
    pub force: bool,
    pub new_branch: Option<String>,
    pub overwrite: bool,
    /// `None`: git's default; `Some(false)`: `--no-track`.
    pub track: Option<bool>,
    pub ignore_other_worktrees: bool,
}

/// `git checkout` with conflict classification.
pub async fn checkout(
    exec: &GitExecutor,
    root: &Path,
    ref_name: &str,
    spec: &CheckoutSpec,
    opts: &RunOptions,
) -> Result<OperationOutcome, CoreError> {
    let mut args: Vec<String> = vec!["checkout".into()];
    if spec.force {
        args.push("--force".into());
    } else {
        // Checkout otherwise overwrites ignored files, and even Smart's
        // --include-untracked checkpoint does not contain those bytes.
        args.push("--no-overwrite-ignore".into());
    }
    if spec.ignore_other_worktrees {
        args.push("--ignore-other-worktrees".into());
    }
    if let Some(branch) = &spec.new_branch {
        args.push(if spec.overwrite {
            "-B".into()
        } else {
            "-b".into()
        });
        args.push(branch.clone());
    }
    if spec.track == Some(false) {
        args.push("--no-track".into());
    }
    args.push(ref_name.to_string());
    args.push("--".into());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_conflict_aware(exec, root, &arg_refs, opts).await
}

// ------------------------------------------------------------------ preserving local changes

/// Does the work tree have tracked changes (or untracked ones when asked)?
pub async fn has_local_changes(exec: &GitExecutor, root: &Path, include_untracked: bool) -> bool {
    let mode = if include_untracked { "normal" } else { "no" };
    let spec = format!("--untracked-files={mode}");
    let out = exec
        .run_with(
            Some(root),
            &["status", "--porcelain", &spec],
            quiet_allow_opts(),
        )
        .await;
    match out {
        Ok(o) => !o.stdout_utf8().trim().is_empty(),
        Err(_) => true,
    }
}

/// How a [`ChangesSaver`] persists the changes ("stash" or "shelve").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaverMethod {
    Stash,
    Shelve,
}

impl SaverMethod {
    pub fn name(self) -> &'static str {
        match self {
            SaverMethod::Stash => "stash",
            SaverMethod::Shelve => "shelve",
        }
    }
}

/// Saves and restores local changes around an operation, like IntelliJ's
/// GitPreservingProcess with the "Clean working tree using Stash / Shelve"
/// setting. `save` returns `false` when there was nothing to save.
pub trait ChangesSaver: Send {
    fn method(&self) -> SaverMethod;
    fn recovery_label(&self) -> String {
        self.method().name().to_string()
    }
    fn save<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<bool, CoreError>>;
    /// Restores the saved changes; `Conflicts` leaves them partly applied
    /// (the stash / shelf entry is kept).
    fn restore<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
    ) -> BoxFuture<'a, Result<OperationOutcome, CoreError>>;
}

/// Restore by immutable OID and retain the recovery entry. Git's stash drop
/// requires a mutable ordinal, even if a list just before it matched.
pub struct StashSaver {
    include_untracked: bool,
    hash: Option<String>,
}

impl StashSaver {
    pub fn new(include_untracked: bool) -> StashSaver {
        StashSaver {
            include_untracked,
            hash: None,
        }
    }
}

/// Never infer ownership from the top of the stack. A concurrent push can
/// already occupy that position when our stash push returns.
async fn unique_checkpoint(
    exec: &GitExecutor,
    root: &Path,
    identity: &str,
    selected: impl Fn(&str, &str) -> bool,
) -> Result<String, CoreError> {
    let failure = |why: &str| {
        CoreError::Other(format!(
            "Cannot verify recovery stash {identity}: {why}. No restore attempted; \
             inspect Stash and the working tree before continuing."
        ))
    };
    let options = ExecOptions {
        quiet: true,
        env: HashMap::from([("GIT_NO_REPLACE_OBJECTS".into(), "1".into())]),
        ..Default::default()
    };
    let list = exec
        .run_with(
            Some(root),
            &["stash", "list", "--no-notes", "--format=%H%x09%s"],
            options,
        )
        .await
        .map_err(|e| failure(&e.to_string()))?
        .stdout_utf8();
    let mut matches = list.lines().filter_map(|line| {
        let (hash, subject) = line.split_once('\t')?;
        selected(hash, subject).then_some(hash)
    });
    let hash = matches.next().ok_or_else(|| failure("not found"))?;
    if matches.next().is_some()
        || !matches!(hash.len(), 40 | 64)
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(failure("ambiguous or invalid identity"));
    }
    Ok(hash.to_string())
}

impl ChangesSaver for StashSaver {
    fn method(&self) -> SaverMethod {
        SaverMethod::Stash
    }

    fn recovery_label(&self) -> String {
        format!("stash {}", self.hash.as_deref().unwrap_or("(unknown)"))
    }

    fn save<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<bool, CoreError>> {
        Box::pin(async move {
            use std::hash::{BuildHasher, RandomState};
            self.hash = None;
            let token = RandomState::new().hash_one(reason);
            let msg =
                format!("Uncommitted changes before {reason} [Rebased recovery {token:016x}]");
            let mut args: Vec<String> = vec!["stash".into(), "push".into()];
            if self.include_untracked {
                args.push("--include-untracked".into());
            }
            args.push("-m".into());
            args.push(msg.clone());
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let r = run_args(exec, root, &arg_refs, &RunOptions::default()).await?;
            if r.exit_code != 0 {
                return Err(CoreError::from(GitError {
                    repo_root: Some(root.to_string_lossy().into_owned()),
                    args,
                    exit_code: Some(r.exit_code),
                    stdout: r.stdout_utf8(),
                    stderr: r.stderr.clone(),
                    message: if r.stderr.trim().is_empty() {
                        "Could not stash local changes".to_string()
                    } else {
                        r.stderr.trim().to_string()
                    },
                }));
            }
            if r.stdout_utf8().trim() == "No local changes to save" {
                return Ok(false);
            }
            self.hash = Some(
                unique_checkpoint(exec, root, &msg, |_, subject| subject.ends_with(&msg)).await?,
            );
            Ok(true)
        })
    }

    fn restore<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
    ) -> BoxFuture<'a, Result<OperationOutcome, CoreError>> {
        Box::pin(async move {
            let hash = self.hash.as_deref().ok_or_else(|| {
                CoreError::Invalid("No saved stash identity; no restore attempted".into())
            })?;
            unique_checkpoint(exec, root, hash, |oid, _| oid == hash).await?;
            // One attempt only. Even a non-zero exit may have written files.
            let hash = self.hash.take().expect("verified above");
            let opts = RunOptions {
                env: HashMap::from([("GIT_NO_REPLACE_OBJECTS".into(), "1".into())]),
                ..Default::default()
            };
            let failure = |reason: &str| {
                CoreError::Other(format!(
                    "Could not fully restore stash {hash}. No automatic drop or retry; \
                     inspect the index and working tree before recovery. {reason}"
                ))
            };
            match run_conflict_aware(exec, root, &["stash", "apply", "--index", &hash], &opts)
                .await
                .map_err(|err| failure(&err.to_string()))?
            {
                OperationOutcome::Success { .. } => {
                    let output = format!(
                        "Local changes restored. Recovery stash {hash} retained; \
                         verify the changes before using Drop. Do not apply it again."
                    );
                    exec.console_note(root, &output);
                    Ok(OperationOutcome::Success { output })
                }
                OperationOutcome::Conflicts { output, files, .. } => {
                    Ok(OperationOutcome::Conflicts {
                        output: failure(&output).to_string(),
                        files,
                        saved_changes_kept: true,
                    })
                }
                other => Err(failure(other.output())),
            }
        })
    }
}

/// How to proceed when an operation is blocked by local changes (the host
/// shows the "Smart Checkout / Force / Don't" dialog; the pure backend takes
/// the decision as a parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartPolicy {
    /// Return the [`OperationOutcome::LocalChanges`] result.
    Fail,
    /// Re-run the operation with `--force`.
    Force,
    /// Smart operation: save the changes, run, restore (default).
    Smart,
}

/// Runs an operation that git may refuse because of local changes, applying
/// the policy (port of `withSmartOperation`): the first attempt always runs
/// without `--force`; `run(force)` is invoked once more on `Force`.
pub async fn with_smart_operation<F, Fut>(
    exec: &GitExecutor,
    root: &Path,
    policy: SmartPolicy,
    mut run: F,
    saver: &mut dyn ChangesSaver,
) -> Result<OperationOutcome, CoreError>
where
    F: FnMut(bool) -> Fut,
    Fut: Future<Output = Result<OperationOutcome, CoreError>>,
{
    let first = run(false).await?;
    if !matches!(first, OperationOutcome::LocalChanges { .. }) {
        return Ok(first);
    }
    match policy {
        SmartPolicy::Fail => Ok(first),
        SmartPolicy::Force => run(true).await,
        SmartPolicy::Smart => smart_operation(exec, root, || run(false), saver).await,
    }
}

/// Smart operation: save local changes, run the operation, restore them
/// (port of `smartOperation`). When the operation stops with conflicts in
/// the middle (a rebase in progress), the changes stay saved and the result
/// carries `saved_changes_kept = true`.
pub async fn smart_operation<F, Fut>(
    exec: &GitExecutor,
    root: &Path,
    mut op: F,
    saver: &mut dyn ChangesSaver,
) -> Result<OperationOutcome, CoreError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<OperationOutcome, CoreError>>,
{
    let saved = match saver.save(exec, root, "checkout").await {
        Ok(saved) => saved,
        Err(CoreError::Git(err)) => {
            return Ok(OperationOutcome::Error {
                output: err.stderr.clone(),
                error: *err,
            });
        }
        Err(e) => return Err(e),
    };
    finish_saved_operation(exec, root, saver, saved, op().await).await
}

/// Common to smart checkout/merge and the tracked-only rebase path. A
/// failed Git operation does not mean restoring the checkpoint succeeded.
pub(super) async fn finish_saved_operation(
    exec: &GitExecutor,
    root: &Path,
    saver: &mut dyn ChangesSaver,
    saved: bool,
    mut result: Result<OperationOutcome, CoreError>,
) -> Result<OperationOutcome, CoreError> {
    if !saved {
        return result;
    }
    match restore_after_operation(exec, root, saver, &mut result).await? {
        Some(restored) if !restored.is_success() => Ok(restored),
        _ => result,
    }
}

/// Refuse restoration or recovery unless Git is idle. A failed hook
/// may leave MERGE_HEAD even though Git reported an ordinary Error, and
/// an interrupted sequence can have no conflicted files at all.
pub async fn ensure_operation_idle(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    let quiet = || ExecOptions {
        quiet: true,
        ..Default::default()
    };
    let dir = exec
        .run_with(Some(root), &["rev-parse", "--absolute-git-dir"], quiet())
        .await?;
    // Only the final LF frames Git's output. A space or CR may belong
    // to the path; lossy decoding could also select a different directory.
    let path = std::str::from_utf8(&dir.stdout)
        .ok()
        .and_then(|value| value.strip_suffix('\n'))
        .ok_or_else(|| CoreError::Other("Cannot decode exact Git directory".into()))?;
    let git_dir = Path::new(path);
    if !git_dir.is_absolute() || !git_dir.is_dir() {
        return Err(CoreError::Other("Cannot verify Git directory".into()));
    }
    for marker in [
        "MERGE_HEAD",
        "rebase-merge",
        "rebase-apply",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
        "BISECT_LOG",
    ] {
        if git_dir.join(marker).try_exists()? {
            return Err(CoreError::Other(format!(
                "Operation still in progress ({marker})"
            )));
        }
    }
    if !exec
        .run_with(Some(root), &["ls-files", "-u", "-z"], quiet())
        .await?
        .stdout
        .is_empty()
    {
        return Err(CoreError::Other("Unmerged entries in index".into()));
    }
    Ok(())
}

/// Return restoration separately for Update. Preserve the original failure
/// as well as any recovery error, including when the Git command threw.
pub(super) async fn restore_after_operation(
    exec: &GitExecutor,
    root: &Path,
    saver: &mut dyn ChangesSaver,
    result: &mut Result<OperationOutcome, CoreError>,
) -> Result<Option<OperationOutcome>, CoreError> {
    let checkpoint = saver.recovery_label();
    match result {
        Ok(OperationOutcome::Conflicts {
            saved_changes_kept, ..
        }) => {
            *saved_changes_kept = true;
            return Ok(None);
        }
        Ok(OperationOutcome::Stopped { output }) => {
            output.push_str(&format!(
                "\nLocal changes left in {checkpoint} until the operation finishes."
            ));
            return Ok(None);
        }
        _ => {}
    }
    let recovery_error = |why: &str| {
        let original = match &*result {
            Ok(OperationOutcome::Success { .. }) => "Git operation completed.".to_string(),
            Ok(other) => other.output().to_string(),
            Err(err) => err.to_string(),
        };
        CoreError::Other(format!(
            "{original}\nLocal changes were not fully restored ({checkpoint}). {why}"
        ))
    };
    ensure_operation_idle(exec, root).await.map_err(|err| {
        recovery_error(&format!(
            "{err}. No restore attempted; inspect the repository before continuing."
        ))
    })?;
    let restored = saver
        .restore(exec, root)
        .await
        .map_err(|e| recovery_error(&e.to_string()))?;
    match &restored {
        OperationOutcome::Success { output } => {
            if !output.is_empty() {
                match result {
                    Ok(OperationOutcome::Success { output: prior })
                    | Ok(OperationOutcome::LocalChanges { output: prior, .. }) => {
                        prior.push_str(&format!("\n{output}"))
                    }
                    Ok(OperationOutcome::Error {
                        error,
                        output: prior,
                    }) => {
                        prior.push_str(&format!("\n{output}"));
                        error.message.push_str(&format!("\n{output}"));
                    }
                    Err(e) => return Err(CoreError::Other(format!("{e}\n{output}"))),
                    _ => {}
                }
            }
        }
        other if !matches!(result, Ok(OperationOutcome::Success { .. })) => {
            return Err(recovery_error(other.output()));
        }
        _ => {}
    }
    Ok(Some(restored))
}

// ------------------------------------------------------------------ conflict contexts

/// Stage blob references of one conflicted file (`git ls-files -u`):
/// `(ours = stage 2, theirs = stage 3)`.
async fn conflict_stages(
    exec: &GitExecutor,
    root: &Path,
    path: &str,
) -> Result<(Option<String>, Option<String>), CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &["ls-files", "-u", "-z", "--", path],
            quiet_allow_opts(),
        )
        .await?;
    let mut ours = None;
    let mut theirs = None;
    for entry in out.stdout_utf8().split('\0') {
        if entry.is_empty() {
            continue;
        }
        // "mode SP sha SP stage TAB path"
        let Some((head, _path)) = entry.split_once('\t') else {
            continue;
        };
        let mut tokens = head.split_whitespace();
        let _mode = tokens.next();
        let sha = tokens.next().map(str::to_string);
        let stage = tokens.next().unwrap_or_default();
        match stage {
            "2" => ours = sha,
            "3" => theirs = sha,
            _ => {}
        }
    }
    Ok((ours, theirs))
}

/// Builds the [`ConflictContext`] rows of the given conflicted files with
/// the passed pane titles (already swapped during a rebase by the caller).
pub async fn conflict_contexts(
    exec: &GitExecutor,
    root: &Path,
    files: &[String],
    left_title: Vec<TitlePart>,
    right_title: Vec<TitlePart>,
) -> Result<Vec<ConflictContext>, CoreError> {
    let mut out = Vec::new();
    for path in files {
        let (ours, theirs) = conflict_stages(exec, root, path).await?;
        out.push(ConflictContext {
            root: root.to_string_lossy().into_owned(),
            path: path.clone(),
            left_title: left_title.clone(),
            right_title: right_title.clone(),
            ours,
            theirs,
        });
    }
    Ok(out)
}

/// Pane titles of the Conflicts dialog for local changes restored with
/// conflicts (GitConflictResolver with `setReverse(true)`): the saved
/// changes are "Yours", the result of the operation is "Theirs".
pub fn restore_conflict_titles(
    method: SaverMethod,
    operation: &str,
    destination: &str,
) -> (Vec<TitlePart>, Vec<TitlePart>) {
    let left = vec![TitlePart {
        text: if method == SaverMethod::Shelve {
            "Uncommitted changes from the shelf".to_string()
        } else {
            "Uncommitted changes from the stash".to_string()
        },
        bold: None,
    }];
    let right = vec![
        TitlePart {
            text: "Changes from ".to_string(),
            bold: None,
        },
        TitlePart {
            text: destination.to_string(),
            bold: Some(true),
        },
    ];
    let _ = operation;
    (left, right)
}

// ------------------------------------------------------------------ ongoing operations

/// Abort the operation in progress (merge / rebase / cherry-pick / revert /
/// am / bisect). `None` is in progress → [`CoreError::Invalid`].
pub async fn abort_operation(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    let op = detect_operation(exec, root).await;
    match op {
        OngoingOperation::None => Err(CoreError::Invalid(
            "There is no operation in progress".into(),
        )),
        OngoingOperation::Bisect => {
            exec.run_with(
                Some(root),
                &["bisect", "reset"],
                allow_opts(&RunOptions::default()),
            )
            .await?;
            Ok(())
        }
        other => {
            let name = operation_word(other);
            exec.run_with(
                Some(root),
                &[name, "--abort"],
                allow_opts(&RunOptions::default()),
            )
            .await?;
            Ok(())
        }
    }
}

/// Continue the operation in progress (commit the merge, `rebase
/// --continue`, …). Rebase only continues with explicitly staged resolution;
/// other operations retain the reference retry behavior.
pub async fn continue_operation(
    exec: &GitExecutor,
    root: &Path,
) -> Result<OperationOutcome, CoreError> {
    continue_operation_for(exec, root, detect_operation(exec, root).await).await
}

// A verified banner must not re-detect a different operation and act on it.
pub(crate) async fn continue_operation_for(
    exec: &GitExecutor,
    root: &Path,
    op: OngoingOperation,
) -> Result<OperationOutcome, CoreError> {
    if op == OngoingOperation::None {
        return Err(CoreError::Invalid(
            "There is no operation in progress".into(),
        ));
    }
    let args: Vec<&str> = match op {
        OngoingOperation::Merge => vec!["commit", "--no-edit"],
        OngoingOperation::Am => vec!["am", "--continue"],
        OngoingOperation::Rebase => vec!["rebase", "--continue"],
        OngoingOperation::CherryPick => vec!["cherry-pick", "--continue"],
        OngoingOperation::Revert => vec!["revert", "--continue"],
        _ => {
            return Err(CoreError::Invalid(
                "There is no operation in progress".into(),
            ))
        }
    };
    if op == OngoingOperation::Rebase {
        // Leave unresolved paths to Git's conflict handling. Other unstaged
        // changes must never be staged implicitly into the rewritten commit.
        let changes = exec
            .run_with(
                Some(root),
                &[
                    "--no-optional-locks",
                    "diff",
                    "--quiet",
                    "--no-ext-diff",
                    "--ignore-submodules=none",
                    "--diff-filter=u",
                    "--",
                ],
                quiet_allow_opts(),
            )
            .await?;
        match changes.exit_code {
            0 => return run_conflict_aware(exec, root, &args, &RunOptions::default()).await,
            1 => {
                return Err(CoreError::Invalid(
                    "Cannot continue rebase with unstaged changes. Stage only the changes you intend to include, or set aside unrelated changes, then retry."
                        .into(),
                ));
            }
            _ => {
                return Err(CoreError::Other(
                    "Could not check for unstaged changes. Check the repository status before retrying the rebase."
                        .into(),
                ));
            }
        }
    }
    let mut outcome = run_conflict_aware(exec, root, &args, &RunOptions::default()).await?;
    if let OperationOutcome::Error { ref output, .. } = outcome {
        let lower = output.to_lowercase();
        if lower.contains("unstaged changes")
            || lower.contains("you must edit all merge conflicts")
            || lower.contains("needs merge")
            || lower.contains("changes not staged")
        {
            exec.run(Some(root), &["add", "-u"]).await?;
            outcome = run_conflict_aware(exec, root, &args, &RunOptions::default()).await?;
        }
    }
    Ok(outcome)
}

/// Skip the current commit of the rebase / cherry-pick / revert in
/// progress.
pub async fn skip_commit(exec: &GitExecutor, root: &Path) -> Result<OperationOutcome, CoreError> {
    skip_commit_for(exec, root, detect_operation(exec, root).await).await
}

// A verified banner must not re-detect a different operation and act on it.
pub(crate) async fn skip_commit_for(
    exec: &GitExecutor,
    root: &Path,
    op: OngoingOperation,
) -> Result<OperationOutcome, CoreError> {
    match op {
        OngoingOperation::Rebase | OngoingOperation::CherryPick | OngoingOperation::Revert => {}
        _ => return Err(CoreError::Invalid("There is no rebase in progress".into())),
    }
    let name = operation_word(op);
    run_conflict_aware(exec, root, &[name, "--skip"], &RunOptions::default()).await
}

/// CLI word of an operation.
pub fn operation_word(op: OngoingOperation) -> &'static str {
    match op {
        OngoingOperation::None => "none",
        OngoingOperation::Merge => "merge",
        OngoingOperation::Rebase => "rebase",
        OngoingOperation::CherryPick => "cherry-pick",
        OngoingOperation::Revert => "revert",
        OngoingOperation::Bisect => "bisect",
        OngoingOperation::Am => "am",
    }
}

/// Commits of `branch` (max `limit`) not contained in `base` — the
/// "Branch Was Not Fully Merged" list of the delete-branch flow.
pub async fn commits_not_merged(
    exec: &GitExecutor,
    root: &Path,
    base: &str,
    branch: &str,
    limit: u32,
) -> Result<Vec<UnmergedCommit>, CoreError> {
    let range = format!("{base}..{branch}");
    let out = exec
        .run_with(
            Some(root),
            &[
                "log",
                "--format=%H%x00%an%x00%at%x00%s",
                &range,
                "-n",
                &limit.to_string(),
            ],
            quiet_allow_opts(),
        )
        .await?;
    let mut commits = Vec::new();
    for rec in out.stdout_utf8().split('\n') {
        if rec.is_empty() {
            continue;
        }
        let f: Vec<&str> = rec.split('\0').collect();
        if f.len() < 4 {
            continue;
        }
        commits.push(UnmergedCommit {
            hash: f[0].to_string(),
            author: f[1].to_string(),
            date: f[2].parse().unwrap_or(0),
            subject: f[3].to_string(),
        });
    }
    Ok(commits)
}

/// One commit of the "not fully merged" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmergedCommit {
    pub hash: String,
    pub author: String,
    pub date: i64,
    pub subject: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::test_support::*;

    #[test]
    fn parses_overwritten_files_lists() {
        let (files, untracked) = parse_overwritten_files(
            "error: Your local changes to the following files would be overwritten by checkout:\n\ta.txt\n\tb/c.txt\nPlease commit\n",
        )
        .unwrap();
        assert_eq!(files, vec!["a.txt", "b/c.txt"]);
        assert!(!untracked);
        let (files, untracked) = parse_overwritten_files(
            "error: The following untracked working tree files would be removed by merge:\n\tnew.txt\n",
        )
        .unwrap();
        assert_eq!(files, vec!["new.txt"]);
        assert!(untracked);
        let (files, untracked) = parse_overwritten_files(
            "error: Your local changes to the following files would be overwritten by merge:\n  b.txt\nMerge with strategy ort failed.\n",
        )
        .unwrap();
        assert_eq!(files, vec!["b.txt"]);
        assert!(!untracked);
        assert!(parse_overwritten_files("fatal: unrelated error").is_none());
    }

    #[test]
    fn validates_branch_names() {
        assert_eq!(
            is_valid_branch_name("HEAD"),
            Some("HEAD is a reserved keyword".to_string())
        );
        assert_eq!(
            is_valid_branch_name("  "),
            Some("Specify name for the new branch".to_string())
        );
        assert!(is_valid_branch_name("a..b").is_some());
        assert!(is_valid_branch_name("a@{b}").is_some());
        assert!(is_valid_branch_name("a/").is_some());
        assert!(is_valid_branch_name("a.lock").is_some());
        assert!(is_valid_branch_name("-dash").is_some());
        assert!(is_valid_branch_name("ok/name-v1.0").is_none());
        let refs = vec![Ref {
            full_name: "refs/heads/master".into(),
            name: "master".into(),
            ref_type: RefType::Local,
            hash: "h".into(),
            upstream: None,
            upstream_gone: None,
            ahead: None,
            behind: None,
            remote: None,
            current: None,
            date: None,
            favorite: None,
            root: None,
        }];
        assert!(validate_new_branch(&refs, "master", false).is_err());
        assert!(validate_new_branch(&refs, "master", true).is_ok());
    }

    #[tokio::test]
    async fn branch_prefix_conflicts_use_real_refs_in_both_directions() {
        let (dir, exec) = make_repo("prefix-refs", &["a"]).await;
        sh(&exec, dir.path(), &["branch", "feature/x"]).await;
        let refs = list_refs(&exec, dir.path(), &Default::default())
            .await
            .unwrap();
        assert!(validate_new_branch(&refs, "feature", false)
            .unwrap_err()
            .contains("directory"));
        sh(&exec, dir.path(), &["branch", "-D", "feature/x"]).await;
        sh(&exec, dir.path(), &["branch", "feature"]).await;
        let refs = list_refs(&exec, dir.path(), &Default::default())
            .await
            .unwrap();
        assert!(validate_new_branch(&refs, "feature/x", false).is_err());
        assert_eq!(
            sh(&exec, dir.path(), &["branch", "--list", "feature*"]).await,
            "feature"
        );
    }

    #[tokio::test]
    async fn rebase_abort_restores_branch_index_and_untracked_bytes() {
        let (dir, exec) = conflicting_branches("rebase-abort").await;
        sh(&exec, dir.path(), &["checkout", "-q", "feat"]).await;
        let head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let before = std::fs::read(dir.path().join("a.txt")).unwrap();
        std::fs::write(dir.path().join("untracked"), b"keep\0bytes").unwrap();
        let outcome = run_conflict_aware(
            &exec,
            dir.path(),
            &["rebase", "master"],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, OperationOutcome::Conflicts { .. }));
        abort_operation(&exec, dir.path()).await.unwrap();
        assert_eq!(sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            current_branch(&exec, dir.path()).await.as_deref(),
            Some("feat")
        );
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), before);
        assert_eq!(
            exec.run(Some(dir.path()), &["show", ":a.txt"])
                .await
                .unwrap()
                .stdout,
            before
        );
        assert_eq!(
            std::fs::read(dir.path().join("untracked")).unwrap(),
            b"keep\0bytes"
        );
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
    }

    #[tokio::test]
    async fn checkout_with_local_changes_and_smart_checkout() {
        let (dir, exec) = make_repo("smart", &["a"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "other"]).await;
        std::fs::write(dir.path().join("a.txt"), "other\n").unwrap();
        commit_all(&exec, dir.path(), "other").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("a.txt"), "local\n").unwrap();

        // Plain checkout is refused with the structured file list.
        let r = checkout(
            &exec,
            dir.path(),
            "other",
            &CheckoutSpec::default(),
            &RunOptions::default(),
        )
        .await
        .unwrap();
        match &r {
            OperationOutcome::LocalChanges {
                files, untracked, ..
            } => {
                assert_eq!(files, &vec!["a.txt".to_string()]);
                assert!(!untracked);
            }
            other => panic!("expected LocalChanges, got {other:?}"),
        }

        // Force checkout overwrites the local change.
        let f = checkout(
            &exec,
            dir.path(),
            "other",
            &CheckoutSpec {
                force: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(f.is_success(), "{}", f.output());
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("a.txt"), "local\n").unwrap();

        // Smart checkout stashes, checks out, and popping the stash
        // conflicts with the branch content: a Conflicts outcome carrying
        // ConflictContext rows, and the stash entry is kept.
        let mut saver = StashSaver::new(true);
        let run_opts = RunOptions::default();
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        let s = with_smart_operation(
            exec_ref,
            &root,
            SmartPolicy::Smart,
            |force| {
                let run_opts = run_opts.clone();
                let root = root.clone();
                async move {
                    let spec = CheckoutSpec {
                        force,
                        ..Default::default()
                    };
                    checkout(exec_ref, &root, "other", &spec, &run_opts).await
                }
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(
            matches!(s, OperationOutcome::Conflicts { .. }),
            "{:?}",
            s.output()
        );
        let files = conflicted_files(&exec, dir.path()).await;
        assert_eq!(files, vec!["a.txt".to_string()]);
        let contexts = conflict_contexts(
            &exec,
            dir.path(),
            &files,
            vec![TitlePart {
                text: "Uncommitted changes from the stash".into(),
                bold: None,
            }],
            vec![TitlePart {
                text: "Changes from other".into(),
                bold: Some(true),
            }],
        )
        .await
        .unwrap();
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].path, "a.txt");
        assert!(contexts[0].ours.is_some(), "stage-2 blob present");
        assert!(contexts[0].theirs.is_some(), "stage-3 blob present");
        assert!(contexts[0].left_title[0].text.contains("stash"));
        // The stash entry is kept when it could not be applied cleanly.
        assert!(
            sh(&exec, dir.path(), &["stash", "list"])
                .await
                .contains("Uncommitted changes before checkout"),
            "stash kept"
        );
    }

    #[tokio::test]
    async fn stash_saver_round_trip_and_ongoing_operations() {
        let (dir, exec) = make_repo("saver", &["a", "b"]).await;
        std::fs::write(dir.path().join("a.txt"), "dirty\n").unwrap();
        let mut saver = StashSaver::new(false);
        assert!(saver.save(&exec, dir.path(), "test").await.unwrap());
        assert!(sh(&exec, dir.path(), &["stash", "list"])
            .await
            .contains("Uncommitted changes before test"));
        assert!(!has_local_changes(&exec, dir.path(), false).await);
        saver.restore(&exec, dir.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "dirty\n"
        );
        assert!(sh(&exec, dir.path(), &["stash", "list"])
            .await
            .contains("Rebased recovery"));

        // The restored modification is a local change again; reverting it,
        // there is nothing left to save.
        assert!(has_local_changes(&exec, dir.path(), false).await);
        sh(&exec, dir.path(), &["checkout", "--", "."]).await;
        let mut saver = StashSaver::new(false);
        assert!(!saver.save(&exec, dir.path(), "noop").await.unwrap());

        // No operation in progress: abort / continue / skip fail.
        assert!(abort_operation(&exec, dir.path()).await.is_err());
        assert!(continue_operation(&exec, dir.path()).await.is_err());
        assert!(skip_commit(&exec, dir.path()).await.is_err());
    }

    // ---------------------------------------------------------- merge / rebase lifecycle

    /// `master` and `feat` both rewrote `a.txt`: merging `feat` into
    /// `master` conflicts on it.
    async fn conflicting_branches(tag: &str) -> (TempDir, GitExecutor) {
        let (dir, exec) = make_repo(tag, &["a"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "feat"]).await;
        std::fs::write(dir.path().join("a.txt"), "feat\n").unwrap();
        commit_all(&exec, dir.path(), "feat").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("a.txt"), "master\n").unwrap();
        commit_all(&exec, dir.path(), "master").await;
        (dir, exec)
    }

    async fn merge_feat(exec: &GitExecutor, root: &Path) -> OperationOutcome {
        run_conflict_aware(
            exec,
            root,
            &["merge", "--no-edit", "feat"],
            &RunOptions::default(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn merge_conflict_is_detected_and_aborted_back_to_the_previous_state() {
        let (dir, exec) = conflicting_branches("merge-abort").await;
        let head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;

        let outcome = merge_feat(&exec, dir.path()).await;
        assert!(
            matches!(outcome, OperationOutcome::Conflicts { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::Merge
        );
        assert_eq!(
            conflicted_files(&exec, dir.path()).await,
            vec!["a.txt".to_string()]
        );
        assert!(has_local_changes(&exec, dir.path(), false).await);

        abort_operation(&exec, dir.path()).await.unwrap();
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        assert!(conflicted_files(&exec, dir.path()).await.is_empty());
        assert_eq!(sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "master\n"
        );
        assert!(!has_local_changes(&exec, dir.path(), true).await);
    }

    #[tokio::test]
    async fn continue_operation_commits_a_resolved_merge() {
        let (dir, exec) = conflicting_branches("merge-continue").await;
        assert!(matches!(
            merge_feat(&exec, dir.path()).await,
            OperationOutcome::Conflicts { .. }
        ));

        std::fs::write(dir.path().join("a.txt"), "merged\n").unwrap();
        sh(&exec, dir.path(), &["add", "a.txt"]).await;
        let outcome = continue_operation(&exec, dir.path()).await.unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        assert_eq!(
            conflicted_files(&exec, dir.path()).await,
            Vec::<String>::new()
        );
        // The merge commit carries both parents.
        assert_eq!(
            sh(&exec, dir.path(), &["rev-list", "--parents", "-1", "HEAD"])
                .await
                .split(' ')
                .count(),
            3
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "merged\n"
        );
    }

    #[tokio::test]
    async fn rebase_continue_commits_the_staged_resolution_onto_the_upstream() {
        let (dir, exec) = conflicting_branches("rebase-continue-staged").await;
        let root = dir.path();
        let upstream = sh(&exec, root, &["rev-parse", "master"]).await;
        sh(&exec, root, &["checkout", "-q", "feat"]).await;
        let conflict =
            run_conflict_aware(&exec, root, &["rebase", "master"], &RunOptions::default())
                .await
                .unwrap();
        assert!(matches!(conflict, OperationOutcome::Conflicts { .. }));

        std::fs::write(root.join("a.txt"), "resolved\n").unwrap();
        sh(&exec, root, &["add", "--", "a.txt"]).await;

        let outcome = continue_operation(&exec, root).await.unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(detect_operation(&exec, root).await, OngoingOperation::None);
        assert_eq!(current_branch(&exec, root).await.as_deref(), Some("feat"));
        assert_eq!(sh(&exec, root, &["rev-parse", "HEAD^"]).await, upstream);
        assert_eq!(sh(&exec, root, &["rev-parse", "master"]).await, upstream);
        assert_eq!(sh(&exec, root, &["show", "HEAD:a.txt"]).await, "resolved");
        assert!(sh(&exec, root, &["status", "--porcelain"]).await.is_empty());
    }

    #[tokio::test]
    async fn rebase_continue_never_commits_unrelated_unstaged_tracked_edits() {
        let (dir, exec) = make_repo("rebase-continue-scope", &["a", "unrelated"]).await;
        let root = dir.path();
        let unrelated = root.join("unrelated.txt");
        sh(&exec, root, &["checkout", "-qb", "feat"]).await;
        std::fs::write(root.join("a.txt"), "feature\n").unwrap();
        commit_all(&exec, root, "feature").await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        std::fs::write(root.join("a.txt"), "upstream\n").unwrap();
        commit_all(&exec, root, "upstream").await;
        sh(&exec, root, &["checkout", "-q", "feat"]).await;
        let conflict = run_conflict_aware(
            &exec,
            root,
            &["rebase", "--merge", "master"],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(matches!(conflict, OperationOutcome::Conflicts { .. }));

        std::fs::write(root.join("a.txt"), "resolved\n").unwrap();
        sh(&exec, root, &["add", "--", "a.txt"]).await;
        std::fs::write(&unrelated, "private draft\n").unwrap();
        assert_eq!(
            sh(
                &exec,
                root,
                &["status", "--porcelain", "--", "unrelated.txt"]
            )
            .await,
            "M unrelated.txt",
            "unrelated edit must start unstaged and tracked"
        );
        let before_head = sh(&exec, root, &["rev-parse", "HEAD"]).await;
        let before_index = sh(&exec, root, &["ls-files", "--stage"]).await;

        let before_refs = sh(&exec, root, &["show-ref"]).await;
        let index = root.join(sh(&exec, root, &["rev-parse", "--git-path", "index"]).await);
        let todo = root.join(
            sh(
                &exec,
                root,
                &["rev-parse", "--git-path", "rebase-merge/git-rebase-todo"],
            )
            .await,
        );
        let before_index_bytes = std::fs::read(&index).unwrap();
        let before_todo = std::fs::read(&todo).unwrap();
        let before_stopped = sh(&exec, root, &["rev-parse", "REBASE_HEAD"]).await;

        let result = continue_operation(&exec, root).await;

        assert_eq!(
            sh(&exec, root, &["show", "HEAD:unrelated.txt"]).await,
            "unrelated",
            "Continue committed an unrelated unstaged tracked edit"
        );
        assert_eq!(std::fs::read(&index).unwrap(), before_index_bytes);
        assert_eq!(std::fs::read(&todo).unwrap(), before_todo);
        assert_eq!(
            std::fs::read_to_string(&unrelated).unwrap(),
            "private draft\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "resolved\n"
        );
        assert_eq!(
            detect_operation(&exec, root).await,
            OngoingOperation::Rebase
        );
        assert_eq!(sh(&exec, root, &["rev-parse", "HEAD"]).await, before_head);
        assert_eq!(
            sh(&exec, root, &["rev-parse", "REBASE_HEAD"]).await,
            before_stopped
        );
        assert_eq!(sh(&exec, root, &["show-ref"]).await, before_refs);
        assert_eq!(
            sh(&exec, root, &["ls-files", "--stage"]).await,
            before_index
        );
        let error = result.unwrap_err().to_string();
        assert!(error.contains("unstaged changes"), "{error}");
        assert!(
            error.contains("Stage only the changes you intend to include"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn rebase_continue_requires_explicit_staging_of_further_resolution_edits() {
        let (dir, exec) = conflicting_branches("rebase-continue").await;
        sh(&exec, dir.path(), &["checkout", "-q", "feat"]).await;
        let outcome = run_conflict_aware(
            &exec,
            dir.path(),
            &["rebase", "master"],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, OperationOutcome::Conflicts { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::Rebase
        );

        std::fs::write(dir.path().join("a.txt"), "kept\n").unwrap();
        sh(&exec, dir.path(), &["add", "a.txt"]).await;
        std::fs::write(dir.path().join("a.txt"), "kept\nunstaged\n").unwrap();

        // Edits made after staging require an explicit second staging action.
        let error = continue_operation(&exec, dir.path()).await.unwrap_err();
        assert!(error.to_string().contains("unstaged changes"));
        assert_eq!(sh(&exec, dir.path(), &["show", ":a.txt"]).await, "kept");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "kept\nunstaged\n"
        );
        sh(&exec, dir.path(), &["add", "--", "a.txt"]).await;
        let outcome = continue_operation(&exec, dir.path()).await.unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        assert!(conflicted_files(&exec, dir.path()).await.is_empty());
        assert_eq!(
            exec.run(Some(dir.path()), &["show", "HEAD:a.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "kept\nunstaged\n"
        );
        assert_eq!(
            exec.run(Some(dir.path()), &["show", ":a.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "kept\nunstaged\n"
        );
        assert_eq!(current_branch(&exec, dir.path()).await, Some("feat".into()));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "kept\nunstaged\n"
        );
    }

    #[tokio::test]
    async fn skip_commit_drops_the_conflicted_commit_of_a_rebase() {
        let (dir, exec) = conflicting_branches("rebase-skip").await;
        let master_tip = sh(&exec, dir.path(), &["rev-parse", "master"]).await;
        sh(&exec, dir.path(), &["checkout", "-q", "feat"]).await;
        let outcome = run_conflict_aware(
            &exec,
            dir.path(),
            &["rebase", "master"],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, OperationOutcome::Conflicts { .. }));

        let skipped = skip_commit(&exec, dir.path()).await.unwrap();
        assert!(skipped.is_success(), "{}", skipped.output());
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        // The only feature commit was skipped: feat is now master's tip.
        assert_eq!(
            sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await,
            master_tip
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "master\n"
        );

        assert_eq!(
            exec.run(Some(dir.path()), &["show", ":a.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "master\n"
        );
        assert_eq!(sh(&exec, dir.path(), &["status", "--porcelain"]).await, "");
        // A skipped commit is not recoverable through continue.
        assert!(continue_operation(&exec, dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn abort_and_skip_reject_operations_that_cannot_be_skipped() {
        let (dir, exec) = conflicting_branches("no-skip-merge").await;
        assert!(matches!(
            merge_feat(&exec, dir.path()).await,
            OperationOutcome::Conflicts { .. }
        ));
        // A merge cannot be skipped (only aborted).
        let err = skip_commit(&exec, dir.path()).await.unwrap_err();
        assert!(err.to_string().contains("no rebase in progress"), "{err}");
        // Aborting works and the rebase-only helpers are refused again.
        abort_operation(&exec, dir.path()).await.unwrap();
        assert!(skip_commit(&exec, dir.path()).await.is_err());
        assert!(abort_operation(&exec, dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn detect_operation_reports_a_cherry_pick_and_abort_undoes_it() {
        let (dir, exec) = conflicting_branches("cherry-pick").await;
        let pick = sh(&exec, dir.path(), &["rev-parse", "feat"]).await;
        let head = sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let outcome = run_conflict_aware(
            &exec,
            dir.path(),
            &["cherry-pick", &pick],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, OperationOutcome::Conflicts { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::CherryPick
        );
        assert_eq!(operation_word(OngoingOperation::CherryPick), "cherry-pick");

        abort_operation(&exec, dir.path()).await.unwrap();
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        assert_eq!(sh(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert!(!has_local_changes(&exec, dir.path(), true).await);
    }

    // ---------------------------------------------------------- smart operations

    #[tokio::test]
    async fn recovery_checks_the_exact_git_directory_with_trailing_spaces() {
        let dir = TempDir::new("exact-git-dir");
        let root = dir.path().join("work");
        let admin = dir.path().join("admin ");
        // Trimming the actual path would inspect the empty sibling instead.
        std::fs::create_dir(dir.path().join("admin")).unwrap();
        std::fs::create_dir(&root).unwrap();
        let exec = test_executor();
        sh(
            &exec,
            &root,
            &[
                "init",
                "-q",
                "--separate-git-dir",
                admin.to_str().unwrap(),
                ".",
            ],
        )
        .await;
        ensure_operation_idle(&exec, &root).await.unwrap();
        std::fs::write(admin.join("MERGE_HEAD"), "pending\n").unwrap();
        let error = ensure_operation_idle(&exec, &root).await.unwrap_err();
        assert!(error.to_string().contains("MERGE_HEAD"), "{error}");
    }

    #[tokio::test]
    async fn smart_stash_missing_on_failed_operation_never_pops_the_user_stash() {
        let (dir, exec) = make_repo("missing-smart-stash", &["a", "b"]).await;
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"user bytes\n").unwrap();
        sh(&exec, root, &["stash", "push", "-m", "user"]).await;
        let user = sh(&exec, root, &["rev-parse", "refs/stash"]).await;
        let index = sh(&exec, root, &["ls-files", "-s"]).await;
        let head = sh(&exec, root, &["rev-parse", "HEAD"]).await;
        std::fs::write(root.join("b.txt"), b"own bytes\n").unwrap();
        let mut saver = StashSaver::new(true);
        let outcome = smart_operation(
            &exec,
            root,
            || async {
                // A peer removes our entry, promoting an unrelated stash to @{0}.
                sh(&exec, root, &["stash", "drop", "stash@{0}"]).await;
                checkout(
                    &exec,
                    root,
                    "no/such/branch",
                    &CheckoutSpec::default(),
                    &RunOptions::default(),
                )
                .await
            },
            &mut saver,
        )
        .await;
        assert_eq!(
            sh(&exec, root, &["stash", "list", "--format=%H"]).await,
            user
        );
        assert_eq!(sh(&exec, root, &["ls-files", "-s"]).await, index);
        assert_eq!(sh(&exec, root, &["rev-parse", "HEAD"]).await, head);
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"a\n");
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"b\n");
        let message = outcome.unwrap_err().to_string();
        assert!(
            message.contains("no/such/branch")
                && message.contains("stash")
                && message.contains(saver.hash.as_deref().unwrap()),
            "{message}"
        );
    }

    #[tokio::test]
    async fn smart_stash_reshuffle_applies_only_own_exact_index_and_keeps_both() {
        let (dir, exec) = make_repo("moved-smart-stash", &["a", "b"]).await;
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"index\n").unwrap();
        sh(&exec, root, &["add", "a.txt"]).await;
        std::fs::write(root.join("a.txt"), b"own bytes\n").unwrap();
        let mut saver = StashSaver::new(true);
        assert!(saver.save(&exec, root, "test").await.unwrap());
        std::fs::write(root.join("b.txt"), b"other bytes\n").unwrap();
        sh(&exec, root, &["stash", "push", "-m", "other"]).await;
        let stashes = sh(&exec, root, &["stash", "list", "--format=%H"]).await;
        let restored = saver.restore(&exec, root).await.unwrap();
        assert!(restored.is_success(), "{restored:?}");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"own bytes\n");
        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"b\n");
        assert_eq!(sh(&exec, root, &["show", ":a.txt"]).await, "index");
        assert_eq!(
            sh(&exec, root, &["stash", "list", "--format=%H"]).await,
            stashes
        );
        assert!(restored.output().contains("retained"), "{restored:?}");
        assert!(exec.console_history().iter().any(
            |line| line.text == restored.output() && line.repo_root.as_deref() == root.to_str()
        ));
    }

    #[tokio::test]
    async fn smart_stash_failed_index_restore_is_never_retried_without_index() {
        let (dir, exec) = make_repo("failed-smart-index", &["a"]).await;
        let root = dir.path();
        std::fs::write(root.join("a.txt"), b"staged change\n").unwrap();
        sh(&exec, root, &["add", "a.txt"]).await;
        let mut saver = StashSaver::new(false);
        assert!(saver.save(&exec, root, "test").await.unwrap());
        let hash = sh(&exec, root, &["rev-parse", "refs/stash"]).await;

        // Incompatible index patch: a second, non-index Apply would write
        // conflict markers over the file even though the first one failed.
        std::fs::write(root.join("a.txt"), b"new base\n").unwrap();
        commit_all(&exec, root, "incompatible base").await;
        let err = saver.restore(&exec, root).await.unwrap_err().to_string();
        assert!(err.contains(&hash), "{err}");
        assert!(
            saver.restore(&exec, root).await.is_err(),
            "consumed identity"
        );
        assert_eq!(
            sh(&exec, root, &["stash", "list", "--format=%H"]).await,
            hash
        );
        assert_eq!(sh(&exec, root, &["show", ":a.txt"]).await, "new base");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"new base\n");
        assert_eq!(sh(&exec, root, &["status", "--porcelain"]).await, "");
    }

    #[tokio::test]
    async fn smart_operation_without_local_changes_creates_no_stash() {
        let (dir, exec) = make_repo("smart-clean", &["a"]).await;
        let mut saver = StashSaver::new(true);
        assert_eq!(saver.method(), SaverMethod::Stash);
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        let outcome = smart_operation(
            exec_ref,
            &root,
            || async {
                checkout(
                    exec_ref,
                    &root,
                    "master",
                    &CheckoutSpec {
                        new_branch: Some("topic".into()),
                        ..Default::default()
                    },
                    &RunOptions::default(),
                )
                .await
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            current_branch(&exec, dir.path()).await,
            Some("topic".into())
        );
        assert_eq!(sh(&exec, dir.path(), &["stash", "list"]).await, "");
    }

    #[tokio::test]
    async fn smart_operation_restores_the_stash_when_the_operation_fails() {
        let (dir, exec) = make_repo("smart-fail", &["a", "b"]).await;
        std::fs::write(dir.path().join("a.txt"), "local\n").unwrap();
        let mut saver = StashSaver::new(false);
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        // Checking out a ref that does not exist fails; the saved changes
        // are restored and the error is reported.
        let outcome = smart_operation(
            exec_ref,
            &root,
            || async {
                checkout(
                    exec_ref,
                    &root,
                    "no/such/branch",
                    &CheckoutSpec::default(),
                    &RunOptions::default(),
                )
                .await
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, OperationOutcome::Error { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "local\n"
        );
        assert!(sh(&exec, dir.path(), &["stash", "list"])
            .await
            .contains("Rebased recovery"));
        assert_eq!(
            sh(&exec, dir.path(), &["status", "--porcelain"]).await,
            "M a.txt"
        );
    }

    #[tokio::test]
    async fn smart_operation_keeps_the_stash_when_a_merge_stops_with_conflicts() {
        let (dir, exec) = conflicting_branches("smart-merge").await;
        std::fs::write(dir.path().join("untracked.txt"), "u\n").unwrap();
        let mut saver = StashSaver::new(true);
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        let outcome = smart_operation(
            exec_ref,
            &root,
            || async { Ok(merge_feat(exec_ref, &root).await) },
            &mut saver,
        )
        .await
        .unwrap();
        match &outcome {
            OperationOutcome::Conflicts {
                files,
                saved_changes_kept,
                ..
            } => {
                assert_eq!(files, &vec!["a.txt".to_string()]);
                assert!(
                    saved_changes_kept,
                    "the stash is kept while the merge is open"
                );
            }
            other => panic!("expected Conflicts, got {other:?}"),
        }
        // The saved untracked file stays in the stash, the merge is open.
        assert!(!dir.path().join("untracked.txt").exists());
        assert!(sh(&exec, dir.path(), &["stash", "list"])
            .await
            .contains("Uncommitted changes before checkout"));
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::Merge
        );
    }

    #[tokio::test]
    async fn with_smart_operation_applies_the_fail_and_force_policies() {
        let (dir, exec) = make_repo("policy", &["a"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "other"]).await;
        std::fs::write(dir.path().join("a.txt"), "other\n").unwrap();
        commit_all(&exec, dir.path(), "other").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("a.txt"), "local\n").unwrap();

        let run_opts = RunOptions::default();
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        let run = |force: bool| {
            let run_opts = run_opts.clone();
            let root = root.clone();
            async move {
                let spec = CheckoutSpec {
                    force,
                    ..Default::default()
                };
                checkout(exec_ref, &root, "other", &spec, &run_opts).await
            }
        };

        // Fail: the local changes error is passed through untouched.
        let mut saver = StashSaver::new(false);
        let failed = with_smart_operation(exec_ref, &root, SmartPolicy::Fail, run, &mut saver)
            .await
            .unwrap();
        assert!(
            matches!(failed, OperationOutcome::LocalChanges { .. }),
            "{failed:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "local\n"
        );
        assert_eq!(
            current_branch(&exec, dir.path()).await,
            Some("master".into())
        );

        // Force: the same operation reruns with --force and overwrites.
        let mut saver = StashSaver::new(false);
        let forced = with_smart_operation(exec_ref, &root, SmartPolicy::Force, run, &mut saver)
            .await
            .unwrap();
        assert!(forced.is_success(), "{}", forced.output());
        assert_eq!(
            current_branch(&exec, dir.path()).await,
            Some("other".into())
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "other\n"
        );
    }

    // ---------------------------------------------------------- conflict contexts / helpers

    #[tokio::test]
    async fn conflict_contexts_reports_the_missing_side_of_a_modify_delete() {
        let (dir, exec) = make_repo("mod-del", &["a"]).await;
        std::fs::write(dir.path().join("gone.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base file").await;
        sh(&exec, dir.path(), &["checkout", "-qb", "feat"]).await;
        sh(&exec, dir.path(), &["rm", "-q", "gone.txt"]).await;
        commit_all(&exec, dir.path(), "delete it").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("gone.txt"), "changed\n").unwrap();
        commit_all(&exec, dir.path(), "modify it").await;
        assert!(matches!(
            merge_feat_like(&exec, dir.path()).await,
            OperationOutcome::Conflicts { .. }
        ));

        let files = conflicted_files(&exec, dir.path()).await;
        assert_eq!(files, vec!["gone.txt".to_string()]);
        let contexts = conflict_contexts(
            &exec,
            dir.path(),
            &files,
            vec![TitlePart {
                text: "Yours".into(),
                bold: None,
            }],
            vec![TitlePart {
                text: "Theirs".into(),
                bold: None,
            }],
        )
        .await
        .unwrap();
        assert_eq!(contexts.len(), 1);
        assert!(contexts[0].ours.is_some(), "our side is modified");
        assert!(contexts[0].theirs.is_none(), "their side deleted the file");
        assert_eq!(contexts[0].root, dir.path().to_string_lossy());
    }

    async fn merge_feat_like(exec: &GitExecutor, root: &Path) -> OperationOutcome {
        run_conflict_aware(
            exec,
            root,
            &["merge", "--no-edit", "feat"],
            &RunOptions::default(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn rev_parse_count_commits_and_is_ancestor_helpers() {
        let (dir, exec) = make_repo("refs-helpers", &["a", "b", "c"]).await;
        let head = rev_parse(&exec, dir.path(), "HEAD").await.unwrap();
        assert_eq!(head.len(), 40);
        assert!(rev_parse(&exec, dir.path(), "no-such-ref").await.is_none());
        assert_eq!(count_commits(&exec, dir.path(), "HEAD~2..HEAD").await, 2);
        assert_eq!(count_commits(&exec, dir.path(), "nonsense..range").await, 0);
        assert!(is_ancestor(&exec, dir.path(), "HEAD~2", "HEAD").await);
        assert!(!is_ancestor(&exec, dir.path(), "HEAD", "HEAD~2").await);
        assert_eq!(
            current_branch(&exec, dir.path()).await,
            Some("master".into())
        );
        sh(&exec, dir.path(), &["checkout", "-q", "--detach", "HEAD~1"]).await;
        assert_eq!(current_branch(&exec, dir.path()).await, None);
        assert_eq!(get_config(&exec, dir.path(), "no.such.key").await, None);
        assert_eq!(
            get_config(&exec, dir.path(), "user.email").await.as_deref(),
            Some("test@example.com")
        );
    }

    #[tokio::test]
    async fn commits_not_merged_lists_the_branch_commits_up_to_the_limit() {
        let (dir, exec) = make_repo("unmerged", &["a"]).await;
        sh(&exec, dir.path(), &["checkout", "-qb", "feat"]).await;
        commit_file(&exec, dir.path(), "b", "feat b").await;
        commit_file(&exec, dir.path(), "c", "feat c").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;

        let all = commits_not_merged(&exec, dir.path(), "master", "feat", 10)
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
        let texts: Vec<&str> = all.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(texts, vec!["feat c", "feat b"]);
        assert_eq!(all[0].author, "Test");
        assert!(all[0].date > 0);
        assert_eq!(all[0].hash.len(), 40);

        let limited = commits_not_merged(&exec, dir.path(), "master", "feat", 1)
            .await
            .unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].subject, "feat c");
        // A fully merged branch has no entries.
        assert!(
            commits_not_merged(&exec, dir.path(), "master", "master", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn restore_conflict_titles_follows_the_saver_method() {
        let (stash_left, stash_right) =
            restore_conflict_titles(SaverMethod::Stash, "merge", "main");
        assert_eq!(stash_left.len(), 1);
        assert_eq!(stash_left[0].text, "Uncommitted changes from the stash");
        assert_eq!(stash_right[0].text, "Changes from ");
        assert_eq!(stash_right[1].text, "main");
        assert_eq!(stash_right[1].bold, Some(true));

        let (shelf_left, _) = restore_conflict_titles(SaverMethod::Shelve, "merge", "main");
        assert_eq!(shelf_left[0].text, "Uncommitted changes from the shelf");
        assert_eq!(SaverMethod::Stash.name(), "stash");
        assert_eq!(SaverMethod::Shelve.name(), "shelve");
    }

    #[tokio::test]
    async fn smart_operation_failure_and_conflict_preserve_existing_user_stash() {
        let (dir, exec) = conflicting_branches("smart-user-stash").await;
        std::fs::write(dir.path().join("keep.txt"), b"base-keep\n").unwrap();
        commit_all(&exec, dir.path(), "keep").await;

        // Pre-existing user stash that smart_operation must never pop or drop.
        std::fs::write(dir.path().join("user-stash.txt"), b"from user stash\n").unwrap();
        sh(&exec, dir.path(), &["add", "user-stash.txt"]).await;
        sh(
            &exec,
            dir.path(),
            &["stash", "push", "-m", "user own stash"],
        )
        .await;
        let user_stash_hash = sh(&exec, dir.path(), &["rev-parse", "refs/stash"]).await;

        // Local dirty + untracked edits.
        std::fs::write(dir.path().join("keep.txt"), b"local-dirty\n").unwrap();
        std::fs::write(dir.path().join("untracked.txt"), b"local-untracked\n").unwrap();

        // 1) Failed smart_operation restores local edits and leaves user's stash intact.
        let mut saver = StashSaver::new(true);
        let root = dir.path().to_path_buf();
        let exec_ref = &exec;
        let err_outcome = smart_operation(
            exec_ref,
            &root,
            || async {
                checkout(
                    exec_ref,
                    &root,
                    "no/such/branch",
                    &CheckoutSpec::default(),
                    &RunOptions::default(),
                )
                .await
            },
            &mut saver,
        )
        .await
        .unwrap();
        assert!(
            matches!(err_outcome, OperationOutcome::Error { .. }),
            "{err_outcome:?}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("keep.txt")).unwrap(),
            b"local-dirty\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join("untracked.txt")).unwrap(),
            b"local-untracked\n"
        );
        let stashes_after_err: Vec<String> =
            sh(&exec, dir.path(), &["stash", "list", "--format=%H"])
                .await
                .lines()
                .map(str::to_string)
                .collect();
        assert_eq!(stashes_after_err.len(), 2);
        assert_eq!(stashes_after_err.last(), Some(&user_stash_hash));
        assert!(err_outcome.output().contains(&stashes_after_err[0]));
        assert!(err_outcome.output().contains("retained"));

        // 2) Conflicted smart_operation keeps both smart stash and user's stash;
        //    aborting the merge keeps user's stash intact and recoverable.
        let mut saver2 = StashSaver::new(true);
        let conflict_outcome = smart_operation(
            exec_ref,
            &root,
            || async { Ok(merge_feat(exec_ref, &root).await) },
            &mut saver2,
        )
        .await
        .unwrap();
        assert!(matches!(
            conflict_outcome,
            OperationOutcome::Conflicts {
                saved_changes_kept: true,
                ..
            }
        ));
        let stashes_after_conflict: Vec<String> =
            sh(&exec, dir.path(), &["stash", "list", "--format=%H"])
                .await
                .lines()
                .map(str::to_string)
                .collect();
        assert_eq!(&stashes_after_conflict[1..], &stashes_after_err);
        assert_eq!(stashes_after_conflict.last(), Some(&user_stash_hash));

        abort_operation(&exec, dir.path()).await.unwrap();
        assert_eq!(
            detect_operation(&exec, dir.path()).await,
            OngoingOperation::None
        );
        assert_eq!(
            sh(
                &exec,
                dir.path(),
                &["show", &format!("{user_stash_hash}:user-stash.txt")]
            )
            .await,
            "from user stash"
        );
    }
}
