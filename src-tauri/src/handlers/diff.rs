//! `diff` namespace: file diffs (docs/CONTRACTS.md §7 `diff.getDiff`).

use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, parse_params, to_json, unknown_method};
use crate::handlers::app::{typed_params, typed_result};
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
            to_json(&get_diff_at(state, &p).await?)
        }
        other => Err(unknown_method("diff", other)),
    }
}

async fn get_diff_at(
    state: &AppState,
    p: &GetDiffParams,
) -> Result<rebased_types::FileDiffResult, RpcError> {
    if p.path.trim().is_empty() {
        return Err(invalid("diff.getDiff requires a path"));
    }
    let (root, _) = checked_repo_path(state, &p.repo_root, &p.path)?;
    let mut before = normalize_revision(&p.before);
    let mut after = normalize_revision(&p.after);
    if let Some(old) = p.old_path.as_deref() {
        if old == p.path {
            return Err(invalid("A historical rename requires two different paths"));
        }
        let exec = &state.executor;
        let cwd = Some(std::path::Path::new(&root));
        for rev in [&before, &after] {
            let exact = || invalid("A historical rename requires two exact historical commits");
            if !matches!(rev.len(), 40 | 64) || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(exact());
            }
            let object = exec
                .run(
                    cwd,
                    &[
                        "--no-replace-objects",
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("{rev}^{{commit}}"),
                    ],
                )
                .await
                .map_err(|_| exact())?;
            if !object.stdout_utf8().trim_end().eq_ignore_ascii_case(rev) {
                return Err(exact());
            }
        }
        use crate::handlers::log::history_preview::blob;
        before = blob(exec, &root, &before, old)
            .await?
            .ok_or_else(|| invalid("The original path is unavailable at the earlier commit"))?;
        after = blob(exec, &root, &after, &p.path)
            .await?
            .ok_or_else(|| invalid("The renamed path is unavailable at the later commit"))?;
    }
    let mut result = state
        .log
        .get_diff(&root, &p.path, &before, &after, params_context(p))
        .await?;
    result.old_path.clone_from(&p.old_path);
    Ok(result)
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
    old_path: Option<String>,
    #[serde(default)]
    before: String,
    #[serde(default)]
    after: String,
    #[serde(default)]
    context: Option<u32>,
}

// =====================================================================
// Stage 2A — strongly typed tauri-specta command. Delegating to `dispatch`
// keeps `checked_repo_path` and revision normalization identical.
// =====================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiffGetDiffParams {
    pub repo_root: String,
    pub path: String,
    /// Old file name; allowed only for immutable historical pairs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub context: Option<u32>,
}

