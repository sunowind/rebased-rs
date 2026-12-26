//! File diff for the log's diff preview — port of `features/log/fileDiff.ts`
//! (Wave 2, P1-C), plus the `WORKTREE` sentinel handling of the standalone
//! diff window contract (`diff.getDiff`).

use std::path::{Path, PathBuf};

use rebased_types::{ChangeStatus, DiffHunk, DiffLine, DiffLineKind, FileDiffResult};

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::git_args;
use crate::log::details::{EMPTY_TREE, REV_EMPTY};

/// The working tree as a revision sentinel (`right == "WORKTREE"`).
pub const WORKTREE: &str = "WORKTREE";

/// Diffs with more lines than this are refused (`tooLarge`).
const MAX_LINES: usize = 20000;

/// Resolves a path of the working tree below `root`, refusing every way out
/// of it: empty paths, absolute paths and `..` components are rejected
/// outright, and an existing target must canonicalize inside the canonical
/// root (so a symlink cannot redirect a read outside the repository).
pub(super) fn safe_worktree_path(root: &Path, rel_path: &str) -> Result<PathBuf, CoreError> {
    crate::commit::git_ops::validate_rel_path(rel_path)?;
    let full = root.join(rel_path);
    if full.exists() {
        let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let real = full.canonicalize()?;
        let relative = real.strip_prefix(&real_root).map_err(|_| {
            CoreError::Invalid(format!("path escapes the repository: {rel_path:?}"))
        })?;
        if relative
            .iter()
            .any(|part| part.eq_ignore_ascii_case(".git"))
        {
            return Err(CoreError::Invalid("git metadata is not accessible".into()));
        }
    }
    Ok(full)
}

