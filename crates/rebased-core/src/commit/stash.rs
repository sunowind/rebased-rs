//! Stash operations — ports of the stash commands of the reference
//! (`src/features/commit/index.ts` `ideagittool.stash` / `ideagittool.unstash`
//! and `view.ts` `stashApply` / `stashDrop` / `stashClear`).
//!
//! `stash_files` reports both sides of the diff (`left` / `right`) and
//! detects untracked files saved with `-u` through the third (`^3`) stash
//! parent.

use rebased_types::ChangeStatus;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::exec::{split_nul, ExecOptions, GitExecutor};
use crate::git_args;
use crate::repo::Repository;

/// One file changed in a stash, with the diff-side revisions
/// (`StashFile = Change & { left, right }` of the front-end contract).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashFile {
    pub root: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    /// Revision of the left side of the diff (empty for untracked files).
    pub left: String,
    /// Revision of the right side of the diff.
    pub right: String,
}

/// Options of [`stash_push`] (the Stash Changes dialog fields).
#[derive(Debug, Clone, Default)]
pub struct StashPushOptions {
    pub message: Option<String>,
    /// `--keep-index`.
    pub keep_index: bool,
    /// `--include-untracked`.
    pub include_untracked: bool,
}

/// Outcome of apply / pop (`stashApply`): `ok` is false with `conflicts`
/// when the stash met local changes; other failures carry `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StashApplyOutcome {
    pub ok: bool,
    pub conflicts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn quiet() -> ExecOptions {
    ExecOptions {
        quiet: true,
        ..ExecOptions::default()
    }
}

fn allow_failure() -> ExecOptions {
    ExecOptions {
        allow_failure: true,
        ..ExecOptions::default()
    }
}

/// `git stash push [-m <message>] [--keep-index] [--include-untracked]`.
pub async fn stash_push(
    exec: &GitExecutor,
    repo: &Repository,
    opts: &StashPushOptions,
) -> Result<(), CoreError> {
    let mut args: Vec<String> = vec!["stash".into(), "push".into()];
    if let Some(message) = opts
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        args.push("-m".into());
        args.push(message.to_string());
    }
    if opts.keep_index {
        args.push("--keep-index".into());
    }
    if opts.include_untracked {
        args.push("--include-untracked".into());
    }
    exec.run(Some(repo.root()), &crate::commit::arg_refs(&args))
        .await?;
    Ok(())
}

