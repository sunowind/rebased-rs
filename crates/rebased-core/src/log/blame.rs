//! `git blame --porcelain` parsing and querying — port of the parser of
//! `features/log/annotate.ts` (Wave 2, P1-C). The VS Code decoration side of
//! annotate lives in the host layer; this module is the data source of
//! `blame.blameFile` (docs/CONTRACTS.md §7).

use std::collections::HashMap;
use std::path::Path;

use rebased_types::BlameLine;

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::git_args;

/// The not-yet-committed pseudo hash.
pub const ZERO_HASH: &str = "0000000000000000000000000000000000000000";

/// One commit described by a `--porcelain` blame block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlameCommit {
    pub hash: String,
    pub author: String,
    pub author_mail: String,
    /// Unix seconds.
    pub author_time: i64,
    pub committer: String,
    /// Unix seconds.
    pub committer_time: i64,
    pub summary: String,
    /// `(hash, path)` of the previous revision for renamed files.
    pub previous: Option<(String, String)>,
    pub filename: String,
    /// Only per-line copies carry a shifted, zero-based original line.
    pub original_line: Option<u32>,
}

/// Parsed blame: per-commit metadata plus the commit of each file line
/// (`None` for uncommitted lines and out-of-range indices).
#[derive(Debug, Clone, Default)]
pub struct BlameResult {
    pub commits: HashMap<String, BlameCommit>,
    pub lines: Vec<Option<BlameCommit>>,
}

/// Parses `git blame --porcelain` output. Header lines look like
/// `<hash> <orig-line> <final-line> [<group-size>]`; the following
/// `\t`-prefixed lines are the file content attributed to that block.
pub fn parse_blame_porcelain(out: &str) -> BlameResult {
    let mut result = BlameResult::default();
    let mut cur: Option<BlameCommit> = None;
    let mut final_line = 0usize;
    let mut original_line = None;
    for row in out.split('\n') {
        if let Some((hash, original, line)) = parse_header(row) {
            original_line = (original as usize != line).then_some(original - 1);
            final_line = line;
            cur = result.commits.get(&hash).cloned();
            if cur.is_none() {
                cur = Some(BlameCommit {
                    hash: hash.clone(),
                    ..Default::default()
                });
                result
                    .commits
                    .insert(hash, cur.clone().expect("just constructed"));
            }
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        if let Some(content) = row.strip_prefix('\t') {
            let _ = content;
            while result.lines.len() < final_line {
                result.lines.push(None);
            }
            if final_line > 0 {
                let idx = final_line - 1;
                if idx >= result.lines.len() {
                    result.lines.resize(idx + 1, None);
                }
                result.lines[idx] = if c.hash == ZERO_HASH {
                    None
                } else {
                    // Each short header has its own origin; never cache it by commit.
                    Some(BlameCommit {
                        original_line,
                        ..c.clone()
                    })
                };
            }
            continue;
        }
        let (key, val) = match row.split_once(' ') {
            Some((k, v)) => (k, v),
            None => (row, ""),
        };
        match key {
            "author" => c.author = val.to_string(),
            "author-mail" => c.author_mail = val.trim_matches(['<', '>']).to_string(),
            // The value carries a timezone suffix ("1700000000 +0100").
            "author-time" => {
                c.author_time = val
                    .split(' ')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0)
            }
            "committer" => c.committer = val.to_string(),
            "committer-time" => {
                c.committer_time = val
                    .split(' ')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0)
            }
            "summary" => c.summary = val.to_string(),
            "previous" => {
                let (h, p) = val.split_once(' ').unwrap_or((val, ""));
                c.previous = Some((h.to_string(), p.to_string()));
            }
            "filename" => c.filename = crate::commit::patch::unquote(val),
            _ => {}
        }
        // Keep the map in sync with the mutations above.
        result.commits.insert(c.hash.clone(), c.clone());
    }
    result
}

/// `<40 hex> <n> <n>[ <n>]` header line.
fn parse_header(row: &str) -> Option<(String, u32, usize)> {
    let (hash, rest) = row.split_once(' ')?;
    if hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let nums: Vec<&str> = rest.split(' ').collect();
    if nums.len() < 2 || nums.len() > 3 {
        return None;
    }
    // The third number (final line in the file) is what we index lines by.
    let final_line: usize = nums[1].parse().ok()?;
    let original: u32 = nums[0].parse().ok()?;
    if original == 0 || nums.get(2).is_some_and(|n| n.parse::<usize>().is_err()) {
        return None;
    }
    Some((hash.to_string(), original, final_line))
}

/// Blame options, like the reference's annotation view options.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlameOptions {
    pub ignore_whitespace: bool,
    pub detect_movements_within_file: bool,
    pub detect_movements_across_files: bool,
}

