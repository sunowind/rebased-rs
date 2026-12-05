//! Unified JSON-RPC transport — the single Tauri command the webview talks to.
//!
//! Frozen contract (docs/CONTRACTS.md §2):
//! - frontend invokes `invoke('rpc', { scope, method, params? })`
//! - success: JSON `result`
//! - failure: structured error `{ code, message, cancelled? }`
//! - events flow over `listen('rpc:evt', ...)` as `{ scope, name, data }`
//!
//! Wave 1 (P0-C) implements the namespace router and the full `app.*` method
//! table (§4). Later waves register their namespaces by extending the
//! `match` in [`route`] — the scope syntax (`app`, `log`, `log:<tabId>`,
//! `commit`, `branches`, `ops`, `merge:<sessionId>`) is frozen since v1.
//!
//! DTOs (`RepoSummary`, `AppSettings`, `ConsoleLineEvent`, ...) flow through
//! `rebased-core`'s public API as concrete values; the shell crate does not
//! depend on `rebased-types` directly, so results cross the wire as
//! `serde_json` values whose shapes are frozen by the contract.

use std::path::Path;

use rebased_core::store::SETTINGS_KV_KEY;
use rebased_core::error::CoreError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::events;
use crate::windows;
use crate::AppState;

/// Structured RPC error — serializes to the frozen wire shape
/// `{ code, message, cancelled? }` (docs/CONTRACTS.md §2.2). `cancelled` is
/// present only for user-initiated cancellations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
}

impl RpcError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            cancelled: None,
        }
    }

    /// Cancellation constructor — `cancelled: true` marks every
    /// user-initiated cancellation (docs/CONTRACTS.md §2.2).
    #[allow(dead_code)] // wired in when later-wave handlers can cancel
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self {
            code: "cancelled".to_string(),
            message: message.into(),
            cancelled: Some(true),
        }
    }
}

impl From<CoreError> for RpcError {
    /// `CoreError` serializes to the identical wire shape
    /// (rebased-core `error.rs`, docs/CONTRACTS.md §2.2); this round-trips
    /// so the code/message mapping stays owned by one place.
    fn from(e: CoreError) -> Self {
        serde_json::from_value(serde_json::to_value(&e).unwrap_or(Value::Null))
            .unwrap_or_else(|_| RpcError::new("unknown", e.to_string()))
    }
}

/// Unified RPC entry point (the only `#[tauri::command]`, docs/CONTRACTS.md
/// §5.3). `scope` routes to a namespace handler, `method` selects the
/// operation; failures reject with the structured wire error.
#[tauri::command]
pub async fn rpc(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: String,
    method: String,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    route(&app, state.inner(), &scope, &method, params).await
}

/// Splits a scope into its namespace and routed instance id
/// (`"log:tab-1"` -> `("log", Some("tab-1"))`, `"app"` -> `("app", None)`).
pub fn split_scope(scope: &str) -> (&str, Option<&str>) {
    match scope.split_once(':') {
        Some((namespace, instance)) => (namespace, Some(instance)),
        None => (scope, None),
    }
}

/// Namespace router (docs/CONTRACTS.md §2.3). Namespaces that have not
/// reached their wave yet answer with the stable `unimplemented` error so
/// the frontend can already depend on the scope syntax.
async fn route(
    app: &AppHandle,
    state: &AppState,
    scope: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let (namespace, instance) = split_scope(scope);
    match (namespace, instance) {
        ("app", None) => app_ns(app, state, method, params).await,
        // Later-wave namespaces: scope syntax frozen, handlers land with the wave.
        ("log", None) => Err(unimplemented("log", "Wave 2 (P1)")),
        ("log", Some(_)) => Err(unimplemented("log:<tabId>", "Wave 2 (P1)")),
        ("commit", None) => Err(unimplemented("commit", "Wave 3 (P2)")),
        ("branches", None) => Err(unimplemented("branches", "Wave 3 (P2)")),
        ("ops", None) => Err(unimplemented("ops", "Wave 4 (P3)")),
        ("merge", Some(_)) => Err(unimplemented("merge:<sessionId>", "Wave 5 (P4-B)")),
        _ => Err(RpcError::new(
            "unknownScope",
            format!("unknown RPC scope {scope:?}"),
        )),
    }
}

