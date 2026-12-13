use crate::errors::invalid;
use crate::rpc::RpcError;
use crate::AppState;
use rebased_core::ops::engine::RunOptions;
use rebased_core::ops::remote::{self, FetchRemote};
use serde_json::Value;
use std::path::Path;

/// The palette displays one root; the Log toolbar supplies one nested root per tab repository.
/// Neither is the workspace-wide branches.fetch command. Never fall back to the active root.
pub(in crate::handlers) async fn fetch_selected(
    state: &AppState,
    params: &Value,
    tab_id: Option<&str>,
) -> Result<Value, RpcError> {
    let target = if tab_id.is_some() {
        &params["args"]
    } else {
        params
    };
    let root = target["root"]
        .as_str()
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| invalid("Fetch requires a repository root."))?;
    let stale = || invalid("The fetch target is no longer open. Select the repository again.");
    let current = || {
        state
            .repos
            .get(root)
            .filter(|r| r.root() == Path::new(root))
    };
    let repo = current().ok_or_else(stale)?;
    if let Some(id) = tab_id {
        let tab = state.log.tab(id).ok_or_else(stale)?;
        if !tab.contains_repository(&repo).await
            || !current().is_some_and(|r| std::sync::Arc::ptr_eq(&r, &repo))
            || !state
                .log
                .tab(id)
                .is_some_and(|t| std::sync::Arc::ptr_eq(&t, &tab))
        {
            return Err(stale());
        }
    }
    // Ordinary Fetch uses this repository's configured remotes, refspecs and tag policy.
    let result = remote::fetch(
        &state.executor,
        repo.root(),
        &FetchRemote::All,
        false,
        &RunOptions::default(),
    )
    .await;
    // A failed --all can still have updated some tracking refs. Avoid including a
    // credential-bearing URL or Git stderr in the error shown by either entry.
    let refreshed = repo.refresh_checked().await;
    if !matches!(result, Ok(result) if result.ok) {
        return Err(RpcError::new(
            "git",
            format!("Fetch failed for {root}. Check remote settings and retry."),
        ));
    }
    refreshed.map_err(|_| {
        RpcError::new(
            "git",
            format!("Fetched {root}, but could not refresh the repository."),
        )
    })?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn refs(path: &Path) -> BTreeMap<String, String> {
        git(path, &["show-ref"])
            .lines()
            .map(|s| {
                let (oid, key) = s.split_once(' ').unwrap();
                (key.into(), oid.into())
            })
            .collect()
    }

    fn fixture(cleanup: &mut Cleanup, label: &str) -> (PathBuf, PathBuf, String) {
        let source = cleanup.repo(label);
        let bare = cleanup.dir("fetch-bare").canonicalize().unwrap();
        let root = cleanup.dir(label).canonicalize().unwrap().join("project");
        git(&source, &["branch", "topic"]);
        git(&source, &["tag", "topic"]);
        git(&source, &["switch", "-c", "ahead"]);
        write(&source, "a.txt", label);
        commit_all(&source, label);
        let tip = git(&source, &["rev-parse", "HEAD"]).trim().to_owned();
        git(&source, &["switch", "main"]);
        git(&source, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        git(
            &source,
            &[
                "clone",
                "--template=",
                &format!("file://{}", bare.display()),
                root.to_str().unwrap(),
            ],
        );
        git(&root, &["branch", "topic", "refs/heads/main"]);
        write(&root, "a.txt", "staged");
        git(&root, &["add", "a.txt"]);
        write(&root, "a.txt", "unstaged");
        for branch in ["main", "topic"] {
            git(
                &bare,
                &["update-ref", &format!("refs/heads/{branch}"), &tip],
            );
        }
        git(&bare, &["tag", "fetched", &tip]);
        (root, bare, tip)
    }

    fn work(root: &Path) -> (String, String, String, Vec<u8>, String) {
        (
            git(root, &["symbolic-ref", "HEAD"]),
            git(root, &["rev-parse", "HEAD"]),
            git(root, &["ls-files", "--stage", "-z"]),
            std::fs::read(root.join("a.txt")).unwrap(),
            git(root, &["config", "--local", "--list"]),
        )
    }

    #[tokio::test]
    async fn scoped_fetch_updates_only_the_displayed_clone_and_surfaces_failure() {
        if !isolated("handlers::branches::scoped_fetch::tests::scoped_fetch_updates_only_the_displayed_clone_and_surfaces_failure") {
            return;
        }
        for via_log in [true, false] {
            let mut cleanup = Cleanup::new();
            let (a, left, _) = fixture(&mut cleanup, "left");
            let (b, right, tip) = fixture(&mut cleanup, "right");
            // Ordinary Fetch follows reachable tags unless configured otherwise.
            if !via_log {
                git(&b, &["config", "remote.origin.tagOpt", "--no-tags"]);
            }
            let state = crate::test_state();
            for root in [&a, &b] {
                state.repos.open(root).await.unwrap().unwrap();
            }
            state.set_active_root(Some(a.to_str().unwrap().into()));
            let init =
                crate::handlers::log::open_tab(&state, json!({"repoRoots":[b], "multi":false}))
                    .await
                    .unwrap();
            let id = init["tabId"].as_str().unwrap();
            let tab = via_log.then_some(id);
            let request = if via_log {
                json!({"id":"ideagittool.fetch", "args":{"root":b}})
            } else {
                json!({"action":"fetch", "root":b})
            };
            let unchanged = || {
                (
                    refs(&a),
                    work(&a),
                    refs(&left),
                    refs(&right),
                    state.active_root(),
                )
            };
            let before = unchanged();
            let work_b = work(&b);
            let mut expected = refs(&b);
            for branch in ["main", "topic"] {
                let key = format!("refs/remotes/origin/{branch}");
                assert_ne!(expected[&key], tip);
                expected.insert(key, tip.clone());
            }
            expected.insert("refs/remotes/origin/HEAD".into(), tip.clone());
            if via_log {
                expected.insert("refs/tags/fetched".into(), tip.clone());
            }

            fetch_selected(&state, &request, tab).await.unwrap();
            assert_eq!(refs(&b), expected);
            assert_eq!(work(&b), work_b);
            assert_eq!(unchanged(), before);
            assert!(state
                .repos
                .get(b.to_str().unwrap())
                .unwrap()
                .refs()
                .iter()
                .any(|r| r.full_name == "refs/remotes/origin/main" && r.hash == tip));

            // A failed fetch is returned as data by GitExecutor. It must be visible,
            // but not echo any private URL in the user-facing RPC error.
            let missing = format!("file://{}/private-marker", right.display());
            git(&b, &["remote", "set-url", "origin", &missing]);
            let work_b = work(&b);
            let error = fetch_selected(&state, &request, tab).await.unwrap_err();
            assert_eq!(error.code, "git");
            assert!(error.message.contains("Fetch failed"));
            assert!(error.message.contains(b.to_str().unwrap()));
            assert!(!error.message.contains("private-marker"));
            assert_eq!(refs(&b), expected);
            assert_eq!(work(&b), work_b);
            assert_eq!(unchanged(), before);

            for bad in [json!({}), json!({"root":""}), json!({"root":left})] {
                let params = if via_log {
                    json!({"id":"ideagittool.fetch", "args":bad})
                } else {
                    bad
                };
                assert_eq!(
                    fetch_selected(&state, &params, tab).await.unwrap_err().code,
                    "invalid"
                );
            }
            if via_log {
                let foreign = json!({"id":"ideagittool.fetch", "args":{"root":a}});
                assert_eq!(
                    fetch_selected(&state, &foreign, tab)
                        .await
                        .unwrap_err()
                        .code,
                    "invalid"
                );
                state.log.close_tab(id).await;
                assert_eq!(
                    fetch_selected(&state, &request, tab)
                        .await
                        .unwrap_err()
                        .code,
                    "invalid"
                );
            }
            assert_eq!(unchanged(), before);
        }
    }
}
