//! Merge DTOs: `MergeChange`, `ChangeState`, `MergeInit`, `MergeProgress`,
//! `MergeFinish`, `MergeSettings` (Wave 1, P0-A — see docs/CONTRACTS.md §4, §6).
//!
//! Mirrors `src/shared/mergeProtocol.ts` and the shared data shapes of
//! `src/shared/mergeModel.ts` of the reference implementation. Line numbers
//! are 0-based (docs/CONTRACTS.md §1.4).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// IntelliJ's "Ignore" diff setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum IgnorePolicy {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "trim")]
    Trim,
    #[serde(rename = "whitespace")]
    Whitespace,
}

/// MergeConflictType.Type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ChangeKind {
    #[serde(rename = "inserted")]
    Inserted,
    #[serde(rename = "deleted")]
    Deleted,
    #[serde(rename = "modified")]
    Modified,
    #[serde(rename = "conflict")]
    Conflict,
}

/// One side of a merge (excluding the base).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum Side {
    #[serde(rename = "left")]
    Left,
    #[serde(rename = "right")]
    Right,
}

/// Any of the three merge panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ThreeSide {
    #[serde(rename = "left")]
    Left,
    #[serde(rename = "base")]
    Base,
    #[serde(rename = "right")]
    Right,
}

/// A merge change (TextMergeChange + MergeLineFragment): line ranges [x0, x1) in the three revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeChange {
    pub index: u32,
    /// Base line range [x0, x1).
    #[ts(type = "[number, number]")]
    pub base: [i32; 2],
    /// Left line range [x0, x1).
    #[ts(type = "[number, number]")]
    pub left: [i32; 2],
    /// Right line range [x0, x1).
    #[ts(type = "[number, number]")]
    pub right: [i32; 2],
    pub kind: ChangeKind,
    /// MergeConflictType.isChange(LEFT / RIGHT)
    pub left_change: bool,
    pub right_change: bool,
    /// Conflict with the TEXT resolution strategy: "Resolve Automatically" can merge it.
    pub can_resolve: bool,
}

/// Per change state (TextMergeChange.State): result line range and resolved flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChangeState {
    pub start: i32,
    pub end: i32,
    pub resolved_left: bool,
    pub resolved_right: bool,
    /// One side of a conflict was applied; applying the other side appends ("isOnesideAppliedConflict").
    pub oneside: bool,
}

/// A line edit of the result: lines [start, end) replaced by `lines`, applied in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LineEdit {
    pub start: i32,
    pub end: i32,
    pub lines: Vec<String>,
}

/// One part of a title made of plain and bold segments,
/// like IntelliJ's "Changes from <b>master</b>".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TitlePart {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bold: Option<bool>,
}

/// Word-level inline diff highlighting mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum HighlightMode {
    #[serde(rename = "words")]
    Words,
    #[serde(rename = "lines")]
    Lines,
    #[serde(rename = "none")]
    None,
}

/// Settings of the three-pane merge window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeSettings {
    pub highlight: HighlightMode,
    pub ignore: IgnorePolicy,
    pub sync_scroll: bool,
    /// "Automatically apply non-conflicting changes"
    pub auto_apply: bool,
    /// "Collapse Unchanged Fragments" (TextDiffSettings.isExpandByDefault inverted).
    pub collapse_unchanged: bool,
}

/// Titles of the three merge panes, each a list of plain/bold parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeTitles {
    pub left: Vec<TitlePart>,
    pub result: Vec<TitlePart>,
    pub right: Vec<TitlePart>,
}

/// Saved progress of a file in the iterative Conflicts dialog
/// (MergeConflictModel kept by MergeConflictIterativeDataHolder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeProgress {
    /// Result lines.
    pub lines: Vec<String>,
    pub states: Vec<ChangeState>,
    pub content_modified: bool,
}

/// Initial payload of a merge window session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeInit {
    /// Repository-relative path of the conflicted file.
    pub path: String,
    pub file_name: String,
    /// Left = Yours, right = Theirs (already swapped during a rebase).
    pub titles: MergeTitles,
    /// Base revision content.
    pub base: String,
    /// Left revision content.
    pub left: String,
    /// Right revision content.
    pub right: String,
    pub settings: MergeSettings,
    /// "Diff & Merge > Context lines" (1, 2, 4, 8, or -1 to disable collapsing).
    pub context_lines: i32,
    /// Opened from the iterative Conflicts dialog: "Save and Close" instead of "Cancel".
    pub iterative: bool,
    /// Progress to continue from (iterative mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub progress: Option<MergeProgress>,
}

/// MergeResult: how the merge window was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum MergeResult {
    #[serde(rename = "CANCEL")]
    Cancel,
    #[serde(rename = "LEFT")]
    Left,
    #[serde(rename = "RIGHT")]
    Right,
    #[serde(rename = "RESOLVED")]
    Resolved,
}

/// Sent by the merge window when it finishes (`merge:<sessionId>` / `flushAndClose`,
/// docs/CONTRACTS.md §6): the result text and the model state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeFinish {
    pub result: MergeResult,
    /// Result lines (LF separated; the host restores the line separators of the file).
    pub lines: Vec<String>,
    pub states: Vec<ChangeState>,
    pub content_modified: bool,
}

/// Compare Contents targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum CompareMode {
    #[serde(rename = "left-result")]
    LeftResult,
    #[serde(rename = "result-right")]
    ResultRight,
    #[serde(rename = "left-right")]
    LeftRight,
    #[serde(rename = "base-left")]
    BaseLeft,
    #[serde(rename = "base-result")]
    BaseResult,
    #[serde(rename = "base-right")]
    BaseRight,
}

/// Payload of the `merge:<sessionId>` / `merge:closeRequested` event
/// (docs/CONTRACTS.md §3): the host wants to close the window; the frontend
/// answers with `flushAndClose` (MergeFinish).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergeCloseRequest {
    pub session_id: String,
}
