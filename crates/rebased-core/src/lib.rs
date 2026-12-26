//! Pure Rust Git business core — zero Tauri dependency, fully
//! integration-testable via TempDir real-repo tests.
//!
//! Public API surface frozen in Wave 0 (see docs/CONTRACTS.md §5):
//! - `error::CoreError` / `error::GitError` (+ cancelled marker)
//! - `env::ShellEnv`
//! - `exec::GitExecutor` (`new`, `run`, `subscribe_console`, `console_history`)
//! - `store::Store` (`open`, `list_open_repos`, `add_open_repo`, `remove_open_repo`,
//!   `list_recent_repos`, `get_kv`, `set_kv`)
//!
//! Module ownership for parallel waves:
//! - Wave 1 (P0-B): `error`, `env`, `exec`, `store`
//! - Wave 2 (P1-A): `repo` · (P1-B): `graph`, `log::{stream,filters}` · (P1-C): `log` rest
//! - Wave 3 (P2):   `commit`
//! - Wave 4 (P3):   `ops`
//! - Wave 5 (P4-B): `conflicts`

pub mod commit;
pub mod conflicts;
pub mod env;
pub mod error;
pub mod exec;
mod git_args;
pub mod graph;
pub mod log;
pub mod ops;
pub mod repo;
pub mod store;
