//! Quick Merge and Rebase operate on the current branch, never the selected ref.
use super::*;

struct Review {
    pin: checkout::Target,
    reference: String,
    current: String,
    rebase: bool,
}

fn stale() -> RpcError {
    invalid("The selected ref or checkout changed. Refresh the branch list and try again.")
}

impl Review {
    async fn capture(state: &AppState, args: &Value, tab: Option<&str>) -> Result<Self, RpcError> {
        let rebase = match command_id(args["id"].as_str().ok_or_else(stale)?) {
            "rebaseCurrentOnto" => true,
            "mergeIntoCurrent" => false,
            _ => return Err(stale()),
        };
        let current = str_field(args, "currentBranch").ok_or_else(stale)?;
        let (pin, reference) = checkout::capture_ref(state, args, tab).await?;
        if reference == format!("refs/heads/{current}") || !args["arg"].is_null() {
            return Err(stale());
        }
        let review = Self {
            pin,
            reference,
            current,
            rebase,
        };
        review.verify_source(state).await?;
        Ok(review)
    }

    // A cached commit can still exist after the ref was deleted or moved.
    // Use the same fully qualified name and peeled commit as the menu.
    async fn verify_source(&self, state: &AppState) -> Result<(), RpcError> {
        let refs = engine::list_refs(
            &state.executor,
            Path::new(&self.pin.root),
            &Default::default(),
        )
        .await?;
        if !refs
            .iter()
            .any(|r| r.full_name == self.reference && r.hash == self.pin.hash)
        {
            return Err(stale());
        }
        Ok(())
    }

    fn verb(&self) -> &'static str {
        if self.rebase {
            "Rebase"
        } else {
            "Merge"
        }
    }

    fn props(&self) -> Value {
        let message = if self.rebase {
            "Rebase the current branch onto the selected revision? This rewrites the current branch and requires a clean working tree, including untracked and ignored files."
        } else {
            "Merge the selected revision into the current branch? The index and tracked files must be clean. Only fast-forward merges allow unrelated untracked and ignored files."
        };
        let details = format!(
            "Repository: {}\nCurrent: refs/heads/{} ({})\nSelected: {} ({})",
            self.pin.root, self.current, self.pin.head, self.reference, self.pin.hash
        );
        dialog::confirm_props(
            self.verb(),
            message,
            &[("Cancel", true), (self.verb(), false)],
            Some(&details),
        )
    }

    async fn finish(
        &self,
        state: &AppState,
        tab: Option<&str>,
        choice: Option<&Value>,
    ) -> Result<Option<OperationOutcome>, RpcError> {
        if choice.and_then(dialog::chosen_button).as_deref() != Some(self.verb()) {
            return Ok(None);
        }
        let _guard = state.commit.lock().await;
        let exec = &state.executor;
        let root = Path::new(&self.pin.root);
        self.pin.verify_ref(state, tab).await?;

        // A quick action has no Smart, Force, update-refs or preselected
        // conflict resolutions. Use only the reviewed immutable revision.
        let mut args = vec!["-c", "rerere.enabled=false"];
        if self.rebase {
            self.pin.require_clean_rewrite(state, self.verb()).await?;
            args.extend([
                "rebase",
                "--no-autostash",
                "--no-update-refs",
                "--no-fork-point",
                "--no-rebase-merges",
            ]);
        } else {
            if engine::get_config(exec, root, &format!("branch.{}.mergeOptions", self.current))
                .await
                .is_some_and(|value| !value.trim().is_empty())
            {
                return Err(invalid("This branch has custom merge options. Review them before merging from the command line."));
            }
            // Non-fast-forward Git merges can overwrite ignored files even
            // with --no-overwrite-ignore. Never relax the guard unless Git
            // itself must fast-forward. Respect a configured merge.ff=false.
            let ff_only = matches!(
                engine::get_config(exec, root, "merge.ff").await.as_deref(),
                None | Some("true" | "only")
            ) && engine::is_ancestor(exec, root, &self.pin.head, &self.pin.hash)
                .await;
            self.pin
                .require_clean_worktree(state, self.verb(), !ff_only)
                .await?;
            args.extend([
                "merge",
                "--no-edit",
                "--no-overwrite-ignore",
                "--no-autostash",
            ]);
            if ff_only {
                args.push("--ff-only");
            }
            args.push("--");
        }
        self.verify_source(state).await?;
        self.pin.verify_ref(state, tab).await?;
        args.push(&self.pin.hash);
        let outcome = engine::run_conflict_aware(exec, root, &args, &RunOptions::default()).await?;
        Ok(Some(outcome))
    }
}

