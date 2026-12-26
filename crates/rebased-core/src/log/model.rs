//! Loaded log model of one tab — port of `features/log/model.ts`
//! (Wave 2, P1-C): single-repo and multi-repo merged paging (commits merged
//! by commit date), incremental [`GraphLayout`], Collapse Linear Branches,
//! generation counters, `inCurrentBranch` (HEAD reachability) and the
//! `authors` / `myBranches` / `nonCherryPicked` queries of `logTab.ts`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use rebased_types::git::{Commit, RefType};
use rebased_types::{LogFilters, LogMe, LogOptions, RepoHead};

use crate::env::ShellEnv;
use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::graph::{visualize_row, GraphLayout, Segment, LONG_EDGE_SIZE};
use crate::log::filters::{
    empty_filters, filters_for_repo, is_hash, is_structure_broken, log_args,
};
use crate::log::stream::{ConsoleSink, LogStream};
use crate::repo::Repository;

/// Rows loaded per `ensure` step, like the reference.
pub const PAGE: usize = 500;

/// One visible row: the commit, its raw graph row and HEAD reachability.
#[derive(Debug, Clone)]
pub struct LogRow {
    pub commit: Commit,
    pub graph: rebased_types::GraphRow,
    /// Reachable from HEAD of its repository (current branch highlight).
    pub in_head: bool,
}

/// How the graph edges are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphMode {
    /// Regular graph.
    Full,
    /// File history with `--follow` / `-L`: each commit links to the next.
    Linear,
    /// Text / user / date filters hide commits: no edges.
    None,
}

/// Merges the logs of several repositories by commit date, like IntelliJ's
/// multi-root log. Each stream is paged in 200-commit chunks; the merge is
/// stable (ties keep the earlier repository's commit first).
pub struct MergedStream {
    streams: Vec<LogStream>,
    buffers: Vec<VecDeque<Commit>>,
    finished: Vec<bool>,
}

impl MergedStream {
    pub fn new(streams: Vec<LogStream>) -> Self {
        let n = streams.len();
        MergedStream {
            streams,
            buffers: vec![VecDeque::new(); n],
            finished: vec![false; n],
        }
    }

    async fn fill(&mut self, i: usize) -> Result<(), CoreError> {
        if self.finished[i] || !self.buffers[i].is_empty() {
            return Ok(());
        }
        let (commits, done) = self.streams[i].next(200).await?;
        self.buffers[i].extend(commits);
        if done {
            self.finished[i] = true;
        }
        Ok(())
    }

    pub async fn next(&mut self, n: usize) -> Result<(Vec<Commit>, bool), CoreError> {
        let mut out: Vec<Commit> = Vec::new();
        while out.len() < n {
            for i in 0..self.streams.len() {
                self.fill(i).await?;
            }
            let mut best: Option<usize> = None;
            for i in 0..self.buffers.len() {
                let Some(c) = self.buffers[i].front() else {
                    continue;
                };
                let better = match best {
                    None => true,
                    Some(b) => c.commit_date > self.buffers[b][0].commit_date,
                };
                if better {
                    best = Some(i);
                }
            }
            let Some(b) = best else { break };
            // `VecDeque::pop_front` is O(1) (the previous `Vec::remove(0)`
            // shifted the whole buffer on every commit).
            if let Some(c) = self.buffers[b].pop_front() {
                out.push(c);
            }
        }
        let done = self
            .buffers
            .iter()
            .zip(&self.finished)
            .all(|(b, &f)| b.is_empty() && f);
        Ok((out, done))
    }

    pub fn dispose(&mut self) {
        for s in &mut self.streams {
            s.dispose();
        }
    }
}

enum CommitSource {
    Single(Box<LogStream>),
    Merged(MergedStream),
}

impl CommitSource {
    async fn next(&mut self, n: usize) -> Result<(Vec<Commit>, bool), CoreError> {
        match self {
            CommitSource::Single(s) => s.next(n).await,
            CommitSource::Merged(m) => m.next(n).await,
        }
    }

    fn dispose(&mut self) {
        match self {
            CommitSource::Single(s) => s.dispose(),
            CommitSource::Merged(m) => m.dispose(),
        }
    }
}

/// Loaded part of the log for one tab: commits in display order plus their
/// graph rows. Loads lazily from [`LogStream`]s as the table scrolls; with
/// several repositories the logs are merged.
pub struct LogModel {
    exec: GitExecutor,
    repos: Vec<Arc<Repository>>,
    /// Login-shell env for the streaming log process (`GitExecutor` injects
    /// the same env for its own invocations).
    shell_env: ShellEnv,
    /// Startup command reporting of the streaming process (Git console).
    console: Option<ConsoleSink>,
    rows: Vec<LogRow>,
    done: bool,
    error: Option<String>,
    stream: Option<CommitSource>,
    layout: GraphLayout,
    /// Row index per hash; -1 pending linear / -2 hidden by Collapse Linear.
    index: HashMap<String, i64>,
    generation_value: u32,
    graph_mode: GraphMode,
    pending_linear: Option<Commit>,
    head_reach: HashSet<String>,
    heads: HashSet<String>,
    collapse_linear: bool,
    child_count: HashMap<String, u32>,
    only_child: HashMap<String, String>,
    linear: HashSet<String>,
    hidden_count: u32,
}

