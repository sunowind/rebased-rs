//! `app` namespace: application state, repository management, settings and
//! the Git console (docs/CONTRACTS.md §4 — all 8 Phase 0 methods).

use std::path::{Path, PathBuf};

use rebased_core::exec::ExecOptions;
use rebased_core::store::SETTINGS_KV_KEY;
use rebased_types::{ExternalEditor, ExternalTerminal};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::errors::{invalid, not_found, parse_params, to_json};
use crate::handlers::{
    cli_available, mac_app_exists, require_open_repo_or_worktree, require_root, spawn_launch,
    validate_open_path, validate_program, validate_repo_relative_path, Launch,
};
use crate::rpc::RpcError;
use crate::windows;
use crate::AppState;

/// Dispatches `app.*`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "getState" => get_state(app, state),
        "openRepo" => {
            let p: OpenRepoParams = parse_params(params, "app.openRepo")?;
            let summary = open_repo(state, &p.path).await?;
            broadcast_repos(app, state);
            Ok(summary)
        }
        "closeRepo" => {
            let p: CloseRepoParams = parse_params(params, "app.closeRepo")?;
            close_repo(state, &p.root)?;
            broadcast_repos(app, state);
            Ok(Value::Null)
        }
        "setActiveRepo" => {
            let p: SetActiveRepoParams = parse_params(params, "app.setActiveRepo")?;
            let root = set_active_repo(state, &p.root)?;
            broadcast_repos(app, state);
            Ok(json!({ "root": root }))
        }
        "pickAndOpenRepo" => {
            let picked = pick_and_open_repo(app, state).await?;
            if !picked.is_null() {
                broadcast_repos(app, state);
            }
            Ok(picked)
        }
        "getConsoleHistory" => to_json(&state.executor.console_history()),
        "clearConsole" => {
            state.executor.clear_console();
            Ok(Value::Null)
        }
        "updateSettings" => {
            let patch = params.ok_or_else(|| invalid("app.updateSettings requires params"))?;
            update_settings(app, state, patch)
        }
        "openInEditor" => open_in_editor(state, params).await,
        "revealInFinder" => reveal_in_finder(state, params).await,
        "openInTerminal" => open_in_terminal(state, params).await,
        "openRemoteInBrowser" => open_remote_in_browser(state, params).await,
        other => Err(crate::errors::unknown_method("app", other)),
    }
}

/// `app.getState` → the serialized workbench state.
fn get_state(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let settings = to_json(&state.store.get_settings()?)?;
    let recent_repos = to_json(&state.store.list_recent_repos()?)?;
    let repos = to_json(&state.repos.repo_summaries())?;
    let active_root = state.active_root();
    let active_repo = repos
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|r| r["root"].as_str() == active_root.as_deref())
        })
        .cloned()
        .or_else(|| repos.as_array().and_then(|l| l.first().cloned()))
        .unwrap_or(Value::Null);
    Ok(json!({
        "repos": repos,
        "recentRepos": recent_repos,
        "activeRepo": active_repo,
        "theme": current_theme(app, &settings),
        "settings": settings,
    }))
}

/// Effective theme right now (docs/CONTRACTS.md §3 `app/theme`).
pub(crate) fn current_theme(app: &AppHandle, settings: &Value) -> Value {
    app.get_webview_window(windows::MAIN_WINDOW)
        .map(|main| windows::resolve_theme_data(&main, settings))
        .unwrap_or_else(|| {
            windows::theme_data_for(settings["themeMode"].as_str().unwrap_or("auto"), true)
        })
}

/// Opens the repository at `path` through the `RepositoryManager` (FSEvents
/// watcher + cached summary), persists it and activates it.
pub async fn open_repo(state: &AppState, path: &str) -> Result<Value, RpcError> {
    let path = path.trim();
    if path.is_empty() {
        return Err(invalid("app.openRepo requires a non-empty path"));
    }
    let repo = state
        .repos
        .open(Path::new(path))
        .await?
        .ok_or_else(|| invalid(format!("not a git repository: {path}")))?;
    let summary = to_json(&repo.summary())?;
    let root = summary["root"]
        .as_str()
        .ok_or_else(|| invalid("repository root is unavailable"))?
        .to_string();
    state.store.add_open_repo(&root)?;
    state.set_active_root(Some(root));
    Ok(summary)
}

/// `app.setActiveRepo { root }`: makes an already opened repository the
/// active one (multi-repository workbenches). Any other path is rejected.
pub fn set_active_repo(state: &AppState, root: &str) -> Result<String, RpcError> {
    let root = root.trim();
    if root.is_empty() {
        return Err(invalid("app.setActiveRepo requires a non-empty root"));
    }
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| invalid(format!("repository is not open: {root}")))?;
    let root = repo.root().to_string_lossy().into_owned();
    state.set_active_root(Some(root.clone()));
    Ok(root)
}

/// Closes the repository: stops its watcher, removes it from the store and
/// falls back to the first remaining repository.
pub fn close_repo(state: &AppState, root: &str) -> Result<(), RpcError> {
    let root = root.trim();
    if root.is_empty() {
        return Err(invalid("app.closeRepo requires a non-empty root"));
    }
    state.repos.close(root);
    state.store.remove_open_repo(root)?;
    let remaining: Vec<String> = state
        .repos
        .repo_summaries()
        .into_iter()
        .map(|s| s.root)
        .collect();
    let active = state.active_root();
    if active.as_deref() == Some(root) || active.is_none() {
        state.set_active_root(remaining.first().cloned());
    }
    Ok(())
}

/// `app.pickAndOpenRepo` — native folder picker; cancellation returns
/// `null` (not an error, docs/CONTRACTS.md §4).
pub async fn pick_and_open_repo(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        dialog_app.dialog().file().blocking_pick_folder()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("folder picker task failed: {e}")))?;
    match picked {
        None => Ok(Value::Null),
        Some(file_path) => {
            let path = file_path
                .into_path()
                .map_err(|e| invalid(format!("selected folder is not accessible: {e}")))?;
            open_repo(state, &path.to_string_lossy()).await
        }
    }
}

/// `app.updateSettings` — partial patch merged onto the persisted settings.
fn update_settings(app: &AppHandle, state: &AppState, patch: Value) -> Result<Value, RpcError> {
    validate_settings_patch(&patch)?;
    let current = to_json(&state.store.get_settings()?)?;
    let mut merged = current.clone();
    apply_settings_patch(&mut merged, &patch);
    state.store.set_kv(SETTINGS_KV_KEY, merged.clone())?;
    state
        .executor
        .set_git_path(merged["gitPath"].as_str().map(str::trim));
    state
        .executor
        .set_console_line_limit(merged["consoleLineLimit"].as_u64().unwrap_or(1000) as u32);
    if merged["themeMode"] != current["themeMode"] {
        windows::sync_all_windows_theme(app, &merged);
        let theme = current_theme(app, &merged);
        if let Ok(theme) = serde_json::from_value::<rebased_types::ThemeData>(theme) {
            let _ = tauri_specta::Event::emit(&AppThemeEvent { theme }, app);
        }
    }
    Ok(merged)
}

/// `Partial<AppSettings>` semantics: present keys override, absent keys keep
/// the current value.
pub(crate) fn apply_settings_patch(merged: &mut Value, patch: &Value) {
    for key in [
        "gitPath",
        "themeMode",
        "consoleLineLimit",
        "externalEditor",
        "customEditorCommand",
        "externalTerminal",
        "customTerminalCommand",
    ] {
        if let Some(value) = patch.get(key) {
            merged[key] = value.clone();
        }
    }
}

fn validate_settings_patch(patch: &Value) -> Result<(), RpcError> {
    let obj = patch
        .as_object()
        .ok_or_else(|| invalid("app.updateSettings params must be a JSON object"))?;
    if let Some(mode) = obj.get("themeMode") {
        let valid = mode
            .as_str()
            .is_some_and(|m| m == "auto" || m == "light" || m == "dark");
        if !valid {
            return Err(invalid(
                "app.updateSettings themeMode must be \"auto\" | \"light\" | \"dark\"",
            ));
        }
    }
    if let Some(git_path) = obj.get("gitPath") {
        if !git_path.is_null() && !git_path.is_string() {
            return Err(invalid(
                "app.updateSettings gitPath must be a string or null",
            ));
        }
    }
    if let Some(limit) = obj.get("consoleLineLimit") {
        let valid = limit
            .as_u64()
            .is_some_and(|n| (1..=u32::MAX as u64).contains(&n));
        if !valid {
            return Err(invalid(
                "app.updateSettings consoleLineLimit must be an integer >= 1",
            ));
        }
    }
    if let Some(editor) = obj.get("externalEditor") {
        let valid = editor
            .as_str()
            .is_some_and(|e| matches!(e, "auto" | "vscode" | "zed" | "cursor" | "custom"));
        if !valid {
            return Err(invalid(
                "app.updateSettings externalEditor must be \"auto\" | \"vscode\" | \"zed\" | \"cursor\" | \"custom\"",
            ));
        }
    }
    if let Some(terminal) = obj.get("externalTerminal") {
        let valid = terminal.as_str().is_some_and(|t| {
            matches!(
                t,
                "auto" | "herdr" | "ghostty" | "iterm2" | "terminal" | "custom"
            )
        });
        if !valid {
            return Err(invalid(
                "app.updateSettings externalTerminal must be \"auto\" | \"herdr\" | \"ghostty\" | \"iterm2\" | \"terminal\" | \"custom\"",
            ));
        }
    }
    for (key, context) in [
        (
            "customEditorCommand",
            "app.updateSettings customEditorCommand",
        ),
        (
            "customTerminalCommand",
            "app.updateSettings customTerminalCommand",
        ),
    ] {
        let Some(command) = obj.get(key) else {
            continue;
        };
        if command.is_null() {
            continue;
        }
        let Some(template) = command.as_str() else {
            return Err(invalid(format!("{context} must be a string or null")));
        };
        if template.trim().is_empty() {
            continue;
        }
        // A template must already be well formed: it is stored as is and
        // only ever split into argv items by the host.
        parse_custom_command(template, "/tmp/rebased-check", Some(1))?;
    }
    Ok(())
}

// ------------------------------------------------------- external tool handlers

