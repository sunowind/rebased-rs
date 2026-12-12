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
mod remote_branch_delete;
pub mod merge;
pub mod ops;
pub mod repo;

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

/// Surface a handled Rebase refusal once, even for fire-and-forget callers.
pub(crate) async fn continue_with_feedback(
    app: &AppHandle,
    state: &AppState,
    root: &Path,
) -> Result<Option<rebased_core::ops::engine::OperationOutcome>, RpcError> {
    use rebased_core::error::CoreError;
    use rebased_core::ops::engine::{self, OperationOutcome};

    let is_rebase = engine::detect_operation(&state.executor, root).await
        == rebased_types::OngoingOperation::Rebase;
    let result = engine::continue_operation(&state.executor, root).await;
    if !is_rebase {
        return result.map(Some).map_err(Into::into);
    }
    let message = match result {
        Ok(OperationOutcome::Error { .. } | OperationOutcome::LocalChanges { .. }) => {
            "Git could not continue the rebase. Check the repository status and Git Console, then retry.".into()
        }
        Ok(outcome) => return Ok(Some(outcome)),
        // The core's preflight refusal is static, actionable user-facing text.
        Err(CoreError::Invalid(message)) => message,
        Err(CoreError::Cancelled(_)) => return Ok(None),
        Err(_) => {
            "Could not check the repository or continue the rebase. Check the repository status and Git Console, then retry.".into()
        }
    };
    crate::events::emit_error_toast(app, "Continue Git Operation", message);
    // The backend already notified the user; do not trigger LogStore's onError.
    Ok(None)
}

/// Repository root from the params, falling back to the active repository.
pub(crate) fn require_root(state: &AppState, root: Option<String>) -> Result<String, RpcError> {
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

/// Lexically normalizes a path (`.` / `..` resolved, no filesystem access):
/// used for symlink targets that cannot be canonicalized (dangling links).
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// [`require_open_repo`] + [`validate_repo_content_path`] in one step: the
/// canonical root and the checked absolute path of a request. The content
/// guard is the one `repo.*` uses, so `blame.*` / `diff.*` cannot read the git
/// metadata directory either (`.git/config`, `.GIT/HEAD`, symlinks into it).
pub(crate) fn checked_repo_path(
    state: &AppState,
    root: &str,
    path: &str,
) -> Result<(String, PathBuf), RpcError> {
    let root = require_open_repo(state, root)?;
    let absolute = validate_repo_content_path(&root, path)?;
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
    resolve_repo_relative_path(repo_root, rel_path).map(|resolved| resolved.absolute)
}

/// Result of [`resolve_repo_relative_path`]: the requested absolute path, the
/// canonical repository root and the path with every symlink expanded.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedRepoPath {
    /// `repo_root.join(rel_path)` (the path as requested, symlinks not
    /// followed).
    pub absolute: PathBuf,
    /// Canonicalized `repo_root`.
    pub root_canonical: PathBuf,
    /// `absolute` after expanding every symlink component (the deepest
    /// reachable path; it may not exist yet, e.g. `.git/hooks/new-hook`).
    pub walked: PathBuf,
}

