//! `blame` namespace: annotated file view (docs/CONTRACTS.md §7 and the
//! `blame.fileContent` appendix method of P1-E).

use rebased_core::log::blame::BlameOptions;
use serde::Deserialize;
use serde_json::Value;

use crate::errors::{invalid, parse_params, to_json, unknown_method};
use crate::handlers::app::{typed_params, typed_result};
use crate::handlers::checked_repo_path;
use crate::rpc::RpcError;
use crate::AppState;

/// Dispatches `blame.*`.
pub async fn dispatch(
    _app: &tauri::AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "blameFile" => {
            let p: BlameParams = parse_params(params, "blame.blameFile")?;
            check(&p)?;
            // Only opened repositories, only paths that stay inside them.
            let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
            let opts = p.opts.unwrap_or_default().into();
            let lines = state
                .log
                .blame_file(&root, &p.path, p.revision.as_deref(), opts)
                .await?;
            to_json(&lines)
        }
        "fileContent" => {
            let p: BlameParams = parse_params(params, "blame.fileContent")?;
            check(&p)?;
            let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
            let content = state
                .log
                .file_content(&root, &p.path, p.revision.as_deref())
                .await?;
            Ok(Value::String(content))
        }
        other => Err(unknown_method("blame", other)),
    }
}

fn check(p: &BlameParams) -> Result<(), RpcError> {
    if p.repo_root.trim().is_empty() {
        return Err(invalid("blame requires a repoRoot"));
    }
    if p.path.trim().is_empty() {
        return Err(invalid("blame requires a path"));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlameParams {
    #[serde(alias = "root")]
    repo_root: String,
    path: String,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    opts: Option<BlameOptionsDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlameOptionsDto {
    #[serde(default)]
    ignore_whitespace: bool,
    #[serde(default)]
    detect_movements_within_file: bool,
    #[serde(default)]
    detect_movements_across_files: bool,
}

impl From<BlameOptionsDto> for BlameOptions {
    fn from(dto: BlameOptionsDto) -> BlameOptions {
        BlameOptions {
            ignore_whitespace: dto.ignore_whitespace,
            detect_movements_within_file: dto.detect_movements_within_file,
            detect_movements_across_files: dto.detect_movements_across_files,
        }
    }
}

// =====================================================================
// Stage 2A — strongly typed tauri-specta commands. Delegating to `dispatch`
// keeps `checked_repo_path` and the blame options mapping identical.
// =====================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BlameOptionsPatch {
    #[serde(default)]
    pub ignore_whitespace: bool,
    #[serde(default)]
    pub detect_movements_within_file: bool,
    #[serde(default)]
    pub detect_movements_across_files: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BlameFileParams {
    pub repo_root: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub opts: Option<BlameOptionsPatch>,
}

#[tauri::command]
#[specta::specta]
pub async fn blame_blame_file(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: BlameFileParams,
) -> Result<Vec<rebased_types::BlameLine>, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "blameFile",
        Some(typed_params(&params, "blame.blameFile")?),
    )
    .await?;
    typed_result(value, "blame.blameFile")
}

#[tauri::command]
#[specta::specta]
pub async fn blame_file_content(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: BlameFileParams,
) -> Result<String, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "fileContent",
        Some(typed_params(&params, "blame.fileContent")?),
    )
    .await?;
    typed_result(value, "blame.fileContent")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;

    #[test]
    fn blame_params_carry_the_optional_movement_flags() {
        let p: BlameParams = serde_json::from_value(serde_json::json!({
            "repoRoot": "/r",
            "path": "a.rs",
            "revision": "HEAD~1",
            "opts": { "ignoreWhitespace": true, "detectMovementsAcrossFiles": true },
        }))
        .unwrap();
        let opts: BlameOptions = p.opts.unwrap().into();
        assert!(opts.ignore_whitespace);
        assert!(!opts.detect_movements_within_file);
        assert!(opts.detect_movements_across_files);
        assert_eq!(p.revision.as_deref(), Some("HEAD~1"));
    }

    #[test]
    fn defaults_disable_every_option() {
        let p: BlameParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "a" })).unwrap();
        let opts: BlameOptions = p.opts.unwrap_or_default().into();
        assert!(!opts.ignore_whitespace && !opts.detect_movements_across_files);
    }

    #[test]
    fn params_accept_the_root_alias_and_an_absent_revision() {
        let p: BlameParams =
            serde_json::from_value(serde_json::json!({ "root": "/r", "path": "a.rs" }))
                .unwrap();
        assert_eq!(p.repo_root, "/r");
        assert_eq!(p.revision, None);
    }

    /// `blame.*` param validation runs before any git command.
    #[test]
    fn check_requires_a_repository_and_a_path() {
        let missing_root: BlameParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "  ", "path": "a.rs" }))
                .unwrap();
        let error = check(&missing_root).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "blame requires a repoRoot");

        let missing_path: BlameParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "" }))
                .unwrap();
        let error = check(&missing_path).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "blame requires a path");

        let ok: BlameParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "a.rs" }))
                .unwrap();
        assert!(check(&ok).is_ok());
    }

    /// `blame.blameFile` / `blame.fileContent` on a real repository: the
    /// optional revision picks the annotated / read snapshot.
    #[tokio::test]
    async fn blame_and_file_content_follow_the_requested_revision() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("blame");
        let first = test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        test_support::write(&dir, "a.txt", "hello\nsecond line\n");
        test_support::commit_all(&dir, "extend a.txt");
        let head = test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root).await.unwrap();

        // The gate of `blame.fileContent` / `blame.blameFile`.
        let (checked_root, absolute) = checked_repo_path(&state, &root, "a.txt").unwrap();
        assert_eq!(checked_root, root);
        assert_eq!(absolute, std::path::Path::new(&root).join("a.txt"));

        // Working revision: the untouched first line still belongs to the
        // first commit, the appended line to the second one.
        let lines = state
            .log
            .blame_file(&root, "a.txt", None, BlameOptions::default())
            .await
            .unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, 0);
        assert_eq!(lines[0].hash, first);
        assert_eq!(lines[0].summary, "initial");
        assert_eq!(lines[1].hash, head);
        assert_eq!(lines[1].summary, "extend a.txt");
        assert_eq!(lines[0].filename, "a.txt");
        assert_eq!(lines[0].author, "Test");

        // An explicit revision blames that snapshot (one line, first commit).
        let lines = state
            .log
            .blame_file(&root, "a.txt", Some(&first), BlameOptions::default())
            .await
            .unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].hash, first);
        assert_eq!(lines[0].summary, "initial");

        // `blame.fileContent`: same revision switch, no blame metadata.
        assert_eq!(
            state.log.file_content(&root, "a.txt", None).await.unwrap(),
            "hello\nsecond line\n"
        );
        assert_eq!(
            state
                .log
                .file_content(&root, "a.txt", Some(&first))
                .await
                .unwrap(),
            "hello\n"
        );

        // Unknown revision and unknown path are errors, not empty results.
        assert!(
            state
                .log
                .blame_file(&root, "a.txt", Some("no-such-rev"), BlameOptions::default())
                .await
                .is_err()
        );
        assert!(
            state
                .log
                .blame_file(&root, "missing.txt", None, BlameOptions::default())
                .await
                .is_err()
        );
        test_support::assert_clean(&dir);
    }

    /// Paths of `blame.*` requests may not escape the repository nor reach the
    /// git metadata directory.
    #[tokio::test]
    async fn blame_paths_reject_escapes_and_git_metadata() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("blame-paths");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root).await.unwrap();

        for bad in [
            "../outside.txt",
            "/etc/passwd",
            ".git/config",
            ".GIT/HEAD",
            "./a.txt/../.git/config",
            "a\0b",
        ] {
            let error = checked_repo_path(&state, &root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
        // A repository that is not open is rejected as notFound.
        let error = checked_repo_path(&state, "/tmp/rebased-not-open", "a.txt").unwrap_err();
        assert_eq!(error.code, "notFound");
        test_support::assert_clean(&dir);
    }
}
