use super::*;
use crate::handlers::test_support::{git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::change_key;
use std::fs;

const TRACKED: &str = "a.txt";
const LOCAL: &str = "dir/[x] local.txt";
const NEIGHBOR: &str = "dir/x local.txt";

async fn pair(cleanup: &mut Cleanup, state: &AppState) -> (PathBuf, PathBuf) {
    let parent = cleanup.dir("delete-confirmation").canonicalize().unwrap();
    let repos = ["A", "B"].map(|name| parent.join(name).join("repo"));
    for (i, repo) in repos.iter().enumerate() {
        fs::create_dir_all(repo.parent().unwrap()).unwrap();
        fs::rename(cleanup.repo("delete-seed"), repo).unwrap();
        for path in [TRACKED, NEIGHBOR] {
            write(repo, path, &format!("{i} staged: {path}\n"));
        }
        git(repo, &["add", "-A"]);
        for path in [TRACKED, LOCAL, NEIGHBOR] {
            write(repo, path, &format!("{i} work: {path}\n"));
        }
        crate::handlers::app::open_repo(state, repo.to_str().unwrap())
            .await
            .unwrap();
    }
    let [a, b] = repos;
    (a, b)
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    head: String,
    index: String,
    neighbor: Vec<u8>,
    targets: [Option<Vec<u8>>; 2],
}

fn snapshot(repo: &Path) -> Snapshot {
    Snapshot {
        head: git(repo, &["rev-parse", "HEAD"]),
        index: git(repo, &["ls-files", "--stage", "-z"]),
        neighbor: fs::read(repo.join(NEIGHBOR)).unwrap(),
        targets: [TRACKED, LOCAL].map(|path| {
            let p = repo.join(path);
            p.try_exists().unwrap().then(|| fs::read(p).unwrap())
        }),
    }
}

// Share the exact props and button payloads with the rendered DialogView test.
// Replace only the disposable root; the rest must match the production request.
async fn respond(
    state: &AppState,
    repo: &Path,
    response: &str,
    pending: impl FnOnce(),
) -> Result<(), RpcError> {
    let root = repo.to_str().unwrap();
    let keys = [TRACKED, LOCAL, TRACKED].map(|path| change_key(root, path));
    let mut shown = false;
    let result = confirmed_delete_files(state, &keys, |props| {
        shown = true;
        async move {
            let mut fixture: Value = serde_json::from_str(include_str!(
                "../../../../web/src/dialog/__tests__/deleteConfirmation.json"
            ))
            .unwrap();
            fixture["props"]["details"] = json!(fixture["props"]["details"]
                .as_str()
                .unwrap()
                .replace("/A/repo", root));
            assert_eq!(props, fixture["props"]);
            let (id, result) = state.dialogs.open("confirm", None);
            pending();
            let (method, payload) = match response {
                "Cancel" | "Delete" => ("submit", fixture[response].clone()),
                "cancel" | "close" => (response, Value::Null),
                _ => unreachable!(),
            };
            dialog::call_core(state, &id, method, payload)
                .await
                .unwrap();
            assert!(!state.dialogs.is_pending(&id));
            // A delayed Delete after a dismissal cannot change the outcome.
            assert!(
                dialog::call_core(state, &id, "submit", fixture["Delete"].clone())
                    .await
                    .is_err()
            );
            Ok(result.await.unwrap())
        }
    })
    .await;
    assert!(shown, "no dialog was presented");
    result
}

#[tokio::test]
async fn cancel_button_and_dismissals_preserve_every_file_and_index() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a), snapshot(&b));
    for response in ["Cancel", "cancel", "close"] {
        respond(&state, &a, response, || {}).await.unwrap();
        assert_eq!((snapshot(&a), snapshot(&b)), before);
    }
}

#[tokio::test]
async fn delete_button_unlinks_both_listed_files_not_their_index_or_neighbors() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let mut expected = snapshot(&a);
    let other = snapshot(&b);
    assert!(expected.targets.iter().all(Option::is_some));
    expected.targets = [None, None];
    respond(&state, &a, "Delete", || {}).await.unwrap();
    assert_eq!(snapshot(&a), expected);
    assert_eq!(snapshot(&b), other);
}

#[tokio::test]
async fn directory_replacement_rejects_delete_before_unlinking_the_first_file() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a), snapshot(&b));
    let moved = a.join("moved.txt");
    let selected = a.join(LOCAL);
    let err = respond(&state, &a, "Delete", || {
        fs::rename(&selected, &moved).unwrap();
        write(&selected, "child.txt", "unselected");
    })
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid");
    assert_eq!(fs::read(selected.join("child.txt")).unwrap(), b"unselected");
    // Undo only the simulated external change to compare both original worktrees.
    fs::rename(&selected, a.join("displaced-directory")).unwrap();
    fs::rename(&moved, &selected).unwrap();
    assert_eq!((snapshot(&a), snapshot(&b)), before);
}
