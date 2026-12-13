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

fn conflicts(cleanup: &mut Cleanup, label: &str, rebase: bool, binary: bool) -> PathBuf {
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
            let prefix = if binary { "\0" } else { "" };
            write(&dir, name, &format!("{prefix}{label} {side} {name}\n"));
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
    let a = conflicts(cleanup, "selection-a", rebase, false);
    let b = conflicts(cleanup, "selection-b", false, false);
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

fn operation(dir: &Path) -> String {
    git(dir, &["rev-parse", "HEAD", "MERGE_HEAD"])
}

#[tokio::test]
async fn conflict_menu_accepts_choose_both_paths_but_only_commit_stages_them() {
    for from_dialog in [true, false] {
        for yours in [true, false] {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let (a, b) = pair(&mut cleanup, &state, false).await;
            let before = (operation(&a), operation(&b), snapshot(&b, true));
            let untouched = |dir: &Path| {
                (
                    git(
                        dir,
                        &[
                            "--literal-pathspecs",
                            "ls-files",
                            "--stage",
                            "--",
                            SIMILAR,
                            "a.txt",
                        ],
                    ),
                    fs::read(dir.join(SIMILAR)).unwrap(),
                    fs::read(dir.join("a.txt")).unwrap(),
                )
            };
            let sibling = untouched(&a);
            let index = git(&a, &["ls-files", "--stage"]);
            let stage = if yours { 2 } else { 3 };
            let selected =
                [PICK, KEEP].map(|path| (path, git(&a, &["show", &format!(":{stage}:{path}")])));
            let keys = [key(&a, PICK), key(&a, KEEP)];
            if from_dialog {
                let repo = state.repos.get(a.to_str().unwrap()).unwrap();
                let session = state.conflicts.start_session(&repo, None).await.unwrap();
                dialog::accept_conflict_rows(
                    &state,
                    &session.session_id,
                    &json!({"keys":keys, "yours":yours}),
                )
                .await
                .unwrap();
                let result = state
                    .conflicts
                    .session_snapshot(&session.session_id)
                    .await
                    .unwrap();
                assert_eq!(result.rows.len(), 3);
                for row in result.rows {
                    assert_eq!(row.resolved, row.path != SIMILAR);
                }
                assert!(!result.can_finish);
                assert_eq!(git(&a, &["ls-files", "--stage"]), index);
            } else {
                let method = if yours { "acceptYours" } else { "acceptTheirs" };
                conflict_action(&state, method, &json!({"keys":keys}))
                    .await
                    .unwrap();
                assert_eq!(git(&a, &["ls-files", "-u"]).lines().count(), 3);
            }
            for (path, expected) in selected {
                assert_eq!(fs::read(a.join(path)).unwrap(), expected.as_bytes());
                if !from_dialog {
                    assert_eq!(git(&a, &["show", &format!(":{path}")]), expected);
                }
            }
            assert_eq!(untouched(&a), sibling);
            assert_eq!((operation(&a), operation(&b), snapshot(&b, true)), before);
        }
    }
}

#[tokio::test]
async fn conflict_menu_rejects_mixed_root_or_stale_selection_before_any_accept() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let session = state.conflicts.start_session(&repo, None).await.unwrap();
    resolve(&a, KEEP);
    let before = (
        snapshot(&a, true),
        snapshot(&b, true),
        operation(&a),
        operation(&b),
    );
    for invalid in [
        key(&b, PICK),
        key(&a, KEEP),
        key(&a, PICK),
        "invalid".to_string(),
    ] {
        let result = dialog::accept_conflict_rows(
            &state,
            &session.session_id,
            &json!({"keys":[key(&a,PICK),invalid],"yours":true}),
        )
        .await;
        assert_eq!(
            (
                snapshot(&a, true),
                snapshot(&b, true),
                operation(&a),
                operation(&b)
            ),
            before
        );
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn conflict_menu_binary_accept_uses_literal_paths_even_for_staging() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = conflicts(&mut cleanup, "selection-binary", false, true);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let session = state.conflicts.start_session(&repo, None).await.unwrap();
    let before = (snapshot(&a, false), operation(&a));
    dialog::accept_conflict_rows(
        &state,
        &session.session_id,
        &json!({"keys":[key(&a,PICK)],"yours":false}),
    )
    .await
    .unwrap();
    assert_eq!((snapshot(&a, false), operation(&a)), before);
    assert_eq!(
        fs::read(a.join(PICK)).unwrap(),
        format!("\0selection-binary incoming {PICK}\n").as_bytes()
    );
    assert_eq!(
        git(&a, &["show", &format!(":{PICK}")]),
        format!("\0selection-binary incoming {PICK}\n")
    );
    write(&a, KEEP, "\0external binary edits\n");
    let before = snapshot(&a, true);
    let result = dialog::accept_conflict_rows(
        &state,
        &session.session_id,
        &json!({"keys":[key(&a,SIMILAR),key(&a,KEEP)],"yours":false}),
    )
    .await;
    assert_eq!(snapshot(&a, true), before);
    assert!(result.is_err());
}

#[tokio::test]
async fn conflict_menu_checks_all_worktree_results_before_accepting_text() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let session = state.conflicts.start_session(&repo, None).await.unwrap();
    write(&a, KEEP, "manual work since dialog opened\n");
    let before = (snapshot(&a, true), snapshot(&b, true), operation(&a));
    let result = dialog::accept_conflict_rows(
        &state,
        &session.session_id,
        &json!({"keys":[key(&a,PICK),key(&a,KEEP)],"yours":false}),
    )
    .await;
    assert_eq!(
        (snapshot(&a, true), snapshot(&b, true), operation(&a)),
        before
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn conflict_menu_close_leaves_the_merge_and_other_dialog_untouched() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state, false).await;
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let session = state.conflicts.start_session(&repo, None).await.unwrap();
    let before = (
        snapshot(&a, true),
        snapshot(&b, true),
        operation(&a),
        operation(&b),
    );
    let (other, _parent_rx) = state.dialogs.open("commit.conflicts", None);
    let (id, outcome) = state.dialogs.open("commit.conflicts", None);
    assert_eq!(
        dialog::call_core(&state, &id, "close", Value::Null)
            .await
            .unwrap(),
        dialog::DialogCall::Resolved
    );
    assert!(outcome.await.unwrap().is_none());
    assert!(state.dialogs.is_pending(&other));
    assert!(!state.dialogs.is_pending(&id));
    dialog::end_conflict_dialog(&state, &session.session_id);
    assert!(state
        .conflicts
        .session_snapshot(&session.session_id)
        .await
        .is_err());
    assert_eq!(
        (
            snapshot(&a, true),
            snapshot(&b, true),
            operation(&a),
            operation(&b)
        ),
        before
    );
}

