//! Typed event helpers for host-initiated notifications.

use tauri::{AppHandle, Emitter};

fn build_toast(
    id: String,
    level: rebased_types::ToastLevel,
    title: &str,
    message: String,
    duration_ms: Option<u32>,
) -> crate::handlers::app::AppToastEvent {
    crate::handlers::app::AppToastEvent {
        toast: rebased_types::Toast {
            id,
            level,
            title: title.to_string(),
            message: Some(message),
            duration_ms,
        },
    }
}

fn next_toast_id() -> String {
    format!(
        "toast-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

fn emit_toast(
    app: &AppHandle,
    level: rebased_types::ToastLevel,
    title: &str,
    message: String,
    duration_ms: Option<u32>,
) {
    let event = build_toast(next_toast_id(), level, title, message, duration_ms);
    if let Err(e) = app.emit(
        <crate::handlers::app::AppToastEvent as tauri_specta::Event>::NAME,
        &event,
    ) {
        eprintln!("rpc: failed to emit toast: {e}");
    }
}

/// Emits an error toast (`AppToastEvent`) so host-side failures surface in
/// the shell's ToastHost without a dedicated command result.
pub fn emit_error_toast(app: &AppHandle, title: &str, message: String) {
    emit_toast(app, rebased_types::ToastLevel::Error, title, message, None);
}

/// Returns whether an RPC error should surface as a toast (user cancellations stay silent).
pub fn should_toast_error(error: &crate::rpc::RpcError) -> bool {
    error.cancelled != Some(true)
}

/// Emits an error toast unless the error represents a user cancellation.
pub fn emit_error_toast_if_not_cancelled(
    app: &AppHandle,
    title: &str,
    error: &crate::rpc::RpcError,
) {
    if should_toast_error(error) {
        emit_error_toast(app, title, error.message.clone());
    }
}

/// Emits an informational toast (`AppToastEvent`) with a short auto-dismiss.
pub fn emit_info_toast(app: &AppHandle, title: &str, message: String) {
    emit_toast(
        app,
        rebased_types::ToastLevel::Info,
        title,
        message,
        Some(3000),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_toasts_use_the_typed_payload() {
        let event = build_toast(
            "toast-1".into(),
            rebased_types::ToastLevel::Error,
            "Push",
            "rejected".into(),
            None,
        );
        assert_eq!(event.toast.id, "toast-1");
        assert_eq!(event.toast.level, rebased_types::ToastLevel::Error);
        assert_eq!(event.toast.title, "Push");
        assert_eq!(event.toast.message.as_deref(), Some("rejected"));
    }

    #[test]
    fn should_toast_error_skips_cancelled_errors() {
        assert!(should_toast_error(&crate::rpc::RpcError::new(
            "invalid", "boom"
        )));
        assert!(!should_toast_error(&crate::rpc::RpcError::cancelled(
            "user cancelled"
        )));
    }
}
