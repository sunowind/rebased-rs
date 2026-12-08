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
//!
//! The item table ([`MENU_ITEMS`]) and the click routing table
//! ([`MENU_ROUTES`]) are plain data so the ids, labels, accelerators and the
//! `on_menu_event` branches are testable without a native `AppHandle`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::menu::{AboutMetadataBuilder, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Manager};

use crate::dialog_host::emit_typed_to;
use crate::events;
use crate::handlers;
use crate::windows::MAIN_WINDOW;
use crate::AppState;

/// Typed Stage-2 counterpart of the `menu:*` events forwarded by
/// [`emit_menu`] (`menu:openSettings`, `menu:openCommandPalette`,
/// `menu:toggleConsole`, `menu:closeTab`).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppMenuEvent {
    pub name: String,
}

/// Typed Stage-2 counterpart of the shell shortcut re-dispatched by
/// [`forward_shortcut`]. Mirrors the exact `KeyboardEvent` fields of the
/// injected script: `key`, `metaKey`, `shiftKey`, `ctrlKey`.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct AppShortcutEvent {
    pub key: String,
    pub meta: bool,
    pub shift: bool,
    pub ctrl: bool,
}

/// One [`MenuItem`] of the menu bar (`MenuItem::with_id`, the predefined
/// native items of the Edit / Window menus are not part of the table).
#[derive(Debug, Clone, Copy)]
pub(crate) struct MenuItemSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Tauri accelerator notation (`CmdOrCtrl+Shift+P`, the literal `Ctrl+V`
    /// branching chord).
    pub accelerator: Option<&'static str>,
}

/// Every id-carrying menu item: the single source of the ids, labels and
/// accelerators of the menu bar.
pub(crate) const MENU_ITEMS: &[MenuItemSpec] = &[
    MenuItemSpec {
        id: "settings",
        label: "Settings…",
        accelerator: Some("CmdOrCtrl+,"),
    },
    MenuItemSpec {
        id: "openRepo",
        label: "Open Repository…",
        accelerator: Some("CmdOrCtrl+O"),
    },
    MenuItemSpec {
        id: "closeTab",
        label: "Close Tab",
        accelerator: Some("CmdOrCtrl+W"),
    },
    MenuItemSpec {
        id: "commandPalette",
        label: "Command Palette…",
        accelerator: Some("CmdOrCtrl+Shift+P"),
    },
    MenuItemSpec {
        id: "toggleConsole",
        label: "Toggle Git Console",
        accelerator: None,
    },
    MenuItemSpec {
        id: "reload",
        label: "Reload",
        accelerator: Some("CmdOrCtrl+R"),
    },
    MenuItemSpec {
        id: "gitUpdateProject",
        label: "Update Project…",
        accelerator: Some("CmdOrCtrl+T"),
    },
    MenuItemSpec {
        id: "gitCommit",
        label: "Commit…",
        accelerator: Some("CmdOrCtrl+K"),
    },
    MenuItemSpec {
        id: "gitPush",
        label: "Push…",
        accelerator: Some("CmdOrCtrl+Shift+K"),
    },
    MenuItemSpec {
        id: "gitFetch",
        label: "Fetch",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitPull",
        label: "Pull…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitMerge",
        label: "Merge…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitRebase",
        label: "Rebase…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitCheckoutRevision",
        label: "Checkout Tag or Revision…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitResetHead",
        label: "Reset HEAD…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitManageRemotes",
        label: "Manage Remotes…",
        accelerator: None,
    },
    // ⌃V (Ctrl+V) is the IntelliJ branches chord; ⌘V stays paste.
    MenuItemSpec {
        id: "gitBranches",
        label: "Branches…",
        accelerator: Some("Ctrl+V"),
    },
    MenuItemSpec {
        id: "gitResolveConflicts",
        label: "Resolve Conflicts…",
        accelerator: None,
    },
    MenuItemSpec {
        id: "gitInteractiveRebase",
        label: "Interactive Rebase…",
        accelerator: None,
    },
];