/// One resolved external target: the (canonical) checked root, the absolute
/// path to hand to the tool and the repository-relative path when one was
/// requested (used for the remote web URL).
#[derive(Debug)]
struct OpenTarget {
    root: String,
    absolute: PathBuf,
    relative: Option<String>,
}

async fn resolve_open_target(
    state: &AppState,
    root: Option<String>,
    path: Option<String>,
) -> Result<OpenTarget, RpcError> {
    let root = require_root(state, root)?;
    // Only an opened repository or one of its worktrees may be opened.
    let base = require_open_repo_or_worktree(state, &root).await?;
    // Only an omitted or empty path denotes the root. Trimming a Git filename
    // can select a different existing file before the usual path validation.
    match path.filter(|p| !p.is_empty()) {
        None => {
            let absolute = validate_open_path(&base)?;
            Ok(OpenTarget {
                root: base,
                absolute,
                relative: None,
            })
        }
        Some(relative) => {
            let absolute = validate_repo_relative_path(&base, &relative)?;
            Ok(OpenTarget {
                root: base,
                absolute,
                relative: Some(relative),
            })
        }
    }
}

fn validate_line(line: Option<u32>) -> Result<Option<u32>, RpcError> {
    match line {
        None => Ok(None),
        Some(0) => Err(invalid("a line number is 1-based")),
        Some(n) => Ok(Some(n)),
    }
}

/// `app.openInEditor { root, path?, line? }`.
async fn open_in_editor(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: OpenTargetParams = parse_params(params, "app.openInEditor")?;
    let line = validate_line(p.line)?;
    let target = resolve_open_target(state, p.root, p.path).await?;
    let settings = state.store.get_settings()?;
    let launch = editor_launch(
        settings.external_editor,
        settings.custom_editor_command.as_deref(),
        &target.absolute,
        line,
        &EditorAvailability::detect(),
    )?;
    spawn_launch(&launch)?;
    Ok(Value::Null)
}

/// `app.revealInFinder { root, path? }`.
async fn reveal_in_finder(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: OpenTargetParams = parse_params(params, "app.revealInFinder")?;
    let target = resolve_open_target(state, p.root, p.path).await?;
    spawn_launch(&reveal_launch(&target.absolute, target.relative.is_some()))?;
    Ok(Value::Null)
}

/// `app.openInTerminal { root, path? }`: the parent directory of a file, the
/// directory itself otherwise.
async fn open_in_terminal(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: OpenTargetParams = parse_params(params, "app.openInTerminal")?;
    let target = resolve_open_target(state, p.root, p.path).await?;
    let dir = working_directory(&target.absolute);
    let settings = state.store.get_settings()?;
    let avail = TerminalAvailability::detect();
    // Herdr: reuse the Space of the same folder instead of stacking a second
    // one; when `herdr-app ls` is unavailable fall back to a new Space.
    if resolve_terminal(settings.external_terminal, &avail) == Some(ExternalTerminal::Herdr)
        && avail.herdr_cli
    {
        let bin = crate::handlers::resolve_herdr_cli().unwrap_or_else(|| "herdr-app".to_string());
        let existing = herdr_space_id_for_dir(&bin, &dir).await;
        spawn_launch(&herdr_launch_for_dir(&bin, &dir, existing.as_deref()))?;
        return Ok(Value::Null);
    }
    let launch = terminal_launch(
        settings.external_terminal,
        settings.custom_terminal_command.as_deref(),
        &dir,
        &avail,
    )?;
    spawn_launch(&launch)?;
    Ok(Value::Null)
}

/// `app.openRemoteInBrowser { root, remote?, hash?, path?, line? }`.
async fn open_remote_in_browser(
    state: &AppState,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let p: OpenRemoteParams = parse_params(params, "app.openRemoteInBrowser")?;
    let line = validate_line(p.line)?;
    let target = resolve_open_target(state, p.root, p.path).await?;
    let remote_url = remote_url_of(state, &target.root, p.remote.as_deref()).await?;
    let hash = p.hash.as_deref().map(str::trim).filter(|h| !h.is_empty());
    let url = remote_web_url(&remote_url, hash, target.relative.as_deref(), line)?;
    crate::handlers::open_http_url(&url)?;
    Ok(Value::Null)
}

/// Directory of a terminal launch: the file's parent when `path` is a file.
fn working_directory(path: &Path) -> PathBuf {
    if path.is_dir() {
        return path.to_path_buf();
    }
    if path.is_file() {
        return path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| path.to_path_buf());
    }
    path.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf())
}

fn system_open(target: &str) -> Launch {
    #[cfg(target_os = "macos")]
    {
        Launch::new("open").arg("--").arg(target)
    }
    #[cfg(target_os = "windows")]
    {
        Launch::new("explorer").arg(target)
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        Launch::new("xdg-open").arg(target)
    }
}

/// `open -a <app> -- <target>` (the `--` keeps a target from being parsed as
/// an option of the application launcher).
fn open_with_app(app: &str, target: &str) -> Launch {
    #[cfg(target_os = "macos")]
    {
        Launch::new("open").args(["-a", app, "--"]).arg(target)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        system_open(target)
    }
}

/// Finder reveal: `open -R -- <path>` selects the file, a bare `open --`
/// opens the directory itself.
fn reveal_launch(path: &Path, select: bool) -> Launch {
    let target = path.to_string_lossy().into_owned();
    #[cfg(target_os = "macos")]
    {
        if select {
            return Launch::new("open").args(["-R", "--"]).arg(target);
        }
    }
    let _ = select;
    system_open(&target)
}

/// Which editor CLIs / app bundles the host can actually launch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditorAvailability {
    pub vscode_cli: bool,
    pub vscode_app: bool,
    pub zed_cli: bool,
    pub zed_app: bool,
    pub cursor_cli: bool,
    pub cursor_app: bool,
}

impl EditorAvailability {
    pub(crate) fn detect() -> EditorAvailability {
        EditorAvailability {
            vscode_cli: cli_available("code"),
            vscode_app: mac_app_exists("Visual Studio Code.app"),
            zed_cli: cli_available("zed"),
            zed_app: mac_app_exists("Zed.app"),
            cursor_cli: cli_available("cursor"),
            cursor_app: mac_app_exists("Cursor.app"),
        }
    }
}

/// Which terminals the host can actually launch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalAvailability {
    pub herdr_cli: bool,
    pub ghostty_cli: bool,
    pub ghostty_app: bool,
    pub iterm_app: bool,
    pub terminal_app: bool,
}

impl TerminalAvailability {
    pub(crate) fn detect() -> TerminalAvailability {
        TerminalAvailability {
            herdr_cli: crate::handlers::resolve_herdr_cli().is_some(),
            ghostty_cli: cli_available("ghostty"),
            ghostty_app: mac_app_exists("Ghostty.app"),
            iterm_app: mac_app_exists("iTerm.app"),
            terminal_app: mac_app_exists("Terminal.app"),
        }
    }
}

/// The launch of `editor` for `target` (pure: availability is passed in).
pub(crate) fn editor_launch(
    editor: ExternalEditor,
    custom: Option<&str>,
    target: &Path,
    line: Option<u32>,
    avail: &EditorAvailability,
) -> Result<Launch, RpcError> {
    let path = target.to_string_lossy().into_owned();
    let resolved = match editor {
        // Auto: VS Code › Zed › Cursor › system opener.
        ExternalEditor::Auto => {
            if avail.vscode_cli || avail.vscode_app {
                ExternalEditor::Vscode
            } else if avail.zed_cli || avail.zed_app {
                ExternalEditor::Zed
            } else if avail.cursor_cli || avail.cursor_app {
                ExternalEditor::Cursor
            } else {
                return Ok(system_open(&path));
            }
        }
        other => other,
    };
    match resolved {
        ExternalEditor::Custom => {
            let template = custom
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .ok_or_else(|| invalid("no custom editor command is configured"))?;
            parse_custom_command(template, &path, line)
        }
        ExternalEditor::Vscode => {
            if avail.vscode_cli {
                Ok(match line {
                    Some(n) => Launch::new("code")
                        .args(["--goto"])
                        .arg(format!("{path}:{n}")),
                    None => Launch::new("code").arg(&path),
                })
            } else if avail.vscode_app {
                Ok(open_with_app("Visual Studio Code", &path))
            } else {
                Err(crate::errors::unsupported(
                    "VS Code was not found (install the `code` shell command or the app)",
                ))
            }
        }
        ExternalEditor::Zed => {
            if avail.zed_cli {
                Ok(match line {
                    Some(n) => Launch::new("zed").arg(format!("{path}:{n}")),
                    None => Launch::new("zed").arg(&path),
                })
            } else if avail.zed_app {
                Ok(open_with_app("Zed", &path))
            } else {
                Err(crate::errors::unsupported(
                    "Zed was not found (install the `zed` shell command or the app)",
                ))
            }
        }
        ExternalEditor::Cursor => {
            if avail.cursor_cli {
                Ok(match line {
                    Some(n) => Launch::new("cursor")
                        .args(["--goto"])
                        .arg(format!("{path}:{n}")),
                    None => Launch::new("cursor").arg(&path),
                })
            } else if avail.cursor_app {
                Ok(open_with_app("Cursor", &path))
            } else {
                Err(crate::errors::unsupported(
                    "Cursor was not found (install the `cursor` shell command or the app)",
                ))
            }
        }
        ExternalEditor::Auto => unreachable!("Auto is resolved above"),
    }
}

/// The terminal that is actually launched: `Auto` picks the first available
/// one, `None` means the system opener. An explicitly chosen terminal is kept
/// as is so that `terminal_launch` can report it as unsupported.
fn resolve_terminal(
    terminal: ExternalTerminal,
    avail: &TerminalAvailability,
) -> Option<ExternalTerminal> {
    match terminal {
        // Auto: Herdr › Ghostty › iTerm2 › Terminal.
        ExternalTerminal::Auto => {
            if avail.herdr_cli {
                Some(ExternalTerminal::Herdr)
            } else if avail.ghostty_app || avail.ghostty_cli {
                Some(ExternalTerminal::Ghostty)
            } else if avail.iterm_app {
                Some(ExternalTerminal::Iterm2)
            } else if avail.terminal_app {
                Some(ExternalTerminal::Terminal)
            } else {
                None
            }
        }
        other => Some(other),
    }
}

