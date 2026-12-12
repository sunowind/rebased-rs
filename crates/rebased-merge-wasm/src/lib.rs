//! wasm-bindgen thin wrapper over `rebased-merge`.
//!
//! Wave 5 (P4-A2) exposes the whole synchronous merge algorithm surface to
//! the web merge editor (`web/src/merge`): CodeMirror 6 `StateField.update`
//! recomputes the change states, `MergeController` runs merge commands and
//! `DiffViewer` draws line diffs. Every entry point is a pure function over
//! JSON strings with the frozen camelCase wire contract
//! (docs/CONTRACTS.md §1.4): line numbers are 0-based, intra-line offsets
//! are UTF-16 code units (docs/CONTRACTS.md §5), and invalid input returns
//! a readable JS error instead of panicking.
//!
//! The mapping to the reference TS (`vs-idea-gittool` `src/webview/merge`):
//! - `create_merge_model`  — `MergeController` constructor + `MergeModel.create`
//! - `apply_user_edits`    — `engine.ts` `modelExtension` update loop
//!   (`iterChanges` edits, applied bottom-up)
//! - `run_merge_command`   — `engine.ts` `runCommand` (snapshot in, line
//!   edits + new states out)
//! - `compute_inner_differences` — `controller.ts` `refresh` word highlights
//! - `compute_line_diff`   — DiffViewer line blocks
//! - `join_text_with_eol`  — `MergeController` result write-back

use rebased_merge::{
    diff_lines, inner_differences_utf16, join_text, split_lines, split_text, ChangeState,
    ComparisonPolicy, IgnorePolicy, LineEdit, MergeChange, MergeModel, Side, Sides, ThreeSide,
};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

// ---------------------------------------------------------------- wire DTOs

/// The three revisions, as split by [`split_text`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SidesDto {
    base: Vec<String>,
    left: Vec<String>,
    right: Vec<String>,
}

/// Result of [`create_merge_model`]: everything the editor needs to boot.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateModelDto {
    crlf: bool,
    sides: SidesDto,
    changes: Vec<MergeChange>,
    lines: Vec<String>,
    states: Vec<ChangeState>,
    content_modified: bool,
}

/// A snapshot of the result editor: the input of [`run_merge_command`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotDto {
    changes: Vec<MergeChange>,
    sides: SidesDto,
    lines: Vec<String>,
    states: Vec<ChangeState>,
    #[serde(default)]
    content_modified: bool,
}

/// One user edit of the result document (CodeMirror `iterChanges`):
/// old lines `[line1, line2)` shifted by `shift`, given against the document
/// **before** the whole batch.
#[derive(Debug, Deserialize)]
struct UserEditDto {
    line1: i64,
    line2: i64,
    shift: i64,
}

/// Result of [`run_merge_command`]: the line edits to replay in the editor
/// plus the new model state.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandResultDto {
    edits: Vec<LineEdit>,
    lines: Vec<String>,
    states: Vec<ChangeState>,
    content_modified: bool,
    resolved_count: usize,
}

/// Word-level inner differences (UTF-16 code unit ranges per side).
#[derive(Debug, PartialEq, Eq, Serialize)]
struct InnerDifferencesDto {
    left: Vec<(usize, usize)>,
    base: Vec<(usize, usize)>,
    right: Vec<(usize, usize)>,
}

/// A changed region of a two-way line diff: old `[a0, a1)` -> new `[b0, b1)`.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct DiffBlockDto {
    a0: usize,
    a1: usize,
    b0: usize,
    b1: usize,
}

// ---------------------------------------------------------------- commands

/// `MergeController`'s merge commands (`MergeThreesideViewer.
/// executeMergeCommand`), as a `kind`-tagged camelCase enum.
///
/// `append` (a.k.a. `resolve`) is the Ctrl+click "resolve the whole change"
/// flag of the TS reference; the model itself decides replace vs append from
/// the oneside state. `resetChange`'s `force` matches the TS default `false`.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum MergeCommand {
    IgnoreChange {
        index: usize,
        side: Side,
        #[serde(default)]
        resolve: bool,
    },
    ReplaceChange {
        index: usize,
        side: Side,
        #[serde(default, alias = "resolve")]
        append: bool,
    },
    ResolveChangeAuto {
        index: usize,
    },
    ApplyNonConflicted {
        #[serde(default)]
        side: Option<ThreeSide>,
    },
    ResolveAllAuto,
    AcceptSide {
        side: Side,
    },
    ResetAll,
    ResetChange {
        index: usize,
        #[serde(default)]
        force: bool,
    },
    MarkResolved {
        index: usize,
    },
    MarkAllResolved,
}

// ---------------------------------------------------------------- helpers

/// Errors cross the JS boundary as plain strings (readable, never a panic);
/// the `#[wasm_bindgen]` wrappers turn them into `JsValue`s.
fn js_err(msg: impl std::fmt::Display) -> String {
    msg.to_string()
}

