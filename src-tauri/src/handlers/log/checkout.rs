//! Checkout from a commit row, not the global active repository.
use super::*;
use rebased_core::repo::Repository;

/// An explicit row and the HEAD displayed by its repository when the menu opened.
pub(crate) struct Target {
    pub root: String,
    pub hash: String,
    repo: Arc<Repository>,
    worktree: RebaseWorktreePin,
    pub(super) head: String,
    branch: Option<String>,
}

fn stale() -> RpcError {
    invalid("The Log row, repository or branch changed. Refresh the Log and try again.")
}

/// Neither side of a tracking name has a fixed slash count. Only the
/// configured fetch destination identifies the remote unambiguously.
pub(super) async fn tracking_branch<'a>(
    state: &AppState,
    root: &Path,
    reference: &'a str,
) -> Result<(&'a str, &'a str), RpcError> {
    let unclear = || {
        invalid("The selected remote branch does not have one unambiguous, name-preserving fetch mapping. Check the remote configuration.")
    };
    let output = state
        .executor
        .run_with(
            Some(root),
            &["config", "--null", "--get-regexp", r"^remote\..*\.fetch$"],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if output.exit_code != 0 {
        return Err(unclear());
    }
    let config = std::str::from_utf8(&output.stdout).map_err(|_| unclear())?;
    let short = reference
        .strip_prefix("refs/remotes/")
        .ok_or_else(unclear)?;
    let mut found = None;
    let mut counts = HashMap::new();
    for record in config.split_terminator('\0') {
        let (key, spec) = record.split_once('\n').ok_or_else(unclear)?;
        let remote = key
            .strip_prefix("remote.")
            .and_then(|s| s.strip_suffix(".fetch"))
            .ok_or_else(unclear)?;
        *counts.entry(remote).or_insert(0usize) += 1;
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        if spec.starts_with('^') {
            continue;
        }
        let Some((source, dest)) = spec.split_once(':') else {
            continue;
        };
        let applies = match dest.split_once('*') {
            Some((prefix, suffix)) => reference
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.ends_with(suffix)),
            None => reference == dest,
        };
        if !applies {
            continue;
        }
        let local = short
            .strip_prefix(remote)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or_else(unclear)?;
        // Limit automatic creation to the normal fetch mapping or its
        // exact single-branch equivalent. Never infer a branch from a remap.
        if found.is_some()
            || !(source == "refs/heads/*" && dest == format!("refs/remotes/{remote}/*")
                || source == format!("refs/heads/{local}") && dest == reference)
        {
            return Err(unclear());
        }
        found = Some((&short[..remote.len()], local));
    }
    // A second fetch destination for the same source could redirect
    // @{upstream}; negative exclusions and custom multi-maps are unsupported.
    found
        .filter(|(name, _)| counts.get(name) == Some(&1))
        .ok_or_else(unclear)
}

impl Target {
    pub async fn capture(state: &AppState, tab_id: &str, args: &Value) -> Result<Self, RpcError> {
        let root = str_field(args, "root").ok_or_else(stale)?;
        let [hash] = args["hashes"].as_array().ok_or_else(stale)?.as_slice() else {
            return Err(stale());
        };
        let hash = hash.as_str().ok_or_else(stale)?.to_owned();
        let head = str_field(args, "expectedHead").ok_or_else(stale)?;
        let branch = match args.get("expectedBranch") {
            Some(Value::Null) => None,
            Some(Value::String(branch)) => Some(branch.clone()),
            _ => return Err(stale()),
        };
        let repo = state
            .log
            .tab(tab_id)
            .ok_or_else(stale)?
            .loaded_repository(&hash)
            .await
            .ok_or_else(stale)?;
        if repo.root() != Path::new(&root) {
            return Err(stale());
        }
        let worktree = RebaseWorktreePin::capture(repo.root(), repo.git_dir())?;
        Ok(Self {
            root,
            hash,
            repo,
            worktree,
            head,
            branch,
        })
    }

    pub async fn verify(&self, state: &AppState, tab_id: &str) -> Result<(), RpcError> {
        if !state
            .log
            .tab(tab_id)
            .ok_or_else(stale)?
            .loaded_repository(&self.hash)
            .await
            .is_some_and(|r| Arc::ptr_eq(&self.repo, &r))
        {
            return Err(stale());
        }
        self.verify_repository(state).await
    }

    async fn verify_repository(&self, state: &AppState) -> Result<(), RpcError> {
        if !state
            .repos
            .get(&self.root)
            .is_some_and(|r| Arc::ptr_eq(&self.repo, &r))
            || capture_log_rebase_worktree(state, &self.root).await? != self.worktree
        {
            return Err(stale());
        }
        self.repo.load_info().await?;
        let info = self.repo.info();
        if info.head_hash.as_ref() != Some(&self.head)
            || info.branch != self.branch
            || info.detached != self.branch.is_none()
            || info.operation != rebased_types::OngoingOperation::None
            || engine::rev_parse(&state.executor, self.repo.root(), &self.hash)
                .await
                .as_ref()
                != Some(&self.hash)
        {
            return Err(stale());
        }
        Ok(())
    }