/// Files changed in a stash, including untracked files saved with `-u`
/// (reported through the `^3` parent).
pub async fn stash_files(
    exec: &GitExecutor,
    repo: &Repository,
    hash: &str,
) -> Result<Vec<StashFile>, CoreError> {
    // Resolve reflog positions once: a newly-created stash can move
    // stash@{N} between the list read and a later diff request.
    let revision = format!("{hash}^{{commit}}");
    let pinned = exec
        .run_with(
            Some(repo.root()),
            &["rev-parse", "--verify", "--end-of-options", &revision],
            quiet(),
        )
        .await?
        .stdout_utf8();
    let hash = pinned.trim();
    let left = format!("{hash}^1");
    let out = exec
        .run_with(
            Some(repo.root()),
            &["diff", "--name-status", "-z", "-M", &left, hash],
            quiet(),
        )
        .await?;
    let root = repo.root().to_string_lossy().into_owned();
    let stdout = out.stdout_utf8();
    let parts = split_nul(&stdout);
    let mut files: Vec<StashFile> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let st = parts[i];
        i += 1;
        if st.is_empty() {
            continue;
        }
        let letter = st.as_bytes()[0];
        match letter {
            b'R' | b'C' => {
                let old_path = parts.get(i).map(|s| s.to_string());
                i += 1;
                let path = parts.get(i).map(|s| s.to_string());
                i += 1;
                if let Some(path) = path {
                    files.push(StashFile {
                        root: root.clone(),
                        path,
                        old_path,
                        status: if letter == b'R' {
                            ChangeStatus::Renamed
                        } else {
                            ChangeStatus::Copied
                        },
                        left: left.clone(),
                        right: hash.to_string(),
                    });
                }
            }
            _ => {
                let Some(path) = parts.get(i) else {
                    continue;
                };
                i += 1;
                let status = match letter {
                    b'A' => ChangeStatus::Added,
                    b'D' => ChangeStatus::Deleted,
                    b'T' => ChangeStatus::TypeChanged,
                    _ => ChangeStatus::Modified,
                };
                files.push(StashFile {
                    root: root.clone(),
                    path: path.to_string(),
                    old_path: None,
                    status,
                    left: left.clone(),
                    right: hash.to_string(),
                });
            }
        }
    }
    // Untracked files live in the third parent commit (`^3`); it is absent
    // when the stash was created without `-u`.
    let third = format!("{hash}^3");
    let u = exec
        .run_with(
            Some(repo.root()),
            &["ls-tree", "-r", "--name-only", "-z", &third],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..ExecOptions::default()
            },
        )
        .await?;
    if u.exit_code == 0 && !u.stdout.is_empty() {
        // The third parent is a tree of files absent from the ordinary
        // stash. Compare its paths to an empty tree of this repo's format,
        // never the checked-out HEAD (which may now track the same names).
        let empty = exec
            .run_with(
                Some(repo.root()),
                &["hash-object", "-t", "tree", "--stdin"],
                ExecOptions {
                    input: Some(Vec::new()),
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?
            .stdout_utf8()
            .trim()
            .to_owned();
        for p in split_nul(&u.stdout_utf8()) {
            if !p.is_empty() {
                files.push(StashFile {
                    root: root.clone(),
                    path: p.to_string(),
                    old_path: None,
                    status: ChangeStatus::Added,
                    left: empty.clone(),
                    right: third.clone(),
                });
            }
        }
    }
    Ok(files)
}

/// `git stash apply|pop [--index] <ref>` with conflict detection.
pub async fn stash_apply_or_pop(
    exec: &GitExecutor,
    repo: &Repository,
    ref_name: &str,
    pop: bool,
    reinstate_index: bool,
) -> Result<StashApplyOutcome, CoreError> {
    git_args::positional(ref_name)?;
    let subcommand = if pop { "pop" } else { "apply" };
    let mut args: Vec<String> = vec!["stash".into(), subcommand.into()];
    if reinstate_index {
        args.push("--index".into());
    }
    args.push(ref_name.to_string());
    let out = exec
        .run_with(
            Some(repo.root()),
            &crate::commit::arg_refs(&args),
            allow_failure(),
        )
        .await?;
    if out.exit_code == 0 {
        return Ok(StashApplyOutcome {
            ok: true,
            conflicts: false,
            error: None,
        });
    }
    let combined = format!("{}{}", out.stdout_utf8(), out.stderr);
    if combined.to_lowercase().contains("conflict") {
        return Ok(StashApplyOutcome {
            ok: false,
            conflicts: true,
            error: None,
        });
    }
    let message = {
        let stderr = out.stderr.trim();
        if stderr.is_empty() {
            out.stdout_utf8().trim().to_string()
        } else {
            stderr.to_string()
        }
    };
    Ok(StashApplyOutcome {
        ok: false,
        conflicts: false,
        error: Some(message),
    })
}

/// Check out a literal branch at the stash base and restore the stash.
/// Git implicitly drops only when the stash argument is a reflog reference.
pub async fn stash_branch(
    exec: &GitExecutor,
    repo: &Repository,
    name: &str,
    ref_name: &str,
) -> Result<(), CoreError> {
    let bad_name = || CoreError::Invalid("Enter a valid literal branch name".to_string());
    if name.is_empty() || name.starts_with('-') || name.contains('\0') {
        return Err(bad_name());
    }
    let checked = exec
        .run_with(
            Some(repo.root()),
            &["check-ref-format", "--branch", name],
            ExecOptions {
                allow_failure: true,
                ..quiet()
            },
        )
        .await?;
    // Git expands @{-N} here. Accept exactly the literal name we will pass
    // to Branch, never the other branch that Git happened to resolve.
    if checked.exit_code != 0 || checked.stdout.strip_suffix(b"\n") != Some(name.as_bytes()) {
        return Err(bad_name());
    }
    exec.run(
        Some(repo.root()),
        &["stash", "branch", "--", name, ref_name],
    )
    .await?;
    Ok(())
}

/// `git stash drop <ref>`.
pub async fn stash_drop(
    exec: &GitExecutor,
    repo: &Repository,
    ref_name: &str,
) -> Result<(), CoreError> {
    git_args::positional(ref_name)?;
    exec.run(Some(repo.root()), &["stash", "drop", ref_name])
        .await?;
    Ok(())
}

/// `git stash clear`.
pub async fn stash_clear(exec: &GitExecutor, repo: &Repository) -> Result<(), CoreError> {
    exec.run(Some(repo.root()), &["stash", "clear"]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::testutil::{commit_all, init_repo, open_repo, out, test_executor, TempDir};
    use std::fs;

    async fn stash_hash(exec: &GitExecutor, dir: &std::path::Path) -> String {
        out(exec, dir, &["rev-parse", "stash@{0}"]).await
    }

    #[tokio::test]
    async fn push_files_apply_pop_drop_clear_lifecycle() {
        let dir = TempDir::new("stash");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        // Push with message + untracked.
        fs::write(dir.path().join("a.txt"), "stash\n").unwrap();
        fs::write(dir.path().join("u.txt"), "u\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        stash_push(
            &exec,
            &repo,
            &StashPushOptions {
                message: Some("test".into()),
                include_untracked: true,
                ..StashPushOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");
        let list = out(&exec, dir.path(), &["stash", "list"]).await;
        assert!(list.contains("test"), "stash list: {list}");

        // Files include the untracked file through the ^3 parent.
        let hash = stash_hash(&exec, dir.path()).await;
        let files = stash_files(&exec, &repo, &hash).await.unwrap();
        let mut described: Vec<String> = files
            .iter()
            .map(|f| format!("{} {}", status_letter(f.status), f.path))
            .collect();
        described.sort();
        assert_eq!(described, vec!["A u.txt", "M a.txt"]);
        let a = files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!(a.left, format!("{hash}^1"));
        assert_eq!(a.right, hash);
        let u = files.iter().find(|f| f.path == "u.txt").unwrap();
        assert_eq!(u.left, crate::log::EMPTY_TREE);
        assert_eq!(u.right, format!("{hash}^3"));

        // Apply (not pop): the change is back, the stash stays.
        let outcome = stash_apply_or_pop(&exec, &repo, "stash@{0}", false, false)
            .await
            .unwrap();
        assert!(outcome.ok);
        assert!(!outcome.conflicts);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "stash\n"
        );
        assert!(dir.path().join("u.txt").exists());
        assert!(!out(&exec, dir.path(), &["stash", "list"]).await.is_empty());

        // Pop with --index reinstating the staged state.
        fs::write(dir.path().join("a.txt"), "staged-again\n").unwrap();
        exec.run(Some(dir.path()), &["add", "a.txt"]).await.unwrap();
        stash_push(&exec, &repo, &StashPushOptions::default())
            .await
            .unwrap();
        let outcome = stash_apply_or_pop(&exec, &repo, "stash@{0}", true, true)
            .await
            .unwrap();
        assert!(outcome.ok);
        assert_eq!(
            out(&exec, dir.path(), &["status", "--porcelain", "--", "a.txt"]).await,
            "M  a.txt",
            "the index state must be reinstated"
        );
        // The pop removed the WIP stash; the first one ("test") survives.
        let list = out(&exec, dir.path(), &["stash", "list"]).await;
        assert_eq!(list.lines().count(), 1);
        assert!(list.contains("test"));
        assert!(!list.contains("WIP"));

        stash_drop(&exec, &repo, "stash@{0}").await.unwrap();
        assert_eq!(out(&exec, dir.path(), &["stash", "list"]).await, "");
    }

    #[tokio::test]
    async fn apply_conflict_is_detected() {
        let dir = TempDir::new("stash-conflict");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let repo = open_repo(&exec, dir.path());
        fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        stash_push(&exec, &repo, &StashPushOptions::default())
            .await
            .unwrap();

        // An unstaged colliding edit: `git stash apply` refuses to touch
        // the file — a plain failure, not a conflict.
        fs::write(dir.path().join("a.txt"), "three\n").unwrap();
        let outcome = stash_apply_or_pop(&exec, &repo, "stash@{0}", false, false)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(!outcome.conflicts, "outcome: {outcome:?}");
        assert!(outcome
            .error
            .as_deref()
            .unwrap_or("")
            .contains("overwritten"));

        // A staged colliding edit: the stash merge conflicts.
        exec.run(Some(dir.path()), &["add", "a.txt"]).await.unwrap();
        let outcome = stash_apply_or_pop(&exec, &repo, "stash@{0}", false, false)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(outcome.conflicts, "outcome: {outcome:?}");
        repo.refresh().await.unwrap();
        assert_eq!(repo.status().conflicts.len(), 1);

        // Cleaning the unmerged index + work tree lets the pop succeed.
        exec.run(Some(dir.path()), &["reset", "--hard", "HEAD"])
            .await
            .unwrap();
        let outcome = stash_apply_or_pop(&exec, &repo, "stash@{0}", true, false)
            .await
            .unwrap();
        assert!(outcome.ok, "outcome: {outcome:?}");
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "two\n"
        );
    }

    #[tokio::test]
    async fn stash_branch_checks_out_a_new_branch() {
        let dir = TempDir::new("stash-branch");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        let repo = open_repo(&exec, dir.path());
        fs::write(dir.path().join("a.txt"), "wip\n").unwrap();
        stash_push(&exec, &repo, &StashPushOptions::default())
            .await
            .unwrap();
        let base_branch = out(&exec, dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).await;

        stash_branch(&exec, &repo, "from-stash", "stash@{0}")
            .await
            .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).await,
            "from-stash"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "wip\n"
        );
        // `git stash branch` drops the stash it applied.
        assert_eq!(out(&exec, dir.path(), &["stash", "list"]).await, "");
        // The original branch is untouched: `git stash branch` created the
        // new branch at the same commit, so switching back keeps the
        // applied stash as a local modification of the clean branch.
        exec.run(Some(dir.path()), &["checkout", "-q", &base_branch])
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "wip\n"
        );
        assert_eq!(
            out(&exec, dir.path(), &["status", "--porcelain", "--", "a.txt"]).await,
            "M a.txt"
        );
    }

    #[tokio::test]
    async fn drop_and_clear() {
        let dir = TempDir::new("stash-drop");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());

        fs::write(dir.path().join("a.txt"), "1\n").unwrap();
        stash_push(
            &exec,
            &repo,
            &StashPushOptions {
                message: Some("first".into()),
                ..StashPushOptions::default()
            },
        )
        .await
        .unwrap();
        fs::write(dir.path().join("a.txt"), "2\n").unwrap();
        stash_push(
            &exec,
            &repo,
            &StashPushOptions {
                message: Some("second".into()),
                ..StashPushOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["stash", "list"])
                .await
                .lines()
                .count(),
            2
        );

        stash_drop(&exec, &repo, "stash@{1}").await.unwrap();
        let list = out(&exec, dir.path(), &["stash", "list"]).await;
        assert_eq!(list.lines().count(), 1);
        assert!(list.contains("second"), "second stays at index 0: {list}");

        stash_clear(&exec, &repo).await.unwrap();
        assert_eq!(out(&exec, dir.path(), &["stash", "list"]).await, "");
    }

    /// The status letter used by the descriptive assertions above.
    fn status_letter(status: ChangeStatus) -> &'static str {
        match status {
            ChangeStatus::Modified => "M",
            ChangeStatus::Added => "A",
            ChangeStatus::Deleted => "D",
            ChangeStatus::Renamed => "R",
            ChangeStatus::Copied => "C",
            ChangeStatus::TypeChanged => "T",
            ChangeStatus::Unmerged => "U",
            ChangeStatus::Unversioned => "?",
            ChangeStatus::Ignored => "!",
        }
    }
    // A blocked pop must retain the stash object and its untracked binary,
    // so the original bytes can be recovered after the obstruction is gone.
    #[tokio::test]
    async fn failed_pop_keeps_untracked_binary_recoverable() {
        let dir = TempDir::new("stash-binary-recovery");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("tracked"), b"base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("tracked"), b"stashed\n").unwrap();
        fs::write(dir.path().join("二 file.bin"), b"\0\xff\x01payload").unwrap();
        let repo = open_repo(&exec, dir.path());
        stash_push(
            &exec,
            &repo,
            &StashPushOptions {
                include_untracked: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let hash = stash_hash(&exec, dir.path()).await;
        fs::write(dir.path().join("tracked"), b"blocking\n").unwrap();
        let failure = stash_apply_or_pop(&exec, &repo, "stash@{0}", true, false)
            .await
            .unwrap();
        assert!(!failure.ok);
        assert_eq!(stash_hash(&exec, dir.path()).await, hash);
        assert_eq!(fs::read(dir.path().join("tracked")).unwrap(), b"blocking\n");
        // Git may restore untracked files even when the tracked merge fails.
        // Verify those bytes before clearing the retry obstruction.
        let binary = dir.path().join("二 file.bin");
        if binary.exists() {
            assert_eq!(fs::read(&binary).unwrap(), b"\0\xff\x01payload");
            fs::remove_file(&binary).unwrap();
        }
        exec.run(Some(dir.path()), &["checkout", "--", "tracked"])
            .await
            .unwrap();
        let restored = stash_apply_or_pop(&exec, &repo, "stash@{0}", true, false)
            .await
            .unwrap();
        assert!(restored.ok);
        assert_eq!(
            fs::read(dir.path().join("二 file.bin")).unwrap(),
            b"\0\xff\x01payload"
        );
        assert_eq!(fs::read(dir.path().join("tracked")).unwrap(), b"stashed\n");
    }
}
