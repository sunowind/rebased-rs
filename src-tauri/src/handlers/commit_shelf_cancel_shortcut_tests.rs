use super::*;
use crate::handlers::test_support::{commit_all, git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::{change_key, shelf::Shelf};
use std::fs;

#[tokio::test]
async fn exact_silent_shelve_and_unshelve_cancel_keep_unrelated_work_and_shelves() {
    let mut cleanup = Cleanup::new();
    let mut repo = |tag| {
        let source = cleanup.repo(tag);
        let dest = cleanup.dir(tag).join("project");
        fs::rename(source, &dest).unwrap();
        dest.canonicalize().unwrap()
    };
    let a = repo("shelf-cancel-a");
    let b = repo("shelf-cancel-b");
    let ra = a.to_str().unwrap();
    let rb = b.to_str().unwrap();
    let mut shelves = Vec::new();
    let state = test_state();
    for (root, dir, prefix) in [(ra, &a, "A"), (rb, &b, "B")] {
        write(dir, "neighbor.txt", "NEIGHBOR BASE\n");
        write(dir, "already-vanished.txt", "STALE PATH BASE\n");
        commit_all(dir, "neighbor baseline");
        write(dir, "a.txt", &format!("{prefix} original shelf\n"));
        write(dir, "neighbor.txt", &format!("{prefix} shelved neighbor\n"));
        if root == ra {
            write(dir, "already-vanished.txt", "OLD SELECTED CHANGE\n");
        }
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let files = state.repos.get(root).unwrap().status().changes;
        let item = state
            .commit
            .lock()
            .await
            .shelve_changes(&files, "same shelf name", false)
            .await
            .unwrap()
            .remove(0);
        shelves.push(item);
        write(dir, "a.txt", &format!("{prefix} fresh selected edit\n"));
        write(
            dir,
            "neighbor.txt",
            &format!("{prefix} keep unrelated edit\n"),
        );
    }
    assert_ne!(shelves[0].id, shelves[1].id);
    crate::handlers::app::set_active_repo(&state, rb).unwrap();
    let specified = change_key(ra, "a.txt");
    let checked_decoy = change_key(rb, "a.txt");
    let stale = change_key(ra, "already-vanished.txt");
    assert!(state
        .repos
        .get(ra)
        .unwrap()
        .status()
        .changes
        .iter()
        .any(|c| rebased_core::commit::change_key_of(c) == stale));
    git(&a, &["restore", "--worktree", "--", "already-vanished.txt"]);
    state
        .commit
        .lock()
        .await
        .set_included_exactly(std::slice::from_ref(&checked_decoy))
        .unwrap();
    let snapshot = |repo: &Path| {
        (
            git(repo, &["rev-parse", "HEAD"]),
            git(repo, &["ls-files", "-s"]),
            fs::read(repo.join("a.txt")).unwrap(),
            fs::read(repo.join("neighbor.txt")).unwrap(),
        )
    };
    let before = [snapshot(&a), snapshot(&b)];
    let read = || Shelf::new(state.data_dir.clone()).unwrap();
    let stored_before = read().list();
    let byte_path = |shelf: &ShelfInfo| state.data_dir.join(format!("{}.patch", shelf.id));
    let previous_patch_bytes = shelves
        .iter()
        .map(|shelf| fs::read(byte_path(shelf)).unwrap())
        .collect::<Vec<_>>();
    let original_metadata = fs::read(state.data_dir.join("shelf.json")).unwrap();

    // Production Unshelve uses submit_operation. Cancellation must never enter its mutation callback.
    for method in ["cancel", "close"] {
        let adapter = dialog::submit_operation(|_| async {
            panic!("Cancelled Unshelve ran the submit operation")
        });
        let (id, result) = state.dialogs.open("commit.unshelve", Some(adapter));
        assert_eq!(
            dialog::call_core(&state, &id, method, Value::Null)
                .await
                .unwrap(),
            dialog::DialogCall::Resolved
        );
        assert_eq!(result.await.unwrap(), None);
        assert!(dialog::call_core(
            &state,
            &id,
            "submit",
            json!({
                "paths":["neighbor.txt"],"changelist":"Test destination","removeApplied":false
            })
        )
        .await
        .is_err());
        assert_eq!(
            fs::read(state.data_dir.join("shelf.json")).unwrap(),
            original_metadata
        );
        assert_eq!([snapshot(&a), snapshot(&b)], before);
        for (shelf, expected) in shelves.iter().zip(&previous_patch_bytes) {
            assert_eq!(fs::read(byte_path(shelf)).unwrap(), *expected);
        }
    }

    for requested in [vec![stale.clone()], vec![specified.clone(), stale], vec![]] {
        let response = state.commit.lock().await.shelve_silently(&requested).await;
        assert_eq!(
            read().list(),
            stored_before,
            "stale or empty selection must never shelve checked changes"
        );
        if requested.is_empty() {
            assert!(response.unwrap().is_none());
        } else {
            assert!(response
                .unwrap_err()
                .to_string()
                .contains("no longer available"));
        }
        assert_eq!([snapshot(&a), snapshot(&b)], before);
        assert_eq!(
            fs::read(state.data_dir.join("shelf.json")).unwrap(),
            original_metadata
        );
    }

    // Both requested keys still exist, but a silent action may not span roots
    // or obtain two authorizations by repeating the same selected file.
    for (requested, message) in [
        (vec![specified.clone(), checked_decoy], "one repository"),
        (vec![specified.clone(), specified.clone()], "more than once"),
    ] {
        let response = state.commit.lock().await.shelve_silently(&requested).await;
        assert_eq!(read().list(), stored_before);
        assert_eq!([snapshot(&a), snapshot(&b)], before);
        assert_eq!(
            fs::read(state.data_dir.join("shelf.json")).unwrap(),
            original_metadata
        );
        for (shelf, expected) in shelves.iter().zip(&previous_patch_bytes) {
            assert_eq!(fs::read(byte_path(shelf)).unwrap(), *expected);
        }
        assert!(response.unwrap_err().to_string().contains(message));
    }

    let created = state
        .commit
        .lock()
        .await
        .shelve_silently(&[specified])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].root, ra);
    assert_eq!(
        created[0]
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["a.txt"]
    );
    let text = read().read_patch(&created[0].id);
    assert!(text.contains("+A fresh selected edit"));
    assert!(!text.contains("unrelated") && !text.contains("B fresh"));
    assert_eq!(snapshot(&b), before[1]);
    let after_a = snapshot(&a);
    assert_eq!(after_a.0, before[0].0);
    assert_eq!(after_a.1, before[0].1);
    assert_eq!(after_a.2, b"hello\n");
    assert_eq!(after_a.3, before[0].3);
    for (shelf, bytes) in shelves.iter().zip(previous_patch_bytes) {
        assert_eq!(fs::read(byte_path(shelf)).unwrap(), bytes);
    }
}

