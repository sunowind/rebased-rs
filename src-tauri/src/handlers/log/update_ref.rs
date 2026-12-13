//! Update Selected is a fast-forward of explicit local refs, not Update Project.
use super::*;
use rebased_core::exec::ExecOptions;

fn changed() -> RpcError {
    invalid("Branch or tracking configuration changed. Refresh the branch list and retry.")
}

#[derive(PartialEq, Eq)]
pub(super) struct Tracking {
    remote: String,
    // Compare only. Effective URLs may contain credentials and must stay out of logs.
    fetch_url: Vec<u8>,
    source: String,
    pub(super) destination: String,
    pub(super) current: bool,
}

/// Read the actual configured upstream, not a guess from the short display name.
/// In particular a ref in a linked worktree is *not* a free local branch.
pub(super) async fn tracking(
    state: &AppState,
    root: &Path,
    full: &str,
    hash: &str,
    expected: &str,
) -> Result<(Tracking, String), RpcError> {
    let info = state.executor.run(Some(root), &[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)%00%(HEAD)%00%(worktreepath)%00%(upstream:short)%00%(upstream)%00%(upstream:remotename)%00%(upstream:remoteref)",
        "--", full,
    ]).await?;
    let raw = std::str::from_utf8(&info.stdout).map_err(|_| changed())?;
    let fields = raw.trim_end_matches('\n').split('\0').collect::<Vec<_>>();
    let [name, oid, "", marker, worktree, short, destination, remote, source] = fields.as_slice()
    else {
        return Err(changed());
    };
    if *name != full || *oid != hash || *short != expected || remote.is_empty() {
        return Err(changed());
    }
    let current = *marker == "*";
    if !current && !worktree.is_empty() {
        return Err(invalid(
            "This branch is checked out in another worktree. Update it there.",
        ));
    }
    if current {
        // Git status omits assume-unchanged and skip-worktree entries; do
        // not trust them as proof that the current working copy is clean.
        let flags = state
            .executor
            .run(
                Some(root),
                &["-c", "core.sparseCheckout=false", "ls-files", "-v", "-z"],
            )
            .await?;
        if flags.stdout.split(|b| *b == 0).any(
            |entry| matches!(entry, [tag, b' ', ..] if tag.is_ascii_lowercase() || *tag == b'S'),
        ) {
            return Err(invalid("Update Selected cannot verify hidden index entries. Review them before using Update Project."));
        }
        let status = state
            .executor
            .run(
                Some(root),
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "-z",
                    "--untracked-files=normal",
                    "--ignore-submodules=none",
                ],
            )
            .await?;
        if !status.stdout.is_empty() {
            return Err(invalid("Local changes were not stashed or discarded. Use Update Project to choose how to save them."));
        }
    }
    let (mut pin, tip) = remote_pin(state, root, destination).await?;
    if pin.remote != *remote || pin.source != *source {
        return Err(changed());
    }
    pin.current = current;
    Ok((pin, tip))
}

/// Bind a displayed remote-tracking row to a single name-preserving
/// fetch mapping, effective URL and non-symbolic local tracking ref.
pub(super) async fn remote_pin(
    state: &AppState,
    root: &Path,
    destination: &str,
) -> Result<(Tracking, String), RpcError> {
    let (remote, branch) = checkout::tracking_branch(state, root, destination).await?;
    let urls = state
        .executor
        .run_with(
            Some(root),
            &["remote", "get-url", "--all", "--", remote],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| changed())?;
    let fetch_url = urls
        .stdout
        .strip_suffix(b"\n")
        .filter(|url| !url.is_empty() && !url.iter().any(u8::is_ascii_control))
        .ok_or_else(|| invalid("This action requires exactly one fetch URL."))?;
    let tip = state
        .executor
        .run(
            Some(root),
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)",
                "--",
                destination,
            ],
        )
        .await?;
    let text = tip.stdout_utf8();
    let fields = text.trim_end_matches('\n').split('\0').collect::<Vec<_>>();
    let [actual, target, ""] = fields.as_slice() else {
        return Err(changed());
    };
    if *actual != destination {
        return Err(changed());
    }
    Ok((
        Tracking {
            remote: remote.into(),
            fetch_url: fetch_url.into(),
            source: format!("refs/heads/{branch}"),
            destination: destination.into(),
            current: false,
        },
        (*target).into(),
    ))
}

