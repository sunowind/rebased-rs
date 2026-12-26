//! Window management: main window, standalone Diff / Blame windows and
//! standalone Merge windows with the close handshake
//! (docs/CONTRACTS.md §6, docs/PLAN.md §2.2 decision D).
//!
//! Merge-window close handshake (four steps):
//! 1. `CloseRequested` → host calls `api.prevent_close()` (tracked by
//!    [`MergeWindowRegistry::on_close_requested`]);
//! 2. host emits `merge:closeRequested { sessionId }` to that window;
//! 3. the webview invokes `rpc("merge:<winId>", "flushAndClose", MergeFinish)`;
//! 4. the host persists the progress through
//!    `ConflictsService::save_file_progress` ("Save and Close"), marks the
//!    window as being destroyed (`begin_destroy`) and calls
//!    `WebviewWindow::destroy` — the tracked flag makes the resulting
//!    `CloseRequested` pass through instead of being prevented again.
//!
//! Window labels are frozen (docs/CONTRACTS.md §5.3): `main`,
//! `merge-<winId>`, `diff-<windowId>`; the `merge:<winId>` RPC scope keys the
//! registry, so the URL query `session=<winId>` of `merge.html` and the RPC
//! scope are the same id.

use std::collections::HashMap;

use rebased_core::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow};

use crate::errors::not_found;
use crate::rpc::RpcError;

/// Label of the main workbench window (frozen in `tauri.conf.json`).
pub const MAIN_WINDOW: &str = "main";
/// KV key storing the main window's last logical bounds.
pub const MAIN_WINDOW_BOUNDS_KEY: &str = "window.main.logical_bounds";
/// Label prefix of standalone merge windows (`merge-<winId>`).
pub const MERGE_WINDOW_PREFIX: &str = "merge-";
/// Label prefix of standalone diff windows (`diff-<windowId>`).
pub const DIFF_WINDOW_PREFIX: &str = "diff-";

/// Label of the merge window with instance id `win_id`
/// (docs/CONTRACTS.md §2.3: scope `merge:<winId>`).
pub fn merge_window_label(win_id: &str) -> String {
    format!("{MERGE_WINDOW_PREFIX}{win_id}")
}

/// Label of the standalone diff window with `window_id`.
pub fn diff_window_label(window_id: &str) -> String {
    format!("{DIFF_WINDOW_PREFIX}{window_id}")
}

/// Close-handshake state of one merge window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeWindowState {
    /// The user asked to close the window; the webview was told to flush.
    pub close_requested: bool,
    /// The host is destroying the window; close requests pass through.
    pub destroying: bool,
}

impl MergeWindowState {
    pub fn new() -> MergeWindowState {
        MergeWindowState::default()
    }

    /// Handles one `CloseRequested`; returns `true` when the close must be
    /// prevented (the normal case, docs/CONTRACTS.md §6 step 1).
    pub fn on_close_requested(&mut self) -> bool {
        if self.destroying {
            return false;
        }
        self.close_requested = true;
        true
    }

    /// `flushAndClose` ran: the next close request is ours and must pass.
    pub fn begin_destroy(&mut self) {
        self.destroying = true;
    }
}

/// One live merge window (`AppState.merge_windows`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeWindowEntry {
    /// `ConflictsService` session the window belongs to.
    pub session_id: String,
    /// Absolute repository root of the merged file.
    pub root: String,
    /// Repository-relative path of the merged file.
    pub file_path: String,
    /// The `commit.conflicts` dialog this window was opened from, when any:
    /// its `rows` event is refreshed after every saved checkpoint.
    pub conflicts_dialog_id: Option<String>,
    /// The window was opened from `commit.mergeConflict` (one file, no
    /// Conflicts dialog behind it), so finishing it ends its own session.
    pub standalone_single_file: bool,
    /// Monotonic generation identifying this concrete window instance.
    pub epoch: u64,
    pub state: MergeWindowState,
}

/// Registry of the merge windows, keyed by the `merge:<winId>` instance id.
#[derive(Default)]
pub struct MergeWindowRegistry {
    entries: HashMap<String, MergeWindowEntry>,
    next_epoch: u64,
}

impl MergeWindowRegistry {
    pub fn new() -> MergeWindowRegistry {
        MergeWindowRegistry::default()
    }

    fn allocate_epoch(&mut self) -> u64 {
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.next_epoch
    }

    /// Registers (or refreshes) a window; returns `true` when it is new.
    pub fn insert(
        &mut self,
        win_id: &str,
        session_id: &str,
        root: &str,
        file_path: &str,
        conflicts_dialog_id: Option<&str>,
        standalone_single_file: bool,
    ) -> bool {
        let state = self
            .entries
            .get(win_id)
            .map(|e| e.state)
            .unwrap_or_default();
        let is_new = !self.entries.contains_key(win_id);
        let epoch = self.allocate_epoch();
        self.entries.insert(
            win_id.to_string(),
            MergeWindowEntry {
                session_id: session_id.to_string(),
                root: root.to_string(),
                file_path: file_path.to_string(),
                conflicts_dialog_id: conflicts_dialog_id.map(str::to_string),
                standalone_single_file,
                epoch,
                state: MergeWindowState {
                    destroying: false,
                    ..state
                },
            },
        );
        is_new
    }

