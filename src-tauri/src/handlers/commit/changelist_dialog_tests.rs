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
    let (target, props) = {
        let commit = state.commit.lock().await;
        let lists = commit.changelists();
        let mut keys = lists.assigned_keys(id);
        keys.sort();
        let target = CommitChangelistTarget {
            id: id.to_owned(),
            root: state.active_root().unwrap(),
            keys,
        };
        target.check_visible(state, lists).unwrap();
        (target, edit_changelist_props(lists, id).unwrap())
    };
    let shown = props.clone();
    let weak = Arc::downgrade(state);
    let methods = dialog::submit_operation(move |payload| {
        let state = weak.upgrade().unwrap();
        let target = target.clone();
        let shown = shown.clone();
        async move { submit_edit_changelist(&state, &target, &shown, &payload).await }
    });
    (
        state.dialogs.open("commit.changelist", Some(methods)).0,
        props,
    )
}

#[tokio::test]
async fn new_edit_reopen_and_cancel_preserve_exact_comments_and_only_selected_assignments() {
    if !crate::handlers::test_support::isolated("handlers::commit::changelist_dialog_tests::new_edit_reopen_and_cancel_preserve_exact_comments_and_only_selected_assignments") {return;}
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    state.set_active_root(Some(a.to_str().unwrap().to_owned()));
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
    if !crate::handlers::test_support::isolated("handlers::commit::changelist_dialog_tests::new_rejects_mixed_or_obsolete_keys_before_changing_any_metadata") {return;}
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    state.set_active_root(Some(a.to_str().unwrap().to_owned()));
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
    if !crate::handlers::test_support::isolated("handlers::commit::changelist_dialog_tests::stale_metadata_or_duplicate_names_keep_the_dialog_open_without_overwriting") {return;}
    let state = Arc::new(test_state());
    let mut cleanup = Cleanup::new();
    let _repos = pair(&mut cleanup, &state).await;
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

fn metadata(lists: &ChangeLists, key: &str, other: &str) -> Value {
    let mut included = lists.get_included();
    included.sort();
    json!({"lists":lists.all(),"active":lists.active(),"selected":lists.list_of(key),
        "other":lists.list_of(other),"included":included})
}

fn sqlite_fixture(cleanup: &mut Cleanup) -> (Arc<AppState>, PathBuf) {
    use rebased_core::{env::ShellEnv, store::Store};
    let dir = cleanup.dir("changelist-store");
    let path = dir.join("state.db");
    let state = Arc::new(
        AppState::new(
            dir.clone(),
            Arc::new(Store::open(&path).unwrap()),
            ShellEnv {
                path: "/usr/bin:/bin".into(),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
            dir.join("shelves"),
            "rebased-tauri-test-workspace",
        )
        .unwrap(),
    );
    (state, path)
}

#[tokio::test]
async fn sqlite_refusal_keeps_each_dialog_retryable_and_publishes_only_one_complete_write() {
    if !crate::handlers::test_support::isolated("handlers::commit::changelist_dialog_tests::sqlite_refusal_keeps_each_dialog_retryable_and_publishes_only_one_complete_write") {return;}
    let mut cleanup = Cleanup::new();
    let (state, path) = sqlite_fixture(&mut cleanup);
    let (a, b) = pair(&mut cleanup, &state).await;
    state.set_active_root(Some(a.to_str().unwrap().to_owned()));
    let before = (snapshot(&a), snapshot(&b));
    let key = change_key(a.to_str().unwrap(), "a.txt");
    let other = change_key(b.to_str().unwrap(), "a.txt");
    state
        .commit
        .lock()
        .await
        .set_included(std::slice::from_ref(&key), true)
        .unwrap();
    let initial = stored(&state).list_of(&other);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE published (v TEXT);
        CREATE TRIGGER record_write AFTER UPDATE ON kv_settings WHEN NEW.key='changelists:rebased-tauri-test-workspace'
        BEGIN INSERT INTO published VALUES (NEW.value_json); END;").unwrap();
    let count = || {
        db.query_row("SELECT COUNT(*) FROM published", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };

    for is_edit in [false, true] {
        let (dialog_id, name) = if is_edit {
            (
                edit(&state, &stored(&state).list_of(&key)).await.0,
                "Renamed",
            )
        } else {
            (new_dialog(&state, &key), "Created")
        };
        let payload = json!({"name":name,"comment":format!("note: {name}"),"makeActive":is_edit});
        let baseline = metadata(&stored(&state), &key, &other);
        let writes = count();
        db.execute_batch("CREATE TRIGGER reject_write BEFORE UPDATE ON kv_settings WHEN NEW.key='changelists:rebased-tauri-test-workspace'
            BEGIN SELECT RAISE(ABORT, 'fixture refused changelists'); END;").unwrap();
        assert!(
            dialog::call_core(&state, &dialog_id, "submit", payload.clone())
                .await
                .is_err()
        );
        assert!(state.dialogs.is_pending(&dialog_id));
        assert_eq!(count(), writes);
        assert_eq!(metadata(&stored(&state), &key, &other), baseline);
        assert_eq!(
            metadata(state.commit.lock().await.changelists(), &key, &other),
            baseline
        );
        assert_eq!((snapshot(&a), snapshot(&b)), before);
        db.execute_batch("DROP TRIGGER reject_write;").unwrap();
        dialog::call_core(&state, &dialog_id, "submit", payload)
            .await
            .unwrap();
        assert!(!state.dialogs.is_pending(&dialog_id));
        assert_eq!(count(), writes + 1);
        let lists = stored(&state);
        let target = lists.list_of(&key);
        assert_ne!(target, initial);
        assert_eq!(lists.name_of(&target).as_deref(), Some(name));
        assert_eq!(lists.list_of(&other), initial);
        assert_eq!(
            to_json(lists.active()).unwrap()["id"],
            if is_edit {
                target.as_str()
            } else {
                initial.as_str()
            }
        );
        assert_eq!(
            to_json(lists.find_by_name(name).unwrap()).unwrap()["comment"],
            format!("note: {name}")
        );
        assert_eq!(lists.get_included(), vec![key.clone()]);
        assert_eq!(
            metadata(state.commit.lock().await.changelists(), &key, &other),
            metadata(&lists, &key, &other)
        );
        assert_eq!((snapshot(&a), snapshot(&b)), before);
    }
}

#[tokio::test]
async fn delete_changelist_confirms_exact_migration_and_is_atomic_on_store_failure() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::changelist_dialog_tests::delete_changelist_confirms_exact_migration_and_is_atomic_on_store_failure"
    ) {return;}
    let mut cleanup = Cleanup::new();
    let (state, path) = sqlite_fixture(&mut cleanup);
    let state = state.as_ref();
    let (a, b) = pair(&mut cleanup, state).await;
    let root = b.to_str().unwrap();
    let key = change_key(root, "a.txt");
    let other = change_key(a.to_str().unwrap(), "a.txt");
    let git_state =
        || [&a, &b].map(|dir| (snapshot(dir), fs::read(dir.join(".git/index")).unwrap()));
    let original = git_state();
    let (working, peer, review) = {
        let mut commit = state.commit.lock().await;
        commit
            .set_included(&[key.clone(), other.clone()], true)
            .unwrap();
        (
            commit.new_changelist("Working", None, true, None).unwrap(),
            commit
                .new_changelist(
                    "Peer",
                    Some("other root"),
                    false,
                    Some(std::slice::from_ref(&other)),
                )
                .unwrap(),
            commit
                .new_changelist(
                    "Review",
                    Some("keep until confirmed"),
                    false,
                    Some(std::slice::from_ref(&key)),
                )
                .unwrap(),
        )
    };
    let request = json!({"id":review,"root":root,"keys":[key]});
    let before = metadata(&stored(state), &key, &other);
    let ask = |button: Option<&'static str>| {
        move |props: Value| async move {
            assert_eq!(props["title"], "Delete Changelist");
            assert_eq!(
                props["message"],
                "Delete “Review”? Changes will move to “Working”. Files will not be deleted."
            );
            assert_eq!(props["details"], format!("{root}\na.txt"));
            assert_eq!(
                props["buttons"],
                json!([{"id":"Delete","label":"Delete","primary":false},{"id":"Cancel","label":"Cancel","primary":true}])
            );
            let (id, rx) = state.dialogs.open("confirm", None);
            if let Some(button) = button {
                dialog::call_core(
                    state,
                    &id,
                    "submit",
                    json!({"button":button,"checked":false}),
                )
                .await?;
            } else {
                dialog::call_core(state, &id, "cancel", Value::Null).await?;
            }
            Ok(rx.await.unwrap())
        }
    };
    for button in [None, Some("Cancel")] {
        assert!(!confirmed_remove_changelist(state, &request, ask(button))
            .await
            .unwrap());
        assert_eq!(metadata(&stored(state), &key, &other), before);
        assert_eq!(
            metadata(state.commit.lock().await.changelists(), &key, &other),
            before
        );
        assert_eq!(git_state(), original);
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER reject_write BEFORE UPDATE ON kv_settings WHEN NEW.key='changelists:rebased-tauri-test-workspace'
        BEGIN SELECT RAISE(ABORT, 'fixture refused changelists'); END;").unwrap();
    let error = confirmed_remove_changelist(state, &request, ask(Some("Delete")))
        .await
        .unwrap_err();
    assert!(
        error.message.contains("fixture refused changelists"),
        "{}",
        error.message
    );
    assert_eq!(metadata(&stored(state), &key, &other), before);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &key, &other),
        before
    );
    assert_eq!(git_state(), original);
    db.execute_batch("DROP TRIGGER reject_write").unwrap();
    assert!(
        confirmed_remove_changelist(state, &request, ask(Some("Delete")))
            .await
            .unwrap()
    );
    let mut expected = before;
    expected["lists"]
        .as_array_mut()
        .unwrap()
        .retain(|l| l["id"] != review);
    expected["selected"] = json!(working);
    assert_eq!(metadata(&stored(state), &key, &other), expected);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &key, &other),
        expected
    );
    assert_eq!(stored(state).list_of(&other), peer);
    // A fallback to whichever list is active later is not a real assignment.
    state
        .commit
        .lock()
        .await
        .set_active_changelist("default")
        .unwrap();
    assert_eq!(stored(state).list_of(&key), working);
    assert_eq!(git_state(), original);
}

