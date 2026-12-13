//! Update Project (port of the reference `src/features/ops/update.ts` and
//! the update parts of `engine.ts`): fetch the tracked remote, then merge
//! or rebase onto the upstream, with the "Clean working tree using Stash /
//! Shelve" policy. Also "Reset to the Remote Branch" and IntelliJ's
//! "Update Force-Pushed Branch".
//!
//! The shelve policy stays decoupled from the commit feature: the host
//! injects a [`ShelfBackend`] (the `shelveSilently` / `unshelveSilently`
//! commands of the reference); without one, `ShelveSaver` is not available
//! and the stash is used.

use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::exec::GitExecutor;
use crate::ops::engine::{
    self, BoxFuture, ChangesSaver, OperationOutcome, RunOptions, SaverMethod, StashSaver,
};
use crate::ops::remote::{fetch, FetchRemote};
use rebased_types::OngoingOperation;

/// Update method of one repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMethod {
    Merge,
    Rebase,
}

/// The Update Project dialog choice: an explicit method, or `branchDefault`
/// (per-branch `branch.<name>.rebase` / `pull.rebase` git config).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMethodChoice {
    Merge,
    Rebase,
    BranchDefault,
}

/// "Clean working tree using …" policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanWorkingTreePolicy {
    /// No saver: `--autostash` handles the local changes.
    AutoStash,
    /// `git stash push` / `stash apply --index` around the update.
    Stash,
    /// The host-provided [`ShelfBackend`]; falls back to the stash when the
    /// shelf is unavailable.
    Shelve,
}

/// The commit feature's shelf, injected by the host (decoupled from the
/// `commit` module).
pub trait ShelfBackend: Send + Sync {
    /// Shelves the current local changes, returning the shelf id.
    fn shelve<'a>(
        &'a self,
        root: &'a Path,
        name: &'a str,
    ) -> BoxFuture<'a, Result<String, CoreError>>;
    /// Unshelves a shelf entry; `ok: false` reports the conflicted files.
    fn unshelve<'a>(
        &'a self,
        root: &'a Path,
        id: &'a str,
    ) -> BoxFuture<'a, Result<UnshelveResult, CoreError>>;
}

/// Result of an unshelve.
#[derive(Debug, Clone)]
pub struct UnshelveResult {
    pub ok: bool,
    /// Paths that could not be applied cleanly.
    pub conflicts: Vec<String>,
}

/// A shelve-based [`ChangesSaver`] over a [`ShelfBackend`]; falls back to a
/// [`StashSaver`] when the backend fails (port of `ShelveSaver`).
pub struct ShelveSaver {
    backend: std::sync::Arc<dyn ShelfBackend>,
    include_untracked: bool,
    id: Option<String>,
    fallback: Option<StashSaver>,
}

impl ShelveSaver {
    pub fn new(backend: std::sync::Arc<dyn ShelfBackend>, include_untracked: bool) -> ShelveSaver {
        ShelveSaver {
            backend,
            include_untracked,
            id: None,
            fallback: None,
        }
    }
}

impl ChangesSaver for ShelveSaver {
    fn method(&self) -> SaverMethod {
        if self.fallback.is_some() {
            SaverMethod::Stash
        } else {
            SaverMethod::Shelve
        }
    }

    fn recovery_label(&self) -> String {
        self.fallback
            .as_ref()
            .map(ChangesSaver::recovery_label)
            .unwrap_or_else(|| self.method().name().to_string())
    }

    fn save<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<bool, CoreError>> {
        Box::pin(async move {
            let name = format!("Uncommitted changes before {reason}");
            if !engine::has_local_changes(exec, root, self.include_untracked).await {
                return Ok(false);
            }
            match self.backend.shelve(root, &name).await {
                Ok(id) => {
                    self.id = Some(id);
                    Ok(true)
                }
                Err(_) => {
                    // The shelf is not available: stash instead.
                    self.fallback = Some(StashSaver::new(self.include_untracked));
                    self.fallback
                        .as_mut()
                        .expect("fallback just set")
                        .save(exec, root, reason)
                        .await
                }
            }
        })
    }

    fn restore<'a>(
        &'a mut self,
        exec: &'a GitExecutor,
        root: &'a Path,
    ) -> BoxFuture<'a, Result<OperationOutcome, CoreError>> {
        Box::pin(async move {
            if let Some(fallback) = self.fallback.as_mut() {
                return fallback.restore(exec, root).await;
            }
            match self
                .backend
                .unshelve(root, self.id.as_deref().unwrap_or_default())
                .await
            {
                Ok(result) if result.ok => Ok(OperationOutcome::success()),
                Ok(result) => {
                    let files = if result.conflicts.is_empty() {
                        engine::conflicted_files(exec, root).await
                    } else {
                        result.conflicts
                    };
                    if !files.is_empty() {
                        Ok(OperationOutcome::Conflicts {
                            output: String::new(),
                            files,
                            saved_changes_kept: true,
                        })
                    } else {
                        Err(CoreError::Other("Could not unshelve local changes".into()))
                    }
                }
                Err(e) => Err(e),
            }
        })
    }
}

/// Builds the saver of the configured policy (`None` for `AutoStash`).
pub fn make_saver(
    policy: CleanWorkingTreePolicy,
    shelf: Option<std::sync::Arc<dyn ShelfBackend>>,
) -> Option<Box<dyn ChangesSaver>> {
    match (policy, shelf) {
        (CleanWorkingTreePolicy::AutoStash, _) => None,
        (CleanWorkingTreePolicy::Stash, _) => Some(Box::new(StashSaver::new(false))),
        (CleanWorkingTreePolicy::Shelve, Some(backend)) => {
            Some(Box::new(ShelveSaver::new(backend, true)))
        }
        // No shelf backend: fall back to the stash.
        (CleanWorkingTreePolicy::Shelve, None) => Some(Box::new(StashSaver::new(true))),
    }
}

/// Outcome of one repository's update.
#[derive(Debug, Clone)]
pub enum UpdateOutcome {
    /// The merge / rebase outcome itself.
    Operation(OperationOutcome),
    /// Nothing to update: 'detached HEAD' or 'no tracked branch'.
    Skipped { reason: String },
}

impl UpdateOutcome {
    pub fn output(&self) -> &str {
        match self {
            UpdateOutcome::Operation(op) => op.output(),
            UpdateOutcome::Skipped { .. } => "",
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, UpdateOutcome::Operation(op) if op.is_success())
            || matches!(self, UpdateOutcome::Skipped { .. })
    }
}

/// The tracked branch was force-pushed: its previous position is not an
/// ancestor of the fetched one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForcePushed {
    pub upstream: String,
    pub old_hash: String,
    pub new_hash: String,
}

/// "Update Project" result of one repository (port of `UpdateResult`).
#[derive(Debug, Clone)]
pub struct UpdateResult {
    pub outcome: UpdateOutcome,
    /// Incoming commits.
    pub commits: u32,
    /// Files changed by the update.
    pub files: u32,
    pub before: Option<String>,
    pub after: Option<String>,
    /// Result of restoring the saved local changes, when they were saved
    /// and restored.
    pub restore: Option<OperationOutcome>,
    /// A recovery checkpoint remains, including after a successful stash
    /// apply. Inspect restore separately to see if local edits were restored.
    pub saved_changes_kept: bool,
    pub force_pushed: Option<ForcePushed>,
}

/// Resolves `branchDefault` per repository: `branch.<name>.rebase`, then
/// `pull.rebase`.
pub async fn method_for(
    exec: &GitExecutor,
    root: &Path,
    choice: UpdateMethodChoice,
) -> Result<UpdateMethod, CoreError> {
    if choice != UpdateMethodChoice::BranchDefault {
        return Ok(match choice {
            UpdateMethodChoice::Rebase => UpdateMethod::Rebase,
            _ => UpdateMethod::Merge,
        });
    }
    let branch = engine::current_branch(exec, root)
        .await
        .ok_or_else(|| CoreError::Invalid("detached HEAD".into()))?;
    let cfg = match engine::get_config(exec, root, &format!("branch.{branch}.rebase")).await {
        Some(value) => Some(value),
        None => engine::get_config(exec, root, "pull.rebase").await,
    };
    Ok(match cfg.as_deref() {
        Some("true") | Some("merges") | Some("interactive") => UpdateMethod::Rebase,
        _ => UpdateMethod::Merge,
    })
}