fn parse_ignore_policy(s: &str) -> Result<IgnorePolicy, String> {
    match s {
        "none" => Ok(IgnorePolicy::None),
        "trim" => Ok(IgnorePolicy::Trim),
        "whitespace" => Ok(IgnorePolicy::Whitespace),
        other => Err(js_err(format!(
            "unknown ignore policy '{other}' (expected none | trim | whitespace)"
        ))),
    }
}

/// The word-comparison policy of the TS reference: `'default'` /
/// `'ignoreWhitespaces'` (`'none'` / `'whitespace'` accepted as aliases of
/// the merge settings' names).
fn parse_comparison_policy(s: &str) -> Result<ComparisonPolicy, String> {
    match s {
        "default" | "none" => Ok(ComparisonPolicy::Default),
        "ignoreWhitespaces" | "whitespace" => Ok(ComparisonPolicy::IgnoreWhitespaces),
        other => Err(js_err(format!(
            "unknown ignore policy '{other}' (expected default | ignoreWhitespaces)"
        ))),
    }
}

fn check_range(range: (usize, usize), len: usize, what: &str) -> Result<(), String> {
    if range.0 > range.1 || range.1 > len {
        return Err(js_err(format!(
            "change {what} range [{}, {}) is invalid for {} line(s)",
            range.0, range.1, len
        )));
    }
    Ok(())
}

/// Checks that `changes` / `sides` / `states` describe one consistent model,
/// so no later index or splice can panic.
fn validate_parts(
    changes: &[MergeChange],
    sides: &SidesDto,
    states: &[ChangeState],
) -> Result<(), String> {
    if states.len() != changes.len() {
        return Err(js_err(format!(
            "changes ({} entries) and states ({} entries) have different lengths",
            changes.len(),
            states.len()
        )));
    }
    for (i, c) in changes.iter().enumerate() {
        if c.index != i {
            return Err(js_err(format!(
                "change at position {i} has index {} (expected {i})",
                c.index
            )));
        }
        check_range(c.base, sides.base.len(), "base")?;
        check_range(c.left, sides.left.len(), "left")?;
        check_range(c.right, sides.right.len(), "right")?;
    }
    Ok(())
}

/// Checks that a change index can be used to index the model.
fn check_index(index: usize, len: usize) -> Result<(), String> {
    if index >= len {
        return Err(js_err(format!(
            "change index {index} is out of range ({} change(s))",
            len
        )));
    }
    Ok(())
}

fn build_model(snapshot: SnapshotDto) -> Result<MergeModel, String> {
    validate_parts(&snapshot.changes, &snapshot.sides, &snapshot.states)?;
    for (i, s) in snapshot.states.iter().enumerate() {
        if s.start < 0 || s.start > s.end || s.end > snapshot.lines.len() as i64 {
            return Err(js_err(format!(
                "state {i} has an invalid range [{}, {}) for {} result line(s)",
                s.start,
                s.end,
                snapshot.lines.len()
            )));
        }
    }
    let sides = snapshot.sides;
    Ok(MergeModel {
        changes: snapshot.changes,
        sides: Sides {
            base: sides.base,
            left: sides.left,
            right: sides.right,
        },
        lines: snapshot.lines,
        states: snapshot.states,
        edits: Vec::new(),
        content_modified: snapshot.content_modified,
    })
}

// ---------------------------------------------------------------- exports

/// Splits the three revisions (CRLF preserved), builds the merge model and
/// returns `{ crlf, sides, changes, lines, states, contentModified }`.
///
/// `ignore_policy`: `'none' | 'trim' | 'whitespace'`.
#[wasm_bindgen]
pub fn create_merge_model(
    base_text: &str,
    left_text: &str,
    right_text: &str,
    ignore_policy: &str,
) -> Result<String, JsValue> {
    create_merge_model_impl(base_text, left_text, right_text, ignore_policy)
        .map_err(|e| JsValue::from_str(&e))
}

fn create_merge_model_impl(
    base_text: &str,
    left_text: &str,
    right_text: &str,
    ignore_policy: &str,
) -> Result<String, String> {
    let policy = parse_ignore_policy(ignore_policy)?;
    let b = split_text(base_text);
    let l = split_text(left_text);
    let r = split_text(right_text);
    let model = MergeModel::create(&b.lines, &l.lines, &r.lines, policy);
    let dto = CreateModelDto {
        crlf: b.crlf || l.crlf || r.crlf,
        sides: SidesDto {
            base: model.sides.base.clone(),
            left: model.sides.left.clone(),
            right: model.sides.right.clone(),
        },
        changes: model.changes.clone(),
        lines: model.lines.clone(),
        states: model.states.clone(),
        content_modified: model.content_modified,
    };
    serde_json::to_string(&dto).map_err(|e| {
        js_err(format!(
            "createMergeModel: failed to serialize the model: {e}"
        ))
    })
}

