//! Tauri 2 macOS shell for Rebased-rs — full namespace assembly.
//!
//! [`AppState`] owns every backend service the webview can reach:
//!
//! | field | service | RPC scope |
//! |---|---|---|
//! | `store` | SQLite persistence (`Store`) | `app` |
//! | `executor` | git process + Git console | `app.console` |
//! | `repos` | `RepositoryManager` (FSEvents watchers) | `app` / `branches` |
//! | `log` | `LogService` (multi-tab log) | `log` / `log:<tabId>` |
//! | `commit` | `CommitService` (commit / shelf / stash) | `commit` |
//! | `conflicts` | `ConflictsService` (iterative conflicts) | `commit.conflicts` / `merge:<winId>` |
//! | `dialogs` | [`DialogHost`] (floating dialogs) | `dialog:<dialogId>` |
//!
//! Startup order: data dir → `Store::open` → `ShellEnv::resolve` (2 s bound) →
//! every service → previously open repositories restored in the background
//! (stale paths skipped) → background bridges for the git console, repository
//! changes and log-tab events.
//!
//! Backend state and `tauri-specta` IPC wiring.
//!
//! Menu actions either call the routing primitives directly (Fetch / Update
//! Project / Resolve Conflicts) or emit `AppMenuEvent` (`menu:*`) to the shell.

pub mod cli;
mod dialog_host;
mod errors;
mod events;
mod handlers;
mod menu;
mod quit;
mod rpc;
mod windows;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rebased_core::commit::service::CommitService;
use rebased_core::conflicts::ConflictsService;
use rebased_core::env::ShellEnv;
use rebased_core::error::CoreError;
use rebased_core::exec::GitExecutor;
use rebased_core::log::LogService;
use rebased_core::repo::RepositoryManager;
use rebased_core::store::Store;
use serde_json::Value;
use tauri::Manager;
use tokio::sync::broadcast::error::RecvError;

use dialog_host::DialogHost;
use windows::MergeWindowRegistry;

/// Shared backend state mounted into Tauri.
pub struct AppState {
    /// App data directory (`state.db`, `shelves/`).
    pub data_dir: PathBuf,
    pub store: Arc<Store>,
    pub shell_env: ShellEnv,
    pub executor: Arc<GitExecutor>,
    pub repos: Arc<RepositoryManager>,
    pub log: Arc<LogService>,
    /// `CommitService` methods take `&mut self`; the async mutex keeps the
    /// UI thread free and is never held across a dialog round-trip.
    pub commit: tokio::sync::Mutex<CommitService>,
    pub conflicts: Arc<ConflictsService>,
    pub dialogs: Arc<DialogHost>,
    /// Root of the active repository, `None` until one is opened.
    pub active_repo: RwLock<Option<String>>,
    /// Serializes branch favorite read-check-toggle updates without blocking `CommitService`.
    pub favorites_lock: tokio::sync::Mutex<()>,
    /// Live merge windows (`merge:<winId>` scope, close handshake state).
    pub merge_windows: Mutex<MergeWindowRegistry>,
    pub(crate) merge_comparisons: handlers::merge::Comparisons,
}

impl AppState {
    /// Builds the whole service graph. Tests use this with an in-memory store
    /// and a throwaway shelf directory.
    pub fn new(
        data_dir: PathBuf,
        store: Arc<Store>,
        shell_env: ShellEnv,
        shelf_dir: PathBuf,
        workspace: &str,
    ) -> Result<AppState, CoreError> {
        let settings = store.get_settings()?;
        let executor = Arc::new(GitExecutor::new(settings.clone(), shell_env.clone()));
        let repos = Arc::new(RepositoryManager::new(
            (*executor).clone(),
            Some(Arc::clone(&store)),
        ));
        let git_path = settings
            .git_path
            .clone()
            .unwrap_or_else(|| "git".to_string());
        let log = Arc::new(LogService::new(
            (*executor).clone(),
            Arc::clone(&repos),
            Some(Arc::clone(&store)),
            git_path,
            shell_env.clone(),
        ));
        let commit = CommitService::new(
            (*executor).clone(),
            Arc::clone(&repos),
            Arc::clone(&store),
            shelf_dir,
            workspace,
        )?;
        let conflicts = Arc::new(ConflictsService::new(
            (*executor).clone(),
            Some(Arc::clone(&store)),
        ));
        Ok(AppState {
            data_dir,
            store,
            shell_env,
            executor,
            repos,
            log,
            commit: tokio::sync::Mutex::new(commit),
            conflicts,
            dialogs: Arc::new(DialogHost::new()),
            active_repo: RwLock::new(None),
            favorites_lock: tokio::sync::Mutex::new(()),
            merge_windows: Mutex::new(MergeWindowRegistry::new()),
            merge_comparisons: Default::default(),
        })
    }

    pub fn active_root(&self) -> Option<String> {
        self.active_repo.read().expect("active repo lock").clone()
    }

    pub fn set_active_root(&self, root: Option<String>) {
        *self.active_repo.write().expect("active repo lock") = root;
    }
}