/// Blames `path` at `revision` (the working tree when `None` / `WORKTREE`)
/// and maps the porcelain blocks to one [`BlameLine`] per attributed line.
/// Uncommitted (zero-hash) lines are skipped; their index stays visible via
/// the 0-based `line` field of the surrounding lines.
pub async fn blame_file(
    exec: &GitExecutor,
    root: &Path,
    path: &str,
    revision: Option<&str>,
    opts: BlameOptions,
) -> Result<Vec<BlameLine>, CoreError> {
    super::file_diff::safe_worktree_path(root, path)?;
    let rev = revision.unwrap_or("");
    let mut args: Vec<String> = vec!["blame".into(), "--porcelain".into()];
    if opts.ignore_whitespace {
        args.push("-w".into());
    }
    if opts.detect_movements_within_file {
        args.push("-M".into());
    }
    if opts.detect_movements_across_files {
        args.push("-C".into());
    }
    if !rev.is_empty() && rev != "WORKTREE" {
        git_args::positional(rev)?;
        args.push(rev.to_string());
    }
    args.push("--".into());
    args.push(path.to_string());
    let out = exec
        .run_with(
            Some(root),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    let parsed = parse_blame_porcelain(&out.stdout_utf8());
    let mut lines = Vec::with_capacity(parsed.lines.len());
    for (i, l) in parsed.lines.iter().enumerate() {
        let Some(c) = l else { continue };
        if c.hash == ZERO_HASH {
            continue;
        }
        lines.push(BlameLine {
            line: i as u32,
            original_line: c.original_line,
            hash: c.hash.clone(),
            author: c.author.clone(),
            author_time: c.author_time,
            summary: c.summary.clone(),
            filename: c.filename.clone(),
        });
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rebased_types::{AppSettings, ThemeMode};

    fn test_exec() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: crate::exec::DEFAULT_CONSOLE_LINE_LIMIT,
                ..AppSettings::default()
            },
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// Unique temp dir (pid + nanos + process-local sequence — no extra
    /// deps; the sequence keeps parallel tests from colliding on the same
    /// nanosecond).
    fn temp_dir(tag: &str) -> PathBuf {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-blame-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// File built in three commits; returns (dir, [hash of each commit]).
    fn blamed_repo() -> (PathBuf, Vec<String>) {
        let dir = temp_dir("multi");
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        let mut hashes = Vec::new();
        let commit = |dir: &Path, content: &str, msg: &str, hashes: &mut Vec<String>| {
            fs::write(dir.join("file.txt"), content).unwrap();
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-m", msg]);
            hashes.push(git(dir, &["rev-parse", "HEAD"]).trim().to_string());
        };
        commit(&dir, "alpha\n", "first", &mut hashes);
        commit(&dir, "alpha\nbeta\n", "second", &mut hashes);
        commit(&dir, "alpha\nbeta\ngamma\n", "third", &mut hashes);
        (dir, hashes)
    }

    #[test]
    fn parses_a_porcelain_block() {
        let h1 = "a".repeat(40);
        let h2 = "f".repeat(40);
        // Mirrors real output: the first line of a group carries the full
        // block (with group size), subsequent lines only a short header.
        let out = format!(
            "{h1} 1 1 2\n\
author A U Thor\n\
author-mail <author@example.com>\n\
author-time 1700000000 +0100\n\
committer C O Mitter\n\
committer-time 1700000001 +0100\n\
summary first subject\n\
boundary\n\
filename file.txt\n\
\talpha\n\
{h1} 2 2\n\
\tbeta\n\
{h2} 3 3 1\n\
author Other\n\
author-mail <o@x>\n\
author-time 1700000002 +0100\n\
committer Other\n\
committer-time 1700000002 +0100\n\
summary later subject\n\
filename file.txt\n\
\tgamma\n"
        );
        let r = parse_blame_porcelain(&out);
        assert_eq!(r.commits.len(), 2);
        assert_eq!(r.lines.len(), 3);
        let first = r.lines[0].as_ref().unwrap();
        assert_eq!(first.hash, h1);
        assert_eq!(first.author, "A U Thor");
        assert_eq!(first.author_mail, "author@example.com");
        assert_eq!(first.author_time, 1700000000);
        assert_eq!(first.summary, "first subject");
        assert_eq!(first.filename, "file.txt");
        // Short header of the same group: the commit is reused from the map.
        let second = r.lines[1].as_ref().unwrap();
        assert_eq!(second.hash, h1);
        assert_eq!(second.author, "A U Thor");
        assert_eq!(r.lines[2].as_ref().unwrap().hash, h2);
        assert_eq!(r.lines[2].as_ref().unwrap().author, "Other");
        assert_eq!(r.lines[2].as_ref().unwrap().summary, "later subject");
    }

    #[test]
    fn zero_hash_lines_are_none() {
        let out = "0000000000000000000000000000000000000000 1 1 1\n\
author Not Committed Yet\n\
author-mail <not.committed.yet>\n\
author-time 0 +0000\n\
committer Not Committed Yet\n\
committer-time 0 +0000\n\
summary Version 0\n\
filename file.txt\n\
\tnew line\n";
        let r = parse_blame_porcelain(out);
        assert_eq!(r.lines.len(), 1);
        assert!(r.lines[0].is_none());
        // The zero commit is still in the map (its summary etc. parse).
        assert!(r.commits.contains_key(ZERO_HASH));
    }

    #[test]
    fn parses_previous_for_renamed_files() {
        let h = "b".repeat(40);
        let prev = "c".repeat(40);
        let out = format!(
            "{h} 1 1\n\
author A\n\
author-mail <a@x>\n\
author-time 1 +0000\n\
committer A\n\
committer-time 1 +0000\n\
summary rename subject\n\
previous {prev} old-name.txt\n\
filename new-name.txt\n\
\tline\n"
        );
        let r = parse_blame_porcelain(&out);
        let c = r.commits.get(&h).unwrap();
        assert_eq!(
            c.previous.as_ref().map(|(h, p)| (h.as_str(), p.as_str())),
            Some((prev.as_str(), "old-name.txt"))
        );
        assert_eq!(c.filename, "new-name.txt");
    }

    #[tokio::test]
    async fn blames_this_repository_file_like_the_reference_host_test() {
        // Port of test/logHost.test.ts 'parses git blame --porcelain of this
        // repository': blame a real checked-in file, verify the line count
        // and that every parsed line carries author / date / summary.
        // This file as stored at HEAD of this repository (path from the
        // repository root, so `git show` and `git blame` agree).
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "--show-toplevel"])
                .current_dir(&root)
                .output()
                .unwrap();
            PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
        };
        let rel = format!(
            "{}/Cargo.toml",
            root.strip_prefix(&repo_root).unwrap().to_string_lossy()
        );
        let out = std::process::Command::new("git")
            .args(["blame", "--porcelain", "HEAD", "--", &rel])
            .current_dir(&repo_root)
            .output()
            .expect("git blame");
        assert!(out.status.success());
        let parsed = parse_blame_porcelain(&String::from_utf8_lossy(&out.stdout));
        let expected_lines = {
            let show = std::process::Command::new("git")
                .args(["show", &format!("HEAD:{rel}")])
                .current_dir(&repo_root)
                .output()
                .unwrap();
            String::from_utf8_lossy(&show.stdout).split('\n').count() - 1
        };
        assert_eq!(parsed.lines.len(), expected_lines);
        assert!(parsed.lines.iter().all(|l| l
            .as_ref()
            .is_some_and(|c| !c.author.is_empty() && c.author_time > 0 && !c.summary.is_empty())));
    }

    #[tokio::test]
    async fn blame_file_attributes_lines_to_their_commits() {
        let (dir, hashes) = blamed_repo();
        let exec = test_exec();
        let lines = blame_file(
            &exec,
            &dir,
            "file.txt",
            Some("HEAD"),
            BlameOptions::default(),
        )
        .await
        .unwrap();
        // Independent expectation: three lines, one per commit, oldest first.
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].hash, hashes[0]);
        assert_eq!(lines[0].summary, "first");
        assert_eq!(lines[0].line, 0);
        assert_eq!(lines[1].hash, hashes[1]);
        assert_eq!(lines[2].hash, hashes[2]);
        assert_eq!(lines[2].line, 2);
        assert_eq!(lines[0].author, "Test");
        assert!(lines[0].author_time > 0);
        assert_eq!(lines[0].filename, "file.txt");

        // An older revision blames fewer lines.
        let lines = blame_file(
            &exec,
            &dir,
            "file.txt",
            Some(&hashes[1]),
            BlameOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].hash, hashes[1]);

        // Uncommitted work-tree lines are skipped (zero hash).
        fs::write(dir.join("file.txt"), "alpha\nbeta\ngamma\ndelta\n").unwrap();
        let lines = blame_file(&exec, &dir, "file.txt", None, BlameOptions::default())
            .await
            .unwrap();
        assert_eq!(lines.len(), 3, "uncommitted line dropped: {lines:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn blame_options_reach_git() {
        let (dir, hashes) = blamed_repo();
        let exec = test_exec();
        // -w / -M / -C are accepted by git (verified through the executor's
        // quiet run) and blame still resolves.
        let lines = blame_file(
            &exec,
            &dir,
            "file.txt",
            Some(&hashes[2]),
            BlameOptions {
                ignore_whitespace: true,
                detect_movements_within_file: true,
                detect_movements_across_files: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(lines.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn blame_of_a_missing_file_fails() {
        let (dir, _hashes) = blamed_repo();
        let exec = test_exec();
        let err = blame_file(
            &exec,
            &dir,
            "nope.txt",
            Some("HEAD"),
            BlameOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, CoreError::Git(_)));
        let _ = fs::remove_dir_all(&dir);
    }
}
