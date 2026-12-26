//! macOS login-shell environment resolution — Wave 1, P0-B.
//!
//! GUI apps launched from Finder / Dock do not inherit the login shell PATH
//! (Homebrew etc.), so we re-resolve the environment by running
//! `$SHELL -ilc 'env -0'` with a hard timeout and merge common Homebrew /
//! macOS fallback paths. `SSH_AUTH_SOCK` / `GNUPGHOME` fall back to the
//! current process values when the login shell does not provide them.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Common Homebrew / macOS paths appended to the login-shell PATH when
/// missing, in priority order.
pub const FALLBACK_PATH_ENTRIES: &[&str] = &[
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
];

/// Environment snapshot injected into every git invocation.
#[derive(Debug, Clone)]
pub struct ShellEnv {
    pub path: OsString,
    pub ssh_auth_sock: Option<OsString>,
    pub gnupg_home: Option<OsString>,
}

/// Parses NUL-separated `env -0` output into a key/value map.
///
/// Values may contain `=` and newlines — only the *first* `=` splits key and
/// value. Records without `=` (including the trailing empty one) are
/// skipped.
pub fn parse_nul_env(bytes: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for record in bytes.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(eq) = record.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = String::from_utf8_lossy(&record[..eq]).into_owned();
        let value = String::from_utf8_lossy(&record[eq + 1..]).into_owned();
        map.insert(key, value);
    }
    map
}

/// Merges `fallback` path entries into `existing` (a `:`-separated PATH),
/// dropping duplicate entries and preserving first-seen order.
pub fn merge_path_entries(existing: &OsStr, fallback: &[&OsStr]) -> OsString {
    let mut entries: Vec<OsString> = Vec::new();
    for part in existing.to_string_lossy().split(':') {
        if part.is_empty() {
            continue;
        }
        let entry = OsString::from(part);
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    for extra in fallback {
        let entry = OsString::from(extra);
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let mut joined = OsString::new();
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            joined.push(":");
        }
        joined.push(entry);
    }
    joined
}

impl ShellEnv {
    /// Resolves the login-shell environment. Never fails or blocks beyond
    /// `timeout`: on spawn error, non-zero exit or timeout the child is
    /// killed and the current process environment (plus fallback paths) is
    /// used instead.
    pub fn resolve(timeout: Duration) -> ShellEnv {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/zsh"));
        let mut cmd = Command::new(&shell);
        cmd.args(["-ilc", "env -0"]);
        Self::resolve_command(cmd, timeout)
    }

    fn resolve_command(mut cmd: Command, timeout: Duration) -> ShellEnv {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let vars = match cmd.spawn() {
            Ok(mut child) => {
                let stdout = child.stdout.take();
                // Descendants can keep stdout open even after the shell exits.
                let reader = std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    if let Some(mut pipe) = stdout {
                        let _ = pipe.read_to_end(&mut buf);
                    }
                    buf
                });
                let deadline = Instant::now() + timeout;
                let status = loop {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    match child.try_wait() {
                        Ok(Some(status)) if !status.success() || reader.is_finished() => {
                            break Some(status)
                        }
                        Ok(Some(_)) | Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                        Err(_) => break None,
                    }
                };
                match status {
                    Some(status) if status.success() => {
                        reader.join().ok().map(|output| parse_nul_env(&output))
                    }
                    _ => None,
                }
            }
            Err(_) => None,
        };

        let current_path = std::env::var_os("PATH").unwrap_or_default();
        let base = vars
            .as_ref()
            .and_then(|v| v.get("PATH"))
            .map(|p| OsString::from(p))
            .unwrap_or(current_path);
        let fallback: Vec<&OsStr> = FALLBACK_PATH_ENTRIES.iter().map(OsStr::new).collect();
        let ssh_auth_sock = vars
            .as_ref()
            .and_then(|v| v.get("SSH_AUTH_SOCK").map(|s| OsString::from(s)))
            .or_else(|| std::env::var_os("SSH_AUTH_SOCK"));
        let gnupg_home = vars
            .as_ref()
            .and_then(|v| v.get("GNUPGHOME").map(|s| OsString::from(s)))
            .or_else(|| std::env::var_os("GNUPGHOME"));
        ShellEnv {
            path: merge_path_entries(&base, &fallback),
            ssh_auth_sock,
            gnupg_home,
        }
    }
}