    /// Reserves a window id/label for `(session_id, root, file_path)`.
    /// Reuses a live (non-destroying) entry for the same file and session; if
    /// the previous window is still being destroyed asynchronously, allocates a
    /// fresh `win_id` and epoch so the dying window's `Destroyed` event can
    /// neither collide with nor remove the replacement window.
    pub fn prepare_open(
        &mut self,
        base_id: &str,
        session_id: &str,
        root: &str,
        file_path: &str,
        conflicts_dialog_id: Option<&str>,
        standalone_single_file: bool,
    ) -> (String, u64, bool) {
        if let Some((existing_id, existing)) = self.entries.iter_mut().find(|(_, e)| {
            !e.state.destroying
                && e.session_id == session_id
                && e.root == root
                && e.file_path == file_path
        }) {
            existing.conflicts_dialog_id = conflicts_dialog_id.map(str::to_string);
            existing.standalone_single_file = standalone_single_file;
            return (existing_id.clone(), existing.epoch, true);
        }
        let epoch = self.allocate_epoch();
        let win_id = if !self.entries.contains_key(base_id) {
            base_id.to_string()
        } else {
            let mut candidate = format!("{base_id}-{epoch}");
            while self.entries.contains_key(&candidate) {
                let extra = self.allocate_epoch();
                candidate = format!("{base_id}-{extra}");
            }
            candidate
        };
        self.entries.insert(
            win_id.clone(),
            MergeWindowEntry {
                session_id: session_id.to_string(),
                root: root.to_string(),
                file_path: file_path.to_string(),
                conflicts_dialog_id: conflicts_dialog_id.map(str::to_string),
                standalone_single_file,
                epoch,
                state: MergeWindowState::new(),
            },
        );
        (win_id, epoch, false)
    }

    pub fn get(&self, win_id: &str) -> Option<&MergeWindowEntry> {
        self.entries.get(win_id)
    }

    /// Step 1+2 of the handshake: returns `true` when the close must be
    /// prevented (unknown windows are not prevented — nothing to flush).
    pub fn on_close_requested(&mut self, win_id: &str) -> bool {
        match self.entries.get_mut(win_id) {
            Some(entry) => entry.state.on_close_requested(),
            None => false,
        }
    }

    /// Step 4: mark the window as host-destroyed.
    pub fn begin_destroy(&mut self, win_id: &str) -> bool {
        match self.entries.get_mut(win_id) {
            Some(entry) => {
                entry.state.begin_destroy();
                true
            }
            None => false,
        }
    }

    pub fn remove(&mut self, win_id: &str) -> Option<MergeWindowEntry> {
        self.entries.remove(win_id)
    }

