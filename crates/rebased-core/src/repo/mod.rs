//! Repository model & FSEvents watching — Wave 2, P1-A.
//!
//! Submodules:
//! - `paths` — realpath / symlink-aware path resolution (port of `src/git/paths.ts`).
//! - `status` — `git status --porcelain=v2 -z` parsing.
//! - `refs` — `for-each-ref` / `remote -v` / `stash list` parsing.
//! - `watcher` — `notify` (FSEvents on macOS) with noise filtering.
//! - `repository` — cached repository state, batch/refresh debounce,
//!   ongoing-operation detection.
//! - `manager` — multi-repository management & directory scan.

mod manager;
mod paths;
mod refs;
mod repository;
mod status;
mod watcher;

pub use manager::{find_nested_git_dirs, RepositoryManager};
pub use paths::{
    file_candidates, is_inside, lexical_absolute, path_relative, relative_to_root,
    resolve_directory_path,
};
pub use refs::{parse_for_each_ref, parse_remotes, parse_stashes};
pub use repository::{RepoChangeEvent, Repository};
pub use status::{parse_status_v2, StatusSnapshot};
pub use watcher::RepoWatcher;