    /// The Log confirmation reviews a commit, not local changes. Recheck the
    /// original physical worktree and operation even when HEAD hasn't moved.
    pub(crate) async fn verify_reset(
        &self,
        state: &AppState,
        tab_id: &str,
        target: &str,
        mode: history::ResetMode,
    ) -> Result<(), RpcError> {
        if self.hash != target {
            return Err(stale());
        }
        self.verify(state, tab_id).await?;
        let root = Some(self.repo.root());
        let exec = &state.executor;
        match mode {
            history::ResetMode::Soft => return Ok(()),
            history::ResetMode::Hard => {
                self.require_clean_rewrite(state, "Hard Reset from Log")
                    .await?;
            }
            history::ResetMode::Mixed | history::ResetMode::Keep => {
                // Even when the working copy survives, the index may contain
                // the only copy of a staged edit.
                let staged = exec
                    .run(
                        root,
                        &[
                            "--no-optional-locks",
                            "diff",
                            "--cached",
                            "--name-only",
                            "-z",
                            "--no-ext-diff",
                            "--ignore-submodules=none",
                            "HEAD",
                            "--",
                        ],
                    )
                    .await?;
                if !staged.stdout.is_empty() {
                    return Err(invalid(
                        "Reset from Log would replace staged changes. Commit or stash them first.",
                    ));
                }
            }
        }
        self.verify(state, tab_id).await
    }

    pub(super) async fn require_clean_rewrite(
        &self,
        state: &AppState,
        action: &str,
    ) -> Result<(), RpcError> {
        self.require_clean_worktree(state, action, true).await
    }

    pub(super) async fn require_clean_worktree(
        &self,
        state: &AppState,
        action: &str,
        include_untracked: bool,
    ) -> Result<(), RpcError> {
        let root = Some(self.repo.root());
        let exec = &state.executor;
        // Status omits assume-unchanged and skip-worktree files.
        let flags = exec
            .run(
                root,
                &["-c", "core.sparseCheckout=false", "ls-files", "-v", "-z"],
            )
            .await?;
        if flags.stdout.split(|b| *b == 0).any(
            |entry| matches!(entry, [tag, b' ', ..] if tag.is_ascii_lowercase() || *tag == b'S'),
        ) {
            return Err(invalid(format!(
                "{action} cannot verify hidden index entries. Review the working tree first."
            )));
        }
        let mut args = vec![
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--ignore-submodules=none",
        ];
        if include_untracked {
            args.extend(["--untracked-files=normal", "--ignored=matching"]);
        } else {
            args.push("--untracked-files=no");
        }
        if !exec.run(root, &args).await?.stdout.is_empty() {
            let scope = if include_untracked {
                "a clean working tree, including untracked and ignored files"
            } else {
                "a clean index and tracked files"
            };
            return Err(invalid(format!(
                "{action} requires {scope}. Review local changes first."
            )));
        }
        Ok(())
    }

    pub(crate) async fn reset_preview(
        &self,
        state: &AppState,
        tab_id: &str,
    ) -> Result<Vec<Value>, RpcError> {
        self.verify(state, tab_id).await?;
        let summaries = crate::handlers::ops::commit_summaries(
            state,
            &self.root,
            std::slice::from_ref(&self.hash),
        )
        .await?;
        if summaries.len() != 1 || summaries[0]["hash"] != self.hash {
            return Err(stale());
        }
        Ok(summaries)
    }

    pub(super) async fn open_dialog(
        self,
        app: &AppHandle,
        state: &AppState,
        tab_id: &str,
        id: &str,
    ) -> Result<(), RpcError> {
        if id == "reset" {
            let root = self.root.clone();
            crate::handlers::ops::open_reset_dialog(
                app,
                state,
                &root,
                Some((Arc::new(self), tab_id.to_owned())),
            )
            .await?;
            return Ok(());
        }
        let props = self.branch_preview(state, tab_id).await?;
        let tab_id = tab_id.to_string();
        let target = Arc::new(self);
        let app_handle = app.clone();
        let methods = dialog::submit_operation(move |payload| {
            let app = app_handle.clone();
            let target = target.clone();
            let tab_id = tab_id.clone();
            async move {
                let state = app.state::<AppState>();
                let name = target.create_branch(&state, &tab_id, &payload).await?;
                crate::handlers::ops::after_dialog_operation(&app, &state, &target.root).await;
                Ok(json!({ "name": name }))
            }
        });
        show_dialog(app, &state.dialogs, "ops.newBranch", props, Some(methods)).await?;
        Ok(())
    }

    async fn branch_preview(&self, state: &AppState, tab_id: &str) -> Result<Value, RpcError> {
        self.verify(state, tab_id).await?;
        let (locals, remotes) = crate::handlers::branches::new_branch_names(&self.repo);
        // This menu grants creation from one commit, not moving an existing ref.
        Ok(json!({
            "title": format!("New Branch from '{}'", self.hash), "root": self.root,
            "okLabel": "Create", "initial": "", "mode": "create", "checkout": true,
            "showCheckout": true, "showOverwrite": false, "locals": locals, "remotes": remotes
        }))
    }

