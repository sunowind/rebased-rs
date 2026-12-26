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
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Embedded copy of the terminal launcher so `Rebased > Install Command Line…`
/// works from any `.app` bundle location without needing the source checkout.
const LAUNCHER_SCRIPT: &str = include_str!("../../scripts/rebased");
const LAUNCHER_MARKER: &str = "Terminal launcher for Rebased.app";

/// Outcome of installing the `rebased` CLI launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CliInstallResult {
    pub target: PathBuf,
    pub already_installed: bool,
    pub in_path: bool,
}

/// Installs the `rebased` launcher into `~/.local/bin/rebased`.
pub(crate) fn install_cli(path_env: &OsStr) -> Result<CliInstallResult, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    install_cli_into(&home.join(".local/bin"), path_env)
}

/// Installs the `rebased` launcher into `target_dir/rebased`, replacing only
/// a previous Rebased launcher (or symlink named `rebased`).
pub(crate) fn install_cli_into(
    target_dir: &Path,
    path_env: &OsStr,
) -> Result<CliInstallResult, String> {
    let target = target_dir.join("rebased");
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("Failed to create {}: {e}", target_dir.display()))?;

    let mut already_installed = false;
    match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                return Err(format!("Cannot replace directory at {}.", target.display()));
            } else if meta.file_type().is_symlink() {
                let link_target = std::fs::read_link(&target)
                    .map_err(|e| format!("Failed to inspect symlink {}: {e}", target.display()))?;
                if link_target.file_name() != Some(OsStr::new("rebased")) {
                    return Err(format!(
                        "Refusing to overwrite unrelated symlink at {} (-> {}).",
                        target.display(),
                        link_target.display()
                    ));
                }
            } else {
                let existing = std::fs::read(&target)
                    .map_err(|e| format!("Failed to read {}: {e}", target.display()))?;
                if existing == LAUNCHER_SCRIPT.as_bytes() && is_executable(&meta) {
                    already_installed = true;
                } else {
                    let text = String::from_utf8_lossy(&existing);
                    if !text.contains(LAUNCHER_MARKER) {
                        return Err(format!(
                            "Refusing to overwrite existing file at {}.",
                            target.display()
                        ));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("Failed to inspect {}: {e}", target.display()));
        }
    }

    if !already_installed {
        write_executable_atomic(target_dir, &target, LAUNCHER_SCRIPT.as_bytes())?;
    }

    Ok(CliInstallResult {
        in_path: dir_is_in_path(target_dir, path_env),
        target,
        already_installed,
    })
}

/// Formats the title and body shown after installing the CLI launcher.
pub(crate) fn format_install_message(result: &CliInstallResult) -> (&'static str, String) {
    let title = if result.already_installed {
        "Command Line Tool Already Installed"
    } else {
        "Command Line Tool Installed"
    };
    let status = if result.already_installed {
        format!(
            "The 'rebased' command is already installed at:\n{}",
            result.target.display()
        )
    } else {
        format!(
            "Installed the 'rebased' command at:\n{}",
            result.target.display()
        )
    };
    let next = if result.in_path {
        "You can now run 'rebased .' in a terminal to open a repository.".to_string()
    } else {
        let dir = result
            .target
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "~/.local/bin".to_string());
        format!("Add {dir} to your PATH to use it in a terminal:\n\nexport PATH=\"{dir}:$PATH\"")
    };
    (title, format!("{status}\n\n{next}"))
}

fn dir_is_in_path(dir: &Path, path_env: &OsStr) -> bool {
    let dir_canon = dir.canonicalize().ok();
    std::env::split_paths(path_env).any(|entry| {
        if entry == dir {
            return true;
        }
        if let Some(ref canon) = dir_canon {
            return entry.canonicalize().ok().as_ref() == Some(canon);
        }
        false
    })
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    true
}

fn write_executable_atomic(dir: &Path, target: &Path, contents: &[u8]) -> Result<(), String> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = dir.join(format!(".rebased-install-{pid}-{nanos}"));

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| {
            format!(
                "Failed to create temporary file {}: {e}",
                tmp_path.display()
            )
        })?;

    let write_res = (|| -> Result<(), String> {
        file.write_all(contents)
            .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
        file.flush()
            .map_err(|e| format!("Failed to flush {}: {e}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = file
                .metadata()
                .map_err(|e| format!("Failed to read metadata for {}: {e}", tmp_path.display()))?
                .permissions();
            perms.set_mode(0o755);
            file.set_permissions(perms)
                .map_err(|e| format!("Failed to chmod {}: {e}", tmp_path.display()))?;
        }
        drop(file);
        std::fs::rename(&tmp_path, target)
            .map_err(|e| format!("Failed to install {}: {e}", target.display()))
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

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

    fn temp_bin_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rebased-cli-test-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn install_cli_writes_executable_and_is_idempotent() {
        let dir = temp_bin_dir("fresh");
        let path_env = std::ffi::OsString::from(format!("/usr/bin:{}", dir.display()));
        let first = install_cli_into(&dir, &path_env).unwrap();
        assert_eq!(first.target, dir.join("rebased"));
        assert!(!first.already_installed);
        assert!(first.in_path);
        assert_eq!(
            std::fs::read(&first.target).unwrap(),
            LAUNCHER_SCRIPT.as_bytes()
        );
        assert!(is_executable(&std::fs::metadata(&first.target).unwrap()));

        let second = install_cli_into(&dir, &path_env).unwrap();
        assert!(second.already_installed);
        assert!(second.in_path);

        let (title, body) = format_install_message(&first);
        assert_eq!(title, "Command Line Tool Installed");
        assert!(body.contains("rebased ."));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_cli_reports_missing_path_entry() {
        let dir = temp_bin_dir("no-path");
        let res = install_cli_into(&dir, OsStr::new("/usr/bin:/bin")).unwrap();
        assert!(!res.in_path);
        let (_, body) = format_install_message(&res);
        assert!(body.contains("export PATH="));
        assert!(body.contains(&dir.display().to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_cli_refuses_to_overwrite_unrelated_file() {
        let dir = temp_bin_dir("unrelated");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("rebased");
        std::fs::write(&target, b"#!/bin/sh\necho custom\n").unwrap();
        let err = install_cli_into(&dir, OsStr::new("")).unwrap_err();
        assert!(err.contains("Refusing to overwrite"));
        assert_eq!(std::fs::read(&target).unwrap(), b"#!/bin/sh\necho custom\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn install_cli_replaces_rebased_symlink_without_touching_target() {
        let dir = temp_bin_dir("symlink");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let orig = outside.join("rebased");
        std::fs::write(&orig, b"old launcher").unwrap();
        let target = dir.join("rebased");
        std::os::unix::fs::symlink(&orig, &target).unwrap();

        let res = install_cli_into(&dir, OsStr::new("")).unwrap();
        assert!(!res.already_installed);
        assert!(!std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&orig).unwrap(), b"old launcher");
        assert_eq!(std::fs::read(&target).unwrap(), LAUNCHER_SCRIPT.as_bytes());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
