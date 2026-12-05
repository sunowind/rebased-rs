//! Window management: main window / standalone merge window (with the close
//! handshake) / standalone diff window — Wave 1, P0-C (merge handshake fully
//! lands in Wave 5, P4-B).
//!
//! Frozen merge-window close-requested handshake (docs/PLAN.md §2.2 决策 D):
//! 1. `CloseRequested` -> `api.prevent_close()`
//! 2. host emits `merge:closeRequested { sessionId }` to that window
//! 3. frontend invokes `rpc(merge:<sessionId>, 'flushAndClose', MergeFinish)`
//! 4. host persists progress ("Save and Close") then `window.destroy()`
//!
//! Window labels are frozen: `main`, `merge`, `diff` (they key the
//! capability set in `src-tauri/capabilities/default.json`).