#[tokio::test]
async fn delete_changelist_refuses_protected_hidden_and_changed_targets() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::changelist_dialog_tests::delete_changelist_refuses_protected_hidden_and_changed_targets"
    ) {return;}
    let mut cleanup = Cleanup::new();
    let state = &test_state();
    let (a, b) = pair(&mut cleanup, state).await;
    let root = b.to_str().unwrap();
    let key = change_key(root, "a.txt");
    let other = change_key(a.to_str().unwrap(), "a.txt");
    let git_state =
        || [&a, &b].map(|dir| (snapshot(dir), fs::read(dir.join(".git/index")).unwrap()));
    let original = git_state();
    let (working, review) = {
        let mut commit = state.commit.lock().await;
        (
            commit.new_changelist("Working", None, true, None).unwrap(),
            commit
                .new_changelist("Review", None, false, Some(std::slice::from_ref(&key)))
                .unwrap(),
        )
    };
    let request = json!({"id":review,"root":root,"keys":[key]});
    let never = |_| async { panic!("unexpected confirmation") };
    let before = metadata(&stored(state), &key, &other);
    for bad in [
        json!({"id":"default","root":root,"keys":[]}),
        json!({"id":working,"root":root,"keys":[]}),
        json!({"id":review,"root":root,"keys":[]}),
        json!({"id":review,"root":root,"keys":[key,key]}),
        json!({"id":review,"root":root,"keys":[other]}),
        json!({"id":review,"root":a,"keys":[other]}),
        json!({"id":"missing","root":root,"keys":[]}),
    ] {
        assert!(confirmed_remove_changelist(state, &bad, never)
            .await
            .is_err());
    }
    let yes = || Ok(Some(json!({"button":"Delete"})));
    assert!(confirmed_remove_changelist(state, &request, |_| async {
        state.set_active_root(Some(a.to_str().unwrap().to_owned()));
        yes()
    })
    .await
    .is_err());
    assert_eq!(metadata(&stored(state), &key, &other), before);
    state.set_active_root(Some(root.to_owned()));
    for change in ["comment", "active", "membership"] {
        let mut changed = Value::Null;
        let result = confirmed_remove_changelist(state, &request, |_| async {
            let mut commit = state.commit.lock().await;
            match change {
                "comment" => commit
                    .edit_changelist(&review, "Review", Some("later edit"))
                    .unwrap(),
                "active" => commit.set_active_changelist("default").unwrap(),
                _ => commit
                    .move_to_changelist(std::slice::from_ref(&other), &review)
                    .unwrap(),
            }
            changed = metadata(commit.changelists(), &key, &other);
            yes()
        })
        .await;
        assert!(result.is_err());
        assert_eq!(metadata(&stored(state), &key, &other), changed);
        assert_eq!(
            metadata(state.commit.lock().await.changelists(), &key, &other),
            changed
        );
    }
    let error = confirmed_remove_changelist(state, &request, never)
        .await
        .unwrap_err();
    assert!(error.message.contains("another repository"));
    assert_eq!(git_state(), original);
}

