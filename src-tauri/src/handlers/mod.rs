//! RPC namespace handlers (the routing table of docs/CONTRACTS.md §2.3).
//!
//! Every namespace lives in its own module and exposes
//! `dispatch(app, state, method, params)` (or an instance variant taking the
//! routed id). The Tauri-free `*_core` helpers hold the actual work so the
//! end-to-end smoke test can drive them without an `AppHandle`.

pub mod app;
pub mod blame;
pub mod branches;
pub mod commit;
pub mod dialog;
pub mod diff;
pub mod log;
pub mod merge;
pub mod ops;

#[cfg(test)]
pub mod test_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rebased_core::repo::Repository;
use rebased_types::{Change, CommitViewState};
use serde_json::Value;
use tauri::AppHandle;

use crate::errors::not_found;
use crate::rpc::RpcError;
use crate::AppState;

/// Repository root from the params, falling back to the active repository.
pub(crate) fn require_root(
    state: &AppState,
    root: Option<String>,
) -> Result<String, RpcError> {
    match root {
        Some(root) if !root.trim().is_empty() => Ok(root),
        _ => state
            .active_root()
            .ok_or_else(|| not_found("no repository is open")),
    }
}

/// The open [`Repository`] at `root` (or the active one).
pub(crate) fn require_repo(
    state: &AppState,
    root: Option<String>,
) -> Result<(String, Arc<Repository>), RpcError> {
    let root = require_root(state, root)?;
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found(format!("repository is not open: {root}")))?;
    let root = repo.root().to_string_lossy().into_owned();
    Ok((root, repo))
}

/// Every open repository root, in workbench (sorted) order.
pub(crate) fn repo_roots(state: &AppState) -> Vec<String> {
    state
        .repos
        .repositories()
        .iter()
        .map(|r| r.root().to_string_lossy().into_owned())
        .collect()
}

/// `"${root}\0${path}"` → `(root, path)` (docs/CONTRACTS.md change keys).
pub(crate) fn split_change_key(key: &str) -> Option<(String, String)> {
    key.split_once('\0')
        .map(|(root, path)| (root.to_string(), path.to_string()))
}

/// All changes known to a `CommitViewState` (changelists + unversioned +
/// ignored + conflicts), first-seen order.
pub(crate) fn all_changes(state: &CommitViewState) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::new();
    for list in &state.changelists {
        out.extend(list.changes.iter().cloned());
    }
    out.extend(state.unversioned.iter().cloned());
    out.extend(state.ignored.iter().cloned());
    out.extend(state.conflicts.iter().cloned());
    out
}

/// The changes behind `keys`, from the already-built view state.
pub(crate) fn changes_for_keys(state: &CommitViewState, keys: &[String]) -> Vec<Change> {
    let all = all_changes(state);
    keys.iter()
        .filter_map(|key| {
            all.iter()
                .find(|c| rebased_core::commit::change_key_of(c) == *key)
                .cloned()
        })
        .collect()
}

/// Absolute path of a repository-relative change path.
pub(crate) fn abs_path(root: &str, rel: &str) -> PathBuf {
    Path::new(root).join(rel)
}

/// Copies `text` to the system clipboard.
pub(crate) fn write_clipboard(app: &AppHandle, text: &str) -> Result<(), RpcError> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard()
        .write_text(text)
        .map_err(|e| RpcError::new("clipboard.failed", format!("clipboard write failed: {e}")))
}

/// Opens a file / URL with the platform handler (macOS `open`).
pub(crate) fn open_external(target: &str) -> Result<(), RpcError> {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(target)
        .spawn()
        .map(|_| ())
        .map_err(|e| RpcError::new("open.failed", format!("cannot open {target}: {e}")))
}

/// Maps the frontend's worktree sentinels onto the core revision names
/// (`LOCAL` / `local` / empty → `WORKTREE`).
pub(crate) fn normalize_revision(rev: &str) -> String {
    match rev.trim() {
        "" | "LOCAL" | "local" | "WORKTREE" | "worktree" => "WORKTREE".to_string(),
        other => other.to_string(),
    }
}

/// The repository root of an `args` object or the active repository.
pub(crate) fn args_root(state: &AppState, args: &Value) -> Result<String, RpcError> {
    require_root(
        state,
        args.get("root")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}
