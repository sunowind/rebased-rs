use super::model::{default_options, initial_filters};
use super::{LogService, OpenTabRequest};
use crate::commit::testutil::{test_executor, TempDir};
use crate::env::ShellEnv;
use crate::repo::RepositoryManager;
use rebased_types::log::{LogMode, LogOptions, LogSort};
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

const ISOLATED: &str = "REBASED_ISOLATED_LOG_GRAPH_FIXTURE";

// The product GitExecutor and graph stream inherit the test process environment.
// Re-enter this one test with a clean Git environment rather than changing
// global process variables (other Rust fixtures may be running concurrently).
fn enter_isolated_graph_test(test_name: &str) -> bool {
    if std::env::var_os(ISOLATED).as_deref() == Some(std::ffi::OsStr::new("1")) {
        assert!(
            std::env::vars_os().all(|(key, _)| {
                let key = key.to_string_lossy();
                !key.starts_with("GIT_")
                    || matches!(key.as_ref(), "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_NOSYSTEM")
            }),
            "unexpected inherited Git environment in the isolated graph test"
        );
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(
            std::env::var_os("GIT_CONFIG_GLOBAL").unwrap(),
            home.join("empty-gitconfig").into_os_string()
        );
        assert_eq!(std::env::var("GIT_CONFIG_NOSYSTEM").unwrap(), "1");
        return true;
    }

    let home = TempDir::new("log-graph-home");
    let config = home.path().join("empty-gitconfig");
    std::fs::write(&config, b"").unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .args(["--exact", test_name, "--nocapture"])
        .env(ISOLATED, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &config)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(test_name) && stdout.contains("1 passed"),
        "isolated graph fixture failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn git(dir: &Path, args: &[&str], second: Option<i64>) -> String {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", std::env::var_os("HOME").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            std::env::var_os("GIT_CONFIG_GLOBAL").unwrap(),
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(dir)
        .args(args);
    if let Some(second) = second {
        command
            .env(
                "GIT_COMMITTER_DATE",
                format!("{} +0000", 1_700_000_000 + second),
            )
            .env(
                "GIT_AUTHOR_DATE",
                format!("{} +0000", 1_600_000_000 + second * 2),
            );
    }
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn init_repo(root: &Path) -> std::path::PathBuf {
    let run = |args: &[&str]| git(root, args, None);
    run(&["init", "-q", "-b", "main", "--template="]);
    let own_git_dir = root.join(".git").canonicalize().unwrap();
    assert!(own_git_dir.starts_with(root));
    assert_eq!(
        Path::new(run(&["rev-parse", "--show-toplevel"]).trim())
            .canonicalize()
            .unwrap(),
        root
    );
    assert_eq!(
        Path::new(run(&["rev-parse", "--absolute-git-dir"]).trim())
            .canonicalize()
            .unwrap(),
        own_git_dir
    );
    let empty_hooks = own_git_dir.join("fixture-no-hooks");
    std::fs::create_dir(&empty_hooks).unwrap();
    run(&["config", "core.hooksPath", empty_hooks.to_str().unwrap()]);
    run(&["config", "user.name", "Graph fixture"]);
    run(&["config", "user.email", "graph@example.invalid"]);
    run(&["config", "commit.gpgSign", "false"]);
    run(&["config", "tag.gpgSign", "false"]);
    own_git_dir
}

#[tokio::test]
async fn graph_options_follow_exact_git_projections_and_keep_refs_and_checked_out_bytes() {
    if !enter_isolated_graph_test("log::graph_options_tests::graph_options_follow_exact_git_projections_and_keep_refs_and_checked_out_bytes") {
        return;
    }
    let dir = TempDir::new("log-graph-options");
    let root = dir.path().canonicalize().unwrap();
    let run = |args: &[&str]| git(&root, args, None);
    let dated = |args: &[&str], timestamp| git(&root, args, Some(timestamp));
    let own_git_dir = init_repo(&root);
    std::fs::write(root.join("fixture.txt"), "tracked baseline\n").unwrap();
    run(&["add", "fixture.txt"]);
    dated(&["commit", "-q", "-m", "base"], 0);
    run(&["switch", "-qc", "side"]);
    for i in 1..=4 {
        let title = format!("side-{i}");
        dated(&["commit", "-q", "--allow-empty", "-m", &title], i * 10);
    }
    let side = run(&["rev-parse", "HEAD"]).trim().to_string();
    run(&["tag", "side-tag"]);
    run(&["switch", "-q", "main"]);
    for i in 1..=40 {
        let title = format!("main-{i:02}");
        dated(
            &["commit", "-q", "--allow-empty", "-m", &title],
            i * 10 + 100,
        );
    }
    dated(&["merge", "-q", "--no-ff", "side", "-m", "merge"], 600);
    let merge = run(&["rev-parse", "HEAD"]).trim().to_string();

    // Keep an index/worktree different from HEAD; Log projection is read-only.
    std::fs::write(root.join("fixture.txt"), "staged but not committed\n").unwrap();
    run(&["add", "fixture.txt"]);
    std::fs::write(root.join("fixture.txt"), "independent working tree\n").unwrap();
    let snapshot = || {
        (
            run(&["show-ref", "--head"]),
            run(&["ls-files", "-s"]),
            std::fs::read(root.join("fixture.txt")).unwrap(),
        )
    };
    let before = snapshot();
    let exec = test_executor();
    let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
    let repo = manager.open(&root).await.unwrap().unwrap();
    assert_eq!(repo.root(), root);
    assert_eq!(repo.git_dir().canonicalize().unwrap(), own_git_dir);
    let service = LogService::new(
        exec,
        manager,
        None,
        "git".into(),
        ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        },
    );
    let mut filters = initial_filters();
    // Match the independent oracle's explicit traversal root, not all refs.
    filters.branches = vec!["refs/heads/main".into()];
    let init = service
        .open_tab(OpenTabRequest {
            mode: LogMode::Log,
            repo_roots: vec![root.to_string_lossy().into_owned()],
            multi: false,
            filters,
            options: default_options(),
            compare: None,
            select: None,
        })
        .await
        .unwrap();
    let tab = service.tab(&init.tab_id).unwrap();
    let order = |args: &[&str]| run(args).lines().map(str::to_owned).collect::<Vec<_>>();
    let date = order(&["rev-list", "--date-order", "refs/heads/main"]);
    let topo = order(&["rev-list", "--topo-order", "refs/heads/main"]);
    assert_ne!(date, topo, "fixture must separate date from topology");
    assert!(date.iter().position(|hash| hash == &side).unwrap() > 30);

    for (options, expected) in [
        (default_options(), date.clone()),
        (
            LogOptions {
                sort: LogSort::Topo,
                ..default_options()
            },
            topo.clone(),
        ),
        (
            LogOptions {
                first_parent: true,
                ..default_options()
            },
            order(&[
                "rev-list",
                "--date-order",
                "--first-parent",
                "refs/heads/main",
            ]),
        ),
        (
            LogOptions {
                no_merges: Some(true),
                ..default_options()
            },
            order(&["rev-list", "--date-order", "--no-merges", "refs/heads/main"]),
        ),
    ] {
        let result = tab.set_options(options).await.unwrap();
        let page = tab.rows(0, 100).await;
        assert_eq!(page.gen, result.gen);
        assert_eq!(
            page.rows
                .iter()
                .map(|row| row.h.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(page.rows.iter().all(|row| row.at != row.ct));
    }

    let expanded = LogOptions {
        sort: LogSort::Topo,
        ..default_options()
    };
    tab.set_options(expanded.clone()).await.unwrap();
    let before_collapse = tab.rows(0, 100).await;
    tab.set_options(LogOptions {
        collapse_linear: Some(true),
        ..expanded.clone()
    })
    .await
    .unwrap();
    let collapsed = tab.rows(0, 100).await;
    let subset = collapsed
        .rows
        .iter()
        .map(|row| row.h.as_str())
        .collect::<Vec<_>>();
    assert!(subset.len() < topo.len());
    assert!(subset.contains(&merge.as_str()) && subset.contains(&side.as_str()));
    assert_eq!(
        subset,
        topo.iter()
            .map(String::as_str)
            .filter(|hash| subset.contains(hash))
            .collect::<Vec<_>>()
    );
    assert!(before_collapse
        .rows
        .iter()
        .any(|row| row.s == "side-2" && !subset.contains(&row.h.as_str())));
    assert!(before_collapse
        .rows
        .iter()
        .any(|row| row.s == "main-20" && !subset.contains(&row.h.as_str())));
    for row in before_collapse
        .rows
        .iter()
        .filter(|row| !subset.contains(&row.h.as_str()))
    {
        assert!(row.refs.is_empty());
        assert_eq!(row.p.len(), 1);
        assert_eq!(
            before_collapse
                .rows
                .iter()
                .filter(|child| child.p.contains(&row.h))
                .count(),
            1
        );
    }
    tab.set_options(expanded).await.unwrap();
    assert_eq!(
        tab.rows(0, 100)
            .await
            .rows
            .iter()
            .map(|row| row.h.clone())
            .collect::<Vec<_>>(),
        topo
    );

    tab.set_options(default_options()).await.unwrap();
    service
        .set_settings(&json!({"showLongEdges":false}))
        .unwrap();
    let folded = tab.rows(0, 100).await;
    let child_stub = folded
        .rows
        .iter()
        .flat_map(|row| row.g.edges.iter())
        .find(|edge| edge.jump.as_deref() == Some(&side))
        .expect("arrow to side parent");
    let segment = child_stub.seg.unwrap();
    assert!(!folded.rows[20]
        .g
        .edges
        .iter()
        .any(|edge| edge.seg == Some(segment)));
    service
        .set_settings(&json!({"showLongEdges":true}))
        .unwrap();
    let visible = tab.rows(0, 100).await;
    assert!(visible.rows[20]
        .g
        .edges
        .iter()
        .any(|edge| edge.seg == Some(segment)));
    assert_eq!(
        visible
            .rows
            .iter()
            .map(|row| row.h.clone())
            .collect::<Vec<_>>(),
        date
    );
    assert_eq!(snapshot(), before);
}

#[tokio::test]
async fn compare_paths_keep_direction_and_other_tab_state() {
    if !enter_isolated_graph_test(
        "log::graph_options_tests::compare_paths_keep_direction_and_other_tab_state",
    ) {
        return;
    }
    let dir = TempDir::new("compare-paths");
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let commit = |path: &str, subject: &str, second: i64| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, subject).unwrap();
        git(&root, &["add", "--", path], None);
        git(&root, &["commit", "-qm", subject], Some(second));
        git(&root, &["rev-parse", "HEAD"], None).trim().to_owned()
    };
    let base = commit("base.txt", "shared", 0);
    let local_file = commit("src/shared.txt", "local source", 1);
    let local_other = commit("docs/local.txt", "local docs", 2);
    git(&root, &["checkout", "--detach", &base], None);
    let remote_file = commit("src/shared.txt", "remote source", 3);
    let remote_other = commit("docs/remote.txt", "remote docs", 4);
    git(
        &root,
        &[
            "update-ref",
            "refs/remotes/origin/main",
            remote_other.as_str(),
        ],
        None,
    );
    git(&root, &["checkout", "main"], None);
    git(&root, &["tag", "main", &base], None);
    git(&root, &["branch", "origin/main", &base], None);
    let exec = test_executor();
    let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
    manager.open(&root).await.unwrap().unwrap();
    let service = LogService::new(
        exec,
        manager,
        None,
        "git".into(),
        ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        },
    );
    let open = |reference: &str, with: &str| {
        service.open_tab(OpenTabRequest {
            mode: LogMode::Compare,
            repo_roots: vec![root.to_string_lossy().into_owned()],
            multi: false,
            filters: initial_filters(),
            options: default_options(),
            compare: Some(rebased_types::LogCompare {
                ref_name: reference.into(),
                with: with.into(),
            }),
            select: None,
        })
    };
    let local = open("refs/heads/main", "refs/remotes/origin/main")
        .await
        .unwrap();
    let remote = open("refs/remotes/origin/main", "refs/heads/main")
        .await
        .unwrap();
    let local = service.tab(&local.tab_id).unwrap();
    let remote = service.tab(&remote.tab_id).unwrap();
    let hashes = |rows: rebased_types::RowsResult| {
        assert!(rows.done && rows.error.is_none(), "{rows:?}");
        rows.rows.into_iter().map(|row| row.h).collect::<Vec<_>>()
    };
    assert_eq!(
        hashes(local.rows(0, 30).await),
        [local_other.as_str(), local_file.as_str()]
    );
    assert_eq!(
        hashes(remote.rows(0, 30).await),
        [remote_other.as_str(), remote_file.as_str()]
    );

    for path in ["src/shared.txt", "src"] {
        let mut filter = initial_filters();
        filter.paths.push(path.into());
        local.set_filters(filter).await.unwrap();
        assert_eq!(hashes(local.rows(0, 30).await), [local_file.as_str()]);
        assert_eq!(
            hashes(remote.rows(0, 30).await),
            [remote_other.as_str(), remote_file.as_str()]
        );
    }

    let mut overlap = initial_filters();
    overlap.paths.push("docs".into());
    overlap.text = "local source".into();
    local.set_filters(overlap).await.unwrap();
    assert!(hashes(local.rows(0, 30).await).is_empty());

    // A Branch chip-style request cannot replace the pinned comparison.
    let mut invalid = initial_filters();
    invalid.branches.push("origin/main".into());
    assert!(local.set_filters(invalid).await.is_err());
    assert!(hashes(local.rows(0, 30).await).is_empty());

    local.set_filters(initial_filters()).await.unwrap();
    assert_eq!(
        hashes(local.rows(0, 30).await),
        [local_other.as_str(), local_file.as_str()]
    );
    assert_eq!(
        hashes(remote.rows(0, 30).await),
        [remote_other.as_str(), remote_file.as_str()]
    );
    // A ref move after opening neither retargets a live comparison nor changes
    // the exact directional cutoff when settings/reload rebuild the model.
    git(
        &root,
        &["update-ref", "refs/remotes/origin/main", &base],
        None,
    );
    local
        .set_options(LogOptions {
            first_parent: true,
            ..default_options()
        })
        .await
        .unwrap();
    remote.refresh().await.unwrap();
    assert_eq!(
        hashes(local.rows(0, 30).await),
        [local_other.as_str(), local_file.as_str()]
    );
    assert_eq!(
        hashes(remote.rows(0, 30).await),
        [remote_other.as_str(), remote_file.as_str()]
    );
    assert_eq!(git(&root, &["rev-parse", "HEAD"], None).trim(), local_other);
    assert!(git(&root, &["status", "--porcelain"], None).is_empty());
}

