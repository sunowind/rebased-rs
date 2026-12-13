//! Preview only files of commits actually listed in a live Interactive Rebase dialog.
use super::*;

async fn verify_scope(
    state: &AppState,
    plan: &LogRebasePlan,
    params: &Value,
    hash: &str,
) -> Result<(), RpcError> {
    let stale = || invalid("Select a commit from this Interactive Rebase dialog");
    if (!params["root"].is_null() && params["root"].as_str() != Some(&plan.root))
        || !plan.commits.iter().any(|commit| commit.hash == hash)
    {
        return Err(stale());
    }
    require_open_repo(state, &plan.root)?;
    if capture_log_rebase_worktree(state, &plan.root).await? != plan.pin.worktree {
        return Err(stale());
    }
    Ok(())
}

pub(super) async fn changes(
    state: &AppState,
    plan: &LogRebasePlan,
    params: &Value,
) -> Result<Vec<Change>, RpcError> {
    let Some([hash]) = params["hashes"].as_array().map(Vec::as_slice) else {
        return Err(invalid(
            "Select one commit from this Interactive Rebase dialog",
        ));
    };
    let hash = hash
        .as_str()
        .ok_or_else(|| invalid("Select an exact rebase commit"))?;
    verify_scope(state, plan, params, hash).await?;
    load_commit_changes(&state.executor, &plan.root, &[hash.to_owned()]).await
}

