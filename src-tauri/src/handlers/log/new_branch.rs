//! Ref menus and the Branches popup share a dialog, never an implicit checkout.
use super::*;
use rebased_types::{Ref, RefType};

struct Preview {
    pin: checkout::Target,
    tab: Option<String>,
    source: String,
    locals: HashMap<String, String>,
}

fn stale() -> RpcError {
    invalid("The branch or start point changed. Reopen New Branch to review it again.")
}

impl Preview {
    async fn read(
        state: &AppState,
        args: &Value,
        tab: Option<&str>,
    ) -> Result<(Self, Value), RpcError> {
        let (pin, source) = if args["type"] == "head" {
            if args["name"] != "HEAD" || args["expectedHash"] != args["expectedHead"] {
                return Err(stale());
            }
            (
                checkout::capture_point(state, args, tab).await?,
                "HEAD".to_owned(),
            )
        } else {
            checkout::capture_ref(state, args, tab).await?
        };
        if args["root"] != pin.root || !args["arg"].is_null() {
            return Err(stale());
        }
        let mut preview = Self {
            pin,
            source,
            tab: tab.map(str::to_owned),
            locals: HashMap::new(),
        };
        let refs = preview.refs(state).await?;
        let mut remotes = vec![];
        for r in refs {
            if r.ref_type == RefType::Local {
                preview.locals.insert(r.name, r.hash);
            } else if r.ref_type == RefType::Remote {
                remotes.push(r.name);
            }
        }
        let props = json!({
            "title": format!("New Branch from '{}'", preview.source), "root": preview.pin.root,
            "startHash":preview.pin.hash, "mode":"create", "okLabel":"Create", "initial":"",
            "checkout":true, "showCheckout":true, "showOverwrite":true,
            "locals":preview.locals.keys().collect::<Vec<_>>(), "remotes":remotes,
            "overwriteTips":preview.locals,
        });
        Ok((preview, props))
    }

    async fn refs(&self, state: &AppState) -> Result<Vec<Ref>, RpcError> {
        let refs = engine::list_refs(
            &state.executor,
            Path::new(&self.pin.root),
            &Default::default(),
        )
        .await?;
        if self.source != "HEAD"
            && !refs
                .iter()
                .any(|r| r.full_name == self.source && r.hash == self.pin.hash)
        {
            return Err(stale());
        }
        Ok(refs)
    }

    async fn submit(&self, state: &AppState, payload: &Value) -> Result<Value, RpcError> {
        let name = payload["name"].as_str().ok_or_else(stale)?;
        let overwrite = payload["overwrite"].as_bool().ok_or_else(stale)?;
        let checkout = payload["checkout"].as_bool().ok_or_else(stale)?;
        if name.starts_with("refs/")
            || ["root", "from", "startPoint", "force"]
                .iter()
                .any(|key| payload.get(key).is_some())
        {
            return Err(stale());
        }
        let _guard = state.commit.lock().await;
        let root = Path::new(&self.pin.root);
        let refs = self.refs(state).await?;
        engine::validate_new_branch(&refs, name, overwrite).map_err(invalid)?;
        if overwrite != self.locals.contains_key(name) {
            return Err(stale());
        }
        // Never repoint a symbolic branch, the current branch or a branch
        // checked out elsewhere. Recheck the exact old tip shown to the user.
        if overwrite {
            let dest = format!("refs/heads/{name}");
            let old = &self.locals[name];
            let output = state
                .executor
                .run(
                    Some(root),
                    &[
                        "for-each-ref",
                        "--format=%(refname)%00%(objectname)%00%(symref)%00%(worktreepath)",
                        "--",
                        &dest,
                    ],
                )
                .await?;
            if output.stdout != format!("{dest}\0{old}\0\0\n").as_bytes() {
                return Err(invalid("The destination changed or is checked out in a worktree. Choose another branch."));
            }
        }
        self.pin.verify_ref(state, self.tab.as_deref()).await?;
        // Git's switch -c/-C is transactional: a failed switch must not create or
        // move the destination. No force checkout, implicit stash or ignored overwrite.
        let command = if checkout {
            vec![
                "switch",
                "--no-overwrite-ignore",
                "--no-track",
                if overwrite { "-C" } else { "-c" },
                name,
                "--",
                &self.pin.hash,
            ]
        } else {
            let mut create = vec!["branch", "--no-track"];
            if overwrite {
                create.push("-f");
            }
            create.extend(["--", name, &self.pin.hash]);
            create
        };
        state.executor.run(Some(root), &command).await?;
        if checkout {
            rebased_core::ops::branches::record_checkout(Some(&state.store), root, name).await;
        }
        Ok(json!({ "name":name }))
    }
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let (preview, props) = Preview::read(state, args, tab).await?;
    let preview = Arc::new(preview);
    let handle = app.clone();
    let methods = dialog::submit_operation(move |payload| {
        let preview = preview.clone();
        let app = handle.clone();
        async move {
            let state = app.state::<AppState>();
            let result = preview.submit(&state, &payload).await?;
            crate::handlers::ops::after_dialog_operation(&app, &state, &preview.pin.root).await;
            Ok(result)
        }
    });
    show_dialog(app, &state.dialogs, "ops.newBranch", props, Some(methods)).await?;
    Ok(Value::Null)
}