#[tokio::test]
async fn conflict_menu_rejects_an_open_merge_editor_even_from_another_session() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, _) = pair(&mut cleanup, &state, false).await;
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let session = state.conflicts.start_session(&repo, None).await.unwrap();
    let before = snapshot(&a, true);
    state.merge_windows.lock().unwrap().insert(
        "other",
        "standalone",
        a.to_str().unwrap(),
        KEEP,
        None,
        true,
    );
    let result = dialog::accept_conflict_rows(
        &state,
        &session.session_id,
        &json!({"keys":[key(&a,PICK),key(&a,KEEP)],"yours":false}),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(snapshot(&a, true), before);
}

#[tokio::test]
async fn conflict_menu_cannot_overwrite_a_recovered_manual_result() {
    use rebased_types::{MergeFinish, MergeResult};
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, _) = pair(&mut cleanup, &state, false).await;
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let id = state
        .conflicts
        .start_session(&repo, None)
        .await
        .unwrap()
        .session_id;
    let mut draft = state
        .conflicts
        .open_file_merge(&id, KEEP)
        .await
        .unwrap()
        .progress
        .unwrap();
    draft.lines[0] = "manual change retained".into();
    state
        .conflicts
        .save_file_progress(
            &id,
            KEEP,
            MergeFinish {
                result: MergeResult::Cancel,
                lines: draft.lines,
                states: draft.states,
                content_modified: true,
            },
        )
        .await
        .unwrap();
    state.conflicts.end_session(&id);
    let fresh = state.conflicts.start_session(&repo, None).await.unwrap();
    let before = snapshot(&a, true);
    let result = dialog::accept_conflict_rows(
        &state,
        &fresh.session_id,
        &json!({"keys":[key(&a,PICK),key(&a,KEEP)],"yours":false}),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(snapshot(&a, true), before);
    assert_eq!(
        fs::read_to_string(a.join(KEEP)).unwrap(),
        "manual change retained\n"
    );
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

// A literal bracketed path includes a word merge and a hard conflict.
// Its lookalike is entirely simple; keep.txt is entirely hard.
fn mixed_conflicts(cleanup: &mut Cleanup) -> PathBuf {
    let a = cleanup.repo("mixed").canonicalize().unwrap();
    for (side, size) in [
        ("base", "10 x 20"),
        ("incoming", "10 x 40"),
        ("local", "30 x 20"),
    ] {
        if side == "incoming" {
            git(&a, &["checkout", "-qb", "incoming"]);
        }
        if side == "local" {
            git(&a, &["checkout", "-q", "main"]);
        }
        write(&a, PICK, &format!("size = {size}\nanchor\n{side}\n"));
        write(&a, SIMILAR, &format!("size = {size}\n"));
        write(&a, KEEP, &format!("{side}\n"));
        commit_all(&a, side);
    }
    git_may_fail(&a, &["merge", "incoming"]);
    assert_eq!(git(&a, &["ls-files", "-u"]).lines().count(), 9);
    a
}

#[tokio::test]
async fn conflict_resolution_reverts_only_the_selected_partial_and_reopens_the_original() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = mixed_conflicts(&mut cleanup);
    let b = conflicts(&mut cleanup, "untouched", false, false);
    write(&a, "a.txt", "staged neighbor\n");
    git(&a, &["add", "a.txt"]);
    write(&a, "a.txt", "local neighbor\n");
    for dir in [&a, &b] {
        crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let svc = &state.conflicts;
    let id = svc.start_session(&repo, None).await.unwrap().session_id;
    let original = fs::read(a.join(PICK)).unwrap();
    let unchanged = || {
        (
            operation(&a),
            git(&a, &["ls-files", "--stage"]),
            fs::read(a.join(KEEP)).unwrap(),
            fs::read(a.join("a.txt")).unwrap(),
            snapshot(&b, true),
            operation(&b),
        )
    };
    let before = unchanged();
    dialog::resolve_simple_rows(&state, &id).await.unwrap();
    let rows = svc.session_snapshot(&id).await.unwrap();
    let row = |path: &str| rows.rows.iter().find(|r| r.path == path).unwrap();
    assert_eq!(row(PICK).badge, Some((1, 2)));
    assert_eq!(row(SIMILAR).badge, Some((1, 1)));
    assert!(!row(SIMILAR).reviewed && row(SIMILAR).resolved);
    assert_eq!(row(KEEP).badge, Some((0, 1)));
    assert!(!rows.can_finish && !rows.all_resolved_and_reviewed);
    assert_eq!(
        fs::read(a.join(PICK)).unwrap(),
        b"size = 30 x 40\nanchor\nbase\n"
    );
    assert_eq!(fs::read(a.join(SIMILAR)).unwrap(), b"size = 30 x 40\n");
    assert_eq!(unchanged(), before);
    assert!(dialog::revert_conflict_rows(
        &state,
        &id,
        &json!({"keys":[key(&a,PICK),key(&b,SIMILAR)]})
    )
    .await
    .is_err());
    assert_eq!(
        fs::read(a.join(PICK)).unwrap(),
        b"size = 30 x 40\nanchor\nbase\n"
    );
    dialog::revert_conflict_rows(&state, &id, &json!({"keys":[key(&a,PICK)]}))
        .await
        .unwrap();
    assert_eq!(fs::read(a.join(SIMILAR)).unwrap(), b"size = 30 x 40\n");
    assert_eq!(fs::read(a.join(PICK)).unwrap(), original);
    assert_eq!(unchanged(), before);
    let reopened = svc
        .open_file_merge(&id, PICK)
        .await
        .unwrap()
        .progress
        .unwrap();
    assert!(reopened
        .states
        .iter()
        .all(|s| !s.resolved_left && !s.resolved_right));
    assert_eq!(unchanged(), before);
}

#[tokio::test]
async fn conflict_resolution_rejects_a_late_external_edit_before_forgetting_either_draft() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = mixed_conflicts(&mut cleanup);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let svc = &state.conflicts;
    let id = svc.start_session(&repo, None).await.unwrap().session_id;
    dialog::resolve_simple_rows(&state, &id).await.unwrap();
    let draft = fs::read(a.join(PICK)).unwrap();
    write(&a, PICK, "external\n");
    let before = snapshot(&a, true);
    assert!(dialog::revert_conflict_rows(
        &state,
        &id,
        &json!({"keys":[key(&a,SIMILAR),key(&a,PICK)]})
    )
    .await
    .is_err());
    assert_eq!(snapshot(&a, true), before);
    fs::write(a.join(PICK), draft).unwrap();
    svc.end_session(&id);
    let fresh = svc.start_session(&repo, None).await.unwrap();
    for (name, resolved) in [(PICK, false), (SIMILAR, true)] {
        let progress = svc
            .open_file_merge(&fresh.session_id, name)
            .await
            .unwrap()
            .progress
            .unwrap();
        assert!(progress.states[0].resolved_left && progress.states[0].resolved_right);
        assert_eq!(
            progress
                .states
                .iter()
                .all(|s| s.resolved_left && s.resolved_right),
            resolved
        );
    }
}

