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
            let author = format!("{name} <author@example.invalid>");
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
    assert_eq!(snapshot(), before);
}
