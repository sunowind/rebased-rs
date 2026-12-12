//! Iterative conflict resolution controller — Wave 5, P4-B.
//! Submodules: `session` (per-file FileModel, Resolve All Simple, Accept &
//! Finish, ours/theirs reversal for Rebase/Stash/Shelf), `merge_window`
//! (:1/:2/:3 or stash/shelf revision reads + title generation).

mod merge_window;
mod session;

pub use merge_window::{
    bold_title, build_merge_init, default_merge_settings, fill, load_context_lines,
    load_merge_settings, sanitize_context_lines, save_context_lines, save_merge_settings,
    SessionContext, SessionDescription, CONTEXT_LINES_KEY, DEFAULT_CONTEXT_LINES, SETTINGS_KEY,
};
pub use session::{
    ConflictKind, ConflictRow, ConflictSessionSnapshot, ConflictsService, FileConflictState,
    FileResolution, FinishSessionOutcome, MergeComparison, ResolveSimpleSummary, SideStatus,
};
