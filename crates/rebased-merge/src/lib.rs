//! Pure Rust diff & 3-way merge algorithms (zero IO, compiles for native and
//! `wasm32-unknown-unknown`).
//!
//! Wave 5 (P4-A) ports, 1:1 with tests, from vs-idea-gittool `src/shared`:
//! - `intellij_diff` — `shared/intellijDiff.ts` (Reindexer + MyersLCS)
//! - `line_diff`     — `shared/lineDiff.ts`
//! - `resolve`       — `shared/mergeResolve.ts` (ByWordRt, ByCharRt, ChunkOptimizer, Magic Resolve)
//! - `model`         — `shared/mergeModel.ts` (MergeModel, on_user_edit, apply/append/ignore/magic)
//!
//! Boundary rules (see docs/CONTRACTS.md §5): line-level edits use 0-based
//! line numbers; intra-line character offsets in `resolve` are **UTF-16 code
//! units** (the unit the JS reference — and CodeMirror 6 — uses), so
//! `inner_differences_utf16` can cross the `rebased-merge-wasm` boundary
//! unchanged.

pub mod intellij_diff;
pub mod line_diff;
pub mod model;
pub mod resolve;

pub use intellij_diff::{build_changes, DiffChange};
pub use line_diff::{diff_lines, map_range_back, split_lines, unified_diff, DiffBlock};
pub use model::{
    build_merge_changes, build_merge_changes_default, initial_states, is_change, is_resolved,
    is_side_resolved, iterative_unprocessed_message, join_text, lines_content, normalize,
    split_text, status_text, unprocessed_message, update_range_on_modification, ChangeKind,
    ChangeState, IgnorePolicy, LineEdit, MergeChange, MergeModel, MergeStats, ModifiedRange, Side,
    Sides, SplitText, ThreeSide,
};
pub use resolve::{
    compare_words2, compare_words3, get_inline_chunks, inner_differences, inner_differences_utf16,
    is_punctuation, try_greedy_resolve, try_resolve, ComparisonPolicy, ConflictType, InlineChunk,
    InnerDifferences, Iterable2, MergeRange, Range, ResolveError,
};
