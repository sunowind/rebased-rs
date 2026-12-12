//! Confirmation boundary for deleting exactly one branch from a Git remote.
use std::{path::Path, sync::Arc};

use rebased_core::{exec::ExecOptions, repo::Repository};
use serde_json::{Value, json};
use tauri::AppHandle;

use crate::{AppState, errors::invalid, rpc::RpcError};

use super::{dialog, require_open_repo};
use crate::dialog_host::show_dialog;

// Do not derive Debug: the effective URL may contain credentials.
#[derive(PartialEq, Eq)]
struct Target {
    remote: String,
    branch: String,
    tracking: String,
    oid: String,
    url: String,
}

fn stale() -> RpcError {
    invalid("The remote branch or its destination changed. Refresh and review the deletion again.")
}

async fn read(state: &AppState, root: &str, args: &[&str]) -> Result<String, RpcError> {
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            args,
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| stale())?;
    String::from_utf8(out.stdout).map_err(|_| stale())
}

async fn inspect(state: &AppState, root: &str, name: &str) -> Result<Target, RpcError> {
    if name.chars().any(char::is_control) {
        return Err(stale());
    }
    let tracking = format!("refs/remotes/{name}");
    read(state, root, &["check-ref-format", &tracking]).await?;
    let remotes = read(state, root, &["remote"]).await?;
    let mut candidates = remotes.lines().filter_map(|remote| {
        name.strip_prefix(remote)?
            .strip_prefix('/')
            .map(|branch| (remote, branch))
    });
    let (remote, branch) = candidates.next().ok_or_else(stale)?;
    if remote.starts_with('-') || branch.is_empty() || candidates.next().is_some() {
        return Err(stale());
    }
    // A custom fetch map can make this local name refer to a different remote
    // branch. Reject it rather than deriving a deletion destination by guesswork.
    let map = read(
        state,
        root,
        &["config", "--get-all", &format!("remote.{remote}.fetch")],
    )
    .await?;
    if map.strip_suffix('\n') != Some(&format!("+refs/heads/*:refs/remotes/{remote}/*")) {
        return Err(invalid(
            "Cannot safely identify this remote branch from its custom fetch mapping.",
        ));
    }
    let destination = format!("refs/heads/{branch}");
    read(state, root, &["check-ref-format", &destination]).await?;
    let ref_info = read(
        state,
        root,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
            &tracking,
        ],
    )
    .await?;
    let fields: Vec<_> = ref_info
        .strip_suffix('\n')
        .ok_or_else(stale)?
        .split('\0')
        .collect();
    let [actual, oid, "commit", ""] = fields.as_slice() else {
        return Err(stale());
    };
    if *actual != tracking
        || !matches!(oid.len(), 40 | 64)
        || !oid.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(stale());
    }
    let fetch = read(state, root, &["remote", "get-url", "--all", "--", remote]).await?;
    let push = read(
        state,
        root,
        &["remote", "get-url", "--push", "--all", "--", remote],
    )
    .await?;
    let url = push
        .strip_suffix('\n')
        .filter(|s| !s.is_empty() && !s.contains('\n'))
        .ok_or_else(stale)?;
    if fetch != push {
        return Err(invalid(
            "This remote fetches and pushes to different destinations. Verify the destination before deleting a branch.",
        ));
    }
    Ok(Target {
        remote: remote.into(),
        branch: destination,
        tracking,
        oid: (*oid).into(),
        url: url.into(),
    })
}

fn props(root: &str, target: &Target) -> Value {
    let details = format!(
        "Repository: {root}\nRemote: {}\nRemote branch: {}\nLast observed tip: {}",
        target.remote, target.branch, target.oid
    );
    let mut props = dialog::confirm_props(
        "Delete Remote Branch",
        "Permanently delete this branch from the remote repository? This is not just a local tracking cleanup.",
        &[("Cancel", true), ("Delete", false)],
        Some(&details),
    );
    props["icon"] = json!("warning");
    props
}