/// Builds one menu item from [`MENU_ITEMS`]; the id must be declared there.
fn menu_item(app: &AppHandle, id: &str) -> tauri::Result<MenuItem<tauri::Wry>> {
    let spec = MENU_ITEMS
        .iter()
        .find(|spec| spec.id == id)
        .unwrap_or_else(|| panic!("menu item {id:?} is missing from MENU_ITEMS"));
    MenuItem::with_id(app, spec.id, spec.label, true, spec.accelerator)
}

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
    let settings = menu_item(app, "settings")?;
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
    let open_repo = menu_item(app, "openRepo")?;
    let close_tab = menu_item(app, "closeTab")?;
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
    let command_palette = menu_item(app, "commandPalette")?;
    let toggle_console = menu_item(app, "toggleConsole")?;
    let reload = menu_item(app, "reload")?;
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
    let update_project = menu_item(app, "gitUpdateProject")?;
    let commit = menu_item(app, "gitCommit")?;
    let push = menu_item(app, "gitPush")?;
    let fetch = menu_item(app, "gitFetch")?;
    let pull = menu_item(app, "gitPull")?;
    let merge = menu_item(app, "gitMerge")?;
    let rebase = menu_item(app, "gitRebase")?;
    let checkout_revision = menu_item(app, "gitCheckoutRevision")?;
    let reset_head = menu_item(app, "gitResetHead")?;
    let manage_remotes = menu_item(app, "gitManageRemotes")?;
    let branches = menu_item(app, "gitBranches")?;
    let resolve_conflicts = menu_item(app, "gitResolveConflicts")?;
    let interactive_rebase = menu_item(app, "gitInteractiveRebase")?;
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

/// What a native menu click does (see [`on_menu_event`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuRoute {
    /// `File > Open Repository…`: the `app.pickAndOpenRepo` flow.
    OpenRepository,
    /// Reloads the main webview.
    Reload,
    /// `Git > Fetch`: every open repository.
    Fetch,
    /// Opens one of the host-driven `ops.*` dialogs.
    Dialog(GitDialog),
    /// `Git > Resolve Conflicts`.
    ResolveConflicts,
    /// `Git > Interactive Rebase`.
    InteractiveRebase,
    /// Forwards a `menu:*` event to the main window.
    Emit(&'static str),
    /// Re-dispatches a shell shortcut into the main webview.
    Shortcut {
        key: &'static str,
        shift: bool,
        ctrl: bool,
    },
}

/// The click routing table: every id of [`MENU_ITEMS`] has exactly one entry.
pub(crate) const MENU_ROUTES: &[(&str, MenuRoute)] = &[
    ("openRepo", MenuRoute::OpenRepository),
    ("settings", MenuRoute::Emit("menu:openSettings")),
    ("commandPalette", MenuRoute::Emit("menu:openCommandPalette")),
    ("toggleConsole", MenuRoute::Emit("menu:toggleConsole")),
    ("closeTab", MenuRoute::Emit("menu:closeTab")),
    ("reload", MenuRoute::Reload),
    // Git menu: the shell owns the Commit panel / Push dialog / Branches popup
    // and already implements their shortcuts; the menu re-dispatches the same
    // key event so both paths share one implementation.
    (
        "gitCommit",
        MenuRoute::Shortcut {
            key: "k",
            shift: false,
            ctrl: false,
        },
    ),
    (
        "gitPush",
        MenuRoute::Shortcut {
            key: "k",
            shift: true,
            ctrl: false,
        },
    ),
    (
        "gitBranches",
        MenuRoute::Shortcut {
            key: "v",
            shift: false,
            ctrl: true,
        },
    ),
    ("gitFetch", MenuRoute::Fetch),
    ("gitUpdateProject", MenuRoute::Dialog(GitDialog::Update)),
    ("gitPull", MenuRoute::Dialog(GitDialog::Pull)),
    ("gitMerge", MenuRoute::Dialog(GitDialog::Merge)),
    ("gitRebase", MenuRoute::Dialog(GitDialog::Rebase)),
    (
        "gitCheckoutRevision",
        MenuRoute::Dialog(GitDialog::CheckoutRevision),
    ),
    ("gitResetHead", MenuRoute::Dialog(GitDialog::ResetHead)),
    ("gitManageRemotes", MenuRoute::Dialog(GitDialog::Remotes)),
    ("gitResolveConflicts", MenuRoute::ResolveConflicts),
    ("gitInteractiveRebase", MenuRoute::InteractiveRebase),
];

