//! Async `GitExecutor` + cancellation token + Git Console broadcast —
//! Wave 1, P0-B (port of the reference `src/git/exec.ts`).
//!
//! - Injects the global args `-c core.quotepath=false -c color.ui=false -c
//!   log.showSignature=false` into every invocation.
//! - Injects the resolved [`ShellEnv`] (`PATH`, `SSH_AUTH_SOCK`,
//!   `GNUPGHOME`) plus `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C`, `LANG=C`, then
//!   applies caller `env` overrides.
//! - Non-`quiet` commands are mirrored into a bounded console history and
//!   pushed live over a `broadcast` channel (`cmd` / `err` / `done` events).
//!
//! Process handling uses `std::process` inside `spawn_blocking` (reader
//! threads per pipe) so no additional tokio IO features are required. Without
//! a cancellation token the pipes are drained on scoped threads while the
//! process is awaited with a blocking `wait()`; with a token the child is
//! polled every 10ms so cancellation can kill it without hanging.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rebased_types::{AppSettings, ConsoleLineEvent, ConsoleLineKind, RepoSummary};
use tokio::sync::{broadcast, watch};

use crate::env::ShellEnv;
use crate::error::{CoreError, GitError};

/// Global `-c` parameters injected into every git invocation.
pub const GLOBAL_GIT_ARGS: &[&str] = &[
    "-c",
    "core.quotepath=false",
    "-c",
    "color.ui=false",
    "-c",
    "log.showSignature=false",
];

/// Default console history length (also the default of
/// `AppSettings.consoleLineLimit`).
pub const DEFAULT_CONSOLE_LINE_LIMIT: u32 = 1000;

/// Capacity of the console broadcast channel (slow receivers lag, they do
/// not block the executor).
const CONSOLE_CHANNEL_CAPACITY: usize = 256;

/// Cancellation poll interval of the child-wait loop.
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Result of one git invocation. `stdout` is always the raw bytes; use
/// [`GitOutput::stdout_utf8`] when the command is known to be textual
/// (i.e. it was run without `ExecOptions::binary`).
#[derive(Debug, Clone)]
pub struct GitOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_code: i32,
}

