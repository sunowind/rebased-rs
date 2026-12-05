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
//! Window labels are frozen (docs/CONTRACTS.md §5.3): the main window is
//! `"main"`; merge / diff windows are labeled by prefix + instance id so the
//! RPC router can map `merge:<sessionId>` events onto the right window.
//!
//! Settings / theme payloads are `serde_json` values because
//! `rebased-types` is not a direct dependency of the shell crate; the wire
//! shapes are frozen by docs/CONTRACTS.md §3/§4 and asserted by the tests.

use serde_json::{json, Value};
use tauri::WebviewWindow;

/// Label of the main workbench window (frozen in `tauri.conf.json`).
pub const MAIN_WINDOW: &str = "main";
/// Label prefix of standalone merge windows (`merge-<sessionId>`).
/// Window creation lands in Wave 5 (P4-B); the label grammar is frozen now.
#[allow(dead_code)]
pub const MERGE_WINDOW_PREFIX: &str = "merge-";
/// Label prefix of standalone diff windows (`diff-<windowId>`).
#[allow(dead_code)]
pub const DIFF_WINDOW_PREFIX: &str = "diff-";

/// Label of the merge window hosting `session_id` (docs/CONTRACTS.md §2.3).
#[allow(dead_code)]
pub fn merge_window_label(session_id: &str) -> String {
    format!("{MERGE_WINDOW_PREFIX}{session_id}")
}

/// Label of the standalone diff window with `window_id`.
#[allow(dead_code)]
pub fn diff_window_label(window_id: &str) -> String {
    format!("{DIFF_WINDOW_PREFIX}{window_id}")
}

/// Resolves the effective theme of `window` under `settings.themeMode`
/// (docs/CONTRACTS.md §4): `auto` follows the system theme reported by the
/// window, `light` / `dark` force the fixed class. `settings` is the
/// serialized `AppSettings` object (`{ gitPath, themeMode, consoleLineLimit }`).
pub fn resolve_theme_data(window: &WebviewWindow, settings: &Value) -> Value {
    let system_dark = window
        .theme()
        .map(|theme| theme == tauri::Theme::Dark)
        // The IDE-like dark look is the default when the theme is unknown.
        .unwrap_or(true);
    let mode = settings["themeMode"].as_str().unwrap_or("auto");
    theme_data_for(mode, system_dark)
}

/// Pure core of [`resolve_theme_data`]: the `app/theme` payload
/// `{ themeClass: 'ij-dark' | 'ij-light', dark: boolean }`
/// (docs/CONTRACTS.md §3) from the theme preference and system dark flag.
pub fn theme_data_for(mode: &str, system_dark: bool) -> Value {
    let dark = match mode {
        "light" => false,
        "dark" => true,
        // `auto` (and any unexpected value) follows the system.
        _ => system_dark,
    };
    json!({
        "themeClass": if dark { "ij-dark" } else { "ij-light" },
        "dark": dark,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_follows_the_system_theme() {
        // docs/CONTRACTS.md §4: `themeMode: "auto"` follows the system.
        assert_eq!(
            theme_data_for("auto", true),
            json!({ "themeClass": "ij-dark", "dark": true })
        );
        assert_eq!(
            theme_data_for("auto", false),
            json!({ "themeClass": "ij-light", "dark": false })
        );
    }

    #[test]
    fn forced_modes_ignore_the_system_theme() {
        assert_eq!(
            theme_data_for("light", true),
            json!({ "themeClass": "ij-light", "dark": false })
        );
        assert_eq!(
            theme_data_for("dark", false),
            json!({ "themeClass": "ij-dark", "dark": true })
        );
    }

    #[test]
    fn window_labels_follow_the_frozen_prefixes() {
        // The frozen wire scope syntax (docs/CONTRACTS.md §2.3) keys merge
        // sessions onto window labels: `merge:<sessionId>` -> `merge-<sessionId>`.
        assert_eq!(MAIN_WINDOW, "main");
        assert_eq!(merge_window_label("s1"), "merge-s1");
        assert_eq!(diff_window_label("w2"), "diff-w2");
        assert!(merge_window_label("s1").starts_with(MERGE_WINDOW_PREFIX));
        assert!(diff_window_label("w2").starts_with(DIFF_WINDOW_PREFIX));
    }
}