/// Mirrors the FilterBar User/Paths entries with active B but log primary A.
/// Every timestamp is distinct, so an incorrect merge also fails the SHA check.
#[tokio::test]
async fn recent_users_and_paths_preserve_log_primary_and_other_filters() {
    if !enter_isolated_graph_test(
        "log::graph_options_tests::recent_users_and_paths_preserve_log_primary_and_other_filters",
    ) {
        return;
    }
    let dirs = [TempDir::new("filters-a"), TempDir::new("filters-b")];
    let roots = dirs
        .each_ref()
        .map(|dir| dir.path().canonicalize().unwrap());
    let [a, b] = &roots;
    let exec = test_executor();
    let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
    let mut commits = Vec::new();
    // Each special file and its pathspec lookalike live in different commits.
    let extras = [
        "dir/[x].txt",
        "dir/x.txt",
        if cfg!(windows) {
            "_magic.txt"
        } else {
            ":magic.txt"
        },
        "magic.txt",
    ];
    for (i, root) in roots.iter().enumerate() {
        let git_dir = init_repo(root);
        std::fs::create_dir(root.join("dir")).unwrap();
        let run = |args: &[&str]| git(root, args, None);
        for (j, (name, file)) in [
            ("Jane Doe", "shared.txt"),
            (if i == 0 { "Alpha" } else { "Beta" }, "shared.txt"),
            ("John Roe", "other.txt"),
            ("John Roe", "shared.txt"),
        ]
        .iter()
        .enumerate()
        {
            let title = format!("audit {i}/{j}");
            std::fs::write(root.join(file), &title).unwrap();
            std::fs::write(root.join(extras[j]), &title).unwrap();
            run(&["--literal-pathspecs", "add", "--", file, extras[j]]);
            let email = match (i, j) {
                (0, 0) => "jane+dev@example.invalid",
                (1, 0) => "jane+dev@exampleXinvalid",
                (_, 2 | 3) => "john@example.invalid",
                _ => "other@example.invalid",
            };
            let author = format!("{name} <{email}>");
            git(
                root,
                &["commit", "-qm", &title, "--author", &author],
                Some((10 * i + j) as i64),
            );
            commits.push((
                Some(i as u32),
                run(&["rev-parse", "HEAD"]).trim().to_owned(),
            ));
        }
        std::fs::write(root.join("shared.txt"), "staged").unwrap();
        run(&["add", "shared.txt"]);
        std::fs::write(root.join("shared.txt"), "working").unwrap();
        let repo = manager.open(root).await.unwrap().unwrap();
        assert_eq!(repo.git_dir().canonicalize().unwrap(), git_dir);
    }
    let snapshot = || {
        roots.each_ref().map(|root| {
            (
                git(root, &["show-ref", "--head"], None),
                std::fs::read(root.join(".git/index")).unwrap(),
                std::fs::read(root.join("shared.txt")).unwrap(),
                std::fs::read(root.join("other.txt")).unwrap(),
                extras.map(|name| std::fs::read(root.join(name)).unwrap()),
            )
        })
    };
    let before = snapshot();
    let service = LogService::new(
        exec,
        manager,
        None,
        "git".into(),
        ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        },
    );
    let mut f = initial_filters();
    f.branches = vec!["refs/heads/main".into()];
    f.text = "audit".into();
    f.since = Some(1_690_000_000);
    let init = service
        .open_tab(OpenTabRequest {
            mode: LogMode::Log,
            repo_roots: vec![a.to_string_lossy().into_owned()],
            multi: true,
            filters: f.clone(),
            options: default_options(),
            compare: None,
            select: None,
        })
        .await
        .unwrap();
    let tab = service.tab(&init.tab_id).unwrap();
    let primary = Path::new(&init.root);
    assert_eq!(primary, a);
    let relative = |root: &Path, path: &str| {
        let file = root.join(path);
        crate::repo::relative_to_root(primary, &file)
            .unwrap_or_else(|| file.to_string_lossy().into_owned())
    };
    let pick = |root: &Path| relative(root, "shared.txt");
    let users = ["Jane Doe".to_owned(), "John Roe".to_owned()];
    let only_b = vec![b.to_string_lossy().into_owned()];
    for (authors, paths, scope, expected) in [
        (&users[..], vec![pick(b)], vec![], vec![7, 4]),
        (&users[..], vec![pick(a)], vec![], vec![3, 0]),
        (&users[..], vec![pick(b)], only_b.clone(), vec![7, 4]),
        (&[][..], vec![pick(b)], only_b.clone(), vec![7, 5, 4]),
        (&users[..], vec![pick(b)], only_b, vec![7, 4]),
        (&users[..], vec![], vec![], vec![7, 6, 4, 3, 2, 0]),
        (&[][..], vec![relative(a, "dir")], vec![], vec![1, 0]),
        (&[][..], vec![relative(b, "dir")], vec![], vec![5, 4]),
        (
            &[][..],
            vec![relative(a, extras[0]), relative(b, extras[2])],
            vec![],
            vec![6, 0],
        ),
        (
            &[][..],
            vec![relative(a, extras[2]), relative(b, extras[0])],
            vec![],
            vec![4, 2],
        ),
    ] {
        f.users = authors.to_vec();
        f.paths = paths;
        f.roots = Some(scope);
        let result = tab.set_filters(f.clone()).await.unwrap();
        let page = tab.rows(0, 100).await;
        assert_eq!(page.gen, result.gen);
        assert_eq!(
            page.rows
                .into_iter()
                .map(|r| (r.r, r.h))
                .collect::<Vec<_>>(),
            expected
                .into_iter()
                .map(|i: usize| commits[i].clone())
                .collect::<Vec<_>>(),
            "{f:?}"
        );
    }
    let jane = "<jane+dev@example.invalid>".to_string();
    let john = "<john@example.invalid>".to_string();
    // Match the actual quick and custom UI tokens. Dot and plus are literal
    // in BRE, ERE and fixed-string text modes; the same-name alias in B
    // differs by one character that a raw regex could accidentally include.
    for (text, regex, identities, paths, scope, expected) in [
        ("", false, vec![jane.clone()], vec![], vec![], vec![0]),
        ("audit", false, vec![jane.clone()], vec![], vec![], vec![0]),
        (
            "audit [01]/[0-3]",
            true,
            vec![jane.clone()],
            vec![],
            vec![],
            vec![0],
        ),
        (
            "audit",
            false,
            vec![jane.clone(), john.clone()],
            vec![pick(a), pick(b)],
            vec![],
            vec![7, 3, 0],
        ),
        (
            "audit",
            false,
            vec![jane, john],
            vec![pick(a), pick(b)],
            vec![b.to_string_lossy().into_owned()],
            vec![7],
        ),
        (
            "audit",
            false,
            vec![],
            vec![relative(a, extras[0]), relative(b, extras[0])],
            vec![b.to_string_lossy().into_owned()],
            vec![4],
        ),
    ] {
        f.users = identities;
        f.paths = paths;
        f.roots = Some(scope);
        f.text = text.into();
        f.regex = regex;
        f.until = Some(1_700_000_013);
        let result = tab.set_filters(f.clone()).await.unwrap();
        let page = tab.rows(0, 100).await;
        assert_eq!(page.gen, result.gen);
        assert_eq!(
            page.rows
                .into_iter()
                .map(|r| (r.r, r.h))
                .collect::<Vec<_>>(),
            expected
                .into_iter()
                .map(|i| commits[i].clone())
                .collect::<Vec<_>>(),
            "{f:?}"
        );
    }
    assert_eq!(snapshot(), before);
}

