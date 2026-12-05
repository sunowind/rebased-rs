//! Event forwarding: subscribes to `rebased-core` broadcast events and emits
//! them to the right `WebviewWindow` over the unified `rpc:evt` channel —
//! Wave 1, P0-C.
//!
//! Frozen event envelope (docs/CONTRACTS.md §3):
//! `listen('rpc:evt', (ev) => { scope: string, name: string, data: unknown })`