/// Applies a batch of user edits (CodeMirror `iterChanges`, ascending) to the
/// change states. Every edit's coordinates must be given against the document
/// **before** the batch; they are applied bottom-up so multi-cursor input
/// keeps the line numbers valid. Returns the updated `ChangeState[]`.
#[wasm_bindgen]
pub fn apply_user_edits(
    changes_json: &str,
    sides_json: &str,
    states_json: &str,
    edits_json: &str,
) -> Result<String, JsValue> {
    apply_user_edits_impl(changes_json, sides_json, states_json, edits_json)
        .map_err(|e| JsValue::from_str(&e))
}

fn apply_user_edits_impl(
    changes_json: &str,
    sides_json: &str,
    states_json: &str,
    edits_json: &str,
) -> Result<String, String> {
    let changes: Vec<MergeChange> = serde_json::from_str(changes_json)
        .map_err(|e| js_err(format!("applyUserEdits: invalid changes JSON: {e}")))?;
    let sides: SidesDto = serde_json::from_str(sides_json)
        .map_err(|e| js_err(format!("applyUserEdits: invalid sides JSON: {e}")))?;
    let states: Vec<ChangeState> = serde_json::from_str(states_json)
        .map_err(|e| js_err(format!("applyUserEdits: invalid states JSON: {e}")))?;
    let edits: Vec<UserEditDto> = serde_json::from_str(edits_json)
        .map_err(|e| js_err(format!("applyUserEdits: invalid edits JSON: {e}")))?;
    validate_parts(&changes, &sides, &states)?;
    let mut model = MergeModel {
        changes,
        sides: Sides {
            base: sides.base,
            left: sides.left,
            right: sides.right,
        },
        // on_user_edit only reads `changes` and `states`; the caller mutates
        // the document itself (engine.ts `modelExtension` passes [] too).
        lines: Vec::new(),
        states,
        edits: Vec::new(),
        content_modified: false,
    };
    for (i, e) in edits.iter().enumerate() {
        if e.line1 < 0 || e.line2 < e.line1 || e.shift < e.line1 - e.line2 {
            return Err(js_err(format!(
                "applyUserEdits: invalid edit at index {i} (line1={}, line2={}, shift={})",
                e.line1, e.line2, e.shift
            )));
        }
    }
    let batch: Vec<(i64, i64, i64)> = edits.iter().map(|e| (e.line1, e.line2, e.shift)).collect();
    model.apply_user_edits(&batch);
    serde_json::to_string(&model.states).map_err(|e| {
        js_err(format!(
            "applyUserEdits: failed to serialize the states: {e}"
        ))
    })
}

/// Runs one merge command on a snapshot
/// `{ changes, sides, lines, states, contentModified }` and returns
/// `{ edits, lines, states, contentModified, resolvedCount }`.
///
/// `cmd_json` is a `kind`-tagged camelCase object:
/// `ignoreChange { index, side }` · `replaceChange { index, side, append? }`
/// · `resolveChangeAuto { index }` · `applyNonConflicted { side? }` ·
/// `resolveAllAuto` · `acceptSide { side }` · `resetAll` ·
/// `resetChange { index }`.
#[wasm_bindgen]
pub fn run_merge_command(snapshot_json: &str, cmd_json: &str) -> Result<String, JsValue> {
    run_merge_command_impl(snapshot_json, cmd_json).map_err(|e| JsValue::from_str(&e))
}

fn run_merge_command_impl(snapshot_json: &str, cmd_json: &str) -> Result<String, String> {
    let snapshot: SnapshotDto = serde_json::from_str(snapshot_json)
        .map_err(|e| js_err(format!("runMergeCommand: invalid snapshot JSON: {e}")))?;
    let cmd: MergeCommand = serde_json::from_str(cmd_json)
        .map_err(|e| js_err(format!("runMergeCommand: invalid command JSON: {e}")))?;
    let n = snapshot.changes.len();
    let mut model = build_model(snapshot)?;
    match cmd {
        MergeCommand::IgnoreChange {
            index,
            side,
            resolve,
        } => {
            check_index(index, n)?;
            model.ignore_change(index, side, resolve);
        }
        MergeCommand::ReplaceChange {
            index,
            side,
            append,
        } => {
            check_index(index, n)?;
            model.replace_change(index, side, append);
        }
        MergeCommand::ResolveChangeAuto { index } => {
            check_index(index, n)?;
            model.resolve_change_automatically(index, ThreeSide::Base);
        }
        MergeCommand::ApplyNonConflicted { side } => {
            model.apply_non_conflicted_changes(side.unwrap_or(ThreeSide::Base));
        }
        MergeCommand::ResolveAllAuto => {
            model.resolve_all_changes_automatically();
        }
        MergeCommand::AcceptSide { side } => {
            model.accept_revision_for_side(side);
        }
        MergeCommand::ResetAll => {
            model.reset_all_changes();
        }
        MergeCommand::ResetChange { index, force } => {
            check_index(index, n)?;
            model.reset_resolved_change(index, force);
        }
        MergeCommand::MarkResolved { index } => {
            check_index(index, n)?;
            model.mark_resolved(index);
        }
        MergeCommand::MarkAllResolved => {
            model.mark_all_changes_resolved();
        }
    }
    let edits = model.take_edits();
    let result = CommandResultDto {
        edits,
        lines: model.lines.clone(),
        states: model.states.clone(),
        content_modified: model.content_modified,
        resolved_count: model.resolved_count(),
    };
    serde_json::to_string(&result).map_err(|e| {
        js_err(format!(
            "runMergeCommand: failed to serialize the result: {e}"
        ))
    })
}