#[tokio::test]
async fn edit_and_activate_scope_only_the_clicked_list_and_refuse_stale_or_failed_writes() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::changelist_dialog_tests::edit_and_activate_scope_only_the_clicked_list_and_refuse_stale_or_failed_writes",
    ) {return;}
    let mut cleanup = Cleanup::new();
    let (state, path) = sqlite_fixture(&mut cleanup);
    let (a, b) = pair(&mut cleanup, &state).await;
    let root = b.to_str().unwrap();
    let key = change_key(root, "a.txt");
    let other = change_key(a.to_str().unwrap(), "a.txt");
    let git_state =
        || [&a, &b].map(|dir| (snapshot(dir), fs::read(dir.join(".git/index")).unwrap()));
    let original = git_state();
    let (working, peer, review) = {
        let mut commit = state.commit.lock().await;
        commit
            .set_included(std::slice::from_ref(&other), true)
            .unwrap();
        (
            commit.new_changelist("Working", None, true, None).unwrap(),
            commit
                .new_changelist(
                    "Peer",
                    Some("other root"),
                    false,
                    Some(std::slice::from_ref(&other)),
                )
                .unwrap(),
            commit
                .new_changelist(
                    "Review",
                    Some("only B\nnotes"),
                    false,
                    Some(std::slice::from_ref(&key)),
                )
                .unwrap(),
        )
    };
    let request = json!({"id":review,"root":root,"keys":[key]});
    let before = metadata(&stored(&state), &key, &other);
    let (dlg, props) = edit(&state, &review).await;
    assert_eq!(
        props,
        json!({"mode":"edit","name":"Review","comment":"only B\nnotes","makeActive":false,"existing":["Changes","Working","Peer"]})
    );
    dialog::call_core(&state, &dlg, "cancel", Value::Null)
        .await
        .unwrap();
    assert_eq!(metadata(&stored(&state), &key, &other), before);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &key, &other),
        before
    );
    assert_eq!(git_state(), original);
    let payload = json!({"name":"Updated","comment":"only B\nnotes","makeActive":false});
    let (dlg, _) = edit(&state, &review).await;
    state.set_active_root(Some(a.to_str().unwrap().to_owned()));
    assert!(dialog::call_core(&state, &dlg, "submit", payload.clone())
        .await
        .is_err());
    assert!(state.dialogs.is_pending(&dlg));
    dialog::call_core(&state, &dlg, "cancel", Value::Null)
        .await
        .unwrap();
    assert!(activate_changelist(&state, &request).await.is_err());
    state.set_active_root(Some(root.to_owned()));
    for bad in [
        json!({"id":working,"root":root,"keys":[]}),
        json!({"id":peer,"root":root,"keys":[]}),
        json!({"id":review,"root":root,"keys":[]}),
        json!({"id":review,"root":root,"keys":[other]}),
        json!({"id":review,"root":root,"keys":[key,key]}),
        json!({"id":"missing","root":root,"keys":[]}),
    ] {
        assert!(activate_changelist(&state, &bad).await.is_err());
    }
    let (dlg, _) = edit(&state, &review).await;
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER reject_write BEFORE UPDATE ON kv_settings WHEN NEW.key='changelists:rebased-tauri-test-workspace'
        BEGIN SELECT RAISE(ABORT, 'fixture refused changelists'); END;").unwrap();
    assert!(dialog::call_core(&state, &dlg, "submit", payload.clone())
        .await
        .is_err());
    assert!(state.dialogs.is_pending(&dlg));
    let refused = activate_changelist(&state, &request).await.unwrap_err();
    assert!(refused.message.contains("fixture refused changelists"));
    assert_eq!(metadata(&stored(&state), &key, &other), before);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &key, &other),
        before
    );
    assert_eq!(git_state(), original);
    db.execute_batch("DROP TRIGGER reject_write").unwrap();
    dialog::call_core(&state, &dlg, "submit", payload)
        .await
        .unwrap();
    let mut expected = before;
    let reviewed = expected["lists"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|list| list["id"] == review)
        .unwrap();
    reviewed["name"] = json!("Updated");
    let activated = reviewed.clone();
    assert_eq!(metadata(&stored(&state), &key, &other), expected);
    activate_changelist(&state, &request).await.unwrap();
    assert!(activate_changelist(&state, &request).await.is_err());
    expected["active"] = activated;
    assert_eq!(metadata(&stored(&state), &key, &other), expected);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &key, &other),
        expected
    );
    let view = state.commit.lock().await.build_state().await.unwrap();
    assert_eq!(
        view.changelists
            .iter()
            .filter(|l| l.is_default)
            .map(|l| &l.id)
            .collect::<Vec<_>>(),
        [&review]
    );
    assert_eq!(stored(&state).list_of(&other), peer);
    assert_eq!(git_state(), original);
}

