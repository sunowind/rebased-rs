//! Push / fetch / pull and remote management (port of the reference
//! `src/features/ops/remote.ts` + the push/fetch parts of `engine.ts`).
//!
//! `push` runs `git push --porcelain`, classifies **Push Rejected**
//! (non-fast-forward) results structurally so the host can open the Push
//! Rejected dialog or auto-update and retry; `build_push_plan` gathers the
//! target remote branch, the outgoing commits and the "new branch" flag for
//! the Push Commits dialog.

use std::path::Path;

use crate::error::{CoreError, GitError};
use crate::exec::{ExecOptions, GitExecutor};
use crate::git_args;
use crate::ops::engine::{
    count_commits, current_branch, list_refs, rev_parse, run_conflict_aware, RunOptions,
};
use rebased_types::ops::PushPlan;
use rebased_types::RefType;

/// Force mode of a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushForce {
    /// `--force-with-lease`.
    Lease,
    /// `--force`.
    Force,
}

/// Which tags travel with the push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushTags {
    /// `--tags`.
    All,
    /// `--follow-tags`.
    Current,
}

/// One push specification (port of `PushSpec`).
#[derive(Debug, Clone, Default)]
pub struct PushSpec {
    pub remote: String,
    /// Local ref or commit to push (branch name, or a hash for
    /// "Push All up to Here").
    pub source: String,
    /// Target branch name on the remote (without `refs/heads/`).
    pub target: String,
    pub force: Option<PushForce>,
    pub tags: Option<PushTags>,
    pub no_verify: bool,
    pub set_upstream: bool,
}

/// One `git push --porcelain` ref line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRefResult {
    /// `=` up to date, `+` forced update, `-` deleted, `*` new,
    /// `!` rejected, `x` error.
    pub flag: String,
    pub from: String,
    pub to: String,
    pub summary: String,
}

/// Overall status of a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushStatus {
    Success,
    /// The remote refused (fetch first / stale info / non-fast-forward).
    Rejected,
    /// Another failure.
    Failed,
}

/// Structured result of a push (port of `PushOutcome`).
#[derive(Debug, Clone)]
pub struct PushOutcome {
    pub status: PushStatus,
    /// Rejected because the remote has new commits (fetch first /
    /// non-fast-forward): the host offers update-and-retry.
    pub needs_update: bool,
    pub refs: Vec<PushRefResult>,
    pub output: String,
    pub error: Option<GitError>,
}

impl PushOutcome {
    pub fn is_ok(&self) -> bool {
        self.status == PushStatus::Success
    }
}

/// Parses `git push --porcelain` stdout (flag\tfrom:to\tsummary).
pub fn parse_push_porcelain(stdout: &str) -> Vec<PushRefResult> {
    let mut out = Vec::new();
    for line in stdout.split('\n') {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 3 || parts[0].len() != 1 {
            continue;
        }
        if !parts[0]
            .chars()
            .all(|c| matches!(c, ' ' | '+' | '-' | '*' | '!' | 'x' | '='))
        {
            continue;
        }
        let (from, to) = match parts[1].split_once(':') {
            Some((from, to)) => (from.to_string(), to.to_string()),
            None => (parts[1].to_string(), String::new()),
        };
        out.push(PushRefResult {
            flag: parts[0].to_string(),
            from,
            to,
            summary: parts[2].to_string(),
        });
    }
    out
}

/// Runs a push and classifies the result. Never fails on a git error: the
/// outcome carries it.
pub async fn push(
    exec: &GitExecutor,
    root: &Path,
    spec: &PushSpec,
    opts: &RunOptions,
) -> Result<PushOutcome, CoreError> {
    send_push(exec, root, spec, opts, PushScope::Configured).await
}

enum PushScope<'a> {
    Configured,
    Reviewed(Option<&'a str>),
}

/// Honor the dialog's explicit destination and tags, not additional targets
/// from ambient config. A lease must refer to the exact OID previewed.
pub async fn push_reviewed(
    exec: &GitExecutor,
    root: &Path,
    spec: &PushSpec,
    opts: &RunOptions,
    lease: Option<&str>,
) -> Result<PushOutcome, CoreError> {
    send_push(exec, root, spec, opts, PushScope::Reviewed(lease)).await
}

async fn send_push(
    exec: &GitExecutor,
    root: &Path,
    spec: &PushSpec,
    opts: &RunOptions,
    scope: PushScope<'_>,
) -> Result<PushOutcome, CoreError> {
    git_args::remote(&spec.remote)?;
    git_args::positional(&spec.source)?;
    git_args::positional(&spec.target)?;
    let mut args: Vec<String> = vec!["push".into(), "--porcelain".into(), "--progress".into()];
    match scope {
        PushScope::Configured => match spec.force {
            Some(PushForce::Lease) => args.push("--force-with-lease".into()),
            Some(PushForce::Force) => args.push("--force".into()),
            None => {}
        },
        PushScope::Reviewed(lease) => {
            args.push("--recurse-submodules=no".into());
            if spec.tags.is_none() {
                args.push("--no-follow-tags".into());
            }
            match (spec.force, lease) {
                (Some(PushForce::Lease), Some(oid)) if is_full_hash(oid) => args.push(format!(
                    "--force-with-lease=refs/heads/{}:{oid}",
                    spec.target
                )),
                (None, None) => {}
                _ => return Err(CoreError::Invalid("Invalid reviewed push lease".into())),
            }
        }
    }
    match spec.tags {
        Some(PushTags::All) => args.push("--tags".into()),
        Some(PushTags::Current) => args.push("--follow-tags".into()),
        None => {}
    }
    if spec.no_verify {
        args.push("--no-verify".into());
    }
    if spec.set_upstream {
        args.push("--set-upstream".into());
    }
    let src = if spec.source.starts_with("refs/") || is_full_hash(&spec.source) {
        spec.source.clone()
    } else {
        format!("refs/heads/{}", spec.source)
    };
    let dst = if spec.target.starts_with("refs/") {
        spec.target.clone()
    } else {
        format!("refs/heads/{}", spec.target)
    };
    let refspec = format!("{src}:{dst}");
    args.push("--".into());
    args.push(spec.remote.clone());
    args.push(refspec);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut run_opts = RunOptions::default();
    run_opts.env = opts.env.clone();
    run_opts.cancel = opts.cancel.clone();
    let r = exec
        .run_with(
            Some(root),
            &arg_refs,
            ExecOptions {
                allow_failure: true,
                ..ExecOptions::from(run_opts)
            },
        )
        .await?;

    let refs = parse_push_porcelain(&r.stdout_utf8());
    let rejected_flag = refs.iter().any(|x| x.flag == "!");
    let needs_update = refs.iter().any(|x| {
        x.flag == "!"
            && (x.summary.contains("fetch first")
                || x.summary.contains("non-fast-forward")
                || x.summary.contains("stale info"))
    }) || r.stderr.contains("(fetch first)")
        || r.stderr.contains("(non-fast-forward)");
    let ok = r.exit_code == 0 && !rejected_flag;
    let output = format!("{}\n{}", r.stdout_utf8(), r.stderr);
    let output = output.trim().to_string();
    let status = if ok {
        PushStatus::Success
    } else if rejected_flag || r.stderr.contains("[rejected]") {
        PushStatus::Rejected
    } else {
        PushStatus::Failed
    };
    Ok(PushOutcome {
        status,
        needs_update,
        refs,
        output,
        error: if ok {
            None
        } else {
            Some(GitError {
                repo_root: Some(root.to_string_lossy().into_owned()),
                args: arg_refs.iter().map(|s| s.to_string()).collect(),
                exit_code: Some(r.exit_code),
                stdout: r.stdout_utf8(),
                stderr: r.stderr.clone(),
                message: if r.stderr.trim().is_empty() {
                    "Push failed".to_string()
                } else {
                    r.stderr.trim().to_string()
                },
            })
        },
    })
}

