//! Test-only helpers: real temporary git repositories for the end-to-end
//! smoke tests (created and driven from Rust; no shell scripts).
//!
//! Temp directories are unique per test. [`Cleanup`] removes them when the
//! test ends (`Drop`), so the suites clean up after themselves without any
//! shell command; tests that predate it simply leave their directories in the
//! OS temp dir.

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

/// Removes the temp directories of one test when it ends.
///
/// ```ignore
/// let mut cleanup = Cleanup::new();
/// let dir = cleanup.repo("my-test"); // or cleanup.add(path)
/// ```
///
/// Declared first it drops last, i.e. after the `AppState` that holds the open
/// repository, so no watcher ever runs against a removed directory.
#[derive(Default)]
pub struct Cleanup {
    paths: Vec<PathBuf>,
}

impl Cleanup {
    pub fn new() -> Cleanup {
        Cleanup::default()
    }

    /// Registers `path` (and everything below it) for removal at the end of
    /// the test.
    pub fn add(&mut self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref().to_path_buf();
        self.paths.push(path.clone());
        path
    }

    /// [`init_repo`] with its directory registered for cleanup.
    pub fn repo(&mut self, tag: &str) -> PathBuf {
        let dir = init_repo(tag);
        self.add(&dir)
    }

    /// [`temp_dir`] without creating it registered for cleanup (for a parent
    /// directory that holds several repositories).
    pub fn dir(&mut self, tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        self.add(&dir)
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

// The test executor and the sanitized subprocess must resolve the same Git.
pub fn runner_git_path() -> std::ffi::OsString {
    std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())
}

// A test launched from a Git hook can inherit a completely different worktree,
// index, object store and config. Allowlist the environment per child process;
// never change the environment shared with concurrently running tests.
pub fn clean_git_env(cmd: &mut Command) -> &mut Command {
    // Only PATH is inherited; Git hook variables and configs stay isolated.
    cmd.env_clear()
        .env("PATH", runner_git_path())
        .env("HOME", "/dev/null")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_TEMPLATE_DIR", "")
}

// The app's GitExecutor also launches git, not just test_support::git.
pub fn isolated(name: &str) -> bool {
    const MARK: &str = "REBASED_CHECKOUT_FIXTURE";
    if std::env::var(MARK).as_deref() == Ok(name) {
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_COUNT",
        ] {
            assert!(std::env::var_os(var).is_none());
        }
        return true;
    }
    let mut cleanup = Cleanup::new();
    let home = cleanup.dir("checkout-home");
    let mut runner = Command::new(std::env::current_exe().unwrap());
    let output = clean_git_env(&mut runner)
        .env("HOME", &home)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env(MARK, name)
        .args(["--exact", name, "--nocapture"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(name) && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn fixture_git() -> Command {
    let mut cmd = Command::new("git");
    clean_git_env(&mut cmd)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(["-c", "core.hooksPath=/dev/null"]);
    cmd
}

/// Runs `git` in `dir` and returns stdout+stderr (panics on failure).
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = fixture_git()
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
    let out = fixture_git()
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
    git(&dir, &["init", "--template=", "-q", "-b", "main"]);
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
        !status
            .lines()
            .any(|l| l.starts_with("UU") || l.starts_with("AA")),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sanitized_fixture_and_app_executor_use_the_launcher_git() {
        let launcher = Command::new("git").arg("--version").output().unwrap();
        let isolated = fixture_git().arg("--version").output().unwrap();
        assert!(launcher.status.success() && isolated.status.success());
        assert_eq!(
            String::from_utf8_lossy(&isolated.stdout),
            String::from_utf8_lossy(&launcher.stdout),
        );

        let app = crate::test_state();
        let executor = app.executor.run(None, &["--version"]).await.unwrap();
        assert_eq!(
            String::from_utf8_lossy(&executor.stdout),
            String::from_utf8_lossy(&launcher.stdout),
        );
    }
}
