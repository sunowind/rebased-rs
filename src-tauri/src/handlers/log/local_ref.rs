//! Rename and delete local references in the repository named by the menu.
use super::*;

struct LocalBranch {
    pin: checkout::Target,
    name: String,
    tab: Option<String>,
}

fn stale() -> RpcError {
    invalid("The selected local branch changed. Refresh the branch list and try again.")
}

impl LocalBranch {
    async fn read(
        state: &AppState,
        args: &Value,
        tab: Option<&str>,
        deleting: bool,
    ) -> Result<Self, RpcError> {
        if args["type"] != "local" || !args["arg"].is_null() {
            return Err(stale());
        }
        let (pin, full) = checkout::capture_ref(state, args, tab).await?;
        let name = full.strip_prefix("refs/heads/").ok_or_else(stale)?;
        if args["root"] != pin.root
            || args["name"] != name
            || engine::is_valid_branch_name(name).is_some()
        {
            return Err(stale());
        }
        let target = Self {
            pin,
            name: name.into(),
            tab: tab.map(str::to_owned),
        };
        target.verify(state, deleting).await?;
        Ok(target)
    }

    async fn verify(&self, state: &AppState, deleting: bool) -> Result<(), RpcError> {
        self.pin.verify_ref(state, self.tab.as_deref()).await?;
        let full = format!("refs/heads/{}", self.name);
        let info = state
            .executor
            .run(
                Some(Path::new(&self.pin.root)),
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)%00%(symref)%00%(HEAD)%00%(worktreepath)",
                    "--",
                    &full,
                ],
            )
            .await?;
        let raw = std::str::from_utf8(&info.stdout).map_err(|_| stale())?;
        let fields = raw.trim_end_matches('\n').split('\0').collect::<Vec<_>>();
        let [actual, oid, "", marker, worktree] = fields.as_slice() else {
            return Err(stale());
        };
        if *actual != full || *oid != self.pin.hash {
            return Err(stale());
        }
        if *marker == "*" && deleting {
            return Err(invalid("Cannot delete the current branch."));
        }
        if *marker != "*" && !worktree.is_empty() {
            return Err(invalid("The branch is checked out in another worktree."));
        }
        Ok(())
    }

    fn rename_props(&self, state: &AppState) -> Result<Value, RpcError> {
        let repo = state.repos.get(&self.pin.root).ok_or_else(stale)?;
        let (locals, remotes) = crate::handlers::branches::new_branch_names(&repo);
        Ok(json!({
            "title":"Rename Branch", "root":self.pin.root,
            "mode":"rename", "okLabel":"Rename", "initial":self.name, "renaming":self.name,
            "locals":locals, "remotes":remotes, "checkout":false, "showCheckout":false, "showOverwrite":false,
        }))
    }

    async fn rename(&self, state: &AppState, answer: Option<&Value>) -> Result<bool, RpcError> {
        let Some(answer) = answer else {
            return Ok(false);
        };
        let next = str_field(answer, "name").ok_or_else(stale)?;
        if answer["overwrite"] != false || answer["checkout"] != false {
            return Err(stale());
        }
        if next == self.name {
            return Ok(false);
        }
        let _guard = state.commit.lock().await;
        let root = Path::new(&self.pin.root);
        let refs = engine::list_refs(&state.executor, root, &Default::default()).await?;
        engine::validate_new_branch(&refs, &next, false).map_err(invalid)?;
        self.verify(state, false).await?;
        state
            .executor
            .run(Some(root), &["branch", "-m", "--", &self.name, &next])
            .await?;
        Ok(true)
    }

    // Git -d checks the configured upstream *instead of* HEAD. Only list
    // commits by object id: a short branch name can resolve to a tag.
    async fn unmerged(&self, state: &AppState) -> Result<Vec<engine::UnmergedCommit>, RpcError> {
        let root = Path::new(&self.pin.root);
        if engine::is_ancestor(&state.executor, root, &self.pin.hash, &self.pin.head).await {
            return Ok(vec![]);
        }
        let commits =
            engine::commits_not_merged(&state.executor, root, &self.pin.head, &self.pin.hash, 201)
                .await?;
        if commits.len() > 200 || commits.first().is_none_or(|c| c.hash != self.pin.hash) {
            return Err(invalid("Cannot preview the full list of unmerged commits. Review this branch in the Log before deleting."));
        }
        Ok(commits)
    }

    async fn delete(
        &self,
        state: &AppState,
        reviewed: &[engine::UnmergedCommit],
        confirmed: bool,
    ) -> Result<bool, RpcError> {
        if !confirmed {
            return Ok(false);
        }
        let _guard = state.commit.lock().await;
        self.delete_locked(state, reviewed).await?;
        Ok(true)
    }

    async fn delete_locked(
        &self,
        state: &AppState,
        reviewed: &[engine::UnmergedCommit],
    ) -> Result<(), RpcError> {
        if self.unmerged(state).await? != reviewed {
            return Err(stale());
        }
        self.verify(state, true).await?;
        // Let Git enforce its own checked-out worktree guard too. Never
        // escalate an ordinary deletion failure to force automatically.
        let flag = if reviewed.is_empty() { "-d" } else { "-D" };
        state
            .executor
            .run(
                Some(Path::new(&self.pin.root)),
                &["branch", flag, "--", &self.name],
            )
            .await?;
        Ok(())
    }
}

