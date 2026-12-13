//! New Tag from Log / File History and local deletion from an exact tag menu.
use super::*;
use rebased_core::exec::ExecOptions;

fn stale() -> RpcError {
    invalid("The tag or selected revision changed. Open New Tag again to review it.")
}

struct Preview {
    pin: checkout::Target,
    tab: String,
    path: Option<String>,
    objects: HashMap<String, String>,
}

impl Preview {
    async fn read(state: &AppState, tab: &str, args: &Value) -> Result<(Self, Value), RpcError> {
        let pin = checkout::Target::capture(state, tab, args).await?;
        if args["root"] != pin.root || !args["arg"].is_null() {
            return Err(stale());
        }
        let mut preview = Self {
            pin,
            tab: tab.into(),
            path: args["path"].as_str().map(str::to_owned),
            objects: HashMap::new(),
        };
        preview.verify(state).await?;
        let repo = state.repos.get(&preview.pin.root).ok_or_else(stale)?;
        let info = repo.info();
        // Ref.hash is peeled; overwriting an annotated tag must retain its *object* ID.
        let tags = state
            .executor
            .run(
                Some(repo.root()),
                &[
                    "for-each-ref",
                    "--format=%(refname:strip=2)%00%(objectname)%00%(symref)",
                    "refs/tags",
                ],
            )
            .await?;
        let mut names = vec![];
        for row in std::str::from_utf8(&tags.stdout)
            .map_err(|_| stale())?
            .lines()
        {
            let mut fields = row.split('\0');
            let name = fields.next().ok_or_else(stale)?;
            let oid = fields.next().ok_or_else(stale)?;
            names.push(name);
            if fields.next() == Some("") {
                preview.objects.insert(name.into(), oid.into());
            }
        }
        let props = json!({
            "root":preview.pin.root,"repoName":info.name,"currentBranch":info.branch.unwrap_or_default(),
            "commit":preview.pin.hash,"tags":names,"tagObjects":preview.objects
        });
        Ok((preview, props))
    }

    async fn verify(&self, state: &AppState) -> Result<(), RpcError> {
        let tab = state.log.tab(&self.tab).ok_or_else(stale)?;
        if tab.is_file_history().await {
            let (root, path) = tab.history_file().await.ok_or_else(stale)?;
            if root != self.pin.root || Some(&path) != self.path.as_ref() {
                return Err(stale());
            }
        } else if self.path.is_some() {
            return Err(stale());
        }
        self.pin.verify(state, &self.tab).await
    }

