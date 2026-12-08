//! Typed event helpers for host-initiated notifications.

use tauri::{AppHandle, Emitter};

fn build_error_toast(
    id: String,
    title: &str,
    message: String,
) -> crate::handlers::app::AppToastEvent {
    crate::handlers::app::AppToastEvent {
        toast: rebased_types::Toast {
            id,
            level: rebased_types::ToastLevel::Error,
            title: title.to_string(),
            message: Some(message),
            duration_ms: None,
        },
    }
}

/// Emits an error toast (`AppToastEvent`) so host-side failures surface in
/// the shell's ToastHost without a dedicated command result.
pub fn emit_error_toast(app: &AppHandle, title: &str, message: String) {
    let id = format!(
        "toast-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let event = build_error_toast(id, title, message);
    if let Err(e) = app.emit(
        <crate::handlers::app::AppToastEvent as tauri_specta::Event>::NAME,
        &event,
    ) {
        eprintln!("rpc: failed to emit error toast: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_toasts_use_the_typed_payload() {
        let event = build_error_toast("toast-1".into(), "Push", "rejected".into());
        assert_eq!(event.toast.id, "toast-1");
        assert_eq!(event.toast.level, rebased_types::ToastLevel::Error);
        assert_eq!(event.toast.title, "Push");
        assert_eq!(event.toast.message.as_deref(), Some("rejected"));
    }
}
