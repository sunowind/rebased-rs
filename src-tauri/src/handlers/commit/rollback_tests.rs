use super::*;
use crate::handlers::test_support::{commit_all, git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::change_key;
use std::fs;

const PICK: &str = "src/nested/chosen[1].txt";
const KEEP: &str = "src/nested/chosen1.txt";
const ADD: &str = "new/added.txt";
const COPY: &str = "new/copied.txt";
const SOURCE: &str = "source.txt";
const PATHS: [&str; 5] = [PICK, KEEP, ADD, COPY, SOURCE];

async fn pair(cleanup: &mut Cleanup, state: &AppState) -> (PathBuf, PathBuf) {
    let a = cleanup.repo("rollback-dialog-a").canonicalize().unwrap();
    let b = cleanup.repo("rollback-dialog-b").canonicalize().unwrap();
    for dir in [&a, &b] {
        git(dir, &["config", "status.renames", "copies"]);
        for p in [PICK, KEEP, SOURCE] {
            write(dir, p, &format!("original: {p}\n"));
        }
        commit_all(dir, "fixture");
        write(dir, COPY, &format!("original: {SOURCE}\n"));
        for p in [PICK, KEEP, ADD, SOURCE] {
            write(dir, p, &format!("staged: {p}\n"));
        }
        git(dir, &["add", "-A"]);
        for p in [PICK, KEEP, SOURCE] {
            write(dir, p, &format!("local: {p}\n"));
        }
        crate::handlers::app::open_repo(state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    (a, b)
}

fn key(dir: &Path, path: &str) -> String {
    change_key(dir.to_str().unwrap(), path)
}

fn snapshot(dir: &Path, except: &[&str]) -> (String, String, Vec<Vec<u8>>) {
    let paths: Vec<_> = PATHS.into_iter().filter(|p| !except.contains(p)).collect();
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

async fn open(state: &Arc<AppState>, a: &Path) -> String {
    let keys = [PICK, KEEP, ADD, COPY].map(|p| key(a, p));
    let (props, plan) = prepare_rollback(state, keys.to_vec()).await.unwrap();
    assert_eq!(props["selected"], json!(keys));
    assert_eq!(props["files"][2]["status"], "A");
    assert_eq!(props["files"][3]["status"], "C");
    let plan = Arc::new(plan);
    let weak = Arc::downgrade(state);
    let methods = dialog::submit_operation(move |payload| {
        let plan = Arc::clone(&plan);
        let state = weak.upgrade().unwrap();
        async move { apply_rollback(&state, &plan, payload).await }
    });
    state.dialogs.open("commit.rollback", Some(methods)).0
}

#[tokio::test]
async fn rollback_cancel_and_narrow_submit_preserve_unselected_entries() {
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a, &[]), snapshot(&b, &[]));
    let id = open(&state, &a).await;
    // B031/B042: while the dialog is still waiting, preparing Rollback
    // may inspect the selected files, but must not change either repository.
    assert!(state.dialogs.is_pending(&id));
    assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    dialog::call_core(&state, &id, "cancel", Value::Null)
        .await
        .unwrap();
    assert!(!state.dialogs.is_pending(&id));
    assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    let id = open(&state, &a).await;
    for keys in [
        vec![],
        vec![key(&a, PICK)], // M alone cannot authorize deletion
        vec![key(&a, ADD), key(&a, ADD)],
        vec![key(&a, PICK), key(&b, ADD)],
        vec![key(&a, PICK), key(&a, SOURCE)],
    ] {
        assert!(dialog::call_core(
            &state,
            &id,
            "submit",
            json!({"keys":keys,"deleteAdded":true})
        )
        .await
        .is_err());
        assert!(state.dialogs.is_pending(&id));
        assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    }
    // An excluded file can change while the dialog is open.
    write(&a, KEEP, "newer edit outside the chosen subset\n");
    let untouched = (snapshot(&a, &[PICK]), snapshot(&b, &[]));
    dialog::call_core(
        &state,
        &id,
        "submit",
        json!({"keys":[key(&a,PICK)],"deleteAdded":false}),
    )
    .await
    .unwrap();
    assert!(!state.dialogs.is_pending(&id));
    let expected = git(&a, &["show", &format!("HEAD:{PICK}")]);
    assert_eq!(git(&a, &["show", &format!(":{PICK}")]), expected);
    assert_eq!(fs::read(a.join(PICK)).unwrap(), expected.as_bytes());
    assert_eq!((snapshot(&a, &[PICK]), snapshot(&b, &[])), untouched);
}

#[tokio::test]
async fn rollback_add_and_copy_only_remove_the_selected_local_copies_on_explicit_opt_in() {
    for delete in [true, false] {
        let mut cleanup = Cleanup::new();
        let state = Arc::new(test_state());
        let (a, b) = pair(&mut cleanup, &state).await;
        let before = (snapshot(&a, &[ADD, COPY]), snapshot(&b, &[]));
        let added = [ADD, COPY].map(|p| fs::read(a.join(p)).unwrap());
        let id = open(&state, &a).await;
        dialog::call_core(
            &state,
            &id,
            "submit",
            json!({"keys":[key(&a,ADD),key(&a,COPY)],"deleteAdded":delete}),
        )
        .await
        .unwrap();
        assert_eq!(git(&a, &["ls-files", "--stage", "--", ADD, COPY]), "");
        for (p, bytes) in [ADD, COPY].into_iter().zip(added) {
            if delete {
                assert!(!a.join(p).exists());
            } else {
                assert_eq!(fs::read(a.join(p)).unwrap(), bytes);
            }
        }
        assert_eq!((snapshot(&a, &[ADD, COPY]), snapshot(&b, &[])), before);
    }
}

#[tokio::test]
async fn rollback_rejects_a_replaced_added_file_before_touching_the_other_selection() {
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    let id = open(&state, &a).await;
    write(&a, "replacement", "new, unsaved after opening\n");
    fs::rename(a.join("replacement"), a.join(ADD)).unwrap();
    git(&a, &["add", "--", ADD]);
    let before = (snapshot(&a, &[]), snapshot(&b, &[]));
    let result = dialog::call_core(
        &state,
        &id,
        "submit",
        json!({"keys":[key(&a,PICK),key(&a,ADD)],"deleteAdded":true}),
    )
    .await;
    assert!(a.join(ADD).exists(), "Rollback deleted the replacement");
    assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    assert!(result.is_err());
    assert!(state.dialogs.is_pending(&id));
}

#[tokio::test]
async fn rollback_rejects_index_only_changes_and_same_content_replacements() {
    let mut cleanup = Cleanup::new();
    let state = Arc::new(test_state());
    let (a, b) = pair(&mut cleanup, &state).await;
    for replace in [false, true] {
        let id = open(&state, &a).await;
        if replace {
            fs::copy(a.join(ADD), a.join("replacement")).unwrap();
            fs::rename(a.join("replacement"), a.join(ADD)).unwrap();
        } else {
            // Keep the MM status and worktree metadata, replace only the staged blob.
            let oid = git(&a, &["rev-parse", &format!(":{KEEP}")]);
            git(
                &a,
                &["update-index", "--cacheinfo", "100644", oid.trim(), PICK],
            );
        }
        let before = (snapshot(&a, &[]), snapshot(&b, &[]));
        assert!(dialog::call_core(
            &state,
            &id,
            "submit",
            json!({"keys":[key(&a,ADD),key(&a,PICK)],"deleteAdded":true})
        )
        .await
        .is_err());
        assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
        dialog::call_core(&state, &id, "cancel", Value::Null)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn git_submenu_rollback_keeps_the_literal_scope_even_when_checkout_changes() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let pick = key(&b, PICK);
    let before = (snapshot(&a, &[]), snapshot(&b, &[]));
    // The checked neighbor and the identically named file in A are not
    // authorized by the one tracked B row in the mixed menu selection.
    let (props, plan) = prepare_rollback(&state, vec![pick.clone()]).await.unwrap();
    assert_eq!(props["selected"], json!([pick]));
    let shown = props["files"].as_array().unwrap();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["root"], b.to_str().unwrap());
    assert_eq!(shown[0]["path"], PICK);
    for wrong in [key(&a, PICK), key(&b, KEEP)] {
        assert!(
            apply_rollback(&state, &plan, json!({"keys":[wrong],"deleteAdded":false}))
                .await
                .is_err()
        );
        assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    }
    // Keep HEAD, both blobs, the literal path and all worktree bytes identical.
    git(&b, &["checkout", "-qb", "another-checkout"]);
    assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
    assert!(
        apply_rollback(&state, &plan, json!({"keys":[pick],"deleteAdded":false}))
            .await
            .is_err()
    );
    assert_eq!(
        git(&b, &["branch", "--show-current"]).trim(),
        "another-checkout"
    );
    assert_eq!((snapshot(&a, &[]), snapshot(&b, &[])), before);
}