/// [`validate_repo_relative_path`] plus the walked path: the `.git/` guard of
/// the `repo.*` methods needs the expanded path even when the leaf does not
/// exist yet (`canonicalize()` alone cannot see through a dangling link).
pub(crate) fn resolve_repo_relative_path(
    repo_root: &str,
    rel_path: &str,
) -> Result<ResolvedRepoPath, RpcError> {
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
    // Walk every component from `root_canonical`, expanding symlinks (including
    // dangling intermediate directories and multi-hop chains) with a hop cap so
    // no target can escape the repository root while valid in-repo dangling
    // links still pass even when `repo_root` was non-canonical (e.g. /var vs /private/var).
    const MAX_SYMLINK_HOPS: usize = 40;
    let mut current = root_canonical.clone();
    let mut queue: std::collections::VecDeque<std::ffi::OsString> = relative
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg.to_os_string()),
            _ => None,
        })
        .collect();
    let mut hops = 0usize;
    while let Some(seg) = queue.pop_front() {
        let candidate = current.join(&seg);
        if let Ok(metadata) = std::fs::symlink_metadata(&candidate) {
            if metadata.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(invalid(format!("too many symlink levels: {rel_path}")));
                }
                let target = std::fs::read_link(&candidate)
                    .map_err(|e| invalid(format!("the symlink cannot be read: {rel_path}: {e}")))?;
                if target.is_absolute() {
                    let norm = target
                        .canonicalize()
                        .unwrap_or_else(|_| normalize_lexical(&target));
                    let rest = norm.strip_prefix(&root_canonical).map_err(|_| {
                        invalid(format!("the path leaves the repository: {rel_path}"))
                    })?;
                    let mut prefix: Vec<std::ffi::OsString> = Vec::new();
                    for c in rest.components() {
                        if let Component::Normal(s) = c {
                            prefix.push(s.to_os_string());
                        }
                    }
                    for s in prefix.into_iter().rev() {
                        queue.push_front(s);
                    }
                    current = root_canonical.clone();
                } else {
                    let mut resolved = current.clone();
                    for c in target.components() {
                        match c {
                            Component::CurDir => {}
                            Component::ParentDir => {
                                if !resolved.pop() || !resolved.starts_with(&root_canonical) {
                                    return Err(invalid(format!(
                                        "the path leaves the repository: {rel_path}"
                                    )));
                                }
                            }
                            Component::Normal(s) => resolved.push(s),
                            Component::RootDir | Component::Prefix(_) => {
                                return Err(invalid(format!(
                                    "the path leaves the repository: {rel_path}"
                                )));
                            }
                        }
                    }
                    let rest = resolved.strip_prefix(&root_canonical).map_err(|_| {
                        invalid(format!("the path leaves the repository: {rel_path}"))
                    })?;
                    let mut prefix: Vec<std::ffi::OsString> = Vec::new();
                    for c in rest.components() {
                        if let Component::Normal(s) = c {
                            prefix.push(s.to_os_string());
                        }
                    }
                    for s in prefix.into_iter().rev() {
                        queue.push_front(s);
                    }
                    current = root_canonical.clone();
                }
                continue;
            }
        }
        current = candidate;
    }
    if !current.starts_with(&root_canonical) {
        return Err(invalid(format!(
            "the path leaves the repository: {rel_path}"
        )));
    }
    Ok(ResolvedRepoPath {
        absolute,
        root_canonical,
        walked: current,
    })
}

/// True when one component of `path` is the git metadata directory (matched
/// case-insensitively: macOS file systems are case-insensitive, so `.GIT/config`
/// must be rejected as well).
fn has_git_metadata_component(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(segment) => segment
            .to_str()
            .map(|s| s.eq_ignore_ascii_case(".git"))
            .unwrap_or(false),
        _ => false,
    })
}

/// Like [`has_git_metadata_component`] for a plain repository-relative string
/// (`"/"`-separated, as reported by git).
fn has_git_metadata_segment(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case(".git"))
}