    /// Removes `win_id` only when its entry still belongs to `epoch`.
    pub fn remove_if_epoch(&mut self, win_id: &str, epoch: u64) -> Option<MergeWindowEntry> {
        if self.entries.get(win_id).is_some_and(|e| e.epoch == epoch) {
            self.entries.remove(win_id)
        } else {
            None
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// A standalone editor for the same file may belong to a different session.
    pub fn has_file(&self, root: &str, path: &str) -> bool {
        self.entries
            .values()
            .any(|e| e.root == root && e.file_path == path)
    }

    pub fn has_session(&self, session_id: &str) -> bool {
        self.entries.values().any(|e| e.session_id == session_id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ---------------------------------------------------------------- diff / blame

/// Parameters of a standalone diff / blame window (query string of
/// `diff.html`, see `web/src/diff/main.tsx`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffWindowRequest {
    /// `"diff"` or `"blame"`.
    pub mode: String,
    pub repo_root: String,
    pub path: String,
    pub old_path: Option<String>,
    /// Left revision (`HEAD`, `:1`, `WORKTREE`, …).
    pub before: Option<String>,
    /// Right revision.
    pub after: Option<String>,
    /// Blame revision (omitted = working tree).
    pub revision: Option<String>,
    /// Stable window id; derived from the parameters when absent so opening
    /// the same diff twice focuses the existing window.
    pub window_id: Option<String>,
}

impl DiffWindowRequest {
    pub fn diff(repo_root: &str, path: &str, before: &str, after: &str) -> DiffWindowRequest {
        DiffWindowRequest {
            mode: "diff".into(),
            repo_root: repo_root.to_string(),
            path: path.to_string(),
            before: Some(before.to_string()),
            after: Some(after.to_string()),
            ..DiffWindowRequest::default()
        }
    }

    pub fn blame(repo_root: &str, path: &str, revision: Option<&str>) -> DiffWindowRequest {
        DiffWindowRequest {
            mode: "blame".into(),
            repo_root: repo_root.to_string(),
            path: path.to_string(),
            revision: revision.map(str::to_string),
            ..DiffWindowRequest::default()
        }
    }

    /// `?mode=diff&repoRoot=…&path=…&before=…&after=…` (percent-encoded).
    pub fn query(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut push = |key: &str, value: &str| {
            parts.push(format!("{key}={}", encode_component(value)));
        };
        push(
            "mode",
            if self.mode.is_empty() {
                "diff"
            } else {
                &self.mode
            },
        );
        push("repoRoot", &self.repo_root);
        push("path", &self.path);
        if let Some(old_path) = &self.old_path {
            push("oldPath", old_path);
        }
        if let Some(before) = &self.before {
            push("before", before);
        }
        if let Some(after) = &self.after {
            push("after", after);
        }
        if let Some(revision) = &self.revision {
            push("revision", revision);
        }
        parts.join("&")
    }

    /// Stable window id of this request.
    pub fn stable_id(&self) -> String {
        match &self.window_id {
            Some(id) => id.clone(),
            None => {
                let key = format!(
                    "{}|{}|{}|{}|{}|{}",
                    self.mode,
                    self.repo_root,
                    self.path,
                    self.before.as_deref().unwrap_or_default(),
                    self.after.as_deref().unwrap_or_default(),
                    self.revision.as_deref().unwrap_or_default(),
                );
                fnv1a_hex(&key)
            }
        }
    }

    pub fn title(&self) -> String {
        let name = self
            .path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.path);
        if self.mode == "blame" {
            format!("Annotate: {name} — Rebased")
        } else {
            format!("{name} — Rebased")
        }
    }
}

/// Opens (or focuses) the standalone diff / blame window.
pub fn open_diff_window(app: &AppHandle, request: &DiffWindowRequest) -> Result<String, RpcError> {
    let window_id = request.stable_id();
    let label = diff_window_label(&window_id);
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(label);
    }
    let url = format!("diff.html?{}", request.query());
    let (native_theme, bg) = window_theme_and_bg(app);
    let window = tauri::WebviewWindowBuilder::new(app, &label, WebviewUrl::App(url.into()))
        .title(request.title())
        .inner_size(940.0, 720.0)
        .min_inner_size(600.0, 400.0)
        .theme(native_theme)
        .background_color(bg)
        .build()
        .map_err(|e| RpcError::new("window.failed", format!("cannot open the diff window: {e}")))?;
    let _ = window.set_focus();
    Ok(label)
}

// ---------------------------------------------------------------- merge

/// Instance id of the merge window of `(session, path)`: label-safe
/// (alphanumeric / `-` / `_` only).
pub fn merge_window_id(session_id: &str, file_path: &str) -> String {
    let mut base: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if base.len() > 48 {
        base.truncate(48);
    }
    format!("{base}-{}", &fnv1a_hex(file_path)[..8])
}

/// Opens (or focuses) the standalone merge window of one conflicted file.
/// The `ConflictsService` session and the file path are recorded in the
/// registry so `merge:<winId>` can resolve `getInit` / `flushAndClose`.
/// `conflicts_dialog_id` links the window to the dialog it was opened from;
/// `standalone_single_file` marks a `commit.mergeConflict` window.
pub async fn open_merge_window(
    app: &AppHandle,
    state: &crate::AppState,
    conflicts_session_id: &str,
    root: &str,
    file_path: &str,
    conflicts_dialog_id: Option<&str>,
    standalone_single_file: bool,
) -> Result<String, RpcError> {
    if let Err(error) = state
        .conflicts
        .validate_manual_merge_file(conflicts_session_id, file_path)
        .await
    {
        if standalone_single_file {
            state.conflicts.end_session(conflicts_session_id);
            crate::events::emit_error_toast(app, "Merge", error.to_string());
        }
        return Err(error.into());
    }
    let base_id = merge_window_id(conflicts_session_id, file_path);
    let (win_id, epoch, reused) = {
        let mut registry = state.merge_windows.lock().expect("merge windows");
        registry.prepare_open(
            &base_id,
            conflicts_session_id,
            root,
            file_path,
            conflicts_dialog_id,
            standalone_single_file,
        )
    };
    let label = merge_window_label(&win_id);
    if reused {
        if let Some(existing) = app.get_webview_window(&label) {
            let _ = existing.show();
            let _ = existing.set_focus();
            return Ok(win_id);
        }
    }
    let url = format!("merge.html?session={}", encode_component(&win_id));
    let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
    let (native_theme, bg) = window_theme_and_bg(app);
    let built = tauri::WebviewWindowBuilder::new(app, &label, WebviewUrl::App(url.into()))
        .title(format!("Merge: {file_name} — Rebased"))
        .inner_size(1200.0, 760.0)
        .min_inner_size(900.0, 520.0)
        .theme(native_theme)
        .background_color(bg)
        .build();
    match built {
        Ok(window) => {
            let _ = window.set_focus();
            Ok(win_id)
        }
        Err(e) => {
            state
                .merge_windows
                .lock()
                .expect("merge windows")
                .remove_if_epoch(&win_id, epoch);
            Err(RpcError::new(
                "window.failed",
                format!("cannot open the merge window: {e}"),
            ))
        }
    }
}

/// The registry entry of `win_id` (cloned so no lock is held across await).
pub fn merge_entry(state: &crate::AppState, win_id: &str) -> Result<MergeWindowEntry, RpcError> {
    state
        .merge_windows
        .lock()
        .expect("merge windows")
        .get(win_id)
        .cloned()
        .ok_or_else(|| not_found(format!("no merge window: {win_id}")))
}

/// Destroys the merge window after `flushAndClose` (handshake step 4).
/// Keeps the entry marked `destroying` until `WindowEvent::Destroyed` arrives
/// so a rapid reopen allocates a fresh window label instead of reusing the
/// dying handle. If the native window is already gone, cleans up immediately.
pub fn destroy_merge_window(app: &AppHandle, state: &crate::AppState, win_id: &str) {
    state
        .merge_windows
        .lock()
        .expect("merge windows")
        .begin_destroy(win_id);
    let cleanup_now = match app.get_webview_window(&merge_window_label(win_id)) {
        Some(window) => window.destroy().is_err(),
        None => true,
    };
    if cleanup_now {
        on_merge_window_destroyed(state, win_id);
    }
}

/// `WindowEvent::Destroyed` of a merge window: forgets the window and drops
/// the `ConflictsService` session of a standalone single-file window so it
/// cannot leak when the user closes it without finishing.
pub fn on_merge_window_destroyed(
    state: &crate::AppState,
    win_id: &str,
) -> Option<MergeWindowEntry> {
    on_merge_window_destroyed_inner(state, win_id, None)
}

/// Epoch-checked variant of [`on_merge_window_destroyed`]: ignores stale
/// destruction notifications if `win_id` has already been replaced.
#[cfg(test)]
pub fn on_merge_window_destroyed_epoch(
    state: &crate::AppState,
    win_id: &str,
    epoch: u64,
) -> Option<MergeWindowEntry> {
    on_merge_window_destroyed_inner(state, win_id, Some(epoch))
}

fn on_merge_window_destroyed_inner(
    state: &crate::AppState,
    win_id: &str,
    epoch: Option<u64>,
) -> Option<MergeWindowEntry> {
    let (entry, session_still_used) = {
        let mut registry = state.merge_windows.lock().expect("merge windows");
        let entry = match epoch {
            Some(expected) => registry.remove_if_epoch(win_id, expected)?,
            None => registry.remove(win_id)?,
        };
        let still_used = registry.has_session(&entry.session_id);
        (entry, still_used)
    };
    let dialog_open = entry
        .conflicts_dialog_id
        .as_deref()
        .is_some_and(|id| state.dialogs.is_pending(id));
    if !session_still_used && (entry.standalone_single_file || !dialog_open) {
        state.conflicts.end_session(&entry.session_id);
    }
    Some(entry)
}

/// The merge window at `window_label`, when the label is a merge window.
pub fn merge_win_id_of_label(window_label: &str) -> Option<&str> {
    window_label.strip_prefix(MERGE_WINDOW_PREFIX)
}

// ---------------------------------------------------------------- theme

/// Maps `settings.themeMode` to an optional Tauri native theme override (`None` follows system).
pub fn theme_for_mode(mode: &str) -> Option<tauri::Theme> {
    match mode {
        "light" => Some(tauri::Theme::Light),
        "dark" => Some(tauri::Theme::Dark),
        _ => None,
    }
}

/// Matching initial webview background color so newly opened windows never flash white.
pub fn background_color_for_dark(dark: bool) -> tauri::window::Color {
    // M2 surface-1 tokens (--surface-sidebar in web/src/lib/base.css), so the native window never
    // flashes a different gray than the shell's first paint.
    if dark {
        tauri::window::Color(0x23, 0x25, 0x28, 255)
    } else {
        tauri::window::Color(0xf3, 0xf4, 0xf6, 255)
    }
}

/// Resolves the `(native_theme_override, initial_background)` for newly created windows.
fn window_theme_and_bg(app: &AppHandle) -> (Option<tauri::Theme>, tauri::window::Color) {
    let settings = app
        .try_state::<crate::AppState>()
        .and_then(|s| s.store.get_settings().ok())
        .and_then(|s| serde_json::to_value(s).ok())
        .unwrap_or(Value::Null);
    let mode = settings["themeMode"].as_str().unwrap_or("auto");
    let dark = app
        .get_webview_window(MAIN_WINDOW)
        .map(|main| {
            resolve_theme_data(&main, &settings)["dark"]
                .as_bool()
                .unwrap_or(true)
        })
        .unwrap_or_else(|| theme_data_for(mode, true)["dark"].as_bool().unwrap_or(true));
    (theme_for_mode(mode), background_color_for_dark(dark))
}

/// Applies the configured native theme override and matching background color to one window.
pub fn sync_window_theme(window: &WebviewWindow, settings: &Value) {
    let mode = settings["themeMode"].as_str().unwrap_or("auto");
    let _ = window.set_theme(theme_for_mode(mode));
    let dark = resolve_theme_data(window, settings)["dark"]
        .as_bool()
        .unwrap_or(true);
    let _ = window.set_background_color(Some(background_color_for_dark(dark)));
}

/// Synchronizes native window theme and background color across all open windows.
pub fn sync_all_windows_theme(app: &AppHandle, settings: &Value) {
    for window in app.webview_windows().values() {
        sync_window_theme(window, settings);
    }
}

/// Resolves the effective theme of `window` under `settings.themeMode`
/// (docs/CONTRACTS.md §4): `auto` follows the system theme reported by the
/// window, `light` / `dark` force the fixed class. `settings` is the
/// serialized `AppSettings` object (`{ gitPath, themeMode, consoleLineLimit }`).
pub fn resolve_theme_data(window: &WebviewWindow, settings: &Value) -> Value {
    let system_dark = window
        .theme()
        .map(|theme| theme == tauri::Theme::Dark)
        // The IDE-like dark look is the default when the theme is unknown.
        .unwrap_or(true);
    let mode = settings["themeMode"].as_str().unwrap_or("auto");
    theme_data_for(mode, system_dark)
}

/// Pure core of [`resolve_theme_data`]: the `app/theme` payload
/// `{ themeClass: 'ij-dark' | 'ij-light', dark: boolean }`
/// (docs/CONTRACTS.md §3) from the theme preference and system dark flag.
pub fn theme_data_for(mode: &str, system_dark: bool) -> Value {
    let dark = match mode {
        "light" => false,
        "dark" => true,
        // `auto` (and any unexpected value) follows the system.
        _ => system_dark,
    };
    json!({
        "themeClass": if dark { "ij-dark" } else { "ij-light" },
        "dark": dark,
    })
}

// ---------------------------------------------------------------- main window bounds

/// Outer position and inner size of the main workbench window (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Validates and clamps saved window bounds against available monitor rects
/// `(x, y, width, height)` so the window never opens off-screen
/// or smaller than the configured minimum size.
pub fn clamp_bounds_to_monitors(
    bounds: WindowBounds,
    monitors: &[(i32, i32, u32, u32)],
    min_width: u32,
    min_height: u32,
) -> Option<WindowBounds> {
    if monitors.is_empty() || bounds.width == 0 || bounds.height == 0 {
        return None;
    }
    let overlaps = |m: &(i32, i32, u32, u32)| -> bool {
        let (mx, my, mw, mh) = *m;
        let mr = mx.saturating_add(mw as i32);
        let mb = my.saturating_add(mh as i32);
        let br = bounds.x.saturating_add(bounds.width as i32);
        let bb = bounds.y.saturating_add(bounds.height as i32);
        let ox = mr.min(br) - mx.max(bounds.x);
        let oy = mb.min(bb) - my.max(bounds.y);
        // The window top may sit slightly above the monitor top (a display
        // placed above the primary one, a title bar dragged past the edge):
        // the following clamp keeps it inside the chosen monitor anyway.
        ox >= 100 && oy >= 60 && bounds.y >= my.saturating_sub(40)
    };
    let target = monitors
        .iter()
        .find(|m| overlaps(m))
        .unwrap_or(&monitors[0]);
    let (mx, my, mw, mh) = *target;
    let width = bounds.width.max(min_width).min(mw.max(min_width));
    let height = bounds.height.max(min_height).min(mh.max(min_height));
    let max_x = mx.saturating_add((mw.saturating_sub(width)) as i32);
    let max_y = my.saturating_add((mh.saturating_sub(height)) as i32);
    let x = bounds.x.clamp(mx, max_x.max(mx));
    let y = bounds.y.clamp(my, max_y.max(my));
    Some(WindowBounds {
        x,
        y,
        width,
        height,
    })
}

/// Restores the main window's saved size and position when valid for the
/// current display layout.
pub fn restore_main_window_bounds(app: &AppHandle, store: &Store) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let Ok(Some(val)) = store.get_kv(MAIN_WINDOW_BOUNDS_KEY) else {
        return;
    };
    let Ok(saved) = serde_json::from_value::<WindowBounds>(val) else {
        return;
    };
    let Ok(monitors) = window.available_monitors() else {
        return;
    };
    let rects: Vec<(i32, i32, u32, u32)> = monitors
        .into_iter()
        .map(|m| {
            let scale = m.scale_factor().max(1.0);
            let p = m.position().to_logical::<f64>(scale);
            let s = m.size().to_logical::<f64>(scale);
            (
                p.x.round() as i32,
                p.y.round() as i32,
                s.width.round().max(1.0) as u32,
                s.height.round().max(1.0) as u32,
            )
        })
        .collect();
    if let Some(clamped) = clamp_bounds_to_monitors(saved, &rects, 1024, 680) {
        let _ = window.set_position(LogicalPosition::new(clamped.x as f64, clamped.y as f64));
        let _ = window.set_size(LogicalSize::new(
            clamped.width as f64,
            clamped.height as f64,
        ));
    }
}

/// Persists the main window's current logical size and outer position (skipped
/// while minimized, maximized, or fullscreen).
pub fn save_main_window_bounds(window: &tauri::Window, store: &Store) {
    if window.is_minimized().unwrap_or(false)
        || window.is_maximized().unwrap_or(false)
        || window.is_fullscreen().unwrap_or(false)
    {
        return;
    }
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.inner_size()) else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let pos = pos.to_logical::<f64>(scale);
    let size = size.to_logical::<f64>(scale);
    let width = size.width.round().max(0.0) as u32;
    let height = size.height.round().max(0.0) as u32;
    if width < 400 || height < 300 {
        return;
    }
    let bounds = WindowBounds {
        x: pos.x.round() as i32,
        y: pos.y.round() as i32,
        width,
        height,
    };
    if let Ok(val) = serde_json::to_value(bounds) {
        let _ = store.set_kv(MAIN_WINDOW_BOUNDS_KEY, val);
    }
}

