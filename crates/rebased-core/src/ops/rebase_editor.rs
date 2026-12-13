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
///
/// A `pick` keeps an explicit message: the web dialog squashes by leaving the
/// group root a `pick` and storing the combined message on it, so dropping
/// the message here would lose the user's merge title (the entry is still
/// written as `pick`, the message is applied with the `exec amend` line of
/// its group).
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
                    // For these actions the message only doubles as the subject.
                    RebaseTodoAction::Edit | RebaseTodoAction::Drop => None,
                    _ => message,
                },
            }
        })
        .collect()
}

/// Shortest accepted commit hash (an abbreviated SHA-1).
const MIN_HASH_LEN: usize = 4;
/// Longest accepted commit hash (a full SHA-1).
const MAX_HASH_LEN: usize = 40;

/// Checks that `hash` is a plain abbreviated / full git hash. The hash is
/// interpolated into a `git-rebase-todo` line, so anything that could split
/// or extend the line (newlines, spaces, `;`, quotes…) is refused.
fn validate_hash(hash: &str) -> Result<(), CoreError> {
    if (MIN_HASH_LEN..=MAX_HASH_LEN).contains(&hash.len())
        && hash.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Ok(());
    }
    Err(CoreError::Invalid(format!(
        "invalid commit hash in the rebase todo: {hash:?}"
    )))
}

/// Collapses `\r` / `\n` of a subject to spaces: a subject comes from a
/// commit message, so it may contain newlines, and a raw newline would end
/// the todo line and let a crafted message inject commands (`exec …`).
fn sanitize_subject(subject: &str) -> String {
    subject
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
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

/// The actual Git worktree and its per-worktree metadata, not the common
/// directory shared by linked worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseWorktreePin {
    root: std::path::PathBuf,
    git_dir: std::path::PathBuf,
    #[cfg(unix)]
    root_id: (u64, u64),
    #[cfg(unix)]
    git_dir_id: (u64, u64),
}

impl RebaseWorktreePin {
    pub fn capture(root: &Path, git_dir: &Path) -> Result<Self, CoreError> {
        let root = root.canonicalize()?;
        let git_dir = git_dir.canonicalize()?;
        #[cfg(unix)]
        let identity = |path: &Path| -> Result<(u64, u64), CoreError> {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(path)?;
            if !meta.is_dir() {
                return Err(CoreError::Invalid(
                    "Git worktree path is not a directory".into(),
                ));
            }
            Ok((meta.dev(), meta.ino()))
        };
        Ok(Self {
            #[cfg(unix)]
            root_id: identity(&root)?,
            #[cfg(unix)]
            git_dir_id: identity(&git_dir)?,
            root,
            git_dir,
        })
    }

    fn matches_todo(&self, dir: &Path) -> Result<bool, CoreError> {
        Ok(dir.canonicalize()? == self.git_dir.join("rebase-merge")
            && Self::capture(&self.root, &self.git_dir)? == *self)
    }
}

/// Expected Git state for a todo reviewed against a specific branch tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebasePin {
    pub worktree: RebaseWorktreePin,
    pub branch: String,
    pub head: String,
    pub base: Option<String>,
}

