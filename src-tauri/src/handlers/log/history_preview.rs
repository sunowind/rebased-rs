//! Bind File History previews to the history tab and its selected rows.
use super::*;
use rebased_types::ChangeStatus::Renamed;

pub(super) async fn request(
    state: &AppState,
    tab_id: &str,
    args: &Value,
    id: &str,
) -> Result<DiffWindowRequest, RpcError> {
    let tab = state
        .log
        .tab(tab_id)
        .ok_or_else(|| invalid("The File History tab is closed"))?;
    let (root, path) = tab
        .history_file()
        .await
        .ok_or_else(|| invalid("Select a revision from the original File History file"))?;
    if args["root"].as_str() != Some(&root) || args["path"].as_str() != Some(&path) {
        return Err(invalid(
            "The selection does not match this File History tab",
        ));
    }
    let root = require_open_repo(state, &root)?;
    crate::handlers::validate_repo_content_path(&root, &path)?;
    let rows = args["hashes"]
        .as_array()
        .ok_or_else(|| invalid("Select a File History revision"))?;
    if rows.is_empty() || rows.len() > if id == "historyDiff" { 2 } else { 1 } {
        return Err(invalid(
            "Select one revision, or two revisions for Show Diff",
        ));
    }
    let cwd = Some(Path::new(&root));
    let exec = &state.executor;
    let mut hashes = Vec::new();
    for row in rows {
        let hash = row
            .as_str()
            .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("Select an exact File History revision"))?;
        if hashes.contains(&hash)
            || tab.loaded_commit_root(hash).await.as_deref() != Some(&root)
            || engine::rev_parse(exec, Path::new(&root), hash)
                .await
                .as_deref()
                != Some(hash)
        {
            return Err(invalid(
                "The selected revision is no longer visible in this File History",
            ));
        }
        hashes.push(hash);
    }
    let empty = exec
        .run(cwd, &["hash-object", "-t", "tree", "--stdin"])
        .await?;
    let empty = empty.stdout_utf8();
    let empty = empty.trim();
    let primary = hashes[0];
    if id == "historyShowFile" || id == "historyCompareWithLocal" {
        blob(exec, &root, primary, &path)
            .await?
            .ok_or_else(|| invalid("This revision has no file at the history path"))?;
        let (before, after) = if id == "historyShowFile" {
            (empty, primary)
        } else {
            require_local_diff_leaf(state, &root, &path).await?;
            (primary, "WORKTREE")
        };
        return Ok(DiffWindowRequest::diff(&root, &path, before, after));
    }
    let (before, after, old_path) = if let Some(other) = hashes.get(1) {
        let ancestor = async |old, new| {
            exec.run_with(
                cwd,
                &["merge-base", "--is-ancestor", old, new],
                rebased_core::exec::ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await
            .map(|out| out.exit_code == 0)
        };
        if ancestor(other, primary).await? {
            (*other, primary, None)
        } else if ancestor(primary, other).await? {
            (primary, *other, None)
        } else {
            return Err(invalid(
                "The two selected revisions are not on one File History lineage",
            ));
        }
    } else {
        let raw = exec
            .run(
                cwd,
                &["--no-replace-objects", "cat-file", "commit", primary],
            )
            .await?
            .stdout_utf8();
        let parents = raw
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent "))
            .collect::<Vec<_>>();
        let parent = match parents.as_slice() {
            [] => empty,
            [parent] if engine::rev_parse(exec, Path::new(&root), parent).await.as_deref() == Some(*parent) => parent,
            _ => return Err(invalid("Show Diff needs one available parent; merge commits and shallow boundaries are not supported")),
        };
        let names = exec
            .run(
                cwd,
                &[
                    "diff-tree",
                    "-r",
                    "-M",
                    "-z",
                    "--name-status",
                    "--no-commit-id",
                    parent,
                    primary,
                    "--",
                ],
            )
            .await?;
        let changes = rebased_core::log::parse_name_status(
            &root,
            std::str::from_utf8(&names.stdout)
                .map_err(|_| invalid("The selected revision has unsupported file names"))?,
        );
        let old_path = changes
            .into_iter()
            .find(|change| change.path == path && change.status == Renamed)
            .and_then(|change| change.old_path);
        return diff(state, &root, &path, parent, primary, old_path.as_deref()).await;
    };
    diff(state, &root, &path, before, after, old_path).await
}

