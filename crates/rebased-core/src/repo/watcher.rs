//! FSEvents-backed repository watching (`notify` crate; the recommended
//! watcher is FSEvents on macOS) — port of the file watchers of the reference
//! `src/git/repository.ts`.
//!
//! Three watches, each with strict noise filtering:
//! - `git_dir` (recursive): anything but locks / objects / logs / FETCH_HEAD
//!   triggers `(status = true, refs = true)`;
//! - `common_dir/refs` (only when the common dir differs — linked worktrees):
//!   triggers `(status = false, refs = true)`;
//! - `root` (recursive): anything but `.git` triggers `(status = true,
//!   refs = false)`.
//!
//! Events are reported through a callback; the 300ms debounce that coalesces
//! them lives in [`super::repository`].

use std::path::Path;
use std::sync::Arc;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::CoreError;

/// Watches the internals and the working tree of one repository.
pub struct RepoWatcher {
    // Held alive: dropping a `notify` watcher stops watching.
    #[allow(dead_code)]
    watchers: Vec<RecommendedWatcher>,
}

impl RepoWatcher {
    /// Starts watching. `on_event(status, refs)` is invoked from the
    /// watcher's event-delivery thread — it must be cheap and non-blocking
    /// (push into a channel).
    pub fn new(
        root: &Path,
        git_dir: &Path,
        common_dir: &Path,
        on_event: Arc<dyn Fn(bool, bool) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<RepoWatcher, CoreError> {
        let mut watchers = Vec::with_capacity(3);

        // 1. The git dir: index, refs, HEAD, in-progress-operation markers.
        let callback =
            {
                let on_event = Arc::clone(&on_event);
                let on_error = Arc::clone(&on_error);
                let git_dir = git_dir.to_path_buf();
                move |res: Result<notify::Event, notify::Error>| {
                    if let Err(e) = &res {
                        on_error(e.to_string());
                    }
                    if let Ok(ev) = res {
                        if ev.paths.iter().any(|p| {
                            rel_slash(&git_dir, p).is_some_and(|rel| !is_git_dir_noise(&rel))
                        }) {
                            on_event(true, true);
                        }
                    }
                }
            };
        let mut git_dir_watcher = notify::recommended_watcher(callback)
            .map_err(|e| CoreError::Other(format!("git dir watcher: {e}")))?;
        git_dir_watcher
            .watch(git_dir, RecursiveMode::Recursive)
            .map_err(|e| CoreError::Other(format!("watch git dir: {e}")))?;
        watchers.push(git_dir_watcher);

        // 2. A linked worktree shares refs with the common git dir.
        if common_dir != git_dir {
            let common_refs = common_dir.join("refs");
            let callback = {
                let on_event = Arc::clone(&on_event);
                let on_error = Arc::clone(&on_error);
                move |res: Result<notify::Event, notify::Error>| {
                    if let Err(e) = &res {
                        on_error(e.to_string());
                    }
                    if res.is_ok() {
                        on_event(false, true);
                    }
                }
            };
            let mut common_watcher = notify::recommended_watcher(callback)
                .map_err(|e| CoreError::Other(format!("common refs watcher: {e}")))?;
            common_watcher
                .watch(&common_refs, RecursiveMode::Recursive)
                .map_err(|e| CoreError::Other(format!("watch common refs: {e}")))?;
            watchers.push(common_watcher);
        }

        // 3. The working tree (the git dir watcher above already covers the
        //    nested `.git` in a plain repository).
        let callback =
            {
                let on_event = Arc::clone(&on_event);
                let on_error = Arc::clone(&on_error);
                let root = root.to_path_buf();
                move |res: Result<notify::Event, notify::Error>| {
                    if let Err(e) = &res {
                        on_error(e.to_string());
                    }
                    if let Ok(ev) = res {
                        if ev.paths.iter().any(|p| {
                            rel_slash(&root, p).is_some_and(|rel| !is_worktree_noise(&rel))
                        }) {
                            on_event(true, false);
                        }
                    }
                }
            };
        let mut worktree_watcher = notify::recommended_watcher(callback)
            .map_err(|e| CoreError::Other(format!("worktree watcher: {e}")))?;
        worktree_watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| CoreError::Other(format!("watch worktree: {e}")))?;
        watchers.push(worktree_watcher);

        Ok(RepoWatcher { watchers })
    }
}

