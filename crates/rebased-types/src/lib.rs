//! Shared protocol DTOs for Rebased-rs.
//!
//! Single source of truth for all cross-boundary types (Rust <-> JSON <-> TypeScript).
//! Export discipline (Wave 1, P0-A):
//! - `ts-rs` exports bindings during `cargo test -p rebased-types` into
//!   `web/src/types/generated.ts` (see `scripts/gen-types.sh` + CI drift gate).
//! - DTO naming: camelCase JSON via `#[serde(rename_all = "camelCase")]` +
//!   `#[ts(rename_all = "camelCase")]` where needed; field names stay identical
//!   on both sides.
//! - Timestamps / integers: use `u32`/`i32`/`f64`, or `i64`/`u64` guarded by
//!   `#[ts(type = "number")]` — never emit `bigint` (see docs/CONTRACTS.md).

pub mod branches;
pub mod commit;
pub mod git;
pub mod log;
pub mod merge;
pub mod ops;
pub mod rpc;