/// Route of a menu id (`None`: a predefined native item or an unknown id).
pub(crate) fn menu_route(id: &str) -> Option<MenuRoute> {
    MENU_ROUTES
        .iter()
        .find(|(candidate, _)| *candidate == id)
        .map(|(_, route)| *route)
}

/// Dispatches native menu clicks: host actions run directly, the rest is
/// forwarded to the main window as `menu:*` events over `rpc:evt`.
pub fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match menu_route(event.id().as_ref()) {
        Some(MenuRoute::OpenRepository) => spawn_open_repository(app),
        Some(MenuRoute::Emit(name)) => emit_menu(app, name),
        Some(MenuRoute::Reload) => reload_main(app),
        Some(MenuRoute::Shortcut { key, shift, ctrl }) => forward_shortcut(app, key, shift, ctrl),
        Some(MenuRoute::Fetch) => spawn_fetch(app),
        Some(MenuRoute::Dialog(dialog)) => spawn_git_dialog(app, dialog),
        Some(MenuRoute::ResolveConflicts) => spawn_resolve_conflicts(app),
        Some(MenuRoute::InteractiveRebase) => spawn_interactive_rebase(app),
        None => {}
    }
}

fn emit_menu(app: &AppHandle, name: &str) {
    events::emit_to_window(app, MAIN_WINDOW, "app", name, Value::Null);
    emit_typed_to(
        app,
        MAIN_WINDOW,
        &AppMenuEvent {
            name: name.to_string(),
        },
    );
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitDialog {
    Update,
    Pull,
    Merge,
    Rebase,
    CheckoutRevision,
    ResetHead,
    Remotes,
}

impl GitDialog {
    pub(crate) fn title(self) -> &'static str {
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
    emit_typed_to(
        app,
        MAIN_WINDOW,
        &AppShortcutEvent {
            key: key.to_string(),
            meta,
            shift,
            ctrl: ctrl_flag,
        },
    );
}

/// View > Reload — reloads the main window's webview.
fn reload_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
        if let Err(e) = main.eval("window.location.reload()") {
            eprintln!("menu: failed to reload the main window: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn spec(id: &str) -> &'static MenuItemSpec {
        MENU_ITEMS
            .iter()
            .find(|spec| spec.id == id)
            .unwrap_or_else(|| panic!("missing menu item {id}"))
    }

    #[test]
    fn menu_ids_and_labels_are_unique() {
        let mut ids = HashSet::new();
        for item in MENU_ITEMS {
            assert!(ids.insert(item.id), "duplicate menu id {}", item.id);
            assert!(!item.label.trim().is_empty(), "empty label {}", item.id);
        }
        // No two shortcuts fight over the same chord.
        let mut accelerators = HashSet::new();
        for item in MENU_ITEMS {
            if let Some(accelerator) = item.accelerator {
                assert!(
                    accelerators.insert(accelerator),
                    "duplicate accelerator {accelerator} ({})",
                    item.id
                );
            }
        }
    }

    /// Every id-carrying item has a click branch, and the routing table never
    /// references an item that the menu bar does not create.
    #[test]
    fn every_menu_id_routes_and_every_route_exists() {
        for item in MENU_ITEMS {
            assert!(
                menu_route(item.id).is_some(),
                "menu item {} has no on_menu_event branch",
                item.id
            );
        }
        let declared: HashSet<&str> = MENU_ITEMS.iter().map(|item| item.id).collect();
        let mut routed = HashSet::new();
        for (id, _) in MENU_ROUTES {
            assert!(routed.insert(*id), "duplicate route for {id}");
            assert!(
                declared.contains(id),
                "route {id} is not declared in MENU_ITEMS"
            );
        }
        assert_eq!(routed.len(), MENU_ITEMS.len());
    }

    /// Predefined native items (Edit / Window) and unknown ids never route.
    #[test]
    fn unknown_and_predefined_ids_do_not_route() {
        for id in ["", "undo", "copy", "nope", "gitCommit2", "Settings"] {
            assert_eq!(menu_route(id), None, "id {id:?}");
        }
    }

    /// The frozen accelerators of `ops/mainMenu.ts` (⌘, ⌘O ⌘W ⌘⇧P ⌘R ⌘T ⌘K
    /// ⌘⇧K, and the literal ⌃V branches chord).
    #[test]
    fn accelerators_keep_the_frozen_shortcuts() {
        for (id, accelerator) in [
            ("settings", Some("CmdOrCtrl+,")),
            ("openRepo", Some("CmdOrCtrl+O")),
            ("closeTab", Some("CmdOrCtrl+W")),
            ("commandPalette", Some("CmdOrCtrl+Shift+P")),
            ("reload", Some("CmdOrCtrl+R")),
            ("gitUpdateProject", Some("CmdOrCtrl+T")),
            ("gitCommit", Some("CmdOrCtrl+K")),
            ("gitPush", Some("CmdOrCtrl+Shift+K")),
            ("gitBranches", Some("Ctrl+V")),
        ] {
            assert_eq!(spec(id).accelerator, accelerator, "item {id}");
        }
        // Toggle Git Console has no accelerator on purpose (⌘⇧C stays a
        // webview shortcut) and the Git menu dialogs need no chord.
        for id in [
            "toggleConsole",
            "gitFetch",
            "gitPull",
            "gitMerge",
            "gitRebase",
            "gitCheckoutRevision",
            "gitResetHead",
            "gitManageRemotes",
            "gitResolveConflicts",
            "gitInteractiveRebase",
        ] {
            assert_eq!(spec(id).accelerator, None, "item {id}");
        }
    }

    #[test]
    fn menu_routes_map_onto_the_host_actions() {
        assert_eq!(menu_route("openRepo"), Some(MenuRoute::OpenRepository));
        assert_eq!(menu_route("reload"), Some(MenuRoute::Reload));
        assert_eq!(menu_route("gitFetch"), Some(MenuRoute::Fetch));
        assert_eq!(
            menu_route("gitResolveConflicts"),
            Some(MenuRoute::ResolveConflicts)
        );
        assert_eq!(
            menu_route("gitInteractiveRebase"),
            Some(MenuRoute::InteractiveRebase)
        );
        for (id, name) in [
            ("settings", "menu:openSettings"),
            ("commandPalette", "menu:openCommandPalette"),
            ("toggleConsole", "menu:toggleConsole"),
            ("closeTab", "menu:closeTab"),
        ] {
            assert_eq!(menu_route(id), Some(MenuRoute::Emit(name)), "item {id}");
        }
    }

    /// The Git menu re-dispatches the shell's own shortcuts instead of
    /// duplicating their logic in the host.
    #[test]
    fn git_menu_forwards_the_shell_shortcuts() {
        assert_eq!(
            menu_route("gitCommit"),
            Some(MenuRoute::Shortcut {
                key: "k",
                shift: false,
                ctrl: false
            })
        );
        assert_eq!(
            menu_route("gitPush"),
            Some(MenuRoute::Shortcut {
                key: "k",
                shift: true,
                ctrl: false
            })
        );
        assert_eq!(
            menu_route("gitBranches"),
            Some(MenuRoute::Shortcut {
                key: "v",
                shift: false,
                ctrl: true
            })
        );
    }

    #[test]
    fn git_menu_dialogs_and_titles_stay_stable() {
        for (id, dialog, title) in [
            ("gitUpdateProject", GitDialog::Update, "Update Project"),
            ("gitPull", GitDialog::Pull, "Pull"),
            ("gitMerge", GitDialog::Merge, "Merge"),
            ("gitRebase", GitDialog::Rebase, "Rebase"),
            (
                "gitCheckoutRevision",
                GitDialog::CheckoutRevision,
                "Checkout Tag or Revision",
            ),
            ("gitResetHead", GitDialog::ResetHead, "Reset HEAD"),
            ("gitManageRemotes", GitDialog::Remotes, "Manage Remotes"),
        ] {
            assert_eq!(menu_route(id), Some(MenuRoute::Dialog(dialog)));
            assert_eq!(dialog.title(), title);
        }
    }
}
