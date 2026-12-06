//! Interactive-rebase sequence editor — pure Rust, no Tauri / Node
//! dependency (port of the reference `src/features/ops/engine.ts:601-724`).
//!
//! [`run_rebase_editor`] is the entry point the host binary calls in its
//! `--rebase-editor <spec-json> <todo-file>` early-exit submode: git invokes
//! it as `GIT_SEQUENCE_EDITOR` and it rewrites the todo file, so no editor
//! UI ever opens. Two modes are supported:
//!
//! 1. **Replace** — the whole todo is replaced with the one built by
//!    [`build_todo`] (regular history without merge commits): full control
//!    over the order and the commands.
//! 2. **Transform** — used with `--rebase-merges`: git's own todo is edited
//!    line by line, so the `label` / `reset` / `merge` / `update-ref`
//!    structure lines and the commit order are kept intact; only the action
//!    word of the matching `pick` lines is rewritten and a reword `exec` line
//!    is injected after them.
//!
//! Reword and squash messages are applied by injecting
//! `exec git commit --amend --allow-empty --no-verify -F <msg-file>` lines,
//! exactly like the reference implementation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rebased_types::ops::RebaseTodoAction;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// One entry of the todo to build (port of the reference `RebaseEntry`).
///
/// `action` is one of `pick` / `reword` / `edit` / `squash` / `fixup` /
/// `drop`; `message` is the new full message for a reword, or the combined
/// message of a squash group (it is applied after the group's last commit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseEntry {
    pub hash: String,
    pub subject: String,
    pub action: RebaseTodoAction,
    pub message: Option<String>,
}

/// Converts todo items of the web dialog (`RebaseTodoItem`) into
/// [`RebaseEntry`] values: for `reword` the message is the new full message,
/// for `squash` / `fixup` an optional combined group message, and for the
/// other actions the message is the commit subject.
pub fn entries_from_todo_items(items: &[rebased_types::ops::RebaseTodoItem]) -> Vec<RebaseEntry> {
    items
        .iter()
        .map(|item| {
            let message = item.message.clone().filter(|m| !m.is_empty());
            let subject = message
                .as_deref()
                .and_then(|m| m.lines().next())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    item.hash
                        .as_deref()
                        .map(|h| h.chars().take(8).collect())
                        .unwrap_or_default()
                });
            RebaseEntry {
                hash: item.hash.clone().unwrap_or_default(),
                subject,
                action: item.action,
                message: match item.action {
                    // For these actions the message doubles as the subject.
                    RebaseTodoAction::Pick | RebaseTodoAction::Edit | RebaseTodoAction::Drop => None,
                    _ => message,
                },
            }
        })
        .collect()
}

/// The wire name of a todo action (also the git todo command word).
pub fn todo_action_name(action: RebaseTodoAction) -> &'static str {
    match action {
        RebaseTodoAction::Pick => "pick",
        RebaseTodoAction::Reword => "reword",
        RebaseTodoAction::Edit => "edit",
        RebaseTodoAction::Squash => "squash",
        RebaseTodoAction::Fixup => "fixup",
        RebaseTodoAction::Drop => "drop",
        RebaseTodoAction::Exec => "exec",
        RebaseTodoAction::Break => "break",
    }
}

/// Spec of the transform mode: per-commit rewrite instruction, keyed by the
/// full commit hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransformEntry {
    /// Todo command word written for the commit (`pick` for a reword,
    /// `fixup` for a squash, `edit`, `drop`…).
    pub action: RebaseTodoAction,
    /// `exec` line injected after the commit's line (the `git commit
    /// --amend -F <msg-file>` reword), when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec: Option<String>,
}

/// The whole `--rebase-editor` spec file (consumed by [`run_rebase_editor`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum EditorSpec {
    /// Replace git's todo with this text wholesale (see [`build_todo`]).
    Replace { todo: String },
    /// Rewrite git's own todo line by line (`--rebase-merges` mode): only the
    /// matching `pick` lines change, structure lines are preserved.
    Transform { map: BTreeMap<String, TransformEntry> },
}

