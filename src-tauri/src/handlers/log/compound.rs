//! A compound ref menu action pins the original checkout and the target
//! before offering either operation. Never undo a completed checkout implicitly.
use super::*;

enum Action {
    Update {
        upstream: String,
        before: (update_ref::Tracking, String),
    },
    Rebase,
}

pub(super) struct Review {
    pin: checkout::Target,
    current: String,
    full: String,
    local: String,
    action: Action,
}

fn changed() -> RpcError {
    invalid("The selected branch, checkout or tracking target changed. Refresh the branch list.")
}

impl Review {
    pub(super) async fn capture(
        state: &AppState,
        args: &Value,
        tab: Option<&str>,
    ) -> Result<Self, RpcError> {
        let (pin, full) = checkout::capture_ref(state, args, tab).await?;
        let root = Path::new(&pin.root);
        let current = str_field(args, "currentBranch").ok_or_else(changed)?;
        let local = if let Some(name) = full.strip_prefix("refs/heads/") {
            name
        } else {
            checkout::tracking_branch(state, root, &full).await?.1
        }
        .to_owned();
        if local == current {
            return Err(changed());
        }
        let action = match command_id(args["id"].as_str().ok_or_else(changed)?) {
            "checkoutAndUpdate" if args["type"] == "local" => {
                let upstream = str_field(args, "arg").ok_or_else(changed)?;
                let before = update_ref::tracking(state, root, &full, &pin.hash, &upstream).await?;
                Action::Update { upstream, before }
            }
            "checkoutAndRebase" if args["arg"].is_null() => Action::Rebase,
            _ => return Err(changed()),
        };
        let review = Self {
            pin,
            current,
            full,
            local,
            action,
        };
        review.verify(state).await?;
        Ok(review)
    }

    async fn verify(&self, state: &AppState) -> Result<(), RpcError> {
        let root = Path::new(&self.pin.root);
        if let Action::Update { upstream, before } = &self.action {
            // git merge --ff-only can still inherit --squash from the
            // branch. Do not stage an unrequested tree after checkout.
            if engine::get_config(
                &state.executor,
                root,
                &format!("branch.{}.mergeOptions", self.local),
            )
            .await
            .is_some_and(|value| !value.trim().is_empty())
            {
                return Err(invalid(
                    "Review this branch's custom merge options before updating.",
                ));
            }
            if &update_ref::tracking(state, root, &self.full, &self.pin.hash, upstream).await?
                != before
            {
                return Err(changed());
            }
        } else {
            let refs = engine::list_refs(&state.executor, root, &Default::default()).await?;
            if !refs
                .iter()
                .any(|r| r.full_name == self.full && r.hash == self.pin.hash)
            {
                return Err(changed());
            }
            if self.full.starts_with("refs/remotes/") {
                let (remote, local) = checkout::tracking_branch(state, root, &self.full).await?;
                if local != self.local {
                    return Err(changed());
                }
                if let Some(row) = refs
                    .iter()
                    .find(|r| r.full_name == format!("refs/heads/{local}"))
                {
                    if row.hash != self.pin.hash
                        || !checkout::tracking_matches(state, root, remote, local, &self.full)
                            .await?
                    {
                        return Err(changed());
                    }
                }
            }
        }
        Ok(())
    }