#[tokio::test]
async fn context_new_rechecks_the_origin_and_moves_only_the_selected_tracked_change() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::changelist_dialog_tests::context_new_rechecks_the_origin_and_moves_only_the_selected_tracked_change",
    ) { return; }
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    let root = b.to_str().unwrap();
    let other = change_key(a.to_str().unwrap(), "a.txt");
    let beside = change_key(root, "a.txt");
    let path = "[x] task.txt";
    write(&b, path, "staged content");
    git(&b, &["--literal-pathspecs", "add", "--", path]);
    write(&b, path, "further work");
    state.repos.get(root).unwrap().load_status().await.unwrap();
    state.commit.lock().await.build_state().await.unwrap();
    let selected = change_key(root, path);
    let original = stored(&state).list_of(&selected);
    let git_state = || {
        (
            [&a, &b].map(|dir| (snapshot(dir), fs::read(dir.join(".git/index")).unwrap())),
            fs::read(b.join(path)).unwrap(),
        )
    };
    let before = git_state();
    let baseline = metadata(&stored(&state), &selected, &other);
    let payload = json!({"name":" New review  ","comment":"exact contents","makeActive":false});
    let id = new_dialog(&state, &selected);
    dialog::call_core(&state, &id, "cancel", Value::Null)
        .await
        .unwrap();
    assert_eq!(metadata(&stored(&state), &selected, &other), baseline);
    let id = new_dialog(&state, &selected);
    state.set_active_root(Some(a.to_str().unwrap().to_owned()));
    assert!(dialog::call_core(&state, &id, "submit", payload.clone())
        .await
        .is_err());
    assert!(state.dialogs.is_pending(&id));
    dialog::call_core(&state, &id, "cancel", Value::Null)
        .await
        .unwrap();
    assert_eq!(metadata(&stored(&state), &selected, &other), baseline);
    assert_eq!(git_state(), before);
    state.set_active_root(Some(root.to_owned()));
    let id = new_dialog(&state, &selected);
    dialog::call_core(&state, &id, "submit", payload)
        .await
        .unwrap();
    let lists = stored(&state);
    let created = lists.list_of(&selected);
    assert_ne!(created, original);
    assert_eq!(
        lists.metadata(&created),
        Some(("New review", Some("exact contents"), false))
    );
    assert_eq!(lists.assigned_keys(&created), [selected]);
    assert_eq!(lists.active_id(), original);
    assert_eq!(lists.list_of(&other), original);
    assert_eq!(lists.list_of(&beside), original);
    assert_eq!(git_state(), before);
}

