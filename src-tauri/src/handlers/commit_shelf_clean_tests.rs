use super::*;
use crate::handlers::test_support::{git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::shelf::Shelf;

#[tokio::test]
async fn clean_shelf_confirms_only_the_shown_recycled_rows_in_the_pinned_root() {
    let mut cleanup = Cleanup::new();
    let mut repo = |tag| {
        let source = cleanup.repo(tag);
        let root = cleanup.dir(tag).join("project");
        std::fs::rename(source, &root).unwrap();
        root.canonicalize().unwrap()
    };
    let a = repo("clean-shelf-a");
    let b = repo("clean-shelf-b");
    let ra = a.to_str().unwrap();
    let rb = b.to_str().unwrap();
    let state = Arc::new(test_state());
    let mut stored = Vec::new();
    for (root, dir) in [(ra, &a), (rb, &b)] {
        write(
            dir,
            "a.txt",
            if root == ra {
                "A local bytes\n"
            } else {
                "B local bytes\n"
            },
        );
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let changes = state.repos.get(root).unwrap().status().changes;
        let mut commit = state.commit.lock().await;
        for name in [
            "same shelf name",
            "second recycled",
            "will become recycled",
            "keep active",
        ] {
            stored.push(
                commit
                    .shelve_changes(&changes, name, false)
                    .await
                    .unwrap()
                    .remove(0),
            );
        }
    }
    let ids = |positions: &[usize]| {
        positions
            .iter()
            .map(|i| stored[*i].id.clone())
            .collect::<Vec<_>>()
    };
    state
        .commit
        .lock()
        .await
        .delete_shelves(&ids(&[0, 1, 4, 5]), false)
        .unwrap();
    crate::handlers::app::set_active_repo(&state, ra).unwrap();
    let read = || Shelf::new(state.data_dir.clone()).unwrap();
    let original = read().list();
    let patch = |shelf: &ShelfInfo| state.data_dir.join(format!("{}.patch", shelf.id));
    let original_patches: Vec<_> = stored
        .iter()
        .map(|shelf| std::fs::read(patch(shelf)).unwrap())
        .collect();
    let status = |dir: &Path| {
        (
            git(dir, &["rev-parse", "HEAD"]),
            git(dir, &["ls-files", "-s"]),
            std::fs::read(dir.join("a.txt")).unwrap(),
        )
    };
    let git_before = [status(&a), status(&b)];
    let shown = || {
        read()
            .list()
            .into_iter()
            .filter(|row| row.root == ra && row.deleted == Some(true))
            .collect::<Vec<_>>()
    };
    let initial = recycled_shelves(&*state.commit.lock().await, ra);
    assert_eq!(initial, shown());
    let props = shelf_clean_props(ra, &initial);
    assert_eq!(props["title"], "Clean Shelf");
    assert_eq!(
        props["message"],
        format!("Permanently delete 2 shelves from Recently Deleted in {ra}?")
    );
    assert!(props["details"].as_str().unwrap().contains(&stored[0].id));
    assert!(props["details"].as_str().unwrap().contains(&stored[1].id));
    for index in [2, 3, 4, 5, 6, 7] {
        assert!(!props["details"]
            .as_str()
            .unwrap()
            .contains(&stored[index].id));
    }
    let open = |expected: Vec<ShelfInfo>| {
        let state2 = Arc::clone(&state);
        let root = ra.to_string();
        let methods = dialog::submit_operation(move |payload| {
            let root = root.clone();
            let expected = expected.clone();
            let state = Arc::clone(&state2);
            async move { finish_shelf_clean(&state, &root, &expected, &payload).await }
        });
        state.dialogs.open("confirm", Some(methods))
    };
    for (method, payload) in [
        ("cancel", Value::Null),
        ("submit", json!({"button":"Cancel"})),
    ] {
        let (id, _closed) = open(shown());
        assert_eq!(
            dialog::call_core(&state, &id, method, payload)
                .await
                .unwrap(),
            dialog::DialogCall::Resolved
        );
        assert_eq!(read().list(), original);
        for (row, bytes) in stored.iter().zip(&original_patches) {
            assert_eq!(std::fs::read(patch(row)).unwrap(), *bytes);
        }
    }
    let (stale, _closed) = open(shown());
    state
        .commit
        .lock()
        .await
        .delete_shelves(&ids(&[2]), false)
        .unwrap();
    let after_recycle = read().list();
    let result = dialog::call_core(&state, &stale, "submit", json!({"button":"Clean"})).await;
    assert_eq!(
        read().list(),
        after_recycle,
        "an unshown newly recycled object must not be removed"
    );
    assert!(result
        .unwrap_err()
        .message
        .contains("Recently Deleted changed"));
    assert!(state.dialogs.is_pending(&stale));
    for (row, bytes) in stored.iter().zip(&original_patches) {
        assert_eq!(std::fs::read(patch(row)).unwrap(), *bytes);
    }

    let (fresh, _closed) = open(shown());
    crate::handlers::app::set_active_repo(&state, rb).unwrap();
    assert_eq!(
        dialog::call_core(&state, &fresh, "submit", json!({"button":"Clean"}))
            .await
            .unwrap(),
        dialog::DialogCall::Resolved
    );
    let after = read().list();
    let targeted = ids(&[0, 1, 2]);
    assert_eq!(
        after,
        after_recycle
            .into_iter()
            .filter(|row| !targeted.contains(&row.id))
            .collect::<Vec<_>>()
    );
    for (row, bytes) in stored.iter().zip(&original_patches) {
        if targeted.contains(&row.id) {
            assert!(!patch(row).exists());
        } else {
            assert_eq!(std::fs::read(patch(row)).unwrap(), *bytes);
        }
    }
    assert_eq!([status(&a), status(&b)], git_before);
}
