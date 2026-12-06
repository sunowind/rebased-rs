//! `diff` namespace: file diffs (docs/CONTRACTS.md §7 `diff.getDiff`).

use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, parse_params, to_json, unknown_method};
use crate::handlers::{checked_repo_path, normalize_revision};
use crate::rpc::RpcError;
use crate::AppState;

/// Dispatches `diff.*`.
pub async fn dispatch(
    _app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "getDiff" => {
            let p: GetDiffParams = parse_params(params, "diff.getDiff")?;
            if p.path.trim().is_empty() {
                return Err(invalid("diff.getDiff requires a path"));
            }
            let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
            let result = state
                .log
                .get_diff(
                    &root,
                    &p.path,
                    &normalize_revision(&p.before),
                    &normalize_revision(&p.after),
                    params_context(&p),
                )
                .await?;
            to_json(&result)
        }
        other => Err(unknown_method("diff", other)),
    }
}

fn params_context(p: &GetDiffParams) -> u32 {
    p.context.unwrap_or(3)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetDiffParams {
    /// `diff.getDiff` uses `repoRoot`; `root` is accepted as well.
    #[serde(alias = "root")]
    repo_root: String,
    path: String,
    #[serde(default)]
    before: String,
    #[serde(default)]
    after: String,
    #[serde(default)]
    context: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_diff_params_accept_both_root_spellings() {
        let a: GetDiffParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "a.rs" })).unwrap();
        assert_eq!(a.repo_root, "/r");
        let b: GetDiffParams =
            serde_json::from_value(serde_json::json!({ "root": "/r", "path": "a.rs" })).unwrap();
        assert_eq!(b.repo_root, "/r");
        assert_eq!(params_context(&b), 3);
    }
}
