//! `CommitService` — the host of the Commit tool window (port of the
//! non-UI half of `src/features/commit/view.ts`): builds the complete
//! `CommitViewState`, manages the commit message draft & history and the
//! Commit / Changelists / Shelf / Stash / Patch operations of the
//! `commit` RPC scope (p2-commit-web-summary.md §2.1).
//!
//! Confirmation dialogs of the reference (rollback / delete / shelve …)
//! stay in the host layer; the service exposes the underlying operations
//! without prompting.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rebased_types::{
    Change, ChangeStatus, CommitIdentity, CommitOptionsState, CommitRepoInfo, CommitViewSettings,
    CommitViewState, DoubleClickAction, OngoingOperation, ShelfInfo, StashInfo,
};
use serde_json::Value;

use crate::commit::change_key_of;
use crate::commit::changelists::{ChangeLists, DEFAULT_CHANGELIST_NAME};
use crate::commit::git_ops::{self, AmendCandidate, CommitOptions, Side};
use crate::commit::patch::{self, CreatePatchOptions};
use crate::commit::shelf::{import_patch_files, Shelf, ShelfApplyOutcome};
use crate::commit::stash::{self, StashApplyOutcome, StashFile, StashPushOptions};
use crate::error::CoreError;
use crate::exec::GitExecutor;
use crate::repo::{Repository, RepositoryManager};
use crate::store::Store;

mod rollback;
pub use rollback::RollbackSnapshot;

const SETTINGS_KV_KEY: &str = "commit.settings";
const OPTIONS_KV_KEY: &str = "commit.options";
const HISTORY_KV_KEY: &str = "commit.messageHistory";
const DRAFT_KV_KEY: &str = "commit.draft";
/// Upper bound of remembered commit messages.
const HISTORY_LIMIT: usize = 25;

/// Result of the `commit` RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOutcome {
    pub ok: bool,
    pub error: Option<String>,
    pub committed_roots: Vec<String>,
    pub push_targets: Vec<CommitPushTarget>,
    /// The commit was rejected by a Git hook (`--no-verify` would skip it).
    pub hook_failed: bool,
    pub retry_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPushTarget {
    pub root: String,
    pub branch: String,
    pub head: String,
}

impl CommitOutcome {
    fn err(message: impl Into<String>) -> CommitOutcome {
        CommitOutcome {
            ok: false,
            error: Some(message.into()),
            committed_roots: Vec::new(),
            push_targets: Vec::new(),
            hook_failed: false,
            retry_token: None,
        }
    }
}

/// Whether a `git config` boolean is true (`true` / `yes` / `on` / `1`).
pub fn config_bool(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1"
    )
}

/// Result of `unshelve_all`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnshelveResult {
    pub ok: bool,
    pub conflicts: Vec<String>,
}

/// Groups changes by repository root, first-seen order.
fn group_by_root(changes: &[Change]) -> Vec<(String, Vec<Change>)> {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Vec<Change>> = HashMap::new();
    for c in changes {
        let entry = map.entry(c.root.clone()).or_insert_with(|| {
            order.push(c.root.clone());
            Vec::new()
        });
        entry.push(c.clone());
    }
    order
        .into_iter()
        .map(|root| {
            let list = map.remove(&root).unwrap_or_default();
            (root, list)
        })
        .collect()
}

fn default_view_settings() -> CommitViewSettings {
    CommitViewSettings {
        group_by_directory: false,
        group_by_repository: true,
        show_ignored: false,
        double_click: DoubleClickAction::Diff,
        show_diff_preview: false,
        show_recycled_shelves: false,
    }
}

fn view_settings_from(value: Option<&Value>) -> CommitViewSettings {
    let mut settings = default_view_settings();
    let Some(v) = value else {
        return settings;
    };
    if let Some(b) = v.get("groupByDirectory").and_then(Value::as_bool) {
        settings.group_by_directory = b;
    }
    if let Some(b) = v.get("groupByRepository").and_then(Value::as_bool) {
        settings.group_by_repository = b;
    }
    if let Some(b) = v.get("showIgnored").and_then(Value::as_bool) {
        settings.show_ignored = b;
    }
    if let Some(b) = v.get("showDiffPreview").and_then(Value::as_bool) {
        settings.show_diff_preview = b;
    }
    if let Some(b) = v.get("showRecycledShelves").and_then(Value::as_bool) {
        settings.show_recycled_shelves = b;
    }
    if let Some(d) = v.get("doubleClick").and_then(Value::as_str) {
        settings.double_click = if d == "source" {
            DoubleClickAction::Source
        } else {
            DoubleClickAction::Diff
        };
    }
    settings
}

fn default_options() -> CommitOptionsState {
    CommitOptionsState {
        author: String::new(),
        sign_off: false,
        extra_move_commit: false,
    }
}

fn options_from(value: Option<&Value>) -> CommitOptionsState {
    let mut options = default_options();
    let Some(v) = value else {
        return options;
    };
    if let Some(a) = v.get("author").and_then(Value::as_str) {
        options.author = a.to_string();
    }
    if let Some(b) = v.get("signOff").and_then(Value::as_bool) {
        options.sign_off = b;
    }
    if let Some(b) = v.get("extraMoveCommit").and_then(Value::as_bool) {
        options.extra_move_commit = b;
    }
    options
}

/// Push is only a review intent. The host must not trust a raw noVerify flag.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommitIntent<'a> {
    pub push: bool,
    pub no_verify: bool,
    pub retry_token: Option<&'a str>,
    pub expected_amend_head: Option<&'a str>,
    pub expected_amend_branch: Option<&'a str>,
}

#[derive(PartialEq, Eq)]
struct RetrySnapshot {
    root: String,
    branch: Option<String>,
    head: Option<String>,
    keys: Vec<String>,
    message: String,
    amend: bool,
    amend_hash: Option<String>,
    amend_root: Option<String>,
    options: CommitOptionsState,
    push: bool,
}

struct PendingRetry {
    token: String,
    issued: Instant,
    snapshot: RetrySnapshot,
}

const STALE_RETRY: &str = "Commit details changed. Review and commit again with hooks enabled.";

/// The Commit tool window core.
pub struct CommitService {
    exec: GitExecutor,
    manager: Arc<RepositoryManager>,
    store: Arc<Store>,
    changelists: ChangeLists,
    shelf: Shelf,
    pending_retry: Option<PendingRetry>,
}

impl CommitService {
    /// `shelf_dir` is the injectable shelf storage (production: the app
    /// data dir); `workspace` scopes the changelists KV.
    pub fn new(
        exec: GitExecutor,
        manager: Arc<RepositoryManager>,
        store: Arc<Store>,
        shelf_dir: PathBuf,
        workspace: &str,
    ) -> Result<CommitService, CoreError> {
        let changelists = ChangeLists::new(Arc::clone(&store), workspace);
        let shelf = Shelf::new(shelf_dir)?;
        Ok(CommitService {
            exec,
            manager,
            store,
            changelists,
            shelf,
            pending_retry: None,
        })
    }

    /// The underlying shelf (host UI reads / drives it directly).
    pub fn shelf(&self) -> &Shelf {
        &self.shelf
    }

    pub fn shelf_mut(&mut self) -> &mut Shelf {
        &mut self.shelf
    }

    pub fn changelists(&self) -> &ChangeLists {
        &self.changelists
    }

    pub fn changelists_mut(&mut self) -> &mut ChangeLists {
        &mut self.changelists
    }

    // ---- State ----------------------------------------------------------------