impl GitOutput {
    /// Interprets `stdout` as UTF-8 (lossy on invalid bytes).
    pub fn stdout_utf8(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Per-invocation options (port of `ExecOptions` in the reference).
#[derive(Debug, Default)]
pub struct ExecOptions {
    /// Bytes written to the child's stdin; `None` closes stdin immediately.
    pub input: Option<Vec<u8>>,
    /// Extra environment overrides applied last.
    pub env: HashMap<String, String>,
    /// Return `Ok` with a non-zero `exit_code` instead of `CoreError::Git`.
    pub allow_failure: bool,
    /// Marks the output as binary — callers keep using raw `stdout` bytes
    /// and must not decode them.
    pub binary: bool,
    /// Do not record the command in the Git console.
    pub quiet: bool,
    /// Cancellation token: when it flips to `true` the child is killed and
    /// the call fails with `CoreError::Cancelled`.
    pub cancel: Option<watch::Receiver<bool>>,
}

struct ExecSettings {
    /// Resolved git executable (from `AppSettings.gitPath`, empty → `"git"`).
    git_path: String,
    console_line_limit: usize,
}

struct ExecutorInner {
    settings: RwLock<ExecSettings>,
    shell_env: ShellEnv,
    console_tx: broadcast::Sender<ConsoleLineEvent>,
    history: Mutex<VecDeque<ConsoleLineEvent>>,
}

/// Executes git commands with console mirroring, env injection and
/// cancellation support. Cheap to clone; all clones share one console.
#[derive(Clone)]
pub struct GitExecutor {
    inner: Arc<ExecutorInner>,
}

impl GitExecutor {
    /// Creates an executor from the persisted settings (`gitPath` override,
    /// `consoleLineLimit`) and the resolved login-shell environment.
    pub fn new(settings: AppSettings, shell_env: ShellEnv) -> Self {
        let (console_tx, _) = broadcast::channel(CONSOLE_CHANNEL_CAPACITY);
        GitExecutor {
            inner: Arc::new(ExecutorInner {
                settings: RwLock::new(ExecSettings {
                    git_path: git_path_from_settings(&settings),
                    console_line_limit: settings.console_line_limit.max(1) as usize,
                }),
                shell_env,
                console_tx,
                history: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Updates the git executable from `AppSettings.gitPath`
    /// (empty / `None` → `"git"`).
    pub fn set_git_path(&self, path: Option<&str>) {
        let mut settings = self.inner.settings.write().expect("executor settings lock");
        settings.git_path = path
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(String::from)
            .unwrap_or_else(|| "git".into());
    }

    /// Returns the git executable currently in effect (empty settings →
    /// `"git"`). Long-lived consumers that spawn their own git processes
    /// (`log::stream`) read the path right before every spawn so a runtime
    /// `set_git_path` is picked up without recreating them.
    pub fn git_path(&self) -> String {
        self.inner
            .settings
            .read()
            .expect("executor settings lock")
            .git_path
            .clone()
    }

    /// Updates the console history bound; existing history is trimmed to fit.
    pub fn set_console_line_limit(&self, limit: u32) {
        // Keep the same lock order as emit_console so an in-flight append cannot
        // restore lines trimmed by an accepted settings update.
        let mut history = self.inner.history.lock().expect("console history lock");
        let mut settings = self.inner.settings.write().expect("executor settings lock");
        settings.console_line_limit = limit.max(1) as usize;
        let excess = history.len().saturating_sub(settings.console_line_limit);
        history.drain(..excess);
    }

    /// Subscribes to live console events (`cmd` / `err` / `done`).
    pub fn subscribe_console(&self) -> broadcast::Receiver<ConsoleLineEvent> {
        self.inner.console_tx.subscribe()
    }

    /// Publish an operation note even when a caller ignores Git stdout.
    pub(crate) fn console_note(&self, root: &Path, text: &str) {
        emit_console(
            &self.inner,
            ConsoleLineEvent {
                kind: ConsoleLineKind::Out,
                text: text.to_owned(),
                repo_root: Some(path_to_string(root)),
                exit_code: None,
                ts: now_ms(),
            },
        );
    }

    /// Returns the console history, oldest line first.
    pub fn console_history(&self) -> Vec<ConsoleLineEvent> {
        self.inner
            .history
            .lock()
            .expect("console history lock")
            .iter()
            .cloned()
            .collect()
    }

    /// Clears the console history (the `app.clearConsole` RPC).
    pub fn clear_console(&self) {
        self.inner
            .history
            .lock()
            .expect("console history lock")
            .clear();
    }

    /// Runs a git command with default options.
    pub async fn run(
        &self,
        repo_root: Option<&Path>,
        args: &[&str],
    ) -> Result<GitOutput, CoreError> {
        self.run_with(repo_root, args, ExecOptions::default()).await
    }

    /// Runs a git command with explicit options.
    pub async fn run_with(
        &self,
        repo_root: Option<&Path>,
        args: &[&str],
        opts: ExecOptions,
    ) -> Result<GitOutput, CoreError> {
        let inner = Arc::clone(&self.inner);
        let git_path = inner
            .settings
            .read()
            .expect("executor settings lock")
            .git_path
            .clone();
        let repo_root = repo_root.map(Path::to_path_buf);
        let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        if !opts.quiet {
            let cmd_text = format_command_line(repo_root.as_deref(), &args);
            emit_console(
                &inner,
                ConsoleLineEvent {
                    kind: ConsoleLineKind::Cmd,
                    text: cmd_text,
                    repo_root: repo_root.as_deref().map(path_to_string),
                    exit_code: None,
                    ts: now_ms(),
                },
            );
        }
        let handle = tokio::task::spawn_blocking(move || {
            exec_blocking(inner, git_path, repo_root, args, opts)
        });
        match handle.await {
            Ok(result) => result,
            Err(join_err) => Err(CoreError::Other(format!(
                "git exec task failed: {join_err}"
            ))),
        }
    }

    /// Lightweight repository probe for `app.openRepo` (Phase 0):
    /// `rev-parse --show-toplevel` + current branch / short HEAD.
    /// `ahead` / `behind` / `hasTrackedChanges` need a full status walk and
    /// stay at their defaults here; the command sequence is mirrored into the
    /// Git console.
    pub async fn probe_repo_summary(&self, path: &Path) -> Result<RepoSummary, CoreError> {
        let out = self
            .run(Some(path), &["rev-parse", "--show-toplevel"])
            .await?;
        let root = PathBuf::from(out.stdout_utf8().trim_end().to_string());
        let root = root.canonicalize().unwrap_or(root);
        let root_str = path_to_string(&root);
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_str.clone());

        let branch = self
            .run_with(
                Some(&root),
                &["symbolic-ref", "--short", "HEAD"],
                ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        let active_branch = if branch.exit_code == 0 {
            let b = branch.stdout_utf8().trim_end().to_string();
            if b.is_empty() {
                None
            } else {
                Some(b)
            }
        } else {
            None
        };

        let head = self
            .run_with(
                Some(&root),
                &["rev-parse", "--short", "HEAD"],
                ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        let head_short = if head.exit_code == 0 {
            let h = head.stdout_utf8().trim_end().to_string();
            if h.is_empty() {
                None
            } else {
                Some(h)
            }
        } else {
            None
        };

        Ok(RepoSummary {
            root: root_str,
            name,
            active_branch,
            head_short,
            ahead: 0,
            behind: 0,
            has_tracked_changes: false,
            watch_error: None,
            refresh_error: None,
        })
    }
}

/// Blocking body of one invocation, run on the tokio blocking pool.
fn exec_blocking(
    inner: Arc<ExecutorInner>,
    git_path: String,
    repo_root: Option<PathBuf>,
    args: Vec<String>,
    mut opts: ExecOptions,
) -> Result<GitOutput, CoreError> {
    let repo_root_str = repo_root.as_deref().map(path_to_string);
    let mut cmd = Command::new(&git_path);
    cmd.args(GLOBAL_GIT_ARGS).args(&args);
    if let Some(root) = &repo_root {
        cmd.current_dir(root);
    }
    cmd.env("PATH", &inner.shell_env.path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    if let Some(sock) = &inner.shell_env.ssh_auth_sock {
        cmd.env("SSH_AUTH_SOCK", sock);
    }
    if let Some(home) = &inner.shell_env.gnupg_home {
        cmd.env("GNUPGHOME", home);
    }
    for (key, value) in &opts.env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Err(CoreError::from(GitError {
                repo_root: repo_root_str,
                args,
                exit_code: None,
                stdout: String::new(),
                stderr: e.to_string(),
                message: format!("Cannot run git: {e}"),
            }));
        }
    };

    let input = opts.input.take();
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let mut cancel = opts.cancel.take();
    let mut cancelled = false;
    let (status, stdout, stderr) = if cancel.is_none() {
        // Fast path (no cancellation token): drain stdin / stdout / stderr on
        // scoped threads and block on `wait()`. Nothing polls, so a command
        // is not delayed by `CHILD_POLL_INTERVAL` — and the scoped threads are
        // always joined before returning, so no reader thread outlives the
        // invocation.
        std::thread::scope(|scope| {
            scope.spawn(move || {
                // Close stdin immediately when unset, like `child.stdin.end()`.
                if let Some(mut stdin) = stdin_pipe {
                    if let Some(data) = input {
                        let _ = stdin.write_all(&data);
                    }
                }
            });
            let out_thread = stdout_pipe.map(|mut pipe| {
                scope.spawn(move || {
                    let mut buf = Vec::new();
                    let _ = pipe.read_to_end(&mut buf);
                    buf
                })
            });
            let err_thread = stderr_pipe.map(|mut pipe| {
                scope.spawn(move || {
                    let mut buf = String::new();
                    let _ = pipe.read_to_string(&mut buf);
                    buf
                })
            });
            child.wait().map(|status| {
                (
                    status,
                    out_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
                    err_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
                )
            })
        })?
    } else {
        // Cancellable path: the child is polled so the token can kill it.
        match input {
            Some(data) => {
                if let Some(mut stdin) = stdin_pipe {
                    std::thread::spawn(move || {
                        let _ = stdin.write_all(&data);
                    });
                }
            }
            None => drop(stdin_pipe), // close stdin immediately
        }
        let out_thread = stdout_pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let err_thread = stderr_pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = String::new();
                let _ = pipe.read_to_string(&mut buf);
                buf
            })
        });

        let status = loop {
            if let Some(rx) = cancel.as_mut() {
                if *rx.borrow_and_update() {
                    cancelled = true;
                    let _ = child.kill();
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(CHILD_POLL_INTERVAL),
                Err(e) => return Err(CoreError::Io(e)),
            }
        };
        // On cancellation the child was SIGKILLed, but grandchildren (e.g. an
        // editor spawned by git) may still hold the pipes open — joining the
        // reader threads would block until they exit. Detach them instead and
        // return promptly; they finish on their own once the pipes close.
        let (stdout, stderr) = if cancelled {
            (Vec::new(), String::new())
        } else {
            (
                out_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
                err_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
            )
        };
        (status, stdout, stderr)
    };

    if cancelled {
        return Err(CoreError::Cancelled("git command cancelled".into()));
    }
    let exit_code = status.code().unwrap_or(-1);

    if !opts.quiet {
        if exit_code != 0 && !opts.allow_failure {
            let text = stderr.trim();
            if !text.is_empty() {
                emit_console(
                    &inner,
                    ConsoleLineEvent {
                        kind: ConsoleLineKind::Err,
                        text: text.to_string(),
                        repo_root: repo_root_str.clone(),
                        exit_code: None,
                        ts: now_ms(),
                    },
                );
            }
        }
        emit_console(
            &inner,
            ConsoleLineEvent {
                kind: ConsoleLineKind::Done,
                text: String::new(),
                repo_root: repo_root_str.clone(),
                exit_code: Some(exit_code),
                ts: now_ms(),
            },
        );
    }

    if exit_code != 0 && !opts.allow_failure {
        let stdout_lossy = String::from_utf8_lossy(&stdout).into_owned();
        let message = {
            let stderr_trim = stderr.trim();
            let stdout_trim = stdout_lossy.trim();
            if !stderr_trim.is_empty() {
                stderr_trim.to_string()
            } else if !stdout_trim.is_empty() {
                stdout_trim.to_string()
            } else {
                let first = args.first().map(String::as_str).unwrap_or("");
                format!("git {first} failed with exit code {exit_code}")
            }
        };
        return Err(CoreError::from(GitError {
            repo_root: repo_root_str,
            args,
            exit_code: Some(exit_code),
            stdout: stdout_lossy,
            stderr,
            message,
        }));
    }

    Ok(GitOutput {
        stdout,
        stderr,
        exit_code,
    })
}

/// Splits NUL-separated output, dropping the trailing empty element
/// (port of `splitNul`).
pub fn split_nul(s: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = s.split('\0').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    parts
}

fn git_path_from_settings(settings: &AppSettings) -> String {
    settings
        .git_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .unwrap_or_else(|| "git".into())
}

/// Console command line: `[repo-root] git args…` (root omitted globally),
/// quoting args that contain whitespace or shell metacharacters.
fn format_command_line(repo_root: Option<&Path>, args: &[String]) -> String {
    let quoted: Vec<String> = args.iter().map(|a| quote_arg(a)).collect();
    match repo_root {
        Some(root) => format!("[{}] git {}", path_to_string(root), quoted.join(" ")),
        None => format!("git {}", quoted.join(" ")),
    }
}

fn quote_arg(a: &str) -> String {
    let needs_quotes = a.is_empty()
        || a.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\''
                        | '$'
                        | '`'
                        | '\\'
                        | '*'
                        | '?'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | ';'
                        | '&'
                        | '|'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '!'
                        | '#'
                )
        });
    if needs_quotes {
        format!("'{}'", a.replace('\'', "'\\''"))
    } else {
        a.to_string()
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn emit_console(inner: &ExecutorInner, event: ConsoleLineEvent) {
    let mut history = inner.history.lock().expect("console history lock");
    let limit = inner
        .settings
        .read()
        .expect("executor settings lock")
        .console_line_limit;
    history.push_back(event.clone());
    while history.len() > limit {
        history.pop_front();
    }
    // No receivers is fine — history still records the line.
    let _ = inner.console_tx.send(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebased_types::ThemeMode;
    use std::ffi::OsString;
    use std::fs;

    fn test_executor() -> GitExecutor {
        let shell_env = ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        };
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: DEFAULT_CONSOLE_LINE_LIMIT,
                ..AppSettings::default()
            },
            shell_env,
        )
    }

