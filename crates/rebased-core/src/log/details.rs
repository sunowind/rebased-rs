//! Commit details, changes and ref queries — port of
//! `features/log/details.ts` plus the `logTab.ts` helpers `remoteWebUrl` /
//! `webCommitUrl` / `parseDate` (Wave 2, P1-C).
//!
//! All git traffic goes through the shared [`GitExecutor`] (quiet, like the
//! reference); parseable outputs are pure functions covered by unit tests.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_types::{Change, ChangeStatus, CommitDetails, ParentChanges, Remote, SignatureInfo};

use crate::error::CoreError;
use crate::exec::{split_nul, ExecOptions, GitExecutor};
use crate::git_args;
use crate::log::stream::{parse_log_record, LOG_FORMAT};

/// The empty tree object (diff base of root commits).
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Sentinel revision meaning "no commit" on the wire (`~empty` in the
/// reference's git URIs).
pub const REV_EMPTY: &str = "~empty";

/// Full details (message body, GPG signature) of commits.
///
/// `git show -s --decorate=full --format=<LOG_FORMAT without the record
/// separator>%x00%B%x00%G?%x00%GS%x01 <hashes> --`, like the reference.
pub async fn load_details(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
) -> Result<Vec<CommitDetails>, CoreError> {
    git_args::revisions(hashes)?;
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    let fmt = format!("{}%x00%B%x00%G?%x00%GS%x01", LOG_FORMAT.replace("%x01", ""));
    let mut args: Vec<String> = vec![
        "show".into(),
        "-s".into(),
        "--decorate=full".into(),
        format!("--format={fmt}"),
    ];
    args.extend(hashes.iter().cloned());
    args.push("--".into());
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
    let root_str = root.to_string_lossy().into_owned();
    let text = out.stdout_utf8();
    let mut details = Vec::new();
    for rec in text.split('\x01') {
        if rec.trim().is_empty() {
            continue;
        }
        let r = rec.strip_prefix('\n').unwrap_or(rec);
        let f: Vec<&str> = r.split('\0').collect();
        if f.len() < 13 {
            continue;
        }
        let Some(base) = parse_log_record(&root_str, &f[..10].join("\0")) else {
            continue;
        };
        details.push(CommitDetails {
            hash: base.hash,
            parents: base.parents,
            subject: base.subject,
            author_name: base.author_name,
            author_email: base.author_email,
            author_date: base.author_date,
            committer_name: base.committer_name,
            committer_email: base.committer_email,
            commit_date: base.commit_date,
            refs: base.refs,
            root: base.root,
            body: f[10].trim_end_matches('\n').to_string(),
            signature: non_empty(f[11]),
            signer: non_empty(f[12]),
        });
    }
    Ok(details)
}

fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Parses `--name-status -z` output. `U` (unmerged) is reported as `M`,
/// like the reference.
pub fn parse_name_status(root: &str, out: &str) -> Vec<Change> {
    let parts = split_nul(out);
    let status = |letter: char| -> ChangeStatus {
        match letter {
            'A' => ChangeStatus::Added,
            'D' => ChangeStatus::Deleted,
            'R' => ChangeStatus::Renamed,
            'C' => ChangeStatus::Copied,
            'T' => ChangeStatus::TypeChanged,
            // 'M', 'U' and anything else diff-tree can emit for a path.
            _ => ChangeStatus::Modified,
        }
    };
    let make = |path: &str, old_path: Option<&str>, st: ChangeStatus| Change {
        root: root.to_string(),
        path: path.to_string(),
        old_path: old_path.map(String::from),
        status: st,
        index: None,
        work_tree: None,
        additions: None,
        deletions: None,
        binary: None,
    };
    let mut changes = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let Some(letter) = parts[i].chars().next() else {
            break;
        };
        if letter == 'R' || letter == 'C' {
            if i + 2 >= parts.len() {
                break;
            }
            changes.push(make(parts[i + 2], Some(parts[i + 1]), status(letter)));
            i += 3;
        } else {
            if i + 1 >= parts.len() {
                break;
            }
            changes.push(make(parts[i + 1], None, status(letter)));
            i += 2;
        }
    }
    changes
}

