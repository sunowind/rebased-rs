//! Event forwarding: emits backend events to the right `WebviewWindow` over
//! the unified `rpc:evt` channel — Wave 1, P0-C.
//!
//! Frozen event envelope (docs/CONTRACTS.md §3):
//! `listen('rpc:evt', (ev) => { scope: string, name: string, data: unknown })`
//!
//! - `scope: "app"` events broadcast to every window;
//! - instance scopes (`log:<tabId>`, `merge:<sessionId>`) are routed to the
//!   window owning the instance via [`emit_to_window`].
//!
//! The envelope is assembled with `serde_json` on purpose: the ts-rs DTO
//! crate (`rebased-types`) is not a direct dependency of the shell crate,
//! and the wire shape here is asserted by the contract, not by the Rust type.

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

/// The single backend -> frontend event channel (docs/CONTRACTS.md §2.4).
pub const RPC_EVENT_CHANNEL: &str = "rpc:evt";

/// Broadcasts `{ scope, name, data }` to every open window.
pub fn emit_event(app: &AppHandle, scope: &str, name: &str, data: Value) {
    let payload = json!({ "scope": scope, "name": name, "data": data });
    if let Err(e) = app.emit(RPC_EVENT_CHANNEL, &payload) {
        eprintln!("rpc: failed to emit {scope}/{name}: {e}");
    }
}

/// Emits `{ scope, name, data }` only to the window with `label`
/// (instance scopes such as `log:<tabId>` / `merge:<sessionId>`).
pub fn emit_to_window(app: &AppHandle, label: &str, scope: &str, name: &str, data: Value) {
    let payload = json!({ "scope": scope, "name": name, "data": data });
    if let Err(e) = app.emit_to(label, RPC_EVENT_CHANNEL, &payload) {
        eprintln!("rpc: failed to emit {scope}/{name} to window {label}: {e}");
    }
}

/// Emits an error toast (`app` / `toast`, docs/CONTRACTS.md §3) so host-side
/// failures surface in the shell's ToastHost without a dedicated RPC result.
pub fn emit_error_toast(app: &AppHandle, title: &str, message: String) {
    let id = format!(
        "toast-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let toast = json!({
        "id": id,
        "level": "error",
        "title": title,
        "message": message,
    });
    emit_event(app, "app", "toast", toast);
}
