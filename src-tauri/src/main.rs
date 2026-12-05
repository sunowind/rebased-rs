// Prevents an additional console window on Windows in release; DO NOT REMOVE!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // `--rebase-editor` early-exit submode (Wave 4, P3-B):
    //   rebased --rebase-editor <spec-json> <todo-file>
    // rewrites the interactive-rebase todo (replace mode, or transform mode for
    // `--rebase-merges` which preserves git-generated label/reset/merge lines)
    // and exits before the GUI starts, so it can be injected via
    // GIT_SEQUENCE_EDITOR without shipping a second helper binary.
    // Implemented against docs/CONTRACTS.md §6; until then we fall through to
    // the normal GUI path.
    rebased_rs_lib::run()
}