/// IntelliJ's success text: "Pushed 1 commit to origin/master", "Pushed
/// master to new branch origin/master".
pub fn push_success_message(
    spec: &PushSpec,
    commit_count: u32,
    new_branch: bool,
    forced: bool,
) -> String {
    let target = format!("{}/{}", spec.remote, spec.target);
    let source = spec
        .source
        .strip_prefix("refs/heads/")
        .unwrap_or(&spec.source);
    if new_branch {
        return format!("Pushed {source} to new branch {target}");
    }
    if forced {
        return format!("Force pushed {source} to {target}");
    }
    if commit_count == 0 {
        return "Everything is up to date".to_string();
    }
    if commit_count == 1 {
        format!("Pushed {commit_count} commit to {target}")
    } else {
        format!("Pushed {commit_count} commits to {target}")
    }
}

fn is_full_hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

// ------------------------------------------------------------------ push plan

/// One commit of the outgoing list of the Push Commits dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingCommit {
    pub hash: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub author_email: String,
    pub date: i64,
}

/// Everything the Push Commits dialog needs for one repository:
/// the frozen [`PushPlan`] DTO plus the detail the host renders.
#[derive(Debug, Clone)]
pub struct PushPlanInfo {
    pub plan: PushPlan,
    /// Local ref / commit that would be pushed (`upTo` or the branch).
    pub source: String,
    /// The chosen remote and target branch.
    pub remote: String,
    pub target: String,
    pub remotes: Vec<String>,
    /// Remote branches per remote, short names.
    pub remote_branches: std::collections::HashMap<String, Vec<String>>,
    /// The remote branch does not exist yet: the push creates it.
    pub is_new: bool,
    pub has_upstream: bool,
    pub commits: Vec<OutgoingCommit>,
}

/// The default push remote: `origin`, else the first one.
pub fn default_remote(remotes: &[rebased_types::Remote]) -> Option<String> {
    remotes
        .iter()
        .find(|r| r.name == "origin")
        .map(|r| r.name.clone())
        .or_else(|| remotes.first().map(|r| r.name.clone()))
}

/// The remote a remote branch name belongs to (longest name match).
pub fn remote_of(remotes: &[String], remote_branch: &str) -> Option<String> {
    let mut names: Vec<&String> = remotes.iter().collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    names
        .into_iter()
        .find(|name| remote_branch.starts_with(&format!("{}/", name)))
        .cloned()
}

