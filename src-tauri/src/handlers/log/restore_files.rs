//! Restore the selected Changed Files from one verified historical endpoint.
use super::*;
use rebased_types::ChangeStatus::{Added, Deleted, Modified};
use std::collections::HashSet;

const TITLE: &str = "Restore Selected Files";

struct Review {
    target: checkout::Target,
    source: String,
    tree: String,
    destination: String,
    side: &'static str,
    paths: Vec<String>,
}

impl Review {
    async fn capture(
        state: &AppState,
        tab_id: &str,
        args: &Value,
        changes: &[Change],
        id: &str,
    ) -> Result<Self, RpcError> {
        let bad_selection =
            || invalid("Select files from a single available commit and repository");
        let root = args["root"].as_str().ok_or_else(bad_selection)?;
        let [hash] = args["hashes"]
            .as_array()
            .ok_or_else(bad_selection)?
            .as_slice()
        else {
            return Err(bad_selection());
        };
        let hash = hash
            .as_str()
            .filter(|value| {
                matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or_else(bad_selection)?;
        let mut seen = HashSet::new();
        if changes.is_empty()
            || !args["roots"].is_null()
            || changes
                .iter()
                .any(|file| file.root != root || !seen.insert(&file.path))
        {
            return Err(bad_selection());
        }
        let repo = state.repos.get(root).ok_or_else(bad_selection)?;
        repo.load_info().await?;
        let info = repo.info();
        let destination = info
            .branch
            .clone()
            .unwrap_or_else(|| "Detached HEAD".to_owned());
        let head = info.head_hash.as_deref().ok_or_else(bad_selection)?;
        let target = checkout::Target::capture(state, tab_id,
            &json!({"root":root, "hashes":[hash], "expectedHead":head, "expectedBranch":info.branch})).await?;
        target.verify(state, tab_id).await?;
        let exec = &state.executor;
        let cwd = Some(Path::new(root));
        reject_replacement_objects(exec, root).await?;
        let raw = exec
            .run(cwd, &["cat-file", "commit", hash])
            .await?
            .stdout_utf8();
        let mut parents = raw
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent "));
        let parent = match (parents.next(), parents.next()) {
            (Some(parent), None)
                if engine::rev_parse(exec, Path::new(root), &format!("{hash}^"))
                    .await.as_deref() == Some(parent) => parent,
            (None, None) if hash.len() == 40 => rebased_core::log::EMPTY_TREE,
            _ => return Err(invalid("Restore requires a commit with a single available parent or a supported root commit")),
        };
        if args["left"].as_str() != Some(parent) || args["right"].as_str() != Some(hash) {
            return Err(invalid(
                "The restore source no longer matches the selected commit and its parent",
            ));
        }
        let output = exec
            .run(
                cwd,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-status",
                    "-M",
                    "--no-commit-id",
                    parent,
                    hash,
                    "--",
                ],
            )
            .await?;
        let raw_changes = std::str::from_utf8(&output.stdout).map_err(|_| {
            invalid("The selected commit has paths that cannot be represented safely")
        })?;
        let actual = rebased_core::log::details::parse_name_status(root, raw_changes);
        for requested in changes {
            if !actual.iter().any(|file| {
                file.path == requested.path
                    && file.status == requested.status
                    && file.old_path.is_none()
                    && requested.old_path.is_none()
                    && matches!(file.status, Added | Deleted | Modified)
            }) {
                return Err(invalid(format!(
                    "The selected path is not a restorable file from this commit: {}",
                    requested.path
                )));
            }
        }
        let paths = change_paths(changes)?;
        for rev in [parent, hash] {
            verify_tree_leaves(exec, root, rev, &paths).await?;
        }
        let (source, side) = if id == "revertSelected" {
            (parent.to_owned(), "Parent")
        } else {
            (hash.to_owned(), "Commit")
        };
        let tree = exec
            .run(
                cwd,
                &["rev-parse", "--verify", &format!("{source}^{{tree}}")],
            )
            .await?
            .stdout_utf8()
            .trim()
            .to_owned();
        let review = Self {
            target,
            destination: format!("{destination} ({head})"),
            source,
            tree,
            side,
            paths,
        };
        review.preflight(state).await?;
        Ok(review)
    }

    fn props(&self) -> Value {
        let details = format!(
            "Repository: {}\nDestination: {}\nSource: {} {} ({})\n\n{}",
            self.target.root,
            self.destination,
            self.side,
            self.source,
            self.tree,
            self.paths.join("\n")
        );
        dialog::confirm_props(TITLE,
            "Replace these working-tree files with the selected version? A file absent from that version will be removed. The index stays unchanged.",
            &[("Cancel", true), ("Restore", false)], Some(&details))
    }

    async fn preflight(&self, state: &AppState) -> Result<(), RpcError> {
        let root = &self.target.root;
        let exec = &state.executor;
        reject_replacement_objects(exec, root).await?;
        for path in &self.paths {
            crate::handlers::validate_repo_content_path(root, path)?;
            // Never restore through a symlink, including one that stays in the repo.
            let mut cursor = Path::new(root).to_path_buf();
            let components = Path::new(path).components().collect::<Vec<_>>();
            for (idx, component) in components.iter().enumerate() {
                cursor.push(component.as_os_str());
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) if idx + 1 == components.len() && meta.is_file() => {}
                    Ok(meta) if idx + 1 < components.len() && meta.is_dir() => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                    _ => {
                        return Err(invalid(format!(
                            "Cannot restore a path that is not a regular file: {path}"
                        )))
                    }
                }
            }
        }
        let mut args = vec!["--literal-pathspecs", "ls-files", "-z", "--"];
        args.extend(self.paths.iter().map(String::as_str));
        let index = exec.run(Some(Path::new(root)), &args).await?;
        if index
            .stdout
            .split(|b| *b == 0)
            .filter(|name| !name.is_empty())
            .any(|name| !self.paths.iter().any(|file| file.as_bytes() == name))
        {
            return Err(invalid(
                "A selected restore path would affect unselected index entries",
            ));
        }
        ensure_restorable_paths(exec, root, &self.tree, &self.paths).await
    }

    async fn finish(
        &self,
        state: &AppState,
        tab_id: &str,
        answer: Option<&Value>,
    ) -> Result<bool, RpcError> {
        if answer.and_then(dialog::chosen_button).as_deref() != Some("Restore") {
            return Ok(false);
        }
        let _guard = state.commit.lock().await;
        self.target.verify(state, tab_id).await?;
        self.preflight(state).await?;
        restore_clean_paths_from(&state.executor, &self.target.root, &self.tree, &self.paths)
            .await?;
        Ok(true)
    }
}

