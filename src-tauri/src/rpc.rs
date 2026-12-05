//! Unified JSON-RPC transport — the single Tauri command the webview talks to.
//!
//! Frozen contract (docs/CONTRACTS.md §2):
//! - frontend invokes `invoke('rpc', { scope, method, params? })`
//! - success: JSON `result`
//! - failure: structured error `{ code, message, cancelled? }`
//! - events flow over `listen('rpc:evt', ...)` as `{ scope, name, data }`
//! - one window may mount multiple namespaces (`app.*`, `commit.*`,
//!   `branches.*`, `log.*`, `ops.*`) plus routed scopes like
//!   `log:<tabId>` / `merge:<sessionId>`
//!
//! Wave 1 (P0-C) wires this to `rebased-core` handlers; Wave 0 returns a
//! contract-stable "not yet routed" error so the frontend bridge can already
//! be built against the exact wire shape.

use serde::{Deserialize, Serialize};
use tauri::command;

/// Structured RPC error — must serialize to `{ code, message, cancelled? }`.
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
        Self { code: code.to_string(), message: message.into(), cancelled: None }
    }

    /// Cancellation constructor — wired into routing in Wave 1 (P0-C); the
    /// `cancelled` flag shape is frozen by docs/CONTRACTS.md §2.2.
    #[allow(dead_code)] // Wave 0 skeleton: handler wiring lands in Wave 1 (P0-C)
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self { code: "cancelled".to_string(), message: message.into(), cancelled: Some(true) }
    }
}

/// Unified RPC entry point. `scope` routes to a namespace handler
/// (`app`, `commit`, `branches`, `log`, `ops`, or routed instances such as
/// `log:<tabId>` / `merge:<sessionId>`); `method` selects the operation.
#[command]
pub async fn rpc(
    scope: String,
    method: String,
    params: Option<serde_json::Value>,
) -> Result<serde_json::Value, RpcError> {
    let _ = (&scope, &method, &params);
    Err(RpcError::new(
        "unimplemented",
        "Wave 0 skeleton: RPC routing lands in Wave 1 (P0-C) — see docs/CONTRACTS.md",
    ))
}