#[tokio::test]
async fn commit_file_exact_checks_are_metadata_only_and_never_publish_after_refusal() {
    if !crate::handlers::test_support::isolated(
        "handlers::commit::changelist_dialog_tests::commit_file_exact_checks_are_metadata_only_and_never_publish_after_refusal",
    ) { return; }
    let mut cleanup = Cleanup::new();
    let (state, path) = sqlite_fixture(&mut cleanup);
    let (a, b) = pair(&mut cleanup, &state).await;
    let root = b.to_str().unwrap();
    let peer = change_key(a.to_str().unwrap(), "a.txt");
    let prior = change_key(root, "a.txt");
    let selected = change_key(root, "[x] task.txt");
    let untracked = change_key(root, "other.txt");
    write(&b, "[x] task.txt", "selected staged");
    write(&b, "x task.txt", "neighbour staged");
    git(
        &b,
        &[
            "--literal-pathspecs",
            "add",
            "--",
            "[x] task.txt",
            "x task.txt",
        ],
    );
    write(&b, "[x] task.txt", "working");
    write(&b, "x task.txt", "neighbour working");
    write(&b, ".git/info/exclude", "ignored.log\n");
    write(&b, "ignored.log", "ignored");
    state.repos.get(root).unwrap().load_status().await.unwrap();
    {
        let mut commit = state.commit.lock().await;
        commit.build_state().await.unwrap();
        commit
            .set_included(&[prior.clone(), peer.clone()], true)
            .unwrap();
    }
    let git_state = || {
        (
            [&a, &b].map(|dir| (snapshot(dir), fs::read(dir.join(".git/index")).unwrap())),
            ["[x] task.txt", "x task.txt", "ignored.log"]
                .map(|path| fs::read(b.join(path)).unwrap()),
        )
    };
    let before = git_state();
    let baseline = metadata(&stored(&state), &prior, &peer);
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TRIGGER reject_write BEFORE UPDATE ON kv_settings WHEN NEW.key='changelists:rebased-tauri-test-workspace'
        BEGIN SELECT RAISE(ABORT, 'fixture refused changelists'); END;").unwrap();
    let keys = [selected.clone(), untracked.clone()];
    assert!(select_commit_files(&state, &keys)
        .await
        .unwrap_err()
        .message
        .contains("fixture refused changelists"));
    assert_eq!(metadata(&stored(&state), &prior, &peer), baseline);
    assert_eq!(
        metadata(state.commit.lock().await.changelists(), &prior, &peer),
        baseline
    );
    assert_eq!(git_state(), before);
    db.execute_batch("DROP TRIGGER reject_write").unwrap();
    for invalid in [
        vec![],
        vec![peer.clone()],
        vec![selected.clone(), peer.clone()],
        vec![selected.clone(), selected.clone()],
        vec![selected.clone(), change_key(root, "missing")],
        vec![selected.clone(), change_key(root, "ignored.log")],
    ] {
        assert!(select_commit_files(&state, &invalid).await.is_err());
        assert_eq!(metadata(&stored(&state), &prior, &peer), baseline);
        assert_eq!(
            metadata(state.commit.lock().await.changelists(), &prior, &peer),
            baseline
        );
    }
    for selection in [&keys[..1], &keys[..]] {
        select_commit_files(&state, selection).await.unwrap();
        let mut expected = selection.to_vec();
        expected.push(peer.clone());
        expected.sort();
        let mut actual = stored(&state).get_included();
        actual.sort();
        assert_eq!(actual, expected);
        let mut in_view = state
            .commit
            .lock()
            .await
            .build_state()
            .await
            .unwrap()
            .included;
        in_view.sort();
        assert_eq!(in_view, expected);
        assert_eq!(git_state(), before);
    }
}
