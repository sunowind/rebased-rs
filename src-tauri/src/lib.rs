//! Tauri 2 macOS shell for Rebased-rs.
//!
//! Wave 1 (P0-C) owns the real implementation of every submodule declared
//! here; Wave 0 freezes only the wire contract (docs/CONTRACTS.md) and the
//! minimal compile-passing skeleton:
//!
//! - [`AppState`]: store + git executor + workbench caches, mounted into
//!   Tauri so the single `rpc` command (and menu actions) can reach it;
//! - startup: data dir -> `Store::open` -> `ShellEnv::resolve` (2s bound) ->
//!   `GitExecutor::new(settings)`, then the previously open repositories are
//!   restored in the background (stale paths are skipped, never blocking
//!   startup) and live git console lines are forwarded as `app/console`;
//! - theme: system `ThemeChanged` events resolve against
//!   `AppSettings.themeMode` (`auto` follows, `light`/`dark` force) and
//!   emit `app/theme` (docs/CONTRACTS.md §3);
//! - `rebased-types` is not a direct dependency of this crate: DTOs cross
//!   the wire as `serde_json` values with contract-frozen shapes.

mod events;
mod menu;
mod rpc;
mod windows;

use std::path::PathBuf;
use std::sync::RwLock;
use std::time::Duration;

use rebased_core::env::ShellEnv;
use rebased_core::exec::GitExecutor;
use rebased_core::store::Store;
use serde_json::Value;
use tauri::Manager;

/// Shared backend state mounted into Tauri (docs/PLAN.md P0-C): the
/// persistence store, the git executor and the in-memory workbench caches
/// kept in sync with it.
pub struct AppState {
    pub store: Store,
    pub executor: GitExecutor,
    /// Root of the active repository, `None` until one is opened.
    pub active_repo: RwLock<Option<String>>,
    /// Open repositories in workbench order, as serialized `RepoSummary`
    /// objects (camelCase wire mirror of the store's `open_repos` table).
    pub open_repos: RwLock<Vec<Value>>,
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![rpc::rpc])
        .on_window_event(on_window_event)
        .on_menu_event(menu::on_menu_event)
        .setup(|app| {
            let handle = app.handle().clone();
            // Persistence + executor come up before anything touches them.
            let state = init_state(&handle)?;
            app.manage(state);
            app.set_menu(menu::build(&handle)?)?;
            spawn_background(handle);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Rebased-rs");
}

/// Boots the backend state: data dir -> `state.db` -> store (schema v1) ->
/// login-shell environment (hard 2s bound) -> executor from the persisted
/// `AppSettings` (`gitPath` / `consoleLineLimit`).
fn init_state(app: &tauri::AppHandle) -> Result<AppState, Box<dyn std::error::Error>> {
    let data_dir = resolve_data_dir(app);
    std::fs::create_dir_all(&data_dir)?;
    let store = Store::open(&data_dir.join("state.db"))?;
    let shell_env = ShellEnv::resolve(Duration::from_secs(2));
    let settings = store.get_settings()?;
    let executor = GitExecutor::new(settings, shell_env);
    Ok(AppState {
        store,
        executor,
        active_repo: RwLock::new(None),
        open_repos: RwLock::new(Vec::new()),
    })
}

/// Data directory of the app (SQLite store location). Prefers Tauri's
/// `app_data_dir()`; falls back to the manual macOS layout if it is
/// unavailable so startup never hard-fails.
fn resolve_data_dir(app: &tauri::AppHandle) -> PathBuf {
    match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("rebased: app data dir unavailable ({e}); falling back to home layout");
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            home.join("Library")
                .join("Application Support")
                .join(&app.config().identifier)
        }
    }
}

