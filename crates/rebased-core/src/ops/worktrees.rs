//! Git worktrees (port of the reference `src/features/ops/worktrees.ts` +
//! the worktree parts of `engine.ts`): `git worktree list --porcelain`
//! parsing and the list / create / delete / prune / lock actions.

use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::git_args;
use crate::ops::engine::{list_refs, run_conflict_aware, OperationOutcome, RunOptions};
use rebased_types::ops::WorktreeInfo;
use rebased_types::{Ref, RefType};

/// One worktree entry (mirrors the reference `Worktree`; converts to the
/// frozen [`WorktreeInfo`] DTO with [`Worktree::info`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub head: Option<String>,
    /// Short branch name, `None` when detached.
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: bool,
    pub lock_reason: Option<String>,
    pub prunable: bool,
    pub prunable_reason: Option<String>,
    /// The first entry of `git worktree list` is the main worktree.
    pub main: bool,
}

impl Worktree {
    pub fn info(&self) -> WorktreeInfo {
        WorktreeInfo {
            path: self.path.clone(),
            head: self.head.clone(),
            branch: self.branch.clone(),
            bare: self.bare,
            detached: self.detached,
            locked: self.lock_reason.clone(),
            prunable: self.prunable_reason.clone(),
        }
    }
}

/// Parses `git worktree list --porcelain` (port of `parseWorktreeList`).
pub fn parse_worktree_list(out: &str) -> Vec<Worktree> {
    let mut list: Vec<Worktree> = Vec::new();
    for block in out.split("\n\n") {
        let lines: Vec<&str> = block.split('\n').filter(|l| !l.is_empty()).collect();
        if lines.is_empty() || !lines[0].starts_with("worktree ") {
            continue;
        }
        let mut w = Worktree {
            path: lines[0][9..].to_string(),
            head: None,
            branch: None,
            bare: false,
            detached: false,
            locked: false,
            lock_reason: None,
            prunable: false,
            prunable_reason: None,
            main: list.is_empty(),
        };
        for line in &lines[1..] {
            if let Some(head) = line.strip_prefix("HEAD ") {
                w.head = Some(head.to_string());
            } else if let Some(branch) = line.strip_prefix("branch ") {
                w.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_string(),
                );
            } else if *line == "bare" {
                w.bare = true;
            } else if *line == "detached" {
                w.detached = true;
            } else if *line == "locked" || line.starts_with("locked ") {
                w.locked = true;
                w.lock_reason = line.get(7..).filter(|r| !r.is_empty()).map(str::to_string);
            } else if *line == "prunable" || line.starts_with("prunable ") {
                w.prunable = true;
                w.prunable_reason = line.get(9..).filter(|r| !r.is_empty()).map(str::to_string);
            }
        }
        list.push(w);
    }
    list
}

/// Lists the worktrees of the repository (empty on failure, like the
/// reference).
pub async fn list_worktrees(exec: &GitExecutor, root: &Path) -> Vec<Worktree> {
    let out = exec
        .run_with(
            Some(root),
            &["worktree", "list", "--porcelain"],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await;
    match out {
        Ok(o) if o.exit_code == 0 => parse_worktree_list(&o.stdout_utf8()),
        _ => Vec::new(),
    }
}

/// Path comparison used for worktrees (resolved, forward slashes, no
/// trailing slash; case-insensitive on macOS / Windows).
pub fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let resolved = Path::new(p)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(p));
        let s = resolved.to_string_lossy().replace('\\', "/");
        s.trim_end_matches('/').to_lowercase()
    };
    norm(a) == norm(b)
}

/// The worktree other than this repository's own where `branch` is checked
/// out.
pub async fn worktree_of_branch(exec: &GitExecutor, root: &Path, branch: &str) -> Option<Worktree> {
    let root_str = root.to_string_lossy().into_owned();
    list_worktrees(exec, root)
        .await
        .into_iter()
        .find(|w| w.branch.as_deref() == Some(branch) && !same_path(&w.path, &root_str))
}

/// Outcome of the "branch checked out in another worktree" check: the host
/// shows the Worktree Conflict dialog for [`WorktreeConflict::Conflict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeConflict {
    /// No other worktree holds the branch.
    None,
    /// The branch is checked out at this path: proceed with
    /// `--ignore-other-worktrees`, open it, or cancel.
    Conflict { path: String },
}

