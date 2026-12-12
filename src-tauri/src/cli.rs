//! Startup argument parsing.
//!
//! The GUI binary serves two entry paths:
//!
//! 1. **Normal GUI launch** (`rebased`, `rebased .`, `rebased /path/to/repo`):
//!    collects any positional paths (resolving relative paths against `cwd`,
//!    ignoring macOS Finder flags such as `-psn_0_12345`) so the app opens
//!    those repositories on cold boot or forwards them to an already running
//!    instance via `tauri-plugin-single-instance`.
//! 2. **Interactive-rebase sequence editor** (`GIT_SEQUENCE_EDITOR`):
//!    `rebased-rs --rebase-editor <spec-json> <todo-file>` rewrites git's todo
//!    file via `rebased_core::ops::rebase_editor` and exits (0 / 1) before any
//!    Tauri window or single-instance lock is created.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// How the process was started, decided before Tauri boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    /// Normal desktop application with optional repository paths to open.
    Gui { open_paths: Vec<PathBuf> },
    /// `--rebase-editor <spec-path> <todo-path>` early-exit submode.
    RebaseEditor {
        spec_path: String,
        todo_path: String,
    },
}

/// Parses `args` (including `argv[0]`) using the process's current working
/// directory for relative path resolution.
pub fn parse_args<I, S>(args: I) -> Result<Startup, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let cwd = std::env::current_dir().ok();
    parse_args_with_cwd(args, cwd.as_deref())
}

/// Parses `args` (including `argv[0]`) into a [`Startup`] mode, resolving
/// relative CLI paths against `cwd`.
///
/// The `--rebase-editor` flag may appear anywhere after the executable (git
/// appends the todo path as the last argument of `GIT_SEQUENCE_EDITOR`).
pub fn parse_args_with_cwd<I, S>(args: I, cwd: Option<&Path>) -> Result<Startup, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    if let Some(pos) = args.iter().position(|a| a == "--rebase-editor") {
        let spec_path = args
            .get(pos + 1)
            .filter(|s| !s.is_empty())
            .cloned()
            .ok_or_else(|| "--rebase-editor requires <spec-path> <todo-path>".to_string())?;
        let todo_path = args
            .get(pos + 2)
            .filter(|s| !s.is_empty())
            .cloned()
            .ok_or_else(|| "--rebase-editor requires <spec-path> <todo-path>".to_string())?;
        if let Some(extra) = args.get(pos + 3) {
            return Err(format!(
                "unexpected argument after --rebase-editor: {extra}"
            ));
        }
        return Ok(Startup::RebaseEditor {
            spec_path,
            todo_path,
        });
    }

    let mut open_paths = Vec::new();
    let mut seen = HashSet::new();
    let mut after_double_dash = false;
    for arg in args.into_iter().skip(1) {
        if arg.is_empty() {
            continue;
        }
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        // Ignore platform/launcher flags like macOS `-psn_0_12345` or `-NSDocumentRevisionsDebugMode`.
        if !after_double_dash && arg.starts_with('-') {
            continue;
        }
        let resolved = resolve_cli_path(&arg, cwd);
        if seen.insert(resolved.clone()) {
            open_paths.push(resolved);
        }
    }
    Ok(Startup::Gui { open_paths })
}

fn resolve_cli_path(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let expanded = if raw == "~" {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(rest))
            .unwrap_or_else(|| PathBuf::from(raw))
    } else {
        PathBuf::from(raw)
    };

    let abs = if expanded.is_absolute() {
        expanded
    } else if let Some(base) = cwd {
        base.join(expanded)
    } else {
        expanded
    };

    if let Ok(canon) = abs.canonicalize() {
        canon
    } else {
        lexical_normalize(&abs)
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_launch_is_gui() {
        assert_eq!(
            parse_args_with_cwd(["rebased-rs"], Some(Path::new("/tmp"))).unwrap(),
            Startup::Gui { open_paths: vec![] }
        );
        // Unrelated flags (e.g. macOS `-psn_*`) are ignored on the GUI path.
        assert_eq!(
            parse_args_with_cwd(["rebased-rs", "-psn_0_12345"], Some(Path::new("/tmp"))).unwrap(),
            Startup::Gui { open_paths: vec![] }
        );
    }

    #[test]
    fn gui_paths_resolve_relative_to_cwd_and_dedupe() {
        let cwd = Path::new("/nonexistent/workspace/repo");
        let parsed = parse_args_with_cwd(
            ["rebased-rs", ".", "./sub/..", "/abs/other", "."],
            Some(cwd),
        )
        .unwrap();
        assert_eq!(
            parsed,
            Startup::Gui {
                open_paths: vec![
                    PathBuf::from("/nonexistent/workspace/repo"),
                    PathBuf::from("/abs/other"),
                ],
            }
        );
    }

    #[test]
    fn double_dash_allows_leading_dash_directory_names() {
        let cwd = Path::new("/nonexistent/workspace");
        let parsed = parse_args_with_cwd(["rebased-rs", "--", "-weird-dir"], Some(cwd)).unwrap();
        assert_eq!(
            parsed,
            Startup::Gui {
                open_paths: vec![PathBuf::from("/nonexistent/workspace/-weird-dir")],
            }
        );
    }

    #[test]
    fn rebase_editor_submode_is_recognized() {
        // Exactly what `sequence_editor_command` + git produce.
        let parsed = parse_args_with_cwd(
            [
                "/Applications/Rebased.app/Contents/MacOS/rebased-rs",
                "--rebase-editor",
                "/tmp/spec 1.json",
                "/repo/.git/rebase-merge/git-rebase-todo",
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            parsed,
            Startup::RebaseEditor {
                spec_path: "/tmp/spec 1.json".into(),
                todo_path: "/repo/.git/rebase-merge/git-rebase-todo".into(),
            }
        );
    }

    #[test]
    fn missing_paths_are_rejected() {
        assert!(parse_args_with_cwd(["rebased-rs", "--rebase-editor"], None).is_err());
        assert!(
            parse_args_with_cwd(["rebased-rs", "--rebase-editor", "/tmp/spec.json"], None).is_err()
        );
        assert!(parse_args_with_cwd(
            [
                "rebased-rs",
                "--rebase-editor",
                "/tmp/spec.json",
                "/tmp/todo",
                "extra"
            ],
            None,
        )
        .is_err());
    }
}