/// The reviewed source is an immutable tree, not a live replace-ref mapping.
async fn reject_replacement_objects(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
) -> Result<(), RpcError> {
    let refs = exec
        .run(
            Some(Path::new(root)),
            &["for-each-ref", "--count=1", "refs/replace/"],
        )
        .await?;
    if !refs.stdout.is_empty() {
        return Err(invalid(
            "Historical file restore is unavailable while Git replacement refs are present",
        ));
    }
    Ok(())
}

/// A literal path can still denote a directory; neither side may expand to
/// descendants or introduce a symlink or gitlink.
async fn verify_tree_leaves(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    revision: &str,
    paths: &[String],
) -> Result<(), RpcError> {
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", revision, "--"];
    args.extend(paths.iter().map(String::as_str));
    let result = exec.run(Some(Path::new(root)), &args).await?;
    for entry in result
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
    {
        let mut fields = entry.splitn(2, |b| *b == b'\t');
        let meta = fields.next().unwrap_or_default();
        let name = fields.next().unwrap_or_default();
        if !(meta.starts_with(b"100644 blob ") || meta.starts_with(b"100755 blob "))
            || !paths.iter().any(|path| path.as_bytes() == name)
        {
            return Err(invalid(
                "Restore is only available for exact historical regular files",
            ));
        }
    }
    Ok(())
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
    changes: &[Change],
    id: &str,
) -> Result<Value, RpcError> {
    let review = Review::capture(state, tab_id, args, changes, id).await?;
    let answer = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
    if review.finish(state, tab_id, answer.as_ref()).await? {
        refresh_repo(state, &review.target.root).await;
        events::emit_info_toast(
            app,
            TITLE,
            format!("Restored {} file(s).", review.paths.len()),
        );
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};
    use crate::test_state;

    const TARGET: &str = "right/[target].txt";
    const FIRST: &str = "left/neighbor.txt";
    const GLOB_DECOY: &str = "right/t.txt";

    fn snapshot(root: &Path) -> (String, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            git(root, &["show-ref", "--head"]),
            std::fs::read(root.join(".git/index")).unwrap(),
            std::fs::read(root.join(FIRST)).unwrap(),
            std::fs::read(root.join(TARGET)).unwrap(),
            std::fs::read(root.join(GLOB_DECOY)).unwrap(),
        )
    }

    #[tokio::test]
    async fn reviewed_parent_and_commit_restore_only_explicit_leaf_and_leave_index() {
        if !isolated("handlers::log::restore_files::tests::reviewed_parent_and_commit_restore_only_explicit_leaf_and_leave_index") {
            return;
        }
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("restore-other").canonicalize().unwrap();
        let b = cleanup.repo("restore-target").canonicalize().unwrap();
        for (root, side) in [(&a, "A"), (&b, "B")] {
            std::fs::create_dir_all(root.join("left")).unwrap();
            std::fs::create_dir_all(root.join("right")).unwrap();
            for version in ["parent", "commit", "current"] {
                for path in [FIRST, TARGET, GLOB_DECOY] {
                    write(root, path, &format!("{side} {version} {path}"));
                }
                commit_all(root, version);
            }
            write(root, FIRST, &format!("{side} staged adjacent"));
            git(root, &["add", "--", FIRST]);
            write(root, FIRST, &format!("{side} unstaged adjacent"));
        }
        let other = snapshot(&a);
        let initial = snapshot(&b);
        let rev = |revision| git(&b, &["rev-parse", revision]).trim().to_string();
        let head = rev("HEAD");
        let hash = rev("HEAD^");
        let parent = rev("HEAD~2");
        let state = test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(a.to_str().map(str::to_owned));
        let open = open_tab(&state, json!({"mode":"log","repoRoots":[b]}))
            .await
            .unwrap();
        let tab = open["tabId"].as_str().unwrap();
        let actual = load_commit_changes(
            &state.executor,
            b.to_str().unwrap(),
            std::slice::from_ref(&hash),
        )
        .await
        .unwrap();
        let target = actual
            .iter()
            .find(|file| file.path == TARGET)
            .unwrap()
            .clone();
        let args = json!({"root":b,"left":parent,"right":hash,"hashes":[hash]});
        let yes = json!({"button":"Restore"});
        for (field, value) in [
            ("root", json!(a)),
            ("root", Value::Null),
            ("left", json!(head)),
            ("right", json!(head)),
            ("right", json!("HEAD")),
            ("hashes", json!([head, hash])),
        ] {
            let mut invalid = args.clone();
            invalid[field] = value;
            assert!(
                Review::capture(
                    &state,
                    tab,
                    &invalid,
                    std::slice::from_ref(&target),
                    "applySelected"
                )
                .await
                .is_err(),
                "{field}"
            );
        }
        let mut unrelated = target.clone();
        unrelated.path = "a.txt".to_owned();
        assert!(
            Review::capture(&state, tab, &args, &[unrelated], "applySelected")
                .await
                .is_err()
        );
        assert!(Review::capture(
            &state,
            tab,
            &args,
            &[target.clone(), target.clone()],
            "applySelected"
        )
        .await
        .is_err());
        assert_eq!(snapshot(&b), initial);

        for (id, source, expected_sha) in [
            ("revertSelected", "Parent", &parent),
            ("applySelected", "Commit", &hash),
        ] {
            let review = Review::capture(&state, tab, &args, std::slice::from_ref(&target), id)
                .await
                .unwrap();
            let props = review.props();
            let detail = props["details"].as_str().unwrap();
            assert!(detail.contains(&format!("Source: {source} {expected_sha}")));
            assert!(detail.contains(&format!("Destination: main ({head})")));
            assert!(detail.ends_with(TARGET) && !detail.contains(FIRST));
            assert_eq!(props["buttons"][0]["id"], "Cancel");
            assert_eq!(props["buttons"][0]["primary"], true);
            for input in [None, Some(json!({"button":"Cancel"}))] {
                let (dialog, outcome) = state.dialogs.open("confirm", None);
                let (method, payload) = input.map_or(("cancel", Value::Null), |v| ("submit", v));
                dialog::call_core(&state, &dialog, method, payload)
                    .await
                    .unwrap();
                assert!(!review
                    .finish(&state, tab, outcome.await.unwrap().as_ref())
                    .await
                    .unwrap());
                assert_eq!(snapshot(&b), initial);
            }
            assert!(review.finish(&state, tab, Some(&yes)).await.unwrap());
            let after = snapshot(&b);
            assert_eq!(
                (&after.0, &after.1, &after.2),
                (&initial.0, &initial.1, &initial.2)
            );
            assert_eq!(
                after.3,
                format!("B {} {TARGET}", source.to_lowercase()).into_bytes()
            );
            assert_eq!(after.4, initial.4);
            assert_eq!(snapshot(&a), other);
            // Fixture reset of this worktree leaf only, before trying the other source.
            write(&b, TARGET, "B current right/[target].txt");
        }

        let review = Review::capture(
            &state,
            tab,
            &args,
            std::slice::from_ref(&target),
            "revertSelected",
        )
        .await
        .unwrap();
        write(&b, TARGET, "changed after the prompt");
        let dirty = snapshot(&b);
        assert!(review.finish(&state, tab, Some(&yes)).await.is_err());
        assert_eq!(snapshot(&b), dirty);
        git(&b, &["add", "--", TARGET]);
        write(&b, TARGET, "working bytes differ from index");
        let dirty = snapshot(&b);
        assert!(review.finish(&state, tab, Some(&yes)).await.is_err());
        assert_eq!(snapshot(&b), dirty);
        git(
            &b,
            &[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                TARGET,
            ],
        );
        git(&b, &["switch", "-c", "same-head-other-branch"]);
        let switched = snapshot(&b);
        assert!(review.finish(&state, tab, Some(&yes)).await.is_err());
        assert_eq!(snapshot(&b), switched);
        assert_eq!(snapshot(&a), other);
    }
}