#[tokio::test]
async fn reviewed_shelf_restore_and_unshelve_do_not_retarget_or_apply_neighbors() {
    let mut cleanup = Cleanup::new();
    let mut repo = |tag| {
        let source = cleanup.repo(tag);
        let dest = cleanup.dir(tag).join("project");
        fs::rename(source, &dest).unwrap();
        dest.canonicalize().unwrap()
    };
    let a = repo("restore-a");
    let b = repo("restore-b");
    let mut shelves = Vec::new();
    let state = test_state();
    for (dir, prefix) in [(&a, "A"), (&b, "B")] {
        let root = dir.to_str().unwrap();
        write(dir, "neighbor.txt", "neighbor base\n");
        commit_all(dir, "neighbor baseline");
        write(dir, "a.txt", &format!("{prefix} selected edit\n"));
        write(dir, "neighbor.txt", &format!("{prefix} neighbor edit\n"));
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let files = state.repos.get(root).unwrap().status().changes;
        let mut commit = state.commit.lock().await;
        let item = commit
            .shelve_changes(&files, "same shelf", true)
            .await
            .unwrap()
            .remove(0);
        commit
            .delete_shelves(std::slice::from_ref(&item.id), false)
            .unwrap();
        shelves.push(item);
    }
    crate::handlers::app::set_active_repo(&state, a.to_str().unwrap()).unwrap();
    let inspect = || {
        [&a, &b].map(|repo| {
            (
                git(repo, &["rev-parse", "HEAD"]),
                git(repo, &["ls-files", "-s"]),
                fs::read(repo.join("a.txt")).unwrap(),
                fs::read(repo.join("neighbor.txt")).unwrap(),
            )
        })
    };
    let patches = || {
        shelves
            .iter()
            .map(|s| fs::read(state.data_dir.join(format!("{}.patch", s.id))).unwrap())
            .collect::<Vec<_>>()
    };
    let read = || Shelf::new(state.data_dir.clone()).unwrap().list();
    let mut expected = read();
    let target = &shelves[1].id;
    assert!(expected.iter().all(|s| s.deleted == Some(true)));
    let before = inspect();
    let originals = patches();
    let mut commit = state.commit.lock().await;
    let first = commit
        .new_changelist("Reviewed", None, false, None)
        .unwrap();
    let files = vec!["a.txt".to_owned()];
    let review = |view: CommitViewState| {
        UnshelveReview::new(
            view.shelves.iter().find(|s| &s.id == target).unwrap(),
            files.clone(),
            &view,
        )
    };
    let archived = review(commit.build_state().await.unwrap());
    commit
        .restore_shelves(std::slice::from_ref(target))
        .unwrap();
    expected
        .iter_mut()
        .find(|s| &s.id == target)
        .unwrap()
        .deleted = None;
    assert_eq!(read(), expected);
    assert_eq!(patches(), originals);
    assert_eq!(inspect(), before, "Restore must not apply a patch");
    let apply = json!({"changelist":"Reviewed","paths":["a.txt"],"removeApplied":false});
    drop(commit);
    let err = archived.submit(&state, &apply).await.unwrap_err();
    assert!(err.message.contains("shelf changed"));
    let mut commit = state.commit.lock().await;
    let reviewed = review(commit.build_state().await.unwrap());
    commit.remove_changelist(&first).unwrap();
    let replacement = commit
        .new_changelist("Reviewed", None, false, None)
        .unwrap();
    assert_ne!(first, replacement);
    drop(commit);
    let err = reviewed.submit(&state, &apply).await.unwrap_err();
    assert!(err.message.contains("destination changelist changed"));
    let mut commit = state.commit.lock().await;
    let reopened = review(commit.build_state().await.unwrap());
    let duplicate = commit
        .new_changelist("Reviewed", None, false, None)
        .unwrap();
    drop(commit);
    assert!(reopened
        .submit(&state, &apply)
        .await
        .unwrap_err()
        .message
        .contains("ambiguous"));
    state
        .commit
        .lock()
        .await
        .remove_changelist(&duplicate)
        .unwrap();
    assert!(reopened
        .submit(
            &state,
            &json!({"changelist":"Reviewed","paths":["neighbor.txt"]})
        )
        .await
        .is_err());
    assert_eq!(inspect(), before);
    assert_eq!(read(), expected);
    assert_eq!(patches(), originals);

    // The same name is valid after reopening against its new ID. Only B/a is assigned.
    reopened.submit(&state, &apply).await.unwrap();
    let lists = state.commit.lock().await;
    assert_eq!(
        lists
            .changelists()
            .list_of(&change_key(b.to_str().unwrap(), "a.txt")),
        replacement
    );
    let mut after = before;
    after[1].2 = b"B selected edit\n".to_vec();
    assert_eq!(inspect(), after);
    assert_eq!(read(), expected);
    assert_eq!(patches(), originals);
}
