//! Streaming `git log` reader with backpressure — port of `git/logStream.ts`
//! (Wave 2, P1-B).
//!
//! The child `git log` process is only drained while the consumer pages
//! through commits (`next`), so huge histories are not read fully before the
//! first page shows. Process lifecycle uses `tokio::process::Command` +
//! `ShellEnv` env injection; the pipes themselves are read on blocking
//! threads (the workspace tokio does not enable `io-util`) with a bounded
//! channel providing the pause/resume backpressure of the reference.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_types::{Commit, ConsoleLineEvent, ConsoleLineKind};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::env::ShellEnv;
use crate::error::{CoreError, GitError};

/// `%H` parents author-name author-email author-date committer-name
/// committer-email commit-date refs subject, NUL-separated, `\x01`-terminated.
pub const LOG_FORMAT: &str = "%H%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%D%x00%s%x01";

/// Parses one `\x01`-terminated log record (records arrive newline-prefixed
/// because `--format` writes a newline after each entry).
pub fn parse_log_record(root: &str, rec: &str) -> Option<Commit> {
    let r = rec.strip_prefix('\n').unwrap_or(rec);
    if r.is_empty() {
        return None;
    }
    let f: Vec<&str> = r.split('\0').collect();
    if f.len() < 10 {
        return None;
    }
    Some(Commit {
        hash: f[0].to_string(),
        parents: if f[1].is_empty() {
            Vec::new()
        } else {
            f[1].split(' ').map(String::from).collect()
        },
        author_name: f[2].to_string(),
        author_email: f[3].to_string(),
        author_date: f[4].parse().unwrap_or(0),
        committer_name: f[5].to_string(),
        committer_email: f[6].to_string(),
        commit_date: f[7].parse().unwrap_or(0),
        refs: parse_decorations(f[8]),
        subject: f[9].to_string(),
        root: root.to_string(),
    })
}

/// Parses `%D` with `--decorate=full` ("HEAD -> refs/heads/master,
/// refs/remotes/origin/master, tag: refs/tags/v1").
pub fn parse_decorations(d: &str) -> Vec<String> {
    if d.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for part in d.split(", ") {
        let mut part = part;
        if let Some(rest) = part.strip_prefix("HEAD -> ") {
            out.push("HEAD".to_string());
            part = rest;
        }
        part = part.strip_prefix("tag: ").unwrap_or(part);
        out.push(part.to_string());
    }
    out
}

/// Receives console events for commands run outside `GitExecutor::run`
/// (the streaming `git log` process). The `log::service` integration (P1-C)
/// forwards these into the Git console; `GitExecutor` gains the matching
/// injection point in the same wave (it is outside this task's file scope).
pub type ConsoleSink = Arc<dyn Fn(&ConsoleLineEvent) + Send + Sync>;

/// Commits handed from the stdout reader to [`LogStream::next`].
enum StreamMsg {
    Commits(Vec<Commit>),
    /// stdout reached EOF: no more records will arrive.
    StdoutEof,
}

/// Bounded batches in flight between the reader thread and `next`; when it
/// is full the reader stops draining the pipe, which pauses `git log` (the
/// backpressure of the reference's 5000-commit queue threshold).
const IN_FLIGHT_BATCHES: usize = 2;

/// Streams `git log` output and hands out commits page by page.
pub struct LogStream {
    root: PathBuf,
    /// Visible args (without the injected `-c` parameters), for errors.
    log_args: Vec<String>,
    child: Option<Child>,
    rx: Option<mpsc::Receiver<StreamMsg>>,
    stderr_task: Option<JoinHandle<String>>,
    queue: VecDeque<Commit>,
    ended: bool,
    stdout_eof: bool,
    finalized: bool,
    cancelled: bool,
    /// Git console sink (startup `cmd` line, then `err` / `done` on exit).
    console: Option<ConsoleSink>,
    /// Failure of the underlying `git log`, replayed on every `next`.
    error: Option<GitError>,
}