/// [`validate_repo_relative_path`] plus the `.git/` guard used by every
/// `repo.*` file method: neither the requested path nor any symlink target may
/// reach the git metadata directory (`.git/config`, `.git/HEAD`, ...), which
/// would otherwise expose credentials (remote URLs) or corrupt the repository
/// (`.git/hooks/post-checkout`).
///
/// The guard is evaluated on three views of the request, so it never depends on
/// the leaf existing: the requested path (lexical), the symlink-expanded
/// [`ResolvedRepoPath::walked`] path and the deepest existing ancestor of the
/// joined path.
pub(crate) fn validate_repo_content_path(
    repo_root: &str,
    rel_path: &str,
) -> Result<PathBuf, RpcError> {
    let resolved = resolve_repo_relative_path(repo_root, rel_path)?;
    let ResolvedRepoPath {
        absolute,
        root_canonical,
        walked,
    } = resolved;
    let forbidden = || invalid(format!("accessing .git metadata is forbidden: {rel_path}"));
    // 1. The requested path itself (lexical, before any symlink walk so the
    //    rejection never depends on the target existing).
    if has_git_metadata_segment(rel_path) || has_git_metadata_component(Path::new(rel_path)) {
        return Err(forbidden());
    }
    // 2. The symlink-expanded path: catches in-repo links into `.git/` even
    //    when the link target does not exist yet (dangling `.git/hooks/x`).
    if has_git_metadata_component(walked.strip_prefix(&root_canonical).unwrap_or(&walked)) {
        return Err(forbidden());
    }
    // 3. The deepest existing ancestor of the joined path (`git-dir-link/hooks`
    //    canonicalizes into `.git/hooks`).
    if let Some(ancestor) = canonical_ancestor(&absolute) {
        if has_git_metadata_component(ancestor.strip_prefix(&root_canonical).unwrap_or(&ancestor)) {
            return Err(forbidden());
        }
    }
    // 4. An existing target: its canonical form must stay inside the
    //    repository and outside `.git/`.
    if let Ok(canonical) = absolute.canonicalize() {
        if !canonical.starts_with(&root_canonical) {
            return Err(invalid(format!(
                "the path leaves the repository: {rel_path}"
            )));
        }
        let relative_canonical = canonical
            .strip_prefix(&root_canonical)
            .unwrap_or(&canonical);
        if has_git_metadata_component(relative_canonical) {
            return Err(forbidden());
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
        return Err(invalid(format!("a path cannot start with '-': {trimmed}")));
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

// ------------------------------------------------------- external tool launches

/// One external process launch: a program plus one argv item per argument.
/// Nothing is ever handed to a shell, so path / command values cannot be
/// re-parsed as shell syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Launch {
    pub program: String,
    pub args: Vec<String>,
}

impl Launch {
    /// A launch whose program is fixed by the host (never user supplied).
    pub(crate) fn new(program: impl Into<String>) -> Launch {
        Launch {
            program: program.into(),
            args: Vec::new(),
        }
    }

    pub(crate) fn arg(mut self, arg: impl Into<String>) -> Launch {
        self.args.push(arg.into());
        self
    }

    pub(crate) fn args<I, S>(mut self, args: I) -> Launch
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
}

/// A program name / path is only accepted when it cannot smuggle anything
/// past the argv boundary: no leading `-` (option injection) and no control
/// characters. Whitespace is refused for bare names, but allowed for absolute
/// paths so macOS app bundles (`/Applications/Visual Studio Code.app/...`)
/// stay usable.
pub(crate) fn validate_program(program: &str) -> Result<(), RpcError> {
    if program.is_empty() {
        return Err(invalid("a program name is required"));
    }
    if program.starts_with('-') {
        return Err(invalid(format!(
            "a program cannot start with '-': {program:?}"
        )));
    }
    if !Path::new(program).is_absolute() && program.chars().any(char::is_whitespace) {
        return Err(invalid(format!(
            "a program cannot contain whitespace: {program:?}"
        )));
    }
    if program.contains('\0') || program.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the program contains forbidden characters: {program:?}"
        )));
    }
    Ok(())
}

/// Spawns one [`Launch`] detached (stdin / stdout / stderr are closed) so an
/// editor or terminal never blocks the backend.
pub(crate) fn spawn_launch(launch: &Launch) -> Result<(), RpcError> {
    validate_program(&launch.program)?;
    for arg in &launch.args {
        if arg.contains('\0') || arg.chars().any(char::is_control) {
            return Err(invalid(format!(
                "an argument contains forbidden characters: {arg:?}"
            )));
        }
    }
    std::process::Command::new(&launch.program)
        .args(&launch.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| {
            RpcError::new(
                "open.failed",
                format!("cannot launch {}: {e}", launch.program),
            )
        })
}

/// True when `bin` resolves to an executable file on `PATH`.
pub(crate) fn cli_available(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| is_executable_file(&dir.join(bin)))
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// True when one of the standard macOS application folders holds `bundle`.
/// `~/Applications` is included because per-user installs (`Herdr.app`,
/// `Ghostty.app` dragged into the user's folder) are common.
pub(crate) fn mac_app_exists(bundle: &str) -> bool {
    let mut folders: Vec<PathBuf> = [
        "/Applications",
        "/System/Applications",
        "/System/Applications/Utilities",
        "/Applications/Utilities",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME") {
        folders.push(Path::new(&home).join("Applications"));
    }
    folders.iter().any(|dir| dir.join(bundle).exists())
}