/// `herdr-app do space.new --folder <dir>`: a new Space for `dir`. A Herdr
/// Space is a folder, so a matching one is reused by [`herdr_launch_for_dir`].
pub(crate) fn herdr_launch_for_dir(
    herdr_bin: &str,
    dir: &Path,
    existing_space_id: Option<&str>,
) -> Launch {
    match existing_space_id {
        Some(id) => Launch::new(herdr_bin).args(["do", "space.select", "--id", id]),
        None => Launch::new(herdr_bin)
            .args(["do", "space.new", "--folder"])
            .arg(dir.to_string_lossy().into_owned()),
    }
}

/// The id of the local Herdr Space whose folder is `target_dir`, from the JSON
/// of `herdr-app ls`:
/// `{ "spaces": [{ "id": "sp…", "folder": "/abs/path", "machine": null, … }] }`.
/// Remote spaces (`machine` set) never match.
pub(crate) fn find_matching_herdr_space_id(ls_json: &str, target_dir: &Path) -> Option<String> {
    let value: Value = serde_json::from_str(ls_json).ok()?;
    let spaces = value.get("spaces")?.as_array()?;
    spaces.iter().find_map(|space| {
        let remote = space
            .get("machine")
            .and_then(Value::as_str)
            .is_some_and(|machine| !machine.trim().is_empty());
        if remote {
            return None;
        }
        let folder = space.get("folder")?.as_str()?;
        if !same_directory(Path::new(folder), target_dir) {
            return None;
        }
        let id = space.get("id")?.as_str()?.trim();
        (!id.is_empty()).then(|| id.to_string())
    })
}

/// Canonical comparison, falling back to a trailing-slash-free string compare
/// when either side cannot be canonicalized (the folder may be gone).
fn same_directory(left: &Path, right: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (left.canonicalize(), right.canonicalize()) {
        return left == right;
    }
    normalized_dir(left) == normalized_dir(right)
}

fn normalized_dir(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Best-effort `herdr-app ls`: a missing, slow (1.5 s) or failing command never
/// blocks opening the terminal, it only means "create a new Space".
async fn herdr_space_id_for_dir(herdr_bin: &str, dir: &Path) -> Option<String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        tokio::process::Command::new(herdr_bin).arg("ls").output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    find_matching_herdr_space_id(&String::from_utf8_lossy(&output.stdout), dir)
}

/// The launch of `terminal` for `dir` (pure: availability is passed in).
pub(crate) fn terminal_launch(
    terminal: ExternalTerminal,
    custom: Option<&str>,
    dir: &Path,
    avail: &TerminalAvailability,
) -> Result<Launch, RpcError> {
    let resolved = match resolve_terminal(terminal, avail) {
        Some(resolved) => resolved,
        None => return Ok(system_open(&dir.to_string_lossy())),
    };
    let dir = dir.to_string_lossy().into_owned();
    match resolved {
        ExternalTerminal::Custom => {
            let template = custom
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .ok_or_else(|| invalid("no custom terminal command is configured"))?;
            parse_custom_command(template, &dir, None)
        }
        ExternalTerminal::Herdr => {
            if avail.herdr_cli {
                // Space reuse is resolved by `open_in_terminal` (it needs the
                // `herdr-app ls` output); a bare launch opens a new Space.
                Ok(herdr_launch_for_dir("herdr-app", Path::new(&dir), None))
            } else {
                Err(crate::errors::unsupported(
                    "Herdr was not found (install Herdr.app or the `herdr-app` command)",
                ))
            }
        }
        ExternalTerminal::Ghostty => {
            if avail.ghostty_app {
                Ok(open_with_app("Ghostty", &dir))
            } else if avail.ghostty_cli {
                Ok(Launch::new("ghostty").arg(format!("--working-directory={dir}")))
            } else {
                Err(crate::errors::unsupported(
                    "Ghostty was not found (install the app or the `ghostty` command)",
                ))
            }
        }
        ExternalTerminal::Iterm2 => {
            if avail.iterm_app {
                Ok(open_with_app("iTerm", &dir))
            } else {
                Err(crate::errors::unsupported("iTerm2 was not found"))
            }
        }
        ExternalTerminal::Terminal => {
            if avail.terminal_app {
                Ok(open_with_app("Terminal", &dir))
            } else {
                Err(crate::errors::unsupported("Terminal.app was not found"))
            }
        }
        ExternalTerminal::Auto => unreachable!("Auto is resolved above"),
    }
}

/// Splits a command template into argv items, honoring single / double
/// quotes. No shell is involved: every item stays one argv element.
fn split_command_line(input: &str) -> Result<Vec<String>, RpcError> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut has_text = false;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
                has_text = true;
            }
            Some(_) => {
                current.push(ch);
                has_text = true;
            }
            None => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    has_text = true;
                } else if ch.is_whitespace() {
                    if has_text {
                        parts.push(std::mem::take(&mut current));
                        has_text = false;
                    }
                } else {
                    current.push(ch);
                    has_text = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err(invalid("the custom command has an unterminated quote"));
    }
    if has_text {
        parts.push(current);
    }
    Ok(parts)
}

/// Expands a custom command template into an argv launch.
///
/// - placeholders: `{path}` / `{dir}` (both the target) and `{line}` (the
///   1-based line, `1` when unknown);
/// - a template without any target placeholder gets the target appended as a
///   last argument;
/// - the program (the first token) is never expanded, and substitution is a
///   single pass, so a path containing `{dir}` / `{line}` stays verbatim;
/// - the result is never handed to a shell, and a rejected template can never
///   inject extra arguments through the path / line value.
pub(crate) fn parse_custom_command(
    template: &str,
    target: &str,
    line: Option<u32>,
) -> Result<Launch, RpcError> {
    let template = template.trim();
    if template.is_empty() {
        return Err(invalid("the custom command is empty"));
    }
    if template.contains('\0') || template.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the custom command contains forbidden characters: {template:?}"
        )));
    }
    if target.contains('\0') || target.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the path contains forbidden characters: {target:?}"
        )));
    }
    let mut parts = split_command_line(template)?;
    if parts.is_empty() {
        return Err(invalid("the custom command has no program"));
    }
    // `{dir}` is the containing folder of a file, or the folder itself.
    let dir = if Path::new(target).is_dir() {
        PathBuf::from(target)
    } else {
        Path::new(target)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(target))
    };
    let dir = dir.to_string_lossy().into_owned();
    let line = line.unwrap_or(1).to_string();
    // The program is never expanded: a `{path}` / `{dir}` / `{line}` in the
    // executable position must not turn into the target path.
    let program = parts.remove(0);
    validate_program(&program)?;
    let mut has_target = false;
    for part in parts.iter_mut() {
        let (expanded, had_target) = expand_placeholders(part, target, &dir, &line);
        has_target |= had_target;
        *part = expanded;
    }
    if !has_target {
        // The program itself cannot be the target: keep the path as an argument.
        parts.push(target.to_string());
    }
    for arg in &parts {
        if arg.contains('\0') || arg.chars().any(char::is_control) {
            return Err(invalid(format!(
                "an argument contains forbidden characters: {arg:?}"
            )));
        }
    }
    Ok(Launch {
        program,
        args: parts,
    })
}

/// Single-pass placeholder substitution for one argv item.
///
/// Only the *template* is scanned, so substituted values are never scanned
/// again: a path that literally contains `{dir}` or `{line}` stays verbatim.
fn expand_placeholders(part: &str, target: &str, dir: &str, line: &str) -> (String, bool) {
    let mut expanded = String::with_capacity(part.len());
    let mut has_target = false;
    let mut rest = part;
    while let Some(ch) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix("{path}") {
            expanded.push_str(target);
            has_target = true;
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("{dir}") {
            expanded.push_str(dir);
            has_target = true;
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("{line}") {
            expanded.push_str(line);
            rest = tail;
        } else {
            expanded.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    (expanded, has_target)
}

/// Hosting service of a remote host (`github.com`, `gitlab.example.com`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hosting {
    GitHub,
    GitLab,
    Bitbucket,
}

fn hosting_of(host: &str) -> Hosting {
    let host = host.to_ascii_lowercase();
    if host.contains("bitbucket") {
        Hosting::Bitbucket
    } else if host.contains("gitlab") {
        Hosting::GitLab
    } else {
        Hosting::GitHub
    }
}

/// Parses a remote URL (`git@host:owner/repo.git`, `ssh://git@host[:port]/owner/repo.git`,
/// `https://host/owner/repo.git`) into `(host, owner/repo)`.
fn parse_remote_url(remote_url: &str) -> Result<(String, String), RpcError> {
    let trimmed = remote_url.trim();
    if trimmed.is_empty() {
        return Err(invalid("the remote URL is empty"));
    }
    if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!(
            "the remote URL contains forbidden characters: {trimmed:?}"
        )));
    }
    let strip = |path: &str| -> String {
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        path.trim_start_matches('/').to_string()
    };
    let finish = |host: &str, repository: String| -> Result<(String, String), RpcError> {
        let host = host.trim().to_string();
        if host.is_empty() || host.starts_with('-') {
            return Err(invalid(format!("the remote URL has no host: {trimmed}")));
        }
        if repository.is_empty() || !repository.contains('/') {
            return Err(invalid(format!(
                "the remote URL has no owner/repository path: {trimmed}"
            )));
        }
        if repository
            .split('/')
            .any(|segment| segment.is_empty() || segment == ".." || segment == ".")
        {
            return Err(invalid(format!(
                "the remote URL has an invalid path: {trimmed}"
            )));
        }
        Ok((host, repository))
    };
    // scp-like `[user@]host:owner/repo`.
    if !trimmed.contains("://") {
        let (authority, rest) = trimmed
            .split_once(':')
            .ok_or_else(|| invalid(format!("unrecognized remote URL: {trimmed}")))?;
        let host = authority.rsplit('@').next().unwrap_or(authority);
        return finish(host, strip(rest));
    }
    let (scheme, rest) = trimmed.split_once("://").unwrap();
    if !matches!(scheme, "ssh" | "http" | "https" | "git") {
        return Err(invalid(format!("unsupported remote URL scheme {scheme:?}")));
    }
    // Drop `user@` (only when it precedes the path) and the `:port` suffix.
    let rest = match rest.find('/') {
        Some(slash) => {
            let (authority, path) = rest.split_at(slash);
            let authority = authority.rsplit('@').next().unwrap_or(authority);
            format!("{authority}{path}")
        }
        None => rest.to_string(),
    };
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest.as_str(), ""),
    };
    let host = match authority.rsplit_once(':') {
        // A port is not part of the web URL.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => authority,
    };
    finish(host, strip(path))
}

