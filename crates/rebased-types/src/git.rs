//! Git core DTOs: `Change`, `Ref`, `Remote`, `Stash`, `RepoInfo`, `Commit`,
//! `CommitDetails`, `GraphRow` (Wave 1, P0-A — see docs/CONTRACTS.md §4).
//!
//! Mirrors `src/shared/types.ts` of the reference implementation: field names,
//! optionality and wire semantics are kept identical (camelCase JSON).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Status letter of a change, like the file colors in IntelliJ:
/// M modified (blue), A added (green), D deleted (gray), R renamed / moved (blue),
/// C copied, T type changed, U merge conflict (red), ? unversioned (brown/red), ! ignored (olive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ChangeStatus {
    #[serde(rename = "M")]
    Modified,
    #[serde(rename = "A")]
    Added,
    #[serde(rename = "D")]
    Deleted,
    #[serde(rename = "R")]
    Renamed,
    #[serde(rename = "C")]
    Copied,
    #[serde(rename = "T")]
    TypeChanged,
    #[serde(rename = "U")]
    Unmerged,
    #[serde(rename = "?")]
    Unversioned,
    #[serde(rename = "!")]
    Ignored,
}

/// A local change (modified / added / deleted / renamed / unversioned / ignored file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Change {
    /// Absolute path of the repository root.
    pub root: String,
    /// Repository-relative path (forward slashes). For deleted files, the old path.
    pub path: String,
    /// Previous path for renames and copies.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    /// Index (staged) status letter, from `git status`. Only for local changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub index: Option<String>,
    /// Work tree status letter, from `git status`. Only for local changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub work_tree: Option<String>,
    /// Lines added / removed (numstat), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub additions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub deletions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub binary: Option<bool>,
}

/// Kind of a ref shown in the log / branches UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RefType {
    #[serde(rename = "HEAD")]
    Head,
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "remote")]
    Remote,
    #[serde(rename = "tag")]
    Tag,
    #[serde(rename = "stash")]
    Stash,
}

/// A ref (branch / tag / remote branch / stash) pointing at a commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Ref {
    /// Full ref name, for example refs/heads/master.
    pub full_name: String,
    /// Short name, for example master, origin/master, v1.0.
    pub name: String,
    #[serde(rename = "type")]
    pub ref_type: RefType,
    pub hash: String,
    /// Upstream short name for local branches, for example origin/master.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub upstream_gone: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ahead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub behind: Option<u32>,
    /// For remote branches: the remote name.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub current: Option<bool>,
    /// Commit time of the ref target (Unix seconds), used for sorting "Recent" branches.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub date: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub favorite: Option<bool>,
    /// Repository root, set where refs of several repositories are mixed (multi-root log).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub root: Option<String>,
}

/// A configured remote of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Remote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

/// A stash entry (`stash@{N}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Stash {
    pub index: u32,
    /// `stash@{N}`
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub hash: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub branch: Option<String>,
    /// Unix seconds.
    #[ts(type = "number")]
    pub date: i64,
}

/// Ongoing repository state machine (merge / rebase / cherry-pick / ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum OngoingOperation {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "merge")]
    Merge,
    #[serde(rename = "rebase")]
    Rebase,
    #[serde(rename = "cherry-pick")]
    CherryPick,
    #[serde(rename = "revert")]
    Revert,
    #[serde(rename = "bisect")]
    Bisect,
    #[serde(rename = "am")]
    Am,
}

/// State of one open repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoInfo {
    pub root: String,
    /// Folder name of the root, shown in the UI.
    pub name: String,
    /// Current branch short name, omitted when HEAD is detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub head_hash: Option<String>,
    pub detached: bool,
    pub operation: OngoingOperation,
    /// For a rebase: branch being rebased and onto.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rebase_head_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Fresh repository with no commits.
    pub empty: bool,
    pub shallow: bool,
}

/// One commit of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub author_date: i64,
    pub committer_name: String,
    pub committer_email: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub commit_date: i64,
    /// Decorations: full ref names pointing at this commit.
    pub refs: Vec<String>,
    /// Root of the repository the commit belongs to.
    pub root: String,
}

/// A commit with its full message body and GPG signature info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CommitDetails {
    pub hash: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub author_date: i64,
    pub committer_name: String,
    pub committer_email: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub commit_date: i64,
    /// Decorations: full ref names pointing at this commit.
    pub refs: Vec<String>,
    /// Root of the repository the commit belongs to.
    pub root: String,
    pub body: String,
    /// GPG signature status letter from %G?
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signer: Option<String>,
}

/// A shelved changelist (IntelliJ shelf).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ShelvedChangeList {
    pub id: String,
    pub root: String,
    pub name: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub date: i64,
    pub files: Vec<Change>,
    /// Deleted shelves stay in "Recently Deleted" until cleaned.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub deleted: Option<bool>,
}

/// A changelist grouping local changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChangeListInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub comment: Option<String>,
    pub is_default: bool,
    /// Files are keyed as `${root}\u0000${path}`.
    pub files: Vec<String>,
}

/// One row of the commit graph, computed on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GraphRow {
    /// Lane of the commit circle.
    pub lane: u32,
    pub color: u32,
    /// Edges drawn in the row.
    pub edges: Vec<GraphEdge>,
    /// Total lane count in this row, used for column width.
    pub width: u32,
    /// Segment id per lane at the row top / bottom boundary (-1 = free). Used by the long edge pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub top: Option<Vec<i32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bottom: Option<Vec<i32>>,
}

/// Direction of a long edge stub arrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum EdgeArrow {
    /// Arrow at the middle of the row pointing down (to the parent).
    #[serde(rename = "down")]
    Down,
    /// Arrow at the middle of the row pointing up (to the child).
    #[serde(rename = "up")]
    Up,
}

/// One edge of a graph row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GraphEdge {
    pub from_lane: u32,
    /// 0 top, 1 middle.
    #[ts(type = "0 | 1")]
    pub from_y: u8,
    pub to_lane: u32,
    /// 1 middle, 2 bottom.
    #[ts(type = "1 | 2")]
    pub to_y: u8,
    pub color: u32,
    /// Dashed edge, for an edge that goes to a commit not loaded / filtered out.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub dashed: Option<bool>,
    /// Edge segment (child commit -> parent commit) this part belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub seg: Option<i32>,
    /// Long edge stub arrow.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub arrow: Option<EdgeArrow>,
    /// Hash of the commit at the other end of a long edge stub (click to jump).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub jump: Option<String>,
}
