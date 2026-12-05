//! RPC envelope DTOs: `RpcRequest`, `RpcResponse`, structured error and
//! event payloads (Wave 1, P0-A — see docs/CONTRACTS.md §2–§4).
//!
//! Wire contract (frozen in docs/CONTRACTS.md):
//! - commands: `invoke('rpc', { scope, method, params? })`;
//! - success: the method's JSON result is returned directly;
//! - failure: the promise rejects with `{ code, message, cancelled? }`;
//! - events: `listen('rpc:evt', { scope, name, data })`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

/// Deep / light theme identifier of the IDE-like UI shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ThemeClass {
    #[serde(rename = "ij-dark")]
    IjDark,
    #[serde(rename = "ij-light")]
    IjLight,
}

/// Payload of the `app` / `theme` event and of `AppState.theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThemeData {
    pub theme_class: ThemeClass,
    pub dark: bool,
}

/// Kind of a git console line (`app` / `console` event).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ConsoleLineKind {
    #[serde(rename = "cmd")]
    Cmd,
    #[serde(rename = "out")]
    Out,
    #[serde(rename = "err")]
    Err,
    #[serde(rename = "done")]
    Done,
}

/// One git console line (see docs/CONTRACTS.md §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConsoleLineEvent {
    pub kind: ConsoleLineKind,
    pub text: String,
    /// Repository root, null for global commands.
    pub repo_root: Option<String>,
    /// Process exit code; present exactly when `kind == "done"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub exit_code: Option<i32>,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub ts: i64,
}

/// Severity of a toast (`app` / `toast` event).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ToastLevel {
    #[serde(rename = "info")]
    Info,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "error")]
    Error,
}

/// A transient toast notification (auto dismiss).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Toast {
    pub id: String,
    pub level: ToastLevel,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
    /// Auto dismiss delay; omitted = backend default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_ms: Option<u32>,
}

/// A background operation progress notification (`app` / `progress` event).
/// `id` correlates the start / update / done notifications of one operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProgressEvent {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
    /// Completion fraction in `0.0..=1.0`, omitted when indeterminate.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fraction: Option<f64>,
    /// Terminal notification of the operation.
    pub done: bool,
}

/// One open repository of the workbench (see docs/CONTRACTS.md §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoSummary {
    /// realpath-normalized repository root.
    pub root: String,
    pub name: String,
    pub active_branch: Option<String>,
    pub head_short: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub has_tracked_changes: bool,
}

/// A recently opened repository (see docs/CONTRACTS.md §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RecentRepo {
    pub root: String,
    pub name: String,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub last_opened_at: i64,
}

/// Theme preference (follows the system when `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ThemeMode {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "light")]
    Light,
    #[serde(rename = "dark")]
    Dark,
}

/// Application settings (see docs/CONTRACTS.md §4; known keys frozen in v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppSettings {
    /// Manual git executable override; null = auto detect.
    pub git_path: Option<String>,
    pub theme_mode: ThemeMode,
    pub console_line_limit: u32,
}

/// Full application state, result of `app.getState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppState {
    pub repos: Vec<RepoSummary>,
    pub recent_repos: Vec<RecentRepo>,
    pub active_repo: Option<RepoSummary>,
    pub theme: ThemeData,
    pub settings: AppSettings,
}

/// One RPC command (frontend -> backend, see docs/CONTRACTS.md §2.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RpcRequest {
    /// Namespace name or routed instance (`log:<tabId>`, `merge:<sessionId>`).
    pub scope: String,
    pub method: String,
    /// Method parameters, shape frozen by the method table.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "unknown")]
    pub params: Option<Value>,
}

/// Structured error carried by a failed RPC (docs/CONTRACTS.md §2.2):
/// the Tauri invoke promise rejects with this JSON object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RpcError {
    /// Stable machine code, lowercase dot separated (e.g. `"git.failed"`).
    pub code: String,
    pub message: String,
    /// Present only for cancellations (Esc closed dialog, cancelled progress).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cancelled: Option<bool>,
}

/// RPC result envelope. On the wire a success returns the result directly and
/// a failure rejects with [`RpcError`]; this type is the internal union used
/// by the Rust router (docs/CONTRACTS.md §5.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RpcResponse {
    /// The method's JSON result on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "unknown")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<RpcError>,
}

/// One backend event (backend -> frontend, `listen('rpc:evt')`, docs/CONTRACTS.md §2.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RpcEvent {
    /// `"app"` (broadcast) or an instance scope (`"log:<tabId>"`, `"merge:<sessionId>"`).
    pub scope: String,
    pub name: String,
    /// Event payload, shape frozen by the event table (docs/CONTRACTS.md §3).
    #[ts(type = "unknown")]
    pub data: Value,
}
