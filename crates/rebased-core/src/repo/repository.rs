//! Cached state model of one git repository (port of the reference
//! `src/git/repository.ts`).
//!
//! - State (`info` / `status` / `refs` / `remotes` / `stashes`) is cached
//!   behind a mutex and refreshed through git.
//! - File watching ([`RepoWatcher`]) pushes `(status, refs)` hints into a
//!   driver task that debounces them (300ms) and coalesces concurrent
//!   refresh requests, so refreshes never overlap.
//! - [`Repository::batch`] suspends the automatic refresh for multi-step
//!   operations and refreshes everything once at the end.
//! - After every refresh pass a [`RepoChangeEvent`] is broadcast.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rebased_types::{OngoingOperation, Ref, Remote, RepoInfo, RepoSummary, Stash};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::repo::paths::{path_relative, relative_to_root};
use crate::repo::refs::{parse_for_each_ref, parse_remotes, parse_stashes};
use crate::repo::status::{parse_status_v2, StatusSnapshot};
use crate::repo::watcher::RepoWatcher;

/// Debounce window that coalesces file-watcher bursts into one refresh.
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(300);

/// Capacity of the change broadcast channel (slow receivers lag).
const CHANGE_CHANNEL_CAPACITY: usize = 64;

/// Fired after a refresh pass. `status` / `refs` tell which parts were
/// actually reloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoChangeEvent {
    /// Realpath-normalized repository root.
    pub root: String,
    pub status: bool,
    pub refs: bool,
}

/// Model of one git repository. Cheap to clone; all clones share state,
/// watcher and the refresh driver.
#[derive(Clone)]
pub struct Repository {
    inner: Arc<RepoInner>,
}

struct RepoInner {
    exec: GitExecutor,
    root: PathBuf,
    root_str: String,
    git_dir: PathBuf,
    common_dir: PathBuf,
    name: String,
    /// `None` when watching could not be started (the repository still
    /// works, it just does not refresh live).
    /// Never read on purpose: dropping it stops the FSEvents stream.
    #[allow(dead_code)]
    watcher: Option<RepoWatcher>,
    event_tx: broadcast::Sender<RepoChangeEvent>,
    driver_tx: mpsc::UnboundedSender<DriverMsg>,
    /// Pending refresh hints + automatic-refresh suspension depth.
    coord: Mutex<Coord>,
    cache: Mutex<RepoCache>,
}

struct Coord {
    pending_status: bool,
    pending_refs: bool,
    suspend_depth: u32,
}

struct RepoCache {
    info: RepoInfo,
    status: StatusSnapshot,
    refs: Vec<Ref>,
    remotes: Vec<Remote>,
    stashes: Vec<Stash>,
    /// Favorite branch full names (set by the manager, persisted there).
    favorites: HashSet<String>,
    /// Whether `load_status` requests ignored files too.
    show_ignored: bool,
    /// Last refresh error, for diagnostics (refreshes never fail loudly).
    last_error: Option<String>,
    watch_error: Option<String>,
}

enum DriverMsg {
    /// A watcher hint: these parts of the state may have changed.
    Event {
        status: bool,
        refs: bool,
    },
    WatchError(String),
    /// A full refresh was requested; reply after it completed.
    RefreshNow {
        done: oneshot::Sender<Result<(), String>>,
    },
}

