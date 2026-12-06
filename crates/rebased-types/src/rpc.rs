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

/// External editor used by `app.openInEditor` (Settings ▸ External editor).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ExternalEditor {
    /// Auto-detect: VS Code › Zed › Cursor, else the system `open`.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "vscode")]
    Vscode,
    #[serde(rename = "zed")]
    Zed,
    #[serde(rename = "cursor")]
    Cursor,
    /// `custom_editor_command` template (`{path}` / `{dir}` / `{line}`).
    #[serde(rename = "custom")]
    Custom,
}

/// External terminal used by `app.openInTerminal` (Settings ▸ External terminal).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ExternalTerminal {
    /// Auto-detect: Herdr › Ghostty › iTerm2 › Terminal.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "herdr")]
    Herdr,
    #[serde(rename = "ghostty")]
    Ghostty,
    #[serde(rename = "iterm2")]
    Iterm2,
    #[serde(rename = "terminal")]
    Terminal,
    /// `custom_terminal_command` template (`{path}` / `{dir}`).
    #[serde(rename = "custom")]
    Custom,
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
    /// External editor of "Open in Editor"; missing keys of older stores default to `auto`.
    #[serde(default)]
    pub external_editor: ExternalEditor,
    /// Command template used when `external_editor` is `custom`.
    #[serde(default)]
    pub custom_editor_command: Option<String>,
    /// External terminal of "Open in Terminal".
    #[serde(default)]
    pub external_terminal: ExternalTerminal,
    /// Command template used when `external_terminal` is `custom`.
    #[serde(default)]
    pub custom_terminal_command: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            git_path: None,
            theme_mode: ThemeMode::Auto,
            console_line_limit: 1000,
            external_editor: ExternalEditor::Auto,
            custom_editor_command: None,
            external_terminal: ExternalTerminal::Auto,
            custom_terminal_command: None,
        }
    }
}

/// How the byte payload of a repository file is served to the webview
/// (`repo.readFile`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RepoFileContentKind {
    Text,
    Binary,
    TooLarge,
}

/// Result of `repo.listFiles`: repository-relative paths of the working tree
/// (tracked + untracked, ignored files excluded, `.git/` always excluded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoListFilesResult {
    /// realpath-normalized repository root.
    pub root: String,
    /// Sorted, de-duplicated repository-relative paths.
    pub files: Vec<String>,
}

/// Result of `repo.readFile` for one blob (working tree or one revision).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoReadFileResult {
    /// realpath-normalized repository root.
    pub root: String,
    /// Repository-relative path, as requested.
    pub path: String,
    pub kind: RepoFileContentKind,
    /// UTF-8 text; present exactly when `kind` is `text`.
    pub content: Option<String>,
    /// Byte size of the blob / file.
    #[ts(type = "number")]
    pub size: u64,
    /// Unix milliseconds; `None` for revision snapshots.
    #[ts(type = "number | null")]
    pub mtime_ms: Option<u64>,
    /// Detected MIME type, `None` when unknown.
    pub mime: Option<String>,
    /// True for revision snapshots, binaries, oversized files and read-only
    /// files.
    pub readonly: bool,
}

/// Result of `repo.readFileBytes` for one blob (working tree or one revision):
/// the raw bytes as standard RFC 4648 base64, for the rich media preview
/// (images, SVG, Markdown relative-path images, historical media snapshots).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoReadFileBytesResult {
    /// realpath-normalized repository root.
    pub root: String,
    /// Repository-relative path, as requested.
    pub path: String,
    /// Standard (RFC 4648) base64 payload; `None` when `too_large` is `true`.
    pub base64: Option<String>,
    /// Exact byte size of the file / blob.
    #[ts(type = "number")]
    pub size: u64,
    /// Detected MIME type from the path extension, `None` when unknown.
    pub mime: Option<String>,
    /// True when `size` exceeds the 10 MB binary limit (payload omitted).
    pub too_large: bool,
}

/// Result of `repo.writeFile` (atomic worktree write).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepoWriteFileResult {
    /// realpath-normalized repository root.
    pub root: String,
    /// Repository-relative path, as requested.
    pub path: String,
    /// New byte size on disk.
    #[ts(type = "number")]
    pub size: u64,
    /// New modification time (Unix milliseconds), for the next optimistic
    /// lock check.
    #[ts(type = "number")]
    pub mtime_ms: u64,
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
