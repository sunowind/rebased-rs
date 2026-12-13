//! Log DTOs: `LogFilters`, `LogOptions`, `LogUiSettings`, `RowData`,
//! `DetailsResult`, `FileDiffResult` (Wave 1, P0-A — see docs/CONTRACTS.md §4,
//! method table §7).
//!
//! Mirrors `src/shared/logProtocol.ts` of the reference implementation.

use crate::git::{Change, CommitDetails, GraphRow, OngoingOperation, Ref};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Line range filter on a single file (0-based, end exclusive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogLineRange {
    pub path: String,
    /// 0-based start line.
    pub start: i32,
    /// 0-based end line (exclusive).
    pub end: i32,
}

/// Filters of a log tab (docs/CONTRACTS.md §7 `log.setFilters`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogFilters {
    pub branches: Vec<String>,
    pub users: Vec<String>,
    /// Unix seconds, omitted = open ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub until: Option<i64>,
    pub paths: Vec<String>,
    pub text: String,
    pub regex: bool,
    pub match_case: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub follow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub lines: Option<LogLineRange>,
    /// Multi-root log: shown roots (empty = all).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub roots: Option<Vec<String>>,
}

/// Sort order of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum LogSort {
    #[serde(rename = "topo")]
    Topo,
    #[serde(rename = "date")]
    Date,
}

/// Graph / view options of a log tab (docs/CONTRACTS.md §7 `log.setOptions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogOptions {
    pub sort: LogSort,
    pub first_parent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub no_merges: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub collapse_linear: Option<bool>,
}

/// Visible log columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogColumns {
    pub author: bool,
    pub date: bool,
    pub hash: bool,
    pub signature: bool,
}

/// Widths (px) of the log columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogColumnWidths {
    pub author: u32,
    pub date: u32,
    pub hash: u32,
    pub signature: u32,
}

/// Where the diff preview pane is docked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum DiffPreviewLocation {
    #[serde(rename = "bottom")]
    Bottom,
    #[serde(rename = "right")]
    Right,
}

/// View options shared by all log tabs (IntelliJ VcsLogUiProperties).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogUiSettings {
    pub show_branches: bool,
    pub columns: LogColumns,
    pub column_widths: LogColumnWidths,
    pub compact_refs: bool,
    pub show_tag_names: bool,
    /// View Options > Long Edges.
    pub show_long_edges: bool,
    pub prefer_commit_date: bool,
    pub refs_on_left: bool,
    pub show_details: bool,
    pub show_root_names: bool,
    pub highlight_my_commits: bool,
    pub highlight_merge_commits: bool,
    pub highlight_current_branch: bool,
    pub changes_group_by_directory: bool,
    pub changes_group_by_repository: bool,
    pub show_only_affected_changes: bool,
    /// Configure Layout > Show Diff Preview / Diff Preview Location.
    pub show_diff_preview: bool,
    pub diff_preview_location: DiffPreviewLocation,
    /// Diff preview viewer: unified instead of side-by-side, and collapsed unchanged fragments.
    pub diff_unified: bool,
    pub diff_collapse_unchanged: bool,
    pub diff_preview_size: u32,
    pub branches_group_by_directory: bool,
    pub branches_group_by_repository: bool,
    pub branches_show_tags: bool,
    pub branches_single_click_filter: bool,
    pub branches_single_click_navigate: bool,
    /// Branches pane: Show My Branches.
    pub show_my_branches: bool,
    /// Width of the right panel and the branches panel, px.
    pub right_width: u32,
    pub branches_width: u32,
}

/// Kind of a log tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum LogMode {
    #[serde(rename = "log")]
    Log,
    #[serde(rename = "history")]
    History,
    #[serde(rename = "compare")]
    Compare,
}

/// HEAD state of one repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RepoHead {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub hash: Option<String>,
    pub detached: bool,
    /// Ongoing operation; `None` serializes as `"none"`.
    pub operation: OngoingOperation,
    /// Same observed rebase step as the Commit sidebar; never reused between repositories.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_abort_token: Option<String>,
}

/// One repository of a multi-root log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogRepo {
    pub root: String,
    pub name: String,
    pub head: RepoHead,
    /// Index into the IntelliJ root color palette.
    pub color: u32,
}

/// `user.name` / `user.email`, for "me" and "My Commits".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogMe {
    pub name: String,
    pub email: String,
}

/// Compare tab banner (for `LogMode::Compare`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogCompare {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub with: String,
}

