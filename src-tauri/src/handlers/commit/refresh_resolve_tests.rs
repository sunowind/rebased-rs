use super::*;
use crate::handlers::test_support::{clean_git_env, commit_all, git, git_may_fail, write, Cleanup};
use crate::test_state;
use std::fs;

// The production executor used by open_repo and the conflicts service inherits
// its process environment. Re-run only this test in a clean child, not the suite.
fn run_in_child(test: &str) -> bool {
    const CHILD: &str = "REBASED_REFRESH_RESOLVE_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let mut cleanup = Cleanup::new();
    let home = cleanup.dir("refresh-home");
    let module = module_path!().split_once("::").unwrap().1;
    let output = clean_git_env(&mut std::process::Command::new(
        std::env::current_exe().unwrap(),
    ))
    .env(CHILD, test)
    .env("HOME", &home)
    .env("TMPDIR", &home)
    .current_dir(&home)
    .args(["--exact", &format!("{module}::{test}")])
    .output()
    .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed;"),
        "{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

fn pair(cleanup: &mut Cleanup) -> [PathBuf; 2] {
    let parent = cleanup.dir("refresh-resolve").canonicalize().unwrap();
    ["A", "B"].map(|tag| {
        let dir = parent.join(tag).join("repo");
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::rename(cleanup.repo("commit-seed"), &dir).unwrap();
        dir
    })
}

fn snapshot(repo: &Path, files: &[&str]) -> (String, String, Vec<Vec<u8>>) {
    (
        git(repo, &["rev-parse", "HEAD"]),
        git(repo, &["ls-files", "--stage", "-z"]),
        files
            .iter()
            .map(|p| fs::read(repo.join(p)).unwrap())
            .collect(),
    )
}

// Same two-root typed event rows rendered in the App tests, modulo the temp directory.
fn check_rows(key: &str, mut changes: Vec<Change>, roots: &[PathBuf; 2]) {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../web/src/shell/__tests__/commitRefresh.json"
    ))
    .unwrap();
    for change in &mut changes {
        let i = roots
            .iter()
            .position(|p| p.to_str() == Some(&change.root))
            .unwrap();
        change.root = ["/A/repo", "/B/repo"][i].into();
    }
    changes.sort_by(|a, b| (&a.root, &a.path).cmp(&(&b.root, &b.path)));
    assert_eq!(json!(changes), fixture[key]);
}

async fn check_refresh(state: &AppState, key: &str, roots: &[PathBuf; 2]) {
    let mut service = state.commit.lock().await;
    service.refresh().await.unwrap();
    let view = service.build_state().await.unwrap();
    assert!(view.conflicts.is_empty() && view.unversioned.is_empty());
    check_rows(
        key,
        view.changelists
            .into_iter()
            .flat_map(|c| c.changes)
            .collect(),
        roots,
    );
}

#[tokio::test]
async fn external_changes_refresh_both_roots_without_rewriting_index_entries() {
    if run_in_child("external_changes_refresh_both_roots_without_rewriting_index_entries") {
        return;
    }
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let roots = pair(&mut cleanup);
    let [a, b] = &roots;
    for dir in [a, b] {
        write(dir, "dir/old.txt", "base\n");
        commit_all(dir, "base");
        if dir == b {
            write(b, "dir/old.txt", "staged B\n");
            git(b, &["add", "dir/old.txt"]);
        }
        write(dir, "dir/old.txt", "working copy\n");
        crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    let other = snapshot(b, &["a.txt", "dir/old.txt"]);
    check_refresh(&state, "before", &roots).await;
    write(a, "dir/old.txt", "base\n");
    write(a, "a.txt", "dirty A\n");
    write(a, "dir/added.txt", "staged A\n");
    git(a, &["add", "dir/added.txt"]);
    let files = &["a.txt", "dir/old.txt", "dir/added.txt"];
    let target = snapshot(a, files);
    check_refresh(&state, "after", &roots).await;
    assert_eq!(snapshot(a, files), target);
    assert_eq!(snapshot(b, &["a.txt", "dir/old.txt"]), other);
    assert_eq!(
        git(a, &["diff", "--cached", "--name-only"]),
        "dir/added.txt\n"
    );
    assert_eq!(git(a, &["diff", "--name-only"]), "a.txt\n");
    assert_eq!(git(b, &["show", ":dir/old.txt"]), "staged B\n");
}

#[tokio::test]
async fn resolve_session_payload_is_scoped_to_the_requested_root_and_does_not_resolve() {
    if run_in_child("resolve_session_payload_is_scoped_to_the_requested_root_and_does_not_resolve")
    {
        return;
    }
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let roots = pair(&mut cleanup);
    let paths = [["a.txt", "only-A.txt"], ["a.txt", "only-B.txt"]];
    for (dir, files) in roots.iter().zip(paths) {
        write(dir, files[1], "base\n");
        commit_all(dir, "base");
        for branch in ["incoming", "main"] {
            if branch == "incoming" {
                git(dir, &["checkout", "-qb", branch]);
            } else {
                git(dir, &["checkout", "-q", branch]);
            }
            for file in files {
                write(dir, file, &format!("{branch} {file}\n"));
            }
            commit_all(dir, branch);
        }
        git_may_fail(dir, &["merge", "incoming"]);
        assert_eq!(git(dir, &["ls-files", "-u"]).lines().count(), 6);
        crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    let both = || {
        [
            snapshot(&roots[0], &paths[0]),
            snapshot(&roots[1], &paths[1]),
        ]
    };
    let before = both();
    let view = state.commit.lock().await.build_state().await.unwrap();
    check_rows("conflicts", view.conflicts, &roots);
    assert!(view.changelists.iter().all(|list| list.changes.is_empty()));
    assert_eq!(state.active_root().as_deref(), roots[1].to_str());
    for (dir, files) in roots.iter().zip(paths) {
        let root = dir.to_str().unwrap();
        // Exercise the real session + dialog payload boundary without opening a native window.
        let (_, repo) = crate::handlers::require_repo(&state, Some(root.into())).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let props = dialog::snapshot_payload(&state, &session);
        let rows = props["rows"].as_array().unwrap();
        assert_eq!(rows.len(), files.len());
        for path in files {
            let row = rows.iter().find(|row| row["path"] == path).unwrap();
            assert_eq!(row["root"], root);
            assert_eq!(row["key"], format!("{root}\0{path}"));
            assert_eq!(row["resolved"], false);
        }
        state.conflicts.end_session(&session.session_id);
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_err());
        assert_eq!(both(), before);
    }
}
