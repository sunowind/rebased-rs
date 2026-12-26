//! Three-pane merge window backend — Wave 5, P4-B
//! (`conflicts.ts:79-82 sides()`, `:155-160 revisions()`, `:475-485
//! acceptInGit()` and `mergeTool.ts` of the reference).
//!
//! - Stage reads with the **reversed** ours/theirs semantics: during a
//!   rebase (or a Stash / Shelf restore context) `Yours` is git's `:3`
//!   (theirs) and `Theirs` is `:2` (ours); for a regular merge /
//!   cherry-pick / revert `Yours = :2` and `Theirs = :3`. Base is always
//!   `:1`.
//! - IntelliJ-style column titles (`MergeTitles`, bold branch names) and
//!   the Conflicts dialog description texts.
//! - Persistence of `MergeSettings` (Store KV `"merge.settings"`) and
//!   "Diff & Merge > Context lines" (Store KV `"merge.contextLines"`,
//!   one of 1/2/4/8/-1, default 4).
//!
//! Pure functions only (no git process spawns); the session module feeds
//! them with the repository state.

use std::path::Path;

use rebased_merge::model::{ChangeState as MChangeState, IgnorePolicy as MIgnorePolicy};
use rebased_types::git::{OngoingOperation, Ref, RefType, RepoInfo};
use rebased_types::merge::{
    ChangeState as DChangeState, HighlightMode, IgnorePolicy as DIgnorePolicy, MergeSettings,
    MergeTitles, TitlePart,
};

use crate::error::CoreError;
use crate::store::Store;

/// Placeholder value for the bold part of a title: the TS reference builds
/// `boldTitle(translate('Changes from {0}', BOLD), branch)` with `BOLD =
/// '\u0001'` and splits the pattern at it.
pub const BOLD: &str = "\u{1}";

/// Store KV key of the persisted `MergeSettings`.
pub const SETTINGS_KEY: &str = "merge.settings";
/// Store KV key of the persisted context-lines setting.
pub const CONTEXT_LINES_KEY: &str = "merge.contextLines";
/// "Diff & Merge > Context lines" default.
pub const DEFAULT_CONTEXT_LINES: i32 = 4;

/// The valid context-lines values (IntelliJ's setting).
const CONTEXT_LINES_VALUES: [i32; 5] = [1, 2, 4, 8, -1];

/// `DEFAULT_MERGE_SETTINGS` of `shared/mergeProtocol.ts`.
pub fn default_merge_settings() -> MergeSettings {
    MergeSettings {
        highlight: HighlightMode::Words,
        ignore: DIgnorePolicy::None,
        sync_scroll: true,
        auto_apply: false,
        collapse_unchanged: false,
    }
}

/// `MergeTool.settings()`: defaults overlaid with the persisted partial
/// settings (unknown / missing keys keep the defaults, like
/// `{ ...DEFAULT_MERGE_SETTINGS, ...stored }`).
pub fn load_merge_settings(store: Option<&Store>) -> Result<MergeSettings, CoreError> {
    let mut settings = default_merge_settings();
    let Some(store) = store else {
        return Ok(settings);
    };
    let Some(serde_json::Value::Object(map)) = store.get_kv(SETTINGS_KEY)? else {
        return Ok(settings);
    };
    if let Some(v) = map.get("highlight") {
        if let Ok(highlight) = serde_json::from_value::<HighlightMode>(v.clone()) {
            settings.highlight = highlight;
        }
    }
    if let Some(v) = map.get("ignore") {
        if let Ok(ignore) = serde_json::from_value::<DIgnorePolicy>(v.clone()) {
            settings.ignore = ignore;
        }
    }
    if let Some(v) = map.get("syncScroll") {
        if let Ok(sync) = serde_json::from_value::<bool>(v.clone()) {
            settings.sync_scroll = sync;
        }
    }
    if let Some(v) = map.get("autoApply") {
        if let Ok(auto) = serde_json::from_value::<bool>(v.clone()) {
            settings.auto_apply = auto;
        }
    }
    if let Some(v) = map.get("collapseUnchanged") {
        if let Ok(collapse) = serde_json::from_value::<bool>(v.clone()) {
            settings.collapse_unchanged = collapse;
        }
    }
    Ok(settings)
}

