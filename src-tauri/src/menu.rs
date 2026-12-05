//! Native macOS menu bar + shortcuts (port of `ops/mainMenu.ts`) — Wave 1, P0-C.
//!
//! Frozen decisions (docs/PLAN.md §2.2 决策 D):
//! - Overlay title bar: top toolbar reserves 76px on the left for traffic
//!   lights; blank areas carry `data-tauri-drag-region`.
//! - Menu action model is shared with the Branches Popup action search.
