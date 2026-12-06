//! Native macOS menu bar + shortcuts (port of `ops/mainMenu.ts`).
//!
//! Frozen decisions (docs/PLAN.md §2.2 decision D):
//! - Overlay title bar: top toolbar reserves 76px on the left for traffic
//!   lights; blank areas carry `data-tauri-drag-region`.
//! - The menu action model mirrors the Branches popup action search
//!   (`rebased_core::ops::branches`); the item ids below keep the vendor
//!   command ids of `ops/mainMenu.ts`.
//!
//! Menu items either run host actions directly (Open Repository, Fetch,
//! Update Project, Resolve Conflicts, Interactive Rebase) or forward to the
//! shell over `rpc:evt` (`menu:openSettings`, `menu:openCommandPalette`,
//! `menu:toggleConsole`, `menu:closeTab`, `menu:commit`, `menu:push`,
//! `menu:branches`).
//! The Edit menu uses the predefined native items so webview inputs get
//! working Cmd+Z/X/C/V/A.

use serde_json::Value;
use tauri::menu::{AboutMetadataBuilder, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Manager};

use crate::events;
use crate::handlers;
use crate::windows::MAIN_WINDOW;
use crate::AppState;

/// Builds the standard macOS menu bar: App / File / Edit / View / Git / Window.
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
    let command_palette = MenuItem::with_id(
        app,
        "commandPalette",
        "Command Palette…",
        true,
        Some("CmdOrCtrl+Shift+P"),
    )?;
    let toggle_console =
        MenuItem::with_id(app, "toggleConsole", "Toggle Git Console", true, None::<&str>)?;
    let reload = MenuItem::with_id(app, "reload", "Reload", true, Some("CmdOrCtrl+R"))?;
    let view_menu = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &command_palette,
            &PredefinedMenuItem::separator(app)?,
            &toggle_console,
            &reload,
        ],
    )?;

    // ---- Git ----
    let update_project = MenuItem::with_id(
        app,
        "gitUpdateProject",
        "Update Project…",
        true,
        Some("CmdOrCtrl+T"),
    )?;
    let commit = MenuItem::with_id(app, "gitCommit", "Commit…", true, Some("CmdOrCtrl+K"))?;
    let push = MenuItem::with_id(
        app,
        "gitPush",
        "Push…",
        true,
        Some("CmdOrCtrl+Shift+K"),
    )?;
    let fetch = MenuItem::with_id(app, "gitFetch", "Fetch", true, None::<&str>)?;
    let pull = MenuItem::with_id(app, "gitPull", "Pull…", true, None::<&str>)?;
    let merge = MenuItem::with_id(app, "gitMerge", "Merge…", true, None::<&str>)?;
    let rebase = MenuItem::with_id(app, "gitRebase", "Rebase…", true, None::<&str>)?;
    let checkout_revision = MenuItem::with_id(
        app,
        "gitCheckoutRevision",
        "Checkout Tag or Revision…",
        true,
        None::<&str>,
    )?;
    let reset_head = MenuItem::with_id(app, "gitResetHead", "Reset HEAD…", true, None::<&str>)?;
    let manage_remotes =
        MenuItem::with_id(app, "gitManageRemotes", "Manage Remotes…", true, None::<&str>)?;
    // ⌃V (Ctrl+V) is the IntelliJ branches chord; ⌘V stays paste.
    let branches = MenuItem::with_id(app, "gitBranches", "Branches…", true, Some("Ctrl+V"))?;
    let resolve_conflicts = MenuItem::with_id(
        app,
        "gitResolveConflicts",
        "Resolve Conflicts…",
        true,
        None::<&str>,
    )?;
    let interactive_rebase = MenuItem::with_id(
        app,
        "gitInteractiveRebase",
        "Interactive Rebase…",
        true,
        None::<&str>,
    )?;
    let git_menu = Submenu::with_items(
        app,
        "Git",
        true,
        &[
            &update_project,
            &commit,
            &push,
            &pull,
            &fetch,
            &PredefinedMenuItem::separator(app)?,
            &merge,
            &rebase,
            &PredefinedMenuItem::separator(app)?,
            &branches,
            &checkout_revision,
            &reset_head,
            &manage_remotes,
            &resolve_conflicts,
            &PredefinedMenuItem::separator(app)?,
            &interactive_rebase,
        ],
    )?;

    // ---- Window ----
    let minimize = PredefinedMenuItem::minimize(app, None)?;
    let zoom = PredefinedMenuItem::maximize(app, Some("Zoom"))?;
    let close_window = PredefinedMenuItem::close_window(app, None)?;
    let window_menu = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &minimize,
            &zoom,
            &PredefinedMenuItem::separator(app)?,
            &close_window,
        ],
    )?;

    Menu::with_items(
        app,
        &[
            &app_menu,
            &file_menu,
            &edit_menu,
            &view_menu,
            &git_menu,
            &window_menu,
        ],
    )
}