/// Commits that `source` would push to `remote/target`.
pub async fn outgoing_commits(
    exec: &GitExecutor,
    root: &Path,
    source: &str,
    remote: &str,
    target: &str,
) -> Result<(Vec<OutgoingCommit>, bool), CoreError> {
    git_args::remote(remote)?;
    git_args::positional(source)?;
    git_args::positional(target)?;
    let remote_ref = format!("refs/remotes/{remote}/{target}");
    let exists = rev_parse(exec, root, &remote_ref).await.is_some();
    let is_new = !exists;
    let mut args: Vec<String> = vec![
        "log".into(),
        "--format=%H%x00%s%x00%B%x00%an%x00%ae%x00%at%x01".into(),
        "-n".into(),
        "1000".into(),
        source.into(),
    ];
    if !is_new {
        args.push(format!("^{remote_ref}"));
    } else {
        args.push("--not".into());
        args.push(format!("--remotes={remote}"));
    }
    args.push("--".into());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = exec
        .run_with(
            Some(root),
            &arg_refs,
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let mut commits = Vec::new();
    for rec in out.stdout_utf8().split('\u{1}') {
        let rec = rec.strip_prefix('\n').unwrap_or(rec);
        if rec.is_empty() {
            continue;
        }
        let f: Vec<&str> = rec.split('\0').collect();
        if f.len() < 6 {
            continue;
        }
        commits.push(OutgoingCommit {
            hash: f[0].to_string(),
            subject: f[1].to_string(),
            body: f[2].trim().to_string(),
            author: f[3].to_string(),
            author_email: f[4].to_string(),
            date: f[5].trim().parse().unwrap_or(0),
        });
    }
    Ok((commits, is_new))
}

/// Resolves the push plan of one repository (`branch` defaults to the
/// current branch, `up_to` overrides the source with a commit —
/// "Push All up to Here").
pub async fn build_push_plan(
    exec: &GitExecutor,
    root: &Path,
    branch: Option<&str>,
    up_to: Option<&str>,
) -> Result<PushPlanInfo, CoreError> {
    for value in branch.into_iter().chain(up_to) {
        git_args::positional(value)?;
    }
    let refs = list_refs(exec, root, &Default::default()).await?;
    let branch = match branch.map(str::to_string) {
        Some(b) => Some(b),
        None => current_branch(exec, root).await,
    };
    let source = up_to
        .map(str::to_string)
        .or_else(|| branch.clone())
        .unwrap_or_else(|| "HEAD".to_string());
    let local = branch.as_ref().and_then(|b| {
        refs.iter()
            .find(|r| r.ref_type == RefType::Local && r.name == *b)
    });
    let upstream = local.and_then(|r| r.upstream.clone());
    let remotes: Vec<String> = {
        let mut seen: Vec<String> = Vec::new();
        for r in &refs {
            if let (RefType::Remote, Some(remote)) = (r.ref_type, &r.remote) {
                if !seen.contains(remote) {
                    seen.push(remote.clone());
                }
            }
        }
        seen
    };
    let up_remote = upstream.as_deref().and_then(|up| remote_of(&remotes, up));
    let remote = up_remote.clone().or_else(|| {
        default_remote(
            &refs
                .iter()
                .filter(|r| r.ref_type == RefType::Remote)
                .map(|r| rebased_types::Remote {
                    name: r.remote.clone().unwrap_or_default(),
                    fetch_url: String::new(),
                    push_url: String::new(),
                })
                .collect::<Vec<_>>(),
        )
    });
    let target = match (&upstream, &up_remote) {
        (Some(up), Some(up_remote)) => up[up_remote.len() + 1..].to_string(),
        _ => branch.clone().unwrap_or_else(|| "master".to_string()),
    };
    let mut remote_branches: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for r in &refs {
        if r.ref_type != RefType::Remote {
            continue;
        }
        if let Some(remote) = &r.remote {
            let short = r.name[remote.len() + 1..].to_string();
            remote_branches
                .entry(remote.clone())
                .or_default()
                .push(short);
        }
    }
    let (commits, is_new) = match &remote {
        Some(remote) => outgoing_commits(exec, root, &source, remote, &target).await?,
        None => (Vec::new(), false),
    };
    let ahead = count_commits(
        exec,
        root,
        &format!(
            "refs/remotes/{}/{target}..{source}",
            remote.clone().unwrap_or_default()
        ),
    )
    .await;
    let behind = count_commits(
        exec,
        root,
        &format!(
            "{source}..refs/remotes/{}/{target}",
            remote.clone().unwrap_or_default()
        ),
    )
    .await;
    let plan = PushPlan {
        root: root.to_string_lossy().into_owned(),
        remote: remote.clone().unwrap_or_default(),
        branch: branch.clone().unwrap_or_else(|| source.clone()),
        upstream: upstream.clone(),
        ahead,
        behind,
        // A non-fast-forward push requires force (or an update first).
        force: behind > 0,
    };
    Ok(PushPlanInfo {
        plan,
        source,
        remote: remote.unwrap_or_default(),
        target,
        remotes,
        remote_branches,
        is_new,
        has_upstream: upstream.is_some(),
        commits,
    })
}

// ------------------------------------------------------------------ fetch / pull

/// Which remote to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchRemote {
    All,
    One(String),
}

/// Result of a fetch (a fetch failure is data, not an error).
#[derive(Debug, Clone)]
pub struct FetchResult {
    pub ok: bool,
    pub output: String,
    pub error: Option<GitError>,
}

