// Commit tree context menu: identical path names under two roots. A literal
// bracketed filename must never widen to its glob-matching neighbour.
use super::*;
use crate::handlers::test_support::{commit_all, git, git_may_fail, write, Cleanup};
use crate::test_state;
use rebased_core::commit::change_key;
use std::fs;

const PICK: &str = "chosen[1].txt";
const SIMILAR: &str = "chosen1.txt";
const KEEP: &str = "keep.txt";

fn conflicts(cleanup: &mut Cleanup, label: &str, rebase: bool) -> PathBuf {
    let dir = cleanup.repo(label).canonicalize().unwrap();
    for side in ["base", "incoming", "local"] {
        match side {
            "incoming" => {
                git(&dir, &["checkout", "-qb", "incoming"]);
            }
            "local" => {
                git(&dir, &["checkout", "-q", "main"]);
            }
            _ => {}
        }
        for name in [PICK, SIMILAR, KEEP] {
            write(&dir, name, &format!("{label} {side} {name}\n"));
        }
        commit_all(&dir, side);
    }
    git_may_fail(&dir, &[if rebase { "rebase" } else { "merge" }, "incoming"]);
    assert_eq!(git(&dir, &["ls-files", "-u"]).lines().count(), 9);
    write(&dir, "a.txt", "unrelated indexed\n");
    git(&dir, &["add", "a.txt"]);
    write(&dir, "a.txt", "unrelated local\n");
    dir
}

async fn pair(cleanup: &mut Cleanup, state: &AppState, rebase: bool) -> (PathBuf, PathBuf) {
    let a = conflicts(cleanup, "selection-a", rebase);
    let b = conflicts(cleanup, "selection-b", false);
    for dir in [&a, &b] {
        crate::handlers::app::open_repo(state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(state.active_root().unwrap(), b.to_str().unwrap());
    (a, b)
}

fn key(dir: &Path, path: &str) -> String {
    change_key(dir.to_str().unwrap(), path)
}

fn snapshot(dir: &Path, include_pick: bool) -> (String, String, Vec<Vec<u8>>) {
    let mut paths = vec![SIMILAR, KEEP, "a.txt"];
    if include_pick {
        paths.push(PICK);
    }
    let mut args = vec!["--literal-pathspecs", "ls-files", "--stage", "--"];
    args.extend(&paths);
    (
        git(dir, &["rev-parse", "HEAD"]),
        git(dir, &args),
        paths
            .iter()
            .map(|p| fs::read(dir.join(p)).unwrap())
            .collect(),
    )
}

fn resolve(dir: &Path, path: &str) {
    write(dir, path, &format!("resolved {path}\n"));
    git(dir, &["--literal-pathspecs", "add", "--", path]);
}

#[tokio::test]
async fn merge_session_and_accept_use_exact_keys_and_logical_sides() {
    for (rebase, yours) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut cleanup = Cleanup::new();
        let state = test_state();
        let (a, b) = pair(&mut cleanup, &state, rebase).await;
        let untouched = (snapshot(&a, false), snapshot(&b, true));
        let original = snapshot(&a, true);
        assert!(
            start_context_merge(&state, &json!({"key": format!("\0{PICK}")}))
                .await
                .is_err()
        );
        let (session, root, path) = start_context_merge(&state, &json!({"key": key(&a,PICK)}))
            .await
            .unwrap();
        assert_eq!(root, a.to_str().unwrap());
        assert_eq!(path, PICK);
        let init = state
            .conflicts
            .open_file_merge(&session, &path)
            .await
            .unwrap();
        assert_eq!(init.path, PICK);
        assert_eq!(init.left, format!("selection-a local {PICK}\n"));
        assert_eq!(init.right, format!("selection-a incoming {PICK}\n"));
        state.conflicts.end_session(&session);
        assert_eq!(snapshot(&a, true), original);

        let stage = if yours != rebase { 2 } else { 3 };
        let expected = git(&a, &["show", &format!(":{stage}:{PICK}")]);
        assert_eq!(expected, if yours { init.left } else { init.right });
        let method = if yours { "acceptYours" } else { "acceptTheirs" };
        conflict_action(&state, method, &json!({"keys":[key(&a,PICK)]}))
            .await
            .unwrap();
        assert_eq!(fs::read(a.join(PICK)).unwrap(), expected.as_bytes());
        assert_eq!(git(&a, &["show", &format!(":{PICK}")]), expected);
        assert_eq!((snapshot(&a, false), snapshot(&b, true)), untouched);
    }
}

#[tokio::test]
async fn stale_accept_rejects_the_whole_selection_before_overwriting_current_edits() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    resolve(&a, PICK);
    write(&a, PICK, "unsaved local edit after resolving\n");
    let before = (snapshot(&a, true), snapshot(&b, true));
    assert!(start_context_merge(&state, &json!({"key":key(&a,PICK)}))
        .await
        .is_err());
    for keys in [
        vec![],
        vec![key(&a, KEEP), key(&b, PICK)],
        vec![key(&a, KEEP), key(&a, PICK)],
    ] {
        assert!(
            conflict_action(&state, "acceptYours", &json!({"keys":keys}))
                .await
                .is_err()
        );
        assert_eq!((snapshot(&a, true), snapshot(&b, true)), before);
    }
}