pub(super) async fn request(
    state: &AppState,
    plan: &LogRebasePlan,
    params: &Value,
) -> Result<DiffWindowRequest, RpcError> {
    let hash = params["hash"]
        .as_str()
        .ok_or_else(|| invalid("Select an exact rebase commit"))?;
    verify_scope(state, plan, params, hash).await?;
    let selected: Change = serde_json::from_value(params["change"].clone())
        .map_err(|_| invalid("Select a changed file from this rebase commit"))?;
    let actual = load_commit_changes(&state.executor, &plan.root, &[hash.to_owned()])
        .await?
        .into_iter()
        .find(|file| {
            file.root == selected.root
                && file.path == selected.path
                && file.old_path == selected.old_path
                && file.status == selected.status
        })
        .ok_or_else(|| invalid("The file no longer matches the selected rebase commit"))?;
    crate::handlers::validate_repo_content_path(&plan.root, &actual.path)?;
    let mut request = commit_diff_request(&plan.root, &actual, hash);
    if let Some(old) = &actual.old_path {
        let before = request
            .before
            .as_deref()
            .expect("commit diff has a parent endpoint");
        let left = history_preview::blob(&state.executor, &plan.root, before, old)
            .await?
            .ok_or_else(|| {
                invalid("The original file is unavailable at the rebase commit's parent")
            })?;
        let right = history_preview::blob(&state.executor, &plan.root, hash, &actual.path)
            .await?
            .ok_or_else(|| invalid("The renamed file is unavailable at the rebase commit"))?;
        // A title-only oldPath does not change the standalone Diff query.
        // Exact historical blob pairs also disable the source editor.
        request.before = Some(left);
        request.after = Some(right);
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    const OLD: &str = "z/old.txt";
    const NEW: &str = "z/[renamed].txt";
    const OTHER: &str = "a/neighbor.txt";

    fn snapshot(root: &Path) -> (String, Vec<u8>, [Vec<u8>; 2]) {
        (
            git(root, &["show-ref", "--head"]),
            std::fs::read(root.join(".git/index")).unwrap(),
            [NEW, OTHER].map(|p| std::fs::read(root.join(p)).unwrap()),
        )
    }

    #[tokio::test]
    async fn reviewed_rebase_diff_displays_b_rename_parent_and_historical_bytes() {
        if !isolated("handlers::log::rebase_preview::tests::reviewed_rebase_diff_displays_b_rename_parent_and_historical_bytes") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let top = cleanup.dir("rebase-file-preview");
        let mut repos = Vec::new();
        for tag in ["A", "B"] {
            let root = top.join(tag).join("project");
            std::fs::create_dir_all(&root).unwrap();
            git(&root, &["init", "-b", "main", "--template="]);
            let unchanged = "unchanged shared lines\n".repeat(16);
            write(
                &root,
                OLD,
                &format!("{tag} old historical name\n{unchanged}"),
            );
            write(&root, OTHER, &format!("{tag} neighbor parent\n"));
            commit_all(&root, "base");
            git(&root, &["branch", "upstream"]);
            git(&root, &["mv", "--", OLD, NEW]);
            write(
                &root,
                NEW,
                &format!("{tag} historical renamed name\n{unchanged}"),
            );
            write(&root, OTHER, &format!("{tag} neighbor selected\n"));
            commit_all(&root, "older selected rename");
            write(
                &root,
                NEW,
                &format!("{tag} newer committed name\n{unchanged}"),
            );
            write(&root, OTHER, &format!("{tag} neighbor current\n"));
            commit_all(&root, "newer HEAD");
            write(&root, NEW, &format!("{tag} staged rename path\n"));
            git(&root, &["--literal-pathspecs", "add", "--", NEW]);
            write(&root, NEW, &format!("{tag} live rename path\n"));
            repos.push(root.canonicalize().unwrap());
        }
        let state = crate::test_state();
        let (a, b) = (&repos[0], &repos[1]);
        for root in &repos {
            state.repos.open(root).await.unwrap().unwrap();
        }
        state.set_active_root(a.to_str().map(str::to_owned));
        let initial = repos.iter().map(|x| snapshot(x)).collect::<Vec<_>>();
        let repo = b.to_str().unwrap();
        let rev = |name| git(b, &["rev-parse", name]).trim().to_owned();
        let parent = rev("HEAD~2");
        let hash = rev("HEAD^");
        let plan = plan_dialog_rebase(&state, repo, Some("upstream"))
            .await
            .unwrap();
        let changes = changes(&state, &plan, &json!({"root":b,"hashes":[hash]}))
            .await
            .unwrap();
        assert_eq!(
            changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            [OTHER, NEW]
        );
        let file = &changes[1];
        assert_eq!(file.old_path.as_deref(), Some(OLD));

        let legacy = commit_diff_request(repo, file, &hash);
        let old_view = state
            .log
            .get_diff(
                repo,
                &legacy.path,
                legacy.before.as_deref().unwrap(),
                legacy.after.as_deref().unwrap(),
                0,
            )
            .await
            .unwrap();
        assert!(!serde_json::to_string(&old_view)
            .unwrap()
            .contains("B old historical name"));

        let args = json!({"change":file,"hash":hash});
        let reviewed = request(&state, &plan, &args).await.unwrap();
        assert_eq!(
            (
                reviewed.repo_root.as_str(),
                reviewed.path.as_str(),
                reviewed.old_path.as_deref()
            ),
            (repo, NEW, Some(OLD))
        );
        let before = reviewed.before.as_deref().unwrap();
        let after = reviewed.after.as_deref().unwrap();
        for (endpoint, revision, path) in
            [(before, parent.as_str(), OLD), (after, hash.as_str(), NEW)]
        {
            let oid = git(b, &["rev-parse", &format!("{revision}:{path}")])
                .trim()
                .to_owned();
            assert_eq!(endpoint, format!("{oid}^{{blob}}"));
        }
        let exact = state
            .log
            .get_diff(repo, NEW, before, after, 0)
            .await
            .unwrap();
        let exact = serde_json::to_string(&exact).unwrap();
        assert!(
            exact.contains("B old historical name") && exact.contains("B historical renamed name"),
            "{exact}"
        );
        for text in ["A old", "B newer", "B staged", "B live", "neighbor"] {
            assert!(!exact.contains(text), "{exact}");
        }
        let older_changed_file = state
            .log
            .get_diff(repo, OTHER, &parent, &hash, 0)
            .await
            .unwrap();
        let older_changed_file = serde_json::to_string(&older_changed_file).unwrap();
        assert!(
            older_changed_file.contains("B neighbor parent")
                && older_changed_file.contains("B neighbor selected")
                && !older_changed_file.contains("neighbor current"),
            "{older_changed_file}"
        );
        for bad in [
            json!({"root":a,"change":file,"hash":hash}),
            json!({"change":file,"hash":parent}),
            json!({"change":{"root":b,"path":NEW,"status":"R","oldPath":OTHER},"hash":hash}),
            json!({"change":{"root":a,"path":NEW,"status":"R","oldPath":OLD},"hash":hash}),
        ] {
            assert!(request(&state, &plan, &bad).await.is_err(), "{bad}");
        }
        assert_eq!(
            repos.iter().map(|x| snapshot(x)).collect::<Vec<_>>(),
            initial
        );
    }
}