/// The `app` namespace (docs/CONTRACTS.md §4 — all 8 Phase 0 methods).
async fn app_ns(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "getState" => get_state(app, state),
        "openRepo" => {
            let p: OpenRepoParams = parse_params(params, method)?;
            open_repo_by_path(app, state, &p.path).await
        }
        "closeRepo" => {
            let p: CloseRepoParams = parse_params(params, method)?;
            close_repo(app, state, &p.root)
        }
        "pickAndOpenRepo" => pick_and_open_repo(app, state).await,
        "getConsoleHistory" => {
            // Serialized `ConsoleLineEvent[]`, oldest line first.
            to_json(&state.executor.console_history())
        }
        "clearConsole" => {
            state.executor.clear_console();
            Ok(Value::Null)
        }
        "getSettings" => to_json(&state.store.get_settings()?),
        "updateSettings" => {
            let patch = params
                .ok_or_else(|| invalid("app.updateSettings requires params"))?;
            update_settings(app, state, patch)
        }
        _ => Err(RpcError::new(
            "unknownMethod",
            format!("unknown method app.{method}"),
        )),
    }
}

// ---------------------------------------------------------------- app.* handlers

/// `app.getState` -> the serialized `AppState` (docs/CONTRACTS.md §4).
fn get_state(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let settings = to_json(&state.store.get_settings()?)?;
    let recent_repos = to_json(&state.store.list_recent_repos()?)?;
    let repos = state.open_repos.read().expect("open repos lock").clone();
    let active_root = state.active_repo.read().expect("active repo lock").clone();
    let active_repo = repos
        .iter()
        .find(|r| r["root"].as_str() == active_root.as_deref())
        .cloned();
    Ok(json!({
        "repos": repos,
        "recentRepos": recent_repos,
        "activeRepo": active_repo,
        "theme": current_theme(app, &settings),
        "settings": settings,
    }))
}

/// Effective theme right now: resolved from the main window (system theme)
/// under the persisted `themeMode` (docs/CONTRACTS.md §3 `app/theme`).
fn current_theme(app: &AppHandle, settings: &Value) -> Value {
    app.get_webview_window(windows::MAIN_WINDOW)
        .map(|main| windows::resolve_theme_data(&main, settings))
        .unwrap_or_else(|| windows::theme_data_for(settings["themeMode"].as_str().unwrap_or("auto"), true))
}

/// Opens (or re-probes) the repository at `path`: validates it is a git
/// repository, normalizes the root via realpath, persists it in the store,
/// activates it and broadcasts the `repos` event. Shared by `app.openRepo`,
/// `app.pickAndOpenRepo` and the File > Open Repository menu item. Returns
/// the serialized `RepoSummary`.
pub(crate) async fn open_repo_by_path(
    app: &AppHandle,
    state: &AppState,
    path: &str,
) -> Result<Value, RpcError> {
    let path = path.trim();
    if path.is_empty() {
        return Err(invalid("app.openRepo requires a non-empty path"));
    }
    // Validates the path is a git repository and canonicalizes the root.
    let summary = state
        .executor
        .probe_repo_summary(Path::new(path))
        .await?;
    state.store.add_open_repo(&summary.root)?;
    let summary = to_json(&summary)?;
    {
        let mut repos = state.open_repos.write().expect("open repos lock");
        let mut active = state.active_repo.write().expect("active repo lock");
        apply_open(&mut repos, &mut active, &summary);
    }
    broadcast_repos(app, state);
    Ok(summary)
}

