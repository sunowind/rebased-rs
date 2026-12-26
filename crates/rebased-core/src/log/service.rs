//! Multi-tab log service — port of the host side of `features/log/logTab.ts`
//! and `index.ts` (Wave 2, P1-C).
//!
//! [`LogService`] manages the open [`LogTab`]s (namespace-level `log.*`:
//! `openTab` / `closeTab`), [`LogTab`] serves the instance RPC methods of
//! one tab (scope `log:<tabId>`, 1:1 with the frontend's `LogTabView`):
//! `rows`, `details`, `context`, `containingBranches`, `signatures`,
//! `cherryPicked`, `myBranches`, `authors`, `findCommit`, `setFilters`,
//! `setOptions`, `setSettings`, `refresh`, `fileDiff`. UI settings persist
//! through `Store::get_kv`/`set_kv` and are broadcast to all tabs. The
//! standalone facades `diff.getDiff`, `blame.blameFile` and
//! `blame.fileContent` (docs/CONTRACTS.md §7 + P1-D contract declaration)
//! are served without a tab.
//!
//! Events (`refresh`, `selectCommit`, `settings`, `loading`, `signature`,
//! `optionsChanged`, `filtersReset`) are broadcast via
//! [`LogService::subscribe_events`]; the host layer forwards them as
//! `rpc:evt` events scoped to `log:<tabId>`. Host-side dialogs and window
//! actions (`pickBranches`, `pickPaths`, `pickDate`, `input`, `openDiff`,
//! `openBlame`, `action`) and the `action { command, args }` table are UI
//! decisions of the Tauri glue, not of this core.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use rebased_types::log::{LogColumnWidths, LogColumns, LogRepo};
use rebased_types::{
    BlameLine, CommitDetails, ContextInfo, DetailsResult, DiffPreviewLocation, FileDiffResult,
    LogCompare, LogFilters, LogInit, LogMe, LogMode, LogOptions, LogUiSettings, RefreshEvent,
    RepoHead, RevRange, RowData, RowsResult, SignatureInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

use crate::env::ShellEnv;
use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::log::blame::{self, BlameOptions};
use crate::log::details::{
    commit_web_url, containing_branches, load_changes, load_changes_to_parents, load_details,
    load_signatures,
};
use crate::log::file_diff::{self, file_diff as compute_file_diff};
use crate::log::filters::filters_title;
use crate::log::model::{page_rows, repo_head, LogModel};
use crate::log::stream::ConsoleSink;
use crate::repo::{Repository, RepositoryManager};
use crate::store::Store;

/// KV key of the shared log UI settings (`ideagittool.log.ui` of the
/// reference).
pub const LOG_SETTINGS_KV_KEY: &str = "log.ui";

/// `DEFAULT_LOG_SETTINGS` of the reference `logProtocol.ts`.
pub fn default_log_settings() -> LogUiSettings {
    LogUiSettings {
        // The top toolbar already hosts the floating branches popup, so the built-in branches pane
        // starts collapsed: the commit graph gets the full width (the left stripe re-opens it, and the
        // choice is persisted with the rest of the log UI settings).
        show_branches: false,
        columns: LogColumns {
            author: true,
            date: true,
            hash: false,
            signature: false,
        },
        column_widths: LogColumnWidths {
            author: 120,
            date: 140,
            hash: 80,
            signature: 28,
        },
        compact_refs: true,
        show_tag_names: false,
        show_long_edges: false,
        prefer_commit_date: false,
        refs_on_left: false,
        show_details: true,
        show_root_names: false,
        highlight_my_commits: false,
        highlight_merge_commits: false,
        highlight_current_branch: true,
        changes_group_by_directory: true,
        changes_group_by_repository: true,
        show_only_affected_changes: false,
        show_diff_preview: false,
        diff_preview_location: DiffPreviewLocation::Bottom,
        diff_unified: false,
        diff_collapse_unchanged: true,
        diff_preview_size: 300,
        branches_group_by_directory: true,
        branches_group_by_repository: true,
        branches_show_tags: false,
        branches_single_click_filter: false,
        branches_single_click_navigate: true,
        show_my_branches: false,
        right_width: 360,
        branches_width: 220,
    }
}

/// Result of the instance `setFilters` method.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetFiltersResult {
    pub total: u32,
    pub done: bool,
    pub title: String,
    pub gen: u32,
}

/// Result of the instance `setOptions` method.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetOptionsResult {
    pub total: u32,
    pub done: bool,
    pub gen: u32,
}

/// Result of `findCommit` (the host maps "not found" to `null`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundCommit {
    pub index: u32,
    pub hash: String,
}

/// Event of one log tab, broadcast on [`LogService::subscribe_events`].
#[derive(Debug, Clone)]
pub enum LogTabEvent {
    /// `refresh`: repository state refreshed; the webview resets its cache.
    Refresh { tab_id: String, event: RefreshEvent },
    /// `selectCommit`: the host asks the webview to select a commit.
    SelectCommit {
        tab_id: String,
        hash: String,
        index: u32,
        total: u32,
    },
    /// `settings`: shared UI settings changed.
    Settings {
        tab_id: String,
        settings: LogUiSettings,
    },
    /// `loading`: host background loading indicator.
    Loading { tab_id: String, loading: bool },
    /// `signature`: signature info pushed incrementally.
    Signature {
        tab_id: String,
        signatures: HashMap<String, SignatureInfo>,
    },
    /// `optionsChanged`: host-side options change pushed back.
    OptionsChanged {
        tab_id: String,
        options: LogOptions,
        total: u32,
        done: bool,
        gen: u32,
    },
    /// `filtersReset`: host-side filter reset pushed back.
    FiltersReset { tab_id: String, filters: LogFilters },
    /// Startup command of a streaming `git log` process. The
    /// `GitExecutor` has no public console-inject API, so the host layer
    /// bridges these into the Git console (`app` / `console` events).
    Console(rebased_types::ConsoleLineEvent),
}

struct ServiceInner {
    exec: GitExecutor,
    repos: Arc<RepositoryManager>,
    store: Option<Arc<Store>>,
    shell_env: ShellEnv,
    tabs: Mutex<HashMap<String, Arc<LogTab>>>,
    event_tx: broadcast::Sender<LogTabEvent>,
    settings: Mutex<LogUiSettings>,
    counter: AtomicU32,
}

/// Request of [`LogService::open_tab`] (namespace-level `log.openTab`).
pub struct OpenTabRequest {
    pub mode: LogMode,
    /// Ordered repository roots; the first is the tab's primary repository.
    pub repo_roots: Vec<String>,
    /// Show all open repositories in one log (IntelliJ multi-root log).
    pub multi: bool,
    pub filters: LogFilters,
    pub options: LogOptions,
    /// For compare tabs: the two refs.
    pub compare: Option<LogCompare>,
    /// Hash to select after loading.
    pub select: Option<String>,
}

struct TabState {
    mode: LogMode,
    history_file: Option<String>,
    root: String,
    multi: bool,
    filters: LogFilters,
    options: LogOptions,
    compare: Option<LogCompare>,
    compare_range: Option<String>,
    select: Option<String>,
}

struct TabInner {
    repos: Vec<Arc<Repository>>,
    state: TabState,
    model: LogModel,
    me: LogMe,
    signature_cache: HashMap<String, SignatureInfo>,
}

impl TabInner {
    /// The reference's computed `multi` flag.
    fn multi(&self) -> bool {
        self.state.multi && self.repos.len() > 1
    }

    fn title(&self) -> String {
        match self.state.mode {
            LogMode::History => format!("History: {}", filters_title(&self.state.filters)),
            LogMode::Compare if self.state.compare.is_some() => {
                let c = self.state.compare.as_ref().expect("checked");
                fn label(revision: &str) -> &str {
                    revision
                        .strip_prefix("refs/heads/")
                        .or_else(|| revision.strip_prefix("refs/remotes/"))
                        .unwrap_or(revision)
                }
                format!("{} vs {}", label(&c.ref_name), label(&c.with))
            }
            _ => {
                let t = filters_title(&self.state.filters);
                if t.is_empty() {
                    "Log".to_string()
                } else {
                    format!("Log: {t}")
                }
            }
        }
    }

    fn repo_infos(&self) -> Vec<LogRepo> {
        self.repos
            .iter()
            .enumerate()
            .map(|(i, repo)| LogRepo {
                root: repo.root().to_string_lossy().into_owned(),
                name: repo.name().to_string(),
                head: repo_head(repo),
                color: i as u32,
            })
            .collect()
    }

    fn all_refs(&self) -> Vec<rebased_types::Ref> {
        if !self.multi() {
            return self.repos[0].refs();
        }
        let mut out = Vec::new();
        for repo in &self.repos {
            let root = repo.root().to_string_lossy().into_owned();
            for mut r in repo.refs() {
                r.root = Some(root.clone());
                out.push(r);
            }
        }
        out
    }

    fn head(&self) -> RepoHead {
        repo_head(&self.repos[0])
    }

    fn init_data(&self, tab_id: &str, settings: LogUiSettings) -> LogInit {
        LogInit {
            tab_id: tab_id.to_string(),
            mode: self.state.mode,
            title: self.title(),
            repos: self.repo_infos(),
            multi: self.multi(),
            root: self.state.root.clone(),
            refs: self.all_refs(),
            head: self.head(),
            filters: self.state.filters.clone(),
            options: self.state.options.clone(),
            settings,
            me: self.me.clone(),
            compare: self.state.compare.clone(),
            select: self.state.select.clone(),
        }
    }

    /// Index into `repos` of the repository that shows `hash` (the primary
    /// one when unknown).
    fn repo_of(&self, hash: &str) -> usize {
        if hash.is_empty() || !self.multi() {
            return 0;
        }
        if let Some(root) = self.model.root_of(hash) {
            if let Some(i) = self
                .repos
                .iter()
                .position(|r| r.root().to_string_lossy() == root)
            {
                return i;
            }
        }
        0
    }