/// Word-level inner differences of one change:
/// `{ left: [[s, e]], base: [[s, e]], right: [[s, e]] }` with **UTF-16 code
/// unit** offsets (docs/CONTRACTS.md §5).
///
/// `ignore_policy`: `'default' | 'ignoreWhitespaces'` (the merge settings'
/// `'none'` / `'whitespace'` are accepted as aliases).
#[wasm_bindgen]
pub fn compute_inner_differences(
    base: &str,
    left: &str,
    right: &str,
    ignore_policy: &str,
) -> Result<String, JsValue> {
    compute_inner_differences_impl(base, left, right, ignore_policy)
        .map_err(|e| JsValue::from_str(&e))
}

fn compute_inner_differences_impl(
    base: &str,
    left: &str,
    right: &str,
    ignore_policy: &str,
) -> Result<String, String> {
    let policy = parse_comparison_policy(ignore_policy)?;
    let d = inner_differences_utf16(left, base, right, policy);
    let dto = InnerDifferencesDto {
        left: d.left,
        base: d.base,
        right: d.right,
    };
    serde_json::to_string(&dto)
        .map_err(|e| js_err(format!("computeInnerDifferences: failed to serialize: {e}")))
}

/// Line diff for the DiffViewer: `[{ a0, a1, b0, b1 }]` blocks in order
/// (old `[a0, a1)` replaced by new `[b0, b1)`, 0-based).
#[wasm_bindgen]
pub fn compute_line_diff(left_text: &str, right_text: &str) -> Result<String, JsValue> {
    compute_line_diff_impl(left_text, right_text).map_err(|e| JsValue::from_str(&e))
}

fn compute_line_diff_impl(left_text: &str, right_text: &str) -> Result<String, String> {
    let a = split_lines(left_text);
    let b = split_lines(right_text);
    let blocks: Vec<DiffBlockDto> = diff_lines(&a, &b)
        .into_iter()
        .map(|x| DiffBlockDto {
            a0: x.a0,
            a1: x.a1,
            b0: x.b0,
            b1: x.b1,
        })
        .collect();
    serde_json::to_string(&blocks)
        .map_err(|e| js_err(format!("computeLineDiff: failed to serialize: {e}")))
}

/// Joins result lines back into a document, restoring CRLF when `crlf` is
/// set (the inverse of the split inside [`create_merge_model`]).
#[wasm_bindgen]
pub fn join_text_with_eol(lines_json: &str, crlf: bool) -> Result<String, JsValue> {
    join_text_with_eol_impl(lines_json, crlf).map_err(|e| JsValue::from_str(&e))
}