/// `saveSettings` of the merge window: persists the settings under
/// `"merge.settings"`.
pub fn save_merge_settings(store: &Store, settings: &MergeSettings) -> Result<(), CoreError> {
    let value = serde_json::to_value(settings)
        .map_err(|e| CoreError::Other(format!("serialize merge settings: {e}")))?;
    store.set_kv(SETTINGS_KEY, value)?;
    Ok(())
}

/// "Diff & Merge > Context lines": 1, 2, 4, 8 or -1 (do not collapse);
/// anything else falls back to the default of 4.
pub fn sanitize_context_lines(v: i64) -> i32 {
    let clamped = i32::try_from(v).unwrap_or(DEFAULT_CONTEXT_LINES);
    if CONTEXT_LINES_VALUES.contains(&clamped) {
        clamped
    } else {
        DEFAULT_CONTEXT_LINES
    }
}

/// The persisted context-lines setting (default 4, never stored invalid).
pub fn load_context_lines(store: Option<&Store>) -> Result<i32, CoreError> {
    let Some(store) = store else {
        return Ok(DEFAULT_CONTEXT_LINES);
    };
    let Some(value) = store.get_kv(CONTEXT_LINES_KEY)? else {
        return Ok(DEFAULT_CONTEXT_LINES);
    };
    let v = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()));
    Ok(match v {
        Some(n) => sanitize_context_lines(n),
        None => DEFAULT_CONTEXT_LINES,
    })
}

/// Persists the context-lines setting (invalid values store the default 4,
/// exactly like what `contextLines()` hands out on the next read).
pub fn save_context_lines(store: &Store, v: i64) -> Result<(), CoreError> {
    store.set_kv(
        CONTEXT_LINES_KEY,
        serde_json::json!(sanitize_context_lines(v)),
    )?;
    Ok(())
}

/// `mergeTool.ts isBinary`: a NUL byte within the first 8000 bytes.
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|&b| b == 0)
}

/// The git stage of the **Yours** pane: `:3` (theirs) during a rebase or
/// Stash / Shelf restore, `:2` (ours) otherwise.
pub fn yours_stage(reverse: bool) -> &'static str {
    if reverse {
        ":3"
    } else {
        ":2"
    }
}

/// The git stage of the **Theirs** pane (swapped counterpart of
/// [`yours_stage`]).
pub fn theirs_stage(reverse: bool) -> &'static str {
    if reverse {
        ":2"
    } else {
        ":3"
    }
}

/// The git stage the dialog's Accept Yours / Accept Theirs maps to through
/// `acceptInGit`: `yours !== reversed ? 'ours' : 'theirs'`.
pub fn accept_git_side(side_is_yours: bool, reverse: bool) -> &'static str {
    if side_is_yours != reverse {
        "ours"
    } else {
        "theirs"
    }
}

// ---------------------------------------------------------------- DTO mapping

/// `rebased-merge` → `rebased-types` change states (the frozen wire DTO).
pub fn states_to_dto(states: &[MChangeState]) -> Vec<DChangeState> {
    states
        .iter()
        .map(|s| DChangeState {
            start: clamp_to_i32(s.start),
            end: clamp_to_i32(s.end),
            resolved_left: s.resolved_left,
            resolved_right: s.resolved_right,
            oneside: s.oneside,
        })
        .collect()
}

/// `rebased-types` → `rebased-merge` change states (MergeFinish payloads).
pub fn states_from_dto(states: &[DChangeState]) -> Vec<MChangeState> {
    states
        .iter()
        .map(|s| MChangeState {
            start: s.start as i64,
            end: s.end as i64,
            resolved_left: s.resolved_left,
            resolved_right: s.resolved_right,
            oneside: s.oneside,
        })
        .collect()
}

