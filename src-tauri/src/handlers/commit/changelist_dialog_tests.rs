use super::*;
use crate::handlers::test_support::{git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::{change_key, changelists::ChangeLists};
use std::fs;

fn stored(state: &AppState) -> ChangeLists {
    ChangeLists::new(Arc::clone(&state.store), "rebased-tauri-test-workspace")
}

async fn pair(cleanup: &mut Cleanup, state: &AppState) -> (PathBuf, PathBuf) {
    let mut repo = |tag| {
        let original = cleanup.repo(tag);
        let dest = cleanup.dir(tag).join("same-name");
        fs::rename(original, &dest).unwrap();
        let dir = dest.canonicalize().unwrap();
        write(&dir, "a.txt", "staged\n");
        git(&dir, &["add", "a.txt"]);
        write(&dir, "a.txt", "newer edit\n");
        write(&dir, "other.txt", "untracked\n");
        dir
    };
    let (a, b) = (repo("cl-a"), repo("cl-b"));
    for dir in [&a, &b] {
        crate::handlers::app::open_repo(state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    state.commit.lock().await.build_state().await.unwrap();
    (a, b)
}

fn snapshot(dir: &Path) -> (String, String, Vec<u8>, Vec<u8>) {
    (
        git(dir, &["rev-parse", "HEAD"]),
        git(dir, &["ls-files", "--stage"]),
        fs::read(dir.join("a.txt")).unwrap(),
        fs::read(dir.join("other.txt")).unwrap(),
    )
}

fn new_dialog(state: &Arc<AppState>, key: &str) -> String {
    let weak = Arc::downgrade(state);
    let key = key.to_owned();
    let methods = dialog::submit_operation(move |payload| {
        let state = weak.upgrade().unwrap();
        let key = key.clone();
        async move { submit_new_changelist(&state, &[key], &payload).await }
    });
    state.dialogs.open("commit.changelist", Some(methods)).0
}

async fn edit(state: &Arc<AppState>, id: &str) -> (String, Value) {
    let view = state.commit.lock().await.build_state().await.unwrap();
    let props = edit_changelist_props(&view, id).unwrap();
    let shown = props.clone();
    let id = id.to_owned();
    let weak = Arc::downgrade(state);
    let methods = dialog::submit_operation(move |payload| {
        let state = weak.upgrade().unwrap();
        let id = id.clone();
        let shown = shown.clone();
        async move { submit_edit_changelist(&state, &id, &shown, &payload).await }
    });
    (
        state.dialogs.open("commit.changelist", Some(methods)).0,
        props,
    )
}

#[tokio::test]
async fn new_edit_reopen_and_cancel_preserve_exact_comments_and_only_selected_assignments() {
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a), snapshot(&b));
    let key = change_key(a.to_str().unwrap(), "a.txt");
    let other = change_key(b.to_str().unwrap(), "a.txt");
    let original = stored(&state).list_of(&other);
    let comment = "  indented\n第二行  \n";
    let create = json!({"name":"  Review  ","comment":comment,"makeActive":false,"keys":[other]});
    let dlg = new_dialog(&state, &key);
    dialog::call_core(&state, &dlg, "cancel", Value::Null)
        .await
        .unwrap();
    assert!(dialog::call_core(&state, &dlg, "submit", create.clone())
        .await
        .is_err());
    assert_eq!(stored(&state).all().len(), 1);
    assert_eq!(stored(&state).list_of(&key), original);
    let dlg = new_dialog(&state, &key);
    assert!(
        dialog::call_core(&state, &dlg, "submit", json!({"name":"   "}))
            .await
            .is_err()
    );
    dialog::call_core(&state, &dlg, "submit", create)
        .await
        .unwrap();
    let lists = stored(&state);
    let id = lists.list_of(&key);
    assert_ne!(id, original);
    assert_eq!(lists.list_of(&other), original);
    assert_eq!(lists.name_of(&id).as_deref(), Some("Review"));
    assert_eq!(to_json(lists.active()).unwrap()["id"], original);
    let (dlg, shown) = edit(&state, &id).await;
    assert_eq!(shown["comment"], comment);
    assert_eq!(shown["makeActive"], false);
    dialog::call_core(&state, &dlg, "cancel", Value::Null)
        .await
        .unwrap();
    assert!(!state.dialogs.is_pending(&dlg));
    let (dlg, reopened) = edit(&state, &id).await;
    assert_eq!(shown, reopened);
    let next = "revised\n  • next  ";
    dialog::call_core(
        &state,
        &dlg,
        "submit",
        json!({"name":"Edited","comment":next,"makeActive":true}),
    )
    .await
    .unwrap();
    let (dlg, props) = edit(&state, &id).await;
    assert_eq!(props["name"], "Edited");
    assert_eq!(props["comment"], next);
    assert_eq!(props["makeActive"], true);
    assert_eq!(to_json(stored(&state).active()).unwrap()["comment"], next);
    dialog::call_core(
        &state,
        &dlg,
        "submit",
        json!({"name":"Edited","comment":"","makeActive":true}),
    )
    .await
    .unwrap();
    assert!(to_json(stored(&state).active())
        .unwrap()
        .get("comment")
        .is_none());
    assert_eq!(stored(&state).list_of(&other), original);
    assert_eq!((snapshot(&a), snapshot(&b)), before);
}

#[tokio::test]
async fn new_rejects_mixed_or_obsolete_keys_before_changing_any_metadata() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a), snapshot(&b));
    let target = change_key(a.to_str().unwrap(), "a.txt");
    let original = stored(&state).list_of(&target);
    for extra in [
        change_key(a.to_str().unwrap(), "other.txt"),
        change_key(b.to_str().unwrap(), "a.txt"),
        change_key(a.to_str().unwrap(), "gone"),
        target.clone(),
    ] {
        assert!(submit_new_changelist(
            &state,
            &[target.clone(), extra],
            &json!({"name":"Invalid","makeActive":true})
        )
        .await
        .is_err());
        assert_eq!(stored(&state).list_of(&target), original);
        assert_eq!(stored(&state).all().len(), 1);
    }
    assert_eq!((snapshot(&a), snapshot(&b)), before);
}

#[tokio::test]
async fn stale_metadata_or_duplicate_names_keep_the_dialog_open_without_overwriting() {
    let state = Arc::new(test_state());
    let id = state
        .commit
        .lock()
        .await
        .new_changelist("Review", Some("before"), false, None)
        .unwrap();
    let (dlg, _) = edit(&state, &id).await;
    let payload = json!({"name":"Latest","comment":"typed","makeActive":true});
    state
        .commit
        .lock()
        .await
        .edit_changelist(&id, "Review", Some("concurrent"))
        .unwrap();
    assert!(dialog::call_core(&state, &dlg, "submit", payload.clone())
        .await
        .is_err());
    assert!(state.dialogs.is_pending(&dlg));
    assert_eq!(
        to_json(stored(&state).find_by_name("Review").unwrap()).unwrap()["comment"],
        "concurrent"
    );
    let (other, _) = edit(&state, &id).await;
    submit_new_changelist(&state, &[], &payload).await.unwrap();
    assert!(submit_new_changelist(&state, &[], &payload).await.is_err());
    assert!(dialog::call_core(&state, &other, "submit", payload.clone())
        .await
        .is_err());
    assert_eq!(stored(&state).all().len(), 3);
    state.commit.lock().await.remove_changelist(&id).unwrap();
    assert!(dialog::call_core(
        &state,
        &other,
        "submit",
        json!({"name":"Gone","comment":"late"})
    )
    .await
    .is_err());
}