/// Serializes `spec` into `<dir>/spec.json` and returns its path (the
/// "spec writer" the tests use directly).
pub fn write_spec(dir: &Path, spec: &EditorSpec) -> Result<PathBuf, CoreError> {
    let path = dir.join("spec.json");
    let json = serde_json::to_string(spec)
        .map_err(|e| CoreError::Other(format!("rebase editor spec: {e}")))?;
    fs::write(&path, json)?;
    Ok(path)
}

/// POSIX single-quotes `s` for an `exec` line (git runs them with `sh`).
/// Backslashes become forward slashes first, like the reference.
pub fn shell_quote(s: &str) -> String {
    let normalized = s.replace('\\', "/");
    format!("'{}'", normalized.replace('\'', "'\\''"))
}

/// Writes one message file for an `exec git commit --amend -F` line.
pub fn write_message_file(dir: &Path, index: usize, message: &str) -> Result<PathBuf, CoreError> {
    let path = dir.join(format!("msg-{index}.txt"));
    fs::write(&path, message)?;
    Ok(path)
}

/// The non-interactive reword instruction applied after the commit it amends.
pub fn amend_exec_line(msg_file: &Path) -> String {
    format!(
        "exec git commit --amend --allow-empty --no-verify -F {}",
        shell_quote(&msg_file.to_string_lossy())
    )
}

