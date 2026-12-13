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

#[tokio::test]
async fn local_patch_refuses_quoted_rebase_without_affecting_default_git_output() {
    let mut cleanup = Cleanup::new();
    let base = cleanup.dir("quoted-patch-base").canonicalize().unwrap();
    let root = base.join("repository");
    fs::rename(cleanup.repo("quoted-patch-fixture"), &root).unwrap();
    let repo = root.to_str().unwrap();
    let path = "needs\"quote.txt";
    git(&root, &["config", "core.quotePath", "true"]);
    write(&root, path, "base\n");
    commit_all(&root, "quoted filename baseline");
    write(&root, path, "edited\n");
    let original = git(&root, &["diff", "--", path]);
    assert!(original.starts_with("diff --git \"a/"), "{original}");
    let state = test_state();
    crate::handlers::app::open_repo(&state, repo).await.unwrap();
    let key = change_key(repo, path);
    let offered = changes_for_keys(
        &state.commit.lock().await.build_state().await.unwrap(),
        std::slice::from_ref(&key),
    );
    let output = base.join("must-not-be-created.patch");
    let mut payload = json!({"keys":[key],"toClipboard":false,"path":output,"basePath":base,"reverse":false,"encoding":"utf8"});
    let error = submit_local_patch(&state, &offered, &payload, |_| {
        panic!("clipboard called in file mode")
    })
    .await
    .unwrap_err();
    assert!(
        error.message.contains("quoted or ambiguous file paths"),
        "{error:?}"
    );
    assert!(!output.exists());
    payload["basePath"] = json!("");
    submit_local_patch(&state, &offered, &payload, |_| {
        panic!("clipboard called in file mode")
    })
    .await
    .unwrap();
    let patch = fs::read_to_string(&output).unwrap();
    assert_eq!(patch.lines().next(), original.lines().next());
    assert!(patch.contains("\n+edited\n"));
    assert_eq!(fs::read(root.join(path)).unwrap(), b"edited\n");
}

#[tokio::test]
async fn local_patch_refuses_the_real_git_admin_and_common_directories() {
    let mut cleanup = Cleanup::new();
    let base = cleanup.dir("patch-custom-gitdir").canonicalize().unwrap();
    let source = base.join("source");
    let admin = base.join("storage-with-no-git-component");
    let linked = base.join("linked");
    fs::rename(cleanup.repo("patch-custom-gitdir-repo"), &source).unwrap();
    git(
        &source,
        &["init", "-q", "--separate-git-dir", admin.to_str().unwrap()],
    );
    git(
        &source,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-fixture",
            linked.to_str().unwrap(),
        ],
    );
    write(&linked, "a.txt", "linked fixture change\n");

    let state = test_state();
    let root = linked.to_str().unwrap();
    crate::handlers::app::open_repo(&state, root).await.unwrap();
    let repo = state.repos.get(root).unwrap();
    assert_eq!(repo.common_dir().canonicalize().unwrap(), admin);
    assert_ne!(repo.git_dir(), repo.common_dir());
    let key = change_key(root, "a.txt");
    let offered = changes_for_keys(
        &state.commit.lock().await.build_state().await.unwrap(),
        std::slice::from_ref(&key),
    );
    let mut targets = vec![
        admin.join("do-not-create.patch"),
        repo.git_dir().join("no-per-worktree.patch"),
    ];
    #[cfg(unix)]
    {
        let alias = base.join("innocent-looking-alias");
        std::os::unix::fs::symlink(&admin, &alias).unwrap();
        targets.push(alias.join("no-alias.patch"));
    }
    for path in targets {
        let payload =
            json!({"keys":[key],"toClipboard":false,"path":path,"basePath":"","reverse":false});
        let result = submit_local_patch(&state, &offered, &payload, |_| {
            panic!("clipboard called in file mode")
        })
        .await;
        assert!(
            !path.exists(),
            "export must not create {} under real Git metadata",
            path.display()
        );
        assert!(result.unwrap_err().message.contains("outside Git metadata"));
    }
    let safe = base.join("valid.patch");
    submit_local_patch(
        &state,
        &offered,
        &json!({"keys":[key],"toClipboard":false,"path":safe,"basePath":"","reverse":false}),
        |_| panic!("clipboard called in file mode"),
    )
    .await
    .unwrap();
    assert!(fs::read_to_string(safe)
        .unwrap()
        .contains("+linked fixture change"));
    assert_eq!(
        fs::read(linked.join("a.txt")).unwrap(),
        b"linked fixture change\n"
    );
}