    /// The full `CommitViewState` (port of `view.buildState`).
    pub async fn build_state(&mut self) -> Result<CommitViewState, CoreError> {
        let repos = self.manager.repositories();
        let settings = self.settings()?;
        let mut changes: Vec<Change> = Vec::new();
        let mut unversioned: Vec<Change> = Vec::new();
        let mut ignored: Vec<Change> = Vec::new();
        let mut conflicts: Vec<Change> = Vec::new();
        for r in &repos {
            // Include ignored files on the first snapshot after opt-in, including
            // repos opened later. Use the serialized refresh driver so an older
            // watcher pass cannot overwrite the new snapshot. Hiding is local.
            if r.set_show_ignored(settings.show_ignored) && settings.show_ignored {
                r.refresh().await?;
            }
            let snap = r.status();
            changes.extend(snap.changes.iter().cloned());
            unversioned.extend(snap.unversioned.iter().cloned());
            ignored.extend(snap.ignored.iter().cloned());
            conflicts.extend(snap.conflicts.iter().cloned());
        }
        // Conflicted files stay outside the changelists (they are shown
        // in their own tree section).
        let non_conflict: Vec<Change> = changes
            .iter()
            .filter(|c| c.status != ChangeStatus::Unmerged)
            .cloned()
            .collect();
        let changelists = self.changelists.sync(&non_conflict, &unversioned)?;
        let stashes: Vec<StashInfo> = repos
            .iter()
            .flat_map(|r| {
                let root = r.root().to_string_lossy().into_owned();
                let name = r.name().to_string();
                r.stashes()
                    .into_iter()
                    .map(move |s| StashInfo {
                        index: s.index,
                        ref_name: s.ref_name,
                        hash: s.hash,
                        message: s.message,
                        branch: s.branch,
                        date: s.date,
                        root: root.clone(),
                        repo_name: name.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        Ok(CommitViewState {
            repos: repos.iter().map(|r| self.repo_info(r)).collect(),
            changelists,
            unversioned,
            ignored: if settings.show_ignored {
                ignored
            } else {
                Vec::new()
            },
            conflicts,
            included: self.changelists.get_included(),
            settings,
            options: self.options()?,
            shelves: self.shelf.list(),
            stashes,
            message_history: self.message_history()?,
            loading: false,
        })
    }

    /// One repository's summary row (port of `view.repoInfo`).
    fn repo_info(&self, repo: &Repository) -> CommitRepoInfo {
        let info = repo.info();
        let read = |rel: &str| {
            std::fs::read_to_string(repo.git_dir().join(rel))
                .ok()
                .map(|s| s.trim().to_string())
        };
        let (onto, rebase_abort_token) = super::rebase::snapshot(repo, &info).unzip();
        let target = match info.operation {
            OngoingOperation::Rebase => onto,
            OngoingOperation::Merge => read("MERGE_MSG")
                .and_then(|msg| merge_msg_branch(&msg))
                .or_else(|| read("MERGE_HEAD")),
            OngoingOperation::CherryPick => read("CHERRY_PICK_HEAD"),
            OngoingOperation::Revert => read("REVERT_HEAD"),
            _ => None,
        };
        CommitRepoInfo {
            root: info.root,
            name: info.name,
            branch: info.branch,
            head_hash: info.head_hash,
            operation: info.operation,
            rebase_head_name: info.rebase_head_name,
            operation_target: target.map(|t| t.chars().take(8).collect()),
            rebase_abort_token,
        }
    }

    /// Commit and Log share the same step check. The host holds its CommitService
    /// lock through validation and Git, not while the user reviews the banner.
    pub async fn banner_operation(
        &self,
        action: &str,
        root: &str,
        expected: OngoingOperation,
        token: Option<&str>,
    ) -> Result<Option<crate::ops::engine::OperationOutcome>, CoreError> {
        use crate::ops::engine;
        let stale = || {
            CoreError::Invalid(
                "The operation changed or cannot be verified. Refresh and confirm again.".into(),
            )
        };
        let repo = self
            .manager
            .get(root)
            .filter(|r| r.root().to_str() == Some(root))
            .ok_or_else(stale)?;
        let paths = self
            .exec
            .run(
                Some(repo.root()),
                &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
            )
            .await?;
        let current = paths.stdout_utf8();
        let mut lines = current.lines();
        if lines.next() != Some(root)
            || lines.next() != repo.git_dir().to_str()
            || lines.next().is_some()
            || !self
                .manager
                .get(root)
                .is_some_and(|r| Arc::ptr_eq(&repo, &r))
            || expected == OngoingOperation::None
            || repo.detect_operation() != expected
        {
            return Err(stale());
        }
        if expected == OngoingOperation::Rebase {
            let (_, live) = super::rebase::snapshot(&repo, &repo.info()).ok_or_else(stale)?;
            if token != Some(live.as_str()) {
                return Err(stale());
            }
        } else if token.is_some() {
            return Err(stale());
        }
        // This is not an atomic lock against a concurrent external Git process.
        repo.batch(async {
            let root = repo.root();
            match action {
                "continue" => engine::continue_operation_for(&self.exec, root, expected)
                    .await
                    .map(Some),
                "skip" => engine::skip_commit_for(&self.exec, root, expected)
                    .await
                    .map(Some),
                "abort" => {
                    let args = if expected == OngoingOperation::Bisect {
                        ["bisect", "reset"]
                    } else {
                        [engine::operation_word(expected), "--abort"]
                    };
                    self.exec.run(Some(root), &args).await?;
                    Ok(None)
                }
                _ => Err(CoreError::Invalid("Unknown banner action".into())),
            }
        })
        .await
    }

    /// `ready`: the initial state plus the persisted message draft.
    pub async fn ready(&mut self) -> Result<(CommitViewState, String), CoreError> {
        let state = self.build_state().await?;
        Ok((state, self.draft()?))
    }

    /// Refreshes every open repository (the `refresh` RPC).
    pub async fn refresh(&self) -> Result<(), CoreError> {
        for repo in self.manager.repositories() {
            repo.refresh().await?;
        }
        Ok(())
    }

    /// The changes behind the given keys, from the (cached) repository
    /// statuses. Unchanged tracked files are not listed by git status —
    /// callers that need them (`remove_from_vcs`) build them from the key.
    fn changes_for_keys(&self, keys: &[String]) -> Vec<Change> {
        let mut map: HashMap<String, Change> = HashMap::new();
        for repo in self.manager.repositories() {
            let snap = repo.status();
            for c in snap
                .changes
                .iter()
                .chain(snap.unversioned.iter())
                .chain(snap.ignored.iter())
            {
                map.insert(change_key_of(c), c.clone());
            }
        }
        keys.iter().filter_map(|k| map.get(k).cloned()).collect()
    }

    // ---- Included set / draft / history --------------------------------------

    /// `setIncluded`.
    pub fn set_included(&mut self, keys: &[String], value: bool) -> Result<(), CoreError> {
        self.changelists.set_included(keys, value)
    }

    /// `setIncludedExactly` ("Commit File…").
    pub fn set_included_exactly(&mut self, keys: &[String]) -> Result<(), CoreError> {
        self.changelists.set_included_exactly(keys)
    }

    /// `saveDraft`: persists the commit message draft (SQLite KV).
    pub fn save_draft(&self, message: &str) -> Result<(), CoreError> {
        self.store
            .set_kv(DRAFT_KV_KEY, Value::String(message.to_string()))
    }

    /// The persisted message draft (empty when never saved).
    pub fn draft(&self) -> Result<String, CoreError> {
        Ok(self
            .store
            .get_kv(DRAFT_KV_KEY)?
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default())
    }

    /// `setSettings`: persist the settings; the next view snapshot applies
    /// `showIgnored` to each open repository before reading its status.
    pub fn set_settings(&mut self, settings: &CommitViewSettings) -> Result<(), CoreError> {
        self.store.set_kv(
            SETTINGS_KV_KEY,
            serde_json::to_value(settings)
                .map_err(|e| CoreError::Other(format!("settings not serializable: {e}")))?,
        )
    }

    /// The view settings (per-field merge over the defaults).
    pub fn settings(&self) -> Result<CommitViewSettings, CoreError> {
        Ok(view_settings_from(
            self.store.get_kv(SETTINGS_KV_KEY)?.as_ref(),
        ))
    }

    /// `setOptions`: persists the Commit options.
    pub fn set_options(&mut self, options: &CommitOptionsState) -> Result<(), CoreError> {
        self.store.set_kv(
            OPTIONS_KV_KEY,
            serde_json::to_value(options)
                .map_err(|e| CoreError::Other(format!("options not serializable: {e}")))?,
        )
    }

    pub fn options(&self) -> Result<CommitOptionsState, CoreError> {
        Ok(options_from(self.store.get_kv(OPTIONS_KV_KEY)?.as_ref()))
    }

    /// The remembered commit messages, newest first.
    pub fn message_history(&self) -> Result<Vec<String>, CoreError> {
        Ok(self
            .store
            .get_kv(HISTORY_KV_KEY)?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }

    /// Adds a message to the history (deduplicated, capped).
    pub fn remember_message(&self, message: &str) -> Result<(), CoreError> {
        let mut list: Vec<String> = self
            .message_history()?
            .into_iter()
            .filter(|m| m != message)
            .collect();
        list.insert(0, message.to_string());
        list.truncate(HISTORY_LIMIT);
        let value = serde_json::to_value(list)
            .map_err(|e| CoreError::Other(format!("history not serializable: {e}")))?;
        self.store.set_kv(HISTORY_KV_KEY, value)
    }

    // ---- Commit -----------------------------------------------------------------

    /// `commit` — dialog-confirmed conflicts refuse to commit; the host
    /// re-invokes [`CommitService::commit_with`] with `allow_conflicts`
    /// when the user picks "Commit Anyway".
    pub async fn commit(
        &mut self,
        message: &str,
        amend: bool,
        amend_hash: Option<&str>,
        keys: &[String],
    ) -> Result<CommitOutcome, CoreError> {
        self.commit_with(message, amend, amend_hash, keys, false)
            .await
    }

    /// `commit` with an explicit conflicts policy (port of `view.commit`
    /// without the dialogs). `push` stays a separate host concern.
    pub async fn commit_with(
        &mut self,
        message: &str,
        amend: bool,
        amend_hash: Option<&str>,
        keys: &[String],
        allow_conflicts: bool,
    ) -> Result<CommitOutcome, CoreError> {
        self.commit_with_target(
            message,
            amend,
            amend_hash,
            None,
            keys,
            allow_conflicts,
            CommitIntent::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_with_target(
        &mut self,
        message: &str,
        amend: bool,
        amend_hash: Option<&str>,
        amend_root: Option<&str>,
        keys: &[String],
        allow_conflicts: bool,
        intent: CommitIntent<'_>,
    ) -> Result<CommitOutcome, CoreError> {
        // A new attempt (even if malformed) consumes the only outstanding offer.
        let retry = self.pending_retry.take();
        if intent.no_verify != intent.retry_token.is_some() {
            return Ok(CommitOutcome::err(STALE_RETRY));
        }
        let submitted_message = message;
        let message = message.trim_end();
        // A fresh status snapshot is the basis of the whole operation.
        for repo in self.manager.repositories() {
            repo.refresh_checked().await?;
        }
        let included = self.changes_for_keys(keys);
        if message.trim().is_empty() && included.is_empty() && !amend {
            return Ok(CommitOutcome::err(
                "Select files to commit and specify commit message",
            ));
        }
        if included.is_empty() && !amend {
            return Ok(CommitOutcome::err("Select files to commit"));
        }
        if message.trim().is_empty() {
            return Ok(CommitOutcome::err("Specify commit message"));
        }
        if !allow_conflicts {
            let conflicted = included
                .iter()
                .filter(|c| c.status == ChangeStatus::Unmerged)
                .count();
            if conflicted > 0 {
                return Ok(CommitOutcome::err(format!(
                    "{conflicted} file(s) have unresolved merge conflicts"
                )));
            }
        }

        let options = self.options()?;
        let opts = CommitOptions {
            amend,
            author: (!options.author.is_empty()).then(|| options.author.clone()),
            sign_off: options.sign_off,
            gpg_sign: false,
            run_hooks: !intent.no_verify,
            extra_move_commit: options.extra_move_commit,
        };
        let mut groups = group_by_root(&included);
        // Capture the tip separately from the target. Never reinterpret an
        // ordinary amend as an autosquash rebase after an external commit.
        let mut historical_target = None;
        if amend {
            let (Some(root), Some(hash), Some(expected)) =
                (amend_root, amend_hash, intent.expected_amend_head)
            else {
                return Ok(CommitOutcome::err(if intent.no_verify {
                    STALE_RETRY
                } else {
                    "Select one repository and choose the commit to amend again."
                }));
            };
            let Some(repo) = self.manager.get(root) else {
                return Ok(CommitOutcome::err("Amend repository is no longer open."));
            };
            if included.len() != keys.len() || groups.iter().any(|(selected, _)| selected != root) {
                return Ok(CommitOutcome::err(
                    "Amend target does not match the selected repository",
                ));
            }
            let info = repo.info();
            if info.head_hash.as_deref() != Some(expected)
                || info.branch.as_deref() != intent.expected_amend_branch
                || info.operation != OngoingOperation::None
            {
                return Ok(CommitOutcome::err(
                    "Repository changed. Choose the commit to amend again.",
                ));
            }
            if hash != expected {
                if intent.push {
                    return Ok(CommitOutcome::err("Amending an older commit and pushing in one step is unavailable. Amend first, then review Push separately."));
                }
                let candidates = git_ops::amend_candidates(&self.exec, &repo).await?;
                if candidates.first().map(|c| c.hash.as_str()) != Some(expected)
                    || !candidates.iter().skip(1).any(|c| c.hash == hash)
                {
                    return Ok(CommitOutcome::err(
                        "This commit cannot be amended safely. Choose another commit.",
                    ));
                }
                historical_target = Some(hash);
            }
            if groups.is_empty() {
                groups.push((root.to_string(), Vec::new()));
            }
        }
        // Bind retries to one exact, fully resolved root at its freshly read HEAD.
        // A merge can commit the entire index; never carry a bypass into that mode.
        let snapshot = match groups.as_slice() {
            [(root, changes)] if changes.len() == keys.len() && !allow_conflicts => {
                self.manager.get(root).and_then(|repo| {
                    let info = repo.info();
                    (info.operation == OngoingOperation::None
                        && (info.branch.is_some() || info.head_hash.is_some())
                        && amend_hash.is_none_or(|hash| info.head_hash.as_deref() == Some(hash)))
                    .then(|| RetrySnapshot {
                        root: root.clone(),
                        branch: info.branch,
                        head: info.head_hash,
                        keys: keys.to_vec(),
                        message: submitted_message.to_string(),
                        amend,
                        amend_hash: amend_hash.map(str::to_owned),
                        amend_root: amend_root.map(str::to_owned),
                        options,
                        push: intent.push,
                    })
                })
            }
            _ => None,
        };
        if intent.no_verify
            && !retry.is_some_and(|r| {
                intent.retry_token == Some(r.token.as_str())
                    && r.issued.elapsed() < Duration::from_secs(300)
                    && snapshot.as_ref() == Some(&r.snapshot)
            })
        {
            return Ok(CommitOutcome::err(STALE_RETRY));
        }
        let run_hooks = opts.run_hooks;
        // Repositories whose commit already landed: a later failure must not
        // silently look like "nothing was committed" (the view would then
        // show the committed files as still pending).
        let mut succeeded: Vec<String> = Vec::new();
        let mut push_targets = Vec::new();
        for (root, list) in groups {
            let Some(repo) = self.manager.get(&root) else {
                continue;
            };
            let exec = self.exec.clone();
            let original_branch = repo.info().branch;
            let message = message.to_string();
            let opts = opts.clone();
            let repo_in_batch = Arc::clone(&repo);
            let result = repo
                .batch(async move {
                    if let Some(hash) = historical_target {
                        git_ops::amend_specific_commit(
                            &exec,
                            &repo_in_batch,
                            hash,
                            &list,
                            &message,
                            &opts,
                        )
                        .await
                        .map(|_| None)
                    } else {
                        git_ops::commit_changes(&exec, &repo_in_batch, &list, &message, &opts).await
                    }
                })
                .await;
            let committed_oid = result.as_ref().ok().cloned().flatten();
            if let Err(e) = result {
                let message = e.to_string();
                // Only a real hook run can produce a hook failure.
                let hook_failed = run_hooks && git_ops::is_hook_failure(Path::new(&root), &message);
                if matches!(e, CoreError::MovementCommitted { .. }) {
                    let _ = self.refresh().await;
                    let prior = if succeeded.is_empty() {
                        String::new()
                    } else {
                        format!("Committed {}; ", succeeded.join(", "))
                    };
                    succeeded.push(root.clone());
                    return Ok(CommitOutcome {
                        ok: false,
                        error: Some(format!("{prior}{root}: {message}")),
                        committed_roots: succeeded,
                        push_targets,
                        hook_failed,
                        retry_token: None,
                    });
                }
                if succeeded.is_empty() {
                    // An earlier movement commit may have landed before a later
                    // hook failed. Never offer a second commit on a changed HEAD.
                    let retry_token = if hook_failed && repo.refresh_checked().await.is_ok() {
                        let live = repo.info();
                        snapshot
                            .filter(|s| {
                                s.head == live.head_hash
                                    && s.branch == live.branch
                                    && live.operation == OngoingOperation::None
                            })
                            .map(|snapshot| {
                                let issued = Instant::now();
                                let token = format!("{:016x}", RandomState::new().hash_one(issued));
                                self.pending_retry = Some(PendingRetry {
                                    token: token.clone(),
                                    issued,
                                    snapshot,
                                });
                                token
                            })
                    } else {
                        None
                    };
                    return Ok(CommitOutcome {
                        ok: false,
                        error: Some(message),
                        committed_roots: Vec::new(),
                        push_targets: Vec::new(),
                        hook_failed,
                        retry_token,
                    });
                }
                // Partial success: refresh so the status reflects the commits
                // that landed, and say exactly what happened — the draft must
                // not look like a clean "nothing was committed" retry.
                let _ = self.refresh().await;
                let done = succeeded.join(", ");
                let failed_name = self
                    .manager
                    .get(&root)
                    .map(|r| r.summary().name)
                    .unwrap_or_else(|| root.clone());
                return Ok(CommitOutcome {
                    ok: false,
                    error: Some(format!("Committed {done}; {failed_name} failed: {message}")),
                    committed_roots: succeeded,
                    push_targets,
                    hook_failed,
                    retry_token: None,
                });
            }
            if repo.refresh_checked().await.is_ok() {
                let info = repo.info();
                if info.branch == original_branch && info.head_hash == committed_oid {
                    if let (Some(branch), Some(head)) = (info.branch, committed_oid) {
                        push_targets.push(CommitPushTarget {
                            root: root.clone(),
                            branch,
                            head,
                        });
                    }
                }
            }
            succeeded.push(root);
        }
        self.remember_message(message)?;
        self.save_draft("")?;
        Ok(CommitOutcome {
            ok: true,
            error: None,
            committed_roots: succeeded,
            push_targets,
            hook_failed: false,
            retry_token: None,
        })
    }

    /// `identity` — the `user.name <email>` and signing configuration of the
    /// first repository (the values the next commit will use).
    pub async fn identity(&self) -> Result<CommitIdentity, CoreError> {
        self.identity_for_root(None).await
    }

    pub async fn identity_for_root(&self, root: Option<&str>) -> Result<CommitIdentity, CoreError> {
        let repo = match root {
            Some(root) => self.manager.get(root),
            None => self.manager.repositories().into_iter().next(),
        };
        let Some(repo) = repo else {
            return Ok(CommitIdentity {
                name: String::new(),
                email: String::new(),
                signing_enabled: false,
                signing_key: None,
                gpg_format: None,
            });
        };
        let name = repo.get_config("user.name").await?.unwrap_or_default();
        let email = repo.get_config("user.email").await?.unwrap_or_default();
        let signing_enabled = repo
            .get_config("commit.gpgsign")
            .await?
            .is_some_and(|value| config_bool(&value));
        let non_empty = |value: Option<String>| value.filter(|v| !v.is_empty());
        Ok(CommitIdentity {
            name,
            email,
            signing_enabled,
            signing_key: non_empty(repo.get_config("user.signingkey").await?),
            gpg_format: non_empty(repo.get_config("gpg.format").await?),
        })
    }

    /// `defaultAuthor` — `"Name <email>"` of the first repository.
    pub async fn default_author(&self) -> Result<String, CoreError> {
        let repos = self.manager.repositories();
        let Some(repo) = repos.first() else {
            return Ok(String::new());
        };
        let name = repo.get_config("user.name").await?;
        let email = repo.get_config("user.email").await?.unwrap_or_default();
        Ok(match name {
            Some(name) if !name.is_empty() => format!("{name} <{email}>"),
            _ => String::new(),
        })
    }

    /// `amendMessage` — the original message of the amend target.
    pub async fn amend_message(
        &self,
        root: Option<&str>,
        hash: Option<&str>,
    ) -> Result<String, CoreError> {
        let repo = match root {
            Some(root) => self.manager.get(root),
            None => match self.manager.repositories().as_slice() {
                [only] => Some(Arc::clone(only)),
                _ => None,
            },
        }
        .ok_or_else(|| CoreError::Invalid("Select one open repository to amend".into()))?;
        if let Some(hash) = hash {
            if !git_ops::amend_candidates(&self.exec, &repo)
                .await?
                .iter()
                .any(|c| c.hash == hash)
            {
                return Err(CoreError::Invalid(
                    "Amend target is no longer available".into(),
                ));
            }
        }
        git_ops::last_commit_message(&self.exec, &repo, hash).await
    }

    /// Up to ten eligible commits per open repository, starting at its HEAD.
    pub async fn amend_candidates(&self) -> Result<Vec<AmendCandidate>, CoreError> {
        let mut candidates = Vec::new();
        for repo in self.manager.repositories() {
            if repo.info().operation == OngoingOperation::None {
                candidates.extend(git_ops::amend_candidates(&self.exec, &repo).await?);
            }
        }
        Ok(candidates)
    }

    // ---- File-level operations ---------------------------------------------------

    /// `rollback` (the dialog's delete-added choice is a host concern).
    pub async fn rollback(&mut self, keys: &[String], delete_added: bool) -> Result<(), CoreError> {
        let (repo, changes) = self.tracked_selection(keys).await?;
        repo.batch(git_ops::rollback_changes(
            &self.exec,
            &repo,
            &changes,
            delete_added,
        ))
        .await
    }

    /// `deleteFiles` — deletes the files from disk (the host may move them
    /// to the trash instead).
    pub fn delete_files(&mut self, keys: &[String]) -> Result<(), CoreError> {
        for (root, list) in group_by_root(&self.changes_for_keys(keys)) {
            if let Some(repo) = self.manager.get(&root) {
                let paths: Vec<String> = list
                    .iter()
                    .filter(|c| c.status != ChangeStatus::Deleted)
                    .map(|c| c.path.clone())
                    .collect();
                git_ops::delete_files_only(&repo, &paths)?;
            }
        }
        Ok(())
    }

    /// Commit-tree Add is for untracked files, not a general-purpose stage
    /// action. Validate the whole live selection before one non-forced add.
    pub async fn add_to_vcs(&mut self, keys: &[String]) -> Result<(), CoreError> {
        let stale =
            || CoreError::Invalid("The selected files changed. Refresh and try again.".into());
        let (root, _) = keys
            .first()
            .and_then(|key| key.split_once('\0'))
            .ok_or_else(stale)?;
        let repo = self.manager.get(root).ok_or_else(stale)?;
        repo.load_status().await?;
        let status = repo.status();
        let mut available: HashMap<_, _> = status
            .unversioned
            .into_iter()
            .map(|c| (change_key_of(&c), c.path))
            .collect();
        // A staged deletion and a new file at the same name share a tree key.
        for c in status.changes {
            available.remove(&change_key_of(&c));
        }
        let paths = keys
            .iter()
            .map(|key| available.remove(key).ok_or_else(stale))
            .collect::<Result<Vec<_>, _>>()?;
        // Literal pathspecs still descend into directories. Conversely, adding
        // a nested file can silently remove its indexed parent (ls-files -k).
        if !git_ops::require_file_targets(&self.exec, &repo, &paths, false)
            .await?
            .is_empty()
        {
            return Err(stale());
        }
        for chunk in paths.chunks(64) {
            let mut args = vec!["--literal-pathspecs", "ls-files", "--killed", "-z", "--"];
            args.extend(super::arg_refs(chunk));
            if !self
                .exec
                .run(Some(repo.root()), &args)
                .await?
                .stdout
                .is_empty()
            {
                return Err(stale());
            }
        }
        repo.batch(git_ops::add_files(&self.exec, &repo, &paths, false))
            .await
    }

    /// `ignore` — adds the selected files to `.gitignore`.
    pub fn ignore(&mut self, keys: &[String]) -> Result<(), CoreError> {
        for (root, list) in group_by_root(&self.changes_for_keys(keys)) {
            if let Some(repo) = self.manager.get(&root) {
                let paths: Vec<String> = list.iter().map(|c| c.path.clone()).collect();
                git_ops::add_to_gitignore(&repo, &paths)?;
            }
        }
        Ok(())
    }

    /// `removeFromVcs` — unchanged tracked files are built from the key.
    pub async fn remove_from_vcs(&mut self, keys: &[String]) -> Result<(), CoreError> {
        let mut by_root: HashMap<String, Vec<String>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for key in keys {
            let (root, path) = split_key(key);
            // Never hand an escaping / metadata path to `git rm` (a key can be
            // crafted by the webview; `changes_for_keys` only filters, so the
            // path itself is validated here too).
            git_ops::validate_pathspec(&path)?;
            // Unversioned / ignored files have nothing to remove.
            if let Some(change) = self.changes_for_keys(std::slice::from_ref(key)).first() {
                if matches!(
                    change.status,
                    ChangeStatus::Unversioned | ChangeStatus::Ignored
                ) {
                    continue;
                }
            }
            let root_key = root.clone();
            let entry = by_root.entry(root).or_insert_with(|| {
                order.push(root_key);
                Vec::new()
            });
            entry.push(path);
        }
        for root in order {
            if let Some(repo) = self.manager.get(&root) {
                let paths = by_root.remove(&root).unwrap_or_default();
                let exec = self.exec.clone();
                let repo_in_batch = Arc::clone(&repo);
                repo.batch(
                    async move { git_ops::remove_from_vcs(&exec, &repo_in_batch, &paths).await },
                )
                .await?;
            }
        }
        Ok(())
    }

    // ---- Changelists -----------------------------------------------------------

    /// `moveToChangelist`.
    pub fn move_to_changelist(&mut self, keys: &[String], list_id: &str) -> Result<(), CoreError> {
        self.changelists.move_to(keys, list_id)
    }

    /// `newChangelist` — returns the new list's id.
    pub fn new_changelist(
        &mut self,
        name: &str,
        comment: Option<&str>,
        make_active: bool,
        keys: Option<&[String]>,
    ) -> Result<String, CoreError> {
        self.changelists
            .add_with_keys(name, comment, make_active, keys.unwrap_or_default())
    }

    /// `editChangelist`.
    pub fn edit_changelist(
        &mut self,
        id: &str,
        name: &str,
        comment: Option<&str>,
    ) -> Result<(), CoreError> {
        self.changelists.edit(id, name, comment)
    }

    /// `removeChangelist` — its changes move to the active one.
    pub fn remove_changelist(&mut self, id: &str) -> Result<(), CoreError> {
        self.changelists.remove(id)
    }

    /// `setActiveChangelist`.
    pub fn set_active_changelist(&mut self, id: &str) -> Result<(), CoreError> {
        self.changelists.set_active(id)
    }

    // ---- Conflicts ----------------------------------------------------------------

    // Context actions belong to one explicit repository. Re-read the live status:
    // checkout --ours/--theirs on a resolved path would overwrite newer local edits.
    async fn tracked_selection(
        &self,
        keys: &[String],
    ) -> Result<(Arc<Repository>, Vec<Change>), CoreError> {
        let stale =
            || CoreError::Invalid("The selected files changed. Refresh and try again.".into());
        let (root, _) = keys
            .first()
            .and_then(|key| key.split_once('\0'))
            .ok_or_else(stale)?;
        let repo = self.manager.get(root).ok_or_else(stale)?;
        repo.load_status().await?;
        let mut changes: HashMap<_, _> = repo
            .status()
            .changes
            .into_iter()
            .map(|c| (change_key_of(&c), c))
            .collect();
        let selected = keys
            .iter()
            .map(|key| changes.remove(key).ok_or_else(stale))
            .collect::<Result<_, _>>()?;
        Ok((repo, selected))
    }

    /// `acceptYours` / `acceptTheirs` (the side flips during a rebase,
    /// where git's "ours" is the branch rebased onto).
    pub async fn accept(&mut self, keys: &[String], yours: bool) -> Result<(), CoreError> {
        let (repo, conflicts) = self.tracked_selection(keys).await?;
        if conflicts.iter().any(|c| c.status != ChangeStatus::Unmerged) {
            return Err(CoreError::Invalid(
                "A selected file is no longer in conflict. Refresh and try again.".into(),
            ));
        }
        let reversed = repo.detect_operation() == OngoingOperation::Rebase;
        let side = if yours != reversed {
            Side::Ours
        } else {
            Side::Theirs
        };
        repo.batch(git_ops::accept_side(&self.exec, &repo, &conflicts, side))
            .await
    }

    /// Only an explicit internal `None` may revert all resolved files. A
    /// menu invocation must validate the entire selection before checkout.
    pub async fn revert_resolved(&mut self, keys: Option<&[String]>) -> Result<usize, CoreError> {
        if let Some(keys) = keys {
            let (repo, selected) = self.tracked_selection(keys).await?;
            let undo = git_ops::revertable_resolved_files(&self.exec, &repo).await;
            if repo.detect_operation() == OngoingOperation::None
                || selected.iter().any(|c| {
                    c.status == ChangeStatus::Unmerged
                        || c.work_tree.as_deref() != Some(".")
                        || !undo.contains(&c.path)
                })
            {
                return Err(CoreError::Invalid(
                    "Select resolved files without unstaged edits in the current operation.".into(),
                ));
            }
            let paths = selected.into_iter().map(|c| c.path).collect();
            return self.restore_conflicts(&repo, paths).await;
        }
        let mut done = 0;
        for repo in self.manager.repositories() {
            if repo.info().operation != OngoingOperation::None {
                let paths = git_ops::revertable_resolved_files(&self.exec, &repo).await;
                done += self.restore_conflicts(&repo, paths).await?;
            }
        }
        Ok(done)
    }

    async fn restore_conflicts(
        &self,
        repo: &Repository,
        paths: Vec<String>,
    ) -> Result<usize, CoreError> {
        let count = paths.len();
        if count > 0 {
            git_ops::require_file_targets(&self.exec, repo, &paths, false).await?;
            let mut args = vec![
                "--literal-pathspecs".into(),
                "checkout".into(),
                "-m".into(),
                "--".into(),
            ];
            args.extend(paths);
            repo.batch(
                self.exec
                    .run(Some(repo.root()), &crate::commit::arg_refs(&args)),
            )
            .await?;
        }
        Ok(count)
    }

    // ---- Patch -----------------------------------------------------------------

    /// `createPatch` / `copyPatch` — the patch text of the selected local
    /// changes (reverse or re-rooted at the host's request).
    pub async fn create_patch(
        &mut self,
        keys: &[String],
        reverse: bool,
        base_path: Option<&Path>,
    ) -> Result<String, CoreError> {
        self.refresh().await?;
        let changes = self.changes_for_keys(keys);
        self.render_local_patch(&changes, reverse, base_path, false)
            .await
    }

    /// Render the exact selections already resolved by the Create Patch dialog.
    pub async fn create_confirmed_patch(
        &self,
        changes: &[Change],
        reverse: bool,
        base_path: Option<&Path>,
    ) -> Result<String, CoreError> {
        for (root, list) in group_by_root(changes) {
            let repo = self.manager.get(&root).ok_or_else(|| {
                CoreError::NotFound("The selected repository is no longer open".into())
            })?;
            let head = git_ops::has_head(&self.exec, &repo).await?;
            git_ops::require_file_targets(
                &self.exec,
                &repo,
                &crate::commit::change_paths(&list),
                head,
            )
            .await?;
            git_ops::require_unoccupied_rollback_sources(&repo, &list)?;
        }
        self.render_local_patch(changes, reverse, base_path, true)
            .await
    }

    async fn render_local_patch(
        &self,
        changes: &[Change],
        reverse: bool,
        base_path: Option<&Path>,
        verify_rebased_headers: bool,
    ) -> Result<String, CoreError> {
        let mut text = String::new();
        for (root, list) in group_by_root(changes) {
            let Some(repo) = self.manager.get(&root) else {
                continue;
            };
            let patch = patch::create_patch_from_changes(
                &self.exec,
                &repo,
                &list,
                &CreatePatchOptions {
                    reverse,
                    ..CreatePatchOptions::default()
                },
            )
            .await?
            .patch;
            let base = base_path.unwrap_or(repo.root());
            if verify_rebased_headers {
                text.push_str(&patch::rebase_confirmed_patch_paths(
                    &patch,
                    repo.root(),
                    base,
                )?);
            } else {
                text.push_str(&patch::rebase_patch_paths(&patch, repo.root(), base));
            }
        }
        Ok(text)
    }

    /// Create Patch from commits (log / file history).
    pub async fn create_patch_from_commits(
        &self,
        root: &str,
        hashes: &[String],
        only: Option<&[String]>,
        reverse: bool,
    ) -> Result<patch::CommitsPatch, CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        patch::create_patch_from_commits(&self.exec, &repo, hashes, only, reverse).await
    }

    // ---- Shelf -------------------------------------------------------------------

    /// Shelves the given changes (dialog-free core of `shelve`).
    pub async fn shelve_changes(
        &mut self,
        changes: &[Change],
        name: &str,
        rollback: bool,
    ) -> Result<Vec<ShelfInfo>, CoreError> {
        self.refresh().await?;
        let mut targets = Vec::new();
        for (root, list) in group_by_root(changes) {
            let repo = self.manager.get(&root).ok_or_else(|| {
                CoreError::NotFound(format!("Repository {root} is not available"))
            })?;
            targets.push((repo, list));
        }
        let mut prepared = Vec::new();
        for (repo, list) in &targets {
            prepared.push(Shelf::prepare(&self.exec, repo, list, rollback).await?);
        }
        let mut created = Vec::new();
        for shelf in prepared {
            created.push(self.shelf.store_prepared(&self.exec, shelf, name).await?);
        }
        Ok(created)
    }

    /// `shelveSilently` — shelves exactly the selected changes under the
    /// name of their changelist, in one explicit source repository.
    pub async fn shelve_silently(
        &mut self,
        keys: &[String],
    ) -> Result<Option<Vec<ShelfInfo>>, CoreError> {
        if keys.is_empty() {
            return Ok(None);
        }
        let stale = || {
            CoreError::Invalid(
                "The selected changes are no longer available. Refresh and select them again."
                    .into(),
            )
        };
        let mut source = None;
        let mut unique_keys = std::collections::HashSet::new();
        for key in keys {
            if !unique_keys.insert(key) {
                return Err(CoreError::Invalid(
                    "The same file was selected more than once. Select it only once and try again."
                        .into(),
                ));
            }
            let (root, _) = key
                .split_once('\0')
                .filter(|(root, path)| !root.is_empty() && !path.is_empty())
                .ok_or_else(stale)?;
            if source.is_some_and(|source| source != root) {
                return Err(CoreError::Invalid(
                    "Select changes from one repository to shelve silently.".into(),
                ));
            }
            source = Some(root);
        }
        let repo = self
            .manager
            .get(source.ok_or_else(stale)?)
            .ok_or_else(stale)?;
        repo.refresh_checked().await?;
        let changes = self.changes_for_keys(keys);
        if changes.len() != keys.len() {
            return Err(stale());
        }
        let list_id = self.changelists.list_of(&change_key_of(&changes[0]));
        let name = self
            .changelists
            .name_of(&list_id)
            .unwrap_or_else(|| DEFAULT_CHANGELIST_NAME.to_string());
        Ok(Some(self.shelve_changes(&changes, &name, true).await?))
    }

    /// Shelves all tracked local changes of one repository (Update Project
    /// with "Shelve"); unversioned files stay in place. Returns the shelf
    /// id, or `None` when there was nothing to shelve.
    pub async fn shelve_all(
        &mut self,
        root: &str,
        name: &str,
    ) -> Result<Option<String>, CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        repo.refresh().await?;
        let changes: Vec<Change> = repo
            .status()
            .changes
            .iter()
            .filter(|c| c.status != ChangeStatus::Unmerged)
            .cloned()
            .collect();
        if changes.is_empty() {
            return Ok(None);
        }
        let item = self
            .shelf
            .shelve(&self.exec, &repo, &changes, name, true)
            .await?;
        Ok(Some(item.id))
    }

    /// Opens (or finds) the repository a shelf belongs to.
    async fn repo_for(&self, root: &str) -> Result<Option<Arc<Repository>>, CoreError> {
        if let Some(repo) = self.manager.get(root) {
            return Ok(Some(repo));
        }
        self.manager.open(Path::new(root)).await
    }

    /// `unshelve` — applies shelved files; `remove_applied` moves the
    /// applied part to Recently Deleted. Returns whether conflicts arose.
    pub async fn unshelve(
        &mut self,
        id: &str,
        paths: Option<&[String]>,
        remove_applied: bool,
    ) -> Result<bool, CoreError> {
        Ok(self
            .unshelve_with_outcome(id, paths, remove_applied)
            .await?
            .conflicts)
    }

    async fn unshelve_with_outcome(
        &mut self,
        id: &str,
        paths: Option<&[String]>,
        remove_applied: bool,
    ) -> Result<ShelfApplyOutcome, CoreError> {
        let Some(root) = self.shelf.root_of(id).map(str::to_string) else {
            return Err(CoreError::NotFound(format!(
                "Shelved changeList {id} not found"
            )));
        };
        let Some(repo) = self.repo_for(&root).await? else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        let shelf = &mut self.shelf;
        repo.batch(async move {
            shelf
                .unshelve_with_outcome(&exec, &repo_in_batch, id, paths, remove_applied)
                .await
        })
        .await
    }

    /// Apply a file selection and assign the successfully applied changes to an explicit list.
    pub async fn unshelve_into_changelist(
        &mut self,
        id: &str,
        paths: &[String],
        remove_applied: bool,
        list_id: &str,
    ) -> Result<(), CoreError> {
        if self.changelists.name_of(list_id).is_none() {
            return Err(CoreError::NotFound("Select an existing changelist".into()));
        }
        let root = self
            .shelf
            .root_of(id)
            .map(str::to_owned)
            .ok_or_else(|| CoreError::NotFound(format!("Shelved changeList {id} not found")))?;
        let outcome = self
            .unshelve_with_outcome(id, Some(paths), remove_applied)
            .await?;
        let keys: Vec<_> = outcome
            .applied_paths
            .iter()
            .map(|path| crate::commit::change_key(&root, path))
            .collect();
        if !keys.is_empty() {
            self.changelists.move_to(&keys, list_id)?;
        }
        Ok(())
    }

    /// `unshelveSilently` — applies the shelves and removes what applied.
    pub async fn unshelve_silently(
        &mut self,
        ids: &[String],
        paths: Option<&[String]>,
    ) -> Result<(), CoreError> {
        // A missing section in a later shelf must not silently leave the
        // earlier ones applied. Each actual read is validated again.
        if ids.len() > 1 {
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if !seen.insert(id) {
                    return Err(CoreError::Invalid("Select each shelf only once.".into()));
                }
                let root = self.shelf.root_of(id).ok_or_else(|| {
                    CoreError::NotFound(format!("Shelved changeList {id} not found"))
                })?;
                let repo = self.repo_for(root).await?.ok_or_else(|| {
                    CoreError::NotFound(format!("Repository {root} is not available"))
                })?;
                self.shelf
                    .preflight_unshelve(&self.exec, &repo, id, paths)
                    .await?;
            }
        }
        for id in ids {
            self.unshelve(id, paths, true).await?;
        }
        Ok(())
    }

    /// `unshelve_all` (Update Project flow): applies a whole shelf,
    /// removes it and reports the conflicted paths.
    pub async fn unshelve_all(&mut self, id: &str) -> Result<UnshelveResult, CoreError> {
        let Some(root) = self.shelf.root_of(id).map(str::to_string) else {
            return Ok(UnshelveResult {
                ok: false,
                conflicts: Vec::new(),
            });
        };
        let Some(repo) = self.repo_for(&root).await? else {
            return Ok(UnshelveResult {
                ok: false,
                conflicts: Vec::new(),
            });
        };
        let conflicts = self
            .shelf
            .unshelve(&self.exec, &repo, id, None, true)
            .await?;
        repo.refresh().await?;
        let conflicted: Vec<String> = if conflicts {
            repo.status()
                .conflicts
                .iter()
                .map(|c| c.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        Ok(UnshelveResult {
            ok: !conflicts,
            conflicts: conflicted,
        })
    }

    /// `deleteShelves` — to Recently Deleted, or permanently when all the
    /// selected shelves already live there.
    pub fn delete_shelves(&mut self, ids: &[String], permanently: bool) -> Result<(), CoreError> {
        self.shelf.delete(ids, permanently)
    }

    /// `deleteShelfFiles`.
    pub fn delete_shelf_files(&mut self, id: &str, paths: &[String]) -> Result<(), CoreError> {
        self.shelf.delete_files(id, paths)
    }

    /// `restoreShelves`.
    pub fn restore_shelves(&mut self, ids: &[String]) -> Result<(), CoreError> {
        self.shelf.restore(ids)
    }

    /// `cleanShelves` — empties Recently Deleted.
    pub fn clean_shelves(&mut self, root: &str) -> Result<(), CoreError> {
        self.shelf.clean_deleted(root)
    }

    /// `renameShelf`.
    pub fn rename_shelf(&mut self, id: &str, name: &str) -> Result<(), CoreError> {
        self.shelf.rename(id, name)
    }

    /// Capture shelf-owned metadata and stored patch together, never live changes.
    pub fn shelf_patch_snapshot(&self, id: &str) -> Result<(ShelfInfo, String), CoreError> {
        let shelf = self
            .shelf
            .list()
            .into_iter()
            .find(|item| item.id == id)
            .ok_or_else(|| CoreError::NotFound(format!("Shelf {id} does not exist")))?;
        let text = self.shelf.read_patch(id);
        if text.is_empty() {
            return Err(CoreError::Invalid(
                "The selected shelf has no stored patch".into(),
            ));
        }
        Ok((shelf, text))
    }

    /// `importPatches` — patch files (or one explicit patch text) become
    /// new shelves of `root`.
    pub async fn import_patches(
        &mut self,
        root: &str,
        files: &[PathBuf],
        patch_text: Option<(&str, &str)>,
    ) -> Result<(), CoreError> {
        import_patch_files(&mut self.shelf, root, files).await?;
        if let Some((name, text)) = patch_text {
            self.shelf.import_patch(root, name, text)?;
        }
        Ok(())
    }

    // ---- Stash -----------------------------------------------------------------

    /// Stash Changes (dialog-free core).
    pub async fn stash_push(&self, root: &str, opts: &StashPushOptions) -> Result<(), CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        let opts = opts.clone();
        repo.batch(async move { stash::stash_push(&exec, &repo_in_batch, &opts).await })
            .await
    }

    /// `stashFiles` — the files of one stash.
    pub async fn stash_files(&self, root: &str, hash: &str) -> Result<Vec<StashFile>, CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Ok(Vec::new());
        };
        stash::stash_files(&self.exec, &repo, hash).await
    }

    /// `stashApply` — Apply / Pop, with the conflicts outcome.
    pub async fn stash_apply(
        &self,
        root: &str,
        ref_name: &str,
        pop: bool,
        reinstate_index: bool,
    ) -> Result<StashApplyOutcome, CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        repo.batch(async move {
            stash::stash_apply_or_pop(&exec, &repo_in_batch, ref_name, pop, reinstate_index).await
        })
        .await
    }

    /// Unstash As (a new branch from the stash).
    pub async fn stash_branch(
        &self,
        root: &str,
        name: &str,
        ref_name: &str,
    ) -> Result<(), CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        repo.batch(async move { stash::stash_branch(&exec, &repo_in_batch, name, ref_name).await })
            .await
    }

    /// `stashDrop`.
    pub async fn stash_drop(&self, root: &str, ref_name: &str) -> Result<(), CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        repo.batch(async move { stash::stash_drop(&exec, &repo_in_batch, ref_name).await })
            .await
    }

