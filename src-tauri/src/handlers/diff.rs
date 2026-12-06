//! `diff` namespace: file diffs and the standalone diff window
//! (docs/CONTRACTS.md §7 `diff.getDiff` / `diff.open`).

use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, parse_params, to_json, unknown_method};
use crate::handlers::{checked_repo_path, normalize_revision, require_root};
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest};
use crate::AppState;

/// Dispatches `diff.*`.
pub async fn dispatch(
    app: &AppHandle,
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
        "open" => {
            let p: GetDiffParams = parse_params(params, "diff.open")?;
            let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
            let mut request = DiffWindowRequest::diff(
                &root,
                &p.path,
                &normalize_revision(&p.before),
                &normalize_revision(&p.after),
            );
            request.old_path = p.old_path;
            windows::open_diff_window(app, &request)?;
            Ok(Value::Null)
        }
        "openAt" => {
            // Convenience for the log/commit host code: repository from the
            // active one, windows keyed by the same parameters.
            let p: OpenAtParams = parse_params(params, "diff.openAt")?;
            let repo_root = require_root(state, p.root)?;
            let (repo_root, _) = checked_repo_path(state, &repo_root, &p.path)?;
            let before = normalize_revision(p.before.as_deref().unwrap_or("HEAD"));
            let after = normalize_revision(p.after.as_deref().unwrap_or("WORKTREE"));
            windows::open_diff_window(
                app,
                &DiffWindowRequest::diff(&repo_root, &p.path, &before, &after),
            )?;
            Ok(Value::Null)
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
    /// `diff.getDiff` uses `repoRoot`; `diff.open` accepts `root` as well.
    #[serde(alias = "root")]
    repo_root: String,
    path: String,
    #[serde(default)]
    old_path: Option<String>,
    #[serde(default)]
    before: String,
    #[serde(default)]
    after: String,
    #[serde(default)]
    context: Option<u32>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenAtParams {
    #[serde(default)]
    root: Option<String>,
    path: String,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    after: Option<String>,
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

    #[test]
    fn diff_window_request_normalizes_worktree_sentinels() {
        let request = DiffWindowRequest::diff(
            "/r",
            "a.rs",
            &normalize_revision("HEAD"),
            &normalize_revision("LOCAL"),
        );
        assert_eq!(request.mode, "diff");
        assert_eq!(request.after.as_deref(), Some("WORKTREE"));
        assert_eq!(normalize_revision(""), "WORKTREE");
    }

}