pub(in crate::handlers) async fn from_head(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Value, RpcError> {
    let repo = state.repos.get(root).ok_or_else(stale)?;
    repo.load_info().await?;
    let info = repo.info();
    let head = info
        .head_hash
        .ok_or_else(|| invalid("The repository has no commit to branch from"))?;
    let args = json!({
        "type":"head", "root":root, "name":"HEAD", "currentBranch":info.branch,
        "expectedHead":head, "expectedHash":head
    });
    open(app, state, &args, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    fn refs(root: &Path) -> HashMap<String, String> {
        git(root, &["show-ref", "--head"])
            .lines()
            .map(|line| {
                let (oid, name) = line.split_once(' ').unwrap();
                (name.into(), oid.into())
            })
            .collect()
    }
    fn files(root: &Path) -> [Vec<u8>; 3] {
        [".git/HEAD", ".git/index", "a.txt"].map(|name| std::fs::read(root.join(name)).unwrap())
    }
    fn create(name: &str, checkout: bool, overwrite: bool) -> Value {
        json!({"name":name,"checkout":checkout,"overwrite":overwrite})
    }

    #[tokio::test]
    async fn new_branch_uses_only_the_reviewed_clone_start_and_destination() {
        if !isolated("handlers::log::new_branch::tests::new_branch_uses_only_the_reviewed_clone_start_and_destination"){return;}
        let mut cleanup = Cleanup::new();
        let active = cleanup.repo("new-active").canonicalize().unwrap();
        let root = cleanup.repo("new-selected").canonicalize().unwrap();
        let side = cleanup.dir("linked");
        let state = crate::test_state();
        for (repo, label) in [(&active, "active"), (&root, "selected")] {
            write(repo, "a.txt", &format!("{label}-tag"));
            commit_all(repo, "tag");
            git(repo, &["tag", "-a", "topic", "-m", "annotated"]);
            write(repo, "a.txt", &format!("{label}-branch"));
            commit_all(repo, "branch");
            git(repo, &["branch", "topic"]);
            write(repo, "a.txt", label);
            commit_all(repo, "head");
            for name in ["replace", "linked", "sibling"] {
                git(repo, &["branch", name]);
            }
            state.repos.open(repo).await.unwrap().unwrap();
        }
        git(
            &root,
            &["worktree", "add", side.to_str().unwrap(), "linked"],
        );
        state.set_active_root(Some(active.to_string_lossy().into_owned()));
        let log = open_tab(
            &state,
            json!({"mode":"log","repoRoots":[active],"multi":true}),
        )
        .await
        .unwrap();
        let tab = log["tabId"].as_str().unwrap();
        let other = (refs(&active), files(&active));
        let mut expected = refs(&root);
        let head = expected["HEAD"].clone();
        let branch = expected["refs/heads/topic"].clone();
        let tag = git(&root, &["rev-parse", "refs/tags/topic^{commit}"])
            .trim()
            .to_owned();
        assert_ne!(tag, expected["refs/tags/topic"]);
        let request = |kind: &str, name: &str, hash: &str| {
            json!({
                "type":kind,"root":root,"name":name,"currentBranch":"main","expectedHead":head,"expectedHash":hash
            })
        };
        let target = request("tag", "topic", &tag);
        let at_branch = request("local", "topic", &branch);
        write(&root, "a.txt", "staged");
        git(&root, &["add", "a.txt"]);
        write(&root, "a.txt", "unstaged");
        let dirty = files(&root);

        // No submit on Cancel. The host must not even create the default "new-branch".
        for (args, label) in [
            (request("head", "HEAD", &head), "HEAD"),
            (request("local", "main", &head), "refs/heads/main"),
            (at_branch.clone(), "refs/heads/topic"),
            (target.clone(), "refs/tags/topic"),
        ] {
            let (_, props) = Preview::read(&state, &args, Some(tab)).await.unwrap();
            assert_eq!(props["title"], format!("New Branch from '{label}'"));
            assert_eq!(props["root"], root.to_str().unwrap());
            assert_eq!(props["startHash"], args["expectedHash"]);
            assert_eq!(props["overwriteTips"]["replace"], head);
            assert_eq!(props["initial"], "");
        }
        assert_eq!(refs(&root), expected);
        assert_eq!(files(&root), dirty);
        assert!(
            Preview::read(&state, &request("tag", "topic", &branch), Some(tab))
                .await
                .is_err()
        );
        let (preview, _) = Preview::read(&state, &target, Some(tab)).await.unwrap();
        for bad in [
            create("replace", false, false),
            create("main", true, true),
            create("linked", false, true),
            create("unknown", false, true),
            json!({"name":"bad","overwrite":false}),
            json!({"name":"bad","checkout":false,"overwrite":false,"root":active}),
        ] {
            assert!(preview.submit(&state, &bad).await.is_err(), "{bad}");
        }
        assert_eq!(refs(&root), expected);
        assert_eq!(files(&root), dirty);

        let create_tag = create("from-tag", false, false);
        preview.submit(&state, &create_tag).await.unwrap();
        expected.insert("refs/heads/from-tag".into(), tag.clone());
        assert!(preview.submit(&state, &create_tag).await.is_err());
        assert_eq!(refs(&root), expected);
        assert_eq!(files(&root), dirty);
        let (local, _) = Preview::read(&state, &at_branch, None).await.unwrap();
        local
            .submit(&state, &create("replace", false, true))
            .await
            .unwrap();
        expected.insert("refs/heads/replace".into(), branch.clone());
        assert_eq!(refs(&root), expected);
        assert_eq!(files(&root), dirty);
        // Old overwrite consent cannot repoint a destination which has advanced.
        assert!(preview
            .submit(&state, &create("replace", false, true))
            .await
            .is_err());
        // A newer source or an overlapping dirty checkout does not stash or move a ref.
        git(&root, &["update-ref", "refs/heads/topic", &head]);
        expected.insert("refs/heads/topic".into(), head.clone());
        assert!(local
            .submit(&state, &create("late", false, false))
            .await
            .is_err());
        assert!(preview
            .submit(&state, &create("blocked", true, false))
            .await
            .is_err());
        assert!(preview
            .submit(&state, &create("sibling", true, true))
            .await
            .is_err());
        assert_eq!(refs(&root), expected);
        assert_eq!(git(&root, &["show", ":a.txt"]), "staged");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), dirty[2]);

        git(
            &root,
            &[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                "a.txt",
            ],
        );
        preview
            .submit(&state, &create("switch-now", true, false))
            .await
            .unwrap();
        expected.insert("refs/heads/switch-now".into(), tag.clone());
        expected.insert("HEAD".into(), tag.clone());
        assert_eq!(
            git(&root, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/switch-now"
        );
        assert_eq!(git(&root, &["show", ":a.txt"]), "selected-tag");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"selected-tag");
        assert!(preview
            .submit(&state, &create("wrong-head", false, false))
            .await
            .is_err());
        assert_eq!(refs(&root), expected);
        // Both boxes checked: move just the duplicate selected in this new dialog.
        let mut source = request("local", "main", &head);
        source["expectedHead"] = json!(tag);
        source["currentBranch"] = json!("switch-now");
        let (fresh, _) = Preview::read(&state, &source, Some(tab)).await.unwrap();
        fresh
            .submit(&state, &create("replace", true, true))
            .await
            .unwrap();
        expected.insert("refs/heads/replace".into(), head.clone());
        expected.insert("HEAD".into(), head);
        assert_eq!(
            git(&root, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/replace"
        );
        assert_eq!(git(&root, &["show", ":a.txt"]), "selected");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"selected");
        assert_eq!(refs(&root), expected);
        assert_eq!((refs(&active), files(&active)), other);
    }
}