/// Percent-encodes the characters that would break the web URL (spaces and
/// the URL syntax itself); slashes of the repository path stay readable.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Web URL of a remote: repository, commit (`hash`) or file (`path` at
/// `hash`, default `HEAD`, with an optional 1-based `line`).
pub(crate) fn remote_web_url(
    remote_url: &str,
    hash: Option<&str>,
    path: Option<&str>,
    line: Option<u32>,
) -> Result<String, RpcError> {
    let (host, repository) = parse_remote_url(remote_url)?;
    let base = format!("https://{host}/{repository}");
    let hosting = hosting_of(&host);
    let rev = hash.map(str::trim).filter(|h| !h.is_empty());
    if let Some(rev) = rev {
        validate_rev(rev)?;
    }
    let file = path.filter(|p| !p.is_empty());
    match (rev, file) {
        (None, None) => Ok(base),
        (Some(hash), None) => Ok(match hosting {
            Hosting::GitLab => format!("{base}/-/commit/{hash}"),
            Hosting::Bitbucket => format!("{base}/commits/{hash}"),
            Hosting::GitHub => format!("{base}/commit/{hash}"),
        }),
        (rev, Some(file)) => {
            let rev = rev.unwrap_or("HEAD");
            let file = encode_path(file.trim_start_matches('/'));
            let anchor = match (hosting, line) {
                (_, None) => String::new(),
                (Hosting::Bitbucket, Some(n)) => format!("#lines-{n}"),
                (_, Some(n)) => format!("#L{n}"),
            };
            Ok(match hosting {
                Hosting::GitLab => format!("{base}/-/blob/{rev}/{file}{anchor}"),
                Hosting::Bitbucket => format!("{base}/src/{rev}/{file}{anchor}"),
                Hosting::GitHub => format!("{base}/blob/{rev}/{file}{anchor}"),
            })
        }
    }
}

/// A revision (`hash` / ref) is interpolated into one URL path segment: reject
/// separators, traversal, query / fragment markers, whitespace and control
/// characters so it can never change the shape of the generated URL.
fn validate_rev(rev: &str) -> Result<(), RpcError> {
    let forbidden = rev
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'));
    if forbidden || rev.contains("..") {
        return Err(invalid(format!(
            "the revision contains forbidden characters: {rev:?}"
        )));
    }
    Ok(())
}

/// A remote name is passed to git as a single argv item; reject anything that
/// could be read as an option or contains control characters.
fn validate_remote_name(name: &str) -> Result<(), RpcError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(invalid("a remote name is required"));
    }
    if name.starts_with('-') || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!(
            "the remote name contains forbidden characters: {name:?}"
        )));
    }
    Ok(())
}

/// The URL of one remote (default: `origin`, else the first configured one).
async fn remote_url_of(
    state: &AppState,
    root: &str,
    remote: Option<&str>,
) -> Result<String, RpcError> {
    let root_path = Path::new(root);
    let read = |name: String| {
        let root_path = root_path.to_path_buf();
        let executor = state.executor.clone();
        async move {
            executor
                .run_with(
                    Some(&root_path),
                    &["remote", "get-url", name.as_str()],
                    ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await
        }
    };
    let url_of = |name: &str, output: rebased_core::exec::GitOutput| {
        let url = output.stdout_utf8().trim().to_string();
        if output.exit_code != 0 || url.is_empty() {
            return Err(invalid(format!("unknown remote: {name}")));
        }
        Ok(url)
    };
    if let Some(name) = remote.map(str::trim).filter(|n| !n.is_empty()) {
        validate_remote_name(name)?;
        let output = read(name.to_string()).await?;
        return url_of(name, output);
    }
    // origin first, then the first configured remote.
    if let Ok(output) = read("origin".to_string()).await {
        if output.exit_code == 0 && !output.stdout_utf8().trim().is_empty() {
            return Ok(output.stdout_utf8().trim().to_string());
        }
    }
    let listed = state
        .executor
        .run_with(
            Some(root_path),
            &["remote"],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let first = listed
        .stdout_utf8()
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| not_found("the repository has no remote"))?
        .to_string();
    validate_remote_name(&first)?;
    let output = read(first.clone()).await?;
    url_of(&first, output)
}

/// Broadcasts typed `AppReposEvent`.
pub fn broadcast_repos(app: &AppHandle, state: &AppState) {
    let summaries = state.repos.repo_summaries();
    let _ = tauri_specta::Event::emit(&AppReposEvent { repos: summaries }, app);
}

/// `app.openRepo { path }`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenRepoParams {
    path: String,
}

/// `app.closeRepo { root }`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseRepoParams {
    root: String,
}

/// `app.setActiveRepo { root }`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetActiveRepoParams {
    root: String,
}

/// `app.openInEditor` / `app.revealInFinder` / `app.openInTerminal` params.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenTargetParams {
    root: Option<String>,
    path: Option<String>,
    line: Option<u32>,
}

/// `app.openRemoteInBrowser` params.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenRemoteParams {
    root: Option<String>,
    remote: Option<String>,
    hash: Option<String>,
    path: Option<String>,
    line: Option<u32>,
}

// =====================================================================
// Stage 2A — strongly typed tauri-specta commands & events.
//
// The legacy `dispatch(...)` above stays untouched. Every typed command is a
// thin wrapper that re-invokes the very same dispatcher with its params
// serialized to the frozen `Value` envelope, so path validation, cancellation
// and the `app/repos` / `app/theme` broadcasts are bit-for-bit identical
// during the Stage 2 transition. The result `Value` is decoded back into the
// matching `rebased_types` DTO (or a small command-local response type).
// =====================================================================

/// Serializes a typed command's params into the legacy dispatcher's `Value`
/// envelope. Shared by every Stage 2A domain.
pub(crate) fn typed_params<T: serde::Serialize>(
    params: &T,
    context: &str,
) -> Result<Value, RpcError> {
    serde_json::to_value(params).map_err(|e| {
        RpcError::new(
            "invalid",
            format!("{context} params serialization failed: {e}"),
        )
    })
}

/// Decodes the legacy dispatcher's `Value` result back into a typed DTO.
pub(crate) fn typed_result<T: serde::de::DeserializeOwned>(
    value: Value,
    context: &str,
) -> Result<T, RpcError> {
    serde_json::from_value(value).map_err(|e| {
        RpcError::new(
            "unknown",
            format!("{context} result deserialization failed: {e}"),
        )
    })
}

// --------------------------------------------------------------- events

/// `app` / `repos` — full list of open repositories.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppReposEvent {
    pub repos: Vec<rebased_types::RepoSummary>,
}

/// `app` / `activeRepo` — the active repository root (or `null`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppActiveRepoEvent {
    pub root: Option<String>,
}

/// `app` / `theme` — effective IDE-like theme.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppThemeEvent {
    pub theme: rebased_types::ThemeData,
}

/// `app` / `toast` — a transient toast notification.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppToastEvent {
    pub toast: rebased_types::Toast,
}

/// `app` / `console` — one line of the git console.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppConsoleEvent {
    pub line: rebased_types::ConsoleLineEvent,
}

// --------------------------------------------------------------- params / results

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppOpenRepoParams {
    pub path: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppCloseRepoParams {
    pub root: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppSetActiveRepoParams {
    pub root: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppSetActiveRepoResult {
    pub root: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppOpenTargetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppOpenRemoteParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub line: Option<u32>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(serde::Deserialize::deserialize(deserializer)?))
}

/// Explicit `Partial<AppSettings>` patch — every field is optional, absent
/// keys keep their persisted value, while explicit `null` on nullable string
/// fields clears the persisted override (never a raw `serde_json::Value`).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppSettingsPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    #[specta(optional, type = Option<String>)]
    pub git_path: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub theme_mode: Option<rebased_types::ThemeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub console_line_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub external_editor: Option<rebased_types::ExternalEditor>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    #[specta(optional, type = Option<String>)]
    pub custom_editor_command: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub external_terminal: Option<rebased_types::ExternalTerminal>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    #[specta(optional, type = Option<String>)]
    pub custom_terminal_command: Option<Option<String>>,
}

// --------------------------------------------------------------- commands

fn report_app_error_with<T>(
    title: &str,
    result: Result<T, RpcError>,
    notify: impl FnOnce(&str, &RpcError),
) -> Result<T, RpcError> {
    if let Err(ref error) = result {
        if crate::events::should_toast_error(error) {
            notify(title, error);
        }
    }
    result
}

fn report_app_error<T>(
    app: &AppHandle,
    title: &str,
    result: Result<T, RpcError>,
) -> Result<T, RpcError> {
    report_app_error_with(title, result, |title, error| {
        crate::events::emit_error_toast(app, title, error.message.clone());
    })
}

#[tauri::command]
#[specta::specta]
pub async fn app_refresh_repo(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    root: String,
) -> Result<(), crate::rpc::RpcError> {
    let result = async {
        let repo = state
            .repos
            .get(&root)
            .ok_or_else(|| not_found("repository is not open"))?;
        repo.refresh_checked().await?;
        Ok(())
    }
    .await;
    report_app_error(&app, "Refresh Repository", result)
}

#[tauri::command]
#[specta::specta]
pub async fn app_get_state(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<rebased_types::AppState, crate::rpc::RpcError> {
    let value = dispatch(&app, state.inner(), "getState", None).await?;
    typed_result(value, "app.getState")
}

#[tauri::command]
#[specta::specta]
pub async fn app_open_repo(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppOpenRepoParams,
) -> Result<rebased_types::RepoSummary, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "openRepo",
        Some(typed_params(&params, "app.openRepo")?),
    )
    .await?;
    typed_result(value, "app.openRepo")
}