impl Repository {
    /// Creates the repository model and starts watching. Must be called
    /// inside a tokio runtime (the refresh driver is spawned on it).
    pub fn new(
        exec: GitExecutor,
        root: PathBuf,
        git_dir: PathBuf,
        common_dir: PathBuf,
    ) -> Repository {
        let root_str = root.to_string_lossy().into_owned();
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_str.clone());
        let info = RepoInfo {
            root: root_str.clone(),
            name: name.clone(),
            branch: None,
            head_hash: None,
            detached: false,
            operation: OngoingOperation::None,
            rebase_head_name: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            empty: false,
            shallow: false,
        };
        let (driver_tx, driver_rx) = mpsc::unbounded_channel();
        let (event_tx, _) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        let on_event: Arc<dyn Fn(bool, bool) + Send + Sync> = {
            let tx = driver_tx.clone();
            Arc::new(move |status: bool, refs: bool| {
                let _ = tx.send(DriverMsg::Event { status, refs });
            })
        };
        let on_error = {
            let tx = driver_tx.clone();
            Arc::new(move |error| {
                let _ = tx.send(DriverMsg::WatchError(error));
            })
        };
        let (watcher, watch_error) =
            match RepoWatcher::new(&root, &git_dir, &common_dir, on_event, on_error) {
                Ok(watcher) => (Some(watcher), None),
                Err(error) => (None, Some(error.to_string())),
            };
        let inner = Arc::new(RepoInner {
            exec,
            root,
            root_str,
            git_dir,
            common_dir,
            name,
            watcher,
            event_tx,
            driver_tx,
            coord: Mutex::new(Coord {
                pending_status: false,
                pending_refs: false,
                suspend_depth: 0,
            }),
            cache: Mutex::new(RepoCache {
                info,
                status: StatusSnapshot::default(),
                refs: Vec::new(),
                remotes: Vec::new(),
                stashes: Vec::new(),
                favorites: HashSet::new(),
                show_ignored: false,
                last_error: None,
                watch_error,
            }),
        });
        // The driver holds only a weak reference: when the last Repository
        // clone goes away, RepoInner (and with it the watcher + the sender)
        // drops, the channel closes and the driver exits by itself.
        let weak = Arc::downgrade(&inner);
        tokio::spawn(driver_loop(weak, driver_rx));
        Repository { inner }
    }

    // ---- Read-only accessors -------------------------------------------------

    /// Realpath-normalized repository root.
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// Absolute git dir of this checkout (`.git` or
    /// `.git/worktrees/<name>` for a linked worktree).
    pub fn git_dir(&self) -> &Path {
        &self.inner.git_dir
    }

    /// Shared git dir (differs from `git_dir` in linked worktrees).
    pub fn common_dir(&self) -> &Path {
        &self.inner.common_dir
    }

    /// Folder name of the root, shown in the UI.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn info(&self) -> RepoInfo {
        self.inner.cache.lock().expect("repo cache").info.clone()
    }

    pub fn status(&self) -> StatusSnapshot {
        self.inner.cache.lock().expect("repo cache").status.clone()
    }

    pub fn refs(&self) -> Vec<Ref> {
        self.inner.cache.lock().expect("repo cache").refs.clone()
    }

    pub fn remotes(&self) -> Vec<Remote> {
        self.inner.cache.lock().expect("repo cache").remotes.clone()
    }

    pub fn stashes(&self) -> Vec<Stash> {
        self.inner.cache.lock().expect("repo cache").stashes.clone()
    }

    /// Favorite branch full names (set by the manager).
    pub fn favorites(&self) -> HashSet<String> {
        self.inner
            .cache
            .lock()
            .expect("repo cache")
            .favorites
            .clone()
    }

    pub fn set_favorites(&self, favorites: HashSet<String>) {
        self.inner.cache.lock().expect("repo cache").favorites = favorites;
    }

    /// Whether ignored files are included in the status (default off).
    /// Returns whether subsequent status queries need a different mode.
    pub fn set_show_ignored(&self, show: bool) -> bool {
        let mut cache = self.inner.cache.lock().expect("repo cache");
        std::mem::replace(&mut cache.show_ignored, show) != show
    }

    /// Diagnostics: the last refresh error, if any (refreshes swallow
    /// errors to keep the cached state usable).
    pub fn last_refresh_error(&self) -> Option<String> {
        self.inner
            .cache
            .lock()
            .expect("repo cache")
            .last_error
            .clone()
    }

    /// Live change notifications of this repository.
    pub fn subscribe_changes(&self) -> broadcast::Receiver<RepoChangeEvent> {
        self.inner.event_tx.subscribe()
    }

    // ---- Refresh orchestration ----------------------------------------------

    /// Runs `f` with the automatic refresh suspended, then refreshes
    /// everything once. Use this for multi-step operations so that the UI
    /// does not flicker.
    pub async fn batch<T, F>(&self, f: F) -> Result<T, CoreError>
    where
        F: Future<Output = Result<T, CoreError>>,
    {
        struct ResumeOnDrop<'a> {
            inner: &'a RepoInner,
            outermost: &'a mut bool,
        }
        impl Drop for ResumeOnDrop<'_> {
            fn drop(&mut self) {
                *self.outermost = coord_resume(self.inner);
            }
        }
        let mut outermost = false;
        let result = {
            coord_suspend(&self.inner);
            let _guard = ResumeOnDrop {
                inner: &self.inner,
                outermost: &mut outermost,
            };
            f.await
        };
        if outermost {
            // The mutation may already have completed. A later refresh failure
            // is reported through repository health, not as a failed mutation.
            let _ = self.refresh().await;
        }
        result
    }

    /// Refreshes everything immediately. Health errors are published even
    /// when callers have already performed a mutation and must not retry it.
    pub async fn refresh(&self) -> Result<(), CoreError> {
        self.refresh_pass().await.map(|_| ())
    }

    /// Refreshes immediately and also returns a failure from the refresh pass.
    pub async fn refresh_checked(&self) -> Result<(), CoreError> {
        self.refresh_pass().await?.map_err(CoreError::Other)
    }

    async fn refresh_pass(&self) -> Result<Result<(), String>, CoreError> {
        let (done, rx) = oneshot::channel();
        self.inner
            .driver_tx
            .send(DriverMsg::RefreshNow { done })
            .map_err(|_| CoreError::Other("repository closed".into()))?;
        rx.await
            .map_err(|_| CoreError::Other("repository refresh cancelled".into()))
    }

    // ---- State loaders --------------------------------------------------------

    pub async fn load_info(&self) -> Result<(), CoreError> {
        self.inner.load_info().await
    }

    pub async fn load_status(&self) -> Result<(), CoreError> {
        self.inner.load_status().await
    }

    pub async fn load_refs(&self) -> Result<(), CoreError> {
        self.inner.load_refs().await
    }

    pub async fn load_remotes(&self) -> Result<(), CoreError> {
        self.inner.load_remotes().await
    }

    pub async fn load_stashes(&self) -> Result<(), CoreError> {
        self.inner.load_stashes().await
    }

    // ---- Ongoing operation ---------------------------------------------------

    /// Detects an in-progress merge / rebase / cherry-pick / revert / bisect
    /// from the marker files of the git dir.
    pub fn detect_operation(&self) -> OngoingOperation {
        self.inner.detect_operation()
    }

    // ---- Reads at a revision ---------------------------------------------------

    /// Reads a file at a revision. `ref_or_blob` may be a commit-ish, `:0`
    /// (index), `:1`/`:2`/`:3` (merge stages) or `blob:<oid>` (raw blob,
    /// used by the shelf). A missing object yields empty bytes, like the
    /// reference.
    pub async fn show(&self, ref_or_blob: &str, rel_path: &str) -> Result<Vec<u8>, CoreError> {
        if let Some(oid) = ref_or_blob.strip_prefix("blob:") {
            let out = self
                .inner
                .exec
                .run_with(
                    Some(&self.inner.root),
                    &["cat-file", "blob", oid],
                    exec_opts(true, true),
                )
                .await?;
            return Ok(if out.exit_code == 0 {
                out.stdout
            } else {
                Vec::new()
            });
        }
        let spec = format!("{ref_or_blob}:{rel_path}");
        let out = self
            .inner
            .exec
            .run_with(
                Some(&self.inner.root),
                &["show", spec.as_str()],
                exec_opts(true, true),
            )
            .await?;
        Ok(if out.exit_code == 0 {
            out.stdout
        } else {
            Vec::new()
        })
    }

    /// Reads one `git config` value of the repository.
    pub async fn get_config(&self, key: &str) -> Result<Option<String>, CoreError> {
        let out = self
            .inner
            .exec
            .run_with(
                Some(&self.inner.root),
                &["config", "--get", key],
                exec_opts(true, true),
            )
            .await?;
        Ok(if out.exit_code == 0 {
            Some(out.stdout_utf8().trim().to_string())
        } else {
            None
        })
    }

    // ---- Path helpers & summaries ----------------------------------------------

    /// Absolute path of a repository-relative path.
    pub fn abs_path(&self, rel: &str) -> PathBuf {
        self.inner.root.join(rel)
    }

    /// Path of `abs` relative to the root, seeing through directory aliases
    /// (falls back to the plain relative path when outside, like the
    /// reference).
    pub fn rel_path(&self, abs: &Path) -> String {
        relative_to_root(&self.inner.root, abs).unwrap_or_else(|| {
            path_relative(&self.inner.root, abs)
                .to_string_lossy()
                .into_owned()
        })
    }

    /// Frozen `RepoSummary` DTO (docs/CONTRACTS.md §4) of the cached state.
    pub fn summary(&self) -> RepoSummary {
        let cache = self.inner.cache.lock().expect("repo cache");
        RepoSummary {
            root: self.inner.root_str.clone(),
            name: self.inner.name.clone(),
            active_branch: cache.info.branch.clone(),
            head_short: cache
                .info
                .head_hash
                .as_deref()
                .map(|h| h.chars().take(8).collect::<String>()),
            ahead: cache.info.ahead,
            behind: cache.info.behind,
            has_tracked_changes: !cache.status.changes.is_empty(),
            watch_error: cache.watch_error.clone(),
            refresh_error: cache.last_error.clone(),
        }
    }
}

