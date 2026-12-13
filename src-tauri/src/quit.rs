//! Native application Quit must not bypass the editor close guards.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::dialog_host::emit_typed_to;
use crate::windows::MAIN_WINDOW;

const CHECK_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct Check {
    serial: u64,
    pending: Option<(u64, Instant)>,
    notice: bool,
    approved: Option<(Windows, Instant)>,
}

impl Check {
    fn begin(&mut self) -> Option<u64> {
        if self.pending.is_some() || self.notice || self.approved.is_some() {
            return None;
        }
        self.serial = self.serial.wrapping_add(1);
        self.pending = Some((self.serial, Instant::now()));
        Some(self.serial)
    }

    fn take(&mut self, id: u64) -> bool {
        if !self.pending.is_some_and(|(pending, _)| pending == id) {
            return false;
        }
        self.pending = None;
        true
    }

    fn accept(&mut self, id: u64) -> Option<Instant> {
        let (pending, started) = self.pending?;
        if pending != id || started.elapsed() >= CHECK_TIMEOUT {
            return None;
        }
        self.take(id);
        Some(started)
    }

    fn veto_exit(&mut self, code: Option<i32>, current: Windows) -> bool {
        // Implicit last-window closure does not own or consume this explicit Quit lease.
        if code != Some(0) {
            return false;
        }
        !self
            .approved
            .take()
            .is_some_and(|(scope, started)| scope == current && started.elapsed() < CHECK_TIMEOUT)
    }
}

#[derive(Default)]
pub(crate) struct QuitGate(Mutex<Check>);

#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuitRequestedEvent {
    pub request_id: u64,
}

fn notify(app: &AppHandle, message: &str) {
    let gate = app.state::<QuitGate>();
    let mut check = gate.0.lock().expect("quit check");
    if check.notice {
        return;
    }
    check.notice = true;
    drop(check);
    let app = app.clone();
    app.dialog()
        .message(message)
        .title("Cannot Quit Rebased")
        .show(move |_| {
            app.state::<QuitGate>().0.lock().expect("quit check").notice = false;
        });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Windows {
    None,
    MainOnly,
    Extra,
}

fn current_windows(app: &AppHandle) -> Windows {
    let windows = app.webview_windows();
    match windows.len() {
        0 => Windows::None,
        1 if windows.contains_key(MAIN_WINDOW) => Windows::MainOnly,
        _ => Windows::Extra,
    }
}

pub(crate) fn request(app: &AppHandle) {
    let gate = app.state::<QuitGate>();
    let mut check = gate.0.lock().expect("quit check");
    if check.pending.is_some() || check.notice || check.approved.is_some() {
        return;
    }
    match current_windows(app) {
        Windows::None => {
            check.approved = Some((Windows::None, Instant::now()));
            drop(check);
            app.exit(0);
        }
        Windows::Extra => {
            drop(check);
            notify(
                app,
                "Save any edits and close standalone Diff or Merge windows before quitting.",
            );
        }
        Windows::MainOnly => {
            let Some(request_id) = check.begin() else {
                return;
            };
            drop(check);
            emit_typed_to(app, MAIN_WINDOW, &QuitRequestedEvent { request_id });
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(CHECK_TIMEOUT).await;
                let gate = app.state::<QuitGate>();
                let expired = gate.0.lock().expect("quit check").take(request_id);
                if expired {
                    notify(&app, "Could not verify that the editor is ready. Save any edits, then try quitting again.");
                }
            });
        }
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) fn app_quit_response(
    app: AppHandle,
    window: WebviewWindow,
    gate: State<'_, QuitGate>,
    request_id: u64,
    ready: bool,
) {
    if window.label() != MAIN_WINDOW {
        return;
    }
    let mut check = gate.0.lock().expect("quit check");
    let Some(started) = check.accept(request_id) else {
        return;
    };
    if !ready {
        drop(check);
        notify(
            &app,
            "Save or close tabs with unsaved edits before quitting.",
        );
        return;
    }
    let approved = matches!(current_windows(&app), Windows::MainOnly);
    if approved {
        check.approved = Some((Windows::MainOnly, started));
    }
    drop(check);
    if approved {
        app.exit(0);
    } else {
        notify(
            &app,
            "Save any edits and close standalone Diff or Merge windows before quitting.",
        );
    }
}

/// Tauri queues an explicit exit. Veto it if an editor window opened after approval.
pub(crate) fn on_exit_requested(app: &AppHandle, code: Option<i32>, api: &tauri::ExitRequestApi) {
    let gate = app.state::<QuitGate>();
    let veto = gate
        .0
        .lock()
        .expect("quit check")
        .veto_exit(code, current_windows(app));
    if veto {
        api.prevent_exit();
        notify(
            app,
            "The open windows changed. Save any edits, then try quitting again.",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Check, Instant, Windows, CHECK_TIMEOUT};

    #[test]
    fn quit_requests_are_one_at_a_time_and_old_responses_never_consume_the_current_request() {
        let mut check = Check::default();
        assert!(!check.take(1));
        let first = check.begin().unwrap();
        assert_eq!(check.begin(), None);
        assert!(check.take(first));
        let second = check.begin().unwrap();
        assert_ne!(first, second);
        assert!(!check.take(first));
        assert_eq!(check.begin(), None);
        check.pending = Some((second, Instant::now() - CHECK_TIMEOUT));
        assert!(check.accept(second).is_none());
        assert!(check.take(second));
        let third = check.begin().unwrap();
        assert!(check.accept(third).is_some());
        assert!(check.accept(third).is_none());
    }

    #[test]
    fn approved_exit_is_vetoed_if_a_child_opens_before_exit_dispatch() {
        let mut check = Check {
            approved: Some((Windows::MainOnly, Instant::now())),
            ..Check::default()
        };
        assert!(!check.veto_exit(None, Windows::Extra));
        assert!(check.approved.is_some());
        assert!(check.veto_exit(Some(0), Windows::Extra));
        assert!(
            check.veto_exit(Some(0), Windows::Extra),
            "an explicit successful exit needs a matching lease"
        );
        check.approved = Some((Windows::MainOnly, Instant::now()));
        assert!(!check.veto_exit(Some(0), Windows::MainOnly));
        assert!(check.approved.is_none());
        check.approved = Some((Windows::MainOnly, Instant::now() - CHECK_TIMEOUT));
        assert!(check.veto_exit(Some(0), Windows::MainOnly));
    }
}
