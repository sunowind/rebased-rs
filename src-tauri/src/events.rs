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
//! The envelope is assembled with `serde_json` on purpose: the wire shape
//! here is asserted by the contract, not tied to a Rust DTO type (Stage 2
//! introduces typed `tauri-specta` events alongside this legacy channel).

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

/// The single backend -> frontend event channel (docs/CONTRACTS.md §2.4).
pub const RPC_EVENT_CHANNEL: &str = "rpc:evt";

/// The frozen envelope of [`RPC_EVENT_CHANNEL`] (docs/CONTRACTS.md §3).
fn envelope(scope: &str, name: &str, data: Value) -> Value {
    json!({ "scope": scope, "name": name, "data": data })
}

/// Broadcasts `{ scope, name, data }` to every open window.
pub fn emit_event(app: &AppHandle, scope: &str, name: &str, data: Value) {
    let payload = envelope(scope, name, data);
    if let Err(e) = app.emit(RPC_EVENT_CHANNEL, &payload) {
        eprintln!("rpc: failed to emit {scope}/{name}: {e}");
    }
}

/// Emits `{ scope, name, data }` only to the window with `label`
/// (instance scopes such as `log:<tabId>` / `merge:<sessionId>`).
pub fn emit_to_window(app: &AppHandle, label: &str, scope: &str, name: &str, data: Value) {
    let payload = envelope(scope, name, data);
    if let Err(e) = app.emit_to(label, RPC_EVENT_CHANNEL, &payload) {
        eprintln!("rpc: failed to emit {scope}/{name} to window {label}: {e}");
    }
}

/// Payload of an `app` / `toast` event.
fn toast_payload(id: String, title: &str, message: String) -> Value {
    json!({
        "id": id,
        "level": "error",
        "title": title,
        "message": message,
    })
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
    emit_event(
        app,
        "app",
        "toast",
        toast_payload(id.clone(), title, message.clone()),
    );
    let _ = app.emit(
        <crate::handlers::app::AppToastEvent as tauri_specta::Event>::NAME,
        &crate::handlers::app::AppToastEvent {
            toast: rebased_types::Toast {
                id,
                level: rebased_types::ToastLevel::Error,
                title: title.to_string(),
                message: Some(message),
                duration_ms: None,
            },
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_channel_is_frozen() {
        assert_eq!(RPC_EVENT_CHANNEL, "rpc:evt");
    }

    /// Both emitters assemble the same envelope; only the routing differs.
    #[test]
    fn envelopes_carry_scope_name_and_data() {
        assert_eq!(
            envelope("log:tab1", "rows", json!({ "start": 0 })),
            json!({ "scope": "log:tab1", "name": "rows", "data": { "start": 0 } })
        );
        assert_eq!(
            envelope("app", "toast", Value::Null),
            json!({ "scope": "app", "name": "toast", "data": null })
        );
    }

    #[test]
    fn error_toasts_use_the_frozen_shape() {
        let toast = toast_payload("toast-1".into(), "Push", "rejected".into());
        assert_eq!(
            toast,
            json!({
                "id": "toast-1",
                "level": "error",
                "title": "Push",
                "message": "rejected",
            })
        );
    }
}