/// Initial payload of a freshly opened log tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogInit {
    pub tab_id: String,
    pub mode: LogMode,
    pub title: String,
    pub repos: Vec<LogRepo>,
    /// The log shows commits of all repositories in `repos` (IntelliJ multi-root log).
    pub multi: bool,
    pub root: String,
    /// References; with `multi`, of all repositories, each with `root` set.
    pub refs: Vec<Ref>,
    pub head: RepoHead,
    pub filters: LogFilters,
    pub options: LogOptions,
    pub settings: LogUiSettings,
    /// `user.name` / `user.email`, for "me" and "My Commits".
    pub me: LogMe,
    /// For compare tabs: banner text.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub compare: Option<LogCompare>,
    /// Hash to select after loading.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub select: Option<String>,
}

/// One table row, short keys to keep messages small.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RowData {
    /// Commit hash.
    pub h: String,
    /// Parent hashes.
    pub p: Vec<String>,
    /// Subject.
    pub s: String,
    /// Author name.
    pub an: String,
    /// Author email.
    pub ae: String,
    /// Author date, Unix seconds.
    pub at: i64,
    /// Committer name.
    pub cn: String,
    /// Commit date, Unix seconds.
    pub ct: i64,
    /// Decorations: full ref names pointing at this commit.
    pub refs: Vec<String>,
    /// Graph row of this commit.
    pub g: GraphRow,
    /// In the current branch (reachable from HEAD).
    pub b: bool,
    /// Index of the repository in `LogInit.repos` (multi-root log).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub r: Option<u32>,
}

/// A page of log rows (`log:<tabId>` / `rows`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RowsResult {
    pub start: u32,
    pub rows: Vec<RowData>,
    pub total: u32,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub error: Option<String>,
    /// Model generation: rows of an older generation must not be mixed with newer ones.
    pub gen: u32,
}

/// Repo state refresh notification for a log tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RefreshEvent {
    pub refs: Vec<Ref>,
    pub head: RepoHead,
    pub repos: Vec<LogRepo>,
    pub total: u32,
    pub done: bool,
    pub gen: u32,
}

/// Left / right revision pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RevRange {
    pub left: String,
    pub right: String,
}

/// Changes relative to one parent commit ("Show Changes to Parents").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ParentChanges {
    pub parent: String,
    pub changes: Vec<Change>,
}

/// Commit details result (`log.getDetails`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DetailsResult {
    pub details: Vec<CommitDetails>,
    pub changes: Vec<Change>,
    pub left: String,
    pub right: String,
    /// Per-repository revisions when the selected commits belong to several repositories.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub revs: Option<HashMap<String, RevRange>>,
    /// For merge commits shown with "Show Changes to Parents".
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub to_parents: Option<Vec<ParentChanges>>,
}

/// Context actions state of the selected commits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ContextInfo {
    /// All selected commits are reachable from HEAD.
    pub in_head: bool,
    /// Some selected commit is already in the upstream of the current branch.
    pub pushed: bool,
    pub has_merges: bool,
    /// HEAD is the selected commit.
    pub is_head: bool,
    /// Refs that point at the single selected commit.
    pub refs: Vec<Ref>,
    /// URL of the commit on GitHub / GitLab / Bitbucket, when the remote is a known host.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub web_url: Option<String>,
    /// Ongoing operation; `None` serializes as `"none"`.
    pub operation: OngoingOperation,
    /// Selected commits belong to more than one repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub mixed_roots: Option<bool>,
    /// The repository has remote branches (for Add Commits to Remote Branch).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub has_remote_branches: Option<bool>,
}

/// GPG signature status of a commit (%G?): G good, B bad, U unknown validity,
/// X/Y expired, R revoked, E cannot check, N none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SignatureInfo {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub signer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub key: Option<String>,
}

/// Line kind of a unified diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum DiffLineKind {
    /// Context line.
    #[serde(rename = " ")]
    Context,
    #[serde(rename = "-")]
    Removed,
    #[serde(rename = "+")]
    Added,
}

/// One line of a unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// ' ' context, '-' removed, '+' added.
    pub t: DiffLineKind,
    pub s: String,
}

/// One hunk of a unified diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    pub old_start: i32,
    pub old_lines: i32,
    pub new_start: i32,
    pub new_lines: i32,
    pub lines: Vec<DiffLine>,
}

/// A file diff, computed on the host (`log.getFileDiff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffResult {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_path: Option<String>,
    pub binary: bool,
    /// Too large to show in the preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub too_large: Option<bool>,
    pub hunks: Vec<DiffHunk>,
    /// Line counts of both versions, to show the size of collapsed fragments.
    pub old_total: u32,
    pub new_total: u32,
}

/// One line of a blame (`blame.*` method table, docs/CONTRACTS.md §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BlameLine {
    /// 0-based line number in the blamed revision.
    pub line: u32,
    /// 0-based line in the owning commit, omitted when unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub original_line: Option<u32>,
    /// Hash of the commit that last touched this line.
    pub hash: String,
    pub author: String,
    /// Unix seconds.
    pub author_time: i64,
    pub summary: String,
    /// Repository-relative path in the blamed commit (forward slashes).
    pub filename: String,
}
