use super::*;
use crate::handlers::test_support::{git, write, Cleanup};
use crate::test_state;
use rebased_core::commit::change_key;
use std::fs;

const PICK: &str = "dir/[x] note.txt";
const SIMILAR: &str = "dir/x note.txt";
const ALSO: &str = ":(glob)star*.txt";
const TRACKED: &str = "a.txt";

async fn pair(cleanup: &mut Cleanup, state: &AppState) -> (PathBuf, PathBuf) {
    let a = cleanup.repo("add-a").canonicalize().unwrap();
    let b = cleanup.repo("add-b").canonicalize().unwrap();
    for (i, dir) in [&a, &b].into_iter().enumerate() {
        write(dir, TRACKED, &format!("staged {i}\n"));
        git(dir, &["add", TRACKED]);
        for path in [PICK, SIMILAR, ALSO, TRACKED] {
            write(dir, path, &format!("work {i}: {path}\n"));
        }
        crate::handlers::app::open_repo(state, dir.to_str().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(state.active_root().as_deref(), b.to_str());
    (a, b)
}

fn key(dir: &Path, path: &str) -> String {
    change_key(dir.to_str().unwrap(), path)
}

fn snapshot(dir: &Path) -> (String, String, Vec<Vec<u8>>) {
    (
        git(dir, &["rev-parse", "HEAD"]),
        git(dir, &["ls-files", "--stage", "-z"]),
        [PICK, SIMILAR, ALSO, TRACKED]
            .iter()
            .filter(|path| dir.join(path).is_file())
            .map(|p| fs::read(dir.join(p)).unwrap())
            .collect(),
    )
}

#[tokio::test]
async fn add_only_selected_untracked_files_by_literal_name() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let first = snapshot(&a);
    let (head, index, files) = snapshot(&b);
    add_untracked(&state, &[key(&b, PICK), key(&b, ALSO)])
        .await
        .unwrap();
    assert_eq!(snapshot(&a), first);
    let (after, _, bytes) = snapshot(&b);
    assert_eq!((after, bytes), (head, files));
    assert_eq!(
        git(&b, &["ls-files", "--stage", "-z", "--", TRACKED]),
        index
    );
    assert_eq!(
        git(
            &b,
            &["diff", "--cached", "--name-only", "--diff-filter=A", "-z"]
        ),
        format!("{ALSO}\0{PICK}\0")
    );
    for path in [PICK, ALSO] {
        assert_eq!(
            git(&b, &["show", &format!(":{path}")]).as_bytes(),
            fs::read(b.join(path)).unwrap()
        );
    }
}

#[tokio::test]
async fn stale_tracked_or_ignored_selection_cannot_stage_any_of_the_batch() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    git(&b, &["--literal-pathspecs", "add", "--", PICK]);
    write(&b, PICK, "newer than the staged version");
    write(&b, ".gitignore", "dir/x note.txt\n");
    let before = (snapshot(&a), snapshot(&b));
    let index = fs::read(b.join(".git/index")).unwrap();
    for path in [PICK, SIMILAR] {
        let result = add_untracked(&state, &[key(&b, ALSO), key(&b, path)]).await;
        assert_eq!((snapshot(&a), snapshot(&b)), before, "staged {path}");
        assert_eq!(fs::read(b.join(".git/index")).unwrap(), index);
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn a_recreated_file_cannot_undo_a_staged_deletion() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    git(&b, &["restore", "--staged", "--", TRACKED]);
    git(&b, &["rm", "--cached", "--", TRACKED]);
    let before = (snapshot(&a), snapshot(&b));
    assert!(add_untracked(&state, &[key(&b, ALSO), key(&b, TRACKED)])
        .await
        .is_err());
    assert_eq!((snapshot(&a), snapshot(&b)), before);
}

#[tokio::test]
async fn empty_duplicate_stale_or_mixed_roots_reject_the_whole_batch() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    let before = (snapshot(&a), snapshot(&b));
    for keys in [
        vec![],
        vec![key(&b, ALSO), key(&b, ALSO)],
        vec![key(&b, ALSO), key(&b, "missing.txt")],
        vec![key(&b, PICK), key(&a, PICK)],
        vec![key(&a, PICK)],
    ] {
        assert!(add_untracked(&state, &keys).await.is_err());
        assert_eq!((snapshot(&a), snapshot(&b)), before);
    }
}

#[tokio::test]
async fn directory_replacement_cannot_stage_unlisted_children() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    fs::rename(b.join(PICK), b.join("moved")).unwrap();
    write(&b, &format!("{PICK}/child.txt"), "not selected");
    let before = (snapshot(&a), snapshot(&b));
    let result = add_untracked(&state, &[key(&b, ALSO), key(&b, PICK)]).await;
    assert_eq!((snapshot(&a), snapshot(&b)), before);
    assert!(result.is_err());
    assert_eq!(
        fs::read(b.join(PICK).join("child.txt")).unwrap(),
        b"not selected"
    );
}

#[tokio::test]
async fn adding_a_child_cannot_remove_an_indexed_parent() {
    let mut cleanup = Cleanup::new();
    let state = test_state();
    let (a, b) = pair(&mut cleanup, &state).await;
    fs::rename(b.join(TRACKED), b.join("moved")).unwrap();
    let child = format!("{TRACKED}/child.txt");
    write(&b, &child, "only child selected");
    state.commit.lock().await.refresh().await.unwrap();
    let before = (snapshot(&a), snapshot(&b));
    let result = add_untracked(&state, &[key(&b, ALSO), key(&b, &child)]).await;
    assert_eq!((snapshot(&a), snapshot(&b)), before);
    assert!(result.is_err());
}