#[tauri::command]
#[specta::specta]
pub async fn app_close_repo(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppCloseRepoParams,
) -> Result<(), crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "closeRepo",
        Some(typed_params(&params, "app.closeRepo")?),
    )
    .await?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn app_set_active_repo(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppSetActiveRepoParams,
) -> Result<AppSetActiveRepoResult, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "setActiveRepo",
        Some(typed_params(&params, "app.setActiveRepo")?),
    )
    .await?;
    typed_result(value, "app.setActiveRepo")
}

#[tauri::command]
#[specta::specta]
pub async fn app_pick_and_open_repo(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<rebased_types::RepoSummary>, crate::rpc::RpcError> {
    let value = dispatch(&app, state.inner(), "pickAndOpenRepo", None).await?;
    typed_result(value, "app.pickAndOpenRepo")
}

#[tauri::command]
#[specta::specta]
pub async fn app_get_console_history(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Vec<rebased_types::ConsoleLineEvent>, crate::rpc::RpcError> {
    let value = dispatch(&app, state.inner(), "getConsoleHistory", None).await?;
    typed_result(value, "app.getConsoleHistory")
}

#[tauri::command]
#[specta::specta]
pub async fn app_clear_console(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), crate::rpc::RpcError> {
    dispatch(&app, state.inner(), "clearConsole", None).await?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn app_update_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppSettingsPatch,
) -> Result<rebased_types::AppSettings, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "updateSettings",
        Some(typed_params(&params, "app.updateSettings")?),
    )
    .await?;
    typed_result(value, "app.updateSettings")
}

#[tauri::command]
#[specta::specta]
pub async fn app_open_in_editor(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppOpenTargetParams,
) -> Result<(), crate::rpc::RpcError> {
    let result = async {
        dispatch(
            &app,
            state.inner(),
            "openInEditor",
            Some(typed_params(&params, "app.openInEditor")?),
        )
        .await?;
        Ok(())
    }
    .await;
    report_app_error(&app, "Open in Editor", result)
}

#[tauri::command]
#[specta::specta]
pub async fn app_reveal_in_finder(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppOpenTargetParams,
) -> Result<(), crate::rpc::RpcError> {
    let result = async {
        dispatch(
            &app,
            state.inner(),
            "revealInFinder",
            Some(typed_params(&params, "app.revealInFinder")?),
        )
        .await?;
        Ok(())
    }
    .await;
    report_app_error(&app, "Reveal in Finder", result)
}

#[tauri::command]
#[specta::specta]
pub async fn app_open_in_terminal(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppOpenTargetParams,
) -> Result<(), crate::rpc::RpcError> {
    let result = async {
        dispatch(
            &app,
            state.inner(),
            "openInTerminal",
            Some(typed_params(&params, "app.openInTerminal")?),
        )
        .await?;
        Ok(())
    }
    .await;
    report_app_error(&app, "Open in Terminal", result)
}

