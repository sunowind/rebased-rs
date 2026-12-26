//! Cherry-pick / revert the complete commits explicitly selected in one Log.
use super::*;

struct Review {
    root: String,
    destination: String,
    head: String,
    targets: Vec<checkout::Target>,
    hashes: Vec<String>,
    path: Option<String>,
    revert: bool,
}

fn stale() -> RpcError {
    invalid("The selection, branch or File History changed. Reopen the Log menu.")
}

impl Review {
    async fn capture(
        state: &AppState,
        tab_id: &str,
        args: &Value,
        id: &str,
    ) -> Result<Self, RpcError> {
        let root = args["root"].as_str().ok_or_else(stale)?.to_owned();
        let tab = state.log.tab(tab_id).ok_or_else(stale)?;
        let path = if tab.is_file_history().await {
            let (history_root, path) = tab.history_file().await.ok_or_else(stale)?;
            if history_root != root || args["path"].as_str() != Some(&path) {
                return Err(stale());
            }
            Some(path)
        } else {
            if !args["path"].is_null() {
                return Err(stale());
            }
            None
        };
        let requested = args["hashes"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(stale)?;
        let mut seen = std::collections::HashSet::new();
        let mut targets = Vec::with_capacity(requested.len());
        let mut hashes = Vec::with_capacity(requested.len());
        for value in requested {
            let hash = value
                .as_str()
                .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .filter(|h| seen.insert(*h))
                .ok_or_else(stale)?;
            let mut one = args.clone();
            one["hashes"] = json!([hash]);
            targets.push(checkout::Target::capture(state, tab_id, &one).await?);
            let raw = state
                .executor
                .run_with(
                    Some(Path::new(&root)),
                    &["cat-file", "commit", hash],
                    rebased_core::exec::ExecOptions {
                        quiet: true,
                        ..Default::default()
                    },
                )
                .await?;
            if raw
                .stdout
                .split(|byte| *byte == b'\n')
                .take_while(|line| !line.is_empty())
                .filter(|line| line.starts_with(b"parent "))
                .count()
                > 1
            {
                return Err(invalid(
                    "Merge commits require an explicit mainline parent and are not supported here.",
                ));
            }
            hashes.push(hash.to_owned());
        }
        let revert = id == "revert";
        let mut hashes =
            history::sort_oldest_first(&state.executor, Path::new(&root), &hashes).await?;
        if revert {
            hashes.reverse();
        }
        let review = Self {
            root,
            destination: args["expectedBranch"]
                .as_str()
                .unwrap_or("Detached HEAD")
                .to_owned(),
            head: args["expectedHead"].as_str().ok_or_else(stale)?.to_owned(),
            targets,
            hashes,
            path,
            revert,
        };
        review.verify(state, tab_id).await?;
        Ok(review)
    }

    async fn verify(&self, state: &AppState, tab_id: &str) -> Result<(), RpcError> {
        let tab = state.log.tab(tab_id).ok_or_else(stale)?;
        if let Some(path) = &self.path {
            if tab.history_file().await != Some((self.root.clone(), path.clone())) {
                return Err(stale());
            }
        }
        for item in &self.targets {
            item.verify(state, tab_id).await?;
        }
        Ok(())
    }

    fn props(&self) -> Value {
        let verb = if self.revert { "Revert" } else { "Cherry-Pick" };
        let mut details = format!(
            "Repository: {}\nTarget branch: {:?}\nHEAD: {}\n",
            self.root, self.destination, self.head
        );
        let prompt = if self.revert {
            "Reverse the selected whole commits on this branch?"
        } else {
            "Cherry-pick the selected whole commits onto this branch?"
        };
        let message = format!(
            "{prompt} This can change files other than the one shown in File History. Local changes will not be stashed automatically."
        );
        if let Some(path) = &self.path {
            details.push_str(&format!("File History: {path:?}\n"));
        }
        details.push_str("Execution order (first to last):\n");
        details.push_str(&self.hashes.join("\n"));
        dialog::confirm_props(
            verb,
            &message,
            &[("Cancel", true), (verb, false)],
            Some(&details),
        )
    }

    async fn finish(
        &self,
        state: &AppState,
        tab_id: &str,
        choice: Option<&Value>,
    ) -> Result<Option<OperationOutcome>, RpcError> {
        let verb = if self.revert { "Revert" } else { "Cherry-Pick" };
        if choice.and_then(dialog::chosen_button).as_deref() != Some(verb) {
            return Ok(None);
        }
        let _guard = state.commit.lock().await;
        self.verify(state, tab_id).await?;
        let root = Path::new(&self.root);
        let mut args = vec!["-c", "rerere.enabled=false"];
        if self.revert {
            args.extend(["revert", "--no-edit"]);
        } else {
            args.extend(["cherry-pick", "--allow-empty"]);
        }
        args.extend(self.hashes.iter().map(String::as_str));
        // No force, stash, or reuse of a conflict resolution from another operation.
        let result =
            engine::run_conflict_aware(&state.executor, root, &args, &RunOptions::default())
                .await?;
        Ok(Some(result))
    }
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
    id: &str,
) -> Result<Value, RpcError> {
    let review = Review::capture(state, tab_id, args, id).await?;
    let answer = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
    let Some(outcome) = review.finish(state, tab_id, answer.as_ref()).await? else {
        return Ok(Value::Null);
    };
    dialog::open_conflicts_if_any(app, state, &review.root).await?;
    super::super::ops::after_dialog_operation(app, state, &review.root).await;
    super::super::ops::require_outcome_ok(&outcome)?;
    if let OperationOutcome::Stopped { output } = &outcome {
        return Err(invalid(output.clone()));
    }
    Ok(outcome_json(&outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    type Snapshot = (String, Vec<u8>, [Vec<u8>; 2], Option<Vec<u8>>);

    fn snapshot(root: &Path) -> Snapshot {
        (
            git(root, &["show-ref", "--head"]),
            std::fs::read(root.join(".git/index")).unwrap(),
            ["a.txt", "neighbor.txt"].map(|name| std::fs::read(root.join(name)).unwrap()),
            std::fs::read(root.join(".git/CHERRY_PICK_HEAD")).ok(),
        )
    }

    #[tokio::test]
    async fn exact_log_and_history_whole_commits_preserve_other_repository_and_cancel() {
        if !isolated(
            "handlers::log::apply_commits::tests::exact_log_and_history_whole_commits_preserve_other_repository_and_cancel",
        ) {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("replay-a").canonicalize().unwrap();
        let b = cleanup.repo("replay-b").canonicalize().unwrap();
        for repo in [&a, &b] {
            write(repo, "neighbor.txt", "base neighbor");
            commit_all(repo, "base neighboring file");
        }
        write(&a, "a.txt", "staged separate repo");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "unstaged separate repo");
        let other = snapshot(&a);
        let run = |args: &[&str]| git(&b, args).trim().to_owned();
        run(&["switch", "-c", "side"]);
        write(&b, "a.txt", "selected older");
        write(&b, "neighbor.txt", "neighbor selected by that whole commit");
        commit_all(&b, "older selected");
        let selected = run(&["rev-parse", "HEAD"]);
        write(&b, "a.txt", "not this later commit");
        commit_all(&b, "later not selected");
        run(&["switch", "main"]);
        let state = crate::test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(a.to_str().map(str::to_owned));

        let open = |mode: &'static str| {
            let state = &state;
            let b = &b;
            async move {
                let mut args = json!({"mode":mode, "repoRoots":[b]});
                if mode == "history" {
                    args["paths"] = json!(["a.txt"]);
                }
                open_tab(state, args).await.unwrap()["tabId"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        let capture = |hashes: &[String], file: bool| {
            json!({
                "root":b,"hashes":hashes,"expectedHead":run(&["rev-parse","HEAD"]),
                "expectedBranch":"main","path":file.then_some("a.txt"),
            })
        };
        let yes = |verb| json!({"button":verb});
        let file = open("history").await;
        let args = capture(std::slice::from_ref(&selected), true);
        let plan = Review::capture(&state, &file, &args, "cherryPick")
            .await
            .unwrap();
        let props = plan.props();
        assert!(props["message"].as_str().unwrap().contains("whole commits"));
        let shown = props["details"].as_str().unwrap();
        for needle in [b.to_str().unwrap(), "a.txt", &selected] {
            assert!(shown.contains(needle));
        }
        let before = snapshot(&b);
        for choice in [None, Some(yes("Cancel"))] {
            let (id, answer) = state.dialogs.open("confirm", None);
            let (method, payload) = choice.map_or(("cancel", Value::Null), |v| ("submit", v));
            dialog::call_core(&state, &id, method, payload)
                .await
                .unwrap();
            assert!(plan
                .finish(&state, &file, answer.await.unwrap().as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(snapshot(&b), before);
        }
        run(&["branch", "other"]);
        run(&["switch", "other"]);
        assert!(plan
            .finish(&state, &file, Some(&yes("Cherry-Pick")))
            .await
            .is_err());
        run(&["switch", "main"]);
        let mut bad = args.clone();
        bad["path"] = json!("neighbor.txt");
        assert!(Review::capture(&state, &file, &bad, "cherryPick")
            .await
            .is_err());
        bad["path"] = json!("a.txt");
        bad["root"] = json!(a);
        assert!(Review::capture(&state, &file, &bad, "cherryPick")
            .await
            .is_err());
        assert_eq!(snapshot(&b).2, before.2);
        write(&b, "a.txt", "keep local edit");
        let dirty = snapshot(&b);
        let refusal = plan
            .finish(&state, &file, Some(&yes("Cherry-Pick")))
            .await
            .unwrap()
            .unwrap();
        assert!(super::super::super::ops::require_outcome_ok(&refusal).is_err());
        assert_eq!(snapshot(&b).0, dirty.0);
        assert_eq!(snapshot(&b).2, dirty.2);
        assert_eq!(run(&["stash", "list"]), "");
        run(&["restore", "--worktree", "--", "a.txt"]);
        let result = plan
            .finish(&state, &file, Some(&yes("Cherry-Pick")))
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_success(), "{}", result.output());
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"selected older");
        assert_eq!(
            std::fs::read(b.join("neighbor.txt")).unwrap(),
            b"neighbor selected by that whole commit"
        );
        assert_eq!(snapshot(&a), other);

        let picked = run(&["rev-parse", "HEAD"]);
        let file = open("history").await;
        let plan = Review::capture(&state, &file, &capture(&[picked], true), "revert")
            .await
            .unwrap();
        let result = plan
            .finish(&state, &file, Some(&yes("Revert")))
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_success(), "{}", result.output());
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"hello\n");
        assert_eq!(
            std::fs::read(b.join("neighbor.txt")).unwrap(),
            b"base neighbor"
        );
        let log = open("log").await;
        let plan = Review::capture(
            &state,
            &log,
            &capture(std::slice::from_ref(&selected), false),
            "cherryPick",
        )
        .await
        .unwrap();
        assert!(plan
            .finish(&state, &log, Some(&yes("Cherry-Pick")))
            .await
            .unwrap()
            .unwrap()
            .is_success());

        let first = run(&["rev-parse", "HEAD"]);
        write(&b, "a.txt", "second committed edit");
        commit_all(&b, "second commit");
        let second = run(&["rev-parse", "HEAD"]);
        // Refresh by opening a new log after the first operation so each SHA belongs to its view.
        let log = open("log").await;
        let plan = Review::capture(
            &state,
            &log,
            &capture(&[first.clone(), second.clone()], false),
            "revert",
        )
        .await
        .unwrap();
        assert_eq!(plan.hashes, [second.clone(), first.clone()]);
        assert!(plan.props()["details"]
            .as_str()
            .unwrap()
            .ends_with(&format!(
                "Execution order (first to last):\n{second}\n{first}"
            )));
        let result = plan
            .finish(&state, &log, Some(&yes("Revert")))
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_success(), "{}", result.output());
        assert_eq!(
            run(&["log", "-2", "--format=%s"]),
            "Revert \"older selected\"\nRevert \"second commit\""
        );
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"hello\n");
        assert_eq!(
            std::fs::read(b.join("neighbor.txt")).unwrap(),
            b"base neighbor"
        );
        assert_eq!(snapshot(&a), other);

        write(&b, "a.txt", "conflicting committed line");
        commit_all(&b, "conflict source");
        let head = run(&["rev-parse", "HEAD"]);
        let log = open("log").await;
        let plan = Review::capture(&state, &log, &capture(&[selected], false), "cherryPick")
            .await
            .unwrap();
        let result = plan
            .finish(&state, &log, Some(&yes("Cherry-Pick")))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(result, OperationOutcome::Conflicts { .. }),
            "{result:?}"
        );
        assert_eq!(run(&["rev-parse", "HEAD"]), head);
        assert!(run(&["ls-files", "-u"]).contains("a.txt"));
        assert_eq!(snapshot(&a), other);
    }
}
