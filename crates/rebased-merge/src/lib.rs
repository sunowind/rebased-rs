//! Pure Rust diff & 3-way merge algorithms (zero IO, compiles for native and
//! `wasm32-unknown-unknown`).
//!
//! Wave 5 (P4-A) ports, 1:1 with tests, from vs-idea-gittool `src/shared`:
//! - `intellij_diff` — `shared/intellijDiff.ts` (Reindexer + MyersLCS)
//! - `line_diff`     — `shared/lineDiff.ts`
//! - `resolve`       — `shared/mergeResolve.ts` (ByWordRt, ByCharRt, ChunkOptimizer, Magic Resolve)
//! - `model`        — `shared/mergeModel.ts` (MergeModel, on_user_edit, apply/append/ignore/magic)
//!
//! Boundary rules (see docs/CONTRACTS.md §5): line-level edits use 0-based line
//! numbers; intra-line character offsets are converted to UTF-16 code units only
//! at the `rebased-merge-wasm` boundary.

pub mod intellij_diff;
pub mod line_diff;
pub mod model;
pub mod resolve;
