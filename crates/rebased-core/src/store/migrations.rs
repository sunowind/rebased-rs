//! SQLite schema migrations — Wave 1, P0-B.
//!
//! Schema v1 (docs/CONTRACTS.md §5.2): `schema_migrations`, `open_repos`,
//! `recent_repos`, `kv_settings`, `favorites`, `changelists`,
//! `commit_history`. All tables use `CREATE TABLE IF NOT EXISTS` so
//! re-running a migration is a no-op. Per-connection pragmas:
//! `journal_mode = WAL` (persistent), `foreign_keys = ON`.

use rusqlite::Connection;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current schema version this build understands.
pub const SCHEMA_VERSION: i64 = 1;

/// Ordered migrations; element *i* upgrades the schema to version `i+1`.
const MIGRATIONS: &[&str] = &[
    // v1
    "
    CREATE TABLE IF NOT EXISTS schema_migrations (
        version    INTEGER PRIMARY KEY,
        applied_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS open_repos (
        root      TEXT PRIMARY KEY,
        name      TEXT NOT NULL,
        sort_order INTEGER NOT NULL,
        opened_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS recent_repos (
        root           TEXT PRIMARY KEY,
        name           TEXT NOT NULL,
        last_opened_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS kv_settings (
        key        TEXT PRIMARY KEY,
        value_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS favorites (
        repo_root      TEXT NOT NULL,
        ref_full_name TEXT NOT NULL,
        PRIMARY KEY (repo_root, ref_full_name)
    );
    CREATE TABLE IF NOT EXISTS changelists (
        id         TEXT PRIMARY KEY,
        repo_root  TEXT NOT NULL,
        name       TEXT NOT NULL,
        comment    TEXT,
        is_default INTEGER NOT NULL,
        files_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS commit_history (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        repo_root  TEXT NOT NULL,
        message    TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    ",
];

/// Applies pragmas and migrates the connection up to [`SCHEMA_VERSION`].
/// Idempotent: already-applied versions are skipped.
pub fn init(conn: &Connection) -> Result<(), rusqlite::Error> {
    // WAL is persistent; on `:memory:` databases SQLite keeps `memory`.
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;

    // Bootstrap table first (migration v1 creates it, but a fresh database
    // needs it to record anything at all — CREATE IF NOT EXISTS makes both
    // paths safe).
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = (i + 1) as i64;
        if version <= current {
            continue;
        }
        conn.execute_batch(sql)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, now_ms()],
        )?;
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_exists(conn: &Connection, table: &str) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    #[test]
    fn init_creates_schema_v1() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();

        for table in [
            "schema_migrations",
            "open_repos",
            "recent_repos",
            "kv_settings",
            "favorites",
            "changelists",
            "commit_history",
        ] {
            assert!(table_exists(&conn, table), "table {table} missing");
        }
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn init_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();

        let versions: Vec<i64> = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(versions, vec![1]);
    }

    #[test]
    fn foreign_keys_pragma_enabled() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
    }
}
