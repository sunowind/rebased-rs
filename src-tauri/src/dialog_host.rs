//! Backend-driven floating dialogs (IntelliJ `DialogWrapper` host side).
//!
//! The webview renders every dialog through `web/src/dialog/**`; the host
//! creates the dialog, carries its interaction state and awaits the user's
//! outcome:
//!
//! 1. [`DialogHost::open`] allocates a unique `dialogId`, registers the
//!    completion channel plus optional per-dialog method handler.
//! 2. [`show_dialog`] emits `app` / `dialog:open`
//!    `{ dialogId, kind, props }` to the main window (docs/CONTRACTS.md §2.4).
//! 3. The webview talks to the `dialog:<dialogId>` scope: `submit`
//!    (`Some(value)`), `cancel` (`None`) or one of the interactive dialog's
//!    own methods (Conflicts rows / accept / …).
//! 4. When the outcome lands, `app` / `dialog:close { dialogId }` is emitted
//!    and the awaiting handler resumes.
//!
//! Interactive dialogs register a [`DialogMethods`] closure instead of a
//! static `submit` result; it performs the operation **before** the dialog
//! resolves, so a failing operation keeps the dialog open and rejects the
//! `submit` call with the structured error (the webview shows the error
//! strip). Returning `Ok(None)` means "handled, keep the dialog open".

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

use crate::events;
use crate::rpc::RpcError;
use crate::windows::MAIN_WINDOW;

/// Typed Stage-2 counterpart of the `app` / `dialog:open` event. The generic
/// `props` stays a `serde_json::Value` (Plan B: dialog props are polymorphic).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppDialogOpenEvent {
    pub dialog_id: String,
    pub kind: String,
    pub props: Value,
}

/// Typed Stage-2 counterpart of the `app` / `dialog:close` event.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppDialogCloseEvent {
    pub dialog_id: String,
}

/// Emits a typed `tauri_specta::Event` on exactly the channel the generated
/// `events.*` binding listens to (`<E as Event>::NAME`, since the builder has
/// no plugin name). `tauri::Emitter` is used directly instead of
/// `Event::emit` so Stage 2 stays functional before the coordinator wires
/// `Builder::mount_events(app)` in `lib.rs`; both paths resolve to the same
/// channel name.
pub(crate) fn emit_typed<E>(app: &AppHandle, event: &E)
where
    E: tauri_specta::Event + Serialize,
{
    if let Err(error) = app.emit(E::NAME, event) {
        eprintln!("rpc: failed to emit typed event {}: {error}", E::NAME);
    }
}

/// Window-targeted variant of [`emit_typed`].
pub(crate) fn emit_typed_to<E>(app: &AppHandle, label: &str, event: &E)
where
    E: tauri_specta::Event + Serialize,
{
    if let Err(error) = app.emit_to(label, E::NAME, event) {
        eprintln!(
            "rpc: failed to emit typed event {} to {label}: {error}",
            E::NAME
        );
    }
}

/// Outcome of one dialog method call.
#[derive(Debug, Clone, PartialEq)]
pub enum DialogStep {
    /// Return `value` to the caller; the dialog stays open.
    Reply(Value),
    /// Resolve the dialog with `value` (submit succeeded).
    Resolve(Value),
    /// Resolve the dialog as cancelled / finished.
    ResolveCancel,
    /// Reply `null` and keep the dialog open (`submit` validation, "handled").
    KeepOpen,
}

/// Future returned by a [`DialogMethods`] handler.
pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<DialogStep, RpcError>> + Send>>;

/// Per-dialog method router: `(dialogId, method, params) -> step`.
pub type DialogMethods = Arc<dyn Fn(String, String, Value) -> HandlerFuture + Send + Sync>;

struct Pending {
    kind: String,
    methods: Option<DialogMethods>,
    tx: Option<oneshot::Sender<Option<Value>>>,
}