#[tokio::test]
async fn conflict_resolution_does_not_reuse_auto_choices_in_the_next_merge() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = mixed_conflicts(&mut cleanup);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let svc = &state.conflicts;
    let id = svc.start_session(&repo, None).await.unwrap().session_id;
    git(&a, &["merge", "--abort"]);
    git(&a, &["checkout", "-qb", "second", "incoming"]);
    write(&a, SIMILAR, "size = 10 x 90\n");
    commit_all(&a, "next");
    git(&a, &["checkout", "-q", "main"]);
    git_may_fail(&a, &["merge", "second"]);
    let before = snapshot(&a, true);
    assert!(dialog::resolve_simple_rows(&state, &id).await.is_err());
    assert_eq!(snapshot(&a, true), before);
}

// Test the actual dialog outcome, not just the lower-level staging call.
#[tokio::test]
async fn conflict_finish_closes_only_after_a_successful_merge_and_preserves_staged_results_on_refusal(
) {
    for refuse in [true, false] {
        let mut cleanup = Cleanup::new();
        let state = test_state();
        let a = mixed_conflicts(&mut cleanup);
        let b = conflicts(&mut cleanup, "finish-other", false, false);
        write(&a, "included.txt", "already staged at open\n");
        git(&a, &["add", "included.txt"]);
        for dir in [&a, &b] {
            crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
                .await
                .unwrap();
        }
        let other = (operation(&b), snapshot(&b, true));
        let heads = operation(&a);
        let repo = state.repos.get(a.to_str().unwrap()).unwrap();
        let id = state
            .conflicts
            .start_session(&repo, None)
            .await
            .unwrap()
            .session_id;
        write(&a, "a.txt", "unrelated working copy\n");
        dialog::accept_conflict_rows(
            &state,
            &id,
            &json!({
                "keys":[key(&a,PICK),key(&a,SIMILAR),key(&a,KEEP)],"yours":false
            }),
        )
        .await
        .unwrap();
        assert!(
            state
                .conflicts
                .session_snapshot(&id)
                .await
                .unwrap()
                .all_resolved_and_reviewed
        );
        if refuse {
            // Deterministic Git refusal without a hook or external tool.
            git(&a, &["config", "commit.cleanup", "invalid-test-mode"]);
        }
        let result = dialog::finish_conflict_rows(&state, &id).await;
        if refuse {
            let err = result.unwrap_err();
            assert!(err.message.contains("staged"), "{}", err.message);
            assert_eq!(operation(&a), heads);
            assert!(state.conflicts.session_snapshot(&id).await.is_ok());
        } else {
            assert_eq!(
                result.unwrap(),
                crate::dialog_host::DialogStep::ResolveCancel
            );
            assert_eq!(git(&a, &["rev-parse", "HEAD^1", "HEAD^2"]), heads);
            assert!(!a.join(".git/MERGE_HEAD").exists());
            assert_eq!(git(&a, &["show", "HEAD:a.txt"]), "hello\n");
            assert_eq!(
                git(&a, &["show", "HEAD:included.txt"]),
                "already staged at open\n"
            );
        }
        for p in [PICK, SIMILAR, KEEP] {
            let expected = git(&a, &["show", &format!("incoming:{p}")]);
            assert_eq!(git(&a, &["show", &format!(":{p}")]), expected);
            assert_eq!(fs::read(a.join(p)).unwrap(), expected.as_bytes());
        }
        assert_eq!(git(&a, &["ls-files", "-u"]), "");
        assert_eq!(
            fs::read(a.join("a.txt")).unwrap(),
            b"unrelated working copy\n"
        );
        assert_eq!((operation(&b), snapshot(&b, true)), other);
    }
}

