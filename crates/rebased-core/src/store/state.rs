//! Thread-safe SQLite `Store` — Wave 1, P0-B (docs/CONTRACTS.md §5.2).
//!
//! Wraps a single `rusqlite::Connection` in a `Mutex` (rusqlite connections
//! are `Send` but not `Sync`). All public methods map rusqlite / lock errors
//! onto [`CoreError`].

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_types::{AppSettings, RecentRepo, ThemeMode};
use rusqlite::Connection;

use super::migrations;
use crate::error::CoreError;

/// KV key under which [`AppSettings`] is persisted.
pub const SETTINGS_KV_KEY: &str = "settings";

/// Default console history bound (frozen Phase 0 default).
pub const DEFAULT_CONSOLE_LINE_LIMIT: u32 = 1000;

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    /// Opens (creating if needed) the database at `path` and migrates it to
    /// the current schema. The parent directory must already exist.
    pub fn open(path: &Path) -> Result<Store, CoreError> {
        let conn = Connection::open(path)?;
        migrations::init(&conn)?;
        Ok(Store {
            conn: Mutex::new(conn),
        })
    }

    /// Opens an in-memory database (tests and throwaway sessions).
    pub fn open_in_memory() -> Result<Store, CoreError> {
        let conn = Connection::open_in_memory()?;
        migrations::init(&conn)?;
        Ok(Store {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, CoreError> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Other("store connection lock poisoned".into()))
    }

    /// Open repositories in workbench order (insertion order).
    pub fn list_open_repos(&self) -> Result<Vec<RecentRepo>, CoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT root, name, opened_at FROM open_repos ORDER BY sort_order ASC, root ASC",
        )?;
        let repos = stmt
            .query_map([], |row| {
                Ok(RecentRepo {
                    root: row.get(0)?,
                    name: row.get(1)?,
                    last_opened_at: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(repos)
    }

    /// Registers `root` as an open repository (idempotent on the root) and
    /// refreshes its `last_opened_at` in the recent list. `name` is the
    /// repository directory name.
    pub fn add_open_repo(&self, root: &str) -> Result<(), CoreError> {
        let mut connection = self.lock()?;
        let conn = connection.transaction()?;
        let now = now_ms();
        let name = repo_name_of(root);
        let next_sort: i64 = conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM open_repos",
            [],
            |row| row.get(0),
        )?;
        conn.execute(
            "INSERT INTO open_repos (root, name, sort_order, opened_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(root) DO NOTHING",
            rusqlite::params![root, name, next_sort, now],
        )?;
        conn.execute(
            "INSERT INTO recent_repos (root, name, last_opened_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(root) DO UPDATE
             SET name = excluded.name, last_opened_at = excluded.last_opened_at",
            rusqlite::params![root, name, now],
        )?;
        conn.commit()?;
        Ok(())
    }

    /// Removes `root` from the open repositories (the recent list keeps it).
    pub fn remove_open_repo(&self, root: &str) -> Result<(), CoreError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM open_repos WHERE root = ?1", [root])?;
        Ok(())
    }

    /// Recently opened repositories, newest first.
    pub fn list_recent_repos(&self) -> Result<Vec<RecentRepo>, CoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT root, name, last_opened_at FROM recent_repos
             ORDER BY last_opened_at DESC, root ASC",
        )?;
        let repos = stmt
            .query_map([], |row| {
                Ok(RecentRepo {
                    root: row.get(0)?,
                    name: row.get(1)?,
                    last_opened_at: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(repos)
    }

    /// Reads one KV entry; `None` when the key was never written.
    pub fn get_kv(&self, key: &str) -> Result<Option<serde_json::Value>, CoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT value_json FROM kv_settings WHERE key = ?1")?;
        let value = stmt
            .query_row([key], |row| row.get::<_, String>(0))
            .optional()?;
        match value {
            None => Ok(None),
            Some(json) => {
                let parsed = serde_json::from_str(&json)
                    .map_err(|e| CoreError::Other(format!("corrupt kv entry {key:?}: {e}")))?;
                Ok(Some(parsed))
            }
        }
    }

    /// Writes one KV entry (insert or overwrite).
    pub fn set_kv(&self, key: &str, value: serde_json::Value) -> Result<(), CoreError> {
        let conn = self.lock()?;
        let json = serde_json::to_string(&value)
            .map_err(|e| CoreError::Other(format!("kv value not serializable: {e}")))?;
        conn.execute(
            "INSERT INTO kv_settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE
             SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            rusqlite::params![key, json, now_ms()],
        )?;
        Ok(())
    }

    /// Reads [`AppSettings`] from the KV store. Missing or partially
    /// persisted entries fall back per-field to the frozen Phase 0
    /// defaults (`gitPath: null`, `themeMode: "auto"`,
    /// `consoleLineLimit: 1000`).
    pub fn get_settings(&self) -> Result<AppSettings, CoreError> {
        match self.get_kv(SETTINGS_KV_KEY)? {
            Some(value) => Ok(settings_from_value(&value)),
            None => Ok(default_settings()),
        }
    }

    /// Persists [`AppSettings`] under [`SETTINGS_KV_KEY`].
    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), CoreError> {
        let value = serde_json::to_value(settings)
            .map_err(|e| CoreError::Other(format!("settings not serializable: {e}")))?;
        self.set_kv(SETTINGS_KV_KEY, value)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn repo_name_of(root: &str) -> String {
    Path::new(root)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string())
}

fn default_settings() -> AppSettings {
    AppSettings {
        console_line_limit: DEFAULT_CONSOLE_LINE_LIMIT,
        ..AppSettings::default()
    }
}

/// Per-field tolerant parse: unknown/missing keys keep defaults so that a
/// settings object persisted by a newer build does not break this build.
fn settings_from_value(value: &serde_json::Value) -> AppSettings {
    let command = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    AppSettings {
        git_path: value
            .get("gitPath")
            .and_then(|v| v.as_str())
            .map(String::from),
        theme_mode: value
            .get("themeMode")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(ThemeMode::Auto),
        console_line_limit: value
            .get("consoleLineLimit")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .unwrap_or(DEFAULT_CONSOLE_LINE_LIMIT),
        // Settings persisted by older builds have none of the external tool
        // keys: they fall back to the auto-detection defaults.
        external_editor: value
            .get("externalEditor")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        custom_editor_command: command("customEditorCommand"),
        external_terminal: value
            .get("externalTerminal")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        custom_terminal_command: command("customTerminalCommand"),
    }
}

// Small helper to keep `query_row().optional()` ergonomic.
trait RowOptional<T> {
    fn optional(self) -> Result<Option<T>, rusqlite::Error>;
}

impl<T> RowOptional<T> for Result<T, rusqlite::Error> {
    fn optional(self) -> Result<Option<T>, rusqlite::Error> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn failed_recent_insert_rolls_back_open_and_bad_rows_return_errors() {
        let store = Store::open_in_memory().unwrap();
        store.lock().unwrap().execute_batch("CREATE TRIGGER fail BEFORE INSERT ON recent_repos BEGIN SELECT RAISE(ABORT, 'fail'); END;").unwrap();
        assert!(store.add_open_repo("/repo").is_err());
        assert!(store.list_open_repos().unwrap().is_empty());
        store
            .lock()
            .unwrap()
            .execute_batch(
                "DROP TRIGGER fail;
            INSERT INTO open_repos VALUES ('a','a',0,'bad');
            INSERT INTO recent_repos VALUES ('b','b','bad');",
            )
            .unwrap();
        assert!(store.list_open_repos().is_err());
        assert!(store.list_recent_repos().is_err());
    }

    use super::*;
    use std::time::Duration;

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        std::env::temp_dir().join(format!(
            "rebased-core-store-{tag}-{}-{nanos}.db",
            std::process::id()
        ))
    }

    fn assert_send_sync() {
        fn is_send_sync<T: Send>() {}
        is_send_sync::<Store>();
    }

    #[test]
    fn open_repos_crud_and_order() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.list_open_repos().unwrap().is_empty());

        store.add_open_repo("/tmp/proj-alpha").unwrap();
        store.add_open_repo("/tmp/proj-beta").unwrap();
        store.add_open_repo("/tmp/proj-gamma").unwrap();

        let repos = store.list_open_repos().unwrap();
        let roots: Vec<&str> = repos.iter().map(|r| r.root.as_str()).collect();
        assert_eq!(
            roots,
            ["/tmp/proj-alpha", "/tmp/proj-beta", "/tmp/proj-gamma"]
        );
        assert_eq!(repos[0].name, "proj-alpha");
        assert!(repos[0].last_opened_at > 0);

        // Re-adding an existing root is a no-op (idempotent on root).
        store.add_open_repo("/tmp/proj-alpha").unwrap();
        assert_eq!(store.list_open_repos().unwrap().len(), 3);

        store.remove_open_repo("/tmp/proj-beta").unwrap();
        let open = store.list_open_repos().unwrap();
        let roots: Vec<&str> = open.iter().map(|r| r.root.as_str()).collect();
        assert_eq!(roots, ["/tmp/proj-alpha", "/tmp/proj-gamma"]);

        // Removing an unknown root is a no-op, not an error.
        store.remove_open_repo("/never/opened").unwrap();
        assert_eq!(store.list_open_repos().unwrap().len(), 2);
    }

    #[test]
    fn recent_repos_ordered_newest_first() {
        let store = Store::open_in_memory().unwrap();
        store.add_open_repo("/tmp/old").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        store.add_open_repo("/tmp/mid").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        store.add_open_repo("/tmp/new").unwrap();

        let recent = store.list_recent_repos().unwrap();
        let roots: Vec<&str> = recent.iter().map(|r| r.root.as_str()).collect();
        assert_eq!(roots, ["/tmp/new", "/tmp/mid", "/tmp/old"]);

        // Reopening bumps the timestamp.
        std::thread::sleep(Duration::from_millis(5));
        store.add_open_repo("/tmp/old").unwrap();
        let recent = store.list_recent_repos().unwrap();
        assert_eq!(recent[0].root, "/tmp/old");

        // Closing a repo keeps it in the recent list.
        store.remove_open_repo("/tmp/new").unwrap();
        assert_eq!(store.list_recent_repos().unwrap().len(), 3);
        assert!(store.list_open_repos().unwrap().len() < 3);
    }

    #[test]
    fn kv_missing_overwrite_and_roundtrip() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.get_kv("nope").unwrap(), None);

        store
            .set_kv("ui", serde_json::json!({ "zoom": 1.25 }))
            .unwrap();
        assert_eq!(store.get_kv("ui").unwrap().unwrap()["zoom"], 1.25);

        store
            .set_kv("ui", serde_json::json!({ "zoom": 1.5 }))
            .unwrap();
        assert_eq!(store.get_kv("ui").unwrap().unwrap()["zoom"], 1.5);

        // Distinct keys are independent.
        store.set_kv("flag", serde_json::json!(true)).unwrap();
        assert_eq!(
            store.get_kv("flag").unwrap().unwrap(),
            serde_json::json!(true)
        );
        assert_eq!(store.get_kv("ui").unwrap().unwrap()["zoom"], 1.5);
    }

    #[test]
    fn settings_default_merge_and_persist() {
        let store = Store::open_in_memory().unwrap();
        let defaults = store.get_settings().unwrap();
        assert_eq!(defaults, default_settings());
        assert!(defaults.git_path.is_none());
        assert!(matches!(defaults.theme_mode, ThemeMode::Auto));
        assert_eq!(defaults.console_line_limit, DEFAULT_CONSOLE_LINE_LIMIT);
        assert_eq!(
            defaults.external_editor,
            rebased_types::ExternalEditor::Auto
        );
        assert_eq!(
            defaults.external_terminal,
            rebased_types::ExternalTerminal::Auto
        );

        let custom = AppSettings {
            git_path: Some("/opt/homebrew/bin/git".into()),
            theme_mode: ThemeMode::Dark,
            console_line_limit: 250,
            ..AppSettings::default()
        };
        store.save_settings(&custom).unwrap();
        assert_eq!(store.get_settings().unwrap(), custom);

        // Partial / forward-compat object: unknown keys dropped, missing
        // keys keep defaults.
        store
            .set_kv(
                SETTINGS_KV_KEY,
                serde_json::json!({ "consoleLineLimit": 7, "futureKey": "x" }),
            )
            .unwrap();
        let merged = store.get_settings().unwrap();
        assert_eq!(merged.git_path, None);
        assert!(matches!(merged.theme_mode, ThemeMode::Auto));
        assert_eq!(merged.console_line_limit, 7);
        assert_eq!(merged.external_editor, rebased_types::ExternalEditor::Auto);
    }

    #[test]
    fn external_tool_settings_persist_and_old_json_upgrades() {
        let store = Store::open_in_memory().unwrap();
        let settings = AppSettings {
            external_editor: rebased_types::ExternalEditor::Custom,
            custom_editor_command: Some("code --goto {path}:{line}".into()),
            external_terminal: rebased_types::ExternalTerminal::Ghostty,
            custom_terminal_command: None,
            ..AppSettings::default()
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.get_settings().unwrap(), settings);

        // A v1 settings object (no external tool keys) still loads: the new
        // fields fall back to the auto-detection defaults.
        store
            .set_kv(
                SETTINGS_KV_KEY,
                serde_json::json!({ "gitPath": null, "themeMode": "light", "consoleLineLimit": 1000 }),
            )
            .unwrap();
        let loaded = store.get_settings().unwrap();
        assert!(matches!(loaded.theme_mode, ThemeMode::Light));
        assert_eq!(loaded.external_editor, rebased_types::ExternalEditor::Auto);
        assert_eq!(
            loaded.external_terminal,
            rebased_types::ExternalTerminal::Auto
        );
        assert!(loaded.custom_editor_command.is_none());
        assert!(loaded.custom_terminal_command.is_none());

        // Blank custom commands are treated as absent.
        store
            .set_kv(
                SETTINGS_KV_KEY,
                serde_json::json!({ "customEditorCommand": "   ", "customTerminalCommand": null }),
            )
            .unwrap();
        let loaded = store.get_settings().unwrap();
        assert!(loaded.custom_editor_command.is_none());
        assert!(loaded.custom_terminal_command.is_none());
    }

    #[test]
    fn external_tool_choices_round_trip_across_database_reopen() {
        use rebased_types::{ExternalEditor, ExternalTerminal};

        let path = temp_db_path("persist-external-tools");
        for (editor, terminal) in [
            (ExternalEditor::Cursor, ExternalTerminal::Herdr),
            (ExternalEditor::Auto, ExternalTerminal::Auto),
            (ExternalEditor::Vscode, ExternalTerminal::Iterm2),
            (ExternalEditor::Zed, ExternalTerminal::Terminal),
            (ExternalEditor::Cursor, ExternalTerminal::Ghostty),
            (ExternalEditor::Custom, ExternalTerminal::Custom),
        ] {
            let settings = AppSettings {
                external_editor: editor,
                external_terminal: terminal,
                custom_editor_command: Some(r#"fixture-editor --goto "{path}:{line}""#.into()),
                custom_terminal_command: Some(r#"fixture-terminal --cwd "{dir}""#.into()),
                console_line_limit: 2,
                ..AppSettings::default()
            };
            Store::open(&path)
                .unwrap()
                .save_settings(&settings)
                .unwrap();
            let reopened = Store::open(&path).unwrap();
            assert_eq!(reopened.get_settings().unwrap(), settings);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn file_backed_store_persists_across_reopen() {
        let path = temp_db_path("persist");
        {
            let store = Store::open(&path).unwrap();
            store.add_open_repo("/tmp/keep").unwrap();
            store
                .save_settings(&AppSettings {
                    theme_mode: ThemeMode::Light,
                    console_line_limit: 42,
                    ..AppSettings::default()
                })
                .unwrap();
        }
        // Reopening the same file re-runs migrations idempotently and keeps
        // the data.
        let store = Store::open(&path).unwrap();
        let repos = store.list_open_repos().unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].root, "/tmp/keep");
        let settings = store.get_settings().unwrap();
        assert!(matches!(settings.theme_mode, ThemeMode::Light));
        assert_eq!(settings.console_line_limit, 42);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn store_is_usable_from_multiple_threads() {
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = std::sync::Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                store.add_open_repo(&format!("/tmp/repo-{i}")).unwrap();
                store
                    .set_kv(&format!("k{i}"), serde_json::json!(i))
                    .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(store.list_open_repos().unwrap().len(), 8);
        assert_eq!(store.get_kv("k3").unwrap().unwrap(), serde_json::json!(3));
        assert_send_sync();
    }
}