/// Before checking out `branch`: is it checked out in another worktree?
pub async fn check_worktree_conflict(
    exec: &GitExecutor,
    root: &Path,
    branch: &str,
) -> Result<WorktreeConflict, CoreError> {
    Ok(match worktree_of_branch(exec, root, branch).await {
        Some(wt) => WorktreeConflict::Conflict { path: wt.path },
        None => WorktreeConflict::None,
    })
}

/// Request of [`create_worktree`].
#[derive(Debug, Clone, Default)]
pub struct CreateWorktreeRequest {
    /// Absolute path of the new worktree.
    pub path: String,
    /// Branch (local or remote), tag or commit to check out; the start
    /// point when `new_branch` is set.
    pub reference: String,
    pub new_branch: Option<String>,
    /// Allow a branch that is checked out in another worktree (`--force`).
    pub force: bool,
}

/// `git worktree add`. A remote branch gets a local tracking branch with
/// the remote-stripped name, like IntelliJ's default local branch name.
pub async fn create_worktree(
    exec: &GitExecutor,
    root: &Path,
    request: &CreateWorktreeRequest,
    opts: &RunOptions,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(&request.path)?;
    git_args::positional(&request.reference)?;
    if let Some(branch) = &request.new_branch {
        git_args::positional(branch)?;
    }
    let mut args: Vec<String> = vec!["worktree".into(), "add".into()];
    if request.force {
        args.push("--force".into());
    }
    if let Some(branch) = &request.new_branch {
        args.push("-b".into());
        args.push(branch.clone());
    } else {
        // A remote ref whose local branch does not exist yet gets a
        // tracking branch named like the remote branch.
        let refs = list_refs(exec, root, &Default::default()).await?;
        let remote_ref = refs
            .iter()
            .find(|r: &&Ref| r.ref_type == RefType::Remote && r.name == request.reference);
        let local_exists = refs
            .iter()
            .any(|r| r.ref_type == RefType::Local && r.name == request.reference);
        if let (Some(remote_ref), false) = (remote_ref, local_exists) {
            if let Some(remote) = &remote_ref.remote {
                let local = request.reference[remote.len() + 1..].to_string();
                args.push("--track".into());
                args.push("-b".into());
                git_args::positional(&local)?;
                args.push(local);
            }
        }
    }
    args.push("--".into());
    args.push(request.path.clone());
    args.push(request.reference.clone());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_conflict_aware(exec, root, &arg_refs, opts).await
}

/// Resolve the exact registered linked worktree before probing its Git state.
async fn inspect_removal_target(
    exec: &GitExecutor,
    root: &Path,
    wt_path: &str,
    opts: &RunOptions,
) -> Result<PathBuf, CoreError> {
    let requested = Path::new(wt_path);
    let invalid_target = || {
        CoreError::Invalid("The linked worktree could not be verified. It was not removed.".into())
    };
    if !requested.is_absolute() {
        return Err(invalid_target());
    }
    let target = requested.canonicalize().map_err(|_| invalid_target())?;
    let quiet = || ExecOptions {
        quiet: true,
        env: opts.env.clone(),
        cancel: opts.cancel.clone(),
        ..Default::default()
    };
    let registered = exec
        .run_with(
            Some(root),
            &["worktree", "list", "--porcelain", "-z"],
            quiet(),
        )
        .await?;
    let paths = std::str::from_utf8(&registered.stdout).map_err(|_| invalid_target())?;
    // The first record is the main worktree. Never let Git expand a suffix match
    // or probe a directory that is not a registered linked checkout.
    if !paths.split("\0\0").skip(1).any(|record| {
        record
            .split('\0')
            .next()
            .and_then(|field| field.strip_prefix("worktree "))
            .and_then(|path| Path::new(path).canonicalize().ok())
            .as_ref()
            == Some(&target)
    }) {
        return Err(invalid_target());
    }

    // A stale record may point at a directory that is no longer this checkout.
    let common_dir_args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let common = exec.run_with(Some(root), &common_dir_args, quiet()).await?;
    let identity = exec
        .run_with(
            Some(&target),
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ],
            quiet(),
        )
        .await?;
    let common = std::str::from_utf8(&common.stdout).map_err(|_| invalid_target())?;
    let identity = std::str::from_utf8(&identity.stdout).map_err(|_| invalid_target())?;
    let actual = identity
        .strip_suffix('\n')
        .and_then(|text| text.rsplit_once('\n'));
    let valid = actual.is_some_and(|(top, dir)| {
        Path::new(top).canonicalize().ok().as_ref() == Some(&target)
            && common.strip_suffix('\n').is_some_and(|expected| {
                Path::new(dir)
                    .canonicalize()
                    .ok()
                    .is_some_and(|actual| Path::new(expected).canonicalize().ok() == Some(actual))
            })
    });
    if !valid {
        return Err(invalid_target());
    }

    // Git's non-forced removal already guards tracked changes and untracked
    // files, but it deliberately skips files matched by ignore rules.
    let ignored = exec
        .run_with(
            Some(&target),
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ],
            quiet(),
        )
        .await?;
    if !ignored.stderr.is_empty() {
        return Err(CoreError::Other(
            "The worktree could not be fully inspected. It was not removed.".into(),
        ));
    }
    if !ignored.stdout.is_empty() {
        return Err(CoreError::WorktreeIgnoredFiles);
    }
    Ok(target)
}