fn join_text_with_eol_impl(lines_json: &str, crlf: bool) -> Result<String, String> {
    let lines: Vec<String> = serde_json::from_str(lines_json)
        .map_err(|e| js_err(format!("joinTextWithEol: invalid lines JSON: {e}")))?;
    Ok(join_text(&lines, crlf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn created_with(base: &str, left: &str, right: &str, policy: &str) -> Value {
        let out = create_merge_model_impl(base, left, right, policy).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    fn created(base: &str, left: &str, right: &str) -> Value {
        created_with(base, left, right, "none")
    }

    fn snapshot_of(model: &Value) -> String {
        json!({
            "changes": model["changes"],
            "sides": model["sides"],
            "lines": model["lines"],
            "states": model["states"],
            "contentModified": model["contentModified"],
        })
        .to_string()
    }

    /// Runs `cmd` on `model` and returns the parsed result (the caller feeds
    /// `result["lines"]` / `result["states"]` back in for chained commands).
    fn run(model: &Value, cmd: &Value) -> Value {
        let out = run_merge_command_impl(&snapshot_of(model), &cmd.to_string()).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    /// Chains a second command: takes the previous command result plus the
    /// unchanged `changes`/`sides` of the original model.
    fn run_chained(model: &Value, prev: &Value, cmd: &Value) -> Value {
        let snap = json!({
            "changes": model["changes"],
            "sides": model["sides"],
            "lines": prev["lines"],
            "states": prev["states"],
            "contentModified": prev["contentModified"],
        });
        let out = run_merge_command_impl(&snap.to_string(), &cmd.to_string()).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    fn err_message(r: Result<String, String>) -> String {
        match r {
            Err(msg) => msg,
            Ok(_) => panic!("expected an error"),
        }
    }

    // ---------------------------------------------------------------- create

    #[test]
    fn create_returns_the_frozen_camelcase_contract() {
        let v = created("a\nb\nc", "a\nB\nc", "a\nb\nc");
        assert_eq!(v["crlf"], json!(false));
        assert_eq!(v["sides"]["base"], json!(["a", "b", "c"]));
        assert_eq!(v["sides"]["left"], json!(["a", "B", "c"]));
        assert_eq!(v["sides"]["right"], json!(["a", "b", "c"]));
        assert_eq!(v["lines"], json!(["a", "b", "c"]));
        assert_eq!(v["contentModified"], json!(false));
        // The one change: b -> B on the left (1 change, no conflicts).
        assert_eq!(
            v["changes"],
            json!([{
                "index": 0, "base": [1, 2], "left": [1, 2], "right": [1, 2],
                "kind": "modified", "leftChange": true, "rightChange": false,
                "canResolve": false,
            }])
        );
        assert_eq!(
            v["states"],
            json!([{
                "start": 1, "end": 2, "resolvedLeft": false,
                "resolvedRight": false, "oneside": false,
            }])
        );
    }

    #[test]
    fn create_keeps_crlf_and_trailing_newline_roundtrips() {
        let v = created("a\r\nb\r\n", "a\r\nB\r\n", "a\r\nb\r\n");
        assert_eq!(v["crlf"], json!(true));
        // splitText: a trailing newline is a last empty line.
        assert_eq!(v["lines"], json!(["a", "b", ""]));
        let lines = v["lines"].to_string();
        let out = join_text_with_eol_impl(&lines, true).unwrap();
        assert_eq!(out, "a\r\nb\r\n");
        let out = join_text_with_eol_impl(&lines, false).unwrap();
        assert_eq!(out, "a\nb\n");
    }

    #[test]
    fn create_applies_the_whitespace_policy() {
        // Trailing-space-only edits are not changes under 'whitespace'.
        let v = created_with("a\nb \nc", "a\nb\nc", "a\nb \nc", "whitespace");
        assert_eq!(v["changes"], json!([]));
        // ... but they are under 'none'.
        let v = created_with("a\nb \nc", "a\nb\nc", "a\nb \nc", "none");
        assert_eq!(v["changes"][0]["kind"], json!("modified"));
    }

    #[test]
    fn create_rejects_unknown_policies_readably() {
        let msg = err_message(create_merge_model_impl("a", "a", "a", "tabs"));
        assert!(msg.contains("unknown ignore policy 'tabs'"), "{msg}");
    }

    // ---------------------------------------------------------------- user edits

    #[test]
    fn user_edits_batch_applies_ascending_input_bottom_up() {
        // Same scenario as the rebased-merge golden test: the user deletes
        // line 0 and lines 2..5 of "a,b,c,d,e" in one batch, keeping only
        // "b"; the modified change (C,D) must collapse after "b".
        let v = created("a\nb\nc\nd\ne", "a\nb\nC\nD\ne", "a\nb\nc\nd\ne");
        let out = apply_user_edits_impl(
            &v["changes"].to_string(),
            &v["sides"].to_string(),
            &v["states"].to_string(),
            r#"[{"line1":0,"line2":1,"shift":-1},{"line1":2,"line2":5,"shift":-3}]"#,
        )
        .unwrap();
        let states: Vec<Value> = serde_json::from_str(&out).unwrap();
        assert_eq!(
            states[0],
            json!({"start": 1, "end": 1, "resolvedLeft": false, "resolvedRight": false, "oneside": false})
        );
    }

    #[test]
    fn user_edit_resolves_a_deleted_change_the_user_typed_out() {
        // base/right: b -> x (modified), d deleted. The user deletes "d"
        // by hand: the deleted change's range collapses and resolves.
        let v = created("a\nb\nc\nd", "a\nb\nc\nd", "a\nx\nc");
        assert_eq!(v["changes"][1]["kind"], json!("deleted"));
        let out = apply_user_edits_impl(
            &v["changes"].to_string(),
            &v["sides"].to_string(),
            &v["states"].to_string(),
            r#"[{"line1":2,"line2":4,"shift":-1}]"#,
        )
        .unwrap();
        let states: Vec<Value> = serde_json::from_str(&out).unwrap();
        assert_eq!(states[1]["start"], json!(3));
        assert_eq!(states[1]["end"], json!(3));
        assert_eq!(states[1]["resolvedLeft"], json!(true));
        assert_eq!(states[1]["resolvedRight"], json!(true));
    }

    #[test]
    fn user_edits_reject_mismatched_lengths_and_bad_json() {
        let v = created("a\nb", "a\nB", "a\nb");
        // 1 change but 0 states.
        let msg = err_message(apply_user_edits_impl(
            &v["changes"].to_string(),
            &v["sides"].to_string(),
            "[]",
            "[]",
        ));
        assert!(msg.contains("different lengths"), "{msg}");
        let msg = err_message(apply_user_edits_impl("nope", "{}", "[]", "[]"));
        assert!(msg.contains("invalid changes JSON"), "{msg}");
        // Valid changes/sides/states, but the edits are not a JSON array.
        let sides = r#"{"base":[],"left":[],"right":[]}"#;
        let msg = err_message(apply_user_edits_impl("[]", sides, "[]", r#"{"line1":0}"#));
        assert!(msg.contains("invalid edits JSON"), "{msg}");
    }

    // ---------------------------------------------------------------- commands

    #[test]
    fn replace_change_left_then_right_appends_and_resolves() {
        let v = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        assert_eq!(v["changes"][0]["kind"], json!("conflict"));
        let r1 = run(
            &v,
            &json!({"kind": "replaceChange", "index": 0, "side": "left"}),
        );
        assert_eq!(r1["lines"], json!(["a", "L", "c"]));
        assert_eq!(r1["contentModified"], json!(true));
        assert_eq!(r1["resolvedCount"], json!(0));
        assert_eq!(
            r1["states"][0],
            json!({"start": 1, "end": 2, "resolvedLeft": true, "resolvedRight": false, "oneside": true})
        );
        assert_eq!(r1["edits"], json!([{"start": 1, "end": 2, "lines": ["L"]}]));
        // Applying the right side of a oneside conflict appends after "L".
        let r2 = run_chained(
            &v,
            &r1,
            &json!({"kind": "replaceChange", "index": 0, "side": "right"}),
        );
        assert_eq!(r2["lines"], json!(["a", "L", "R", "c"]));
        assert_eq!(r2["resolvedCount"], json!(1));
        assert_eq!(r2["states"][0]["start"], json!(1));
        assert_eq!(r2["states"][0]["end"], json!(3));
        assert_eq!(r2["edits"], json!([{"start": 2, "end": 2, "lines": ["R"]}]));
    }

    #[test]
    fn replace_change_with_append_resolves_the_whole_conflict() {
        // `append` (the Ctrl+click flag of the TS reference) resolves the
        // change fully instead of leaving it oneside.
        let v = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        let r = run(
            &v,
            &json!({"kind": "replaceChange", "index": 0, "side": "left", "append": true}),
        );
        assert_eq!(r["lines"], json!(["a", "L", "c"]));
        assert_eq!(r["resolvedCount"], json!(1));
        assert_eq!(r["states"][0]["resolvedRight"], json!(true));
        assert_eq!(r["states"][0]["oneside"], json!(false));
    }

    #[test]
    fn ignore_change_resolves_one_side_of_a_conflict() {
        let v = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        let r = run(
            &v,
            &json!({"kind": "ignoreChange", "index": 0, "side": "left"}),
        );
        // The result keeps the base text; only the left side is resolved.
        assert_eq!(r["lines"], json!(["a", "b", "c"]));
        assert_eq!(r["edits"], json!([]));
        assert_eq!(r["states"][0]["resolvedLeft"], json!(true));
        assert_eq!(r["states"][0]["resolvedRight"], json!(false));
        assert_eq!(r["contentModified"], json!(true));
    }

    #[test]
    fn resolve_change_auto_merges_a_simple_conflict() {
        let v = created(
            "const x = 1, y = 2;\n",
            "const x = 10, y = 2;\n",
            "const x = 1, y = 20;\n",
        );
        assert_eq!(v["changes"][0]["canResolve"], json!(true));
        let r = run(&v, &json!({"kind": "resolveChangeAuto", "index": 0}));
        assert_eq!(r["lines"], json!(["const x = 10, y = 20;", ""]));
        assert_eq!(r["resolvedCount"], json!(1));
    }

    #[test]
    fn apply_non_conflicted_left_then_base() {
        let v = created("a\nb\nc\nd\ne", "a\nb1\nb2\nb3\nc\nd\ne", "a\nb\nc\nd\nE");
        let r1 = run(&v, &json!({"kind": "applyNonConflicted", "side": "left"}));
        assert_eq!(r1["lines"], json!(["a", "b1", "b2", "b3", "c", "d", "e"]));
        // The later change moved with the insertion: [6, 7).
        assert_eq!(r1["states"][1]["start"], json!(6));
        assert_eq!(r1["states"][1]["end"], json!(7));
        // No side = the "Apply Non-Conflicting Changes (All)" of the TS UI.
        let r2 = run_chained(&v, &r1, &json!({"kind": "applyNonConflicted"}));
        assert_eq!(r2["lines"], json!(["a", "b1", "b2", "b3", "c", "d", "E"]));
        assert_eq!(r2["resolvedCount"], json!(2));
    }

    #[test]
    fn resolve_all_auto_covers_changes_and_conflicts() {
        // One left change, one right change and one auto-resolvable conflict,
        // kept apart by unchanged separator lines.
        let v = created(
            "b\ns1\nc\ns2\nconst x = 1, y = 2;",
            "B\ns1\nc\ns2\nconst x = 10, y = 2;",
            "b\ns1\nC\ns2\nconst x = 1, y = 20;",
        );
        assert_eq!(v["changes"].as_array().unwrap().len(), 3);
        let r = run(&v, &json!({"kind": "resolveAllAuto"}));
        assert_eq!(
            r["lines"],
            json!(["B", "s1", "C", "s2", "const x = 10, y = 20;"])
        );
        assert_eq!(r["resolvedCount"], json!(3));
    }

    #[test]
    fn accept_side_applies_every_change_of_one_revision() {
        let v = created("a\nb\nc\nd", "a\nL\nc\nd", "a\nR\nc\nD");
        let r = run(&v, &json!({"kind": "acceptSide", "side": "left"}));
        assert_eq!(r["lines"], json!(["a", "L", "c", "d"]));
        assert_eq!(r["resolvedCount"], json!(2));
    }

    #[test]
    fn reset_all_restores_the_base_text() {
        let v = created("a\nb\nc\nd", "a\nL\nc\nd", "a\nR\nc\nD");
        let done = run(&v, &json!({"kind": "acceptSide", "side": "right"}));
        let r = run_chained(&v, &done, &json!({"kind": "resetAll"}));
        assert_eq!(r["lines"], json!(["a", "b", "c", "d"]));
        assert_eq!(r["resolvedCount"], json!(0));
        assert_eq!(r["states"][0]["resolvedLeft"], json!(false));
        // One whole-document edit for the editor to replay.
        assert_eq!(
            r["edits"],
            json!([{"start": 0, "end": 4, "lines": ["a", "b", "c", "d"]}])
        );
    }

    #[test]
    fn reset_change_needs_force_until_fully_resolved() {
        let v = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        let oneside = run(
            &v,
            &json!({"kind": "replaceChange", "index": 0, "side": "left"}),
        );
        // A oneside conflict is not fully resolved: without force it is kept.
        let kept = run_chained(&v, &oneside, &json!({"kind": "resetChange", "index": 0}));
        assert_eq!(kept["lines"], json!(["a", "L", "c"]));
        let reset = run_chained(
            &v,
            &oneside,
            &json!({"kind": "resetChange", "index": 0, "force": true}),
        );
        assert_eq!(reset["lines"], json!(["a", "b", "c"]));
        assert_eq!(reset["states"][0]["resolvedLeft"], json!(false));
        assert_eq!(reset["states"][0]["oneside"], json!(false));
        // Once fully resolved, no force is needed.
        let done = run_chained(
            &v,
            &reset,
            &json!({"kind": "replaceChange", "index": 0, "side": "right", "append": true}),
        );
        assert_eq!(done["resolvedCount"], json!(1));
        let reset = run_chained(&v, &done, &json!({"kind": "resetChange", "index": 0}));
        assert_eq!(reset["lines"], json!(["a", "b", "c"]));
        assert_eq!(reset["resolvedCount"], json!(0));
    }

    #[test]
    fn commands_reject_out_of_range_indexes_and_broken_snapshots() {
        let v = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        let msg = err_message(run_merge_command_impl(
            &snapshot_of(&v),
            r#"{"kind": "replaceChange", "index": 7, "side": "left"}"#,
        ));
        assert!(msg.contains("index 7 is out of range"), "{msg}");
        let broken = json!({
            "changes": v["changes"],
            "sides": v["sides"],
            "lines": v["lines"],
            "states": [],
            "contentModified": false,
        });
        let msg = err_message(run_merge_command_impl(
            &broken.to_string(),
            r#"{"kind": "resetAll"}"#,
        ));
        assert!(msg.contains("different lengths"), "{msg}");
        let msg = err_message(run_merge_command_impl("{", r#"{"kind": "resetAll"}"#));
        assert!(msg.contains("invalid snapshot JSON"), "{msg}");
        let msg = err_message(run_merge_command_impl(
            &snapshot_of(&v),
            r#"{"kind": "nope"}"#,
        ));
        assert!(msg.contains("invalid command JSON"), "{msg}");
    }

    // ---------------------------------------------------------------- word diff

    #[test]
    fn inner_differences_of_cjk_uses_utf16_offsets() {
        // "量 = 2;" — the CJK char is 1 UTF-16 unit but 3 bytes; the changed
        // word "2" sits at [4, 5) in code units (a byte-based bridge would
        // report [7, 8)).
        let out =
            compute_inner_differences_impl("量 = 1;", "量 = 2;", "量 = 3;", "default").unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["left"], json!([[4, 5]]));
        assert_eq!(v["base"], json!([[4, 5]]));
        assert_eq!(v["right"], json!([[4, 5]]));
        // Independent check: slicing the UTF-16 view at those offsets must
        // yield exactly the differing word.
        let u: Vec<u16> = "量 = 2;".encode_utf16().collect();
        assert_eq!(String::from_utf16(&u[4..5]).unwrap(), "2");
    }

    #[test]
    fn inner_differences_of_emoji_counts_surrogate_pairs() {
        // "🎉" is one character but two UTF-16 code units (four bytes).
        let out = compute_inner_differences_impl("s = '🎉';", "s = '🦄';", "s = '🎉';", "default")
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        // The right side did not change: no right ranges.
        assert_eq!(v["right"], json!([]));
        let left = v["left"].as_array().unwrap();
        let base = v["base"].as_array().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(base.len(), 1);
        // Slicing the UTF-16 view at the reported range must reproduce the
        // emoji (a byte-based bridge would slice mid-surrogate).
        let u: Vec<u16> = "s = '🦄';".encode_utf16().collect();
        let (s, e) = (
            left[0][0].as_u64().unwrap() as usize,
            left[0][1].as_u64().unwrap() as usize,
        );
        assert_eq!(String::from_utf16(&u[s..e]).unwrap(), "🦄");
        // The emoji is 2 code units long, proving the pair is counted as 2.
        assert_eq!(e - s, 2);
    }

    #[test]
    fn inner_differences_rejects_unknown_policies() {
        let msg = err_message(compute_inner_differences_impl("a", "b", "c", "trim"));
        assert!(msg.contains("unknown ignore policy 'trim'"), "{msg}");
    }

    // ---------------------------------------------------------------- line diff / join

    #[test]
    fn line_diff_returns_blocks_in_order() {
        let out = compute_line_diff_impl("a\nb\nc", "a\nx\nc\nd").unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v,
            json!([
                {"a0": 1, "a1": 2, "b0": 1, "b1": 2},
                // "d" is inserted after the last old line (index 3).
                {"a0": 3, "a1": 3, "b0": 3, "b1": 4},
            ])
        );
        assert_eq!(compute_line_diff_impl("a\nb", "a\nb").unwrap(), "[]");
    }

    #[test]
    fn join_text_restores_the_eol_style() {
        let out = join_text_with_eol_impl(r#"["a","b",""]"#, true).unwrap();
        assert_eq!(out, "a\r\nb\r\n");
        let out = join_text_with_eol_impl(r#"["a","b"]"#, false).unwrap();
        assert_eq!(out, "a\nb");
        let msg = err_message(join_text_with_eol_impl("[1]", false));
        assert!(msg.contains("invalid lines JSON"), "{msg}");
    }

    #[test]
    fn mark_resolved_and_mark_all_resolved_commands() {
        let m: Value = serde_json::from_str(
            &create_merge_model_impl("a\nb\nc", "a1\nb\nc1", "a2\nb\nc2", "none").unwrap(),
        )
        .unwrap();
        let snap = serde_json::to_string(&json!({
            "changes": m["changes"],
            "sides": m["sides"],
            "lines": m["lines"],
            "states": m["states"],
            "contentModified": false,
        }))
        .unwrap();
        let res1: Value = serde_json::from_str(
            &run_merge_command_impl(&snap, r#"{"kind":"markResolved","index":0}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(res1["resolvedCount"], 1);
        assert_eq!(res1["states"][0]["resolvedLeft"], true);
        assert_eq!(res1["states"][0]["resolvedRight"], true);
        assert_eq!(res1["states"][1]["resolvedLeft"], false);

        let res2: Value = serde_json::from_str(
            &run_merge_command_impl(&snap, r#"{"kind":"markAllResolved"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(res2["resolvedCount"], 2);
        assert_eq!(res2["states"][1]["resolvedLeft"], true);
        assert_eq!(res2["states"][1]["resolvedRight"], true);
    }

    #[test]
    fn user_edits_reject_impossible_negative_shift() {
        let m: Value = serde_json::from_str(
            &create_merge_model_impl("a\nb", "a1\nb", "a2\nb", "none").unwrap(),
        )
        .unwrap();
        let msg = err_message(apply_user_edits_impl(
            &m["changes"].to_string(),
            &m["sides"].to_string(),
            &m["states"].to_string(),
            r#"[{"line1":1,"line2":2,"shift":-2}]"#,
        ));
        assert!(msg.contains("invalid edit"), "{msg}");
    }
    #[test]
    fn right_then_left_and_mixed_eol_roundtrip() {
        let model = created("a\nb\nc", "a\nL\nc", "a\nR\nc");
        let first = run(
            &model,
            &json!({"kind":"replaceChange","index":0,"side":"right"}),
        );
        let second = run_chained(
            &model,
            &first,
            &json!({"kind":"replaceChange","index":0,"side":"left"}),
        );
        assert_eq!(second["lines"], json!(["a", "R", "L", "c"]));
        assert_eq!(second["resolvedCount"], 1);
        let mixed = created("a\nb\n", "a\r\nb\r\n", "a\nb");
        assert_eq!(mixed["crlf"], true);
        assert_eq!(
            join_text_with_eol_impl(&mixed["lines"].to_string(), true).unwrap(),
            "a\r\nb\r\n"
        );
    }

    #[test]
    fn cjk_and_emoji_offsets_cover_each_side() {
        let out =
            compute_inner_differences_impl("量😀 = 🎉;", "量😀 = 🦄;", "量😀 = 🚀;", "default")
                .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        for side in ["base", "left", "right"] {
            assert_eq!(v[side], json!([[6, 8]]));
        }
    }
}