impl Tracking {
    async fn fetch_only(
        &self,
        state: &AppState,
        root: &Path,
        refspec: &str,
    ) -> Result<(), RpcError> {
        // Clear the configured refmap for this invocation. Even an explicit
        // refspec alone can otherwise fetch extra tags or write sibling refs.
        state
            .executor
            .run_with(
                Some(root),
                &[
                    "-c",
                    &format!("remote.{}.followRemoteHEAD=never", self.remote),
                    "fetch",
                    "--no-tags",
                    "--no-prune",
                    "--no-prune-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    "--refmap=",
                    "--",
                    &self.remote,
                    refspec,
                ],
                // Git can include the resolved URL in stderr on failure.
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| {
                invalid("Fetch failed. Check the remote, branch and access before retrying.")
            })?;

        Ok(())
    }

    pub(super) fn description(&self) -> String {
        format!("{} / {}", self.remote, self.source)
    }

    // Fetch exactly the advertised commit, without implicit writes to other
    // tracking refs, tags or FETCH_HEAD. Never expose a credentialed URL in
    // console history or an error returned to the UI.
    pub(super) async fn fetch_tip(
        &self,
        state: &AppState,
        root: &Path,
    ) -> Result<String, RpcError> {
        let quiet = || ExecOptions {
            quiet: true,
            ..Default::default()
        };
        let error = || {
            invalid("Pull could not fetch the selected remote branch. Check the branch and access before retrying.")
        };
        let advertised = state
            .executor
            .run_with(
                Some(root),
                &[
                    "ls-remote",
                    "--exit-code",
                    "--refs",
                    "--",
                    &self.remote,
                    &self.source,
                ],
                quiet(),
            )
            .await
            .map_err(|_| error())?;
        let text = std::str::from_utf8(&advertised.stdout).map_err(|_| error())?;
        let (tip, source) = text
            .trim_end_matches('\n')
            .split_once('\t')
            .ok_or_else(error)?;
        if source != self.source
            || !matches!(tip.len(), 40 | 64)
            || !tip.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(error());
        }
        // The advertisement was a network round-trip. Do not follow a
        // changed URL or remapped remote while downloading that revision.
        if &remote_pin(state, root, &self.destination).await?.0 != self {
            return Err(changed());
        }
        self.fetch_only(state, root, tip).await?;
        if engine::rev_parse(&state.executor, root, tip)
            .await
            .as_deref()
            != Some(tip)
        {
            return Err(error());
        }
        Ok(tip.into())
    }
}

async fn apply(state: &AppState, args: &Value, tab_id: Option<&str>) -> Result<String, RpcError> {
    if args["type"] != "local" {
        return Err(invalid("Only local branches can be updated."));
    }
    let upstream = str_field(args, "arg")
        .ok_or_else(|| invalid("No tracked branch. Set a tracked branch before updating."))?;
    let (pin, full) = checkout::capture_ref(state, args, tab_id).await?;
    if args["root"] != pin.root || args["name"].as_str() != full.strip_prefix("refs/heads/") {
        return Err(changed());
    }
    let root = Path::new(&pin.root);
    let (before, _) = tracking(state, root, &full, &pin.hash, &upstream).await?;
    fetch_and_apply(state, pin, full, upstream, before, tab_id).await
}