#[tokio::test]
async fn cherry_highlight_uses_branch_heads_patch_ids_and_only_the_scoped_root() {
    if !enter_isolated_graph_test("log::graph_options_tests::cherry_highlight_uses_branch_heads_patch_ids_and_only_the_scoped_root") {
        return;
    }
    let dir = TempDir::new("log-graph-cherry");
    let mut repos = Vec::new();
    for (i, side) in ["A", "B"].into_iter().enumerate() {
        let root = dir.path().join(side).join("project");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let git_dir = init_repo(&root);
        let run = |args: &[&str]| git(&root, args, None);
        let commit = |file, message, second| {
            run(&["add", file]);
            git(&root, &["commit", "-q", "-m", message], Some(second));
            run(&["rev-parse", "HEAD"]).trim().to_owned()
        };
        let write = |file: &str, text: &str| std::fs::write(root.join(file), text).unwrap();
        write("base.txt", side);
        let base = commit("base.txt", "base", 0);
        run(&["switch", "-qc", "compare"]);
        write("picked.txt", &format!("{side} equivalent patch"));
        let picked = commit("picked.txt", "upstream picked", 50 + i as i64);
        write("not-picked.txt", &format!("{side} not picked"));
        let unpicked = commit("not-picked.txt", "upstream not picked", 91 + i as i64);
        run(&["switch", "-q", "main"]);
        write("picked.txt", &format!("{side} equivalent patch"));
        let current = commit("picked.txt", "same patch, different hash", 120);
        assert_ne!(picked, current);
        run(&["tag", "main", &base]);
        run(&["tag", "compare", &current]);
        let legacy = run(&[
            "rev-list",
            "--cherry-pick",
            "--right-only",
            "--no-merges",
            "main...compare",
        ]);
        assert!(
            !legacy.lines().any(|line| line == unpicked),
            "fixture must expose Git's short ref collision: {legacy}"
        );
        write("base.txt", &format!("{side} staged"));
        run(&["add", "base.txt"]);
        write("base.txt", &format!("{side} worktree"));
        let snapshot = (
            run(&["show-ref", "--head"]),
            std::fs::read(git_dir.join("index")).unwrap(),
            std::fs::read(root.join("base.txt")).unwrap(),
        );
        repos.push((root, git_dir, unpicked, snapshot));
    }
    let exec = test_executor();
    let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
    for (root, _, _, _) in &repos {
        manager.open(root).await.unwrap().unwrap();
    }
    let service = LogService::new(
        exec,
        manager,
        None,
        "git".into(),
        ShellEnv {
            path: OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        },
    );
    let roots = repos
        .iter()
        .map(|r| r.0.to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let mut filters = initial_filters();
    filters.branches = vec!["refs/heads/compare".into()];
    filters.roots = Some(vec![roots[1].clone()]);
    let init = service
        .open_tab(OpenTabRequest {
            mode: LogMode::Log,
            repo_roots: roots,
            multi: true,
            filters,
            options: default_options(),
            compare: None,
            select: None,
        })
        .await
        .unwrap();
    for branch in ["compare", "refs/heads/compare"] {
        let res = service
            .dispatch(&init.tab_id, "cherryPicked", json!({"branch": branch}))
            .await
            .unwrap();
        assert_eq!(res["nonPicked"], json!([repos[1].2]), "{res}");
    }
    let tag = service
        .dispatch(
            &init.tab_id,
            "cherryPicked",
            json!({"branch": "refs/tags/compare"}),
        )
        .await
        .unwrap();
    assert_eq!(tag["nonPicked"], json!([]));
    for (root, git_dir, _, before) in &repos {
        let after = (
            git(root, &["show-ref", "--head"], None),
            std::fs::read(git_dir.join("index")).unwrap(),
            std::fs::read(root.join("base.txt")).unwrap(),
        );
        assert_eq!(&after, before);
    }
}
