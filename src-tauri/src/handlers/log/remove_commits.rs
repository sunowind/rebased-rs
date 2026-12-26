//! Confirm and scope selected history edits from the main Log.
use super::*;
use rebased_types::ops::RebaseTodoAction;
use std::collections::HashSet;

struct Review {
    plan: LogRebasePlan,
    targets: Vec<checkout::Target>,
    selected: HashSet<String>,
    action: &'static str,
}

fn stale() -> RpcError {
    invalid("The selected commits or checked-out branch changed. Reopen the Log menu.")
}

impl Review {
    async fn capture(
        state: &AppState,
        tab_id: &str,
        args: &Value,
        id: &str,
    ) -> Result<Self, RpcError> {
        if state
            .log
            .tab(tab_id)
            .ok_or_else(stale)?
            .is_file_history()
            .await
            || !args["path"].is_null()
            || !args["roots"].is_null()
        {
            return Err(stale());
        }
        let root = str_field(args, "root").ok_or_else(stale)?;
        let requested = args["hashes"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(stale)?;
        let mut selected = HashSet::new();
        let mut targets = Vec::new();
        let mut hashes = Vec::new();
        for hash in requested {
            let hash = hash
                .as_str()
                .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .filter(|h| selected.insert((*h).to_owned()))
                .ok_or_else(stale)?;
            let mut one = args.clone();
            one["hashes"] = json!([hash]);
            targets.push(checkout::Target::capture(state, tab_id, &one).await?);
            hashes.push(hash.to_owned());
        }
        let undo = id == "undo";
        let squash = id == "squash";
        if undo
            && (hashes.len() != 1
                || args["expectedHead"].as_str() != hashes.first().map(String::as_str))
        {
            return Err(invalid(
                "Only the last commit of the current branch can be undone.",
            ));
        }
        let first = history::oldest_of(&state.executor, Path::new(&root), &hashes).await;
        let mut oldest = args.clone();
        oldest["hashes"] = json!([first]);
        let plan = plan_interactive_rebase_from_log(state, &oldest).await?;
        let present = plan
            .commits
            .iter()
            .filter(|c| selected.contains(&c.hash))
            .count();
        if present != selected.len() {
            return Err(stale());
        }
        // The oldest selected commit is the beginning of this range. Requiring
        // its first N entries to be selected preserves the order of all others.
        if squash
            && (selected.len() < 2
                || !plan
                    .commits
                    .iter()
                    .take(selected.len())
                    .all(|item| selected.contains(&item.hash)))
        {
            return Err(invalid("Select at least two consecutive commits to squash. Intervening commits will not be moved."));
        }
        if id == "drop" && plan.base.is_none() && present == plan.commits.len() {
            return Err(invalid(
                "Dropping all commits would remove the branch. Undo its last commit instead.",
            ));
        }
        let review = Self {
            plan,
            targets,
            selected,
            action: if undo {
                "Undo Commit"
            } else if squash {
                "Squash Commits"
            } else {
                "Drop Commit(s)"
            },
        };
        review.verify(state, tab_id).await?;
        Ok(review)
    }

    async fn verify(&self, state: &AppState, tab_id: &str) -> Result<(), RpcError> {
        for target in &self.targets {
            target.verify(state, tab_id).await?;
        }
        if self.action != "Undo Commit" {
            self.targets[0]
                .require_clean_rewrite(state, self.action)
                .await?;
        }
        verify_log_rebase_head(state, &self.plan.root, &self.plan.pin).await
    }

    fn props(&self) -> Value {
        let mut details = format!(
            "Repository: {}\nBranch: {}\nHEAD: {}\n",
            self.plan.root, self.plan.pin.branch, self.plan.pin.head
        );
        details.push_str(if self.action == "Undo Commit" {
            "Commit to undo:\n"
        } else {
            "Reviewed range (oldest to newest):\n"
        });
        for commit in &self.plan.commits {
            let disposition =
                if self.action == "Squash Commits" && self.selected.contains(&commit.hash) {
                    "Squash"
                } else if self.action == "Undo Commit" {
                    "Undo"
                } else if self.selected.contains(&commit.hash) {
                    "Drop"
                } else {
                    "Keep"
                };
            details.push_str(&format!(
                "{disposition} {} {}\n",
                commit.hash, commit.subject
            ));
        }
        if self.action == "Squash Commits" {
            let messages = self
                .plan
                .commits
                .iter()
                .filter(|item| self.selected.contains(&item.hash))
                .map(|item| item.body.clone())
                .collect::<Vec<_>>();
            return json!({
                "label": "Combine the marked commits on this branch. Later commits are replayed in place and may get new revision IDs.",
                "details": details,
                "message": history::pretty_squash(&messages),
                "squash": true,
            });
        }
        dialog::confirm_props(
            self.action,
            if self.action == "Undo Commit" {
                "Undo the last commit on this branch? Staged changes and working files will stay as they are."
            } else {
                "Drop only the marked commits? Retained commits in this range are replayed and can have new revision IDs. No local changes will be stashed automatically."
            },
            &[("Cancel", true), (self.action, false)],
            Some(&details),
        )
    }

    async fn finish(
        &self,
        state: &AppState,
        tab_id: &str,
        answer: Option<&Value>,
    ) -> Result<Option<OperationOutcome>, RpcError> {
        if answer.and_then(dialog::chosen_button).as_deref() != Some(self.action) {
            return Ok(None);
        }
        let message = if self.action == "Squash Commits" {
            Some(
                answer
                    .and_then(|answer| answer["message"].as_str())
                    .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
                    .ok_or_else(|| invalid("Enter a message for the squashed commit."))?,
            )
        } else {
            None
        };
        let _guard = state.commit.lock().await;
        self.verify(state, tab_id).await?;
        let root = Path::new(&self.plan.root);
        let pin = &self.plan.pin;
        if self.action == "Undo Commit" {
            // Compare-and-swap precisely the reviewed branch, never a newly active HEAD.
            let mut args = vec!["update-ref", "-m", "Undo Commit"];
            if pin.base.is_none() {
                args.push("-d");
            }
            args.push(&pin.branch);
            if let Some(parent) = pin.base.as_deref() {
                args.push(parent);
            }
            args.push(&pin.head);
            state.executor.run(Some(root), &args).await?;
            return Ok(Some(OperationOutcome::Success {
                output: String::new(),
            }));
        }
        let entries = self
            .plan
            .commits
            .iter()
            .enumerate()
            .map(|(index, commit)| RebaseEntry {
                hash: commit.hash.clone(),
                subject: commit.subject.clone(),
                action: if self.selected.contains(&commit.hash) {
                    match message {
                        Some(_) if index == 0 => RebaseTodoAction::Pick,
                        Some(_) => RebaseTodoAction::Fixup,
                        None => RebaseTodoAction::Drop,
                    }
                } else {
                    RebaseTodoAction::Pick
                },
                message: message
                    .filter(|_| index + 1 == self.selected.len())
                    .map(str::to_owned),
            })
            .collect();
        let opts = history::InteractiveRebaseOptions {
            pin: Some(pin.clone()),
            disable_rerere: true,
            extra_args: [
                "--no-autostash",
                "--no-update-refs",
                "--no-rebase-merges",
                "--keep-empty",
                "--empty=keep",
                "--reapply-cherry-picks",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            // The test binary is not a Tauri entry point. Exercise Git with the pinned spec.
            #[cfg(test)]
            sequence_editor: Some(
                r#"python3 -c 'import json,pathlib,sys
spec=json.load(open(sys.argv[1]))
todo=pathlib.Path(sys.argv[2])
assert spec["mode"]=="replacePinned"
for name,key in [("orig-head","head"),("head-name","branch"),("onto","base")]:
    if spec["pin"][key] is not None:
        assert (todo.parent/name).read_text()==spec["pin"][key]+"\n"
todo.write_text(spec["todo"])' {spec}"#
                    .into(),
            ),
            ..Default::default()
        };
        Ok(Some(
            history::interactive_rebase(
                &state.executor,
                root,
                self.plan.base.as_deref(),
                entries,
                &opts,
            )
            .await?,
        ))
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
    let kind = if id == "squash" {
        "log.newCommitMessage"
    } else {
        "confirm"
    };
    let answer = show_dialog(app, &state.dialogs, kind, review.props(), None).await?;
    let Some(result) = review.finish(state, tab_id, answer.as_ref()).await? else {
        return Ok(Value::Null);
    };
    crate::handlers::ops::after_dialog_operation(app, state, &review.plan.root).await;
    if review.action == "Undo Commit" {
        let commit = &review.plan.commits[0];
        return Ok(json!({"hash": commit.hash, "message": commit.body}));
    }
    dialog::open_conflicts_if_any(app, state, &review.plan.root).await?;
    if !result.is_success() {
        return Err(invalid(format!(
            "{} did not complete. Inspect the current branch and rebase before continuing: {}",
            review.action,
            result.output()
        )));
    }
    Ok(outcome_json(&result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    type Snapshot = (String, Vec<u8>, Vec<(String, Vec<u8>)>, bool);

    fn snapshot(root: &Path) -> Snapshot {
        let refs = git(root, &["show-ref", "--head"]);
        let index = std::fs::read(root.join(".git/index")).unwrap();
        let files = ["a.txt", "remove-one", "keep", "remove-two", "tip"]
            .into_iter()
            .filter_map(|path| {
                std::fs::read(root.join(path))
                    .ok()
                    .map(|bytes| (path.to_owned(), bytes))
            })
            .collect();
        (refs, index, files, root.join(".git/rebase-merge").exists())
    }

    #[tokio::test]
    async fn undo_drop_require_review_and_touch_only_exact_branch_and_commits() {
        if !isolated("handlers::log::remove_commits::tests::undo_drop_require_review_and_touch_only_exact_branch_and_commits") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("remove-a").canonicalize().unwrap();
        let b = cleanup.repo("remove-b").canonicalize().unwrap();
        for root in [&a, &b] {
            for path in ["remove-one", "keep", "remove-two", "tip"] {
                write(root, path, path);
                commit_all(root, path);
            }
        }
        // Real user edits in both repositories; Undo must preserve staged and
        // unstaged bytes, and Drop must leave them alone until clean.
        for root in [&a, &b] {
            write(root, "a.txt", "staged");
            git(root, &["add", "--", "a.txt"]);
            write(root, "a.txt", "later unstaged");
        }
        let other = snapshot(&a);
        let rev = |name: &str| git(&b, &["rev-parse", name]).trim().to_owned();
        let head = rev("HEAD");
        let previous = rev("HEAD^");
        let keep = rev("HEAD~2");
        let oldest = rev("HEAD~3");
        let base = rev("HEAD~4");
        git(&b, &["branch", "untouched", &head]);
        git(&b, &["config", "rebase.autostash", "true"]);
        git(&b, &["config", "rebase.updateRefs", "true"]);
        let state = crate::test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(a.to_str().map(str::to_owned));
        let tab = open_tab(&state, json!({"mode":"log", "repoRoots":[b]}))
            .await
            .unwrap();
        let tab = tab["tabId"].as_str().unwrap();
        let args = |hashes: &[&str]| {
            json!({"root":b, "hashes":hashes,
            "expectedHead":head,"expectedBranch":"main"})
        };
        let yes = |action| json!({"button":action});
        let undo = Review::capture(&state, tab, &args(&[&head]), "undo")
            .await
            .unwrap();
        assert!(Review::capture(&state, tab, &args(&[&oldest]), "undo")
            .await
            .is_err());
        assert!(
            Review::capture(&state, tab, &args(&[&head, &oldest]), "undo")
                .await
                .is_err()
        );
        let mut wrong = args(&[&head]);
        wrong["root"] = json!(a);
        assert!(Review::capture(&state, tab, &wrong, "undo").await.is_err());
        let snapshot_before = snapshot(&b);
        for answer in [None, Some(yes("Cancel"))] {
            let (id, result) = state.dialogs.open("confirm", None);
            let (method, payload) = answer.map_or(("cancel", Value::Null), |v| ("submit", v));
            dialog::call_core(&state, &id, method, payload)
                .await
                .unwrap();
            assert!(undo
                .finish(&state, tab, result.await.unwrap().as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(snapshot(&b), snapshot_before);
        }
        git(&b, &["switch", "untouched"]);
        let stale = snapshot(&b);
        assert!(undo
            .finish(&state, tab, Some(&yes(undo.action)))
            .await
            .is_err());
        assert_eq!(snapshot(&b), stale);
        git(&b, &["switch", "main"]);
        let before_undo = snapshot(&b);
        assert!(undo
            .finish(&state, tab, Some(&yes(undo.action)))
            .await
            .unwrap()
            .unwrap()
            .is_success());
        let after_undo = snapshot(&b);
        assert_eq!(rev("HEAD"), previous);
        assert_eq!(rev("refs/heads/untouched"), head);
        assert_eq!(after_undo.1, before_undo.1);
        assert_eq!(after_undo.2, before_undo.2);
        assert_eq!(snapshot(&a), other);
        // Fixture restore only: reconstruct the review condition.
        git(&b, &["reset", "--hard", &head]);
        let drop_args = args(&[&previous, &oldest]);
        let drop = Review::capture(&state, tab, &drop_args, "drop")
            .await
            .unwrap();
        let props = drop.props();
        let details = props["details"].as_str().unwrap();
        let lines: Vec<_> = details
            .lines()
            .filter(|line| line.starts_with("Drop ") || line.starts_with("Keep "))
            .collect();
        assert_eq!(
            lines,
            [
                format!("Drop {oldest} remove-one"),
                format!("Keep {keep} keep"),
                format!("Drop {previous} remove-two"),
                format!("Keep {head} tip")
            ]
        );
        let before_drop = snapshot(&b);
        for answer in [None, Some(yes("Cancel"))] {
            assert!(drop
                .finish(&state, tab, answer.as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(snapshot(&b), before_drop);
        }
        write(&b, "a.txt", "only in index");
        git(&b, &["add", "--", "a.txt"]);
        write(&b, "a.txt", "hello\n");
        let dirty = snapshot(&b);
        assert!(drop
            .finish(&state, tab, Some(&yes(drop.action)))
            .await
            .is_err());
        assert_eq!(snapshot(&b), dirty);
        assert!(git(&b, &["stash", "list"]).is_empty());
        git(&b, &["reset", "--hard", &head]);
        let outcome = drop
            .finish(&state, tab, Some(&yes(drop.action)))
            .await
            .unwrap()
            .unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(git(&b, &["log", "-2", "--format=%s"]).trim(), "tip\nkeep");
        assert_eq!(rev("HEAD~2"), base);
        assert_eq!(rev("refs/heads/untouched"), head);
        assert!(!b.join("remove-one").exists() && !b.join("remove-two").exists());
        assert_eq!(std::fs::read(b.join("keep")).unwrap(), b"keep");
        assert_eq!(std::fs::read(b.join("tip")).unwrap(), b"tip");
        assert!(git(&b, &["status", "--porcelain"]).is_empty());
        assert!(git(&b, &["stash", "list"]).is_empty());
        assert_eq!(snapshot(&a), other);
    }

    #[tokio::test]
    async fn drop_leaves_a_real_conflict_unresolved_even_with_rerere_enabled() {
        if !isolated("handlers::log::remove_commits::tests::drop_leaves_a_real_conflict_unresolved_even_with_rerere_enabled") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let b = cleanup.repo("remove-conflict").canonicalize().unwrap();
        let rev = |name: &str| git(&b, &["rev-parse", name]).trim().to_owned();
        let base = rev("HEAD");
        write(&b, "a.txt", "line selected for removal");
        commit_all(&b, "drop middle");
        let selected = rev("HEAD");
        write(&b, "a.txt", "line from retained commit");
        commit_all(&b, "keep tip");
        let head = rev("HEAD");
        git(&b, &["branch", "untouched", &head]);
        git(&b, &["config", "rerere.enabled", "true"]);
        let state = crate::test_state();
        state.repos.open(&b).await.unwrap().unwrap();
        let tab = open_tab(&state, json!({"mode":"log","repoRoots":[b]}))
            .await
            .unwrap();
        let tab = tab["tabId"].as_str().unwrap();
        let args =
            json!({"root":b,"expectedBranch":"main","expectedHead":head,"hashes":[selected]});
        let review = Review::capture(&state, tab, &args, "drop").await.unwrap();
        let result = review
            .finish(&state, tab, Some(&json!({"button":review.action})))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(result, OperationOutcome::Conflicts { .. }),
            "{}",
            result.output()
        );
        assert_eq!(rev("refs/heads/main"), head);
        assert_eq!(rev("refs/heads/untouched"), head);
        assert_eq!(rev("HEAD"), base);
        assert_eq!(git(&b, &["ls-files", "-u"]).lines().count(), 3);
        assert!(std::fs::read_to_string(b.join("a.txt"))
            .unwrap()
            .contains("<<<<<<<"));
        assert!(!b.join(".git/rr-cache").exists());
        assert!(git(&b, &["stash", "list"]).is_empty());
    }

    #[tokio::test]
    async fn squash_only_contiguous_reviewed_commits_and_preserve_unselected_state() {
        if !isolated("handlers::log::remove_commits::tests::squash_only_contiguous_reviewed_commits_and_preserve_unselected_state") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("squash-other").canonicalize().unwrap();
        let b = cleanup.repo("squash-selected").canonicalize().unwrap();
        for root in [&a, &b] {
            for path in ["remove-one", "keep", "remove-two", "tip"] {
                write(root, path, path);
                commit_all(root, path);
            }
        }
        // A real other-repository edit plus same branch and selected SHAs.
        write(&a, "a.txt", "independent edit");
        git(&a, &["add", "--", "a.txt"]);
        write(&a, "a.txt", "independent unstaged");
        let other = snapshot(&a);
        let run = |args: &[&str]| git(&b, args).trim().to_owned();
        let head = run(&["rev-parse", "HEAD"]);
        let newest = run(&["rev-parse", "HEAD^"]);
        let oldest = run(&["rev-parse", "HEAD~2"]);
        let earlier = run(&["rev-parse", "HEAD~3"]);
        let base = run(&["rev-parse", "HEAD~4"]);
        let final_tree = run(&["rev-parse", "HEAD^{tree}"]);
        git(&b, &["branch", "unchanged", &newest]);
        git(&b, &["config", "rebase.updateRefs", "true"]);
        git(&b, &["config", "rebase.autostash", "true"]);
        let state = crate::test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(a.to_str().map(str::to_owned));
        let tab = open_tab(&state, json!({"mode":"log","repoRoots":[b]}))
            .await
            .unwrap();
        let tab = tab["tabId"].as_str().unwrap();
        let args = |hashes: &[&str]| json!({"root":b, "expectedBranch":"main","expectedHead":head,"hashes":hashes});
        let initial = snapshot(&b);
        assert!(
            Review::capture(&state, tab, &args(&[&newest, &earlier]), "squash")
                .await
                .is_err()
        );
        assert!(Review::capture(&state, tab, &args(&[&newest]), "squash")
            .await
            .is_err());
        assert_eq!(snapshot(&b), initial);
        let review = Review::capture(&state, tab, &args(&[&newest, &oldest]), "squash")
            .await
            .unwrap();
        let props = review.props();
        assert_eq!(props["message"].as_str(), Some("keep\n\n\nremove-two"));
        let details = props["details"].as_str().unwrap();
        assert!(details.contains(&format!(
            "Squash {oldest} keep\nSquash {newest} remove-two\nKeep {head} tip\n"
        )));
        for value in [None, Some(json!({"button":"Cancel","message":"ignored"}))] {
            let (id, result) = state.dialogs.open("log.newCommitMessage", None);
            let (method, payload) = value.map_or(("cancel", Value::Null), |v| ("submit", v));
            dialog::call_core(&state, &id, method, payload)
                .await
                .unwrap();
            assert!(review
                .finish(&state, tab, result.await.unwrap().as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(snapshot(&b), initial);
        }
        let accept = json!({"button":"Squash Commits","message":"my exact new message\n\nbody"});
        assert!(review
            .finish(
                &state,
                tab,
                Some(&json!({"button":"Squash Commits","message":" "}))
            )
            .await
            .is_err());
        assert_eq!(snapshot(&b), initial);
        git(&b, &["switch", "-c", "stale"]);
        let stale = snapshot(&b);
        assert!(review.finish(&state, tab, Some(&accept)).await.is_err());
        assert_eq!(snapshot(&b), stale);
        git(&b, &["switch", "main"]);
        write(&b, "a.txt", "staged only");
        git(&b, &["add", "--", "a.txt"]);
        write(&b, "a.txt", "hello\n");
        let dirty = snapshot(&b);
        assert!(review.finish(&state, tab, Some(&accept)).await.is_err());
        assert_eq!(snapshot(&b), dirty);
        assert!(run(&["stash", "list"]).is_empty());
        git(&b, &["reset", "--hard", &head]);
        let done = review
            .finish(&state, tab, Some(&accept))
            .await
            .unwrap()
            .unwrap();
        assert!(done.is_success(), "{}", done.output());
        assert_eq!(
            run(&["log", "-3", "--format=%s"]),
            "tip\nmy exact new message\nremove-one"
        );
        assert_eq!(
            run(&["log", "-1", "--format=%B", "HEAD^"]),
            "my exact new message\n\nbody"
        );
        assert_eq!(run(&["rev-parse", "HEAD~2"]), earlier);
        assert_eq!(run(&["rev-parse", "HEAD~3"]), base);
        assert_eq!(run(&["rev-parse", "refs/heads/unchanged"]), newest);
        assert_eq!(run(&["write-tree"]), final_tree);
        assert_eq!(run(&["rev-parse", "HEAD^{tree}"]), final_tree);
        assert_eq!(snapshot(&b).2, initial.2);
        assert!(run(&["status", "--porcelain"]).is_empty());
        assert_eq!(snapshot(&a), other);
    }
}
