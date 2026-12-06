//! `app` namespace: application state, repository management, settings and
//! the Git console (docs/CONTRACTS.md §4 — all 8 Phase 0 methods).

use std::path::Path;

use rebased_core::store::SETTINGS_KV_KEY;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::errors::{invalid, parse_params, to_json};
use crate::events;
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
        "getSettings" => to_json(&state.store.get_settings()?),
        "updateSettings" => {
            let patch = params.ok_or_else(|| invalid("app.updateSettings requires params"))?;
            update_settings(app, state, patch)
        }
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
pub async fn pick_and_open_repo(
    app: &AppHandle,
    state: &AppState,
) -> Result<Value, RpcError> {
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
fn update_settings(
    app: &AppHandle,
    state: &AppState,
    patch: Value,
) -> Result<Value, RpcError> {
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
        events::emit_event(app, "app", "theme", current_theme(app, &merged));
    }
    Ok(merged)
}

/// `Partial<AppSettings>` semantics: present keys override, absent keys keep
/// the current value.
pub(crate) fn apply_settings_patch(merged: &mut Value, patch: &Value) {
    for key in ["gitPath", "themeMode", "consoleLineLimit"] {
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
            return Err(invalid("app.updateSettings gitPath must be a string or null"));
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
    Ok(())
}

/// Broadcasts `app` / `repos` (docs/CONTRACTS.md §3).
pub fn broadcast_repos(app: &AppHandle, state: &AppState) {
    let repos = to_json(&state.repos.repo_summaries()).unwrap_or(Value::Null);
    events::emit_event(app, "app", "repos", repos);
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
        let second_root = second.canonicalize().unwrap().to_string_lossy().into_owned();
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
}