async fn finish(
    state: &AppState,
    root: &str,
    name: &str,
    repo: &Arc<Repository>,
    target: &Target,
    response: Option<&Value>,
) -> Result<bool, RpcError> {
    if response.and_then(dialog::chosen_button).as_deref() != Some("Delete") {
        return Ok(false);
    }
    let _commit = state.commit.lock().await;
    if &inspect(state, root, name).await? != target
        || !state
            .repos
            .get(root)
            .is_some_and(|current| Arc::ptr_eq(repo, &current))
    {
        return Err(stale());
    }
    let lease = format!("--force-with-lease={}:{}", target.branch, target.oid);
    let delete = format!(":{}", target.branch);
    // The explicit lease is checked by Git against the receiving ref. No wildcard,
    // implicit matching push, or follow-tags/submodule side push is allowed.
    state.executor.run_with(
        Some(Path::new(root)),
        &["push", "--porcelain", "--no-follow-tags", "--recurse-submodules=no", &lease, "--", &target.remote, &delete],
        ExecOptions { quiet: true, ..Default::default() },
    ).await.map_err(|_| invalid("Could not delete the remote branch. Its tip may have changed, or the remote refused the deletion. Fetch and review before trying again."))?;
    Ok(true)
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
) -> Result<Value, RpcError> {
    let result = async {
        let root = args["root"].as_str().ok_or_else(stale)?;
        if args.get("roots").is_some_and(|v| {
            !v.is_null() && (v.as_array().map(Vec::as_slice) != Some(&[json!(root)][..]))
        }) {
            return Err(invalid(
                "Select the remote branch in one repository before deleting it.",
            ));
        }
        let root = require_open_repo(state, root)?;
        let repo = state.repos.get(&root).ok_or_else(stale)?;
        let name = args["name"].as_str().ok_or_else(stale)?;
        let target = inspect(state, &root, name).await?;
        let response =
            show_dialog(app, &state.dialogs, "confirm", props(&root, &target), None).await?;
        if finish(state, &root, name, &repo, &target, response.as_ref()).await? {
            super::ops::after_dialog_operation(app, state, &root).await;
            return Ok(json!({ "outcome": "Deleted" }));
        }
        Ok(Value::Null)
    }
    .await;
    if let Err(error) = &result {
        crate::events::emit_error_toast(app, "Delete Remote Branch", error.message.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{Cleanup, commit_all, git, write};

    #[tokio::test]
    async fn review_cancel_exact_remote_and_current_server_tip() {
        let mut cleanup = Cleanup::new();
        let home = cleanup.dir("remote-delete").canonicalize().unwrap();
        let state = crate::test_state();
        let mut pairs = Vec::new();
        for side in ["a", "b"] {
            let root = cleanup.repo(side).canonicalize().unwrap();
            let bare = home.join(format!("{side}.git"));
            git(
                &root,
                &["init", "--bare", "--template=", bare.to_str().unwrap()],
            );
            git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
            git(&root, &["branch", "topic"]);
            git(&root, &["branch", "keep"]);
            git(&root, &["push", "origin", "main", "topic", "keep"]);
            super::super::app::open_repo(&state, root.to_str().unwrap())
                .await
                .unwrap();
            pairs.push((root, bare));
        }
        let [(a, bare_a), (b, bare_b)] = pairs.as_slice() else {
            panic!("two repositories");
        };
        state.set_active_root(Some(a.to_str().unwrap().to_owned()));
        let root = b.to_str().unwrap();
        let repo = state.repos.get(root).unwrap();
        let target = inspect(&state, root, "origin/topic").await.unwrap();
        let shown = props(root, &target);
        assert!(shown["details"].as_str().unwrap().contains(root));
        assert!(
            !shown["details"]
                .as_str()
                .unwrap()
                .contains(a.to_str().unwrap())
        );
        assert!(
            shown["details"]
                .as_str()
                .unwrap()
                .contains("refs/heads/topic")
        );
        assert_eq!(shown["buttons"][0]["primary"], true);
        let refs = |dir: &Path| git(dir, &["show-ref", "--head"]);
        let before = (refs(a), refs(b), refs(bare_a), refs(bare_b));
        for response in [None, Some(json!({"button":"Cancel"}))] {
            let (id, result) = state.dialogs.open("confirm", None);
            let (method, payload) =
                response.map_or(("cancel", Value::Null), |choice| ("submit", choice));
            dialog::call_core(&state, &id, method, payload)
                .await
                .unwrap();
            assert!(
                !finish(
                    &state,
                    root,
                    "origin/topic",
                    &repo,
                    &target,
                    result.await.unwrap().as_ref()
                )
                .await
                .unwrap()
            );
            assert_eq!((refs(a), refs(b), refs(bare_a), refs(bare_b)), before);
        }
        let yes = json!({"button":"Delete"});
        git(
            b,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                bare_a.to_str().unwrap(),
            ],
        );
        assert!(
            finish(&state, root, "origin/topic", &repo, &target, Some(&yes))
                .await
                .is_err()
        );
        assert_eq!((refs(a), refs(b), refs(bare_a), refs(bare_b)), before);
        git(b, &["config", "--unset-all", "remote.origin.pushurl"]);
        write(b, "changed.txt", "updated remote tip");
        commit_all(b, "another tip");
        let advanced = git(b, &["rev-parse", "HEAD"]);
        git(
            b,
            &["push", bare_b.to_str().unwrap(), "HEAD:refs/heads/topic"],
        );
        assert_eq!(git(bare_b, &["rev-parse", "refs/heads/topic"]), advanced);
        let advanced_refs = (refs(a), refs(b), refs(bare_a), refs(bare_b));
        assert!(
            finish(&state, root, "origin/topic", &repo, &target, Some(&yes))
                .await
                .is_err()
        );
        assert_eq!(
            (refs(a), refs(b), refs(bare_a), refs(bare_b)),
            advanced_refs
        );
        git(b, &["fetch", "origin"]);
        let fresh = inspect(&state, root, "origin/topic").await.unwrap();
        let keep = git(bare_b, &["rev-parse", "refs/heads/keep"]);
        assert!(
            finish(&state, root, "origin/topic", &repo, &fresh, Some(&yes))
                .await
                .unwrap()
        );
        assert!(!refs(bare_b).contains("refs/heads/topic"));
        assert_eq!(git(bare_b, &["rev-parse", "refs/heads/keep"]), keep);
        assert_eq!(refs(bare_a), before.2);
        assert_eq!(refs(a), before.0);
    }
}
