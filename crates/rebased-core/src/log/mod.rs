//! Git log engine — Wave 2, P1-B/P1-C.
//!
//! Submodules: `filters` (LogFilters -> git log args), `stream` (streaming
//! parser), `model` (multi-repo merged paging + gen), `details`
//! (CommitDetails/Changes/toParents/containingBranches/GPG/webUrl),
//! `file_diff`, `blame` (--porcelain), `in_memory` (Git 2.38+ merge-tree),
//! `service` (multi-tab LogService).
//!
//! The streaming `git log` process reports its startup command through
//! `stream::ConsoleSink`; the `GitExecutor` has no public console-inject API
//! (exec.rs is outside this module's scope), so `service::LogTabEvent`
//! carries those lines on the log event channel and the host layer bridges
//! them into the Git console.

pub mod blame;
pub mod details;
pub mod file_diff;
pub mod filters;
pub mod in_memory;
pub mod model;
pub mod service;
pub mod stream;

pub use details::{
    commit_web_url, containing_branches, load_changes, load_changes_to_parents, load_details,
    parse_name_status, remote_web_url, EMPTY_TREE,
};
pub use file_diff::{file_diff, parse_unified_diff, read_revision_text, WORKTREE};
pub use in_memory::{
    add_commits_to_remote_branch, drop_selected_changes, extract_selected_changes, undo_edit,
    EditResult, InMemoryError,
};
pub use service::{LogService, LogTabEvent, OpenTabRequest, LOG_SETTINGS_KV_KEY};

#[cfg(test)]
mod graph_options_tests;