/// Registry of open dialogs (`AppState.dialogs`).
pub struct DialogHost {
    pending: Mutex<HashMap<String, Pending>>,
    seq: AtomicU64,
}

impl Default for DialogHost {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogHost {
    pub fn new() -> DialogHost {
        DialogHost {
            pending: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(0),
        }
    }

    /// Registers a dialog and returns its id plus the outcome receiver.
    pub fn open(
        &self,
        kind: &str,
        methods: Option<DialogMethods>,
    ) -> (String, oneshot::Receiver<Option<Value>>) {
        let id = format!(
            "dlg-{}-{}",
            std::process::id(),
            self.seq.fetch_add(1, Ordering::Relaxed)
        );
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("dialog host").insert(
            id.clone(),
            Pending {
                kind: kind.to_string(),
                methods,
                tx: Some(tx),
            },
        );
        (id, rx)
    }

    /// The dialog's method router, when it is interactive.
    pub fn methods(&self, dialog_id: &str) -> Option<DialogMethods> {
        self.pending
            .lock()
            .expect("dialog host")
            .get(dialog_id)
            .and_then(|p| p.methods.clone())
    }

    /// Delivers the outcome (`Some(value)` = submit, `None` = cancel) and
    /// removes the dialog. Returns `false` when it was already resolved.
    pub fn resolve(&self, dialog_id: &str, value: Option<Value>) -> bool {
        let pending = self
            .pending
            .lock()
            .expect("dialog host")
            .remove(dialog_id);
        match pending {
            Some(mut p) => match p.tx.take() {
                Some(tx) => {
                    let _ = tx.send(value);
                    true
                }
                None => false,
            },
            None => false,
        }
    }

    /// Forgets a dialog without delivering a value (its receiver returns
    /// `None`).
    pub fn remove(&self, dialog_id: &str) -> bool {
        self.pending
            .lock()
            .expect("dialog host")
            .remove(dialog_id)
            .is_some()
    }

    pub fn is_pending(&self, dialog_id: &str) -> bool {
        self.pending
            .lock()
            .expect("dialog host")
            .contains_key(dialog_id)
    }

    /// Kinds of the currently open dialogs (diagnostics / tests).
    pub fn pending_kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self
            .pending
            .lock()
            .expect("dialog host")
            .values()
            .map(|p| p.kind.clone())
            .collect();
        kinds.sort();
        kinds
    }

    pub fn open_count(&self) -> usize {
        self.pending.lock().expect("dialog host").len()
    }
}

/// Emits `app` / `dialog:open` for an already registered dialog (and its
/// typed Stage-2 counterpart).
pub fn emit_open(app: &AppHandle, dialog_id: &str, kind: &str, props: &Value) {
    events::emit_to_window(
        app,
        MAIN_WINDOW,
        "app",
        "dialog:open",
        json!({ "dialogId": dialog_id, "kind": kind, "props": props }),
    );
    emit_typed_to(
        app,
        MAIN_WINDOW,
        &AppDialogOpenEvent {
            dialog_id: dialog_id.to_string(),
            kind: kind.to_string(),
            props: props.clone(),
        },
    );
}

/// Emits `app` / `dialog:close` (and its typed Stage-2 counterpart).
pub fn emit_close(app: &AppHandle, dialog_id: &str) {
    events::emit_to_window(
        app,
        MAIN_WINDOW,
        "app",
        "dialog:close",
        json!({ "dialogId": dialog_id }),
    );
    emit_typed_to(
        app,
        MAIN_WINDOW,
        &AppDialogCloseEvent {
            dialog_id: dialog_id.to_string(),
        },
    );
}

