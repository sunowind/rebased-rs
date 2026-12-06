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

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rebased_core::repo::Repository;
use rebased_types::{Change, CommitViewState};
use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, not_found};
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

/// Wire form of dialog file trees: every `Change` plus the `${root}\0${path}`
/// `key` the webviews select rows with (`Change & { key }`).
pub(crate) fn change_rows(files: &[Change]) -> Vec<Value> {
    files
        .iter()
        .filter_map(|change| {
            let mut value = serde_json::to_value(change).ok()?;
            if let Value::Object(map) = &mut value {
                map.insert(
                    "key".to_string(),
                    Value::String(rebased_core::commit::change_key_of(change)),
                );
            }
            Some(value)
        })
        .collect()
}

/// Absolute path of a repository-relative change path.
pub(crate) fn abs_path(root: &str, rel: &str) -> PathBuf {
    Path::new(root).join(rel)
}

/// Canonical root of an already opened repository; any other path is
/// rejected (`notFound`) so no handler can read outside the open repos.
pub(crate) fn require_open_repo(state: &AppState, root: &str) -> Result<String, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| not_found(format!("repository is not open: {root}")))?;
    Ok(repo.root().to_string_lossy().into_owned())
}

/// Deepest existing ancestor of `path` (the path itself when it exists).
fn canonical_ancestor(path: &Path) -> Option<PathBuf> {
    let mut current = path;
    loop {
        if let Ok(canonical) = current.canonicalize() {
            return Some(canonical);
        }
        current = current.parent()?;
    }
}

/// [`require_open_repo`] + [`validate_repo_relative_path`] in one step: the
/// canonical root and the checked absolute path of a request.
pub(crate) fn checked_repo_path(
    state: &AppState,
    root: &str,
    path: &str,
) -> Result<(String, PathBuf), RpcError> {
    let root = require_open_repo(state, root)?;
    let absolute = validate_repo_relative_path(&root, path)?;
    Ok((root, absolute))
}

/// Validates a repository-relative path and returns its absolute form.
///
/// Rejects absolute paths, `..` escapes, NUL / control characters and
/// symlinks whose target leaves the repository (the deepest existing
/// ancestor is canonicalized and must stay inside `repo_root`).
pub(crate) fn validate_repo_relative_path(
    repo_root: &str,
    rel_path: &str,
) -> Result<PathBuf, RpcError> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return Err(invalid("a repository-relative path is required"));
    }
    if rel_path.contains('\0') || rel_path.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the path contains forbidden characters: {rel_path:?}"
        )));
    }
    let relative = Path::new(rel_path);
    if relative.is_absolute() || rel_path.starts_with('\\') {
        return Err(invalid(format!(
            "the path must be repository-relative: {rel_path}"
        )));
    }
    for component in relative.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => {
                return Err(invalid(format!(
                    "the path escapes the repository: {rel_path}"
                )))
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "the path must be repository-relative: {rel_path}"
                )))
            }
        }
    }
    let absolute = Path::new(repo_root).join(relative);
    let root_canonical = Path::new(repo_root)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(repo_root));
    if let Some(ancestor) = canonical_ancestor(&absolute) {
        if !ancestor.starts_with(&root_canonical) {
            return Err(invalid(format!(
                "the path leaves the repository: {rel_path}"
            )));
        }
    }
    Ok(absolute)
}

/// Validates one URL for [`open_http_url`]: `http://` / `https://` only,
/// without control characters or whitespace (no other scheme, no `file://`).
pub(crate) fn validate_http_url(url: &str) -> Result<String, RpcError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(invalid("a URL is required"));
    }
    let is_http = trimmed.starts_with("http://") || trimmed.starts_with("https://");
    if !is_http {
        return Err(invalid(format!(
            "only http(s) URLs can be opened: {trimmed}"
        )));
    }
    let host = trimmed
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    if host.is_empty() {
        return Err(invalid(format!("the URL has no host: {trimmed}")));
    }
    if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!(
            "the URL contains forbidden characters: {trimmed:?}"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates one path handed to the platform opener: no NUL / control
/// characters and no leading `-` (option injection is also blocked by the
/// `--` separator).
pub(crate) fn validate_open_path(path: &str) -> Result<PathBuf, RpcError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(invalid("a path is required"));
    }
    if trimmed.starts_with('-') {
        return Err(invalid(format!(
            "a path cannot start with '-': {trimmed}"
        )));
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the path contains forbidden characters: {path:?}"
        )));
    }
    Ok(PathBuf::from(trimmed))
}

