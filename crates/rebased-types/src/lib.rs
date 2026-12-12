//! Shared protocol DTOs for Rebased-rs.
//!
//! Single source of truth for all cross-boundary types (Rust <-> JSON <-> TypeScript).
//! Export discipline (Stage 1, tauri-specta):
//! - `scripts/gen-types.sh` runs `cargo test -p rebased-rs export_bindings`; the
//!   `specta_builder()` in `src-tauri` exports every DTO via `.typ::<...>()` into
//!   `web/src/types/bindings.ts` (deterministic, idempotent). `bash
//!   scripts/gen-types.sh --check` fails when the file is out of date.
//! - DTO naming: camelCase JSON via `#[serde(rename_all = "camelCase")]`
//!   (specta mirrors it to the TypeScript side); field names stay identical on
//!   both sides.
//! - Timestamps / integers: large `i64`/`u64` fields are emitted as `number` via
//!   `Builder::dangerously_cast_bigints_to_number()`; `bindings.ts` never contains
//!   `bigint` (see docs/CONTRACTS.md §1.3).

pub mod branches;
pub mod commit;
pub mod git;
pub mod log;
pub mod merge;
pub mod ops;
pub mod rpc;

// Re-export every DTO so that `rebased-core` and `src-tauri` can use one flat import.