#[tokio::test]
async fn revert_resolved_rebuilds_only_the_chosen_three_stages() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    let stages = git(&a, &["--literal-pathspecs", "ls-files", "-u", "--", PICK]);
    for dir in [&a, &b] {
        resolve(dir, PICK);
        resolve(dir, SIMILAR);
    }
    write(&a, SIMILAR, "unselected unstaged edit\n");
    let before = (snapshot(&a, true), snapshot(&b, true));
    for keys in [
        vec![],
        vec![key(&a, PICK), key(&b, PICK)],
        vec![key(&a, PICK), key(&a, SIMILAR)],
    ] {
        assert!(
            conflict_action(&state, "revertResolved", &json!({"keys":keys}))
                .await
                .is_err()
        );
        assert_eq!((snapshot(&a, true), snapshot(&b, true)), before);
    }
    let untouched = (snapshot(&a, false), snapshot(&b, true));
    let result = conflict_action(&state, "revertResolved", &json!({"keys":[key(&a,PICK)]}))
        .await
        .unwrap();
    assert_eq!(result, json!({"reverted":1}));
    assert_eq!(
        git(&a, &["--literal-pathspecs", "ls-files", "-u", "--", PICK]),
        stages
    );
    assert!(fs::read_to_string(a.join(PICK))
        .unwrap()
        .contains("<<<<<<<"));
    assert_eq!((snapshot(&a, false), snapshot(&b, true)), untouched);
}

#[tokio::test]
async fn rollback_restores_only_the_chosen_tracked_file_during_merge() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    resolve(&a, PICK);
    resolve(&a, SIMILAR);
    write(&a, SIMILAR, "unselected unstaged edit\n");
    let before = (snapshot(&a, true), snapshot(&b, true));
    let mut service = state.commit.lock().await;
    let view = service.build_state().await.unwrap();
    let allowed = [key(&a, PICK)];
    let props = rollback_props(&view, &allowed).unwrap();
    assert_eq!(props["selected"], json!(allowed));
    assert_eq!(props["files"].as_array().unwrap().len(), 1);
    assert_eq!(props["files"][0]["root"], json!(a));
    assert_eq!(props["files"][0]["path"], PICK);
    for keys in [vec![], vec![key(&a, SIMILAR)], vec![key(&b, PICK)]] {
        assert!(rollback_selection(&allowed, &json!({"keys":keys})).is_err());
    }
    assert_eq!((snapshot(&a, true), snapshot(&b, true)), before);
    let untouched = (snapshot(&a, false), snapshot(&b, true));
    let selected = rollback_selection(&allowed, &json!({"keys":allowed})).unwrap();
    service.rollback(&selected, false).await.unwrap();
    let expected = git(&a, &["show", &format!("HEAD:{PICK}")]);
    assert_eq!(fs::read(a.join(PICK)).unwrap(), expected.as_bytes());
    assert_eq!(git(&a, &["show", &format!(":{PICK}")]), expected);
    assert_eq!((snapshot(&a, false), snapshot(&b, true)), untouched);
}

#[tokio::test]
async fn rollback_rejects_a_file_replaced_by_a_directory_before_touching_any_path() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let dir = cleanup.repo("rollback-prefix").canonicalize().unwrap();
    write(&dir, "other.txt", "original\n");
    commit_all(&dir, "other");
    write(&dir, "other.txt", "unsaved\n");
    fs::remove_file(dir.join("a.txt")).unwrap();
    write(&dir, "a.txt/child", "staged child\n");
    git(&dir, &["add", "-A", "--", "a.txt"]);
    write(&dir, "a.txt/child", "newer child\n");
    crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
        .await
        .unwrap();
    let keys = [key(&dir, "other.txt"), key(&dir, "a.txt")];
    let index = git(&dir, &["ls-files", "--stage"]);
    let mut service = state.commit.lock().await;
    assert!(service.rollback(&keys, false).await.is_err());
    assert_eq!(fs::read(dir.join("a.txt/child")).unwrap(), b"newer child\n");
    // Even with the working directory gone the index still contains the unselected child.
    fs::rename(dir.join("a.txt"), dir.join("moved")).unwrap();
    assert!(service.rollback(&keys, false).await.is_err());
    assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
    assert_eq!(fs::read(dir.join("other.txt")).unwrap(), b"unsaved\n");
}

#[tokio::test]
async fn rollback_rejects_a_reoccupied_rename_source_and_mixed_roots() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let dir = cleanup.repo("rollback-rename").canonicalize().unwrap();
    let other = cleanup.repo("rollback-other").canonicalize().unwrap();
    git(&dir, &["mv", "a.txt", "renamed.txt"]);
    write(&dir, "a.txt", "not part of the rename\n");
    write(&other, "a.txt", "other local edit\n");
    for path in [&dir, &other] {
        crate::handlers::app::open_repo(&state, path.to_str().unwrap())
            .await
            .unwrap();
    }
    let index = git(&dir, &["ls-files", "--stage"]);
    let mut service = state.commit.lock().await;
    let picked = key(&dir, "renamed.txt");
    for keys in [vec![key(&other, "a.txt"), picked.clone()], vec![picked]] {
        assert!(service.rollback(&keys, true).await.is_err());
    }
    assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
    assert_eq!(
        fs::read(dir.join("a.txt")).unwrap(),
        b"not part of the rename\n"
    );
    assert_eq!(fs::read(dir.join("renamed.txt")).unwrap(), b"hello\n");
    assert_eq!(
        fs::read(other.join("a.txt")).unwrap(),
        b"other local edit\n"
    );
}