#[tokio::test]
async fn conflict_finish_rejects_partial_results_without_discarding_unreviewed_work() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = mixed_conflicts(&mut cleanup);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let id = state
        .conflicts
        .start_session(&repo, None)
        .await
        .unwrap()
        .session_id;
    dialog::resolve_simple_rows(&state, &id).await.unwrap();
    let before = (snapshot(&a, true), operation(&a));
    assert!(dialog::finish_conflict_rows(&state, &id).await.is_err());
    assert_eq!((snapshot(&a, true), operation(&a)), before);
}

#[tokio::test]
async fn conflict_finish_reports_the_next_rebase_stop_and_never_reuses_the_first_resolution() {
    use rebased_types::{MergeFinish, MergeResult};
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = cleanup.repo("rebase-next").canonicalize().unwrap();
    git(&a, &["checkout", "-qb", "feature"]);
    for step in ["one", "two"] {
        write(&a, "a.txt", &format!("{step}\n"));
        commit_all(&a, step);
    }
    git(&a, &["checkout", "-q", "main"]);
    write(&a, "a.txt", "upstream\n");
    commit_all(&a, "upstream");
    git(&a, &["checkout", "-q", "feature"]);
    git_may_fail(&a, &["rebase", "main"]);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let svc = &state.conflicts;
    let id = svc.start_session(&repo, None).await.unwrap().session_id;
    let mut progress = svc
        .open_file_merge(&id, "a.txt")
        .await
        .unwrap()
        .progress
        .unwrap();
    progress.lines[0] = "my first result".into();
    progress.states[0].resolved_left = true;
    progress.states[0].resolved_right = true;
    svc.save_file_progress(
        &id,
        "a.txt",
        MergeFinish {
            result: MergeResult::Resolved,
            lines: progress.lines,
            states: progress.states,
            content_modified: true,
        },
    )
    .await
    .unwrap();
    assert!(svc.session_snapshot(&id).await.unwrap().can_finish);
    let err = dialog::finish_conflict_rows(&state, &id).await.unwrap_err();
    assert!(err.message.contains("next conflict"), "{}", err.message);
    assert_eq!(git(&a, &["show", "HEAD:a.txt"]), "my first result\n");
    assert_eq!(git(&a, &["show", "REBASE_HEAD:a.txt"]), "two\n");
    let snapshot = || {
        (
            git(&a, &["ls-files", "--stage"]),
            fs::read(a.join("a.txt")).unwrap(),
            git(&a, &["rev-parse", "HEAD", "REBASE_HEAD"]),
        )
    };
    let before = snapshot();
    assert_eq!(before.0.lines().count(), 3);
    assert!(dialog::finish_conflict_rows(&state, &id).await.is_err());
    assert_eq!(snapshot(), before);
}