pub(super) async fn fetch_and_apply(
    state: &AppState,
    pin: checkout::Target,
    full: String,
    upstream: String,
    before: Tracking,
    tab_id: Option<&str>,
) -> Result<String, RpcError> {
    let root = Path::new(&pin.root);
    let exec = &state.executor;
    pin.verify_ref(state, tab_id).await?;
    before
        .fetch_only(
            state,
            root,
            &format!("{}:{}", before.source, before.destination),
        )
        .await?;

    // Don't hold the Commit lock over the network. Check both ends again
    // before touching a worktree or moving the selected local ref.
    let _guard = state.commit.lock().await;
    pin.verify_ref(state, tab_id).await?;
    let (after, tip) = tracking(state, root, &full, &pin.hash, &upstream).await?;
    if before != after {
        return Err(changed());
    }
    if pin.hash == tip || engine::is_ancestor(exec, root, &tip, &pin.hash).await {
        return Ok(format!("Already up to date with {upstream}."));
    }
    if !engine::is_ancestor(exec, root, &pin.hash, &tip).await {
        return Err(invalid(
            "Cannot fast-forward. Review the branch in Update Project before merging or rebasing.",
        ));
    }
    pin.verify_ref(state, tab_id).await?;
    if before.current {
        exec.run(
            Some(root),
            &[
                "merge",
                "--ff-only",
                "--no-autostash",
                "--no-overwrite-ignore",
                "--no-edit",
                "--",
                &tip,
            ],
        )
        .await?;
    } else {
        // Compare-and-swap: a late move of the local ref must never be overwritten.
        exec.run(
            Some(root),
            &[
                "update-ref",
                "--no-deref",
                "-m",
                "Update Selected: fast-forward",
                &full,
                &tip,
                &pin.hash,
            ],
        )
        .await?;
    }
    if engine::rev_parse(exec, root, &full).await.as_deref() != Some(&tip) {
        return Err(changed());
    }
    Ok(format!("Fast-forwarded from {upstream}."))
}

async fn batch(
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
    mut report: impl FnMut(&str, Result<String, RpcError>),
) -> Result<(usize, std::collections::HashSet<String>), RpcError> {
    let selected = match (tab, args.get("targets")) {
        (Some(_), Some(Value::Array(targets))) if !targets.is_empty() => targets.as_slice(),
        (None, None) => std::slice::from_ref(args),
        _ => return Err(invalid("Select local branches in their repositories.")),
    };
    let mut updated = 0;
    let mut refreshed = std::collections::HashSet::new();
    for target in selected {
        let root = str_field(target, "root").unwrap_or_default();
        let name = str_field(target, "name").unwrap_or_default();
        let title = format!("Update '{name}' ({root})");
        let result = apply(state, target, tab).await;
        if result.is_ok() {
            updated += 1;
        }
        report(&title, result);
        if state.repos.get(&root).is_some() {
            refreshed.insert(root);
        }
    }
    Ok((updated, refreshed))
}