pub use branches::{
    ActionItem, BranchRef, BranchRefKind, BranchesRepo, BranchesSettings, BranchesState, RefAddress,
};
pub use commit::{
    ChangelistEntry, CommitIdentity, CommitOptionsState, CommitRepoInfo, CommitViewSettings,
    CommitViewState, DoubleClickAction, ShelfFileInfo, ShelfInfo, StashInfo,
};
pub use git::{
    Change, ChangeListInfo, ChangeStatus, Commit, CommitDetails, EdgeArrow, GraphEdge, GraphRow,
    OngoingOperation, Ref, RefType, Remote, RepoInfo, ShelvedChangeList, Stash,
};
pub use log::{
    BlameLine, ContextInfo, DetailsResult, DiffHunk, DiffLine, DiffLineKind, DiffPreviewLocation,
    FileDiffResult, LogColumnWidths, LogColumns, LogCompare, LogFilters, LogInit, LogLineRange,
    LogMe, LogMode, LogOptions, LogRepo, LogSort, LogUiSettings, ParentChanges, RefreshEvent,
    RepoHead, RevRange, RowData, RowsResult, SignatureInfo,
};
pub use merge::{
    ChangeKind, ChangeState, CompareMode, HighlightMode, IgnorePolicy, LineEdit, MergeChange,
    MergeCloseRequest, MergeFinish, MergeInit, MergeProgress, MergeResult, MergeSettings,
    MergeTitles, Side, ThreeSide, TitlePart,
};
pub use ops::{ConflictContext, PushPlan, RebaseTodoAction, RebaseTodoItem, WorktreeInfo};
pub use rpc::{
    AppSettings, AppState, ConsoleLineEvent, ConsoleLineKind, ExternalEditor, ExternalTerminal,
    ProgressEvent, RecentRepo, RepoFileContentKind, RepoListFilesResult, RepoReadFileBytesResult,
    RepoReadFileResult, RepoSummary, RepoWriteFileResult, RpcError, RpcEvent, RpcRequest,
    RpcResponse, ThemeClass, ThemeData, ThemeMode, Toast, ToastLevel,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rpc_error_camel_case_roundtrip() {
        // docs/CONTRACTS.md §2.2: { code, message, cancelled? }.
        let err = RpcError {
            code: "git.failed".to_string(),
            message: "git pull failed".to_string(),
            cancelled: Some(true),
        };
        let value = serde_json::to_value(&err).unwrap();
        assert_eq!(
            value,
            json!({"code": "git.failed", "message": "git pull failed", "cancelled": true})
        );
        let back: RpcError = serde_json::from_value(value).unwrap();
        assert_eq!(back, err);

        // `cancelled` is omitted unless the error is a user cancellation.
        let plain = RpcError {
            code: "repo.notFound".to_string(),
            message: "no such repo".to_string(),
            cancelled: None,
        };
        let value = serde_json::to_value(&plain).unwrap();
        assert_eq!(
            value,
            json!({"code": "repo.notFound", "message": "no such repo"})
        );
        let back: RpcError = serde_json::from_value(value).unwrap();
        assert_eq!(back, plain);
    }

    #[test]
    fn console_line_event_camel_case_roundtrip() {
        // docs/CONTRACTS.md §3: kind=done carries exitCode; ts is Unix milliseconds.
        let event = ConsoleLineEvent {
            kind: ConsoleLineKind::Done,
            text: "git pull".to_string(),
            repo_root: None,
            exit_code: Some(128),
            ts: 1700000000000,
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            json!({
                "kind": "done",
                "text": "git pull",
                "repoRoot": null,
                "exitCode": 128,
                "ts": 1700000000000i64
            })
        );
        let back: ConsoleLineEvent = serde_json::from_value(value).unwrap();
        assert_eq!(back, event);

        // Non-done lines omit exitCode entirely.
        let cmd = ConsoleLineEvent {
            kind: ConsoleLineKind::Cmd,
            text: "git status".to_string(),
            repo_root: Some("/repo".to_string()),
            exit_code: None,
            ts: 1700000000001,
        };
        let value = serde_json::to_value(&cmd).unwrap();
        assert_eq!(
            value,
            json!({
                "kind": "cmd",
                "text": "git status",
                "repoRoot": "/repo",
                "ts": 1700000000001i64
            })
        );
        let back: ConsoleLineEvent = serde_json::from_value(value).unwrap();
        assert_eq!(back, cmd);
    }

    #[test]
    fn app_state_camel_case_roundtrip() {
        // docs/CONTRACTS.md §4: app.getState result shape.
        let state = AppState {
            repos: vec![RepoSummary {
                root: "/repo".to_string(),
                name: "repo".to_string(),
                active_branch: Some("main".to_string()),
                head_short: Some("abc1234".to_string()),
                ahead: 1,
                behind: 2,
                has_tracked_changes: true,
                watch_error: None,
                refresh_error: None,
            }],
            recent_repos: vec![RecentRepo {
                root: "/repo".to_string(),
                name: "repo".to_string(),
                last_opened_at: 1700000000000,
            }],
            active_repo: None,
            theme: ThemeData {
                theme_class: ThemeClass::IjDark,
                dark: true,
            },
            settings: AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: 1000,
                ..AppSettings::default()
            },
        };
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(
            value,
            json!({
                "repos": [{
                    "root": "/repo",
                    "name": "repo",
                    "activeBranch": "main",
                    "headShort": "abc1234",
                    "ahead": 1,
                    "behind": 2,
                    "hasTrackedChanges": true
                }],
                "recentRepos": [{
                    "root": "/repo",
                    "name": "repo",
                    "lastOpenedAt": 1700000000000i64
                }],
                "activeRepo": null,
                "theme": {"themeClass": "ij-dark", "dark": true},
                "settings": {
                    "gitPath": null,
                    "themeMode": "auto",
                    "consoleLineLimit": 1000,
                    "externalEditor": "auto",
                    "customEditorCommand": null,
                    "externalTerminal": "auto",
                    "customTerminalCommand": null
                }
            })
        );
        let back: AppState = serde_json::from_value(value).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn change_camel_case_roundtrip() {
        // src/shared/types.ts: Change (rename carries oldPath, optional letters).
        let change = Change {
            root: "/repo".to_string(),
            path: "src/b.txt".to_string(),
            old_path: Some("src/a.txt".to_string()),
            status: ChangeStatus::Renamed,
            index: Some("M".to_string()),
            work_tree: Some(" ".to_string()),
            additions: Some(3),
            deletions: Some(4),
            binary: Some(false),
        };
        let value = serde_json::to_value(&change).unwrap();
        assert_eq!(
            value,
            json!({
                "root": "/repo",
                "path": "src/b.txt",
                "oldPath": "src/a.txt",
                "status": "R",
                "index": "M",
                "workTree": " ",
                "additions": 3,
                "deletions": 4,
                "binary": false
            })
        );
        let back: Change = serde_json::from_value(value).unwrap();
        assert_eq!(back, change);

        // Minimal change: only the required fields are on the wire.
        let minimal = Change {
            root: "/repo".to_string(),
            path: "c.txt".to_string(),
            old_path: None,
            status: ChangeStatus::Unversioned,
            index: None,
            work_tree: None,
            additions: None,
            deletions: None,
            binary: None,
        };
        let value = serde_json::to_value(&minimal).unwrap();
        assert_eq!(
            value,
            json!({"root": "/repo", "path": "c.txt", "status": "?"})
        );
        let back: Change = serde_json::from_value(value).unwrap();
        assert_eq!(back, minimal);
    }

    #[test]
    fn row_data_camel_case_roundtrip() {
        // src/shared/logProtocol.ts: RowData with short keys + embedded graph row.
        let row = RowData {
            h: "h1234".to_string(),
            p: vec!["h0000".to_string()],
            s: "Fix thing".to_string(),
            an: "Alice".to_string(),
            ae: "alice@example.com".to_string(),
            at: 1700000000,
            cn: "Committer".to_string(),
            ct: 1700000001,
            refs: vec!["refs/heads/main".to_string()],
            g: GraphRow {
                lane: 0,
                color: 1,
                edges: vec![GraphEdge {
                    from_lane: 0,
                    from_y: 1,
                    to_lane: 0,
                    to_y: 2,
                    color: 1,
                    dashed: None,
                    seg: None,
                    arrow: Some(EdgeArrow::Down),
                    jump: None,
                }],
                width: 2,
                top: Some(vec![-1, 0]),
                bottom: Some(vec![-1, 0]),
            },
            b: true,
            r: None,
        };
        let value = serde_json::to_value(&row).unwrap();
        assert_eq!(
            value,
            json!({
                "h": "h1234",
                "p": ["h0000"],
                "s": "Fix thing",
                "an": "Alice",
                "ae": "alice@example.com",
                "at": 1700000000,
                "cn": "Committer",
                "ct": 1700000001,
                "refs": ["refs/heads/main"],
                "g": {
                    "lane": 0,
                    "color": 1,
                    "edges": [{
                        "fromLane": 0, "fromY": 1, "toLane": 0, "toY": 2,
                        "color": 1, "arrow": "down"
                    }],
                    "width": 2,
                    "top": [-1, 0],
                    "bottom": [-1, 0]
                },
                "b": true
            })
        );
        let back: RowData = serde_json::from_value(value).unwrap();
        assert_eq!(back, row);
    }

    #[test]
    fn merge_finish_camel_case_roundtrip() {
        // src/shared/mergeProtocol.ts: MergeFinish (docs/CONTRACTS.md §6).
        let finish = MergeFinish {
            result: MergeResult::Resolved,
            lines: vec!["resolved line".to_string(), String::new()],
            states: vec![ChangeState {
                start: 0,
                end: 1,
                resolved_left: true,
                resolved_right: false,
                oneside: true,
            }],
            content_modified: true,
        };
        let value = serde_json::to_value(&finish).unwrap();
        assert_eq!(
            value,
            json!({
                "result": "RESOLVED",
                "lines": ["resolved line", ""],
                "states": [{
                    "start": 0, "end": 1,
                    "resolvedLeft": true, "resolvedRight": false, "oneside": true
                }],
                "contentModified": true
            })
        );
        let back: MergeFinish = serde_json::from_value(value).unwrap();
        assert_eq!(back, finish);
    }

    #[test]
    fn old_settings_json_gains_the_external_tool_defaults() {
        // A settings object persisted before the external editor / terminal keys
        // existed must still deserialize (v1 forward compatibility).
        let value = json!({ "gitPath": null, "themeMode": "dark", "consoleLineLimit": 42 });
        let settings: AppSettings = serde_json::from_value(value).unwrap();
        assert_eq!(settings.console_line_limit, 42);
        assert!(matches!(settings.theme_mode, ThemeMode::Dark));
        assert_eq!(settings.external_editor, ExternalEditor::Auto);
        assert_eq!(settings.external_terminal, ExternalTerminal::Auto);
        assert!(settings.custom_editor_command.is_none());
        assert!(settings.custom_terminal_command.is_none());

        // The wire names are frozen camelCase values.
        let value = serde_json::to_value(AppSettings {
            external_editor: ExternalEditor::Vscode,
            custom_editor_command: Some("code --goto {path}:{line}".into()),
            external_terminal: ExternalTerminal::Iterm2,
            custom_terminal_command: Some("open -a iTerm {dir}".into()),
            ..AppSettings::default()
        })
        .unwrap();
        assert_eq!(value["externalEditor"], "vscode");
        assert_eq!(value["externalTerminal"], "iterm2");
        assert_eq!(value["customEditorCommand"], "code --goto {path}:{line}");
    }
}