/// Builds the tauri-specta contract that generates `web/src/types/bindings.ts`.
pub fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    use tauri_specta::{collect_commands, collect_events, Builder, ErrorHandlingMode};

    Builder::<tauri::Wry>::new()
        .error_handling(ErrorHandlingMode::Throw)
        // Large integers map to `number` (matching the existing contract), including
        // serde_json::Value's internal i64/u64 — bindings.ts never emits `bigint`.
        .dangerously_cast_bigints_to_number()
        // One `export type X` per DTO (no Serialize/Deserialize phase split).
        .disable_serde_phases()
        .commands(collect_commands![
            // ---- app / repo / diff / blame / branches / ops (Stage 2A) ----
            handlers::app::app_get_state,
            quit::app_quit_response,
            handlers::app::app_refresh_repo,
            handlers::app::app_open_repo,
            handlers::app::app_close_repo,
            handlers::app::app_set_active_repo,
            handlers::app::app_pick_and_open_repo,
            handlers::app::app_get_console_history,
            handlers::app::app_clear_console,
            handlers::app::app_update_settings,
            handlers::app::app_open_in_editor,
            handlers::app::app_reveal_in_finder,
            handlers::app::app_open_in_terminal,
            handlers::app::app_open_remote_in_browser,
            handlers::repo::repo_list_files,
            handlers::repo::repo_read_file,
            handlers::repo::repo_read_file_bytes,
            handlers::repo::repo_write_file,
            handlers::diff::diff_get_diff,
            handlers::blame::blame_blame_file,
            handlers::blame::blame_file_content,
            handlers::branches::branches_ready,
            handlers::branches::branches_fetch,
            handlers::branches::branches_set_setting,
            handlers::branches::branches_run_top,
            handlers::branches::branches_ref_actions,
            handlers::branches::branches_run_ref,
            handlers::ops::ops_rebase,
            handlers::ops::ops_worktrees,
            handlers::ops::ops_clone,
            handlers::ops::ops_init,
            // ---- commit / log / merge / dialog (Stage 2B) ----
            handlers::commit::commit_ready,
            handlers::commit::commit_refresh,
            handlers::commit::commit_set_included,
            handlers::commit::commit_set_included_exactly,
            handlers::commit::commit_set_settings,
            handlers::commit::commit_commit,
            handlers::commit::commit_amend_message,
            handlers::commit::commit_amend_candidates,
            handlers::commit::commit_save_draft,
            handlers::commit::commit_identity,
            handlers::commit::commit_set_options,
            handlers::commit::commit_rollback,
            handlers::commit::commit_add_to_vcs,
            handlers::commit::commit_remove_from_vcs,
            handlers::commit::commit_ignore,
            handlers::commit::commit_delete_files,
            handlers::commit::commit_new_changelist,
            handlers::commit::commit_edit_changelist,
            handlers::commit::commit_remove_changelist,
            handlers::commit::commit_set_active_changelist,
            handlers::commit::commit_move_to_changelist,
            handlers::commit::commit_shelve,
            handlers::commit::commit_shelve_silently,
            handlers::commit::commit_unshelve,
            handlers::commit::commit_unshelve_silently,
            handlers::commit::commit_delete_shelves,
            handlers::commit::commit_delete_shelf_files,
            handlers::commit::commit_restore_shelves,
            handlers::commit::commit_clean_shelves,
            handlers::commit::commit_rename_shelf,
            handlers::commit::commit_create_patch,
            handlers::commit::commit_copy_patch,
            handlers::commit::commit_import_patches,
            handlers::commit::commit_shelf_diff,
            handlers::commit::commit_shelf_compare_with_local,
            handlers::commit::commit_shelf_create_patch,
            handlers::commit::commit_shelf_copy_patch,
            handlers::commit::commit_stash_changes,
            handlers::commit::commit_stash_files,
            handlers::commit::commit_stash_apply,
            handlers::commit::commit_unstash_as,
            handlers::commit::commit_stash_drop,
            handlers::commit::commit_stash_clear,
            handlers::commit::commit_stash_diff,
            handlers::commit::commit_show_diff,
            handlers::commit::commit_preview_diff,
            handlers::commit::commit_open_source,
            handlers::commit::commit_copy_path,
            handlers::commit::commit_resolve_conflicts,
            handlers::commit::commit_merge_conflict,
            handlers::commit::commit_accept_yours,
            handlers::commit::commit_accept_theirs,
            handlers::commit::commit_revert_resolved,
            handlers::commit::commit_operation,
            handlers::log::log_open_tab,
            handlers::log::log_close_tab,
            handlers::log::log_open_diff,
            handlers::log::log_open_blame,
            handlers::log::log_pick_paths,
            handlers::log::log_select_row,
            handlers::log::log_action,
            handlers::log::log_tab_call,
            handlers::merge::merge_get_init,
            handlers::merge::merge_progress,
            handlers::merge::merge_flush_and_close,
            handlers::merge::merge_save_settings,
            handlers::merge::merge_compare,
            handlers::dialog::dialog_cancel,
            handlers::dialog::dialog_close,
            handlers::dialog::dialog_submit,
            handlers::dialog::dialog_method,
            handlers::dialog::dialog_conflicts_open,
            handlers::dialog::dialog_conflicts_accept,
            handlers::dialog::dialog_conflicts_revert,
            handlers::dialog::dialog_conflicts_resolve_automatically,
            handlers::dialog::dialog_conflicts_accept_and_finish,
            handlers::dialog::dialog_stash_list,
            handlers::dialog::dialog_stash_drop,
            handlers::dialog::dialog_stash_clear,
            handlers::dialog::dialog_stash_view,
            handlers::dialog::dialog_create_patch_browse_file,
            handlers::dialog::dialog_create_patch_browse_dir,
            handlers::dialog::dialog_rebase_commit_changes,
            handlers::dialog::dialog_rebase_show_diff,
        ])
        .events(collect_events![
            handlers::app::AppReposEvent,
            handlers::app::AppActiveRepoEvent,
            handlers::app::AppThemeEvent,
            handlers::app::AppToastEvent,
            handlers::app::AppConsoleEvent,
            handlers::branches::BranchesStateEvent,
            handlers::branches::BranchesFetchingEvent,
            handlers::commit::CommitStateEvent,
            handlers::log::LogRefreshEvent,
            handlers::log::LogSelectCommitEvent,
            handlers::log::LogSettingsEvent,
            handlers::log::LogLoadingEvent,
            handlers::log::LogSignatureEvent,
            handlers::log::LogOptionsChangedEvent,
            handlers::log::LogFiltersResetEvent,
            handlers::merge::MergeCloseRequestedEvent,
            handlers::dialog::DialogRowsEvent,
            dialog_host::AppDialogOpenEvent,
            dialog_host::AppDialogCloseEvent,
            menu::AppMenuEvent,
            quit::QuitRequestedEvent,
        ])
        .typ::<rebased_types::ActionItem>()
        .typ::<rebased_types::BranchRef>()
        .typ::<rebased_types::BranchRefKind>()
        .typ::<rebased_types::BranchesRepo>()
        .typ::<rebased_types::BranchesSettings>()
        .typ::<rebased_types::BranchesState>()
        .typ::<rebased_types::RefAddress>()
        .typ::<rebased_types::ChangelistEntry>()
        .typ::<rebased_types::CommitIdentity>()
        .typ::<rebased_types::CommitOptionsState>()
        .typ::<rebased_types::CommitRepoInfo>()
        .typ::<rebased_types::CommitViewSettings>()
        .typ::<rebased_types::CommitViewState>()
        .typ::<rebased_types::DoubleClickAction>()
        .typ::<rebased_types::ShelfFileInfo>()
        .typ::<rebased_types::ShelfInfo>()
        .typ::<rebased_types::StashInfo>()
        .typ::<rebased_types::Change>()
        .typ::<rebased_types::ChangeStatus>()
        .typ::<rebased_types::Commit>()
        .typ::<rebased_types::CommitDetails>()
        .typ::<rebased_types::EdgeArrow>()
        .typ::<rebased_types::GraphEdge>()
        .typ::<rebased_types::GraphRow>()
        .typ::<rebased_types::OngoingOperation>()
        .typ::<rebased_types::Ref>()
        .typ::<rebased_types::RefType>()
        .typ::<rebased_types::Remote>()
        .typ::<rebased_types::Stash>()
        .typ::<rebased_types::BlameLine>()
        .typ::<rebased_types::ContextInfo>()
        .typ::<rebased_types::DetailsResult>()
        .typ::<rebased_types::DiffHunk>()
        .typ::<rebased_types::DiffLine>()
        .typ::<rebased_types::DiffLineKind>()
        .typ::<rebased_types::DiffPreviewLocation>()
        .typ::<rebased_types::FileDiffResult>()
        .typ::<rebased_types::LogColumnWidths>()
        .typ::<rebased_types::LogColumns>()
        .typ::<rebased_types::LogCompare>()
        .typ::<rebased_types::LogFilters>()
        .typ::<rebased_types::LogInit>()
        .typ::<rebased_types::LogLineRange>()
        .typ::<rebased_types::LogMe>()
        .typ::<rebased_types::LogMode>()
        .typ::<rebased_types::LogOptions>()
        .typ::<rebased_types::LogRepo>()
        .typ::<rebased_types::LogSort>()
        .typ::<rebased_types::LogUiSettings>()
        .typ::<rebased_types::ParentChanges>()
        .typ::<rebased_types::RefreshEvent>()
        .typ::<rebased_types::RepoHead>()
        .typ::<rebased_types::RevRange>()
        .typ::<rebased_types::RowData>()
        .typ::<rebased_types::RowsResult>()
        .typ::<rebased_types::SignatureInfo>()
        .typ::<rebased_types::ChangeKind>()
        .typ::<rebased_types::ChangeState>()
        .typ::<rebased_types::CompareMode>()
        .typ::<rebased_types::HighlightMode>()
        .typ::<rebased_types::IgnorePolicy>()
        .typ::<rebased_types::LineEdit>()
        .typ::<rebased_types::MergeChange>()
        .typ::<rebased_types::MergeFinish>()
        .typ::<rebased_types::MergeInit>()
        .typ::<rebased_types::MergeProgress>()
        .typ::<rebased_types::MergeResult>()
        .typ::<rebased_types::MergeSettings>()
        .typ::<rebased_types::MergeTitles>()
        .typ::<rebased_types::Side>()
        .typ::<rebased_types::ThreeSide>()
        .typ::<rebased_types::TitlePart>()
        .typ::<rebased_types::RebaseTodoAction>()
        .typ::<rebased_types::WorktreeInfo>()
        .typ::<rebased_types::AppSettings>()
        .typ::<rebased_types::AppState>()
        .typ::<rebased_types::ConsoleLineEvent>()
        .typ::<rebased_types::ConsoleLineKind>()
        .typ::<rebased_types::ExternalEditor>()
        .typ::<rebased_types::ExternalTerminal>()
        .typ::<rebased_types::ProgressEvent>()
        .typ::<rebased_types::RecentRepo>()
        .typ::<rebased_types::RepoFileContentKind>()
        .typ::<rebased_types::RepoListFilesResult>()
        .typ::<rebased_types::RepoReadFileBytesResult>()
        .typ::<rebased_types::RepoReadFileResult>()
        .typ::<rebased_types::RepoSummary>()
        .typ::<rebased_types::RepoWriteFileResult>()
        .typ::<rebased_types::RpcError>()
        .typ::<rebased_types::ThemeClass>()
        .typ::<rebased_types::ThemeData>()
        .typ::<rebased_types::ThemeMode>()
        .typ::<rebased_types::Toast>()
        .typ::<rebased_types::ToastLevel>()
}