/// Noise inside the git dir: the empty path (the dir itself — Windows reports
/// it whenever an entry such as `index.lock` comes and goes), anything from a
/// parent directory, index/ref locks, the object store, FETCH_HEAD and the
/// reflogs (including events on the object and reflog directories themselves).
///
/// Note: `..` matches any path starting with two dots, including a file
/// literally named `..foo` — the same as the reference's `startsWith('..')`.
fn is_git_dir_noise(rel: &str) -> bool {
    rel.is_empty()
        || rel.starts_with("..")
        || rel.ends_with(".lock")
        || rel == "objects"
        || rel.starts_with("objects/")
        || rel == "FETCH_HEAD"
        || rel == "logs"
        || rel.starts_with("logs/")
}

/// Noise inside the working tree: the `.git` directory and anything from a
/// parent directory.
fn is_worktree_noise(rel: &str) -> bool {
    rel == ".git" || rel.starts_with(".git/") || rel.starts_with("..")
}

/// Lexical relative path of `target` under `base`, with `/` separators.
/// `None` when `target` is outside `base`.
fn rel_slash(base: &Path, target: &Path) -> Option<String> {
    let b: Vec<_> = base.components().collect();
    let t: Vec<_> = target.components().collect();
    if b.len() > t.len() {
        return None;
    }
    for (x, y) in b.iter().zip(&t) {
        if x != y {
            return None;
        }
    }
    Some(
        t[b.len()..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn git_dir_noise_filter() {
        // The empty path is the git dir itself.
        assert!(is_git_dir_noise(""));
        // Parent escapes and names starting with "..".
        assert!(is_git_dir_noise(".."));
        assert!(is_git_dir_noise("../index"));
        assert!(is_git_dir_noise("..foo"));
        // Locks.
        assert!(is_git_dir_noise("index.lock"));
        assert!(is_git_dir_noise("refs/heads/master.lock"));
        assert!(is_git_dir_noise("shallow.lock"));
        // Object store, FETCH_HEAD, reflogs.
        assert!(is_git_dir_noise("objects"));
        assert!(is_git_dir_noise("objects/ab/cdef"));
        assert!(is_git_dir_noise("FETCH_HEAD"));
        assert!(is_git_dir_noise("logs"));
        assert!(is_git_dir_noise("logs/HEAD"));
        assert!(is_git_dir_noise("logs/refs/heads/master"));
        // Real signals pass.
        assert!(!is_git_dir_noise("objects-backup"));
        assert!(!is_git_dir_noise("logs-backup"));
        assert!(!is_git_dir_noise("index"));
        assert!(!is_git_dir_noise("HEAD"));
        assert!(!is_git_dir_noise("refs/heads/master"));
        assert!(!is_git_dir_noise("MERGE_HEAD"));
        assert!(!is_git_dir_noise("rebase-merge"));
        // A name that merely ends with "lock" (no dot) is a signal.
        assert!(!is_git_dir_noise("deadlock"));
    }

    #[test]
    fn worktree_noise_filter() {
        assert!(is_worktree_noise(".git"));
        assert!(is_worktree_noise(".git/HEAD"));
        assert!(is_worktree_noise(".."));
        assert!(is_worktree_noise("../outside.txt"));
        // Real work tree changes pass.
        assert!(!is_worktree_noise("src/a.ts"));
        assert!(!is_worktree_noise(".gitignore"));
        // Parity with the reference: any relative path starting with ".."
        // (including a file literally named "..foo") is noise here — the
        // reference's `startsWith('..')`.
        assert!(is_worktree_noise("..ignored-name.ts"));
    }

    #[test]
    fn rel_slash_computes_forward_slash_relative_paths() {
        let base = Path::new("/repo");
        assert_eq!(
            rel_slash(base, &PathBuf::from("/repo/src/a.ts")).as_deref(),
            Some("src/a.ts")
        );
        assert_eq!(
            rel_slash(base, &PathBuf::from("/repo")).as_deref(),
            Some("")
        );
        assert_eq!(rel_slash(base, &PathBuf::from("/other/x.txt")), None);
        assert_eq!(
            rel_slash(&PathBuf::from("/repo/sub"), &PathBuf::from("/repo/x.txt")),
            None
        );
    }
}
