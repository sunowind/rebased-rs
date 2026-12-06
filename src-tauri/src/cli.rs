//! Startup argument parsing.
//!
//! The GUI binary doubles as the interactive-rebase sequence editor
//! (`GIT_SEQUENCE_EDITOR`): `ops/history.rs` re-enters
//! `std::env::current_exe()` as
//!
//! ```text
//! rebased-rs --rebase-editor <spec-json> <todo-file>
//! ```
//!
//! In that submode the GUI must **not** start: [`main`](../main.rs) applies the
//! spec to git's todo file via `rebased_core::ops::rebase_editor` and exits
//! (0 on success, 1 on failure) before any Tauri window is created.

/// How the process was started, decided before Tauri boots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    /// Normal desktop application.
    Gui,
    /// `--rebase-editor <spec-path> <todo-path>` early-exit submode.
    RebaseEditor {
        spec_path: String,
        todo_path: String,
    },
}

/// Parses `args` (including `argv[0]`) into a [`Startup`] mode.
///
/// The flag may appear anywhere after the executable (git appends the todo
/// path as the last argument of `GIT_SEQUENCE_EDITOR`, so
/// `rebased-rs --rebase-editor <spec> <todo>` is what the host registers via
/// `rebase_editor::sequence_editor_command`).
pub fn parse_args<I, S>(args: I) -> Result<Startup, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let Some(pos) = args.iter().position(|a| a == "--rebase-editor") else {
        return Ok(Startup::Gui);
    };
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
        return Err(format!("unexpected argument after --rebase-editor: {extra}"));
    }
    Ok(Startup::RebaseEditor {
        spec_path,
        todo_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_launch_is_gui() {
        assert_eq!(
            parse_args(["rebased-rs"]).unwrap(),
            Startup::Gui
        );
        // Unrelated arguments keep the GUI path (macOS may append flags).
        assert_eq!(
            parse_args(["rebased-rs", "-psn_0_12345"]).unwrap(),
            Startup::Gui
        );
    }

    #[test]
    fn rebase_editor_submode_is_recognized() {
        // Exactly what `sequence_editor_command` + git produce.
        let parsed = parse_args([
            "/Applications/Rebased.app/Contents/MacOS/rebased-rs",
            "--rebase-editor",
            "/tmp/spec 1.json",
            "/repo/.git/rebase-merge/git-rebase-todo",
        ])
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
        assert!(parse_args(["rebased-rs", "--rebase-editor"]).is_err());
        assert!(parse_args(["rebased-rs", "--rebase-editor", "/tmp/spec.json"]).is_err());
        // An empty path is as bad as a missing one.
        assert!(parse_args(["rebased-rs", "--rebase-editor", "", "/tmp/todo"]).is_err());
        // Trailing junk would mean the caller built the command wrong.
        assert!(parse_args([
            "rebased-rs",
            "--rebase-editor",
            "/tmp/spec.json",
            "/tmp/todo",
            "/tmp/other",
        ])
        .is_err());
    }
}
