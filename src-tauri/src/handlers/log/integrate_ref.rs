//! Quick Merge and Rebase operate on the current branch, never the selected ref.
use super::*;

struct Review {
    pin: checkout::Target,
    reference: String,
    current: String,
    rebase: bool,
    pull: Option<update_ref::Tracking>,
}

fn stale() -> RpcError {
    invalid("The selected ref or checkout changed. Refresh the branch list and try again.")
}

impl Review {
    async fn capture(state: &AppState, args: &Value, tab: Option<&str>) -> Result<Self, RpcError> {
        let (rebase, pull) = match command_id(args["id"].as_str().ok_or_else(stale)?) {
            "rebaseCurrentOnto" => (true, false),
            "mergeIntoCurrent" => (false, false),
            "pullMerge" if args["type"] == "remote" => (false, true),
            "pullRebase" if args["type"] == "remote" => (true, true),
            _ => return Err(stale()),
        };
        let current = str_field(args, "currentBranch").ok_or_else(stale)?;
        let (pin, reference) = checkout::capture_ref(state, args, tab).await?;
        if reference == format!("refs/heads/{current}") || !args["arg"].is_null() {
            return Err(stale());
        }
        let pull = if pull {
            let (target, hash) =
                update_ref::remote_pin(state, Path::new(&pin.root), &reference).await?;
            if pin.hash != hash {
                return Err(stale());
            }
            Some(target)
        } else {
            None
        };
        let review = Self {
            pin,
            pull,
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
        if let Some(target) = &self.pull {
            let (now, hash) =
                update_ref::remote_pin(state, Path::new(&self.pin.root), &self.reference).await?;
            if &now != target || hash != self.pin.hash {
                return Err(stale());
            }
            return Ok(());
        }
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
        match (self.pull.is_some(), self.rebase) {
            (true, true) => "Pull Using Rebase",
            (true, false) => "Pull Using Merge",
            (false, true) => "Rebase",
            (false, false) => "Merge",
        }
    }

    fn props(&self) -> Value {
        let message = if self.rebase {
            "Rebase the current branch onto the selected revision? This rewrites the current branch and requires a clean working tree, including untracked and ignored files."
        } else {
            "Merge the selected revision into the current branch? The index and tracked files must be clean. Only fast-forward merges allow unrelated untracked and ignored files."
        };
        let mut details = format!(
            "Repository: {}\nCurrent: refs/heads/{} ({})\nSelected: {} ({})",
            self.pin.root, self.current, self.pin.head, self.reference, self.pin.hash
        );
        let message = if let Some(target) = &self.pull {
            details.push_str(&format!(
                "\nFetch latest: {}\nThe selected hash above is the local tracking value.",
                target.description()
            ));
            format!("Fetch this branch's latest commit first. {message}")
        } else {
            message.to_string()
        };
        dialog::confirm_props(
            self.verb(),
            &message,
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
        let root = Path::new(&self.pin.root);
        let tip = if let Some(remote) = &self.pull {
            self.pin.verify_ref(state, tab).await?;
            self.verify_source(state).await?;
            remote.fetch_tip(state, root).await?
        } else {
            self.pin.hash.clone()
        };
        self.apply(state, tab, &tip).await.map(Some)
    }

    async fn apply(
        &self,
        state: &AppState,
        tab: Option<&str>,
        tip: &str,
    ) -> Result<OperationOutcome, RpcError> {
        let _guard = state.commit.lock().await;
        let exec = &state.executor;
        let root = Path::new(&self.pin.root);
        self.pin.verify_ref(state, tab).await?;
        if self.pull.is_some() && !engine::is_ancestor(exec, root, &self.pin.hash, tip).await {
            return Err(invalid(
                "The remote branch was rewritten. Review the updated history before pulling.",
            ));
        }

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
            ) && engine::is_ancestor(exec, root, &self.pin.head, tip).await;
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
        if self.pull.is_some() && tip != self.pin.hash {
            exec.run(
                Some(root),
                &[
                    "update-ref",
                    "--no-deref",
                    "-m",
                    "Pull selected branch",
                    &self.reference,
                    tip,
                    &self.pin.hash,
                ],
            )
            .await?;
        }
        args.push(tip);
        engine::run_conflict_aware(exec, root, &args, &RunOptions::default())
            .await
            .map_err(|error| self.integration_error(error.into()))
    }

    fn integration_error(&self, error: RpcError) -> RpcError {
        if self.pull.is_none() {
            return error;
        }
        invalid(format!(
            "Fetch completed for {} ({}), but integration failed. {}",
            self.reference, self.pin.root, error.message
        ))
    }

    fn check_outcome(&self, outcome: &OperationOutcome) -> Result<(), RpcError> {
        crate::handlers::ops::require_outcome_ok(outcome)
            .map_err(|error| self.integration_error(error))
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
    review.check_outcome(&outcome)?;
    match &outcome {
        OperationOutcome::Success { .. } if review.pull.is_some() => {
            events::emit_info_toast(
                app,
                review.verb(),
                format!("{} into {} ({root})", review.reference, review.current),
            );
        }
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

    fn pull_fixture(
        cleanup: &mut Cleanup,
        label: &str,
        conflict: bool,
    ) -> (std::path::PathBuf, String) {
        let repo = fixture(cleanup, label, conflict);
        let bare = cleanup.dir("selected-upstream");
        git(&repo, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        let advanced = git(
            &bare,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.com",
                "commit-tree",
                "refs/heads/topic^{tree}",
                "-p",
                "refs/heads/topic",
                "-m",
                "only in bare",
            ],
        );
        let tip = advanced.trim().to_owned();
        git(&bare, &["update-ref", "refs/heads/topic", &tip]);
        git(&bare, &["tag", "do-not-fetch", &tip]);
        git(
            &repo,
            &["remote", "add", "team/review", bare.to_str().unwrap()],
        );
        git(&repo, &["config", "remote.team/review.tagOpt", "--tags"]);
        git(&repo, &["config", "fetch.prune", "true"]);
        git(
            &repo,
            &["update-ref", "refs/remotes/team/review/topic", "HEAD^"],
        );
        git(
            &repo,
            &["update-ref", "refs/remotes/team/review/unrelated", "HEAD^"],
        );
        (repo, tip)
    }

    fn pull_request(repo: &Path, rebase: bool) -> Value {
        json!({"root":repo,"type":"remote","name":"team/review/topic",
            "id":if rebase {"ideagittool.branch.pullRebase"} else {"pullMerge"},
            "currentBranch":"main","expectedHead":oid(repo,"HEAD"),
            "expectedHash":oid(repo,"refs/remotes/team/review/topic")})
    }

    #[tokio::test]
    async fn pull_uses_the_selected_remote_branch_and_mode() {
        if !isolated(
            "handlers::log::integrate_ref::tests::pull_uses_the_selected_remote_branch_and_mode",
        ) {
            return;
        }
        let mut cleanup = Cleanup::new();
        for (rebase, conflict) in [(false, false), (true, false), (false, true), (true, true)] {
            let (a, _) = pull_fixture(&mut cleanup, "unselected", false);
            let (b, tip) = pull_fixture(&mut cleanup, "selected", conflict);
            write(&a, "a.txt", "staged");
            git(&a, &["add", "a.txt"]);
            write(&a, "a.txt", "unstaged");
            git(
                &b,
                &[
                    "config",
                    "pull.rebase",
                    if rebase { "false" } else { "true" },
                ],
            );
            let state = crate::test_state();
            for repo in [&a, &b] {
                state.repos.open(repo).await.unwrap().unwrap();
            }
            state.set_active_root(Some(a.to_string_lossy().into_owned()));
            let multi = open_tab(&state, json!({"mode":"log","repoRoots":[a,b],"multi":true}))
                .await
                .unwrap();
            let tab = if rebase {
                None
            } else {
                multi["tabId"].as_str()
            };
            let req = pull_request(&b, rebase);
            let review = Review::capture(&state, &req, tab).await.unwrap();
            let props = review.props();
            let button = if rebase {
                "Pull Using Rebase"
            } else {
                "Pull Using Merge"
            };
            assert_eq!(props["title"], button);
            assert_eq!(
                props["buttons"][0],
                json!({"id":"Cancel","label":"Cancel","primary":true})
            );
            let details = props["details"].as_str().unwrap();
            let old = oid(&b, "HEAD");
            for bit in [
                b.to_str().unwrap(),
                "refs/heads/main",
                "refs/remotes/team/review/topic",
                "team/review / refs/heads/topic",
                &old,
            ] {
                assert!(details.contains(bit), "{details}");
            }
            let original = snapshot(&b);
            let other = snapshot(&a);
            let mut expected = original.0.clone();
            let cached = oid(&b, "refs/remotes/team/review/topic");
            expected = expected.replace(
                &format!("{cached} refs/remotes/team/review/topic"),
                &format!("{tip} refs/remotes/team/review/topic"),
            );
            for cancel in [None, Some(json!({"button":"Cancel"}))] {
                assert!(review
                    .finish(&state, tab, cancel.as_ref())
                    .await
                    .unwrap()
                    .is_none());
                assert_eq!(snapshot(&b), original);
                assert!(engine::rev_parse(&state.executor, &b, &tip).await.is_none());
            }
            let outcome = review
                .finish(&state, tab, Some(&json!({"button":button})))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(oid(&b, "refs/remotes/team/review/topic"), tip);
            assert!(!b.join(".git/FETCH_HEAD").exists());
            if conflict {
                assert!(
                    matches!(outcome, OperationOutcome::Conflicts { .. }),
                    "{outcome:?}"
                );
                assert_eq!(oid(&b, if rebase { "HEAD" } else { "MERGE_HEAD" }), tip);
                if rebase {
                    assert_eq!(oid(&b, "REBASE_HEAD"), old);
                }
                let (_, payload) = dialog::prepare_conflicts_dialog(&state, b.to_str().unwrap())
                    .await
                    .unwrap();
                assert_eq!(payload["rows"][0]["root"], json!(b));
                assert_eq!(payload["rows"][0]["path"], "a.txt");
                let (ours, theirs) = if rebase {
                    ("selected", "keep")
                } else {
                    ("keep", "selected")
                };
                assert_eq!(git(&b, &["show", ":2:a.txt"]), ours);
                assert_eq!(git(&b, &["show", ":3:a.txt"]), theirs);
            } else {
                assert!(outcome.is_success(), "{outcome:?}");
                let parents = git(&b, &["log", "-1", "--format=%P"]);
                assert_eq!(
                    parents.trim(),
                    if rebase {
                        tip.clone()
                    } else {
                        format!("{old} {tip}")
                    }
                );
                assert_eq!(git(&b, &["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
                assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"selected");
                assert_eq!(std::fs::read(b.join("main.txt")).unwrap(), b"keep");
                assert!(git(&b, &["status", "--porcelain"]).is_empty());
                expected = expected.replace(
                    &format!("{old} refs/heads/main"),
                    &format!("{} refs/heads/main", oid(&b, "HEAD")),
                );
            }
            expected =
                expected.replace(&format!("{old} HEAD"), &format!("{} HEAD", oid(&b, "HEAD")));
            assert_eq!(git(&b, &["show-ref", "--head"]), expected);
            assert_eq!(snapshot(&a), other);
        }
    }

    #[tokio::test]
    async fn pull_refuses_a_stale_source_or_checkout_before_installing_the_fetched_commit() {
        if !isolated("handlers::log::integrate_ref::tests::pull_refuses_a_stale_source_or_checkout_before_installing_the_fetched_commit") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let (b, tip) = pull_fixture(&mut cleanup, "stale", false);
        let state = crate::test_state();
        state.repos.open(&b).await.unwrap().unwrap();
        let args = pull_request(&b, true);
        let review = Review::capture(&state, &args, None).await.unwrap();
        let url = git(&b, &["remote", "get-url", "team/review"]);
        let other = b.join("missing.git");
        git(
            &b,
            &["remote", "set-url", "team/review", other.to_str().unwrap()],
        );
        let before = snapshot(&b);
        let consent = json!({"button":"Pull Using Rebase"});
        let err = review
            .finish(&state, None, Some(&consent))
            .await
            .unwrap_err();
        assert!(err.message.contains("changed"), "{}", err.message);
        assert_eq!(snapshot(&b), before);
        let failed = Review::capture(&state, &args, None).await.unwrap();
        let err = failed
            .finish(&state, None, Some(&consent))
            .await
            .unwrap_err();
        assert!(err.message.contains("could not fetch") && !err.message.contains("missing.git"));
        assert_eq!(snapshot(&b), before);
        git(&b, &["remote", "set-url", "team/review", url.trim()]);
        let remote = review.pull.as_ref().unwrap();
        assert_eq!(remote.fetch_tip(&state, &b).await.unwrap(), tip);
        assert_eq!(snapshot(&b), before);
        git(
            &b,
            &["remote", "set-url", "team/review", other.to_str().unwrap()],
        );
        assert!(review.apply(&state, None, &tip).await.is_err());
        assert_eq!(snapshot(&b), before);
        git(&b, &["remote", "set-url", "team/review", url.trim()]);
        git(&b, &["switch", "sibling"]);
        let switched = snapshot(&b);
        assert!(review.apply(&state, None, &tip).await.is_err());
        assert_eq!(snapshot(&b), switched);
        git(&b, &["switch", "main"]);
        write(&b, "a.txt", "local draft");
        let dirty = snapshot(&b);
        assert!(review.apply(&state, None, &tip).await.is_err());
        assert_eq!(snapshot(&b), dirty);
        write(&b, "a.txt", "hello\n");
        git(
            &b,
            &["update-ref", "refs/remotes/team/review/topic", "HEAD"],
        );
        let moved = snapshot(&b);
        assert!(review.apply(&state, None, &tip).await.is_err());
        assert_eq!(snapshot(&b), moved);
        let rewritten = Review::capture(&state, &pull_request(&b, true), None)
            .await
            .unwrap();
        let error = rewritten.apply(&state, None, &tip).await.unwrap_err();
        assert!(error.message.contains("rewritten"), "{}", error.message);
        assert_eq!(snapshot(&b), moved);
        assert!(git(&b, &["stash", "list"]).is_empty());
    }

    #[tokio::test]
    async fn pull_reports_a_completed_fetch_but_rejected_merge() {
        if !isolated("handlers::log::integrate_ref::tests::pull_reports_a_completed_fetch_but_rejected_merge") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let (b, tip) = pull_fixture(&mut cleanup, "rejected", false);
        git(&b, &["config", "merge.ff", "only"]);
        let state = crate::test_state();
        state.repos.open(&b).await.unwrap().unwrap();
        let review = Review::capture(&state, &pull_request(&b, false), None)
            .await
            .unwrap();
        let mut expected = snapshot(&b);
        let index = git(&b, &["ls-files", "--stage"]);
        let destination = "refs/remotes/team/review/topic";
        expected.0 = expected.0.replace(
            &format!("{} {destination}", oid(&b, destination)),
            &format!("{tip} {destination}"),
        );
        let outcome = review
            .finish(&state, None, Some(&json!({"button":"Pull Using Merge"})))
            .await
            .unwrap()
            .unwrap();
        let error = review.check_outcome(&outcome).unwrap_err();
        for bit in [
            "Fetch completed",
            destination,
            b.to_str().unwrap(),
            "integration failed",
        ] {
            assert!(error.message.contains(bit), "{}", error.message);
        }
        let actual = snapshot(&b);
        assert_eq!(actual.0, expected.0);
        assert_eq!(actual.1, expected.1);
        // Git may refresh stat data even when a merge refuses to proceed.
        assert_eq!(git(&b, &["ls-files", "--stage"]), index);
        assert_eq!(actual.3, expected.3);
        assert_eq!(std::fs::read(b.join("main.txt")).unwrap(), b"keep");
        assert!(!b.join(".git/MERGE_HEAD").exists());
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