/// `app.closeRepo { root }` — removes the repository from store and memory;
/// the active repository falls back to the first remaining one.
fn close_repo(app: &AppHandle, state: &AppState, root: &str) -> Result<Value, RpcError> {
    let root = root.trim();
    if root.is_empty() {
        return Err(invalid("app.closeRepo requires a non-empty root"));
    }
    state.store.remove_open_repo(root)?;
    {
        let mut repos = state.open_repos.write().expect("open repos lock");
        let mut active = state.active_repo.write().expect("active repo lock");
        apply_close(&mut repos, &mut active, root);
    }
    broadcast_repos(app, state);
    Ok(Value::Null)
}

/// `app.pickAndOpenRepo` — native directory picker. User cancellation
/// returns `null` (NOT an error, docs/CONTRACTS.md §4); a picked folder
/// reuses the `openRepo` flow.
pub(crate) async fn pick_and_open_repo(
    app: &AppHandle,
    state: &AppState,
) -> Result<Value, RpcError> {
    // The blocking dialog must not run on the main thread (dialog docs);
    // spawn_blocking keeps the runtime's blocking pool explicit.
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
            open_repo_by_path(app, state, &path.to_string_lossy()).await
        }
    }
}

/// `app.updateSettings` with a partial patch — merges onto the persisted
/// settings, saves via the store, syncs the executor and broadcasts `theme`
/// when `themeMode` changed. Returns the merged `AppSettings`.
fn update_settings(
    app: &AppHandle,
    state: &AppState,
    patch: Value,
) -> Result<Value, RpcError> {
    validate_settings_patch(&patch)?;
    let current = to_json(&state.store.get_settings()?)?;
    let mut merged = current.clone();
    // `Partial<AppSettings>` semantics: present keys override, absent keys
    // keep the current value (unknown keys are ignored, like serde would).
    for key in ["gitPath", "themeMode", "consoleLineLimit"] {
        if let Some(value) = patch.get(key) {
            merged[key] = value.clone();
        }
    }
    state.store.set_kv(SETTINGS_KV_KEY, merged.clone())?;
    // Sync the live executor (git executable + console history bound).
    state
        .executor
        .set_git_path(merged["gitPath"].as_str().map(str::trim));
    state
        .executor
        .set_console_line_limit(merged["consoleLineLimit"].as_u64().unwrap_or(1000) as u32);
    if merged["themeMode"] != current["themeMode"] {
        events::emit_event(app, "app", "theme", current_theme(app, &merged));
    }
    Ok(merged)
}

/// Rejects patches that could not deserialize into `Partial<AppSettings>`
/// (unknown keys stay permissive like serde's default, as in the DTO).
fn validate_settings_patch(patch: &Value) -> Result<(), RpcError> {
    let obj = patch
        .as_object()
        .ok_or_else(|| invalid("app.updateSettings params must be a JSON object"))?;
    if let Some(mode) = obj.get("themeMode") {
        let valid = mode.as_str().is_some_and(|m| m == "auto" || m == "light" || m == "dark");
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
        let valid = limit.as_u64().is_some_and(|n| (1..=u32::MAX as u64).contains(&n));
        if !valid {
            return Err(invalid(
                "app.updateSettings consoleLineLimit must be an integer >= 1",
            ));
        }
    }
    Ok(())
}

/// Broadcasts the `app` / `repos` event (docs/CONTRACTS.md §3).
fn broadcast_repos(app: &AppHandle, state: &AppState) {
    let repos = state.open_repos.read().expect("open repos lock").clone();
    events::emit_event(app, "app", "repos", json!(repos));
}

// ---------------------------------------------------------------- params & helpers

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

/// Memory bookkeeping of `openRepo` — pure, unit-tested: refresh-or-append
/// the summary (no duplicate roots) and activate it.
fn apply_open(repos: &mut Vec<Value>, active: &mut Option<String>, summary: &Value) {
    let root = summary["root"].as_str().unwrap_or_default().to_string();
    repos.retain(|r| r["root"].as_str() != Some(&root));
    *active = Some(root);
    repos.push(summary.clone());
}