/// The `herdr-app` command of Herdr, in probe order:
/// `PATH`, `~/.local/bin`, `~/Applications/Herdr.app`, `/Applications/Herdr.app`.
///
/// A macOS `.app` started from Finder (or by a launch agent) inherits a `PATH`
/// without `~/.local/bin`, so the install locations are checked explicitly; the
/// bundle's own executable is the same CLI.
pub(crate) fn resolve_herdr_cli() -> Option<String> {
    if cli_available("herdr-app") {
        return Some("herdr-app".to_string());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = Path::new(&home);
        candidates.push(home.join(".local/bin/herdr-app"));
        candidates.push(home.join("Applications/Herdr.app/Contents/MacOS/Herdr"));
    }
    candidates.push(PathBuf::from(
        "/Applications/Herdr.app/Contents/MacOS/Herdr",
    ));
    candidates
        .into_iter()
        .find(|path| is_executable_file(path))
        .map(|path| path.to_string_lossy().into_owned())
}

/// The canonical root of an already opened repository **or** of one of its
/// git worktrees; every other path is rejected (`notFound`).
pub(crate) async fn require_open_repo_or_worktree(
    state: &AppState,
    root: &str,
) -> Result<String, RpcError> {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return Err(invalid("a repository root is required"));
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the path contains forbidden characters: {trimmed:?}"
        )));
    }
    // Exact open repository first: no git call for the common case.
    if let Some(repo) = state.repos.get(trimmed) {
        return Ok(repo.root().to_string_lossy().into_owned());
    }
    // Otherwise only a worktree of an opened repository is accepted.
    let repos = state.repos.repositories();
    for repo in repos.iter() {
        let repo_root = repo.root().to_path_buf();
        let worktrees =
            rebased_core::ops::worktrees::list_worktrees(&state.executor, &repo_root).await;
        if let Some(worktree) = worktrees
            .iter()
            .find(|w| rebased_core::ops::worktrees::same_path(&w.path, trimmed))
        {
            let path = Path::new(&worktree.path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&worktree.path));
            return Ok(path.to_string_lossy().into_owned());
        }
    }
    Err(not_found(format!("repository is not open: {trimmed}")))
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
        args.get("root").and_then(Value::as_str).map(str::to_string),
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

    #[cfg(unix)]
    #[test]
    fn dangling_symlinks_out_of_the_repository_are_rejected() {
        let dir = test_support::temp_dir("dangling-symlink");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        std::os::unix::fs::symlink("/etc/nonexistent-rebased-test", dir.join("dangling")).unwrap();
        let error = validate_repo_relative_path(&root, "dangling").unwrap_err();
        assert_eq!(error.code, "invalid");

        // A relative dangling link that climbs out of the repository as well.
        std::os::unix::fs::symlink("../outside-rebased-test", dir.join("up")).unwrap();
        let error = validate_repo_relative_path(&root, "up").unwrap_err();
        assert_eq!(error.code, "invalid");

        // A link that stays inside the repository (existing or dangling) is fine.
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("inside")).unwrap();
        assert!(validate_repo_relative_path(&root, "inside").is_ok());
        std::os::unix::fs::symlink("a.txt", dir.join("inside-relative")).unwrap();
        assert!(validate_repo_relative_path(&root, "inside-relative").is_ok());

        // Intermediate dangling directory escaping the repository is rejected.
        let error = validate_repo_relative_path(&root, "dangling/child.txt").unwrap_err();
        assert_eq!(error.code, "invalid");

        // Multi-hop dangling symlink chain escaping the repository is rejected.
        std::os::unix::fs::symlink("dangling", dir.join("hop1")).unwrap();
        let error = validate_repo_relative_path(&root, "hop1").unwrap_err();
        assert_eq!(error.code, "invalid");

        // Symlink loop is rejected cleanly without hanging.
        std::os::unix::fs::symlink("loop_b", dir.join("loop_a")).unwrap();
        std::os::unix::fs::symlink("loop_a", dir.join("loop_b")).unwrap();
        let error = validate_repo_relative_path(&root, "loop_a").unwrap_err();
        assert_eq!(error.code, "invalid");

        // Valid dangling relative symlink inside an un-canonicalized repo root passes.
        std::os::unix::fs::symlink("missing-inside.txt", dir.join("dangling-inside")).unwrap();
        let alias_parent = test_support::temp_dir("dangling-symlink-alias");
        let alias_root = alias_parent.join("repo-alias");
        std::os::unix::fs::symlink(&dir, &alias_root).unwrap();
        let alias_root_str = alias_root.to_string_lossy().into_owned();
        assert!(validate_repo_relative_path(&alias_root_str, "dangling-inside").is_ok());
    }

    #[test]
    fn repo_content_paths_refuse_git_metadata() {
        let dir = test_support::temp_dir("content-paths");
        // A real `.git` directory so nothing here depends on git itself.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/config"), "[remote]\n").unwrap();
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();

        // The happy path stays unchanged.
        assert_eq!(
            validate_repo_content_path(&root, "a.txt").unwrap(),
            Path::new(&root).join("a.txt")
        );

        for bad in [
            ".git/config",
            ".GIT/HEAD",
            "./.git/config",
            ".git",
            "src/.Git/config",
            "../outside",
            "sub/../../outside",
            "/etc/passwd",
            "",
        ] {
            let error = validate_repo_content_path(&root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
            if bad.to_ascii_lowercase().contains(".git") {
                assert!(
                    error.message.contains(".git metadata"),
                    "path {bad:?} → {}",
                    error.message
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn repo_content_paths_follow_symlinks_before_allowing_them() {
        let dir = test_support::temp_dir("content-symlink");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/config"), "[remote \"origin\"]\n").unwrap();
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();

        // Absolute and relative in-repo links into `.git/` are refused...
        std::os::unix::fs::symlink(dir.join(".git/config"), dir.join("leak-abs")).unwrap();
        std::os::unix::fs::symlink(".git/config", dir.join("leak-rel")).unwrap();
        std::os::unix::fs::symlink(dir.join(".git"), dir.join("git-dir-link")).unwrap();
        for bad in [
            "leak-abs",
            "leak-rel",
            "git-dir-link",
            "git-dir-link/config",
        ] {
            let error = validate_repo_content_path(&root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
            assert!(
                error.message.contains(".git metadata"),
                "path {bad:?} → {}",
                error.message
            );
        }

        // ... including paths whose leaf does not exist yet: `canonicalize()`
        // alone fails there, the symlink walk must still catch the target.
        std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        std::os::unix::fs::symlink(".git/hooks/post-checkout", dir.join("evil")).unwrap();
        for bad in [
            "evil",
            "git-dir-link/hooks/new-hook",
            "git-dir-link/hooks",
            "evil/hooks",
        ] {
            let error = validate_repo_content_path(&root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
            assert!(
                error.message.contains(".git metadata"),
                "path {bad:?} → {}",
                error.message
            );
        }
        // Nothing was created by the checks themselves.
        assert!(!dir.join(".git/hooks/post-checkout").exists());
        assert!(!dir.join(".git/hooks/new-hook").exists());

        // ... while links to ordinary repository files still work.
        std::os::unix::fs::symlink("a.txt", dir.join("ok-rel")).unwrap();
        assert!(validate_repo_content_path(&root, "ok-rel").is_ok());

        // A link leaving the repository is still rejected by the base check.
        std::os::unix::fs::symlink("/etc", dir.join("outside")).unwrap();
        let error = validate_repo_content_path(&root, "outside/passwd").unwrap_err();
        assert_eq!(error.code, "invalid");
    }

    #[test]
    fn absolute_programs_may_contain_spaces_but_bare_names_may_not() {
        assert!(validate_program(
            "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
        )
        .is_ok());
        assert!(validate_program("code").is_ok());
        for bad in [
            "foo bar",
            "/app\nfoo",
            "/app\rfoo",
            "/app\tfoo",
            "code\0",
            "-a",
            "",
        ] {
            let error = validate_program(bad).unwrap_err();
            assert_eq!(error.code, "invalid", "program {bad:?}");
        }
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
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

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
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        assert_eq!(require_open_repo(&state, &root).unwrap(), root);
        test_support::assert_clean(&dir);
    }
}