/// Dispatches native menu clicks: host actions run directly, the rest is
/// forwarded to the main window as `menu:*` events over `rpc:evt`.
pub fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        "openRepo" => spawn_open_repository(app),
        "settings" => emit_menu(app, "menu:openSettings"),
        "commandPalette" => emit_menu(app, "menu:openCommandPalette"),
        "toggleConsole" => emit_menu(app, "menu:toggleConsole"),
        "closeTab" => emit_menu(app, "menu:closeTab"),
        "reload" => reload_main(app),
        // Git menu: the shell owns the Commit panel / Push dialog / Branches
        // popup and already implements their shortcuts; the menu re-dispatches
        // the same key event so both paths share one implementation.
        "gitCommit" => forward_shortcut(app, "k", false, false),
        "gitPush" => forward_shortcut(app, "k", true, false),
        "gitBranches" => forward_shortcut(app, "v", false, true),
        "gitFetch" => spawn_fetch(app),
        "gitUpdateProject" => spawn_git_dialog(app, GitDialog::Update),
        "gitPull" => spawn_git_dialog(app, GitDialog::Pull),
        "gitMerge" => spawn_git_dialog(app, GitDialog::Merge),
        "gitRebase" => spawn_git_dialog(app, GitDialog::Rebase),
        "gitCheckoutRevision" => spawn_git_dialog(app, GitDialog::CheckoutRevision),
        "gitResetHead" => spawn_git_dialog(app, GitDialog::ResetHead),
        "gitManageRemotes" => spawn_git_dialog(app, GitDialog::Remotes),
        "gitResolveConflicts" => spawn_resolve_conflicts(app),
        "gitInteractiveRebase" => spawn_interactive_rebase(app),
        _ => {}
    }
}

fn emit_menu(app: &AppHandle, name: &str) {
    events::emit_to_window(app, MAIN_WINDOW, "app", name, Value::Null);
}

/// File > Open Repository… — the `app.pickAndOpenRepo` flow (the blocking
/// folder dialog must not run on the main thread).
fn spawn_open_repository(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        match handlers::app::pick_and_open_repo(&app, state.inner()).await {
            Ok(Value::Null) => {} // cancelled
            Ok(_) => handlers::app::broadcast_repos(&app, &state),
            Err(e) => events::emit_error_toast(&app, "Open Repository", e.message),
        }
    });
}

/// Git menu entries that open one of the host-driven `ops.*` dialogs.
#[derive(Clone, Copy)]
enum GitDialog {
    Update,
    Pull,
    Merge,
    Rebase,
    CheckoutRevision,
    ResetHead,
    Remotes,
}

impl GitDialog {
    fn title(self) -> &'static str {
        match self {
            GitDialog::Update => "Update Project",
            GitDialog::Pull => "Pull",
            GitDialog::Merge => "Merge",
            GitDialog::Rebase => "Rebase",
            GitDialog::CheckoutRevision => "Checkout Tag or Revision",
            GitDialog::ResetHead => "Reset HEAD",
            GitDialog::Remotes => "Manage Remotes",
        }
    }
}

