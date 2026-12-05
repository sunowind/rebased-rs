//! SQLite persistence (rusqlite `bundled`) — Wave 1, P0-B.
//!
//! Schema v1 tables (see [`migrations`]): `schema_migrations`, `open_repos`,
//! `recent_repos`, `kv_settings`, `favorites`, `changelists`,
//! `commit_history`. The favorites / changelists / commit_history tables are
//! created now and exercised by later waves.
//!
//! Public surface (docs/CONTRACTS.md §5.2): [`Store::open`],
//! [`Store::open_in_memory`], [`Store::list_open_repos`],
//! [`Store::add_open_repo`], [`Store::remove_open_repo`],
//! [`Store::list_recent_repos`], [`Store::get_kv`], [`Store::set_kv`], plus
//! the `AppSettings` convenience wrappers [`Store::get_settings`] /
//! [`Store::save_settings`].

mod migrations;
mod state;

pub use migrations::SCHEMA_VERSION;
pub use state::{Store, DEFAULT_CONSOLE_LINE_LIMIT, SETTINGS_KV_KEY};