/// Memory bookkeeping of `closeRepo` — pure, unit-tested: drop the root and
/// fall back to the first remaining repository when the active one closed.
fn apply_close(repos: &mut Vec<Value>, active: &mut Option<String>, root: &str) {
    repos.retain(|r| r["root"].as_str() != Some(root));
    if active.as_deref() == Some(root) {
        *active = repos.first().and_then(|r| r["root"].as_str()).map(str::to_string);
    }
}

/// Deserializes typed params of `app.<method>`; a missing or malformed
/// payload rejects with the stable `invalid` code.
fn parse_params<T: for<'de> Deserialize<'de>>(
    params: Option<Value>,
    method: &str,
) -> Result<T, RpcError> {
    match params {
        Some(value) => serde_json::from_value(value)
            .map_err(|e| invalid(format!("invalid params for app.{method}: {e}"))),
        None => Err(invalid(format!("app.{method} requires params"))),
    }
}

/// The stable `invalid` structured error.
fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new("invalid", message)
}

/// The stable `unimplemented` structured error for later-wave namespaces.
fn unimplemented(scope: &str, wave: &str) -> RpcError {
    RpcError::new(
        "unimplemented",
        format!("namespace {scope:?} is not implemented yet (lands in {wave})"),
    )
}

/// Serializes a DTO result; cannot fail for the plain DTOs used here.
fn to_json<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::new("unknown", format!("result serialization failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(root: &str) -> Value {
        json!({
            "root": root,
            "name": root.rsplit('/').next().unwrap_or(root),
            "activeBranch": null,
            "headShort": null,
            "ahead": 0,
            "behind": 0,
            "hasTrackedChanges": false,
        })
    }

    #[test]
    fn split_scope_namespaces_and_instances() {
        // docs/CONTRACTS.md §2.3: bare namespaces and `:<instanceId>` routes.
        assert_eq!(split_scope("app"), ("app", None));
        assert_eq!(split_scope("log:tab-1"), ("log", Some("tab-1")));
        assert_eq!(split_scope("merge:s0"), ("merge", Some("s0")));
        // The instance id may itself contain colons; only the first splits.
        assert_eq!(split_scope("log:a:b"), ("log", Some("a:b")));
    }

    #[test]
    fn merge_settings_partial_patch() {
        let current = json!({
            "gitPath": "/usr/local/bin/git",
            "themeMode": "auto",
            "consoleLineLimit": 500,
        });
        // Absent keys keep the current values.
        let mut merged = current.clone();
        apply_settings_patch(&mut merged, &json!({}));
        assert_eq!(merged, current);
        // Present keys override.
        let mut merged = current.clone();
        apply_settings_patch(&mut merged, &json!({ "themeMode": "dark", "consoleLineLimit": 2000 }));
        assert_eq!(merged["themeMode"], "dark");
        assert_eq!(merged["consoleLineLimit"], 2000);
        assert_eq!(merged["gitPath"], "/usr/local/bin/git");
    }

    #[test]
    fn merge_settings_explicit_null_clears_git_path() {
        // `gitPath: null` clears the override (§4); absent key keeps it.
        let mut merged = json!({ "gitPath": "/usr/local/bin/git", "themeMode": "auto", "consoleLineLimit": 1000 });
        apply_settings_patch(&mut merged, &json!({ "gitPath": null }));
        assert_eq!(merged["gitPath"], Value::Null);

        let mut merged = json!({ "gitPath": "/usr/local/bin/git", "themeMode": "auto", "consoleLineLimit": 1000 });
        apply_settings_patch(&mut merged, &json!({ "consoleLineLimit": 42 }));
        assert_eq!(merged["gitPath"], "/usr/local/bin/git");
    }

    /// Mirrors the merge loop of `update_settings` for the unit tests.
    fn apply_settings_patch(merged: &mut Value, patch: &Value) {
        for key in ["gitPath", "themeMode", "consoleLineLimit"] {
            if let Some(value) = patch.get(key) {
                merged[key] = value.clone();
            }
        }
    }

    #[test]
    fn validate_settings_patch_accepts_and_rejects() {
        assert!(validate_settings_patch(&json!({})).is_ok());
        assert!(validate_settings_patch(&json!({
            "gitPath": null, "themeMode": "dark", "consoleLineLimit": 1
        }))
        .is_ok());
        // A non-object patch cannot be a `Partial<AppSettings>`.
        assert!(validate_settings_patch(&json!("dark")).is_err());
        assert!(validate_settings_patch(&json!({ "themeMode": "blue" })).is_err());
        assert!(validate_settings_patch(&json!({ "gitPath": 42 })).is_err());
        assert!(validate_settings_patch(&json!({ "consoleLineLimit": 0 })).is_err());
        assert!(validate_settings_patch(&json!({ "consoleLineLimit": -5 })).is_err());
    }

    #[test]
    fn apply_open_replaces_duplicate_root_and_activates() {
        let mut repos = vec![summary("/a"), summary("/b")];
        let mut active = Some("/a".to_string());
        // Re-probing an already-open root refreshes it instead of duplicating.
        apply_open(&mut repos, &mut active, &summary("/a"));
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[1]["root"], "/a");
        assert_eq!(active.as_deref(), Some("/a"));
        // A new root appends and becomes active.
        apply_open(&mut repos, &mut active, &summary("/c"));
        assert_eq!(repos.len(), 3);
        assert_eq!(active.as_deref(), Some("/c"));
    }

    #[test]
    fn apply_close_falls_back_to_first_remaining() {
        let mut repos = vec![summary("/a"), summary("/b"), summary("/c")];
        let mut active = Some("/b".to_string());
        apply_close(&mut repos, &mut active, "/b");
        assert_eq!(active.as_deref(), Some("/a"));
        assert_eq!(
            repos.iter().map(|r| r["root"].as_str().unwrap()).collect::<Vec<_>>(),
            ["/a", "/c"]
        );
        // Closing the last repository clears the active one.
        apply_close(&mut repos, &mut active, "/a");
        apply_close(&mut repos, &mut active, "/c");
        assert_eq!(active, None);
        assert!(repos.is_empty());
        // Closing an unknown root is a no-op (mirrors the store DELETE).
        let mut active = Some("/a".to_string());
        let mut repos = vec![summary("/a")];
        apply_close(&mut repos, &mut active, "/nope");
        assert_eq!(active.as_deref(), Some("/a"));
        assert_eq!(repos.len(), 1);
    }

    #[test]
    fn core_error_maps_onto_the_wire_shape() {
        // From<CoreError> must reuse rebased-core's code mapping exactly.
        let err = RpcError::from(CoreError::Cancelled("fetch cancelled by user".into()));
        assert_eq!(err.code, "cancelled");
        assert_eq!(err.cancelled, Some(true));
        let wire = serde_json::to_value(&err).unwrap();
        assert_eq!(
            wire,
            json!({ "code": "cancelled", "message": "fetch cancelled by user", "cancelled": true })
        );

        let err = RpcError::from(CoreError::Invalid("bad".into()));
        assert_eq!(err.code, "invalid");
        // `cancelled` is omitted, not null.
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({ "code": "invalid", "message": "bad" })
        );
    }

    #[test]
    fn unimplemented_error_has_the_stable_shape() {
        let err = unimplemented("log:<tabId>", "Wave 2 (P1)");
        let value = serde_json::to_value(&err).expect("serializes");
        assert_eq!(
            value,
            json!({
                "code": "unimplemented",
                "message": "namespace \"log:<tabId>\" is not implemented yet (lands in Wave 2 (P1))"
            })
        );
    }
}