    async fn submit(&self, state: &AppState, payload: &Value) -> Result<Value, RpcError> {
        let name = payload["name"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .ok_or_else(|| invalid("Specify a valid tag name."))?;
        let force = payload["force"].as_bool().ok_or_else(stale)?;
        let commit = payload["commit"].as_str().ok_or_else(stale)?.trim();
        let message = str_field(payload, "message");
        if payload.get("root").is_some() || force != self.objects.contains_key(name) {
            return Err(stale());
        }
        let _guard = state.commit.lock().await;
        self.verify(state).await?;
        let root = Path::new(&self.pin.root);
        let dest = format!("refs/tags/{name}");
        let exec = &state.executor;
        exec.run(Some(root), &["check-ref-format", &dest]).await?;
        let target = if commit.is_empty() {
            self.pin.head.clone()
        } else {
            crate::handlers::ops::validate_history_revision(
                state,
                &self.pin.root,
                commit,
                "Tag target",
            )
            .await?
        };
        let symbolic = exec
            .run_with(
                Some(root),
                &["symbolic-ref", "--quiet", &dest],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        if symbolic.exit_code != 1 {
            return Err(stale());
        }
        self.verify(state).await?;
        if let Some(old) = self.objects.get(name) {
            // A force replacement must compare the exact old object at write
            // time. Plain git tag -f reads a fresh, potentially different tag.
            let current = exec
                .run(Some(root), &["show-ref", "--verify", "--hash", &dest])
                .await?;
            if current.stdout_utf8().trim_end() != old {
                return Err(stale());
            }
            let obj = replacement(state, root, name, &target, message.as_deref()).await?;
            self.verify(state).await?;
            exec.run(Some(root), &["update-ref", "--no-deref", &dest, &obj, old])
                .await?;
        } else {
            history::create_tag(exec, root, name, message.as_deref(), Some(&target), false).await?;
        }
        Ok(json!({"name":name}))
    }
}

// Git has no tag --force-with-lease. Build the object without publishing it,
// then use update-ref above. Never silently bypass a configured signing policy.
async fn replacement(
    state: &AppState,
    root: &Path,
    name: &str,
    target: &str,
    message: Option<&str>,
) -> Result<String, RpcError> {
    let exec = &state.executor;
    let opts = ExecOptions {
        quiet: true,
        allow_failure: true,
        ..Default::default()
    };
    let sign = exec
        .run_with(
            Some(root),
            &[
                "config",
                "--bool",
                "--get-regexp",
                r"^tag\.(gpgsign|forcesignannotated)$",
            ],
            opts,
        )
        .await?;
    if !matches!(sign.exit_code, 0 | 1)
        || sign.stdout_utf8().lines().any(|v| !v.ends_with(" false"))
    {
        return Err(invalid(
            "Signed tag replacement is not supported here. Use Git to replace this tag.",
        ));
    }
    let Some(message) = message else {
        return Ok(target.to_owned());
    };
    let tagger = exec
        .run(Some(root), &["var", "GIT_COMMITTER_IDENT"])
        .await?;
    let tagger = std::str::from_utf8(&tagger.stdout)
        .map_err(|_| invalid("Tagger identity is not UTF-8"))?
        .trim_end();
    let object =
        format!("object {target}\ntype commit\ntag {name}\ntagger {tagger}\n\n{message}\n");
    let result = exec
        .run_with(
            Some(root),
            &["mktag"],
            ExecOptions {
                input: Some(object.into_bytes()),
                ..Default::default()
            },
        )
        .await?;
    Ok(result.stdout_utf8().trim().to_owned())
}

pub(super) async fn open(
    app: &AppHandle,
    state: &AppState,
    tab: &str,
    args: &Value,
) -> Result<Value, RpcError> {
    let (preview, props) = Preview::read(state, tab, args).await?;
    let review = Arc::new(preview);
    let handle = app.clone();
    let methods = dialog::submit_operation(move |payload| {
        let app = handle.clone();
        let preview = review.clone();
        async move {
            let state = app.state::<AppState>();
            let output = preview.submit(&state, &payload).await?;
            crate::handlers::ops::after_dialog_operation(&app, &state, &preview.pin.root).await;
            Ok(output)
        }
    });
    show_dialog(app, &state.dialogs, "ops.tag", props, Some(methods)).await?;
    Ok(Value::Null)
}

struct Delete {
    pin: checkout::Target,
    tab: Option<String>,
    reference: String,
    object: String,
}
impl Delete {
    async fn read(state: &AppState, args: &Value, tab: Option<&str>) -> Result<Self, RpcError> {
        if args["type"] != "tag" || !args["arg"].is_null() {
            return Err(invalid("Select one local tag."));
        }
        let (pin, reference) = checkout::capture_ref(state, args, tab).await?;
        if args["root"] != pin.root || args["name"] != &reference["refs/tags/".len()..] {
            return Err(invalid("Select one local tag."));
        }
        let object = TagPush::tag_object(state, &pin, &reference).await?;
        Ok(Self {
            pin,
            tab: tab.map(str::to_owned),
            reference,
            object,
        })
    }

    fn props(&self) -> Value {
        let details = format!(
            "Repository: {}\nLocal tag: {}\nTag object: {}\nCommit: {}",
            self.pin.root, self.reference, self.object, self.pin.hash
        );
        dialog::confirm_props(
            "Delete Tag",
            "Delete this local tag?",
            &[("Cancel", true), ("Delete", false)],
            Some(&details),
        )
    }

    async fn finish(&self, state: &AppState, answer: Option<&Value>) -> Result<bool, RpcError> {
        if answer.and_then(dialog::chosen_button).as_deref() != Some("Delete") {
            return Ok(false);
        }
        let _guard = state.commit.lock().await;
        self.pin.verify_ref(state, self.tab.as_deref()).await?;
        if TagPush::tag_object(state, &self.pin, &self.reference).await? != self.object {
            return Err(invalid("The tag changed. Review Delete Tag again."));
        }
        state
            .executor
            .run(
                Some(Path::new(&self.pin.root)),
                &[
                    "update-ref",
                    "--no-deref",
                    "-d",
                    &self.reference,
                    &self.object,
                ],
            )
            .await?;
        Ok(true)
    }
}

pub(super) async fn delete(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let review = Delete::read(state, args, tab).await?;
    let answer = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
    if review.finish(state, answer.as_ref()).await? {
        crate::handlers::ops::after_dialog_operation(app, state, &review.pin.root).await;
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{commit_all, git, isolated, write, Cleanup};

    fn refs(root: &Path) -> HashMap<String, String> {
        git(root, &["show-ref", "--head"])
            .lines()
            .map(|s| {
                let (oid, r) = s.split_once(' ').unwrap();
                (r.into(), oid.into())
            })
            .collect()
    }
    fn snapshot(root: &Path) -> [Vec<u8>; 4] {
        [".git/HEAD", ".git/index", "a.txt", "neighbor"]
            .map(|f| std::fs::read(root.join(f)).unwrap())
    }

    #[tokio::test]
    async fn history_tag_checks_start_message_and_exact_previous_object_in_one_clone() {
        if !isolated("handlers::log::tags::tests::history_tag_checks_start_message_and_exact_previous_object_in_one_clone"){return;}
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("active").canonicalize().unwrap();
        let b = cleanup.repo("history").canonicalize().unwrap();
        let state = crate::test_state();
        for (repo, label) in [(&a, "active"), (&b, "history")] {
            git(repo, &["tag", "-a", "release", "-m", "old"]);
            git(repo, &["tag", "neighbor"]);
            write(repo, "a.txt", label);
            write(repo, "neighbor", label);
            commit_all(repo, "both paths");
            git(repo, &["branch", "release"]);
            write(repo, "a.txt", "tip");
            commit_all(repo, "tip");
            write(repo, "a.txt", "index");
            git(repo, &["add", "a.txt"]);
            write(repo, "a.txt", "working");
            write(repo, "neighbor", "neighbor working");
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(a.to_str().map(str::to_owned));
        let log = open_tab(
            &state,
            json!({"mode":"history","repoRoots":[b],"paths":["a.txt"]}),
        )
        .await
        .unwrap();
        let tab = log["tabId"].as_str().unwrap();
        let other = (refs(&a), snapshot(&a));
        let files = snapshot(&b);
        let mut expected = refs(&b);
        let query = |args: &[&str]| git(&b, args).trim_end().to_owned();
        let rev = |name: &str| query(&["rev-parse", name]);
        let source = rev("HEAD~1");
        let old = rev("HEAD~2");
        let args = json!({"root":b,"hashes":[source],"expectedHead":rev("HEAD"),"expectedBranch":"main","path":"a.txt"});
        for (field, value) in [
            ("root", json!(a)),
            ("arg", json!("implicit")),
            ("path", json!("neighbor")),
            ("hashes", json!([source, old])),
        ] {
            let mut bad = args.clone();
            bad[field] = value;
            assert!(Preview::read(&state, tab, &bad).await.is_err());
        }
        let (preview, props) = Preview::read(&state, tab, &args).await.unwrap();
        assert_eq!(props["root"], b.to_str().unwrap());
        assert_eq!(props["commit"], source);
        assert_eq!(
            props["tagObjects"]["release"],
            expected["refs/tags/release"]
        );
        assert_ne!(props["tagObjects"]["release"], old);
        assert_eq!(refs(&b), expected);
        assert_eq!(snapshot(&b), files);

        let payload = |name: &str, commit: &str, message: &str, force: bool| json!({"name":name,"commit":commit,"message":message,"force":force});
        for bad in ["missing", "release", "--all"] {
            let err = preview
                .submit(&state, &payload("next", bad, "", false))
                .await
                .unwrap_err();
            assert!(err.message.contains("Tag target"), "{}", err.message);
        }
        for bad in [
            payload("release", &source, "", false),
            payload("unknown", &source, "", true),
            payload("-d", &source, "", false),
        ] {
            assert!(preview.submit(&state, &bad).await.is_err());
        }
        assert_eq!(refs(&b), expected);
        preview
            .submit(&state, &payload("plain", &source, "", false))
            .await
            .unwrap();
        expected.insert("refs/tags/plain".into(), source.clone());
        assert_eq!(query(&["cat-file", "-t", "refs/tags/plain"]), "commit");
        preview
            .submit(&state, &payload("notes", "HEAD~2", "two\nlines", false))
            .await
            .unwrap();
        expected.insert("refs/tags/notes".into(), rev("refs/tags/notes"));
        assert_eq!(rev("refs/tags/notes^{}"), old);
        assert_eq!(query(&["cat-file", "-t", "refs/tags/notes"]), "tag");
        assert!(query(&["cat-file", "-p", "refs/tags/notes"]).ends_with("\n\ntwo\nlines"));
        assert_eq!(refs(&b), expected);

        let delete_args = json!({"root":b,"type":"tag","name":"release","expectedHash":old,
            "expectedHead":rev("HEAD"),"currentBranch":"main"});
        let deletion = Delete::read(&state, &delete_args, None).await.unwrap();
        let confirm = json!({"button":"Delete"});
        assert_eq!(
            deletion.props()["buttons"][0],
            json!({"id":"Cancel","label":"Cancel","primary":true})
        );
        assert!(deletion.props()["details"]
            .as_str()
            .unwrap()
            .contains(&expected["refs/tags/release"]));
        assert!(!deletion.finish(&state, None).await.unwrap());
        assert!(!deletion
            .finish(&state, Some(&json!({"button":"Cancel"})))
            .await
            .unwrap());
        assert_eq!(refs(&b), expected);

        // Same peeled commit, different annotation: even Force must stop.
        git(&b, &["tag", "-af", "release", "-m", "independent", &old]);
        assert_eq!(rev("refs/tags/release^{}"), old);
        expected.insert("refs/tags/release".into(), rev("refs/tags/release"));
        assert!(deletion.finish(&state, Some(&confirm)).await.is_err());
        assert_eq!(refs(&b), expected);
        let force = payload("release", &source, "reviewed", true);
        assert!(preview.submit(&state, &force).await.is_err());
        assert_eq!(refs(&b), expected);
        let (fresh, _) = Preview::read(&state, tab, &args).await.unwrap();
        git(&b, &["config", "tag.gpgSign", "true"]);
        assert!(fresh
            .submit(&state, &force)
            .await
            .unwrap_err()
            .message
            .contains("Signed tag"));
        git(&b, &["config", "--unset", "tag.gpgSign"]);
        fresh.submit(&state, &force).await.unwrap();
        assert_eq!(rev("refs/tags/release^{}"), source);
        expected.insert("refs/tags/release".into(), rev("refs/tags/release"));
        assert!(query(&["cat-file", "-p", "refs/tags/release"]).ends_with("\n\nreviewed"));
        assert_eq!(refs(&b), expected);
        let (fresh, _) = Preview::read(&state, tab, &args).await.unwrap();
        fresh
            .submit(&state, &payload("release", "", "", true))
            .await
            .unwrap();
        expected.insert("refs/tags/release".into(), rev("HEAD"));
        assert_eq!(refs(&b), expected);
        // After an explicit fresh review only the selected local tag can be deleted.
        assert!(Delete::read(&state, &delete_args, Some(tab)).await.is_err());
        let mut fresh = delete_args.clone();
        fresh["expectedHash"] = json!(rev("HEAD"));
        let review = Delete::read(&state, &fresh, Some(tab)).await.unwrap();
        assert!(review.finish(&state, Some(&confirm)).await.unwrap());
        expected.remove("refs/tags/release");
        assert_eq!(refs(&b), expected);
        assert_eq!(snapshot(&b), files);
        assert_eq!((refs(&a), snapshot(&a)), other);
    }
}
