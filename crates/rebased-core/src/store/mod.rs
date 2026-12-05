//! SQLite persistence (rusqlite `bundled`) + shelf on-disk directory management.
//! Schema v1: open repos, recent repos, favorites, changelists, commit
//! draft/history, per-repo log/UI settings, KV store. Public surface: `open`,
//! `list_open_repos`, `add_open_repo`, `remove_open_repo`, `list_recent_repos`,
//! `get_kv`, `set_kv` — Wave 1, P0-B.
//!
//! Submodules (`migrations`, `state`) land with P0-B.