#[cfg(test)]
mod tests {

    #[cfg(unix)]
    #[test]
    fn timeout_does_not_join_reader_held_by_descendant() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 3 & wait"]);
        let start = Instant::now();
        ShellEnv::resolve_command(cmd, Duration::from_millis(100));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    use super::*;

    #[test]
    fn parse_nul_env_basic_and_empty() {
        let bytes = b"PATH=/usr/bin:/bin\0HOME=/Users/x\0";
        let map = parse_nul_env(bytes);
        assert_eq!(map.len(), 2);
        assert_eq!(map["PATH"], "/usr/bin:/bin");
        // Empty input (and the trailing NUL record) yield nothing.
        assert!(parse_nul_env(b"").is_empty());
        assert!(parse_nul_env(b"\0").is_empty());
    }

    #[test]
    fn parse_nul_env_value_with_spaces_and_equals() {
        let bytes = b"PATH=/Applications/My App/bin:/usr/bin\0MSG=a=b=c\0";
        let map = parse_nul_env(bytes);
        assert_eq!(map["PATH"], "/Applications/My App/bin:/usr/bin");
        assert_eq!(map["MSG"], "a=b=c");
    }

    #[test]
    fn parse_nul_env_value_with_newlines_and_empty_value() {
        // `env -0` keeps embedded newlines inside the value.
        let bytes = b"MULTI=line one\nline two\0EMPTY=\0X=1\0";
        let map = parse_nul_env(bytes);
        assert_eq!(map["MULTI"], "line one\nline two");
        assert_eq!(map["EMPTY"], "");
        assert_eq!(map["X"], "1");
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn parse_nul_env_skips_records_without_equals() {
        let map = parse_nul_env(b"GARBAGE\0OK=1\0");
        assert_eq!(map.len(), 1);
        assert_eq!(map["OK"], "1");
    }

    #[test]
    fn merge_path_entries_appends_missing_fallbacks() {
        let existing = OsStr::new("/usr/bin:/bin");
        let fallback: Vec<&OsStr> = FALLBACK_PATH_ENTRIES.iter().map(OsStr::new).collect();
        let merged = merge_path_entries(existing, &fallback);
        assert_eq!(
            merged,
            OsString::from("/usr/bin:/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin")
        );
    }

    #[test]
    fn merge_path_entries_dedupes_and_preserves_order() {
        let merged = merge_path_entries(
            OsStr::new("/a:/b:/a:/c:/b"),
            &[OsStr::new("/b"), OsStr::new("/d"), OsStr::new("/a")],
        );
        assert_eq!(merged, OsString::from("/a:/b:/c:/d"));
    }

    #[test]
    fn merge_path_entries_ignores_empty_segments() {
        let merged = merge_path_entries(OsStr::new("::/usr/bin::"), &[OsStr::new("/usr/bin")]);
        assert_eq!(merged, OsString::from("/usr/bin"));
    }

    #[test]
    fn resolve_normal() {
        // Generous timeout for a real login shell on this machine.
        let env = ShellEnv::resolve(Duration::from_secs(15));
        assert!(!env.path.is_empty());
        let path = env.path.to_string_lossy();
        assert!(
            path.contains("/usr/bin"),
            "path should contain /usr/bin: {path}"
        );
        assert!(path.contains("/opt/homebrew/bin"));
    }

    #[test]
    fn resolve_extreme_short_timeout_falls_back() {
        // Zero timeout: the shell is killed (or never runs); resolution must
        // not hang or panic and must fall back to a PATH with the macOS
        // fallback entries.
        let env = ShellEnv::resolve(Duration::from_millis(1));
        let path = env.path.to_string_lossy();
        assert!(path.contains("/usr/bin"), "fallback path missing: {path}");
        assert!(path.contains("/bin"));
    }
}