/// `git worktree remove` (`--force` deletes local changes).
pub async fn remove_worktree(
    exec: &GitExecutor,
    root: &Path,
    wt_path: &str,
    force: bool,
    opts: &RunOptions,
) -> Result<OperationOutcome, CoreError> {
    let mut args: Vec<String> = vec!["worktree".into(), "remove".into()];
    if force {
        args.push("--force".into());
    }
    let checked_path;
    let path = if force {
        wt_path
    } else {
        checked_path = inspect_removal_target(exec, root, wt_path, opts).await?;
        checked_path
            .to_str()
            .ok_or_else(|| CoreError::Invalid("Worktree path is not UTF-8.".into()))?
    };
    args.extend(["--".into(), path.into()]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_conflict_aware(exec, root, &arg_refs, opts).await
}

/// `git worktree prune` — removes the records of missing worktrees.
pub async fn prune_worktrees(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    exec.run_with(
        Some(root),
        &["worktree", "prune"],
        ExecOptions {
            allow_failure: true,
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// `git worktree lock` / `unlock` (an optional lock reason is recorded).
pub async fn set_worktree_lock(
    exec: &GitExecutor,
    root: &Path,
    wt_path: &str,
    lock: bool,
    reason: Option<&str>,
) -> Result<(), CoreError> {
    git_args::positional(wt_path)?;
    let mut args: Vec<String> = vec!["worktree".into()];
    if lock {
        args.push("lock".into());
        if let Some(reason) = reason {
            args.push("--reason".into());
            args.push(reason.to_string());
        }
    } else {
        args.push("unlock".into());
    }
    args.push("--".into());
    args.push(wt_path.to_string());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    exec.run(Some(root), &arg_refs).await?;
    Ok(())
}

/// The prunable worktrees (missing directories), for the prune dialog.
pub async fn prunable_worktrees(exec: &GitExecutor, root: &Path) -> Vec<Worktree> {
    list_worktrees(exec, root)
        .await
        .into_iter()
        .filter(|w| w.prunable)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::test_support::*;

    #[test]
    fn parses_porcelain_blocks() {
        let parsed = parse_worktree_list(
            "worktree /r\nHEAD 1111\nbranch refs/heads/master\n\nworktree /r-wt\nHEAD 2222\nbranch refs/heads/feature\nlocked busy\n\nworktree /gone\nHEAD 3333\ndetached\nprunable gitdir file points to non-existent location\n\n",
        );
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed
                .iter()
                .map(|w| (
                    w.main,
                    w.branch.clone(),
                    w.locked,
                    w.lock_reason.clone(),
                    w.detached,
                    w.prunable
                ))
                .collect::<Vec<_>>(),
            vec![
                (true, Some("master".into()), false, None, false, false),
                (
                    false,
                    Some("feature".into()),
                    true,
                    Some("busy".into()),
                    false,
                    false
                ),
                (false, None, false, None, true, true),
            ]
        );
        assert_eq!(
            parsed[2].prunable_reason.as_deref(),
            Some("gitdir file points to non-existent location")
        );
        // The DTO conversion keeps the optional reason fields.
        let info = parsed[1].info();
        assert_eq!(info.locked.as_deref(), Some("busy"));
        assert_eq!(info.branch.as_deref(), Some("feature"));
        assert_eq!(info.head.as_deref(), Some("2222"));
    }

    #[tokio::test]
    async fn create_find_lock_prune_and_remove_worktrees() {
        let (dir, exec) = make_repo("wt", &["a"]).await;
        exec.run(Some(dir.path()), &["branch", "feature"])
            .await
            .unwrap();
        let target = TempDir::new("wt-feature");
        let target_path = target.path().join("wt-feature");
        let created = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: target_path.to_string_lossy().into_owned(),
                reference: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(created.is_success(), "{}", created.output());
        let found = worktree_of_branch(&exec, dir.path(), "feature")
            .await
            .unwrap();
        assert!(
            same_path(&found.path, &target_path.to_string_lossy()),
            "{}",
            found.path
        );

        // A branch checked out elsewhere is a worktree conflict; creating
        // the same worktree again without --force fails.
        assert!(matches!(
            check_worktree_conflict(&exec, dir.path(), "feature")
                .await
                .unwrap(),
            WorktreeConflict::Conflict { .. }
        ));
        let dup = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: target_path
                    .with_extension("dup")
                    .to_string_lossy()
                    .into_owned(),
                reference: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!dup.is_success(), "branch checked out in another worktree");

        // Lock (with reason) and unlock.
        set_worktree_lock(&exec, dir.path(), &found.path, true, Some("busy"))
            .await
            .unwrap();
        let locked = list_worktrees(&exec, dir.path())
            .await
            .into_iter()
            .find(|w| same_path(&w.path, &found.path))
            .unwrap();
        assert!(locked.locked);
        assert_eq!(locked.lock_reason.as_deref(), Some("busy"));
        set_worktree_lock(&exec, dir.path(), &found.path, false, None)
            .await
            .unwrap();
        let unlocked = list_worktrees(&exec, dir.path())
            .await
            .into_iter()
            .find(|w| same_path(&w.path, &found.path))
            .unwrap();
        assert!(!unlocked.locked);

        // A new branch in another worktree.
        let second = TempDir::new("wt-new");
        let second_path = second.path().join("wt-new");
        let c2 = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: second_path.to_string_lossy().into_owned(),
                reference: "master".into(),
                new_branch: Some("topic".into()),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(c2.is_success(), "{}", c2.output());
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 3);

        // Untracked files block removal; --force goes through.
        std::fs::write(target_path.join("dirty.txt"), "x").unwrap();
        let r1 = remove_worktree(
            &exec,
            dir.path(),
            &found.path,
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!r1.is_success(), "untracked files block removal");
        assert!(target_path.is_dir());
        assert_eq!(std::fs::read(target_path.join("dirty.txt")).unwrap(), b"x");
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 3);
        let r2 = remove_worktree(&exec, dir.path(), &found.path, true, &RunOptions::default())
            .await
            .unwrap();
        assert!(r2.is_success(), "{}", r2.output());
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 2);

        // Pruning removes the records of missing worktrees.
        let _ = std::fs::remove_dir_all(&second_path);
        assert_eq!(prunable_worktrees(&exec, dir.path()).await.len(), 1);
        prune_worktrees(&exec, dir.path()).await.unwrap();
        assert_eq!(prunable_worktrees(&exec, dir.path()).await.len(), 0);
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 1);
    }

    /// A repository with a bare `origin` and `master` pushed to it.
    async fn repo_with_origin(tag: &str) -> (TempDir, TempDir, GitExecutor) {
        let bare = TempDir::new(&format!("{tag}-bare"));
        let dir = TempDir::new(&format!("{tag}-repo"));
        let exec = test_executor();
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        init_repo(&exec, dir.path()).await;
        commit_file(&exec, dir.path(), "base", "base").await;
        exec.run(
            Some(dir.path()),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        sh(&exec, dir.path(), &["push", "-q", "-u", "origin", "master"]).await;
        (bare, dir, exec)
    }

    /// Creates a worktree directory under a fresh temp dir.
    fn new_worktree_path(tag: &str) -> (TempDir, String) {
        let holder = TempDir::new(&format!("{tag}-holder"));
        let path = holder.path().join(tag).to_string_lossy().into_owned();
        (holder, path)
    }

    #[tokio::test]
    async fn worktree_lifecycle_add_list_lock_unlock_remove_prune() {
        let (_bare, dir, exec) = repo_with_origin("lifecycle").await;
        sh(&exec, dir.path(), &["branch", "feature"]).await;
        let head = sh(&exec, dir.path(), &["rev-parse", "feature"]).await;
        let (_holder, wt_path) = new_worktree_path("feature");

        // add → the list shows the main and the linked worktree.
        let added = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: wt_path.clone(),
                reference: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(added.is_success(), "{}", added.output());
        let list = list_worktrees(&exec, dir.path()).await;
        assert_eq!(list.len(), 2);
        assert!(list[0].main, "the repository itself is the main worktree");
        assert!(same_path(&list[0].path, &dir.path().to_string_lossy()));
        let linked = list.iter().find(|w| !w.main).expect("one linked worktree");
        assert!(same_path(&linked.path, &wt_path));
        assert_eq!(linked.branch.as_deref(), Some("feature"));
        assert_eq!(linked.head.as_deref(), Some(head.as_str()));
        assert!(!linked.bare && !linked.detached && !linked.locked && !linked.prunable);
        // The DTO mirror carries the same data.
        let info = linked.info();
        assert_eq!(info.path, linked.path);
        assert_eq!(info.branch.as_deref(), Some("feature"));
        assert!(info.locked.is_none() && info.prunable.is_none());
        // The worktree has its own checkout of the branch content.
        assert!(std::path::Path::new(&wt_path).join("base.txt").exists());

        // lock → the reason is reported by the list.
        set_worktree_lock(&exec, dir.path(), &wt_path, true, Some("in use"))
            .await
            .unwrap();
        let locked = list_worktrees(&exec, dir.path())
            .await
            .into_iter()
            .find(|w| !w.main)
            .unwrap();
        assert!(locked.locked);
        assert_eq!(locked.lock_reason.as_deref(), Some("in use"));

        // A locked worktree cannot be removed (even with one --force).
        let locked_remove =
            remove_worktree(&exec, dir.path(), &wt_path, false, &RunOptions::default())
                .await
                .unwrap();
        assert!(
            !locked_remove.is_success(),
            "locked worktrees are protected"
        );
        let forced_locked =
            remove_worktree(&exec, dir.path(), &wt_path, true, &RunOptions::default())
                .await
                .unwrap();
        assert!(
            !forced_locked.is_success(),
            "a single --force is not enough"
        );
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 2);

        // unlock → remove succeeds and the branch is free again.
        set_worktree_lock(&exec, dir.path(), &wt_path, false, None)
            .await
            .unwrap();
        let unlocked = list_worktrees(&exec, dir.path())
            .await
            .into_iter()
            .find(|w| !w.main)
            .unwrap();
        assert!(!unlocked.locked && unlocked.lock_reason.is_none());
        let removed = remove_worktree(&exec, dir.path(), &wt_path, false, &RunOptions::default())
            .await
            .unwrap();
        assert!(removed.is_success(), "{}", removed.output());
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 1);
        assert_eq!(worktree_of_branch(&exec, dir.path(), "feature").await, None);

        // A worktree whose directory vanished is prunable; prune drops it.
        let (_holder2, gone) = new_worktree_path("gone");
        let again = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: gone.clone(),
                reference: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(again.is_success(), "{}", again.output());
        std::fs::remove_dir_all(&gone).unwrap();
        let prunable = prunable_worktrees(&exec, dir.path()).await;
        assert_eq!(prunable.len(), 1);
        assert!(prunable[0].prunable_reason.is_some());
        prune_worktrees(&exec, dir.path()).await.unwrap();
        assert!(prunable_worktrees(&exec, dir.path()).await.is_empty());
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 1);
    }

    #[tokio::test]
    async fn create_worktree_from_a_remote_branch_creates_a_tracking_branch() {
        let (_bare, dir, exec) = repo_with_origin("remote-branch").await;
        commit_file(&exec, dir.path(), "x", "feature work").await;
        sh(&exec, dir.path(), &["checkout", "-qb", "feature"]).await;
        sh(
            &exec,
            dir.path(),
            &["push", "-q", "-u", "origin", "feature"],
        )
        .await;
        sh(&exec, dir.path(), &["checkout", "-q", "master"]).await;
        sh(&exec, dir.path(), &["branch", "-qD", "feature"]).await;
        assert_eq!(
            sh(&exec, dir.path(), &["branch", "--list", "feature"]).await,
            ""
        );

        let (_holder, wt_path) = new_worktree_path("tracking");
        let created = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: wt_path.clone(),
                reference: "origin/feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(created.is_success(), "{}", created.output());
        // A local tracking branch named like the remote branch was created.
        assert!(!sh(&exec, dir.path(), &["branch", "--list", "feature"])
            .await
            .is_empty());
        assert_eq!(
            sh(
                &exec,
                dir.path(),
                &["rev-parse", "--abbrev-ref", "feature@{upstream}"]
            )
            .await,
            "origin/feature"
        );
        let linked = list_worktrees(&exec, dir.path())
            .await
            .into_iter()
            .find(|w| !w.main)
            .expect("linked worktree");
        assert_eq!(linked.branch.as_deref(), Some("feature"));
        assert_eq!(
            linked.head.as_deref(),
            Some(
                sh(&exec, dir.path(), &["rev-parse", "origin/feature"])
                    .await
                    .as_str()
            )
        );
    }

    #[tokio::test]
    async fn create_worktree_rejects_an_unknown_reference() {
        let (_bare, dir, exec) = repo_with_origin("bad-ref").await;
        let (_holder, wt_path) = new_worktree_path("bad");
        let outcome = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: wt_path.clone(),
                reference: "no/such/ref".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!outcome.is_success());
        assert!(!outcome.output().is_empty(), "git error text is reported");
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 1);
        assert!(!std::path::Path::new(&wt_path).exists());
    }

    #[tokio::test]
    async fn create_worktree_force_allows_a_branch_checked_out_elsewhere() {
        let (_bare, dir, exec) = repo_with_origin("force-wt").await;
        sh(&exec, dir.path(), &["branch", "feature"]).await;
        let (_holder, first) = new_worktree_path("first");
        let first_outcome = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: first.clone(),
                reference: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(first_outcome.is_success(), "{}", first_outcome.output());

        let (_holder2, second) = new_worktree_path("second");
        let blocked = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: second.clone(),
                reference: "feature".into(),
                force: false,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!blocked.is_success(), "a branch is checked out once");
        assert!(
            blocked
                .output()
                .to_lowercase()
                .contains("already checked out")
                || blocked.output().to_lowercase().contains("is already used"),
            "{}",
            blocked.output()
        );

        let forced = create_worktree(
            &exec,
            dir.path(),
            &CreateWorktreeRequest {
                path: second.clone(),
                reference: "feature".into(),
                force: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(forced.is_success(), "{}", forced.output());
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 3);
    }

    #[tokio::test]
    async fn remove_worktree_preserves_ignored_files_and_only_removes_clean_targets() {
        let (dir, exec) = make_repo("remove-ignored", &["base"]).await;
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), ".env\ncache/\n").unwrap();
        sh(&exec, root, &["add", ".gitignore"]).await;
        sh(&exec, root, &["commit", "-qm", "ignore local files"]).await;
        let (_holder, target) = new_worktree_path("remove target");
        let (_neighbor_holder, neighbor) = new_worktree_path("neighbor");
        for (path, branch) in [(&target, "target"), (&neighbor, "neighbor")] {
            sh(&exec, root, &["worktree", "add", "-qb", branch, path]).await;
        }
        let path = Path::new(&target);
        let env = path.join(".env");
        let cache = path.join("cache/nested/local");
        std::fs::write(Path::new(&neighbor).join(".env"), b"other worktree").unwrap();
        let refs = sh(&exec, root, &["show-ref"]).await;
        let index = std::fs::read(root.join(".git/index")).unwrap();
        let target_index_path = sh(
            &exec,
            path,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .await;
        let target_index = std::fs::read(&target_index_path).unwrap();

        for (file, bytes) in [
            (&env, b"local settings".as_slice()),
            (&cache, b"local data".as_slice()),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
            let removal =
                remove_worktree(&exec, root, &target, false, &RunOptions::default()).await;
            assert!(removal.is_err(), "an ignored file alone must block removal");
            assert_eq!(
                removal.unwrap_err().to_rpc_error().code,
                "worktree.ignoredFiles"
            );
            assert_eq!(std::fs::read(file).unwrap(), bytes);
            assert_eq!(list_worktrees(&exec, root).await.len(), 3);
            assert_eq!(sh(&exec, root, &["show-ref"]).await, refs);
            assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
            assert_eq!(std::fs::read(&target_index_path).unwrap(), target_index);
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_dir_all(path.join("cache")).unwrap();

        let removed = remove_worktree(&exec, root, &target, false, &RunOptions::default())
            .await
            .unwrap();
        assert!(removed.is_success(), "{}", removed.output());
        assert!(!path.exists());
        assert_eq!(list_worktrees(&exec, root).await.len(), 2);
        assert_eq!(sh(&exec, root, &["show-ref"]).await, refs);
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(Path::new(&neighbor).join(".env")).unwrap(),
            b"other worktree"
        );
    }

    #[tokio::test]
    async fn remove_worktree_refuses_a_stale_path_now_occupied_by_another_repo() {
        let (dir, exec) = make_repo("stale-worktree", &["base"]).await;
        let root = dir.path();
        let (holder, target) = new_worktree_path("stale");
        sh(&exec, root, &["worktree", "add", "-qb", "topic", &target]).await;
        let path = Path::new(&target);
        let old = holder.path().join("old");
        std::fs::rename(path, &old).unwrap();
        std::fs::create_dir(path).unwrap();
        init_repo(&exec, path).await;
        commit_file(&exec, path, "unrelated", "keep this checkout").await;
        let refs = sh(&exec, root, &["show-ref"]).await;

        let removal = remove_worktree(&exec, root, &target, false, &RunOptions::default()).await;
        assert!(removal.is_err(), "a different checkout must not be removed");
        assert_eq!(
            std::fs::read(path.join("unrelated.txt")).unwrap(),
            b"unrelated\n"
        );
        assert!(old.join(".git").is_file());
        assert_eq!(sh(&exec, root, &["show-ref"]).await, refs);
        assert_eq!(list_worktrees(&exec, root).await.len(), 2);
    }

    #[tokio::test]
    async fn remove_worktree_rejects_the_main_tree_and_unknown_paths() {
        let (_bare, dir, exec) = repo_with_origin("remove-edge").await;
        let main_path = dir.path().to_string_lossy().into_owned();
        let main_removal =
            remove_worktree(&exec, dir.path(), &main_path, true, &RunOptions::default())
                .await
                .unwrap();
        assert!(
            !main_removal.is_success(),
            "the main worktree cannot be removed"
        );
        assert_eq!(list_worktrees(&exec, dir.path()).await.len(), 1);

        let (_holder, missing) = new_worktree_path("missing");
        let missing_removal =
            remove_worktree(&exec, dir.path(), &missing, false, &RunOptions::default()).await;
        assert!(missing_removal.is_err(), "unknown path reported as failure");
    }

    #[tokio::test]
    async fn worktree_of_branch_ignores_the_main_worktree() {
        let (_bare, dir, exec) = repo_with_origin("main-branch").await;
        // `master` is checked out in the main worktree only.
        assert!(worktree_of_branch(&exec, dir.path(), "master")
            .await
            .is_none());
        assert_eq!(
            check_worktree_conflict(&exec, dir.path(), "master")
                .await
                .unwrap(),
            WorktreeConflict::None
        );
        // An unknown branch has no worktree either.
        assert!(worktree_of_branch(&exec, dir.path(), "nope")
            .await
            .is_none());
    }

    #[test]
    fn same_path_normalizes_case_and_trailing_slashes() {
        assert!(same_path("/tmp/rebased-wt-probe/", "/tmp/rebased-wt-probe"));
        assert!(same_path("/tmp/Rebased-WT", "/tmp/rebased-wt"));
        assert!(!same_path("/tmp/rebased-wt-a", "/tmp/rebased-wt-b"));
        assert!(!same_path("/tmp/rebased-a", "/tmp/rebased-a/nested"));
    }

    #[test]
    fn parse_worktree_list_ignores_garbage() {
        assert!(parse_worktree_list("").is_empty());
        assert!(parse_worktree_list("not a worktree\nHEAD 1234\n").is_empty());
        // Unknown lines inside a block are ignored, a bare worktree is kept.
        let parsed = parse_worktree_list("worktree /r\nbare\nweird line\n");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].bare);
        assert!(parsed[0].main);
        assert!(parsed[0].head.is_none() && parsed[0].branch.is_none());
    }
}