/// Opens a `Git` menu dialog on the active repository; the dialog itself
/// runs the `rebased-core::ops` operation on `submit`.
fn spawn_git_dialog(app: &AppHandle, dialog: GitDialog) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Some(root) = state.active_root() else {
            events::emit_error_toast(&app, dialog.title(), "No repository is open".into());
            return;
        };
        let result = match dialog {
            GitDialog::Update => {
                handlers::ops::open_update_project_dialog(&app, &state, &root).await
            }
            GitDialog::Pull => handlers::ops::open_pull_dialog(&app, &state, &root).await,
            GitDialog::Merge => {
                handlers::ops::open_merge_dialog(&app, &state, &root, None).await
            }
            GitDialog::Rebase => handlers::ops::open_rebase_dialog(&app, &state, &root).await,
            GitDialog::CheckoutRevision => {
                handlers::ops::open_checkout_revision_dialog(&app, &state, &root).await
            }
            GitDialog::ResetHead => {
                handlers::ops::open_reset_dialog(&app, &state, &root, Vec::new(), None, true).await
            }
            GitDialog::Remotes => handlers::ops::open_remotes_dialog(&app, &state, &root).await,
        };
        if let Err(e) = result {
            events::emit_error_toast(&app, dialog.title(), e.message);
        }
        handlers::app::broadcast_repos(&app, &state);
    });
}

/// Git > Fetch — fetches every open repository.
fn spawn_fetch(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        for repo in state.repos.repositories() {
            if let Err(e) = rebased_core::ops::remote::fetch(
                &state.executor,
                repo.root(),
                &rebased_core::ops::remote::FetchRemote::All,
                false,
                &rebased_core::ops::engine::RunOptions::default(),
            )
            .await
            {
                events::emit_error_toast(&app, "Fetch", e.to_string());
            }
        }
        handlers::app::broadcast_repos(&app, &state);
    });
}

/// Git > Resolve Conflicts — starts the iterative Conflicts dialog.
fn spawn_resolve_conflicts(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        match handlers::dialog::start_conflicts_for_open_repos(&app, &state).await {
            Ok(0) => events::emit_error_toast(
                &app,
                "Resolve Conflicts",
                "There are no conflicts to resolve".into(),
            ),
            Ok(_) => {}
            Err(e) => events::emit_error_toast(&app, "Resolve Conflicts", e.message),
        }
    });
}

/// Git > Interactive Rebase — loads the commits of HEAD and opens the dialog
/// (the same flow as the log context menu).
fn spawn_interactive_rebase(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Some(root) = state.active_root() else {
            events::emit_error_toast(
                &app,
                "Interactive Rebase",
                "No repository is open".into(),
            );
            return;
        };
        if let Err(e) = handlers::log::open_interactive_rebase_dialog(&app, &state, &root, None).await
        {
            events::emit_error_toast(&app, "Interactive Rebase", e.message);
        }
    });
}

/// Re-dispatches a shell shortcut (`CmdOrCtrl`/`Shift`/`Ctrl` + key) into the
/// main webview: the Git menu accelerators and the shell's global key handler
/// then run the exact same action instead of duplicating the UI logic in the
/// host. `ctrl` is the literal Control key (the branches chord `⌃V`).
fn forward_shortcut(app: &AppHandle, key: &str, shift: bool, ctrl: bool) {
    let Some(main) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let meta = !ctrl && cfg!(target_os = "macos");
    let ctrl_flag = ctrl || !cfg!(target_os = "macos");
    let script = format!(
        "window.dispatchEvent(new KeyboardEvent('keydown', {{ key: {key:?}, metaKey: {meta}, shiftKey: {shift}, ctrlKey: {ctrl_flag}, bubbles: true }}))"
    );
    if let Err(e) = main.eval(&script) {
        eprintln!("menu: cannot forward the {key:?} shortcut: {e}");
    }
}

/// View > Reload — reloads the main window's webview.
fn reload_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
        if let Err(e) = main.eval("window.location.reload()") {
            eprintln!("menu: failed to reload the main window: {e}");
        }
    }
}