impl LogModel {
    pub fn new(
        exec: GitExecutor,
        repos: Vec<Arc<Repository>>,
        shell_env: ShellEnv,
        console: Option<ConsoleSink>,
    ) -> LogModel {
        LogModel {
            exec,
            repos,
            shell_env,
            console,
            rows: Vec::new(),
            done: false,
            error: None,
            stream: None,
            layout: GraphLayout::new(None),
            index: HashMap::new(),
            generation_value: 0,
            graph_mode: GraphMode::Full,
            pending_linear: None,
            head_reach: HashSet::new(),
            heads: HashSet::new(),
            collapse_linear: false,
            child_count: HashMap::new(),
            only_child: HashMap::new(),
            linear: HashSet::new(),
            hidden_count: 0,
        }
    }

    // ---- Accessors -----------------------------------------------------------

    /// Bumped by every reset; rows sent to the webview carry it so stale
    /// rows are dropped.
    pub fn generation(&self) -> u32 {
        self.generation_value
    }

    pub fn rows(&self) -> &[LogRow] {
        &self.rows
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn hidden_count(&self) -> u32 {
        self.hidden_count
    }

    pub fn segments(&self) -> &[Segment] {
        self.layout.segments()
    }

    pub fn repositories(&self) -> &[Arc<Repository>] {
        &self.repos
    }

    pub fn set_repositories(&mut self, repos: Vec<Arc<Repository>>) {
        self.repos = repos;
    }

    pub fn index_of(&self, hash: &str) -> i64 {
        match self.index.get(hash) {
            Some(&i) if i >= 0 => i,
            _ => -1,
        }
    }

    /// True when the commit was loaded but hidden by Collapse Linear
    /// Branches (also for abbreviated hashes).
    pub fn is_hidden(&self, hash: &str) -> bool {
        for (h, &i) in &self.index {
            if i == -2 && (h == hash || (hash.len() < 40 && h.starts_with(hash))) {
                return true;
            }
        }
        false
    }

    /// Repository root of a loaded commit.
    pub fn root_of(&self, hash: &str) -> Option<String> {
        let i = self.index_of(hash);
        if i < 0 {
            return None;
        }
        self.rows.get(i as usize).map(|r| r.commit.root.clone())
    }

    /// Visualized graph row for row `i`, with long edges folded per
    /// `show_long_edges`.
    pub fn visualize(&self, i: usize, show_long_edges: bool) -> rebased_types::GraphRow {
        visualize_row(
            &self.rows[i].graph,
            i as i64,
            self.segments(),
            show_long_edges,
        )
    }

    /// Rows are loaded ahead by this margin so the length of edges near the
    /// requested window is known (long edges are cut).
    pub fn load_ahead(&self, start: usize, count: usize, show_long_edges: bool) -> usize {
        start
            + count
            + if show_long_edges {
                1000
            } else {
                LONG_EDGE_SIZE as usize
            }
            + 3
    }

    // ---- Loading ---------------------------------------------------------------

    /// Restarts loading with new filters. Resolves after the first page is
    /// loaded. `me` supplies the authors replacing the `me` user filter.
    pub async fn reset(
        &mut self,
        filters: &LogFilters,
        options: &LogOptions,
        me: Option<&[String]>,
    ) -> Result<(), CoreError> {
        if let Some(s) = self.stream.as_mut() {
            s.dispose();
        }
        self.stream = None;
        self.generation_value += 1;
        self.rows.clear();
        self.index.clear();
        self.done = false;
        self.error = None;
        self.layout = GraphLayout::new(None);
        self.pending_linear = None;
        self.child_count.clear();
        self.only_child.clear();
        self.linear.clear();
        self.hidden_count = 0;
        self.head_reach = self
            .repos
            .iter()
            .filter_map(|r| r.info().head_hash)
            .collect();
        self.heads = self.head_reach.clone();
        self.graph_mode = if filters.follow == Some(true) || filters.lines.is_some() {
            GraphMode::Linear
        } else if is_structure_broken(filters) {
            GraphMode::None
        } else {
            GraphMode::Full
        };
        self.collapse_linear =
            options.collapse_linear == Some(true) && self.graph_mode == GraphMode::Full;

        // The `me` user filter expands to the configured authors.
        let mut resolved = filters.clone();
        resolved.users = Vec::new();
        for u in &filters.users {
            if u == "me" {
                if let Some(authors) = me {
                    resolved.users.extend(authors.iter().cloned());
                }
            } else {
                resolved.users.push(u.clone());
            }
        }

        let primary = self
            .repos
            .first()
            .map(|r| r.root().to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut sources: Vec<LogStream> = Vec::new();
        let mut hash_hit: Option<Commit> = None;
        // The executor is the single source of truth for the git executable:
        // read it right before spawning, so a runtime `set_git_path` is picked
        // up without recreating the model (no cached copy to go stale).
        let git_path = self.exec.git_path();
        for repo in &self.repos {
            let info = repo.info();
            if info.empty {
                continue;
            }
            let root_str = repo.root().to_string_lossy().into_owned();
            let f = if self.repos.len() > 1 {
                match filters_for_repo(&resolved, &root_str, &repo.refs(), &primary) {
                    Some(f) => f,
                    None => continue,
                }
            } else {
                resolved.clone()
            };
            // A hash in the text filter shows that commit (IntelliJ:
            // "Text or hash").
            if hash_hit.is_none() && !f.text.is_empty() {
                let text = f.text.trim();
                if is_hash(text) {
                    let spec = format!("{text}^{{commit}}");
                    let out = self
                        .exec
                        .run_with(
                            Some(repo.root()),
                            &["rev-parse", "-q", "--verify", &spec],
                            ExecOptions {
                                quiet: true,
                                allow_failure: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                    if out.exit_code == 0 {
                        let hash = out.stdout_utf8().trim().to_string();
                        let args = vec!["-1".to_string(), hash, "--".to_string()];
                        let mut s = LogStream::new(
                            &git_path,
                            &self.shell_env,
                            repo.root(),
                            &args,
                            self.console.clone(),
                        )?;
                        let (commits, _) = s.next(1).await?;
                        hash_hit = commits.into_iter().next();
                        s.dispose();
                    }
                }
            }
            sources.push(LogStream::new(
                &git_path,
                &self.shell_env,
                repo.root(),
                &log_args(&f, options)?,
                self.console.clone(),
            )?);
        }
        if sources.is_empty() {
            self.done = true;
            if let Some(hit) = hash_hit {
                self.append(&[hit]);
            }
            return Ok(());
        }
        self.stream = Some(if sources.len() == 1 {
            CommitSource::Single(Box::new(sources.pop().expect("len checked")))
        } else {
            CommitSource::Merged(MergedStream::new(sources))
        });
        if let Some(hit) = hash_hit {
            self.append(&[hit]);
        }
        self.ensure(PAGE).await;
        Ok(())
    }

    /// Makes sure at least `count` rows are loaded (or the log ended).
    /// Errors of the underlying `git log` are recorded in
    /// [`LogModel::error`], like the reference.
    pub async fn ensure(&mut self, count: usize) {
        while self.rows.len() < count && !self.done {
            let gen = self.generation_value;
            let want = PAGE.max(count - self.rows.len());
            let result = match self.stream.as_mut() {
                Some(stream) => stream.next(want).await,
                None => break,
            };
            if gen != self.generation_value {
                return;
            }
            match result {
                Ok((commits, done)) => {
                    self.append(&commits);
                    if done {
                        self.done = true;
                        self.flush_linear();
                    }
                }
                Err(e) => {
                    self.error = Some(e.to_string());
                    self.done = true;
                }
            }
        }
    }

    fn append(&mut self, commits: &[Commit]) {
        for (k, c) in commits.iter().enumerate() {
            if self.index.contains_key(&c.hash) {
                continue;
            }
            if self.graph_mode == GraphMode::Linear {
                // Each commit links to the next one in the list: layout is
                // done one commit late.
                if let Some(pending) = self.pending_linear.take() {
                    self.push(pending, vec![c.hash.clone()]);
                }
                self.pending_linear = Some(c.clone());
                self.index.insert(c.hash.clone(), -1);
                continue;
            }
            if self.collapse_linear && self.should_hide(c, commits, k) {
                self.hide(c);
                continue;
            }
            let parents = if self.graph_mode == GraphMode::None {
                Vec::new()
            } else {
                c.parents.clone()
            };
            self.push(c.clone(), parents);
        }
    }

    fn is_linear(&self, c: &Commit, children: u32) -> bool {
        c.parents.len() == 1 && children == 1 && c.refs.is_empty() && !self.heads.contains(&c.hash)
    }

    /// Collapse Linear Branches: a commit is hidden when it, its only child
    /// and its parent all lie on a linear fragment (one parent, one child,
    /// no references). The first and the last commit of the fragment stay
    /// visible and are joined by a dotted edge. Children always come before
    /// parents in the log, so the number of children is known; the parent
    /// is looked up in the current page.
    fn should_hide(&self, c: &Commit, page: &[Commit], k: usize) -> bool {
        let children = self.child_count.get(&c.hash).copied().unwrap_or(0);
        let linear = self.is_linear(c, children);
        if !linear {
            return false;
        }
        // Note: the caller inserts into `linear` (borrow split).
        let Some(child) = self.only_child.get(&c.hash) else {
            return false;
        };
        if !self.linear.contains(child) {
            return false;
        }
        let p = &c.parents[0];
        let mut parent_children = self.child_count.get(p).copied().unwrap_or(0) + 1;
        for x in &page[k + 1..] {
            if x.hash == *p {
                return self.is_linear(x, parent_children);
            }
            if x.parents.iter().any(|pp| pp == p) {
                parent_children += 1;
            }
        }
        false
    }

    fn count_children(&mut self, c: &Commit) {
        for p in c.parents.clone() {
            *self.child_count.entry(p.clone()).or_insert(0) += 1;
            self.only_child.insert(p, c.hash.clone());
        }
        // inCurrentBranch: reachability flows from HEAD down the parents.
        if self.head_reach.contains(&c.hash) {
            for p in c.parents.clone() {
                self.head_reach.insert(p);
            }
        }
    }

    fn hide(&mut self, c: &Commit) {
        self.index.insert(c.hash.clone(), -2);
        self.hidden_count += 1;
        self.linear.insert(c.hash.clone());
        self.count_children(c);
        let parent = c.parents.first().cloned().unwrap_or_default();
        self.layout.collapse(&c.hash, &parent);
    }

    fn flush_linear(&mut self) {
        if let Some(pending) = self.pending_linear.take() {
            self.push(pending, Vec::new());
        }
    }

    fn push(&mut self, c: Commit, parents: Vec<String>) {
        self.index.insert(c.hash.clone(), self.rows.len() as i64);
        let in_head = self.head_reach.contains(&c.hash);
        if self.collapse_linear
            && !self.linear.contains(&c.hash)
            && self.is_linear(&c, self.child_count.get(&c.hash).copied().unwrap_or(0))
        {
            self.linear.insert(c.hash.clone());
        }
        self.count_children(&c);
        let parent_refs: Vec<&str> = parents.iter().map(String::as_str).collect();
        let graph = self.layout.add(&c.hash, &parent_refs);
        self.rows.push(LogRow {
            commit: c,
            graph,
            in_head,
        });
    }

    /// Finds a commit by full or abbreviated hash among loaded rows,
    /// loading more pages if needed.
    pub async fn find(&mut self, hash: &str, max_rows: usize) -> i64 {
        let matches = |this: &Self| -> i64 {
            let exact = this.index_of(hash);
            if exact >= 0 {
                return exact;
            }
            if hash.len() < 40 {
                return this
                    .rows
                    .iter()
                    .position(|r| r.commit.hash.starts_with(hash))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
            }
            -1
        };
        let mut i = matches(self);
        while i < 0 && !self.done && self.rows.len() < max_rows {
            self.ensure(self.rows.len() + PAGE * 4).await;
            i = matches(self);
        }
        i
    }

    pub fn dispose(&mut self) {
        self.generation_value += 1;
        if let Some(s) = self.stream.as_mut() {
            s.dispose();
        }
        self.stream = None;
    }

    // ---- LogTab queries ------------------------------------------------------

    /// `authors`: distinct commit authors of all tab repositories
    /// (`git shortlog -sne --all --no-merges -n`), newest first, cap 300.
    pub async fn authors(&self) -> Result<Vec<String>, CoreError> {
        let mut seen: Vec<String> = Vec::new();
        for repo in &self.repos {
            let out = self
                .exec
                .run_with(
                    Some(repo.root()),
                    &["shortlog", "-sne", "--all", "--no-merges", "-n"],
                    ExecOptions {
                        input: Some(Vec::new()),
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            for l in out.stdout_utf8().split('\n') {
                let a = strip_shortlog_count(l);
                if a.is_empty() || seen.contains(&a) {
                    continue;
                }
                seen.push(a);
                if seen.len() >= 300 {
                    return Ok(seen);
                }
            }
        }
        Ok(seen)
    }

    /// Show My Branches: local branches whose exclusive commits are all made
    /// by the current Git author. With several repositories the entries are
    /// `"<root>\0<full name>"`, like the reference.
    pub async fn my_branches(&self, me: &LogMe) -> Result<Vec<String>, CoreError> {
        let multi = self.repos.len() > 1;
        let mut mine: Vec<String> = Vec::new();
        for repo in &self.repos {
            // The tab's fallback identity belongs to the primary root only.
            // git config already includes global values effective in this clone.
            let fallback = (!multi).then_some(me);
            let email = repo
                .get_config("user.email")
                .await?
                .unwrap_or_else(|| fallback.map(|m| m.email.clone()).unwrap_or_default());
            let name = repo
                .get_config("user.name")
                .await?
                .unwrap_or_else(|| fallback.map(|m| m.name.clone()).unwrap_or_default());
            if email.is_empty() && name.is_empty() {
                continue;
            }
            // --exclude is consumed by the next --branches/--remotes.
            // Read the full upstream once: a local branch can also be named origin/topic.
            let tracking = self
                .exec
                .run_with(
                    Some(repo.root()),
                    &[
                        "for-each-ref",
                        "--format=%(refname)%00%(upstream)",
                        "refs/heads",
                    ],
                    ExecOptions {
                        quiet: true,
                        ..Default::default()
                    },
                )
                .await?
                .stdout_utf8();
            let upstreams: HashMap<_, _> = tracking
                .lines()
                .filter_map(|line| line.split_once('\0'))
                .collect();
            for r in repo.refs().iter().filter(|r| r.ref_type == RefType::Local) {
                let mut args: Vec<String> = vec![
                    "log".into(),
                    "--format=%ae%x00%an".into(),
                    r.full_name.clone(),
                    "--not".into(),
                    // --exclude patterns of --branches/--remotes/--tags match
                    // the short names ("main", "origin/main"), not the full
                    // refnames.
                    format!("--exclude={}", r.name),
                ];
                let upstream = upstreams.get(r.full_name.as_str());
                if let Some(local) = upstream.and_then(|name| name.strip_prefix("refs/heads/")) {
                    args.push(format!("--exclude={local}"));
                }
                args.push("--branches".into());
                if let Some(remote) = upstream.and_then(|name| name.strip_prefix("refs/remotes/")) {
                    args.push(format!("--exclude={remote}"));
                }
                args.extend(["--remotes".into(), "--tags".into(), "--".into()]);
                let out = self
                    .exec
                    .run_with(
                        Some(repo.root()),
                        &args.iter().map(String::as_str).collect::<Vec<_>>(),
                        ExecOptions {
                            quiet: true,
                            allow_failure: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                let mut stdout = out.stdout_utf8();
                let mut authors: Vec<&str> = stdout.split('\n').filter(|l| !l.is_empty()).collect();
                if authors.is_empty() {
                    // When all commits of this branch are also reachable from
                    // another branch or tag (e.g. `main` with a tag or side
                    // branch at HEAD), check the branch tip's author instead
                    // of hiding the branch completely.
                    let tip = self
                        .exec
                        .run_with(
                            Some(repo.root()),
                            &[
                                "log",
                                "-1",
                                "--format=%ae%x00%an",
                                r.full_name.as_str(),
                                "--",
                            ],
                            ExecOptions {
                                quiet: true,
                                allow_failure: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                    stdout = tip.stdout_utf8();
                    authors = stdout.split('\n').filter(|l| !l.is_empty()).collect();
                    if authors.is_empty() {
                        continue;
                    }
                }
                let all_mine = authors.iter().all(|a| {
                    // Match Log's "me" filter: a shared display name alone
                    // is not sufficient when an email is configured.
                    a.split_once('\0').is_some_and(|(address, author)| {
                        if email.is_empty() {
                            !name.is_empty() && author == name
                        } else {
                            address == email
                        }
                    })
                });
                if all_mine {
                    mine.push(if multi {
                        format!("{}\0{}", repo.root().to_string_lossy(), r.full_name)
                    } else {
                        r.full_name.clone()
                    });
                }
            }
        }
        Ok(mine)
    }

    /// Not Cherry-Picked Commits highlighter: commits of `branch` whose
    /// changes are not in the current branch yet (`git cherry`-like
    /// comparison by patch id).
    pub async fn non_cherry_picked(
        &self,
        branch: &str,
        roots: Option<&[String]>,
    ) -> Result<Vec<String>, CoreError> {
        let mut non_picked: Vec<String> = Vec::new();
        for repo in &self.repos {
            let root = repo.root();
            if roots.is_some_and(|roots| {
                !roots.is_empty() && !roots.iter().any(|item| root == std::path::Path::new(item))
            }) {
                continue;
            }
            let refs = repo.refs();
            let mut sources = refs.iter().filter(|r| {
                matches!(r.ref_type, RefType::Local | RefType::Remote)
                    && (r.full_name == branch || (!branch.starts_with("refs/") && r.name == branch))
            });
            let Some(source) = sources.next() else {
                continue;
            };
            if sources.next().is_some() {
                continue;
            }
            let current = self
                .exec
                .run_with(
                    Some(root),
                    &["symbolic-ref", "--quiet", "HEAD"],
                    ExecOptions {
                        quiet: true,
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            if current.exit_code != 0 {
                continue;
            }
            // Anonymous revisions/tags with the same short spelling are not
            // either side of this branch-only highlight.
            let range = format!("HEAD...{}", source.full_name);
            let out = self
                .exec
                .run_with(
                    Some(repo.root()),
                    &[
                        "rev-list",
                        "--cherry-pick",
                        "--right-only",
                        "--no-merges",
                        &range,
                    ],
                    ExecOptions {
                        quiet: true,
                        ..Default::default()
                    },
                )
                .await?;
            non_picked.extend(
                out.stdout_utf8()
                    .split('\n')
                    .filter(|l| !l.is_empty())
                    .map(String::from),
            );
        }
        Ok(non_picked)
    }
}

/// `git shortlog` lines start with the commit count: `  12\tName <mail>`.
fn strip_shortlog_count(line: &str) -> String {
    let s = line.trim_start();
    let digits_end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if digits_end == 0 {
        return s.trim().to_string();
    }
    let rest = &s[digits_end..];
    let rest = rest.trim_start();
    rest.trim().to_string()
}

/// `RepoHead` snapshot of one repository (the `LogInit` / `RefreshEvent`
/// payload).
pub fn repo_head(repo: &Repository) -> RepoHead {
    let info = repo.info();
    RepoHead {
        rebase_abort_token: crate::commit::rebase_snapshot(repo, &info).map(|(_, token)| token),
        branch: info.branch,
        hash: info.head_hash,
        detached: info.detached,
        operation: info.operation,
    }
}

/// Default options of a fresh tab (`DEFAULT_OPTIONS` of the reference).
pub fn default_options() -> LogOptions {
    LogOptions {
        sort: rebased_types::LogSort::Date,
        first_parent: false,
        no_merges: None,
        collapse_linear: None,
    }
}

/// Filters of a fresh tab.
pub fn initial_filters() -> LogFilters {
    empty_filters()
}

/// Loads `count` rows starting at `start` into `out`, visualized per
/// `show_long_edges`, with the multi-root repository index filled in.
/// Returns the model generation of the page.
pub fn page_rows(
    model: &LogModel,
    start: usize,
    count: usize,
    show_long_edges: bool,
    multi: bool,
    out: &mut Vec<rebased_types::RowData>,
) -> u32 {
    let end = model.rows().len().min(start + count);
    out.reserve(end.saturating_sub(start));
    for i in start..end {
        let row = &model.rows()[i];
        let mut rd = to_row(model, row, i, show_long_edges);
        if multi {
            rd.r = Some(
                model
                    .repositories()
                    .iter()
                    .position(|r| r.root().to_string_lossy() == row.commit.root)
                    .map(|p| p as u32)
                    .unwrap_or(0),
            );
        }
        out.push(rd);
    }
    model.generation()
}

fn to_row(
    model: &LogModel,
    row: &LogRow,
    i: usize,
    show_long_edges: bool,
) -> rebased_types::RowData {
    let c = &row.commit;
    rebased_types::RowData {
        h: c.hash.clone(),
        p: c.parents.clone(),
        s: c.subject.clone(),
        an: c.author_name.clone(),
        ae: c.author_email.clone(),
        at: c.author_date,
        cn: c.committer_name.clone(),
        ct: c.commit_date,
        refs: c.refs.clone(),
        g: model.visualize(i, show_long_edges),
        b: row.in_head,
        r: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use rebased_types::{AppSettings, ThemeMode};

    fn test_exec() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: crate::exec::DEFAULT_CONSOLE_LINE_LIMIT,
                ..AppSettings::default()
            },
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// Unique temp dir (pid + nanos + process-local sequence — no extra
    /// deps; the sequence keeps parallel tests from colliding on the same
    /// nanosecond).
    fn temp_dir(tag: &str) -> PathBuf {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-model-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Commits with fixed author AND committer dates so the merge order is
    /// deterministic (`commit_date` is the multi-repo merge key).
    fn dated_repo(tag: &str, dates_and_subjects: &[(&str, &str)]) -> PathBuf {
        let dir = temp_dir(tag);
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        for (date, subject) in dates_and_subjects {
            fs::write(
                dir.join(format!("{}.txt", subject.replace(' ', "_"))),
                subject,
            )
            .unwrap();
            git(&dir, &["add", "-A"]);
            let out = std::process::Command::new("git")
                .args(["commit", "-q", "-m", subject, "--date", date])
                .env("GIT_COMMITTER_DATE", date)
                .current_dir(&dir)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "commit {subject} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        dir
    }

    async fn open_repo(exec: &GitExecutor, dir: &Path) -> Arc<Repository> {
        let manager = crate::repo::RepositoryManager::new(exec.clone(), None);
        manager
            .open(dir)
            .await
            .expect("open repo")
            .expect("repository")
    }

    fn model_for(exec: &GitExecutor, repos: Vec<Arc<Repository>>) -> LogModel {
        LogModel::new(
            exec.clone(),
            repos,
            crate::env::ShellEnv {
                path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
            None,
        )
    }

    async fn reset_model(m: &mut LogModel) {
        m.reset(&initial_filters(), &default_options(), None)
            .await
            .unwrap();
    }

    fn init_main(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
    }

    #[tokio::test]
    async fn merged_stream_pages_across_refills_with_stable_equal_dates() {
        let dates_a: Vec<(String, String)> = (0..205)
            .map(|i| ("2020-01-01T10:00:00".into(), format!("a {i}")))
            .collect();
        let dates_b: Vec<(String, String)> = (0..205)
            .map(|i| ("2020-01-01T10:00:00".into(), format!("b {i}")))
            .collect();
        let refs_a: Vec<(&str, &str)> = dates_a
            .iter()
            .map(|(d, s)| (d.as_str(), s.as_str()))
            .collect();
        let refs_b: Vec<(&str, &str)> = dates_b
            .iter()
            .map(|(d, s)| (d.as_str(), s.as_str()))
            .collect();
        let a = dated_repo("pages-a", &refs_a);
        let b = dated_repo("pages-b", &refs_b);
        let env = crate::env::ShellEnv {
            path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        };
        let stream_a = LogStream::new("git", &env, &a, &["HEAD".to_string()], None).unwrap();
        let stream_b = LogStream::new("git", &env, &b, &["HEAD".to_string()], None).unwrap();
        let mut merged = MergedStream::new(vec![stream_a, stream_b]);
        let mut subjects = Vec::new();
        let mut hashes = std::collections::HashSet::new();
        loop {
            let (page, done) = merged.next(37).await.unwrap();
            assert!(!page.is_empty() || done);
            for c in page {
                assert!(hashes.insert(c.hash));
                subjects.push(c.subject);
            }
            if done {
                break;
            }
        }
        let expected: Vec<String> = (0..205)
            .rev()
            .map(|i| format!("a {i}"))
            .chain((0..205).rev().map(|i| format!("b {i}")))
            .collect();
        assert_eq!(subjects, expected);
        assert_eq!(hashes.len(), 410);
        let (empty, done) = merged.next(37).await.unwrap();
        assert!(empty.is_empty() && done);
        merged.dispose();
        let _ = fs::remove_dir_all(a);
        let _ = fs::remove_dir_all(b);
    }

    #[tokio::test]
    async fn collapse_merge_branch_preserves_ref_and_restores_all_rows() {
        let dir = temp_dir("collapse-merge");
        init_main(&dir);
        let commit = |name: &str| {
            fs::write(dir.join(format!("{name}.txt")), name).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", name]);
        };
        commit("base");
        git(&dir, &["checkout", "-q", "-b", "side"]);
        for i in 1..=5 {
            commit(&format!("side {i}"));
        }
        git(&dir, &["checkout", "-q", "main"]);
        commit("main 1");
        git(&dir, &["merge", "-q", "--no-ff", "side", "-m", "merge"]);
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut model = model_for(&exec, vec![repo]);
        model
            .reset(
                &initial_filters(),
                &LogOptions {
                    collapse_linear: Some(true),
                    ..default_options()
                },
                None,
            )
            .await
            .unwrap();
        let subjects: Vec<&str> = model
            .rows()
            .iter()
            .map(|r| r.commit.subject.as_str())
            .collect();
        assert!(subjects.contains(&"side 5") && subjects.contains(&"side 1"));
        assert!(!subjects.contains(&"side 3"));
        assert_eq!(model.hidden_count(), 2);
        assert!(model.is_hidden(git(&dir, &["rev-parse", "side~2"]).trim()));
        reset_model(&mut model).await;
        assert_eq!(model.rows().len(), 8);
        assert_eq!(model.hidden_count(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn loads_rows_in_pages_and_reports_generation() {
        let dir = temp_dir("pages");
        init_main(&dir);
        for i in 0..6 {
            fs::write(dir.join(format!("f{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        reset_model(&mut m).await;
        assert_eq!(m.rows().len(), 6);
        assert!(m.done());
        assert_eq!(m.error(), None);
        let gen = m.generation();
        // Newest first.
        assert_eq!(m.rows()[0].commit.subject, "commit 5");
        assert_eq!(m.rows()[5].commit.subject, "commit 0");
        // A reset bumps the generation.
        reset_model(&mut m).await;
        assert!(m.generation() > gen);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn merged_stream_interleaves_repositories_by_commit_date() {
        // Independent dates: repo A has the newest commit, then B, then A.
        let a = dated_repo(
            "merge-a",
            &[
                ("2020-01-01T10:00:00", "a old"),
                ("2020-01-03T10:00:00", "a new"),
            ],
        );
        let b = dated_repo("merge-b", &[("2020-01-02T10:00:00", "b mid")]);
        let exec = test_exec();
        let repo_a = open_repo(&exec, &a).await;
        let repo_b = open_repo(&exec, &b).await;
        let mut m = model_for(&exec, vec![repo_a, repo_b]);
        reset_model(&mut m).await;
        assert_eq!(m.rows().len(), 3);
        let subjects: Vec<&str> = m.rows().iter().map(|r| r.commit.subject.as_str()).collect();
        assert_eq!(subjects, vec!["a new", "b mid", "a old"]);
        let roots: Vec<&str> = m.rows().iter().map(|r| r.commit.root.as_str()).collect();
        assert_eq!(roots[1], b.canonicalize().unwrap().to_string_lossy());
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    #[tokio::test]
    async fn merged_stream_pops_buffered_commits_in_date_order_one_by_one() {
        // Same fixtures as the model-level merge test, but paged one commit at
        // a time so every buffer refill / `pop_front` path is exercised.
        let a = dated_repo(
            "ms-a",
            &[
                ("2020-01-01T10:00:00", "a old"),
                ("2020-01-03T10:00:00", "a new"),
            ],
        );
        let b = dated_repo("ms-b", &[("2020-01-02T10:00:00", "b mid")]);
        let env = crate::env::ShellEnv {
            path: OsString::from("/usr/bin:/bin:/usr/local/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        };
        let stream_a = LogStream::new("git", &env, &a, &["HEAD".to_string()], None).unwrap();
        let stream_b = LogStream::new("git", &env, &b, &["HEAD".to_string()], None).unwrap();
        let mut merged = MergedStream::new(vec![stream_a, stream_b]);
        let mut subjects: Vec<String> = Vec::new();
        loop {
            let (commits, done) = merged.next(1).await.unwrap();
            if commits.is_empty() {
                assert!(done, "merged stream stalled without finishing");
                break;
            }
            assert_eq!(commits.len(), 1);
            subjects.extend(commits.into_iter().map(|c| c.subject));
            if done {
                break;
            }
        }
        assert_eq!(subjects, vec!["a new", "b mid", "a old"]);
        merged.dispose();
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    #[tokio::test]
    async fn reset_reads_git_path_from_executor_at_spawn_time() {
        let dir = temp_dir("gitpath");
        init_main(&dir);
        for i in 0..3 {
            fs::write(dir.join(format!("g{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        reset_model(&mut m).await;
        assert_eq!(m.rows().len(), 3);
        assert_eq!(m.error(), None);

        // Runtime change: the next stream must be spawned with the new path
        // (a cached copy would keep using the old `git` and succeed here).
        exec.set_git_path(Some("/nonexistent/rebased-git"));
        let err = m
            .reset(&initial_filters(), &default_options(), None)
            .await
            .unwrap_err();
        match err {
            CoreError::Git(e) => assert!(
                e.message.contains("Cannot run git"),
                "unexpected message: {}",
                e.message
            ),
            other => panic!("expected CoreError::Git, got {other:?}"),
        }
        assert!(m.rows().is_empty());

        // Switching back works without recreating the model.
        exec.set_git_path(None);
        reset_model(&mut m).await;
        assert_eq!(m.rows().len(), 3);
        assert_eq!(m.error(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn head_reachable_marks_the_current_branch() {
        let dir = temp_dir("inhead");
        init_main(&dir);
        for i in 0..2 {
            fs::write(dir.join(format!("m{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("main {i}")]);
        }
        git(&dir, &["checkout", "-q", "-b", "side", "HEAD~1"]);
        fs::write(dir.join("side.txt"), "s").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "side work"]);
        git(&dir, &["checkout", "-q", "main"]);

        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        reset_model(&mut m).await;
        let side = m
            .rows()
            .iter()
            .find(|r| r.commit.subject == "side work")
            .unwrap();
        assert!(!side.in_head, "side branch commit is not in HEAD");
        // After merging the side branch everything is reachable from HEAD.
        git(
            &dir,
            &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
        );
        // The watcher debounce is asynchronous; refresh the cached state
        // explicitly like the host would before notifying the tab.
        m.repositories()[0].refresh().await.unwrap();
        reset_model(&mut m).await;
        let side = m
            .rows()
            .iter()
            .find(|r| r.commit.subject == "side work")
            .unwrap();
        assert!(side.in_head);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn collapse_linear_hides_middle_commits_of_linear_fragments() {
        let dir = temp_dir("collapse");
        init_main(&dir);
        // Six linear commits, no branches: HEAD and the root always stay
        // visible, the middle of the fragment folds away.
        for i in 0..6 {
            fs::write(dir.join(format!("l{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("linear {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        reset_model(&mut m).await;
        assert_eq!(m.hidden_count(), 0, "collapse is off by default");
        assert_eq!(m.rows().len(), 6);

        let options = LogOptions {
            collapse_linear: Some(true),
            ..default_options()
        };
        m.reset(&initial_filters(), &options, None).await.unwrap();
        let hidden = m.hidden_count() as usize;
        assert!(
            (1..6).contains(&hidden),
            "some middle commits hidden, got {hidden}"
        );
        assert_eq!(m.rows().len(), 6 - hidden);
        // First and last of the fragment stay visible.
        assert_eq!(m.rows()[0].commit.subject, "linear 5");
        assert_eq!(m.rows().last().unwrap().commit.subject, "linear 0");
        // A hidden middle commit is reported and not indexable.
        let hidden_hash = git(&dir, &["rev-parse", "HEAD~3"]).trim().to_string();
        assert!(m.is_hidden(&hidden_hash), "hidden: {hidden}");
        assert_eq!(m.index_of(&hidden_hash), -1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn linear_graph_mode_links_each_commit_to_the_next() {
        let dir = temp_dir("linear-mode");
        init_main(&dir);
        for i in 0..3 {
            fs::write(dir.join("a.txt"), format!("rev {i}")).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("rev {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        let mut filters = initial_filters();
        filters.paths = vec!["a.txt".into()];
        filters.follow = Some(true);
        m.reset(&filters, &default_options(), None).await.unwrap();
        assert_eq!(m.rows().len(), 3);
        // All rows in one lane; each row except the last has exactly one
        // edge from the commit down to the next one.
        assert!(m.rows().iter().all(|r| r.graph.lane == 0));
        for i in 0..2 {
            let down: Vec<&rebased_types::GraphEdge> = m.rows()[i]
                .graph
                .edges
                .iter()
                .filter(|e| e.from_y == 1 && e.to_y == 2)
                .collect();
            assert_eq!(
                down.len(),
                1,
                "row {i} edges: {:?}",
                m.rows()[i].graph.edges
            );
            assert_eq!(down[0].from_lane, down[0].to_lane);
        }
        // The last commit (flushed without parents) has no outgoing edge.
        assert!(m.rows()[2]
            .graph
            .edges
            .iter()
            .all(|e| e.from_y != 1 || e.to_y != 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn broken_structure_disables_graph_edges() {
        let dir = temp_dir("nograph");
        init_main(&dir);
        for i in 0..3 {
            fs::write(dir.join(format!("f{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("c {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        let mut filters = initial_filters();
        filters.text = "c".into();
        m.reset(&filters, &default_options(), None).await.unwrap();
        assert_eq!(m.rows().len(), 3);
        assert!(m.rows().iter().all(|r| r.graph.edges.is_empty()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn find_loads_more_pages_for_abbreviated_hashes() {
        let dir = temp_dir("find");
        init_main(&dir);
        for i in 0..8 {
            fs::write(dir.join(format!("f{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        reset_model(&mut m).await;
        // Only the first page (fewer than PAGE rows here) is loaded; a hash
        // from the end of the log resolves anyway through find().
        let oldest = git(&dir, &["rev-parse", "HEAD~7"]).trim().to_string();
        let prefix = oldest[..8].to_string();
        // Oldest row is index 7 with 8 commits.
        let i = m.find(&prefix, 50000).await;
        assert_eq!(i, 7);
        assert_eq!(m.rows()[7].commit.hash, oldest);
        // Unknown hash: -1.
        assert_eq!(m.find("deadbee", 50000).await, -1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hash_text_filter_shows_that_commit() {
        let dir = temp_dir("hashfilter");
        init_main(&dir);
        for i in 0..3 {
            fs::write(dir.join(format!("f{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let mid = git(&dir, &["rev-parse", "HEAD~1"]).trim().to_string();
        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let mut m = model_for(&exec, vec![repo]);
        let mut filters = initial_filters();
        filters.text = mid[..8].to_string();
        m.reset(&filters, &default_options(), None).await.unwrap();
        // The hash hit is the only row: no subject matches the hash text.
        assert_eq!(m.rows().len(), 1, "rows: {}", m.rows().len());
        assert_eq!(m.rows()[0].commit.hash, mid);
        assert_eq!(m.index_of(&mid), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn authors_and_my_branches_and_non_cherry_picked() {
        let dir = temp_dir("queries");
        init_main(&dir);
        git(&dir, &["config", "user.email", "me@x"]);
        git(&dir, &["config", "user.name", "Me"]);
        for i in 0..2 {
            fs::write(dir.join(format!("m{i}.txt")), i.to_string()).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", &format!("mine {i}")]);
        }
        // Someone else's branch.
        git(&dir, &["checkout", "-q", "-b", "other"]);
        fs::write(dir.join("o.txt"), "o").unwrap();
        git(&dir, &["add", "-A"]);
        git(
            &dir,
            &[
                "-c",
                "user.email=other@x",
                "-c",
                "user.name=Other",
                "commit",
                "-q",
                "-m",
                "other work",
            ],
        );
        git(&dir, &["checkout", "-q", "main"]);
        // My own side branch (exclusive commits all mine).
        git(&dir, &["checkout", "-q", "-b", "mine-side"]);
        fs::write(dir.join("s.txt"), "s").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "side work"]);
        git(&dir, &["checkout", "-q", "main"]);

        let exec = test_exec();
        let repo = open_repo(&exec, &dir).await;
        let m = model_for(&exec, vec![repo]);
        let authors = m.authors().await.unwrap();
        assert!(authors.contains(&"Me <me@x>".to_string()), "{authors:?}");
        assert!(
            authors.contains(&"Other <other@x>".to_string()),
            "{authors:?}"
        );
        assert_eq!(authors.len(), 2, "{authors:?}");

        let me = LogMe {
            name: "Me".into(),
            email: "me@x".into(),
        };
        let mine = m.my_branches(&me).await.unwrap();
        // main and mine-side are mine; other is not (exclusive commit by
        // someone else).
        assert!(mine.contains(&"refs/heads/main".to_string()), "{mine:?}");
        assert!(
            mine.contains(&"refs/heads/mine-side".to_string()),
            "{mine:?}"
        );
        assert!(!mine.contains(&"refs/heads/other".to_string()), "{mine:?}");

        // Commits of `other` not yet in main.
        let non_picked = m.non_cherry_picked("other", None).await.unwrap();
        assert_eq!(non_picked.len(), 1, "{non_picked:?}");
        let other_hash = git(&dir, &["rev-parse", "other"]).trim().to_string();
        assert_eq!(non_picked[0], other_hash);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_shortlog_counts() {
        assert_eq!(strip_shortlog_count("   12\tMe <me@x>"), "Me <me@x>");
        assert_eq!(strip_shortlog_count("12 Me <me@x>"), "Me <me@x>");
        assert_eq!(strip_shortlog_count("Me <me@x>"), "Me <me@x>");
        assert_eq!(strip_shortlog_count(""), "");
    }
}