pub(super) async fn run(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
    deleting: bool,
) -> Result<Value, RpcError> {
    let target = LocalBranch::read(state, args, tab, deleting).await?;
    let changed = if deleting {
        let commits = target.unmerged(state).await?;
        let confirmed = commits.is_empty()
            || crate::handlers::ops::confirm_force_delete_branch(
                app,
                state,
                &target.pin.root,
                &target.name,
                &format!("HEAD ({})", target.pin.head),
                &commits,
            )
            .await?;
        target.delete(state, &commits, confirmed).await?
    } else {
        let answer = show_dialog(
            app,
            &state.dialogs,
            "ops.newBranch",
            target.rename_props(state)?,
            None,
        )
        .await?;
        target.rename(state, answer.as_ref()).await?
    };
    if changed {
        crate::handlers::ops::after_dialog_operation(app, state, &target.pin.root).await;
    }
    Ok(Value::Null)
}

// A batch can never authorize a forced deletion. Keep unmerged commits on
// the individual preview path, and do not start writes from a partial preview.
async fn batch_preview(
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<(Vec<LocalBranch>, Value), RpcError> {
    let Some(tab) = tab else {
        return Err(stale());
    };
    let rows = args["targets"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(stale)?;
    let mut seen = std::collections::HashSet::new();
    let mut targets = Vec::new();
    let mut details = Vec::new();
    for row in rows {
        let target = LocalBranch::read(state, row, Some(tab), true).await?;
        let repo = state.repos.get(&target.pin.root).ok_or_else(stale)?;
        if !seen.insert((repo.common_dir().to_owned(), target.name.clone())) {
            return Err(invalid("Select each local branch only once."));
        }
        if !target.unmerged(state).await?.is_empty() {
            return Err(invalid(format!(
                "{}: '{}' is not merged into HEAD. Review it separately. Nothing was deleted.",
                target.pin.root, target.name
            )));
        }
        details.push(format!(
            "{}\nrefs/heads/{} @ {}",
            target.pin.root, target.name, target.pin.hash
        ));
        targets.push(target);
    }
    let props = dialog::confirm_props("Delete Branches",
        "Delete only these merged local branches? Current branches are excluded. Git stops at the first failure; earlier deletions are not rolled back.",
        &[("Cancel", true), ("Delete", false)], Some(&details.join("\n\n")));
    Ok((targets, props))
}

async fn apply_batch(
    state: &AppState,
    targets: &[LocalBranch],
    answer: Option<&Value>,
) -> Result<usize, RpcError> {
    if answer.and_then(dialog::chosen_button).as_deref() != Some("Delete") {
        return Ok(0);
    }
    let _guard = state.commit.lock().await;
    for target in targets {
        target.verify(state, true).await?;
        if !target.unmerged(state).await?.is_empty() {
            return Err(stale());
        }
    }
    for (done, target) in targets.iter().enumerate() {
        if let Err(error) = target.delete_locked(state, &[]).await {
            let completed = targets[..done]
                .iter()
                .map(|t| format!("{} ({})", t.name, t.pin.root))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(invalid(format!(
                "Deleted {done}/{} [{}]. Stopped at '{}' ({}); {} not attempted. {}",
                targets.len(),
                completed,
                target.name,
                target.pin.root,
                targets.len() - done - 1,
                error.message
            )));
        }
    }
    Ok(targets.len())
}

pub(super) async fn delete_locals(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let (targets, props) = batch_preview(state, args, tab).await?;
    let answer = show_dialog(app, &state.dialogs, "confirm", props, None).await?;
    let result = apply_batch(state, &targets, answer.as_ref()).await;
    if !matches!(result, Ok(0)) {
        let roots = targets
            .iter()
            .map(|t| t.pin.root.as_str())
            .collect::<std::collections::HashSet<_>>();
        for root in roots {
            crate::handlers::ops::after_dialog_operation(app, state, root).await;
        }
    }
    let deleted = result?;
    if deleted > 0 {
        events::emit_info_toast(
            app,
            "Delete Branches",
            format!("Deleted {deleted} local branches."),
        );
    }
    Ok(json!({ "deleted": deleted }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    fn refs(root: &Path) -> std::collections::BTreeMap<String, String> {
        git(root, &["show-ref", "--head"])
            .lines()
            .map(|line| {
                let (oid, name) = line.split_once(' ').unwrap();
                (name.into(), oid.into())
            })
            .collect()
    }
    fn working(root: &Path) -> (String, String, Vec<u8>, String) {
        (
            git(root, &["symbolic-ref", "HEAD"]),
            git(root, &["ls-files", "--stage"]),
            std::fs::read(root.join("a.txt")).unwrap(),
            git(root, &["--no-optional-locks", "status", "--porcelain"]),
        )
    }

    #[tokio::test]
    async fn deleting_a_local_branch_reviews_the_branch_not_its_namesake_tag_or_upstream() {
        if !isolated("handlers::log::local_ref::tests::deleting_a_local_branch_reviews_the_branch_not_its_namesake_tag_or_upstream") {return;}
        let mut cleanup = Cleanup::new();
        let active = cleanup.repo("active").canonicalize().unwrap();
        let root = cleanup.repo("protected").canonicalize().unwrap();
        let side = cleanup.dir("linked");
        let state = crate::test_state();
        for (repo, label) in [(&active, "active"), (&root, "protected")] {
            let run = |args: &[&str]| git(repo, args);
            run(&["tag", "topic"]);
            run(&["branch", "merged"]);
            run(&["branch", "linked"]);
            run(&["switch", "-c", "topic"]);
            write(repo, "a.txt", label);
            commit_all(repo, label);
            // A local tracking ref, never a fetch or push.
            run(&["remote", "add", "origin", repo.to_str().unwrap()]);
            run(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
            run(&["branch", "--set-upstream-to=origin/topic", "topic"]);
            run(&["switch", "main"]);
            write(repo, "a.txt", "staged");
            run(&["add", "a.txt"]);
            write(repo, "a.txt", "working");
            state.repos.open(repo).await.unwrap().unwrap();
        }
        git(
            &root,
            &["worktree", "add", side.to_str().unwrap(), "linked"],
        );
        state.set_active_root(Some(active.to_string_lossy().into_owned()));
        let multi = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":true}),
        )
        .await
        .unwrap();
        let tab = multi["tabId"].as_str();
        let run = |args: &[&str]| git(&root, args).trim().to_owned();
        let request = |name: &str| json!({"type":"local","root":root,"name":name,"expectedHash":run(&["rev-parse",&format!("refs/heads/{name}")]),"currentBranch":"main","expectedHead":run(&["rev-parse","HEAD"])});
        let topic = request("topic");
        let other = (refs(&active), working(&active));
        let dirty = working(&root);
        let linked = working(&side);
        let mut expected = refs(&root);
        let oid = expected["refs/heads/topic"].clone();
        // The multi-row route cannot turn a partially merged selection into
        // a series of overlapping force confirmations.
        for other in [&topic, &request("linked")] {
            let batch = json!({"targets":[request("merged"),other]});
            assert!(batch_preview(&state, &batch, tab).await.is_err());
        }
        assert_eq!(refs(&root), expected);
        let local = LocalBranch::read(&state, &topic, tab, true).await.unwrap();
        let preview = local.unmerged(&state).await.unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].hash, oid);
        assert_eq!(preview[0].subject, "protected");
        assert!(!local.delete(&state, &preview, false).await.unwrap());
        assert!(local.delete(&state, &[], true).await.is_err());
        assert!(LocalBranch::read(&state, &request("main"), tab, true)
            .await
            .is_err());
        assert!(LocalBranch::read(&state, &request("main"), tab, false)
            .await
            .is_ok());
        for deleting in [true, false] {
            assert!(LocalBranch::read(&state, &request("linked"), tab, deleting)
                .await
                .is_err());
            for (field, bad) in [
                ("root", Value::Null),
                ("roots", json!([root, active])),
                ("force", json!(true)),
                ("type", json!("tag")),
                ("expectedHash", json!(expected["refs/tags/topic"])),
            ] {
                let mut stale = topic.clone();
                stale[field] = bad;
                assert!(LocalBranch::read(&state, &stale, tab, deleting)
                    .await
                    .is_err());
            }
        }
        let rename = LocalBranch::read(&state, &topic, tab, false).await.unwrap();
        let props = rename.rename_props(&state).unwrap();
        assert_eq!(props["root"], root.to_string_lossy().as_ref());
        assert_eq!(props["initial"], "topic");
        assert_eq!(props["mode"], "rename");
        let submit = |name: &str| json!({"name":name,"overwrite":false,"checkout":false});
        assert!(!rename.rename(&state, None).await.unwrap());
        assert!(rename
            .rename(&state, Some(&submit("merged")))
            .await
            .is_err());
        assert_eq!(refs(&root), expected);
        // Another application starts a merge while the dialog is up, without moving HEAD.
        let marker = root.join(".git/MERGE_HEAD");
        std::fs::write(&marker, format!("{oid}\n")).unwrap();
        assert!(rename
            .rename(&state, Some(&submit("renamed")))
            .await
            .is_err());
        assert!(local.delete(&state, &preview, true).await.is_err());
        assert_eq!(refs(&root), expected);
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), oid);
        std::fs::remove_file(marker).unwrap();
        run(&["update-ref", "refs/heads/topic", "HEAD"]);
        let moved = refs(&root);
        assert!(rename
            .rename(&state, Some(&submit("renamed")))
            .await
            .is_err());
        assert!(local.delete(&state, &preview, true).await.is_err());
        assert_eq!(refs(&root), moved);
        run(&["update-ref", "refs/heads/topic", &oid]);
        let rename = LocalBranch::read(&state, &topic, tab, false).await.unwrap();
        assert!(rename
            .rename(&state, Some(&submit("renamed")))
            .await
            .unwrap());
        expected.remove("refs/heads/topic");
        expected.insert("refs/heads/renamed".into(), oid.clone());
        assert_eq!(refs(&root), expected);
        assert_eq!(run(&["config", "branch.renamed.merge"]), "refs/heads/topic");
        let unmerged = LocalBranch::read(&state, &request("renamed"), tab, true)
            .await
            .unwrap();
        let lost = unmerged.unmerged(&state).await.unwrap();
        assert_eq!(lost, preview);
        assert!(unmerged.delete(&state, &lost, true).await.unwrap());
        expected.remove("refs/heads/renamed");
        assert_eq!(refs(&root), expected);
        let merged = LocalBranch::read(&state, &request("merged"), tab, true)
            .await
            .unwrap();
        assert!(merged.unmerged(&state).await.unwrap().is_empty());
        assert!(merged.delete(&state, &[], true).await.unwrap());
        expected.remove("refs/heads/merged");
        assert_eq!(refs(&root), expected);
        assert_eq!(working(&root), dirty);
        assert_eq!((refs(&active), working(&active)), other);
        assert_eq!(working(&side), linked);
    }

    #[tokio::test]
    async fn selected_delete_preflights_both_clones_and_reports_partial_git_failures() {
        if !isolated("handlers::log::local_ref::tests::selected_delete_preflights_both_clones_and_reports_partial_git_failures") {return;}
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("a").canonicalize().unwrap();
        let b = cleanup.repo("b").canonicalize().unwrap();
        let state = crate::test_state();
        for (repo, label) in [(&a, "A"), (&b, "B")] {
            git(repo, &["branch", "merged"]);
            git(repo, &["tag", "merged"]);
            write(repo, "a.txt", label);
            commit_all(repo, label);
            git(repo, &["branch", "sibling"]);
            write(repo, "a.txt", "staged");
            git(repo, &["add", "a.txt"]);
            write(repo, "a.txt", "local");
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let multi = open_tab(&state, json!({"mode":"log","repoRoots":[a],"multi":true}))
            .await
            .unwrap();
        let tab = multi["tabId"].as_str();
        let row = |root: &Path, name: &str| json!({"root":root,"type":"local","name":name,"expectedHash":refs(root)[&format!("refs/heads/{name}")],"expectedHead":refs(root)["HEAD"],"currentBranch":"main"});
        let left = row(&a, "merged");
        let right = row(&b, "merged");
        let batch = json!({"targets":[left,right]});
        let before = (working(&a), working(&b));
        let mut aa = refs(&a);
        let mut bb = refs(&b);
        let (targets, prompt) = batch_preview(&state, &batch, tab).await.unwrap();
        assert_eq!(prompt["buttons"][0]["id"], "Cancel");
        assert_eq!(prompt["buttons"][0]["primary"], true);
        let detail = prompt["details"].as_str().unwrap();
        for root in [&a, &b] {
            assert!(detail.contains(root.to_str().unwrap()));
            assert!(detail.contains(&format!(
                "refs/heads/merged @ {}",
                refs(root)["refs/heads/merged"]
            )));
        }
        assert!(!detail.contains("sibling"));
        assert_eq!(
            apply_batch(&state, &targets, Some(&json!({"button":"Cancel"})))
                .await
                .unwrap(),
            0
        );
        for invalid in [
            row(&b, "main"),
            left.clone(),
            json!({"type":"tag", "name":"merged"}),
        ] {
            assert!(
                batch_preview(&state, &json!({"targets":[left,invalid]}), tab)
                    .await
                    .is_err()
            );
        }
        let yes = json!({"button":"Delete"});
        git(&b, &["update-ref", "refs/heads/merged", "HEAD"]);
        let moved = refs(&b);
        assert!(apply_batch(&state, &targets, Some(&yes)).await.is_err());
        assert_eq!(refs(&a), aa);
        assert_eq!(refs(&b), moved);
        git(
            &b,
            &["update-ref", "refs/heads/merged", &bb["refs/heads/merged"]],
        );
        // A concurrent Git command holds only the second destination.
        let lock = b.join(".git/refs/heads/merged.lock");
        std::fs::write(&lock, b"busy").unwrap();
        let err = apply_batch(&state, &targets, Some(&yes)).await.unwrap_err();
        assert!(err.message.contains("Deleted 1/2"), "{}", err.message);
        assert!(err.message.contains(b.to_str().unwrap()));
        aa.remove("refs/heads/merged");
        assert_eq!(refs(&a), aa);
        assert_eq!(refs(&b), bb);
        assert_eq!(std::fs::read(&lock).unwrap(), b"busy");
        std::fs::remove_file(lock).unwrap();
        let second = json!({"targets":[right,row(&b,"sibling")]});
        let (targets, _) = batch_preview(&state, &second, tab).await.unwrap();
        assert_eq!(apply_batch(&state, &targets, Some(&yes)).await.unwrap(), 2);
        bb.remove("refs/heads/merged");
        bb.remove("refs/heads/sibling");
        assert_eq!(refs(&a), aa);
        assert_eq!(refs(&b), bb);
        assert_eq!((working(&a), working(&b)), before);
    }
}
