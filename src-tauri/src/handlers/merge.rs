//! `merge:<winId>` scope: the standalone three-pane merge window
//! (docs/CONTRACTS.md §6).
//!
//! Methods: `getInit` (the `MergeInit` payload, continuing the saved
//! progress), `progress` (debounced checkpoint), `flushAndClose` (persist the
//! result and destroy the window — handshake step 3+4), `saveSettings`,
//! `compare` (standalone diff window between the stages) and
//! `compareClipboard`.

use rebased_types::MergeResult;
use rebased_types::{MergeFinish, MergeSettings};
use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, parse_value, str_field, to_json, unknown_method};
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest};
use crate::AppState;

/// Dispatches `merge:<winId>`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    win_id: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let entry = windows::merge_entry(state, win_id)?;
    let params = params.unwrap_or(Value::Null);
    match method {
        "getInit" => {
            let init = state
                .conflicts
                .open_file_merge(&entry.session_id, &entry.file_path)
                .await?;
            to_json(&init)
        }
        // Debounced checkpoints of the webview (`progress`) persist the
        // current result as "Save and Close" progress.
        "progress" => {
            let finish: MergeFinish = parse_value(params, "merge.progress")?;
            if finish.result != MergeResult::Cancel || finish.content_modified {
                state
                    .conflicts
                    .save_file_progress(&entry.session_id, &entry.file_path, finish)
                    .await?;
            }
            Ok(Value::Null)
        }
        // Handshake step 3+4: persist, then destroy the window.
        "flushAndClose" => {
            let finish: MergeFinish = parse_value(params, "merge.flushAndClose")?;
            state
                .conflicts
                .save_file_progress(&entry.session_id, &entry.file_path, finish)
                .await?;
            windows::destroy_merge_window(app, state, win_id);
            Ok(Value::Null)
        }
        "saveSettings" => {
            let settings: MergeSettings = parse_value(params, "merge.saveSettings")?;
            state.conflicts.save_merge_settings(&settings)?;
            Ok(Value::Null)
        }
        "compare" => {
            let mode = str_field(&params, "mode")
                .ok_or_else(|| invalid("merge.compare requires a mode"))?;
            let (before, after) = compare_revisions(&mode, is_reversed(state, &entry.root))?;
            windows::open_diff_window(
                app,
                &DiffWindowRequest::diff(&entry.root, &entry.file_path, &before, &after),
            )?;
            Ok(Value::Null)
        }
        // A text diff needs a file; the clipboard comparison has no window
        // in the frozen UI, so it reports the limitation instead of silently
        // doing nothing.
        "compareClipboard" => Err(crate::errors::unsupported(
            "merge.compareClipboard: comparing the selection with the clipboard needs a text diff window",
        )),
        other => Err(unknown_method(&format!("merge:{win_id}"), other)),
    }
}

/// Whether "yours" is git's stage 3 (a rebase / a reversed restore).
fn is_reversed(state: &AppState, root: &str) -> bool {
    state
        .repos
        .get(root)
        .map(|repo| {
            repo.detect_operation() == rebased_types::OngoingOperation::Rebase
        })
        .unwrap_or(false)
}

/// Stage revisions of a `compare` mode: `:1` = base, stage 2 = ours
/// (left/yours), stage 3 = theirs (right), `WORKTREE` = the result.
pub fn compare_revisions(mode: &str, reversed: bool) -> Result<(String, String), RpcError> {
    let (ours, theirs) = if reversed { (":3", ":2") } else { (":2", ":3") };
    let pair = match mode {
        "left-right" => (ours, theirs),
        "base-left" => (":1", ours),
        "base-right" => (":1", theirs),
        "base-result" => (":1", "WORKTREE"),
        "left-result" => (ours, "WORKTREE"),
        "result-right" => ("WORKTREE", theirs),
        other => return Err(invalid(format!("unknown compare mode {other:?}"))),
    };
    Ok((pair.0.to_string(), pair.1.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compare_modes_map_onto_the_conflict_stages() {
        assert_eq!(
            compare_revisions("left-right", false).unwrap(),
            (":2".into(), ":3".into())
        );
        // During a rebase "yours" is stage 3.
        assert_eq!(
            compare_revisions("left-right", true).unwrap(),
            (":3".into(), ":2".into())
        );
        assert_eq!(
            compare_revisions("base-result", false).unwrap(),
            (":1".into(), "WORKTREE".into())
        );
        assert_eq!(
            compare_revisions("left-result", false).unwrap(),
            (":2".into(), "WORKTREE".into())
        );
        assert_eq!(
            compare_revisions("result-right", false).unwrap(),
            ("WORKTREE".into(), ":3".into())
        );
        assert!(compare_revisions("nope", false).is_err());
    }

    #[test]
    fn merge_finish_parses_the_frozen_shape() {
        let finish: MergeFinish = serde_json::from_value(json!({
            "result": "RESOLVED",
            "lines": ["a", "b"],
            "states": [],
            "contentModified": true,
        }))
        .unwrap();
        assert_eq!(finish.result, MergeResult::Resolved);
        assert_eq!(finish.lines.len(), 2);
        assert!(finish.content_modified);
    }
}
