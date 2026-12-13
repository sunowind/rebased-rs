use super::*;
use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

const TARGET: &str = "z/sub/same.txt";
const NEIGHBOR: &str = "a/neighbor.txt";

fn snapshot(repo: &Path) -> (String, Vec<u8>, [Vec<u8>; 2]) {
    (
        git(repo, &["show-ref", "--head"]),
        std::fs::read(repo.join(".git/index")).unwrap(),
        [NEIGHBOR, TARGET].map(|path| std::fs::read(repo.join(path)).unwrap()),
    )
}

#[tokio::test]
async fn changes_to_parents_retain_each_real_b_parent_and_its_selected_file_bytes() {
    if !isolated("handlers::log::parent_preview_tests::changes_to_parents_retain_each_real_b_parent_and_its_selected_file_bytes") {
        return;
    }
    let mut cleanup = Cleanup::new();
    let parent = cleanup.dir("changed-files-parents");
    let mut repos = Vec::new();
    for name in ["A", "B"] {
        let root = parent.join(name).join("project");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-b", "main", "--template="]);
        let record = |version: &str| {
            for path in [NEIGHBOR, TARGET] {
                write(&root, path, &format!("{name} {version} {path}\n"));
            }
            commit_all(&root, version);
        };
        record("base");
        git(&root, &["switch", "-c", "side"]);
        record("second parent");
        git(&root, &["switch", "main"]);
        record("first parent");
        git(
            &root,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "side"],
        );
        record("merge result");
        write(&root, TARGET, &format!("{name} staged\n"));
        git(&root, &["add", "--", TARGET]);
        write(&root, TARGET, &format!("{name} working tree\n"));
        repos.push(root.canonicalize().unwrap());
    }
    let state = crate::test_state();
    let (a, b) = (&repos[0], &repos[1]);
    for root in &repos {
        state.repos.open(root).await.unwrap().unwrap();
    }
    state.set_active_root(a.to_str().map(str::to_owned));
    let before = repos.iter().map(|r| snapshot(r)).collect::<Vec<_>>();
    let sha = |rev| git(b, &["rev-parse", rev]).trim().to_owned();
    let merge = sha("HEAD");
    let parents = [sha("HEAD^1"), sha("HEAD^2")];
    let repo = b.to_str().unwrap();
    let init = open_tab(&state, json!({"repoRoots":[b],"mode":"log","multi":true}))
        .await
        .unwrap();
    let tab_id = init["tabId"].as_str().unwrap();
    let result = tab_call(
        &state,
        tab_id,
        "details",
        json!({"hashes":[merge],"toParents":true}),
    )
    .await
    .unwrap();
    assert_eq!(result["right"], merge);
    let groups = result["toParents"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    for (i, group) in groups.iter().enumerate() {
        assert_eq!(group["parent"], parents[i]);
        let changes = group["changes"].as_array().unwrap();
        assert_eq!(
            changes
                .iter()
                .map(|c| c["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [NEIGHBOR, TARGET]
        );
        assert!(changes
            .iter()
            .all(|c| c["root"] == repo && c["status"] == "M"));
        let path = changes[1]["path"].as_str().unwrap();
        let pair = state
            .log
            .get_diff(
                repo,
                path,
                group["parent"].as_str().unwrap(),
                result["right"].as_str().unwrap(),
                0,
            )
            .await
            .unwrap();
        let text = serde_json::to_string(&pair).unwrap();
        let expected = ["first parent", "second parent"];
        assert!(
            text.contains(&format!("B {} {path}", expected[i])),
            "{text}"
        );
        assert!(text.contains(&format!("B merge result {path}")), "{text}");
        for unrelated in [expected[1 - i], "neighbor", "staged", "working tree", "A "] {
            assert!(!text.contains(unrelated), "{text}");
        }
    }
    let combined = tab_call(
        &state,
        tab_id,
        "details",
        json!({"hashes":[merge],"toParents":false}),
    )
    .await
    .unwrap();
    assert!(combined["toParents"].is_null());
    assert_eq!(
        repos.iter().map(|r| snapshot(r)).collect::<Vec<_>>(),
        before
    );
}
