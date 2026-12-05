//! wasm-bindgen thin wrapper over `rebased-merge`.
//!
//! Wave 5 (P4-A) exposes synchronous entry points here so that the web merge
//! editor can rebuild `MergeModel` inside CodeMirror 6 `StateField.update`
//! transactions (async IPC is not an option there). All exported functions that
//! surface intra-line character ranges must convert offsets to UTF-16 code
//! units before crossing the JS boundary (see docs/CONTRACTS.md §5).

use wasm_bindgen::prelude::*;

/// Placeholder export proving the cdylib builds; replaced by real bindings in
/// Wave 5 (P4-A).
#[wasm_bindgen]
pub fn rebased_merge_wasm_ready() -> bool {
    true
}