impl RepoInner {
    async fn load_info(&self) -> Result<(), CoreError> {
        let mut info = self.cache.lock().expect("repo cache").info.clone();
        info.operation = self.detect_operation();

        // --short may return "heads/topic" when a tag named "topic" exists.
        // Strip only the namespace, retaining actual branches named heads/….
        let head = self
            .exec
            .run_with(
                Some(&self.root),
                &["symbolic-ref", "-q", "HEAD"],
                exec_opts(true, true),
            )
            .await?;
        info.branch = if head.exit_code == 0 {
            head.stdout_utf8()
                .trim_end()
                .strip_prefix("refs/heads/")
                .map(str::to_owned)
        } else {
            None
        };
        info.detached = info.branch.is_none();

        let hash = self
            .exec
            .run_with(
                Some(&self.root),
                &["rev-parse", "-q", "--verify", "HEAD"],
                exec_opts(true, true),
            )
            .await?;
        info.head_hash = if hash.exit_code == 0 {
            Some(hash.stdout_utf8().trim().to_string())
        } else {
            None
        };
        info.empty = info.head_hash.is_none();
        info.shallow = self.common_dir.join("shallow").exists();

        info.upstream = None;
        info.ahead = 0;
        info.behind = 0;
        if let Some(branch) = info.branch.clone() {
            let _ = &branch;
            let up = self
                .exec
                .run_with(
                    Some(&self.root),
                    &[
                        "rev-parse",
                        "--abbrev-ref",
                        "--symbolic-full-name",
                        "@{upstream}",
                    ],
                    exec_opts(true, true),
                )
                .await?;
            if up.exit_code == 0 {
                info.upstream = Some(up.stdout_utf8().trim().to_string());
                let counts = self
                    .exec
                    .run_with(
                        Some(&self.root),
                        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
                        exec_opts(true, true),
                    )
                    .await?;
                let counts_out = counts.stdout_utf8();
                let parts: Vec<&str> = counts_out.split_whitespace().collect();
                if parts.len() >= 2 {
                    info.ahead = parts[0].parse().unwrap_or(0);
                    info.behind = parts[1].parse().unwrap_or(0);
                }
            }
        }

        // A rebase in progress: the rebased branch is recorded in the state dir.
        if info.operation == OngoingOperation::Rebase {
            info.rebase_head_name = ["rebase-merge", "rebase-apply"].iter().find_map(|dir| {
                let f = self.git_dir.join(dir).join("head-name");
                std::fs::read_to_string(&f).ok().map(|s| {
                    s.trim()
                        .strip_prefix("refs/heads/")
                        .unwrap_or(s.trim())
                        .to_string()
                })
            });
        } else {
            info.rebase_head_name = None;
        }

        self.cache.lock().expect("repo cache").info = info;
        Ok(())
    }

    async fn load_status(&self) -> Result<(), CoreError> {
        // --no-optional-locks: a background status must not write the index,
        // or the watcher would see it and refresh again.
        let mut args: Vec<&str> = vec![
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
        ];
        let show_ignored = self.cache.lock().expect("repo cache").show_ignored;
        if show_ignored {
            args.push("--ignored=matching");
        }
        let out = self
            .exec
            .run_with(Some(&self.root), &args, exec_opts(true, false))
            .await?;
        let snapshot = parse_status_v2(&self.root_str, &out.stdout_utf8());
        self.cache.lock().expect("repo cache").status = snapshot;
        Ok(())
    }

    async fn load_refs(&self) -> Result<(), CoreError> {
        let fmt = "%(refname)%00%(objectname)%00%(*objectname)%00%(upstream:short)\
%00%(upstream:track,nobracket)%00%(committerdate:unix)%00%(HEAD)%00%(creatordate:unix)";
        let out = self
            .exec
            .run_with(
                Some(&self.root),
                &[
                    "for-each-ref",
                    &format!("--format={fmt}"),
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ],
                exec_opts(true, false),
            )
            .await?;
        let favorites = self.cache.lock().expect("repo cache").favorites.clone();
        let refs = parse_for_each_ref(&favorites, &out.stdout_utf8());
        self.cache.lock().expect("repo cache").refs = refs;
        Ok(())
    }

    async fn load_remotes(&self) -> Result<(), CoreError> {
        let out = self
            .exec
            .run_with(Some(&self.root), &["remote", "-v"], exec_opts(true, false))
            .await?;
        let remotes = parse_remotes(&out.stdout_utf8());
        self.cache.lock().expect("repo cache").remotes = remotes;
        Ok(())
    }

    async fn load_stashes(&self) -> Result<(), CoreError> {
        let out = self
            .exec
            .run_with(
                Some(&self.root),
                &["stash", "list", "--format=%gd%x00%H%x00%gs%x00%ct%x01"],
                exec_opts(true, true),
            )
            .await?;
        let stashes = parse_stashes(&out.stdout_utf8());
        self.cache.lock().expect("repo cache").stashes = stashes;
        Ok(())
    }