impl LogStream {
    /// Spawns `git log --format=<LOG_FORMAT> --decorate=full <args>` in
    /// `root` with the executor's environment injection and reports the
    /// startup command line to `console`.
    pub fn new(
        git_path: &str,
        shell_env: &ShellEnv,
        root: &Path,
        args: &[String],
        console: Option<ConsoleSink>,
    ) -> Result<LogStream, CoreError> {
        let mut full: Vec<String> = vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "-c".into(),
            "log.showSignature=false".into(),
            "log".into(),
            format!("--format={LOG_FORMAT}"),
            "--decorate=full".into(),
        ];
        full.extend(args.iter().cloned());
        let visible_args: Vec<String> = full[4..].to_vec();
        let root_str = root.to_string_lossy().into_owned();

        if let Some(sink) = &console {
            sink(&ConsoleLineEvent {
                kind: ConsoleLineKind::Cmd,
                text: format!("[{root_str}] git {}", visible_args.join(" ")),
                repo_root: Some(root_str.clone()),
                exit_code: None,
                ts: now_ms(),
            });
        }

        let mut cmd = Command::new(git_path);
        cmd.args(&full)
            .current_dir(root)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PATH", &shell_env.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("LANG", "C");
        if let Some(sock) = &shell_env.ssh_auth_sock {
            cmd.env("SSH_AUTH_SOCK", sock);
        }
        if let Some(home) = &shell_env.gnupg_home {
            cmd.env("GNUPGHOME", home);
        }
        let mut child = cmd.spawn().map_err(|e| {
            CoreError::Git(GitError {
                repo_root: Some(root_str.clone()),
                args: visible_args.clone(),
                exit_code: None,
                stdout: String::new(),
                stderr: e.to_string(),
                message: format!("Cannot run git: {e}"),
            })
        })?;

        // Blocking pipe readers on the blocking pool (no tokio io-util in
        // the workspace): reads stop when the bounded channel is full, which
        // is what pauses `git log` between pages.
        let stdout_file = File::from(child.stdout.take().expect("piped stdout").into_owned_fd()?);
        let stderr_file = File::from(child.stderr.take().expect("piped stderr").into_owned_fd()?);
        let (tx, rx) = mpsc::channel::<StreamMsg>(IN_FLIGHT_BATCHES);
        let root_for_task = root_str;
        tokio::task::spawn_blocking(move || {
            let mut file = stdout_file;
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match file.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        let mut commits = Vec::new();
                        while let Some(pos) = buf.iter().position(|&b| b == 0x01) {
                            let record: Vec<u8> = buf.drain(..=pos).collect();
                            let rec = String::from_utf8_lossy(&record[..record.len() - 1]);
                            if let Some(c) = parse_log_record(&root_for_task, &rec) {
                                commits.push(c);
                            }
                        }
                        if commits.is_empty() {
                            continue;
                        }
                        if tx.blocking_send(StreamMsg::Commits(commits)).is_err() {
                            // Receiver gone: the stream was disposed.
                            return;
                        }
                    }
                }
            }
            let _ = tx.blocking_send(StreamMsg::StdoutEof);
        });
        let stderr_task = tokio::task::spawn_blocking(move || {
            let mut file = stderr_file;
            let mut s = String::new();
            let _ = file.read_to_string(&mut s);
            s
        });

        Ok(LogStream {
            root: root.to_path_buf(),
            log_args: visible_args,
            child: Some(child),
            rx: Some(rx),
            stderr_task: Some(stderr_task),
            queue: VecDeque::new(),
            ended: false,
            stdout_eof: false,
            finalized: false,
            cancelled: false,
            console,
            error: None,
        })
    }

    /// Returns up to `n` more commits and whether the log is fully drained;
    /// fewer (possibly zero) when the log ended. Fails with
    /// [`CoreError::Git`] when the underlying `git log` exited non-zero.
    pub async fn next(&mut self, n: usize) -> Result<(Vec<Commit>, bool), CoreError> {
        while self.queue.len() < n && !self.ended && !self.stdout_eof {
            let Some(rx) = self.rx.as_mut() else {
                break;
            };
            match rx.recv().await {
                Some(StreamMsg::Commits(commits)) => self.queue.extend(commits),
                Some(StreamMsg::StdoutEof) => self.stdout_eof = true,
                None => {
                    // Reader gone without EOF (should not happen): treat as end.
                    self.rx = None;
                    self.stdout_eof = true;
                }
            }
        }
        if self.stdout_eof && !self.finalized {
            // Collect the process exit status once stdout is drained.
            self.finalized = true;
            self.ended = true;
            let stderr = match self.stderr_task.take() {
                Some(handle) => handle.await.unwrap_or_default(),
                None => String::new(),
            };
            // `take` so the console sink can borrow `self` while the child is
            // awaited; the process has already exited (`kill_on_drop` stays
            // armed on a drop of the `Child` handle either way).
            if let Some(mut child) = self.child.take() {
                let status = child.wait().await.map_err(CoreError::Io)?;
                let code = status.code().unwrap_or(-1);
                let root = self.root.to_string_lossy().into_owned();
                if code != 0 && !self.cancelled {
                    let trimmed = stderr.trim();
                    let message = if trimmed.is_empty() {
                        format!("git log exited with code {code}")
                    } else {
                        trimmed.to_string()
                    };
                    if !trimmed.is_empty() {
                        self.emit_console(ConsoleLineEvent {
                            kind: ConsoleLineKind::Err,
                            text: trimmed.to_string(),
                            repo_root: Some(root.clone()),
                            exit_code: None,
                            ts: now_ms(),
                        });
                    }
                    self.error = Some(GitError {
                        repo_root: Some(root.clone()),
                        args: self.log_args.clone(),
                        exit_code: Some(code),
                        stdout: String::new(),
                        stderr,
                        message,
                    });
                }
                // A disposed stream (killed on purpose) stays silent.
                if !self.cancelled {
                    self.emit_console(ConsoleLineEvent {
                        kind: ConsoleLineKind::Done,
                        text: String::new(),
                        repo_root: Some(root),
                        exit_code: Some(code),
                        ts: now_ms(),
                    });
                }
            }
        }
        if let Some(e) = &self.error {
            return Err(CoreError::Git(e.clone()));
        }
        let take = n.min(self.queue.len());
        let mut commits = Vec::with_capacity(take);
        for _ in 0..take {
            commits.push(self.queue.pop_front().expect("queue length checked"));
        }
        Ok((commits, self.ended && self.queue.is_empty()))
    }

    /// Kills the git process; pending output is discarded. Safe to call
    /// repeatedly; also runs on drop.
    pub fn dispose(&mut self) {
        self.cancelled = true;
        self.ended = true;
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        // The reader threads end on their own once the pipes close.
        self.stderr_task = None;
    }

    /// Forwards one event to the Git console, if a sink was supplied.
    fn emit_console(&self, event: ConsoleLineEvent) {
        if let Some(sink) = &self.console {
            sink(&event);
        }
    }
}

