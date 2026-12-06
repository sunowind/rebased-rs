// Prevents an additional console window on Windows in release; DO NOT REMOVE!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::Path;

use rebased_rs_lib::cli::{parse_args, Startup};

fn main() {
    // `--rebase-editor <spec-json> <todo-file>` (interactive rebase):
    // rewrite git's todo file and exit before the GUI starts, so the same
    // binary can be injected through GIT_SEQUENCE_EDITOR
    // (docs/CONTRACTS.md §6, `ops::rebase_editor::sequence_editor_command`).
    match parse_args(std::env::args()) {
        Ok(Startup::RebaseEditor {
            spec_path,
            todo_path,
        }) => {
            match rebased_core::ops::rebase_editor::run_rebase_editor(
                Path::new(&spec_path),
                Path::new(&todo_path),
            ) {
                Ok(()) => std::process::exit(0),
                Err(e) => {
                    eprintln!("rebased: --rebase-editor failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Ok(Startup::Gui { open_paths }) => rebased_rs_lib::run_with_paths(open_paths),
        Err(message) => {
            eprintln!("rebased: {message}");
            std::process::exit(1);
        }
    }
}