#[tokio::test]
async fn conflict_finish_detects_unrelated_new_and_replaced_index_bytes_before_staging() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = mixed_conflicts(&mut cleanup);
    write(&a, "a.txt", "original staged\n");
    git(&a, &["add", "a.txt"]);
    crate::handlers::app::open_repo(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let repo = state.repos.get(a.to_str().unwrap()).unwrap();
    let id = state
        .conflicts
        .start_session(&repo, None)
        .await
        .unwrap()
        .session_id;
    dialog::accept_conflict_rows(
        &state,
        &id,
        &json!({"keys":[key(&a,PICK),key(&a,SIMILAR),key(&a,KEEP)],"yours":false}),
    )
    .await
    .unwrap();
    for path in ["a.txt", "added.txt"] {
        write(&a, path, "late staged\n");
        git(&a, &["add", path]);
        write(&a, path, "unstaged neighbor\n");
        let before = (snapshot(&a, true), operation(&a));
        let err = dialog::finish_conflict_rows(&state, &id).await.unwrap_err();
        assert!(
            err.message.contains("staged") && err.message.contains("reopen"),
            "{}",
            err.message
        );
        assert_eq!((snapshot(&a, true), operation(&a)), before);
        assert_eq!(git(&a, &["show", &format!(":{path}")]), "late staged\n");
        assert_eq!(fs::read(a.join(path)).unwrap(), b"unstaged neighbor\n");
        if path == "a.txt" {
            write(&a, path, "original staged\n");
            git(&a, &["add", path]);
        }
    }
}

