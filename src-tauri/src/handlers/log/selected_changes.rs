//! Scoped history edits requested from Changed Files (not Undo/Drop Commit).
use super::*;
use rebased_core::log::in_memory;
use std::collections::HashSet;

const DROP: &str = "Drop Selected Changes";
const EXTRACT: &str = "Extract Selected Changes";

struct Review {
    target: checkout::Target,
    plan: LogRebasePlan,
    changes: Vec<Change>,
    paths: Vec<String>,
    reverse: Vec<u8>,
    extract: bool,
}

fn stale() -> RpcError {
    invalid("Select explicit files from one current Log revision and review the changes again.")
}

// Raw modes, full object IDs and NUL-delimited paths, including both endpoints.
// Omitting the pathspec checks the *entire* candidate, not just the selected paths.
async fn delta(
    state: &AppState,
    root: &str,
    old: &str,
    new: &str,
    paths: &[String],
) -> Result<Vec<u8>, RpcError> {
    let mut args = vec![
        "--literal-pathspecs",
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--raw",
        "--no-renames",
        "--no-abbrev",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
        old,
        new,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    Ok(state
        .executor
        .run(Some(Path::new(root)), &args)
        .await?
        .stdout)
}

impl Review {
    async fn capture(
        state: &AppState,
        tab: &str,
        args: &Value,
        changes: Vec<Change>,
    ) -> Result<Self, RpcError> {
        let extract = match args["id"].as_str() {
            Some("extractSelected") => true,
            Some("dropSelected") => false,
            _ => return Err(stale()),
        };
        if changes.is_empty()
            || state
                .log
                .tab(tab)
                .ok_or_else(stale)?
                .is_file_history()
                .await
        {
            return Err(stale());
        }
        let target = checkout::Target::capture(state, tab, args).await?;
        let plan = plan_interactive_rebase_from_log(state, args).await?;
        let root = &target.root;
        let parent = plan
            .base
            .as_deref()
            .unwrap_or(rebased_core::log::EMPTY_TREE);
        if args["left"] != parent || args["right"] != target.hash || plan.root != *root {
            return Err(stale());
        }
        let actual =
            load_commit_changes(&state.executor, root, std::slice::from_ref(&target.hash)).await?;
        let mut seen = HashSet::new();
        for file in &changes {
            if file.root != *root
                || !seen.insert(file.path.as_str())
                || !actual.iter().any(|f| {
                    f.path == file.path && f.status == file.status && f.old_path == file.old_path
                })
            {
                return Err(stale());
            }
            validate_repo_relative_path(root, &file.path)?;
            if file.old_path.is_some()
                || !matches!(
                    file.status,
                    rebased_types::ChangeStatus::Added
                        | rebased_types::ChangeStatus::Modified
                        | rebased_types::ChangeStatus::Deleted
                )
            {
                return Err(invalid("Use regular file additions, modifications or deletions. Rename, copy and type changes cannot be split safely here."));
            }
        }
        if extract && changes.len() >= actual.len() {
            return Err(invalid("Select only part of the commit to extract."));
        }
        let paths = change_paths(&changes)?;
        let reverse = delta(state, root, &target.hash, parent, &paths).await?;
        let mut records = reverse
            .split(|b| *b == 0)
            .filter(|record| !record.is_empty());
        while let Some(meta) = records.next() {
            let path = records
                .next()
                .and_then(|p| std::str::from_utf8(p).ok())
                .ok_or_else(stale)?;
            let modes: Vec<_> = meta
                .strip_prefix(b":")
                .ok_or_else(stale)?
                .split(|b| *b == b' ')
                .take(2)
                .collect();
            if !seen.remove(path)
                || modes.len() != 2
                || !modes
                    .iter()
                    .all(|m| matches!(*m, b"000000" | b"100644" | b"100755"))
            {
                return Err(invalid("Only exact regular file changes can be edited."));
            }
        }
        if !seen.is_empty() {
            return Err(stale());
        }
        if !extract && target.hash != plan.pin.head {
            let range = format!("{}..{}", target.hash, plan.pin.head);
            let mut cmd = vec!["--literal-pathspecs", "rev-list", "-1", &range, "--"];
            cmd.extend(paths.iter().map(String::as_str));
            if !state
                .executor
                .run(Some(Path::new(root)), &cmd)
                .await?
                .stdout
                .is_empty()
            {
                return Err(invalid(
                    "A later commit also edits the selected files. No history was changed.",
                ));
            }
        }
        let review = Self {
            target,
            plan,
            changes,
            paths,
            reverse,
            extract,
        };
        review.verify(state, tab).await?;
        Ok(review)
    }

    fn props(&self) -> Value {
        let details=format!("Repository: {:?}\nBranch: {}\nHEAD: {}\nTarget: {}\nLater commits to rewrite: {}\nSelected files:\n{}",
            self.target.root,self.plan.pin.branch,self.plan.pin.head,self.target.hash,self.plan.commits.len()-1,
            self.paths.iter().map(|p|format!("{p:?}")).collect::<Vec<_>>().join("\n"));
        if self.extract {
            json!({"extract":true,"label":"Split the selected files into the next commit and rewrite this branch? The final tree and local edits stay unchanged.",
              "details":details,"message":"Extracted changes","okText":EXTRACT})
        } else {
            dialog::confirm_props(DROP, "Remove these file changes from the selected commit and rewrite this branch? The working tree and index will be updated for these paths. No automatic stash or reset.",
                &[("Cancel",true),(DROP,false)],Some(&details))
        }
    }

    async fn verify(&self, state: &AppState, tab: &str) -> Result<(), RpcError> {
        self.target.verify(state, tab).await?;
        if !self.extract {
            ensure_restorable_paths(
                &state.executor,
                &self.target.root,
                &self.target.hash,
                &self.paths,
            )
            .await?;
        }
        verify_log_rebase_head(state, &self.target.root, &self.plan.pin).await
    }

    async fn finish(
        &self,
        state: &AppState,
        tab: &str,
        answer: Option<&Value>,
    ) -> Result<Option<Value>, RpcError> {
        let action = if self.extract { EXTRACT } else { DROP };
        if answer.and_then(dialog::chosen_button).as_deref() != Some(action) {
            return Ok(None);
        }
        let _guard = state.commit.lock().await;
        self.verify(state, tab).await?;
        let root = &self.target.root;
        let repo = Path::new(root);
        let exec = &state.executor;
        let edit = if self.extract {
            let message = answer
                .and_then(|v| v["message"].as_str())
                .filter(|m| !m.trim().is_empty() && !m.contains('\0'))
                .ok_or_else(|| invalid("Enter a message for the extracted commit."))?;
            in_memory::prepare_extract_selected_changes(
                exec,
                repo,
                &self.target.hash,
                &self.changes,
                message,
            )
            .await
        } else {
            in_memory::prepare_drop_selected_changes(exec, repo, &self.target.hash, &self.changes)
                .await
        }
        .map_err(in_memory_error)?;
        let rewritten = if self.extract {
            format!("{}^", edit.focus)
        } else {
            edit.focus.clone()
        };
        let end_delta = delta(state, root, &edit.old_head, &edit.new_head, &[]).await?;
        if edit.old_head != self.plan.pin.head
            || delta(state, root, &self.target.hash, &rewritten, &[]).await? != self.reverse
            || (self.extract && !end_delta.is_empty())
            || (!self.extract && end_delta != self.reverse)
        {
            return Err(invalid(
                "The rewritten trees exceed the reviewed file changes. No history was changed.",
            ));
        }
        self.verify(state, tab).await?;
        in_memory::publish_selected_edit(exec, repo, &edit)
            .await
            .map_err(in_memory_error)?;
        Ok(Some(
            json!({"oldHead":edit.old_head,"newHead":edit.new_head,"focus":edit.focus,"workingTree":edit.working_tree}),
        ))
    }
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    tab: &str,
    args: &Value,
    changes: Vec<Change>,
) -> Result<Value, RpcError> {
    let review = Review::capture(state, tab, args, changes).await?;
    let kind = if review.extract {
        "log.newCommitMessage"
    } else {
        "confirm"
    };
    let answer = show_dialog(app, &state.dialogs, kind, review.props(), None).await?;
    let Some(result) = review.finish(state, tab, answer.as_ref()).await? else {
        return Ok(Value::Null);
    };
    crate::handlers::ops::after_dialog_operation(app, state, &review.target.root).await;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};
    use std::fs;
    const PICK: &str = "task[1].txt";
    const OTHER: &str = "task1.txt";
    fn snapshot(dir: &Path) -> (String, Vec<u8>, Vec<Vec<u8>>) {
        (
            git(dir, &["show-ref", "--head"]),
            fs::read(dir.join(".git/index")).unwrap(),
            [PICK, OTHER, "a.txt", "later", "untracked"]
                .iter()
                .map(|path| fs::read(dir.join(path)).unwrap())
                .collect(),
        )
    }

    async fn exercise(extract: bool) {
        let mut cleanup = Cleanup::new();
        let mut fixture = |tag| {
            let dir = cleanup.repo(tag).canonicalize().unwrap();
            write(&dir, PICK, "before\n");
            write(&dir, OTHER, "neighbor base\n");
            commit_all(&dir, "base");
            write(&dir, PICK, "picked\n");
            write(&dir, OTHER, "neighbor selected\n");
            commit_all(&dir, "two paths");
            write(&dir, "later", "later commit");
            commit_all(&dir, "tip");
            git(&dir, &["branch", "untouched"]);
            git(&dir, &["tag", "sentinel", "HEAD^"]);
            git(&dir, &["config", "rebase.updateRefs", "true"]);
            git(&dir, &["config", "rerere.enabled", "true"]);
            write(&dir, "a.txt", "independent staged");
            git(&dir, &["add", "a.txt"]);
            write(&dir, "a.txt", "newer work");
            write(&dir, "untracked", "extra");
            dir
        };
        let a = fixture("file-edit-other");
        let b = fixture("file-edit-selected");
        let state = crate::test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(a.to_str().map(str::to_owned));
        let tab = open_tab(&state, json!({"mode":"log","repoRoots":[b]}))
            .await
            .unwrap();
        let tab = tab["tabId"].as_str().unwrap();
        let rev = |name: &str| git(&b, &["rev-parse", name]).trim().to_owned();
        let (head, hash, parent) = (rev("HEAD"), rev("HEAD^"), rev("HEAD^^"));
        let args = json!({"id":if extract {"extractSelected"} else {"dropSelected"},
            "root":b,"hashes":[hash],"left":parent,"right":hash,"expectedHead":head,"expectedBranch":"main"});
        let files = load_commit_changes(
            &state.executor,
            b.to_str().unwrap(),
            std::slice::from_ref(&hash),
        )
        .await
        .unwrap();
        let pick = files.iter().find(|c| c.path == PICK).unwrap().clone();
        let other = snapshot(&a);
        let initial = snapshot(&b);
        let stage = git(&b, &["ls-files", "--stage", "--", "a.txt", OTHER, "later"]);
        let review = Review::capture(&state, tab, &args, vec![pick.clone()])
            .await
            .unwrap();
        let props = review.props();
        let details = props["details"].as_str().unwrap();
        for expected in [b.to_str().unwrap(), PICK, &hash, &head, "refs/heads/main"] {
            assert!(details.contains(expected));
        }
        assert!(!details.contains(OTHER));
        let yes = if extract {
            json!({"button":EXTRACT,"message":"Only selected"})
        } else {
            json!({"button":DROP})
        };
        assert!(review.finish(&state, tab, None).await.unwrap().is_none());
        assert!(review
            .finish(&state, tab, Some(&json!({"button":"Cancel"})))
            .await
            .unwrap()
            .is_none());
        if extract {
            assert!(review
                .finish(&state, tab, Some(&json!({"button":EXTRACT,"message":" "})))
                .await
                .is_err());
            assert!(Review::capture(&state, tab, &args, files).await.is_err());
        }
        for (field, value) in [
            ("root", json!(a)),
            ("hashes", json!([head, hash])),
            ("right", json!(head)),
            ("left", json!(hash)),
            ("expectedHead", json!(hash)),
        ] {
            let mut stale = args.clone();
            stale[field] = value;
            assert!(Review::capture(&state, tab, &stale, vec![pick.clone()])
                .await
                .is_err());
        }
        let mut mixed = pick.clone();
        mixed.root = a.to_str().unwrap().to_owned();
        let mut forged = pick.clone();
        forged.old_path = Some(OTHER.into());
        for bad in [
            vec![],
            vec![pick.clone(), mixed],
            vec![pick.clone(), pick.clone()],
            vec![forged],
        ] {
            assert!(Review::capture(&state, tab, &args, bad).await.is_err());
        }
        git(&b, &["symbolic-ref", "HEAD", "refs/heads/untouched"]);
        assert!(review.finish(&state, tab, Some(&yes)).await.is_err());
        git(&b, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_eq!(snapshot(&b), initial);
        if !extract {
            write(&b, PICK, "late local changes");
            let dirty = snapshot(&b);
            assert!(review.finish(&state, tab, Some(&yes)).await.is_err());
            assert_eq!(snapshot(&b), dirty);
            // Even a late collision after plan validation must not fall back to a global stash/reset.
            let candidate = in_memory::prepare_drop_selected_changes(
                &state.executor,
                &b,
                &hash,
                &review.changes,
            )
            .await
            .unwrap();
            assert!(
                in_memory::publish_selected_edit(&state.executor, &b, &candidate)
                    .await
                    .is_err()
            );
            assert_eq!(snapshot(&b), dirty);
            assert!(git(&b, &["stash", "list"]).is_empty());
            // Explicitly discard the fixture's synthetic collision via Git to restore the index stat entry.
            git(&b, &["--literal-pathspecs", "checkout", "--", PICK]);
        }
        let result = review
            .finish(&state, tab, Some(&yes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["oldHead"], head);
        assert_eq!(result["newHead"], rev("HEAD"));
        assert_ne!(rev("HEAD"), head);
        assert_eq!(result["focus"], rev("HEAD^"));
        let changed = |commit: &str| {
            git(
                &b,
                &["diff-tree", "-r", "--no-commit-id", "--name-only", commit],
            )
            .trim()
            .to_owned()
        };
        assert_eq!(changed("HEAD"), "later");
        if extract {
            assert_eq!(changed("HEAD^"), PICK);
            assert_eq!(changed("HEAD^^"), OTHER);
            assert_eq!(rev("HEAD^^^"), parent);
            assert_eq!(rev("HEAD^{tree}"), rev("untouched^{tree}"));
            assert_eq!(
                git(&b, &["log", "-1", "--format=%s", "HEAD^"]).trim(),
                "Only selected"
            );
            assert_eq!(snapshot(&b).1, initial.1);
        } else {
            assert_eq!(changed("HEAD^"), OTHER);
            assert_eq!(rev("HEAD^^"), parent);
        }
        assert_eq!(
            git(&b, &["ls-files", "--stage", "--", "a.txt", OTHER, "later"]),
            stage
        );
        assert_eq!(rev("untouched"), head);
        assert_eq!(rev("sentinel"), hash);
        assert!(git(&b, &["stash", "list"]).is_empty());
        let mut expected = initial.2;
        if !extract {
            expected[0] = b"before\n".to_vec();
        }
        assert_eq!(snapshot(&b).2, expected);
        assert_eq!(
            git(&b, &["show", &format!(":{PICK}")]).as_bytes(),
            expected[0]
        );
        assert_eq!(snapshot(&a), other);
    }

    #[tokio::test]
    async fn drop_only_the_confirmed_file_of_the_original_log_row() {
        if isolated("handlers::log::selected_changes::tests::drop_only_the_confirmed_file_of_the_original_log_row"){ exercise(false).await; }
    }

    #[tokio::test]
    async fn extract_only_the_confirmed_file_with_the_reviewed_message() {
        if isolated("handlers::log::selected_changes::tests::extract_only_the_confirmed_file_with_the_reviewed_message"){ exercise(true).await; }
    }
}