/// Opens a dialog and awaits the user's outcome (`Some` = submit value,
/// `None` = cancelled / dismissed).
pub async fn show_dialog(
    app: &AppHandle,
    host: &DialogHost,
    kind: &str,
    props: Value,
    methods: Option<DialogMethods>,
) -> Result<Option<Value>, RpcError> {
    let (dialog_id, rx) = host.open(kind, methods);
    emit_open(app, &dialog_id, kind, &props);
    let outcome = rx.await.unwrap_or(None);
    // The webview's `submit`/`cancel` may have raced the removal; the
    // cleanup is idempotent.
    host.remove(&dialog_id);
    emit_close(app, &dialog_id);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn submit_and_cancel_round_trip() {
        let host = DialogHost::new();
        let (id, rx) = host.open("commit.shelve", None);
        assert!(host.is_pending(&id));
        assert_eq!(host.pending_kinds(), vec!["commit.shelve".to_string()]);
        // Submit resolves with the payload.
        assert!(host.resolve(&id, Some(json!({ "keys": ["/r\u{0}a.txt"] }))));
        assert_eq!(
            rx.await.unwrap(),
            Some(json!({ "keys": ["/r\u{0}a.txt"] }))
        );
        assert!(!host.is_pending(&id));
        // A second resolve is a no-op, not a panic.
        assert!(!host.resolve(&id, None));
    }

    #[tokio::test]
    async fn cancel_resolves_none() {
        let host = DialogHost::new();
        let (id, rx) = host.open("confirm", None);
        assert!(host.resolve(&id, None));
        assert_eq!(rx.await.unwrap(), None);
        assert_eq!(host.open_count(), 0);
    }

    #[tokio::test]
    async fn dropping_the_sender_yields_none() {
        let host = DialogHost::new();
        let (id, rx) = host.open("confirm", None);
        assert!(host.remove(&id));
        // Receiver side sees a closed channel; `show_dialog` maps it to None.
        assert_eq!(rx.await.unwrap_or(None), None);
    }

    #[tokio::test]
    async fn sub_handler_runs_before_resolving() {
        let host = Arc::new(DialogHost::new());
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = Arc::clone(&calls);
        let methods: DialogMethods = Arc::new(move |dialog_id, method, params| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().unwrap().push(format!("{dialog_id}:{method}"));
                if method == "submit" {
                    // The operation validates and resolves with the accepted value.
                    let name = params["name"].as_str().unwrap_or_default().to_string();
                    if name.is_empty() {
                        return Err(RpcError::new("invalid", "name required"));
                    }
                    return Ok(DialogStep::Resolve(json!({ "accepted": name })));
                }
                Ok(DialogStep::Reply(json!({ "rows": [] })))
            })
        });
        let (id, rx) = host.open("commit.shelve", Some(Arc::clone(&methods)));

        // A failing submit rejects and leaves the dialog open.
        let err = methods(id.clone(), "submit".into(), json!({ "name": "" })).await;
        assert!(err.is_err());
        assert!(host.is_pending(&id));

        // The successful submit resolves the dialog with the handler's value.
        let step = methods(id.clone(), "submit".into(), json!({ "name": "wip" }))
            .await
            .unwrap();
        assert_eq!(step, DialogStep::Resolve(json!({ "accepted": "wip" })));
        assert!(host.resolve(&id, Some(json!({ "accepted": "wip" }))));
        assert_eq!(rx.await.unwrap(), Some(json!({ "accepted": "wip" })));

        // Sub-methods of interactive dialogs route through the same handler.
        let sub = methods(id.clone(), "rows".into(), Value::Null).await.unwrap();
        assert_eq!(sub, DialogStep::Reply(json!({ "rows": [] })));
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [
                format!("{id}:submit"),
                format!("{id}:submit"),
                format!("{id}:rows"),
            ]
        );
    }

    #[tokio::test]
    async fn dialog_ids_are_unique_per_open() {
        let host = DialogHost::new();
        let (a, _ra) = host.open("confirm", None);
        let (b, _rb) = host.open("confirm", None);
        assert_ne!(a, b);
        assert_eq!(host.open_count(), 2);
    }
}