    async fn create_branch(
        &self,
        state: &AppState,
        tab_id: &str,
        payload: &Value,
    ) -> Result<String, RpcError> {
        let name = str_field(payload, "name").ok_or_else(|| invalid("Enter a branch name."))?;
        let checkout = payload["checkout"].as_bool().ok_or_else(stale)?;
        if payload["overwrite"] != false
            || payload.get("root").is_some_and(|root| root != &self.root)
        {
            return Err(invalid(
                "Choose a new branch name in the selected repository.",
            ));
        }
        self.verify(state, tab_id).await?;
        let root = self.repo.root();
        let refs = engine::list_refs(&state.executor, root, &Default::default()).await?;
        engine::validate_new_branch(&refs, &name, false).map_err(invalid)?;
        if checkout {
            state
                .executor
                .run(
                    Some(root),
                    &[
                        "switch",
                        "--no-overwrite-ignore",
                        "--no-track",
                        "-c",
                        &name,
                        "--",
                        &self.hash,
                    ],
                )
                .await?;
        } else {
            state
                .executor
                .run(
                    Some(root),
                    &["branch", "--no-track", "--", &name, &self.hash],
                )
                .await?;
        }
        Ok(name)
    }

    async fn switch(
        &self,
        state: &AppState,
        tab_id: &str,
        args: &Value,
    ) -> Result<OperationOutcome, RpcError> {
        if ["policy", "smartPolicy", "force", "smart"]
            .iter()
            .any(|key| args.get(key).is_some())
        {
            return Err(invalid(
                "Log checkout cannot force or automatically stash local changes.",
            ));
        }
        self.verify(state, tab_id).await?;
        let reference = match (args["id"].as_str(), args["arg"].as_str()) {
            (Some("checkoutRevision"), None) => None,
            (Some("checkoutBranch"), Some(full))
                if full.starts_with("refs/heads/") || full.starts_with("refs/remotes/") =>
            {
                Some(full)
            }
            _ => return Err(stale()),
        };
        self.switch_to(state, reference).await
    }

    async fn switch_to(
        &self,
        state: &AppState,
        reference: Option<&str>,
    ) -> Result<OperationOutcome, RpcError> {
        // Serialize preparation and the switch with Commit/Amend and other
        // guarded writers. This does not lock out external Git processes.
        let _guard = state.commit.lock().await;
        self.switch_locked(state, reference).await
    }

    // Compound actions hold the same guard from their final preflight through
    // checkout. Keep the original worktree identity for the follow-up checks.
    pub(super) fn expect_checked_out(&mut self, local: &str) {
        self.head.clone_from(&self.hash);
        self.branch = Some(local.to_owned());
    }

    pub(super) async fn switch_locked(
        &self,
        state: &AppState,
        reference: Option<&str>,
    ) -> Result<OperationOutcome, RpcError> {
        let exec = &state.executor;
        let root = self.repo.root();
        let mut command = vec!["switch", "--no-guess", "--no-overwrite-ignore"];
        let mut tracking = None;
        let local_name = match reference {
            None => {
                command.extend(["--detach", "--", &self.hash]);
                None
            }
            Some(reference) => {
                let refs = engine::list_refs(exec, root, &Default::default()).await?;
                if !refs
                    .iter()
                    .any(|r| r.full_name == reference && r.hash == self.hash)
                {
                    return Err(stale());
                }
                if let Some(local) = reference.strip_prefix("refs/heads/") {
                    if engine::is_valid_branch_name(local).is_some() || local.starts_with("refs/") {
                        return Err(stale());
                    }
                    command.extend(["--", local]);
                    Some(local)
                } else if reference.starts_with("refs/remotes/") {
                    let (remote, local) = tracking_branch(state, root, reference).await?;
                    tracking = Some((remote, local, reference));
                    if engine::is_valid_branch_name(local).is_some() || local.starts_with("refs/") {
                        return Err(stale());
                    }
                    if let Some(existing) = refs
                        .iter()
                        .find(|r| r.full_name == format!("refs/heads/{local}"))
                    {
                        // Never move or rebind a local branch as a side effect of checkout.
                        if existing.hash != self.hash
                            || !tracking_matches(state, root, remote, local, reference).await?
                        {
                            return Err(invalid(format!("Local branch '{local}' already exists with a different target or upstream. Check it out directly instead.")));
                        }
                        command.extend(["--", local]);
                    } else {
                        command.extend(["--track", "-c", local, "--", reference]);
                    }
                    Some(local)
                } else if reference.starts_with("refs/tags/") {
                    command.extend(["--detach", "--", &self.hash]);
                    None
                } else {
                    return Err(stale());
                }
            }
        };
        // The source may have changed while waiting for the guard, loading
        // refs or examining the remote mapping, even at the same HEAD.
        self.verify_repository(state).await?;
        // The Log menu grants permission to switch, not to discard other
        // edits or restore a stash that might have changed during a prompt.
        let outcome =
            engine::run_conflict_aware(exec, root, &command, &RunOptions::default()).await?;
        if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
            return Err(invalid(format!(
                "Checkout blocked. Commit or stash your changes first.\n{}",
                outcome.output()
            )));
        }
        if outcome.is_success() {
            // Never report success if an external move or hook changed what the user got.
            let symbolic = exec
                .run_with(
                    Some(root),
                    &["symbolic-ref", "--quiet", "HEAD"],
                    rebased_core::exec::ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            let attached = match local_name {
                Some(local) => {
                    symbolic.exit_code == 0
                        && symbolic.stdout_utf8().trim_end() == format!("refs/heads/{local}")
                }
                None => symbolic.exit_code == 1,
            };
            if !attached || engine::rev_parse(exec, root, "HEAD").await.as_ref() != Some(&self.hash)
            {
                return Err(invalid("Checkout finished on an unexpected branch or revision. Inspect HEAD before continuing."));
            }
            if let Some((remote, local, reference)) = tracking {
                if !tracking_matches(state, root, remote, local, reference).await? {
                    return Err(invalid("Checkout finished with an unexpected upstream. Inspect branch tracking before continuing."));
                }
            }
            if let Some(local) = local_name {
                rebased_core::ops::branches::record_checkout(Some(&state.store), root, local).await;
            }
        }
        Ok(outcome)
    }
}