pub fn run() {
    run_with_paths(Vec::new());
}

pub fn run_with_paths(initial_paths: Vec<PathBuf>) {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            focus_main_window(app);
            if let Ok(cli::Startup::Gui { open_paths }) =
                cli::parse_args_with_cwd(argv, Some(std::path::Path::new(&cwd)))
            {
                if !open_paths.is_empty() {
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        open_cli_paths(handle, open_paths).await;
                    });
                }
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init());

    #[cfg(all(debug_assertions, feature = "pilot"))]
    let builder = builder.plugin(tauri_plugin_pilot::init());

    let specta = specta_builder();

    builder
        .invoke_handler(specta.invoke_handler())
        .on_window_event(on_window_event)
        .on_menu_event(menu::on_menu_event)
        .setup(move |app| {
            specta.mount_events(app);
            #[cfg(all(debug_assertions, feature = "pilot"))]
            app.add_capability(
                tauri::ipc::CapabilityBuilder::new("pilot")
                    .windows(["main", "merge-*", "diff-*"])
                    .permission("pilot:default"),
            )?;
            #[cfg(target_os = "macos")]
            set_macos_app_icon();
            let handle = app.handle().clone();
            let state = init_state(&handle)?;
            windows::restore_main_window_bounds(&handle, &state.store);
            if let Ok(settings) = state.store.get_settings() {
                if let Ok(val) = serde_json::to_value(&settings) {
                    windows::sync_all_windows_theme(&handle, &val);
                }
            }
            app.manage(state);
            app.manage(quit::QuitGate::default());
            app.set_menu(menu::build(&handle)?)?;
            spawn_background(handle, initial_paths);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running Rebased-rs")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
                quit::on_exit_requested(app, code, &api);
            }
        });
}

