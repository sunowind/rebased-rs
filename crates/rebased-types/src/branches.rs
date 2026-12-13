//! Branches DTOs: `BranchesState`, `BranchesRepo`, `BranchRef`, `ActionItem`,
//! `RefAddress` (Wave 1, P0-A — see docs/CONTRACTS.md §4).
//!
//! Mirrors `src/shared/branchesProtocol.ts` of the reference implementation.

use crate::git::OngoingOperation;
use serde::{Deserialize, Serialize};

/// Kind of a ref shown in the Branches popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum BranchRefKind {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "remote")]
    Remote,
    #[serde(rename = "tag")]
    Tag,
}

/// One entry of an action list (top actions or a ref submenu).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ActionItem {
    pub label: String,
    /// Icon path under media/icons, e.g. "vcs/push".
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub icon: Option<String>,
    /// Shortcut text shown on the right, platform specific ("⌘T" / "Ctrl+T").
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub shortcut: Option<String>,
    /// Identifier the host runs: a command id, or a ref action id for submenus.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub separator: Option<bool>,
}

/// One ref (branch / remote branch / tag) of the Branches popup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchRef {
    /// Short name: master, origin/master, v1.0.
    pub name: String,
    pub full_name: String,
    /// Commit of the displayed ref. Common rows do not name one checkout target.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub hash: Option<String>,
    #[serde(rename = "type")]
    pub ref_type: BranchRefKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub current: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub favorite: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub ahead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub behind: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub upstream: Option<String>,
    /// For remote branches: the remote name.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub remote: Option<String>,
}

/// One repository of the Branches tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesRepo {
    pub root: String,
    pub name: String,
    /// Current branch, omitted when HEAD is detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub head_hash: Option<String>,
    pub operation: OngoingOperation,
    /// Only the popup opened for this root may offer these actions.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub operation_actions: Option<Vec<ActionItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_abort_token: Option<String>,
    /// Recently checked out local branches, newest first (without the current one).
    pub recent: Vec<String>,
    pub refs: Vec<BranchRef>,
}

/// Settings of the Branches tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesSettings {
    pub group_by_directory: bool,
    pub group_by_repository: bool,
    pub show_recent: bool,
    pub show_tags: bool,
    /// "Add in Search Results: Actions".
    pub search_actions: bool,
    /// Execute branch operations on all roots (synchronous branch control).
    pub sync_control: bool,
}

/// Full state of the Branches tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesState {
    /// macOS shortcut symbols (⌘⇧⌥) instead of Ctrl+Shift+Alt.
    pub mac: bool,
    pub repos: Vec<BranchesRepo>,
    /// Synchronous branch control is active (several repositories and the setting is on).
    pub sync: bool,
    /// With synchronous control: refs present in every repository (current when current everywhere).
    pub common: Vec<BranchRef>,
    /// Top actions: Update Project…, Commit…, Push…, ongoing operation actions, New Branch…, Checkout Tag or Revision….
    pub top: Vec<ActionItem>,
    pub settings: BranchesSettings,
    pub fetching: bool,
}

/// Address of a ref in a request from the tab. `root` is omitted for refs of
/// the synchronous (common) section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RefAddress {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub ref_type: BranchRefKind,
}
