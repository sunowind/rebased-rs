//! Unified JSON-RPC transport — the single Tauri command the webview talks
//! to.
//!
//! Frozen contract (docs/CONTRACTS.md §2):
//! - frontend invokes `invoke('rpc', { scope, method, params? })`
//! - success: JSON `result`
//! - failure: structured error `{ code, message, cancelled? }`
//! - events flow over `listen('rpc:evt', ...)` as `{ scope, name, data }`
//!
//! The scope table is frozen since v1: `app`, `log`, `log:<tabId>`, `commit`,
//! `branches`, `ops`, `diff`, `blame`, `repo`, `merge:<sessionId>` and the
//! dialog instance scope `dialog:<dialogId>`. [`resolve_scope`] is the single
//! place that parses it, so the routing table and its error shape are
//! unit-tested without a live `AppHandle`.

use rebased_core::error::CoreError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, State};

use crate::errors::unknown_scope;
use crate::handlers;
use crate::AppState;

/// Structured RPC error — serializes to the frozen wire shape
/// `{ code, message, cancelled? }` (docs/CONTRACTS.md §2.2).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
// The command's error type is structurally identical to `rebased_types::RpcError`
// (the one exported via `.typ`). Inline it so tauri-specta does not see two
// named `RpcError` types. With `ErrorHandlingMode::Throw` it never appears in
// the frontend signature anyway.
#[specta(inline)]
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
    /// (rebased-core `error.rs`, docs/CONTRACTS.md §2.2).
    fn from(e: CoreError) -> Self {
        serde_json::from_value(serde_json::to_value(&e).unwrap_or(Value::Null))
            .unwrap_or_else(|_| RpcError::new("unknown", e.to_string()))
    }
}

/// One resolved route of the scope table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    App,
    Log,
    LogTab(String),
    Diff,
    Blame,
    Commit,
    Branches,
    Ops,
    Repo,
    Merge(String),
    Dialog(String),
}

/// Splits a scope into its namespace and routed instance id
/// (`"log:tab-1"` → `("log", Some("tab-1"))`, `"app"` → `("app", None)`).
pub fn split_scope(scope: &str) -> (&str, Option<&str>) {
    match scope.split_once(':') {
        Some((namespace, instance)) => (namespace, Some(instance)),
        None => (scope, None),
    }
}

/// Parses a scope into a [`Route`] (docs/CONTRACTS.md §2.3). Bare instance
/// namespaces (`log` / `merge` / `dialog`) without an id are invalid; every
/// other shape is `unknownScope`.
pub fn resolve_scope(scope: &str) -> Result<Route, RpcError> {
    let (namespace, instance) = split_scope(scope);
    match (namespace, instance) {
        ("app", None) => Ok(Route::App),
        ("log", None) => Ok(Route::Log),
        ("log", Some(id)) if !id.is_empty() => Ok(Route::LogTab(id.to_string())),
        ("diff", None) => Ok(Route::Diff),
        ("blame", None) => Ok(Route::Blame),
        ("commit", None) => Ok(Route::Commit),
        ("branches", None) => Ok(Route::Branches),
        ("ops", None) => Ok(Route::Ops),
        ("repo", None) => Ok(Route::Repo),
        ("merge", Some(id)) if !id.is_empty() => Ok(Route::Merge(id.to_string())),
        ("dialog", Some(id)) if !id.is_empty() => Ok(Route::Dialog(id.to_string())),
        _ => Err(unknown_scope(scope)),
    }
}

/// Unified RPC entry point (the only `#[tauri::command]`).
/// Registered with tauri-specta so `commands.rpc` is present in `bindings.ts`;
/// Tauri-injected `AppHandle` / `State` arguments are filtered from the
/// frontend signature by tauri's `specta` feature.
#[tauri::command]
#[specta::specta]
pub async fn rpc(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: String,
    method: String,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    route(&app, state.inner(), &scope, &method, params).await
}