// ---------------------------------------------------------------- helpers

/// Percent-encodes one query component (RFC 3986 unreserved set kept).
pub fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// FNV-1a 64-bit hash as 16 hex chars (stable window ids).
pub fn fnv1a_hex(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_follows_the_system_theme() {
        assert_eq!(
            theme_data_for("auto", true),
            json!({ "themeClass": "ij-dark", "dark": true })
        );
        assert_eq!(
            theme_data_for("auto", false),
            json!({ "themeClass": "ij-light", "dark": false })
        );
    }

    #[test]
    fn forced_modes_ignore_the_system_theme() {
        assert_eq!(
            theme_data_for("light", true),
            json!({ "themeClass": "ij-light", "dark": false })
        );
        assert_eq!(
            theme_data_for("dark", false),
            json!({ "themeClass": "ij-dark", "dark": true })
        );
    }

    #[test]
    fn clamp_bounds_keeps_visible_window_and_rescues_offscreen_window() {
        let monitors = vec![(0, 0, 2560, 1440)];
        let ok = WindowBounds {
            x: 200,
            y: 120,
            width: 1280,
            height: 800,
        };
        assert_eq!(clamp_bounds_to_monitors(ok, &monitors, 1024, 680), Some(ok));

        // Off-screen (disconnected secondary display) clamps back onto primary monitor.
        let offscreen = WindowBounds {
            x: 3200,
            y: 200,
            width: 1200,
            height: 800,
        };
        assert_eq!(
            clamp_bounds_to_monitors(offscreen, &monitors, 1024, 680),
            Some(WindowBounds {
                x: 1360,
                y: 200,
                width: 1200,
                height: 800
            })
        );

        // Undersized bounds are raised to minimum dimensions.
        let tiny = WindowBounds {
            x: -50,
            y: -20,
            width: 640,
            height: 480,
        };
        assert_eq!(
            clamp_bounds_to_monitors(tiny, &monitors, 1024, 680),
            Some(WindowBounds {
                x: 0,
                y: 0,
                width: 1024,
                height: 680
            })
        );

        assert_eq!(clamp_bounds_to_monitors(ok, &[], 1024, 680), None);
    }

    /// A display placed above the primary one must keep a window whose top
    /// sits a little above the monitor top instead of snapping it back onto
    /// the primary display.
    #[test]
    fn clamp_bounds_keeps_a_window_on_a_monitor_above_the_primary() {
        // Primary 2560x1440 at (0,0), a 1920x1080 display above it.
        let monitors = vec![(0, 0, 2560, 1440), (0, -1200, 1920, 1080)];
        let upper = WindowBounds {
            x: 100,
            y: -1220,
            width: 1600,
            height: 900,
        };
        assert_eq!(
            clamp_bounds_to_monitors(upper, &monitors, 1024, 680),
            Some(WindowBounds {
                x: 100,
                y: -1200,
                width: 1600,
                height: 900
            })
        );

        // A window well inside the upper display is untouched.
        let inside = WindowBounds {
            x: 40,
            y: -1100,
            width: 1280,
            height: 800,
        };
        assert_eq!(
            clamp_bounds_to_monitors(inside, &monitors, 1024, 680),
            Some(inside)
        );

        // Far above every monitor it still falls back onto the primary one.
        let gone = WindowBounds {
            x: 100,
            y: -4000,
            width: 1280,
            height: 800,
        };
        assert_eq!(
            clamp_bounds_to_monitors(gone, &monitors, 1024, 680),
            Some(WindowBounds {
                x: 100,
                y: 0,
                width: 1280,
                height: 800
            })
        );
    }

    #[test]
    fn theme_mode_maps_native_override_and_background() {
        assert_eq!(theme_for_mode("auto"), None);
        assert_eq!(theme_for_mode("light"), Some(tauri::Theme::Light));
        assert_eq!(theme_for_mode("dark"), Some(tauri::Theme::Dark));
        assert_eq!(
            background_color_for_dark(true),
            tauri::window::Color(0x23, 0x25, 0x28, 255)
        );
        assert_eq!(
            background_color_for_dark(false),
            tauri::window::Color(0xf3, 0xf4, 0xf6, 255)
        );
    }

    #[test]
    fn window_labels_follow_the_frozen_prefixes() {
        assert_eq!(MAIN_WINDOW, "main");
        assert_eq!(merge_window_label("s1"), "merge-s1");
        assert_eq!(diff_window_label("w2"), "diff-w2");
        assert!(merge_window_label("s1").starts_with(MERGE_WINDOW_PREFIX));
        assert!(diff_window_label("w2").starts_with(DIFF_WINDOW_PREFIX));
    }

    #[test]
    fn merge_query_round_trips_special_characters() {
        let request =
            DiffWindowRequest::diff("/Users/me/a b", "docs/Café ü.md", "HEAD", "WORKTREE");
        let query = request.query();
        assert!(query.starts_with(
            "mode=diff&repoRoot=%2FUsers%2Fme%2Fa%20b&path=docs%2FCaf%C3%A9%20%C3%BC.md"
        ));
        assert!(query.ends_with("&before=HEAD&after=WORKTREE"));
        // Blame requests carry the revision instead of a before/after pair.
        let blame = DiffWindowRequest::blame("/r", "a.rs", Some("HEAD~2"));
        assert_eq!(
            blame.query(),
            "mode=blame&repoRoot=%2Fr&path=a.rs&revision=HEAD~2"
        );
    }

    #[test]
    fn diff_window_ids_are_stable_per_request() {
        let a = DiffWindowRequest::diff("/r", "a.rs", "HEAD", "WORKTREE");
        let b = DiffWindowRequest::diff("/r", "a.rs", "HEAD", "WORKTREE");
        let c = DiffWindowRequest::diff("/r", "a.rs", "HEAD", ":0");
        assert_eq!(a.stable_id(), b.stable_id());
        assert_ne!(a.stable_id(), c.stable_id());
        assert_eq!(a.stable_id().len(), 16);
    }

    #[test]
    fn merge_window_ids_are_label_safe() {
        let id = merge_window_id("conflicts-4242-123-0", "src/a b/ü.rs");
        assert!(id.starts_with("conflicts-4242-123-0-"));
        assert!(id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        // Only the file path differentiates windows of one session.
        assert_ne!(merge_window_id("s", "a.rs"), merge_window_id("s", "b.rs"));
        assert_eq!(
            merge_win_id_of_label(&merge_window_label(&id)),
            Some(id.as_str())
        );
    }

    /// The four-step close handshake as a state machine: prevent once, emit
    /// once, then let the host-initiated destroy pass through.
    #[test]
    fn merge_window_close_handshake_state_machine() {
        let mut registry = MergeWindowRegistry::new();
        assert!(registry.insert("w1", "session-1", "/repo", "a.rs", None, false));
        assert_eq!(registry.len(), 1);
        assert_eq!(
            registry.get("w1"),
            Some(&MergeWindowEntry {
                session_id: "session-1".into(),
                root: "/repo".into(),
                file_path: "a.rs".into(),
                conflicts_dialog_id: None,
                standalone_single_file: false,
                epoch: 1,
                state: MergeWindowState::new(),
            })
        );

        // Step 1: the user's close request is prevented (host emits step 2).
        assert!(registry.on_close_requested("w1"));
        assert!(registry.get("w1").unwrap().state.close_requested);
        // A repeated request stays prevented while the flush is in flight.
        assert!(registry.on_close_requested("w1"));

        // Step 3+4: flushAndClose marks the destroy, the close then passes.
        assert!(registry.begin_destroy("w1"));
        assert!(!registry.on_close_requested("w1"));
        assert!(registry.get("w1").unwrap().state.destroying);

        // Unknown windows (already destroyed) are not prevented again.
        assert!(registry.remove("w1").is_some());
        assert!(!registry.on_close_requested("w1"));
        assert!(!registry.begin_destroy("w1"));
        assert!(registry.is_empty());
    }

    #[test]
    fn reinserting_a_window_clears_the_destroy_flag() {
        let mut registry = MergeWindowRegistry::new();
        registry.insert("w1", "s1", "/repo", "a.rs", Some("dlg-1"), false);
        registry.begin_destroy("w1");
        assert!(!registry.insert("w1", "s2", "/repo2", "b.rs", None, true));
        // A reopened window is tracked again with the new session/path.
        let entry = registry.get("w1").unwrap();
        assert_eq!(entry.session_id, "s2");
        assert_eq!(entry.conflicts_dialog_id, None);
        assert!(entry.standalone_single_file);
        assert!(!entry.state.destroying);
        assert!(registry.on_close_requested("w1"));
    }

    /// The dialog link and the standalone flag are recorded per window, so
    /// `flushAndClose` can refresh the right dialog and recycle the session.
    #[test]
    fn merge_windows_remember_their_conflicts_dialog() {
        let mut registry = MergeWindowRegistry::new();
        registry.insert("w1", "s1", "/repo", "a.rs", Some("dlg-7"), false);
        registry.insert("w2", "s1", "/repo", "b.rs", None, true);
        assert_eq!(
            registry.get("w1").unwrap().conflicts_dialog_id.as_deref(),
            Some("dlg-7")
        );
        assert!(!registry.get("w1").unwrap().standalone_single_file);
        assert!(registry.get("w2").unwrap().standalone_single_file);
        assert!(registry.get("w2").unwrap().conflicts_dialog_id.is_none());
        assert!(registry.has_session("s1"));
        assert!(!registry.has_session("s-missing"));
        assert!(registry.remove("w1").is_some());
        assert!(registry.has_session("s1"));
        assert!(registry.remove("w2").is_some());
        assert!(!registry.has_session("s1"));
    }

    #[test]
    fn merge_window_reopen_while_destroying_allocates_fresh_id_and_preserves_replacement() {
        let state = crate::test_state();
        let session = "s-race".to_string();
        let base_id = merge_window_id(&session, "conflict.rs");

        let (first_id, first_epoch, first_reused) = state
            .merge_windows
            .lock()
            .unwrap()
            .prepare_open(&base_id, &session, "/repo", "conflict.rs", None, true);
        assert_eq!(first_id, base_id);
        assert!(!first_reused);

        // Normal reopen while live reuses the existing id/epoch.
        let (again_id, again_epoch, again_reused) = state
            .merge_windows
            .lock()
            .unwrap()
            .prepare_open(&base_id, &session, "/repo", "conflict.rs", None, true);
        assert_eq!(
            (again_id, again_epoch, again_reused),
            (first_id.clone(), first_epoch, true)
        );

        // Begin asynchronous destroy: entry stays marked destroying.
        assert!(state.merge_windows.lock().unwrap().begin_destroy(&first_id));
        assert!(
            state
                .merge_windows
                .lock()
                .unwrap()
                .get(&first_id)
                .unwrap()
                .state
                .destroying
        );

        // Rapid reopen while the old window is destroying allocates a fresh id and epoch.
        let (second_id, second_epoch, second_reused) = state
            .merge_windows
            .lock()
            .unwrap()
            .prepare_open(&base_id, &session, "/repo", "conflict.rs", None, true);
        assert!(!second_reused);
        assert_ne!(second_id, first_id);
        assert_ne!(second_epoch, first_epoch);
        assert_eq!(state.merge_windows.lock().unwrap().len(), 2);

        // Old window's Destroyed event removes only the old entry, never the replacement.
        let removed_old = on_merge_window_destroyed(&state, &first_id).expect("old entry");
        assert_eq!(removed_old.epoch, first_epoch);
        let registry = state.merge_windows.lock().unwrap();
        assert!(registry.get(&first_id).is_none());
        let live = registry.get(&second_id).expect("replacement must remain");
        assert_eq!(live.epoch, second_epoch);
        assert!(!live.state.destroying);
        assert!(registry.has_session(&session));
        drop(registry);

        // Stale epoch removal on the replacement id is a no-op; matching epoch removes it.
        assert!(on_merge_window_destroyed_epoch(&state, &second_id, first_epoch).is_none());
        assert!(state
            .merge_windows
            .lock()
            .unwrap()
            .get(&second_id)
            .is_some());
        let removed_new =
            on_merge_window_destroyed_epoch(&state, &second_id, second_epoch).expect("new entry");
        assert_eq!(removed_new.epoch, second_epoch);
        assert!(state.merge_windows.lock().unwrap().is_empty());
    }
}