    /// Unique temp dir (std::env::temp_dir + pid + nanos — no extra deps).
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-exec-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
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

    fn default_settings() -> AppSettings {
        AppSettings {
            git_path: None,
            theme_mode: ThemeMode::Auto,
            console_line_limit: DEFAULT_CONSOLE_LINE_LIMIT,
            ..AppSettings::default()
        }
    }

    #[tokio::test]
    async fn run_global_command() {
        let exec = test_executor();
        let out = exec.run(None, &["--version"]).await.unwrap();
        assert_eq!(out.exit_code, 0);
        let stdout = out.stdout_utf8();
        assert!(stdout.starts_with("git version"), "unexpected: {stdout}");
        assert!(out.stderr.is_empty());
    }

    #[tokio::test]
    async fn run_failure_returns_git_error() {
        let dir = temp_dir("fail");
        let exec = test_executor();
        init_repo(&exec, &dir).await;

        // Empty repo: HEAD does not resolve yet.
        let err = exec
            .run(Some(&dir), &["rev-parse", "--verify", "HEAD"])
            .await
            .unwrap_err();
        let wire = serde_json::to_value(&err).unwrap();
        match err {
            CoreError::Git(e) => {
                assert_eq!(
                    wire,
                    serde_json::json!({"code": "git.failed", "message": &e.message})
                );
                assert_eq!(e.repo_root.as_deref(), Some(dir.to_string_lossy().as_ref()));
                assert_eq!(
                    e.args,
                    vec!["rev-parse".to_string(), "--verify".into(), "HEAD".into()]
                );
                assert_eq!(e.exit_code, Some(128));
                assert!(!e.stderr.trim().is_empty());
                assert!(!e.message.is_empty());
            }
            other => panic!("expected CoreError::Git, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn allow_failure_keeps_nonzero_exit() {
        let dir = temp_dir("allowfail");
        let exec = test_executor();
        init_repo(&exec, &dir).await;

        let out = exec
            .run_with(
                Some(&dir),
                &["rev-parse", "--verify", "HEAD"],
                ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_ne!(out.exit_code, 0);
        assert!(!out.stderr.trim().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stdin_input() {
        let exec = test_executor();
        // Independent reference value: run the same git command via std
        // directly (not through the executor under test).
        let expected = {
            let mut child = Command::new("git")
                .args(["hash-object", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
            let out = child.wait_with_output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(expected.len(), 40);

        let out = exec
            .run_with(
                None,
                &["hash-object", "--stdin"],
                ExecOptions {
                    input: Some(b"hello\n".to_vec()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout_utf8().trim(), expected);
    }

    #[tokio::test]
    async fn cancellation_mid_flight_kills_child() {
        let dir = temp_dir("cancel");
        let exec = test_executor();
        init_repo(&exec, &dir).await;

        // GIT_EDITOR=sleep makes `git config -e` block for 5s; the appended
        // file path is commented out with '#'.
        let (tx, rx) = watch::channel(false);
        let mut opts = ExecOptions {
            env: HashMap::from([("GIT_EDITOR".to_string(), "sleep 5 #".to_string())]),
            ..Default::default()
        };
        opts.cancel = Some(rx);
        let started = std::time::Instant::now();
        let exec2 = exec.clone();
        let dir_for_task = dir.clone();
        let task = tokio::spawn(async move {
            exec2
                .run_with(Some(&dir_for_task), &["config", "--edit"], opts)
                .await
        });
        // Give git time to launch the blocking editor, then cancel.
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.send(true).unwrap();
        let result = task.await.unwrap();
        let elapsed = started.elapsed();

        match result {
            Err(CoreError::Cancelled(_)) => {}
            other => panic!(
                "expected CoreError::Cancelled, got {:?}",
                other.map(|o| o.exit_code)
            ),
        }
        // Killed well before the 5s editor timeout would end.
        assert!(
            elapsed < Duration::from_secs(4),
            "cancellation too slow: {elapsed:?}"
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancellation_already_cancelled_token() {
        let exec = test_executor();
        let (_tx, rx) = watch::channel(true); // already cancelled
        let opts = ExecOptions {
            cancel: Some(rx),
            ..Default::default()
        };
        let result = exec.run_with(None, &["--version"], opts).await;
        assert!(matches!(result, Err(CoreError::Cancelled(_))));
    }

    #[tokio::test]
    async fn console_history_records_cmd_and_done() {
        let exec = test_executor();
        exec.clear_console();

        let mut receiver = exec.subscribe_console();
        let out = exec.run(None, &["--version"]).await.unwrap();
        assert_eq!(out.exit_code, 0);

        let history = exec.console_history();
        assert_eq!(history.len(), 2, "expected cmd + done, got {history:?}");
        assert_eq!(history[0].kind, ConsoleLineKind::Cmd);
        assert_eq!(history[0].text, "git --version");
        assert_eq!(history[0].exit_code, None);
        assert_eq!(history[1].kind, ConsoleLineKind::Done);
        assert_eq!(history[1].exit_code, Some(0));
        assert!(history[1].ts >= history[0].ts);

        // Live broadcast mirrors the history.
        let live0 = receiver.recv().await.unwrap();
        let live1 = receiver.recv().await.unwrap();
        assert_eq!(live0.kind, ConsoleLineKind::Cmd);
        assert_eq!(live1.kind, ConsoleLineKind::Done);

        exec.clear_console();
        assert!(exec.console_history().is_empty());
    }

    #[tokio::test]
    async fn failure_records_err_line_with_repo_root() {
        let dir = temp_dir("errline");
        let exec = test_executor();
        init_repo(&exec, &dir).await;

        let err = exec
            .run(Some(&dir), &["rev-parse", "--verify", "HEAD"])
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Git(_)));

        let history = exec.console_history();
        // cmd + err + done for the failed invocation.
        let kinds: Vec<_> = history.iter().map(|e| e.kind).collect();
        assert!(
            kinds.contains(&ConsoleLineKind::Err),
            "history: {history:?}"
        );
        // The failed invocation is the most recent one — the last event is
        // its `done` with the non-zero exit code.
        let done = history.last().unwrap();
        assert_eq!(done.kind, ConsoleLineKind::Done);
        assert_eq!(done.exit_code, Some(128));
        assert_eq!(
            done.repo_root.as_deref(),
            Some(dir.to_string_lossy().as_ref())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn quiet_commands_skip_console() {
        let exec = test_executor();
        exec.clear_console();
        let before = exec.console_history().len();

        exec.run_with(
            None,
            &["--version"],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(exec.console_history().len(), before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_path_override_is_used_and_clearing_it_recovers_from_spawn_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("override");
        let fixture = dir.join("fixture git");
        fs::write(&fixture, "#!/bin/sh\necho 'git version 1.2.3-fixture'\n").unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
        let exec = test_executor();
        let consumer = exec.clone();
        exec.set_git_path(Some(&format!("  {}  ", fixture.display())));
        let version = consumer.run(None, &["--version"]).await.unwrap();
        assert_eq!(version.stdout_utf8().trim(), "git version 1.2.3-fixture");

        exec.set_git_path(dir.join("absent").to_str());
        let error = consumer.run(None, &["--version"]).await.unwrap_err();
        let CoreError::Git(error) = error else {
            panic!("expected a Git spawn error")
        };
        assert!(error.message.starts_with("Cannot run git:"));
        assert!(error.exit_code.is_none());
        exec.set_git_path(None);
        assert_eq!(consumer.git_path(), "git");
        let auto = consumer.run(None, &["--version"]).await.unwrap();
        assert!(auto.stdout_utf8().starts_with("git version "));
        assert_ne!(auto.stdout, version.stdout);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lowering_console_limit_trims_history_without_another_command() {
        let exec = test_executor();
        for text in ["old", "middle", "new"] {
            exec.console_note(Path::new("fixture"), text);
        }
        exec.set_console_line_limit(2);
        let lines = || {
            exec.console_history()
                .into_iter()
                .map(|e| e.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(), ["middle", "new"]);
        exec.console_note(Path::new("fixture"), "last");
        assert_eq!(lines(), ["new", "last"]);
        exec.set_console_line_limit(4);
        assert_eq!(lines(), ["new", "last"]);
    }

    #[tokio::test]
    async fn console_history_is_bounded() {
        let exec = test_executor();
        exec.set_console_line_limit(3);
        exec.clear_console();
        for _ in 0..5 {
            exec.run(None, &["--version"]).await.unwrap();
        }
        // Each run appends cmd + done → capped at the limit of 3.
        assert_eq!(exec.console_history().len(), 3);
        // Oldest entries dropped, newest kept.
        let history = exec.console_history();
        assert_eq!(history.last().unwrap().kind, ConsoleLineKind::Done);
    }

    #[tokio::test]
    async fn env_overrides_reach_git() {
        let dir = temp_dir("envovr");
        let exec = test_executor();
        init_repo(&exec, &dir).await;

        // Override core.editor via env-injected GIT_CONFIG_PARAMETERS-free
        // path: use GIT_EDITOR with a no-op editor that cannot block, then
        // check git accepted the run. Simpler: PATH override is hard to
        // observe, so verify via GIT_EDITOR error-free exit.
        let mut opts = ExecOptions {
            env: HashMap::from([("GIT_EDITOR".to_string(), "true".to_string())]),
            ..Default::default()
        };
        opts.allow_failure = true;
        let out = exec
            .run_with(Some(&dir), &["var", "GIT_EDITOR"], opts)
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout_utf8().trim(), "true");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_repo_summary() {
        let dir = temp_dir("probe");
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("a.txt"), b"hello\n").unwrap();
        exec.run(Some(&dir), &["add", "."]).await.unwrap();
        exec.run(Some(&dir), &["commit", "-m", "init"])
            .await
            .unwrap();

        let summary = exec.probe_repo_summary(&dir).await.unwrap();
        let canonical_dir = dir.canonicalize().unwrap();
        assert_eq!(summary.root, canonical_dir.to_string_lossy());
        assert_eq!(
            summary.name,
            canonical_dir.file_name().unwrap().to_string_lossy()
        );
        assert!(
            summary.active_branch.is_some(),
            "branch missing: {summary:?}"
        );
        let head_short = summary.head_short.as_deref().unwrap();
        assert!((4..=12).contains(&head_short.len()));
        assert!(head_short.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(summary.ahead, 0);
        assert_eq!(summary.behind, 0);
        assert!(!summary.has_tracked_changes);

        // Console mirrored the probe commands.
        let cmds: Vec<_> = exec
            .console_history()
            .iter()
            .filter(|e| e.kind == ConsoleLineKind::Cmd)
            .map(|e| e.text.clone())
            .collect();
        assert!(
            cmds.iter().any(|c| c.contains("rev-parse --show-toplevel")),
            "cmds: {cmds:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_repo_summary_rejects_non_repo() {
        let dir = temp_dir("notrepo");
        let exec = test_executor();
        let err = exec.probe_repo_summary(&dir).await.unwrap_err();
        match err {
            CoreError::Git(e) => {
                assert_eq!(e.args.first().map(String::as_str), Some("rev-parse"));
                assert!(e.exit_code.is_some());
            }
            other => panic!("expected CoreError::Git, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_nul_drops_trailing_empty() {
        assert_eq!(split_nul("a\0b\0"), vec!["a", "b"]);
        assert_eq!(split_nul("a\0"), vec!["a"]);
        assert_eq!(split_nul("a"), vec!["a"]);
        assert!(split_nul("").is_empty());
        // NUL inside values is NOT respected here — callers split fields.
        assert_eq!(split_nul("a\0\0b\0"), vec!["a", "", "b"]);
    }

    #[test]
    fn format_command_line_quotes_specials() {
        let args = vec![
            "commit".to_string(),
            "-m".to_string(),
            "fix: a 'b' c".to_string(),
        ];
        let line = format_command_line(Some(Path::new("/tmp/r")), &args);
        assert_eq!(line, "[/tmp/r] git commit -m 'fix: a '\\''b'\\'' c'");
        assert_eq!(
            format_command_line(None, &["status".to_string()]),
            "git status"
        );
    }

    #[test]
    fn settings_git_path_fallback() {
        let exec = test_executor();
        exec.set_git_path(Some("  "));
        assert_eq!(exec.inner.settings.read().unwrap().git_path, "git");
        exec.set_git_path(Some("/usr/local/bin/git"));
        assert_eq!(
            exec.inner.settings.read().unwrap().git_path,
            "/usr/local/bin/git"
        );
        exec.set_git_path(None);
        assert_eq!(exec.inner.settings.read().unwrap().git_path, "git");
    }

    #[test]
    fn public_git_path_getter_follows_settings() {
        let exec = test_executor();
        // Default settings (`git_path: None`) fall back to `git`.
        assert_eq!(exec.git_path(), "git");
        exec.set_git_path(Some("/opt/homebrew/bin/git"));
        assert_eq!(exec.git_path(), "/opt/homebrew/bin/git");
        exec.set_git_path(Some(""));
        assert_eq!(exec.git_path(), "git");
        // Clones share the same settings cell.
        let clone = exec.clone();
        clone.set_git_path(Some("/usr/bin/git"));
        assert_eq!(exec.git_path(), "/usr/bin/git");
    }

    #[tokio::test]
    async fn large_stdin_is_written_while_stdout_is_drained() {
        // 4 MiB is far beyond any pipe buffer: without a concurrent stdin
        // writer (and stdout reader) this would deadlock instead of failing.
        let input = vec![b'x'; 4 * 1024 * 1024];
        let exec = test_executor();
        let out = exec
            .run_with(
                None,
                &["hash-object", "--stdin"],
                ExecOptions {
                    input: Some(input.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        // Independent reference: the same bytes through a plain `git`.
        let expected = {
            let mut child = Command::new("git")
                .args(["hash-object", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let writer = std::thread::spawn(move || {
                let _ = stdin.write_all(&input);
            });
            let out = child.wait_with_output().unwrap();
            writer.join().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(out.stdout_utf8().trim(), expected);
    }

    #[tokio::test]
    async fn fast_path_matches_polled_path_exit_codes() {
        // Same command through both paths: no token (scoped threads + blocking
        // `wait`) and an already-signalled token must agree on the happy path.
        let exec = test_executor();
        let (_tx, rx) = watch::channel(false);
        let fast = exec.run(None, &["--version"]).await.unwrap();
        let polled = exec
            .run_with(
                None,
                &["--version"],
                ExecOptions {
                    cancel: Some(rx),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(fast.exit_code, 0);
        assert_eq!(polled.exit_code, fast.exit_code);
        assert_eq!(polled.stdout_utf8(), fast.stdout_utf8());
        assert!(fast.stderr.is_empty());
        assert_eq!(polled.stderr, fast.stderr);
    }

    #[test]
    fn default_settings_helper() {
        // Sanity: the default settings used by the executor match the frozen
        // Phase 0 defaults.
        let s = default_settings();
        assert_eq!(s.console_line_limit, 1000);
        assert!(matches!(s.theme_mode, ThemeMode::Auto));
    }
}