impl Drop for LogStream {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Instant, Duration};

    fn shell_env() -> ShellEnv {
        ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        }
    }

    /// Unique temp dir (std::env::temp_dir + pid + nanos — no extra deps).
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-logstream-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs git in `dir` via std directly (independent of the code under
    /// test) and asserts success.
    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Creates a temp repo with `n` commits (independent reference values:
    /// subjects and counts are stated here, not recomputed).
    fn temp_repo(tag: &str, n: usize) -> PathBuf {
        let dir = temp_dir(tag);
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        for i in 0..n {
            let file = dir.join(format!("f{i}.txt"));
            fs::write(&file, format!("content {i}")).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-m", &format!("commit {i}")]);
        }
        dir
    }

    fn temp_merge_repo() -> PathBuf {
        let dir = temp_dir("merge");
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("base.txt"), "base").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        git(&dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("feature.txt"), "feature").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "feature work"]);
        git(&dir, &["checkout", "-"]);
        fs::write(dir.join("main.txt"), "main").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "main work"]);
        git(&dir, &["merge", "--no-ff", "-m", "merge feature", "feature"]);
        dir
    }

    #[test]
    fn parses_decorations() {
        assert_eq!(
            parse_decorations(
                "HEAD -> refs/heads/master, tag: refs/tags/v1, refs/remotes/origin/master"
            ),
            vec![
                "HEAD",
                "refs/heads/master",
                "refs/tags/v1",
                "refs/remotes/origin/master",
            ]
        );
        assert!(parse_decorations("").is_empty());
    }

    #[test]
    fn parse_log_record_fields_and_special_subject() {
        let rec = "\nabc123\0def456 789abc\0Jörn <j@x>\0j@x\01700000000\0C Name\0c@x\01700000001\0HEAD -> refs/heads/main, tag: refs/tags/v1\0fix: \"quoted\" & 中文 subject";
        let c = parse_log_record("/repo", rec).unwrap();
        assert_eq!(c.hash, "abc123");
        assert_eq!(c.parents, vec!["def456", "789abc"]);
        assert_eq!(c.author_name, "Jörn <j@x>");
        assert_eq!(c.author_email, "j@x");
        assert_eq!(c.author_date, 1700000000);
        assert_eq!(c.committer_name, "C Name");
        assert_eq!(c.commit_date, 1700000001);
        assert_eq!(c.refs, vec!["HEAD", "refs/heads/main", "refs/tags/v1"]);
        assert_eq!(c.subject, "fix: \"quoted\" & 中文 subject");
        assert_eq!(c.root, "/repo");
    }

    #[test]
    fn parse_log_record_rejects_malformed_input() {
        assert_eq!(parse_log_record("/r", ""), None);
        assert_eq!(parse_log_record("/r", "\n"), None);
        // Fewer than 10 fields.
        assert_eq!(parse_log_record("/r", "h\0p\0a\0b\0c\0d\0e\0f\0g"), None);
        // Root commit: empty parents field.
        let c = parse_log_record("/r", "h\0\0a\0a@x\01\0c\0c@x\01\0\0s").unwrap();
        assert!(c.parents.is_empty());
    }

    #[tokio::test]
    async fn streams_this_repository_log_in_pages() {
        // Real repository: the workspace crate dir lives inside the repo.
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root_str = root.to_string_lossy().into_owned();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &root,
            &["HEAD".to_string()],
            None,
        )
        .unwrap();
        let started = Instant::now();
        let (commits, done) = s.next(1).await.unwrap();
        assert_eq!(commits.len(), 1);
        assert!(commits[0].hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(commits[0].hash.len(), 40);
        assert_eq!(commits[0].root, root_str);
        // First page arrived without draining the whole log.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "first page too slow: {:?}",
            started.elapsed()
        );
        let _ = done;
        let (rest, done) = s.next(1000).await.unwrap();
        assert!(done, "commits: {}", rest.len());
        assert!(rest.iter().all(|c| c.root == root_str));
        s.dispose();
    }

    #[tokio::test]
    async fn merge_commit_has_two_parents() {
        let dir = temp_merge_repo();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            None,
        )
        .unwrap();
        let (commits, done) = s.next(1000).await.unwrap();
        assert!(done);
        let merge = commits
            .iter()
            .find(|c| c.subject == "merge feature")
            .expect("merge commit in log");
        assert_eq!(merge.parents.len(), 2, "parents: {:?}", merge.parents);
        let base = commits.iter().find(|c| c.subject == "base").unwrap();
        assert!(base.parents.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_repo_next_returns_git_error() {
        let dir = temp_dir("empty");
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            None,
        )
        .unwrap();
        let err = s.next(10).await.unwrap_err();
        match err {
            CoreError::Git(e) => {
                assert_eq!(e.exit_code, Some(128));
                assert!(e.args.first().map(String::as_str) == Some("log"));
                assert!(
                    !e.stderr.trim().is_empty(),
                    "git log should explain the empty HEAD"
                );
                assert!(!e.message.is_empty());
            }
            other => panic!("expected CoreError::Git, got {other:?}"),
        }
        s.dispose();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dispose_before_next_stops_the_stream() {
        let dir = temp_repo("dispose", 3);
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["--branches".into(), "--remotes".into(), "--tags".into(), "HEAD".into()],
            None,
        )
        .unwrap();
        s.dispose();
        let started = Instant::now();
        let (commits, _) = s.next(10).await.unwrap();
        // Whatever the reader queued before the kill is at most the 3
        // commits of the fixture, and never an error.
        assert!(commits.len() <= 3);
        let (rest, done) = s.next(1000).await.unwrap();
        assert!(done);
        assert!(commits.len() + rest.len() <= 3);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "dispose did not stop the stream promptly: {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_command_recorded_to_console_sink() {
        let dir = temp_repo("console", 1);
        let lines: Arc<Mutex<Vec<ConsoleLineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_lines = lines.clone();
        let console: ConsoleSink = Arc::new(move |e: &ConsoleLineEvent| {
            sink_lines.lock().unwrap().push(e.clone());
        });
        let root_str = dir.to_string_lossy().into_owned();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            Some(console),
        )
        .unwrap();
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1, "events: {lines:?}");
        assert_eq!(lines[0].kind, ConsoleLineKind::Cmd);
        assert!(lines[0].text.starts_with(&format!("[{root_str}] git log")));
        assert!(lines[0].text.contains("--format="));
        assert!(lines[0].text.contains("--decorate=full"));
        assert!(lines[0].text.ends_with("HEAD"));
        assert_eq!(lines[0].repo_root, Some(root_str));
        assert!(lines[0].ts > 0);
        drop(lines);
        // Drain so the test leaves no dangling child.
        let _ = s.next(1000).await;
        let _ = fs::remove_dir_all(&dir);
    }

    /// Console sink that records every event, plus the recording it writes to.
    fn recording_sink() -> (ConsoleSink, Arc<Mutex<Vec<ConsoleLineEvent>>>) {
        let lines: Arc<Mutex<Vec<ConsoleLineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_lines = lines.clone();
        let sink: ConsoleSink = Arc::new(move |e: &ConsoleLineEvent| {
            sink_lines.lock().unwrap().push(e.clone());
        });
        (sink, lines)
    }

    fn kinds(lines: &Arc<Mutex<Vec<ConsoleLineEvent>>>) -> Vec<ConsoleLineKind> {
        lines.lock().unwrap().iter().map(|e| e.kind).collect()
    }

    #[tokio::test]
    async fn successful_stream_emits_cmd_then_done_once() {
        let dir = temp_repo("done-ok", 2);
        let (sink, lines) = recording_sink();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            Some(sink),
        )
        .unwrap();
        let (commits, done) = s.next(1000).await.unwrap();
        assert!(done);
        assert_eq!(commits.len(), 2);

        assert_eq!(
            kinds(&lines),
            vec![ConsoleLineKind::Cmd, ConsoleLineKind::Done]
        );
        let events = lines.lock().unwrap().clone();
        assert_eq!(events[1].exit_code, Some(0));
        assert!(events[1].text.is_empty());
        assert_eq!(
            events[1].repo_root.as_deref(),
            Some(dir.to_string_lossy().as_ref())
        );
        assert!(events[1].ts >= events[0].ts);

        // Already finalized: further pages must not replay `done`.
        let (rest, done) = s.next(10).await.unwrap();
        assert!(rest.is_empty());
        assert!(done);
        assert_eq!(kinds(&lines).len(), 2);
        s.dispose();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_stream_emits_err_then_done_with_exit_code() {
        // An empty repository: `git log HEAD` exits 128 with a stderr hint.
        let dir = temp_dir("done-err");
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        let (sink, lines) = recording_sink();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            Some(sink),
        )
        .unwrap();
        let err = s.next(10).await.unwrap_err();
        match err {
            CoreError::Git(e) => assert_eq!(e.exit_code, Some(128)),
            other => panic!("expected CoreError::Git, got {other:?}"),
        }

        assert_eq!(
            kinds(&lines),
            vec![
                ConsoleLineKind::Cmd,
                ConsoleLineKind::Err,
                ConsoleLineKind::Done,
            ]
        );
        let events = lines.lock().unwrap().clone();
        assert!(!events[1].text.trim().is_empty(), "err text: {:?}", events[1]);
        assert_eq!(events[1].exit_code, None);
        assert_eq!(events[2].exit_code, Some(128));
        assert!(events[2].text.is_empty());
        assert_eq!(
            events[2].repo_root.as_deref(),
            Some(dir.to_string_lossy().as_ref())
        );

        // The error is replayed on later pages without duplicating events.
        assert!(s.next(10).await.is_err());
        assert_eq!(kinds(&lines).len(), 3);
        s.dispose();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disposed_stream_emits_no_completion_events() {
        let dir = temp_repo("done-dispose", 2);
        let (sink, lines) = recording_sink();
        let mut s = LogStream::new(
            "git",
            &shell_env(),
            &dir,
            &["HEAD".to_string()],
            Some(sink),
        )
        .unwrap();
        s.dispose();
        let _ = s.next(10).await;
        let _ = s.next(1000).await;
        // A deliberately killed stream reports nothing: the cancellation is
        // the caller's own doing, not a git failure.
        assert_eq!(kinds(&lines), vec![ConsoleLineKind::Cmd]);
        let _ = s.next(10).await;
        assert_eq!(kinds(&lines), vec![ConsoleLineKind::Cmd]);
        let _ = fs::remove_dir_all(&dir);
    }
}