    fn detect_operation(&self) -> OngoingOperation {
        let has = |rel: &str| self.git_dir.join(rel).exists();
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
}

/// Quiet `ExecOptions` factory: `allow_failure` keeps non-zero exits as
/// `Ok`, `binary` keeps stdout bytes undecoded.
fn exec_opts(quiet: bool, allow_failure: bool) -> ExecOptions {
    ExecOptions {
        quiet,
        allow_failure,
        ..ExecOptions::default()
    }
}

/// Enters an automatic-refresh-suspended scope (never holds the mutex
/// across an await).
fn coord_suspend(inner: &RepoInner) {
    let mut coord = inner.coord.lock().expect("repo coord");
    coord.suspend_depth += 1;
}

/// Leaves a suspended scope; returns whether it was the outermost one.
fn coord_resume(inner: &RepoInner) -> bool {
    let mut coord = inner.coord.lock().expect("repo coord");
    coord.suspend_depth = coord.suspend_depth.saturating_sub(1);
    coord.suspend_depth == 0
}

/// The refresh driver: the only task that runs refreshes, so they never
/// overlap. Watcher hints are debounced by [`REFRESH_DEBOUNCE`]; explicit
/// `RefreshNow` requests (from [`Repository::refresh`] / [`Repository::batch`])
/// run immediately and are answered when their pass finished.
///
/// Holds only a [`Weak`] reference so that dropping the last
/// [`Repository`] stops the driver.
async fn driver_loop(inner: Weak<RepoInner>, mut rx: mpsc::UnboundedReceiver<DriverMsg>) {
    let mut deadline: Option<Instant> = None;
    let mut waiting: Vec<oneshot::Sender<Result<(), String>>> = Vec::new();
    let mut due = false;
    loop {
        // An immediate refresh (or a debounce that expired) is due.
        if due || !waiting.is_empty() {
            due = false;
            let Some(inner) = inner.upgrade() else { break };
            if !waiting.is_empty() {
                // `refresh()` means: refresh everything once.
                let mut coord = inner.coord.lock().expect("repo coord");
                coord.pending_status = true;
                coord.pending_refs = true;
            }
            deadline = None;
            let result = do_refresh(&inner).await;
            for done in waiting.drain(..) {
                let _ = done.send(result.clone());
            }
            continue;
        }
        let msg = match deadline {
            Some(dl) if dl <= Instant::now() => {
                due = true;
                continue;
            }
            Some(dl) => match tokio::time::timeout_at(dl, rx.recv()).await {
                Ok(msg) => msg,
                Err(_) => {
                    due = true;
                    continue;
                }
            },
            None => rx.recv().await,
        };
        let Some(msg) = msg else {
            break; // All senders dropped: the repository is gone.
        };
        match msg {
            DriverMsg::WatchError(error) => {
                let Some(inner) = inner.upgrade() else { break };
                inner.cache.lock().expect("repo cache").watch_error = Some(error);
                let _ = inner.event_tx.send(RepoChangeEvent {
                    root: inner.root_str.clone(),
                    status: false,
                    refs: false,
                });
            }
            DriverMsg::Event { status, refs } => {
                let Some(inner) = inner.upgrade() else {
                    // The repository was dropped while the message sat in
                    // the queue.
                    break;
                };
                let mut coord = inner.coord.lock().expect("repo coord");
                coord.pending_status |= status;
                coord.pending_refs |= refs;
                if coord.suspend_depth == 0 {
                    deadline = Some(Instant::now() + REFRESH_DEBOUNCE);
                }
            }
            DriverMsg::RefreshNow { done } => waiting.push(done),
        }
    }
}

/// One refresh pass: takes the pending hints, reloads the requested parts
/// and fires the change event.
async fn do_refresh(inner: &RepoInner) -> Result<(), String> {
    let (status, refs) = {
        let mut coord = inner.coord.lock().expect("repo coord");
        let hints = (coord.pending_status, coord.pending_refs);
        coord.pending_status = false;
        coord.pending_refs = false;
        hints
    };
    if !status && !refs {
        return Ok(());
    }
    let mut errors: Vec<String> = Vec::new();
    if status && refs {
        let (i, s, r, m, st) = tokio::join!(
            inner.load_info(),
            inner.load_status(),
            inner.load_refs(),
            inner.load_remotes(),
            inner.load_stashes()
        );
        for res in [i, s, r, m, st] {
            if let Err(e) = res {
                errors.push(e.to_string());
            }
        }
    } else if status {
        let (i, s) = tokio::join!(inner.load_info(), inner.load_status());
        if let Err(e) = i {
            errors.push(e.to_string());
        }
        if let Err(e) = s {
            errors.push(e.to_string());
        }
    } else {
        let (i, r, m, st) = tokio::join!(
            inner.load_info(),
            inner.load_refs(),
            inner.load_remotes(),
            inner.load_stashes()
        );
        for res in [i, r, m, st] {
            if let Err(e) = res {
                errors.push(e.to_string());
            }
        }
    }
    let error = errors.into_iter().next();
    {
        let mut cache = inner.cache.lock().expect("repo cache");
        if error.is_some() || (status && refs) {
            cache.last_error = error.clone();
        }
    }
    let _ = inner.event_tx.send(RepoChangeEvent {
        root: inner.root_str.clone(),
        status,
        refs,
    });
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn cancelled_batch_releases_refresh_suspension() {
        let dir = crate::ops::test_support::TempDir::new("batch-cancel");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let repo = open_repo(&exec, dir.path());
        let mut batch = Box::pin(repo.batch::<(), _>(std::future::pending()));
        tokio::select! {
            biased;
            _ = &mut batch => panic!("unexpected completion"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(repo.inner.coord.lock().unwrap().suspend_depth, 1);
        drop(batch);
        assert_eq!(repo.inner.coord.lock().unwrap().suspend_depth, 0);
    }

    use super::*;
    use crate::env::ShellEnv;
    use rebased_types::{AppSettings, ChangeStatus, ThemeMode};
    use std::ffi::OsString;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn watcher_error_survives_refresh_and_refresh_failure_is_reported() {
        let dir = crate::ops::test_support::TempDir::new("repo-health");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        repo.inner
            .driver_tx
            .send(DriverMsg::WatchError("watch failed".into()))
            .unwrap();
        repo.refresh().await.unwrap();
        assert_eq!(repo.summary().watch_error.as_deref(), Some("watch failed"));
        assert!(repo.summary().refresh_error.is_none());
        fs::rename(dir.path().join(".git"), dir.path().join("git-disabled")).unwrap();
        assert!(repo.refresh_checked().await.is_err());
        assert!(repo.summary().refresh_error.is_some());
        fs::rename(dir.path().join("git-disabled"), dir.path().join(".git")).unwrap();
        repo.refresh().await.unwrap();
        assert!(repo.summary().refresh_error.is_none());
        assert_eq!(repo.summary().watch_error.as_deref(), Some("watch failed"));
    }

    #[tokio::test]
    async fn watcher_start_failure_is_not_cleared_by_a_successful_refresh() {
        let dir = crate::ops::test_support::TempDir::new("repo-watch-start");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let missing = dir.path().join("missing-git-dir");
        let repo = Repository::new(exec, dir.path().to_path_buf(), missing.clone(), missing);
        assert!(repo.summary().watch_error.is_some());
        repo.refresh().await.unwrap();
        assert!(repo.summary().watch_error.is_some());
    }

    #[tokio::test]
    async fn successful_batch_is_not_reported_as_failed_when_refresh_fails() {
        let dir = crate::ops::test_support::TempDir::new("batch-refresh-error");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let repo = open_repo(&exec, dir.path());
        let value = repo
            .batch(async {
                fs::write(dir.path().join("completed"), b"saved").unwrap();
                fs::rename(dir.path().join(".git"), dir.path().join("git-disabled")).unwrap();
                Ok::<_, CoreError>(42)
            })
            .await
            .unwrap();
        assert_eq!(value, 42);
        assert_eq!(fs::read(dir.path().join("completed")).unwrap(), b"saved");
        assert!(repo.summary().refresh_error.is_some());
        fs::rename(dir.path().join("git-disabled"), dir.path().join(".git")).unwrap();
    }

    fn test_executor() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: 1000,
                ..AppSettings::default()
            },
            ShellEnv {
                path: OsString::from("/usr/bin:/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// Unique temp dir (std::env::temp_dir + pid + nanos — no extra deps).
    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-repo-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    async fn init_repo(exec: &GitExecutor, dir: &Path) {
        exec.run(Some(dir), &["init", "."]).await.unwrap();
        exec.run(Some(dir), &["config", "user.email", "test@example.com"])
            .await
            .unwrap();
        exec.run(Some(dir), &["config", "user.name", "Test"])
            .await
            .unwrap();
    }

    async fn commit_all(exec: &GitExecutor, dir: &Path, message: &str) {
        exec.run(Some(dir), &["add", "-A"]).await.unwrap();
        exec.run(Some(dir), &["commit", "-m", message])
            .await
            .unwrap();
    }

    fn open_repo(exec: &GitExecutor, dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        Repository::new(exec.clone(), dir.to_path_buf(), git_dir.clone(), git_dir)
    }

    async fn current_branch(exec: &GitExecutor, dir: &Path) -> String {
        let out = exec
            .run(Some(dir), &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .unwrap();
        out.stdout_utf8().trim().to_string()
    }

    #[tokio::test]
    async fn detect_operation_from_marker_files() {
        let dir = temp_dir("detect");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        let repo = open_repo(&exec, &dir);
        assert_eq!(repo.detect_operation(), OngoingOperation::None);

        // A directory `rebase-merge` (interactive rebase) or the legacy
        // `rebase-apply/rebasing` marker: rebase in progress.
        fs::create_dir_all(dir.join(".git/rebase-merge")).unwrap();
        assert_eq!(repo.detect_operation(), OngoingOperation::Rebase);
        fs::remove_dir_all(dir.join(".git/rebase-merge")).unwrap();
        fs::create_dir_all(dir.join(".git/rebase-apply")).unwrap();
        fs::write(dir.join(".git/rebase-apply/rebasing"), b"").unwrap();
        assert_eq!(repo.detect_operation(), OngoingOperation::Rebase);
        // `applying` alone: an `git am` in progress.
        fs::remove_file(dir.join(".git/rebase-apply/rebasing")).unwrap();
        fs::write(dir.join(".git/rebase-apply/applying"), b"").unwrap();
        assert_eq!(repo.detect_operation(), OngoingOperation::Am);
        fs::remove_dir_all(dir.join(".git/rebase-apply")).unwrap();

        for (marker, expected) in [
            ("MERGE_HEAD", OngoingOperation::Merge),
            ("CHERRY_PICK_HEAD", OngoingOperation::CherryPick),
            ("REVERT_HEAD", OngoingOperation::Revert),
            ("BISECT_LOG", OngoingOperation::Bisect),
        ] {
            fs::write(dir.join(".git").join(marker), b"0123456789abcdef\n").unwrap();
            assert_eq!(repo.detect_operation(), expected, "marker {marker}");
            fs::remove_file(dir.join(".git").join(marker)).unwrap();
        }
        assert_eq!(repo.detect_operation(), OngoingOperation::None);
    }

    #[tokio::test]
    async fn refresh_loads_branch_head_and_summary() {
        let dir = temp_dir("info");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), "hello\n").unwrap();
        commit_all(&exec, &dir, "init").await;

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        assert!(
            repo.last_refresh_error().is_none(),
            "{:?}",
            repo.last_refresh_error()
        );

        let info = repo.info();
        let branch = current_branch(&exec, &dir).await;
        assert_eq!(info.branch.as_deref(), Some(branch.as_str()));
        assert!(!info.detached);
        let head = info.head_hash.as_deref().expect("head hash");
        assert_eq!(head.len(), 40);
        assert!(head.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!info.empty);
        assert!(!info.shallow);
        assert_eq!(info.operation, OngoingOperation::None);
        assert_eq!(info.root, dir.to_string_lossy());
        assert_eq!(info.name, dir.file_name().unwrap().to_string_lossy());

        let summary = repo.summary();
        assert_eq!(summary.root, dir.to_string_lossy());
        assert_eq!(summary.active_branch.as_deref(), Some(branch.as_str()));
        assert_eq!(summary.head_short.as_deref(), Some(&head[..8]));
        assert_eq!(summary.ahead, 0);
        assert_eq!(summary.behind, 0);
        assert!(!summary.has_tracked_changes);
    }

    #[tokio::test]
    async fn head_keeps_the_branch_name_when_a_tag_has_the_same_name() {
        let dir = temp_dir("branch-tag");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        let repo = open_repo(&exec, &dir);
        fs::write(dir.join("a.txt"), "base").unwrap();
        commit_all(&exec, &dir, "base").await;
        for name in ["topic", "heads/nested"] {
            exec.run(Some(&dir), &["switch", "-c", name]).await.unwrap();
            exec.run(Some(&dir), &["tag", name]).await.unwrap();
            repo.load_info().await.unwrap();
            assert_eq!(repo.info().branch.as_deref(), Some(name));
            assert_eq!(
                crate::ops::engine::current_branch(&exec, &dir)
                    .await
                    .as_deref(),
                Some(name)
            );
        }
        exec.run(Some(&dir), &["switch", "--detach", "HEAD"])
            .await
            .unwrap();
        repo.load_info().await.unwrap();
        assert!(repo.info().detached);
        assert_eq!(repo.info().branch, None);
        assert_eq!(crate::ops::engine::current_branch(&exec, &dir).await, None);
    }

    #[tokio::test]
    async fn refresh_of_an_empty_repo() {
        let dir = temp_dir("empty");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();

        let info = repo.info();
        // Unborn branch: known name, no commit yet.
        assert!(info.branch.is_some());
        assert!(!info.detached);
        assert!(info.head_hash.is_none());
        assert!(info.empty);
        assert_eq!(info.operation, OngoingOperation::None);
    }

    #[tokio::test]
    async fn status_parsing_in_a_real_repository() {
        let dir = temp_dir("status");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("del.txt"), "delete me\n").unwrap();
        fs::write(dir.join("rename.txt"), "rename me\n").unwrap();
        commit_all(&exec, &dir, "base").await;

        // Work-tree modification.
        fs::write(dir.join("a.txt"), "one and a half\n").unwrap();
        // Staged addition.
        fs::write(dir.join("new.txt"), "new\n").unwrap();
        exec.run(Some(&dir), &["add", "new.txt"]).await.unwrap();
        // Work-tree deletion.
        fs::remove_file(dir.join("del.txt")).unwrap();
        // Staged rename (porcelain v2 reports it as record 2 + origPath).
        exec.run(Some(&dir), &["mv", "rename.txt", "renamed.txt"])
            .await
            .unwrap();
        // Untracked file.
        fs::write(dir.join("untracked.txt"), "?\n").unwrap();

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        let snapshot = repo.status();
        assert!(
            repo.last_refresh_error().is_none(),
            "{:?}",
            repo.last_refresh_error()
        );

        let find = |p: &str| snapshot.changes.iter().find(|c| c.path == p);
        let modified = find("a.txt").expect("a.txt modified");
        assert_eq!(modified.status, ChangeStatus::Modified);
        assert_eq!(modified.index.as_deref(), Some("."));
        assert_eq!(modified.work_tree.as_deref(), Some("M"));
        let added = find("new.txt").expect("new.txt added");
        assert_eq!(added.status, ChangeStatus::Added);
        assert_eq!(added.index.as_deref(), Some("A"));
        let deleted = find("del.txt").expect("del.txt deleted");
        assert_eq!(deleted.status, ChangeStatus::Deleted);
        assert_eq!(deleted.work_tree.as_deref(), Some("D"));
        let renamed = find("renamed.txt").expect("renamed.txt");
        assert_eq!(renamed.status, ChangeStatus::Renamed);
        assert_eq!(renamed.old_path.as_deref(), Some("rename.txt"));

        assert_eq!(snapshot.unversioned.len(), 1);
        assert_eq!(snapshot.unversioned[0].path, "untracked.txt");
        assert_eq!(snapshot.unversioned[0].status, ChangeStatus::Unversioned);
        assert!(snapshot.conflicts.is_empty());
        assert!(snapshot.ignored.is_empty(), "ignored needs opt-in");
        assert!(repo.summary().has_tracked_changes);

        // Opt-in ignored listing.
        fs::write(dir.join(".gitignore"), "/ignored.txt\n").unwrap();
        commit_all(&exec, &dir, "gitignore").await;
        fs::write(dir.join("ignored.txt"), "x\n").unwrap();
        repo.set_show_ignored(true);
        repo.refresh().await.unwrap();
        let snapshot = repo.status();
        assert_eq!(snapshot.ignored.len(), 1, "{:?}", snapshot.ignored);
        assert_eq!(snapshot.ignored[0].path, "ignored.txt");
        assert_eq!(snapshot.ignored[0].status, ChangeStatus::Ignored);
    }

    #[tokio::test]
    async fn conflict_status_and_merge_operation() {
        let dir = temp_dir("conflict");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("f.txt"), "base\n").unwrap();
        commit_all(&exec, &dir, "base").await;
        let main = current_branch(&exec, &dir).await;

        exec.run(Some(&dir), &["checkout", "-b", "feature"])
            .await
            .unwrap();
        fs::write(dir.join("f.txt"), "feature\n").unwrap();
        commit_all(&exec, &dir, "feature").await;
        exec.run(Some(&dir), &["checkout", &main]).await.unwrap();
        fs::write(dir.join("f.txt"), "main\n").unwrap();
        commit_all(&exec, &dir, "main").await;

        // The merge fails with a conflict (non-zero exit).
        let merge = exec
            .run_with(
                Some(&dir),
                &["merge", "feature"],
                ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_ne!(merge.exit_code, 0);

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        assert_eq!(repo.detect_operation(), OngoingOperation::Merge);
        assert_eq!(repo.info().operation, OngoingOperation::Merge);

        let snapshot = repo.status();
        assert_eq!(snapshot.conflicts.len(), 1, "{:?}", snapshot.conflicts);
        let conflict = &snapshot.conflicts[0];
        assert_eq!(conflict.path, "f.txt");
        assert_eq!(conflict.status, ChangeStatus::Unmerged);
        assert!(conflict.index.is_some());
        assert!(conflict.work_tree.is_some());
        // Conflicts are also tracked as changes.
        assert!(snapshot.changes.iter().any(|c| c.path == "f.txt"));
    }

    #[tokio::test]
    async fn cherry_pick_conflict_operation() {
        let dir = temp_dir("cherry");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("f.txt"), "base\n").unwrap();
        commit_all(&exec, &dir, "base").await;
        let main = current_branch(&exec, &dir).await;

        exec.run(Some(&dir), &["checkout", "-b", "side"])
            .await
            .unwrap();
        fs::write(dir.join("f.txt"), "side\n").unwrap();
        commit_all(&exec, &dir, "side").await;
        let cherry = exec
            .run(Some(&dir), &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .stdout_utf8()
            .trim()
            .to_string();
        exec.run(Some(&dir), &["checkout", &main]).await.unwrap();
        fs::write(dir.join("f.txt"), "main\n").unwrap();
        commit_all(&exec, &dir, "main").await;

        let pick = exec
            .run_with(
                Some(&dir),
                &["cherry-pick", cherry.as_str()],
                ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_ne!(pick.exit_code, 0, "expected a cherry-pick conflict");

        let repo = open_repo(&exec, &dir);
        assert_eq!(repo.detect_operation(), OngoingOperation::CherryPick);
    }

    #[tokio::test]
    async fn refs_remotes_stashes_and_ahead_behind() {
        let dir = temp_dir("refs");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(&exec, &dir, "base").await;
        let main = current_branch(&exec, &dir).await;
        // The annotated tag below points at this commit; HEAD advances later.
        let base_hash = exec
            .run(Some(&dir), &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .stdout_utf8()
            .trim()
            .to_string();

        // Local branch + annotated tag.
        exec.run(Some(&dir), &["branch", "dev"]).await.unwrap();
        exec.run(Some(&dir), &["tag", "-a", "v1", "-m", "release"])
            .await
            .unwrap();

        // A bare "origin" the repository can track and push to.
        let origin = temp_dir("refs-origin");
        exec.run(Some(&origin), &["init", "--bare", "."])
            .await
            .unwrap();
        exec.run(
            Some(&dir),
            &["remote", "add", "origin", origin.to_string_lossy().as_ref()],
        )
        .await
        .unwrap();
        exec.run(Some(&dir), &["push", "-u", "origin", main.as_str()])
            .await
            .unwrap();

        // A stash to list.
        fs::write(dir.join("a.txt"), "wip\n").unwrap();
        exec.run(Some(&dir), &["stash"]).await.unwrap();

        // One local commit on top of the pushed branch: ahead 1.
        fs::write(dir.join("b.txt"), "b\n").unwrap();
        commit_all(&exec, &dir, "ahead").await;

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        assert!(
            repo.last_refresh_error().is_none(),
            "{:?}",
            repo.last_refresh_error()
        );

        let info = repo.info();
        assert_eq!(info.ahead, 1, "ahead: {info:?}");
        assert_eq!(info.behind, 0, "behind: {info:?}");
        assert_eq!(
            info.upstream.as_deref(),
            Some(format!("origin/{main}").as_str())
        );

        let refs = repo.refs();
        let local = refs
            .iter()
            .find(|r| r.full_name == format!("refs/heads/{main}"))
            .expect("current local branch");
        assert_eq!(local.current, Some(true));
        assert_eq!(local.ahead, Some(1));
        assert!(local.upstream_gone.is_some());
        let dev = refs
            .iter()
            .find(|r| r.full_name == "refs/heads/dev")
            .expect("dev branch");
        assert_eq!(dev.current, Some(false));
        let remote = refs
            .iter()
            .find(|r| r.full_name == format!("refs/remotes/origin/{main}"))
            .expect("remote-tracking branch");
        assert_eq!(remote.remote.as_deref(), Some("origin"));
        // The annotated tag points at the tagged commit (peeled), not the
        // tag object.
        let tag = refs
            .iter()
            .find(|r| r.full_name == "refs/tags/v1")
            .expect("tag");
        assert_eq!(tag.hash, base_hash);
        assert!(tag.date.is_some());
        // The remote's HEAD symref is not listed.
        assert!(!refs
            .iter()
            .any(|r| r.full_name == "refs/remotes/origin/HEAD"));

        let remotes = repo.remotes();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].fetch_url, origin.to_string_lossy());
        assert_eq!(remotes[0].push_url, origin.to_string_lossy());

        let stashes = repo.stashes();
        assert_eq!(stashes.len(), 1, "{stashes:?}");
        assert_eq!(stashes[0].index, 0);
        assert_eq!(stashes[0].ref_name, "stash@{0}");
        assert_eq!(stashes[0].hash.len(), 40);
        assert_eq!(stashes[0].branch.as_deref(), Some(main.as_str()));
        assert!(stashes[0].date > 0);
        // The "WIP on <branch>: " prefix is stripped into branch + message;
        // the message keeps the short-hash + commit subject, like the reference.
        assert!(
            stashes[0].message.contains("base"),
            "message: {}",
            stashes[0].message
        );
        assert!(
            !stashes[0].message.contains("WIP on"),
            "message: {}",
            stashes[0].message
        );
    }

    #[tokio::test]
    async fn show_reads_revisions_and_blobs() {
        let dir = temp_dir("show");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), "hello\n").unwrap();
        commit_all(&exec, &dir, "init").await;

        let repo = open_repo(&exec, &dir);
        assert_eq!(repo.show("HEAD", "a.txt").await.unwrap(), b"hello\n");

        // A raw blob by object id.
        let oid = exec
            .run(Some(&dir), &["hash-object", "-w", "a.txt"])
            .await
            .unwrap()
            .stdout_utf8()
            .trim()
            .to_string();
        assert_eq!(
            repo.show(&format!("blob:{oid}"), "").await.unwrap(),
            b"hello\n"
        );

        // The index spelling (`:0`) after staging an edit.
        fs::write(dir.join("a.txt"), "staged\n").unwrap();
        exec.run(Some(&dir), &["add", "a.txt"]).await.unwrap();
        assert_eq!(repo.show(":0", "a.txt").await.unwrap(), b"staged\n");

        // A missing path yields empty bytes, like the reference.
        assert!(repo.show("HEAD", "missing.txt").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn get_config_reads_and_misses() {
        let dir = temp_dir("config");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        let repo = open_repo(&exec, &dir);
        assert_eq!(
            repo.get_config("user.email").await.unwrap().as_deref(),
            Some("test@example.com")
        );
        assert_eq!(repo.get_config("no.such.key.here").await.unwrap(), None);
    }

    #[tokio::test]
    async fn rel_path_and_abs_path_round_trip() {
        let dir = temp_dir("relpath");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        let repo = open_repo(&exec, &dir);
        let abs = dir.join("src").join("a.ts");
        assert_eq!(repo.rel_path(&abs), "src/a.ts");
        assert_eq!(repo.abs_path("src/a.ts"), abs);
        // The root itself maps to the empty relative path.
        assert_eq!(repo.rel_path(&dir), "");
    }

    #[tokio::test]
    async fn batch_coalesces_into_one_refresh() {
        let dir = temp_dir("batch");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(&exec, &dir, "base").await;

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        let rx = Arc::new(tokio::sync::Mutex::new(repo.subscribe_changes()));
        {
            let mut guard = rx.lock().await;
            while guard.try_recv().is_ok() {}
        }

        // Two watcher-visible operations inside one batch: no events fire
        // while the automatic refresh is suspended…
        let repo_clone = repo.clone();
        let dir_clone = dir.clone();
        let rx_clone = Arc::clone(&rx);
        let events_during_batch = repo
            .batch(async move {
                fs::write(dir_clone.join("a.txt"), "two\n").unwrap();
                // `git branch` touches .git/refs — a refs-visible operation.
                repo_clone.exec_branch_quiet().await;
                // Nothing fired yet: the refresh is suspended.
                let mut guard = rx_clone.lock().await;
                let mut n = 0;
                while guard.try_recv().is_ok() {
                    n += 1;
                }
                Ok(n)
            })
            .await
            .unwrap();
        assert_eq!(events_during_batch, 0, "batch must suspend notifications");

        // …and afterwards a merged refresh pass happened.
        let mut guard = rx.lock().await;
        let first = tokio::time::timeout(Duration::from_millis(2000), guard.recv())
            .await
            .expect("a merged refresh event after the batch")
            .unwrap();
        assert!(first.status, "{first:?}");
        assert!(first.refs, "{first:?}");
        // No refresh storm afterwards: FSEvents may deliver the two
        // operations a little late (one coalesced follow-up pass at most).
        let window = tokio::time::Instant::now() + Duration::from_millis(1000);
        let mut extra = 0;
        while let Ok(_ev) = tokio::time::timeout_at(window, guard.recv()).await {
            extra += 1;
            assert!(extra <= 1, "refresh storm: {extra} extra events");
        }
    }

    /// Helper of `batch_coalesces_into_one_refresh` (test-only).
    impl Repository {
        async fn exec_branch_quiet(&self) {
            self.inner
                .exec
                .run_with(
                    Some(&self.inner.root),
                    &["branch", "side"],
                    ExecOptions {
                        quiet: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
    }

    /// Wait for a real watcher-driven refresh of a fixture ref before starting
    /// timing assertions, then drain queued bootstrap events until quiet.
    async fn settled_fsevents_fixture(
        exec: &GitExecutor,
        dir: &Path,
    ) -> (Repository, broadcast::Receiver<RepoChangeEvent>) {
        init_repo(exec, dir).await;
        // Do not let a fixture commit launch maintenance after the watcher starts.
        for (key, value) in [("maintenance.auto", "false"), ("gc.auto", "0")] {
            exec.run(Some(dir), &["config", key, value]).await.unwrap();
        }
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(exec, dir, "base").await;
        let repo = open_repo(exec, dir);
        let mut rx = repo.subscribe_changes();
        exec.run(Some(dir), &["branch", "watcher-ready"])
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = rx.recv().await.unwrap();
                if event.refs && repo.refs().iter().any(|r| r.name == "watcher-ready") {
                    break;
                }
            }
            while let Ok(event) = tokio::time::timeout(REFRESH_DEBOUNCE * 2, rx.recv()).await {
                event.unwrap();
            }
        })
        .await
        .expect("watchers must deliver the fixture ref and settle");
        (repo, rx)
    }

    #[tokio::test]
    async fn fsevents_reports_a_worktree_change_within_a_second() {
        let dir = temp_dir("fsevents");
        let exec = test_executor();
        let (repo, mut rx) = settled_fsevents_fixture(&exec, &dir).await;

        let started = std::time::Instant::now();
        fs::write(dir.join("b.txt"), "hello\n").unwrap();
        let event = tokio::time::timeout(Duration::from_millis(1000), rx.recv())
            .await
            .expect("a work-tree change must notify within 1s")
            .unwrap();
        let elapsed = started.elapsed();
        assert!(event.status, "worktree change: {event:?}");
        assert!(!event.refs, "worktree change: {event:?}");
        assert_eq!(event.root, dir.to_string_lossy());
        assert!(repo
            .status()
            .unversioned
            .iter()
            .any(|file| file.path == "b.txt"));
        assert!(
            elapsed < Duration::from_secs(1),
            "notification too slow: {elapsed:?}"
        );

        // No refresh storm afterwards: coalesce, refresh once, stay quiet.
        let mut count = 0;
        let window = tokio::time::Instant::now() + Duration::from_millis(1200);
        while let Ok(ev) = tokio::time::timeout_at(window, rx.recv()).await {
            let _ = ev;
            count += 1;
            assert!(count <= 3, "refresh storm: {count} extra events");
        }
        assert!(count <= 3, "refresh storm: {count} extra events");
    }

    #[tokio::test]
    async fn fsevents_reports_ref_changes_and_filters_noise() {
        let dir = temp_dir("fsevents-noise");
        let exec = test_executor();
        let (repo, mut rx) = settled_fsevents_fixture(&exec, &dir).await;

        // A lock file coming and going is noise, not a signal.
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, b"").unwrap();
        fs::remove_file(&lock).unwrap();
        // FSEvents can also report metadata on the bookkeeping directories
        // themselves, not only notifications for their descendants.
        #[cfg(unix)]
        for path in [".git/objects", ".git/logs"] {
            fs::File::open(dir.join(path))
                .unwrap()
                .set_modified(SystemTime::now() + Duration::from_secs(1))
                .unwrap();
        }
        if let Ok(ev) = tokio::time::timeout(Duration::from_millis(700), rx.recv()).await {
            panic!("Git bookkeeping noise triggered a refresh: {ev:?}");
        }

        // A ref change is a signal and refreshes both parts.
        exec.run(Some(&dir), &["branch", "fresh"]).await.unwrap();
        let event = tokio::time::timeout(Duration::from_millis(1000), rx.recv())
            .await
            .expect("a ref change must notify within 1s")
            .unwrap();
        assert!(event.refs, "ref change: {event:?}");
        assert!(event.status, "git dir changes refresh both: {event:?}");
        assert_eq!(repo.refs().iter().any(|r| r.name == "fresh"), true);
    }
}