    /// `stashClear`.
    pub async fn stash_clear(&self, root: &str) -> Result<(), CoreError> {
        let Some(repo) = self.manager.get(root) else {
            return Err(CoreError::NotFound(format!(
                "Repository {root} is not available"
            )));
        };
        let exec = self.exec.clone();
        let repo_in_batch = Arc::clone(&repo);
        repo.batch(async move { stash::stash_clear(&exec, &repo_in_batch).await })
            .await
    }
}

/// `${root}\0${path}` → `(root, path)`.
fn split_key(key: &str) -> (String, String) {
    match key.split_once('\0') {
        Some((root, path)) => (root.to_string(), path.to_string()),
        None => (String::new(), key.to_string()),
    }
}

/// `Merge branch '<name>'` of a `MERGE_MSG`.
fn merge_msg_branch(msg: &str) -> Option<String> {
    let idx = msg.find("branch '")?;
    let rest = &msg[idx + "branch '".len()..];
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::change_key;
    use crate::commit::changelists::DEFAULT_ID;
    use crate::commit::testutil::{commit_all, init_repo, out, test_executor, TempDir};
    use std::fs;

    /// A `CommitService` over one freshly-opened repository.
    async fn service_with_repo(exec: &GitExecutor, dir: &Path, shelf_dir: &Path) -> CommitService {
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        manager.open(dir).await.unwrap().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        CommitService::new(
            exec.clone(),
            manager,
            store,
            shelf_dir.to_path_buf(),
            "test",
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rollback_shelf_refuses_a_hidden_staged_version_before_writing_any_root() {
        let exec = test_executor();
        let a = TempDir::new("shelf-twin-a");
        let b = TempDir::new("shelf-twin-b");
        let storage = TempDir::new("shelf-existing");
        let selected = "item[1].txt";
        let peer = "item1.txt";
        for root in [a.path(), b.path()] {
            init_repo(&exec, root).await;
            fs::write(root.join(selected), "head A\n").unwrap();
            fs::write(root.join(peer), "head peer\n").unwrap();
            commit_all(&exec, root, "initial").await;
            fs::write(root.join(peer), "changed peer\n").unwrap();
        }
        let mut service = service_with_repo(&exec, a.path(), storage.path()).await;
        let root = b.path();
        fs::write(root.join(selected), "index B\n").unwrap();
        exec.run(Some(root), &["--literal-pathspecs", "add", "--", selected])
            .await
            .unwrap();
        service.manager.open(root).await.unwrap().unwrap();
        let key = |dir: &Path, name: &str| change_key(&dir.to_string_lossy(), name);
        let keys = [key(root, selected), key(root, peer)];
        // Hold an earlier, staged-only UI selection; don't trust its cached XY.
        let changes = service.changes_for_keys(&keys);
        assert_eq!(changes.len(), 2);
        let mut both = service.changes_for_keys(&[key(a.path(), peer)]);
        assert_eq!(both.len(), 1);
        both.extend(changes.clone());
        let snapshot = |dir: &Path| {
            [".git/HEAD", ".git/index", selected, peer]
                .map(|name| fs::read(dir.join(name)).unwrap())
        };
        let shelves = || {
            fs::read_dir(storage.path())
                .unwrap()
                .map(|item| {
                    let path = item.unwrap().path();
                    (path.clone(), fs::read(path).unwrap())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };

        let before_a = snapshot(a.path());
        let refs_a = out(&exec, a.path(), &["show-ref", "--head"]).await;
        let refs_b = out(&exec, root, &["show-ref", "--head"]).await;
        for content in ["working C\n", "head A\n"] {
            fs::write(root.join(selected), content).unwrap();
            let before_b = snapshot(root);
            // The ordinary copy-only patch really contains HEAD -> worktree,
            // never the intermediate blob; a peer makes it nonempty even at A.
            let copy = service
                .shelve_changes(&changes, "copy", false)
                .await
                .unwrap()
                .remove(0);
            let patch = service.shelf.read_patch(&copy.id);
            assert!(patch.contains("+changed peer") && !patch.contains("index B"));
            assert_eq!(patch.contains("+working C"), content == "working C\n");
            assert_eq!(snapshot(root), before_b);
            let stored = shelves();
            let items = service.shelf.list();
            for route in ["normal", "multi-root", "silent", "all"] {
                let result = match route {
                    "normal" => service
                        .shelve_changes(&changes, "normal", true)
                        .await
                        .map(|_| ()),
                    "multi-root" => service
                        .shelve_changes(&both, "multi-root", true)
                        .await
                        .map(|_| ()),
                    "silent" => service.shelve_silently(&keys).await.map(|_| ()),
                    _ => service
                        .shelve_all(&root.to_string_lossy(), "before update")
                        .await
                        .map(|_| ()),
                };
                assert!(
                    result.is_err(),
                    "{route}: after rollback index = {}",
                    out(&exec, root, &["show", ":item[1].txt"]).await
                );
                let message = result.unwrap_err().to_string();
                assert!(
                    message.contains("staged") && message.contains(selected),
                    "{message}"
                );
                assert_eq!(shelves(), stored);
                assert_eq!(service.shelf.list(), items);
                assert_eq!(snapshot(root), before_b);
                assert_eq!(snapshot(a.path()), before_a);
                assert_eq!(out(&exec, root, &["show-ref", "--head"]).await, refs_b);
                assert_eq!(out(&exec, a.path(), &["show-ref", "--head"]).await, refs_a);
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rollback_shelf_keeps_disjoint_staged_and_unstaged_edits_and_excludes_the_mixed_neighbor(
    ) {
        let exec = test_executor();
        let dir = TempDir::new("shelf-disjoint");
        let storage = TempDir::new("shelf-disjoint-store");
        let root = dir.path();
        init_repo(&exec, root).await;
        let staged = "item[1].txt";
        let mixed = "item1.txt";
        let working = "working.txt";
        for name in [staged, mixed, working] {
            fs::write(root.join(name), "head\n").unwrap();
        }
        commit_all(&exec, root, "initial").await;
        fs::write(root.join(staged), "only staged\n").unwrap();
        fs::write(root.join(mixed), "mixed index\n").unwrap();
        exec.run(
            Some(root),
            &["--literal-pathspecs", "add", "--", staged, mixed],
        )
        .await
        .unwrap();
        fs::write(root.join(mixed), "mixed worktree\n").unwrap();
        fs::write(root.join(working), "only working\n").unwrap();
        let mut service = service_with_repo(&exec, root, storage.path()).await;
        let keys = [staged, working].map(|path| change_key(&root.to_string_lossy(), path));
        let changes = service.changes_for_keys(&keys);
        let item = service
            .shelve_changes(&changes, "disjoint", true)
            .await
            .unwrap()
            .remove(0);
        let patch = service.shelf.read_patch(&item.id);
        assert!(patch.contains("+only staged") && patch.contains("+only working"));
        assert_eq!(item.files.len(), 2);
        assert!(!patch.contains("mixed") && !patch.contains(mixed));
        for path in [staged, working] {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"head\n");
            assert_eq!(
                out(&exec, root, &["show", &format!(":{path}")]).await,
                "head"
            );
        }
        assert_eq!(fs::read(root.join(mixed)).unwrap(), b"mixed worktree\n");
        assert_eq!(
            out(&exec, root, &["show", ":item1.txt"]).await,
            "mixed index"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unshelve_silently_preflights_every_shelf_before_mutating_the_first() {
        let exec = test_executor();
        let a = TempDir::new("shelf-silent-a");
        let b = TempDir::new("shelf-silent-b");
        let storage = TempDir::new("shelf-silent-store");
        let roots = [a.path(), b.path()];
        for root in roots {
            init_repo(&exec, root).await;
            fs::write(root.join("file"), "base\n").unwrap();
            commit_all(&exec, root, "initial").await;
            fs::write(root.join("file"), "keep\n").unwrap();
        }
        let mut service = service_with_repo(&exec, a.path(), storage.path()).await;
        service.manager.open(b.path()).await.unwrap().unwrap();
        let changes =
            service.changes_for_keys(&roots.map(|dir| change_key(&dir.to_string_lossy(), "file")));
        let rows = service
            .shelve_changes(&changes, "mixed", true)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        let ids = rows.into_iter().map(|s| s.id).collect::<Vec<_>>();
        let second = storage.path().join(format!("{}.patch", ids[1]));
        let saved = fs::read(&second).unwrap();
        fs::write(&second, "").unwrap();
        let snapshot = || {
            roots.map(|dir| {
                [".git/index", ".git/HEAD", "file"].map(|p| fs::read(dir.join(p)).unwrap())
            })
        };
        let before = snapshot();
        let metadata = fs::read(storage.path().join("shelf.json")).unwrap();
        let items = service.shelf.list();
        assert!(service
            .unshelve_silently(&[ids[0].clone(), ids[0].clone()], None)
            .await
            .is_err());
        let error = service.unshelve_silently(&ids, None).await.unwrap_err();
        assert!(error.to_string().contains("patch"));
        assert_eq!(snapshot(), before);
        assert_eq!(service.shelf.list(), items);
        assert_eq!(
            fs::read(storage.path().join("shelf.json")).unwrap(),
            metadata
        );
        fs::write(&second, saved).unwrap();
        service.unshelve_silently(&ids, None).await.unwrap();
        for root in roots {
            assert_eq!(fs::read(root.join("file")).unwrap(), b"keep\n");
        }
    }

    #[tokio::test]
    async fn unshelve_noop_keeps_shelf_and_existing_changelist() {
        for remove_applied in [false, true] {
            let dir = TempDir::new("unshelve-noop");
            let storage = TempDir::new("unshelve-noop-storage");
            let exec = test_executor();
            init_repo(&exec, dir.path()).await;
            let file = dir.path().join("file");
            fs::write(&file, "base\n").unwrap();
            commit_all(&exec, dir.path(), "base").await;
            let mut service = service_with_repo(&exec, dir.path(), storage.path()).await;
            let source = service
                .new_changelist("Existing", None, false, None)
                .unwrap();
            let dest = service.new_changelist("Target", None, false, None).unwrap();
            let key = change_key(&dir.path().to_string_lossy(), "file");

            fs::write(&file, "shelved\n").unwrap();
            service.refresh().await.unwrap();
            let changes = service.changes_for_keys(std::slice::from_ref(&key));
            let shelf = service
                .shelve_changes(&changes, "patch", true)
                .await
                .unwrap()
                .remove(0);

            // The worktree/index already contain exactly the shelved side.
            fs::write(&file, "shelved\n").unwrap();
            exec.run(Some(dir.path()), &["add", "--", "file"])
                .await
                .unwrap();
            service.refresh().await.unwrap();
            service
                .changelists
                .move_to(std::slice::from_ref(&key), &source)
                .unwrap();
            service
                .unshelve_into_changelist(&shelf.id, &["file".into()], remove_applied, &dest)
                .await
                .unwrap();

            let state = service.build_state().await.unwrap();
            assert_eq!(
                state
                    .changelists
                    .iter()
                    .find(|list| list.id == source)
                    .unwrap()
                    .files,
                [key]
            );
            assert!(state
                .changelists
                .iter()
                .find(|list| list.id == dest)
                .unwrap()
                .files
                .is_empty());
            assert_eq!(
                service
                    .shelf()
                    .list()
                    .into_iter()
                    .find(|entry| entry.id == shelf.id)
                    .unwrap()
                    .deleted,
                None
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), "shelved\n");
            let index = exec
                .run(Some(dir.path()), &["show", ":file"])
                .await
                .unwrap();
            assert_eq!(index.stdout_utf8(), "shelved\n");
        }
    }

    #[tokio::test]
    async fn silent_unshelve_scopes_file_and_whole_shelf_to_the_owning_repository() {
        let a = TempDir::new("silent-alpha");
        let b = TempDir::new("silent-beta");
        let storage = TempDir::new("silent-storage");
        let exec = test_executor();
        for (dir, content) in [(a.path(), "alpha\n"), (b.path(), "beta\n")] {
            init_repo(&exec, dir).await;
            for file in ["one", "two"] {
                fs::write(dir.join(file), "base\n").unwrap();
            }
            commit_all(&exec, dir, "initial").await;
            for file in ["one", "two"] {
                fs::write(dir.join(file), content).unwrap();
            }
        }

        let mut service = service_with_repo(&exec, a.path(), storage.path()).await;
        service.manager.open(b.path()).await.unwrap().unwrap();
        let first = service
            .shelve_all(&a.path().to_string_lossy(), "work")
            .await
            .unwrap()
            .unwrap();
        let other = service
            .shelve_all(&b.path().to_string_lossy(), "work")
            .await
            .unwrap()
            .unwrap();
        fs::write(b.path().join("one"), "staged\n").unwrap();
        exec.run(Some(b.path()), &["add", "one"]).await.unwrap();
        fs::write(b.path().join("one"), "local\n").unwrap();

        let files = ["one".to_string()];
        for (paths, expected_two) in [(Some(files.as_slice()), "base\n"), (None, "alpha\n")] {
            service
                .unshelve_silently(std::slice::from_ref(&first), paths)
                .await
                .unwrap();
            assert_eq!(fs::read_to_string(a.path().join("one")).unwrap(), "alpha\n");
            assert_eq!(
                fs::read_to_string(a.path().join("two")).unwrap(),
                expected_two
            );
            assert_eq!(fs::read_to_string(b.path().join("one")).unwrap(), "local\n");
            assert_eq!(fs::read_to_string(b.path().join("two")).unwrap(), "base\n");
            assert_eq!(out(&exec, b.path(), &["show", ":one"]).await, "staged");
            let shelves = service.shelf().list();
            let untouched = shelves.iter().find(|item| item.id == other).unwrap();
            assert_ne!(untouched.deleted, Some(true));
            assert_eq!(untouched.files.len(), 2);
        }
    }

    #[tokio::test]
    async fn unshelve_moves_only_applied_paths_to_the_explicit_inactive_changelist() {
        for remove_applied in [false, true] {
            let dir = TempDir::new("svc-unshelve-dest");
            let other = TempDir::new("svc-unshelve-other");
            let shelf_dir = TempDir::new("svc-unshelve-dest-shelf");
            let exec = test_executor();
            for fixture in [dir.path(), other.path()] {
                init_repo(&exec, fixture).await;
                fs::write(fixture.join("a.txt"), "base a\n").unwrap();
                fs::write(fixture.join("b.txt"), "base b\n").unwrap();
                commit_all(&exec, fixture, "init").await;
            }

            let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
            service.manager.open(other.path()).await.unwrap().unwrap();
            let dest = service.new_changelist("Review", None, false, None).unwrap();
            let root = dir.path().to_string_lossy();
            let other_root = other.path().to_string_lossy();
            let a_key = change_key(&root, "a.txt");
            let b_key = change_key(&root, "b.txt");
            let other_key = change_key(&other_root, "a.txt");
            fs::write(dir.path().join("a.txt"), "shelved a\n").unwrap();
            fs::write(dir.path().join("b.txt"), "shelved b\n").unwrap();
            fs::write(other.path().join("a.txt"), "separate repo\n").unwrap();
            service.refresh().await.unwrap();
            let changes = service.changes_for_keys(&[a_key.clone(), b_key]);
            let shelf = service
                .shelve_changes(&changes, "work", true)
                .await
                .unwrap()
                .remove(0);
            let selection = vec!["a.txt".to_string()];
            assert_eq!(
                fs::read_to_string(dir.path().join("a.txt")).unwrap(),
                "base a\n"
            );

            for destination in ["", "missing"] {
                assert!(service
                    .unshelve_into_changelist(&shelf.id, &selection, remove_applied, destination)
                    .await
                    .is_err());
                assert_eq!(
                    fs::read_to_string(dir.path().join("a.txt")).unwrap(),
                    "base a\n"
                );
                assert_eq!(
                    service
                        .shelf()
                        .list()
                        .iter()
                        .find(|item| item.id == shelf.id)
                        .unwrap()
                        .files
                        .len(),
                    2
                );
            }
            service
                .unshelve_into_changelist(&shelf.id, &selection, remove_applied, &dest)
                .await
                .unwrap();

            let state = service.build_state().await.unwrap();
            let selected = state
                .changelists
                .iter()
                .find(|list| list.id == dest)
                .unwrap();
            assert!(!selected.is_default);
            assert_eq!(selected.files, [a_key]);
            let active = state
                .changelists
                .iter()
                .find(|list| list.is_default)
                .unwrap();
            assert_eq!(active.files, [other_key]);
            assert_eq!(
                fs::read_to_string(dir.path().join("a.txt")).unwrap(),
                "shelved a\n"
            );
            assert_eq!(
                fs::read_to_string(dir.path().join("b.txt")).unwrap(),
                "base b\n"
            );
            assert_eq!(
                fs::read_to_string(other.path().join("a.txt")).unwrap(),
                "separate repo\n"
            );
            let remaining = state
                .shelves
                .iter()
                .find(|item| item.id == shelf.id)
                .unwrap();
            assert_eq!(remaining.files.len(), if remove_applied { 1 } else { 2 });
            assert!(remaining.files.iter().any(|file| file.path == "b.txt"));
        }
    }

    #[tokio::test]
    async fn build_state_commit_flow_and_history() {
        let dir = TempDir::new("svc-commit");
        let shelf_dir = TempDir::new("svc-commit-shelf");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a2\n").unwrap();
        fs::write(dir.path().join("new.txt"), "n\n").unwrap();
        service.refresh().await.unwrap();

        let state = service.build_state().await.unwrap();
        assert_eq!(state.repos.len(), 1);
        assert_eq!(state.repos[0].root, dir.path().to_string_lossy());
        assert!(state.repos[0].branch.is_some());
        assert!(state.repos[0].head_hash.is_some());
        assert_eq!(state.repos[0].operation, OngoingOperation::None);
        assert_eq!(state.changelists.len(), 1);
        assert_eq!(state.changelists[0].id, DEFAULT_ID);
        assert_eq!(state.changelists[0].name, "Changes");
        assert!(state.changelists[0].is_default);
        assert_eq!(state.changelists[0].files.len(), 1); // a.txt
        assert_eq!(state.unversioned.len(), 1);
        assert!(state.ignored.is_empty());
        assert!(state.included.is_empty());
        assert_eq!(state.message_history, Vec::<String>::new());
        assert_eq!(state.stashes.len(), 0);
        assert_eq!(state.shelves.len(), 0);

        let root = dir.path().to_string_lossy().into_owned();
        let a_key = change_key(&root, "a.txt");
        let new_key = change_key(&root, "new.txt");
        service
            .set_included(&[a_key.clone(), new_key.clone()], true)
            .unwrap();
        assert_eq!(service.changelists().get_included().len(), 2);

        // Empty message with files: refused with the exact reason.
        let outcome = service
            .commit("  ", false, None, std::slice::from_ref(&a_key))
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.error.as_deref(), Some("Specify commit message"));

        let (state, draft) = service.ready().await.unwrap();
        let _ = state;
        assert_eq!(draft, "");

        let outcome = service
            .commit(
                "feat: checked only\n\nbody",
                false,
                None,
                &[a_key.clone(), new_key.clone()],
            )
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%B"]).await,
            "feat: checked only\n\nbody"
        );
        // Only the checked paths were committed.
        let changed: Vec<String> = out(
            &exec,
            dir.path(),
            &["show", "--name-status", "--format=", "HEAD"],
        )
        .await
        .lines()
        .map(str::to_string)
        .collect();
        assert_eq!(changed, vec!["M\ta.txt", "A\tnew.txt"]);

        // History remembered, draft cleared, included pruned.
        assert_eq!(
            service.message_history().unwrap(),
            vec!["feat: checked only\n\nbody".to_string()]
        );
        assert_eq!(service.draft().unwrap(), "");
        let state = service.build_state().await.unwrap();
        assert!(state.included.is_empty());
        assert!(state.changelists[0].changes.is_empty());
        assert!(state.unversioned.is_empty());

        // Draft persistence round-trips.
        service.save_draft("work in progress").unwrap();
        assert_eq!(service.draft().unwrap(), "work in progress");
        // amend message reads HEAD.
        assert_eq!(
            service.amend_message(None, None).await.unwrap(),
            "feat: checked only\n\nbody"
        );
        assert!(service
            .default_author()
            .await
            .unwrap()
            .starts_with("Test <"));
        let candidates = service.amend_candidates().await.unwrap();
        assert_eq!(candidates.len(), 1, "the older root cannot be autosquashed");
    }

    // B104–107: same basename in two open repositories; no UI refresh between
    // the user's choice and Git changing HEAD outside the app.
    async fn amend_fixture() -> (TempDir, GitExecutor, CommitService, PathBuf, PathBuf) {
        let parent = TempDir::new("amend-preview");
        let a = parent.path().join("a/project");
        let b = parent.path().join("b/project");
        let exec = test_executor();
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        for (dir, name) in [(&a, "alpha"), (&b, "beta")] {
            fs::create_dir_all(dir).unwrap();
            init_repo(&exec, dir).await;
            for subject in ["base", "middle", "tip"] {
                fs::write(dir.join("file"), subject).unwrap();
                commit_all(&exec, dir, &format!("{name} {subject}\n\nfull body")).await;
            }
            fs::write(dir.join("file"), "worktree").unwrap();
            manager.open(dir).await.unwrap().unwrap();
        }
        let service = CommitService::new(
            exec.clone(),
            manager,
            Arc::new(Store::open_in_memory().unwrap()),
            parent.path().join("shelf"),
            "test",
        )
        .unwrap();
        (parent, exec, service, a, b)
    }

    async fn amend_snapshot(exec: &GitExecutor, dir: &Path) -> (String, String, String, Vec<u8>) {
        (
            out(exec, dir, &["rev-parse", "HEAD"]).await,
            out(exec, dir, &["reflog", "--format=%H %gs"]).await,
            out(exec, dir, &["ls-files", "--stage"]).await,
            fs::read(dir.join("file")).unwrap(),
        )
    }

    #[tokio::test]
    async fn amend_preview_is_read_only_and_only_offers_rewritable_history() {
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let before = (
            amend_snapshot(&exec, &a).await,
            amend_snapshot(&exec, &b).await,
        );
        let root = b.to_str().unwrap();
        let branch = out(&exec, &b, &["branch", "--show-current"]).await;
        let tip = &before.1 .0;
        let middle = out(&exec, &b, &["rev-parse", "HEAD^"]).await;
        assert_eq!(
            service.amend_message(Some(root), Some(tip)).await.unwrap(),
            "beta tip\n\nfull body"
        );
        assert_eq!(
            service
                .amend_message(Some(root), Some(&middle))
                .await
                .unwrap(),
            "beta middle\n\nfull body"
        );
        assert!(
            service.amend_message(Some("/closed"), None).await.is_err(),
            "fell back to first root"
        );
        let candidates = service.amend_candidates().await.unwrap();
        let beta = candidates
            .iter()
            .filter(|c| c.root == root)
            .collect::<Vec<_>>();
        assert_eq!(
            beta.iter().map(|c| &c.hash).collect::<Vec<_>>(),
            [tip, &middle]
        );
        let denied = service
            .commit_with_target(
                "new message",
                true,
                Some(&middle),
                Some(root),
                &[],
                false,
                CommitIntent {
                    expected_amend_head: Some(tip),
                    expected_amend_branch: Some(&branch),
                    push: true,
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(!denied.ok);
        assert!(denied.push_targets.is_empty());
        assert!(denied.error.unwrap().contains("older commit"));
        assert_eq!(
            (
                amend_snapshot(&exec, &a).await,
                amend_snapshot(&exec, &b).await
            ),
            before
        );
    }

    #[tokio::test]
    async fn amend_valid_historical_target_rewrites_only_selected_repository() {
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let untouched = amend_snapshot(&exec, &a).await;
        let root = b.to_str().unwrap();
        let branch = out(&exec, &b, &["branch", "--show-current"]).await;
        let tip = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        let middle = out(&exec, &b, &["rev-parse", "HEAD^"]).await;
        let result = service
            .commit_with_target(
                "updated\n\nnew body",
                true,
                Some(&middle),
                Some(root),
                &[],
                false,
                CommitIntent {
                    expected_amend_head: Some(&tip),
                    expected_amend_branch: Some(&branch),
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(result.ok, "{result:?}");
        assert!(result.push_targets.is_empty());
        assert_eq!(
            out(&exec, &b, &["log", "--format=%s"]).await,
            "beta tip\nupdated\nbeta base"
        );
        assert_eq!(
            out(&exec, &b, &["log", "-1", "--format=%B", "HEAD^"]).await,
            "updated\n\nnew body"
        );
        assert_eq!(fs::read(b.join("file")).unwrap(), b"worktree");
        assert_eq!(amend_snapshot(&exec, &a).await, untouched);
    }

    #[tokio::test]
    async fn historical_amend_never_autosquashes_a_neighbor() {
        for subject in [
            "fixup! beta tip",
            "squash! beta tip",
            "amend! beta tip\n\nedited tip",
            "  \tfixup!  beta tip",
        ] {
            let (_parent, exec, mut service, a, b) = amend_fixture().await;
            let root = b.to_str().unwrap();
            let branch = out(&exec, &b, &["branch", "--show-current"]).await;
            let target = out(&exec, &b, &["rev-parse", "HEAD^"]).await;
            fs::write(b.join("neighbor"), b"unrelated\n").unwrap();
            exec.run(Some(&b), &["add", "neighbor"]).await.unwrap();
            exec.run(Some(&b), &["commit", "-m", subject])
                .await
                .unwrap();
            exec.run(Some(&b), &["commit", "--allow-empty", "-m", "new tip"])
                .await
                .unwrap();
            let before_a = amend_snapshot(&exec, &a).await;
            let before_b = amend_snapshot(&exec, &b).await;
            let rejected = service
                .commit_with_target(
                    "updated",
                    true,
                    Some(&target),
                    Some(root),
                    &[],
                    false,
                    CommitIntent {
                        expected_amend_head: Some(&before_b.0),
                        expected_amend_branch: Some(&branch),
                        ..CommitIntent::default()
                    },
                )
                .await
                .unwrap();
            let subjects = out(&exec, &b, &["log", "--format=%s"]).await;
            assert!(
                !rejected.ok,
                "unexpected autosquash of {subject:?}: {subjects}"
            );
            assert!(rejected.retry_token.is_none());
            assert_eq!(amend_snapshot(&exec, &a).await, before_a);
            assert_eq!(amend_snapshot(&exec, &b).await, before_b);
            assert_eq!(fs::read(b.join("neighbor")).unwrap(), b"unrelated\n");
            let candidates = service.amend_candidates().await.unwrap();
            assert_eq!(
                candidates
                    .iter()
                    .filter(|c| c.root == root)
                    .map(|c| c.subject.as_str())
                    .collect::<Vec<_>>(),
                ["new tip"]
            );
        }
    }

    #[tokio::test]
    async fn amend_does_not_cross_merge_boundaries_or_accept_a_switched_branch() {
        let (_parent, exec, mut service, _a, b) = amend_fixture().await;
        let root = b.to_str().unwrap();
        let branch = out(&exec, &b, &["branch", "--show-current"]).await;
        let old = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        exec.run(Some(&b), &["checkout", "-b", "feature"])
            .await
            .unwrap();
        let before = amend_snapshot(&exec, &b).await;
        let rejected = service
            .commit_with_target(
                "updated",
                true,
                Some(&old),
                Some(root),
                &[],
                false,
                CommitIntent {
                    expected_amend_head: Some(&old),
                    expected_amend_branch: Some(&branch),
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(!rejected.ok);
        assert_eq!(amend_snapshot(&exec, &b).await, before);
        exec.run(Some(&b), &["commit", "--allow-empty", "-m", "other"])
            .await
            .unwrap();
        exec.run(Some(&b), &["checkout", &branch]).await.unwrap();
        exec.run(Some(&b), &["merge", "--no-ff", "-m", "merge", "feature"])
            .await
            .unwrap();
        exec.run(Some(&b), &["commit", "--allow-empty", "-m", "after merge"])
            .await
            .unwrap();
        let before = amend_snapshot(&exec, &b).await;
        let candidates = service.amend_candidates().await.unwrap();
        assert_eq!(
            candidates
                .iter()
                .filter(|c| c.root == root)
                .map(|c| c.subject.as_str())
                .collect::<Vec<_>>(),
            ["after merge"]
        );
        let rejected = service
            .commit_with_target(
                "updated",
                true,
                Some(&old),
                Some(root),
                &[],
                false,
                CommitIntent {
                    expected_amend_head: Some(&before.0),
                    expected_amend_branch: Some(&branch),
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(!rejected.ok);
        assert_eq!(amend_snapshot(&exec, &b).await, before);
    }

    #[tokio::test]
    async fn amend_root_commit_rejected_before_creating_fixup() {
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let before = (
            amend_snapshot(&exec, &a).await,
            amend_snapshot(&exec, &b).await,
        );
        let root = b.to_str().unwrap();
        let branch = out(&exec, &b, &["branch", "--show-current"]).await;
        let oldest = out(&exec, &b, &["rev-parse", "HEAD~2"]).await;
        let rejected = service
            .commit_with_target(
                "updated",
                true,
                Some(&oldest),
                Some(root),
                &[change_key(root, "file")],
                false,
                CommitIntent {
                    expected_amend_head: Some(&before.1 .0),
                    expected_amend_branch: Some(&branch),
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            amend_snapshot(&exec, &b).await.0,
            before.1 .0,
            "created an amend! commit for an invalid parent"
        );
        assert!(!rejected.ok);
        assert!(rejected.retry_token.is_none());
        assert_eq!(
            (
                amend_snapshot(&exec, &a).await,
                amend_snapshot(&exec, &b).await
            ),
            before
        );
    }

    #[tokio::test]
    async fn amend_stale_head_never_becomes_an_implicit_history_rewrite() {
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let root = b.to_str().unwrap();
        let branch = out(&exec, &b, &["branch", "--show-current"]).await;
        let chosen = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        exec.run(Some(&b), &["commit", "--allow-empty", "-m", "external"])
            .await
            .unwrap();
        let before = (
            amend_snapshot(&exec, &a).await,
            amend_snapshot(&exec, &b).await,
        );
        let rejected = service
            .commit_with_target(
                "updated",
                true,
                Some(&chosen),
                Some(root),
                &[change_key(root, "file")],
                false,
                CommitIntent {
                    expected_amend_head: Some(&chosen),
                    expected_amend_branch: Some(&branch),
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(
            !rejected.ok,
            "rewrote history instead of rejecting stale HEAD"
        );
        assert!(rejected.retry_token.is_none());
        assert_eq!(
            (
                amend_snapshot(&exec, &a).await,
                amend_snapshot(&exec, &b).await
            ),
            before
        );
    }

    #[tokio::test]
    async fn commit_reports_a_conflicted_selection() {
        let dir = TempDir::new("svc-conflict");
        let shelf_dir = TempDir::new("svc-conflict-shelf");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        let main = out(&exec, dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).await;
        exec.run(Some(dir.path()), &["checkout", "-qb", "other"])
            .await
            .unwrap();
        fs::write(dir.path().join("a.txt"), "other\n").unwrap();
        commit_all(&exec, dir.path(), "other").await;
        exec.run(Some(dir.path()), &["checkout", "-q", &main])
            .await
            .unwrap();
        fs::write(dir.path().join("a.txt"), "mine\n").unwrap();
        commit_all(&exec, dir.path(), "mine").await;
        exec.run_with(
            Some(dir.path()),
            &["merge", "other"],
            crate::exec::ExecOptions {
                allow_failure: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        let state = service.build_state().await.unwrap();
        assert_eq!(state.conflicts.len(), 1);
        assert_eq!(state.repos[0].operation, OngoingOperation::Merge);
        let key = change_key_of(&state.conflicts[0]);
        let outcome = service
            .commit("merge it", false, None, std::slice::from_ref(&key))
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(outcome
            .error
            .as_deref()
            .unwrap()
            .contains("unresolved merge conflicts"));
        // The host may confirm: allow_conflicts commits the whole index.
        let outcome = service
            .commit_with("merge it", false, None, &[key], true)
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "merge it"
        );
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%P"])
                .await
                .split(' ')
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn shelve_all_and_unshelve_all() {
        let dir = TempDir::new("svc-shelve");
        let shelf_dir = TempDir::new("svc-shelve-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("a.txt"), "wip\n").unwrap();
        fs::write(dir.path().join("u.txt"), "untracked\n").unwrap();
        service.refresh().await.unwrap();

        let root = dir.path().to_string_lossy().into_owned();
        let id = service
            .shelve_all(&root, "before update")
            .await
            .unwrap()
            .expect("something to shelve");
        // Tracked changes reverted, untracked files stay in place.
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "a\n");
        assert!(dir.path().join("u.txt").exists());
        let state = service.build_state().await.unwrap();
        assert_eq!(state.shelves.len(), 1);
        assert_eq!(state.shelves[0].name, "before update");
        assert_eq!(state.shelves[0].root, root);
        assert_eq!(state.shelves[0].files.len(), 1);
        assert_eq!(state.shelves[0].files[0].path, "a.txt");

        let result = service.unshelve_all(&id).await.unwrap();
        assert!(result.ok, "{result:?}");
        assert!(result.conflicts.is_empty());
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "wip\n"
        );
        // Fully applied → moved to Recently Deleted.
        let state = service.build_state().await.unwrap();
        assert_eq!(state.shelves[0].deleted, Some(true));
    }

    #[tokio::test]
    async fn changelist_flow_via_service_state() {
        let dir = TempDir::new("svc-lists");
        let shelf_dir = TempDir::new("svc-lists-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("a.txt"), "A\n").unwrap();
        fs::write(dir.path().join("b.txt"), "B\n").unwrap();
        service.refresh().await.unwrap();
        // One sync pass first: both files are assigned to the default list,
        // like the reference test (otherwise new files would land in the
        // new *active* changelist).
        let _ = service.build_state().await.unwrap();

        let root = dir.path().to_string_lossy().into_owned();
        let b_key = change_key(&root, "b.txt");
        let id = service
            .new_changelist(
                "Feature",
                Some("wip"),
                true,
                Some(std::slice::from_ref(&b_key)),
            )
            .unwrap();
        let state = service.build_state().await.unwrap();
        let feature = state.changelists.iter().find(|l| l.id == id).unwrap();
        assert!(feature.is_default);
        assert_eq!(feature.comment.as_deref(), Some("wip"));
        assert_eq!(feature.files, vec![b_key.clone()]);
        let default = state
            .changelists
            .iter()
            .find(|l| l.id == DEFAULT_ID)
            .unwrap();
        assert_eq!(default.files.len(), 1);

        // Move back and remove the list.
        service.move_to_changelist(&[b_key], DEFAULT_ID).unwrap();
        service.set_active_changelist(DEFAULT_ID).unwrap();
        service.remove_changelist(&id).unwrap();
        let state = service.build_state().await.unwrap();
        assert_eq!(state.changelists.len(), 1);
        assert_eq!(state.changelists[0].files.len(), 2);
    }

    #[tokio::test]
    async fn inclusion_and_ignored_visibility_never_stage_files_or_edit_ignore_rules() {
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let staged = "src/nested/staged.txt";
        fs::create_dir_all(b.join("src/nested")).unwrap();
        fs::write(b.join(staged), "index bytes\n").unwrap();
        exec.run(Some(&b), &["add", "--", staged]).await.unwrap();
        fs::write(b.join(staged), "working bytes\n").unwrap();
        fs::write(b.join(".gitignore"), b"# preserve\r\n/ignored.bin\r\n").unwrap();
        fs::write(b.join("ignored.bin"), [0, 1, 2]).unwrap();
        fs::write(b.join("new.txt"), "untracked\n").unwrap();
        service.refresh().await.unwrap();
        let before_a = amend_snapshot(&exec, &a).await;
        let before_b = amend_snapshot(&exec, &b).await;
        let snapshot = || {
            [
                a.join(".git/index"),
                b.join(".git/index"),
                b.join(".gitignore"),
                b.join("ignored.bin"),
                b.join("new.txt"),
                b.join(staged),
            ]
            .map(|path| fs::read(path).unwrap())
        };
        let before = snapshot();
        let other = change_key(a.to_str().unwrap(), "file");
        let root = b.to_str().unwrap();
        let file = change_key(root, "file");
        let staged_key = change_key(root, staged);
        let new = change_key(root, "new.txt");
        let state = service.build_state().await.unwrap();
        assert!(state.ignored.is_empty());
        let group = [file.clone(), staged_key.clone()];
        assert!(group
            .iter()
            .all(|key| state.changelists[0].files.contains(key)));
        service
            .set_included_exactly(&[other.clone(), new.clone(), staged_key.clone()])
            .unwrap();
        for (keys, check, expected) in [
            (std::slice::from_ref(&staged_key), false, vec![&other, &new]),
            (
                std::slice::from_ref(&staged_key),
                true,
                vec![&other, &new, &staged_key],
            ),
            (&group[..], true, vec![&other, &new, &staged_key, &file]),
            (&group[..], false, vec![&other, &new]),
        ] {
            service.set_included(keys, check).unwrap();
            let state = service.build_state().await.unwrap();
            assert_eq!(state.included.len(), expected.len());
            assert!(expected.into_iter().all(|key| state.included.contains(key)));
            assert_eq!(snapshot(), before);
        }

        let mut settings = service.settings().unwrap();
        for show in [true, false, true] {
            settings.show_ignored = show;
            service.set_settings(&settings).unwrap();
            // setSettings immediately broadcasts build_state, without an explicit Refresh.
            let state = service.build_state().await.unwrap();
            assert_eq!(state.ignored.len(), usize::from(show));
            if show {
                assert_eq!(
                    change_key_of(&state.ignored[0]),
                    change_key(root, "ignored.bin")
                );
            }
            assert!(state.included.contains(&other) && state.included.contains(&new));
            assert_eq!(snapshot(), before);
        }
        assert!(service.manager.close(root));
        service.manager.open(&b).await.unwrap().unwrap();
        let (state, _) = service.ready().await.unwrap();
        assert_eq!(state.ignored.len(), 1);
        assert_eq!(
            change_key_of(&state.ignored[0]),
            change_key(root, "ignored.bin")
        );
        assert_eq!(snapshot(), before);
        assert_eq!(amend_snapshot(&exec, &a).await, before_a);
        assert_eq!(amend_snapshot(&exec, &b).await, before_b);
    }

    #[tokio::test]
    async fn preview_preference_survives_reopening_the_commit_service_and_store() {
        let storage = TempDir::new("svc-preview");
        let exec = test_executor();
        let open = || {
            CommitService::new(
                exec.clone(),
                Arc::new(RepositoryManager::new(exec.clone(), None)),
                Arc::new(Store::open(&storage.path().join("view.sqlite")).unwrap()),
                storage.path().join("shelf"),
                "test",
            )
            .unwrap()
        };
        for enabled in [true, false] {
            let mut service = open();
            let mut settings = service.settings().unwrap();
            assert_ne!(settings.show_diff_preview, enabled);
            settings.show_diff_preview = enabled;
            service.set_settings(&settings).unwrap();
            drop(service);
            assert_eq!(open().ready().await.unwrap().0.settings, settings);
        }
    }

    #[tokio::test]
    async fn settings_and_options_persist_and_apply() {
        let dir = TempDir::new("svc-settings");
        let shelf_dir = TempDir::new("svc-settings-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join(".gitignore"), "/ignored.txt\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("ignored.txt"), "x\n").unwrap();
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;

        let mut settings = service.settings().unwrap();
        assert!(!settings.show_ignored);
        settings.show_ignored = true;
        service.set_settings(&settings).unwrap();
        service.refresh().await.unwrap();
        let state = service.build_state().await.unwrap();
        assert_eq!(state.ignored.len(), 1, "{:?}", state.ignored);
        assert!(state.settings.show_ignored);

        let mut options = service.options().unwrap();
        options.author = "Some One <some@one.example>".into();
        options.sign_off = true;
        options.extra_move_commit = true;
        service.set_options(&options).unwrap();
        assert_eq!(service.options().unwrap(), options);
    }

    #[tokio::test]
    async fn extra_movement_option_splits_only_when_edits_remain() {
        for (split, edit) in [(false, true), (true, true), (true, false)] {
            let (_parent, exec, mut service, a, b) = amend_fixture().await;
            let before_a = amend_snapshot(&exec, &a).await;
            let root = b.to_str().unwrap();
            fs::write(b.join("file"), "tip").unwrap();
            exec.run(Some(&b), &["mv", "file", "moved"]).await.unwrap();
            if edit {
                fs::write(b.join("moved"), "tip\nedited\n").unwrap();
            }
            fs::write(b.join("side"), "staged\n").unwrap();
            exec.run(Some(&b), &["add", "side"]).await.unwrap();
            fs::write(b.join("side"), "working\n").unwrap();
            let tip = out(&exec, &b, &["rev-parse", "HEAD"]).await;
            service
                .set_options(&CommitOptionsState {
                    extra_move_commit: split,
                    ..default_options()
                })
                .unwrap();
            let result = service
                .commit("requested", false, None, &[change_key(root, "moved")])
                .await
                .unwrap();
            let subjects = out(&exec, &b, &["log", "--format=%s", &format!("{tip}..HEAD")]).await;
            assert!(
                result.ok,
                "split={split}, edit={edit}, commits={subjects:?}, result={result:?}"
            );
            assert_eq!(
                subjects,
                if edit && split {
                    "requested\nMove 1 file"
                } else {
                    "requested"
                }
            );
            assert_eq!(result.committed_roots, [root]);
            assert_eq!(result.push_targets.len(), 1);
            assert_eq!(
                result.push_targets[0].head,
                out(&exec, &b, &["rev-parse", "HEAD"]).await
            );
            assert_eq!(out(&exec, &b, &["show", ":side"]).await, "staged");
            assert_eq!(fs::read(b.join("side")).unwrap(), b"working\n");
            assert_eq!(
                out(&exec, &b, &["show", "HEAD:moved"]).await,
                if edit { "tip\nedited" } else { "tip" }
            );
            assert_eq!(
                fs::read(b.join("moved")).unwrap(),
                if edit { "tip\nedited\n" } else { "tip" }.as_bytes()
            );
            assert_eq!(amend_snapshot(&exec, &a).await, before_a);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pure_move_respects_hook_rejection_before_updating_head() {
        use std::os::unix::fs::PermissionsExt;
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let before_a = amend_snapshot(&exec, &a).await;
        let root = b.to_str().unwrap();
        fs::write(b.join("file"), "tip").unwrap();
        exec.run(Some(&b), &["mv", "file", "moved"]).await.unwrap();
        let hook = b.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho 'pre-commit rejected' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        service
            .set_options(&CommitOptionsState {
                extra_move_commit: true,
                ..default_options()
            })
            .unwrap();
        let tip = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        let index = out(&exec, &b, &["ls-files", "--stage"]).await;
        let result = service
            .commit("requested", false, None, &[change_key(root, "moved")])
            .await
            .unwrap();
        assert!(!result.ok && result.hook_failed, "{result:?}");
        assert_eq!(
            out(&exec, &b, &["rev-parse", "HEAD"]).await,
            tip,
            "a rejecting hook must leave the pure move uncommitted"
        );
        assert!(result.committed_roots.is_empty());
        assert!(result.push_targets.is_empty());
        assert_eq!(out(&exec, &b, &["ls-files", "--stage"]).await, index);
        assert_eq!(fs::read(b.join("moved")).unwrap(), b"tip");
        assert!(!b.join("file").exists());
        assert_eq!(amend_snapshot(&exec, &a).await, before_a);
    }

    #[tokio::test]
    async fn movement_commits_preserve_literal_paths_and_unselected_glob_neighbors() {
        for (old, new, edit) in [
            ("[a] old", "[a] moved", false),
            (":(top) name", ":[a] moved", true),
        ] {
            let dir = TempDir::new("literal-move");
            let shelf = TempDir::new("literal-move-shelf");
            let exec = test_executor();
            let b = dir.path();
            init_repo(&exec, b).await;
            fs::write(b.join(old), "original\n").unwrap();
            fs::write(b.join("a moved"), "neighbor\n").unwrap();
            commit_all(&exec, b, "initial").await;
            let base = out(&exec, b, &["rev-parse", "HEAD"]).await;
            exec.run(Some(b), &["--literal-pathspecs", "mv", "--", old, new])
                .await
                .unwrap();
            if edit {
                fs::write(b.join(new), "edited\n").unwrap();
            }
            fs::write(b.join("a moved"), "staged\n").unwrap();
            exec.run(Some(b), &["add", "a moved"]).await.unwrap();
            fs::write(b.join("a moved"), "worktree\n").unwrap();
            let mut service = service_with_repo(&exec, b, shelf.path()).await;
            service
                .set_options(&CommitOptionsState {
                    extra_move_commit: true,
                    ..default_options()
                })
                .unwrap();
            let result = service
                .commit(
                    "chosen",
                    false,
                    None,
                    &[change_key(b.to_str().unwrap(), new)],
                )
                .await
                .unwrap();
            assert!(result.ok, "{new}: {result:?}");
            assert_eq!(out(&exec, b, &["show", "HEAD:a moved"]).await, "neighbor");
            assert_eq!(out(&exec, b, &["show", ":a moved"]).await, "staged");
            assert_eq!(fs::read(b.join("a moved")).unwrap(), b"worktree\n");
            assert_eq!(
                out(&exec, b, &["show", &format!("HEAD:{new}")]).await,
                if edit { "edited" } else { "original" }
            );
            assert_eq!(
                out(&exec, b, &["log", "--format=%s", &format!("{base}..HEAD")]).await,
                if edit {
                    "chosen\nMove 1 file"
                } else {
                    "chosen"
                }
            );
            if edit {
                assert_eq!(
                    out(&exec, b, &["show", &format!("HEAD^:{new}")]).await,
                    "original"
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn movement_commit_is_reported_when_edit_hook_rejects_the_second_stage() {
        use std::os::unix::fs::PermissionsExt;
        let (_parent, exec, mut service, a, b) = amend_fixture().await;
        let before_a = amend_snapshot(&exec, &a).await;
        let root = b.to_str().unwrap();
        fs::write(b.join("file"), "tip").unwrap();
        exec.run(Some(&b), &["mv", "file", "moved"]).await.unwrap();
        fs::write(b.join("moved"), "edited\n").unwrap();
        let hook = b.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho 'pre-commit rejected' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        service
            .set_options(&CommitOptionsState {
                extra_move_commit: true,
                ..default_options()
            })
            .unwrap();
        let tip = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        let index = out(&exec, &b, &["ls-files", "--stage"]).await;
        let key = change_key(root, "moved");
        let result = service
            .commit("requested", false, None, std::slice::from_ref(&key))
            .await
            .unwrap();
        let movement = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        assert_eq!(out(&exec, &b, &["rev-parse", "HEAD^"]).await, tip);
        assert_eq!(out(&exec, &b, &["show", "HEAD:moved"]).await, "tip");
        assert!(!result.ok && result.hook_failed, "{result:?}");
        assert!(result.retry_token.is_none());
        assert!(result.push_targets.is_empty());
        assert_eq!(result.committed_roots, [root], "{result:?}");
        let error = result.error.unwrap();
        assert!(
            error.contains(&movement)
                && error.contains("remaining changes")
                && error.contains("pre-commit rejected"),
            "{error}"
        );
        assert_eq!(out(&exec, &b, &["ls-files", "--stage"]).await, index);
        assert_eq!(fs::read(b.join("moved")).unwrap(), b"edited\n");
        fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        let retry = service
            .commit("requested", false, None, &[key])
            .await
            .unwrap();
        assert!(retry.ok);
        assert_eq!(out(&exec, &b, &["rev-parse", "HEAD^"]).await, movement);
        assert_eq!(out(&exec, &b, &["show", "HEAD:moved"]).await, "edited");
        assert_eq!(amend_snapshot(&exec, &a).await, before_a);
    }

    async fn repo_with_stashes(exec: &GitExecutor, dir: &Path, entries: &[&str]) {
        init_repo(exec, dir).await;
        fs::write(dir.join("a"), "base\n").unwrap();
        commit_all(exec, dir, "base").await;
        for entry in entries {
            fs::write(dir.join("a"), entry).unwrap();
            exec.run(Some(dir), &["stash", "push", "-m", entry])
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn unstash_targets_the_selected_repository_and_non_top_ref() {
        let other = TempDir::new("unstash-other");
        let target = TempDir::new("unstash-target");
        let storage = TempDir::new("unstash-storage");
        let exec = test_executor();
        let stack = ["stash", "list", "--format=%H"];
        repo_with_stashes(&exec, other.path(), &["unrelated", "other", "latest"]).await;
        repo_with_stashes(&exec, target.path(), &["oldest", "middle", "newest"]).await;
        let service = service_with_repo(&exec, other.path(), storage.path()).await;
        let dir = target.path();
        service.manager.open(dir).await.unwrap().unwrap();
        let root = dir.to_string_lossy();
        let other_stack = out(&exec, other.path(), &stack).await;
        let other_head = out(&exec, other.path(), &["symbolic-ref", "HEAD"]).await;
        let original = out(&exec, dir, &stack).await;
        let hashes: Vec<_> = original.lines().collect();
        assert_eq!(hashes.len(), 3);

        for pop in [false, true] {
            let outcome = service
                .stash_apply(&root, "stash@{1}", pop, false)
                .await
                .unwrap();
            assert!(outcome.ok, "{outcome:?}");
            assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "middle");
            assert_eq!(out(&exec, dir, &["show", ":a"]).await, "base");
            if !pop {
                assert_eq!(out(&exec, dir, &stack).await, original);
            }
            fs::write(dir.join("a"), "base\n").unwrap();
        }
        assert_eq!(
            out(&exec, dir, &stack).await,
            format!("{}\n{}", hashes[0], hashes[2])
        );

        // After Pop, the oldest entry has advanced to the same numeric ref.
        service
            .stash_branch(&root, "restore-oldest", "stash@{1}")
            .await
            .unwrap();
        assert_eq!(
            out(&exec, dir, &["symbolic-ref", "HEAD"]).await,
            "refs/heads/restore-oldest"
        );
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "oldest");
        assert_eq!(out(&exec, dir, &stack).await, hashes[0]);
        assert_eq!(out(&exec, other.path(), &stack).await, other_stack);
        assert_eq!(
            out(&exec, other.path(), &["symbolic-ref", "HEAD"]).await,
            other_head
        );
        assert_eq!(
            out(&exec, other.path(), &["status", "--porcelain"]).await,
            ""
        );
    }

    #[tokio::test]
    async fn unstash_pop_keeps_both_stashes_on_refusal_and_merge_conflict() {
        let target = TempDir::new("unstash-pop");
        let dir = target.path();
        let storage = TempDir::new("unstash-pop-storage");
        let exec = test_executor();
        repo_with_stashes(&exec, dir, &["selected", "newer"]).await;
        let service = service_with_repo(&exec, dir, storage.path()).await;
        let root = dir.to_string_lossy();
        let stack = ["stash", "list", "--format=%H"];
        let before = out(&exec, dir, &stack).await;
        fs::write(dir.join("a"), "local").unwrap();
        let refused = service
            .stash_apply(&root, "stash@{1}", true, false)
            .await
            .unwrap();
        assert!(!refused.ok && !refused.conflicts && refused.error.is_some());
        assert_eq!(out(&exec, dir, &stack).await, before);
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "local");
        assert_eq!(out(&exec, dir, &["show", ":a"]).await, "base");

        // Git leaves unmerged stages after a real conflict, unlike a refusal.
        exec.run(Some(dir), &["add", "a"]).await.unwrap();
        let conflict = service
            .stash_apply(&root, "stash@{1}", true, false)
            .await
            .unwrap();
        assert!(!conflict.ok && conflict.conflicts);
        assert_eq!(out(&exec, dir, &stack).await, before);
        assert_eq!(out(&exec, dir, &["show", ":2:a"]).await, "local");
        assert_eq!(out(&exec, dir, &["show", ":3:a"]).await, "selected");
    }

    #[tokio::test]
    async fn stash_operations_via_service() {
        let dir = TempDir::new("svc-stash");
        let shelf_dir = TempDir::new("svc-stash-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        let root = dir.path().to_string_lossy().into_owned();

        fs::write(dir.path().join("a.txt"), "wip\n").unwrap();
        service
            .stash_push(
                &root,
                &StashPushOptions {
                    message: Some("svc".into()),
                    include_untracked: true,
                    ..StashPushOptions::default()
                },
            )
            .await
            .unwrap();
        let state = service.build_state().await.unwrap();
        assert_eq!(state.stashes.len(), 1);
        assert_eq!(
            state.stashes[0].repo_name,
            dir.path().file_name().unwrap().to_string_lossy()
        );
        assert!(state.stashes[0].message.contains("svc"));

        let hash = out(&exec, dir.path(), &["rev-parse", "stash@{0}"]).await;
        let files = service.stash_files(&root, &hash).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.txt");

        let outcome = service
            .stash_apply(&root, "stash@{0}", true, false)
            .await
            .unwrap();
        assert!(outcome.ok);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "wip\n"
        );
        assert_eq!(out(&exec, dir.path(), &["stash", "list"]).await, "");

        // Dropping requires a live stash (git rejects empty stacks);
        // clearing always succeeds.
        fs::write(dir.path().join("a.txt"), "again\n").unwrap();
        service
            .stash_push(&root, &StashPushOptions::default())
            .await
            .unwrap();
        service.stash_drop(&root, "stash@{0}").await.unwrap();
        assert_eq!(out(&exec, dir.path(), &["stash", "list"]).await, "");
        service.stash_clear(&root).await.unwrap();
    }

    #[tokio::test]
    async fn patch_and_rollback_via_service() {
        let dir = TempDir::new("svc-patch");
        let shelf_dir = TempDir::new("svc-patch-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
        service.refresh().await.unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let a_key = change_key(&root, "a.txt");

        let patch = service
            .create_patch(std::slice::from_ref(&a_key), false, None)
            .await
            .unwrap();
        assert!(patch.contains("+changed"));
        let reversed = service
            .create_patch(std::slice::from_ref(&a_key), true, None)
            .await
            .unwrap();
        assert!(reversed.contains("-changed"));

        service.rollback(&[a_key], true).await.unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "a\n");
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");

        // Create Patch from commits of the init commit.
        let head = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let commits_patch = service
            .create_patch_from_commits(&root, &[head], None, false)
            .await
            .unwrap();
        assert_eq!(commits_patch.files.len(), 1);
        assert!(commits_patch.patch.contains("+a"));
    }

    #[tokio::test]
    async fn revert_resolved_via_service() {
        let dir = TempDir::new("svc-revert");
        let shelf_dir = TempDir::new("svc-revert-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("old.txt"), "base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        let main = out(&exec, dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).await;
        exec.run(Some(dir.path()), &["checkout", "-qb", "other"])
            .await
            .unwrap();
        fs::write(dir.path().join("old.txt"), "theirs\n").unwrap();
        commit_all(&exec, dir.path(), "theirs").await;
        exec.run(Some(dir.path()), &["checkout", "-q", &main])
            .await
            .unwrap();
        fs::write(dir.path().join("old.txt"), "ours\n").unwrap();
        commit_all(&exec, dir.path(), "ours").await;
        exec.run_with(
            Some(dir.path()),
            &["merge", "other"],
            crate::exec::ExecOptions {
                allow_failure: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        // External resolution must enter the candidate list only after add.
        let repo = crate::commit::testutil::open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        assert!(
            crate::commit::git_ops::revertable_resolved_files(&exec, &repo)
                .await
                .is_empty()
        );
        assert_eq!(service.revert_resolved(None).await.unwrap(), 0);

        // Resolve by hand, then bring the conflict back.
        fs::write(dir.path().join("old.txt"), "resolved\n").unwrap();
        exec.run(Some(dir.path()), &["add", "old.txt"])
            .await
            .unwrap();
        service.refresh().await.unwrap();
        repo.refresh().await.unwrap();
        assert_eq!(
            crate::commit::git_ops::revertable_resolved_files(&exec, &repo).await,
            vec!["old.txt"]
        );
        let done = service.revert_resolved(None).await.unwrap();
        assert_eq!(done, 1);
        service.refresh().await.unwrap();
        let state = service.build_state().await.unwrap();
        assert_eq!(state.conflicts.len(), 1, "conflict restored");
        let stages = out(&exec, dir.path(), &["ls-files", "-u", "--", "old.txt"]).await;
        assert_eq!(stages.lines().count(), 3);
        assert!(fs::read_to_string(dir.path().join("old.txt"))
            .unwrap()
            .contains("<<<<<<<"));
    }

    #[tokio::test]
    async fn ignore_and_delete_files_via_service() {
        let dir = TempDir::new("svc-files");
        let shelf_dir = TempDir::new("svc-files-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("junk.artifact"), "junk\n").unwrap();
        service.refresh().await.unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let junk_key = change_key(&root, "junk.artifact");
        let a_key = change_key(&root, "a.txt");

        // junk.log is unversioned → ignore writes it into .gitignore.
        service.ignore(std::slice::from_ref(&junk_key)).unwrap();
        assert!(fs::read_to_string(dir.path().join(".gitignore"))
            .unwrap()
            .contains("/junk.artifact"));

        // The file may become a directory after confirmation but before the
        // unlink. The stale status must not authorize deleting its children.
        let replacement = dir.path().join("junk.artifact");
        fs::rename(&replacement, dir.path().join("saved")).unwrap();
        fs::create_dir(&replacement).unwrap();
        fs::write(replacement.join("keep"), "unconfirmed").unwrap();
        assert!(service
            .delete_files(std::slice::from_ref(&junk_key))
            .is_err());
        assert_eq!(fs::read(replacement.join("keep")).unwrap(), b"unconfirmed");
        fs::rename(&replacement, dir.path().join("preserved")).unwrap();
        fs::rename(dir.path().join("saved"), &replacement).unwrap();

        // Delete the unversioned file from disk.
        service.delete_files(&[junk_key]).unwrap();
        assert!(!dir.path().join("junk.artifact").exists());

        // Remove a.txt from VCS: it stays on disk, unversioned again.
        service.remove_from_vcs(&[a_key]).await.unwrap();
        service.refresh().await.unwrap();
        let state = service.build_state().await.unwrap();
        assert!(state.unversioned.iter().any(|c| c.path == "a.txt"));
        assert!(dir.path().join("a.txt").exists());
    }

    /// `git config` booleans: the accepted true spellings only.
    #[test]
    fn git_config_booleans_are_parsed() {
        for value in ["true", "TRUE", "yes", "on", "1", " true "] {
            assert!(config_bool(value), "{value} is true");
        }
        for value in ["false", "no", "off", "0", "", "maybe"] {
            assert!(!config_bool(value), "{value} is false");
        }
    }

    /// `identity` reports the values the next commit will use, including the
    /// signing configuration.
    #[tokio::test]
    async fn identity_reads_the_git_configuration() {
        let dir = TempDir::new("svc-identity");
        let shelf_dir = TempDir::new("svc-identity-shelf");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        let service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;

        // init_repo configures user.name / user.email and disables gpgsign.
        let identity = service.identity().await.unwrap();
        assert_eq!(identity.name, "Test");
        assert_eq!(identity.email, "test@example.com");
        assert!(!identity.signing_enabled);
        assert_eq!(identity.signing_key, None);
        assert_eq!(identity.gpg_format, None);

        for (key, value) in [
            ("commit.gpgsign", "yes"),
            ("user.signingkey", "ABCD1234"),
            ("gpg.format", "ssh"),
        ] {
            exec.run(Some(dir.path()), &["config", key, value])
                .await
                .unwrap();
        }
        let identity = service.identity().await.unwrap();
        assert!(identity.signing_enabled);
        assert_eq!(identity.signing_key.as_deref(), Some("ABCD1234"));
        assert_eq!(identity.gpg_format.as_deref(), Some("ssh"));

        // An empty `user.name` is reported as-is (the UI warns about it).
        exec.run(Some(dir.path()), &["config", "user.name", ""])
            .await
            .unwrap();
        assert_eq!(service.identity().await.unwrap().name, "");
    }

    /// A failing `pre-commit` hook fails the commit with `hook_failed`, and
    /// `no_verify: true` skips it ("Skip Hooks & Retry").
    #[cfg(unix)]
    #[tokio::test]
    async fn failing_pre_commit_hook_is_reported_and_no_verify_retries() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("svc-hook");
        let shelf_dir = TempDir::new("svc-hook-shelf");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let hooks = dir.path().join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\necho 'blocked by pre-commit' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a2\n").unwrap();
        service.refresh().await.unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let key = change_key(&root, "a.txt");

        let head = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let index = out(&exec, dir.path(), &["ls-files", "--stage"]).await;
        // Default: the hook rejects the commit.
        let outcome = service
            .commit("hooked", false, None, std::slice::from_ref(&key))
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(outcome.hook_failed, "{outcome:?}");
        assert!(outcome
            .error
            .as_deref()
            .unwrap_or("")
            .contains("pre-commit"));
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "init"
        );

        // A silent hook is still recognized (an executable hook is active).
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        let outcome = service
            .commit("hooked", false, None, std::slice::from_ref(&key))
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(outcome.hook_failed, "{outcome:?}");
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "init"
        );

        assert_eq!(out(&exec, dir.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            out(&exec, dir.path(), &["ls-files", "--stage"]).await,
            index
        );
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a2\n");
        assert!(outcome.push_targets.is_empty());

        // "Skip Hooks & Retry (--no-verify)" commits.
        let outcome = service
            .commit_with_target(
                "hooked",
                false,
                None,
                None,
                &[key],
                false,
                CommitIntent {
                    no_verify: true,
                    retry_token: outcome.retry_token.as_deref(),
                    push: false,
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert!(!outcome.hook_failed);
        assert!(outcome.retry_token.is_none());
        assert_eq!(out(&exec, dir.path(), &["rev-parse", "HEAD^"]).await, head);
        assert_eq!(outcome.push_targets.len(), 1);
        assert_eq!(outcome.push_targets[0].root, root);
        assert_eq!(
            outcome.push_targets[0].head,
            out(&exec, dir.path(), &["rev-parse", "HEAD"]).await
        );
        assert_eq!(
            out(&exec, dir.path(), &["log", "-1", "--format=%s"]).await,
            "hooked"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stale_hook_retry_never_bypasses_hooks_after_external_head_change() {
        use std::os::unix::fs::PermissionsExt;

        let parent = TempDir::new("svc-hook-retry");
        let a = parent.path().join("alpha");
        let b = parent.path().join("beta");
        let exec = test_executor();
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        for dir in [&a, &b] {
            fs::create_dir_all(dir).unwrap();
            init_repo(&exec, dir).await;
            fs::write(dir.join("f.txt"), "one\n").unwrap();
            commit_all(&exec, dir, "init").await;
            fs::write(dir.join("f.txt"), "two\n").unwrap();
            manager.open(dir).await.unwrap().unwrap();
        }
        let mut service = CommitService::new(
            exec.clone(),
            manager,
            Arc::new(Store::open_in_memory().unwrap()),
            parent.path().join("shelf"),
            "test",
        )
        .unwrap();
        let hook = b.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho 'pre-commit refused' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let keys = [change_key(b.to_str().unwrap(), "f.txt")];
        let head_a = out(&exec, &a, &["rev-parse", "HEAD"]).await;
        let index_a = out(&exec, &a, &["ls-files", "--stage"]).await;
        let rejected = service.commit("draft", false, None, &keys).await.unwrap();
        assert!(rejected.hook_failed);
        // Keep the selected file and the UI unchanged; advance HEAD outside the app.
        exec.run(
            Some(&b),
            &["commit", "--allow-empty", "--no-verify", "-m", "external"],
        )
        .await
        .unwrap();
        let head_b = out(&exec, &b, &["rev-parse", "HEAD"]).await;
        let index_b = out(&exec, &b, &["ls-files", "--stage"]).await;
        fn retry(token: &str) -> CommitIntent<'_> {
            CommitIntent {
                push: false,
                no_verify: true,
                retry_token: Some(token),
                ..CommitIntent::default()
            }
        }
        let first_token = rejected.retry_token.unwrap();
        let stale = service
            .commit_with_target(
                "draft",
                false,
                None,
                None,
                &keys,
                false,
                retry(&first_token),
            )
            .await
            .unwrap();
        assert!(!stale.ok, "stale retry committed on a different HEAD");
        assert_eq!(stale.error.as_deref(), Some(STALE_RETRY));
        assert!(stale.retry_token.is_none());
        let rejected_again = service.commit("draft", false, None, &keys).await.unwrap();
        assert!(rejected_again.hook_failed);
        let fresh = rejected_again.retry_token.unwrap();
        assert_ne!(fresh, first_token);
        let tampered = service
            .commit_with_target("draft", false, None, None, &keys, false, retry("forged"))
            .await
            .unwrap();
        assert_eq!(tampered.error.as_deref(), Some(STALE_RETRY));
        let replay = service
            .commit_with_target("draft", false, None, None, &keys, false, retry(&fresh))
            .await
            .unwrap();
        assert_eq!(replay.error.as_deref(), Some(STALE_RETRY));
        let peer_keys = [change_key(a.to_str().unwrap(), "f.txt")];
        for reason in [
            "push", "root", "message", "amend", "branch", "expiry", "options",
        ] {
            let rejected = service.commit("draft", false, None, &keys).await.unwrap();
            let mut intent = retry(rejected.retry_token.as_deref().unwrap());
            match reason {
                "push" => intent.push = true,
                "branch" => {
                    exec.run(Some(&b), &["checkout", "-b", "same-head"])
                        .await
                        .unwrap();
                }
                "expiry" => {
                    service.pending_retry.as_mut().unwrap().issued -= Duration::from_secs(301)
                }
                "options" => service
                    .set_options(&CommitOptionsState {
                        sign_off: true,
                        ..default_options()
                    })
                    .unwrap(),
                _ => {}
            }
            let changed = service
                .commit_with_target(
                    if reason == "message" {
                        "other"
                    } else {
                        "draft"
                    },
                    reason == "amend",
                    None,
                    None,
                    if reason == "root" { &peer_keys } else { &keys },
                    false,
                    intent,
                )
                .await
                .unwrap();
            assert_eq!(changed.error.as_deref(), Some(STALE_RETRY), "{reason}");
            assert!(changed.retry_token.is_none());
        }
        let raw = service
            .commit_with_target(
                "draft",
                false,
                None,
                None,
                &keys,
                false,
                CommitIntent {
                    no_verify: true,
                    ..CommitIntent::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(raw.error.as_deref(), Some(STALE_RETRY));
        assert_eq!(out(&exec, &b, &["rev-parse", "HEAD"]).await, head_b);
        assert_eq!(out(&exec, &b, &["ls-files", "--stage"]).await, index_b);
        assert_eq!(out(&exec, &a, &["rev-parse", "HEAD"]).await, head_a);
        assert_eq!(out(&exec, &a, &["ls-files", "--stage"]).await, index_a);
        for dir in [&a, &b] {
            assert_eq!(fs::read(dir.join("f.txt")).unwrap(), b"two\n");
        }
    }

    /// Multi-repo commit: when the first repository commits and a later one
    /// fails, the outcome names both and the state is refreshed (the view
    /// must not show the landed commit as pending).
    #[cfg(unix)]
    #[tokio::test]
    async fn partial_multi_repo_commit_reports_the_repositories_that_landed() {
        use std::os::unix::fs::PermissionsExt;

        let parent = TempDir::new("svc-partial");
        let repo_a = parent.path().join("alpha");
        let repo_b = parent.path().join("beta");
        let exec = test_executor();
        for dir in [&repo_a, &repo_b] {
            fs::create_dir_all(dir).unwrap();
            init_repo(&exec, dir).await;
            fs::write(dir.join("f.txt"), "one\n").unwrap();
            commit_all(&exec, dir, "init").await;
            fs::write(dir.join("f.txt"), "two\n").unwrap();
        }
        let hooks = repo_b.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("pre-commit");
        fs::write(&hook, "#!/bin/sh\necho 'policy failure' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

        let shelf_dir = TempDir::new("svc-partial-shelf");
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        manager.open(&repo_a).await.unwrap().unwrap();
        manager.open(&repo_b).await.unwrap().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut service = CommitService::new(
            exec.clone(),
            manager,
            store,
            shelf_dir.path().to_path_buf(),
            "test",
        )
        .unwrap();

        let root_a = repo_a.to_string_lossy().into_owned();
        let root_b = repo_b.to_string_lossy().into_owned();
        // The webview persists the message draft before running the commit.
        service.save_draft("both").unwrap();
        let keys = [change_key(&root_a, "f.txt"), change_key(&root_b, "f.txt")];
        let outcome = service.commit("both", false, None, &keys).await.unwrap();

        assert!(!outcome.ok);
        assert!(outcome.hook_failed, "{outcome:?}");
        assert!(outcome.retry_token.is_none());
        let error = outcome.error.clone().unwrap_or_default();
        assert_eq!(outcome.committed_roots, vec![root_a.clone()]);
        assert!(error.contains(&root_a), "names the committed repo: {error}");
        assert!(error.contains("beta"), "names the failing repo: {error}");
        assert!(
            error.contains("policy failure"),
            "keeps git's message: {error}"
        );

        // alpha landed, beta did not.
        assert_eq!(
            out(&exec, &repo_a, &["log", "-1", "--format=%s"]).await,
            "both"
        );
        assert_eq!(
            out(&exec, &repo_b, &["rev-list", "--count", "HEAD"]).await,
            "1"
        );

        // The refreshed state no longer lists alpha's committed change.
        let state = service.build_state().await.unwrap();
        let still_pending = state
            .changelists
            .iter()
            .flat_map(|list| list.changes.iter())
            .any(|c| c.root == root_a && c.path == "f.txt");
        assert!(!still_pending, "the committed repo was refreshed");
        // The draft is kept for a retry once the failing repo is fixed.
        assert_eq!(service.draft().unwrap(), "both");
    }

    #[tokio::test]
    async fn commit_outcome_identifies_only_repositories_that_were_committed() {
        let parent = TempDir::new("svc-commit-roots");
        let repo_a = parent.path().join("alpha");
        let repo_b = parent.path().join("beta");
        let exec = test_executor();
        for dir in [&repo_a, &repo_b] {
            fs::create_dir_all(dir).unwrap();
            init_repo(&exec, dir).await;
            fs::write(dir.join("file"), "before\n").unwrap();
            commit_all(&exec, dir, "initial").await;
            fs::write(dir.join("file"), "after\n").unwrap();
        }
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        manager.open(&repo_a).await.unwrap().unwrap();
        manager.open(&repo_b).await.unwrap().unwrap();
        let shelf = TempDir::new("svc-commit-roots-shelf");
        let mut service = CommitService::new(
            exec.clone(),
            manager,
            Arc::new(Store::open_in_memory().unwrap()),
            shelf.path().to_path_buf(),
            "test",
        )
        .unwrap();
        let root_a = repo_a.to_string_lossy().into_owned();
        let root_b = repo_b.to_string_lossy().into_owned();
        let tip_b = out(&exec, &repo_b, &["rev-parse", "HEAD"]).await;
        let branch_b = out(&exec, &repo_b, &["branch", "--show-current"]).await;
        let amend_b = CommitIntent {
            expected_amend_head: Some(&tip_b),
            expected_amend_branch: Some(&branch_b),
            ..CommitIntent::default()
        };
        let mismatch = service
            .commit_with_target(
                "wrong repo",
                true,
                Some(&tip_b),
                Some(&root_b),
                &[change_key(&root_a, "file")],
                false,
                amend_b,
            )
            .await
            .unwrap();
        assert!(!mismatch.ok);
        assert_eq!(
            out(&exec, &repo_a, &["log", "-1", "--format=%s"]).await,
            "initial"
        );
        // The keyboard route supplies only checked keys. A staged sibling and a
        // same-named file in another root must not enter this commit or Push review.
        let head_a = out(&exec, &repo_a, &["rev-parse", "HEAD"]).await;
        let head_b = out(&exec, &repo_b, &["rev-parse", "HEAD"]).await;
        let index_b = out(&exec, &repo_b, &["ls-files", "--stage"]).await;
        fs::write(repo_a.join("unchecked"), b"indexed\n").unwrap();
        exec.run(Some(&repo_a), &["add", "unchecked"])
            .await
            .unwrap();
        fs::write(repo_a.join("unchecked"), b"local\n").unwrap();
        let outcome = service
            .commit("only alpha", false, None, &[change_key(&root_a, "file")])
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(outcome.committed_roots, vec![root_a.clone()]);
        assert_eq!(out(&exec, &repo_a, &["rev-parse", "HEAD^"]).await, head_a);
        assert_eq!(
            out(
                &exec,
                &repo_a,
                &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
            )
            .await,
            "file"
        );
        assert_eq!(out(&exec, &repo_a, &["show", "HEAD:file"]).await, "after");
        assert_eq!(
            out(&exec, &repo_a, &["show", ":unchecked"]).await,
            "indexed"
        );
        assert_eq!(fs::read(repo_a.join("unchecked")).unwrap(), b"local\n");
        assert_eq!(out(&exec, &repo_b, &["rev-parse", "HEAD"]).await, head_b);
        assert_eq!(out(&exec, &repo_b, &["ls-files", "--stage"]).await, index_b);
        assert_eq!(fs::read(repo_b.join("file")).unwrap(), b"after\n");
        assert_eq!(
            outcome.push_targets,
            vec![CommitPushTarget {
                root: root_a,
                branch: out(&exec, &repo_a, &["branch", "--show-current"]).await,
                head: out(&exec, &repo_a, &["rev-parse", "HEAD"]).await,
            }]
        );
        assert_eq!(
            out(&exec, &repo_a, &["log", "-1", "--format=%s"]).await,
            "only alpha"
        );
        assert_eq!(
            out(&exec, &repo_b, &["log", "-1", "--format=%s"]).await,
            "initial"
        );
        let ambiguous = service.commit("amended", true, None, &[]).await.unwrap();
        assert!(!ambiguous.ok);
        assert_eq!(
            out(&exec, &repo_a, &["log", "-1", "--format=%s"]).await,
            "only alpha"
        );
        let amended = service
            .commit_with_target(
                "beta amended",
                true,
                Some(&tip_b),
                Some(&root_b),
                &[],
                false,
                amend_b,
            )
            .await
            .unwrap();
        assert!(amended.ok, "{amended:?}");
        assert_eq!(amended.committed_roots, vec![root_b]);
        assert_eq!(
            out(&exec, &repo_a, &["log", "-1", "--format=%s"]).await,
            "only alpha"
        );
        assert_eq!(
            out(&exec, &repo_b, &["log", "-1", "--format=%s"]).await,
            "beta amended"
        );
    }

    /// `remove_from_vcs` rejects keys whose path escapes the repository, names
    /// the git metadata directory (any case) or looks like a git option.
    #[tokio::test]
    async fn remove_from_vcs_rejects_unsafe_keys() {
        let dir = TempDir::new("svc-rm-unsafe");
        let shelf_dir = TempDir::new("svc-rm-unsafe-shelf");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let mut service = service_with_repo(&exec, dir.path(), shelf_dir.path()).await;
        let root = dir.path().to_string_lossy().into_owned();

        for path in ["../a.txt", ".git/config", ".GIT/config", "/abs.txt", "-rf"] {
            let err = service
                .remove_from_vcs(&[change_key(&root, path)])
                .await
                .expect_err(path);
            assert!(matches!(err, CoreError::Invalid(_)), "{path:?} → {err:?}");
        }
        assert!(dir.path().join(".git/config").exists());

        // A normal path still works.
        service
            .remove_from_vcs(&[change_key(&root, "a.txt")])
            .await
            .unwrap();
        service.refresh().await.unwrap();
        let state = service.build_state().await.unwrap();
        assert!(state.unversioned.iter().any(|c| c.path == "a.txt"));
    }
}