async fn diff(
    state: &AppState,
    root: &str,
    path: &str,
    before: &str,
    after: &str,
    old_path: Option<&str>,
) -> Result<DiffWindowRequest, RpcError> {
    let left_path = old_path.unwrap_or(path);
    let left = blob(&state.executor, root, before, left_path).await?;
    let right = blob(&state.executor, root, after, path).await?;
    if let Some(old_path) = old_path {
        let before_blob =
            left.ok_or_else(|| invalid("The original path could not be found in the parent"))?;
        let after_blob =
            right.ok_or_else(|| invalid("The renamed path could not be found in the revision"))?;
        // Use the exact two blob objects; a literal two-path tree diff can also
        // include unrelated old/new paths at the opposite ends of the range.
        let mut request = DiffWindowRequest::diff(root, path, &before_blob, &after_blob);
        request.old_path = Some(old_path.to_owned());
        return Ok(request);
    }
    if left.is_none() && right.is_none() {
        return Err(invalid(
            "Neither revision contains the selected file history path",
        ));
    }
    Ok(DiffWindowRequest::diff(root, path, before, after))
}

pub(in crate::handlers) async fn blob(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    revision: &str,
    path: &str,
) -> Result<Option<String>, RpcError> {
    crate::handlers::validate_repo_content_path(root, path)?;
    let entry = exec
        .run(
            Some(Path::new(root)),
            &[
                "--no-replace-objects",
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                revision,
                "--",
                path,
            ],
        )
        .await?;
    if entry.stdout.is_empty() {
        return Ok(None);
    }
    let invalid_leaf = || invalid("The selected history path does not identify one regular file");
    let (meta, name) = std::str::from_utf8(&entry.stdout)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .and_then(|s| s.split_once('\t'))
        .ok_or_else(invalid_leaf)?;
    let oid = meta
        .strip_prefix("100644 blob ")
        .or_else(|| meta.strip_prefix("100755 blob "))
        .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(invalid_leaf)?;
    if name != path {
        return Err(invalid_leaf());
    }
    Ok(Some(format!("{oid}^{{blob}}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    const OLD: &str = "z/legacy.txt";
    const PATH: &str = "z/[target].txt";
    const ADJACENT: &str = "a/neighbor.txt";

    fn snapshot(repo: &Path) -> (String, Vec<u8>, [Vec<u8>; 2]) {
        (
            git(repo, &["show-ref", "--head"]),
            std::fs::read(repo.join(".git/index")).unwrap(),
            [PATH, ADJACENT].map(|p| std::fs::read(repo.join(p)).unwrap()),
        )
    }

    #[tokio::test]
    async fn previews_load_exact_b_paths_and_endpoints_without_git_writes() {
        if !isolated("handlers::log::history_preview::tests::previews_load_exact_b_paths_and_endpoints_without_git_writes") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let top = cleanup.dir("history-preview");
        let mut repos = Vec::new();
        for name in ["A", "B"] {
            let repo = top.join(name).join("project");
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-b", "main", "--template="]);
            let padding = "Shared content across the rename\n".repeat(16);
            write(&repo, OLD, &format!("{name} parent\n{padding}"));
            write(&repo, ADJACENT, &format!("{name} parent neighbor\n"));
            commit_all(&repo, "parent");
            git(&repo, &["mv", "--", OLD, PATH]);
            write(&repo, PATH, &format!("{name} renamed\n{padding}"));
            write(&repo, ADJACENT, &format!("{name} renamed neighbor\n"));
            commit_all(&repo, "rename");
            for version in ["intermediate", "head"] {
                write(&repo, PATH, &format!("{name} {version}\n{padding}"));
                write(&repo, ADJACENT, &format!("{name} {version} neighbor\n"));
                commit_all(&repo, version);
            }
            write(&repo, PATH, &format!("{name} index\n{padding}"));
            git(&repo, &["--literal-pathspecs", "add", "--", PATH]);
            write(&repo, PATH, &format!("{name} worktree\n{padding}"));
            repos.push(repo.canonicalize().unwrap());
        }
        let state = crate::test_state();
        let (a, b) = (&repos[0], &repos[1]);
        for repo in &repos {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(a.to_str().map(str::to_owned));
        let initial = repos.iter().map(|p| snapshot(p)).collect::<Vec<_>>();
        let init = open_tab(
            &state,
            json!({"mode":"history","repoRoots":[b],"paths":[PATH]}),
        )
        .await
        .unwrap();
        let tab = init["tabId"].as_str().unwrap();
        let rev = |at| git(b, &["rev-parse", at]).trim().to_owned();
        let head = rev("HEAD");
        let rename = rev("HEAD~2");
        let former = rev("HEAD~3");
        let selected = json!({"root": b, "path": PATH, "hashes":[rename]});
        let repo = b.to_str().unwrap();
        // Legacy behavior: for this commit the first changed file is unrelated.
        assert_eq!(
            resolve_action_path(&state, repo, &json!({}), std::slice::from_ref(&rename))
                .await
                .unwrap(),
            ADJACENT
        );
        for (mode, wanted, rejected) in [
            (
                "historyShowFile",
                vec!["B renamed"],
                vec!["B parent", "B worktree"],
            ),
            (
                "historyCompareWithLocal",
                vec!["B renamed", "B worktree"],
                vec!["B index"],
            ),
            (
                "historyDiff",
                vec!["B parent", "B renamed"],
                vec!["B head", "B worktree"],
            ),
        ] {
            let plan = request(&state, tab, &selected, mode).await.unwrap();
            assert_eq!((plan.repo_root.as_str(), plan.path.as_str()), (repo, PATH));
            assert_eq!(
                plan.old_path.as_deref(),
                (mode == "historyDiff").then_some(OLD)
            );
            let before = plan.before.as_deref().unwrap();
            let after = plan.after.as_deref().unwrap();
            let view = state
                .log
                .get_diff(repo, PATH, before, after, 0)
                .await
                .unwrap();
            let out = serde_json::to_string(&view).unwrap();
            for text in wanted {
                assert!(out.contains(text), "{mode}: {out}");
            }
            for text in rejected {
                assert!(!out.contains(text), "{mode}: {out}");
            }
            assert!(
                !out.contains("neighbor") && !out.contains("A "),
                "{mode}: {out}"
            );
            if mode == "historyDiff" {
                assert!(state
                    .log
                    .file_content(repo, PATH, Some(after))
                    .await
                    .unwrap()
                    .starts_with("B renamed\n"));
            }
        }
        let range = json!({"root":b,"path":PATH,"hashes":[rename,head]});
        let plan = request(&state, tab, &range, "historyDiff").await.unwrap();
        assert_eq!(plan.before.as_deref(), Some(rename.as_str()));
        assert_eq!(plan.after.as_deref(), Some(head.as_str()));
        let out = serde_json::to_string(
            &state
                .log
                .get_diff(repo, PATH, &rename, &head, 0)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            out.contains("B renamed") && out.contains("B head") && !out.contains("B intermediate")
        );
        for malformed in [
            json!({"root":a,"path":PATH,"hashes":[rename]}),
            json!({"root":b,"path":ADJACENT,"hashes":[rename]}),
            json!({"root":b,"path":PATH,"hashes":[git(a, &["rev-parse","HEAD"]).trim()]}),
            json!({"root":b,"path":PATH,"hashes":[former]}),
            json!({"root":b,"path":PATH,"hashes":[rename,rename]}),
            json!({"root":b,"path":PATH,"hashes":[rename,head,rev("HEAD^")]}),
            json!({"root":b,"path":PATH,"hashes":["HEAD"]}),
        ] {
            assert!(
                request(&state, tab, &malformed, "historyDiff")
                    .await
                    .is_err(),
                "{malformed}"
            );
        }
        assert_eq!(
            repos.iter().map(|p| snapshot(p)).collect::<Vec<_>>(),
            initial
        );
    }
}
