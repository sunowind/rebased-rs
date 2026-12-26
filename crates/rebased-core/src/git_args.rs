//! Validate positional arguments without restricting Git revision syntax.
use crate::error::CoreError;

pub(crate) fn positional(value: &str) -> Result<(), CoreError> {
    if value.is_empty() || value.starts_with('-') || value.bytes().any(|b| b.is_ascii_control()) {
        return Err(CoreError::Invalid("Invalid Git positional argument".into()));
    }
    Ok(())
}

pub(crate) fn revisions(values: &[String]) -> Result<(), CoreError> {
    values.iter().try_for_each(|value| positional(value))
}

// Git can invoke git-remote-<transport> for helper::address or unknown schemes.
// Keep local paths (including drive letters), scp syntax and standard Git URLs.
pub(crate) fn remote(value: &str) -> Result<(), CoreError> {
    positional(value)?;
    if let Some((scheme, rest)) = value.split_once(':') {
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
            && (rest.starts_with(':')
                || (rest.starts_with("//")
                    && !(cfg!(windows) && scheme.len() == 1)
                    && !matches!(
                        scheme.to_ascii_lowercase().as_str(),
                        "git"
                            | "ssh"
                            | "git+ssh"
                            | "ssh+git"
                            | "http"
                            | "https"
                            | "file"
                            | "ftp"
                            | "ftps"
                    )))
        {
            return Err(CoreError::Invalid("Unsupported Git transport".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::{patch, stash, testutil::open_repo};
    use crate::log::{blame, details, file_diff};
    use crate::ops::{
        branches,
        engine::{RunOptions, SmartPolicy, StashSaver},
        history, remote,
        test_support::{make_repo, sh, TempDir},
        worktrees,
    };

    #[track_caller]
    fn invalid<T>(result: Result<T, CoreError>) {
        assert!(matches!(result, Err(CoreError::Invalid(_))));
    }

    #[test]
    fn positional_and_transport_boundaries() {
        for bad in ["", "-", "--all", "a\0b", "a\nb", "a\rb", "a\tb", "a\x7fb"] {
            invalid(positional(bad));
        }
        for url in [
            "origin",
            "../repo with spaces",
            "git@host:path",
            "ssh://git@[::1]/repo",
            "file:///tmp/repo",
            "https://host/repo",
            "git://host/repo",
        ] {
            remote(url).unwrap();
        }
        for bad in [
            "ext::cmd",
            "custom::address",
            "ext://cmd",
            "custom://host",
            "--upload-pack=x",
        ] {
            invalid(remote(bad));
        }
    }

    #[tokio::test]
    async fn remote_options_rejected_before_mutation_and_shallow_clone_works() {
        let (dir, e) = make_repo("remote-args", &["a", "b"]).await;
        let root = dir.path();
        let opts = RunOptions::default();
        let target = TempDir::new("clone-args");
        let url = format!("file://{}", root.display());
        for bad in ["--upload-pack=x", "ext::cmd", "bad\nurl"] {
            invalid(remote::clone_repo(&e, bad, target.path(), None, &opts).await);
            invalid(remote::add_remote(&e, root, "bad", bad).await);
            invalid(
                remote::fetch(
                    &e,
                    root,
                    &remote::FetchRemote::One(bad.into()),
                    false,
                    &opts,
                )
                .await,
            );
        }
        invalid(remote::clone_repo(&e, &url, std::path::Path::new("-d"), None, &opts).await);
        remote::clone_repo(&e, &url, target.path(), Some(1), &opts)
            .await
            .unwrap();
        assert_eq!(
            sh(&e, target.path(), &["rev-list", "--count", "HEAD"]).await,
            "1"
        );
        sh(&e, root, &["remote", "add", "origin", &url]).await;
        invalid(remote::edit_remote(&e, root, "origin", "renamed", "ext::cmd").await);
        invalid(remote::remove_remote(&e, root, "-f").await);
        assert_eq!(sh(&e, root, &["remote"]).await, "origin");
        invalid(
            remote::pull(
                &e,
                root,
                "origin",
                "--upload-pack=x",
                &Default::default(),
                &opts,
            )
            .await,
        );
        invalid(remote::outgoing_commits(&e, root, "--output=x", "origin", "main").await);
        let spec = remote::PushSpec {
            remote: "--receive-pack=x".into(),
            source: "main".into(),
            target: "main".into(),
            force: None,
            tags: None,
            no_verify: false,
            set_upstream: false,
        };
        invalid(remote::push(&e, root, &spec, &opts).await);
    }

    #[tokio::test]
    async fn revision_options_cannot_write_files_or_escape_blame_root() {
        let (dir, e) = make_repo("log-args", &["a"]).await;
        let root = dir.path();
        let bad = "--output=unexpected";
        let hashes = [bad.to_owned()];
        invalid(details::load_details(&e, root, &hashes).await);
        invalid(details::load_changes(&e, root, &hashes, |_| None).await);
        invalid(details::load_changes(&e, root, &["HEAD".into()], |_| Some(hashes.to_vec())).await);
        for (left, right) in [(bad, "HEAD"), ("HEAD", bad)] {
            invalid(file_diff::file_diff(&e, root, "a", None, None, left, right, 3).await);
        }
        invalid(file_diff::read_revision_text(&e, root, "a", Some(bad)).await);
        invalid(blame::blame_file(&e, root, "a", Some("--contents=x"), Default::default()).await);
        invalid(blame::blame_file(&e, root, "../a", None, Default::default()).await);
        let repo = open_repo(&e, root);
        invalid(patch::create_patch_from_commits(&e, &repo, &hashes, None, false).await);
        for pop in [true, false] {
            invalid(stash::stash_apply_or_pop(&e, &repo, "--quiet", pop, false).await);
        }
        invalid(stash::stash_drop(&e, &repo, "--quiet").await);
        assert!(!root.join("unexpected").exists());
    }

    #[tokio::test]
    async fn history_branch_and_worktree_options_rejected_before_mutation() {
        let (dir, e) = make_repo("history-args", &["a"]).await;
        let root = dir.path();
        let mut saver = StashSaver::new(true);
        let bad = "--exec=x";
        for (upstream, onto, switch_branch) in [
            (bad, None, None),
            ("HEAD", Some(bad.into()), None),
            ("HEAD", None, Some(bad.into())),
        ] {
            let options = history::RebaseBranchOptions {
                onto,
                switch_branch,
                ..Default::default()
            };
            invalid(history::rebase_branch(&e, root, upstream, &options, &mut saver).await);
            invalid(history::rebase_dialog_branch(&e, root, upstream, &options).await);
        }
        invalid(history::reset_head(&e, root, history::ResetMode::Keep, "--hard").await);
        invalid(
            history::cherry_pick(&e, root, &["--abort".into()], SmartPolicy::Fail, &mut saver)
                .await,
        );
        invalid(
            history::revert_commits(&e, root, &["--abort".into()], SmartPolicy::Fail, &mut saver)
                .await,
        );
        sh(&e, root, &["tag", "keep"]).await;
        invalid(history::create_tag(&e, root, "-d", None, Some("keep"), false).await);
        invalid(branches::delete_tag(&e, root, "keep", &["--receive-pack=x".into()]).await);
        assert_eq!(sh(&e, root, &["tag"]).await, "keep");
        invalid(branches::rename_branch(&e, root, "-d", "new").await);
        let request = worktrees::CreateWorktreeRequest {
            path: "--detach".into(),
            reference: "HEAD".into(),
            new_branch: None,
            force: false,
        };
        invalid(worktrees::create_worktree(&e, root, &request, &RunOptions::default()).await);
        invalid(worktrees::set_worktree_lock(&e, root, "--reason=x", true, None).await);
    }
}
