//! Branches, remotes, Update Project, history rewriting, worktrees, main menu
//! model — Wave 4, P3-A/P3-B (ports of the reference
//! `src/features/ops/{engine,branches,branchActions,remote,update,history,
//! worktrees,mainMenu}.ts`).
//!
//! - `engine`: conflict-aware operation runner (`OperationOutcome`), smart
//!   checkout / merge with a stash-based [`ChangesSaver`](engine::ChangesSaver),
//!   ongoing-operation control (abort / continue / skip) and shared git
//!   helpers (refs, validation, conflict contexts).
//! - `rebase_editor`: the pure interactive-rebase sequence editor
//!   (`run_rebase_editor`) plus todo builders for both the replace and the
//!   `--rebase-merges` transform mode.
//! - `history`: merge / rebase / interactive rebase / reset / cherry-pick /
//!   revert / undo / reword / fixup / squash / drop.
//! - `remote`: push (force-with-lease, tags, up-to, Push Rejected), fetch,
//!   pull, remotes, clone, init, unshallow.
//! - `update`: Update Project (merge / rebase / branch default, stash or
//!   shelve policy), reset to remote branch, force-pushed branch update.
//! - `branches`: the Branches tab state (`BranchesState`), ref action menus
//!   and all branch / tag actions.
//! - `worktrees`: `git worktree list --porcelain` parsing and the worktree
//!   actions.
//! - `main_menu`: the structured Git menu model shared by the native macOS
//!   MenuBar and the Branches popup "Search for actions".
//!
//! Test support lives in [`test_support`] (compiled for `cfg(test)` only):
//! real temporary git repositories and the sequence-editor wrapper.

pub mod branches;
pub mod engine;
pub mod history;
pub mod main_menu;
pub mod rebase_editor;
pub mod remote;
pub mod update;
pub mod worktrees;

#[cfg(test)]
pub mod test_support;
