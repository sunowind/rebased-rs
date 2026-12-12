//! Commit DTOs: `CommitViewState`, `ChangeListInfo`, `ShelfInfo`, `StashInfo`,
//! `CommitOptionsState` (Wave 1, P0-A — see docs/CONTRACTS.md §4).
//!
//! Mirrors `src/shared/commitProtocol.ts` of the reference implementation.

use crate::git::{Change, OngoingOperation};
use serde::{Deserialize, Serialize};

/// One repository of the Commit tool window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitRepoInfo {
    pub root: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub head_hash: Option<String>,
    pub operation: OngoingOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_head_name: Option<String>,
    /// Short hash (or branch) being rebased onto / merged / cherry-picked.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub operation_target: Option<String>,
    /// Opaque Commit-banner identity; never derived from the abbreviated target.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_abort_token: Option<String>,
}

/// Commit message author / sign-off options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitOptionsState {
    /// `--author` override, empty = configured identity.
    pub author: String,
    /// Add `Signed-off-by` trailer.
    pub sign_off: bool,
    /// "Create extra commit with file movements".
    pub extra_move_commit: bool,
}

/// Git identity / signing configuration in effect for the Commit tool window
/// (the values of `user.name`, `user.email`, `commit.gpgsign`,
/// `user.signingkey` and `gpg.format` of the first repository).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitIdentity {
    /// `user.name` (empty when unconfigured).
    pub name: String,
    /// `user.email` (empty when unconfigured).
    pub email: String,
    /// `commit.gpgsign`.
    pub signing_enabled: bool,
    /// `user.signingkey`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub signing_key: Option<String>,
    /// `gpg.format`: `"openpgp"` / `"ssh"` / `"x509"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub gpg_format: Option<String>,
}

/// What a double click on a file does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum DoubleClickAction {
    #[serde(rename = "diff")]
    Diff,
    #[serde(rename = "source")]
    Source,
}

/// View settings of the Commit tool window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitViewSettings {
    pub group_by_directory: bool,
    pub group_by_repository: bool,
    pub show_ignored: bool,
    /// What a double click on a file does.
    pub double_click: DoubleClickAction,
    /// Show Diff Preview: the diff editor follows the selected file (single click or arrow keys).
    pub show_diff_preview: bool,
    pub show_recycled_shelves: bool,
}

/// One file of a shelf, with the stored blob hashes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShelfFileInfo {
    /// Absolute path of the repository root.
    pub root: String,
    /// Repository-relative path (forward slashes). For deleted files, the old path.
    pub path: String,
    /// Previous path for renames and copies.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_path: Option<String>,
    pub status: crate::git::ChangeStatus,
    /// Index (staged) status letter, from `git status`. Only for local changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub index: Option<String>,
    /// Work tree status letter, from `git status`. Only for local changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub work_tree: Option<String>,
    /// Lines added / removed (numstat), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub additions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub deletions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub binary: Option<bool>,
    /// Blob hash of the shelved (new) content.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_blob: Option<String>,
    /// Blob hash of the pre-shelve (old) content.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub new_blob: Option<String>,
}

/// A shelved changelist with its stored files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShelfInfo {
    pub id: String,
    pub root: String,
    pub name: String,
    /// Unix seconds.
    pub date: i64,
    pub files: Vec<ShelfFileInfo>,
    /// Deleted shelves stay in "Recently Deleted" until cleaned.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub deleted: Option<bool>,
}

/// A stash entry as shown in the Commit tool window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StashInfo {
    pub index: u32,
    /// `stash@{N}`
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub hash: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    /// Unix seconds.
    pub date: i64,
    pub root: String,
    pub repo_name: String,
}

/// A changelist with its resolved changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChangelistEntry {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub comment: Option<String>,
    pub is_default: bool,
    /// Files are keyed as `${root}\u0000${path}`.
    pub files: Vec<String>,
    pub changes: Vec<Change>,
}

/// Full state of the Commit tool window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitViewState {
    pub repos: Vec<CommitRepoInfo>,
    pub changelists: Vec<ChangelistEntry>,
    pub unversioned: Vec<Change>,
    pub ignored: Vec<Change>,
    pub conflicts: Vec<Change>,
    /// Included (checked) file keys `${root}\0${path}`.
    pub included: Vec<String>,
    pub settings: CommitViewSettings,
    pub options: CommitOptionsState,
    pub shelves: Vec<ShelfInfo>,
    pub stashes: Vec<StashInfo>,
    pub message_history: Vec<String>,
    pub loading: bool,
}
