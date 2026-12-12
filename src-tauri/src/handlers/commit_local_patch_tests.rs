use super::*;
use crate::handlers::test_support::{commit_all, git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::change_key;
use std::{fs, sync::Mutex};

#[tokio::test]
async fn local_patch_dialog_confines_output_mode_selection_reverse_and_cancel() {
    let mut cleanup = Cleanup::new();
    let base = cleanup.dir("local-patch-base").canonicalize().unwrap();
    let a = base.join("A");
    let b = base.join("B");
    fs::rename(cleanup.repo("local-patch-fixture-a"), &a).unwrap();
    fs::rename(cleanup.repo("local-patch-fixture-b"), &b).unwrap();
    let ra = a.to_str().unwrap();
    let rb = b.to_str().unwrap();
    write(&a, "a.txt", "-- a/body content, not a header\n");
    write(&a, "neighbor.txt", "unchanged-neighbor-base\n");
    commit_all(&a, "fixture baseline");
    write(&a, "a.txt", "++ b/replacement, not a header\n");
    write(&a, "neighbor.txt", "neighbor-not-selected\n");
    write(&b, "a.txt", "other-root-not-offered\n");
    let state = Arc::new(test_state());
    for root in [ra, rb] {
        crate::handlers::app::open_repo(&state, root).await.unwrap();
    }
    crate::handlers::app::set_active_repo(&state, rb).unwrap();
    let a_key = change_key(ra, "a.txt");
    let b_key = change_key(rb, "a.txt");
    let offered = changes_for_keys(
        &state.commit.lock().await.build_state().await.unwrap(),
        &[a_key.clone(), change_key(ra, "neighbor.txt")],
    );
    let clipboard = Arc::new(Mutex::new("CLIPBOARD SENTINEL".to_string()));
    let output = base.join("chosen.patch");
    let existing = base.join("existing.patch");
    fs::write(&existing, b"DO NOT CHANGE").unwrap();
    let open = || {
        let state_for_submit = Arc::clone(&state);
        let clipboard = Arc::clone(&clipboard);
        let offered = offered.clone();
        let methods = dialog::submit_operation(move |payload| {
            let state = Arc::clone(&state_for_submit);
            let clipboard = Arc::clone(&clipboard);
            let offered = offered.clone();
            async move {
                submit_local_patch(&state, &offered, &payload, move |patch| {
                    *clipboard.lock().unwrap() = patch.to_owned();
                    Ok(())
                })
                .await?;
                Ok(Value::Null)
            }
        });
        state.dialogs.open("commit.createPatch", Some(methods))
    };
    let snapshot = |repo: &Path| {
        (
            git(repo, &["rev-parse", "HEAD"]),
            git(repo, &["ls-files", "-s"]),
            fs::read(repo.join("a.txt")).unwrap(),
        )
    };
    let before = [snapshot(&a), snapshot(&b)];
    let payload = |keys: Value, clip: bool, path: &Path, reverse: bool| {
        json!({
            "keys": keys, "toClipboard": clip, "path": path, "basePath": base, "reverse": reverse, "encoding": "utf8"
        })
    };
    for clip in [false, true] {
        let (id, _closed) = open();
        assert_eq!(
            dialog::call_core(&state, &id, "cancel", Value::Null)
                .await
                .unwrap(),
            dialog::DialogCall::Resolved
        );
        assert!(dialog::call_core(
            &state,
            &id,
            "submit",
            payload(json!([&a_key]), clip, &output, true)
        )
        .await
        .is_err());
        assert!(!output.exists());
        assert_eq!(*clipboard.lock().unwrap(), "CLIPBOARD SENTINEL");
    }

    #[cfg(unix)]
    let aliases = {
        let link = base.join("output-link.patch");
        std::os::unix::fs::symlink(&existing, &link).unwrap();
        let metadata_link = base.join("metadata-alias");
        std::os::unix::fs::symlink(a.join(".git"), &metadata_link).unwrap();
        [link, metadata_link.join("never.patch")]
    };
    #[cfg(unix)]
    for path in &aliases {
        let (id, _closed) = open();
        assert!(dialog::call_core(
            &state,
            &id,
            "submit",
            payload(json!([&a_key]), false, path, false)
        )
        .await
        .is_err());
    }
    assert!(!a.join(".git/never.patch").exists());

    let (id, _closed) = open();
    for request in [
        payload(json!([]), true, &output, false),
        payload(json!([&a_key, 42]), true, &output, false),
        payload(json!([&b_key]), true, &output, false),
        payload(json!([&a_key]), false, Path::new(""), false),
        payload(json!([&a_key]), false, &existing, false),
    ] {
        assert!(dialog::call_core(&state, &id, "submit", request)
            .await
            .is_err());
        assert!(state.dialogs.is_pending(&id));
        assert!(!output.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"DO NOT CHANGE");
        assert_eq!(*clipboard.lock().unwrap(), "CLIPBOARD SENTINEL");
    }

    let (id, _closed) = open();
    dialog::call_core(
        &state,
        &id,
        "submit",
        payload(json!([&a_key]), false, &output, false),
    )
    .await
    .unwrap();
    let forward = fs::read_to_string(&output).unwrap();
    assert!(forward.contains("diff --git a/A/a.txt b/A/a.txt"));
    assert!(forward.contains("\n--- a/body content, not a header\n"));
    assert!(forward.contains("\n+++ b/replacement, not a header\n"));
    assert!(
        !forward.contains("neighbor-not-selected") && !forward.contains("other-root-not-offered")
    );
    assert_eq!(*clipboard.lock().unwrap(), "CLIPBOARD SENTINEL");
    git(
        &base,
        &["apply", "--check", "--reverse", output.to_str().unwrap()],
    );

    let (id, _closed) = open();
    dialog::call_core(
        &state,
        &id,
        "submit",
        payload(json!([a_key]), true, &existing, true),
    )
    .await
    .unwrap();
    let reverse = clipboard.lock().unwrap().clone();
    assert!(reverse.contains("diff --git b/A/a.txt a/A/a.txt"));
    assert!(reverse.contains("\n-++ b/replacement, not a header\n"));
    assert!(reverse.contains("\n+-- a/body content, not a header\n"));
    assert!(
        !reverse.contains("neighbor-not-selected") && !reverse.contains("other-root-not-offered")
    );
    assert_eq!(fs::read(&existing).unwrap(), b"DO NOT CHANGE");
    // Same pathname in two selected repositories is safe only under an explicit common base.
    let both = changes_for_keys(
        &state.commit.lock().await.build_state().await.unwrap(),
        &[change_key(ra, "a.txt"), b_key.clone()],
    );
    let mut exported = String::new();
    let mut both_request = payload(
        json!([change_key(ra, "a.txt"), &b_key]),
        true,
        &existing,
        false,
    );
    for bad_base in [json!(""), json!(&a), json!(&b)] {
        both_request["basePath"] = bad_base;
        assert!(submit_local_patch(&state, &both, &both_request, |patch| {
            exported.push_str(patch);
            Ok(())
        })
        .await
        .is_err());
        assert!(exported.is_empty());
    }
    both_request["basePath"] = json!(&base);
    submit_local_patch(&state, &both, &both_request, |patch| {
        exported.push_str(patch);
        Ok(())
    })
    .await
    .unwrap();
    assert!(exported.contains("diff --git a/A/a.txt b/A/a.txt"));
    assert!(exported.contains("diff --git a/B/a.txt b/B/a.txt"));
    assert!(exported.contains("+other-root-not-offered"));
    assert!(!exported.contains("neighbor-not-selected"));
    assert_eq!([snapshot(&a), snapshot(&b)], before);
}