/// Wire `IgnorePolicy` → merge-model `IgnorePolicy`.
pub fn ignore_from_dto(ignore: DIgnorePolicy) -> MIgnorePolicy {
    match ignore {
        DIgnorePolicy::None => MIgnorePolicy::None,
        DIgnorePolicy::Trim => MIgnorePolicy::Trim,
        DIgnorePolicy::Whitespace => MIgnorePolicy::Whitespace,
    }
}

fn clamp_to_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

// ---------------------------------------------------------------- titles

/// The English `translate` of the reference: fills `{n}` placeholders.
pub fn fill(message: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(message.len() + 16);
    let mut rest = message;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map(|i| open + i);
        let Some(close) = close else {
            break;
        };
        let index = rest[open + 1..close].parse::<usize>().ok();
        match index.and_then(|i| args.get(i)) {
            Some(arg) => out.push_str(arg),
            // Unknown index: keep the placeholder verbatim, like
            // `String(m)` of the reference.
            None => out.push_str(&rest[open..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// `mergeTool.ts boldTitle`: splits `text` at the [`BOLD`] placeholder and
/// renders `value` as a bold part.
pub fn bold_title(text: &str, value: &str) -> Vec<TitlePart> {
    let Some(i) = text.find(BOLD) else {
        return vec![plain_part(text)];
    };
    let mut parts = Vec::with_capacity(3);
    if i > 0 {
        parts.push(plain_part(&text[..i]));
    }
    parts.push(TitlePart {
        text: value.to_string(),
        bold: Some(true),
    });
    if i + BOLD.len() < text.len() {
        parts.push(plain_part(&text[i + BOLD.len()..]));
    }
    parts
}

fn plain_part(text: &str) -> TitlePart {
    TitlePart {
        text: text.to_string(),
        bold: None,
    }
}

/// `shortHash`: the first 8 characters of a hash ('' for none).
fn short_hash(h: &str) -> String {
    h.chars().take(8).collect()
}

/// Reads a git-dir file, trimmed ('' when missing), like the `read` helper
/// of the reference.
fn read_trim(git_dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(git_dir.join(rel))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The `Merge (?:remote-tracking )?branch '([^']+)'` lookup of MERGE_MSG.
fn merge_msg_branch(msg: &str) -> Option<String> {
    let idx = [
        msg.find("Merge remote-tracking branch '"),
        msg.find("Merge branch '"),
    ]
    .into_iter()
    .flatten()
    .min()?;
    let rest = &msg[idx..];
    // "Merge branch '" / "Merge remote-tracking branch '" then the quoted name.
    rest.split('\'').nth(1).map(str::to_string)
}

/// `branchAt(hash)`: the local / remote ref name that points at `hash`.
fn branch_at(refs: &[Ref], hash: &str) -> Option<String> {
    refs.iter()
        .find(|r| (r.ref_type == RefType::Local || r.ref_type == RefType::Remote) && r.hash == hash)
        .map(|r| r.name.clone())
}

// ---------------------------------------------------------------- ConflictContext

/// What the conflicts come from when git does not record an operation
/// (restoring stashed or shelved changes — the TS `ConflictContext` /
/// `MergeDialogCustomizer` + `Params.setReverse`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// Text above the table, e.g. "Uncommitted changes that were saved
    /// before merge have conflicts with files from feature".
    pub description: String,
    /// Titles of the left ("Yours") pane of the merge window.
    pub left_title: Vec<TitlePart>,
    /// Titles of the right ("Theirs") pane of the merge window.
    pub right_title: Vec<TitlePart>,
    /// "Yours" is git's "theirs" (stage 3): the saved changes are applied
    /// onto the result of the operation.
    pub reverse: bool,
}

/// `conflicts.ts description()`: the header of the Conflicts dialog and the
/// Yours / Theirs column captions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDescription {
    pub text: String,
    pub yours: String,
    pub theirs: String,
}

/// `conflicts.ts description()` — the ongoing operation decides the text.
pub fn description(
    info: &RepoInfo,
    git_dir: &Path,
    refs: &[Ref],
    files: usize,
    context: Option<&SessionContext>,
) -> SessionDescription {
    if let Some(context) = context {
        return SessionDescription {
            text: context.description.clone(),
            yours: "Yours".to_string(),
            theirs: "Theirs".to_string(),
        };
    }
    let read = |rel: &str| read_trim(git_dir, rel);
    let short = |h: &str| short_hash(h);
    let branch = info
        .branch
        .clone()
        .unwrap_or_else(|| info.head_hash.as_deref().map(short).unwrap_or_default());
    match info.operation {
        OngoingOperation::Merge => {
            let merge_head = read("MERGE_HEAD");
            let other = merge_msg_branch(&read("MERGE_MSG"))
                .or_else(|| branch_at(refs, &merge_head))
                .unwrap_or_else(|| short(&merge_head));
            SessionDescription {
                text: fill("Merging branch {0} into branch {1}", &[&other, &branch]),
                yours: fill("Yours ({0})", &[&branch]),
                theirs: fill("Theirs ({0})", &[&other]),
            }
        }
        OngoingOperation::Rebase => {
            let onto = short(&read("rebase-merge/onto"));
            let onto = if onto.is_empty() {
                short(&read("rebase-apply/onto"))
            } else {
                onto
            };
            let head = info.rebase_head_name.clone();
            SessionDescription {
                text: match &head {
                    Some(head) => fill("Rebasing branch {0} onto {1}", &[head, &onto]),
                    None => fill("Rebasing onto {0}", &[&onto]),
                },
                yours: match &head {
                    Some(head) => fill("Yours ({0})", &[head]),
                    None => "Yours".to_string(),
                },
                theirs: fill("Theirs ({0})", &[&onto]),
            }
        }
        OngoingOperation::CherryPick => {
            let h = short(&read("CHERRY_PICK_HEAD"));
            SessionDescription {
                text: fill("Conflicts during cherry-picking commit {0}", &[&h]),
                yours: "Yours".to_string(),
                theirs: fill("Theirs ({0})", &[&h]),
            }
        }
        OngoingOperation::Revert => {
            let h = short(&read("REVERT_HEAD"));
            SessionDescription {
                text: fill("Conflicts during reverting commit {0}", &[&h]),
                yours: "Yours".to_string(),
                theirs: "Theirs".to_string(),
            }
        }
        _ => SessionDescription {
            text: if files == 1 {
                "The following file has conflicts:".to_string()
            } else {
                "The following files have conflicts:".to_string()
            },
            yours: "Yours".to_string(),
            theirs: "Theirs".to_string(),
        },
    }
}

/// `mergeTool.ts titles()` — the GitDefaultMergeDialogCustomizer column
/// titles; a Stash / Shelf context overrides the side titles.
pub fn window_titles(
    info: &RepoInfo,
    git_dir: &Path,
    refs: &[Ref],
    context: Option<&SessionContext>,
) -> MergeTitles {
    let result = vec![plain_part("Result")];
    if let Some(context) = context {
        return MergeTitles {
            left: context.left_title.clone(),
            result,
            right: context.right_title.clone(),
        };
    }
    let read = |rel: &str| read_trim(git_dir, rel);
    let current = info.branch.clone().unwrap_or_else(|| {
        info.head_hash
            .as_deref()
            .map(short_hash)
            .unwrap_or_default()
    });
    match info.operation {
        OngoingOperation::Merge => {
            let merge_head = read("MERGE_HEAD").lines().next().unwrap_or("").to_string();
            let other = merge_msg_branch(&read("MERGE_MSG"))
                .or_else(|| branch_at(refs, &merge_head))
                .unwrap_or_else(|| short_hash(&merge_head));
            MergeTitles {
                left: bold_title(&fill("Changes from {0}", &[BOLD]), &current),
                result,
                right: bold_title(&fill("Changes from {0}", &[BOLD]), &other),
            }
        }
        OngoingOperation::Rebase => {
            let rebase_head = short_hash(&read("REBASE_HEAD"));
            let branch = info.rebase_head_name.clone().unwrap_or(current);
            let onto = {
                let onto = read("rebase-merge/onto");
                if onto.is_empty() {
                    read("rebase-apply/onto")
                } else {
                    onto
                }
            };
            let onto_branch = branch_at(refs, &onto);
            MergeTitles {
                left: bold_title(
                    &fill("Rebasing {0} from {1}", &[&rebase_head, BOLD]),
                    &branch,
                ),
                result,
                right: match onto_branch {
                    Some(onto_branch) => bold_title(
                        &fill("Already rebased commits and commits from {0}", &[BOLD]),
                        &onto_branch,
                    ),
                    None => vec![plain_part("Already rebased commits")],
                },
            }
        }
        OngoingOperation::CherryPick => {
            let h = short_hash(&read("CHERRY_PICK_HEAD"));
            MergeTitles {
                left: vec![plain_part("Local Changes")],
                result,
                right: bold_title(&fill("Changes from cherry-pick {0}", &[BOLD]), &h),
            }
        }
        OngoingOperation::Revert => {
            let h = short_hash(&read("REVERT_HEAD"));
            MergeTitles {
                left: vec![plain_part("Local Changes")],
                result,
                right: bold_title(&fill("Changes from revert {0}", &[BOLD]), &h),
            }
        }
        _ => MergeTitles {
            left: match &info.branch {
                Some(branch) => bold_title(&fill("Your version, branch {0}", &[BOLD]), branch),
                None => vec![plain_part("Your version")],
            },
            result,
            right: vec![plain_part("Changes from diverging branches")],
        },
    }
}

/// Builds the `MergeInit` payload of one file (`MergeTool.open`): the three
/// revision contents (Yours on the left, already swapped during a rebase),
/// the persisted settings and context lines, and the iterative progress.
#[allow(clippy::too_many_arguments)]
pub fn build_merge_init(
    path: &str,
    titles: MergeTitles,
    base: &str,
    left: &str,
    right: &str,
    settings: MergeSettings,
    context_lines: i32,
    progress: Option<rebased_types::merge::MergeProgress>,
) -> rebased_types::merge::MergeInit {
    let file_name = path.rsplit('/').next().unwrap_or(path).to_string();
    rebased_types::merge::MergeInit {
        path: path.to_string(),
        file_name,
        titles,
        base: base.to_string(),
        left: left.to_string(),
        right: right.to_string(),
        settings,
        context_lines,
        iterative: true,
        progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_replaces_placeholders_in_order() {
        assert_eq!(
            fill("Changes from {0}", &["feature"]),
            "Changes from feature"
        );
        assert_eq!(
            fill("Rebasing {0} from {1}", &["abc12345", "feature"]),
            "Rebasing abc12345 from feature"
        );
        // Unknown index keeps the placeholder.
        assert_eq!(fill("x {9}", &["a"]), "x {9}");
        assert_eq!(fill("no args {0}", &[]), "no args {0}");
        assert_eq!(fill("plain", &[]), "plain");
    }

    #[test]
    fn bold_title_splits_at_the_bold_placeholder() {
        // "Changes from <b>feature</b>"
        assert_eq!(
            bold_title(&fill("Changes from {0}", &[BOLD]), "feature"),
            vec![
                TitlePart {
                    text: "Changes from ".to_string(),
                    bold: None
                },
                TitlePart {
                    text: "feature".to_string(),
                    bold: Some(true)
                },
            ]
        );
        // Value at the start and end leaves no empty plain parts.
        assert_eq!(
            bold_title(&fill("{0}:", &[BOLD]), "master"),
            vec![
                TitlePart {
                    text: "master".to_string(),
                    bold: Some(true)
                },
                TitlePart {
                    text: ":".to_string(),
                    bold: None
                },
            ]
        );
        // No placeholder: one plain part.
        assert_eq!(
            bold_title("Already rebased commits", "x"),
            vec![TitlePart {
                text: "Already rebased commits".to_string(),
                bold: None
            }]
        );
    }

    #[test]
    fn is_binary_checks_the_first_8000_bytes_for_nul() {
        assert!(is_binary(&[0x00, 0x01, 0x02]));
        assert!(is_binary(b"text\x00tail"));
        assert!(!is_binary(b"plain text"));
        // A NUL after the 8000th byte does not make the file binary.
        let mut far = vec![b'x'; 8000];
        far.push(0);
        assert!(!is_binary(&far));
    }

    #[test]
    fn yours_and_theirs_stages_swap_exactly_on_reverse() {
        assert_eq!(yours_stage(false), ":2");
        assert_eq!(theirs_stage(false), ":3");
        // During a rebase / stash restore: Yours = :3 (theirs).
        assert_eq!(yours_stage(true), ":3");
        assert_eq!(theirs_stage(true), ":2");
        // acceptInGit: `yours !== reversed ? 'ours' : 'theirs'`.
        assert_eq!(accept_git_side(true, false), "ours");
        assert_eq!(accept_git_side(false, false), "theirs");
        assert_eq!(accept_git_side(true, true), "theirs");
        assert_eq!(accept_git_side(false, true), "ours");
    }

    #[test]
    fn merge_msg_branch_parses_both_merge_message_forms() {
        assert_eq!(
            merge_msg_branch("Merge branch 'feature'\n\nConflicts..."),
            Some("feature".to_string())
        );
        assert_eq!(
            merge_msg_branch("Merge remote-tracking branch 'origin/main' into main"),
            Some("origin/main".to_string())
        );
        assert_eq!(merge_msg_branch("feat: something else"), None);
    }

    #[test]
    fn sanitize_context_lines_keeps_only_valid_values() {
        assert_eq!(sanitize_context_lines(1), 1);
        assert_eq!(sanitize_context_lines(2), 2);
        assert_eq!(sanitize_context_lines(4), 4);
        assert_eq!(sanitize_context_lines(8), 8);
        assert_eq!(sanitize_context_lines(-1), -1);
        assert_eq!(sanitize_context_lines(3), 4);
        assert_eq!(sanitize_context_lines(0), 4);
        assert_eq!(sanitize_context_lines(16), 4);
    }

    #[test]
    fn build_merge_init_names_the_file_and_marks_it_iterative() {
        let init = build_merge_init(
            "src/lib/main.rs",
            window_titles(
                &RepoInfo {
                    root: "/r".into(),
                    name: "r".into(),
                    branch: None,
                    head_hash: None,
                    detached: false,
                    operation: OngoingOperation::None,
                    rebase_head_name: None,
                    upstream: None,
                    ahead: 0,
                    behind: 0,
                    empty: false,
                    shallow: false,
                },
                Path::new("/nonexistent-git-dir"),
                &[],
                None,
            ),
            "b",
            "l",
            "r",
            default_merge_settings(),
            DEFAULT_CONTEXT_LINES,
            None,
        );
        assert_eq!(init.file_name, "main.rs");
        assert_eq!(init.path, "src/lib/main.rs");
        assert!(init.iterative);
        assert_eq!(init.settings, default_merge_settings());
        assert_eq!(init.context_lines, 4);
        assert_eq!(init.titles.left[0].text, "Your version");
        assert_eq!(init.titles.right[0].text, "Changes from diverging branches");
    }
}