pub(super) async fn run(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<Value, RpcError> {
    let target = Target::capture(state, tab_id, args).await?;
    let outcome = target.switch(state, tab_id, args).await?;
    dialog::open_conflicts_if_any(app, state, &target.root).await?;
    if !outcome.is_success() {
        return Err(invalid(format!(
            "Checkout did not complete: {}",
            outcome.output()
        )));
    }
    Ok(outcome_json(&outcome))
}

pub(super) async fn tracking_matches(
    state: &AppState,
    root: &Path,
    remote: &str,
    local: &str,
    reference: &str,
) -> Result<bool, RpcError> {
    let actual = state
        .executor
        .run(
            Some(root),
            &[
                "for-each-ref",
                "--format=%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)",
                &format!("refs/heads/{local}"),
            ],
        )
        .await?;
    Ok(actual.stdout_utf8().trim_end() == format!("{remote}\0refs/heads/{local}\0{reference}"))
}

/// The branches tree may point outside the filtered Log page. Bind the
/// explicit, single-repository ref instead of looking up a commit by row.
pub(super) async fn capture_ref(
    state: &AppState,
    args: &Value,
    tab_id: Option<&str>,
) -> Result<(Target, String), RpcError> {
    let kind = serde_json::from_value(args["type"].clone()).map_err(|_| stale())?;
    let name = str_field(args, "name").ok_or_else(stale)?;
    let full = crate::handlers::branches::full_ref_name_of(&name, kind);
    Ok((capture_point(state, args, tab_id).await?, full))
}

pub(super) async fn capture_point(
    state: &AppState,
    args: &Value,
    tab_id: Option<&str>,
) -> Result<Target, RpcError> {
    let root = str_field(args, "root").ok_or_else(stale)?;
    if ["roots", "force", "smart", "smartPolicy", "policy"]
        .iter()
        .any(|key| !args[key].is_null())
    {
        return Err(invalid(
            "Select a single repository without forcing local changes.",
        ));
    }
    let hash = str_field(args, "expectedHash").ok_or_else(stale)?;
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(stale());
    }
    let branch = match args.get("currentBranch") {
        Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name.clone()),
        _ => return Err(stale()),
    };
    let repo = state.repos.get(&root).ok_or_else(stale)?;
    if repo.root() != Path::new(&root) {
        return Err(stale());
    }
    let pin = Target {
        worktree: RebaseWorktreePin::capture(repo.root(), repo.git_dir())?,
        head: str_field(args, "expectedHead").ok_or_else(stale)?,
        root,
        repo,
        hash,
        branch,
    };
    pin.verify_ref(state, tab_id).await?;
    Ok(pin)
}

impl Target {
    pub(super) async fn verify_ref(
        &self,
        state: &AppState,
        tab_id: Option<&str>,
    ) -> Result<(), RpcError> {
        if let Some(tab) = tab_id {
            if !state
                .log
                .tab(tab)
                .ok_or_else(stale)?
                .contains_repository(&self.repo)
                .await
            {
                return Err(stale());
            }
        }

        self.verify_repository(state).await
    }
}