    fn repo_by_root(&self, root: Option<&str>) -> usize {
        match root {
            Some(root) => self
                .repos
                .iter()
                .position(|r| r.root().to_string_lossy() == root)
                .unwrap_or(0),
            None => 0,
        }
    }

    /// Loaded parents of a commit (None when the commit is not loaded).
    fn parents_of(&self, hash: &str) -> Option<Vec<String>> {
        let i = self.model.index_of(hash);
        if i < 0 {
            return None;
        }
        self.model
            .rows()
            .get(i as usize)
            .map(|r| r.commit.parents.clone())
    }

    /// Groups hashes by their repository, first appearance order.
    fn group_by_repo(&self, hashes: &[String]) -> Vec<(usize, Vec<String>)> {
        let mut groups: Vec<(usize, Vec<String>)> = Vec::new();
        for h in hashes {
            let idx = self.repo_of(h);
            match groups.iter_mut().find(|(i, _)| *i == idx) {
                Some((_, list)) => list.push(h.clone()),
                None => groups.push((idx, vec![h.clone()])),
            }
        }
        groups
    }

    /// Restarts the model with the current state (the reference's
    /// `reset()`).
    async fn reset_model(&mut self) -> Result<(), CoreError> {
        // `meAuthors()`: the email, else the name.
        let mut me_authors = Vec::new();
        if !self.me.email.is_empty() {
            me_authors.push(self.me.email.clone());
        } else if !self.me.name.is_empty() {
            me_authors.push(self.me.name.clone());
        }
        // Compare endpoints are immutable tab state, not a user-editable
        // Branch filter. Path/date/user/text filters narrow this range.
        let mut filters = self.state.filters.clone();
        if let Some(range) = &self.state.compare_range {
            filters.branches = vec![range.clone()];
        }
        self.model
            .reset(&filters, &self.state.options, Some(&me_authors))
            .await
    }
}

/// Host side of one log tab (main log, extra tab, file history or branch
/// comparison). All instance methods serialize on the tab's inner lock, so
/// `rows` never mixes rows of two generations, like the reference's
/// in-flight reset gate.
pub struct LogTab {
    id: String,
    shared: Arc<ServiceInner>,
    inner: AsyncMutex<TabInner>,
    event_tx: broadcast::Sender<LogTabEvent>,
}

impl LogTab {
    fn emit(&self, event: LogTabEvent) {
        let _ = self.event_tx.send(event);
    }

    fn exec(&self) -> &GitExecutor {
        &self.shared.exec
    }

    pub async fn is_file_history(&self) -> bool {
        self.inner.lock().await.state.mode == LogMode::History
    }

    /// A branch can be outside the filtered commit page, but must still
    /// belong to the same open repository instance in this Log tab.
    pub async fn contains_repository(&self, repo: &Arc<Repository>) -> bool {
        self.inner
            .lock()
            .await
            .repos
            .iter()
            .any(|r| Arc::ptr_eq(r, repo))
    }

    /// Writes require a loaded row, never the primary-repository fallback of read-only lookups.
    pub async fn loaded_commit_root(&self, hash: &str) -> Option<String> {
        self.inner.lock().await.model.root_of(hash)
    }

    /// A write launched from a Log row must never fall back to the primary
    /// repository when the row disappeared or the caller chose another root.
    pub async fn loaded_repository(&self, hash: &str) -> Option<Arc<Repository>> {
        let inner = self.inner.lock().await;
        let root = inner.model.root_of(hash)?;
        inner
            .repos
            .iter()
            .find(|repo| repo.root() == Path::new(&root))
            .cloned()
    }

    /// Exact file bound when opening a single-repository File History tab.
    /// If filters no longer show that single file, do not offer a write target.
    pub async fn history_file(&self) -> Option<(String, String)> {
        let inner = self.inner.lock().await;
        let path = inner.state.history_file.as_ref()?;
        (inner.state.filters.paths.as_slice() == [path.as_str()])
            .then(|| (inner.state.root.clone(), path.clone()))
    }

    /// `rows { start, count }`.
    pub async fn rows(&self, start: u32, count: u32) -> RowsResult {
        let show_long_edges = self.shared.settings.lock().unwrap().show_long_edges;
        let mut inner = self.inner.lock().await;
        let multi = inner.multi();
        let ahead = inner
            .model
            .load_ahead(start as usize, count as usize, show_long_edges);
        inner.model.ensure(ahead).await;
        let mut rows: Vec<RowData> = Vec::new();
        let gen = page_rows(
            &inner.model,
            start as usize,
            count as usize,
            show_long_edges,
            multi,
            &mut rows,
        );
        RowsResult {
            start,
            rows,
            total: inner.model.rows().len() as u32,
            done: inner.model.done(),
            error: inner.model.error().map(String::from),
            gen,
        }
    }

    /// `details { hashes, toParents }`.
    pub async fn details(
        &self,
        hashes: &[String],
        to_parents: bool,
    ) -> Result<DetailsResult, CoreError> {
        if hashes.is_empty() {
            return Err(CoreError::Invalid("details: no hashes".into()));
        }
        let inner = self.inner.lock().await;
        let mut ordered: Vec<String> = hashes.to_vec();
        ordered.sort_by_key(|h| inner.model.index_of(h));

        let groups = inner.group_by_repo(&ordered);
        if groups.len() > 1 {
            let mut details: Vec<CommitDetails> = Vec::new();
            let mut changes = Vec::new();
            let mut revs: HashMap<String, RevRange> = HashMap::new();
            for (repo_idx, list) in &groups {
                let repo = &inner.repos[*repo_idx];
                let capped: Vec<String> = list.iter().take(50).cloned().collect();
                details.extend(load_details(self.exec(), repo.root(), &capped).await?);
                let (group_changes, left, right) =
                    load_changes(self.exec(), repo.root(), list, |h| inner.parents_of(h)).await?;
                changes.extend(group_changes);
                revs.insert(
                    repo.root().to_string_lossy().into_owned(),
                    RevRange { left, right },
                );
            }
            details.sort_by_key(|d| inner.model.index_of(&d.hash));
            let first = revs
                .get(
                    &inner.repos[inner.repo_of(&ordered[0])]
                        .root()
                        .to_string_lossy()
                        .into_owned(),
                )
                .cloned()
                .unwrap_or(RevRange {
                    left: crate::log::details::EMPTY_TREE.to_string(),
                    right: ordered[0].clone(),
                });
            return Ok(DetailsResult {
                details,
                changes,
                left: first.left,
                right: first.right,
                revs: Some(revs),
                to_parents: None,
            });
        }

        let repo = &inner.repos[inner.repo_of(&ordered[0])];
        let capped: Vec<String> = ordered.iter().take(50).cloned().collect();
        let details = load_details(self.exec(), repo.root(), &capped).await?;
        // Path-limited history rewrites graph parents, skipping commits that
        // did not touch the path. A single revision's files must instead be
        // compared against its actual parent from the unfiltered git show.
        let history_commit = if inner.state.mode == LogMode::History && ordered.len() == 1 {
            let selected = details
                .first()
                .filter(|d| d.hash == ordered[0])
                .ok_or_else(|| CoreError::Invalid("File History revision is unavailable".into()))?;
            if selected.parents.is_empty() {
                // %P also hides parents at a shallow boundary. Only an actual
                // root may be shown as a diff against the empty tree.
                let raw = self
                    .exec()
                    .run(Some(repo.root()), &["cat-file", "commit", &selected.hash])
                    .await?;
                if raw
                    .stdout_utf8()
                    .lines()
                    .take_while(|line| !line.is_empty())
                    .any(|line| line.starts_with("parent "))
                {
                    return Err(CoreError::Invalid(
                        "The selected commit's parent is unavailable; deepen the repository first"
                            .into(),
                    ));
                }
            }
            Some(selected)
        } else {
            None
        };
        let parents_of = |hash: &str| match history_commit {
            Some(commit) => Some(commit.parents.clone()),
            None => inner.parents_of(hash),
        };
        let (changes, left, right) =
            load_changes(self.exec(), repo.root(), &ordered, parents_of).await?;
        let mut to_parents_result = None;
        if to_parents && ordered.len() == 1 {
            if let Some(parents) = parents_of(&ordered[0]) {
                if parents.len() > 1 {
                    to_parents_result = Some(
                        load_changes_to_parents(self.exec(), repo.root(), &ordered[0], &parents)
                            .await?,
                    );
                }
            }
        }
        Ok(DetailsResult {
            details,
            changes,
            left,
            right,
            revs: None,
            to_parents: to_parents_result,
        })
    }

    /// `context { hashes }`.
    pub async fn context(&self, hashes: &[String]) -> Result<ContextInfo, CoreError> {
        let inner = self.inner.lock().await;
        let repo = &inner.repos[inner.repo_of(hashes.first().map(String::as_str).unwrap_or(""))];
        let info = repo.info();
        let mixed_roots = inner.group_by_repo(hashes).len() > 1;
        let mut in_head = !info.empty && !mixed_roots;
        let mut pushed = false;
        let mut has_merges = false;
        for h in hashes {
            if in_head && !is_ancestor(self.exec(), repo.root(), h, "HEAD").await? {
                in_head = false;
            }
            if !mixed_roots
                && info.upstream.is_some()
                && is_ancestor(self.exec(), repo.root(), h, "@{upstream}").await?
            {
                pushed = true;
            }
            if inner.parents_of(h).is_some_and(|parents| parents.len() > 1) {
                has_merges = true;
            }
        }
        let root_str = repo.root().to_string_lossy().into_owned();
        let refs = if hashes.len() == 1 {
            repo.refs()
                .iter()
                .filter(|r| r.hash == hashes[0])
                .map(|r| {
                    let mut r = r.clone();
                    r.root = Some(root_str.clone());
                    r
                })
                .collect()
        } else {
            Vec::new()
        };
        let web_url = if hashes.len() == 1 {
            commit_web_url(&repo.remotes(), &hashes[0])
        } else {
            None
        };
        Ok(ContextInfo {
            in_head,
            pushed,
            has_merges,
            is_head: hashes.len() == 1 && info.head_hash.as_deref() == Some(hashes[0].as_str()),
            refs,
            web_url,
            operation: info.operation,
            mixed_roots: Some(mixed_roots),
            has_remote_branches: Some(
                repo.refs()
                    .iter()
                    .any(|r| r.ref_type == rebased_types::RefType::Remote),
            ),
        })
    }

