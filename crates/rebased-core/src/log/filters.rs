//! Log filters (VcsLogFilterCollection) and their translation to `git log`
//! arguments — port of `features/log/filters.ts` (Wave 2, P1-B).

use rebased_types::{LogFilters, LogOptions, LogSort, Ref};

/// Filters with nothing set: all branches ("Branch: All"), open ended.
pub fn empty_filters() -> LogFilters {
    LogFilters {
        branches: Vec::new(),
        users: Vec::new(),
        since: None,
        until: None,
        paths: Vec::new(),
        text: String::new(),
        regex: false,
        match_case: false,
        follow: None,
        lines: None,
        roots: None,
    }
}

/// `HASH_RE = /^[0-9a-fA-F]{7,40}$/`: full or abbreviated commit hash.
pub fn is_hash(s: &str) -> bool {
    let n = s.chars().count();
    (7..=40).contains(&n) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// True when the filter hides commits, so graph edges can not be drawn
/// reliably (IntelliJ draws them dashed).
pub fn is_structure_broken(f: &LogFilters) -> bool {
    !f.text.is_empty() || !f.users.is_empty() || f.since.is_some() || f.until.is_some()
}

fn exact_author_identity(user: &str) -> bool {
    user.strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .is_some_and(|email| email.contains('@') && !email.contains(['<', '>']))
}

/// An explicit <email> is a selected identity, not a free-form author regex.
fn author_pattern(user: &str, filters: &LogFilters) -> String {
    if !exact_author_identity(user) {
        return user.to_owned();
    }
    let grep_is_fixed = !filters.text.is_empty() && !filters.regex;
    if grep_is_fixed {
        return user.to_owned();
    }
    // Git applies the text filter's regex dialect to author predicates too.
    // Quote for BRE by default, and for ERE when text explicitly chose ERE.
    let grep_is_extended = !filters.text.is_empty() && filters.regex;
    let mut result = String::new();
    for ch in user.chars() {
        if matches!(ch, '\\' | '.' | '[' | '*' | '^' | '$')
            || (grep_is_extended && matches!(ch, '+' | '?' | '(' | ')' | '{' | '}' | '|'))
        {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}

/// Translates the filters and options into `git log` arguments (without the
/// leading `log` subcommand).
pub fn log_args(f: &LogFilters, o: &LogOptions) -> Result<Vec<String>, crate::error::CoreError> {
    crate::git_args::revisions(&f.branches)?;
    let mut args: Vec<String> = Vec::new();
    args.push(
        if o.sort == LogSort::Topo {
            "--topo-order"
        } else {
            "--date-order"
        }
        .to_string(),
    );
    if o.first_parent {
        args.push("--first-parent".into());
    }
    if o.no_merges == Some(true) {
        args.push("--no-merges".into());
    }
    // Pin the author dialect when there is no explicit text-search mode;
    // ambient grep.patternType could otherwise reinterpret a literal identity.
    if f.text.is_empty() && f.users.iter().any(|user| exact_author_identity(user)) {
        args.push("--basic-regexp".into());
    }
    for u in &f.users {
        args.push(format!("--author={}", author_pattern(u, f)));
    }
    if let Some(since) = f.since {
        args.push(format!("--since={since}"));
    }
    if let Some(until) = f.until {
        args.push(format!("--until={until}"));
    }
    if !f.text.is_empty() {
        args.push(format!("--grep={}", f.text));
        if !f.match_case {
            args.push("-i".into());
        }
        if f.regex {
            args.push("-E".into());
        } else {
            args.push("--fixed-strings".into());
        }
    }
    if let Some(lines) = &f.lines {
        args.push(format!("-L{},{}:{}", lines.start, lines.end, lines.path));
        args.push("-s".into());
    }
    if !f.paths.is_empty() && f.lines.is_none() {
        // Parent rewriting keeps the graph connected for path-limited history.
        if f.follow != Some(true) {
            args.push("--parents".into());
        }
        if f.follow == Some(true) && f.paths.len() == 1 {
            args.push("--follow".into());
        }
    }
    if !f.branches.is_empty() {
        args.extend(f.branches.iter().cloned());
    } else {
        args.extend(
            ["--branches", "--remotes", "--tags", "HEAD"]
                .iter()
                .map(|s| s.to_string()),
        );
    }
    args.push("--".into());
    if f.lines.is_none() {
        if f.follow == Some(true) {
            args.extend(f.paths.iter().cloned());
        } else {
            // The structure picker supplies real paths, not Git patterns.
            // "--" alone still expands [x] and interprets leading ':' as magic.
            args.extend(f.paths.iter().map(|p| format!(":(literal){p}")));
        }
    }
    Ok(args)
}

/// Filters for one repository of a multi-repository log, or `None` when the
/// repository shows nothing. Branch items that do not exist in the repository
/// are dropped (IntelliJ applies the branch filter per root). Absolute paths
/// are made relative to the repository; relative paths belong to
/// `primary_root`.
pub fn filters_for_repo(
    f: &LogFilters,
    root: &str,
    refs: &[Ref],
    primary_root: &str,
) -> Option<LogFilters> {
    if let Some(roots) = &f.roots {
        if !roots.is_empty() && !roots.iter().any(|r| r == root) {
            return None;
        }
    }
    let mut branches = f.branches.clone();
    if !branches.is_empty() {
        branches.retain(|b| branch_applies(b, refs));
        if branches.is_empty() {
            return None;
        }
    }
    let mut paths = f.paths.clone();
    if !paths.is_empty() {
        paths = relative_paths(&f.paths, root, primary_root)?;
    }
    Some(LogFilters {
        branches,
        paths,
        ..f.clone()
    })
}

/// A branch filter item applies when it is `HEAD`, a revision range
/// (`..` / `^` / `~`), a commit hash, or a ref known in the repository.
fn branch_applies(b: &str, refs: &[Ref]) -> bool {
    if crate::git_args::positional(b).is_err() {
        return false;
    }
    b == "HEAD"
        || b.contains("..")
        || b.contains('^')
        || b.contains('~')
        || is_hash(b)
        || refs.iter().any(|r| r.name == b || r.full_name == b)
}

/// Maps paths to repository-relative form; `None` when nothing remains.
fn relative_paths(paths: &[String], root: &str, primary_root: &str) -> Option<Vec<String>> {
    let norm = |p: &str| -> String {
        let s = p.replace('\\', "/");
        // Strip one trailing slash, like the reference's `/\/$/` replace.
        match s.strip_suffix('/') {
            Some(rest) => rest.to_string(),
            None => s,
        }
    };
    let root_norm = norm(root);
    let mut mapped: Vec<String> = Vec::new();
    for p in paths {
        let abs = if is_absolute(p) {
            norm(p)
        } else if root == primary_root {
            format!("{root_norm}/{p}")
        } else {
            // Relative paths belong to the primary root only.
            continue;
        };
        let rel = if abs == root_norm {
            ".".to_string()
        } else if let Some(rest) = abs.strip_prefix(&format!("{root_norm}/")) {
            rest.to_string()
        } else {
            // Outside this repository.
            continue;
        };
        mapped.push(rel);
    }
    if mapped.is_empty() {
        None
    } else {
        Some(mapped)
    }
}

/// Absolute Unix path or Windows drive path (`C:/…` / `C:\…`).
fn is_absolute(p: &str) -> bool {
    if p.starts_with('/') {
        return true;
    }
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

/// Short description used in the tab title ("Log: master").
pub fn filters_title(f: &LogFilters) -> String {
    if let Some(lines) = &f.lines {
        return format!("{}:{}-{}", basename(&lines.path), lines.start, lines.end);
    }
    if f.follow == Some(true) && f.paths.len() == 1 {
        return basename(&f.paths[0]).to_string();
    }
    if !f.branches.is_empty() {
        return f.branches.join(", ");
    }
    String::new()
}

fn basename(p: &str) -> &str {
    &p[p.rfind('/').map(|i| i + 1).unwrap_or(0)..]
}

#[cfg(test)]
mod tests {

    #[test]
    fn rejects_options_disguised_as_ranges_and_preserves_revisions() {
        let mut f = empty_filters();
        let options = opts(LogSort::Topo, false);
        for bad in ["--output=x..y", "--all", "main\n..HEAD"] {
            f.branches = vec![bad.into()];
            assert!(filters_for_repo(&f, "r", &[], "r").is_none());
            assert!(log_args(&f, &options).is_err());
        }
        for valid in ["a..b", "HEAD~1", "^ref"] {
            f.branches = vec![valid.into()];
            let filtered = filters_for_repo(&f, "r", &[], "r").unwrap();
            assert!(log_args(&filtered, &options)
                .unwrap()
                .contains(&valid.to_string()));
        }
    }

    use super::*;
    use rebased_types::{LogLineRange, RefType};

    fn opts(sort: LogSort, first_parent: bool) -> LogOptions {
        LogOptions {
            sort,
            first_parent,
            no_merges: None,
            collapse_linear: None,
        }
    }

    fn local_ref(name: &str) -> Ref {
        Ref {
            full_name: format!("refs/heads/{name}"),
            name: name.to_string(),
            ref_type: RefType::Local,
            hash: "0123456789abcdef".to_string(),
            upstream: None,
            upstream_gone: None,
            ahead: None,
            behind: None,
            remote: None,
            current: None,
            date: None,
            favorite: None,
            root: None,
        }
    }

    #[test]
    fn real_git_regex_and_follow_rename_history() {
        let dir = std::env::temp_dir().join(format!(
            "rebased-filters-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.as_path();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        std::fs::write(root.join("old.txt"), "line\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "feat: initial"]);
        git(&["mv", "old.txt", "new.txt"]);
        git(&["commit", "-q", "-m", "rename file"]);
        std::fs::write(root.join("new.txt"), "line\nmore\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "fix: updated"]);
        let mut f = empty_filters();
        f.text = "^(feat|fix):".into();
        f.regex = true;
        let args = log_args(&f, &opts(LogSort::Topo, false)).unwrap();
        let output = std::process::Command::new("git")
            .arg("log")
            .arg("--format=%s")
            .args(&args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "fix: updated\nfeat: initial\n"
        );
        f.text.clear();
        f.paths = vec!["new.txt".into()];
        f.follow = Some(true);
        let args = log_args(&f, &opts(LogSort::Topo, false)).unwrap();
        let output = std::process::Command::new("git")
            .arg("log")
            .arg("--format=%s")
            .args(&args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "fix: updated\nrename file\nfeat: initial\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn default_log_shows_all_refs_in_topological_order() {
        assert_eq!(
            log_args(&empty_filters(), &opts(LogSort::Topo, false)).unwrap(),
            vec![
                "--topo-order",
                "--branches",
                "--remotes",
                "--tags",
                "HEAD",
                "--"
            ]
        );
    }

    #[test]
    fn text_filter_is_case_insensitive_fixed_string_by_default() {
        let mut f = empty_filters();
        f.text = "fix (a".into();
        let a = log_args(&f, &opts(LogSort::Date, false)).unwrap();
        assert!(
            a.contains(&"--grep=fix (a".to_string())
                && a.contains(&"-i".to_string())
                && a.contains(&"--fixed-strings".to_string())
                && a.contains(&"--date-order".to_string())
        );
        let mut f = empty_filters();
        f.text = "fi.x".into();
        f.regex = true;
        f.match_case = true;
        let b = log_args(&f, &opts(LogSort::Topo, false)).unwrap();
        assert!(b.contains(&"-E".to_string()) && !b.contains(&"-i".to_string()));
    }

    #[test]
    fn branch_user_date_and_path_filters() {
        let mut f = empty_filters();
        f.branches = vec!["master".into()];
        f.users = vec!["bob".into()];
        f.since = Some(100);
        f.paths = vec!["src/a.ts".into()];
        let a = log_args(&f, &opts(LogSort::Topo, true)).unwrap();
        assert_eq!(
            a,
            vec![
                "--topo-order",
                "--first-parent",
                "--author=bob",
                "--since=100",
                "--parents",
                "master",
                "--",
                ":(literal)src/a.ts",
            ]
        );
        let mut f = empty_filters();
        f.users = vec!["x".into()];
        assert!(is_structure_broken(&f));
        let mut f = empty_filters();
        f.paths = vec!["x".into()];
        assert!(!is_structure_broken(&f));
    }

    #[test]
    fn file_history_follows_renames() {
        let mut f = empty_filters();
        f.paths = vec!["a.ts".into()];
        f.follow = Some(true);
        let a = log_args(&f, &opts(LogSort::Date, false)).unwrap();
        assert!(a.contains(&"--follow".to_string()) && !a.contains(&"--parents".to_string()));
        assert_eq!(a.last().map(String::as_str), Some("a.ts"));
    }

    #[test]
    fn no_merges_and_until_filters() {
        let mut f = empty_filters();
        f.until = Some(200);
        let o = LogOptions {
            sort: LogSort::Date,
            first_parent: false,
            no_merges: Some(true),
            collapse_linear: None,
        };
        let a = log_args(&f, &o).unwrap();
        assert!(a.contains(&"--no-merges".to_string()));
        assert!(a.contains(&"--until=200".to_string()));
        // `no_merges: Some(false)` is falsy in the reference.
        let o = LogOptions {
            no_merges: Some(false),
            ..o
        };
        assert!(!log_args(&f, &o)
            .unwrap()
            .contains(&"--no-merges".to_string()));
    }

    #[test]
    fn line_range_uses_dash_l() {
        let mut f = empty_filters();
        f.lines = Some(LogLineRange {
            path: "src/a.ts".into(),
            start: 3,
            end: 7,
        });
        let a = log_args(&f, &opts(LogSort::Topo, false)).unwrap();
        assert_eq!(
            a,
            vec![
                "--topo-order",
                "-L3,7:src/a.ts",
                "-s",
                "--branches",
                "--remotes",
                "--tags",
                "HEAD",
                "--",
            ]
        );
    }

    #[test]
    fn hash_filter_matches() {
        assert!(is_hash("0123abcd"));
        assert!(is_hash(&"a".repeat(40)));
        assert!(!is_hash("0123ab")); // too short
        assert!(!is_hash(&"a".repeat(41)));
        assert!(!is_hash("0123abgd"));
    }

    #[test]
    fn filters_for_repo_trims_roots() {
        let mut f = empty_filters();
        f.roots = Some(vec!["/repos/b".into()]);
        assert_eq!(filters_for_repo(&f, "/repos/a", &[], "/repos/a"), None);
        let out = filters_for_repo(&f, "/repos/b", &[], "/repos/a").unwrap();
        assert_eq!(out.roots, Some(vec!["/repos/b".to_string()]));
        // Empty roots list = all roots.
        let mut f = empty_filters();
        f.roots = Some(Vec::new());
        assert!(filters_for_repo(&f, "/repos/a", &[], "/repos/a").is_some());
    }

    #[test]
    fn filters_for_repo_drops_unknown_branches() {
        let refs = vec![local_ref("master")];
        let mut f = empty_filters();
        f.branches = vec!["master".into(), "ghost".into()];
        let out = filters_for_repo(&f, "/r", &refs, "/r").unwrap();
        assert_eq!(out.branches, vec!["master".to_string()]);
        // All unknown -> repository shows nothing.
        let mut f = empty_filters();
        f.branches = vec!["ghost".into()];
        assert_eq!(filters_for_repo(&f, "/r", &refs, "/r"), None);
        // HEAD, ranges and hashes apply without refs; full names match too.
        let mut f = empty_filters();
        f.branches = vec![
            "HEAD".into(),
            "main..dev".into(),
            "HEAD~2".into(),
            "v1^".into(),
            "0123456789abcdef".into(),
            "refs/heads/master".into(),
        ];
        let out = filters_for_repo(&f, "/r", &refs, "/r").unwrap();
        assert_eq!(out.branches.len(), 6);
    }

    #[test]
    fn filters_for_repo_maps_paths_per_root() {
        // Absolute path inside the root becomes relative.
        let mut f = empty_filters();
        f.paths = vec!["/repos/a/src/x.ts".into()];
        let out = filters_for_repo(&f, "/repos/a", &[], "/repos/a").unwrap();
        assert_eq!(out.paths, vec!["src/x.ts".to_string()]);
        // Backslashes are normalized.
        let mut f = empty_filters();
        f.paths = vec!["/repos/a\\src\\x.ts".into()];
        let out = filters_for_repo(&f, "/repos/a", &[], "/repos/a").unwrap();
        assert_eq!(out.paths, vec!["src/x.ts".to_string()]);
        // The root itself maps to ".".
        let mut f = empty_filters();
        f.paths = vec!["/repos/a/".into()];
        let out = filters_for_repo(&f, "/repos/a", &[], "/repos/a").unwrap();
        assert_eq!(out.paths, vec![".".to_string()]);
        // Relative paths belong to the primary root only.
        let mut f = empty_filters();
        f.paths = vec!["src/x.ts".into()];
        let out = filters_for_repo(&f, "/repos/a", &[], "/repos/a").unwrap();
        assert_eq!(out.paths, vec!["src/x.ts".to_string()]);
        assert_eq!(filters_for_repo(&f, "/repos/b", &[], "/repos/a"), None);
        // Absolute path outside the root is dropped; all dropped -> None.
        let mut f = empty_filters();
        f.paths = vec!["/other/x.ts".into()];
        assert_eq!(filters_for_repo(&f, "/repos/a", &[], "/repos/a"), None);
        // Mixed: only the inside one survives.
        let mut f = empty_filters();
        f.paths = vec!["/other/x.ts".into(), "/repos/a/y.ts".into()];
        let out = filters_for_repo(&f, "/repos/a", &[], "/repos/a").unwrap();
        assert_eq!(out.paths, vec!["y.ts".to_string()]);
    }

    #[test]
    fn filters_title_summarizes_the_tab() {
        let f = empty_filters();
        assert_eq!(filters_title(&f), "");
        let mut f = empty_filters();
        f.lines = Some(LogLineRange {
            path: "src/a.ts".into(),
            start: 3,
            end: 7,
        });
        assert_eq!(filters_title(&f), "a.ts:3-7");
        let mut f = empty_filters();
        f.follow = Some(true);
        f.paths = vec!["src/a.ts".into()];
        assert_eq!(filters_title(&f), "a.ts");
        let mut f = empty_filters();
        f.branches = vec!["master".into(), "dev".into()];
        assert_eq!(filters_title(&f), "master, dev");
    }
}
