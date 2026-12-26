//! Commit toolchain (no-staging-area mode) — Wave 3, P2-A/P2-B.
//!
//! Submodules: `changelists` (multi-changelist model + checked-file state,
//! persisted into the `Store` KV under `changelists:<workspace>`),
//! `git_ops` (`--only --pathspec-from-file=- --pathspec-file-nul`
//! checked-path commit, merge-time degradation, `amend!` autosquash,
//! `commit_movements` temp index, rollback), `patch` (temp-index binary
//! patches, reverse/rebase transforms), `shelf` (patch + untracked blobs +
//! recycle bin), `stash` and `service` (the `CommitViewState` composer).
//!
//! Port of the reference `src/features/commit/{changelists,gitOps,shelf,
//! patchDialog,patchCommits,view}.ts` (see docs/PLAN.md §2.2 decision C:
//! the real index is NEVER copied back — checked paths are committed with
//! `git commit --only --pathspec-from-file=- --pathspec-file-nul`).

pub mod changelists;
pub mod git_ops;
pub mod patch;
mod rebase;
pub(crate) use rebase::snapshot as rebase_snapshot;
pub mod service;
pub mod shelf;
pub mod stash;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_types::Change;

use crate::error::CoreError;

/// Key of a change as used in `included` and changelist assignments:
/// `${root}\0${path}` (port of `changeKey` in `shared/commitProtocol.ts`).
pub fn change_key(root: &str, path: &str) -> String {
    format!("{root}\0{path}")
}

/// Key of a [`Change`].
pub fn change_key_of(c: &Change) -> String {
    change_key(&c.root, &c.path)
}

/// All paths touched by the changes (both sides of renames), first-seen
/// order (port of `changePaths`).
pub fn change_paths(changes: &[Change]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for c in changes {
        for p in [&c.path].into_iter().chain(c.old_path.iter()) {
            if seen.insert(p.clone()) {
                out.push(p.clone());
            }
        }
    }
    out
}

/// NUL-separated stdin payload of `--pathspec-from-file=- --pathspec-file-nul`
/// (port of `nulList`).
pub(crate) fn nul_list(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in paths {
        out.extend_from_slice(p.as_bytes());
        out.push(0);
    }
    out
}

/// `Vec<String>` → `&[&str]` for the executor's borrowed-args API.
pub(crate) fn arg_refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// Unique non-empty id: `<prefix>-<base36(ms)>-<seq>` (port of the
/// `Date.now().toString(36)` ids of the reference).
pub(crate) fn new_id(prefix: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ms = unix_now_millis() as u64;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{seq}", base36(ms))
}

pub(crate) fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn unix_now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("base36 is ascii")
}

/// A temporary path removed on drop (files via `remove_file`, directories
/// via `remove_dir_all`). Used for the `GIT_INDEX_FILE` scratch indexes.
pub(crate) struct TempPath {
    path: PathBuf,
    dir: bool,
}

impl TempPath {
    /// A not-yet-existing temp file path (git creates it on first write).
    pub(crate) fn file(prefix: &str) -> Result<TempPath, CoreError> {
        Ok(TempPath {
            path: std::env::temp_dir()
                .join(format!(
                    "{prefix}-{}-{}",
                    std::process::id(),
                    unix_now_millis()
                ))
                .with_extension(format!("{}", TMP_SEQ.fetch_add(1, Ordering::Relaxed))),
            dir: false,
        })
    }
}

impl std::fmt::Display for TempPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.path.to_string_lossy())
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl Drop for TempPath {
    fn drop(&mut self) {
        if self.dir {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use rebased_types::{AppSettings, Change, ThemeMode};

    use crate::env::ShellEnv;
    use crate::exec::GitExecutor;
    use crate::repo::Repository;

    pub fn test_executor() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: 1000,
                ..AppSettings::default()
            },
            ShellEnv {
                // Use the same Git as the fixture commands, including Homebrew Git on CI.
                path: std::env::var_os("PATH").expect("Git tests require PATH"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// A unique temp dir that is removed on drop (no `rm -rf` anywhere).
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .subsec_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "rebased-core-commit-{tag}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir.canonicalize().unwrap())
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A fresh repo with `user.name`/`user.email` configured.
    pub async fn init_repo(exec: &GitExecutor, dir: &Path) {
        exec.run(Some(dir), &["init", "."]).await.unwrap();
        exec.run(Some(dir), &["config", "user.email", "test@example.com"])
            .await
            .unwrap();
        exec.run(Some(dir), &["config", "user.name", "Test"])
            .await
            .unwrap();
        exec.run(Some(dir), &["config", "commit.gpgsign", "false"])
            .await
            .unwrap();
    }

    /// `git add -A && git commit -m <msg>`.
    pub async fn commit_all(exec: &GitExecutor, dir: &Path, message: &str) {
        exec.run(Some(dir), &["add", "-A"]).await.unwrap();
        exec.run(Some(dir), &["commit", "-m", message])
            .await
            .unwrap();
    }

    /// A `Repository` model of `dir` (shares nothing but the executor).
    pub fn open_repo(exec: &GitExecutor, dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        Repository::new(exec.clone(), dir.to_path_buf(), git_dir.clone(), git_dir)
    }

    /// Runs one git command in `dir` and returns the trimmed stdout.
    pub async fn out(exec: &GitExecutor, dir: &Path, args: &[&str]) -> String {
        exec.run(Some(dir), args)
            .await
            .unwrap()
            .stdout_utf8()
            .trim()
            .to_string()
    }

    /// The change with `path`, must exist.
    pub fn find<'a>(changes: &'a [Change], path: &str) -> &'a Change {
        changes
            .iter()
            .find(|c| c.path == path)
            .unwrap_or_else(|| panic!("no change {path}"))
    }
}