pub(super) async fn run(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let review = Review::capture(state, args, tab).await?;
    let choice = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
    let Some(outcome) = review.finish(state, tab, choice.as_ref()).await? else {
        return Ok(Value::Null);
    };
    let root = &review.pin.root;
    crate::handlers::ops::after_dialog_operation(app, state, root).await;
    crate::handlers::ops::require_outcome_ok(&outcome)?;
    match &outcome {
        OperationOutcome::Conflicts { .. } => {
            dialog::start_conflicts_dialog(app, state, root).await?;
        }
        OperationOutcome::Stopped { output } => return Err(invalid(output.clone())),
        _ => {}
    }
    Ok(outcome_json(&outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    fn fixture(cleanup: &mut Cleanup, label: &str, conflict: bool) -> std::path::PathBuf {
        let repo = cleanup.repo(label).canonicalize().unwrap();
        git(&repo, &["tag", "-a", "topic", "-m", "other revision"]);
        git(&repo, &["switch", "-c", "topic"]);
        write(&repo, "a.txt", label);
        commit_all(&repo, "topic side");
        git(&repo, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
        git(&repo, &["switch", "main"]);
        write(&repo, if conflict { "a.txt" } else { "main.txt" }, "keep");
        commit_all(&repo, "current side");
        git(&repo, &["branch", "sibling"]);
        git(&repo, &["config", "rebase.updateRefs", "true"]);
        git(&repo, &["config", "rebase.autoStash", "true"]);
        git(&repo, &["config", "merge.autoStash", "true"]);
        repo
    }

    fn oid(repo: &Path, rev: &str) -> String {
        git(repo, &["rev-parse", rev]).trim().into()
    }

    fn snapshot(repo: &Path) -> (String, String, Vec<u8>, Vec<u8>) {
        (
            git(repo, &["show-ref", "--head"]),
            git(repo, &["symbolic-ref", "HEAD"]),
            std::fs::read(repo.join(".git/index")).unwrap(),
            std::fs::read(repo.join("a.txt")).unwrap(),
        )
    }

    fn request(b: &Path, rebase: bool) -> Value {
        json!({"id": if rebase {"rebaseCurrentOnto"} else {"mergeIntoCurrent"}, "root":b,
            "type":"local","name":"topic","currentBranch":"main","expectedHead":oid(b,"HEAD"),
            "expectedHash":oid(b,"refs/heads/topic")})
    }

    async fn check(rebase: bool, conflict: bool) {
        let mut cleanup = Cleanup::new();
        let a = fixture(&mut cleanup, "other", false);
        let b = fixture(&mut cleanup, "chosen", conflict);
        write(&a, "a.txt", "staged");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "unstaged");
        let state = crate::test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let multi = open_tab(&state, json!({"mode":"log","repoRoots":[a,b],"multi":true}))
            .await
            .unwrap();
        let tab = multi["tabId"].as_str().unwrap();
        let mut req = request(&b, rebase);
        let selected = if conflict {
            req["id"] = json!(format!(
                "ideagittool.branch.{}",
                req["id"].as_str().unwrap()
            ));
            req["name"] = json!("origin/topic");
            req["type"] = json!("remote");
            "refs/remotes/origin/topic"
        } else {
            "refs/heads/topic"
        };
        let scope = (!conflict).then_some(tab);
        let other = snapshot(&a);
        let original = snapshot(&b);
        let before = oid(&b, "HEAD");
        let source = oid(&b, selected);
        let tag = oid(&b, "refs/tags/topic");
        let review = Review::capture(&state, &req, scope).await.unwrap();
        let props = review.props();
        assert_eq!(props["buttons"][0]["id"], "Cancel");
        assert_eq!(props["buttons"][0]["primary"], true);
        let details = props["details"].as_str().unwrap();
        for bit in [
            b.to_str().unwrap(),
            "refs/heads/main",
            selected,
            &before,
            &source,
        ] {
            assert!(details.contains(bit), "{details}");
        }
        for cancel in [None, Some(json!({"button":"Cancel"}))] {
            assert!(review
                .finish(&state, scope, cancel.as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(snapshot(&b), original);
            assert_eq!(snapshot(&a), other);
        }
        let button = if rebase { "Rebase" } else { "Merge" };
        let outcome = review
            .finish(&state, scope, Some(&json!({"button":button})))
            .await
            .unwrap()
            .unwrap();
        if conflict {
            assert!(
                matches!(outcome, OperationOutcome::Conflicts { .. }),
                "{outcome:?}"
            );
            let (_, payload) = dialog::prepare_conflicts_dialog(&state, b.to_str().unwrap())
                .await
                .unwrap();
            assert_eq!(payload["rows"].as_array().unwrap().len(), 1);
            assert_eq!(payload["rows"][0]["root"], json!(b));
            assert_eq!(payload["rows"][0]["path"], "a.txt");
            assert_eq!(oid(&b, "refs/heads/main"), before);
            let (ours, theirs) = if rebase {
                (&source, &before)
            } else {
                (&before, &source)
            };
            assert_eq!(oid(&b, ":2:a.txt"), oid(&b, &format!("{ours}:a.txt")));
            assert_eq!(oid(&b, ":3:a.txt"), oid(&b, &format!("{theirs}:a.txt")));
            assert!(std::fs::read_to_string(b.join("a.txt"))
                .unwrap()
                .contains("<<<<<<<"));
        } else {
            assert!(outcome.is_success(), "{outcome:?}");
            assert_ne!(oid(&b, "HEAD"), before, "target omitted: {outcome:?}");
            assert_eq!(oid(&b, if rebase { "HEAD^" } else { "HEAD^2" }), source);
            if !rebase {
                assert_eq!(oid(&b, "HEAD^1"), before);
            }
            assert_eq!(git(&b, &["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
            assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"chosen");
            assert_eq!(std::fs::read(b.join("main.txt")).unwrap(), b"keep");
            assert!(git(&b, &["status", "--porcelain"]).is_empty());
        }
        assert_eq!(oid(&b, "refs/heads/sibling"), before);
        assert_eq!(oid(&b, "refs/heads/topic"), source);
        assert_eq!(oid(&b, "refs/remotes/origin/topic"), source);
        assert_eq!(oid(&b, "refs/tags/topic"), tag);
        assert_eq!(snapshot(&a), other);
    }

    #[tokio::test]
    async fn merge_selected_branch_not_namesake_tag() {
        if isolated("handlers::log::integrate_ref::tests::merge_selected_branch_not_namesake_tag") {
            check(false, false).await;
            check(false, true).await;
        }
    }

    #[tokio::test]
    async fn rebase_onto_selected_branch_not_namesake_tag() {
        if isolated(
            "handlers::log::integrate_ref::tests::rebase_onto_selected_branch_not_namesake_tag",
        ) {
            check(true, false).await;
            check(true, true).await;
        }
    }

    #[tokio::test]
    async fn refuse_replaced_checkout_moved_tag_and_unreviewed_changes() {
        if !isolated(
            "handlers::log::integrate_ref::tests::refuse_replaced_checkout_moved_tag_and_unreviewed_changes",
        ) {
            return;
        }
        let mut cleanup = Cleanup::new();
        let b = fixture(&mut cleanup, "tag", false);
        let state = crate::test_state();
        state.repos.open(&b).await.unwrap().unwrap();
        let mut args = request(&b, false);
        args["id"] = json!("ideagittool.tag.mergeIntoCurrent");
        args["type"] = json!("tag");
        assert!(Review::capture(&state, &args, None).await.is_err());
        args["expectedHash"] = json!(oid(&b, "refs/tags/topic^{commit}"));
        let tag = Review::capture(&state, &args, None).await.unwrap();
        git(&b, &["tag", "-f", "topic", "HEAD"]);
        let before = snapshot(&b);
        assert!(tag
            .finish(&state, None, Some(&json!({"button":"Merge"})))
            .await
            .is_err());
        assert_eq!(snapshot(&b), before);
        for rebase in [true, false] {
            let choice = json!({"button":if rebase {"Rebase"} else {"Merge"}});
            let review = Review::capture(&state, &request(&b, rebase), None)
                .await
                .unwrap();
            git(&b, &["switch", "sibling"]);
            let before = snapshot(&b);
            assert!(review.finish(&state, None, Some(&choice)).await.is_err());
            assert_eq!(snapshot(&b), before);
            git(&b, &["switch", "main"]);
            write(&b, "a.txt", "my draft");
            let before = snapshot(&b);
            assert!(review.finish(&state, None, Some(&choice)).await.is_err());
            assert_eq!(snapshot(&b), before);
            assert!(git(&b, &["stash", "list"]).is_empty());
            write(&b, "a.txt", "hello\n");
        }
        // Same name, different target. Selecting the tag is a no-op,
        // whereas selecting the local branch would change a.txt.
        args["expectedHash"] = json!(oid(&b, "HEAD"));
        let request = Review::capture(&state, &args, None).await.unwrap();
        let before = oid(&b, "HEAD");
        assert!(request
            .finish(&state, None, Some(&json!({"button":"Merge"})))
            .await
            .unwrap()
            .unwrap()
            .is_success());
        assert_eq!(oid(&b, "HEAD"), before);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"hello\n");
    }

    #[tokio::test]
    async fn merge_keeps_unrelated_files_on_fast_forward_and_refuses_collisions() {
        if !isolated(
            "handlers::log::integrate_ref::tests::merge_keeps_unrelated_files_on_fast_forward_and_refuses_collisions",
        ) {
            return;
        }
        let mut cleanup = Cleanup::new();
        for diverged in [true, false] {
            let repo = cleanup.repo("ignored").canonicalize().unwrap();
            git(&repo, &["switch", "-c", "topic"]);
            write(&repo, "incoming.txt", "incoming");
            commit_all(&repo, "incoming");
            git(&repo, &["switch", "main"]);
            if diverged {
                write(&repo, "a.txt", "diverged");
                commit_all(&repo, "local");
            }
            git(&repo, &["config", "merge.autoStash", "true"]);
            write(&repo, ".git/info/exclude", "cache/\nincoming.txt\n");
            write(&repo, "cache/keep.txt", "ignored");
            write(&repo, "notes.txt", "untracked");
            write(&repo, "incoming.txt", "draft");
            let state = crate::test_state();
            state.repos.open(&repo).await.unwrap().unwrap();
            let review = Review::capture(&state, &request(&repo, false), None)
                .await
                .unwrap();
            let choice = json!({"button":"Merge"});
            let before = snapshot(&repo);
            let old_orig = std::fs::read(repo.join(".git/ORIG_HEAD")).ok();
            let collision = review.finish(&state, None, Some(&choice)).await;
            if diverged {
                assert!(collision.is_err());
                assert_eq!(std::fs::read(repo.join(".git/ORIG_HEAD")).ok(), old_orig);
            } else {
                let blocked = collision.unwrap().unwrap();
                assert!(crate::handlers::ops::require_outcome_ok(&blocked).is_err());
                // Even a refused ff-only merge can update Git's ORIG_HEAD.
                let orig = std::fs::read(repo.join(".git/ORIG_HEAD")).ok();
                assert!(
                    orig == old_orig || orig == Some(format!("{}\n", review.pin.head).into_bytes())
                );
            }
            assert_eq!(snapshot(&repo), before);
            assert!(!repo.join(".git/MERGE_HEAD").exists());
            assert_eq!(std::fs::read(repo.join("incoming.txt")).unwrap(), b"draft");
            std::fs::rename(repo.join("incoming.txt"), repo.join("draft.txt")).unwrap();
            let retry = review.finish(&state, None, Some(&choice)).await;
            if diverged {
                assert!(retry.is_err());
                assert_eq!(snapshot(&repo), before);
            } else {
                assert!(retry.unwrap().unwrap().is_success());
                assert_eq!(oid(&repo, "HEAD"), review.pin.hash);
                assert_eq!(
                    std::fs::read(repo.join("incoming.txt")).unwrap(),
                    b"incoming"
                );
            }
            assert_eq!(
                std::fs::read(repo.join("cache/keep.txt")).unwrap(),
                b"ignored"
            );
            assert_eq!(std::fs::read(repo.join("draft.txt")).unwrap(), b"draft");
            assert_eq!(std::fs::read(repo.join("notes.txt")).unwrap(), b"untracked");
            assert!(git(&repo, &["stash", "list"]).is_empty());
        }
    }
}