// D-C07/D-C08: each inline action has one key, unlike a multi-row context accept.
// D-C18.2 uses the same unsupported files before either choice is made.
#[tokio::test]
async fn inline_sides_stage_binary_and_delete_only_the_selected_path() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::selection_tests::inline_sides_stage_binary_and_delete_only_the_selected_path",
    ) {
        return;
    }
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let a = cleanup.repo("inline").canonicalize().unwrap();
    for side in ["base", "incoming", "local"] {
        if side == "incoming" {
            git(&a, &["checkout", "-qb", "incoming"]);
            fs::remove_file(a.join(PICK)).unwrap();
        } else {
            if side == "local" {
                git(&a, &["checkout", "-q", "main"]);
            }
            write(&a, PICK, &format!("delete conflict: {side}\n"));
        }
        write(&a, KEEP, &format!("\0binary {side}\n"));
        write(&a, SIMILAR, &format!("neighbor {side}\n"));
        commit_all(&a, side);
    }
    git_may_fail(&a, &["merge", "incoming"]);
    assert_eq!(git(&a, &["ls-files", "-u"]).lines().count(), 8);
    let b = conflicts(&mut cleanup, "inline-other", false, false);
    for dir in [&a, &b] {
        crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(state.active_root().unwrap(), b.to_str().unwrap());
    let unaffected = || {
        (
            operation(&a),
            operation(&b),
            snapshot(&b, true),
            git(&a, &["ls-files", "--stage", "--", SIMILAR, "a.txt"]),
            fs::read(a.join(SIMILAR)).unwrap(),
            fs::read(a.join("a.txt")).unwrap(),
        )
    };
    let before = unaffected();
    let original = snapshot(&a, true);
    for path in [KEEP, PICK] {
        let (session, root, file) = start_context_merge(&state, &json!({"key":key(&a,path)}))
            .await
            .unwrap();
        assert_eq!(root, a.to_str().unwrap());
        assert_eq!(file, path);
        let error = state
            .conflicts
            .validate_manual_merge_file(&session, &file)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(path) && error.contains("accept a side instead"),
            "{error}"
        );
        state.conflicts.end_session(&session);
        assert_eq!(snapshot(&a, true), original);
    }
    let (id, payload) = dialog::prepare_conflicts_dialog(&state, a.to_str().unwrap())
        .await
        .unwrap();
    let row = |path| {
        payload["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == path)
            .unwrap()
    };
    assert_eq!(row(KEEP)["kind"], "binary");
    assert_eq!(row(PICK)["kind"], "deletedModified");
    assert_eq!(row(PICK)["theirs"], "deleted");
    let ours = git(&a, &["show", &format!(":2:{KEEP}")]);
    assert_eq!(ours, "\0binary local\n");
    let deletion = git(
        &a,
        &["--literal-pathspecs", "ls-files", "--stage", "--", PICK],
    );
    assert_eq!(deletion.lines().count(), 2);
    for (path, yours) in [(KEEP, true), (PICK, false)] {
        dialog::accept_conflict_rows(
            &state,
            &id,
            &json!({"keys":[row(path)["key"]],"yours":yours}),
        )
        .await
        .unwrap();
        assert_eq!(unaffected(), before);
        assert_eq!(fs::read(a.join(KEEP)).unwrap(), ours.as_bytes());
        assert_eq!(git(&a, &["show", &format!(":{KEEP}")]), ours);
        let entries = git(
            &a,
            &["--literal-pathspecs", "ls-files", "--stage", "--", PICK],
        );
        if yours {
            assert_eq!(entries, deletion);
            assert_eq!(fs::read(a.join(PICK)).unwrap(), b"delete conflict: local\n");
        } else {
            assert!(entries.is_empty());
            assert!(!a.join(PICK).try_exists().unwrap());
        }
        let rows = state.conflicts.session_snapshot(&id).await.unwrap();
        assert!(!rows.can_finish);
        assert_eq!(rows.rows.len(), if yours { 2 } else { 1 });
        assert!(rows
            .rows
            .iter()
            .all(|r| !r.resolved && (r.path == SIMILAR || (yours && r.path == PICK))));
    }
}
