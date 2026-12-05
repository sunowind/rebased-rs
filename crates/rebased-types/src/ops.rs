//! Git ops DTOs: `PushPlan`, `RebaseTodoItem`, `WorktreeInfo`, `ConflictContext`
//! (Wave 1, P0-A — see docs/CONTRACTS.md §4).
//!
//! Skeleton payloads for Phase 3; the method names / scopes are already frozen
//! in docs/CONTRACTS.md, the field details may be tuned by the Phase 3 worker
//! (appendix-level change only).

use crate::merge::TitlePart;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One git worktree of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WorktreeInfo {
    /// Absolute path of the worktree.
    pub path: String,
    /// HEAD hash, null for an empty worktree.
    pub head: Option<String>,
    /// Checked out branch short name, null when detached / bare.
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    /// Locked worktrees carry an optional reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub locked: Option<String>,
    /// Prunable worktrees carry the reason (stale / gone).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub prunable: Option<String>,
}

/// A push preview / plan (force push, tags, upstream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PushPlan {
    pub root: String,
    pub remote: String,
    /// Branch to push (short name).
    pub branch: String,
    /// Remote ref the branch tracks, null when the branch has no upstream.
    pub upstream: Option<String>,
    /// Commits that would be pushed / that the upstream is ahead.
    pub ahead: u32,
    pub behind: u32,
    /// Whether the push requires `--force` / `--force-with-lease`.
    pub force: bool,
}

/// An interactive rebase todo line action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RebaseTodoAction {
    #[serde(rename = "pick")]
    Pick,
    #[serde(rename = "reword")]
    Reword,
    #[serde(rename = "edit")]
    Edit,
    #[serde(rename = "squash")]
    Squash,
    #[serde(rename = "fixup")]
    Fixup,
    #[serde(rename = "drop")]
    Drop,
    #[serde(rename = "exec")]
    Exec,
    #[serde(rename = "break")]
    Break,
}

/// One line of an interactive rebase todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RebaseTodoItem {
    pub action: RebaseTodoAction,
    /// Commit hash, null for `exec` / `break` lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hash: Option<String>,
    /// Subject / command, null for `break` lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
}

/// Context of one conflicted file, shown in the iterative Conflicts dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConflictContext {
    pub root: String,
    /// Repository-relative path (forward slashes).
    pub path: String,
    /// "Yours" pane title parts (already swapped during a rebase).
    pub left_title: Vec<TitlePart>,
    /// "Theirs" pane title parts (already swapped during a rebase).
    pub right_title: Vec<TitlePart>,
    /// Stage-2 (ours) blob reference, null when the side is missing.
    pub ours: Option<String>,
    /// Stage-3 (theirs) blob reference, null when the side is missing.
    pub theirs: Option<String>,
}