/// Update one repository (port of `updateRepository`): fetch the tracked
/// remote, then merge or rebase onto the upstream. With a `saver`, local
/// changes are saved before and restored after; without one `--autostash`
/// keeps them. Detects a force-pushed tracked branch.
pub async fn update_repository(
    exec: &GitExecutor,
    root: &Path,
    method: UpdateMethod,
    saver: Option<&mut dyn ChangesSaver>,
) -> Result<UpdateResult, CoreError> {
    let opts = RunOptions::default();
    let upstream = exec
        .run_with(
            Some(root),
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
            quiet_allow(),
        )
        .await?;
    let branch = exec
        .run_with(
            Some(root),
            &["symbolic-ref", "-q", "--short", "HEAD"],
            quiet_allow(),
        )
        .await?;
    if branch.exit_code != 0 {
        return Ok(skipped("detached HEAD"));
    }
    if upstream.exit_code != 0 {
        return Ok(skipped("no tracked branch"));
    }
    let up = upstream.stdout_utf8().trim().to_string();
    let branch_name = branch.stdout_utf8().trim().to_string();
    let up_before = engine::rev_parse(exec, root, &up).await;
    let remote_name = engine::get_config(exec, root, &format!("branch.{branch_name}.remote")).await;
    if let Some(remote) = remote_name.as_deref().filter(|r| *r != ".") {
        let f = fetch(
            exec,
            root,
            &FetchRemote::One(remote.to_string()),
            false,
            &opts,
        )
        .await?;
        if !f.ok {
            return Ok(UpdateResult {
                outcome: UpdateOutcome::Operation(OperationOutcome::Error {
                    output: f.output.clone(),
                    error: f
                        .error
                        .clone()
                        .unwrap_or_else(|| git_error("fetch", &f.output)),
                }),
                commits: 0,
                files: 0,
                before: None,
                after: None,
                restore: None,
                saved_changes_kept: false,
                force_pushed: None,
            });
        }
    }
    let up_after = engine::rev_parse(exec, root, &up).await;
    let force_pushed = match (&up_before, &up_after) {
        (Some(before), Some(after)) if before != after => {
            if !engine::is_ancestor(exec, root, before, after).await {
                Some(ForcePushed {
                    upstream: up.clone(),
                    old_hash: before.clone(),
                    new_hash: after.clone(),
                })
            } else {
                None
            }
        }
        _ => None,
    };
    integrate_update(exec, root, method, saver, up, force_pushed).await
}

async fn integrate_update(
    exec: &GitExecutor,
    root: &Path,
    method: UpdateMethod,
    mut saver: Option<&mut dyn ChangesSaver>,
    up: String,
    force_pushed: Option<ForcePushed>,
) -> Result<UpdateResult, CoreError> {
    let opts = RunOptions::default();
    let before = engine::rev_parse(exec, root, "HEAD").await;
    let incoming = engine::count_commits(exec, root, &format!("HEAD..{up}")).await;
    if incoming == 0 {
        return Ok(UpdateResult {
            outcome: UpdateOutcome::Operation(OperationOutcome::success()),
            commits: 0,
            files: 0,
            before: before.clone(),
            after: before,
            restore: None,
            saved_changes_kept: false,
            force_pushed,
        });
    }
    // Neither a stash nor a shelf protects ignored files. Guard before
    // touching local changes, and recheck after a save can change .gitignore.
    // With Git's own autostash we cannot recheck between the save and
    // integration. Restoring HEAD's .gitignore can hide untracked files.
    let mut preflight = if saver.is_some() {
        engine::ensure_no_ignored_files(exec, root).await
    } else {
        engine::ensure_no_untracked_files(exec, root).await
    };
    let mut saved = false;
    if preflight.is_ok() {
        if let Some(saver) = saver.as_deref_mut() {
            saved = saver.save(exec, root, "update").await?;
            if method == UpdateMethod::Rebase {
                // A tracked-only or no-op stash can leave untracked files.
                // Upstream ignore rules may hide them during intermediate replay.
                preflight = engine::ensure_no_untracked_files(exec, root).await;
            } else if saved {
                preflight = engine::ensure_no_ignored_files(exec, root).await;
            }
        }
    }
    // Explicit savers own recovery; don't also apply merge/rebase.autoStash.
    let auto = if saver.is_some() {
        "--no-autostash"
    } else {
        "--autostash"
    };
    // Updating the current checkout never authorizes moving sibling branches.
    let arg_refs = match method {
        UpdateMethod::Rebase => ["rebase", "--no-update-refs", auto, up.as_str()],
        UpdateMethod::Merge => ["merge", "--no-edit", auto, up.as_str()],
    };
    // Report the blocked root like a failed integration so siblings can
    // still update and a completed save follows the ordinary restore path.
    let (commits, mut operation) = match preflight {
        Ok(()) => (
            incoming,
            engine::run_conflict_aware(exec, root, &arg_refs, &opts).await,
        ),
        Err(reason) => {
            let output = reason.to_string();
            (
                0,
                Ok(OperationOutcome::Error {
                    error: git_error("update", &output),
                    output,
                }),
            )
        }
    };
    let (restore, saved_changes_kept) = if saved {
        let saver = saver.expect("saved implies saver");
        let restore = engine::restore_after_operation(exec, root, saver, &mut operation).await?;
        let kept = saver.method() == SaverMethod::Stash
            || !restore.as_ref().is_some_and(OperationOutcome::is_success);
        (restore, kept)
    } else {
        (None, false)
    };
    let op_outcome = operation?;
    let after = engine::rev_parse(exec, root, "HEAD")
        .await
        .or_else(|| before.clone());
    let mut files = 0;
    if op_outcome.is_success() {
        if let (Some(b), Some(a)) = (&before, &after) {
            let range = format!("{b}..{a}");
            let out = exec
                .run_with(
                    Some(root),
                    &["diff", "--name-only", "-z", &range],
                    quiet_allow(),
                )
                .await;
            if let Ok(o) = out {
                files = o
                    .stdout_utf8()
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .count() as u32;
            }
        }
    }
    Ok(UpdateResult {
        outcome: UpdateOutcome::Operation(op_outcome),
        commits,
        files,
        before,
        after,
        restore,
        saved_changes_kept,
        force_pushed,
    })
}

/// One repository's row of a multi-root Update Project.
#[derive(Debug, Clone)]
pub struct RootUpdateResult {
    /// Repository root.
    pub root: String,
    /// Repository name (directory name).
    pub name: String,
    pub result: UpdateResult,
}

/// Update Project over all repositories (merge / rebase / branchDefault),
/// returning the per-repository results in order.
pub async fn update_project(
    exec: &GitExecutor,
    roots: &[PathBuf],
    choice: UpdateMethodChoice,
    policy: CleanWorkingTreePolicy,
    shelf: Option<std::sync::Arc<dyn ShelfBackend>>,
) -> Result<Vec<RootUpdateResult>, CoreError> {
    let mut results = Vec::new();
    for root in roots {
        let method = method_for(exec, root, choice).await?;
        // Repositories with an unfinished operation or unmerged files are
        // skipped with an error outcome, like the reference.
        if engine::detect_operation(exec, root).await != OngoingOperation::None
            || !engine::conflicted_files(exec, root).await.is_empty()
        {
            results.push(RootUpdateResult {
                root: root.to_string_lossy().into_owned(),
                name: repo_name(root),
                result: UpdateResult {
                    outcome: UpdateOutcome::Operation(OperationOutcome::Error {
                        output: "Can't update: You have unfinished operation. These conflicts must be resolved before update.".into(),
                        error: git_error("update", "unfinished operation in progress"),
                    }),
                    commits: 0,
                    files: 0,
                    before: engine::rev_parse(exec, root, "HEAD").await,
                    after: None,
                    restore: None,
                    saved_changes_kept: false,
                    force_pushed: None,
                },
            });
            continue;
        }
        let mut saver = make_saver(policy, shelf.clone());
        let result = match saver.as_mut() {
            Some(boxed) => update_repository(exec, root, method, Some(boxed.as_mut())).await?,
            None => update_repository(exec, root, method, None).await?,
        };
        results.push(RootUpdateResult {
            root: root.to_string_lossy().into_owned(),
            name: repo_name(root),
            result,
        });
    }
    Ok(results)
}

/// A host-only confirmation, never reconstructed from webview parameters.
/// Do not log this structure: the effective fetch URL can contain credentials.
#[derive(PartialEq, Eq)]
pub struct ResetPreview {
    root: PathBuf,
    git_dir: PathBuf,
    identity: [DirectoryId; 2],
    branch: String,
    head: String,
    upstream: String,
    target: String,
    remote: String,
    merge: String,
    url: Vec<u8>,
}

#[cfg(unix)]
type DirectoryId = (u64, u64);
#[cfg(not(unix))]
type DirectoryId = std::time::SystemTime;

fn directory_id(path: &Path) -> std::io::Result<DirectoryId> {
    let metadata = path.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    metadata.created()
}

fn stale_reset() -> CoreError {
    CoreError::Invalid("Reset target changed. Please preview the branch again.".into())
}