/// Builds a git-rebase-todo for `entries` in todo order (oldest first), port
/// of the reference `buildTodo`. Message files are written below `msg_dir`;
/// reword and squash messages become `exec git commit --amend` lines so that
/// no editor is ever needed. A message on an entry whose squash group
/// continues is moved to the group's last entry.
pub fn build_todo(mut entries: Vec<RebaseEntry>, msg_dir: &Path) -> Result<String, CoreError> {
    let mut lines: Vec<String> = Vec::new();
    let mut i = 0usize;
    let write_msg = |i: &mut usize, msg: &str| -> Result<String, CoreError> {
        let file = write_message_file(msg_dir, *i, msg)?;
        *i += 1;
        Ok(amend_exec_line(&file))
    };

    for k in 0..entries.len() {
        let action = entries[k].action;
        if action == RebaseTodoAction::Drop {
            lines.push(format!(
                "drop {} {}",
                entries[k].hash, entries[k].subject
            ));
            continue;
        }
        let git_action = match action {
            RebaseTodoAction::Reword => "pick",
            RebaseTodoAction::Squash => "fixup",
            other => todo_action_name(other),
        };
        lines.push(format!(
            "{} {} {}",
            git_action, entries[k].hash, entries[k].subject
        ));
        // A message applies after the last fixup/squash of the group.
        let next = entries[k + 1..]
            .iter()
            .find(|e| e.action != RebaseTodoAction::Drop);
        let group_continues = next.map_or(false, |e| {
            e.action == RebaseTodoAction::Squash || e.action == RebaseTodoAction::Fixup
        });
        let message = entries[k].message.clone();
        if message.is_some() && !group_continues {
            lines.push(write_msg(&mut i, message.as_deref().unwrap_or(""))?);
        } else if message.is_some() {
            // The message belongs to the whole group: move it to the group's
            // last entry.
            let mut last = k + 1;
            while last + 1 < entries.len()
                && matches!(
                    entries[last + 1].action,
                    RebaseTodoAction::Squash | RebaseTodoAction::Fixup | RebaseTodoAction::Drop
                )
            {
                last += 1;
            }
            if entries[last].message.is_none() {
                entries[last].message = message;
            }
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// Builds the transform-mode map for `--rebase-merges` (port of the map of
/// the reference `interactiveRebase`): entries that need no change are
/// omitted, a reword becomes `pick` + exec line, a squash becomes `fixup`.
/// Message files are written below `msg_dir`.
pub fn make_transform_map(
    entries: &[RebaseEntry],
    msg_dir: &Path,
) -> Result<BTreeMap<String, TransformEntry>, CoreError> {
    let mut map = BTreeMap::new();
    let mut n = 0usize;
    for entry in entries {
        if entry.action == RebaseTodoAction::Pick && entry.message.is_none() {
            continue;
        }
        let exec = match &entry.message {
            Some(message) => {
                let file = write_message_file(msg_dir, n, message)?;
                n += 1;
                Some(amend_exec_line(&file))
            }
            None => None,
        };
        let action = match entry.action {
            RebaseTodoAction::Reword => RebaseTodoAction::Pick,
            RebaseTodoAction::Squash => RebaseTodoAction::Fixup,
            other => other,
        };
        map.insert(
            entry.hash.clone(),
            TransformEntry { action, exec },
        );
    }
    Ok(map)
}

/// The `GIT_SEQUENCE_EDITOR` command the host binary registers: the
/// application executable re-entered in `--rebase-editor` submode.
pub fn sequence_editor_command(exe: &Path, spec_path: &Path) -> String {
    format!(
        "{} --rebase-editor {}",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&spec_path.to_string_lossy())
    )
}

/// Parses and applies an editor spec to git's todo file (the
/// `--rebase-editor` submode body).
///
/// - Replace mode overwrites `todo_path` with the prepared todo.
/// - Transform mode rewrites it line by line: a `pick <hash>` (or the `p`
///   abbreviation) line whose hash is prefixed by a map key becomes
///   `<action> <hash>…`, the `exec` line is appended after it, and every
///   other line (`label` / `reset` / `merge` / `update-ref` / comments) is
///   kept verbatim so the `--rebase-merges` topology survives.
pub fn run_rebase_editor(spec_path: &Path, todo_path: &Path) -> Result<(), CoreError> {
    let raw = fs::read_to_string(spec_path)
        .map_err(|e| CoreError::Io(std::io::Error::other(format!("rebase editor spec: {e}"))))?;
    let spec: EditorSpec = serde_json::from_str(&raw)
        .map_err(|e| CoreError::Invalid(format!("rebase editor spec is not valid JSON: {e}")))?;
    match spec {
        EditorSpec::Replace { todo } => {
            fs::write(todo_path, todo)?;
        }
        EditorSpec::Transform { map } => {
            let original = fs::read_to_string(todo_path)?;
            let mut out: Vec<String> = Vec::new();
            for line in original.split('\n') {
                let Some((hash, rest)) = parse_pick_line(line) else {
                    out.push(line.to_string());
                    continue;
                };
                let Some((_, entry)) = map.iter().find(|(key, _)| key.starts_with(hash)) else {
                    out.push(line.to_string());
                    continue;
                };
                out.push(format!("{} {}{}", todo_action_name(entry.action), hash, rest));
                if let Some(exec) = &entry.exec {
                    out.push(exec.clone());
                }
            }
            fs::write(todo_path, out.join("\n"))?;
        }
    }
    Ok(())
}

/// Splits a `pick <hash><rest>` (or `p <hash>…`) todo line into
/// `(hash, rest)`.
fn parse_pick_line(line: &str) -> Option<(&str, &str)> {
    let (word, tail) = line.split_once(' ')?;
    if word != "pick" && word != "p" {
        return None;
    }
    let tail = tail.strip_prefix(' ').unwrap_or(tail);
    let hash_len = tail.chars().take_while(|c| c.is_ascii_hexdigit()).count();
    if hash_len == 0 {
        return None;
    }
    let hash = &tail[..hash_len];
    let rest = &tail[hash_len..];
    Some((hash, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::test_support::TempDir;

    fn entry(hash: &str, action: RebaseTodoAction, message: Option<&str>) -> RebaseEntry {
        RebaseEntry {
            hash: hash.into(),
            subject: format!("{}{}", hash.to_uppercase(), ""),
            action,
            message: message.map(str::to_string),
        }
    }

    #[test]
    fn todo_uses_exec_lines_for_messages() {
        let dir = TempDir::new("todo-build");
        let todo = build_todo(
            vec![
                entry("a", RebaseTodoAction::Pick, None),
                entry("b", RebaseTodoAction::Reword, Some("new B")),
                entry("c", RebaseTodoAction::Squash, None),
                entry("d", RebaseTodoAction::Fixup, Some("C+D")),
                entry("e", RebaseTodoAction::Drop, None),
            ],
            dir.path(),
        )
        .unwrap();
        let lines: Vec<&str> = todo.trim().split('\n').collect();
        // b starts a squash group, so the message is applied once, after the
        // group (port of the reference ops-engine test).
        assert_eq!(
            &lines[..4],
            &["pick a A", "pick b B", "fixup c C", "fixup d D"]
        );
        assert!(lines[4].starts_with("exec git commit --amend"));
        assert!(lines[4].contains("--allow-empty --no-verify -F "));
        assert_eq!(lines[5], "drop e E");
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn replace_mode_overwrites_the_todo() {
        let dir = TempDir::new("editor-replace");
        let spec = write_spec(
            dir.path(),
            &EditorSpec::Replace {
                todo: "pick aaaa first\npick bbbb second\n".into(),
            },
        )
        .unwrap();
        let todo_path = dir.path().join("git-rebase-todo");
        std::fs::write(&todo_path, "pick cccc git original\n").unwrap();
        run_rebase_editor(&spec, &todo_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&todo_path).unwrap(),
            "pick aaaa first\npick bbbb second\n"
        );
    }

    #[test]
    fn transform_mode_rewrites_pick_lines_and_keeps_structure() {
        let dir = TempDir::new("editor-transform");
        let mut map = BTreeMap::new();
        map.insert(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            TransformEntry {
                action: RebaseTodoAction::Fixup,
                exec: None,
            },
        );
        map.insert(
            "cccccccccccccccccccccccccccccccccccccccc".to_string(),
            TransformEntry {
                action: RebaseTodoAction::Pick,
                exec: Some("exec git commit --amend --allow-empty --no-verify -F msg".into()),
            },
        );
        let spec = write_spec(dir.path(), &EditorSpec::Transform { map }).unwrap();
        let todo_path = dir.path().join("git-rebase-todo");
        std::fs::write(
            &todo_path,
            "label master\n\nreset master\n\npick aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa first\npick bbbb second\nmerge -C deadbeef side # label\npick cccc third\nupdate-ref refs/heads/master\n",
        )
        .unwrap();
        run_rebase_editor(&spec, &todo_path).unwrap();
        let out = std::fs::read_to_string(&todo_path).unwrap();
        // Structure lines keep their order and text; picks are rewritten in
        // place, the exec line is injected after its commit.
        assert_eq!(
            out,
            "label master\n\
             \n\
             reset master\n\
             \n\
             pick aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa first\n\
             fixup bbbb second\n\
             merge -C deadbeef side # label\n\
             pick cccc third\n\
             exec git commit --amend --allow-empty --no-verify -F msg\n\
             update-ref refs/heads/master\n"
        );
    }

    #[test]
    fn entries_from_todo_items_maps_actions() {
        use rebased_types::ops::RebaseTodoItem;
        let items = vec![
            RebaseTodoItem {
                action: RebaseTodoAction::Pick,
                hash: Some("aaa".into()),
                message: Some("first subject".into()),
            },
            RebaseTodoItem {
                action: RebaseTodoAction::Reword,
                hash: Some("bbb".into()),
                message: Some("new message\n\nbody".into()),
            },
        ];
        let entries = entries_from_todo_items(&items);
        assert_eq!(entries[0].subject, "first subject");
        assert_eq!(entries[0].message, None);
        assert_eq!(entries[1].subject, "new message");
        assert_eq!(entries[1].message.as_deref(), Some("new message\n\nbody"));
    }
}