/// Namespace router.
pub async fn route(
    app: &AppHandle,
    state: &AppState,
    scope: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match resolve_scope(scope)? {
        Route::App => handlers::app::dispatch(app, state, method, params).await,
        Route::Log => handlers::log::dispatch_namespace(app, state, method, params).await,
        Route::LogTab(tab_id) => {
            handlers::log::dispatch_tab(app, state, &tab_id, method, params).await
        }
        Route::Diff => handlers::diff::dispatch(app, state, method, params).await,
        Route::Blame => handlers::blame::dispatch(app, state, method, params).await,
        Route::Commit => handlers::commit::dispatch(app, state, method, params).await,
        Route::Branches => handlers::branches::dispatch(app, state, method, params).await,
        Route::Ops => handlers::ops::dispatch(app, state, method, params).await,
        Route::Repo => handlers::repo::dispatch(app, state, method, params).await,
        Route::Merge(win_id) => handlers::merge::dispatch(app, state, &win_id, method, params).await,
        Route::Dialog(dialog_id) => {
            handlers::dialog::dispatch(app, state, &dialog_id, method, params).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_scope_namespaces_and_instances() {
        assert_eq!(split_scope("app"), ("app", None));
        assert_eq!(split_scope("log:tab-1"), ("log", Some("tab-1")));
        assert_eq!(split_scope("merge:s0"), ("merge", Some("s0")));
        // The instance id may itself contain colons; only the first splits.
        assert_eq!(split_scope("log:a:b"), ("log", Some("a:b")));
    }

    #[test]
    fn every_namespace_resolves() {
        assert_eq!(resolve_scope("app").unwrap(), Route::App);
        assert_eq!(resolve_scope("log").unwrap(), Route::Log);
        assert_eq!(
            resolve_scope("log:log1").unwrap(),
            Route::LogTab("log1".into())
        );
        assert_eq!(resolve_scope("commit").unwrap(), Route::Commit);
        assert_eq!(resolve_scope("branches").unwrap(), Route::Branches);
        assert_eq!(resolve_scope("ops").unwrap(), Route::Ops);
        assert_eq!(resolve_scope("repo").unwrap(), Route::Repo);
        assert_eq!(resolve_scope("diff").unwrap(), Route::Diff);
        assert_eq!(resolve_scope("blame").unwrap(), Route::Blame);
        assert_eq!(
            resolve_scope("merge:m-1").unwrap(),
            Route::Merge("m-1".into())
        );
        assert_eq!(
            resolve_scope("dialog:dlg-1").unwrap(),
            Route::Dialog("dlg-1".into())
        );
    }

    #[test]
    fn repo_scope_routes_only_without_an_instance_id() {
        assert_eq!(resolve_scope("repo").unwrap(), Route::Repo);
        let err = resolve_scope("repo:1").unwrap_err();
        assert_eq!(err.code, "unknownScope");
        assert!(err.message.contains("unknown RPC scope"));
    }

    #[test]
    fn unknown_and_bare_instance_scopes_are_rejected() {
        for scope in [
            "",
            "nope",
            "commit:1",
            "repo:1",
            "log:",
            "merge:",
            "dialog:",
            "ops:x",
            "app:main",
        ] {
            let err = resolve_scope(scope).unwrap_err();
            assert_eq!(err.code, "unknownScope", "scope {scope:?}");
            assert!(err.message.contains("unknown RPC scope"));
        }
    }

    #[test]
    fn core_error_maps_onto_the_wire_shape() {
        let err = RpcError::from(CoreError::Cancelled("fetch cancelled by user".into()));
        assert_eq!(err.code, "cancelled");
        assert_eq!(err.cancelled, Some(true));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "code": "cancelled", "message": "fetch cancelled by user", "cancelled": true })
        );

        let err = RpcError::from(CoreError::Invalid("bad".into()));
        assert_eq!(err.code, "invalid");
        // `cancelled` is omitted, not null.
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "code": "invalid", "message": "bad" })
        );
    }

    #[test]
    fn unknown_method_errors_have_the_stable_shape() {
        let err = crate::errors::unknown_method("log", "nope");
        assert_eq!(err.code, "unknownMethod");
        assert_eq!(err.message, "unknown method log.nope");
    }
}