pub(super) async fn run(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let mut ok = true;
    let (updated, refreshed) = batch(state, args, tab, |title, result| match result {
        Ok(message) => events::emit_info_toast(app, title, message),
        Err(error) => {
            ok = false;
            events::emit_error_toast(app, title, error.message);
        }
    })
    .await?;
    for root in refreshed {
        crate::handlers::ops::after_dialog_operation(app, state, &root).await;
    }
    Ok(json!({ "updated": updated, "ok": ok }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    fn refs(root: &Path) -> std::collections::BTreeMap<String, String> {
        git(root, &["show-ref"])
            .lines()
            .map(|line| {
                let (oid, name) = line.split_once(' ').unwrap();
                (name.into(), oid.into())
            })
            .collect()
    }

    fn work(root: &Path) -> (String, String, String, Vec<u8>, String) {
        (
            git(root, &["symbolic-ref", "HEAD"]),
            git(root, &["ls-files", "--stage"]),
            git(root, &["config", "--local", "--list"]),
            std::fs::read(root.join("a.txt")).unwrap(),
            git(root, &["--no-optional-locks", "status", "--porcelain"]),
        )
    }

    fn fixture(cleanup: &mut Cleanup, label: &str) -> std::path::PathBuf {
        let root = cleanup.repo(label).canonicalize().unwrap();
        let bare = cleanup.dir("selected-bare");
        let run = |args: &[&str]| git(&root, args);
        run(&["tag", "topic"]);
        write(&root, "a.txt", &format!("{label} base"));
        commit_all(&root, "base");
        run(&["branch", "topic"]);
        run(&["branch", "linked"]);
        run(&["switch", "-c", "incoming"]);
        write(&root, "a.txt", &format!("{label} advanced"));
        commit_all(&root, "upstream");
        run(&["switch", "main"]);
        run(&["clone", "--bare", ".", bare.to_str().unwrap()]);
        git(&bare, &["tag", "unexpected", "incoming"]);
        run(&["remote", "add", "origin", bare.to_str().unwrap()]);
        run(&["config", "remote.origin.tagOpt", "--tags"]);
        run(&["config", "fetch.pruneTags", "true"]);
        run(&["config", "fetch.prune", "true"]);
        run(&["config", "branch.main.rebase", "true"]);
        for name in ["topic", "linked", "main"] {
            git(
                &bare,
                &["update-ref", &format!("refs/heads/{name}"), "incoming"],
            );
            run(&["update-ref", &format!("refs/remotes/origin/{name}"), "HEAD"]);
            run(&["config", &format!("branch.{name}.remote"), "origin"]);
            run(&[
                "config",
                &format!("branch.{name}.merge"),
                &format!("refs/heads/{name}"),
            ]);
        }
        root
    }

    fn compound_args(repo: &Path, update: bool) -> Value {
        let refs = refs(repo);
        json!({"id":if update {"ideagittool.branch.checkoutAndUpdate"} else {"checkoutAndRebase"},
            "root":repo,"name":"topic","type":"local","currentBranch":"main",
            "expectedHead":refs["refs/heads/main"],"expectedHash":refs["refs/heads/topic"],
            "arg":update.then_some("origin/topic")})
    }

    async fn review_in_menu(state: &AppState, args: &Value, tab: Option<&str>) -> compound::Review {
        let repo = Path::new(args["root"].as_str().unwrap());
        let before = (
            refs(repo),
            work(repo),
            std::fs::read(repo.join(".git/index")).unwrap(),
        );
        let items = rebased_core::ops::branches::ref_actions(
            &state.executor,
            repo,
            "topic",
            rebased_types::BranchRefKind::Local,
            true,
            true,
        )
        .await
        .unwrap();
        let command = command_id(args["id"].as_str().unwrap());
        assert!(items
            .iter()
            .any(|item| item.action.as_deref().map(command_id) == Some(command)));
        for choice in [None, Some(json!({"button":"Cancel"}))] {
            let review = compound::Review::capture(state, args, tab).await.unwrap();
            let props = review.props();
            assert_eq!(
                props["buttons"][0],
                json!({"id":"Cancel","primary":true,"label":"Cancel"})
            );
            let details = props["details"].as_str().unwrap();
            for bit in [
                repo.to_str().unwrap(),
                "refs/heads/main",
                "refs/heads/topic",
                args["expectedHead"].as_str().unwrap(),
                args["expectedHash"].as_str().unwrap(),
            ] {
                assert!(details.contains(bit), "{details}");
            }
            if command == "checkoutAndUpdate" {
                assert!(details.contains("refs/remotes/origin/topic"));
            }
            assert!(review
                .finish(state, tab, choice.as_ref())
                .await
                .unwrap()
                .is_none());
            assert_eq!(
                (
                    refs(repo),
                    work(repo),
                    std::fs::read(repo.join(".git/index")).unwrap()
                ),
                before
            );
        }
        compound::Review::capture(state, args, tab).await.unwrap()
    }

    #[tokio::test]
    async fn checkout_then_update_only_the_reviewed_tracking_ref() {
        if !isolated(
            "handlers::log::update_ref::tests::checkout_then_update_only_the_reviewed_tracking_ref",
        ) {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = fixture(&mut cleanup, "other");
        let b = fixture(&mut cleanup, "chosen");
        let state = crate::test_state();
        for repo in [&a, &b] {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let untouched = (refs(&a), work(&a));
        let mut expected = refs(&b);
        let tip = expected["refs/heads/incoming"].clone();
        let args = compound_args(&b, true);
        let confirmed = review_in_menu(&state, &args, None).await;
        let outcome = confirmed
            .finish(&state, None, Some(&json!({"button":"Checkout and Update"})))
            .await
            .unwrap()
            .unwrap();
        assert!(outcome
            .output()
            .contains("Fast-forwarded from origin/topic."));
        expected.insert("refs/heads/topic".to_string(), tip.clone());
        expected.insert("refs/remotes/origin/topic".to_string(), tip);
        assert_eq!(
            git(&b, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/topic"
        );
        assert_eq!(refs(&b), expected);
        assert_eq!((refs(&a), work(&a)), untouched);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"chosen advanced");
    }

    #[tokio::test]
    async fn checkout_then_rebase_onto_the_reviewed_current_commit() {
        if !isolated("handlers::log::update_ref::tests::checkout_then_rebase_onto_the_reviewed_current_commit") { return; }
        let mut cleanup = Cleanup::new();
        let a = fixture(&mut cleanup, "other");
        let b = fixture(&mut cleanup, "chosen");
        git(&b, &["tag", "main"]);
        git(&b, &["update-ref", "refs/heads/topic", "incoming"]);
        git(&b, &["config", "rebase.updateRefs", "true"]);
        write(&b, "current.txt", "base side");
        commit_all(&b, "current advanced");
        let state = crate::test_state();
        for repo in [&a, &b] {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let untouched = (refs(&a), work(&a));
        let mut expected = refs(&b);
        let tip = expected["refs/heads/main"].clone();
        let args = compound_args(&b, false);
        let multi = open_tab(&state, json!({"mode":"log","repoRoots":[a,b],"multi":true}))
            .await
            .unwrap();
        let tab = multi["tabId"].as_str().unwrap();
        let confirmed = review_in_menu(&state, &args, Some(tab)).await;
        let result = confirmed
            .finish(
                &state,
                Some(tab),
                Some(&json!({"button":"Checkout and Rebase"})),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_success(), "{result:?}");
        let rewritten = git(&b, &["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(rewritten, expected["refs/heads/topic"]);
        assert_eq!(git(&b, &["rev-parse", "HEAD^"]).trim(), tip);
        assert_eq!(git(&b, &["log", "-1", "--format=%s"]).trim(), "upstream");
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"chosen advanced");
        expected.insert("refs/heads/topic".to_string(), rewritten);
        assert_eq!(
            git(&b, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/topic"
        );
        assert_eq!(refs(&b), expected);
        assert_eq!((refs(&a), work(&a)), untouched);
        assert_eq!(std::fs::read(b.join("current.txt")).unwrap(), b"base side");
    }

    #[tokio::test]
    async fn compound_actions_verify_before_switch_and_expose_partial_failure() {
        if !isolated("handlers::log::update_ref::tests::compound_actions_verify_before_switch_and_expose_partial_failure") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let b = fixture(&mut cleanup, "blocked");
        let state = crate::test_state();
        state.repos.open(&b).await.unwrap().unwrap();
        let snapshot = || {
            (
                refs(&b),
                work(&b),
                std::fs::read(b.join(".git/index")).unwrap(),
            )
        };
        for update in [true, false] {
            let accept =
                json!({"button":if update {"Checkout and Update"} else {"Checkout and Rebase"}});
            let args = compound_args(&b, update);
            let pending = compound::Review::capture(&state, &args, None)
                .await
                .unwrap();
            git(&b, &["switch", "linked"]);
            let before = snapshot();
            assert!(pending.finish(&state, None, Some(&accept)).await.is_err());
            assert_eq!(snapshot(), before);
            git(&b, &["switch", "main"]);
            let pending = compound::Review::capture(&state, &args, None)
                .await
                .unwrap();
            write(&b, "a.txt", "unsaved");
            let before = snapshot();
            assert!(pending.finish(&state, None, Some(&accept)).await.is_err());
            assert_eq!(snapshot(), before);
            assert!(git(&b, &["stash", "list"]).is_empty());
            write(&b, "a.txt", "blocked base");
        }
        let accept = json!({"button":"Checkout and Update"});
        let args = compound_args(&b, true);
        let pending = compound::Review::capture(&state, &args, None)
            .await
            .unwrap();
        git(&b, &["config", "branch.topic.mergeOptions", "--squash"]);
        let before = snapshot();
        assert!(pending.finish(&state, None, Some(&accept)).await.is_err());
        assert_eq!(snapshot(), before);
        git(&b, &["config", "--unset", "branch.topic.mergeOptions"]);
        let pending = compound::Review::capture(&state, &args, None)
            .await
            .unwrap();
        git(&b, &["config", "branch.topic.merge", "refs/heads/linked"]);
        let before = snapshot();
        assert!(pending.finish(&state, None, Some(&accept)).await.is_err());
        assert_eq!(snapshot(), before);
        git(&b, &["config", "branch.topic.merge", "refs/heads/topic"]);
        let pending = compound::Review::capture(&state, &args, None)
            .await
            .unwrap();
        let missing = b.join("missing.git");
        git(
            &b,
            &["remote", "set-url", "origin", missing.to_str().unwrap()],
        );
        let before = snapshot();
        assert!(pending.finish(&state, None, Some(&accept)).await.is_err());
        assert_eq!(snapshot(), before);
        let retry = compound::Review::capture(&state, &args, None)
            .await
            .unwrap();
        let error = retry.finish(&state, None, Some(&accept)).await.unwrap_err();
        assert!(
            error.message.contains("Checked out 'topic'") && error.message.contains("Fetch failed"),
            "{}",
            error.message
        );
        assert!(error.message.contains(b.to_str().unwrap()));
        assert!(!error.message.contains("missing.git"));
        assert_eq!(
            git(&b, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/topic"
        );
        assert_eq!(refs(&b), before.0);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"blocked base");
    }

    #[tokio::test]
    async fn selected_remote_rebases_its_own_local_branch_and_reports_conflict() {
        if !isolated("handlers::log::update_ref::tests::selected_remote_rebases_its_own_local_branch_and_reports_conflict") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = fixture(&mut cleanup, "elsewhere");
        let b = fixture(&mut cleanup, "target");
        write(&b, "a.txt", "current side");
        commit_all(&b, "local main");
        git(&b, &["update-ref", "refs/remotes/origin/topic", "incoming"]);
        let state = crate::test_state();
        for repo in [&a, &b] {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let other = (refs(&a), work(&a));
        let before = (refs(&b), work(&b));
        let mut args = compound_args(&b, false);
        args["type"] = json!("remote");
        args["name"] = json!("origin/topic");
        args["expectedHash"] = json!(before.0["refs/remotes/origin/topic"]);
        // The local namesake is at a different revision. Never silently rebase it.
        assert!(compound::Review::capture(&state, &args, None)
            .await
            .is_err());
        assert_eq!((refs(&b), work(&b)), before);
        git(&b, &["update-ref", "refs/heads/topic", "incoming"]);
        let expected = refs(&b);
        let review = compound::Review::capture(&state, &args, None)
            .await
            .unwrap();
        let outcome = review
            .finish(&state, None, Some(&json!({"button":"Checkout and Rebase"})))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, OperationOutcome::Conflicts { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            git(&b, &["rev-parse", "HEAD"]).trim(),
            expected["refs/heads/main"]
        );
        assert_eq!(
            git(&b, &["rev-parse", "REBASE_HEAD"]).trim(),
            expected["refs/heads/topic"]
        );
        assert_eq!(
            std::fs::read_to_string(b.join(".git/rebase-merge/head-name"))
                .unwrap()
                .trim(),
            "refs/heads/topic"
        );
        assert_eq!(git(&b, &["show", ":2:a.txt"]), "current side");
        assert_eq!(git(&b, &["show", ":3:a.txt"]), "target advanced");
        let (_, payload) = dialog::prepare_conflicts_dialog(&state, b.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(payload["rows"][0]["root"], json!(b));
        assert_eq!(payload["rows"][0]["path"], "a.txt");
        assert_eq!(refs(&b), expected);
        assert_eq!((refs(&a), work(&a)), other);
    }
    #[tokio::test]
    async fn update_rechecks_source_and_the_effective_fetch_destination() {
        if !isolated("handlers::log::update_ref::tests::update_rechecks_source_and_the_effective_fetch_destination") { return; }
        let mut cleanup = Cleanup::new();
        let root = fixture(&mut cleanup, "reviewed");
        let other = fixture(&mut cleanup, "replacement");
        let state = crate::test_state();
        state.repos.open(&root).await.unwrap().unwrap();
        let run = |args: &[&str]| git(&root, args).trim().to_owned();
        let head = run(&["rev-parse", "HEAD"]);
        let tip = run(&["rev-parse", "incoming"]);
        let request = json!({"root":root,"name":"topic","type":"local","currentBranch":"main",
            "expectedHead":head,"expectedHash":head,"arg":"origin/topic"});
        let original = run(&["remote", "get-url", "origin"]);
        let alternate = git(&other, &["remote", "get-url", "origin"])
            .trim()
            .to_owned();

        // Same HEAD on another branch is not the reviewed source. Even
        // the selected tracking ref must still be behind the bare remote.
        run(&["switch", "-c", "other"]);
        let switched = (refs(&root), work(&root));
        assert!(apply(&state, &request, None).await.is_err());
        assert_eq!((refs(&root), work(&root)), switched);
        run(&["switch", "main"]);

        // Block only the final local write, not the actual local-file fetch.
        // Change the effective URL, without changing remote.origin.url.
        let mut expected = refs(&root);
        let lock = state.commit.lock().await;
        let change = async {
            while engine::rev_parse(&state.executor, &root, "refs/remotes/origin/topic")
                .await
                .as_ref()
                != Some(&tip)
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            run(&["config", &format!("url.{alternate}.insteadOf"), &original]);
            assert!(run(&["config", "remote.origin.url"]) == original);
            assert!(run(&["remote", "get-url", "origin"]) == alternate);
            drop(lock);
        };
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(apply(&state, &request, None), change).0
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(result.message.contains("configuration changed"));
        expected.insert("refs/remotes/origin/topic".into(), tip);
        assert_eq!(refs(&root), expected);
        assert_eq!(run(&["show", ":a.txt"]), "reviewed base");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"reviewed base");

        run(&["config", "--add", "remote.origin.url", &alternate]);
        let error = apply(&state, &request, None).await.unwrap_err();
        assert!(error.message.contains("one fetch URL"));
        assert_eq!(refs(&root), expected);
        assert!(state
            .executor
            .console_history()
            .iter()
            .all(|line| !line.text.contains(&original) && !line.text.contains(&alternate)));
    }
    #[tokio::test]
    async fn selected_updates_only_reviewed_fast_forwards_and_keeps_worktrees_untouched() {
        if !isolated("handlers::log::update_ref::tests::selected_updates_only_reviewed_fast_forwards_and_keeps_worktrees_untouched") { return; }
        let mut cleanup = Cleanup::new();
        let a = fixture(&mut cleanup, "A");
        let b = fixture(&mut cleanup, "B");
        let linked = cleanup.dir("other-worktree");
        git(&b, &["worktree", "add", linked.to_str().unwrap(), "linked"]);
        let state = crate::test_state();
        for repo in [&a, &b] {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let multi = open_tab(&state, json!({"mode":"log","repoRoots":[a],"multi":true}))
            .await
            .unwrap();
        let tab = multi["tabId"].as_str();
        let request = |r: &Path, name: &str| {
            json!({"root":r,"name":name,"type":"local","currentBranch":"main",
            "expectedHead":git(r,&["rev-parse","HEAD"]).trim(),"expectedHash":git(r,&["rev-parse",&format!("refs/heads/{name}")]).trim(),"arg":format!("origin/{name}")})
        };
        let main = request(&b, "main");
        let topic = request(&b, "topic");
        let a_original = (refs(&a), work(&a));
        let mut expected = refs(&b);
        let tip = expected["refs/heads/incoming"].clone();
        let side = work(&linked);
        let run = |args: &[&str]| git(&b, args);
        write(&b, "a.txt", "staged");
        run(&["add", "a.txt"]);
        write(&b, "a.txt", "unstaged");
        let dirty = work(&b);
        let result = apply(&state, &topic, tab).await.unwrap();
        assert!(result.contains("Fast-forwarded"), "{result}");
        for prefix in ["refs/heads/", "refs/remotes/origin/"] {
            expected.insert(format!("{prefix}topic"), tip.clone());
        }
        assert_eq!(refs(&b), expected);
        assert_eq!(work(&b), dirty);
        assert_eq!((refs(&a), work(&a)), a_original);
        let blocked = apply(&state, &main, tab).await.unwrap_err();
        assert!(blocked.message.contains("Update Project"), "{blocked:?}");
        assert_eq!(refs(&b), expected);
        assert_eq!(work(&b), dirty);
        assert_eq!(run(&["stash", "list"]), "");
        assert!(apply(&state, &request(&b, "linked"), tab).await.is_err());
        assert_eq!(work(&linked), side);
        assert_eq!(refs(&b), expected);
        run(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            "a.txt",
        ]);
        let clean = work(&b);
        for (mark, unmark) in [
            ("--assume-unchanged", "--no-assume-unchanged"),
            ("--skip-worktree", "--no-skip-worktree"),
        ] {
            run(&["update-index", mark, "a.txt"]);
            write(&b, "a.txt", "hidden");
            assert!(apply(&state, &main, tab)
                .await
                .unwrap_err()
                .message
                .contains("hidden index"));
            assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"hidden");
            assert_eq!(refs(&b), expected);
            write(&b, "a.txt", "B base");
            run(&["update-index", unmark, "a.txt"]);
        }
        let remote = run(&["remote", "get-url", "origin"]);
        let missing = cleanup.dir("not-a-repository");
        run(&["remote", "set-url", "origin", missing.to_str().unwrap()]);
        let failure = apply(&state, &main, tab).await.unwrap_err();
        let path = missing.to_str().unwrap();
        assert!(failure.message.contains("Fetch failed") && !failure.message.contains(path));
        assert!(state
            .executor
            .console_history()
            .iter()
            .all(|line| !line.text.contains(path)));
        run(&["remote", "set-url", "origin", remote.trim()]);
        assert_eq!(refs(&b), expected);
        assert_eq!(work(&b), clean);
        for (k, v) in [
            ("currentBranch", json!("other")),
            ("expectedHash", json!(tip)),
            ("expectedHead", json!(tip)),
            ("type", json!("tag")),
            ("arg", json!("origin/other")),
            ("root", Value::Null),
            ("roots", json!([a, b])),
        ] {
            let mut stale = main.clone();
            stale[k] = v;
            assert!(apply(&state, &stale, tab).await.is_err(), "{k}");
            assert_eq!(refs(&b), expected);
            assert_eq!(work(&b), clean);
        }
        run(&["config", "branch.main.merge", "refs/heads/topic"]);
        assert!(apply(&state, &main, tab).await.is_err());
        run(&["config", "branch.main.merge", "refs/heads/main"]);
        assert_eq!(refs(&b), expected);
        assert_eq!(work(&b), clean);
        // An ineligible linked row fails independently; the selected current
        // branch still advances, and the receipts identify both exact rows.
        let batch_args = json!({"targets":[request(&b,"linked"),main]});
        let mut receipts = Vec::new();
        let (count, refresh) = batch(&state, &batch_args, tab, |title, result| {
            receipts.push((title.to_owned(), result))
        })
        .await
        .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            refresh,
            [b.to_string_lossy().into_owned()].into_iter().collect()
        );
        assert_eq!(receipts.len(), 2);
        assert_eq!(receipts[0].0, format!("Update 'linked' ({})", b.display()));
        assert!(receipts[0]
            .1
            .as_ref()
            .unwrap_err()
            .message
            .contains("another worktree"));
        assert_eq!(receipts[1].0, format!("Update 'main' ({})", b.display()));
        assert!(receipts[1].1.as_ref().unwrap().contains("Fast-forwarded"));
        for prefix in ["refs/heads/", "refs/remotes/origin/"] {
            expected.insert(format!("{prefix}main"), tip.clone());
        }
        assert_eq!(refs(&b), expected);
        assert_eq!(run(&["show", ":a.txt"]), "B advanced");
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"B advanced");
        assert_eq!(run(&["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
        assert_eq!(work(&b).4, "");
        assert!(apply(&state, &request(&b, "main"), None)
            .await
            .unwrap()
            .contains("Already up to date"));
        assert_eq!(refs(&b), expected);
        assert_eq!(work(&linked), side);
        assert_eq!((refs(&a), work(&a)), a_original);

        // Even branch.main.rebase=true is not permission for Update Selected
        // to rewrite local commits. The selected tracking ref alone may refresh.
        write(&a, "a.txt", "A diverged");
        commit_all(&a, "diverge");
        let before = work(&a);
        let mut a_expected = refs(&a);
        let tip = a_expected["refs/heads/incoming"].clone();
        let diverged = apply(&state, &request(&a, "main"), tab).await.unwrap_err();
        assert!(diverged.message.contains("Cannot fast-forward"));
        a_expected.insert("refs/remotes/origin/main".into(), tip);
        assert_eq!(refs(&a), a_expected);
        assert_eq!(work(&a), before);
        assert_eq!(refs(&b), expected);
    }
}