    /// `containingBranches { hash, root }`.
    pub async fn containing_branches(
        &self,
        hash: &str,
        root: Option<&str>,
    ) -> Result<Vec<String>, CoreError> {
        let inner = self.inner.lock().await;
        let repo = &inner.repos[inner.repo_by_root(root)];
        let mut branches = containing_branches(self.exec(), repo.root(), hash).await?;
        if is_ancestor(self.exec(), repo.root(), hash, "HEAD").await? {
            branches.insert(0, "HEAD".to_string());
        }
        Ok(branches)
    }

    /// `signatures { hashes }` — batched, with a per-tab cache.
    pub async fn signatures(
        &self,
        hashes: &[String],
    ) -> Result<HashMap<String, SignatureInfo>, CoreError> {
        let mut inner = self.inner.lock().await;
        let mut out: HashMap<String, SignatureInfo> = HashMap::new();
        let mut missing: Vec<String> = Vec::new();
        for h in hashes {
            if let Some(info) = inner.signature_cache.get(h) {
                out.insert(h.clone(), info.clone());
            } else {
                missing.push(h.clone());
            }
        }
        for (repo_idx, list) in inner.group_by_repo(&missing) {
            if list.is_empty() {
                continue;
            }
            let repo = &inner.repos[repo_idx];
            let found = load_signatures(self.exec(), repo.root(), &list).await?;
            for (h, info) in found {
                inner.signature_cache.insert(h.clone(), info.clone());
                out.insert(h, info);
            }
        }
        Ok(out)
    }

    /// `cherryPicked { branch }` → the non-picked hashes.
    pub async fn cherry_picked(&self, branch: &str) -> Result<Vec<String>, CoreError> {
        let inner = self.inner.lock().await;
        inner
            .model
            .non_cherry_picked(branch, inner.state.filters.roots.as_deref())
            .await
    }

    /// `myBranches` → full names (multi-root: `"<root>\0<full name>"`).
    pub async fn my_branches(&self) -> Result<Vec<String>, CoreError> {
        let inner = self.inner.lock().await;
        inner.model.my_branches(&inner.me).await
    }

    /// `authors` → `Name <email>` entries.
    pub async fn authors(&self) -> Result<Vec<String>, CoreError> {
        let inner = self.inner.lock().await;
        inner.model.authors().await
    }

    /// `findCommit { query }` → row index + full hash, or `None` when the
    /// query resolves to nothing / is not in the filtered log. Collapsed
    /// linear branches are expanded when the target is hidden by them.
    pub async fn find_commit(&self, query: &str) -> Result<Option<FoundCommit>, CoreError> {
        let mut inner = self.inner.lock().await;
        let Some(hash) = resolve_query(self.exec(), &inner, query).await? else {
            return Ok(None);
        };
        let mut i = inner.model.find(&hash, 50000).await;
        if i < 0
            && inner.state.options.collapse_linear == Some(true)
            && inner.model.is_hidden(&hash)
        {
            inner.state.options.collapse_linear = Some(false);
            inner.reset_model().await?;
            self.emit(LogTabEvent::OptionsChanged {
                tab_id: self.id.clone(),
                options: inner.state.options.clone(),
                total: inner.model.rows().len() as u32,
                done: inner.model.done(),
                gen: inner.model.generation(),
            });
            i = inner.model.find(&hash, 50000).await;
        }
        if i < 0 {
            return Ok(None);
        }
        Ok(Some(FoundCommit {
            index: i as u32,
            hash: inner.model.rows()[i as usize].commit.hash.clone(),
        }))
    }

