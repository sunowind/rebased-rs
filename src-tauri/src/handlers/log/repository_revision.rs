//! Read-only first changed file preview, not a repository browser or checkout.
use super::*;

pub(super) async fn request(
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<DiffWindowRequest, RpcError> {
    let unavailable = || invalid("Select one available revision in the original Log repository");
    let root = args["root"].as_str().ok_or_else(unavailable)?;
    if !args["path"].is_null() || !args["roots"].is_null() {
        return Err(unavailable());
    }
    let root = require_open_repo(state, root)?;
    let [hash] = args["hashes"]
        .as_array()
        .ok_or_else(unavailable)?
        .as_slice()
    else {
        return Err(unavailable());
    };
    let hash = hash
        .as_str()
        .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unavailable)?;
    let tab = state.log.tab(tab_id).ok_or_else(unavailable)?;
    if tab.is_file_history().await
        || tab.loaded_commit_root(hash).await.as_deref() != Some(&root)
        || engine::rev_parse(&state.executor, Path::new(&root), hash)
            .await
            .as_deref()
            != Some(hash)
    {
        return Err(unavailable());
    }
    let exec = &state.executor;
    let cwd = Some(Path::new(&root));
    let empty = exec
        .run(cwd, &["hash-object", "-t", "tree", "--stdin"])
        .await?
        .stdout_utf8();
    let empty = empty.trim();
    let raw = exec
        .run(cwd, &["--no-replace-objects", "cat-file", "commit", hash])
        .await?
        .stdout_utf8();
    let parent = raw
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("parent "))
        .unwrap_or(empty);
    if parent != empty
        && engine::rev_parse(exec, Path::new(&root), parent)
            .await
            .as_deref()
            != Some(parent)
    {
        return Err(invalid(
            "The first parent is unavailable; deepen the repository to preview this revision",
        ));
    }
    // Disable rename detection so the historical destination is selected, not
    // a removed old name. Deletions have no file in the chosen snapshot.
    let names = exec
        .run(
            cwd,
            &[
                "--no-replace-objects",
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--no-commit-id",
                "--name-only",
                "--diff-filter=AMT",
                parent,
                hash,
                "--",
            ],
        )
        .await?;
    let names = std::str::from_utf8(&names.stdout)
        .map_err(|_| invalid("This revision has file names that cannot be shown safely"))?;
    for path in names.split_terminator('\0') {
        let entry = exec
            .run(
                cwd,
                &[
                    "--no-replace-objects",
                    "--literal-pathspecs",
                    "ls-tree",
                    "-z",
                    hash,
                    "--",
                    path,
                ],
            )
            .await?;
        let entry = std::str::from_utf8(&entry.stdout)
            .ok()
            .and_then(|s| s.strip_suffix('\0'))
            .and_then(|s| s.split_once('\t'));
        if matches!(entry, Some((headers, name)) if name == path &&
            (headers.starts_with("100644 blob ") || headers.starts_with("100755 blob ")))
        {
            crate::handlers::validate_repo_content_path(&root, path)?;
            // The explicit tree pair selects raw data in the standalone Diff.
            // No configured external converter is allowed to reinterpret it.
            return Ok(DiffWindowRequest::diff(
                &root,
                path,
                &format!("{empty}^{{tree}}"),
                &format!("{hash}^{{tree}}"),
            ));
        }
    }
    Err(invalid(
        "No changed regular file exists at this revision to preview",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    const TARGET: &str = "b/[first].txt";
    const ADJACENT: &str = "z/neighbor.txt";

    fn snapshot(repo: &Path) -> (String, String, Vec<u8>, Vec<u8>) {
        (
            git(repo, &["show-ref", "--head"]),
            git(repo, &["count-objects", "-v"]),
            std::fs::read(repo.join(".git/index")).unwrap(),
            std::fs::read(repo.join(TARGET)).unwrap(),
        )
    }

    #[tokio::test]
    async fn first_file_preview_is_read_only_and_keeps_shared_sha_bound_to_selected_clone() {
        if !isolated("handlers::log::repository_revision::tests::first_file_preview_is_read_only_and_keeps_shared_sha_bound_to_selected_clone") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let top = cleanup.dir("repository-revision");
        let a = top.join("A").join("project");
        let b = top.join("B").join("project");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        git(&a, &["init", "-b", "main", "--template="]);
        write(&a, ".gitattributes", "*.txt diff=raw-preview\n");
        write(&a, "a/deleted.txt", "old deleted neighbor\n");
        write(&a, TARGET, "original first\n");
        write(&a, ADJACENT, "original neighbor\n");
        commit_all(&a, "base");
        let initial = git(&a, &["rev-parse", "HEAD"]).trim().to_owned();
        std::fs::remove_file(a.join("a/deleted.txt")).unwrap();
        write(&a, TARGET, "historical first only\n");
        write(&a, ADJACENT, "historical adjacent only\n");
        commit_all(&a, "shared historic");
        let sha = git(&a, &["rev-parse", "HEAD"]).trim().to_owned();
        git(
            &top,
            &[
                "clone",
                "--local",
                "--no-hardlinks",
                a.to_str().unwrap(),
                b.to_str().unwrap(),
            ],
        );
        assert_eq!(git(&b, &["rev-parse", "HEAD"]).trim(), sha);
        std::fs::remove_file(b.join(ADJACENT)).unwrap();
        commit_all(&b, "deletion only");
        let deleted = git(&b, &["rev-parse", "HEAD"]).trim().to_owned();
        for (root, side) in [(&a, "A"), (&b, "B")] {
            // If Git tried to launch a converter, this invalid synthetic path
            // would fail instead of displaying the committed bytes.
            git(
                root,
                &[
                    "config",
                    "diff.raw-preview.textconv",
                    root.join("no-such-fixture-converter").to_str().unwrap(),
                ],
            );
            write(root, TARGET, &format!("{side} staged\n"));
            git(root, &["--literal-pathspecs", "add", "--", TARGET]);
            write(root, TARGET, &format!("{side} working tree\n"));
        }
        let a = a.canonicalize().unwrap();
        let b = b.canonicalize().unwrap();
        let before = [snapshot(&a), snapshot(&b)];
        let state = crate::test_state();
        for root in [&a, &b] {
            state.repos.open(root).await.unwrap().unwrap();
        }
        state.set_active_root(a.to_str().map(str::to_owned));
        let tab_a = open_tab(&state, json!({"mode":"log","repoRoots":[a]}))
            .await
            .unwrap();
        let tab_b = open_tab(&state, json!({"mode":"log","repoRoots":[b]}))
            .await
            .unwrap();
        let a_tab = tab_a["tabId"].as_str().unwrap();
        let b_tab = tab_b["tabId"].as_str().unwrap();
        let args = json!({"root":b,"hashes":[sha]});
        let selected = request(&state, b_tab, &args).await.unwrap();
        let other = request(&state, a_tab, &json!({"root":a,"hashes":[sha]}))
            .await
            .unwrap();
        assert_eq!(other.repo_root, a.to_str().unwrap());
        assert_ne!(selected.repo_root, other.repo_root);
        assert_ne!(selected.stable_id(), other.stable_id());
        assert_eq!(selected.repo_root, b.to_str().unwrap());
        assert_eq!(selected.path, TARGET);
        assert_eq!(
            selected.after.as_deref(),
            Some(format!("{sha}^{{tree}}").as_str())
        );
        assert_eq!(
            selected.before.as_deref(),
            Some(format!("{}^{{tree}}", rebased_core::log::EMPTY_TREE).as_str())
        );
        assert!(request(&state, a_tab, &args).await.is_err());
        let preview = state
            .log
            .get_diff(
                &selected.repo_root,
                &selected.path,
                selected.before.as_deref().unwrap(),
                selected.after.as_deref().unwrap(),
                0,
            )
            .await
            .unwrap();
        let full = state
            .log
            .file_content(
                &selected.repo_root,
                &selected.path,
                selected.after.as_deref(),
            )
            .await
            .unwrap();
        assert_eq!(full, "historical first only\n");
        let text = serde_json::to_string(&preview).unwrap();
        assert!(text.contains("historical first only"), "{text}");
        for prohibited in [
            "historical adjacent",
            "old deleted neighbor",
            "working tree",
            "staged",
        ] {
            assert!(!text.contains(prohibited), "{text}");
        }
        assert_eq!(
            request(&state, b_tab, &json!({"root":b,"hashes":[initial]}))
                .await
                .unwrap()
                .path,
            ".gitattributes"
        );
        for bad in [
            json!({"root":a,"hashes":[sha]}),
            json!({"hashes":[sha]}),
            json!({"root":b,"hashes":[sha,deleted]}),
            json!({"root":b,"hashes":["HEAD"]}),
            json!({"root":b,"hashes":[sha],"path":ADJACENT}),
        ] {
            assert!(request(&state, b_tab, &bad).await.is_err(), "{bad}");
        }
        let error = request(&state, b_tab, &json!({"root":b,"hashes":[deleted]}))
            .await
            .unwrap_err();
        assert!(
            error.message.contains("No changed regular file"),
            "{error:?}"
        );
        assert_eq!([snapshot(&a), snapshot(&b)], before);
    }
}
