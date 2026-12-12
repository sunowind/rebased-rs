//! Shared test support of the `ops` module: unique temp directories with
//! Rust `Drop` cleanup (never `rm -rf`), a real-repo builder on top of
//! [`GitExecutor`], and the sequence-editor executable wrapper used by the
//! interactive-rebase integration tests (the production path runs
//! [`crate::ops::rebase_editor::run_rebase_editor`] through the host
//! binary's `--rebase-editor` submode; the wrapper performs the same file
//! edit for the same spec JSON here).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::env::ShellEnv;
use crate::exec::GitExecutor;
use rebased_types::{AppSettings, ThemeMode};

/// A unique temp directory removed recursively by `Drop`.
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
            "rebased-core-ops-{tag}-{}-{nanos}-{seq}",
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

/// A test executor with the standard system PATH (git must be found).
pub fn test_executor() -> GitExecutor {
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    GitExecutor::new(
        AppSettings {
            git_path: None,
            theme_mode: ThemeMode::Auto,
            console_line_limit: 1000,
            ..AppSettings::default()
        },
        ShellEnv {
            path: path.into(),
            ssh_auth_sock: None,
            gnupg_home: None,
        },
    )
}

/// Runs `git` in `dir`, returning trimmed stdout (panics on failure).
pub async fn sh(exec: &GitExecutor, dir: &Path, args: &[&str]) -> String {
    let out = exec.run(Some(dir), args).await.expect("git command failed");
    out.stdout_utf8().trim().to_string()
}

/// `git init` (branch pinned to `master`, independent of
/// `init.defaultBranch`) + test identity.
pub async fn init_repo(exec: &GitExecutor, dir: &Path) {
    exec.run(Some(dir), &["init", "-q", "-b", "master", "."])
        .await
        .unwrap();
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

/// Writes `<content>.txt` with `content` and commits everything.
pub async fn commit_file(exec: &GitExecutor, dir: &Path, name: &str, message: &str) {
    fs::write(dir.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
    commit_all(exec, dir, message).await;
}

/// `git add -A && git commit -m <message>`.
pub async fn commit_all(exec: &GitExecutor, dir: &Path, message: &str) {
    exec.run(Some(dir), &["add", "-A"]).await.unwrap();
    exec.run(Some(dir), &["commit", "-q", "-m", message])
        .await
        .unwrap();
}

/// Creates a repo with one commit per name ("commit <name>").
pub async fn make_repo(tag: &str, commits: &[&str]) -> (TempDir, GitExecutor) {
    let dir = TempDir::new(tag);
    let exec = test_executor();
    init_repo(&exec, dir.path()).await;
    for name in commits {
        commit_file(&exec, dir.path(), name, &format!("commit {name}")).await;
    }
    (dir, exec)
}

/// Commit subjects, newest first.
pub async fn subjects(exec: &GitExecutor, dir: &Path) -> Vec<String> {
    sh(exec, dir, &["log", "--format=%s"])
        .await
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Full hash of the commit whose subject matches exactly.
pub async fn hash_of(exec: &GitExecutor, dir: &Path, subject: &str) -> String {
    let out = exec
        .run(
            Some(dir),
            &[
                "log",
                "--all",
                "--format=%H",
                "--grep",
                &format!("^{subject}$"),
            ],
        )
        .await
        .unwrap();
    out.stdout_utf8().trim().to_string()
}

/// Writes the test sequence-editor wrapper into `dir` and returns the
/// `GIT_SEQUENCE_EDITOR` command template for it. The template carries a
/// `{spec}` placeholder: [`crate::ops::history::interactive_rebase`]
/// substitutes the quoted path of the spec JSON it wrote, so the wrapper —
/// which applies the same spec format as
/// [`crate::ops::rebase_editor::run_rebase_editor`] — receives it via the
/// `REBASE_EDITOR_SPEC` environment variable.
pub fn sequence_editor_template(dir: &Path) -> String {
    let script = dir.join("sequence-editor.sh");
    use std::io::Write;
    let python = r#"import json, os, sys
spec = json.load(open(os.environ['REBASE_EDITOR_SPEC']))
target = sys.argv[1]
with open(target) as fh:
    lines = fh.read().split('\n')
if spec['mode'] in ('replace', 'replacePinned'):
    out = spec['todo'].split('\n')
else:
    out = []
    for line in lines:
        parts = line.split(' ', 2)
        if (len(parts) >= 2 and parts[0] in ('pick', 'p')
                and parts[1] and all(c in '0123456789abcdef' for c in parts[1])):
            key = next((k for k in spec['map'] if k.startswith(parts[1])), None)
            if key is not None:
                e = spec['map'][key]
                rest = line[len(parts[0]) + 1 + len(parts[1]):]
                out.append(e['action'] + ' ' + parts[1] + rest)
                if e.get('exec'):
                    out.append(e['exec'])
                continue
        out.append(line)
with open(target, 'w') as fh:
    fh.write('\n'.join(out))
"#;
    {
        let mut f = fs::File::create(&script).unwrap();
        write!(
            f,
            "#!/bin/sh\nexec python3 - \"$1\" <<'PYEOF'\n{python}PYEOF\n"
        )
        .unwrap();
    }
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    format!(
        "REBASE_EDITOR_SPEC={{spec}} {}",
        crate::ops::rebase_editor::shell_quote(&script.to_string_lossy())
    )
}

/// Reads one `git config` value.
pub async fn config(exec: &GitExecutor, dir: &Path, key: &str) -> Option<String> {
    let out = exec
        .run_with(
            Some(dir),
            &["config", "--get", key],
            crate::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    if out.exit_code == 0 {
        Some(out.stdout_utf8().trim().to_string())
    } else {
        None
    }
}