pub(super) async fn run_ref(
    state: &AppState,
    args: &Value,
    tab_id: Option<&str>,
) -> Result<Value, RpcError> {
    let (pin, full) = capture_ref(state, args, tab_id).await?;
    let outcome = pin.switch_to(state, Some(&full)).await?;
    if !outcome.is_success() {
        return Err(invalid(format!(
            "Checkout did not complete: {}",
            outcome.output()
        )));
    }
    Ok(outcome_json(&outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{self, commit_all, git, isolated, write, Cleanup};

    fn snapshot(root: &Path) -> (String, String, String, Vec<u8>, Vec<u8>) {
        (
            git(root, &["show-ref", "--head"]),
            git(root, &["ls-files", "--stage"]),
            git(root, &["config", "--local", "--list"]),
            std::fs::read(root.join(".git/HEAD")).unwrap(),
            std::fs::read(root.join("a.txt")).unwrap(),
        )
    }

    #[tokio::test]
    async fn log_row_previews_leave_dirty_clones_untouched_and_creation_uses_the_reviewed_commit() {
        if !isolated("handlers::log::checkout::tests::log_row_previews_leave_dirty_clones_untouched_and_creation_uses_the_reviewed_commit") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let active = cleanup.repo("new-active").canonicalize().unwrap();
        let selected = cleanup.repo("new-target").canonicalize().unwrap();
        write(&selected, "a.txt", "row");
        commit_all(&selected, "selected revision");
        let run = |args: &[&str]| git(&selected, args).trim().to_owned();
        let revision = run(&["rev-parse", "HEAD"]);
        write(&selected, "a.txt", "later");
        commit_all(&selected, "later revision");
        let tip = run(&["rev-parse", "HEAD"]);
        for repo in [&active, &selected] {
            write(repo, "a.txt", "staged");
            git(repo, &["add", "a.txt"]);
            write(repo, "a.txt", "working");
        }
        let state = crate::test_state();
        state.repos.open(&active).await.unwrap().unwrap();
        state.repos.open(&selected).await.unwrap().unwrap();
        state.set_active_root(Some(active.to_string_lossy().into_owned()));
        let init = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":true}),
        )
        .await
        .unwrap();
        let tab = init["tabId"].as_str().unwrap();
        let args = json!({"root":selected, "hashes":[revision], "expectedHead":tip, "expectedBranch":"main"});
        let pin = Target::capture(&state, tab, &args).await.unwrap();
        let raw = || std::fs::read(selected.join(".git/index")).unwrap();
        let before = (snapshot(&selected), raw());
        let wrong = snapshot(&active);
        let summary = pin.reset_preview(&state, tab).await.unwrap();
        assert_eq!(summary[0]["hash"], revision);
        assert_eq!(summary[0]["subject"], "selected revision");
        assert_eq!(summary[0]["repo"], pin.repo.name());
        let props = pin.branch_preview(&state, tab).await.unwrap();
        assert_eq!(props["root"], selected.to_string_lossy().as_ref());
        assert_eq!(props["title"], format!("New Branch from '{revision}'"));
        assert_eq!(props["showOverwrite"], false);
        assert_eq!((snapshot(&selected), raw()), before);
        assert_eq!(snapshot(&active), wrong);

        let payload = |checkout| json!({"name":"from-row","checkout":checkout,"overwrite":false});
        assert!(pin
            .create_branch(&state, tab, &payload(true))
            .await
            .is_err());
        assert_eq!(snapshot(&selected), before.0);
        assert!(pin
            .create_branch(
                &state,
                tab,
                &json!({"name":"main","checkout":false,"overwrite":true})
            )
            .await
            .is_err());
        pin.create_branch(&state, tab, &payload(false))
            .await
            .unwrap();
        assert_eq!(run(&["rev-parse", "refs/heads/from-row"]), revision);
        assert_eq!(run(&["rev-parse", "HEAD"]), tip);
        assert_eq!(run(&["show", ":a.txt"]), "staged");
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"working");
        run(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            "a.txt",
        ]);
        pin.create_branch(
            &state,
            tab,
            &json!({"name":"attached","checkout":true,"overwrite":false}),
        )
        .await
        .unwrap();
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/attached");
        assert_eq!(run(&["rev-parse", "HEAD"]), revision);
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"row");
        assert!(pin.reset_preview(&state, tab).await.is_err());
        assert!(pin
            .create_branch(
                &state,
                tab,
                &json!({"name":"late","checkout":false,"overwrite":false})
            )
            .await
            .is_err());
        assert_eq!(run(&["branch", "--list", "late"]), "");
        assert_eq!(snapshot(&active), wrong);
    }

    #[tokio::test]
    async fn held_log_reset_refuses_new_edits_and_same_head_conflicts_without_writing() {
        if !isolated("handlers::log::checkout::tests::held_log_reset_refuses_new_edits_and_same_head_conflicts_without_writing") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("held-reset").canonicalize().unwrap();
        let run = |args: &[&str]| git(&repo, args).trim().to_owned();
        let revision = run(&["rev-parse", "HEAD"]);
        run(&["switch", "-c", "other"]);
        write(
            &repo,
            "a.txt",
            "conflicting side
",
        );
        commit_all(&repo, "other");
        run(&["switch", "main"]);
        write(
            &repo,
            "a.txt",
            "selected side
",
        );
        commit_all(&repo, "main");
        let head = run(&["rev-parse", "HEAD"]);
        let state = crate::test_state();
        state.repos.open(&repo).await.unwrap().unwrap();
        let init = open_tab(&state, json!({"mode":"log","repoRoots":[repo]}))
            .await
            .unwrap();
        let tab = init["tabId"].as_str().unwrap();
        let args =
            json!({"root":repo,"hashes":[revision],"expectedHead":head,"expectedBranch":"main"});
        let pin = Target::capture(&state, tab, &args).await.unwrap();
        let preview = pin.reset_preview(&state, tab).await.unwrap();
        let target = preview[0]["hash"].as_str().unwrap();
        let check = |mode| pin.verify_reset(&state, tab, target, mode);
        let full = || {
            (
                snapshot(&repo),
                std::fs::read(repo.join(".git/index")).unwrap(),
            )
        };
        use history::ResetMode::{Hard, Keep, Mixed, Soft};
        check(Hard).await.unwrap();
        write(
            &repo,
            "a.txt",
            "new unsaved work
",
        );
        let edited = full();
        assert!(check(Hard).await.is_err());
        assert_eq!(full(), edited);
        run(&["update-index", "--assume-unchanged", "a.txt"]);
        assert!(check(Hard).await.is_err());
        run(&["update-index", "--no-assume-unchanged", "a.txt"]);
        run(&["add", "a.txt"]);
        write(
            &repo,
            "a.txt",
            "different worktree
",
        );
        let staged = full();
        for mode in [Mixed, Keep, Hard] {
            assert!(check(mode).await.is_err());
            assert_eq!(full(), staged);
        }
        run(&[
            "restore",
            "--source=HEAD",
            "--worktree",
            "--staged",
            "--",
            "a.txt",
        ]);
        check(Hard).await.unwrap();
        test_support::git_may_fail(&repo, &["merge", "other"]);
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/main");
        assert_eq!(run(&["rev-parse", "HEAD"]), head);
        assert_eq!(run(&["ls-files", "-u"]).lines().count(), 3);
        let conflict = full();
        let merge = std::fs::read(repo.join(".git/MERGE_HEAD")).unwrap();
        for mode in [Soft, Mixed, Keep, Hard] {
            assert!(check(mode).await.is_err(), "{mode:?}");
            assert_eq!(full(), conflict);
            assert_eq!(std::fs::read(repo.join(".git/MERGE_HEAD")).unwrap(), merge);
        }
    }

    #[tokio::test]
    async fn ref_checkout_is_pinned_to_one_displayed_repo_namespace_and_revision() {
        if !isolated("handlers::log::checkout::tests::ref_checkout_is_pinned_to_one_displayed_repo_namespace_and_revision") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let active = cleanup.repo("ref-active").canonicalize().unwrap();
        let selected = cleanup.repo("ref-selected").canonicalize().unwrap();
        let bare = cleanup.dir("ref-bare");
        git(&bare, &["init", "--bare", "--template="]);
        let state = crate::test_state();
        for (repo, label) in [(&active, "A"), (&selected, "B")] {
            git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
            write(repo, "a.txt", &format!("{label}-tag"));
            commit_all(repo, "tag");
            git(repo, &["tag", "-a", "topic", "-m", "tagged"]);
            git(repo, &["branch", "behind"]);
            write(repo, "a.txt", &format!("{label}-local"));
            commit_all(repo, "local");
            git(repo, &["branch", "topic"]);
            for name in ["tracked", "behind", "topic"] {
                git(
                    repo,
                    &["update-ref", &format!("refs/remotes/origin/{name}"), "HEAD"],
                );
            }
            write(repo, "a.txt", &format!("{label}-main"));
            commit_all(repo, "main");
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(active.to_string_lossy().into_owned()));
        let run = |args: &[&str]| git(&selected, args).trim().to_owned();
        let head = run(&["rev-parse", "HEAD"]);
        let tag = run(&["rev-parse", "HEAD~2"]);
        let branch = run(&["rev-parse", "HEAD~1"]);
        let wrong = snapshot(&active);
        let model = crate::handlers::branches::build_state(&state)
            .await
            .unwrap();
        let repo = model
            .repos
            .iter()
            .find(|r| Path::new(&r.root) == selected)
            .unwrap();
        assert_eq!(repo.head_hash.as_ref(), Some(&head));
        let request = |full_name: &str| {
            let r = repo.refs.iter().find(|r| r.full_name == full_name).unwrap();
            json!({"root":repo.root, "name":r.name, "type":r.ref_type,"id":"checkout",
                "expectedHead":repo.head_hash, "currentBranch":repo.branch, "expectedHash":r.hash})
        };
        let tagged = request("refs/tags/topic");
        let local = request("refs/heads/topic");
        assert_eq!(tagged["expectedHash"], tag);
        assert_eq!(local["expectedHash"], branch);
        let single = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":false}),
        )
        .await
        .unwrap();
        let before = snapshot(&selected);
        assert!(run_ref(&state, &tagged, single["tabId"].as_str())
            .await
            .is_err());
        assert_eq!(snapshot(&selected), before);
        let multi = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":true}),
        )
        .await
        .unwrap();
        run_ref(&state, &tagged, multi["tabId"].as_str())
            .await
            .unwrap();
        assert_eq!(run(&["rev-parse", "HEAD"]), tag);
        assert_eq!(run(&["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
        assert_eq!(run(&["show", ":a.txt"]), "B-tag");
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"B-tag");
        assert_eq!(snapshot(&active), wrong);
        run(&["switch", "main"]);
        let original = snapshot(&selected);
        for (field, bad) in [
            ("expectedHash", json!(tag)),
            ("expectedHead", json!(tag)),
            ("currentBranch", json!("other")),
            ("type", json!("typo")),
            ("root", Value::Null),
            ("roots", json!([active, selected])),
            ("force", json!(true)),
        ] {
            let mut stale = local.clone();
            stale[field] = bad;
            assert!(run_ref(&state, &stale, None).await.is_err(), "{field}");
            assert_eq!(snapshot(&selected), original);
        }
        // A same-SHA untracked local or a behind local is not permission
        // to retarget, bind, rebase or fast-forward an existing branch.
        for name in ["topic", "behind"] {
            let remote = request(&format!("refs/remotes/origin/{name}"));
            assert!(run_ref(&state, &remote, None).await.is_err());
            assert_eq!(snapshot(&selected), original);
        }
        // An earlier validation alone is insufficient: another operation may
        // switch the source to a different branch at the same commit.
        let repo = state.repos.get(&repo.root).unwrap();
        let pin = Target {
            worktree: RebaseWorktreePin::capture(repo.root(), repo.git_dir()).unwrap(),
            head: head.clone(),
            root: repo.root().to_string_lossy().into_owned(),
            repo,
            hash: branch.clone(),
            branch: Some("main".into()),
        };
        pin.verify_repository(&state).await.unwrap();
        run(&["switch", "-c", "other"]);
        let switched = snapshot(&selected);
        assert!(pin
            .switch_to(&state, Some("refs/remotes/origin/tracked"))
            .await
            .is_err());
        assert_eq!(snapshot(&selected), switched);
        assert!(run_ref(&state, &local, None).await.is_err());
        assert_eq!(snapshot(&selected), switched);
        run(&["switch", "main"]);
        let tracking = request("refs/remotes/origin/tracked");
        write(&selected, "a.txt", "staged");
        run(&["add", "a.txt"]);
        write(&selected, "a.txt", "newer worktree");
        let dirty = snapshot(&selected);
        for action in [&local, &tracking, &tagged] {
            let err = run_ref(&state, action, None).await.unwrap_err();
            assert!(err.message.contains("Commit or stash"), "{err:?}");
            assert_eq!(snapshot(&selected), dirty);
            assert_eq!(run(&["stash", "list"]), "");
        }
        run(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            "a.txt",
        ]);
        run_ref(&state, &local, None).await.unwrap();
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/topic");
        assert_eq!(run(&["rev-parse", "HEAD"]), branch);
        assert_eq!(run(&["show", ":a.txt"]), "B-local");
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"B-local");
        run(&["switch", "main"]);
        for _ in 0..2 {
            // create the tracking branch, then reuse it
            run_ref(&state, &tracking, None).await.unwrap();
            assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/tracked");
            assert_eq!(run(&["rev-parse", "HEAD"]), branch);
            assert_eq!(
                run(&["rev-parse", "--symbolic-full-name", "@{upstream}"]),
                "refs/remotes/origin/tracked"
            );
            assert_eq!(run(&["show", ":a.txt"]), "B-local");
            assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"B-local");
            run(&["switch", "main"]);
        }
        run(&["branch", "-f", "topic", &head]);
        let moved = snapshot(&selected);
        assert!(run_ref(&state, &local, None).await.is_err());
        assert_eq!(snapshot(&selected), moved);
        assert_eq!(snapshot(&active), wrong);
    }

    #[tokio::test]
    async fn log_checkout_keeps_branch_tracking_and_detached_targets_distinct() {
        if !isolated("handlers::log::checkout::tests::log_checkout_keeps_branch_tracking_and_detached_targets_distinct") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let active = cleanup.repo("checkout-active").canonicalize().unwrap();
        let selected = cleanup.repo("checkout-selected").canonicalize().unwrap();
        let remote = cleanup.dir("checkout-offline-remote");
        git(&remote, &["init", "--bare", "--template="]);
        for (repo, label) in [(&active, "A"), (&selected, "B")] {
            git(repo, &["remote", "add", "origin", remote.to_str().unwrap()]);
            write(repo, "a.txt", &format!("{label}-target"));
            commit_all(repo, &format!("{label}-target"));
            git(repo, &["branch", "topic"]);
            git(repo, &["update-ref", "refs/remotes/origin/tracked", "HEAD"]);
            git(repo, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
            write(repo, "a.txt", &format!("{label}-tip"));
            commit_all(repo, &format!("{label}-tip"));
            git(repo, &["tag", "topic"]);
            git(repo, &["branch", "origin/tracked"]);
        }
        let state = crate::test_state();
        state.repos.open(&active).await.unwrap().unwrap();
        state.repos.open(&selected).await.unwrap().unwrap();
        state.set_active_root(Some(active.to_string_lossy().into_owned()));
        let init = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":true}),
        )
        .await
        .unwrap();
        let tab = init["tabId"].as_str().unwrap();
        let run = |args: &[&str]| git(&selected, args).trim().to_owned();
        let tip = run(&["rev-parse", "HEAD"]);
        let target = run(&["rev-parse", "HEAD~1"]);
        let wrong = snapshot(&active);
        let mut args = json!({"id":"checkoutBranch","root":selected,"hashes":[target],
            "expectedHead":tip,"expectedBranch":"main","arg":"refs/heads/topic"});
        let pin = Target::capture(&state, tab, &args).await.unwrap();
        let before = snapshot(&selected);
        for reference in [
            "topic",
            "refs/tags/topic",
            "refs/heads/main",
            "refs/remotes/origin/topic",
        ] {
            args["arg"] = json!(reference);
            assert!(pin.switch(&state, tab, &args).await.is_err());
            assert_eq!(snapshot(&selected), before);
        }
        for (key, value) in [
            ("root", json!(active)),
            ("root", Value::Null),
            ("hashes", json!([tip, target])),
        ] {
            let mut bad = args.clone();
            bad[key] = value;
            assert!(Target::capture(&state, tab, &bad).await.is_err());
        }
        args["arg"] = json!("refs/heads/topic");
        run(&["branch", "-f", "topic", &tip]);
        let changed = snapshot(&selected);
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), changed);
        run(&["branch", "-f", "topic", &target]);
        let outcome = pin.switch(&state, tab, &args).await.unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/topic");
        assert_eq!(run(&["rev-parse", "HEAD"]), target);
        assert_eq!(run(&["show", ":a.txt"]), "B-target");
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"B-target");
        assert_eq!(snapshot(&active), wrong);
        run(&["switch", "main"]);
        args["arg"] = json!("refs/remotes/origin/tracked");
        let outcome = pin.switch(&state, tab, &args).await.unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/tracked");
        assert_eq!(run(&["rev-parse", "HEAD"]), target);
        assert_eq!(
            run(&["rev-parse", "--symbolic-full-name", "@{upstream}"]),
            "refs/remotes/origin/tracked"
        );
        assert_eq!(run(&["rev-parse", "refs/heads/origin/tracked"]), tip);
        assert_eq!(snapshot(&active), wrong);
        run(&["switch", "main"]);
        // A slash belongs to the remote name too. Only the fetch mapping
        // can distinguish team/origin + feature/nested from team + origin/...
        let slash_ref = "refs/remotes/team/origin/feature/nested";
        run(&["remote", "add", "team/origin", remote.to_str().unwrap()]);
        run(&["update-ref", slash_ref, &target]);
        args["arg"] = json!(slash_ref);
        // Modern Git blocks overlapping names in remote add, but existing
        // configuration can still contain both mappings.
        run(&["config", "remote.team.url", remote.to_str().unwrap()]);
        run(&[
            "config",
            "remote.team.fetch",
            "+refs/heads/*:refs/remotes/team/*",
        ]);
        let ambiguous = snapshot(&selected);
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), ambiguous);
        run(&["config", "--remove-section", "remote.team"]);
        let key = "remote.team/origin.fetch";
        run(&[
            "config",
            key,
            "+refs/heads/other:refs/remotes/team/origin/feature/nested",
        ]);
        let remapped = snapshot(&selected);
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), remapped);
        run(&["config", key, "+refs/heads/*:refs/remotes/alias/*"]);
        run(&[
            "config",
            "--add",
            key,
            "+refs/heads/*:refs/remotes/team/origin/*",
        ]);
        let duplicate = snapshot(&selected);
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), duplicate);
        run(&[
            "config",
            "--replace-all",
            key,
            "+refs/heads/*:refs/remotes/team/origin/*",
        ]);
        let outcome = pin.switch(&state, tab, &args).await.unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(run(&["symbolic-ref", "HEAD"]), "refs/heads/feature/nested");
        assert_eq!(run(&["rev-parse", "HEAD"]), target);
        assert_eq!(
            run(&["config", "branch.feature/nested.remote"]),
            "team/origin"
        );
        assert_eq!(
            run(&["config", "branch.feature/nested.merge"]),
            "refs/heads/feature/nested"
        );
        assert_eq!(
            run(&["rev-parse", "--symbolic-full-name", "@{upstream}"]),
            slash_ref
        );
        assert_eq!(run(&["branch", "--list", "origin/feature/nested"]), "");
        assert_eq!(snapshot(&active), wrong);
        run(&["switch", "main"]);
        args["id"] = json!("checkoutRevision");
        args["arg"] = Value::Null;
        // No stash is created by this request. In particular, the neighbor
        // at stash@{0} must never be used as a fallback for a missing ID.
        write(&selected, "a.txt", "neighbor");
        run(&["stash", "push", "-m", "unrelated stash"]);
        let neighbor = run(&["stash", "list", "--format=%H %s"]);
        assert!(neighbor.contains("unrelated stash"));
        write(&selected, "a.txt", "staged");
        run(&["add", "a.txt"]);
        write(&selected, "a.txt", "working");
        let dirty = snapshot(&selected);
        let err = pin.switch(&state, tab, &args).await.unwrap_err();
        assert!(err.message.contains("Commit or stash"), "{err:?}");
        assert_eq!(snapshot(&selected), dirty);
        write(&selected, "a.txt", "new unsaved edit, same HEAD");
        write(&selected, "neighbor.txt", "never discard");
        let edited = snapshot(&selected);
        for (key, value) in [
            ("policy", json!("force")),
            ("smartPolicy", json!("smart")),
            ("force", json!(true)),
            ("smart", json!(true)),
        ] {
            let mut retry = args.clone();
            retry[key] = value;
            assert!(pin.switch(&state, tab, &retry).await.is_err());
        }
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), edited);
        assert_eq!(run(&["stash", "list", "--format=%H %s"]), neighbor);
        assert_eq!(
            std::fs::read(selected.join("neighbor.txt")).unwrap(),
            b"never discard"
        );
        run(&["switch", "-c", "other"]);
        let switched = snapshot(&selected);
        assert!(pin.switch(&state, tab, &args).await.is_err());
        assert_eq!(snapshot(&selected), switched);
        run(&["switch", "main"]);
        run(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            "a.txt",
        ]);
        let outcome = pin.switch(&state, tab, &args).await.unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(run(&["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
        assert_eq!(run(&["rev-parse", "HEAD"]), target);
        assert_eq!(run(&["show", ":a.txt"]), "B-target");
        assert_eq!(std::fs::read(selected.join("a.txt")).unwrap(), b"B-target");
        assert_eq!(snapshot(&active), wrong);
    }
}