/// Decodes the bundled app icon PNG into an `NSImage`.
#[cfg(target_os = "macos")]
fn load_macos_app_icon() -> Option<objc2::rc::Retained<objc2_app_kit::NSImage>> {
    use objc2::AnyThread;
    use objc2_app_kit::NSImage;
    use objc2_foundation::NSData;

    const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

    let data = NSData::with_bytes(ICON_PNG);
    NSImage::initWithData(NSImage::alloc(), &data)
}

/// Sets the macOS Dock and Command+Tab app switcher icon at runtime from the
/// bundled PNG. Needed in `tauri dev` (an unbundled binary has no `Info.plist`
/// icon) and bypasses stale macOS IconServices caches on icon updates.
#[cfg(target_os = "macos")]
fn set_macos_app_icon() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(image) = load_macos_app_icon() {
        let app = NSApplication::sharedApplication(mtm);
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
    }
}

/// Brings the main workbench window to the front (used when a second `rebased .`
/// invocation wakes the running instance).
fn focus_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(windows::MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Opens repositories requested via CLI (`rebased .`, `rebased /path`), makes
/// the last opened one active, and pushes refreshed state to the webview.
async fn open_cli_paths(app: tauri::AppHandle, paths: Vec<PathBuf>) {
    let state = app.state::<AppState>();
    let mut activated: Option<String> = None;

    for path in paths {
        let raw = path.to_string_lossy().into_owned();
        match handlers::app::open_repo(&state, &raw).await {
            Ok(summary) => {
                if let Some(root) = summary.get("root").and_then(Value::as_str) {
                    activated = Some(root.to_string());
                }
            }
            Err(err) => {
                eprintln!("rebased: cannot open CLI path {raw}: {}", err.message);
                let _ = tauri::Emitter::emit(
                    &app,
                    <handlers::app::AppToastEvent as tauri_specta::Event>::NAME,
                    &handlers::app::AppToastEvent {
                        toast: rebased_types::Toast {
                            id: format!("cli-open-{raw}"),
                            level: rebased_types::ToastLevel::Warn,
                            title: "Cannot Open Repository".to_string(),
                            message: Some(err.message),
                            duration_ms: Some(5000),
                        },
                    },
                );
            }
        }
    }

    if let Some(root) = activated {
        handlers::app::broadcast_repos(&app, &state);
        let _ = tauri::Emitter::emit(
            &app,
            <handlers::app::AppActiveRepoEvent as tauri_specta::Event>::NAME,
            &handlers::app::AppActiveRepoEvent {
                root: Some(root.clone()),
            },
        );
        let _ = handlers::commit::broadcast_state(&app, &state).await;
        if let Ok(branches) = handlers::branches::build_state(&state).await {
            let _ = tauri::Emitter::emit(
                &app,
                <handlers::branches::BranchesStateEvent as tauri_specta::Event>::NAME,
                &handlers::branches::BranchesStateEvent { state: branches },
            );
        }
    }
}

/// Boots the backend state (data dir → store → login-shell env → services).
fn init_state(app: &tauri::AppHandle) -> Result<AppState, Box<dyn std::error::Error>> {
    let data_dir = resolve_data_dir(app);
    std::fs::create_dir_all(&data_dir)?;
    let store = Arc::new(Store::open(&data_dir.join("state.db"))?);
    let shell_env = ShellEnv::resolve(Duration::from_secs(2));
    let workspace = data_dir.to_string_lossy().into_owned();
    let state = AppState::new(
        data_dir.clone(),
        store,
        shell_env,
        data_dir.join("shelves"),
        &workspace,
    )?;
    Ok(state)
}

/// Data directory of the app (SQLite store location).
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

/// Background workers: repository restore, git console, repository changes
/// and log-tab events.
fn spawn_background(app: tauri::AppHandle, initial_paths: Vec<PathBuf>) {
    // 1. Restore the previously open repositories through the manager so
    //    their FSEvents watchers come up, then open any paths supplied on CLI.
    let restore_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = restore_app.state::<AppState>();
        match state.store.list_open_repos() {
            Ok(roots) => {
                for repo in roots {
                    match state.repos.open(std::path::Path::new(&repo.root)).await {
                        Ok(Some(_)) => {}
                        Ok(None) => eprintln!("rebased: skipping non-repository {}", repo.root),
                        Err(e) => eprintln!("rebased: skipping repo {}: {e}", repo.root),
                    }
                }
            }
            Err(e) => {
                eprintln!("rebased: cannot list open repos at startup: {e}");
            }
        }
        if state.active_root().is_none() {
            state.set_active_root(state.repos.repo_summaries().first().map(|s| s.root.clone()));
        }
        handlers::app::broadcast_repos(&restore_app, &state);
        if !initial_paths.is_empty() {
            open_cli_paths(restore_app, initial_paths).await;
        }
    });

    // 2. Git console (docs/CONTRACTS.md §3 `app` / `console`).
    let console_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut rx = {
            let state = console_app.state::<AppState>();
            state.executor.subscribe_console()
        };
        loop {
            match rx.recv().await {
                Ok(line) => {
                    let _ = tauri::Emitter::emit(
                        &console_app,
                        <handlers::app::AppConsoleEvent as tauri_specta::Event>::NAME,
                        &handlers::app::AppConsoleEvent { line },
                    );
                }
                Err(RecvError::Lagged(n)) => {
                    eprintln!("rebased: console subscriber lagged ({n} lines dropped)");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    // 3. Log tab events (`log:<tabId>` scopes + the console bridge).
    let log_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut rx = {
            let state = log_app.state::<AppState>();
            state.log.subscribe_events()
        };
        loop {
            match rx.recv().await {
                Ok(event) => handlers::log::forward_event(&log_app, event),
                Err(RecvError::Lagged(n)) => {
                    eprintln!("rebased: log subscriber lagged ({n} events dropped)");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    // 4. Repository changes: debounce, then refresh every open log tab and
    //    broadcast `app/repos`, `commit/state`, `branches/state`.
    tauri::async_runtime::spawn(async move {
        let repo_app = app;
        let state = repo_app.state::<AppState>();
        let mut rx = state.repos.subscribe_changes();
        loop {
            match rx.recv().await {
                Ok(_) => {}
                Err(RecvError::Lagged(n)) => {
                    eprintln!("rebased: repo subscriber lagged ({n} events dropped)");
                    continue;
                }
                Err(RecvError::Closed) => break,
            }
            // Coalesce the burst (one refresh per ~250 ms quiet window).
            loop {
                tokio::select! {
                    next = rx.recv() => match next {
                        Ok(_) => continue,
                        Err(RecvError::Lagged(n)) => {
                            eprintln!("rebased: repo subscriber lagged ({n} events dropped)");
                            continue;
                        }
                        Err(RecvError::Closed) => return,
                    },
                    _ = tokio::time::sleep(Duration::from_millis(250)) => break,
                }
            }
            broadcast_workbench_state(&repo_app).await;
        }
    });
}

/// Re-probes the managers and pushes the refreshed state to the webview.
async fn broadcast_workbench_state(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    handlers::app::broadcast_repos(app, &state);

    // Active log tabs reload the first page.
    for tab_id in state.log.tab_ids() {
        if let Some(tab) = state.log.tab(&tab_id) {
            if let Err(e) = tab.refresh().await {
                eprintln!("rebased: log tab {tab_id} refresh failed: {e}");
            }
        }
    }

    if let Ok(snapshot) = state.commit.lock().await.build_state().await {
        let _ = tauri::Emitter::emit(
            app,
            <handlers::commit::CommitStateEvent as tauri_specta::Event>::NAME,
            &handlers::commit::CommitStateEvent { state: snapshot },
        );
    }

    if let Ok(branches) = handlers::branches::build_state(&state).await {
        let _ = tauri::Emitter::emit(
            app,
            <handlers::branches::BranchesStateEvent as tauri_specta::Event>::NAME,
            &handlers::branches::BranchesStateEvent { state: branches },
        );
    }
}

/// Window events: system theme changes (`app` / `theme`) and the merge-window
/// close handshake (docs/CONTRACTS.md §6).
fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::ThemeChanged(_) => {
            let app = window.app_handle();
            let state = app.state::<AppState>();
            let Ok(settings) = state.store.get_settings() else {
                return;
            };
            let settings = serde_json::to_value(&settings).unwrap_or(Value::Null);
            let theme = match app.get_webview_window(windows::MAIN_WINDOW) {
                Some(main) => windows::resolve_theme_data(&main, &settings),
                None => {
                    windows::theme_data_for(settings["themeMode"].as_str().unwrap_or("auto"), true)
                }
            };
            let dark = theme["dark"].as_bool().unwrap_or(true);
            for w in app.webview_windows().values() {
                let _ = w.set_background_color(Some(windows::background_color_for_dark(dark)));
            }
            if let Ok(theme_data) = serde_json::from_value::<rebased_types::ThemeData>(theme) {
                let _ = tauri::Emitter::emit(
                    app,
                    <handlers::app::AppThemeEvent as tauri_specta::Event>::NAME,
                    &handlers::app::AppThemeEvent { theme: theme_data },
                );
            }
        }
        tauri::WindowEvent::Focused(false) => {
            if window.label() == windows::MAIN_WINDOW {
                let state = window.app_handle().state::<AppState>();
                windows::save_main_window_bounds(window, &state.store);
            }
        }
        tauri::WindowEvent::CloseRequested { api, .. } => {
            let label = window.label().to_string();
            if label == windows::MAIN_WINDOW {
                let state = window.app_handle().state::<AppState>();
                windows::save_main_window_bounds(window, &state.store);
                return;
            }
            let Some(win_id) = windows::merge_win_id_of_label(&label) else {
                return;
            };
            let app = window.app_handle();
            let prevent = {
                let state = app.state::<AppState>();
                let mut registry = state.merge_windows.lock().expect("merge windows");
                registry.on_close_requested(win_id)
            };
            if prevent {
                api.prevent_close();
                let scope = format!("merge:{win_id}");
                handlers::merge::emit_close_requested(app, &label, &scope, win_id.to_string());
            }
        }
        tauri::WindowEvent::Destroyed => {
            let label = window.label().to_string();
            if label.starts_with(windows::DIFF_WINDOW_PREFIX) {
                window
                    .app_handle()
                    .state::<AppState>()
                    .merge_comparisons
                    .forget(&label);
                return;
            }
            let Some(win_id) = windows::merge_win_id_of_label(&label) else {
                return;
            };
            let app = window.app_handle();
            let state = app.state::<AppState>();
            // Forget the window; a standalone `commit.mergeConflict` window
            // also drops its own Conflicts session so none can leak.
            windows::on_merge_window_destroyed(&state, win_id);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- tests

/// A test `AppState`: in-memory store, minimal shell env, throwaway shelf
/// directory (created once per call, left in the OS temp dir).
#[cfg(test)]
pub fn test_state() -> AppState {
    let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
    let shell_env = ShellEnv {
        path: handlers::test_support::runner_git_path(),
        ssh_auth_sock: None,
        gnupg_home: None,
    };
    let shelf_dir = handlers::test_support::temp_dir("shelves");
    AppState::new(
        shelf_dir.clone(),
        store,
        shell_env,
        shelf_dir,
        "rebased-tauri-test-workspace",
    )
    .expect("test state")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The frozen Phase 0 defaults still flow through the store, and the
    /// service graph comes up.
    #[test]
    fn app_state_wires_every_service() {
        let state = test_state();
        let settings = state.store.get_settings().unwrap();
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            json!({
                "gitPath": Value::Null,
                "themeMode": "auto",
                "consoleLineLimit": 1000,
                "externalEditor": "auto",
                "customEditorCommand": Value::Null,
                "externalTerminal": "auto",
                "customTerminalCommand": Value::Null,
            })
        );
        // Open-repo bookkeeping round-trips through the store.
        state.store.add_open_repo("/tmp/demo").unwrap();
        let open = state.store.list_open_repos().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].root, "/tmp/demo");
        state.store.remove_open_repo("/tmp/demo").unwrap();
        assert!(state.store.list_open_repos().unwrap().is_empty());
        assert_eq!(state.store.list_recent_repos().unwrap().len(), 1);
        // Every service is reachable.
        assert!(state.log.tab_ids().is_empty());
        assert!(state.repos.repositories().is_empty());
        assert_eq!(state.dialogs.open_count(), 0);
        assert!(state.merge_windows.lock().unwrap().is_empty());
        assert!(state.active_root().is_none());
    }

    /// End-to-end smoke test: real repository → `app.openRepo` →
    /// `log.openTab` → `log:<tabId>` / `rows` → `commit.ready` →
    /// `branches.ready`.
    #[tokio::test]
    async fn end_to_end_open_repo_log_commit_branches() {
        let dir = handlers::test_support::init_repo("e2e");
        handlers::test_support::write(&dir, "b.txt", "second\n");
        handlers::test_support::commit_all(&dir, "second commit");
        // A local change so the Commit tool window has something to show.
        handlers::test_support::write(&dir, "a.txt", "hello world\n");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();

        let state = test_state();

        // app.openRepo → the manager tracks the repository and the store
        // remembers it.
        let summary = handlers::app::open_repo(&state, &root).await.unwrap();
        assert_eq!(summary["root"], root);
        assert_eq!(summary["activeBranch"], "main");
        assert_eq!(state.active_root().as_deref(), Some(root.as_str()));
        assert_eq!(state.repos.repositories().len(), 1);
        assert_eq!(state.store.list_open_repos().unwrap().len(), 1);

        // log.openTab → LogInit with the two commits and the branch ref.
        let init = handlers::log::open_tab(
            &state,
            json!({ "mode": "log", "repoRoots": [root], "multi": false }),
        )
        .await
        .unwrap();
        let tab_id = init["tabId"].as_str().expect("tab id").to_string();
        assert_eq!(init["root"], root);
        assert!(!init["title"].as_str().unwrap_or_default().is_empty());
        assert!(!init["refs"].as_array().unwrap().is_empty());

        // log:<tabId> / rows → both commits, newest first.
        let rows =
            handlers::log::tab_call(&state, &tab_id, "rows", json!({ "start": 0, "count": 20 }))
                .await
                .unwrap();
        let list = rows["rows"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["s"], "second commit");
        assert_eq!(list[1]["s"], "initial");
        assert_eq!(rows["total"], 2);
        assert_eq!(rows["done"], true);
        // An unknown instance method surfaces as an `invalid` core error.
        let err = handlers::log::tab_call(&state, &tab_id, "nope", Value::Null)
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid");

        // commit.ready → repos / changelists / the modified file.
        let ready = handlers::commit::ready_state(&state).await.unwrap();
        assert_eq!(ready["state"]["repos"][0]["root"], root);
        assert_eq!(ready["state"]["repos"][0]["branch"], "main");
        let included = ready["state"]["changelists"][0]["files"]
            .as_array()
            .expect("changelist files");
        assert!(
            included
                .iter()
                .any(|k| k.as_str() == Some(&format!("{root}\u{0}a.txt"))),
            "the modified file is part of the changelist: {included:?}"
        );
        assert_eq!(ready["draft"], "");

        // branches.ready → one repo, main checked out.
        let branches = handlers::branches::build_state(&state).await.unwrap();
        assert_eq!(branches.repos.len(), 1);
        assert_eq!(branches.repos[0].root, root);
        assert_eq!(branches.repos[0].branch.as_deref(), Some("main"));
        assert!(branches.repos[0]
            .refs
            .iter()
            .any(|r| r.name == "main" && r.current == Some(true)));

        // app.closeRepo → manager and store forget the repository.
        handlers::app::close_repo(&state, &root).unwrap();
        assert!(state.repos.repositories().is_empty());
        assert!(state.store.list_open_repos().unwrap().is_empty());
        assert!(state.active_root().is_none());
        assert!(state.store.list_recent_repos().unwrap().len() == 1);
        handlers::test_support::assert_clean(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_app_icon_decodes_as_512px_image() {
        let img = load_macos_app_icon().expect("bundled icon.png should decode into NSImage");
        let size = img.size();
        assert_eq!(size.width, 512.0);
        assert_eq!(size.height, 512.0);
    }

    fn permission_id(entry: &Value) -> &str {
        entry
            .as_str()
            .or_else(|| entry.get("identifier").and_then(Value::as_str))
            .expect("capability permission must be a string or object with identifier")
    }

    fn load_capabilities() -> Vec<(String, Vec<String>, Vec<String>)> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .expect("read src-tauri/capabilities")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        assert!(!paths.is_empty(), "expected at least one capability JSON");

        paths
            .into_iter()
            .map(|path| {
                let raw = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                let json: Value = serde_json::from_str(&raw)
                    .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let windows = json["windows"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{name}: missing windows array"))
                    .iter()
                    .map(|v| v.as_str().expect("window label string").to_string())
                    .collect();
                let permissions = json["permissions"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{name}: missing permissions array"))
                    .iter()
                    .map(|v| permission_id(v).to_string())
                    .collect();
                (name, windows, permissions)
            })
            .collect()
    }

    #[test]
    fn tauri_csp_allows_blob_images() {
        let conf_path =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let raw = std::fs::read_to_string(&conf_path).expect("read tauri.conf.json");
        let conf: Value = serde_json::from_str(&raw).expect("parse tauri.conf.json");
        let csp = conf["app"]["security"]["csp"]
            .as_str()
            .expect("app.security.csp must be a string");
        let img_src = csp
            .split(';')
            .map(str::trim)
            .find_map(|directive| {
                let mut tokens = directive.split_ascii_whitespace();
                let name = tokens.next()?;
                name.eq_ignore_ascii_case("img-src")
                    .then(|| tokens.collect::<Vec<_>>())
            })
            .expect("app.security.csp must define img-src");
        assert!(
            img_src.iter().any(|src| src.eq_ignore_ascii_case("blob:")),
            "img-src must include blob:, got {img_src:?}"
        );
    }

    #[test]
    fn capability_permissions_honor_least_privilege_contract() {
        let caps = load_capabilities();
        let forbidden = [
            "clipboard-manager:default",
            "opener:default",
            "pilot:default",
            "core:default",
            "core:event:default",
            "core:event:allow-emit",
            "core:event:allow-emit-to",
        ];

        for (name, windows, perms) in &caps {
            for denied in forbidden {
                assert!(
                    !perms.iter().any(|p| p == denied),
                    "capability {name} must not grant {denied}"
                );
            }
            if perms.iter().any(|p| p == "dialog:default") {
                assert_eq!(
                    windows,
                    &vec!["main".to_string()],
                    "capability {name} grants dialog:default outside main"
                );
            }
            if windows.iter().any(|w| w == "merge-*" || w == "*") {
                assert!(
                    !perms.iter().any(|p| p == "core:window:allow-destroy"),
                    "capability {name} covering merge-* must not grant core:window:allow-destroy"
                );
            }
        }

        let dialog_caps: Vec<_> = caps
            .iter()
            .filter(|(_, _, perms)| perms.iter().any(|p| p == "dialog:default"))
            .collect();
        assert_eq!(
            dialog_caps.len(),
            1,
            "expected exactly one main capability granting dialog:default"
        );

        let merge_caps: Vec<_> = caps
            .iter()
            .filter(|(_, windows, _)| windows.iter().any(|w| w == "merge-*") && windows.len() == 1)
            .collect();
        assert_eq!(
            merge_caps.len(),
            1,
            "expected a dedicated merge-* capability file"
        );
        let (merge_name, _, merge_perms) = merge_caps[0];
        for required in [
            "clipboard-manager:allow-read-text",
            "clipboard-manager:allow-write-text",
        ] {
            assert!(
                merge_perms.iter().any(|p| p == required),
                "capability {merge_name} must grant {required}"
            );
        }
    }
}

/// Drift gate for the generated TypeScript contract (Stage 1).
///
/// Default: compare the checked-in contract without modifying it.
/// `REBASED_TYPES_WRITE=1`: regenerate it via `scripts/gen-types.sh`.
#[cfg(test)]
mod export_bindings {
    use super::specta_builder;
    use specta_typescript::Typescript;
    use std::path::PathBuf;

    fn bindings_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../web/src/types/bindings.ts")
    }

    fn scratch_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/specta-bindings.ts")
    }

    #[test]
    fn export_bindings() {
        let scratch = scratch_path();
        if let Some(parent) = scratch.parent() {
            std::fs::create_dir_all(parent).expect("create target dir");
        }
        specta_builder()
            .export(Typescript::default(), &scratch)
            .expect("export typescript bindings");

        let generated = std::fs::read_to_string(&scratch).expect("read generated bindings");
        let _ = std::fs::remove_file(&scratch);

        // Frozen contract (docs/CONTRACTS.md §1.3): bindings.ts never emits bigint.
        assert!(
            !generated.contains("bigint"),
            "bindings.ts must never contain bigint"
        );

        let path = bindings_path();
        if std::env::var("REBASED_TYPES_WRITE").as_deref() != Ok("1") {
            let existing = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            assert_eq!(
                existing, generated,
                "web/src/types/bindings.ts is out of date; run `bash scripts/gen-types.sh`"
            );
        } else {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create bindings dir");
            }
            std::fs::write(&path, &generated).expect("write bindings.ts");
        }
    }
}