/// Changes of the selected commits, like the IntelliJ log changes browser:
/// one commit: diff to its first parent; several commits: diff from the
/// parent of the oldest to the newest. `hashes` are ordered newest first.
/// `parents_of` supplies the loaded parents of a commit (or `None` to ask
/// git). Returns the left revision used for the diffs.
pub async fn load_changes(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
    mut parents_of: impl FnMut(&str) -> Option<Vec<String>>,
) -> Result<(Vec<Change>, String, String), CoreError> {
    git_args::revisions(hashes)?;
    let newest = hashes
        .first()
        .ok_or_else(|| CoreError::Invalid("load_changes: no hashes".into()))?;
    let oldest = hashes.last().expect("non-empty");
    let parents = match parents_of(oldest) {
        Some(p) => p,
        None => {
            let spec = format!("{oldest}^@");
            let out = exec
                .run_with(
                    Some(root),
                    &["rev-parse", &spec],
                    ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            out.stdout_utf8()
                .split('\n')
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        }
    };
    git_args::revisions(&parents)?;
    let left = parents
        .first()
        .cloned()
        .unwrap_or_else(|| EMPTY_TREE.to_string());
    let out = exec
        .run_with(
            Some(root),
            &[
                "diff-tree",
                "-r",
                "-z",
                "--name-status",
                "-M",
                "--no-commit-id",
                &left,
                newest,
                "--",
            ],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    let changes = parse_name_status(&root.to_string_lossy(), &out.stdout_utf8());
    Ok((changes, left, newest.clone()))
}

/// Changes of a merge commit to each parent ("Show Changes to Parents").
pub async fn load_changes_to_parents(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
    parents: &[String],
) -> Result<Vec<ParentChanges>, CoreError> {
    git_args::positional(hash)?;
    git_args::revisions(parents)?;
    let root_str = root.to_string_lossy().into_owned();
    let mut result = Vec::new();
    for p in parents {
        let out = exec
            .run_with(
                Some(root),
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-status",
                    "-M",
                    "--no-commit-id",
                    p,
                    hash,
                    "--",
                ],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?;
        result.push(ParentChanges {
            parent: p.clone(),
            changes: parse_name_status(&root_str, &out.stdout_utf8()),
        });
    }
    Ok(result)
}

/// Branches that contain a commit ("In N branches: …"), short names.
pub async fn containing_branches(
    exec: &GitExecutor,
    root: &Path,
    hash: &str,
) -> Result<Vec<String>, CoreError> {
    git_args::positional(hash)?;
    let out = exec
        .run_with(
            Some(root),
            &["branch", "-a", "--contains", hash, "--format=%(refname)"],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(out
        .stdout_utf8()
        .split('\n')
        .filter(|l| !l.is_empty())
        .filter(|r| !is_remote_head(r))
        .map(|r| {
            r.strip_prefix("refs/heads/")
                .or_else(|| r.strip_prefix("refs/remotes/"))
                .unwrap_or(r)
                .to_string()
        })
        .collect())
}

/// `refs/remotes/<remote>/HEAD` placeholders are not real branches.
fn is_remote_head(r: &str) -> bool {
    let rest = match r.strip_prefix("refs/remotes/") {
        Some(rest) => rest,
        None => return false,
    };
    match rest.find('/') {
        Some(i) => &rest[i + 1..] == "HEAD",
        None => false,
    }
}

/// Batch GPG signature query (`%G?` status, `%GS` signer, `%GK` key) of
/// commits. Records with an empty status are skipped, like the reference.
pub async fn load_signatures(
    exec: &GitExecutor,
    root: &Path,
    hashes: &[String],
) -> Result<Vec<(String, SignatureInfo)>, CoreError> {
    git_args::revisions(hashes)?;
    let mut args: Vec<String> = vec!["show".into(), "-s".into()];
    args.push("--format=%H%x00%G?%x00%GS%x00%GK%x01".into());
    args.extend(hashes.iter().cloned());
    args.push("--".into());
    let out = exec
        .run_with(
            Some(root),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let mut result = Vec::new();
    for rec in out.stdout_utf8().split('\x01') {
        if rec.trim().is_empty() {
            continue;
        }
        let r = rec.strip_prefix('\n').unwrap_or(rec);
        let f: Vec<&str> = r.split('\0').collect();
        if f.len() < 2 || f[0].is_empty() || f[1].is_empty() {
            continue;
        }
        result.push((
            f[0].to_string(),
            SignatureInfo {
                status: f[1].to_string(),
                signer: non_empty(f.get(2).copied().unwrap_or("")),
                key: non_empty(f.get(3).copied().unwrap_or("")),
            },
        ));
    }
    Ok(result)
}

/// Commit URL on the hosting service of the first remote
/// (`origin`, else the first remote), like the reference's `webCommitUrl`.
pub fn commit_web_url(remotes: &[Remote], hash: &str) -> Option<String> {
    let remote = remotes
        .iter()
        .find(|r| r.name == "origin")
        .or_else(|| remotes.first())?;
    let base = remote_web_url(&remote.fetch_url)?;
    if base.contains("bitbucket.org") {
        Some(format!("{base}/commits/{hash}"))
    } else if base.contains("gitlab") {
        Some(format!("{base}/-/commit/{hash}"))
    } else {
        Some(format!("{base}/commit/{hash}"))
    }
}

/// Maps a remote URL (ssh or https) to the web URL of the project.
pub fn remote_web_url(url: &str) -> Option<String> {
    let strip = |p: &str| -> String {
        let p = p.strip_suffix('/').unwrap_or(p);
        p.strip_suffix(".git").unwrap_or(p).to_string()
    };
    let rest = match url
        .strip_prefix("ssh://")
        .unwrap_or(url)
        .strip_prefix("git@")
    {
        Some(rest) => {
            let sep = rest.find([':', '/'])?;
            return Some(format!(
                "https://{}/{}",
                &rest[..sep],
                strip(&rest[sep + 1..])
            ));
        }
        None => url,
    };
    let (scheme, rest) = rest
        .strip_prefix("https://")
        .map(|r| ("https", r))
        .or_else(|| rest.strip_prefix("http://").map(|r| ("http", r)))?;
    // Drop a user-info prefix (https://user@host/...).
    let at = rest.find('@').filter(|&i| rest[..i].find('/').is_none());
    let rest = at.map(|i| &rest[i + 1..]).unwrap_or(rest);
    let slash = rest.find('/')?;
    Some(format!(
        "{scheme}://{}/{}",
        &rest[..slash],
        strip(&rest[slash + 1..])
    ))
}

/// Parses absolute (`YYYY-MM-DD`, UTC like JS `Date.parse`) and simple
/// relative (`3 weeks ago`) dates into Unix seconds, for the Date filter.
pub fn parse_date(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    let rel_prefix = lower
        .strip_suffix(" ago")
        .map(|r| r.trim_end())
        .unwrap_or(&lower);
    if let Some((num, unit)) = split_relative(rel_prefix) {
        let n: i64 = num.parse().ok()?;
        let unit_secs = match unit {
            "minute" => 60,
            "hour" => 3600,
            "day" => 86400,
            "week" => 604800,
            "month" => 2592000,
            "year" => 31536000,
            _ => return None,
        };
        return Some(now_secs() - n * unit_secs);
    }
    parse_absolute_date(t)
}

/// `"3 days"` → `("3", "days")`.
fn split_relative(s: &str) -> Option<(&str, &str)> {
    let i = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = (&s[..i], s[i..].trim_end_matches('s'));
    if num.trim().is_empty() || unit.is_empty() {
        return None;
    }
    let num = num.trim();
    if !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((num, unit))
}

/// `YYYY-MM-DD` or `YYYY-MM-DD[ T]HH:MM[:SS]`, interpreted as UTC.
fn parse_absolute_date(t: &str) -> Option<i64> {
    let (date, time) = match t.split_once(['T', ' ']) {
        Some((d, tm)) => (d, Some(tm)),
        None => (t, None),
    };
    let mut date = date.split('-');
    let y: i64 = date.next()?.parse().ok()?;
    // Months and days are zero-padded, like the ISO format JS accepts.
    let m_str = date.next()?;
    let d_str = date.next()?;
    if date.next().is_some() || m_str.len() != 2 || d_str.len() != 2 {
        return None;
    }
    let m: i64 = m_str.parse().ok()?;
    let d: i64 = d_str.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss) = match time {
        None => (0i64, 0i64, 0i64),
        Some(tm) => {
            let mut it = tm.split(':');
            let hh: i64 = it.next()?.parse().ok()?;
            let mm: i64 = it.next()?.parse().ok()?;
            let ss: i64 = match it.next() {
                Some(s) => s.parse().ok()?,
                None => 0,
            };
            if it.next().is_some() || !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
                return None;
            }
            if !(0..=60).contains(&ss) {
                return None;
            }
            (hh, mm, ss)
        }
    };
    Some((days_from_civil(y, m, d) * 86400) + hh * 3600 + mm * 60 + ss)
}

/// Howard Hinnant's `days_from_civil` (proleptic Gregorian, epoch 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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

    /// Unique temp dir (std::env::temp_dir + pid + nanos + process-local
    /// sequence — no extra deps; the sequence keeps parallel tests from
    /// colliding on the same nanosecond).
    fn temp_dir(tag: &str) -> PathBuf {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-details-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs git in `dir` via std directly and asserts success.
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

    /// base + "change a b c" + "add d", like the reference fixtures.
    async fn temp_repo(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("a.txt"), "a1\n").unwrap();
        fs::write(dir.join("b.txt"), "b1\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        fs::write(dir.join("a.txt"), "a2\n").unwrap();
        fs::write(dir.join("c.txt"), "c2\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "change a c"]);
        fs::write(dir.join("d.txt"), "d3\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "add d"]);
        dir
    }

    fn head(dir: &Path) -> String {
        git(dir, &["rev-parse", "HEAD"]).trim().to_string()
    }

    #[test]
    fn parses_name_status_with_renames() {
        // Port of test/logHost.test.ts 'parses name-status with renames'.
        let c = parse_name_status("/r", "M\0a.txt\0R100\0old.txt\0new.txt\0D\0gone.txt\0");
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].root, "/r");
        assert_eq!(c[0].path, "a.txt");
        assert_eq!(c[0].status, ChangeStatus::Modified);
        assert_eq!(c[1].path, "new.txt");
        assert_eq!(c[1].old_path.as_deref(), Some("old.txt"));
        assert_eq!(c[1].status, ChangeStatus::Renamed);
        assert_eq!(c[2].path, "gone.txt");
        assert_eq!(c[2].status, ChangeStatus::Deleted);
        // Unmerged entries become plain modifications.
        assert_eq!(
            parse_name_status("/r", "U\0both.txt\0")[0].status,
            ChangeStatus::Modified
        );
        assert!(parse_name_status("/r", "").is_empty());
    }

    #[tokio::test]
    async fn loads_details_of_a_normal_commit() {
        let dir = temp_repo("normal").await;
        let exec = test_exec();
        // Independent subject/body reference values, stated here.
        let subject = "subject line";
        let body_line = "body paragraph";
        git(
            &dir,
            &["commit", "--allow-empty", "-m", subject, "-m", body_line],
        );
        let hash = head(&dir);
        let d = load_details(&exec, &dir, std::slice::from_ref(&hash))
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(d.hash, hash);
        assert_eq!(d.subject, subject);
        assert_eq!(d.body, format!("{subject}\n\n{body_line}"));
        assert!(d.refs.iter().any(|r| r == "HEAD"));
        assert_eq!(d.author_name, "Test");
        assert_eq!(d.author_email, "test@example.com");
        assert!(d.author_date > 0);
        // Not signed: %G? reports "N", %GS is empty.
        assert_eq!(d.signature.as_deref(), Some("N"));
        assert_eq!(d.signer, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn loads_details_of_merge_and_root_commits() {
        let dir = temp_dir("merge");
        let exec = test_exec();
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("base.txt"), "base\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "root"]);
        let root = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        git(&dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("feature.txt"), "feature\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "feature work"]);
        git(&dir, &["checkout", "-"]);
        git(
            &dir,
            &["merge", "--no-ff", "-m", "merge feature", "feature"],
        );

        let head = head(&dir);
        let all = load_details(&exec, &dir, &[head.clone(), root.clone()])
            .await
            .unwrap();
        let merge = all.iter().find(|d| d.hash == head).unwrap();
        let root_detail = all.iter().find(|d| d.hash == root).unwrap();
        assert_eq!(merge.parents.len(), 2);
        assert_eq!(merge.subject, "merge feature");
        assert!(root_detail.parents.is_empty());
        assert_eq!(root_detail.subject, "root");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_changes_single_and_range_and_root() {
        let dir = temp_repo("changes").await;
        let exec = test_exec();
        let head = head(&dir);
        let mid = git(&dir, &["rev-parse", "HEAD~1"]).trim().to_string();
        let base = git(&dir, &["rev-parse", "HEAD~2"]).trim().to_string();

        // Single commit: diff to its first parent.
        let (changes, left, right) =
            load_changes(&exec, &dir, std::slice::from_ref(&head), |_| None)
                .await
                .unwrap();
        assert_eq!(left, mid);
        assert_eq!(right, head);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "d.txt");
        assert_eq!(changes[0].status, ChangeStatus::Added);

        // Multi selection: from the parent of the oldest to the newest.
        let (changes, left, right) =
            load_changes(&exec, &dir, &[head.clone(), mid.clone()], |_| None)
                .await
                .unwrap();
        assert_eq!(left, base);
        assert_eq!(right, head);
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert!(paths.contains(&"a.txt") && paths.contains(&"c.txt") && paths.contains(&"d.txt"));

        // Root commit: left is the empty tree, everything is added.
        let (changes, left, right) =
            load_changes(&exec, &dir, std::slice::from_ref(&base), |_| None)
                .await
                .unwrap();
        assert_eq!(left, EMPTY_TREE);
        assert_eq!(right, base);
        assert!(changes.iter().all(|c| c.status == ChangeStatus::Added));
        assert_eq!(changes.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_changes_uses_known_parents_without_asking_git() {
        // parents_of supplies the loaded parents — git is not asked again.
        // Supplying the ROOT commit as the "parent" yields a 3-file diff;
        // asking git would have produced the 1-file diff to the real parent.
        let dir = temp_repo("parentsof").await;
        let exec = test_exec();
        let head = head(&dir);
        let root = git(&dir, &["rev-parse", "HEAD~2"]).trim().to_string();
        let (changes, left, _) = load_changes(&exec, &dir, std::slice::from_ref(&head), |h| {
            assert_eq!(h, head.as_str());
            Some(vec![root.clone()])
        })
        .await
        .unwrap();
        assert_eq!(left, root);
        assert_eq!(changes.len(), 3, "{:?}", changes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_changes_to_parents_diffs_each_parent() {
        let dir = temp_dir("toparents");
        let exec = test_exec();
        git(&dir, &["init", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("base.txt"), "base\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "base"]);
        git(&dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("feature.txt"), "feature\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "feature work"]);
        git(&dir, &["checkout", "-"]);
        fs::write(dir.join("main.txt"), "main\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "main work"]);
        git(
            &dir,
            &["merge", "--no-ff", "-m", "merge feature", "feature"],
        );

        let merge = head(&dir);
        let parents: Vec<String> = git(&dir, &["rev-parse", "HEAD^@"])
            .split('\n')
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        assert_eq!(parents.len(), 2);
        let result = load_changes_to_parents(&exec, &dir, &merge, &parents)
            .await
            .unwrap();
        assert_eq!(result.len(), 2);
        for (r, p) in result.iter().zip(&parents) {
            assert_eq!(r.parent, *p);
            assert_eq!(r.changes.len(), 1, "{:?}", r.changes);
        }
        // One side added feature.txt, the other main.txt.
        let all_paths: Vec<&str> = result
            .iter()
            .flat_map(|r| r.changes.iter().map(|c| c.path.as_str()))
            .collect();
        assert!(all_paths.contains(&"feature.txt"));
        assert!(all_paths.contains(&"main.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn containing_branches_lists_short_names() {
        let dir = temp_repo("contains").await;
        git(&dir, &["branch", "topic"]);
        let head = head(&dir);
        let exec = test_exec();
        let branches = containing_branches(&exec, &dir, &head).await.unwrap();
        assert!(branches.contains(&"master".to_string()) || branches.contains(&"main".to_string()));
        assert!(branches.contains(&"topic".to_string()));
        // HEAD itself is not listed by git branch --contains.
        assert!(!branches.iter().any(|b| b == "HEAD"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_urls_map_to_web_urls() {
        // Port of test/logHost.test.ts 'remote URLs map to web URLs'.
        assert_eq!(
            remote_web_url("git@github.com:detachhead/rebased.git"),
            Some("https://github.com/detachhead/rebased".into())
        );
        assert_eq!(
            remote_web_url("https://github.com/detachhead/rebased.git"),
            Some("https://github.com/detachhead/rebased".into())
        );
        assert_eq!(
            remote_web_url("ssh://git@gitlab.com/a/b.git"),
            Some("https://gitlab.com/a/b".into())
        );
        assert_eq!(remote_web_url("/local/path"), None);
        assert_eq!(
            remote_web_url("https://user@bitbucket.org/team/repo/"),
            Some("https://bitbucket.org/team/repo".into())
        );
    }

    #[test]
    fn commit_web_url_uses_the_origin_remote() {
        let mk = |name: &str, url: &str| Remote {
            name: name.to_string(),
            fetch_url: url.to_string(),
            push_url: url.to_string(),
        };
        let remotes = vec![
            mk("upstream", "https://gitlab.com/u/other.git"),
            mk("origin", "git@github.com:detachhead/rebased.git"),
        ];
        assert_eq!(
            commit_web_url(&remotes, "0123456789abcdef"),
            Some("https://github.com/detachhead/rebased/commit/0123456789abcdef".into())
        );
        // GitLab and Bitbucket use their own path shapes.
        assert_eq!(
            commit_web_url(&[mk("origin", "https://gitlab.com/a/b.git")], "h1"),
            Some("https://gitlab.com/a/b/-/commit/h1".into())
        );
        assert_eq!(
            commit_web_url(&[mk("origin", "git@bitbucket.org:t/r.git")], "h2"),
            Some("https://bitbucket.org/t/r/commits/h2".into())
        );
        assert_eq!(commit_web_url(&[], "h"), None);
    }

    #[test]
    fn parses_dates_for_the_date_filter() {
        // Port of test/logHost.test.ts 'parses dates for the Date filter'.
        // Independent literal: 2026-06-01T00:00:00Z.
        assert_eq!(parse_date("2026-06-01"), Some(1780272000));
        let rel = parse_date("3 days ago").unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!((now - 3 * 86400 - rel).abs() < 5);
        assert_eq!(parse_date("nonsense"), None);
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("2026-6-1"), None);
        assert_eq!(parse_date("2026-13-01"), None);
        // A timestamp with a time is accepted (UTC).
        assert_eq!(
            parse_date("2026-06-01 12:30:15"),
            Some(1780272000 + 12 * 3600 + 30 * 60 + 15)
        );
    }

    #[tokio::test]
    async fn load_signatures_reports_status_letters() {
        let dir = temp_repo("sigs").await;
        let exec = test_exec();
        let head = head(&dir);
        let out = load_signatures(&exec, &dir, std::slice::from_ref(&head))
            .await
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, head);
        assert_eq!(out[0].1.status, "N");
        assert_eq!(out[0].1.signer, None);
        let _ = fs::remove_dir_all(&dir);
    }
}
