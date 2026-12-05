//! Native macOS menu bar + shortcuts (port of `ops/mainMenu.ts`) — Wave 1, P0-C.
//!
//! Frozen decisions (docs/PLAN.md §2.2 决策 D):
//! - Overlay title bar: top toolbar reserves 76px on the left for traffic
//!   lights; blank areas carry `data-tauri-drag-region`.
//! - Menu action model is shared with the Branches Popup action search.
//!
//! Menu items either trigger host actions directly (File > Open Repository
//! runs the `pickAndOpenRepo` flow) or forward to the frontend over
//! `rpc:evt` (`menu:openSettings`, `menu:toggleConsole`, `menu:closeTab`).
//! The Edit menu uses the predefined native items so webview inputs get
//! working Cmd+Z/X/C/V/A.

use serde_json::Value;
use tauri::menu::{
    AboutMetadataBuilder, Menu, MenuItem, PredefinedMenuItem, Submenu,
};
use tauri::{AppHandle, Manager};
use tauri::menu::MenuEvent;

use crate::events;
use crate::windows::MAIN_WINDOW;
use crate::{rpc, AppState};

/// Builds the standard macOS menu bar: App / File / Edit / View / Window.
/// The first submenu becomes the macOS application menu.
pub fn build(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    // ---- App menu ----
    let about = PredefinedMenuItem::about(
        app,
        Some("About Rebased"),
        Some(
            AboutMetadataBuilder::new()
                .name(Some("Rebased"))
                .version(Some(env!("CARGO_PKG_VERSION")))
                .build(),
        ),
    )?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let services = PredefinedMenuItem::services(app, None)?;
    let hide = PredefinedMenuItem::hide(app, None)?;
    let quit = PredefinedMenuItem::quit(app, None)?;
    let app_menu = Submenu::with_items(
        app,
        "Rebased",
        true,
        &[
            &about,
            &PredefinedMenuItem::separator(app)?,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &services,
            &PredefinedMenuItem::separator(app)?,
            &hide,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    // ---- File ----
    let open_repo = MenuItem::with_id(
        app,
        "openRepo",
        "Open Repository…",
        true,
        Some("CmdOrCtrl+O"),
    )?;
    let close_tab = MenuItem::with_id(app, "closeTab", "Close Tab", true, Some("CmdOrCtrl+W"))?;
    let file_menu = Submenu::with_items(app, "File", true, &[&open_repo, &close_tab])?;

    // ---- Edit (predefined items wire the webview's native shortcuts) ----
    let undo = PredefinedMenuItem::undo(app, None)?;
    let redo = PredefinedMenuItem::redo(app, None)?;
    let cut = PredefinedMenuItem::cut(app, None)?;
    let copy = PredefinedMenuItem::copy(app, None)?;
    let paste = PredefinedMenuItem::paste(app, None)?;
    let select_all = PredefinedMenuItem::select_all(app, None)?;
    let edit_menu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &undo,
            &redo,
            &PredefinedMenuItem::separator(app)?,
            &cut,
            &copy,
            &paste,
            &select_all,
        ],
    )?;

    // ---- View ----
    // No accelerator on Toggle Git Console on purpose: Cmd+Shift+C stays a
    // webview shortcut handled by the shell (a menu key equivalent would be
    // swallowed by NSMenu before reaching WKWebView).
    let toggle_console =
        MenuItem::with_id(app, "toggleConsole", "Toggle Git Console", true, None::<&str>)?;
    let reload = MenuItem::with_id(app, "reload", "Reload", true, Some("CmdOrCtrl+R"))?;
    let view_menu = Submenu::with_items(app, "View", true, &[&toggle_console, &reload])?;

    // ---- Window ----
    let minimize = PredefinedMenuItem::minimize(app, None)?;
    let zoom = PredefinedMenuItem::maximize(app, Some("Zoom"))?;
    let close_window = PredefinedMenuItem::close_window(app, None)?;
    let window_menu = Submenu::with_items(
        app,
        "Window",
        true,
        &[&minimize, &zoom, &PredefinedMenuItem::separator(app)?, &close_window],
    )?;

    Menu::with_items(
        app,
        &[&app_menu, &file_menu, &edit_menu, &view_menu, &window_menu],
    )
}

/// Dispatches native menu clicks: host actions run directly, the rest is
/// forwarded to the main window as `menu:*` events over `rpc:evt`.
pub fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        "openRepo" => spawn_open_repository(app),
        "settings" => events::emit_to_window(
            app,
            MAIN_WINDOW,
            "app",
            "menu:openSettings",
            Value::Null,
        ),
        "toggleConsole" => events::emit_to_window(
            app,
            MAIN_WINDOW,
            "app",
            "menu:toggleConsole",
            Value::Null,
        ),
        "closeTab" => {
            events::emit_to_window(app, MAIN_WINDOW, "app", "menu:closeTab", Value::Null)
        }
        "reload" => reload_main(app),
        _ => {}
    }
}

/// File > Open Repository… — runs the `app.pickAndOpenRepo` flow on the async
/// runtime (the blocking folder dialog must not run on the main thread).
fn spawn_open_repository(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        if let Err(e) = rpc::pick_and_open_repo(&app, state.inner()).await {
            // Surface host-side failures as a toast instead of a dead click.
            events::emit_error_toast(&app, "Open Repository", e.message);
        }
    });
}

/// View > Reload — reloads the main window's webview.
fn reload_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
        if let Err(e) = main.eval("window.location.reload()") {
            eprintln!("menu: failed to reload the main window: {e}");
        }
    }
}