/// Background workers started after the state is mounted:
/// - restore the last-open repositories (stale paths skip gracefully);
/// - forward live git console lines to the frontend.
fn spawn_background(app: tauri::AppHandle) {
    // Restore the previously open repositories and probe their summaries.
    let restore_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = restore_app.state::<AppState>();
        let roots = match state.store.list_open_repos() {
            Ok(roots) => roots,
            Err(e) => {
                eprintln!("rebased: cannot list open repos at startup: {e}");
                return;
            }
        };
        let mut summaries: Vec<Value> = Vec::new();
        for repo in roots {
            match state
                .executor
                .probe_repo_summary(std::path::Path::new(&repo.root))
                .await
            {
                // Stale / invalid paths are skipped, not fatal.
                Ok(summary) => summaries.push(
                    serde_json::to_value(&summary).unwrap_or(Value::Null),
                ),
                Err(e) => eprintln!("rebased: skipping repo {}: {e}", repo.root),
            }
        }
        let merged = {
            let mut repos = state.open_repos.write().expect("open repos lock");
            let mut active = state.active_repo.write().expect("active repo lock");
            // Preserve repositories opened by the user while startup probing was in flight.
            for summary in summaries {
                let root = summary["root"].as_str();
                if let Some(r) = root {
                    if !repos.iter().any(|existing| existing["root"].as_str() == Some(r)) {
                        repos.push(summary);
                    }
                }
            }
            if active.is_none() {
                *active = repos
                    .first()
                    .and_then(|s| s["root"].as_str())
                    .map(str::to_string);
            }
            repos.clone()
        };
        if !merged.is_empty() {
            events::emit_event(
                &restore_app,
                "app",
                "repos",
                serde_json::to_value(&merged).unwrap_or(Value::Null),
            );
        }
    });

    // Forward live git console lines (`app` / `console`, docs/CONTRACTS.md §3).
    let console_app = app;
    tauri::async_runtime::spawn(async move {
        let mut rx = {
            let state = console_app.state::<AppState>();
            state.executor.subscribe_console()
        };
        loop {
            match rx.recv().await {
                Ok(line) => events::emit_event(
                    &console_app,
                    "app",
                    "console",
                    serde_json::to_value(&line).unwrap_or(Value::Null),
                ),
                Err(e) => {
                    // `tokio` is not a direct dependency of this crate, so the
                    // broadcast error variants are told apart by their stable
                    // Display text: lagged receivers keep going, a closed
                    // channel (executor gone) ends the task.
                    if e.to_string().contains("lagged") {
                        eprintln!("rebased: console subscriber lagged: {e}");
                        continue;
                    }
                    break;
                }
            }
        }
    });
}

/// System theme changes re-resolve the effective theme against
/// `AppSettings.themeMode` (`auto` follows, `light`/`dark` force) and
/// broadcast `app` / `theme` (docs/CONTRACTS.md §3).
fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::ThemeChanged(_) = event {
        let app = window.app_handle();
        let state = app.state::<AppState>();
        let Ok(settings) = state.store.get_settings() else {
            return;
        };
        let settings = serde_json::to_value(&settings).unwrap_or(Value::Null);
        let theme = match app.get_webview_window(windows::MAIN_WINDOW) {
            Some(main) => windows::resolve_theme_data(&main, &settings),
            None => windows::theme_data_for(settings["themeMode"].as_str().unwrap_or("auto"), true),
        };
        events::emit_event(app, "app", "theme", theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wires the whole state exactly like [`init_state`] would (in-memory
    /// store, no login shell): settings defaults flow through the frozen
    /// Phase 0 contract and open-repo persistence round-trips.
    #[test]
    fn app_state_wires_store_and_executor() {
        let store = Store::open_in_memory().unwrap();
        let shell_env = ShellEnv {
            path: "/usr/bin:/bin".into(),
            ssh_auth_sock: None,
            gnupg_home: None,
        };
        let settings = store.get_settings().unwrap();
        let executor = GitExecutor::new(settings.clone(), shell_env);
        let state = AppState {
            store,
            executor,
            active_repo: RwLock::new(None),
            open_repos: RwLock::new(Vec::new()),
        };

        // Frozen Phase 0 defaults on the wire (docs/CONTRACTS.md §4).
        let settings_json = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            settings_json,
            serde_json::json!({
                "gitPath": serde_json::Value::Null,
                "themeMode": "auto",
                "consoleLineLimit": 1000,
            })
        );

        // Open-repo bookkeeping round-trips through the store.
        state.store.add_open_repo("/tmp/demo").unwrap();
        let open = state.store.list_open_repos().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].root, "/tmp/demo");
        state.store.remove_open_repo("/tmp/demo").unwrap();
        assert!(state.store.list_open_repos().unwrap().is_empty());
        // The recent list keeps the closed repo for the welcome view.
        let recent = state.store.list_recent_repos().unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].root, "/tmp/demo");
    }
}