/// The whole `--rebase-editor` spec file (consumed by [`run_rebase_editor`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum EditorSpec {
    /// Replace git's todo with this text wholesale (see [`build_todo`]).
    Replace {
        todo: String,
    },
    ReplacePinned {
        todo: String,
        pin: RebasePin,
    },
    /// Rewrite git's own todo line by line (`--rebase-merges` mode): only the
    /// matching `pick` lines change, structure lines are preserved.
    Transform {
        map: BTreeMap<String, TransformEntry>,
    },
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
/// Only on Windows are backslashes turned into forward slashes (the host
/// shell there is not a POSIX `sh`); on POSIX paths a literal backslash is a
/// valid file name character and is kept as is.
pub fn shell_quote(s: &str) -> String {
    #[cfg(windows)]
    let s = s.replace('\\', "/");
    format!("'{}'", s.replace('\'', "'\\''"))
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
        validate_hash(&entries[k].hash)?;
        let action = entries[k].action;
        let subject = sanitize_subject(&entries[k].subject);
        if action == RebaseTodoAction::Drop {
            lines.push(format!("drop {} {}", entries[k].hash, subject));
            continue;
        }
        let git_action = match action {
            RebaseTodoAction::Reword => "pick",
            RebaseTodoAction::Squash => "fixup",
            other => todo_action_name(other),
        };
        lines.push(format!("{} {} {}", git_action, entries[k].hash, subject));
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
            // Dropped entries can separate two group members but never
            // execute the group's amend. Stop at the last retained member.
            while last > k && entries[last].action == RebaseTodoAction::Drop {
                last -= 1;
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
        validate_hash(&entry.hash)?;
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
        map.insert(entry.hash.clone(), TransformEntry { action, exec });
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
        EditorSpec::ReplacePinned { todo, pin } => {
            let dir = todo_path
                .parent()
                .ok_or_else(|| CoreError::Invalid("Missing Git rebase state directory".into()))?;
            if !pin.worktree.matches_todo(dir)? {
                return Err(CoreError::Invalid(
                    "Git rebase worktree changed; reopen the Log menu".into(),
                ));
            }
            // Git creates these before invoking the editor; check what Git is
            // actually about to operate on, not just the earlier app preflight.
            for (name, expected) in [
                ("head-name", Some(pin.branch.as_str())),
                ("orig-head", Some(pin.head.as_str())),
                ("onto", pin.base.as_deref()),
            ] {
                if let Some(expected) = expected {
                    let actual = fs::read_to_string(dir.join(name))?;
                    if actual.strip_suffix('\n') != Some(expected) {
                        return Err(CoreError::Invalid(
                            "Git rebase state changed; reopen the Log menu".into(),
                        ));
                    }
                }
            }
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
                out.push(format!(
                    "{} {}{}",
                    todo_action_name(entry.action),
                    hash,
                    rest
                ));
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

    /// A todo entry. A short `hash` is repeated up to the 4-char minimum
    /// (`a` → `aaaa`) so that it passes the hash validation.
    fn entry(hash: &str, action: RebaseTodoAction, message: Option<&str>) -> RebaseEntry {
        let hash = hash.repeat(4);
        RebaseEntry {
            hash: hash.clone(),
            subject: hash.to_uppercase(),
            action,
            message: message.map(str::to_string),
        }
    }

    #[test]
    fn pinned_todo_is_only_replaced_when_git_bound_the_reviewed_state() {
        let dir = TempDir::new("pinned-todo");
        let git_dir = dir.path().join(".git");
        let rebase_dir = git_dir.join("rebase-merge");
        fs::create_dir_all(&rebase_dir).unwrap();
        let todo = rebase_dir.join("git-rebase-todo");
        let pin = RebasePin {
            worktree: RebaseWorktreePin::capture(dir.path(), &git_dir).unwrap(),
            branch: "refs/heads/main".into(),
            head: "a".repeat(40),
            base: Some("b".repeat(40)),
        };
        let markers = [
            ("head-name", pin.branch.as_str()),
            ("orig-head", pin.head.as_str()),
            ("onto", pin.base.as_deref().unwrap()),
        ];
        for (name, value) in markers {
            fs::write(rebase_dir.join(name), format!("{value}\n")).unwrap();
        }
        let spec = write_spec(
            dir.path(),
            &EditorSpec::ReplacePinned {
                todo: "reviewed todo\n".into(),
                pin: pin.clone(),
            },
        )
        .unwrap();
        for (name, value) in markers {
            fs::write(&todo, "original Git todo\n").unwrap();
            fs::write(rebase_dir.join(name), "stale\n").unwrap();
            assert!(run_rebase_editor(&spec, &todo).is_err(), "{name}");
            assert_eq!(fs::read_to_string(&todo).unwrap(), "original Git todo\n");
            fs::write(rebase_dir.join(name), format!("{value}\n")).unwrap();
        }
        run_rebase_editor(&spec, &todo).unwrap();
        assert_eq!(fs::read_to_string(&todo).unwrap(), "reviewed todo\n");
        let other_dir = dir.path().join("other");
        fs::create_dir(&other_dir).unwrap();
        let other_todo = other_dir.join("git-rebase-todo");
        fs::write(&other_todo, "other todo\n").unwrap();
        for (name, value) in markers {
            fs::write(other_dir.join(name), format!("{value}\n")).unwrap();
        }
        assert!(run_rebase_editor(&spec, &other_todo).is_err());
        assert_eq!(fs::read_to_string(other_todo).unwrap(), "other todo\n");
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
            &[
                "pick aaaa AAAA",
                "pick bbbb BBBB",
                "fixup cccc CCCC",
                "fixup dddd DDDD"
            ]
        );
        assert!(lines[4].starts_with("exec git commit --amend"));
        assert!(lines[4].contains("--allow-empty --no-verify -F "));
        assert_eq!(lines[5], "drop eeee EEEE");
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn pick_with_a_message_applies_it_after_its_squash_group() {
        // The web dialog squashes by leaving the group root a `pick` and
        // storing the combined message on it: the message must be applied
        // once, after the last fixup of the group.
        let dir = TempDir::new("todo-pick-message");
        let todo = build_todo(
            vec![
                entry("a", RebaseTodoAction::Pick, None),
                entry("b", RebaseTodoAction::Pick, Some("merged title\n\nbody")),
                entry("c", RebaseTodoAction::Squash, None),
            ],
            dir.path(),
        )
        .unwrap();
        let lines: Vec<&str> = todo.trim().split('\n').collect();
        assert_eq!(
            lines[..3],
            ["pick aaaa AAAA", "pick bbbb BBBB", "fixup cccc CCCC"]
        );
        assert_eq!(lines.len(), 4, "{todo:?}");
        assert!(lines[3].starts_with("exec git commit --amend"));
        let msg = std::fs::read_to_string(dir.path().join("msg-0.txt")).unwrap();
        assert_eq!(msg, "merged title\n\nbody");
    }

    #[test]
    fn trailing_drop_never_swallows_the_previous_squash_message() {
        let dir = TempDir::new("todo-squash-drop");
        let todo = build_todo(
            vec![
                entry("a", RebaseTodoAction::Pick, Some("combined")),
                entry("b", RebaseTodoAction::Drop, None),
                entry("c", RebaseTodoAction::Squash, None),
                entry("d", RebaseTodoAction::Drop, None),
                entry("e", RebaseTodoAction::Reword, Some("unrelated")),
            ],
            dir.path(),
        )
        .unwrap();
        let lines: Vec<_> = todo.lines().collect();
        assert_eq!(lines.len(), 7, "{todo}");
        assert_eq!(
            lines[..3],
            ["pick aaaa AAAA", "drop bbbb BBBB", "fixup cccc CCCC"]
        );
        assert!(lines[3].starts_with("exec git commit --amend") && lines[3].contains("msg-0.txt"));
        assert_eq!(lines[4..6], ["drop dddd DDDD", "pick eeee EEEE"]);
        assert!(lines[6].starts_with("exec git commit --amend") && lines[6].contains("msg-1.txt"));
        assert_eq!(
            fs::read_to_string(dir.path().join("msg-0.txt")).unwrap(),
            "combined"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("msg-1.txt")).unwrap(),
            "unrelated"
        );
    }

    #[test]
    fn adjacent_groups_keep_special_messages_separate() {
        let dir = TempDir::new("adjacent groups ' ");
        let first = "quote ' $HOME `echo no` \\ emoji 🦀\n\nbody";
        let second = "second \"message\"\nline";
        let todo = build_todo(
            vec![
                entry("a", RebaseTodoAction::Pick, Some(first)),
                entry("b", RebaseTodoAction::Fixup, None),
                entry("c", RebaseTodoAction::Pick, Some(second)),
                entry("d", RebaseTodoAction::Squash, None),
            ],
            dir.path(),
        )
        .unwrap();
        let lines: Vec<_> = todo.lines().collect();
        assert_eq!(lines.len(), 6);
        assert!(lines[2].starts_with("exec git commit --amend"));
        assert!(lines[5].starts_with("exec git commit --amend"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("msg-0.txt")).unwrap(),
            first
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("msg-1.txt")).unwrap(),
            second
        );
    }

    #[test]
    fn todo_refuses_hashes_with_injected_commands() {
        let dir = TempDir::new("todo-bad-hash");
        for bad in [
            "aaaa\nexec touch /tmp/pwn",
            "aaaa exec touch /tmp/pwn",
            "aaaa;exec touch /tmp/pwn",
            "zzzz",
            "abc",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "",
        ] {
            let mut e = entry("a", RebaseTodoAction::Pick, None);
            e.hash = bad.to_string();
            let err = build_todo(vec![e], dir.path()).unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
        }
    }

    #[test]
    fn transform_map_refuses_hashes_with_injected_commands() {
        let dir = TempDir::new("map-bad-hash");
        let mut e = entry("aaaa", RebaseTodoAction::Reword, Some("new"));
        e.hash = "aaaa\nexec touch /tmp/pwn".into();
        let err = make_transform_map(&[e], dir.path()).unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)), "{err:?}");
    }

    #[test]
    fn subject_newlines_cannot_inject_todo_commands() {
        let dir = TempDir::new("todo-subject");
        let mut e = entry("a", RebaseTodoAction::Pick, None);
        e.subject = "harmless\nexec touch /tmp/pwn".into();
        let todo = build_todo(vec![e], dir.path()).unwrap();
        let lines: Vec<&str> = todo.trim().split('\n').collect();
        assert_eq!(lines, ["pick aaaa harmless exec touch /tmp/pwn"]);
        assert!(!lines.iter().any(|l| l.starts_with("exec ")), "{todo:?}");
    }

    #[test]
    fn shell_quote_keeps_posix_backslashes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        #[cfg(not(windows))]
        assert_eq!(shell_quote("/tmp/a\\b"), "'/tmp/a\\b'");
        #[cfg(windows)]
        assert_eq!(shell_quote("/tmp/a\\b"), "'/tmp/a/b'");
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
        // A `pick` keeps its explicit message: it is the squash group root's
        // combined message in the web dialog.
        assert_eq!(entries[0].message.as_deref(), Some("first subject"));
        assert_eq!(entries[1].subject, "new message");
        assert_eq!(entries[1].message.as_deref(), Some("new message\n\nbody"));
        // A pick without a message stays message-less.
        let entries = entries_from_todo_items(&[RebaseTodoItem {
            action: RebaseTodoAction::Pick,
            hash: Some("cccc".into()),
            message: None,
        }]);
        assert_eq!(entries[0].message, None);
        assert_eq!(entries[0].subject, "cccc");
    }
}
