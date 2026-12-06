//! Test-only helpers: real temporary git repositories for the end-to-end
//! smoke tests (created and driven from Rust; no shell scripts).
//!
//! Temp directories are unique per test and intentionally left behind under
//! the OS temp dir — the process is a test binary and the files are small,
//! while the `Drop`-based cleanup of parallel core tests lives in
//! `rebased-core` and is not available here.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A unique temp directory (created, not removed).
pub fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "rebased-tauri-{tag}-{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Runs `git` in `dir` and returns stdout+stderr (panics on failure).
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git {args:?}: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "git {args:?} failed: {stderr}{stdout}"
    );
    format!("{stdout}{stderr}")
}

/// Runs `git` in `dir` and returns stdout+stderr, without asserting the exit
/// status (for commands that are expected to fail, e.g. a conflicting merge).
pub fn git_may_fail(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git {args:?}: {e}"));
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Creates a repository with `user.name` / `user.email` configured and one
/// initial commit containing `a.txt`.
pub fn init_repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "commit.gpgsign", "false"]);
    write(&dir, "a.txt", "hello\n");
    commit_all(&dir, "initial");
    dir
}

pub fn write(dir: &Path, name: &str, content: &str) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dir");
    }
    std::fs::write(path, content).expect("write file");
}

pub fn commit_all(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

/// Asserts that `git` reports no unmerged files (used by the conflict-free
/// smoke tests).
pub fn assert_clean(dir: &Path) {
    let status = git(dir, &["status", "--porcelain"]);
    assert!(
        !status.lines().any(|l| l.starts_with("UU") || l.starts_with("AA")),
        "unexpected conflicts:\n{status}"
    );
}

/// A repository stopped on a text conflict in `a.txt` (`main` vs `feature`).
pub fn init_conflicted_repo(tag: &str) -> PathBuf {
    let dir = init_repo(tag);
    git(&dir, &["checkout", "-q", "-b", "feature"]);
    write(&dir, "a.txt", "feature side\n");
    commit_all(&dir, "feature change");
    git(&dir, &["checkout", "-q", "main"]);
    write(&dir, "a.txt", "main side\n");
    commit_all(&dir, "main change");
    let out = git_may_fail(&dir, &["merge", "feature"]);
    assert!(out.contains("CONFLICT"), "merge did not conflict:\n{out}");
    dir
}
