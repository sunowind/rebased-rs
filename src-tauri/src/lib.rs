//! Tauri 2 macOS shell for Rebased-rs.
//!
//! Wave 1 (P0-C) owns the real implementation of every submodule declared
//! here; Wave 0 freezes only the wire contract (docs/CONTRACTS.md) and the
//! minimal compile-passing skeleton.

mod events;
mod menu;
mod rpc;
mod windows;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![rpc::rpc])
        .run(tauri::generate_context!())
        .expect("error while running Rebased-rs");
}