    /// Selects a commit in this tab (navigates). Returns false when not
    /// found in the log; on success a `selectCommit` event is pushed.
    pub async fn select(&self, hash: &str) -> Result<bool, CoreError> {
        let found = self.find_commit(hash).await?;
        match found {
            Some(f) => {
                let inner = self.inner.lock().await;
                self.emit(LogTabEvent::SelectCommit {
                    tab_id: self.id.clone(),
                    hash: f.hash,
                    index: f.index,
                    total: inner.model.rows().len() as u32,
                });
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// `setFilters { filters }` — resets the model, like the reference.
    pub async fn set_filters(&self, filters: LogFilters) -> Result<SetFiltersResult, CoreError> {
        let mut inner = self.inner.lock().await;
        if inner.state.compare_range.is_some() && !filters.branches.is_empty() {
            return Err(CoreError::Invalid(
                "Compare tabs have a fixed branch range".into(),
            ));
        }
        inner.state.filters = filters;
        inner.reset_model().await?;
        Ok(SetFiltersResult {
            total: inner.model.rows().len() as u32,
            done: inner.model.done(),
            title: inner.title(),
            gen: inner.model.generation(),
        })
    }

    /// `setOptions { options }` — resets the model.
    pub async fn set_options(&self, options: LogOptions) -> Result<SetOptionsResult, CoreError> {
        let mut inner = self.inner.lock().await;
        inner.state.options = options;
        inner.reset_model().await?;
        Ok(SetOptionsResult {
            total: inner.model.rows().len() as u32,
            done: inner.model.done(),
            gen: inner.model.generation(),
        })
    }

    /// `fileDiff { root, path, oldPath?, left, right, context }`.
    pub async fn file_diff(
        &self,
        root: Option<&str>,
        path: &str,
        old_path: Option<&str>,
        left: &str,
        right: &str,
        context: u32,
    ) -> Result<FileDiffResult, CoreError> {
        let inner = self.inner.lock().await;
        let repo = &inner.repos[inner.repo_by_root(root)];
        compute_file_diff(
            self.exec(),
            repo.root(),
            path,
            old_path,
            None,
            left,
            right,
            context,
        )
        .await
    }

    /// `refresh` — resets the model and pushes a `refresh` event.
    pub async fn refresh(&self) -> Result<RefreshEvent, CoreError> {
        let event = {
            let mut inner = self.inner.lock().await;
            inner.reset_model().await?;
            RefreshEvent {
                refs: inner.all_refs(),
                head: inner.head(),
                repos: inner.repo_infos(),
                total: inner.model.rows().len() as u32,
                done: inner.model.done(),
                gen: inner.model.generation(),
            }
        };
        self.emit(LogTabEvent::Refresh {
            tab_id: self.id.clone(),
            event: event.clone(),
        });
        Ok(event)
    }
}

/// `git merge-base --is-ancestor a b`.
async fn is_ancestor(exec: &GitExecutor, root: &Path, a: &str, b: &str) -> Result<bool, CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &["merge-base", "--is-ancestor", a, b],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(out.exit_code == 0)
}

/// Resolves a `findCommit` query to a hash: a ref name, else any
/// commit-ish.
async fn resolve_query(
    exec: &GitExecutor,
    inner: &TabInner,
    query: &str,
) -> Result<Option<String>, CoreError> {
    for repo in &inner.repos {
        let refs = repo.refs();
        if let Some(r) = refs
            .iter()
            .find(|r| r.name == query || r.full_name == query)
        {
            return Ok(Some(r.hash.clone()));
        }
        let spec = format!("{query}^{{commit}}");
        let out = exec
            .run_with(
                Some(repo.root()),
                &["rev-parse", "-q", "--verify", &spec],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        if out.exit_code == 0 {
            return Ok(Some(out.stdout_utf8().trim().to_string()));
        }
    }
    Ok(None)
}

/// The multi-tab log service.
pub struct LogService {
    shared: Arc<ServiceInner>,
}

impl LogService {
    /// Creates the service. `shell_env` is used for the streaming `git log`
    /// process; the git executable is always read from `exec` (see
    /// [`GitExecutor::git_path`]), so `_git_path` is kept only for call-site
    /// compatibility — `exec` already carries that setting and is updated
    /// live by `set_git_path`.
    pub fn new(
        exec: GitExecutor,
        repos: Arc<RepositoryManager>,
        store: Option<Arc<Store>>,
        _git_path: String,
        shell_env: ShellEnv,
    ) -> LogService {
        let (event_tx, _) = broadcast::channel(128);
        let settings = load_settings(store.as_ref());
        LogService {
            shared: Arc::new(ServiceInner {
                exec,
                repos,
                store,
                shell_env,
                tabs: Mutex::new(HashMap::new()),
                event_tx,
                settings: Mutex::new(settings),
                counter: AtomicU32::new(0),
            }),
        }
    }

    /// Live log tab events; the host layer forwards them as scoped
    /// `rpc:evt` events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<LogTabEvent> {
        self.shared.event_tx.subscribe()
    }

    /// Current shared UI settings (namespace-level `log.getUiSettings`).
    pub fn settings(&self) -> LogUiSettings {
        self.shared.settings.lock().unwrap().clone()
    }

    /// One open tab, for direct method calls.
    pub fn tab(&self, tab_id: &str) -> Option<Arc<LogTab>> {
        self.shared.tabs.lock().unwrap().get(tab_id).cloned()
    }

    pub fn tab_ids(&self) -> Vec<String> {
        self.shared.tabs.lock().unwrap().keys().cloned().collect()
    }

    /// Namespace-level `log.openTab`: creates the tab, loads its first page
    /// and returns the initial payload.
    pub async fn open_tab(&self, req: OpenTabRequest) -> Result<LogInit, CoreError> {
        let primary_root = req
            .repo_roots
            .first()
            .ok_or_else(|| CoreError::Invalid("openTab: no repository root".into()))?;
        let primary =
            self.shared.repos.get(primary_root).ok_or_else(|| {
                CoreError::NotFound(format!("repository not open: {primary_root}"))
            })?;
        let compare_range = if matches!(req.mode, LogMode::Compare) {
            let compare = req
                .compare
                .as_ref()
                .ok_or_else(|| CoreError::Invalid("Compare requires two revisions".into()))?;
            if !req.filters.branches.is_empty() {
                return Err(CoreError::Invalid(
                    "Compare tabs have a fixed branch range".into(),
                ));
            }
            let resolve = |name: &str| {
                let spec = format!("{name}^{{commit}}");
                let exec = &self.shared.exec;
                let root = primary.root();
                async move {
                    exec.run_with(
                        Some(root),
                        &["rev-parse", "--verify", "--end-of-options", &spec],
                        ExecOptions {
                            quiet: true,
                            ..Default::default()
                        },
                    )
                    .await
                    .map(|r| r.stdout_utf8().trim().to_owned())
                }
            };
            let with = resolve(&compare.with).await?;
            let reference = resolve(&compare.ref_name).await?;
            Some(format!("{with}..{reference}"))
        } else {
            None
        };
        let multi = req.multi && compare_range.is_none();
        let repos = tab_repos(&self.shared, &primary, multi);
        let name = primary.get_config("user.name").await?.unwrap_or_default();
        let email = primary.get_config("user.email").await?.unwrap_or_default();
        let me = LogMe { name, email };
        let id = format!(
            "log{}",
            self.shared.counter.fetch_add(1, Ordering::SeqCst) + 1
        );
        let console: ConsoleSink = {
            let tx = self.shared.event_tx.clone();
            Arc::new(move |e: &rebased_types::ConsoleLineEvent| {
                let _ = tx.send(LogTabEvent::Console(e.clone()));
            })
        };
        let model = LogModel::new(
            self.shared.exec.clone(),
            repos.clone(),
            self.shared.shell_env.clone(),
            Some(console),
        );
        let state = TabState {
            mode: req.mode,
            history_file: match req.filters.paths.as_slice() {
                [path]
                    if matches!(req.mode, LogMode::History) && !req.multi && !path.is_empty() =>
                {
                    Some(path.clone())
                }
                _ => None,
            },
            root: primary.root().to_string_lossy().into_owned(),
            multi,
            filters: req.filters,
            options: req.options,
            compare: req.compare,
            compare_range,
            select: req.select,
        };
        let tab = Arc::new(LogTab {
            id: id.clone(),
            shared: Arc::clone(&self.shared),
            inner: AsyncMutex::new(TabInner {
                repos,
                state,
                model,
                me,
                signature_cache: HashMap::new(),
            }),
            event_tx: self.shared.event_tx.clone(),
        });
        // Like the reference's `tab.start()`: load the first page before
        // the webview attaches.
        {
            let mut inner = tab.inner.lock().await;
            inner.reset_model().await?;
        }
        let init = {
            let inner = tab.inner.lock().await;
            inner.init_data(&id, self.settings())
        };
        self.shared.tabs.lock().unwrap().insert(id.clone(), tab);
        Ok(init)
    }

    /// Namespace-level `log.closeTab`. Returns whether a tab was closed.
    pub async fn close_tab(&self, tab_id: &str) -> bool {
        let removed = self.shared.tabs.lock().unwrap().remove(tab_id);
        match removed {
            Some(tab) => {
                let mut inner = tab.inner.lock().await;
                inner.model.dispose();
                true
            }
            None => false,
        }
    }

    /// Namespace-level `log.setUiSettings` / instance `setSettings`:
    /// merges the patch into the persisted settings and broadcasts a
    /// `settings` event to every open tab.
    pub fn set_settings(&self, patch: &Value) -> Result<LogUiSettings, CoreError> {
        let mut current = serde_json::to_value(self.settings())
            .map_err(|e| CoreError::Other(format!("cannot serialize log settings: {e}")))?;
        merge_json(&mut current, patch);
        let merged: LogUiSettings = serde_json::from_value(current)
            .map_err(|e| CoreError::Invalid(format!("invalid log settings patch: {e}")))?;
        if let Some(store) = &self.shared.store {
            let value = serde_json::to_value(&merged)
                .map_err(|e| CoreError::Other(format!("cannot serialize log settings: {e}")))?;
            store.set_kv(LOG_SETTINGS_KV_KEY, value)?;
        }
        *self.shared.settings.lock().unwrap() = merged.clone();
        let tabs: Vec<String> = self.shared.tabs.lock().unwrap().keys().cloned().collect();
        for tab_id in tabs {
            let _ = self.shared.event_tx.send(LogTabEvent::Settings {
                tab_id,
                settings: merged.clone(),
            });
        }
        Ok(merged)
    }

    /// Instance-level dispatcher for scope `log:<tabId>` — the method names
    /// and parameter shapes are 1:1 with the frontend's `LogTabView`
    /// (see the P1-D delivery summary §2.1).
    pub async fn dispatch(
        &self,
        tab_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, CoreError> {
        let tab = self
            .tab(tab_id)
            .ok_or_else(|| CoreError::NotFound(format!("no log tab: {tab_id}")))?;
        match method {
            "rows" => {
                let p: RowsParams = parse_params(method, params)?;
                let r = tab.rows(p.start, p.count).await;
                Ok(serde_json::to_value(r).expect("RowsResult serializes"))
            }
            "details" => {
                let p: DetailsParams = parse_params(method, params)?;
                let r = tab.details(&p.hashes, p.to_parents).await?;
                Ok(serde_json::to_value(r).expect("DetailsResult serializes"))
            }
            "context" => {
                let p: HashesParams = parse_params(method, params)?;
                let r = tab.context(&p.hashes).await?;
                Ok(serde_json::to_value(r).expect("ContextInfo serializes"))
            }
            "containingBranches" => {
                let p: ContainingParams = parse_params(method, params)?;
                let r = tab.containing_branches(&p.hash, p.root.as_deref()).await?;
                Ok(serde_json::to_value(r).expect("branches serialize"))
            }
            "signatures" => {
                let p: HashesParams = parse_params(method, params)?;
                let r = tab.signatures(&p.hashes).await?;
                Ok(serde_json::to_value(r).expect("signatures serialize"))
            }
            "cherryPicked" => {
                let p: BranchParams = parse_params(method, params)?;
                let non_picked = tab.cherry_picked(&p.branch).await?;
                Ok(json!({ "nonPicked": non_picked }))
            }
            "myBranches" => {
                let r = tab.my_branches().await?;
                Ok(serde_json::to_value(r).expect("branches serialize"))
            }
            "authors" => {
                let r = tab.authors().await?;
                Ok(serde_json::to_value(r).expect("authors serialize"))
            }
            "findCommit" => {
                let p: FindParams = parse_params(method, params)?;
                let r = tab.find_commit(&p.query).await?;
                Ok(match r {
                    Some(found) => serde_json::to_value(found).expect("FoundCommit serializes"),
                    None => Value::Null,
                })
            }
            "setFilters" => {
                let p: SetFiltersParams = parse_params(method, params)?;
                let r = tab.set_filters(p.filters).await?;
                Ok(serde_json::to_value(r).expect("SetFiltersResult serializes"))
            }
            "setOptions" => {
                let p: SetOptionsParams = parse_params(method, params)?;
                let r = tab.set_options(p.options).await?;
                Ok(serde_json::to_value(r).expect("SetOptionsResult serializes"))
            }
            "setSettings" => {
                let p: SetSettingsParams = parse_params(method, params)?;
                self.set_settings(&p.patch)?;
                Ok(Value::Null)
            }
            "refresh" => {
                tab.refresh().await?;
                Ok(Value::Null)
            }
            "fileDiff" => {
                let p: FileDiffParams = parse_params(method, params)?;
                let r = tab
                    .file_diff(
                        p.root.as_deref(),
                        &p.path,
                        p.old_path.as_deref(),
                        &p.left,
                        &p.right,
                        p.context,
                    )
                    .await?;
                Ok(serde_json::to_value(r).expect("FileDiffResult serializes"))
            }
            other => Err(CoreError::Invalid(format!(
                "log: no such instance method: {other}"
            ))),
        }
    }

    // ---- Standalone facades (no tab) -----------------------------------------

    /// `diff.getDiff { repoRoot, path, before, after, context }`.
    pub async fn get_diff(
        &self,
        repo_root: &str,
        path: &str,
        before: &str,
        after: &str,
        context: u32,
    ) -> Result<FileDiffResult, CoreError> {
        compute_file_diff(
            &self.shared.exec,
            Path::new(repo_root),
            path,
            None,
            None,
            before,
            after,
            context,
        )
        .await
    }

    /// `blame.blameFile { repoRoot, path, revision? }`.
    pub async fn blame_file(
        &self,
        repo_root: &str,
        path: &str,
        revision: Option<&str>,
        opts: BlameOptions,
    ) -> Result<Vec<BlameLine>, CoreError> {
        blame::blame_file(
            &self.shared.exec,
            Path::new(repo_root),
            path,
            revision,
            opts,
        )
        .await
    }

    /// `blame.fileContent { repoRoot, path, revision? }`.
    pub async fn file_content(
        &self,
        repo_root: &str,
        path: &str,
        revision: Option<&str>,
    ) -> Result<String, CoreError> {
        file_diff::read_revision_text(&self.shared.exec, Path::new(repo_root), path, revision).await
    }
}

/// Repositories shown by a tab: the primary one, then (multi) every other
/// open repository.
fn tab_repos(
    shared: &ServiceInner,
    primary: &Arc<Repository>,
    multi: bool,
) -> Vec<Arc<Repository>> {
    if !multi {
        return vec![Arc::clone(primary)];
    }
    let mut repos = vec![Arc::clone(primary)];
    for r in shared.repos.repositories() {
        if r.root() != primary.root() {
            repos.push(r);
        }
    }
    repos
}

fn load_settings(store: Option<&Arc<Store>>) -> LogUiSettings {
    let mut value = serde_json::to_value(default_log_settings()).expect("settings serialize");
    if let Some(store) = store {
        if let Ok(Some(saved)) = store.get_kv(LOG_SETTINGS_KV_KEY) {
            merge_json(&mut value, &saved);
        }
    }
    serde_json::from_value(value).unwrap_or_else(|_| default_log_settings())
}

/// Shallow JSON merge: objects merge recursively, everything else replaces.
fn merge_json(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_json(existing, v)
                    }
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(
    method: &str,
    params: Value,
) -> Result<T, CoreError> {
    serde_json::from_value(params)
        .map_err(|e| CoreError::Invalid(format!("log:{method}: invalid params: {e}")))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RowsParams {
    start: u32,
    count: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailsParams {
    hashes: Vec<String>,
    #[serde(default)]
    to_parents: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashesParams {
    hashes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContainingParams {
    hash: String,
    #[serde(default)]
    root: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchParams {
    branch: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FindParams {
    query: String,
    /// Names the query in host messages (e.g. the branch whose head hash is
    /// searched); the core itself does not need it.
    #[serde(default)]
    #[allow(dead_code)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetFiltersParams {
    filters: LogFilters,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetOptionsParams {
    options: LogOptions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSettingsParams {
    patch: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileDiffParams {
    #[serde(default)]
    root: Option<String>,
    path: String,
    old_path: Option<String>,
    left: String,
    right: String,
    #[serde(default = "default_context")]
    context: u32,
}

fn default_context() -> u32 {
    3
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::model::{default_options, initial_filters};
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rebased_types::{AppSettings, ThemeMode};

    fn test_exec() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: crate::exec::DEFAULT_CONSOLE_LINE_LIMIT,
                ..AppSettings::default()
            },
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// Unique temp dir (pid + nanos + process-local sequence — no extra
    /// deps; the sequence keeps parallel tests from colliding on the same
    /// nanosecond).
    fn temp_dir(tag: &str) -> PathBuf {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-logsvc-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Four commits: base, edit a.txt, add c.txt, add d.txt. With a non-empty
    /// `prefix` the subjects differ, so two tagged fixtures never produce
    /// identical commit hashes (same-second timestamps + identical trees
    /// would).
    fn temp_repo_tagged(tag: &str, prefix: &str) -> PathBuf {
        let subject = |name: &str| {
            if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix} {name}")
            }
        };
        let dir = temp_dir(tag);
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("a.txt"), "a1\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &subject("base")]);
        fs::write(dir.join("a.txt"), "a2\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &subject("edit a")]);
        fs::write(dir.join("c.txt"), "c\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &subject("add c")]);
        fs::write(dir.join("d.txt"), "d\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &subject("add d")]);
        dir
    }

    /// The default fixture with the subjects the other tests assert on.
    fn temp_repo(tag: &str) -> PathBuf {
        temp_repo_tagged(tag, "")
    }

    async fn service_with(tag: &str) -> (LogService, PathBuf) {
        let dir = temp_repo(tag);
        (service_for(&dir).await, dir)
    }

    async fn service_for(dir: &Path) -> LogService {
        let exec = test_exec();
        let store = Store::open_in_memory().expect("store");
        let manager = Arc::new(RepositoryManager::new(exec.clone(), Some(Arc::new(store))));
        manager.open(dir).await.expect("open repo");
        LogService::new(
            exec,
            manager,
            None,
            "git".to_string(),
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    async fn open(service: &LogService, dir: &Path) -> LogInit {
        service
            .open_tab(OpenTabRequest {
                mode: LogMode::Log,
                repo_roots: vec![dir.to_string_lossy().into_owned()],
                multi: false,
                filters: initial_filters(),
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .expect("open_tab")
    }

    #[tokio::test]
    async fn open_tab_returns_a_complete_init_payload() {
        let (service, dir) = service_with("init").await;
        let init = open(&service, &dir).await;
        assert!(init.tab_id.starts_with("log"));
        assert_eq!(init.mode, LogMode::Log);
        assert_eq!(init.title, "Log");
        assert!(!init.multi);
        assert_eq!(init.root, dir.canonicalize().unwrap().to_string_lossy());
        assert_eq!(init.repos.len(), 1);
        assert_eq!(
            init.repos[0].name,
            dir.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(init.repos[0].color, 0);
        assert_eq!(init.repos[0].head.branch.as_deref(), Some("main"));
        assert!(init.repos[0].head.hash.is_some());
        assert_eq!(
            init.repos[0].head.operation,
            rebased_types::OngoingOperation::None
        );
        assert_eq!(init.me.name, "Test");
        assert_eq!(init.me.email, "test@example.com");
        assert!(init.refs.iter().any(|r| r.full_name == "refs/heads/main"));
        // The refs list is `for-each-ref` output; HEAD is a pseudo ref the
        // webview renders itself (refs.rs skips `*/HEAD`).
        assert_eq!(init.settings, default_log_settings());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rows_pages_the_log_and_mixes_no_generations() {
        let (service, dir) = service_with("rows").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();

        // First page: 2 of 4 rows.
        let first = service
            .dispatch(&tab_id, "rows", json!({ "start": 0, "count": 2 }))
            .await
            .unwrap();
        assert_eq!(first["start"], 0);
        assert_eq!(first["rows"].as_array().unwrap().len(), 2);
        assert_eq!(first["total"], 4);
        // `done` reports the whole log, which the load-ahead of ~33 rows
        // already drained for this small fixture.
        assert_eq!(first["done"], true);
        let gen = first["gen"].as_u64().unwrap();

        // Next page: the remaining 2 rows, done.
        let second = service
            .dispatch(&tab_id, "rows", json!({ "start": 2, "count": 10 }))
            .await
            .unwrap();
        assert_eq!(second["start"], 2);
        assert_eq!(second["rows"].as_array().unwrap().len(), 2);
        assert_eq!(second["total"], 4);
        assert_eq!(second["done"], true);
        assert_eq!(second["gen"].as_u64().unwrap(), gen, "same generation");

        // Rows carry the newest commit first with full metadata.
        let head_hash = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        assert_eq!(first["rows"][0]["h"], head_hash);
        assert_eq!(first["rows"][0]["s"], "add d");
        assert_eq!(first["rows"][0]["an"], "Test");
        assert_eq!(first["rows"][0]["b"], true, "HEAD commit is in HEAD");
        assert!(first["rows"][0]["g"].is_object(), "graph row attached");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn log_me_prefers_the_configured_email_over_a_shared_name() {
        let dir = temp_repo("log-me");
        for (author, subject) in [
            ("Alias <test@example.com>", "same address"),
            ("Test <another@example.com>", "namesake"),
            ("Test <Test@example.com>", "different case"),
        ] {
            git(
                &dir,
                &[
                    "commit",
                    "-qm",
                    subject,
                    "--allow-empty",
                    "--author",
                    author,
                ],
            );
        }
        git(&dir, &["config", "user.email", " test@example.com "]);
        let service = service_for(&dir).await;
        let init = open(&service, &dir).await;
        assert_eq!(init.me.email, "test@example.com");
        let tab = service.tab(&init.tab_id).unwrap();
        let all = tab.rows(0, 10).await;
        assert_eq!(all.rows[1].an, init.me.name);
        assert_ne!(all.rows[1].ae, init.me.email);
        assert_ne!(all.rows[2].an, init.me.name);
        assert_eq!(all.rows[2].ae, init.me.email);

        tab.set_filters(LogFilters {
            users: vec!["me".into()],
            ..initial_filters()
        })
        .await
        .unwrap();
        let page = tab.rows(0, 10).await;
        assert!(page.done && page.error.is_none(), "{page:?}");
        assert_eq!(page.rows.len(), 5);
        assert_eq!(page.rows[0].h, all.rows[2].h);
        assert!(page.rows.iter().all(|row| row.ae == init.me.email));
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn text_and_date_filters_keep_exact_commits_at_inclusive_boundaries() {
        // 2024-01-08 00:00 UTC, matching the FilterBar test clock.
        const WEEK: i64 = 1_704_067_200;
        const DAY: i64 = 1_704_585_600;
        let dir = temp_dir("dated-log");
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.name", "Test"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        let dated_git = |time: i64, author: &str, args: &[&str]| {
            let date = format!("@{time} +0000");
            let result = std::process::Command::new("git")
                .current_dir(&dir)
                .env("GIT_COMMITTER_DATE", &date)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_AUTHOR_NAME", author)
                .env("GIT_AUTHOR_EMAIL", "fixture@example.org")
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            String::from_utf8(result.stdout).unwrap()
        };
        let mut hashes = Vec::new();
        for (time, subject, author, path) in [
            (WEEK - 1, "Fix 0", "Test", "a.txt"),
            (WEEK, "Fix 1", "Test", "a.txt"),
            (WEEK + 1, "fix 1", "Test", "a.txt"),
            (WEEK + 2, "Fix 2", "Test", "other.txt"),
            (WEEK + 3, "Fix 3", "Else", "a.txt"),
            (WEEK + 4, "other", "Test", "a.txt"),
            (DAY - 1, "Fix 4", "Test", "a.txt"),
            (DAY, "Fix 5", "Test", "a.txt"),
            (DAY + 1, "fix 5", "Test", "a.txt"),
        ] {
            fs::write(dir.join(path), subject).unwrap();
            git(&dir, &["add", path]);
            dated_git(time, author, &["commit", "-qm", subject]);
            hashes.push(git(&dir, &["rev-parse", "HEAD"]).trim().to_owned());
        }
        // Also expose a matching commit outside main without changing HEAD.
        let sibling = dated_git(
            DAY - 1,
            "Test",
            &["commit-tree", "HEAD^{tree}", "-m", "Fix 9"],
        );
        git(&dir, &["branch", "sibling", sibling.trim()]);
        let service = service_for(&dir).await;
        let init = open(&service, &dir).await;
        let tab = service.tab(&init.tab_id).unwrap();
        let query = "^Fix [0-9]+$";
        for (since, until, text, regex, match_case, expected) in [
            (Some(DAY), None, "", false, false, vec![8, 7]),
            (Some(WEEK), None, "", false, false, vec![8, 7, 6, 5, 2, 1]),
            (
                Some(WEEK),
                Some(DAY - 1),
                "",
                false,
                false,
                vec![6, 5, 2, 1],
            ),
            (Some(WEEK), Some(DAY - 1), query, false, false, vec![]),
            (Some(WEEK), Some(DAY - 1), query, true, false, vec![6, 2, 1]),
            (Some(WEEK), Some(DAY - 1), query, true, true, vec![6, 1]),
            (None, None, "", false, false, vec![8, 7, 6, 5, 2, 1, 0]),
        ] {
            tab.set_filters(LogFilters {
                branches: vec!["main".into()],
                users: vec!["Test".into()],
                paths: vec!["a.txt".into()],
                since,
                until,
                text: text.into(),
                regex,
                match_case,
                ..initial_filters()
            })
            .await
            .unwrap();
            let page = tab.rows(0, 50).await;
            assert!(page.done && page.error.is_none(), "{page:?}");
            let actual: Vec<_> = page.rows.iter().map(|r| &r.h).collect();
            let wanted: Vec<_> = expected.into_iter().map(|i: usize| &hashes[i]).collect();
            assert_eq!(
                actual, wanted,
                "{since:?} {until:?} {text} {regex} {match_case}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn set_filters_and_set_options_reset_the_model() {
        let (service, dir) = service_with("filters").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();

        // Branch filter narrows nothing here but must bump the generation.
        let before = service
            .dispatch(&tab_id, "rows", json!({ "start": 0, "count": 1 }))
            .await
            .unwrap();
        let r = service
            .dispatch(
                &tab_id,
                "setFilters",
                json!({ "filters": { "branches": ["main"], "paths": [], "users": [], "text": "", "regex": false, "matchCase": false } }),
            )
            .await
            .unwrap();
        assert_eq!(r["total"], 4);
        assert_eq!(r["done"], true);
        assert_eq!(r["title"], "Log: main");
        assert!(r["gen"].as_u64().unwrap() > before["gen"].as_u64().unwrap());

        // A text filter that matches nothing leaves an empty, done log.
        let r = service
            .dispatch(
                &tab_id,
                "setFilters",
                json!({ "filters": { "branches": [], "paths": [], "users": [], "text": "nosuchword", "regex": false, "matchCase": false } }),
            )
            .await
            .unwrap();
        assert_eq!(r["total"], 0);
        assert_eq!(r["done"], true);
        let after = service
            .dispatch(&tab_id, "rows", json!({ "start": 0, "count": 10 }))
            .await
            .unwrap();
        assert_eq!(after["rows"].as_array().unwrap().len(), 0);

        // Back to an open filter first: setOptions only changes options and
        // keeps the current filters.
        service
            .dispatch(
                &tab_id,
                "setFilters",
                json!({ "filters": { "branches": [], "paths": [], "users": [], "text": "", "regex": false, "matchCase": false } }),
            )
            .await
            .unwrap();
        let r = service
            .dispatch(
                &tab_id,
                "setOptions",
                json!({ "options": { "sort": "topo", "firstParent": false, "noMerges": true, "collapseLinear": null } }),
            )
            .await
            .unwrap();
        assert_eq!(r["total"], 4);
        assert_eq!(r["done"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_history_affected_files_distinguish_root_merge_and_shallow_boundary() {
        let (service, dir) = service_with("history-boundary").await;
        let mut filters = initial_filters();
        filters.paths = vec!["a.txt".to_string()];
        let init = service
            .open_tab(OpenTabRequest {
                mode: LogMode::History,
                repo_roots: vec![dir.to_string_lossy().into_owned()],
                multi: false,
                filters,
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .unwrap();
        let tab = service.tab(&init.tab_id).unwrap();
        let initial = git(&dir, &["rev-parse", "HEAD~3"]).trim().to_owned();
        let root = tab
            .details(std::slice::from_ref(&initial), false)
            .await
            .unwrap();
        assert_eq!(root.left, crate::log::EMPTY_TREE);
        assert_eq!(root.changes.len(), 1);
        assert_eq!(root.changes[0].path, "a.txt");

        // Synthesize a two-parent object without moving the current branch.
        let second = git(&dir, &["rev-parse", "HEAD~1"]).trim().to_owned();
        let merge = git(
            &dir,
            &[
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                &initial,
                "-p",
                &second,
                "-m",
                "merge",
            ],
        )
        .trim()
        .to_owned();
        let result = tab.details(&[merge], true).await.unwrap();
        assert_eq!(result.left, initial);
        assert_eq!(result.changes.len(), 3);
        assert_eq!(result.to_parents.unwrap().len(), 2);

        // Git masks the real parent in %P even if the object is available locally.
        let boundary = git(&dir, &["rev-parse", "HEAD~2"]);
        fs::write(dir.join(".git/shallow"), &boundary).unwrap();
        let error = tab
            .details(&[boundary.trim().to_owned()], false)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("parent is unavailable"),
            "{error}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn file_history_affected_files_are_relative_to_the_real_parent() {
        // The fixture has c.txt and d.txt commits invisible in a.txt history.
        let (service, dir) = service_with("history-affected").await;
        let parent = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(dir.join("a.txt"), "selected\n").unwrap();
        fs::write(dir.join("0-sibling.txt"), "neighbor\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "two paths"]);
        let selected = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(dir.join("a.txt"), "later\n").unwrap();
        git(&dir, &["commit", "-qam", "later"]);
        fs::write(dir.join("a.txt"), "staged\n").unwrap();
        git(&dir, &["add", "a.txt"]);
        fs::write(dir.join("a.txt"), "working\n").unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let mut filters = initial_filters();
        filters.paths = vec!["a.txt".to_owned()];
        let tab = service
            .open_tab(OpenTabRequest {
                mode: LogMode::History,
                repo_roots: vec![dir.to_string_lossy().into_owned()],
                multi: false,
                filters,
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .unwrap();
        let rows = service
            .dispatch(&tab.tab_id, "rows", json!({"start":0,"count":50}))
            .await
            .unwrap();
        assert_eq!(rows["rows"][1]["h"], selected);
        let result = service
            .dispatch(
                &tab.tab_id,
                "details",
                json!({"hashes":[selected], "toParents":false}),
            )
            .await
            .unwrap();
        assert_eq!(result["left"], parent);
        assert_eq!(result["right"], selected);
        let changes = result["changes"].as_array().unwrap();
        let paths: Vec<_> = changes
            .iter()
            .map(|c| c["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["0-sibling.txt", "a.txt"]);
        assert!(changes.iter().all(|c| c["root"] == tab.root));
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"working\n");
        assert_eq!(fs::read(dir.join("0-sibling.txt")).unwrap(), b"neighbor\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn details_of_a_selection_reports_changes_and_revisions() {
        let (service, dir) = service_with("details").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let parent = git(&dir, &["rev-parse", "HEAD~1"]).trim().to_string();

        // Single commit: changes against its first parent.
        let r = service
            .dispatch(
                &tab_id,
                "details",
                json!({ "hashes": [head], "toParents": false }),
            )
            .await
            .unwrap();
        assert_eq!(r["details"].as_array().unwrap().len(), 1);
        assert_eq!(r["details"][0]["hash"], head);
        assert_eq!(r["details"][0]["subject"], "add d");
        assert_eq!(r["details"][0]["signature"], "N");
        assert_eq!(r["left"], parent);
        assert_eq!(r["right"], head);
        assert_eq!(r["changes"].as_array().unwrap().len(), 1);
        assert_eq!(r["changes"][0]["path"], "d.txt");
        assert_eq!(r["changes"][0]["status"], "A");

        // Multi selection: from the parent of the oldest to the newest.
        let mid = git(&dir, &["rev-parse", "HEAD~2"]).trim().to_string();
        let base = git(&dir, &["rev-parse", "HEAD~3"]).trim().to_string();
        let r = service
            .dispatch(
                &tab_id,
                "details",
                json!({ "hashes": [head, mid], "toParents": false }),
            )
            .await
            .unwrap();
        assert_eq!(r["left"], base);
        assert_eq!(r["right"], head);
        let paths: Vec<&str> = r["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["path"].as_str())
            .collect();
        assert!(paths.contains(&"a.txt") && paths.contains(&"c.txt") && paths.contains(&"d.txt"));
        assert_eq!(r["details"].as_array().unwrap().len(), 2);
        // Sorted by log order (newest first).
        assert_eq!(r["details"][0]["hash"], head);
        assert_eq!(r["details"][1]["hash"], mid);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn context_containing_and_signatures_of_the_head_commit() {
        let (service, dir) = service_with("context").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        let r = service
            .dispatch(&tab_id, "context", json!({ "hashes": [head] }))
            .await
            .unwrap();
        assert_eq!(r["inHead"], true);
        assert_eq!(r["isHead"], true);
        assert_eq!(r["hasMerges"], false);
        assert_eq!(r["pushed"], false);
        assert_eq!(r["operation"], "none");
        assert_eq!(r["mixedRoots"], false);
        assert_eq!(r["hasRemoteBranches"], false);
        assert!(
            r["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["fullName"] == "refs/heads/main"),
            "{r}"
        );
        assert_eq!(r["webUrl"], Value::Null, "no remote configured");

        // HEAD is contained in main, and the local branch is listed first.
        let branches = service
            .dispatch(
                &tab_id,
                "containingBranches",
                json!({ "hash": head, "root": dir.to_string_lossy().into_owned() }),
            )
            .await
            .unwrap();
        let list: Vec<&str> = branches
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b.as_str())
            .collect();
        assert_eq!(list.first(), Some(&"HEAD"));
        assert!(list.contains(&"main"));

        let sigs = service
            .dispatch(&tab_id, "signatures", json!({ "hashes": [head] }))
            .await
            .unwrap();
        assert_eq!(sigs[&head]["status"], "N");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Regression for the `operation` contract: a clean repository reports
    /// `OngoingOperation::None`, serialized as `"none"` (the value the log
    /// menus compare against). The old `operation_name()` used an empty
    /// string, which disabled every menu item in the normal state.
    #[tokio::test]
    async fn context_operation_is_none_for_a_clean_repository() {
        let (service, dir) = service_with("ctx-operation").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        // Strongly typed value from the real repository state.
        let tab = service.tab(&tab_id).unwrap();
        let context = tab.context(std::slice::from_ref(&head)).await.unwrap();
        assert_eq!(context.operation, rebased_types::OngoingOperation::None);
        assert_eq!(
            serde_json::to_value(&context).unwrap()["operation"],
            "none",
            "the wire value must match menus.ts (`operation === 'none'`)"
        );

        // The instance RPC path and the LogInit / RepoHead snapshot share it.
        let value = service
            .dispatch(&tab_id, "context", json!({ "hashes": [head] }))
            .await
            .unwrap();
        assert_eq!(value["operation"], "none");
        assert_eq!(init.head.operation, rebased_types::OngoingOperation::None);
        assert_eq!(
            serde_json::to_value(&init.head).unwrap()["operation"],
            "none"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn find_commit_resolves_refs_and_hashes() {
        let (service, dir) = service_with("find").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();

        // By ref name.
        let r = service
            .dispatch(&tab_id, "findCommit", json!({ "query": "main" }))
            .await
            .unwrap();
        assert_eq!(r["index"], 0);
        assert_eq!(r["hash"], head);

        // By abbreviated hash.
        let r = service
            .dispatch(&tab_id, "findCommit", json!({ "query": &head[..8] }))
            .await
            .unwrap();
        assert_eq!(r["index"], 0);
        assert_eq!(r["hash"], head);

        // Not resolvable: null (the host maps it to a "not found" toast).
        let r = service
            .dispatch(&tab_id, "findCommit", json!({ "query": "doesnotexist" }))
            .await
            .unwrap();
        assert_eq!(r, Value::Null);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_pushes_a_refresh_event_and_select_navigates() {
        let (service, dir) = service_with("refresh").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let mut events = service.subscribe_events();

        // One more commit after opening: refresh picks it up.
        fs::write(dir.join("e.txt"), "e\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "add e"]);

        service
            .dispatch(&tab_id, "refresh", json!({}))
            .await
            .unwrap();
        // The streaming log process reports its startup command first
        // (Console events); wait for the Refresh event itself.
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(ev @ LogTabEvent::Refresh { .. }) => break Some(ev),
                    Ok(_) => continue,
                    Err(_) => break None,
                }
            }
        })
        .await
        .expect("refresh event within 10s")
        .expect("sender alive");
        match event {
            LogTabEvent::Refresh { tab_id: id, event } => {
                assert_eq!(id, tab_id);
                assert_eq!(event.total, 5, "new commit visible after refresh");
                assert!(event.done);
                assert!(event.gen >= 1, "a generation was assigned");
                assert_eq!(event.repos.len(), 1);
                assert!(event.refs.iter().any(|r| r.full_name == "refs/heads/main"));
            }
            other => panic!("expected Refresh event, got {other:?}"),
        }

        // select pushes a selectCommit event.
        let tab = service.tab(&tab_id).unwrap();
        assert!(tab.select(&head).await.unwrap());
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(ev @ LogTabEvent::SelectCommit { .. }) => break Some(ev),
                    Ok(_) => continue,
                    Err(_) => break None,
                }
            }
        })
        .await
        .expect("selectCommit event within 10s")
        .expect("sender alive");
        match event {
            LogTabEvent::SelectCommit {
                hash, index, total, ..
            } => {
                assert_eq!(hash, head);
                assert_eq!(index, 1, "second newest after the refresh commit");
                assert_eq!(total, 5);
            }
            other => panic!("expected SelectCommit event, got {other:?}"),
        }
        // select of something not in the log reports false.
        assert!(!tab
            .select("0123456789abcdef0123456789abcdef01234567")
            .await
            .unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn my_branches_authors_and_cherry_picked() {
        // A diverged branch of my own (from HEAD~1, so both branches keep
        // exclusive commits — a branch fully contained in another has none).
        // Created before the repository is opened, so the cached refs are
        // complete without waiting for the file watcher.
        let exec = test_exec();
        let dir = temp_repo("mine");
        git(&dir, &["checkout", "-q", "-b", "side", "HEAD~1"]);
        fs::write(dir.join("s.txt"), "s\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "side work"]);
        git(&dir, &["checkout", "-q", "main"]);
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        manager.open(&dir).await.unwrap();
        let service = LogService::new(
            exec,
            manager,
            None,
            "git".to_string(),
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        );

        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let mine = service
            .dispatch(&tab_id, "myBranches", json!({}))
            .await
            .unwrap();
        let mine: Vec<&str> = mine
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m.as_str())
            .collect();
        assert!(mine.contains(&"refs/heads/main"), "{mine:?}");
        assert!(mine.contains(&"refs/heads/side"), "{mine:?}");

        let authors = service
            .dispatch(&tab_id, "authors", json!({}))
            .await
            .unwrap();
        let authors: Vec<&str> = authors
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a.as_str())
            .collect();
        assert_eq!(authors, vec!["Test <test@example.com>"]);

        // The side commit is not cherry-picked into main yet.
        let side_head = git(&dir, &["rev-parse", "side"]).trim().to_string();
        let r = service
            .dispatch(&tab_id, "cherryPicked", json!({ "branch": "side" }))
            .await
            .unwrap();
        let non_picked: Vec<&str> = r["nonPicked"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|h| h.as_str())
            .collect();
        assert_eq!(non_picked, vec![side_head.as_str()]);

        // After applying the same change on main (empty commit with the
        // same tree? no — cherry needs a real patch-id match): skip, the
        // not-found case is covered above.
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_diff_via_the_instance_method_and_the_diff_facade() {
        let (service, dir) = service_with("filediff").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let parent = git(&dir, &["rev-parse", "HEAD~1"]).trim().to_string();
        let root = dir.to_string_lossy().into_owned();

        let r = service
            .dispatch(
                &tab_id,
                "fileDiff",
                json!({ "root": root, "path": "d.txt", "left": parent, "right": head, "context": 3 }),
            )
            .await
            .unwrap();
        assert_eq!(r["path"], "d.txt");
        assert_eq!(r["oldTotal"], 0);
        assert_eq!(r["newTotal"], 1);
        assert_eq!(r["binary"], false);
        assert!(!r["hunks"].as_array().unwrap().is_empty());

        // The same diff through the standalone facade (diff.getDiff).
        let f = service
            .get_diff(&root, "d.txt", &parent, &head, 3)
            .await
            .unwrap();
        assert_eq!(f.new_total, 1);
        assert_eq!(f.hunks.len(), r["hunks"].as_array().unwrap().len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn blame_facade_and_file_content() {
        let (service, dir) = service_with("blame").await;
        let head = git(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let root = dir.to_string_lossy().into_owned();
        let lines = service
            .blame_file(&root, "a.txt", Some(&head), BlameOptions::default())
            .await
            .unwrap();
        // a.txt has one line, introduced by the "edit a" commit.
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].summary, "edit a");
        assert_eq!(lines[0].author, "Test");
        assert_eq!(lines[0].line, 0);

        let content = service
            .file_content(&root, "a.txt", Some(&head))
            .await
            .unwrap();
        assert_eq!(content, "a2\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn settings_persist_through_the_store_and_broadcast() {
        let exec = test_exec();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = Arc::new(RepositoryManager::new(exec.clone(), Some(store.clone())));
        let dir = temp_repo("settings");
        manager.open(&dir).await.unwrap();
        let service = LogService::new(
            exec,
            manager,
            Some(store.clone()),
            "git".to_string(),
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        );
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let mut events = service.subscribe_events();

        service
            .dispatch(
                &tab_id,
                "setSettings",
                json!({ "patch": { "showDetails": false, "compactRefs": false, "refsOnLeft": true, "columnWidths": { "author": 200 } } }),
            )
            .await
            .unwrap();
        let settings = service.settings();
        assert!(!settings.show_details);
        assert!(!settings.compact_refs && settings.refs_on_left);
        assert_eq!(settings.column_widths.author, 200);
        assert_eq!(settings.column_widths.date, 140, "defaults kept");
        // The production settings loader restores these preferences on reopen.
        let reloaded = load_settings(Some(&store));
        assert!(!reloaded.show_details);
        assert!(!reloaded.compact_refs && reloaded.refs_on_left);
        assert_eq!(reloaded.column_widths.author, 200);

        // The tab received a settings event.
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await
            .expect("settings event within 10s")
            .expect("sender alive");
        match event {
            LogTabEvent::Settings { settings, .. } => {
                assert!(!settings.show_details);
                assert!(!settings.compact_refs && settings.refs_on_left);
                assert_eq!(settings.column_widths.author, 200);
            }
            other => panic!("expected Settings event, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn close_tab_removes_the_tab() {
        let (service, dir) = service_with("close").await;
        let init = open(&service, &dir).await;
        let tab_id = init.tab_id.clone();
        let second = open(&service, &dir).await;
        assert_ne!(second.tab_id, tab_id);
        assert_eq!(service.tab_ids().len(), 2);

        assert!(service.close_tab(&tab_id).await);
        assert!(!service.close_tab(&tab_id).await);
        assert!(service.tab(&tab_id).is_none());
        assert!(service.tab(&second.tab_id).is_some());
        // Dispatching to a closed tab fails.
        let err = service
            .dispatch(&tab_id, "rows", json!({ "start": 0, "count": 1 }))
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_tab_of_an_unopened_repository_fails() {
        let (service, _dir) = service_with("missing").await;
        let err = service
            .open_tab(OpenTabRequest {
                mode: LogMode::Log,
                repo_roots: vec!["/definitely/not/open".to_string()],
                multi: false,
                filters: initial_filters(),
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)));
    }

    #[tokio::test]
    async fn multi_root_tab_merges_repositories() {
        let exec = test_exec();
        let manager = Arc::new(RepositoryManager::new(exec.clone(), None));
        let a = temp_repo_tagged("multi-a", "[a]");
        let b = temp_repo_tagged("multi-b", "[b]");
        for repo in [&a, &b] {
            git(repo, &["branch", "feature/x", "HEAD~2"]);
            git(repo, &["tag", "feature/x", "HEAD~1"]);
            git(repo, &["branch", "origin/feature/x", "HEAD"]);
            git(
                repo,
                &["update-ref", "refs/remotes/origin/feature/x", "HEAD~3"],
            );
        }
        manager.open(&a).await.unwrap();
        manager.open(&b).await.unwrap();
        let service = LogService::new(
            exec,
            manager,
            None,
            "git".to_string(),
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        );
        let init = service
            .open_tab(OpenTabRequest {
                mode: LogMode::Log,
                repo_roots: vec![a.to_string_lossy().into_owned()],
                multi: true,
                filters: initial_filters(),
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .unwrap();
        assert!(init.multi);
        assert_eq!(init.repos.len(), 2);
        // Refs of all repositories, with the root attached.
        let b_canonical = b.canonicalize().unwrap().to_string_lossy().into_owned();
        assert!(
            init.refs
                .iter()
                .any(|r| r.root.as_deref() == Some(b_canonical.as_str())),
            "refs: {:?}",
            init.refs
        );
        // Rows are merged by commit date and carry the repository index.
        let r = service
            .dispatch(&init.tab_id, "rows", json!({ "start": 0, "count": 100 }))
            .await
            .unwrap();
        assert_eq!(r["total"], 8);
        let rows = r["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 8);
        let indices: Vec<u64> = rows.iter().filter_map(|x| x["r"].as_u64()).collect();
        assert!(indices.contains(&0) && indices.contains(&1), "{indices:?}");
        // Both repositories' commits are present.
        let a_hash = git(&a, &["rev-parse", "HEAD"]).trim().to_string();
        let b_hash = git(&b, &["rev-parse", "HEAD"]).trim().to_string();
        let hashes: Vec<&str> = rows.iter().filter_map(|x| x["h"].as_str()).collect();
        assert!(hashes.contains(&a_hash.as_str()) && hashes.contains(&b_hash.as_str()));

        // A subject exclusive to A cannot match when the Paths chip limits the log to B.
        fs::write(a.join("a.txt"), "staged\n").unwrap();
        git(&a, &["add", "a.txt"]);
        fs::write(a.join("a.txt"), "working\n").unwrap();
        let index_before = git(&a, &["ls-files", "--stage"]);
        let mut filters = initial_filters();
        // The branches pane can select a branch and a tag with identical short
        // names in just one root. The other clone, tag and current branch differ.
        filters.roots = Some(vec![b_canonical]);
        let before = [&a, &b].map(|repo| git(repo, &["show-ref", "--head"]));
        // Same choices as the quick filter, Favorites and Recent: both the
        // local/tag and the local/remote pairs share a name but differ in tip.
        filters.users = vec!["Test".into()];
        filters.text = "[b]".into();
        for names in [
            vec![], // Clear keeps the author, text and selected repository.
            vec!["refs/heads/origin/feature/x"],
            vec!["refs/remotes/origin/feature/x"],
            vec!["refs/heads/feature/x", "refs/remotes/origin/feature/x"],
            vec!["refs/heads/feature/x"],
            vec!["refs/tags/feature/x"],
            vec!["refs/heads/feature/x", "refs/tags/feature/x"],
        ] {
            filters.branches = names.iter().map(|s| (*s).to_string()).collect();
            service
                .dispatch(&init.tab_id, "setFilters", json!({ "filters": filters }))
                .await
                .unwrap();
            let actual = service
                .dispatch(&init.tab_id, "rows", json!({ "start": 0, "count": 100 }))
                .await
                .unwrap();
            let rows = actual["rows"].as_array().unwrap();
            let mut args = vec![
                "rev-list",
                "--date-order",
                "--author=Test",
                "--fixed-strings",
                "--grep=[b]",
            ];
            if names.is_empty() {
                args.push("--all");
            } else {
                args.extend(names);
            }
            let expected = git(&b, &args);
            assert!(rows.iter().all(|r| r["r"] == 1));
            assert_eq!(
                rows.iter()
                    .map(|r| r["h"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected.lines().collect::<Vec<_>>()
            );
        }
        assert_eq!(
            before,
            [&a, &b].map(|repo| git(repo, &["show-ref", "--head"]))
        );
        filters.users = vec!["Nobody".into()];
        let unmatched = service
            .dispatch(&init.tab_id, "setFilters", json!({ "filters": filters }))
            .await
            .unwrap();
        assert_eq!(unmatched["total"], 0);
        filters.users.clear();
        filters.branches.clear();
        filters.text = "[a]".into();
        let empty = service
            .dispatch(&init.tab_id, "setFilters", json!({ "filters": filters }))
            .await
            .unwrap();
        assert_eq!(empty["total"], 0);
        assert_eq!(empty["done"], true);

        // The empty-state Reset filters button sends an explicit empty list of roots.
        filters.roots = Some(vec![]);
        filters.text.clear();
        service
            .dispatch(&init.tab_id, "setFilters", json!({ "filters": filters }))
            .await
            .unwrap();
        let restored = service
            .dispatch(&init.tab_id, "rows", json!({ "start": 0, "count": 100 }))
            .await
            .unwrap();
        let rows = restored["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 8);
        for (i, repo) in [&a, &b].iter().enumerate() {
            let mut actual: Vec<_> = rows
                .iter()
                .filter(|row| row["r"] == i)
                .map(|row| row["h"].as_str().unwrap())
                .collect();
            let history = git(repo, &["rev-list", "HEAD"]);
            let mut expected: Vec<_> = history.lines().collect();
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(actual, expected);
        }
        assert_eq!(git(&a, &["ls-files", "--stage"]), index_before);
        assert_eq!(fs::read_to_string(a.join("a.txt")).unwrap(), "working\n");
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    #[tokio::test]
    async fn open_tab_uses_the_live_executor_git_path() {
        // `ServiceInner` keeps no copy of the git executable: a tab opened
        // after `set_git_path` must spawn the streaming log with the new one.
        let exec = test_exec();
        let store = Store::open_in_memory().expect("store");
        let manager = Arc::new(RepositoryManager::new(exec.clone(), Some(Arc::new(store))));
        let dir = temp_repo("livegitpath");
        manager.open(&dir).await.expect("open repo");
        let service = LogService::new(
            exec.clone(),
            manager,
            None,
            "git".to_string(),
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        );

        let init = open(&service, &dir).await;
        let rows = service
            .dispatch(&init.tab_id, "rows", json!({ "start": 0, "count": 10 }))
            .await
            .expect("rows after a successful open");
        assert!(rows["total"].as_u64().unwrap() > 0, "initial log is empty");
        assert!(service.close_tab(&init.tab_id).await);

        exec.set_git_path(Some("/nonexistent/rebased-git"));
        let err = service
            .open_tab(OpenTabRequest {
                mode: LogMode::Log,
                repo_roots: vec![dir.to_string_lossy().into_owned()],
                multi: false,
                filters: initial_filters(),
                options: default_options(),
                compare: None,
                select: None,
            })
            .await
            .unwrap_err();
        match err {
            CoreError::Git(e) => assert!(
                e.message.contains("Cannot run git"),
                "unexpected message: {}",
                e.message
            ),
            other => panic!("expected CoreError::Git, got {other:?}"),
        }

        // Back to the real git: the same service opens tabs again.
        exec.set_git_path(None);
        let init = open(&service, &dir).await;
        let rows = service
            .dispatch(&init.tab_id, "rows", json!({ "start": 0, "count": 10 }))
            .await
            .expect("rows after restoring git");
        assert!(rows["total"].as_u64().unwrap() > 0);
        assert!(service.close_tab(&init.tab_id).await);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_json_merge_is_deep_for_objects() {
        let mut base = serde_json::to_value(default_log_settings()).unwrap();
        merge_json(
            &mut base,
            &json!({ "columns": { "hash": true }, "unknownFutureKey": 1 }),
        );
        assert_eq!(base["columns"]["hash"], true);
        assert_eq!(base["columns"]["author"], true, "siblings kept");
        assert_eq!(base["unknownFutureKey"], 1);
        // Replacing a scalar overrides; replacing an object with a scalar
        // replaces wholesale.
        merge_json(&mut base, &json!({ "compactRefs": false }));
        assert_eq!(base["compactRefs"], false);
    }
}