    fn verb(&self) -> &'static str {
        match self.action {
            Action::Rebase => "Checkout and Rebase",
            Action::Update { .. } => "Checkout and Update",
        }
    }

    pub(super) fn props(&self) -> Value {
        let mut details = format!(
            "Repository: {}\nCurrent: refs/heads/{} ({})\nSelected: {} ({})\nCheckout: refs/heads/{}",
            self.pin.root, self.current, self.pin.head, self.full, self.pin.hash, self.local
        );
        let message = match &self.action {
            Action::Rebase => "Check out the selected branch (creating a tracking branch if needed), then rebase it onto the current commit?",
            Action::Update { before, .. } => {
                details.push_str(&format!("\nFetch: {} (last seen: {})", before.0.destination, before.1));
                "Check out the selected branch, then fetch only its upstream and fast-forward? No automatic stash or merge."
            }
        };
        let message = format!(
            "{message} Requires a clean working tree, including untracked and ignored files. If the second step fails, checkout is not undone."
        );
        dialog::confirm_props(
            self.verb(),
            &message,
            &[("Cancel", true), (self.verb(), false)],
            Some(&details),
        )
    }

    pub(super) async fn finish(
        mut self,
        state: &AppState,
        tab: Option<&str>,
        choice: Option<&Value>,
    ) -> Result<Option<OperationOutcome>, RpcError> {
        if choice.and_then(dialog::chosen_button).as_deref() != Some(self.verb()) {
            return Ok(None);
        }
        let guard = state.commit.lock().await;
        self.pin.verify_ref(state, tab).await?;
        self.pin.require_clean_rewrite(state, self.verb()).await?;
        self.verify(state).await?;
        let checkout = self.pin.switch_locked(state, Some(&self.full)).await.map_err(|e| {
            invalid(format!("Checkout could not be completed or verified. No second operation was attempted. {}", e.message))
        })?;
        if !checkout.is_success() {
            return Err(invalid(format!(
                "Checkout did not complete. No second action was attempted: {}",
                checkout.output()
            )));
        }
        let origin = self.pin.head.clone();
        let selected_root = self.pin.root.clone();
        self.pin.expect_checked_out(&self.local);
        let result = async {
            self.pin.verify_ref(state, tab).await?;
            let root = Path::new(&self.pin.root);
            let exec = &state.executor;
            match self.action {
                Action::Rebase => {
                    self.pin.require_clean_rewrite(state, "Rebase").await?;
                    let refs = engine::list_refs(exec, root, &Default::default()).await?;
                    if !refs.iter().any(|r| {
                        r.full_name == format!("refs/heads/{}", self.current) && r.hash == origin
                    }) || !refs
                        .iter()
                        .any(|r| r.full_name == self.full && r.hash == self.pin.hash)
                    {
                        return Err(changed());
                    }
                    self.pin.verify_ref(state, tab).await?;
                    let result = engine::run_conflict_aware(
                        exec,
                        root,
                        &[
                            "-c",
                            "rerere.enabled=false",
                            "rebase",
                            "--no-update-refs",
                            "--no-autostash",
                            "--no-fork-point",
                            "--no-rebase-merges",
                            &origin,
                        ],
                        &RunOptions::default(),
                    )
                    .await?;
                    crate::handlers::ops::require_outcome_ok(&result)?;
                    Ok(result)
                }
                Action::Update {
                    upstream,
                    mut before,
                } => {
                    before.0.current = true;
                    if update_ref::tracking(state, root, &self.full, &self.pin.hash, &upstream)
                        .await?
                        != before
                    {
                        return Err(changed());
                    }
                    drop(guard);
                    let output = update_ref::fetch_and_apply(
                        state, self.pin, self.full, upstream, before.0, tab,
                    )
                    .await?;
                    Ok(OperationOutcome::Success { output })
                }
            }
        }
        .await;
        result.map(Some).map_err(|e: RpcError| {
            invalid(format!(
                "Checked out '{}' in {selected_root}, but the second step did not complete. Inspect the current branch and working tree. {}",
                self.local, e.message
            ))
        })
    }
}

pub(super) async fn run(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let review = Review::capture(state, args, tab).await?;
    let root = review.pin.root.clone();
    let title = format!("{}: {} ({root})", review.verb(), review.local);
    let choice = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
    let result = review.finish(state, tab, choice.as_ref()).await;
    if !matches!(result, Ok(None)) {
        crate::handlers::ops::after_dialog_operation(app, state, &root).await;
    }
    let Some(outcome) = result? else {
        return Ok(Value::Null);
    };
    match &outcome {
        OperationOutcome::Conflicts { .. } => {
            dialog::start_conflicts_dialog(app, state, &root).await?;
        }
        OperationOutcome::Success { output } => {
            events::emit_info_toast(app, &title, output.clone())
        }
        _ => {
            return Err(invalid(format!(
                "Checkout completed, but the operation stopped: {}",
                outcome.output()
            )))
        }
    }
    Ok(outcome_json(&outcome))
}