/// Opens `path` with the platform handler (macOS `open -- <path>`).
pub(crate) fn open_trusted_path(path: &str) -> Result<(), RpcError> {
    let path = validate_open_path(path)?;
    open_target(&path.to_string_lossy())
}

/// Opens a repository-relative path of an opened repository, after both the
/// open-repository and the path-escape checks.
pub(crate) fn open_external_path(repo_root: &str, rel_path: &str) -> Result<(), RpcError> {
    let absolute = validate_repo_relative_path(repo_root, rel_path)?;
    open_trusted_path(&absolute.to_string_lossy())
}

/// Opens one `http(s)` URL with the platform handler.
pub(crate) fn open_http_url(url: &str) -> Result<(), RpcError> {
    let url = validate_http_url(url)?;
    open_target(&url)
}

/// Copies `text` to the system clipboard.
pub(crate) fn write_clipboard(app: &AppHandle, text: &str) -> Result<(), RpcError> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard()
        .write_text(text)
        .map_err(|e| RpcError::new("clipboard.failed", format!("clipboard write failed: {e}")))
}

/// Spawns the platform opener; macOS gets `--` so a target can never be
/// parsed as an option.
pub(crate) fn open_target(target: &str) -> Result<(), RpcError> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg("--");
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer");
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    command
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_state;

    #[test]
    fn repository_relative_paths_cannot_escape_the_repository() {
        let dir = test_support::temp_dir("paths");
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let root = dir.to_string_lossy().into_owned();

        let absolute = validate_repo_relative_path(&root, "a.txt").unwrap();
        assert_eq!(absolute, dir.join("a.txt"));
        // A not-yet-existing nested path is fine as well.
        assert!(validate_repo_relative_path(&root, "sub/dir/b.txt").is_ok());

        for bad in [
            "/etc/passwd",
            "../escape.txt",
            "sub/../../escape.txt",
            "a\0b",
            "",
        ] {
            let error = validate_repo_relative_path(&root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_repository_are_rejected() {
        let dir = test_support::temp_dir("symlink");
        let root = dir.to_string_lossy().into_owned();
        std::os::unix::fs::symlink("/etc", dir.join("outside")).unwrap();
        // Both the symlinked directory itself and files below it escape.
        assert!(validate_repo_relative_path(&root, "outside").is_err());
        let error = validate_repo_relative_path(&root, "outside/passwd").unwrap_err();
        assert_eq!(error.code, "invalid");
    }

    #[test]
    fn only_http_urls_can_be_opened() {
        assert_eq!(
            validate_http_url("https://example.com/a?b=1").unwrap(),
            "https://example.com/a?b=1"
        );
        assert!(validate_http_url("http://localhost:3000/repo").is_ok());
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "/Applications/Calculator.app",
            ".app",
            "-g",
            "http://exa mple.com",
            "http://example.com\nopen -a Calculator",
            "https://",
            "",
        ] {
            assert!(
                validate_http_url(bad).is_err(),
                "URL {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn opened_paths_reject_option_injection() {
        assert_eq!(
            validate_open_path("/tmp/a.txt").unwrap(),
            PathBuf::from("/tmp/a.txt")
        );
        assert!(validate_open_path("-a Calculator").is_err());
        assert!(validate_open_path("/tmp/a\0b").is_err());
        assert!(validate_open_path("   ").is_err());
    }

    /// The blame / diff / openSource gate: an opened repository plus a path
    /// that cannot escape it.
    #[tokio::test]
    async fn checked_repo_paths_gate_blame_and_diff_requests() {
        let dir = test_support::init_repo("checked-path");
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root).await.unwrap();

        let (checked_root, absolute) = checked_repo_path(&state, &root, "a.txt").unwrap();
        assert_eq!(checked_root, root);
        assert_eq!(absolute, Path::new(&checked_root).join("a.txt"));

        for bad in ["/etc/passwd", "../../etc/passwd", "src/../../../etc/passwd"] {
            let error = checked_repo_path(&state, &root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
        // A repository that is not open is rejected before the path check.
        let error = checked_repo_path(&state, "/tmp/not-open", "a.txt").unwrap_err();
        assert_eq!(error.code, "notFound");
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn only_opened_repositories_are_accepted() {
        let state = test_state();
        let error = require_open_repo(&state, "/tmp/not-open").unwrap_err();
        assert_eq!(error.code, "notFound");

        let dir = test_support::init_repo("open-repo-check");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &root).await.unwrap();
        assert_eq!(require_open_repo(&state, &root).unwrap(), root);
        test_support::assert_clean(&dir);
    }
}
