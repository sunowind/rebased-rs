//! `blame` namespace: annotated file view (docs/CONTRACTS.md §7 and the
//! `blame.fileContent` appendix method of P1-E).

use rebased_core::log::blame::BlameOptions;
use serde::Deserialize;
use serde_json::Value;

use crate::errors::{invalid, parse_params, to_json, unknown_method};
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
        "blameFile" | "blameRevision" => {
            let p: BlameParams = parse_params(params, "blame.blameFile")?;
            check(&p)?;
            // Only opened repositories, only paths that stay inside them.
            let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
            let revision = if method == "blameRevision" {
                Some(p.revision.clone().unwrap_or_else(|| "HEAD".into()))
            } else {
                p.revision.clone()
            };
            let opts = p.opts.unwrap_or_default().into();
            let lines = state
                .log
                .blame_file(&root, &p.path, revision.as_deref(), opts)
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