#[tauri::command]
#[specta::specta]
pub async fn app_open_remote_in_browser(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: AppOpenRemoteParams,
) -> Result<(), crate::rpc::RpcError> {
    let result = async {
        dispatch(
            &app,
            state.inner(),
            "openRemoteInBrowser",
            Some(typed_params(&params, "app.openRemoteInBrowser")?),
        )
        .await?;
        Ok(())
    }
    .await;
    report_app_error(&app, "Open Remote in Browser", result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_patch_merges_partially() {
        let current = json!({
            "gitPath": "/usr/local/bin/git",
            "themeMode": "auto",
            "consoleLineLimit": 500,
        });
        let mut merged = current.clone();
        apply_settings_patch(&mut merged, &json!({}));
        assert_eq!(merged, current);

        let mut merged = current.clone();
        apply_settings_patch(
            &mut merged,
            &json!({ "themeMode": "dark", "consoleLineLimit": 2000 }),
        );
        assert_eq!(merged["themeMode"], "dark");
        assert_eq!(merged["consoleLineLimit"], 2000);
        assert_eq!(merged["gitPath"], "/usr/local/bin/git");

        // Explicit null clears the git override.
        let mut merged = current.clone();
        apply_settings_patch(&mut merged, &json!({ "gitPath": null }));
        assert_eq!(merged["gitPath"], Value::Null);
    }

    /// `app.setActiveRepo` switches the active repository without touching
    /// the others, and rejects paths that are not open.
    #[tokio::test]
    async fn set_active_repo_requires_an_open_repository() {
        let state = crate::test_state();
        assert!(state.active_root().is_none());
        let error = set_active_repo(&state, "/tmp/not-open").unwrap_err();
        assert_eq!(error.code, "invalid");

        let first = crate::handlers::test_support::init_repo("active-first");
        let second = crate::handlers::test_support::init_repo("active-second");
        let first_root = first.canonicalize().unwrap().to_string_lossy().into_owned();
        let second_root = second
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        open_repo(&state, &first_root).await.unwrap();
        open_repo(&state, &second_root).await.unwrap();
        assert_eq!(state.active_root().as_deref(), Some(second_root.as_str()));

        assert_eq!(set_active_repo(&state, &first_root).unwrap(), first_root);
        assert_eq!(state.active_root().as_deref(), Some(first_root.as_str()));
        // Both repositories stay open.
        assert_eq!(state.repos.repositories().len(), 2);
    }

    #[test]
    fn settings_patch_validation() {
        assert!(validate_settings_patch(&json!({})).is_ok());
        assert!(validate_settings_patch(&json!({
            "gitPath": null, "themeMode": "dark", "consoleLineLimit": 1
        }))
        .is_ok());
        assert!(validate_settings_patch(&json!("dark")).is_err());
        assert!(validate_settings_patch(&json!({ "themeMode": "blue" })).is_err());
        assert!(validate_settings_patch(&json!({ "gitPath": 42 })).is_err());
        assert!(validate_settings_patch(&json!({ "consoleLineLimit": 0 })).is_err());
        assert!(validate_settings_patch(&json!({ "consoleLineLimit": -5 })).is_err());
    }

    #[test]
    fn settings_patch_accepts_the_external_tool_keys() {
        assert!(validate_settings_patch(&json!({
            "externalEditor": "custom",
            "customEditorCommand": "code --goto {path}:{line}",
            "externalTerminal": "herdr",
            "customTerminalCommand": null,
        }))
        .is_ok());
        assert!(validate_settings_patch(&json!({ "externalTerminal": "ghostty" })).is_ok());
        assert_eq!(
            serde_json::to_value(ExternalTerminal::Herdr).unwrap(),
            json!("herdr")
        );
        for bad in [
            json!({ "externalEditor": "sublime" }),
            json!({ "externalEditor": 3 }),
            json!({ "externalTerminal": "kitty" }),
            json!({ "customEditorCommand": 5 }),
            json!({ "customTerminalCommand": ["open"] }),
            // An unterminated quote would be split unpredictably later.
            json!({ "customEditorCommand": "code --goto \"{path}" }),
            json!({ "customTerminalCommand": "ghostty\n--working-directory={dir}" }),
        ] {
            assert!(
                validate_settings_patch(&bad).is_err(),
                "patch {bad} must be rejected"
            );
        }
        // A blank custom command is the "not configured" value.
        assert!(validate_settings_patch(&json!({ "customEditorCommand": "  " })).is_ok());

        // The merged settings JSON keeps every key of the patch.
        let mut merged = json!({
            "gitPath": null, "themeMode": "auto", "consoleLineLimit": 1000,
            "externalEditor": "auto", "customEditorCommand": null,
            "externalTerminal": "auto", "customTerminalCommand": null,
        });
        apply_settings_patch(
            &mut merged,
            &json!({ "externalEditor": "zed", "customTerminalCommand": "open -a iTerm {dir}" }),
        );
        assert_eq!(merged["externalEditor"], "zed");
        assert_eq!(merged["customTerminalCommand"], "open -a iTerm {dir}");
        assert_eq!(merged["externalTerminal"], "auto");
    }

    #[test]
    fn custom_commands_become_argv_items_and_never_reach_a_shell() {
        let launch =
            parse_custom_command("code --goto {path}:{line}", "/tmp/a b.rs", Some(12)).unwrap();
        assert_eq!(launch.program, "code");
        assert_eq!(launch.args, ["--goto", "/tmp/a b.rs:12"]);

        // `{line}` defaults to 1 and `{dir}` is the containing folder.
        let launch =
            parse_custom_command("editor {dir} +{line}", "/tmp/proj/src/a.rs", None).unwrap();
        assert_eq!(launch.args, ["/tmp/proj/src", "+1"]);

        // A directory target keeps itself as `{dir}`.
        let dir = crate::handlers::test_support::temp_dir("custom-dir");
        let launch = parse_custom_command("editor {dir}", &dir.to_string_lossy(), None).unwrap();
        assert_eq!(launch.args, [dir.to_string_lossy().into_owned()]);

        // Without a placeholder the target is appended as the last argument.
        let launch =
            parse_custom_command("open -a \"Visual Studio Code\"", "/tmp/x.rs", None).unwrap();
        assert_eq!(launch.program, "open");
        assert_eq!(launch.args, ["-a", "Visual Studio Code", "/tmp/x.rs"]);

        // Shell metacharacters stay literal argv items: nothing is executed.
        let launch = parse_custom_command("code; rm -rf / {path}", "/tmp/x", None).unwrap();
        assert_eq!(launch.program, "code;");
        assert_eq!(launch.args, ["rm", "-rf", "/", "/tmp/x"]);

        // A quote inside the path cannot break out of its argv item.
        let launch = parse_custom_command("editor {path}", "/tmp/a\"b", None).unwrap();
        assert_eq!(launch.args, ["/tmp/a\"b"]);

        for bad in [
            "",
            "   ",
            "editor 'unterminated",
            "editor \"unterminated",
            "-a Calculator {path}",
            "editor\n--goto {path}",
        ] {
            assert!(
                parse_custom_command(bad, "/tmp/x", None).is_err(),
                "template {bad:?} must be rejected"
            );
        }
        // A path with control characters is refused before it reaches argv.
        assert!(parse_custom_command("editor {path}", "/tmp/a\nb", None).is_err());
        // A bare program name with whitespace is refused, while an absolute
        // path may keep the spaces of e.g. a macOS app bundle.
        assert!(parse_custom_command("\"My Tools/editor\" {path}", "/tmp/x", None).is_err());
        let launch = parse_custom_command(
            "\"/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code\" {path}",
            "/tmp/x",
            None,
        )
        .unwrap();
        assert_eq!(
            launch.program,
            "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
        );
        assert_eq!(launch.args, ["/tmp/x"]);
    }

    #[test]
    fn placeholders_are_expanded_once_and_never_in_the_program() {
        // A placeholder in the program position is not expanded as the target.
        let launch = parse_custom_command("{path} --open", "/tmp/x.rs", None).unwrap();
        assert_eq!(launch.program, "{path}");
        assert_eq!(launch.args, ["--open", "/tmp/x.rs"]);

        // Substitution is single pass: `{dir}` / `{line}` inside the target
        // (or inside the expanded folder) stay verbatim.
        let launch =
            parse_custom_command("editor {path}", "/tmp/{dir}/{line}.rs", Some(4)).unwrap();
        assert_eq!(launch.args, ["/tmp/{dir}/{line}.rs"]);

        let launch =
            parse_custom_command("editor {path}", "/tmp/{line}/{path}/a.rs", Some(4)).unwrap();
        assert_eq!(launch.args, ["/tmp/{line}/{path}/a.rs"]);

        // A folder that itself contains a placeholder is not re-expanded, while
        // `{line}` on its own still expands once.
        let launch =
            parse_custom_command("editor {dir} {line}", "/tmp/{line}/a.rs", Some(4)).unwrap();
        assert_eq!(launch.args, ["/tmp/{line}", "4"]);
    }

    #[test]
    fn remote_urls_map_to_web_urls() {
        assert_eq!(
            remote_web_url("git@github.com:owner/repo.git", None, None, None).unwrap(),
            "https://github.com/owner/repo"
        );
        assert_eq!(
            remote_web_url(
                "https://github.com/owner/repo.git",
                Some("abc123"),
                None,
                None
            )
            .unwrap(),
            "https://github.com/owner/repo/commit/abc123"
        );
        assert_eq!(
            remote_web_url(
                "ssh://git@gitlab.com:2222/group/sub/repo.git",
                Some("abc123"),
                None,
                None
            )
            .unwrap(),
            "https://gitlab.com/group/sub/repo/-/commit/abc123"
        );
        assert_eq!(
            remote_web_url(
                "https://user@bitbucket.org/team/repo.git",
                Some("deadbeef"),
                None,
                None
            )
            .unwrap(),
            "https://bitbucket.org/team/repo/commits/deadbeef"
        );
        // Files: commit + path + 1-based line, provider specific anchors.
        assert_eq!(
            remote_web_url(
                "git@github.com:owner/repo.git",
                Some("h1"),
                Some("src/lib.rs"),
                Some(7)
            )
            .unwrap(),
            "https://github.com/owner/repo/blob/h1/src/lib.rs#L7"
        );
        assert_eq!(
            remote_web_url(
                "git@gitlab.com:owner/repo.git",
                Some("h1"),
                Some("src/lib.rs"),
                Some(7)
            )
            .unwrap(),
            "https://gitlab.com/owner/repo/-/blob/h1/src/lib.rs#L7"
        );
        assert_eq!(
            remote_web_url(
                "git@bitbucket.org:team/repo.git",
                Some("h1"),
                Some("src/a b.rs"),
                Some(3)
            )
            .unwrap(),
            "https://bitbucket.org/team/repo/src/h1/src/a%20b.rs#lines-3"
        );
        // No revision: HEAD, no line: no anchor.
        assert_eq!(
            remote_web_url("https://github.com/o/r", None, Some("a.rs"), None).unwrap(),
            "https://github.com/o/r/blob/HEAD/a.rs"
        );
        for bad in [
            "",
            "/local/path",
            "file:///tmp/repo",
            "https://",
            "git@github.com:owner",
            "git@github.com:owner/repo\n--upload-pack=x",
            "-u https://github.com/o/r",
            "ssh://git@github.com/../etc",
        ] {
            assert!(
                remote_web_url(bad, None, None, None).is_err(),
                "remote URL {bad:?} must be rejected"
            );
        }
        // Revisions / refs are one URL segment: no traversal, query, fragment,
        // separator, whitespace or control characters.
        for bad in [
            "../../evil",
            "abc?x=1",
            "abc#frag",
            "a/b",
            "a\\b",
            "a b",
            "h1\n--upload-pack=x",
        ] {
            assert!(
                remote_web_url("git@github.com:owner/repo.git", Some(bad), None, None).is_err(),
                "revision {bad:?} must be rejected"
            );
            assert!(
                remote_web_url(
                    "git@gitlab.com:owner/repo.git",
                    Some(bad),
                    Some("src/lib.rs"),
                    None
                )
                .is_err(),
                "revision {bad:?} must be rejected for files too"
            );
        }
        for good in ["abc123", "deadbeef", "HEAD", "v1.2.3", "h-1_2"] {
            assert!(
                remote_web_url("git@github.com:owner/repo.git", Some(good), None, None).is_ok(),
                "revision {good:?} must be accepted"
            );
            assert!(
                remote_web_url("https://github.com/o/r", Some(good), Some("a.rs"), Some(2)).is_ok()
            );
        }
    }

    #[test]
    fn editor_and_terminal_launches_follow_the_auto_detection_order() {
        let target = Path::new("/tmp/proj/src/a.rs");
        let none = EditorAvailability::default();
        // Nothing installed: the system opener.
        assert_eq!(
            editor_launch(ExternalEditor::Auto, None, target, None, &none).unwrap(),
            system_open("/tmp/proj/src/a.rs")
        );
        // VS Code > Zed > Cursor.
        let cursor_only = EditorAvailability {
            cursor_cli: true,
            ..EditorAvailability::default()
        };
        assert_eq!(
            editor_launch(ExternalEditor::Auto, None, target, None, &cursor_only)
                .unwrap()
                .program,
            "cursor"
        );
        let zed_and_cursor = EditorAvailability {
            zed_cli: true,
            ..cursor_only
        };
        assert_eq!(
            editor_launch(ExternalEditor::Auto, None, target, None, &zed_and_cursor)
                .unwrap()
                .program,
            "zed"
        );
        let all = EditorAvailability {
            vscode_cli: true,
            ..zed_and_cursor
        };
        let launch = editor_launch(ExternalEditor::Auto, None, target, Some(42), &all).unwrap();
        assert_eq!(launch.program, "code");
        assert_eq!(launch.args, ["--goto", "/tmp/proj/src/a.rs:42"]);

        // App bundles are the fallback of an explicit choice.
        let app_only = EditorAvailability {
            vscode_app: true,
            ..EditorAvailability::default()
        };
        let launch =
            editor_launch(ExternalEditor::Vscode, None, target, Some(9), &app_only).unwrap();
        assert_eq!(
            launch.args,
            ["-a", "Visual Studio Code", "--", "/tmp/proj/src/a.rs"]
        );
        // An explicit editor that is not installed is reported, not guessed.
        assert_eq!(
            editor_launch(ExternalEditor::Vscode, None, target, None, &none)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert_eq!(
            editor_launch(ExternalEditor::Custom, None, target, None, &none)
                .unwrap_err()
                .code,
            "invalid"
        );

        // Terminals: Herdr > Ghostty > iTerm2 > Terminal > opener.
        let dir = Path::new("/tmp/proj");
        let t_none = TerminalAvailability::default();
        assert_eq!(
            terminal_launch(ExternalTerminal::Auto, None, dir, &t_none).unwrap(),
            system_open("/tmp/proj")
        );
        let ghostty = TerminalAvailability {
            ghostty_app: true,
            iterm_app: true,
            ..TerminalAvailability::default()
        };
        let launch = terminal_launch(ExternalTerminal::Auto, None, dir, &ghostty).unwrap();
        assert_eq!(launch.args, ["-a", "Ghostty", "--", "/tmp/proj"]);
        // Herdr wins over every other terminal when it is installed.
        let with_herdr = TerminalAvailability {
            herdr_cli: true,
            ..ghostty
        };
        assert_eq!(
            resolve_terminal(ExternalTerminal::Auto, &with_herdr),
            Some(ExternalTerminal::Herdr)
        );
        let launch = terminal_launch(ExternalTerminal::Auto, None, dir, &with_herdr).unwrap();
        assert_eq!(launch.program, "herdr-app");
        assert_eq!(launch.args, ["do", "space.new", "--folder", "/tmp/proj"]);
        // Without Herdr the previous order is unchanged.
        assert_eq!(
            resolve_terminal(ExternalTerminal::Auto, &ghostty),
            Some(ExternalTerminal::Ghostty)
        );
        let launch = terminal_launch(ExternalTerminal::Iterm2, None, dir, &ghostty).unwrap();
        assert_eq!(launch.args, ["-a", "iTerm", "--", "/tmp/proj"]);
        let cli_only = TerminalAvailability {
            ghostty_cli: true,
            ..TerminalAvailability::default()
        };
        let launch = terminal_launch(ExternalTerminal::Auto, None, dir, &cli_only).unwrap();
        assert_eq!(launch.program, "ghostty");
        assert_eq!(launch.args, ["--working-directory=/tmp/proj"]);
        assert_eq!(
            terminal_launch(ExternalTerminal::Iterm2, None, dir, &cli_only)
                .unwrap_err()
                .code,
            "unsupported"
        );
        // A custom terminal template receives the directory, not its parent.
        let existing = crate::handlers::test_support::temp_dir("terminal-dir");
        let launch = terminal_launch(
            ExternalTerminal::Custom,
            Some("open -a Ghostty {dir}"),
            &existing,
            &t_none,
        )
        .unwrap();
        assert_eq!(
            launch.args,
            [
                "-a".to_string(),
                "Ghostty".to_string(),
                existing.to_string_lossy().into_owned()
            ]
        );
    }

    /// An explicit Herdr choice is reported when it is not installed, and opens
    /// a new Space for the directory when it is.
    #[test]
    fn herdr_is_only_launched_when_installed() {
        let dir = Path::new("/tmp/proj");
        assert_eq!(
            terminal_launch(
                ExternalTerminal::Herdr,
                None,
                dir,
                &TerminalAvailability::default()
            )
            .unwrap_err()
            .code,
            "unsupported"
        );
        // The message names both ways of installing Herdr.
        let error = terminal_launch(
            ExternalTerminal::Herdr,
            None,
            dir,
            &TerminalAvailability::default(),
        )
        .unwrap_err();
        assert!(error.message.contains("herdr-app"), "{}", error.message);

        let available = TerminalAvailability {
            herdr_cli: true,
            ..TerminalAvailability::default()
        };
        assert_eq!(
            terminal_launch(ExternalTerminal::Herdr, None, dir, &available).unwrap(),
            herdr_launch_for_dir("herdr-app", dir, None)
        );
    }

    #[test]
    fn herdr_launch_selects_an_existing_space_or_creates_one() {
        let dir = Path::new("/tmp/proj");
        let fresh = herdr_launch_for_dir("herdr-app", dir, None);
        assert_eq!(fresh.program, "herdr-app");
        assert_eq!(fresh.args, ["do", "space.new", "--folder", "/tmp/proj"]);

        let reused = herdr_launch_for_dir("herdr-app", dir, Some("spabc"));
        assert_eq!(reused.program, "herdr-app");
        assert_eq!(reused.args, ["do", "space.select", "--id", "spabc"]);
        // An absolute program path is kept as is.
        assert_eq!(
            herdr_launch_for_dir("/usr/local/bin/herdr-app", dir, Some("spabc")).program,
            "/usr/local/bin/herdr-app"
        );
    }

    #[test]
    fn herdr_spaces_are_matched_by_folder_locally_only() {
        let dir = crate::handlers::test_support::temp_dir("herdr-space");
        let other = crate::handlers::test_support::temp_dir("herdr-other");
        let target = dir.canonicalize().unwrap();
        let json_with = |folder: String, machine: Value| {
            json!({
                "spaces": [
                    { "id": "srem", "name": "vps", "folder": folder, "machine": "vps", "active": false },
                    { "id": "slocal", "name": "local", "folder": folder, "machine": machine, "active": true },
                ]
            })
            .to_string()
        };
        let folder = target.to_string_lossy().into_owned();

        // A local Space of the same folder matches, the remote one never does.
        assert_eq!(
            find_matching_herdr_space_id(&json_with(folder.clone(), Value::Null), &target)
                .as_deref(),
            Some("slocal")
        );
        // A missing `machine` key means local too.
        let no_machine = json!({
            "spaces": [{ "id": "s1", "folder": folder }]
        })
        .to_string();
        assert_eq!(
            find_matching_herdr_space_id(&no_machine, &target).as_deref(),
            Some("s1")
        );
        // Trailing slashes are irrelevant.
        let slashed = json!({
            "spaces": [{ "id": "s2", "folder": format!("{folder}//"), "machine": null }]
        })
        .to_string();
        assert_eq!(
            find_matching_herdr_space_id(&slashed, &target).as_deref(),
            Some("s2")
        );

        // Another folder, a remote-only match and broken JSON all miss.
        assert_eq!(
            find_matching_herdr_space_id(
                &json!({
                    "spaces": [{ "id": "s3", "folder": other.to_string_lossy(), "machine": null }]
                })
                .to_string(),
                &target
            ),
            None
        );
        assert_eq!(
            find_matching_herdr_space_id(&json_with(folder, json!("vps")), &target),
            None
        );
        for broken in ["", "not json", "{", "[]", "{\"spaces\": 3}"] {
            assert_eq!(
                find_matching_herdr_space_id(broken, &target),
                None,
                "{broken:?}"
            );
        }
        // An empty id is not a match.
        let empty_id = json!({
            "spaces": [{ "id": "  ", "folder": target.to_string_lossy(), "machine": null }]
        })
        .to_string();
        assert_eq!(find_matching_herdr_space_id(&empty_id, &target), None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn blame_external_plans_keep_local_and_historical_coordinates_separate() {
        use crate::handlers::test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let dir = cleanup.repo("blame-tools").canonicalize().unwrap();
        let root = dir.to_str().unwrap().to_owned();
        let old = "old/then \"x\".txt ";
        let current = "src/[x] 文件.txt";
        write(
            &dir,
            old,
            "first original\nsecond original\nthird original\n",
        );
        commit_all(&dir, "original");
        let hash = git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        std::fs::remove_file(dir.join(old)).unwrap();
        write(
            &dir,
            current,
            "added\nfirst original\nsecond original\nthird original\n",
        );
        commit_all(&dir, "rename and insert");
        git(
            &dir,
            &[
                "remote",
                "add",
                "origin",
                "https://forge.invalid/b/project.git",
            ],
        );
        let state = crate::test_state();
        open_repo(&state, &root).await.unwrap();
        let lines = state
            .log
            .blame_file(&root, current, None, Default::default())
            .await
            .unwrap();
        assert_ne!(lines[0].hash, hash);
        assert_eq!(lines[0].original_line, None);
        // The second line of this group has a short porcelain header, not the
        // full metadata of its predecessor. It needs its own source offset.
        let row = &lines[2];
        assert_eq!(row.hash, hash);
        assert_eq!(row.filename, old);
        assert_eq!((row.line, row.original_line), (2, Some(1)));

        let local = resolve_open_target(&state, Some(root.clone()), Some(current.into()))
            .await
            .unwrap();
        let editor = editor_launch(
            ExternalEditor::Custom,
            Some("fake-edit {path} {line}"),
            &local.absolute,
            Some(row.line + 1),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(editor.args, [dir.join(current).to_str().unwrap(), "3"]);
        let terminal = terminal_launch(
            ExternalTerminal::Custom,
            Some("fake-term {dir}"),
            &working_directory(&local.absolute),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(terminal.args, [dir.join("src").to_str().unwrap()]);
        assert_eq!(
            reveal_launch(&local.absolute, true).args,
            ["-R", "--", dir.join(current).to_str().unwrap()]
        );

        let historical = resolve_open_target(&state, Some(root), Some(row.filename.clone()))
            .await
            .unwrap();
        let remote = remote_url_of(&state, &historical.root, None).await.unwrap();
        let url = remote_web_url(
            &remote,
            Some(&row.hash),
            historical.relative.as_deref(),
            Some(row.original_line.unwrap() + 1),
        )
        .unwrap();
        assert_eq!(
            url,
            format!("https://forge.invalid/b/project/blob/{hash}/old/then%20%22x%22.txt%20#L2")
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn external_tools_preserve_literal_filename_spaces_without_launching() {
        use crate::handlers::test_support::{write, Cleanup};
        let mut cleanup = Cleanup::new();
        let dir = cleanup.repo("literal-external").canonicalize().unwrap();
        let root = dir.to_str().unwrap().to_owned();
        let state = crate::test_state();
        open_repo(&state, &root).await.unwrap();
        let tools = EditorAvailability {
            vscode_cli: true,
            ..Default::default()
        };
        for path in [
            " [x] 文件.png",
            "assets/[x] 文件.bin ",
            " assets/[x] 文件.txt ",
        ] {
            write(&dir, path.trim(), "neighbor");
            write(&dir, path, "chosen");
            let target = resolve_open_target(&state, Some(root.clone()), Some(path.into()))
                .await
                .unwrap();
            let expected = dir.join(path);
            assert_eq!(target.relative.as_deref(), Some(path));
            assert_eq!(target.absolute, expected);
            assert_eq!(std::fs::read_to_string(&target.absolute).unwrap(), "chosen");
            let editor =
                editor_launch(ExternalEditor::Vscode, None, &target.absolute, None, &tools)
                    .unwrap();
            assert_eq!(editor.args, [expected.to_str().unwrap()]);
            let finder = reveal_launch(&target.absolute, target.relative.is_some());
            assert_eq!(finder.args, ["-R", "--", expected.to_str().unwrap()]);
            assert_eq!(
                std::fs::read_to_string(dir.join(path.trim())).unwrap(),
                "neighbor"
            );
        }
        for invalid in ["  ", "../outside", "path\n"] {
            assert!(
                resolve_open_target(&state, Some(root.clone()), Some(invalid.into()))
                    .await
                    .is_err()
            );
        }
        for empty in [None, Some(String::new())] {
            let target = resolve_open_target(&state, Some(root.clone()), empty)
                .await
                .unwrap();
            assert_eq!(target.absolute, dir);
            assert!(target.relative.is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn diff_reveal_selects_only_the_requested_worktree_file_without_launching_finder() {
        use crate::handlers::test_support::{git, temp_dir, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let temp = cleanup.add(temp_dir("diff-reveal"));
        let state = crate::test_state();
        let path = "docs/当前 file.txt";
        let mut roots = Vec::new();
        for side in ["A", "B"] {
            let dir = temp.join(side).join("project");
            std::fs::create_dir_all(&dir).unwrap();
            git(&dir, &["init", "-q", "-b", "main"]);
            write(&dir, path, side);
            let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
            open_repo(&state, &root).await.unwrap();
            roots.push(root);
        }
        for (root, expected) in roots.iter().zip(["A", "B"]) {
            let target = resolve_open_target(&state, Some(root.clone()), Some(path.into()))
                .await
                .unwrap();
            let absolute = Path::new(root).join(path);
            let launch = reveal_launch(&target.absolute, target.relative.is_some());
            assert_eq!(launch.program, "open");
            assert_eq!(launch.args, ["-R", "--", absolute.to_str().unwrap()]);
            assert_eq!(std::fs::read_to_string(&absolute).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn external_tools_only_open_the_opened_repository_or_its_worktrees() {
        let state = crate::test_state();
        let dir = crate::handlers::test_support::init_repo("open-in");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        open_repo(&state, &root).await.unwrap();
        crate::handlers::test_support::write(&dir, "src/lib.rs", "fn a() {}\n");

        let target = resolve_open_target(&state, Some(root.clone()), Some("src/lib.rs".into()))
            .await
            .unwrap();
        assert_eq!(target.absolute, Path::new(&root).join("src/lib.rs"));
        assert_eq!(target.relative.as_deref(), Some("src/lib.rs"));

        let worktree = crate::handlers::test_support::temp_dir("open-in-worktree");
        let worktree_path = worktree.join("wt");
        crate::handlers::test_support::git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                worktree_path.to_str().unwrap(),
                "-b",
                "wt-branch",
            ],
        );
        let worktree_root = worktree_path
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // A worktree of an opened repository is a valid root of its own.
        let target = resolve_open_target(&state, Some(worktree_root.clone()), None)
            .await
            .unwrap();
        assert_eq!(target.absolute, Path::new(&worktree_root));
        assert!(target.relative.is_none());

        // Escapes and unknown roots stay rejected.
        for bad in [
            "../../etc/passwd",
            "/etc/passwd",
            "src/../../../etc/passwd",
            "a\0b",
        ] {
            let error = resolve_open_target(&state, Some(root.clone()), Some(bad.into()))
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
        let error = resolve_open_target(&state, Some("/tmp/not-open".into()), None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");

        // The terminal opens the containing folder of a file.
        assert_eq!(
            working_directory(&Path::new(&root).join("src/lib.rs")),
            Path::new(&root).join("src")
        );
        assert_eq!(
            working_directory(&Path::new(&root).join("src")),
            Path::new(&root).join("src")
        );
        crate::handlers::test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn worktree_browser_targets_reject_missing_and_local_remotes_before_launch() {
        use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

        if !isolated("handlers::app::tests::worktree_browser_targets_reject_missing_and_local_remotes_before_launch") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let main = cleanup.repo("worktree-browser").canonicalize().unwrap();
        let linked = cleanup
            .dir("linked-browser")
            .canonicalize()
            .unwrap()
            .join("project");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        write(&linked, "a.txt", "linked\n");
        commit_all(&linked, "separate");
        let snapshot = || {
            [&main, &linked].map(|path| {
                (
                    git(path, &["rev-parse", "HEAD"]),
                    git(path, &["ls-files", "--stage"]),
                    std::fs::read(path.join("a.txt")).unwrap(),
                )
            })
        };
        let before = snapshot();
        let state = crate::test_state();
        open_repo(&state, main.to_str().unwrap()).await.unwrap();
        let rows = rebased_core::ops::worktrees::list_worktrees(&state.executor, &main).await;
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].head, rows[1].head);
        for (row, path) in rows.iter().zip([&main, &linked]) {
            let target = resolve_open_target(&state, Some(row.path.clone()), None)
                .await
                .unwrap();
            assert_eq!(target.absolute, *path);
            assert_eq!(target.root, path.to_str().unwrap());
            assert_eq!(
                row.head.as_deref(),
                Some(git(path, &["rev-parse", "HEAD"]).trim())
            );
            assert_eq!(
                remote_url_of(&state, &target.root, None)
                    .await
                    .unwrap_err()
                    .code,
                "notFound"
            );
        }
        // Stop at URL planning; never call the system browser, even if validation regresses.
        let bare = cleanup.dir("local-browser").canonicalize().unwrap();
        git(&bare, &["init", "--bare", "--template="]);
        let local = bare.to_str().unwrap();
        git(&main, &["remote", "add", "origin", local]);
        for url in [local.to_owned(), format!("file://{local}")] {
            git(&main, &["remote", "set-url", "origin", &url]);
            for row in &rows {
                let raw = remote_url_of(&state, &row.path, None).await.unwrap();
                assert_eq!(raw, url);
                assert_eq!(
                    remote_web_url(&raw, row.head.as_deref(), None, None)
                        .unwrap_err()
                        .code,
                    "invalid"
                );
            }
        }
        assert_eq!(snapshot(), before);
        assert!(git(&bare, &["for-each-ref"]).trim().is_empty());
    }

    #[tokio::test]
    async fn remote_urls_come_from_the_origin_remote_first() {
        let state = crate::test_state();
        let dir = crate::handlers::test_support::init_repo("remote-url");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        open_repo(&state, &root).await.unwrap();

        // No remote configured yet.
        let error = remote_url_of(&state, &root, None).await.unwrap_err();
        assert_eq!(error.code, "notFound");

        crate::handlers::test_support::git(
            &dir,
            &["remote", "add", "upstream", "git@gitlab.com:group/repo.git"],
        );
        crate::handlers::test_support::git(
            &dir,
            &["remote", "add", "origin", "git@github.com:owner/repo.git"],
        );
        assert_eq!(
            remote_url_of(&state, &root, None).await.unwrap(),
            "git@github.com:owner/repo.git"
        );
        assert_eq!(
            remote_url_of(&state, &root, Some("upstream"))
                .await
                .unwrap(),
            "git@gitlab.com:group/repo.git"
        );
        assert!(remote_url_of(&state, &root, Some("nope")).await.is_err());

        // The full chain: remote URL + hash + path + line → web URL.
        let url = remote_web_url(
            &remote_url_of(&state, &root, None).await.unwrap(),
            Some("h1"),
            Some("src/lib.rs"),
            Some(3),
        )
        .unwrap();
        assert_eq!(url, "https://github.com/owner/repo/blob/h1/src/lib.rs#L3");
        crate::handlers::test_support::assert_clean(&dir);
    }
}

/// Stage 2A contract gate: every typed command and event in this worktree
/// must export to TypeScript with zero type-name conflicts and zero `bigint`s.
/// The coordinator re-registers the exact same paths in `lib.rs`'s
/// `specta_builder()` after merging Stage 2A + 2B.
#[cfg(test)]
mod stage2_contract {
    use crate::handlers;

    #[test]
    fn _check_specta_types() {
        let path = std::env::temp_dir().join(format!(
            "rebased-stage2-core-{}-{}.ts",
            std::process::id(),
            "bindings"
        ));
        let builder = tauri_specta::Builder::<tauri::Wry>::new()
            .error_handling(tauri_specta::ErrorHandlingMode::Throw)
            .dangerously_cast_bigints_to_number()
            .disable_serde_phases()
            .commands(tauri_specta::collect_commands![
                handlers::app::app_get_state,
                handlers::app::app_open_repo,
                handlers::app::app_close_repo,
                handlers::app::app_set_active_repo,
                handlers::app::app_pick_and_open_repo,
                handlers::app::app_get_console_history,
                handlers::app::app_clear_console,
                handlers::app::app_update_settings,
                handlers::app::app_open_in_editor,
                handlers::app::app_reveal_in_finder,
                handlers::app::app_open_in_terminal,
                handlers::app::app_open_remote_in_browser,
                handlers::repo::repo_list_files,
                handlers::repo::repo_read_file,
                handlers::repo::repo_read_file_bytes,
                handlers::repo::repo_write_file,
                handlers::diff::diff_get_diff,
                handlers::blame::blame_blame_file,
                handlers::blame::blame_file_content,
                handlers::branches::branches_ready,
                handlers::branches::branches_fetch,
                handlers::branches::branches_set_setting,
                handlers::branches::branches_toggle_favorite,
                handlers::branches::branches_run_top,
                handlers::branches::branches_ref_actions,
                handlers::branches::branches_run_ref,
                handlers::ops::ops_rebase,
                handlers::ops::ops_worktrees,
                handlers::ops::ops_clone,
                handlers::ops::ops_init,
            ])
            .events(tauri_specta::collect_events![
                handlers::app::AppReposEvent,
                handlers::app::AppActiveRepoEvent,
                handlers::app::AppThemeEvent,
                handlers::app::AppToastEvent,
                handlers::app::AppConsoleEvent,
                handlers::branches::BranchesStateEvent,
                handlers::branches::BranchesFetchingEvent,
            ]);

        builder
            .export(specta_typescript::Typescript::default(), &path)
            .expect("Stage 2A commands/events must export with zero type-name conflicts");
        let generated = std::fs::read_to_string(&path).expect("read generated bindings");
        let _ = std::fs::remove_file(&path);
        assert!(
            !generated.contains("bigint"),
            "bindings.ts must never contain bigint"
        );
        // Every command accessor and event type must have landed; a name
        // collision would either fail the export above or mangle one of these.
        for accessor in [
            "appGetState",
            "appOpenRepo",
            "appCloseRepo",
            "appSetActiveRepo",
            "appPickAndOpenRepo",
            "appGetConsoleHistory",
            "appClearConsole",
            "appUpdateSettings",
            "appOpenInEditor",
            "appRevealInFinder",
            "appOpenInTerminal",
            "appOpenRemoteInBrowser",
            "repoListFiles",
            "repoReadFile",
            "repoReadFileBytes",
            "repoWriteFile",
            "diffGetDiff",
            "blameBlameFile",
            "blameFileContent",
            "branchesReady",
            "branchesFetch",
            "branchesSetSetting",
            "branchesToggleFavorite",
            "branchesRunTop",
            "branchesRefActions",
            "branchesRunRef",
            "opsRebase",
            "opsWorktrees",
            "opsClone",
            "opsInit",
        ] {
            assert!(
                generated.contains(accessor),
                "missing command accessor {accessor}"
            );
        }
        for ty in [
            "AppReposEvent",
            "AppActiveRepoEvent",
            "AppThemeEvent",
            "AppToastEvent",
            "AppConsoleEvent",
            "BranchesStateEvent",
            "BranchesFetchingEvent",
        ] {
            assert!(generated.contains(ty), "missing event type {ty}");
        }
    }

    #[test]
    fn report_app_error_toasts_failures_and_skips_cancellations() {
        use super::report_app_error_with;
        use crate::rpc::RpcError;
        let mut seen = Vec::new();
        let err = report_app_error_with(
            "Open in Editor",
            Err::<(), _>(RpcError::new("invalid", "editor missing")),
            |title, e| seen.push((title.to_string(), e.message.clone())),
        )
        .unwrap_err();
        assert_eq!(err.message, "editor missing");
        assert_eq!(
            seen,
            vec![("Open in Editor".to_string(), "editor missing".to_string())]
        );

        seen.clear();
        let cancelled = report_app_error_with(
            "Refresh Repository",
            Err::<(), _>(RpcError::cancelled("stopped")),
            |title, e| seen.push((title.to_string(), e.message.clone())),
        )
        .unwrap_err();
        assert_eq!(cancelled.cancelled, Some(true));
        assert!(seen.is_empty());

        report_app_error_with("Open in Terminal", Ok(42), |title, e| {
            seen.push((title.to_string(), e.message.clone()))
        })
        .unwrap();
        assert!(seen.is_empty());
    }
}