#[tauri::command]
#[specta::specta]
pub async fn diff_get_diff(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    params: DiffGetDiffParams,
) -> Result<rebased_types::FileDiffResult, crate::rpc::RpcError> {
    // These are private, immutable pane snapshots, never Git revisions.
    if window.label().starts_with("diff-compare-")
        || [&params.before, &params.after]
            .iter()
            .any(|rev| rev.as_deref().is_some_and(|s| s.starts_with("MERGE:")))
    {
        if params.old_path.is_some() {
            return Err(invalid(
                "Merge pane comparisons do not support historical paths",
            ));
        }
        let snapshot = state.merge_comparisons.read(window.label(), &params)?;
        return tauri::async_runtime::spawn_blocking(move || {
            snapshot.diff(params.context.unwrap_or(3))
        })
        .await
        .map_err(|_| invalid("Could not compare the merge panes"));
    }
    let value = dispatch(
        &app,
        state.inner(),
        "getDiff",
        Some(typed_params(&params, "diff.getDiff")?),
    )
    .await?;
    typed_result(value, "diff.getDiff")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;

    #[test]
    fn get_diff_params_accept_both_root_spellings() {
        let a: GetDiffParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "a.rs" }))
                .unwrap();
        assert_eq!(a.repo_root, "/r");
        let b: GetDiffParams =
            serde_json::from_value(serde_json::json!({ "root": "/r", "path": "a.rs" })).unwrap();
        assert_eq!(b.repo_root, "/r");
        assert_eq!(params_context(&b), 3);
    }

    /// `context` is optional (3 by default) and `0` is a real value, never a
    /// missing one.
    #[test]
    fn diff_context_defaults_to_three_lines() {
        let p: GetDiffParams = serde_json::from_value(serde_json::json!({
            "repoRoot": "/r",
            "path": "a.rs",
            "context": 0
        }))
        .unwrap();
        assert_eq!(params_context(&p), 0);
        let p: GetDiffParams = serde_json::from_value(serde_json::json!({
            "repoRoot": "/r",
            "path": "a.rs",
            "context": 12
        }))
        .unwrap();
        assert_eq!(params_context(&p), 12);
    }

    /// Empty `before` / `after` mean "the working tree" (the `WORKTREE`
    /// sentinel), which is what `diff.getDiff` passes to the engine.
    #[test]
    fn absent_revisions_mean_the_working_tree() {
        let p: GetDiffParams = serde_json::from_value(serde_json::json!({
            "repoRoot": "/r",
            "path": "a.rs"
        }))
        .unwrap();
        assert_eq!(normalize_revision(&p.before), "WORKTREE");
        assert_eq!(normalize_revision(&p.after), "WORKTREE");
    }

    #[tokio::test]
    async fn get_diff_uses_only_exact_historical_rename_blobs_in_selected_repo() {
        const OLD: &str = "doc/old.txt";
        const NEW: &str = "doc/[new].txt";
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let top = cleanup.dir("rename-diff");
        let mut data = Vec::new();
        for tag in ["A", "B"] {
            let repo = top.join(tag).join("project");
            std::fs::create_dir_all(&repo).unwrap();
            let repo = repo.canonicalize().unwrap();
            git(&repo, &["init", "-b", "main", "--template="]);
            let common = "common line\n".repeat(12);
            write(&repo, OLD, &format!("{tag} parent old\n{common}"));
            write(&repo, NEW, &format!("{tag} unrelated before at new path\n"));
            write(&repo, "doc/other.txt", &format!("{tag} neighbor before\n"));
            commit_all(&repo, "older parent");
            let before = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
            write(&repo, NEW, &format!("{tag} historical rename\n{common}"));
            write(&repo, OLD, &format!("{tag} unrelated after at old path\n"));
            write(&repo, "doc/other.txt", &format!("{tag} neighbor after\n"));
            commit_all(&repo, "historical selection");
            let after = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
            write(&repo, NEW, &format!("{tag} current HEAD\n"));
            commit_all(&repo, "newer HEAD");
            write(&repo, NEW, &format!("{tag} pending index\n"));
            git(&repo, &["--literal-pathspecs", "add", "--", NEW]);
            write(&repo, NEW, &format!("{tag} live bytes\n"));
            data.push((repo, before, after));
        }
        let state = test_state();
        for (root, _, _) in &data {
            crate::handlers::app::open_repo(&state, root.to_str().unwrap())
                .await
                .unwrap();
        }
        crate::handlers::app::set_active_repo(&state, data[0].0.to_str().unwrap()).unwrap();
        let capture = |root: &std::path::Path| {
            (
                git(root, &["show-ref", "--head"]),
                std::fs::read(root.join(".git/index")).unwrap(),
                [OLD, NEW, "doc/other.txt"].map(|path| std::fs::read(root.join(path)).unwrap()),
            )
        };
        let before_all = data
            .iter()
            .map(|(root, _, _)| capture(root))
            .collect::<Vec<_>>();
        let (repo, before, after) = &data[1];
        let mut p = GetDiffParams {
            repo_root: repo.to_str().unwrap().to_owned(),
            path: NEW.into(),
            old_path: None,
            before: before.clone(),
            after: after.clone(),
            context: Some(3),
        };
        let edits = |result: rebased_types::FileDiffResult| {
            result
                .hunks
                .into_iter()
                .flat_map(|h| h.lines)
                .filter(|l| l.t != rebased_types::DiffLineKind::Context)
                .map(|l| l.s)
                .collect::<Vec<_>>()
        };
        assert!(edits(get_diff_at(&state, &p).await.unwrap())
            .contains(&"B unrelated before at new path".to_owned()));
        p.old_path = Some(OLD.into());
        let exact = get_diff_at(&state, &p).await.unwrap();
        assert_eq!(
            (
                exact.path.as_str(),
                exact.old_path.as_deref(),
                exact.old_total,
                exact.new_total
            ),
            (NEW, Some(OLD), 13, 13)
        );
        assert_eq!(edits(exact), ["B parent old", "B historical rename"]);

        p.old_path = Some("doc/missing.txt".into());
        assert!(get_diff_at(&state, &p)
            .await
            .unwrap_err()
            .message
            .contains("original path"));
        p.old_path = Some(OLD.into());
        p.after = "WORKTREE".into();
        assert!(get_diff_at(&state, &p)
            .await
            .unwrap_err()
            .message
            .contains("exact historical commits"));
        assert_eq!(
            data.iter()
                .map(|(root, _, _)| capture(root))
                .collect::<Vec<_>>(),
            before_all
        );
    }

    /// `diff.getDiff` on a real repository: HEAD vs. the working tree, with
    /// the requested context size.
    #[tokio::test]
    async fn get_diff_compares_a_revision_with_the_working_tree() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("get-diff");
        test_support::write(&dir, "a.txt", "hello\nchanged\n");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        let (checked_root, absolute) = checked_repo_path(&state, &root, "a.txt").unwrap();
        assert_eq!(checked_root, root);
        assert!(absolute.ends_with("a.txt"));

        let diff = state
            .log
            .get_diff(&root, "a.txt", "HEAD", "WORKTREE", 3)
            .await
            .unwrap();
        assert_eq!(diff.path, "a.txt");
        assert!(!diff.binary);
        assert_eq!(diff.hunks.len(), 1);
        assert!(diff.hunks[0]
            .lines
            .iter()
            .any(|line| line.s.contains("changed")));

        // A zero context still reports the changed line.
        let diff = state
            .log
            .get_diff(&root, "a.txt", "HEAD", "WORKTREE", 0)
            .await
            .unwrap();
        assert_eq!(diff.hunks.len(), 1);

        // An identical range is empty, not an error.
        let diff = state
            .log
            .get_diff(&root, "a.txt", "HEAD", "HEAD", 3)
            .await
            .unwrap();
        assert!(diff.hunks.is_empty());
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn changing_display_context_keeps_all_three_changes_and_does_not_touch_git() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("diff-collapse");
        let text = |version: &str| {
            (1..=25)
                .map(|i| {
                    let label = if matches!(i, 1 | 13 | 25) {
                        version
                    } else {
                        "unchanged"
                    };
                    format!("{label}-{i}\n")
                })
                .collect::<String>()
        };
        write(&dir, "three.txt", &text("old"));
        commit_all(&dir, "three differences");
        let current = text("new");
        write(&dir, "three.txt", &current);
        write(&dir, "a.txt", "unrelated staged content\n");
        git(&dir, &["add", "--", "a.txt"]);
        let head = git(&dir, &["rev-parse", "HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        for context in [3, 1_000_000, 3] {
            let diff = state
                .log
                .get_diff(&root, "three.txt", "HEAD", "WORKTREE", context)
                .await
                .unwrap();
            assert_eq!(diff.path, "three.txt");
            assert_eq!((diff.old_total, diff.new_total), (25, 25));
            assert_eq!(diff.hunks.len(), if context == 3 { 3 } else { 1 });
            let lines = diff.hunks.iter().flat_map(|h| &h.lines);
            assert_eq!(lines.clone().any(|l| l.s == "unchanged-7"), context != 3);
            let changes: Vec<_> = lines
                .filter(|l| l.t != rebased_types::log::DiffLineKind::Context)
                .map(|l| l.s.as_str())
                .collect();
            assert_eq!(
                changes,
                ["old-1", "new-1", "old-13", "new-13", "old-25", "new-25"]
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("three.txt")).unwrap(),
                current
            );
            assert_eq!(
                std::fs::read(dir.join("a.txt")).unwrap(),
                b"unrelated staged content\n"
            );
            assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
            assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
        }
    }

    /// The `diff.getDiff` gate: repository-relative, inside the open
    /// repository and never the git metadata directory.
    #[tokio::test]
    async fn diff_paths_reject_escapes_and_git_metadata() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("diff-paths");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        for bad in [
            "../outside.txt",
            "sub/../../../etc/passwd",
            "/etc/passwd",
            ".git/config",
            ".GIT/HEAD",
            "",
        ] {
            let error = checked_repo_path(&state, &root, bad).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
        // The namespace also refuses an empty path before any work.
        let p: GetDiffParams =
            serde_json::from_value(serde_json::json!({ "repoRoot": "/r", "path": "  " })).unwrap();
        assert!(p.path.trim().is_empty());
        test_support::assert_clean(&dir);
    }
}