/// `git fetch` of one remote (or `--all`), optionally pruning.
pub async fn fetch(
    exec: &GitExecutor,
    root: &Path,
    remote: &FetchRemote,
    prune: bool,
    opts: &RunOptions,
) -> Result<FetchResult, CoreError> {
    let mut args: Vec<String> = vec!["fetch".into(), "--progress".into()];
    if prune {
        args.push("--prune".into());
    }
    match remote {
        FetchRemote::All => args.push("--all".into()),
        FetchRemote::One(name) => {
            git_args::remote(name)?;
            args.push("--".into());
            args.push(name.clone());
        }
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut run_opts = RunOptions::default();
    run_opts.env = opts.env.clone();
    run_opts.cancel = opts.cancel.clone();
    let r = exec
        .run_with(
            Some(root),
            &arg_refs,
            ExecOptions {
                allow_failure: true,
                ..ExecOptions::from(run_opts)
            },
        )
        .await?;
    let stderr = r.stderr.clone();
    let stdout = r.stdout_utf8();
    let message = stderr.trim().to_string();
    Ok(FetchResult {
        ok: r.exit_code == 0,
        output: stderr.clone(),
        error: if r.exit_code == 0 {
            None
        } else {
            Some(GitError {
                repo_root: Some(root.to_string_lossy().into_owned()),
                args: arg_refs.iter().map(|s| s.to_string()).collect(),
                exit_code: Some(r.exit_code),
                stdout,
                stderr,
                message,
            })
        },
    })
}

/// Options of a pull.
#[derive(Debug, Clone, Default)]
pub struct PullOptions {
    /// `--rebase` instead of a merge.
    pub rebase: bool,
    /// `--ff-only`.
    pub ff_only: bool,
    /// `--no-ff`.
    pub no_ff: bool,
    /// `--squash`.
    pub squash: bool,
    /// `--no-commit`.
    pub no_commit: bool,
    /// `--no-verify`.
    pub no_verify: bool,
    /// `--autostash`.
    pub autostash: bool,
}

fn pull_args(remote: &str, branch: &str, options: &PullOptions) -> Result<Vec<String>, CoreError> {
    git_args::remote(remote)?;
    git_args::positional(branch)?;
    let mut args: Vec<String> = vec!["pull".into(), "--progress".into(), "--no-edit".into()];
    if options.rebase {
        args.push("--rebase".into());
    } else {
        args.push("--no-rebase".into());
        if options.ff_only {
            args.push("--ff-only".into());
        }
        if options.no_ff {
            args.push("--no-ff".into());
        }
        if options.squash {
            args.push("--squash".into());
        }
        if options.no_commit {
            args.push("--no-commit".into());
        }
    }
    if options.no_verify {
        args.push("--no-verify".into());
    }
    if options.autostash {
        args.push("--autostash".into());
    }
    args.push("--".into());
    args.push(remote.to_string());
    args.push(branch.to_string());
    Ok(args)
}

/// Result of a pull: the conflict-aware outcome plus the "Project updated:
/// N files in M commits" numbers.
#[derive(Debug, Clone)]
pub struct PullResult {
    pub outcome: crate::ops::engine::OperationOutcome,
    pub before: Option<String>,
    pub after: Option<String>,
    pub commits: u32,
    pub files: u32,
}

/// `git pull` of `remote/branch` with merge or rebase.
pub async fn pull(
    exec: &GitExecutor,
    root: &Path,
    remote: &str,
    branch: &str,
    options: &PullOptions,
    opts: &RunOptions,
) -> Result<PullResult, CoreError> {
    run_pull(exec, root, pull_args(remote, branch, options)?, opts).await
}

/// The Pull dialog and explicit Push recovery authorize one checkout only.
/// Git fetches and integrates inside one pull: we cannot inspect the incoming
/// tree or intermediate replay trees here. Refuse before fetch/autostash if
/// untracked bytes are at risk. A dirty .gitignore may be reverted by
/// autostash, making an apparently visible local file silently replaceable.
pub async fn pull_reviewed(
    exec: &GitExecutor,
    root: &Path,
    remote: &str,
    branch: &str,
    options: &PullOptions,
    opts: &RunOptions,
) -> Result<PullResult, CoreError> {
    crate::ops::engine::ensure_no_untracked_files(exec, root).await?;
    let mut args = pull_args(remote, branch, options)?;
    if options.rebase {
        args.splice(0..0, ["-c".into(), "rebase.updateRefs=false".into()]);
    }
    run_pull(exec, root, args, opts).await
}

async fn run_pull(
    exec: &GitExecutor,
    root: &Path,
    args: Vec<String>,
    opts: &RunOptions,
) -> Result<PullResult, CoreError> {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let before = rev_parse(exec, root, "HEAD").await;
    let outcome = run_conflict_aware(exec, root, &arg_refs, opts).await?;
    let after = rev_parse(exec, root, "HEAD").await;
    let mut commits = 0;
    let mut files = 0;
    if outcome.is_success() && before.is_some() {
        let range = format!(
            "{}..{}",
            before.clone().unwrap(),
            after.clone().unwrap_or_default()
        );
        commits = count_commits(exec, root, &range).await;
        if commits > 0 {
            let diff = exec
                .run_with(
                    Some(root),
                    &[
                        "diff",
                        "--name-only",
                        before.as_deref().unwrap(),
                        after.as_deref().unwrap(),
                    ],
                    ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await;
            if let Ok(out) = diff {
                files = out.stdout_utf8().lines().filter(|l| !l.is_empty()).count() as u32;
            }
        }
    }
    Ok(PullResult {
        outcome,
        before,
        after,
        commits,
        files,
    })
}

// ------------------------------------------------------------------ remotes / clone / init

/// `git remote -v` rows.
pub async fn list_remotes(
    exec: &GitExecutor,
    root: &Path,
) -> Result<Vec<rebased_types::Remote>, CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &["remote", "-v"],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(crate::repo::parse_remotes(&out.stdout_utf8()))
}

/// `git remote add` + an immediate fetch of the new remote, like IntelliJ.
pub async fn add_remote(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    url: &str,
) -> Result<(), CoreError> {
    git_args::positional(name)?;
    git_args::remote(url)?;
    exec.run(Some(root), &["remote", "add", "--", name, url])
        .await?;
    let _ = fetch(
        exec,
        root,
        &FetchRemote::One(name.to_string()),
        false,
        &RunOptions::default(),
    )
    .await;
    Ok(())
}

/// Renames and/or re-urls a remote.
pub async fn edit_remote(
    exec: &GitExecutor,
    root: &Path,
    old_name: &str,
    new_name: &str,
    url: &str,
) -> Result<(), CoreError> {
    git_args::positional(old_name)?;
    git_args::positional(new_name)?;
    git_args::remote(url)?;
    if old_name != new_name {
        exec.run(Some(root), &["remote", "rename", "--", old_name, new_name])
            .await?;
    }
    exec.run(Some(root), &["remote", "set-url", "--", new_name, url])
        .await?;
    Ok(())
}

/// `git remote remove`.
pub async fn remove_remote(exec: &GitExecutor, root: &Path, name: &str) -> Result<(), CoreError> {
    git_args::positional(name)?;
    exec.run(Some(root), &["remote", "remove", "--", name])
        .await?;
    Ok(())
}

/// Clones `url` into `dir` (an empty fresh directory), optionally shallow.
pub async fn clone_repo(
    exec: &GitExecutor,
    url: &str,
    dir: &Path,
    depth: Option<u32>,
    opts: &RunOptions,
) -> Result<(), CoreError> {
    git_args::remote(url)?;
    let dir = dir.to_string_lossy();
    git_args::positional(&dir)?;
    let mut args: Vec<String> = vec!["clone".into(), "--progress".into()];
    if let Some(depth) = depth {
        args.push("--depth".into());
        args.push(depth.to_string());
    }
    args.extend(["--".into(), url.into(), dir.into_owned()]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut run_opts = RunOptions::default();
    run_opts.env = opts.env.clone();
    run_opts.cancel = opts.cancel.clone();
    exec.run_with(None, &arg_refs, ExecOptions::from(run_opts))
        .await?;
    Ok(())
}

/// `git init` in `dir`.
pub async fn init_repo(exec: &GitExecutor, dir: &Path) -> Result<(), CoreError> {
    exec.run(Some(dir), &["init"]).await?;
    Ok(())
}

/// `git fetch --unshallow`: turns a shallow clone into a complete one.
pub async fn unshallow(exec: &GitExecutor, root: &Path) -> Result<(), CoreError> {
    exec.run(Some(root), &["fetch", "--unshallow", "--progress"])
        .await?;
    Ok(())
}

// `ExecOptions::from(RunOptions)` keeps env / cancel of a plain run.
impl From<RunOptions> for ExecOptions {
    fn from(opts: RunOptions) -> ExecOptions {
        ExecOptions {
            env: opts.env,
            cancel: opts.cancel,
            ..ExecOptions::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::engine::OperationOutcome;
    use crate::ops::test_support::*;

    /// A bare remote, a pushing clone `a` (tracking origin/master) and a
    /// second clone `b` for remote-side changes.
    async fn remote_setup(tag: &str) -> (TempDir, TempDir, TempDir, GitExecutor) {
        let bare = TempDir::new(&format!("{tag}-bare"));
        let a = TempDir::new(&format!("{tag}-a"));
        let b = TempDir::new(&format!("{tag}-b"));
        let exec = test_executor();
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        crate::ops::test_support::init_repo(&exec, a.path()).await;
        commit_file(&exec, a.path(), "base", "base").await;
        exec.run(
            Some(a.path()),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "master"]).await;
        clone_repo(
            &exec,
            &bare.path().to_string_lossy(),
            b.path(),
            None,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        crate::ops::test_support::init_repo(&exec, b.path()).await;
        (bare, a, b, exec)
    }

    #[tokio::test]
    async fn push_runs_the_selected_roots_hook_unless_explicitly_disabled() {
        use std::os::unix::fs::PermissionsExt;

        let (bare_a, a, _clone_a, exec) = remote_setup("pre-push-a").await;
        let (bare_b, b, _clone_b, _) = remote_setup("pre-push-b").await;
        let mut before = Vec::new();
        for (repo, bare) in [(&a, &bare_a), (&b, &bare_b)] {
            sh(
                &exec,
                repo.path(),
                &["config", "core.hooksPath", ".git/hooks"],
            )
            .await;
            let hook = repo.path().join(".git/hooks/pre-push");
            std::fs::write(&hook, "#!/bin/sh\nprintf 'ran' >> .git/pre-push-witness\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
            before.push(sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await);
        }
        let a_status = sh(&exec, a.path(), &["status", "--porcelain=v1", "--branch"]).await;
        for (no_verify, name) in [(false, "checked"), (true, "unchecked")] {
            let prior = sh(&exec, bare_b.path(), &["rev-parse", "refs/heads/master"]).await;
            commit_file(&exec, b.path(), name, name).await;
            let expected = sh(&exec, b.path(), &["rev-parse", "HEAD"]).await;
            assert_ne!(expected, prior);
            let result = push(
                &exec,
                b.path(),
                &PushSpec {
                    remote: "origin".into(),
                    source: "master".into(),
                    target: "master".into(),
                    no_verify,
                    ..Default::default()
                },
                &RunOptions::default(),
            )
            .await
            .unwrap();
            assert!(result.is_ok(), "{:?}", result.output);
            assert_eq!(
                sh(&exec, bare_b.path(), &["rev-parse", "refs/heads/master"]).await,
                expected
            );
            assert_eq!(
                std::fs::read_to_string(b.path().join(".git/pre-push-witness")).unwrap(),
                "ran"
            );
            assert!(!a.path().join(".git/pre-push-witness").exists());
            assert_eq!(
                sh(&exec, bare_a.path(), &["rev-parse", "refs/heads/master"]).await,
                before[0]
            );
            assert_eq!(
                sh(&exec, a.path(), &["status", "--porcelain=v1", "--branch"]).await,
                a_status
            );
        }
    }

    #[tokio::test]
    async fn push_to_bare_remote_rejected_update_and_retry() {
        let (_bare, a, b, exec) = remote_setup("push").await;
        // b commits and pushes; a commits on the same branch.
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;

        // The push is rejected (non-fast-forward) and classified.
        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(out.status, PushStatus::Rejected);
        assert!(out.needs_update, "fetch first: {:?}", out.output);

        // Update by rebase succeeds and the retry pushes.
        let up = crate::ops::update::update_repository(
            &exec,
            a.path(),
            crate::ops::update::UpdateMethod::Rebase,
            None,
        )
        .await
        .unwrap();
        assert!(
            matches!(
                up.outcome,
                crate::ops::update::UpdateOutcome::Operation(OperationOutcome::Success { .. })
            ),
            "{:?}",
            up.outcome.output().to_string()
        );
        assert_eq!(up.commits, 1);
        assert_eq!(up.files, 1);
        let out2 = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out2.is_ok(), "{}", out2.output);
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["from a", "from b", "base"]
        );

        // A push to a not-yet-existing branch is marked as new (flag '*').
        let out3 = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "feature".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out3.is_ok(), "{}", out3.output);
        assert_eq!(out3.refs[0].flag, "*");

        // Success text mirrors IntelliJ.
        assert_eq!(
            push_success_message(
                &PushSpec {
                    remote: "origin".into(),
                    source: "master".into(),
                    target: "master".into(),
                    ..Default::default()
                },
                1,
                false,
                false
            ),
            "Pushed 1 commit to origin/master"
        );
        assert_eq!(
            push_success_message(
                &PushSpec {
                    remote: "origin".into(),
                    source: "master".into(),
                    target: "master".into(),
                    ..Default::default()
                },
                3,
                false,
                false
            ),
            "Pushed 3 commits to origin/master"
        );
    }

    #[tokio::test]
    async fn build_push_plan_lists_outgoing_commits_and_upstream() {
        let (_bare, a, _b, exec) = remote_setup("plan").await;
        commit_file(&exec, a.path(), "y", "from a").await;
        let plan = build_push_plan(&exec, a.path(), None, None).await.unwrap();
        assert_eq!(plan.remote, "origin");
        assert_eq!(plan.target, "master");
        assert!(plan.has_upstream);
        assert_eq!(plan.plan.ahead, 1);
        assert_eq!(plan.plan.behind, 0);
        assert!(!plan.plan.force);
        assert_eq!(plan.commits.len(), 1);
        assert_eq!(plan.commits[0].subject, "from a");
        // "Push up to here": the source is a hash and the target branch
        // still defaults to the current one.
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        let plan2 = build_push_plan(&exec, a.path(), None, Some(&head))
            .await
            .unwrap();
        assert_eq!(plan2.source, head);
        assert_eq!(plan2.target, "master");
    }

    #[tokio::test]
    async fn force_with_lease_push_and_fetch_all() {
        let (bare, a, b, exec) = remote_setup("force").await;
        // b rewrites and force-pushes; a's normal push is rejected, a
        // force-with-lease push succeeds only after fetching.
        sh(
            &exec,
            b.path(),
            &["commit", "-q", "--amend", "-m", "amended base"],
        )
        .await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        let remote_tip = sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;
        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                force: Some(PushForce::Lease),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(out.status, PushStatus::Rejected, "{}", out.output);
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await,
            remote_tip
        );
        // A fetch refreshes the lease; the force push then goes through.
        fetch(
            &exec,
            a.path(),
            &FetchRemote::One("origin".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        let out2 = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                force: Some(PushForce::Lease),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out2.is_ok(), "{}", out2.output);
        assert!(out2.refs.iter().any(|r| r.flag == "+"), "forced update");
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await,
            sh(&exec, a.path(), &["rev-parse", "HEAD"]).await
        );
    }

    #[tokio::test]
    async fn push_full_commit_id_does_not_push_later_branch_commits() {
        let (bare, a, _b, exec) = remote_setup("pinned-commit").await;
        commit_file(&exec, a.path(), "first", "selected").await;
        let selected = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        commit_file(&exec, a.path(), "later", "later").await;
        let result = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: selected.clone(),
                target: "master".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(result.is_ok(), "{}", result.output);
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await,
            selected
        );
    }

    #[tokio::test]
    async fn remotes_crud_pull_and_unshallow_flag() {
        let (bare, a, b, exec) = remote_setup("remotes").await;
        // add_remote fetches right away: the new remote's branches appear.
        add_remote(&exec, b.path(), "upstream", &a.path().to_string_lossy())
            .await
            .unwrap();
        let remotes = list_remotes(&exec, b.path()).await.unwrap();
        assert!(remotes.iter().any(|r| r.name == "upstream"));
        assert!(
            sh(&exec, b.path(), &["branch", "-r"])
                .await
                .contains("upstream/master"),
            "fetch after add"
        );
        edit_remote(
            &exec,
            b.path(),
            "upstream",
            "upstream",
            &bare.path().to_string_lossy(),
        )
        .await
        .unwrap();
        assert_eq!(list_remotes(&exec, b.path()).await.unwrap().len(), 2);
        remove_remote(&exec, b.path(), "upstream").await.unwrap();
        assert_eq!(list_remotes(&exec, b.path()).await.unwrap().len(), 1);

        // Pull with merge brings the remote commit in.
        commit_file(&exec, a.path(), "y", "from a").await;
        sh(&exec, a.path(), &["push", "-q"]).await;
        let pull_result = pull(
            &exec,
            b.path(),
            "origin",
            "master",
            &PullOptions::default(),
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(
            pull_result.outcome.is_success(),
            "{}",
            pull_result.outcome.output()
        );
        assert!(pull_result.commits >= 1);
        assert!(pull_result.files >= 1);

        // A shallow clone is completed by unshallow.
        commit_file(&exec, a.path(), "y2", "from a 2").await;
        sh(&exec, a.path(), &["push", "-q"]).await;
        let shallow = TempDir::new("shallow");
        let bare_url = format!("file://{}", bare.path().to_string_lossy());
        clone_repo(
            &exec,
            &bare_url,
            shallow.path(),
            Some(1),
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(sh(
            &exec,
            shallow.path(),
            &["rev-parse", "--is-shallow-repository"]
        )
        .await
        .contains("true"));
        unshallow(&exec, shallow.path()).await.unwrap();
        assert!(sh(
            &exec,
            shallow.path(),
            &["rev-parse", "--is-shallow-repository"]
        )
        .await
        .contains("false"));
    }

    #[test]
    fn parses_push_porcelain_lines() {
        let refs = parse_push_porcelain(
            "To /tmp/x\n!\trefs/heads/master:refs/heads/master\t[rejected] (fetch first)\nDone\n",
        );
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].flag, "!");
        assert_eq!(refs[0].from, "refs/heads/master");
        assert_eq!(refs[0].to, "refs/heads/master");
        assert_eq!(refs[0].summary, "[rejected] (fetch first)");
    }

    #[tokio::test]
    async fn pull_ff_only_refuses_a_diverged_branch_and_changes_nothing() {
        let (_bare, a, b, exec) = remote_setup("ffonly").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;
        let head = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;

        let r = pull(
            &exec,
            a.path(),
            "origin",
            "master",
            &PullOptions {
                ff_only: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!r.outcome.is_success(), "{}", r.outcome.output());
        assert_eq!(r.commits, 0);
        assert_eq!(r.files, 0);
        // The branch is untouched and no merge was started.
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, head);
        assert_eq!(subjects(&exec, a.path()).await, vec!["from a", "base"]);
        assert!(!sh(&exec, a.path(), &["status", "--porcelain"])
            .await
            .contains("UU"));
    }

    #[tokio::test]
    async fn pull_rebase_replays_the_local_commits() {
        let (_bare, a, b, exec) = remote_setup("pull-rebase").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;

        let r = pull(
            &exec,
            a.path(),
            "origin",
            "master",
            &PullOptions {
                rebase: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(r.outcome.is_success(), "{}", r.outcome.output());
        // Incoming: the fetched commit plus the replayed local one; the
        // replayed commit itself changed no file relative to the new base.
        assert_eq!(r.commits, 2);
        assert_eq!(r.files, 1);
        // Linear history: the local commit sits on top of the remote one.
        assert_eq!(
            subjects(&exec, a.path()).await,
            vec!["from a", "from b", "base"]
        );
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-list", "--merges", "--count", "HEAD"]
            )
            .await,
            "0"
        );
    }

    #[tokio::test]
    async fn pull_reports_the_conflicted_files() {
        let (_bare, a, b, exec) = remote_setup("pull-conflict").await;
        std::fs::write(b.path().join("base.txt"), "remote\n").unwrap();
        sh(&exec, b.path(), &["commit", "-qam", "remote change"]).await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        std::fs::write(a.path().join("base.txt"), "local\n").unwrap();
        sh(&exec, a.path(), &["commit", "-qam", "local change"]).await;

        let r = pull(
            &exec,
            a.path(),
            "origin",
            "master",
            &PullOptions::default(),
            &RunOptions::default(),
        )
        .await
        .unwrap();
        match &r.outcome {
            OperationOutcome::Conflicts { files, .. } => {
                assert_eq!(files, &vec!["base.txt".to_string()])
            }
            other => panic!("expected Conflicts, got {other:?}"),
        }
        assert_eq!(r.commits, 0);
        assert!(sh(&exec, a.path(), &["status", "--porcelain"])
            .await
            .contains("UU base.txt"));
    }

    #[tokio::test]
    async fn push_with_set_upstream_configures_the_tracking_branch() {
        let (_bare, a, _b, exec) = remote_setup("upstream-push").await;
        sh(&exec, a.path(), &["checkout", "-qb", "topic"]).await;
        commit_file(&exec, a.path(), "t", "topic work").await;
        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "topic".into(),
                target: "topic".into(),
                set_upstream: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out.is_ok(), "{}", out.output);
        assert_eq!(out.refs[0].flag, "*", "a new remote branch");
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-parse", "--abbrev-ref", "topic@{upstream}"]
            )
            .await,
            "origin/topic"
        );
    }

    #[tokio::test]
    async fn push_force_overwrites_the_remote_history() {
        let (bare, a, b, exec) = remote_setup("plain-force").await;
        sh(
            &exec,
            b.path(),
            &["commit", "-q", "--amend", "-m", "rewritten"],
        )
        .await;
        sh(&exec, b.path(), &["push", "-q", "--force"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;

        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                force: Some(PushForce::Force),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out.is_ok(), "{}", out.output);
        assert!(out.refs.iter().any(|r| r.flag == "+"), "forced update flag");
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "master"]).await,
            sh(&exec, a.path(), &["rev-parse", "master"]).await
        );
        assert_eq!(subjects(&exec, bare.path()).await, vec!["from a", "base"]);
    }

    #[tokio::test]
    async fn fetch_of_a_missing_remote_is_reported_as_data() {
        let (_bare, a, _b, exec) = remote_setup("fetch-missing").await;
        let r = fetch(
            &exec,
            a.path(),
            &FetchRemote::One("no-such-remote".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(!r.ok);
        assert!(r.error.is_some(), "structured error carried");
        assert!(r.output.contains("no-such-remote"), "{}", r.output);
        // A successful fetch keeps `error` empty.
        let ok = fetch(
            &exec,
            a.path(),
            &FetchRemote::One("origin".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(ok.ok);
        assert!(ok.error.is_none());
    }

    #[tokio::test]
    async fn fetch_prune_drops_the_deleted_remote_branch() {
        let (bare, a, _b, exec) = remote_setup("prune").await;
        sh(&exec, a.path(), &["checkout", "-qb", "feature"]).await;
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "feature"]).await;
        sh(&exec, a.path(), &["checkout", "-q", "master"]).await;
        assert!(
            sh(&exec, a.path(), &["branch", "-r"])
                .await
                .contains("origin/feature"),
            "remote branch fetched"
        );
        sh(&exec, bare.path(), &["branch", "-D", "feature"]).await;
        // A plain fetch keeps the stale remote-tracking ref, --prune drops it
        // (pinned locally: the machine's global config may enable
        // fetch.prune, which would make the two fetches equivalent).
        sh(&exec, a.path(), &["config", "fetch.prune", "false"]).await;
        fetch(
            &exec,
            a.path(),
            &FetchRemote::One("origin".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(sh(&exec, a.path(), &["branch", "-r"])
            .await
            .contains("origin/feature"));
        let pruned = fetch(
            &exec,
            a.path(),
            &FetchRemote::One("origin".into()),
            true,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(pruned.ok, "{}", pruned.output);
        assert!(!sh(&exec, a.path(), &["branch", "-r"])
            .await
            .contains("origin/feature"));
    }

    #[tokio::test]
    async fn push_plan_marks_a_branch_without_a_remote_counterpart() {
        let (_bare, a, _b, exec) = remote_setup("new-branch-plan").await;
        sh(&exec, a.path(), &["checkout", "-qb", "topic"]).await;
        commit_file(&exec, a.path(), "t", "topic work").await;
        let plan = build_push_plan(&exec, a.path(), None, None).await.unwrap();
        assert_eq!(plan.plan.branch, "topic");
        assert_eq!(plan.remote, "origin");
        assert_eq!(plan.target, "topic");
        assert!(plan.is_new, "the remote branch does not exist yet");
        assert!(!plan.has_upstream);
        assert!(!plan.plan.force, "a new branch never needs a force push");
        assert_eq!(plan.plan.ahead, 0);
        assert_eq!(plan.commits.len(), 1);
        assert_eq!(plan.commits[0].subject, "topic work");
        assert_eq!(plan.remotes, vec!["origin".to_string()]);
        assert_eq!(
            plan.remote_branches.get("origin"),
            Some(&vec!["master".to_string()])
        );
    }

    #[tokio::test]
    async fn push_up_to_a_commit_pushes_only_the_prefix_of_the_branch() {
        let (bare, a, _b, exec) = remote_setup("up-to").await;
        commit_file(&exec, a.path(), "one", "one").await;
        commit_file(&exec, a.path(), "two", "two").await;
        let up_to = sh(&exec, a.path(), &["rev-parse", "HEAD~1"]).await;

        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: up_to.clone(),
                target: "master".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out.is_ok(), "{}", out.output);
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "master"]).await,
            up_to
        );
        // The local branch still has the commit that was not pushed.
        assert_eq!(subjects(&exec, a.path()).await, vec!["two", "one", "base"]);
    }

    #[tokio::test]
    async fn push_all_tags_sends_the_tags() {
        let (bare, a, _b, exec) = remote_setup("tags").await;
        sh(&exec, a.path(), &["tag", "-a", "v1", "-m", "release"]).await;
        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                tags: Some(PushTags::All),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(out.is_ok(), "{}", out.output);
        assert_eq!(sh(&exec, bare.path(), &["tag", "--list"]).await, "v1");
    }

    #[tokio::test]
    async fn init_repo_creates_an_empty_repository_without_remotes() {
        let dir = TempDir::new("init");
        let exec = test_executor();
        crate::ops::remote::init_repo(&exec, dir.path())
            .await
            .unwrap();
        assert!(dir.path().join(".git").is_dir());
        assert!(list_remotes(&exec, dir.path()).await.unwrap().is_empty());
        assert_eq!(
            sh(&exec, dir.path(), &["rev-parse", "--is-inside-work-tree"]).await,
            "true"
        );
    }

    #[test]
    fn pull_args_support_merge_flags_and_exclude_them_with_rebase() {
        assert_eq!(
            pull_args(
                "origin",
                "main",
                &PullOptions {
                    rebase: false,
                    ff_only: true,
                    no_ff: true,
                    squash: true,
                    no_commit: true,
                    no_verify: true,
                    autostash: true,
                },
            )
            .unwrap(),
            vec![
                "pull",
                "--progress",
                "--no-edit",
                "--no-rebase",
                "--ff-only",
                "--no-ff",
                "--squash",
                "--no-commit",
                "--no-verify",
                "--autostash",
                "--",
                "origin",
                "main",
            ]
        );

        assert_eq!(
            pull_args(
                "origin",
                "main",
                &PullOptions {
                    rebase: true,
                    ff_only: true,
                    no_ff: true,
                    squash: true,
                    no_commit: true,
                    no_verify: true,
                    autostash: true,
                },
            )
            .unwrap(),
            vec![
                "pull",
                "--progress",
                "--no-edit",
                "--rebase",
                "--no-verify",
                "--autostash",
                "--",
                "origin",
                "main",
            ]
        );
    }

    #[tokio::test]
    async fn pull_no_ff_creates_a_merge_commit_on_fast_forward() {
        let (_bare, a, b, exec) = remote_setup("pull-noff").await;
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;

        let r = pull(
            &exec,
            a.path(),
            "origin",
            "master",
            &PullOptions {
                no_ff: true,
                no_verify: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        assert!(r.outcome.is_success(), "{}", r.outcome.output());
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-list", "--merges", "--count", "HEAD"]
            )
            .await,
            "1"
        );
    }

    #[tokio::test]
    async fn push_rejected_preserves_local_state_and_existing_stash() {
        let (bare, a, b, exec) = remote_setup("push-reject-preserve").await;
        commit_file(&exec, b.path(), "remote.txt", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        let remote_head_before = sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await;

        commit_file(&exec, a.path(), "local.txt", "from a").await;

        // Pre-existing user stash must remain untouched on a rejected push.
        std::fs::write(a.path().join("user-stash.txt"), b"stashed by user\n").unwrap();
        sh(&exec, a.path(), &["add", "user-stash.txt"]).await;
        sh(&exec, a.path(), &["stash", "push", "-m", "user stash"]).await;
        let user_stash_before = sh(&exec, a.path(), &["rev-parse", "refs/stash"]).await;

        // Partial staging (staged != worktree) + untracked file.
        std::fs::write(a.path().join("partial.txt"), b"staged-bytes\n").unwrap();
        sh(&exec, a.path(), &["add", "partial.txt"]).await;
        std::fs::write(a.path().join("partial.txt"), b"worktree-bytes\n").unwrap();
        std::fs::write(a.path().join("untracked.txt"), b"untracked-bytes\n").unwrap();

        let head_before = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        let stage_before = exec
            .run(Some(a.path()), &["ls-files", "--stage", "-z"])
            .await
            .unwrap()
            .stdout;

        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(out.status, PushStatus::Rejected);
        assert!(
            out.needs_update,
            "expected fetch-first rejection: {:?}",
            out.output
        );
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "HEAD"]).await,
            head_before
        );
        assert_eq!(
            exec.run(Some(a.path()), &["ls-files", "--stage", "-z"])
                .await
                .unwrap()
                .stdout,
            stage_before
        );
        assert_eq!(
            std::fs::read(a.path().join("partial.txt")).unwrap(),
            b"worktree-bytes\n"
        );
        assert_eq!(
            exec.run(Some(a.path()), &["show", ":partial.txt"])
                .await
                .unwrap()
                .stdout,
            b"staged-bytes\n"
        );
        assert_eq!(
            std::fs::read(a.path().join("untracked.txt")).unwrap(),
            b"untracked-bytes\n"
        );
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "refs/stash"]).await,
            user_stash_before
        );
        assert_eq!(
            sh(&exec, bare.path(), &["rev-parse", "refs/heads/master"]).await,
            remote_head_before
        );
    }

    #[tokio::test]
    async fn push_preserves_explicit_tag_refspecs() {
        let (bare, a, exec) = (
            TempDir::new("push-tag-bare"),
            TempDir::new("push-tag-a"),
            test_executor(),
        );
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        crate::ops::test_support::init_repo(&exec, a.path()).await;
        commit_file(&exec, a.path(), "a.txt", "a").await;
        sh(
            &exec,
            a.path(),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await;
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "master"]).await;
        sh(&exec, a.path(), &["tag", "v1.0.0"]).await;

        let out = push(
            &exec,
            a.path(),
            &PushSpec {
                remote: "origin".into(),
                source: "refs/tags/v1.0.0".into(),
                target: "refs/tags/v1.0.0".into(),
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();

        assert!(out.is_ok(), "tag push failed: {:?}", out.output);
        let local_tag = sh(&exec, a.path(), &["rev-parse", "refs/tags/v1.0.0"]).await;
        let remote_tag = sh(&exec, bare.path(), &["rev-parse", "refs/tags/v1.0.0"]).await;
        assert_eq!(remote_tag, local_tag);
    }
}
