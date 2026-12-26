use super::*;
use crate::handlers::test_support::{commit_all, git, write, Cleanup};
use crate::test_state;

#[tokio::test]
async fn shelf_view_reads_only_exact_stored_blobs_from_the_selected_shelf_root() {
    let mut cleanup = Cleanup::new();
    let mut repo = |tag| {
        let source = cleanup.repo(tag);
        let dest = cleanup.dir(tag).join("project");
        std::fs::rename(source, &dest).unwrap();
        dest.canonicalize().unwrap()
    };
    let a = repo("shelf-view-a");
    let b = repo("shelf-view-b");
    let ra = a.to_str().unwrap();
    let rb = b.to_str().unwrap();
    let paths = ["nested/folder/first.txt", "nested/other/second.txt"];
    let state = test_state();
    let mut shelves = Vec::new();
    for (root, dir, prefix) in [(ra, &a, "A"), (rb, &b, "B")] {
        for path in paths {
            write(dir, path, &format!("{prefix} BASE {path}\n"));
        }
        commit_all(dir, "seed stored Shelf bases");
        write(dir, "added.txt", &format!("{prefix} no prior blob\n"));
        for path in paths {
            write(dir, path, &format!("{prefix} STORED {path}\n"));
        }
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let status = state.repos.get(root).unwrap().status();
        let mut changes = status.changes;
        changes.extend(status.unversioned);
        shelves.push(
            state
                .commit
                .lock()
                .await
                .shelve_changes(&changes, "same shelf", false)
                .await
                .unwrap()
                .remove(0),
        );
        for path in paths {
            write(
                dir,
                path,
                &format!("{prefix} UNSHELVED LATER WORK {path}\n"),
            );
        }
    }
    crate::handlers::app::set_active_repo(&state, rb).unwrap();
    assert_ne!(shelves[0].id, shelves[1].id);
    let list = state.commit.lock().await.shelf().list();
    let snapshot = |dir: &Path| {
        (
            git(dir, &["rev-parse", "HEAD"]),
            git(dir, &["ls-files", "-s"]),
            paths.map(|p| std::fs::read(dir.join(p)).unwrap()),
        )
    };
    let before = [snapshot(&a), snapshot(&b)];
    for (root, shelf, prefix, path) in [
        (ra, &shelves[0], "A", paths[0]),
        (ra, &shelves[0], "A", paths[1]),
        (rb, &shelves[1], "B", paths[1]),
    ] {
        let request = shelf_diff_request(
            &state,
            CommitShelfDiffParams {
                id: shelf.id.clone(),
                path: path.into(),
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(request.repo_root, root);
        assert_eq!(request.path, path);
        assert!(request.old_path.is_none());
        let diff = state
            .log
            .get_diff(
                root,
                path,
                request.before.as_deref().unwrap(),
                request.after.as_deref().unwrap(),
                3,
            )
            .await
            .unwrap();
        let diff = serde_json::to_value(diff).unwrap();
        assert_eq!(
            diff["hunks"][0]["lines"],
            json!([{"t":"-","s":format!("{prefix} BASE {path}")},{"t":"+","s":format!("{prefix} STORED {path}")}]),
        );
    }
    assert!(shelf_diff_request(
        &state,
        CommitShelfDiffParams {
            id: shelves[0].id.clone(),
            path: "added.txt".into()
        },
        false
    )
    .await
    .is_err());
    assert!(shelf_diff_request(
        &state,
        CommitShelfDiffParams {
            id: shelves[0].id.clone(),
            path: "nested/not-present.txt".into()
        },
        false
    )
    .await
    .is_err());
    assert_eq!(state.commit.lock().await.shelf().list(), list);
    assert_eq!([snapshot(&a), snapshot(&b)], before);
}