impl ResetPreview {
    pub fn branch(&self) -> &str {
        &self.branch
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    pub fn upstream(&self) -> &str {
        &self.upstream
    }
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Resolve full names from the actual branch; short names can collide with tags.
    pub async fn read(exec: &GitExecutor, root: &Path) -> Result<Self, CoreError> {
        let root = root.canonicalize()?;
        let query = async |args: &[&str]| -> Result<String, CoreError> {
            let out = exec.run_with(Some(&root), args, quiet_allow()).await?;
            if out.exit_code != 0 {
                return Err(stale_reset());
            }
            let output = String::from_utf8(out.stdout).map_err(|_| stale_reset())?;
            Ok(output.strip_suffix('\n').unwrap_or(&output).to_owned())
        };
        let dirs = query(&["rev-parse", "--show-toplevel", "--absolute-git-dir"]).await?;
        let (top, git_dir) = dirs.split_once('\n').ok_or_else(stale_reset)?;
        if Path::new(top).canonicalize()? != root {
            return Err(stale_reset());
        }
        let git_dir = Path::new(git_dir).canonicalize()?;
        let identity = [directory_id(&root)?, directory_id(&git_dir)?];
        let reference = query(&["symbolic-ref", "-q", "HEAD"]).await?;
        let branch = reference
            .strip_prefix("refs/heads/")
            .ok_or_else(stale_reset)?;
        let info = query(&["for-each-ref", "--format=%(refname)%00%(objectname)%00%(upstream)%00%(upstream:remotename)%00%(upstream:remoteref)", &reference]).await?;
        let fields = info.split('\0').collect::<Vec<_>>();
        let [name, head, upstream, remote, merge] = fields.as_slice() else {
            return Err(stale_reset());
        };
        if *name != reference || remote.is_empty() || !merge.starts_with("refs/heads/") {
            return Err(stale_reset());
        }
        let url = if *remote == "." {
            if *upstream != *merge {
                return Err(stale_reset());
            }
            Vec::new()
        } else {
            if !upstream.starts_with("refs/remotes/") {
                return Err(stale_reset());
            }
            let url = exec
                .run_with(
                    Some(&root),
                    &["remote", "get-url", "--", remote],
                    quiet_allow(),
                )
                .await?;
            if url.exit_code != 0 || url.stdout.is_empty() {
                return Err(stale_reset());
            }
            url.stdout
        };
        let tip = query(&[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(symref)",
            upstream,
        ])
        .await?;
        let fields = tip.split('\0').collect::<Vec<_>>();
        let [tracked, target, ""] = fields.as_slice() else {
            return Err(stale_reset());
        };
        if tracked != upstream {
            return Err(stale_reset());
        }
        Ok(Self {
            root,
            git_dir,
            identity,
            branch: branch.into(),
            head: (*head).into(),
            upstream: (*upstream).into(),
            target: (*target).into(),
            remote: (*remote).into(),
            merge: (*merge).into(),
            url,
        })
    }
}

/// The Reset and Update Project dialogs both review a single upstream.
async fn fetch_tracking(exec: &GitExecutor, preview: &ResetPreview) -> Result<(), CoreError> {
    let spec = format!("+{}:{}", preview.merge, preview.upstream);
    exec.run(
        Some(&preview.root),
        &[
            "-c",
            &format!("remote.{}.followRemoteHEAD=never", preview.remote),
            "fetch",
            "--no-prune-tags",
            "--no-tags",
            "--no-prune",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--refmap=",
            "--",
            &preview.remote,
            &spec,
        ],
    )
    .await?;
    Ok(())
}

/// Update Project accepts new commits from the reviewed upstream but must
/// never integrate them into another checkout, even during a slow fetch.
pub async fn update_reviewed(
    exec: &GitExecutor,
    preview: &ResetPreview,
    method: UpdateMethod,
    policy: CleanWorkingTreePolicy,
    still_open: impl Fn() -> bool,
) -> Result<UpdateResult, CoreError> {
    let root = &preview.root;
    let validate = async || {
        let stale = || CoreError::Invalid("Update target changed. Reopen Update Project.".into());
        let mut live = ResetPreview::read(exec, root).await.map_err(|_| stale())?;
        // Unlike Reset, a current tip on the same upstream is expected here.
        let target = std::mem::replace(&mut live.target, preview.target.clone());
        if &live != preview || !still_open() {
            return Err(stale());
        }
        engine::ensure_operation_idle(exec, root).await?;
        Ok(target)
    };
    let mut target = validate().await?;
    if preview.remote != "." {
        fetch_tracking(exec, preview).await?;
        target = validate().await?;
    }
    let mut saver = make_saver(policy, None);
    // Integrate by immutable OID: a tag or local branch can have the same
    // short name as either the current branch or its upstream.
    let mut result = match saver.as_mut() {
        Some(boxed) => {
            integrate_update(exec, root, method, Some(boxed.as_mut()), target, None).await?
        }
        None => integrate_update(exec, root, method, None, target, None).await?,
    };
    if let UpdateOutcome::Operation(OperationOutcome::Conflicts {
        output,
        saved_changes_kept: true,
        ..
    }) = &mut result.outcome
    {
        if let Some(saver) = saver {
            output.push_str(&format!(
                "\nLocal changes left in {} until the operation finishes.",
                saver.recovery_label()
            ));
        }
    }
    Ok(result)
}

/// Fetch only the reviewed ref. If it advanced, the fresh tracking ref is
/// available for a new preview, but no local branch or worktree is reset.
pub async fn reset_to_remote_branch(
    exec: &GitExecutor,
    preview: ResetPreview,
    still_open: impl Fn() -> bool,
) -> Result<ResetRemoteResult, CoreError> {
    let root = &preview.root;
    let validate = async || {
        if ResetPreview::read(exec, root).await.ok().as_ref() != Some(&preview) || !still_open() {
            return Err(stale_reset());
        }
        Ok(())
    };
    validate().await?;
    if preview.remote != "." {
        fetch_tracking(exec, &preview).await?;
        validate().await?;
    }
    // Keep checkout's dirty-file protections and do not reconfigure tracking.
    // An external process can still race Git after the last validation.
    let outcome = engine::run_conflict_aware(
        exec,
        root,
        &[
            "checkout",
            "--no-overwrite-ignore",
            "--no-track",
            "-B",
            &preview.branch,
            &preview.target,
            "--",
        ],
        &RunOptions::default(),
    )
    .await?;
    let after = engine::rev_parse(exec, root, "HEAD").await;
    Ok(ResetRemoteResult {
        outcome: UpdateOutcome::Operation(outcome),
        before: Some(preview.head),
        after,
    })
}

/// Result of `reset_to_remote_branch`.
#[derive(Debug, Clone)]
pub struct ResetRemoteResult {
    pub outcome: UpdateOutcome,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Result kind of [`update_force_pushed_branch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcePushedStatus {
    /// The branch was reset and the local commits cherry-picked again.
    Success,
    /// Nothing to do (no branch / no tracked remote).
    Nothing,
    /// Some local commits could not be cherry-picked; the backup branch is
    /// kept.
    Incomplete,
    /// A git step failed.
    Error,
    /// Local merge commits exist: a regular update was done instead.
    Regular,
}

/// Result of [`update_force_pushed_branch`] (port of
/// `ForcePushedUpdateResult`).
#[derive(Debug)]
pub struct ForcePushedUpdateResult {
    pub status: ForcePushedStatus,
    /// Backup branch with the old local commits; kept when not all of them
    /// could be cherry-picked.
    pub backup: Option<String>,
    pub error: Option<CoreError>,
    pub update: Option<UpdateResult>,
    pub cherry_pick: Option<OperationOutcome>,
    pub restore: Option<OperationOutcome>,
}

/// IntelliJ's "Update Force-Pushed Branch": back up the current branch,
/// hard-reset it to the fetched tracked branch and cherry-pick the local
/// commits again. With merge commits among the local commits a regular
/// update is done instead.
pub async fn update_force_pushed_branch(
    exec: &GitExecutor,
    root: &Path,
    method: UpdateMethod,
    mut saver: Option<&mut dyn ChangesSaver>,
) -> Result<ForcePushedUpdateResult, CoreError> {
    let branch = engine::current_branch(exec, root).await;
    let Some(branch) = branch else {
        return Ok(nothing());
    };
    let upstream = exec
        .run_with(
            Some(root),
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
            quiet_allow(),
        )
        .await?;
    if upstream.exit_code != 0 {
        return Ok(nothing());
    }
    let up = upstream.stdout_utf8().trim().to_string();
    let remote = engine::get_config(exec, root, &format!("branch.{branch}.remote")).await;
    if remote.is_none() || remote.as_deref() == Some(".") {
        return Ok(nothing());
    }
    // Local commits relative to the tracked branch as it was known before
    // fetching.
    let range = format!("{up}..{branch}");
    let log = exec
        .run_with(
            Some(root),
            &["log", "--format=%H %P", &range],
            quiet_allow(),
        )
        .await?;
    let local: Vec<Vec<String>> = log
        .stdout_utf8()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split(' ').map(str::to_string).collect())
        .collect();
    if local.iter().any(|c| c.len() > 2) {
        // Merge commits: a regular update instead.
        let update = update_repository(exec, root, method, saver).await?;
        return Ok(ForcePushedUpdateResult {
            status: ForcePushedStatus::Regular,
            backup: None,
            error: None,
            update: Some(update),
            cherry_pick: None,
            restore: None,
        });
    }
    let backup = if !local.is_empty() {
        let name = format!("{branch}-{}", random_id());
        exec.run(Some(root), &["branch", &name, "HEAD"]).await?;
        Some(name)
    } else {
        None
    };
    let remote_name = remote.expect("checked above");
    let f = fetch(
        exec,
        root,
        &FetchRemote::One(remote_name.clone()),
        false,
        &RunOptions::default(),
    )
    .await?;
    if !f.ok {
        delete_backup(exec, root, &backup).await;
        return Ok(ForcePushedUpdateResult {
            status: ForcePushedStatus::Error,
            backup,
            error: Some(CoreError::from(
                f.error.unwrap_or_else(|| git_error("fetch", &f.output)),
            )),
            update: None,
            cherry_pick: None,
            restore: None,
        });
    }
    let mut saved = false;
    if let Some(saver) = saver.as_deref_mut() {
        saved = saver.save(exec, root, "update").await?;
    }
    let reset = exec
        .run_with(Some(root), &["reset", "--hard", &up], quiet_allow())
        .await?;
    if reset.exit_code != 0 {
        let restore = if saved {
            Some(
                saver
                    .as_deref_mut()
                    .expect("saved implies saver")
                    .restore(exec, root)
                    .await?,
            )
        } else {
            None
        };
        return Ok(ForcePushedUpdateResult {
            status: ForcePushedStatus::Error,
            backup,
            error: Some(CoreError::from(crate::error::GitError {
                repo_root: Some(root.to_string_lossy().into_owned()),
                args: vec!["reset".into(), "--hard".into(), up.clone()],
                exit_code: Some(reset.exit_code),
                stdout: reset.stdout_utf8(),
                stderr: reset.stderr.clone(),
                message: reset.stderr.trim().to_string(),
            })),
            update: None,
            cherry_pick: None,
            restore,
        });
    }
    let mut cherry_pick = None;
    if !local.is_empty() {
        let mut hashes: Vec<String> = local.iter().map(|c| c[0].clone()).collect();
        hashes.reverse();
        let arg_refs: Vec<&str> = std::iter::once("cherry-pick")
            .chain(hashes.iter().map(String::as_str))
            .collect();
        let outcome =
            engine::run_conflict_aware(exec, root, &arg_refs, &RunOptions::default()).await?;
        if !outcome.is_success() {
            return Ok(ForcePushedUpdateResult {
                status: ForcePushedStatus::Incomplete,
                backup,
                error: None,
                update: None,
                cherry_pick: Some(outcome),
                restore: None,
            });
        }
        cherry_pick = Some(outcome);
        delete_backup(exec, root, &backup).await;
    }
    let restore = if saved {
        let r = saver
            .as_deref_mut()
            .expect("saved implies saver")
            .restore(exec, root)
            .await?;
        Some(r)
    } else {
        None
    };
    Ok(ForcePushedUpdateResult {
        status: ForcePushedStatus::Success,
        backup: None,
        error: None,
        update: None,
        cherry_pick,
        restore,
    })
}

fn nothing() -> ForcePushedUpdateResult {
    ForcePushedUpdateResult {
        status: ForcePushedStatus::Nothing,
        backup: None,
        error: None,
        update: None,
        cherry_pick: None,
        restore: None,
    }
}

fn skipped(reason: &str) -> UpdateResult {
    UpdateResult {
        outcome: UpdateOutcome::Skipped {
            reason: reason.to_string(),
        },
        commits: 0,
        files: 0,
        before: None,
        after: None,
        restore: None,
        saved_changes_kept: false,
        force_pushed: None,
    }
}

async fn delete_backup(exec: &GitExecutor, root: &Path, backup: &Option<String>) {
    if let Some(name) = backup {
        let _ = exec
            .run_with(Some(root), &["branch", "-D", name], quiet_allow())
            .await;
    }
}

fn repo_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn random_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:08x}-{:04x}", nanos, std::process::id() & 0xffff)
}

fn quiet_allow() -> crate::exec::ExecOptions {
    crate::exec::ExecOptions {
        quiet: true,
        allow_failure: true,
        ..Default::default()
    }
}

fn git_error(command: &str, message: &str) -> crate::error::GitError {
    crate::error::GitError {
        repo_root: None,
        args: vec![command.to_string()],
        exit_code: Some(1),
        stdout: String::new(),
        stderr: message.to_string(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::test_support::*;

    /// A bare remote, a pushing clone `a` (tracking origin/master) and a
    /// second clone `b` for remote-side changes.
    async fn remote_setup(tag: &str) -> (TempDir, TempDir, TempDir, GitExecutor) {
        let bare = TempDir::new(&format!("{tag}-bare"));
        let a = TempDir::new(&format!("{tag}-a"));
        let b = TempDir::new(&format!("{tag}-b"));
        let exec = test_executor();
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        init_repo(&exec, a.path()).await;
        commit_file(&exec, a.path(), "base", "base").await;
        exec.run(
            Some(a.path()),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "master"]).await;
        crate::ops::remote::clone_repo(
            &exec,
            &bare.path().to_string_lossy(),
            b.path(),
            None,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        init_repo(&exec, b.path()).await;
        (bare, a, b, exec)
    }

    /// A real shelf backend: shelve snapshots `git diff HEAD` and reverts
    /// the working tree, unshelve applies the patch back.
    struct PatchShelf {
        patch: std::sync::Mutex<String>,
        calls: std::sync::Mutex<Vec<&'static str>>,
    }

    impl ShelfBackend for PatchShelf {
        fn shelve<'a>(
            &'a self,
            root: &'a Path,
            _name: &'a str,
        ) -> BoxFuture<'a, Result<String, CoreError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push("shelve");
                let exec = test_executor();
                let out = exec.run(Some(root), &["diff", "HEAD"]).await?;
                *self.patch.lock().unwrap() = out.stdout_utf8();
                exec.run(Some(root), &["checkout", "--", "."]).await?;
                Ok("shelf-1".into())
            })
        }

        fn unshelve<'a>(
            &'a self,
            root: &'a Path,
            _id: &'a str,
        ) -> BoxFuture<'a, Result<UnshelveResult, CoreError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push("unshelve");
                let exec = test_executor();
                let patch = self.patch.lock().unwrap().clone();
                let opts = crate::exec::ExecOptions {
                    input: Some(patch.into_bytes()),
                    ..Default::default()
                };
                exec.run_with(Some(root), &["apply", "-"], opts).await?;
                Ok(UnshelveResult {
                    ok: true,
                    conflicts: vec![],
                })
            })
        }
    }

    #[tokio::test]
    async fn explicit_update_rebase_checks_files_left_by_the_saver_before_replay() {
        let (_bare, a, b, exec) = remote_setup("intermediate-secret").await;
        std::fs::write(b.path().join(".gitignore"), "secret.txt\n").unwrap();
        commit_all(&exec, b.path(), "start ignoring secret").await;
        sh(&exec, b.path(), &["push", "-q"]).await;

        let root = a.path();
        commit_file(&exec, root, "secret", "tracked only during replay").await;
        sh(&exec, root, &["mv", "secret.txt", "archived.txt"]).await;
        commit_all(&exec, root, "move tracked file").await;
        std::fs::write(root.join("secret.txt"), b"private\0bytes").unwrap();
        let preview = ResetPreview::read(&exec, root).await.unwrap();
        let update = async |policy| {
            update_reviewed(&exec, &preview, UpdateMethod::Rebase, policy, || true)
                .await
                .unwrap()
        };

        // A tracked-only stash may have nothing to save, or may save and
        // need to restore another edit. Neither case protects secret.txt.
        for dirty in [false, true] {
            let content = if dirty { "tracked draft\n" } else { "base\n" };
            if dirty {
                std::fs::write(root.join("base.txt"), content).unwrap();
            }
            let result = update(CleanWorkingTreePolicy::Stash).await;
            assert_eq!(
                std::fs::read(root.join("secret.txt")).unwrap(),
                b"private\0bytes"
            );
            assert_eq!(
                std::fs::read(root.join("archived.txt")).unwrap(),
                b"secret\n"
            );
            assert_eq!(
                std::fs::read(root.join("base.txt")).unwrap(),
                content.as_bytes()
            );
            assert_eq!(
                sh(&exec, root, &["rev-parse", "HEAD"]).await,
                preview.head()
            );
            assert!(!result.outcome.is_success());
            assert!(result.outcome.output().contains("untracked"));
            assert_eq!(result.commits, 0);
            assert_eq!(result.restore.is_some_and(|o| o.is_success()), dirty);
        }

        // The Shelve fallback includes untracked files, so integration can
        // safely proceed and recover both the draft and the private bytes.
        let result = update(CleanWorkingTreePolicy::Shelve).await;
        assert!(result.outcome.is_success(), "{}", result.outcome.output());
        assert!(result.restore.is_some_and(|o| o.is_success()));
        assert_eq!(
            sh(&exec, root, &["rev-parse", "HEAD~2"]).await,
            sh(&exec, b.path(), &["rev-parse", "HEAD"]).await
        );
        assert_eq!(
            std::fs::read(root.join("secret.txt")).unwrap(),
            b"private\0bytes"
        );
        assert_eq!(
            std::fs::read(root.join("archived.txt")).unwrap(),
            b"secret\n"
        );
        assert_eq!(
            std::fs::read(root.join("base.txt")).unwrap(),
            b"tracked draft\n"
        );
    }

    async fn check_autostash_ignore_change(method: UpdateMethod) {
        let (_bare, a, b, exec) = remote_setup("dirty-ignore").await;
        commit_file(&exec, b.path(), "secret", "incoming").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        let remote = sh(&exec, b.path(), &["rev-parse", "HEAD"]).await;
        std::fs::write(a.path().join(".gitignore"), "secret.txt\n").unwrap();
        commit_all(&exec, a.path(), "ignore secret").await;
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        std::fs::write(a.path().join(".gitignore"), "# local\n").unwrap();
        std::fs::write(a.path().join("secret.txt"), b"private\0bytes").unwrap();
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["ls-files", "--others", "--exclude-standard"]
            )
            .await,
            "secret.txt"
        );
        let index = std::fs::read(a.path().join(".git/index")).unwrap();

        let result = update_repository(&exec, a.path(), method, None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(a.path().join("secret.txt")).unwrap(),
            b"private\0bytes"
        );
        assert!(!result.outcome.is_success());
        assert!(result.outcome.output().contains("untracked"));
        assert_eq!(result.commits, 0);
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "origin/master"]).await,
            remote
        );
        assert_eq!(std::fs::read(a.path().join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(a.path().join(".gitignore")).unwrap(),
            b"# local\n"
        );
        assert_eq!(sh(&exec, a.path(), &["stash", "list"]).await, "");
    }

    #[tokio::test]
    async fn autostash_merge_does_not_overwrite_a_newly_ignored_file() {
        check_autostash_ignore_change(UpdateMethod::Merge).await;
    }

    #[tokio::test]
    async fn autostash_rebase_does_not_overwrite_a_newly_ignored_file() {
        check_autostash_ignore_change(UpdateMethod::Rebase).await;
    }

    #[tokio::test]
    async fn ignored_collision_blocks_reviewed_rebase_before_stashing() {
        let (_bare, a, b, exec) = remote_setup("ignored-reviewed").await;
        commit_file(&exec, a.path(), "mine", "mine").await;
        let preview = ResetPreview::read(&exec, a.path()).await.unwrap();
        commit_file(&exec, b.path(), "secret", "incoming").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join(".git/info/exclude"), "secret.txt\n").unwrap();
        std::fs::write(a.path().join("secret.txt"), b"private\x00bytes").unwrap();
        std::fs::write(a.path().join("base.txt"), "staged\n").unwrap();
        sh(&exec, a.path(), &["add", "base.txt"]).await;
        std::fs::write(a.path().join("base.txt"), "unstaged\n").unwrap();
        let index = std::fs::read(a.path().join(".git/index")).unwrap();

        let result = update_reviewed(
            &exec,
            &preview,
            UpdateMethod::Rebase,
            CleanWorkingTreePolicy::Stash,
            || true,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(a.path().join("secret.txt")).unwrap(),
            b"private\x00bytes"
        );
        assert!(!result.outcome.is_success());
        assert!(result.outcome.output().contains("ignored files"));
        assert_eq!(result.commits, 0);
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "HEAD"]).await,
            preview.head()
        );
        assert_eq!(std::fs::read(a.path().join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(a.path().join("base.txt")).unwrap(),
            b"unstaged\n"
        );
        assert_eq!(sh(&exec, a.path(), &["stash", "list"]).await, "");
    }

    #[tokio::test]
    async fn ignored_collision_reports_only_the_blocked_update_root() {
        let (_bare, a, b, exec) = remote_setup("ignored-merge").await;
        commit_file(&exec, b.path(), "secret", "incoming").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join(".git/info/exclude"), "secret.txt\n").unwrap();
        std::fs::write(a.path().join("secret.txt"), "private\n").unwrap();
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        let (other_bare, other, sender, _) = remote_setup("ordinary-merge").await;
        commit_file(&exec, sender.path(), "public", "ordinary").await;
        sh(&exec, sender.path(), &["push", "-q"]).await;

        let results = update_project(
            &exec,
            &[a.path().to_path_buf(), other.path().to_path_buf()],
            UpdateMethodChoice::Merge,
            CleanWorkingTreePolicy::AutoStash,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(a.path().join("secret.txt")).unwrap(),
            b"private\n"
        );
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].root, a.path().to_string_lossy());
        assert!(!results[0].result.outcome.is_success());
        assert!(results[0].result.outcome.output().contains("ignored files"));
        assert_eq!(results[1].root, other.path().to_string_lossy());
        assert!(results[1].result.outcome.is_success());
        assert_eq!(
            sh(&exec, other.path(), &["rev-parse", "HEAD"]).await,
            sh(&exec, other_bare.path(), &["rev-parse", "HEAD"]).await
        );
        assert_eq!(
            std::fs::read(other.path().join("public.txt")).unwrap(),
            b"public\n"
        );
    }

    #[tokio::test]
    async fn ignored_collision_rechecked_after_shelving_restores_ignore_rules() {
        let (_bare, a, b, exec) = remote_setup("ignored-shelf").await;
        commit_file(&exec, b.path(), "secret", "incoming").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join(".gitignore"), "secret.txt\n").unwrap();
        commit_all(&exec, a.path(), "ignore secret").await;
        std::fs::write(a.path().join(".gitignore"), "# edited\n").unwrap();
        std::fs::write(a.path().join("secret.txt"), "private\n").unwrap();
        let shelf = std::sync::Arc::new(PatchShelf {
            patch: std::sync::Mutex::new(String::new()),
            calls: std::sync::Mutex::new(vec![]),
        });
        let mut saver = ShelveSaver::new(shelf.clone(), true);
        let result = update_repository(&exec, a.path(), UpdateMethod::Merge, Some(&mut saver))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(a.path().join("secret.txt")).unwrap(),
            b"private\n"
        );
        assert!(!result.outcome.is_success());
        assert!(result.outcome.output().contains("ignored files"));
        assert_eq!(result.commits, 0);
        assert_eq!(subjects(&exec, a.path()).await, ["ignore secret", "base"]);
        assert_eq!(
            std::fs::read(a.path().join(".gitignore")).unwrap(),
            b"# edited\n"
        );
        assert_eq!(*shelf.calls.lock().unwrap(), ["shelve", "unshelve"]);
        assert!(result.restore.is_some_and(|o| o.is_success()));
    }

    #[tokio::test]
    async fn a_shelf_backend_is_used_instead_of_autostash() {
        let (_bare, a, b, exec) = remote_setup("shelve").await;
        commit_file(&exec, b.path(), "remote", "remote").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join("base.txt"), "base\nlocal\n").unwrap();

        let shelf = std::sync::Arc::new(PatchShelf {
            patch: std::sync::Mutex::new(String::new()),
            calls: std::sync::Mutex::new(vec![]),
        });
        let mut saver = ShelveSaver::new(shelf.clone(), true);
        let up = update_repository(&exec, a.path(), UpdateMethod::Rebase, Some(&mut saver))
            .await
            .unwrap();
        assert!(up.outcome.is_success(), "{}", up.outcome.output());
        let calls = shelf.calls.lock().unwrap().clone();
        assert_eq!(calls, vec!["shelve", "unshelve"]);
        assert!(
            std::fs::read_to_string(a.path().join("base.txt"))
                .unwrap()
                .contains("local"),
            "the shelved patch was applied back"
        );
    }

    #[tokio::test]
    async fn force_pushed_tracked_branch_is_detected_and_updated_by_cherry_picking() {
        let (_bare, a, b, exec) = remote_setup("forcepush").await;
        commit_file(&exec, b.path(), "one", "one").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        sh(&exec, a.path(), &["pull", "-q", "--no-rebase"]).await;
        // b rewrites history: amend "one" and force-push.
        std::fs::write(b.path().join("one.txt"), "one-amended\n").unwrap();
        sh(
            &exec,
            b.path(),
            &["commit", "-qa", "--amend", "-m", "one (amended)"],
        )
        .await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        // A plain update detects the force push.
        let probe = update_repository(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert!(probe.force_pushed.is_some(), "force push detected on fetch");
        // Undo the merge the plain update performed; a has one local
        // commit on the old history.
        sh(&exec, a.path(), &["reset", "-q", "--hard", "origin/master"]).await;
        commit_file(&exec, a.path(), "mine", "mine").await;

        let r = update_force_pushed_branch(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert_eq!(r.status, ForcePushedStatus::Success);
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["mine", "one (amended)", "base"]
        );
        assert_eq!(
            sh(&exec, a.path(), &["branch", "--list", "master-*"]).await,
            "",
            "the backup branch is deleted"
        );
    }

    #[tokio::test]
    async fn reset_to_the_remote_branch_drops_local_commits() {
        let (bare, a, b, exec) = remote_setup("reset").await;
        commit_file(&exec, b.path(), "remote", "remote").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "local", "local").await;

        sh(&exec, a.path(), &["fetch", "origin"]).await;
        let preview = ResetPreview::read(&exec, a.path()).await.unwrap();
        let r = reset_to_remote_branch(&exec, preview, || true)
            .await
            .unwrap();
        assert!(r.outcome.is_success(), "{}", r.outcome.output());
        assert_eq!(subjects(&exec, a.path()).await, vec!["remote", "base"]);
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "HEAD"]).await,
            sh(&exec, bare.path(), &["rev-parse", "master"]).await
        );
        assert_eq!(
            exec.run(Some(a.path()), &["show", ":remote.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "remote\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("remote.txt")).unwrap(),
            b"remote\n"
        );
        assert!(!a.path().join("local.txt").exists());
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-parse", "--abbrev-ref", "@{upstream}"]
            )
            .await,
            "origin/master"
        );
    }

    #[tokio::test]
    async fn update_via_merge_keeps_local_changes_with_autostash() {
        let (_bare, a, b, exec) = remote_setup("autostash").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;
        std::fs::write(a.path().join("base.txt"), "base\ndirty\n").unwrap();

        let up = update_repository(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert!(up.outcome.is_success(), "{}", up.outcome.output());
        assert!(
            sh(&exec, a.path(), &["log", "-1", "--format=%s"])
                .await
                .starts_with("Merge"),
            "merge commit created"
        );
        assert!(
            std::fs::read_to_string(a.path().join("base.txt"))
                .unwrap()
                .contains("dirty"),
            "local changes survive (autostash)"
        );
    }

    #[tokio::test]
    async fn update_project_runs_over_multiple_roots_and_branch_default() {
        let (_bare, a, b, exec) = remote_setup("multi").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        let c = TempDir::new("multi-c");
        // A repo without a tracked branch: skipped with the reason.
        init_repo(&exec, c.path()).await;
        commit_file(&exec, c.path(), "solo", "solo").await;

        let results = update_project(
            &exec,
            &[a.path().to_path_buf(), c.path().to_path_buf()],
            UpdateMethodChoice::BranchDefault,
            CleanWorkingTreePolicy::AutoStash,
            None,
        )
        .await
        .unwrap();
        assert_eq!(results.len(), 2);
        assert!(
            results[0].result.outcome.is_success(),
            "{}",
            results[0].result.outcome.output()
        );
        assert_eq!(results[0].result.commits, 1);
        match &results[1].result.outcome {
            UpdateOutcome::Skipped { reason } => assert_eq!(reason, "no tracked branch"),
            other => panic!("expected skip, got {other:?}"),
        }

        // branchDefault honours pull.rebase=true: the update rebases.
        exec.run(Some(a.path()), &["config", "pull.rebase", "true"])
            .await
            .unwrap();
        commit_file(&exec, b.path(), "x2", "from b 2").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        let method = method_for(&exec, a.path(), UpdateMethodChoice::BranchDefault)
            .await
            .unwrap();
        assert_eq!(method, UpdateMethod::Rebase);
    }

    /// A repository without a remote or tracked branch.
    async fn standalone_repo(tag: &str) -> (TempDir, GitExecutor) {
        let dir = TempDir::new(tag);
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        commit_file(&exec, dir.path(), "solo", "solo").await;
        (dir, exec)
    }

    #[tokio::test]
    async fn update_repository_skips_a_detached_head_and_a_branch_without_upstream() {
        let (_bare, a, _b, exec) = remote_setup("skip-update").await;
        let (solo, _) = standalone_repo("skip-solo").await;
        match update_repository(&exec, solo.path(), UpdateMethod::Merge, None)
            .await
            .unwrap()
            .outcome
        {
            UpdateOutcome::Skipped { reason } => assert_eq!(reason, "no tracked branch"),
            other => panic!("expected skip, got {other:?}"),
        }
        sh(&exec, a.path(), &["checkout", "-q", "--detach", "HEAD"]).await;
        match update_repository(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap()
            .outcome
        {
            UpdateOutcome::Skipped { reason } => assert_eq!(reason, "detached HEAD"),
            other => panic!("expected skip, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_repository_is_a_noop_when_there_is_nothing_to_fetch() {
        let (_bare, a, _b, exec) = remote_setup("noop-update").await;
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        let up = update_repository(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert!(up.outcome.is_success(), "{}", up.outcome.output());
        assert_eq!(up.commits, 0);
        assert_eq!(up.files, 0);
        assert_eq!(up.before.as_deref(), Some(head.as_str()));
        assert_eq!(up.after.as_deref(), Some(head.as_str()));
        assert!(up.restore.is_none());
        assert!(!up.saved_changes_kept);
        assert!(up.force_pushed.is_none());
        assert_eq!(subjects(&exec, a.path()).await, vec!["base"]);
    }

    #[tokio::test]
    async fn thrown_update_and_failed_restore_keep_both_errors_and_checkpoint_identity() {
        let (dir, exec) = make_repo("update-thrown", &["base"]).await;
        let root = dir.path();
        std::fs::write(root.join("base.txt"), b"recover me\n").unwrap();
        let mut saver = StashSaver::new(false);
        assert!(saver.save(&exec, root, "update").await.unwrap());
        let checkpoint = sh(&exec, root, &["rev-parse", "refs/stash"]).await;
        let mut op = Err(CoreError::Other("interrupted update".into()));
        // Simulate loss of the Git executable before checking operation state.
        let unavailable = test_executor();
        unavailable.set_git_path(Some(root.join("missing-git").to_str().unwrap()));
        let err = engine::restore_after_operation(&unavailable, root, &mut saver, &mut op)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("interrupted update")
                && err.contains("No restore attempted")
                && err.contains(&checkpoint),
            "{err}"
        );
        assert_eq!(
            sh(&exec, root, &["rev-parse", "refs/stash"]).await,
            checkpoint
        );
        assert_eq!(std::fs::read(root.join("base.txt")).unwrap(), b"base\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_hook_error_keeps_the_checkpoint_while_merge_is_pending() {
        use std::os::unix::fs::PermissionsExt;
        let (_bare, a, b, exec) = remote_setup("hook-pending").await;
        let root = a.path();
        commit_file(&exec, b.path(), "remote", "remote").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, root, "local", "local").await;
        std::fs::write(root.join("base.txt"), b"saved edit\n").unwrap();
        let head = sh(&exec, root, &["rev-parse", "HEAD"]).await;
        let hook = root.join(".git/hooks/pre-merge-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\necho reject-merge >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        sh(&exec, root, &["config", "core.hooksPath", ".git/hooks"]).await;

        let mut saver = StashSaver::new(false);
        let result = update_repository(&exec, root, UpdateMethod::Merge, Some(&mut saver)).await;
        assert_eq!(
            engine::detect_operation(&exec, root).await,
            OngoingOperation::Merge
        );
        assert_eq!(sh(&exec, root, &["rev-parse", "HEAD"]).await, head);
        assert_eq!(std::fs::read(root.join("base.txt")).unwrap(), b"base\n");
        assert_eq!(sh(&exec, root, &["show", ":base.txt"]).await, "base");
        assert_eq!(sh(&exec, root, &["show", ":remote.txt"]).await, "remote");
        let checkpoint = sh(&exec, root, &["rev-parse", "refs/stash"]).await;
        assert_eq!(
            sh(&exec, root, &["show", "refs/stash:base.txt"]).await,
            "saved edit"
        );
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("reject-merge")
                && message.contains(&checkpoint)
                && message.contains("in progress"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn update_repository_keeps_the_saved_changes_when_the_merge_conflicts() {
        let (_bare, a, b, exec) = remote_setup("update-conflict").await;
        std::fs::write(b.path().join("base.txt"), "remote\n").unwrap();
        sh(&exec, b.path(), &["commit", "-qam", "remote change"]).await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        // A committed conflicting change plus an uncommitted one, so the
        // saver has something to keep.
        std::fs::write(a.path().join("base.txt"), "local\n").unwrap();
        sh(&exec, a.path(), &["commit", "-qam", "local change"]).await;
        std::fs::write(a.path().join("base.txt"), "local\ndirty\n").unwrap();

        let mut saver = StashSaver::new(false);
        let up = update_repository(&exec, a.path(), UpdateMethod::Merge, Some(&mut saver))
            .await
            .unwrap();
        match &up.outcome {
            UpdateOutcome::Operation(OperationOutcome::Conflicts { files, .. }) => {
                assert_eq!(files, &vec!["base.txt".to_string()])
            }
            other => panic!("expected a conflict outcome, got {other:?}"),
        }
        // IntelliJ keeps the changes saved while the merge is open.
        assert!(up.saved_changes_kept);
        assert!(up.files == 0, "a conflicted merge counts no changed files");
        assert!(up.restore.is_none());
        assert!(up.commits >= 1);
        assert!(sh(&exec, a.path(), &["stash", "list"])
            .await
            .contains("Uncommitted changes before update"));
        assert_eq!(
            engine::detect_operation(&exec, a.path()).await,
            OngoingOperation::Merge
        );
        // Aborting the merge leaves the branch as it was.
        engine::abort_operation(&exec, a.path()).await.unwrap();
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["local change", "base"]
        );
        assert_eq!(
            std::fs::read_to_string(a.path().join("base.txt")).unwrap(),
            "local\n"
        );
    }

    #[tokio::test]
    async fn update_repository_rebase_replays_the_local_commit() {
        let (_bare, a, b, exec) = remote_setup("update-rebase").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;

        let old = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        sh(&exec, a.path(), &["branch", "neighbor"]).await;
        sh(&exec, a.path(), &["config", "rebase.updateRefs", "true"]).await;

        let up = update_repository(&exec, a.path(), UpdateMethod::Rebase, None)
            .await
            .unwrap();
        assert!(up.outcome.is_success(), "{}", up.outcome.output());
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "refs/heads/neighbor"]).await,
            old
        );
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["from a", "from b", "base"]
        );
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-list", "--merges", "--count", "HEAD"]
            )
            .await,
            "0",
            "a rebase creates no merge commit"
        );
        assert_eq!(up.files, 1);
        assert_eq!(
            sh(&exec, a.path(), &["status", "--porcelain"]).await,
            "",
            "the autostash leaves nothing behind"
        );
    }

    #[tokio::test]
    async fn update_repository_reports_a_failing_fetch() {
        let (_bare, a, _b, exec) = remote_setup("fetch-fail").await;
        exec.run(
            Some(a.path()),
            &[
                "remote",
                "set-url",
                "origin",
                &a.path().join("no-such-remote").to_string_lossy(),
            ],
        )
        .await
        .unwrap();
        let up = update_repository(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        match &up.outcome {
            UpdateOutcome::Operation(OperationOutcome::Error { error, .. }) => {
                assert!(!error.message.is_empty())
            }
            other => panic!("expected a fetch error, got {other:?}"),
        }
        assert!(!up.outcome.is_success());
        assert_eq!(up.commits, 0);
        assert_eq!(subjects(&exec, a.path()).await, vec!["base"]);
    }

    #[tokio::test]
    async fn update_project_with_the_stash_policy_restores_local_changes() {
        let (_bare, a, b, exec) = remote_setup("stash-policy").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join("base.txt"), "base\ndirty\n").unwrap();

        let results = update_project(
            &exec,
            &[a.path().to_path_buf()],
            UpdateMethodChoice::Merge,
            CleanWorkingTreePolicy::Stash,
            None,
        )
        .await
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].name,
            a.path().file_name().unwrap().to_string_lossy()
        );
        let result = &results[0].result;
        assert!(result.outcome.is_success(), "{}", result.outcome.output());
        assert_eq!(result.commits, 1);
        assert!(result.saved_changes_kept);
        assert!(matches!(
            result.restore,
            Some(OperationOutcome::Success { .. })
        ));
        assert!(
            std::fs::read_to_string(a.path().join("base.txt"))
                .unwrap()
                .contains("dirty"),
            "the stashed change was restored"
        );
        assert!(sh(&exec, a.path(), &["stash", "list"])
            .await
            .contains("Rebased recovery"));
        assert!(sh(&exec, a.path(), &["status", "--porcelain"])
            .await
            .contains("M base.txt"));
    }

    #[tokio::test]
    async fn rebase_with_explicit_stash_preserves_existing_stash_and_worktree() {
        let (_bare, a, b, exec) = remote_setup("rebase-stash").await;
        std::fs::write(a.path().join("base.txt"), b"old stash\n").unwrap();
        sh(&exec, a.path(), &["stash", "push", "-m", "existing"]).await;
        let old = sh(&exec, a.path(), &["rev-parse", "refs/stash"]).await;
        commit_file(&exec, b.path(), "remote", "remote").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "mine", "mine").await;
        std::fs::write(a.path().join("base.txt"), b"base\nstaged\n").unwrap();
        sh(&exec, a.path(), &["add", "base.txt"]).await;
        std::fs::write(a.path().join("base.txt"), b"base\nstaged\nunstaged\n").unwrap();
        std::fs::write(a.path().join("untracked"), b"untracked\n").unwrap();
        // Successful replay requires a checkpoint that covers the untracked file too.
        let mut saver = StashSaver::new(true);
        let result = update_repository(&exec, a.path(), UpdateMethod::Rebase, Some(&mut saver))
            .await
            .unwrap();
        assert!(result.outcome.is_success(), "{}", result.outcome.output());
        assert!(matches!(
            result.restore,
            Some(OperationOutcome::Success { .. })
        ));
        assert!(result.saved_changes_kept);
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["mine", "remote", "base"]
        );
        assert_eq!(
            sh(&exec, a.path(), &["show", "refs/stash^3:untracked"]).await,
            "untracked"
        );
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "stash@{1}"]).await, old);
        assert_eq!(
            exec.run(Some(a.path()), &["show", ":base.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "base\nstaged\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("base.txt")).unwrap(),
            b"base\nstaged\nunstaged\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("untracked")).unwrap(),
            b"untracked\n"
        );
    }

    #[tokio::test]
    async fn successful_update_with_stash_restore_conflict_keeps_stash() {
        let (_bare, a, b, exec) = remote_setup("restore-conflict").await;
        std::fs::write(b.path().join("base.txt"), b"remote\n").unwrap();
        sh(&exec, b.path(), &["commit", "-qam", "remote"]).await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join("base.txt"), b"local\n").unwrap();
        let mut saver = StashSaver::new(false);
        let result = update_repository(&exec, a.path(), UpdateMethod::Rebase, Some(&mut saver))
            .await
            .unwrap();
        assert!(result.outcome.is_success());
        assert!(
            matches!(result.restore, Some(OperationOutcome::Conflicts { .. })),
            "{:?}",
            result.restore
        );
        assert!(result.saved_changes_kept);
        assert_eq!(
            exec.run(Some(a.path()), &["show", "refs/stash:base.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "local\n"
        );
        assert_eq!(
            sh(&exec, a.path(), &["diff", "--name-only", "--diff-filter=U"]).await,
            "base.txt"
        );
    }

    #[tokio::test]
    async fn force_push_replays_commit_from_old_upstream() {
        let (bare, a, b, exec) = remote_setup("old-upstream").await;
        commit_file(&exec, b.path(), "one", "one").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        sh(&exec, a.path(), &["pull", "-q", "--ff-only"]).await;
        commit_file(&exec, a.path(), "mine", "mine").await;
        let old = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        std::fs::write(b.path().join("one.txt"), b"rewritten\n").unwrap();
        sh(&exec, b.path(), &["commit", "-qam", "rewritten", "--amend"]).await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        let remote = sh(&exec, bare.path(), &["rev-parse", "master"]).await;
        let result = update_force_pushed_branch(&exec, a.path(), UpdateMethod::Rebase, None)
            .await
            .unwrap();
        assert_eq!(result.status, ForcePushedStatus::Success);
        assert_ne!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, old);
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD^"]).await, remote);
        assert_eq!(std::fs::read(a.path().join("mine.txt")).unwrap(), b"mine\n");
        assert_eq!(
            std::fs::read(a.path().join("one.txt")).unwrap(),
            b"rewritten\n"
        );
        assert_eq!(
            sh(&exec, a.path(), &["branch", "--list", "master-*"]).await,
            ""
        );
    }

    #[tokio::test]
    async fn force_push_conflict_keeps_backup_and_saved_changes_through_abort() {
        let (_bare, a, b, exec) = remote_setup("force-conflict").await;
        commit_file(&exec, b.path(), "one", "one").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        sh(&exec, a.path(), &["pull", "-q", "--ff-only"]).await;
        std::fs::write(a.path().join("one.txt"), b"mine\n").unwrap();
        sh(&exec, a.path(), &["commit", "-qam", "mine"]).await;
        let old = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        std::fs::write(a.path().join("base.txt"), b"saved\n").unwrap();
        std::fs::write(b.path().join("one.txt"), b"remote\n").unwrap();
        sh(&exec, b.path(), &["commit", "-qam", "rewritten", "--amend"]).await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        let mut saver = StashSaver::new(false);
        let result =
            update_force_pushed_branch(&exec, a.path(), UpdateMethod::Rebase, Some(&mut saver))
                .await
                .unwrap();
        assert_eq!(result.status, ForcePushedStatus::Incomplete);
        assert!(matches!(
            result.cherry_pick,
            Some(OperationOutcome::Conflicts { .. })
        ));
        let backup = result.backup.unwrap();
        assert_eq!(sh(&exec, a.path(), &["rev-parse", &backup]).await, old);
        assert_eq!(
            exec.run(Some(a.path()), &["show", "refs/stash:base.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "saved\n"
        );
        engine::abort_operation(&exec, a.path()).await.unwrap();
        assert_eq!(sh(&exec, a.path(), &["rev-parse", &backup]).await, old);
        assert_eq!(
            exec.run(Some(a.path()), &["show", "refs/stash:base.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "saved\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("one.txt")).unwrap(),
            b"remote\n"
        );
    }

    struct FailingSaver;
    impl ChangesSaver for FailingSaver {
        fn method(&self) -> SaverMethod {
            SaverMethod::Shelve
        }
        fn save<'a>(
            &'a mut self,
            _: &'a GitExecutor,
            _: &'a Path,
            _: &'a str,
        ) -> BoxFuture<'a, Result<bool, CoreError>> {
            Box::pin(async { Err(CoreError::Other("save failed".into())) })
        }
        fn restore<'a>(
            &'a mut self,
            _: &'a GitExecutor,
            _: &'a Path,
        ) -> BoxFuture<'a, Result<OperationOutcome, CoreError>> {
            Box::pin(async { panic!("restore after failed save") })
        }
    }

    #[tokio::test]
    async fn save_failure_preserves_head_index_and_worktree() {
        let (_bare, a, b, exec) = remote_setup("save-failure").await;
        commit_file(&exec, b.path(), "remote", "remote").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        std::fs::write(a.path().join("base.txt"), b"staged\n").unwrap();
        sh(&exec, a.path(), &["add", "base.txt"]).await;
        std::fs::write(a.path().join("base.txt"), b"unstaged\n").unwrap();
        let err = update_repository(
            &exec,
            a.path(),
            UpdateMethod::Rebase,
            Some(&mut FailingSaver),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("save failed"));
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            exec.run(Some(a.path()), &["show", ":base.txt"])
                .await
                .unwrap()
                .stdout_utf8(),
            "staged\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("base.txt")).unwrap(),
            b"unstaged\n"
        );
    }

    #[tokio::test]
    async fn update_project_skips_a_repository_with_an_unfinished_operation() {
        let (dir, exec) = standalone_repo("update-unfinished").await;
        std::fs::write(dir.path().join("solo.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base again").await;
        sh(&exec, dir.path(), &["checkout", "-qb", "feat"]).await;
        std::fs::write(dir.path().join("solo.txt"), "feat\n").unwrap();
        commit_all(&exec, dir.path(), "feat").await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        std::fs::write(dir.path().join("solo.txt"), "master\n").unwrap();
        commit_all(&exec, dir.path(), "master").await;
        let merged = engine::run_conflict_aware(
            &exec,
            dir.path(),
            &["merge", "--no-edit", "feat"],
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(matches!(merged, OperationOutcome::Conflicts { .. }));

        let results = update_project(
            &exec,
            &[dir.path().to_path_buf()],
            UpdateMethodChoice::Merge,
            CleanWorkingTreePolicy::AutoStash,
            None,
        )
        .await
        .unwrap();
        match &results[0].result.outcome {
            UpdateOutcome::Operation(OperationOutcome::Error { output, .. }) => {
                assert!(output.contains("unfinished operation"), "{output}")
            }
            other => panic!("expected an error outcome, got {other:?}"),
        }
        assert!(!results[0].result.outcome.is_success());
        // The conflicts are untouched and the merge stays open.
        assert_eq!(
            engine::detect_operation(&exec, dir.path()).await,
            OngoingOperation::Merge
        );
    }

    #[tokio::test]
    async fn method_for_prefers_the_branch_config_over_pull_rebase() {
        let (_bare, a, _b, exec) = remote_setup("branch-config").await;
        exec.run(Some(a.path()), &["config", "pull.rebase", "true"])
            .await
            .unwrap();
        assert_eq!(
            method_for(&exec, a.path(), UpdateMethodChoice::BranchDefault)
                .await
                .unwrap(),
            UpdateMethod::Rebase
        );
        exec.run(Some(a.path()), &["config", "branch.master.rebase", "false"])
            .await
            .unwrap();
        assert_eq!(
            method_for(&exec, a.path(), UpdateMethodChoice::BranchDefault)
                .await
                .unwrap(),
            UpdateMethod::Merge
        );
        exec.run(
            Some(a.path()),
            &["config", "branch.master.rebase", "merges"],
        )
        .await
        .unwrap();
        assert_eq!(
            method_for(&exec, a.path(), UpdateMethodChoice::BranchDefault)
                .await
                .unwrap(),
            UpdateMethod::Rebase
        );
        // Explicit choices ignore the config; a detached HEAD cannot be
        // resolved from the branch default.
        assert_eq!(
            method_for(&exec, a.path(), UpdateMethodChoice::Merge)
                .await
                .unwrap(),
            UpdateMethod::Merge
        );
        sh(&exec, a.path(), &["checkout", "-q", "--detach", "HEAD"]).await;
        let err = method_for(&exec, a.path(), UpdateMethodChoice::BranchDefault)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("detached HEAD"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn method_for_reads_pull_rebase_only_when_branch_has_no_setting() {
        use std::os::unix::fs::PermissionsExt;

        let (repo, exec) = standalone_repo("config-read").await;
        let probe = TempDir::new("config-read-trace");
        let wrapper = probe.path().join("git-probe");
        let trace = probe.path().join("git-probe.calls");
        std::fs::write(
            &wrapper,
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.calls"
exec git "$@"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let branch = engine::current_branch(&exec, repo.path()).await.unwrap();
        let branch_key = format!("branch.{branch}.rebase");
        sh(&exec, repo.path(), &["config", "pull.rebase", "true"]).await;
        exec.set_git_path(wrapper.to_str());

        assert_eq!(
            method_for(&exec, repo.path(), UpdateMethodChoice::BranchDefault)
                .await
                .unwrap(),
            UpdateMethod::Rebase
        );
        assert!(std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .any(|line| line.ends_with("config --get pull.rebase")));

        sh(&exec, repo.path(), &["config", &branch_key, "false"]).await;
        std::fs::write(&trace, "").unwrap();
        assert_eq!(
            method_for(&exec, repo.path(), UpdateMethodChoice::BranchDefault)
                .await
                .unwrap(),
            UpdateMethod::Merge
        );
        let commands = std::fs::read_to_string(&trace).unwrap();
        assert!(commands
            .lines()
            .any(|line| line.ends_with(&format!("config --get {branch_key}"))));
        assert!(
            !commands
                .lines()
                .any(|line| line.ends_with("config --get pull.rebase")),
            "{commands}"
        );
    }

    #[tokio::test]
    async fn update_force_pushed_branch_does_nothing_without_a_tracked_remote() {
        let (solo, exec) = standalone_repo("force-nothing").await;
        let r = update_force_pushed_branch(&exec, solo.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert_eq!(r.status, ForcePushedStatus::Nothing);
        assert!(r.backup.is_none() && r.update.is_none() && r.cherry_pick.is_none());

        let (_bare, a, _b, _) = remote_setup("force-detached").await;
        sh(&exec, a.path(), &["checkout", "-q", "--detach", "HEAD"]).await;
        let r = update_force_pushed_branch(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert_eq!(r.status, ForcePushedStatus::Nothing);
    }

    #[tokio::test]
    async fn update_force_pushed_branch_falls_back_to_a_regular_update_with_merge_commits() {
        let (_bare, a, b, exec) = remote_setup("force-regular").await;
        commit_file(&exec, b.path(), "one", "one").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        sh(
            &exec,
            b.path(),
            &["commit", "-q", "--amend", "-m", "rewritten"],
        )
        .await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        // A local merge commit among the local-only commits.
        sh(&exec, a.path(), &["checkout", "-qb", "topic"]).await;
        commit_file(&exec, a.path(), "t", "topic work").await;
        sh(&exec, a.path(), &["checkout", "-q", "master"]).await;
        sh(
            &exec,
            a.path(),
            &["merge", "-q", "--no-ff", "topic", "-m", "merge topic"],
        )
        .await;

        let r = update_force_pushed_branch(&exec, a.path(), UpdateMethod::Merge, None)
            .await
            .unwrap();
        assert_eq!(r.status, ForcePushedStatus::Regular);
        assert!(r.backup.is_none());
        let update = r.update.expect("a regular update was performed");
        assert!(update.outcome.is_success(), "{}", update.outcome.output());
        // The regular merge kept the local commits.
        assert!(subjects(&exec, a.path())
            .await
            .contains(&"topic work".to_string()));
        assert!(subjects(&exec, a.path())
            .await
            .contains(&"merge topic".to_string()));
    }

    #[tokio::test]
    async fn reset_to_remote_branch_requires_a_tracked_branch() {
        let (solo, exec) = standalone_repo("reset-skip").await;
        assert!(ResetPreview::read(&exec, solo.path()).await.is_err());
        sh(&exec, solo.path(), &["checkout", "-q", "--detach", "HEAD"]).await;
        assert!(ResetPreview::read(&exec, solo.path()).await.is_err());
    }

    #[tokio::test]
    async fn make_saver_selects_the_configured_policy() {
        assert!(make_saver(CleanWorkingTreePolicy::AutoStash, None).is_none());
        assert_eq!(
            make_saver(CleanWorkingTreePolicy::Stash, None)
                .unwrap()
                .method(),
            SaverMethod::Stash
        );
        // No shelf backend: the shelve policy falls back to the stash.
        assert_eq!(
            make_saver(CleanWorkingTreePolicy::Shelve, None)
                .unwrap()
                .method(),
            SaverMethod::Stash
        );
        let shelf = std::sync::Arc::new(PatchShelf {
            patch: std::sync::Mutex::new(String::new()),
            calls: std::sync::Mutex::new(vec![]),
        });
        assert_eq!(
            make_saver(CleanWorkingTreePolicy::Shelve, Some(shelf.clone()))
                .unwrap()
                .method(),
            SaverMethod::Shelve
        );
        assert_eq!(
            make_saver(CleanWorkingTreePolicy::Stash, Some(shelf))
                .unwrap()
                .method(),
            SaverMethod::Stash,
            "the explicit stash policy ignores the shelf"
        );
    }
}
