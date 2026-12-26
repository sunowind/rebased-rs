//! SQLite schema migrations — Wave 1, P0-B.
//!
//! Schema v2 (docs/CONTRACTS.md §5.2): `schema_migrations`, `open_repos`,
//! `recent_repos`, `kv_settings`. v1 additionally created `favorites`,
//! `changelists` and `commit_history` for later waves; nothing ever read or
//! wrote them, so v2 drops them (`DROP TABLE IF EXISTS`) and upgrades old
//! databases in place. All statements are `IF [NOT] EXISTS` so re-running a
//! migration is a no-op. Per-connection pragmas: `journal_mode = WAL`
//! (persistent), `foreign_keys = ON`.

use rusqlite::Connection;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current schema version this build understands.
pub const SCHEMA_VERSION: i64 = 2;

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
    // v2 — drop the never-used favorites / changelists / commit_history
    // tables of v1 (no code path ever read or wrote them).
    "
    DROP TABLE IF EXISTS favorites;
    DROP TABLE IF EXISTS changelists;
    DROP TABLE IF EXISTS commit_history;
    ",
];

/// Applies pragmas and migrates the connection up to [`SCHEMA_VERSION`].
/// Idempotent: already-applied versions are skipped.
pub fn init(conn: &Connection) -> Result<(), crate::error::CoreError> {
    // WAL is persistent; on `:memory:` databases SQLite keeps `memory`.
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;",
    )?;
    let conn =
        rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;

    // Bootstrap table first (migration v1 creates it, but a fresh database
    // needs it to record anything at all — CREATE IF NOT EXISTS makes both
    // paths safe).
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    let current: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    if current > SCHEMA_VERSION {
        return Err(crate::error::CoreError::Invalid(format!(
            "Database schema version {current} is newer than supported version {SCHEMA_VERSION}"
        )));
    }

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
    conn.commit()?;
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

    #[test]
    fn rejects_newer_schema_and_rolls_back_failed_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch("INSERT INTO schema_migrations VALUES (1,0);
            CREATE TRIGGER fail BEFORE INSERT ON schema_migrations BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        assert!(init(&conn).is_err());
        assert!(table_exists(&conn, "favorites"));
        assert_eq!(max_version(&conn), 1);
        conn.execute_batch("DROP TRIGGER fail; UPDATE schema_migrations SET version=999;")
            .unwrap();
        assert!(init(&conn).unwrap_err().to_string().contains("999"));
        assert_eq!(
            conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            5000
        );
    }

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

    fn max_version(conn: &Connection) -> i64 {
        conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn applied_versions(conn: &Connection) -> Vec<i64> {
        conn.prepare("SELECT version FROM schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn init_creates_schema_v2() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();

        for table in [
            "schema_migrations",
            "open_repos",
            "recent_repos",
            "kv_settings",
        ] {
            assert!(table_exists(&conn, table), "table {table} missing");
        }
        assert_eq!(max_version(&conn), SCHEMA_VERSION);
        assert_eq!(SCHEMA_VERSION, 2);
    }

    #[test]
    fn init_drops_the_dead_v1_tables() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();

        for table in ["favorites", "changelists", "commit_history"] {
            assert!(!table_exists(&conn, table), "dead table {table} survived");
        }
    }

    #[test]
    fn init_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();

        assert_eq!(applied_versions(&conn), vec![1, 2]);
    }

    /// An existing v1 database (tables + rows, recorded migration) upgrades in
    /// place: the live tables keep their data and the dead tables go away.
    #[test]
    fn upgrades_a_v1_database_without_losing_settings() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, 0)",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO kv_settings (key, value_json, updated_at) VALUES ('app', '{\"theme\":\"dark\"}', 1);
             INSERT INTO open_repos (root, name, sort_order, opened_at) VALUES ('/r', 'r', 0, 1);
             INSERT INTO favorites (repo_root, ref_full_name) VALUES ('/r', 'refs/heads/main');
             INSERT INTO changelists (id, repo_root, name, comment, is_default, files_json, updated_at)
                 VALUES ('c1', '/r', 'Default', NULL, 1, '[]', 1);
             INSERT INTO commit_history (repo_root, message, created_at) VALUES ('/r', 'msg', 1);",
        )
        .unwrap();

        init(&conn).unwrap();

        assert_eq!(max_version(&conn), 2);
        let value: String = conn
            .query_row(
                "SELECT value_json FROM kv_settings WHERE key = 'app'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, "{\"theme\":\"dark\"}");
        let repos: i64 = conn
            .query_row("SELECT COUNT(*) FROM open_repos", [], |r| r.get(0))
            .unwrap();
        assert_eq!(repos, 1);
        for table in ["favorites", "changelists", "commit_history"] {
            assert!(!table_exists(&conn, table), "dead table {table} survived");
        }

        // A second boot on the upgraded database changes nothing.
        init(&conn).unwrap();
        assert_eq!(applied_versions(&conn), vec![1, 2]);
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