/// Parses unified diff output (one file) into hunks. Returns whether the
/// diff is binary.
pub fn parse_unified_diff(out: &str) -> (bool, Vec<DiffHunk>) {
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut binary = false;
    let mut cur: Option<DiffHunk> = None;
    for line in out.split('\n') {
        if let Some((os, ol, ns, nl)) = parse_hunk_header(line) {
            if let Some(done) = cur.take() {
                hunks.push(done);
            }
            cur = Some(DiffHunk {
                old_start: os,
                old_lines: ol,
                new_start: ns,
                new_lines: nl,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(c) = cur.as_mut() else {
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                binary = true;
            }
            continue;
        };
        // "\ No newline at end of file" and the trailing empty line are skipped.
        match line.chars().next() {
            Some(' ') => c.lines.push(DiffLine {
                t: DiffLineKind::Context,
                s: line[1..].to_string(),
            }),
            Some('-') => c.lines.push(DiffLine {
                t: DiffLineKind::Removed,
                s: line[1..].to_string(),
            }),
            Some('+') => c.lines.push(DiffLine {
                t: DiffLineKind::Added,
                s: line[1..].to_string(),
            }),
            _ => {}
        }
    }
    if let Some(done) = cur.take() {
        hunks.push(done);
    }
    (binary, hunks)
}

/// `@@ -3,7 +5,9 @@ context` → `(old_start, old_lines, new_start, new_lines)`;
/// omitted counts mean 1.
fn parse_hunk_header(line: &str) -> Option<(i32, i32, i32, i32)> {
    let rest = line.strip_prefix("@@ -")?;
    let plus = rest.find(" +")?;
    let old = parse_counts(&rest[..plus])?;
    let after = &rest[plus + 2..];
    let new = parse_counts(after.split(" @@").next()?)?;
    Some((old.0, old.1, new.0, new.1))
}

/// `"3,7"` → `(3, 7)`, `"3"` → `(3, 1)`.
fn parse_counts(s: &str) -> Option<(i32, i32)> {
    match s.split_once(',') {
        Some((start, lines)) => Some((start.parse().ok()?, lines.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

fn is_typed_object_revision(rev: &str, suffix: &str) -> bool {
    rev.strip_suffix(suffix).is_some_and(|oid| {
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// Shelf requests explicitly type a full object ID as a blob, not a tree.
fn is_blob_revision(rev: &str) -> bool {
    is_typed_object_revision(rev, "^{blob}")
}

/// Explicit full-OID tree pairs opt into raw Git bytes for readonly previews.
fn is_raw_tree_revision(rev: &str) -> bool {
    is_typed_object_revision(rev, "^{tree}")
}

/// Number of lines of `rev:path` (0 when missing). `WORKTREE` reads the
/// file from the working tree (only below `root`).
async fn line_count(
    exec: &GitExecutor,
    root: &Path,
    rev: &str,
    path: &str,
    raw_blobs: bool,
) -> Result<u32, CoreError> {
    git_args::positional(rev)?;
    if rev == EMPTY_TREE {
        return Ok(0);
    }
    let bytes = if rev == WORKTREE {
        tokio::fs::read(safe_worktree_path(root, path)?)
            .await
            .unwrap_or_default()
    } else if is_blob_revision(rev) {
        let mut args = Vec::new();
        if raw_blobs {
            args.push("--no-replace-objects");
        }
        args.extend(["cat-file", "blob", rev]);
        exec.run_with(
            Some(root),
            &args,
            ExecOptions {
                quiet: true,
                binary: true,
                ..Default::default()
            },
        )
        .await?
        .stdout
    } else {
        let spec = format!("{rev}:{path}");
        let mut args = Vec::new();
        if is_raw_tree_revision(rev) {
            args.push("--no-replace-objects");
        }
        args.extend(["cat-file", "blob", &spec]);
        let out = exec
            .run_with(
                Some(root),
                // A tree at this path is not file content and must not contribute line counts.
                &args,
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    binary: true,
                    ..Default::default()
                },
            )
            .await;
        match out {
            Ok(o) if o.exit_code == 0 => o.stdout,
            _ => Vec::new(),
        }
    };
    if bytes.is_empty() {
        return Ok(0);
    }
    let mut n = bytes.iter().filter(|&&b| b == b'\n').count() as u32;
    if *bytes.last().expect("non-empty") != b'\n' {
        n += 1;
    }
    Ok(n)
}

/// Diff of one file between two revisions for the diff preview of the log.
/// `context` is the number of unchanged lines around changes; a large value
/// shows the whole file. `left` may be empty / `~empty` (empty tree);
/// either side may be the `WORKTREE` sentinel. `status`, when known, skips
/// counting the missing side (`A` has no old lines, `D` no new ones).
#[allow(clippy::too_many_arguments)]
pub async fn file_diff(
    exec: &GitExecutor,
    root: &Path,
    path: &str,
    old_path: Option<&str>,
    status: Option<ChangeStatus>,
    left: &str,
    right: &str,
    context: u32,
) -> Result<FileDiffResult, CoreError> {
    let left_rev = normalize_rev(left);
    let right_rev = normalize_rev(right);
    git_args::positional(&left_rev)?;
    git_args::positional(&right_rev)?;
    // Only files below the repository root may be diffed / read.
    safe_worktree_path(root, path)?;
    if let Some(old) = old_path {
        safe_worktree_path(root, old)?;
    }
    // The worktree can only be the right side of a `git diff` invocation.
    let (diff_left, diff_right, mirrored) = if right_rev == WORKTREE {
        (left_rev.clone(), None, false)
    } else if left_rev == WORKTREE {
        (right_rev.clone(), None, true)
    } else {
        (left_rev.clone(), Some(right_rev.clone()), false)
    };
    let paths: Vec<String> = match old_path {
        Some(old) => vec![old.to_string(), path.to_string()],
        None => vec![path.to_string()],
    };
    let blob = is_blob_revision(&diff_left);
    let blob_pair = blob && diff_right.as_deref().is_some_and(is_blob_revision);
    let raw_tree_pair =
        is_raw_tree_revision(&diff_left) && diff_right.as_deref().is_some_and(is_raw_tree_revision);
    let local_head = diff_right.is_none() && diff_left == "HEAD" && old_path.is_none();
    let single_file = !blob && old_path.is_none() && status.is_none();
    let mut args: Vec<String> = vec![
        // Suppress index stat refresh as well as optional locks when viewing worktree files.
        "--no-optional-locks".into(),
        "-c".into(),
        "diff.autoRefreshIndex=false".into(),
        if single_file {
            "--no-literal-pathspecs"
        } else {
            "--literal-pathspecs"
        }
        .into(),
        "diff".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        "-M".into(),
        format!("-U{context}"),
    ];
    if raw_tree_pair || blob_pair {
        args.insert(0, "--no-replace-objects".into());
    }
    if blob || raw_tree_pair {
        args.push("--no-textconv".into());
    }
    args.push(diff_left);
    if let Some(r) = diff_right {
        args.push(r);
    }
    // Git accepts a path for blob vs worktree, but not for two blob objects.
    if !blob_pair {
        args.push("--".into());
        if single_file {
            // The worktree may have changed since opening the window. Exclude the
            // subtree explicitly so even a literal path never includes child hunks.
            args.push(format!(":(literal){path}"));
            args.push(format!(":(exclude,literal){path}/"));
        } else {
            args.extend(paths);
        }
    }
    let mut out = exec
        .run_with(
            Some(root),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            ExecOptions {
                quiet: true,
                allow_failure: !blob && !raw_tree_pair,
                ..Default::default()
            },
        )
        .await?;
    // HEAD diffs omit untracked files, including before the first commit.
    // Confirm the exact path so an unchanged tracked file never looks added.
    if local_head && out.stdout.is_empty() {
        let untracked = exec
            .run_with(
                Some(root),
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    path,
                ],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?;
        if untracked.stdout.strip_suffix(&[0]) == Some(path.as_bytes()) {
            out = exec
                .run_with(
                    Some(root),
                    &[
                        "diff",
                        "--no-index",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--",
                        "/dev/null",
                        &format!("./{path}"),
                    ],
                    ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            // --no-index returns 1 for different contents.
            if !matches!(out.exit_code, 0 | 1) {
                return Err(CoreError::Other(out.stderr));
            }
        }
    }
    let (binary, hunks) = parse_unified_diff(&out.stdout_utf8());
    let hunks = if mirrored { mirror_hunks(hunks) } else { hunks };
    let total: usize = hunks.iter().map(|h| h.lines.len()).sum();
    let old_total = if status == Some(ChangeStatus::Added) {
        0
    } else {
        line_count(exec, root, &left_rev, old_path.unwrap_or(path), blob_pair).await?
    };
    let new_total = if status == Some(ChangeStatus::Deleted) {
        0
    } else {
        line_count(exec, root, &right_rev, path, blob_pair).await?
    };
    if total > MAX_LINES {
        return Ok(FileDiffResult {
            path: path.to_string(),
            old_path: old_path.map(String::from),
            binary,
            too_large: Some(true),
            hunks: Vec::new(),
            old_total,
            new_total,
        });
    }
    Ok(FileDiffResult {
        path: path.to_string(),
        old_path: old_path.map(String::from),
        binary,
        too_large: None,
        hunks,
        old_total,
        new_total,
    })
}

/// `""` / `~empty` (the wire's `REV_EMPTY`) → the empty tree hash.
fn normalize_rev(rev: &str) -> String {
    if rev.is_empty() || rev == REV_EMPTY {
        EMPTY_TREE.to_string()
    } else {
        rev.to_string()
    }
}

/// Flips a `worktree vs revision` diff so that the worktree is the old side.
fn mirror_hunks(hunks: Vec<DiffHunk>) -> Vec<DiffHunk> {
    hunks
        .into_iter()
        .map(|h| DiffHunk {
            old_start: h.new_start,
            old_lines: h.new_lines,
            new_start: h.old_start,
            new_lines: h.old_lines,
            lines: h
                .lines
                .into_iter()
                .map(|l| DiffLine {
                    t: match l.t {
                        DiffLineKind::Added => DiffLineKind::Removed,
                        DiffLineKind::Removed => DiffLineKind::Added,
                        DiffLineKind::Context => DiffLineKind::Context,
                    },
                    s: l.s,
                })
                .collect(),
        })
        .collect()
}

/// Full text of `path` at `revision`, for the blame window's code pane
/// (`blame.fileContent`). `WORKTREE` / an empty revision reads the working
/// tree file (only below `root`); the empty tree is the empty string. A
/// missing object yields an empty string, like `Repository::show`.
pub async fn read_revision_text(
    exec: &GitExecutor,
    root: &Path,
    path: &str,
    revision: Option<&str>,
) -> Result<String, CoreError> {
    let mut worktree_path: Option<PathBuf> = None;
    let rev = revision.unwrap_or("");
    if rev.is_empty() || rev == REV_EMPTY || rev == WORKTREE {
        worktree_path = Some(safe_worktree_path(root, path)?);
    } else {
        git_args::positional(rev)?;
        // A revision is read through git, but the path still has to be one
        // of the repository (no `..`, no absolute path).
        safe_worktree_path(root, path)?;
    }
    if let Some(full) = worktree_path {
        let bytes = tokio::fs::read(full).await.unwrap_or_default();
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    if rev == EMPTY_TREE {
        return Ok(String::new());
    }
    let spec = if is_blob_revision(rev) {
        rev.to_string()
    } else {
        format!("{rev}:{path}")
    };
    let mut args = Vec::new();
    if is_raw_tree_revision(rev) {
        args.push("--no-replace-objects");
    }
    args.extend(["cat-file", "-p", &spec]);
    let out = exec
        .run_with(
            Some(root),
            &args,
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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
            "rebased-core-filediff-{tag}-{}-{nanos}-{seq}",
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

    /// Two revisions of `a.txt` with a known unified diff.
    async fn temp_repo(tag: &str) -> (PathBuf, String, String) {
        let dir = temp_dir(tag);
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(
            dir.join("a.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        )
        .unwrap();
        fs::write(dir.join("bin.dat"), [0u8, 159, 146, 150, 1, 2, 3]).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        let left = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        fs::write(
            dir.join("a.txt"),
            "one\ntwo\nTHREE\nfour\nfive\nsix\nSEVEN\neight\n",
        )
        .unwrap();
        fs::write(dir.join("bin.dat"), [10u8, 20, 30, 40, 255, 254, 253]).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "edit"]);
        let right = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        (dir, left, right)
    }

    #[test]
    fn parses_hunk_headers_and_line_kinds() {
        let (binary, hunks) = parse_unified_diff(
            "@@ -1,3 +1,4 @@\n line1\n-line2\n+line2 new\n+line2b\n@@ -9 +10 @@\n-line9\n",
        );
        assert!(!binary);
        assert_eq!(hunks.len(), 2);
        assert_eq!((hunks[0].old_start, hunks[0].old_lines), (1, 3));
        assert_eq!((hunks[0].new_start, hunks[0].new_lines), (1, 4));
        assert_eq!(hunks[0].lines.len(), 4);
        assert_eq!(hunks[0].lines[1].t, DiffLineKind::Removed);
        assert_eq!(hunks[0].lines[1].s, "line2");
        assert_eq!(hunks[0].lines[2].t, DiffLineKind::Added);
        // Omitted counts mean one line.
        assert_eq!((hunks[1].old_start, hunks[1].old_lines), (9, 1));
        assert_eq!(hunks[1].lines.len(), 1);
        // "\\ No newline" lines are skipped.
        let (_, hunks) = parse_unified_diff("@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n");
        assert_eq!(hunks[0].lines.len(), 2);
    }

    #[test]
    fn detects_binary_diffs() {
        let (binary, hunks) = parse_unified_diff("Binary files a/bin.dat and b/bin.dat differ\n");
        assert!(binary);
        assert!(hunks.is_empty());
        let (binary, _) = parse_unified_diff("GIT binary patch\nliteral 10\n");
        assert!(binary);
    }

    #[tokio::test]
    async fn file_diff_of_a_normal_modification() {
        let (dir, left, right) = temp_repo("normal").await;
        let exec = test_exec();
        let r = file_diff(&exec, &dir, "a.txt", None, None, &left, &right, 3)
            .await
            .unwrap();
        assert!(!r.binary);
        assert_eq!(r.hunks.len(), 1, "{:?}", r.hunks);
        // Line 3 changed, line 7 changed and 8 added.
        let added: Vec<&DiffLine> = r
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.t == DiffLineKind::Added)
            .collect();
        assert!(added.iter().any(|l| l.s == "eight"));
        assert_eq!(r.old_total, 7);
        assert_eq!(r.new_total, 8);
        assert_eq!(r.old_path, None);
        assert_eq!(r.too_large, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_context_collapses_unchanged_fragments() {
        let (dir, left, right) = temp_repo("context").await;
        let exec = test_exec();
        let collapsed = file_diff(&exec, &dir, "a.txt", None, None, &left, &right, 0)
            .await
            .unwrap();
        let expanded = file_diff(&exec, &dir, "a.txt", None, None, &left, &right, 10000)
            .await
            .unwrap();
        let count = |r: &FileDiffResult| r.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
        assert!(count(&collapsed) < count(&expanded));
        // A huge context shows the whole file in one hunk: 7 old + 8 new
        // lines with the 5 unchanged lines (two before the first change,
        // three between them) counted once.
        assert_eq!(count(&expanded), 7 + 8 - 5);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_added_deleted_and_root() {
        let dir = temp_dir("add-del");
        let exec = test_exec();
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("a.txt"), "x\ny\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        let base = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        fs::write(dir.join("b.txt"), "new\n").unwrap();
        git(&dir, &["rm", "a.txt"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "add b, rm a"]);
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        // Added file: everything is new, old side empty.
        let r = file_diff(
            &exec,
            &dir,
            "b.txt",
            None,
            Some(ChangeStatus::Added),
            &base,
            &head,
            3,
        )
        .await
        .unwrap();
        assert_eq!(r.old_total, 0);
        assert_eq!(r.new_total, 1);
        assert!(r.hunks[0].lines.iter().any(|l| l.t == DiffLineKind::Added));

        // Deleted file: everything is old.
        let r = file_diff(
            &exec,
            &dir,
            "a.txt",
            None,
            Some(ChangeStatus::Deleted),
            &base,
            &head,
            3,
        )
        .await
        .unwrap();
        assert_eq!(r.old_total, 2);
        assert_eq!(r.new_total, 0);

        // Root commit against the empty tree (`~empty` / "" left).
        let r1 = file_diff(&exec, &dir, "a.txt", None, None, REV_EMPTY, &base, 3)
            .await
            .unwrap();
        let r2 = file_diff(&exec, &dir, "a.txt", None, None, "", &base, 3)
            .await
            .unwrap();
        assert_eq!(r1.hunks, r2.hunks);
        assert_eq!(r1.old_total, 0);
        assert_eq!(r1.new_total, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn standalone_diff_never_includes_subtree_hunks_after_a_path_changes_type() {
        let (dir, base, _) = temp_repo("literal-leaf").await;
        let exec = test_exec();
        fs::create_dir(dir.join("sub")).unwrap();
        #[cfg(unix)]
        let name = "sub/:[x]";
        #[cfg(not(unix))]
        let name = "sub/[x]";
        let child = format!("{name}/child");
        fs::write(dir.join(name), "leaf\n").unwrap();
        let neighbor = name.replace("[x]", "x");
        fs::write(dir.join(&neighbor), "literal neighbor\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "leaf"]);
        let leaf = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::remove_file(dir.join(name)).unwrap();
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(dir.join(&child), "unrelated child\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "subtree"]);
        let tree = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        let index = fs::read(dir.join(".git/index")).unwrap();
        for (left, right) in [
            (leaf.as_str(), WORKTREE),
            (leaf.as_str(), tree.as_str()),
            (tree.as_str(), leaf.as_str()),
            (base.as_str(), leaf.as_str()),
            (leaf.as_str(), base.as_str()),
        ] {
            let diff = file_diff(&exec, &dir, name, None, None, left, right, 3)
                .await
                .unwrap();
            let lines: Vec<_> = diff
                .hunks
                .iter()
                .flat_map(|h| &h.lines)
                .map(|line| line.s.as_str())
                .collect();
            assert_eq!(lines, ["leaf"], "{left} -> {right}");
            assert_eq!(diff.old_total, u32::from(left == leaf));
            assert_eq!(diff.new_total, u32::from(right == leaf));
        }
        assert_eq!(fs::read(dir.join(&child)).unwrap(), b"unrelated child\n");
        assert_eq!(
            fs::read(dir.join(&neighbor)).unwrap(),
            b"literal neighbor\n"
        );
        assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_follows_renames() {
        let dir = temp_dir("rename");
        let exec = test_exec();
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("old.txt"), "content\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        let base = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        git(&dir, &["mv", "old.txt", "new.txt"]);
        fs::write(dir.join("new.txt"), "content\nmore\n").unwrap();
        git(&dir, &["commit", "-am", "move"]);
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let r = file_diff(
            &exec,
            &dir,
            "new.txt",
            Some("old.txt"),
            Some(ChangeStatus::Renamed),
            &base,
            &head,
            3,
        )
        .await
        .unwrap();
        assert_eq!(r.old_path.as_deref(), Some("old.txt"));
        assert_eq!(r.path, "new.txt");
        assert_eq!(r.old_total, 1);
        assert_eq!(r.new_total, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_against_the_worktree() {
        let (dir, left, _right) = temp_repo("worktree").await;
        let exec = test_exec();
        fs::write(dir.join("a.txt"), "one\nCHANGED IN WORKTREE\nseven\n").unwrap();
        // right = WORKTREE.
        let r = file_diff(&exec, &dir, "a.txt", None, None, &left, WORKTREE, 3)
            .await
            .unwrap();
        assert_eq!(r.new_total, 3);
        assert!(r.hunks.iter().any(|h| h
            .lines
            .iter()
            .any(|l| l.t == DiffLineKind::Added && l.s == "CHANGED IN WORKTREE")));
        // left = WORKTREE mirrors the diff so the worktree is the old side.
        let r = file_diff(&exec, &dir, "a.txt", None, None, WORKTREE, &left, 3)
            .await
            .unwrap();
        assert_eq!(r.old_total, 3);
        assert!(r.hunks.iter().any(|h| h
            .lines
            .iter()
            .any(|l| l.t == DiffLineKind::Removed && l.s == "CHANGED IN WORKTREE")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn preview_reads_only_the_selected_worktree_not_the_index_or_other_clone() {
        use crate::commit::testutil::{commit_all, init_repo, out, TempDir};
        let base = TempDir::new("preview-same-path");
        let exec = test_exec();
        let path = "src/nested/[x] 笔记.txt";
        let neighbor = "src/nested/x 笔记.txt";
        let roots = [base.path().join("a/project"), base.path().join("b/project")];
        for (i, root) in roots.iter().enumerate() {
            fs::create_dir_all(root.join("src/nested")).unwrap();
            init_repo(&exec, root).await;
            fs::write(root.join(path), format!("base {i}\n")).unwrap();
            fs::write(root.join(neighbor), "neighbor\n").unwrap();
            commit_all(&exec, root, "initial").await;
            fs::write(root.join(path), format!("staged {i}\n")).unwrap();
            exec.run(Some(root), &["add", "-A"]).await.unwrap();
            fs::write(root.join(path), format!("worktree {i}\n")).unwrap();
            fs::write(root.join(neighbor), "another path\n").unwrap();
        }
        let snapshot = || {
            roots.each_ref().map(|root| {
                [".git/index", path, neighbor].map(|name| fs::read(root.join(name)).unwrap())
            })
        };
        let before = snapshot();
        let heads = [
            out(&exec, &roots[0], &["rev-parse", "HEAD"]).await,
            out(&exec, &roots[1], &["rev-parse", "HEAD"]).await,
        ];
        for i in [1, 0, 1] {
            let root = &roots[i];
            let diff = file_diff(&exec, root, path, None, None, "HEAD", WORKTREE, 3)
                .await
                .unwrap();
            assert_eq!(diff.path, path);
            let lines: Vec<_> = diff
                .hunks
                .iter()
                .flat_map(|h| &h.lines)
                .map(|line| line.s.clone())
                .collect();
            assert_eq!(lines, [format!("base {i}"), format!("worktree {i}")]);
            assert_eq!(snapshot(), before);
            assert_eq!(out(&exec, root, &["rev-parse", "HEAD"]).await, heads[i]);
        }
    }

    #[tokio::test]
    async fn untracked_diff_preserves_index_and_uses_literal_paths() {
        let (dir, _, _) = temp_repo("untracked").await;
        let exec = test_exec();
        fs::write(dir.join("a.txt"), "staged\n").unwrap();
        git(&dir, &["add", "a.txt"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let unchanged = file_diff(&exec, &dir, "bin.dat", None, None, "HEAD", WORKTREE, 3)
            .await
            .unwrap();
        assert!(!unchanged.binary && unchanged.hunks.is_empty());
        fs::create_dir(dir.join("blog")).unwrap();
        let path = "blog/[new] post.md";
        fs::write(dir.join(path), "first\nsecond").unwrap();
        let diff = file_diff(&exec, &dir, path, None, None, "HEAD", WORKTREE, 3)
            .await
            .unwrap();
        assert_eq!((diff.old_total, diff.new_total), (0, 2));
        assert_eq!(diff.hunks.len(), 1);
        let lines = &diff.hunks[0].lines;
        assert_eq!(
            lines.iter().map(|l| l.s.as_str()).collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(lines.iter().all(|l| l.t == DiffLineKind::Added));
        let reverse = file_diff(&exec, &dir, path, None, None, WORKTREE, "HEAD", 0)
            .await
            .unwrap();
        assert_eq!(reverse.hunks[0].lines[0].t, DiffLineKind::Removed);
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
        assert_eq!(fs::read_to_string(dir.join(path)).unwrap(), "first\nsecond");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn untracked_diff_before_first_commit_handles_binary_and_empty_files() {
        let dir = temp_dir("unborn");
        git(&dir, &["init", "."]);
        let exec = test_exec();
        fs::write(dir.join("new.bin"), [0, 1, 2]).unwrap();
        fs::write(dir.join("empty"), "").unwrap();
        let binary = file_diff(&exec, &dir, "new.bin", None, None, "HEAD", WORKTREE, 3)
            .await
            .unwrap();
        assert!(binary.binary && binary.hunks.is_empty());
        let empty = file_diff(&exec, &dir, "empty", None, None, "HEAD", WORKTREE, 3)
            .await
            .unwrap();
        assert!(!empty.binary && empty.hunks.is_empty());
        assert!(git(&dir, &["ls-files"]).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn file_diff_of_a_binary_file() {
        let (dir, left, right) = temp_repo("binary").await;
        let exec = test_exec();
        let r = file_diff(&exec, &dir, "bin.dat", None, None, &left, &right, 3)
            .await
            .unwrap();
        assert!(r.binary, "{:?}", r);
        // No text hunks for a binary file.
        assert!(r.hunks.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_marks_large_diffs_as_too_large() {
        let dir = temp_dir("large");
        let exec = test_exec();
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        // Independent reference: 30000 modified lines > MAX_LINES (20000).
        let base_content: String = (0..30000).map(|i| format!("{i}\n")).collect();
        fs::write(dir.join("big.txt"), &base_content).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        let left = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let new_content: String = (0..30000).map(|i| format!("{i} changed\n")).collect();
        fs::write(dir.join("big.txt"), &new_content).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "rewrite"]);
        let right = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let r = file_diff(&exec, &dir, "big.txt", None, None, &left, &right, 3)
            .await
            .unwrap();
        assert_eq!(r.too_large, Some(true));
        assert!(r.hunks.is_empty());
        assert_eq!(r.old_total, 30000);
        assert_eq!(r.new_total, 30000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_revision_text_at_revisions_and_worktree() {
        let (dir, left, right) = temp_repo("readtext").await;
        let exec = test_exec();
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", Some(&left))
                .await
                .unwrap(),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
        );
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", Some(&right))
                .await
                .unwrap(),
            "one\ntwo\nTHREE\nfour\nfive\nsix\nSEVEN\neight\n"
        );
        // WORKTREE (and an empty revision) read the file from disk.
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", Some(WORKTREE))
                .await
                .unwrap(),
            "one\ntwo\nTHREE\nfour\nfive\nsix\nSEVEN\neight\n"
        );
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", None)
                .await
                .unwrap(),
            "one\ntwo\nTHREE\nfour\nfive\nsix\nSEVEN\neight\n"
        );
        // Empty tree and missing objects are empty; blobs are served raw.
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", Some(EMPTY_TREE))
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            read_revision_text(&exec, &dir, "missing.txt", Some(&right))
                .await
                .unwrap(),
            ""
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn worktree_reads_refuse_paths_outside_the_repository() {
        let (dir, left, _right) = temp_repo("escape").await;
        let exec = test_exec();
        for bad in [
            "/etc/passwd",
            "../../escape",
            "..",
            "",
            "a/../../escape",
            ".GiT/config",
        ] {
            let err = read_revision_text(&exec, &dir, bad, Some(WORKTREE))
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
            let err = read_revision_text(&exec, &dir, bad, None)
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
            let err = file_diff(&exec, &dir, bad, None, None, &left, WORKTREE, 3)
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
        }
        // A symlink inside the repository must not redirect a worktree read
        // outside of it, either.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", dir.join("link.txt")).unwrap();
            let err = read_revision_text(&exec, &dir, "link.txt", Some(WORKTREE))
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");
        }
        // Normal repository paths still read.
        assert_eq!(
            read_revision_text(&exec, &dir, "a.txt", Some(WORKTREE))
                .await
                .unwrap(),
            "one\ntwo\nTHREE\nfour\nfive\nsix\nSEVEN\neight\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
