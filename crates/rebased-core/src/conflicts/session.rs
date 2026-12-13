//! Iterative Conflicts session backend — Wave 5, P4-B
//! (`ConflictsController` / `MergeConflictIterativeDataHolder` of the
//! reference `conflicts.ts`).
//!
//! A session (`start_session`) snapshots the conflicted files of a
//! repository and builds one `MergeModel` per mergeable text file. The
//! dialog then drives it:
//!
//! - `open_file_merge` — three-pane merge window payload for one file,
//!   continuing from the saved progress (`Save and Close`);
//! - `save_file_progress` — the window's `MergeFinish`: applies the result
//!   lines / states, writes the work tree unless cancelled without
//!   changes, and marks the file reviewed / resolved;
//! - `resolve_all_simple` — `MergeModel::resolve_all_changes_automatically`
//!   (never `git merge-file`);
//! - `accept_side_quick` — the inline Accept Yours / Accept Theirs,
//!   honoring the **reversed** ours/theirs semantics (`acceptInGit`);
//! - `revert_resolution` — back to the original conflicted state
//!   (`git checkout -m` when a partial result was saved);
//! - `accept_and_finish` — stage resolved files, restore half-merged ones,
//!   and continue a finished merge / rebase / cherry-pick / revert
//!   (`git commit --no-edit` / `<op> --continue` with `GIT_EDITOR=':'`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rebased_merge::model::{MergeModel, Side as MSide};
use rebased_merge::{join_text, split_text};
use rebased_types::git::{Change, OngoingOperation};
use rebased_types::merge::{
    ChangeState, IgnorePolicy, MergeFinish, MergeInit, MergeProgress, MergeResult, MergeSettings,
    MergeTitles, Side,
};

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::repo::Repository;
use crate::store::Store;

use super::merge_window::{self, SessionContext, SessionDescription};

// ---------------------------------------------------------------- DTOs

/// How a conflicted file can be resolved (dialog row `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// Both sides present, text: mergeable in the three-pane window.
    Text,
    /// Both sides present but one contains a NUL byte: only Accept
    /// Yours / Accept Theirs (IntelliJ's BinaryMergeTool).
    Binary,
    /// One side deleted the file (modify/delete conflict): stage missing.
    DeletedModified,
}

/// The displayed "Deleted" / "Modified" status of one pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideStatus {
    Deleted,
    Modified,
}

/// How the merge window of a file last finished (`Unresolved` until a
/// non-CANCEL `MergeFinish`). Whether the file counts as resolved is
/// decided by its `MergeModel` (like the reference).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileResolution {
    Unresolved,
    Resolved(MergeResult),
}

// Only metadata lives in SQLite. The working tree remains the sole source of draft text.
const MAX_DRAFT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DRAFT_STATES: usize = 20_000;
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct DraftIdentity {
    head: String,
    merge_head: String,
    merge_head_written: SystemTime,
    stages: String,
    reverse: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct DraftCheckpoint {
    identity: DraftIdentity,
    versions: Vec<DraftVersion>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct DraftVersion {
    hash: String,
    ignore: IgnorePolicy,
    states: Option<Vec<ChangeState>>,
    content_modified: bool,
    #[serde(default = "reviewed_by_default")]
    reviewed: bool,
}

fn reviewed_by_default() -> bool {
    true
}

fn draft_key(root: &Path, path: &str) -> String {
    format!("merge.draft.v1:{}", serde_json::json!([root, path]))
}

/// Git versions that predate root-ref support in show-ref keep AUTO_MERGE
/// as an exact loose ref in this worktree's Git directory. A present invalid
/// file is not equivalent to an absent file: never follow it through Git.
fn loose_auto_merge_ref(git_dir: &Path) -> std::io::Result<Option<String>> {
    #[cfg(unix)]
    {
        use rustix::fs::{open, openat, Mode, OFlags};
        let directory = open(
            git_dir,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let fd = match openat(
            &directory,
            "AUTO_MERGE",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let file = std::fs::File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "AUTO_MERGE is not a regular file",
            ));
        }
        let mut value = String::new();
        // A direct SHA-1/SHA-256 ref is at most 64 hex digits plus newline.
        // Read an extra byte so an overlong value cannot pass as a prefix.
        file.take(66).read_to_string(&mut value)?;
        if value.len() == 66 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "AUTO_MERGE ref is overlong",
            ));
        }
        Ok(Some(value))
    }
    #[cfg(not(unix))]
    {
        let _ = git_dir;
        Ok(None)
    }
}

fn conflict_file(root: &Path, path: &str) -> Result<PathBuf, CoreError> {
    crate::commit::git_ops::validate_rel_path(path)?;
    let root = root.canonicalize()?;
    let target = root.join(path);
    if target.canonicalize()? != target || !target.metadata()?.is_file() {
        return Err(CoreError::Invalid(format!(
            "Not a regular repository file: {path}"
        )));
    }
    Ok(target)
}

fn draft_worktree(root: &Path, path: &str) -> Result<Vec<u8>, CoreError> {
    let mut bytes = Vec::new();
    std::fs::File::open(conflict_file(root, path)?)?
        .take(MAX_DRAFT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DRAFT_BYTES {
        return Err(CoreError::Invalid(format!(
            "Merge draft is too large: {path}"
        )));
    }
    Ok(bytes)
}

// Write a managed result as one replacement so a crash cannot leave a
// partial file that matches neither recoverable checkpoint.
fn replace_draft(root: &Path, path: &str, prior: &[u8], content: &[u8]) -> Result<(), CoreError> {
    if draft_worktree(root, path)? != prior {
        return Err(CoreError::Invalid(format!(
            "The working tree changed while saving {path}"
        )));
    }
    if prior == content {
        return Ok(());
    }
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let target = root.canonicalize()?.join(path);
    let scratch = target.with_file_name(format!(
        ".rebased-merge-draft-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&scratch)?;
    let result = (|| -> Result<(), CoreError> {
        file.write_all(content)?;
        file.set_permissions(target.metadata()?.permissions())?;
        file.sync_all()?;
        drop(file);
        if draft_worktree(root, path)? != prior {
            return Err(CoreError::Invalid(format!(
                "The working tree changed while saving {path}"
            )));
        }
        std::fs::rename(&scratch, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(scratch);
    }
    result
}

/// Per-file state of the iterative session (the reference `FileModel`).
#[derive(Debug, Clone)]
pub struct FileConflictState {
    pub path: String,
    pub kind: ConflictKind,
    /// The XY letters of the unmerged index entry at session start
    /// ("UU", "DU", "UD", "DD", "AA", "AU", "UA").
    pub xy: String,
    /// Line separators of the revisions (restored on save).
    pub crlf: bool,
    /// `None` for binary / deleted-modified files, and after
    /// [`ConflictsService::revert_resolution`] (rebuilt lazily).
    pub model: Option<MergeModel>,
    /// The file was shown in the merge window and closed.
    pub was_reviewed: bool,
    /// The work tree file holds a (partial) merge result written by us.
    pub saved: bool,
    /// The last progress applied through the merge window.
    pub saved_progress: Option<MergeProgress>,
    // Exact last worktree bytes observed for a managed Merge draft (not set for other sessions).
    draft_hash: Option<String>,
    draft_identity: Option<DraftIdentity>,
    editor_ignore: Option<IgnorePolicy>,
    // A settings RPC precedes the restarted editor's checkpoint. Keep the old
    // changes, states and draft together until a matching payload is accepted.
    pending_ignore: Option<IgnorePolicy>,
    // In-memory only: a re-open or policy restart invalidates older IPC snapshots.
    editor_version: u32,
    pub resolution: FileResolution,
}

/// One row of the Conflicts dialog (`ConflictRow` of the reference).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictRow {
    pub path: String,
    pub kind: ConflictKind,
    pub yours: SideStatus,
    pub theirs: SideStatus,
    /// `resolved/total` badge, present once the file has a merge model.
    pub badge: Option<(usize, usize)>,
    pub resolved: bool,
    /// Both sides present: can be merged in the three-pane window.
    pub mergeable: bool,
    pub reviewed: bool,
}

/// `ConflictsPayload` of the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSessionSnapshot {
    pub session_id: String,
    pub root: String,
    /// Header text ("Merging branch feature into branch main" and the like).
    pub text: String,
    pub yours: String,
    pub theirs: String,
    pub rows: Vec<ConflictRow>,
    /// "Resolve All Simple Conflicts" was pressed once.
    pub show_resolved_group: bool,
    /// The status line of "Resolve All Simple Conflicts".
    pub status: String,
    pub all_resolved_and_reviewed: bool,
    pub can_finish: bool,
    pub can_resolve_automatically: bool,
}

/// Result of "Resolve All Simple Conflicts".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveSimpleSummary {
    /// Changes auto-resolved by this call (`resolvedCount` delta).
    pub resolved: usize,
    /// Changes still unresolved across all models.
    pub remaining_conflicts: usize,
    /// Files with unresolved changes.
    pub remaining_files: usize,
    /// The composed dialog status line.
    pub status: String,
}

/// Result of "Accept and Finish" (`finishResolution` + operation continue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishSessionOutcome {
    /// Files whose merge result was staged (`git add`).
    pub resolved_files: Vec<String>,
    /// Partially merged files restored to the original conflict bytes.
    pub restored_files: Vec<String>,
    /// Conflicted files left in the repository after finishing.
    pub remaining_conflicts: usize,
    /// `git commit --no-edit` / `<op> --continue` ran and exited 0.
    pub completed_operation: bool,
}

// ---------------------------------------------------------------- session

/// Immutable LF-normalized pane text for one read-only compare window.
/// Do not derive Debug or Serialize: the Result may contain unsaved work.
pub struct MergeComparison {
    pub root: String,
    pub path: String,
    pub before: &'static str,
    pub after: &'static str,
    old: Vec<String>,
    new: Vec<String>,
}

impl MergeComparison {
    pub fn diff(&self, context: u32) -> rebased_types::FileDiffResult {
        let (a, b) = (&self.old, &self.new);
        // Bound the line-diff engine's quadratic Myers trace for divergent files.
        let common = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let suffix = a[common..]
            .iter()
            .rev()
            .zip(b[common..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let span = a.len() + b.len() - 2 * (common + suffix);
        // Replacing mismatched aligned rows is a valid upper bound for
        // edit distance, so sparse edits in long files remain comparable.
        let edits = a.len().abs_diff(b.len()) + 2 * a.iter().zip(b).filter(|(x, y)| x != y).count();
        let too_large = span.saturating_mul(edits.min(4000)) > 16_000_000;
        let hunks = if too_large {
            Vec::new()
        } else {
            // Use a fixed header: file names are metadata, never patch input.
            let patch = rebased_merge::unified_diff(
                Some("file"),
                Some("file"),
                a,
                b,
                (context as usize).min(MAX_DRAFT_STATES),
            );
            crate::log::parse_unified_diff(&patch).1
        };
        rebased_types::FileDiffResult {
            path: self.path.clone(),
            old_path: None,
            binary: false,
            too_large: too_large.then_some(true),
            hunks,
            old_total: a.len() as u32,
            new_total: b.len() as u32,
        }
    }
}

// Bind cached models to the operation and exact unmerged entries they came
// from. Compare only requested paths later: other rows can resolve separately.
#[derive(PartialEq)]
struct ConflictSource {
    operation: OngoingOperation,
    head: String,
    marker: (Vec<u8>, SystemTime),
    stages: HashMap<String, String>,
}

impl ConflictSource {
    fn same_operation(&self, now: &Self) -> bool {
        self.operation == now.operation && self.head == now.head && self.marker == now.marker
    }

    fn check(&self, now: &Self, path: &str) -> Result<(), CoreError> {
        if !self.same_operation(now)
            || !self.stages.contains_key(path)
            || self.stages.get(path) != now.stages.get(path)
        {
            return Err(CoreError::Invalid(format!(
                "The conflict changed for {path}. Reopen the Conflicts dialog."
            )));
        }
        Ok(())
    }
}

enum PlannedStart {
    Managed(String, DraftIdentity),
    // No durable checkpoint for rebase/stash. Compare again during replacement.
    Worktree(Vec<u8>),
}

/// One open iterative Conflicts session.
pub struct ConflictSession {
    pub(crate) id: String,
    pub(crate) repo: Arc<Repository>,
    pub(crate) root: PathBuf,
    pub(crate) context: Option<SessionContext>,
    /// "Yours" is git's "theirs": a rebase is in progress, or the
    /// Stash / Shelf restore context says so.
    pub(crate) reverse: bool,
    pub(crate) description: SessionDescription,
    // Pinned at session creation; losing live stages must not make later
    // writes fall back to the unprotected non-merge path.
    managed_merge: bool,
    source: ConflictSource,
    // Git Continue consumes the entire index, not just the selected paths.
    other_staged: Vec<u8>,
    // For non-persistent sessions, a quick choice can only replace the file
    // observed at session creation. No draft content is stored here.
    opening_hashes: HashMap<String, String>,
    state: Mutex<SessionState>,
}

struct SessionState {
    /// The conflicted files at session start, in git status order.
    files: Vec<FileConflictState>,
    resolve_pressed_once: bool,
    status: String,
}

/// `conflicts.ts sides()`: which side deleted the file, from the raw XY
/// letters, honoring the reversal.
fn yours_deleted(xy: &str, reverse: bool) -> bool {
    let ours = matches!(xy, "DU" | "DD" | "UA");
    let theirs = matches!(xy, "UD" | "DD" | "AU");
    if reverse {
        theirs
    } else {
        ours
    }
}

fn theirs_deleted(xy: &str, reverse: bool) -> bool {
    if reverse {
        yours_deleted(xy, false)
    } else {
        yours_deleted(xy, true)
    }
}

fn xy_of(c: &Change) -> String {
    format!(
        "{}{}",
        c.index.as_deref().unwrap_or("U"),
        c.work_tree.as_deref().unwrap_or("U")
    )
}

fn m_side(side: Side) -> MSide {
    match side {
        Side::Left => MSide::Left,
        Side::Right => MSide::Right,
    }
}

fn side_result(side: Side) -> MergeResult {
    match side {
        Side::Left => MergeResult::Left,
        Side::Right => MergeResult::Right,
    }
}

fn read_file<R>(
    sess: &ConflictSession,
    path: &str,
    f: impl FnOnce(&FileConflictState) -> R,
) -> Option<R> {
    let st = sess.state.lock().expect("conflicts session state");
    st.files.iter().find(|x| x.path == path).map(f)
}

fn stale_editor(path: &str) -> CoreError {
    CoreError::Invalid(format!(
        "Merge editor changed for {path}; copy your edits before reopening"
    ))
}

fn states_fit(states: &[ChangeState], changes: usize, lines: usize) -> bool {
    states.len() == changes
        && states.iter().all(|state| {
            state.start >= 0 && state.end >= state.start && state.end as usize <= lines
        })
}

fn text_conflict_has_model(sess: &ConflictSession, path: &str) -> Result<bool, CoreError> {
    match read_file(sess, path, |f| (f.kind, f.model.is_some())) {
        None => Err(CoreError::Invalid(format!(
            "file {path} is not part of session {}",
            sess.id
        ))),
        Some((ConflictKind::Text, has_model)) => Ok(has_model),
        Some(_) => Err(CoreError::Invalid(format!(
            "file {path} cannot be merged in the three-pane window (binary or deleted/modified); accept a side instead"
        ))),
    }
}

fn update_file<R>(
    sess: &ConflictSession,
    path: &str,
    f: impl FnOnce(&mut FileConflictState) -> R,
) -> Option<R> {
    let mut st = sess.state.lock().expect("conflicts session state");
    st.files
        .iter_mut()
        .find(|x| x.path == path)
        .map(|file| f(file))
}

fn row_of(f: &FileConflictState, c: &Change, reverse: bool) -> ConflictRow {
    let xy = xy_of(c);
    let yd = yours_deleted(&xy, reverse);
    let td = theirs_deleted(&xy, reverse);
    ConflictRow {
        path: f.path.clone(),
        kind: f.kind,
        yours: if yd {
            SideStatus::Deleted
        } else {
            SideStatus::Modified
        },
        theirs: if td {
            SideStatus::Deleted
        } else {
            SideStatus::Modified
        },
        badge: f
            .model
            .as_ref()
            .map(|m| (m.resolved_count(), m.changes.len())),
        resolved: f.model.as_ref().is_some_and(|m| m.unresolved().is_empty()),
        mergeable: !(yd || td),
        reviewed: f.model.is_some() && f.was_reviewed,
    }
}

fn snapshot_of(sess: &ConflictSession, live: &[Change]) -> ConflictSessionSnapshot {
    let st = sess.state.lock().expect("conflicts session state");
    let rows: Vec<ConflictRow> = live
        .iter()
        .filter_map(|c| {
            st.files
                .iter()
                .find(|f| f.path == c.path)
                .map(|f| row_of(f, c, sess.reverse))
        })
        .collect();
    let all_resolved = !rows.is_empty() && rows.iter().all(|r| r.resolved);
    let auto_resolvable = st
        .files
        .iter()
        .filter_map(|f| f.model.as_ref())
        .any(|m| m.has_auto_resolvable_changes());
    let can_resolve_automatically = auto_resolvable
        || (!all_resolved && !st.resolve_pressed_once && rows.iter().any(|r| r.mergeable));
    ConflictSessionSnapshot {
        session_id: sess.id.clone(),
        root: sess.root.to_string_lossy().into_owned(),
        text: sess.description.text.clone(),
        yours: sess.description.yours.clone(),
        theirs: sess.description.theirs.clone(),
        show_resolved_group: st.resolve_pressed_once,
        status: st.status.clone(),
        all_resolved_and_reviewed: all_resolved && rows.iter().all(|r| r.reviewed),
        can_finish: all_resolved,
        can_resolve_automatically,
        rows,
    }
}

// ---------------------------------------------------------------- service

/// The iterative Conflicts dialog backend
/// (`ConflictsController` + `MergeConflictIterativeDataHolder`).
pub struct ConflictsService {
    exec: GitExecutor,
    store: Option<Arc<Store>>,
    sessions: Mutex<HashMap<String, Arc<ConflictSession>>>,
    session_seq: AtomicU64,
}

impl ConflictsService {
    pub fn new(exec: GitExecutor, store: Option<Arc<Store>>) -> ConflictsService {
        ConflictsService {
            exec,
            store,
            sessions: Mutex::new(HashMap::new()),
            session_seq: AtomicU64::new(0),
        }
    }

    // ------------------------------------------------------------ settings

    /// `MergeTool.settings()`: the persisted merge window settings.
    pub fn merge_settings(&self) -> Result<MergeSettings, CoreError> {
        merge_window::load_merge_settings(self.store.as_deref())
    }

    /// `saveSettings` of the merge window (Store KV `"merge.settings"`).
    pub fn save_merge_settings(&self, settings: &MergeSettings) -> Result<(), CoreError> {
        match &self.store {
            Some(store) => merge_window::save_merge_settings(store, settings),
            None => Ok(()),
        }
    }

    /// "Diff & Merge > Context lines" (1/2/4/8/-1, default 4).
    pub fn context_lines(&self) -> Result<i32, CoreError> {
        merge_window::load_context_lines(self.store.as_deref())
    }

    /// Persists the context-lines setting (Store KV `"merge.contextLines"`).
    pub fn save_context_lines(&self, v: i64) -> Result<(), CoreError> {
        match &self.store {
            Some(store) => merge_window::save_context_lines(store, v),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------ session

    fn session(&self, session_id: &str) -> Result<Arc<ConflictSession>, CoreError> {
        self.sessions
            .lock()
            .expect("conflicts sessions")
            .get(session_id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("conflicts session {session_id} not found")))
    }

    fn new_session_id(&self) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        format!(
            "conflicts-{}-{nanos}-{}",
            std::process::id(),
            self.session_seq.fetch_add(1, Ordering::Relaxed)
        )
    }

    async fn conflict_source(&self, repo: &Repository) -> Result<ConflictSource, CoreError> {
        let operation = repo.detect_operation();
        let marker = repo.git_dir().join(match operation {
            OngoingOperation::Merge => "MERGE_HEAD",
            OngoingOperation::Rebase => "REBASE_HEAD",
            OngoingOperation::CherryPick => "CHERRY_PICK_HEAD",
            OngoingOperation::Revert => "REVERT_HEAD",
            OngoingOperation::Am => "rebase-apply/next",
            OngoingOperation::Bisect => "BISECT_LOG",
            // Stash and shelf sessions have no operation marker. The session
            // owns its context; also pin the current branch and index stages.
            OngoingOperation::None => "HEAD",
        });
        let marker = (std::fs::read(&marker)?, marker.metadata()?.modified()?);
        let quiet = || ExecOptions {
            quiet: true,
            ..Default::default()
        };
        let head = self
            .exec
            .run_with(
                Some(repo.root()),
                &["rev-parse", "--verify", "HEAD"],
                quiet(),
            )
            .await?
            .stdout_utf8();
        let entries = self
            .exec
            .run_with(
                Some(repo.root()),
                &["ls-files", "--unmerged", "-z"],
                quiet(),
            )
            .await?;
        let entries = std::str::from_utf8(&entries.stdout)
            .map_err(|_| CoreError::Invalid("Cannot identify a non-UTF-8 conflict path".into()))?;
        let mut stages = HashMap::<String, String>::new();
        for entry in entries.split_terminator('\0') {
            let (tuple, path) = entry
                .split_once('\t')
                .ok_or_else(|| CoreError::Invalid("Invalid unmerged index entry".into()))?;
            let records = stages.entry(path.to_owned()).or_default();
            records.push_str(tuple);
            records.push('\0');
        }
        Ok(ConflictSource {
            operation,
            head,
            marker,
            stages,
        })
    }

    // --raw -z --no-renames gives one metadata/path pair per entry. Compare
    // full modes and object IDs, preserving arbitrary bytes in sibling names.
    async fn unrelated_staged(
        &self,
        repo: &Repository,
        source: &ConflictSource,
    ) -> Result<Vec<u8>, CoreError> {
        let raw = crate::ops::history::staged_rewrite_diff(
            &self.exec,
            repo.root(),
            source.head.trim(),
            true,
        )
        .await?;
        let mut fields = raw.split(|byte| *byte == 0);
        let mut other = Vec::new();
        while let Some(meta) = fields.next().filter(|m| !m.is_empty()) {
            let path = fields
                .next()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| CoreError::Invalid("Cannot verify the staged change list".into()))?;
            if std::str::from_utf8(path).is_ok_and(|p| source.stages.contains_key(p)) {
                continue;
            }
            other.extend_from_slice(meta);
            other.push(0);
            other.extend_from_slice(path);
            other.push(0);
        }
        Ok(other)
    }

    async fn verify_finish_scope(
        &self,
        sess: &ConflictSession,
    ) -> Result<ConflictSource, CoreError> {
        let now = self.conflict_source(&sess.repo).await?;
        if !sess.source.same_operation(&now) {
            return Err(CoreError::Invalid(
                "The Git operation changed. Close and reopen Conflicts.".into(),
            ));
        }
        if self.unrelated_staged(&sess.repo, &sess.source).await? != sess.other_staged {
            return Err(CoreError::Invalid("The staged files outside this conflict set changed. Review the index, then close and reopen Conflicts.".into()));
        }
        Ok(now)
    }

    /// Opens the iterative Conflicts session of a repository: scans every
    /// conflicted file, classifies it (text / binary / deleted-modified)
    /// and builds a `MergeModel` for each mergeable text file.
    pub async fn start_session(
        &self,
        repo: &Arc<Repository>,
        context: Option<SessionContext>,
    ) -> Result<ConflictSessionSnapshot, CoreError> {
        // Bracket both the status XY used for classification and the stage reads.
        // Preserve the no-conflicts result even for an unborn HEAD.
        let source = self.conflict_source(repo).await;
        repo.refresh().await?;
        let conflicts = repo.status().conflicts;
        if conflicts.is_empty() {
            return Err(CoreError::Invalid("no conflicts to resolve".into()));
        }
        let source = source?;
        let operation = source.operation;
        let other_staged = self.unrelated_staged(repo, &source).await?;
        let reverse = context.as_ref().map(|c| c.reverse).unwrap_or(false)
            || operation == OngoingOperation::Rebase;
        let managed_merge = self.store.is_some()
            && context.is_none()
            && !reverse
            && operation == OngoingOperation::Merge;
        let info = repo.info();
        let git_dir = repo.git_dir().to_path_buf();
        let refs = repo.refs();
        let description =
            merge_window::description(&info, &git_dir, &refs, conflicts.len(), context.as_ref());
        let ignore = self.merge_settings()?.ignore;
        let mut files = Vec::with_capacity(conflicts.len());
        let mut opening_hashes = HashMap::new();
        for c in &conflicts {
            let file = self.classify_file(repo, c, reverse, ignore).await?;
            if !managed_merge {
                if let Ok(bytes) = draft_worktree(repo.root(), &file.path) {
                    opening_hashes.insert(
                        file.path.clone(),
                        self.draft_hash(repo.root(), bytes).await?,
                    );
                }
            }
            files.push(file);
        }
        if source != self.conflict_source(repo).await? {
            return Err(CoreError::Invalid(
                "Conflicts changed while loading. Reopen the Conflicts dialog.".into(),
            ));
        }
        let id = self.new_session_id();
        let sess = Arc::new(ConflictSession {
            id: id.clone(),
            repo: Arc::clone(repo),
            root: repo.root().to_path_buf(),
            context,
            reverse,
            description,
            managed_merge,
            source,
            other_staged,
            opening_hashes,
            state: Mutex::new(SessionState {
                files,
                resolve_pressed_once: false,
                status: String::new(),
            }),
        });
        let snapshot = snapshot_of(&sess, &conflicts);
        self.sessions
            .lock()
            .expect("conflicts sessions")
            .insert(id, sess);
        Ok(snapshot)
    }

    /// The current dialog payload (rows follow the live git status, like
    /// `current()` of the reference: files resolved through git drop out).
    pub async fn session_snapshot(
        &self,
        session_id: &str,
    ) -> Result<ConflictSessionSnapshot, CoreError> {
        let sess = self.session(session_id)?;
        sess.repo.refresh().await?;
        let live = sess.repo.status().conflicts;
        Ok(snapshot_of(&sess, &live))
    }

    /// Whether "yours" is git's "theirs" (stage 3) in this session: a
    /// rebase is in progress or the Stash / Shelf restore context says so.
    ///
    /// Returns `None` when the session is unknown (already ended), so the
    /// caller can fall back to the repository's ongoing operation.
    pub async fn is_session_reversed(&self, session_id: &str) -> Option<bool> {
        self.sessions
            .lock()
            .expect("conflicts sessions")
            .get(session_id)
            .map(|sess| sess.reverse)
    }

    /// Drops the session (the dialog was closed).
    pub fn end_session(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .expect("conflicts sessions")
            .remove(session_id)
            .is_some()
    }

    // ------------------------------------------------------------ classification

    /// `prepareModelIfSupported` + `row(c)` of the reference: reads the
    /// three stages, marks binary / deleted-modified files and builds the
    /// `MergeModel` of a text file.
    async fn classify_file(
        &self,
        repo: &Repository,
        c: &Change,
        reverse: bool,
        ignore: IgnorePolicy,
    ) -> Result<FileConflictState, CoreError> {
        let xy = xy_of(c);
        let yd = yours_deleted(&xy, reverse);
        let td = theirs_deleted(&xy, reverse);
        let unresolved = FileResolution::Unresolved;
        let path = c.path.clone();
        if yd || td {
            return Ok(FileConflictState {
                path,
                kind: ConflictKind::DeletedModified,
                xy,
                crlf: false,
                model: None,
                was_reviewed: false,
                saved: false,
                saved_progress: None,
                draft_hash: None,
                draft_identity: None,
                editor_ignore: None,
                pending_ignore: None,
                editor_version: 0,
                resolution: unresolved,
            });
        }
        let (base, yours, theirs) = self.read_stages(repo, &path, reverse).await?;
        if merge_window::is_binary(&base)
            || merge_window::is_binary(&yours)
            || merge_window::is_binary(&theirs)
        {
            return Ok(FileConflictState {
                path,
                kind: ConflictKind::Binary,
                xy,
                crlf: false,
                model: None,
                was_reviewed: false,
                saved: false,
                saved_progress: None,
                draft_hash: None,
                draft_identity: None,
                editor_ignore: None,
                pending_ignore: None,
                editor_version: 0,
                resolution: unresolved,
            });
        }
        let b = split_text(&String::from_utf8_lossy(&base));
        let l = split_text(&String::from_utf8_lossy(&yours));
        let t = split_text(&String::from_utf8_lossy(&theirs));
        let crlf = l.crlf || t.crlf || b.crlf;
        let model = MergeModel::create(
            &b.lines,
            &l.lines,
            &t.lines,
            merge_window::ignore_from_dto(ignore),
        );
        Ok(FileConflictState {
            path,
            kind: ConflictKind::Text,
            xy,
            crlf,
            model: Some(model),
            was_reviewed: false,
            saved: false,
            saved_progress: None,
            draft_hash: None,
            draft_identity: None,
            editor_ignore: Some(ignore),
            pending_ignore: None,
            editor_version: 0,
            resolution: unresolved,
        })
    }

    /// `revisions()`: base is always `:1`; Yours/Theirs follow the
    /// reversal (Yours = `:3` during a rebase / Stash restore).
    async fn read_stages(
        &self,
        repo: &Repository,
        path: &str,
        reverse: bool,
    ) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), CoreError> {
        Ok((
            repo.show(":1", path).await?,
            repo.show(merge_window::yours_stage(reverse), path).await?,
            repo.show(merge_window::theirs_stage(reverse), path).await?,
        ))
    }

    /// Rebuilds the `MergeModel` of a text file (after a revert).
    async fn prepare_model(&self, sess: &ConflictSession, path: &str) -> Result<(), CoreError> {
        let (base, yours, theirs) = self.read_stages(&sess.repo, path, sess.reverse).await?;
        if merge_window::is_binary(&base)
            || merge_window::is_binary(&yours)
            || merge_window::is_binary(&theirs)
        {
            return Err(CoreError::Invalid(format!("file {path} is binary")));
        }
        let b = split_text(&String::from_utf8_lossy(&base));
        let l = split_text(&String::from_utf8_lossy(&yours));
        let t = split_text(&String::from_utf8_lossy(&theirs));
        let crlf = l.crlf || t.crlf || b.crlf;
        let ignore = self.merge_settings()?.ignore;
        let model = MergeModel::create(
            &b.lines,
            &l.lines,
            &t.lines,
            merge_window::ignore_from_dto(ignore),
        );
        update_file(sess, path, |f| {
            f.model = Some(model);
            f.editor_ignore = Some(ignore);
            f.pending_ignore = None;
            f.crlf = crlf;
        });
        Ok(())
    }

    // ------------------------------------------------------------ merge window

    // Persistence is scoped to ordinary Git merges with an explicit MERGE_HEAD.
    // Other conflict contexts do not necessarily offer a durable operation identity.
    async fn draft_identity(
        &self,
        sess: &ConflictSession,
        path: &str,
    ) -> Result<Option<DraftIdentity>, CoreError> {
        if !sess.managed_merge || sess.repo.detect_operation() != OngoingOperation::Merge {
            return Ok(None);
        }
        let head = self
            .exec
            .run_with(
                Some(&sess.root),
                &["rev-parse", "--verify", "HEAD"],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?
            .stdout_utf8();
        let marker = sess.repo.git_dir().join("MERGE_HEAD");
        let merge_head = std::fs::read_to_string(&marker)?;
        // Abort + rerun can reproduce the same refs and three stage objects.
        // The operation marker is recreated even in that case.
        let merge_head_written = marker.metadata()?.modified()?;
        let stages = self
            .exec
            .run_with(
                Some(&sess.root),
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--unmerged",
                    "-z",
                    "--",
                    path,
                ],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?
            .stdout_utf8();
        if stages.is_empty() {
            return Ok(None);
        }
        Ok(Some(DraftIdentity {
            head,
            merge_head,
            merge_head_written,
            stages,
            reverse: sess.reverse,
        }))
    }

    async fn draft_hash(&self, root: &Path, bytes: Vec<u8>) -> Result<String, CoreError> {
        Ok(self
            .exec
            .run_with(
                Some(root),
                &["hash-object", "--stdin", "--no-filters"],
                ExecOptions {
                    input: Some(bytes),
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?
            .stdout_utf8()
            .trim()
            .to_owned())
    }

    fn preserve_worktree_error(path: &str, reason: &str) -> CoreError {
        CoreError::Invalid(format!(
            "{reason} for {path}; the working tree was left unchanged. Finish resolving the current file in an external editor, stage only this file, then use Continue Merge."
        ))
    }

    /// A fresh Result can start from the index stages only if the disk bytes
    /// still match Git's original conflict output. Older/non-ort merges and
    /// checkout filters may lack such an exact baseline; preserve their bytes.
    async fn is_pristine_conflict(
        &self,
        repo: &Repository,
        path: &str,
        bytes: &[u8],
    ) -> Result<bool, CoreError> {
        Ok(self.original_conflict(repo, path).await?.as_deref() == Some(bytes))
    }

    async fn original_conflict(
        &self,
        repo: &Repository,
        path: &str,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        let root = repo.root();
        let oid_text = match loose_auto_merge_ref(repo.git_dir()) {
            Ok(Some(oid)) => oid,
            Ok(None) => {
                // A backend such as reftable can store root refs without a
                // loose file. Use exact lookup, never a DWIM revision name.
                let reference = self
                    .exec
                    .run_with(
                        Some(root),
                        &["show-ref", "--verify", "--hash", "--", "AUTO_MERGE"],
                        ExecOptions {
                            quiet: true,
                            allow_failure: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                if reference.exit_code != 0 {
                    return Ok(None);
                }
                reference.stdout_utf8()
            }
            Err(_) => return Ok(None),
        };
        let oid = oid_text.strip_suffix('\n').unwrap_or(&oid_text);
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let format = self
            .exec
            .run_with(
                Some(root),
                &["rev-parse", "--show-object-format"],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        if format.exit_code != 0 {
            return Ok(None);
        }
        let format = format.stdout_utf8();
        let width = match format.strip_suffix('\n').unwrap_or(&format) {
            "sha1" => 40,
            "sha256" => 64,
            _ => return Ok(None),
        };
        // Git can DWIM a hex string of the wrong length as a named ref.
        if oid.len() != width {
            return Ok(None);
        }
        let spec = format!("{oid}:{path}");
        let out = self
            .exec
            .run_with(
                Some(root),
                &["cat-file", "blob", &spec],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        Ok((out.exit_code == 0).then_some(out.stdout))
    }

    async fn resume_draft(&self, sess: &ConflictSession, path: &str) -> Result<(), CoreError> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let Some(identity) = self.draft_identity(sess, path).await? else {
            if sess.managed_merge {
                return Err(CoreError::Invalid(format!(
                    "Git no longer reports this merge conflict for {path}; the working tree was left unchanged. Refresh the Conflicts dialog."
                )));
            }
            return Ok(());
        };
        let bytes = draft_worktree(&sess.root, path)?;
        let hash = self.draft_hash(&sess.root, bytes.clone()).await?;
        let ignore = read_file(sess, path, |file| file.editor_ignore)
            .flatten()
            .ok_or_else(|| CoreError::Invalid(format!("No merge model for {path}")))?;
        let stored = store
            .get_kv(&draft_key(&sess.root, path))?
            .and_then(|value| serde_json::from_value::<DraftCheckpoint>(value).ok())
            .filter(|draft| draft.identity == identity);
        let version = match stored {
            Some(draft) => Some(
                draft
                    .versions
                    .into_iter()
                    .find(|v| v.hash == hash)
                    .ok_or_else(|| {
                        Self::preserve_worktree_error(
                            path,
                            "The saved merge draft was changed outside Rebased",
                        )
                    })?,
            ),
            None => None,
        };
        let has_editor_baseline =
            read_file(sess, path, |file| file.draft_identity.is_some()).unwrap_or(false);
        if !has_editor_baseline
            && !version
                .as_ref()
                .is_some_and(|candidate| candidate.states.is_some())
            && !self.is_pristine_conflict(&sess.repo, path, &bytes).await?
        {
            return Err(Self::preserve_worktree_error(
                path,
                "Rebased could not verify the original Git conflict text",
            ));
        }
        let mut original_model = None;
        if let Some(version) = version
            .as_ref()
            .filter(|v| v.states.is_some() && v.ignore != ignore)
        {
            let (base, left, right) = self.read_stages(&sess.repo, path, sess.reverse).await?;
            original_model = Some(MergeModel::create(
                &split_text(&String::from_utf8_lossy(&base)).lines,
                &split_text(&String::from_utf8_lossy(&left)).lines,
                &split_text(&String::from_utf8_lossy(&right)).lines,
                merge_window::ignore_from_dto(version.ignore),
            ));
        }
        update_file(sess, path, |file| -> Result<(), CoreError> {
            if let Some(open_identity) = &file.draft_identity {
                if open_identity != &identity || file.draft_hash.as_ref() != Some(&hash) {
                    return Err(CoreError::Invalid(format!(
                        "Merge conflict or worktree changed for {path}"
                    )));
                }
                return Ok(()); // In-session state remains authoritative.
            }
            if let Some(model) = original_model {
                file.model = Some(model);
            }
            file.editor_ignore = Some(ignore);
            if let (Some(version), Some(model)) = (version, file.model.as_mut()) {
                if let Some(states) = version.states {
                    let text = std::str::from_utf8(&bytes).map_err(|_| {
                        CoreError::Invalid(format!("Saved merge draft is not UTF-8: {path}"))
                    })?;
                    let split = split_text(text);
                    model.lines = split.lines;
                    if states_fit(&states, model.changes.len(), model.lines.len()) {
                        model.states = merge_window::states_from_dto(&states);
                    } else {
                        // Preserve exact bytes even when a newer app uses different hunk
                        // ranges. Discard completion flags rather than marking a wrong hunk.
                        let size = model.lines.len() as i64;
                        for state in &mut model.states {
                            state.start = state.start.min(size);
                            state.end = state.end.min(size);
                            state.resolved_left = false;
                            state.resolved_right = false;
                        }
                    }
                    model.content_modified = version.content_modified;
                    file.editor_ignore = Some(version.ignore);
                    file.was_reviewed = version.reviewed;
                    file.saved = true;
                }
            }
            file.draft_hash = Some(hash);
            file.draft_identity = Some(identity);
            Ok(())
        })
        .ok_or_else(|| CoreError::Invalid(format!("File is not part of this conflict: {path}")))?
    }

    /// A window ID can be reused for the same file. Never reuse the editor version.
    pub async fn open_editor(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<(MergeInit, u32), CoreError> {
        let sess = self.session(session_id)?;
        let version = update_file(&sess, path, |file| {
            file.editor_version = file
                .editor_version
                .checked_add(1)
                .ok_or_else(|| CoreError::Invalid("Merge editor version exhausted".into()))?;
            file.pending_ignore = None;
            Ok::<_, CoreError>(file.editor_version)
        })
        .ok_or_else(|| {
            CoreError::Invalid(format!("File is not part of this conflict: {path}"))
        })??;
        let mut init = self.open_file_merge(session_id, path).await?;
        let pristine = read_file(&sess, path, |file| {
            if file.editor_version != version {
                return Err(stale_editor(path));
            }
            Ok(!file.saved
                && !file.was_reviewed
                && file.saved_progress.is_none()
                && matches!(file.resolution, FileResolution::Unresolved)
                && file.model.as_ref().is_some_and(|model| {
                    !model.content_modified
                        && model.lines == model.sides.base
                        && model.states.iter().all(|state| {
                            !state.resolved_left && !state.resolved_right && !state.oneside
                        })
                }))
        })
        .ok_or_else(|| stale_editor(path))??;
        // A draft and a freshly prepared baseline both use MergeProgress on
        // the host. Omit only the untouched baseline so the editor can apply
        // its initial non-conflicting changes without checkpointing on mount.
        if init.settings.auto_apply && pristine {
            init.progress = None;
        }
        Ok((init, version))
    }

    /// Capture the panes the editor actually displays. Stage names alone are
    /// not Git tree revisions, and the worktree may lag the Result buffer.
    pub fn compare_editor(
        &self,
        session_id: &str,
        root: &str,
        path: &str,
        version: u32,
        mode: rebased_types::CompareMode,
        result: Option<String>,
    ) -> Result<MergeComparison, CoreError> {
        use rebased_types::CompareMode::*;
        let sess = self.session(session_id)?;
        if sess.root != Path::new(root) || version == 0 {
            return Err(stale_editor(path));
        }
        let uses_result = matches!(mode, LeftResult | BaseResult | ResultRight);
        if uses_result != result.is_some()
            || result.as_ref().is_some_and(|s| {
                s.len() as u64 > MAX_DRAFT_BYTES
                    || s.bytes().filter(|&b| b == b'\n').count() >= MAX_DRAFT_STATES
            })
        {
            return Err(CoreError::Invalid(
                "Missing, unexpected or oversized merge result".into(),
            ));
        }
        let result = result.map(|text| split_text(&text).lines);
        read_file(&sess, path, |file| {
            if file.editor_version != version {
                return Err(stale_editor(path));
            }
            let sides = &file.model.as_ref().ok_or_else(|| stale_editor(path))?.sides;
            // The session has already oriented the actual text for stash/rebase.
            let base = ("MERGE:1", &sides.base);
            let left = (
                if sess.reverse { "MERGE:3" } else { "MERGE:2" },
                &sides.left,
            );
            let right = (
                if sess.reverse { "MERGE:2" } else { "MERGE:3" },
                &sides.right,
            );
            let middle = || {
                result
                    .as_ref()
                    .map(|lines| ("MERGE:RESULT", lines))
                    .ok_or_else(|| stale_editor(path))
            };
            let ((before, old), (after, new)) = match mode {
                LeftRight => (left, right),
                BaseLeft => (base, left),
                BaseRight => (base, right),
                LeftResult => (left, middle()?),
                BaseResult => (base, middle()?),
                ResultRight => (middle()?, right),
            };
            if [old, new].iter().any(|lines| {
                lines.len() > MAX_DRAFT_STATES
                    || lines.iter().map(String::len).sum::<usize>() as u64 > MAX_DRAFT_BYTES
            }) {
                return Err(CoreError::Invalid("Merge comparison is too large".into()));
            }
            Ok(MergeComparison {
                root: root.into(),
                path: path.into(),
                before,
                after,
                old: old.clone(),
                new: new.clone(),
            })
        })
        .ok_or_else(|| stale_editor(path))?
    }

    /// Return the version the editor must acknowledge with its next snapshot.
    pub fn save_editor_settings(
        &self,
        session_id: &str,
        path: &str,
        version: u32,
        settings: &MergeSettings,
    ) -> Result<u32, CoreError> {
        let sess = self.session(session_id)?;
        update_file(&sess, path, |file| {
            if file.editor_version != version {
                return Err(stale_editor(path));
            }
            let restart = Some(settings.ignore) != file.pending_ignore.or(file.editor_ignore);
            let next = if restart {
                version
                    .checked_add(1)
                    .ok_or_else(|| CoreError::Invalid("Merge editor version exhausted".into()))?
            } else {
                version
            };
            self.save_merge_settings(settings)?;
            if restart {
                file.pending_ignore = Some(settings.ignore);
                file.editor_version = next;
            }
            Ok(next)
        })
        .ok_or_else(|| CoreError::Invalid(format!("File is not part of this conflict: {path}")))?
    }

    /// Preflight before creating a native window, whose close protocol needs a loaded editor.
    pub async fn validate_manual_merge_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<(), CoreError> {
        let sess = self.session(session_id)?;
        if !text_conflict_has_model(&sess, path)? {
            self.prepare_model(&sess, path).await?;
        }
        self.resume_draft(&sess, path).await
    }

    /// `openMerge` for one file: the `MergeInit` payload with the latest
    /// `MergeProgress` (`Save and Close` continuation). Binary and
    /// deleted/modified files are not mergeable — they go through
    /// `accept_side_quick` (IntelliJ's simple merge choice).
    pub async fn open_file_merge(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<MergeInit, CoreError> {
        let sess = self.session(session_id)?;
        if !text_conflict_has_model(&sess, path)? {
            self.prepare_model(&sess, path).await?;
        }
        self.resume_draft(&sess, path).await?;
        let (base, yours, theirs) = self.read_stages(&sess.repo, path, sess.reverse).await?;
        let base = String::from_utf8_lossy(&base).into_owned();
        let left = String::from_utf8_lossy(&yours).into_owned();
        let right = String::from_utf8_lossy(&theirs).into_owned();
        let info = sess.repo.info();
        let titles: MergeTitles = merge_window::window_titles(
            &info,
            sess.repo.git_dir(),
            &sess.repo.refs(),
            sess.context.as_ref(),
        );
        let progress = read_file(&sess, path, |f| {
            let model = f.model.as_ref().expect("merge model prepared");
            MergeProgress {
                lines: model.lines.clone(),
                states: merge_window::states_to_dto(&model.states),
                content_modified: model.content_modified,
            }
        })
        .expect("file part of session");
        let mut settings = self.merge_settings()?;
        if let Some(ignore) = read_file(&sess, path, |file| file.editor_ignore).flatten() {
            settings.ignore = ignore;
        }
        Ok(merge_window::build_merge_init(
            path,
            titles,
            &base,
            &left,
            &right,
            settings,
            self.context_lines()?,
            Some(progress),
        ))
    }

    /// The merge window's `MergeFinish` (`finish` / `flushAndClose`):
    /// applies the result lines and states, writes the work tree file
    /// unless the window was cancelled without changes, marks the file
    /// reviewed, and on `RESOLVED` / `LEFT` / `RIGHT` marks it ready.
    pub async fn save_file_progress(
        &self,
        session_id: &str,
        path: &str,
        finish: MergeFinish,
    ) -> Result<(), CoreError> {
        self.save_file_progress_with_review(session_id, path, finish, true, None, None)
            .await
            .map(|_| ())
    }

    /// Clean debounced snapshots are ignored unless acknowledging a restart.
    pub async fn save_editor_progress(
        &self,
        session_id: &str,
        path: &str,
        finish: MergeFinish,
        version: u32,
        checkpoint: bool,
    ) -> Result<bool, CoreError> {
        self.save_file_progress_with_review(
            session_id,
            path,
            finish,
            true,
            None,
            Some((version, checkpoint)),
        )
        .await
    }

    /// Stage the last result of this standalone editor, never a pathspec group.
    pub async fn stage_editor_result(
        &self,
        session_id: &str,
        path: &str,
        version: u32,
    ) -> Result<(), CoreError> {
        let sess = self.session(session_id)?;
        let expected = read_file(&sess, path, |f| {
            if f.editor_version != version
                || !f.saved
                || !matches!(f.resolution, FileResolution::Resolved(_))
            {
                return None;
            }
            let progress = f.saved_progress.as_ref()?;
            Some(join_text(&progress.lines, f.crlf).into_bytes())
        })
        .flatten()
        .ok_or_else(|| stale_editor(path))?;
        sess.source
            .check(&self.conflict_source(&sess.repo).await?, path)?;
        if draft_worktree(&sess.root, path)? != expected {
            return Err(Self::preserve_worktree_error(
                path,
                "The result was changed outside Rebased",
            ));
        }
        // The positive path is literal, and an exact directory substitution
        // must never widen it to descendants or stage a removal. The later
        // check also catches a successful Git no-op.
        let only = format!(":(top,literal){path}");
        let exclude_children = format!(":(top,exclude,literal){path}/");
        self.exec
            .run(
                Some(&sess.root),
                &[
                    "--no-literal-pathspecs",
                    "add",
                    "--ignore-removal",
                    "--",
                    &only,
                    &exclude_children,
                ],
            )
            .await?;
        let staged = self
            .exec
            .run(
                Some(&sess.root),
                &[
                    "--no-literal-pathspecs",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    &only,
                    &exclude_children,
                ],
            )
            .await?;
        let stage_zero = std::str::from_utf8(&staged.stdout)
            .ok()
            .and_then(|record| record.strip_suffix('\0'))
            .and_then(|record| record.split_once('\t'))
            .is_some_and(|(meta, selected)| {
                selected == path
                    && matches!(
                        meta.split(' ').collect::<Vec<_>>().as_slice(),
                        ["100644" | "100755", _, "0"]
                    )
            });
        if !stage_zero {
            return Err(CoreError::Invalid(format!(
                "Could not stage the reviewed file {path}. Check Git status before retrying."
            )));
        }
        Ok(())
    }

    async fn save_file_progress_with_review(
        &self,
        session_id: &str,
        path: &str,
        finish: MergeFinish,
        reviewed: bool,
        planned_start: Option<PlannedStart>,
        editor: Option<(u32, bool)>,
    ) -> Result<bool, CoreError> {
        let sess = self.session(session_id)?;
        if let Some((version, checkpoint)) = editor {
            let (active, restarting) = read_file(&sess, path, |f| {
                (f.editor_version, f.pending_ignore.is_some())
            })
            .ok_or_else(|| stale_editor(path))?;
            if version != active {
                return Err(stale_editor(path));
            }
            if checkpoint
                && finish.result == MergeResult::Cancel
                && !finish.content_modified
                && !restarting
            {
                return Ok(false);
            }
        }
        // An empty payload is reserved for explicitly discarding the buffer.
        // A real blank editor has one empty line, not zero lines.
        if finish.result == MergeResult::Cancel
            && finish.lines.is_empty()
            && finish.states.is_empty()
            && !finish.content_modified
        {
            text_conflict_has_model(&sess, path)?;
            return Ok(true);
        }
        let needs_model = read_file(&sess, path, |f| {
            f.kind == ConflictKind::Text && f.model.is_none()
        })
        .unwrap_or(false);
        if needs_model {
            self.prepare_model(&sess, path).await?;
        }
        // The reference computes `modified` against the model state before
        // applying the finish payload.
        let model_info = read_file(&sess, path, |f| {
            let model = f.model.as_ref()?;
            let modified = !finish.lines.is_empty()
                && (finish.content_modified || finish.lines.join("\n") != model.lines.join("\n"));
            Some((f.crlf, modified, f.pending_ignore.or(f.editor_ignore)))
        });
        let Some(model_info) = model_info else {
            return Err(CoreError::Invalid(format!(
                "file {path} is not part of session {session_id}"
            )));
        };
        let Some((_, modified, policy)) = model_info else {
            return Err(CoreError::Invalid(format!(
                "file {path} cannot be merged in the three-pane window (binary or deleted/modified); accept a side instead"
            )));
        };
        let unchanged = finish.result == MergeResult::Cancel
            && read_file(&sess, path, |file| {
                file.model.as_ref().is_some_and(|model| {
                    file.pending_ignore.is_none()
                        && finish.lines == model.lines
                        && finish.states == merge_window::states_to_dto(&model.states)
                })
            })
            .unwrap_or(false);
        let should_write = finish.result != MergeResult::Cancel || modified;
        let draft = if let Some((expected, open_identity, ignore, rebind)) =
            read_file(&sess, path, |file| {
                Some((
                    file.draft_hash.clone()?,
                    file.draft_identity.clone()?,
                    policy?,
                    file.saved && file.pending_ignore.is_some(),
                ))
            })
            .flatten()
        {
            if planned_start.as_ref().is_some_and(|start| !matches!(
                start,
                PlannedStart::Managed(hash, identity) if hash == &expected && identity == &open_identity
            )) {
                return Err(CoreError::Invalid(format!(
                    "A newer merge checkpoint exists: {path}"
                )));
            }
            if unchanged {
                return Ok(true); // No worktree/hash/index reads are needed for an unchanged close.
            }
            let bytes_on_disk = draft_worktree(&sess.root, path)?;
            let current = self.draft_hash(&sess.root, bytes_on_disk.clone()).await?;
            let identity = self.draft_identity(&sess, path).await?;
            if current != expected || identity.as_ref() != Some(&open_identity) {
                return Err(CoreError::Invalid(format!(
                    "The merge result for {path} or its index was changed outside Rebased; copy any edits before closing"
                )));
            }
            // Reopening uses the policy and hunk states of the checkpoint
            // matching the worktree, even if global settings have changed.
            // A clean restart must rebind an existing draft, not create one
            // from untouched conflict markers or rewrite unchanged bytes.
            let next = if should_write || rebind {
                let crlf = model_info.expect("merge model checked").0;
                let bytes = join_text(&finish.lines, crlf).into_bytes();
                if finish.lines.is_empty()
                    || bytes.len() as u64 > MAX_DRAFT_BYTES
                    || finish.states.len() > MAX_DRAFT_STATES
                {
                    return Err(CoreError::Invalid(format!(
                        "Merge draft is too large or empty: {path}"
                    )));
                }
                let hash = if should_write {
                    self.draft_hash(&sess.root, bytes).await?
                } else if bytes == bytes_on_disk {
                    expected.clone()
                } else {
                    return Err(Self::preserve_worktree_error(
                        path,
                        "Saved merge draft content does not match the editor",
                    ));
                };
                Some(DraftVersion {
                    hash,
                    ignore,
                    states: Some(finish.states.clone()),
                    content_modified: finish.content_modified,
                    reviewed,
                })
            } else {
                None
            };
            Some((expected, bytes_on_disk, open_identity, next))
        } else {
            if matches!(planned_start, Some(PlannedStart::Managed(..)))
                || (should_write && sess.managed_merge)
            {
                return Err(Self::preserve_worktree_error(
                    path,
                    "No verified Merge Window baseline is available",
                ));
            }
            None
        };
        // A rebase or stash/shelf editor has no durable draft identity. Do not
        // bless whatever bytes happen to be on disk at the next debounce.
        let transient_before = if draft.is_none() && should_write {
            let before = match planned_start {
                Some(PlannedStart::Worktree(bytes)) => bytes,
                Some(PlannedStart::Managed(..)) => return Err(stale_editor(path)),
                None => {
                    // The last accepted result, including its original line
                    // endings, is the new baseline until the next save/revert.
                    let saved = read_file(&sess, path, |file| {
                        if !file.saved {
                            return None;
                        }
                        let progress = file.saved_progress.as_ref()?;
                        Some(join_text(&progress.lines, file.crlf).into_bytes())
                    })
                    .flatten();
                    if let Some(bytes) = saved {
                        bytes
                    } else {
                        let PlannedStart::Worktree(bytes) =
                            self.opening_baseline(&sess, path).await?
                        else {
                            return Err(stale_editor(path));
                        };
                        bytes
                    }
                }
            };
            sess.source
                .check(&self.conflict_source(&sess.repo).await?, path)?;
            Some(before)
        } else {
            None
        };
        // Apply the payload and save, under one lock.
        {
            let mut st = sess.state.lock().expect("conflicts session state");
            let Some(f) = st.files.iter_mut().find(|x| x.path == path) else {
                return Err(CoreError::Invalid(format!(
                    "file {path} is not part of session {session_id}"
                )));
            };
            if let Some((expected, bytes_on_disk, _, _)) = &draft {
                // Another callback may have advanced this session while Git was running.
                if f.draft_hash.as_ref() != Some(expected) {
                    return Err(CoreError::Invalid(format!(
                        "A newer merge checkpoint exists: {path}"
                    )));
                }
                let latest = draft_worktree(&sess.root, path)?;
                if &latest != bytes_on_disk {
                    return Err(CoreError::Invalid(format!(
                        "The working tree changed while saving {path}"
                    )));
                }
            }
            let Some(model) = f.model.as_mut() else {
                return Err(CoreError::Invalid(format!(
                    "file {path} has no merge model"
                )));
            };
            if editor.is_some_and(|(version, _)| version != f.editor_version) {
                return Err(stale_editor(path));
            }
            if policy != f.pending_ignore.or(f.editor_ignore)
                || (!reviewed && f.pending_ignore.is_some())
            {
                return Err(CoreError::Invalid(format!(
                    "Merge settings changed for {path}; reopen the merge editor"
                )));
            }
            let changes = f.pending_ignore.map(|ignore| {
                let sides = &model.sides;
                rebased_merge::model::build_merge_changes(
                    &sides.base,
                    &sides.left,
                    &sides.right,
                    merge_window::ignore_from_dto(ignore),
                )
            });
            if !finish.lines.is_empty()
                && !states_fit(
                    &finish.states,
                    changes.as_ref().unwrap_or(&model.changes).len(),
                    finish.lines.len(),
                )
            {
                return Err(CoreError::Invalid(format!("Merge hunks no longer match the editor settings for {path}; copy your edits before reopening")));
            }
            if let Some((expected, before, identity, Some(next))) = draft {
                let store = self.store.as_ref().expect("managed draft has store");
                let key = draft_key(&sess.root, path);
                let previous = store
                    .get_kv(&key)?
                    .and_then(|value| serde_json::from_value::<DraftCheckpoint>(value).ok())
                    .filter(|record| record.identity == identity)
                    .and_then(|record| record.versions.into_iter().find(|v| v.hash == expected));
                if !should_write
                    && !previous
                        .as_ref()
                        .is_some_and(|v| v.states.is_some() && Some(v.ignore) == f.editor_ignore)
                {
                    return Err(Self::preserve_worktree_error(
                        path,
                        "Saved merge draft metadata changed",
                    ));
                }
                let hash = next.hash.clone();
                // Persist both possibilities before writing. On interruption the
                // working-tree hash selects the previous or next checkpoint.
                let mut versions = vec![next];
                if hash != expected {
                    versions.push(previous.unwrap_or(DraftVersion {
                        hash: expected,
                        ignore: versions[0].ignore,
                        states: None,
                        content_modified: false,
                        reviewed: false,
                    }));
                }
                store.set_kv(
                    &key,
                    serde_json::to_value(DraftCheckpoint { identity, versions })
                        .map_err(|error| CoreError::Other(error.to_string()))?,
                )?;
                if should_write {
                    let content = join_text(&finish.lines, f.crlf);
                    replace_draft(&sess.root, &f.path, &before, content.as_bytes())?;
                }
                f.draft_hash = Some(hash);
                f.saved = true;
            } else if should_write {
                let content = join_text(
                    if finish.lines.is_empty() {
                        &model.lines
                    } else {
                        &finish.lines
                    },
                    f.crlf,
                );
                let before = transient_before
                    .as_deref()
                    .ok_or_else(|| stale_editor(path))?;
                replace_draft(&sess.root, &f.path, before, content.as_bytes())?;
                f.saved = true;
            }
            if !finish.lines.is_empty() {
                if let Some(changes) = changes {
                    model.changes = changes;
                    f.editor_ignore = f.pending_ignore.take();
                }
                model.lines = finish.lines.clone();
                model.states = merge_window::states_from_dto(&finish.states);
                model.content_modified = finish.content_modified;
            }
            f.was_reviewed = reviewed;
            f.saved_progress = Some(MergeProgress {
                lines: model.lines.clone(),
                states: merge_window::states_to_dto(&model.states),
                content_modified: model.content_modified,
            });
            if finish.result != MergeResult::Cancel {
                f.resolution = FileResolution::Resolved(finish.result);
            }
        }
        Ok(true)
    }

    // ------------------------------------------------------------ dialog actions

    async fn opening_baseline(
        &self,
        sess: &ConflictSession,
        path: &str,
    ) -> Result<PlannedStart, CoreError> {
        let bytes = draft_worktree(&sess.root, path)?;
        let hash = self.draft_hash(&sess.root, bytes.clone()).await?;
        // Rebase and stash may have an original AUTO_MERGE tree.
        // Also reject edits made before the session when it exists.
        // A shelf applied with git apply --3way has no such tree.
        let has_original = sess.source.operation == OngoingOperation::Rebase
            || loose_auto_merge_ref(sess.repo.git_dir())?.is_some();
        if sess.opening_hashes.get(path) != Some(&hash)
            || (has_original && !self.is_pristine_conflict(&sess.repo, path, &bytes).await?)
        {
            return Err(CoreError::Invalid(format!(
                "The working tree changed for {path}. Keep your edits and review the file before continuing."
            )));
        }
        Ok(PlannedStart::Worktree(bytes))
    }

    /// "Resolve All Simple Conflicts": applies non-conflicting changes and
    /// resolves simple conflicts in every unresolved mergeable file via
    /// `MergeModel::resolve_all_changes_automatically` (never
    /// `git merge-file`).
    pub async fn resolve_all_simple(
        &self,
        session_id: &str,
    ) -> Result<ResolveSimpleSummary, CoreError> {
        let sess = self.session(session_id)?;
        sess.repo.refresh().await?;
        let live: Vec<String> = sess
            .repo
            .status()
            .conflicts
            .iter()
            .map(|c| c.path.clone())
            .collect();
        let source = self.conflict_source(&sess.repo).await?;
        let resolved_before: usize = {
            let mut st = sess.state.lock().expect("conflicts session state");
            st.resolve_pressed_once = true;
            st.files
                .iter()
                .filter_map(|f| f.model.as_ref())
                .map(|m| m.resolved_count())
                .sum()
        };
        // Files that still have conflicts and are not fully resolved.
        let targets: Vec<String> = {
            let st = sess.state.lock().expect("conflicts session state");
            st.files
                .iter()
                .filter(|f| {
                    live.contains(&f.path)
                        && !f.model.as_ref().is_some_and(|m| m.unresolved().is_empty())
                })
                .map(|f| f.path.clone())
                .collect()
        };
        let mut planned = Vec::new();
        for path in targets {
            sess.source.check(&source, &path)?;
            // Rebuild after revert; binary and deleted/modified paths stay
            // available through their explicit "accept a side" actions.
            match read_file(&sess, &path, |f| (f.kind, f.model.is_none())) {
                Some((ConflictKind::Text, true)) => self.prepare_model(&sess, &path).await?,
                Some((ConflictKind::Text, false)) => {}
                _ => continue,
            }
            let candidate = || {
                read_file(&sess, &path, |file| {
                    let mut model = file.model.clone()?;
                    model.resolve_all_changes_automatically().then(|| {
                        (
                            MergeFinish {
                                result: MergeResult::Cancel,
                                lines: model.lines,
                                states: merge_window::states_to_dto(&model.states),
                                content_modified: model.content_modified,
                            },
                            file.draft_hash
                                .clone()
                                .zip(file.draft_identity.clone())
                                .map(|(hash, id)| PlannedStart::Managed(hash, id)),
                        )
                    })
                })
                .flatten()
            };
            let Some(mut planned_file) = candidate() else {
                continue;
            };
            if sess.managed_merge {
                // Preflight every would-be write before changing any file.
                // If recovery loaded a newer model, plan from that snapshot.
                self.resume_draft(&sess, &path).await?;
                let Some(current) = candidate() else {
                    continue;
                };
                planned_file = current;
            } else {
                planned_file.1 = Some(self.opening_baseline(&sess, &path).await?);
            }
            planned.push((path, planned_file));
        }
        let current = self.conflict_source(&sess.repo).await?;
        for (path, _) in &planned {
            sess.source.check(&current, path)?;
        }
        for (written, (path, (finish, planned_start))) in planned.into_iter().enumerate() {
            let result = self
                .save_file_progress_with_review(
                    session_id,
                    &path,
                    finish,
                    false,
                    planned_start,
                    None,
                )
                .await;
            if let Err(error) = result {
                if written == 0 {
                    return Err(error);
                }
                // An external edit can still race the guarded writes after
                // preflight. Be explicit about files already saved.
                return Err(CoreError::Other(format!(
                    "Automatically saved {written} file(s) before stopping: {error}"
                )));
            }
        }
        let (resolved, unresolved, files_with_unresolved, status) = {
            let mut st = sess.state.lock().expect("conflicts session state");
            let mut resolved = 0usize;
            let mut unresolved = 0usize;
            let mut files_with_unresolved = 0usize;
            for f in &st.files {
                let Some(model) = f.model.as_ref() else {
                    continue;
                };
                resolved += model.resolved_count();
                let left = model.unresolved().len();
                unresolved += left;
                if left > 0 {
                    files_with_unresolved += 1;
                }
            }
            let by_auto = resolved.saturating_sub(resolved_before);
            let status = if by_auto == 0 {
                "No conflicts were resolved automatically".to_string()
            } else if unresolved == 0 {
                "All conflicts were resolved automatically".to_string()
            } else {
                let resolved_text = if by_auto == 1 {
                    "1 conflict resolved.".to_string()
                } else {
                    format!("{by_auto} conflicts resolved.")
                };
                let remaining_text = if unresolved == 1 {
                    "1 conflict in 1 file still requires attention".to_string()
                } else if files_with_unresolved == 1 {
                    format!("{unresolved} conflicts in 1 file still require attention")
                } else {
                    format!(
                        "{unresolved} conflicts in {files_with_unresolved} files still require attention"
                    )
                };
                format!("{resolved_text} {remaining_text}")
            };
            st.status = status.clone();
            (by_auto, unresolved, files_with_unresolved, status)
        };
        Ok(ResolveSimpleSummary {
            resolved,
            remaining_conflicts: unresolved,
            remaining_files: files_with_unresolved,
            status,
        })
    }

    /// The dialog's inline "Accept Yours / Accept Theirs" (`accept`):
    /// mergeable files take the side through their `MergeModel` (Yours is
    /// the left pane, already swapped during a rebase); binary and
    /// deleted/modified files go through git (`checkout --ours/--theirs` +
    /// `add`, or `rm`), honoring the reversal.
    pub async fn accept_side_quick(
        &self,
        session_id: &str,
        paths: &[&str],
        side: Side,
    ) -> Result<(), CoreError> {
        let sess = self.session(session_id)?;
        sess.repo.refresh().await?;
        let live: HashMap<String, Change> = sess
            .repo
            .status()
            .conflicts
            .into_iter()
            .map(|c| (c.path.clone(), c))
            .collect();
        let mut planned = Vec::new();
        let mut take = Vec::new();
        let mut remove = Vec::new();
        let current = self.conflict_source(&sess.repo).await?;
        for &path in paths {
            let Some(kind) = read_file(&sess, path, |f| f.kind) else {
                continue; // A path outside this session can never be an action target.
            };
            let Some(c) = live.get(path) else {
                // Keep a no-op for a single already resolved path, but never
                // accept a subset when a multi-row request has gone stale.
                if paths.len() == 1 {
                    return Ok(());
                }
                return Err(CoreError::Invalid(format!(
                    "The conflict changed for {path}. Refresh the Conflicts dialog."
                )));
            };
            sess.source.check(&current, path)?;
            let observed = if sess.managed_merge {
                None
            } else {
                Some(self.opening_baseline(&sess, path).await?)
            };
            if kind == ConflictKind::Text {
                // Preflight all text files, even if a different path is first.
                self.validate_manual_merge_file(session_id, path).await?;
                let (finish, baseline) = read_file(&sess, path, |f| {
                    if f.saved && f.was_reviewed {
                        return None;
                    }
                    let mut model = f.model.clone()?;
                    model.accept_revision_for_side(m_side(side));
                    let finish = MergeFinish {
                        result: side_result(side),
                        states: merge_window::states_to_dto(&model.states),
                        lines: model.lines,
                        content_modified: model.content_modified,
                    };
                    let baseline = f.draft_hash.clone().zip(f.draft_identity.clone())
                        .map(|(hash, id)| PlannedStart::Managed(hash, id)).or(observed);
                    Some((finish, baseline))
                })
                .flatten()
                .ok_or_else(|| {
                    CoreError::Invalid(format!("Review the saved draft for {path} in the Merge window before replacing it."))
                })?;
                planned.push((path, finish, baseline));
            } else {
                // These choices use Git directly, without a Merge draft. A
                // binary result may be much larger than a text checkpoint.
                if sess.managed_merge {
                    // A rename/rename can legitimately leave the DD source
                    // absent. Do not infer permission to stage from absence.
                    let bytes = conflict_file(&sess.root, path)
                        .and_then(|file| std::fs::read(file).map_err(CoreError::from))
                        .map_err(|err| CoreError::Invalid(format!(
                            "Cannot verify the worktree file for {path}: {err}. Review the conflict manually, stage only the intended paths, then refresh Conflicts."
                        )))?;
                    if !self.is_pristine_conflict(&sess.repo, path, &bytes).await? {
                        return Err(Self::preserve_worktree_error(
                            path,
                            "Rebased could not verify the original Git conflict",
                        ));
                    }
                }
                let xy = xy_of(c);
                let deleted = match side {
                    Side::Left => yours_deleted(&xy, sess.reverse),
                    Side::Right => theirs_deleted(&xy, sess.reverse),
                };
                if deleted {
                    remove.push(path.to_owned());
                } else {
                    take.push(path.to_owned());
                }
            }
        }
        // Reading drafts and binary blobs can take time; check the selected
        // rows again before any mixed batch starts writing.
        let current = self.conflict_source(&sess.repo).await?;
        for path in paths {
            if sess.source.stages.contains_key(*path) {
                sess.source.check(&current, path)?;
            }
        }
        let text_count = planned.len();
        for (written, (path, finish, baseline)) in planned.into_iter().enumerate() {
            if let Err(error) = self
                .save_file_progress_with_review(session_id, path, finish, true, baseline, None)
                .await
            {
                if written == 0 {
                    return Err(error);
                }
                return Err(CoreError::Other(format!(
                    "Accepted {written} file(s) before stopping: {error}"
                )));
            }
        }
        let partial = |completed: usize, error: CoreError| {
            CoreError::Other(format!(
            "Accepted {completed} file(s) before the Git step failed. Some other selected paths may have changed; check status before retrying: {error}"
        ))
        };
        if !take.is_empty() {
            // checkout --<side> + add, like acceptSide of gitOps.ts.
            let git_side = merge_window::accept_git_side(side == Side::Left, sess.reverse);
            let checkout = format!("--{git_side}");
            self.exec
                .run_with(
                    Some(&sess.root),
                    &[
                        "--literal-pathspecs",
                        "checkout",
                        &checkout,
                        "--pathspec-from-file=-",
                        "--pathspec-file-nul",
                    ],
                    ExecOptions {
                        input: Some(nul_list(&take)),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| partial(text_count, e))?;
            self.add_files(&sess.root, &take)
                .await
                .map_err(|e| partial(text_count, e))?;
        }
        if !remove.is_empty() {
            self.exec
                .run_with(
                    Some(&sess.root),
                    &[
                        "--literal-pathspecs",
                        "rm",
                        "-q",
                        "-f",
                        "--pathspec-from-file=-",
                        "--pathspec-file-nul",
                    ],
                    ExecOptions {
                        input: Some(nul_list(&remove)),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| partial(text_count + take.len(), e))?;
        }
        for path in take.iter().chain(remove.iter()) {
            update_file(&sess, path, |f| {
                f.was_reviewed = true;
                f.saved = true;
                f.resolution = FileResolution::Resolved(side_result(side));
            });
        }
        Ok(())
    }

    /// A saved draft can be discarded only while it is still the exact file
    /// we wrote. Resolve every path and the source bytes before the first reset.
    pub async fn revert_resolution(
        &self,
        session_id: &str,
        paths: &[&str],
    ) -> Result<(), CoreError> {
        let sess = self.session(session_id)?;
        let source = self.conflict_source(&sess.repo).await?;
        let mut plan = Vec::new();
        for &path in paths {
            let Some((saved, expected)) = read_file(&sess, path, |f| {
                let model = f.model.as_ref()?;
                Some((f.saved, join_text(&model.lines, f.crlf).into_bytes()))
            })
            .flatten() else {
                continue;
            };
            // The service historically ignores a single externally staged file.
            if paths.len() == 1 && !source.stages.contains_key(path) {
                continue;
            }
            sess.source.check(&source, path)?;
            let replacement = if saved {
                if sess.managed_merge {
                    self.resume_draft(&sess, path).await?;
                }
                if draft_worktree(&sess.root, path)? != expected {
                    return Err(CoreError::Invalid(format!(
                        "The draft for {path} changed outside Rebased. Review it before reverting."
                    )));
                }
                // checkout -m generates different labels, which would fail
                // the verified baseline on reopen. Use Git's exact original.
                let original = self
                    .original_conflict(&sess.repo, path)
                    .await?
                    .filter(|b| b.len() as u64 <= MAX_DRAFT_BYTES)
                    .ok_or_else(|| {
                        CoreError::Invalid(format!(
                            "Cannot verify the original conflict for {path}. The draft was kept."
                        ))
                    })?;
                if !sess.managed_merge
                    && sess.opening_hashes.get(path)
                        != Some(&self.draft_hash(&sess.root, original.clone()).await?)
                {
                    return Err(CoreError::Invalid(format!(
                        "The original conflict changed for {path}. The draft was kept."
                    )));
                }
                Some((expected, original))
            } else {
                None
            };
            plan.push((path, replacement));
        }
        let current = self.conflict_source(&sess.repo).await?;
        for (path, _) in &plan {
            sess.source.check(&current, path)?;
        }
        let mut st = sess.state.lock().expect("conflicts session state");
        for (path, replacement) in plan {
            let Some(f) = st.files.iter_mut().find(|f| f.path == path) else {
                continue;
            };
            if f.saved != replacement.is_some() {
                return Err(CoreError::Invalid(format!(
                    "The draft changed for {path}. Refresh Conflicts."
                )));
            }
            if let Some((before, original)) = replacement {
                replace_draft(&sess.root, path, &before, &original)?;
                if sess.managed_merge {
                    if let Some(store) = &self.store {
                        store.set_kv(&draft_key(&sess.root, path), serde_json::Value::Null)?;
                    }
                }
            }
            f.model = None;
            f.pending_ignore = None;
            f.saved_progress = None;
            f.draft_hash = None;
            f.draft_identity = None;
            f.was_reviewed = false;
            f.saved = false;
            f.resolution = FileResolution::Unresolved;
        }
        st.status.clear();
        Ok(())
    }

    /// "Accept and Finish" (`finishResolution`): every fully resolved file
    /// is staged with `git add`; partially merged results are discarded and
    /// the original conflicts restored. When nothing is left
    /// and a merge / rebase / cherry-pick / revert is in progress (and the
    /// conflicts are not from a Stash / Shelf restore), the operation is
    /// continued: `git commit --no-edit` or `<op> --continue` with
    /// `GIT_EDITOR=':'`.
    pub async fn accept_and_finish(
        &self,
        session_id: &str,
    ) -> Result<FinishSessionOutcome, CoreError> {
        let sess = self.session(session_id)?;
        sess.repo.refresh().await?;
        let source = self.verify_finish_scope(&sess).await?;
        for path in source.stages.keys() {
            sess.source.check(&source, path)?;
        }
        let mut add: Vec<String> = Vec::new();
        let mut restore: Vec<String> = Vec::new();
        {
            let st = sess.state.lock().expect("conflicts session state");
            for f in &st.files {
                if !source.stages.contains_key(&f.path) {
                    continue; // Already resolved through git.
                }
                let Some(model) = &f.model else {
                    continue; // The reference skips files without a model.
                };
                if model.unresolved().is_empty() {
                    add.push(f.path.clone());
                } else if f.saved {
                    restore.push(f.path.clone());
                }
            }
        }
        // Verify the exact working bytes even for non-persistent contexts
        // such as a rebase. Never stage a later external edit implicitly.
        for path in add.iter().chain(&restore) {
            if read_file(&sess, path, |f| f.draft_identity.is_some()).unwrap_or(false) {
                self.resume_draft(&sess, path).await?;
            }
            let expected = read_file(&sess, path, |f| {
                f.model.as_ref().map(|m| join_text(&m.lines, f.crlf))
            })
            .flatten()
            .ok_or_else(|| CoreError::Invalid(format!("The conflict changed for {path}")))?;
            if draft_worktree(&sess.root, path)? != expected.as_bytes() {
                return Err(Self::preserve_worktree_error(
                    path,
                    "The result was changed outside Rebased",
                ));
            }
        }
        if !restore.is_empty() {
            self.revert_resolution(
                session_id,
                &restore.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await?;
        }
        if !add.is_empty() {
            let now = self.verify_finish_scope(&sess).await?;
            for path in &add {
                sess.source.check(&now, path)?;
            }
            self.add_files(&sess.root, &add).await?;
        }
        sess.repo.refresh().await?;
        let mut remaining = sess.repo.status().conflicts.len();
        let mut completed_operation = false;
        if remaining == 0 && sess.context.is_none() {
            let now = self.verify_finish_scope(&sess).await?;
            if !now.stages.is_empty() {
                return Err(CoreError::Invalid(
                    "Conflicts changed after staging. Close and reopen Conflicts.".into(),
                ));
            }
            let op = now.operation;
            let args: &[&str] = match op {
                OngoingOperation::Merge => &["commit", "--no-edit"],
                OngoingOperation::Rebase => &["rebase", "--continue"],
                OngoingOperation::CherryPick => &["cherry-pick", "--continue"],
                OngoingOperation::Revert => &["revert", "--continue"],
                _ => &[],
            };
            if !args.is_empty() {
                let out = self
                    .exec
                    .run_with(
                        Some(&sess.root),
                        args,
                        ExecOptions {
                            env: std::collections::HashMap::from([(
                                "GIT_EDITOR".to_string(),
                                ":".to_string(),
                            )]),
                            allow_failure: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                completed_operation = out.exit_code == 0;
                // A rebase / cherry-pick may stop again at the next commit.
                sess.repo.refresh().await?;
                remaining = sess.repo.status().conflicts.len();
                if remaining > 0 {
                    return Err(CoreError::Invalid("Git stopped at the next conflict. Close and reopen Conflicts to review it.".into()));
                }
                if !completed_operation || sess.repo.detect_operation() == op {
                    return Err(CoreError::Invalid("Git did not finish the operation. Check the staged resolutions and Git status before continuing.".into()));
                }
            }
        }
        Ok(FinishSessionOutcome {
            resolved_files: add,
            restored_files: restore,
            remaining_conflicts: remaining,
            completed_operation,
        })
    }

    // ------------------------------------------------------------ git helpers

    /// `addFiles` of gitOps.ts: `git add -f --pathspec-from-file=-
    /// --pathspec-file-nul` with a NUL-separated path list.
    async fn add_files(&self, root: &Path, paths: &[String]) -> Result<(), CoreError> {
        self.exec
            .run_with(
                Some(root),
                &[
                    "--literal-pathspecs",
                    "add",
                    "-f",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                ExecOptions {
                    input: Some(nul_list(paths)),
                    ..Default::default()
                },
            )
            .await?;
        Ok(())
    }
}

/// `nulList` of gitOps.ts: paths joined with trailing NUL separators.
fn nul_list(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in paths {
        out.extend_from_slice(p.as_bytes());
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::ShellEnv;
    use rebased_types::merge::{
        ChangeState as DChangeState, HighlightMode, IgnorePolicy as DIgnorePolicy, TitlePart,
    };
    use rebased_types::{AppSettings, ThemeMode};
    use std::ffi::OsString;
    use std::fs;

    // ------------------------------------------------------------ scaffolding

    /// Unique temp dir; removed on drop (no `rm -rf`, no leftover state).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .subsec_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "rebased-core-conflicts-{tag}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir.canonicalize().unwrap())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    fn test_executor() -> GitExecutor {
        GitExecutor::new(
            AppSettings {
                git_path: None,
                theme_mode: ThemeMode::Auto,
                console_line_limit: 1000,
                ..AppSettings::default()
            },
            ShellEnv {
                path: OsString::from("/usr/bin:/bin"),
                ssh_auth_sock: None,
                gnupg_home: None,
            },
        )
    }

    /// Runs git through std directly (independent of the code under test).
    fn git(dir: &Path, args: &[&str]) {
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
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Runs git expecting a conflict (non-zero exit).
    fn git_conflict(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(!out.status.success(), "git {args:?} unexpectedly succeeded");
    }

    fn read_file_bytes(dir: &Path, rel: &str) -> Vec<u8> {
        fs::read(dir.join(rel)).unwrap()
    }

    fn open_repo(exec: &GitExecutor, dir: &Path) -> Arc<Repository> {
        let git_dir = dir.join(".git");
        Arc::new(Repository::new(
            exec.clone(),
            dir.to_path_buf(),
            git_dir.clone(),
            git_dir,
        ))
    }

    fn service(exec: &GitExecutor) -> ConflictsService {
        ConflictsService::new(exec.clone(), None)
    }

    fn commit_all(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-m", message]);
    }

    fn only_row(snapshot: &ConflictSessionSnapshot) -> &ConflictRow {
        assert_eq!(snapshot.rows.len(), 1);
        &snapshot.rows[0]
    }

    /// Asserts two change-state lists match on the resolved flags and
    /// marks `state` (start, end) by resolved pair comparison.
    fn assert_states_resolved(actual: &[DChangeState], expected: &[(bool, bool)]) {
        let flags: Vec<(bool, bool)> = actual
            .iter()
            .map(|s| (s.resolved_left, s.resolved_right))
            .collect();
        assert_eq!(&flags, expected);
    }

    // ------------------------------------------------------------ test repos

    /// A `git merge` with one CRLF text file holding three regions:
    /// a modified line only ours touched, a word-level conflict both
    /// sides changed in different words, and a hard conflict.
    fn merge_crlf_repo(dir: &Path) {
        merge_crlf_files_repo(dir, &["f.txt"]);
    }

    fn merge_crlf_files_repo(dir: &Path, paths: &[&str]) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        for path in paths {
            fs::write(
                dir.join(path),
                b"intro\r\nx = 1\r\nsize = 10 x 20\r\nmid\r\ncolor = red\r\ntail\r\n",
            )
            .unwrap();
        }
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        for path in paths {
            fs::write(
                dir.join(path),
                b"intro\r\nx = 1\r\nsize = 10 x 40\r\nmid\r\ncolor = green\r\ntail\r\n",
            )
            .unwrap();
        }
        commit_all(dir, "feature work");
        git(dir, &["checkout", "main"]);
        for path in paths {
            fs::write(
                dir.join(path),
                b"intro-main\r\nx = 1\r\nsize = 30 x 20\r\nmid\r\ncolor = blue\r\ntail\r\n",
            )
            .unwrap();
        }
        commit_all(dir, "main work");
        git_conflict(dir, &["merge", "-m", "merge feature", "feature"]);
    }

    /// A `git rebase` of feature onto main with one hard conflict.
    fn rebase_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("f.txt"), b"a\nb\nc\n").unwrap();
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("f.txt"), b"a\nX\nc\n").unwrap();
        commit_all(dir, "feat");
        git(dir, &["checkout", "main"]);
        fs::write(dir.join("f.txt"), b"a\nY\nc\n").unwrap();
        commit_all(dir, "onto");
        git(dir, &["checkout", "feature"]);
        git_conflict(dir, &["rebase", "main"]);
    }

    /// A `git merge` with two hard conflicts (Save and Close flow).
    fn merge_two_conflicts_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("f.txt"), b"l1\nl2\nl3\nl4\nl5\n").unwrap();
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("f.txt"), b"l1\nF2\nl3\nF4\nl5\n").unwrap();
        commit_all(dir, "feature work");
        git(dir, &["checkout", "main"]);
        fs::write(dir.join("f.txt"), b"l1\nM2\nl3\nM4\nl5\n").unwrap();
        commit_all(dir, "main work");
        git_conflict(dir, &["merge", "-m", "merge feature", "feature"]);
    }

    /// A `git merge` with a binary conflict, a modify/delete conflict and
    /// a text conflict.
    fn binary_deleted_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("bin.dat"), b"\x00\x01BIN-base\x02").unwrap();
        fs::write(dir.join("del.txt"), b"t\n").unwrap();
        fs::write(dir.join("t.txt"), b"text\n").unwrap();
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("bin.dat"), b"\x00\x01BIN-feature\x03").unwrap();
        git(dir, &["rm", "-q", "del.txt"]);
        fs::write(dir.join("t.txt"), b"text from feature\n").unwrap();
        commit_all(dir, "feature work");
        git(dir, &["checkout", "main"]);
        fs::write(dir.join("bin.dat"), b"\x00\x01BIN-main\x04").unwrap();
        fs::write(dir.join("del.txt"), b"d2\n").unwrap();
        // Main must touch t.txt too, otherwise it merges cleanly.
        fs::write(dir.join("t.txt"), b"text from main\n").unwrap();
        commit_all(dir, "main work");
        git_conflict(dir, &["merge", "-m", "merge feature", "feature"]);
    }

    /// A `git stash pop` conflict: no ongoing operation, ours (:2) is the
    /// committed state, theirs (:3) is the stashed change.
    fn stash_pop_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("f.txt"), b"a\nb\nc\n").unwrap();
        commit_all(dir, "base");
        fs::write(dir.join("f.txt"), b"a\nSTASH\nc\n").unwrap();
        git(dir, &["stash", "push", "-m", "wip"]);
        fs::write(dir.join("f.txt"), b"a\nCOMMITTED\nc\n").unwrap();
        commit_all(dir, "committed");
        git_conflict(dir, &["stash", "pop"]);
    }

    fn stash_context() -> SessionContext {
        SessionContext {
            description: "Uncommitted changes from the stash".to_string(),
            left_title: vec![TitlePart {
                text: "Uncommitted changes from the stash".to_string(),
                bold: None,
            }],
            right_title: vec![TitlePart {
                text: "Uncommitted changes".to_string(),
                bold: None,
            }],
            reverse: true,
        }
    }

    // ------------------------------------------------------------ tests

    #[tokio::test]
    async fn merge_session_auto_resolves_then_finishes_with_crlf_and_merge_commit() {
        let dir = TempDir::new("merge-crlf");
        merge_crlf_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert_eq!(snapshot.text, "Merging branch feature into branch main");
        assert_eq!(snapshot.yours, "Yours (main)");
        assert_eq!(snapshot.theirs, "Theirs (feature)");
        let row = only_row(&snapshot);
        assert_eq!(row.path, "f.txt");
        assert_eq!(row.kind, ConflictKind::Text);
        assert!(!row.resolved);
        assert!(row.mergeable);
        assert_eq!(row.badge, Some((0, 3)));
        assert!(snapshot.can_resolve_automatically);
        assert!(!snapshot.can_finish);

        // "Resolve All Simple Conflicts": the only-left change and the
        // word-level conflict resolve, the hard conflict remains.
        let summary = svc.resolve_all_simple(&snapshot.session_id).await.unwrap();
        assert_eq!(summary.resolved, 2);
        assert_eq!(summary.remaining_conflicts, 1);
        assert_eq!(summary.remaining_files, 1);
        assert_eq!(
            summary.status,
            "2 conflicts resolved. 1 conflict in 1 file still requires attention"
        );
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(snapshot.show_resolved_group);
        assert!(!only_row(&snapshot).resolved);
        assert!(!snapshot.can_finish);

        // The three-pane window payload: ours (:2) on the left.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        assert_eq!(
            init.base,
            "intro\r\nx = 1\r\nsize = 10 x 20\r\nmid\r\ncolor = red\r\ntail\r\n"
        );
        assert_eq!(
            init.left,
            "intro-main\r\nx = 1\r\nsize = 30 x 20\r\nmid\r\ncolor = blue\r\ntail\r\n"
        );
        assert_eq!(
            init.right,
            "intro\r\nx = 1\r\nsize = 10 x 40\r\nmid\r\ncolor = green\r\ntail\r\n"
        );
        assert!(init.iterative);
        assert_eq!(init.file_name, "f.txt");
        assert_eq!(init.settings, merge_window::default_merge_settings());
        assert_eq!(init.context_lines, 4);
        // "Changes from <b>main</b>" / "Changes from <b>feature</b>".
        assert_eq!(
            init.titles.left,
            vec![
                TitlePart {
                    text: "Changes from ".to_string(),
                    bold: None
                },
                TitlePart {
                    text: "main".to_string(),
                    bold: Some(true)
                },
            ]
        );
        assert_eq!(
            init.titles.right,
            vec![
                TitlePart {
                    text: "Changes from ".to_string(),
                    bold: None
                },
                TitlePart {
                    text: "feature".to_string(),
                    bold: Some(true)
                },
            ]
        );
        // Continuation state: the two auto-resolved changes are applied.
        let progress = init.progress.unwrap();
        assert_eq!(
            progress.lines,
            vec![
                "intro-main".to_string(),
                "x = 1".to_string(),
                "size = 30 x 40".to_string(),
                "mid".to_string(),
                "color = red".to_string(),
                "tail".to_string(),
                String::new(),
            ]
        );
        assert_states_resolved(
            &progress.states,
            &[(true, true), (true, true), (false, false)],
        );
        assert!(progress.content_modified);

        // Frontend: accept the left side of the hard conflict ("color").
        let mut lines = progress.lines.clone();
        let mut states = progress.states.clone();
        let color = states
            .iter()
            .position(|s| !s.resolved_left || !s.resolved_right)
            .expect("one unresolved change");
        assert_eq!(lines[states[color].start as usize], "color = red");
        lines[states[color].start as usize] = "color = blue".to_string();
        states[color].resolved_left = true;
        states[color].resolved_right = true;
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Resolved,
                lines,
                states,
                content_modified: true,
            },
        )
        .await
        .unwrap();

        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        let row = only_row(&snapshot);
        assert_eq!(row.badge, Some((3, 3)));
        assert!(row.resolved);
        assert!(row.reviewed);
        assert!(snapshot.can_finish);
        assert!(snapshot.all_resolved_and_reviewed);
        assert!(!snapshot.can_resolve_automatically);

        // Accept and Finish: staged, merged, CRLF and the trailing
        // newline preserved, merge commit created.
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["f.txt".to_string()]);
        assert!(outcome.restored_files.is_empty());
        assert_eq!(outcome.remaining_conflicts, 0);
        assert!(outcome.completed_operation);
        assert_eq!(
            read_file_bytes(&dir, "f.txt"),
            b"intro-main\r\nx = 1\r\nsize = 30 x 40\r\nmid\r\ncolor = blue\r\ntail\r\n"
        );
        assert_eq!(
            git_out(&dir, &["log", "-1", "--format=%s"]),
            "merge feature"
        );
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), "");
        assert!(svc.end_session(&snapshot.session_id));
    }

    #[tokio::test]
    async fn rebase_reverses_yours_and_theirs_stages() {
        let dir = TempDir::new("rebase-reverse");
        rebase_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        // During a rebase git's "ours" is the branch rebased onto.
        assert!(snapshot.text.starts_with("Rebasing branch feature onto "));
        assert_eq!(snapshot.yours, "Yours (feature)");
        assert!(snapshot.theirs.starts_with("Theirs ("));
        // The session reports the reversal (the merge window's `compare`
        // relies on it instead of guessing from the ongoing operation).
        assert_eq!(
            svc.is_session_reversed(&snapshot.session_id).await,
            Some(true)
        );
        let row = only_row(&snapshot);
        assert_eq!(row.kind, ConflictKind::Text);
        assert!(row.mergeable);

        // Yours (left) = :3 = the rebased branch, Theirs (right) = :2.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        assert_eq!(init.base, "a\nb\nc\n");
        assert_eq!(init.left, "a\nX\nc\n");
        assert_eq!(init.right, "a\nY\nc\n");
        // "Rebasing <sha> from <b>feature</b>".
        assert_eq!(init.titles.left[0].bold, None);
        assert!(init.titles.left[0].text.starts_with("Rebasing "));
        assert!(init.titles.left[0].text.ends_with(" from "));
        assert_eq!(init.titles.left[1].text, "feature");
        assert_eq!(init.titles.left[1].bold, Some(true));
        assert_eq!(init.titles.result[0].text, "Result");
        // The onto commit is main's tip: "Already rebased commits and
        // commits from <b>main</b>".
        assert_eq!(
            init.titles.right[0].text,
            "Already rebased commits and commits from "
        );
        assert_eq!(init.titles.right[1].text, "main");
        assert_eq!(init.titles.right[1].bold, Some(true));

        // Accept Yours (Left) keeps the rebased branch content.
        svc.accept_side_quick(&snapshot.session_id, &["f.txt"], Side::Left)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"a\nX\nc\n");

        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(only_row(&snapshot).resolved);
        assert!(snapshot.can_finish);

        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.remaining_conflicts, 0);
        assert!(outcome.completed_operation);
        // The rebase finished: feature on top of main, conflict content kept.
        assert_eq!(
            git_out(&dir, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(git_out(&dir, &["log", "-1", "--format=%s"]), "feat");
        assert_eq!(git_out(&dir, &["log", "--oneline"]).lines().count(), 3);
        // Continue must attach the rewritten commit to the onto commit and
        // commit the chosen bytes, not merely leave them in the worktree.
        assert_eq!(
            git_out(&dir, &["rev-parse", "HEAD^"]),
            git_out(&dir, &["rev-parse", "main"])
        );
        assert_eq!(git_out(&dir, &["show", "HEAD:f.txt"]), "a\nX\nc");
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"a\nX\nc\n");
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn managed_merge_refuses_unknown_worktree_bytes_before_first_open() {
        for (tag, bytes, drop_auto_merge) in [
            (
                "preexisting-edit",
                b"\xef\xbb\xbfoutside draft\r\nsecond\n".as_slice(),
                false,
            ),
            ("invalid-utf8", b"outside draft\xff\r\n".as_slice(), false),
            ("empty-edit", b"".as_slice(), false),
            ("no-auto-merge", b"".as_slice(), true),
        ] {
            let dir = TempDir::new(tag);
            let app = TempDir::new("unverified-merge-store");
            merge_crlf_repo(&dir);
            let exec = test_executor();
            let repo = open_repo(&exec, &dir);
            if drop_auto_merge {
                git(&dir, &["update-ref", "-d", "AUTO_MERGE"]);
            }
            let svc = ConflictsService::new(
                exec.clone(),
                Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
            );
            let index_file = repo.git_dir().join("index");
            let marker_file = repo.git_dir().join("MERGE_HEAD");
            let head = git_out(&dir, &["rev-parse", "HEAD"]);
            let index = fs::read(&index_file).unwrap();
            let marker = fs::read(&marker_file).unwrap();
            let pristine = read_file_bytes(&dir, "f.txt");
            let bytes = if drop_auto_merge {
                pristine.as_slice()
            } else {
                bytes
            };
            fs::write(dir.join("f.txt"), bytes).unwrap();
            let session = svc.start_session(&repo, None).await.unwrap();

            let error = svc
                .validate_manual_merge_file(&session.session_id, "f.txt")
                .await
                .unwrap_err();
            let message = error.to_string();
            assert!(message.contains("external editor"), "{tag}: {message}");
            assert!(message.contains("stage only this file"), "{tag}: {message}");
            assert!(message.contains("Continue Merge"), "{tag}: {message}");
            assert!(svc
                .open_file_merge(&session.session_id, "f.txt")
                .await
                .is_err());
            let direct_write = svc
                .save_file_progress(
                    &session.session_id,
                    "f.txt",
                    MergeFinish {
                        result: MergeResult::Cancel,
                        lines: vec!["unverified result".into()],
                        states: vec![],
                        content_modified: true,
                    },
                )
                .await
                .unwrap_err();
            assert!(direct_write
                .to_string()
                .contains("No verified Merge Window baseline"));
            assert_eq!(read_file_bytes(&dir, "f.txt"), bytes);
            assert_eq!(fs::read(&index_file).unwrap(), index);
            assert_eq!(fs::read(&marker_file).unwrap(), marker);
            assert_eq!(git_out(&dir, &["rev-parse", "HEAD"]), head);

            // The advised continuation uses the current bytes, not an old
            // draft or regenerated conflict markers.
            if tag == "preexisting-edit" {
                git(&dir, &["add", "--", "f.txt"]);
                let outcome = svc.accept_and_finish(&session.session_id).await.unwrap();
                assert!(outcome.completed_operation);
                assert_eq!(outcome.remaining_conflicts, 0);
                let committed = std::process::Command::new("git")
                    .current_dir(&dir.0)
                    .args(["show", "HEAD:f.txt"])
                    .output()
                    .unwrap();
                assert!(committed.status.success());
                assert_eq!(committed.stdout, bytes);
            }
        }
    }

    #[tokio::test]
    async fn managed_automatic_resolve_preflights_every_write_and_keeps_a_reopenable_checkpoint() {
        let dir = TempDir::new("managed-automatic-resolve");
        let app = TempDir::new("managed-automatic-store");
        merge_crlf_files_repo(&dir, &["a.txt", "z.txt"]);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(
            exec,
            Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
        );
        let initial_a = read_file_bytes(&dir, "a.txt");
        let initial_z = read_file_bytes(&dir, "z.txt");
        let head = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = fs::read(repo.git_dir().join("index")).unwrap();
        let external = b"externally edited before Automatic\r\n";
        fs::write(dir.join("z.txt"), external).unwrap();
        let session = svc.start_session(&repo, None).await.unwrap();
        let error = svc
            .resolve_all_simple(&session.session_id)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("for z.txt"));
        assert!(error.to_string().contains("stage only this file"));
        assert_eq!(
            read_file_bytes(&dir, "a.txt"),
            initial_a,
            "no earlier file may be changed by failed preflight"
        );
        assert_eq!(read_file_bytes(&dir, "z.txt"), external);
        assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);

        fs::write(dir.join("z.txt"), initial_z).unwrap();
        let summary = svc.resolve_all_simple(&session.session_id).await.unwrap();
        assert!(summary.resolved > 0 && summary.remaining_conflicts > 0);
        let saved = read_file_bytes(&dir, "a.txt");
        assert_ne!(saved, initial_a);
        assert!(String::from_utf8(saved.clone())
            .unwrap()
            .contains("size = 30 x 40"));
        let progress = svc
            .open_file_merge(&session.session_id, "a.txt")
            .await
            .unwrap()
            .progress
            .unwrap();
        assert_eq!(join_text(&progress.lines, true).as_bytes(), saved);
        svc.end_session(&session.session_id);
        let fresh = svc.start_session(&repo, None).await.unwrap();
        let recovered = svc
            .open_file_merge(&fresh.session_id, "a.txt")
            .await
            .unwrap()
            .progress
            .unwrap();
        assert_eq!(recovered, progress);
        assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);

        // Accept and Finish would normally re-checkout unresolved saved
        // files. An external edit after auto-resolve must stop that path.
        fs::write(dir.join("a.txt"), external).unwrap();
        let error = svc.accept_and_finish(&fresh.session_id).await.unwrap_err();
        assert!(error.to_string().contains("changed outside Rebased"));
        assert_eq!(read_file_bytes(&dir, "a.txt"), external);
        assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);
    }

    #[tokio::test]
    async fn managed_finish_never_stages_edits_after_an_automatic_or_explicit_side_resolution() {
        for choose_side in [false, true] {
            let dir = TempDir::new("managed-finish-external");
            let exec = test_executor();
            auto_resolvable_repo(&dir);
            let repo = open_repo(&exec, &dir);
            let svc = ConflictsService::new(exec, Some(Arc::new(Store::open_in_memory().unwrap())));
            let initial = svc.start_session(&repo, None).await.unwrap();
            let index = fs::read(repo.git_dir().join("index")).unwrap();
            let heads = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
            if choose_side {
                svc.accept_side_quick(&initial.session_id, &["size.txt"], Side::Left)
                    .await
                    .unwrap();
                assert_eq!(read_file_bytes(&dir, "size.txt"), b"size = 30 x 20\n");
            } else {
                assert_eq!(
                    svc.resolve_all_simple(&initial.session_id)
                        .await
                        .unwrap()
                        .remaining_conflicts,
                    0
                );
                assert_eq!(read_file_bytes(&dir, "size.txt"), b"size = 30 x 40\n");
            }
            let external = b"manually edited after resolution\n";
            fs::write(dir.join("size.txt"), external).unwrap();
            let error = svc
                .accept_and_finish(&initial.session_id)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("changed outside Rebased"));
            assert_eq!(read_file_bytes(&dir, "size.txt"), external);
            assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
            assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);

            git(&dir, &["add", "--", "size.txt"]);
            assert!(
                svc.accept_and_finish(&initial.session_id)
                    .await
                    .unwrap()
                    .completed_operation
            );
            assert_eq!(
                git_out(&dir, &["show", "HEAD:size.txt"]),
                "manually edited after resolution"
            );
        }
    }

    #[tokio::test]
    async fn managed_session_never_becomes_raw_after_git_removes_the_unmerged_index_stages() {
        let dir = TempDir::new("managed-git-stage-race");
        let exec = test_executor();
        auto_resolvable_repo(&dir);
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(exec, Some(Arc::new(Store::open_in_memory().unwrap())));
        let session = svc.start_session(&repo, None).await.unwrap();
        let outside = b"staged by the user outside Rebased\n";
        fs::write(dir.join("size.txt"), outside).unwrap();
        git(&dir, &["add", "--", "size.txt"]);
        let index = fs::read(repo.git_dir().join("index")).unwrap();
        let error = svc
            .open_file_merge(&session.session_id, "size.txt")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no longer reports"));
        let stale_progress = MergeFinish {
            result: MergeResult::Cancel,
            lines: vec!["stale planned write".into()],
            states: vec![],
            content_modified: true,
        };
        assert!(svc
            .save_file_progress(&session.session_id, "size.txt", stale_progress)
            .await
            .is_err());
        assert_eq!(read_file_bytes(&dir, "size.txt"), outside);
        assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
        assert!(
            svc.accept_and_finish(&session.session_id)
                .await
                .unwrap()
                .completed_operation
        );
        assert_eq!(
            git_out(&dir, &["show", "HEAD:size.txt"]),
            "staged by the user outside Rebased"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_merge_reads_only_the_exact_loose_auto_merge_ref_with_legacy_git() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = TempDir::new("legacy-auto-merge");
        let executable = TempDir::new("legacy-show-ref");
        let wrapper = executable.join("legacy-git");
        // Older Git's show-ref --verify accepts HEAD and refs/* only.
        // Use real Git for the repository, object and index operations.
        fs::write(&wrapper, "#!/bin/sh\ncase \"$*\" in *'show-ref --verify --hash -- AUTO_MERGE') exit 128;; esac\nexec git \"$@\"\n").unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();

        auto_resolvable_repo(&dir);
        let exec = test_executor();
        exec.set_git_path(wrapper.to_str());
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(exec, Some(Arc::new(Store::open_in_memory().unwrap())));
        let path = repo.git_dir().join("AUTO_MERGE");
        let oid = fs::read_to_string(&path).unwrap();
        let original = read_file_bytes(&dir, "size.txt");
        let index = fs::read(repo.git_dir().join("index")).unwrap();
        let head = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let sess = svc.start_session(&repo, None).await.unwrap();
        let init = svc
            .open_file_merge(&sess.session_id, "size.txt")
            .await
            .unwrap();
        assert!(init.progress.is_some());
        assert_eq!(read_file_bytes(&dir, "size.txt"), original);
        svc.end_session(&sess.session_id);

        // A similarly named branch and tag are not substitutes for the ref.
        fs::remove_file(&path).unwrap();
        git(&dir, &["update-ref", "refs/heads/AUTO_MERGE", "HEAD"]);
        git(&dir, &["update-ref", "refs/tags/AUTO_MERGE", "HEAD"]);
        fs::write(dir.join("size.txt"), b"size = 30 x 20\n").unwrap();
        let sess = svc.start_session(&repo, None).await.unwrap();
        assert!(svc
            .open_file_merge(&sess.session_id, "size.txt")
            .await
            .is_err());
        svc.end_session(&sess.session_id);

        // Nor is a symlink outside the per-worktree Git directory.
        let outside = executable.join("external-ref");
        fs::write(&outside, oid).unwrap();
        symlink(&outside, &path).unwrap();
        fs::write(dir.join("size.txt"), &original).unwrap();
        let sess = svc.start_session(&repo, None).await.unwrap();
        assert!(svc
            .open_file_merge(&sess.session_id, "size.txt")
            .await
            .is_err());
        assert_eq!(read_file_bytes(&dir, "size.txt"), original);
        assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_merge_rejects_a_wrong_width_hex_ref_even_if_it_names_the_right_tree() {
        let dir = TempDir::new("wrong-width-auto-merge");
        auto_resolvable_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let marker = repo.git_dir().join("AUTO_MERGE");
        let tree = fs::read_to_string(&marker).unwrap();
        let wrong_width = "1".repeat(if tree.trim_end().len() == 40 { 64 } else { 40 });
        git(
            &dir,
            &[
                "update-ref",
                &format!("refs/tags/{wrong_width}"),
                tree.trim_end(),
            ],
        );
        // This full-looking hex string is actually a tag, not an object ID
        // in the repository's format; it matches the current content exactly.
        let dereferenced = std::process::Command::new("git")
            .current_dir(&dir.0)
            .args(["cat-file", "blob", &format!("{wrong_width}:size.txt")])
            .output()
            .unwrap();
        let original = read_file_bytes(&dir, "size.txt");
        assert!(dereferenced.status.success());
        assert_eq!(dereferenced.stdout, original);
        let index = fs::read(repo.git_dir().join("index")).unwrap();
        let svc = ConflictsService::new(exec, Some(Arc::new(Store::open_in_memory().unwrap())));
        for invalid in [
            format!("{wrong_width}\n"),
            format!(" {tree}"),
            format!("{tree}\n"),
        ] {
            fs::write(&marker, invalid).unwrap();
            let session = svc.start_session(&repo, None).await.unwrap();
            assert!(svc
                .open_file_merge(&session.session_id, "size.txt")
                .await
                .is_err());
            assert_eq!(read_file_bytes(&dir, "size.txt"), original);
            assert_eq!(fs::read(repo.git_dir().join("index")).unwrap(), index);
        }
        fs::write(&marker, tree).unwrap();
        let session = svc.start_session(&repo, None).await.unwrap();
        assert!(svc
            .open_file_merge(&session.session_id, "size.txt")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn managed_merge_does_not_treat_same_named_branch_or_tag_as_auto_merge() {
        let dir = TempDir::new("fake-auto-merge");
        let exec = test_executor();
        merge_crlf_repo(&dir);
        git(&dir, &["update-ref", "-d", "AUTO_MERGE"]);
        git(&dir, &["update-ref", "refs/heads/AUTO_MERGE", "HEAD"]);
        git(&dir, &["update-ref", "refs/tags/AUTO_MERGE", "HEAD"]);
        let same_as_named_ref =
            b"intro-main\r\nx = 1\r\nsize = 30 x 20\r\nmid\r\ncolor = blue\r\ntail\r\n";
        fs::write(dir.join("f.txt"), same_as_named_ref).unwrap();
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(exec, Some(Arc::new(Store::open_in_memory().unwrap())));
        let session = svc.start_session(&repo, None).await.unwrap();
        let error = svc
            .open_file_merge(&session.session_id, "f.txt")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("could not verify"));
        assert_eq!(read_file_bytes(&dir, "f.txt"), same_as_named_ref);
    }

    #[tokio::test]
    async fn editor_ignore_restart_rebinds_session_hunks_without_staging() {
        let dir = TempDir::new("editor-ignore");
        let app = TempDir::new("editor-ignore-store");
        git(&dir, &["init", "-q", "-b", "main", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("f.txt"), b"edge\nsame\nbase\n").unwrap();
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("f.txt"), b"edge  \nsame\nright\n").unwrap();
        commit_all(&dir, "feature work");
        git(&dir, &["checkout", "main"]);
        fs::write(dir.join("f.txt"), b"  edge\nsame\nleft\n").unwrap();
        commit_all(&dir, "main work");
        git_conflict(&dir, &["merge", "-m", "merge feature", "feature"]);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(
            exec,
            Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
        );
        let id = svc.start_session(&repo, None).await.unwrap().session_id;
        let init = svc.open_file_merge(&id, "f.txt").await.unwrap();
        let original = init.progress.unwrap();
        assert_eq!(original.states.len(), 2);
        let index = git_out(&dir, &["ls-files", "-u"]);
        let head = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let bytes = read_file_bytes(&dir, "f.txt");
        let mut settings = init.settings;
        settings.ignore = IgnorePolicy::Trim;
        svc.save_editor_settings(&id, "f.txt", 0, &settings)
            .unwrap();
        let stale = MergeFinish {
            result: MergeResult::Cancel,
            lines: vec![
                "edge".into(),
                "same".into(),
                "old policy draft".into(),
                "".into(),
            ],
            states: original.states.clone(),
            content_modified: true,
        };
        let error = svc
            .save_file_progress(&id, "f.txt", stale)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Merge hunks"));
        let old = svc.open_file_merge(&id, "f.txt").await.unwrap();
        assert_eq!(old.settings.ignore, IgnorePolicy::None);
        assert_eq!(old.progress.unwrap(), original);
        assert_eq!(read_file_bytes(&dir, "f.txt"), bytes);
        let mut progress = MergeFinish {
            result: MergeResult::Cancel,
            lines: original.lines.clone(),
            states: vec![original.states[1].clone()],
            content_modified: false,
        };
        svc.save_file_progress(&id, "f.txt", progress.clone())
            .await
            .unwrap();
        let snapshot = svc.session_snapshot(&id).await.unwrap();
        assert_eq!(only_row(&snapshot).badge, Some((0, 1)));
        assert_eq!(read_file_bytes(&dir, "f.txt"), bytes);
        progress.lines[2] = "manual".into();
        progress.content_modified = true;
        svc.save_file_progress(&id, "f.txt", progress.clone())
            .await
            .unwrap();
        let reopened = svc.open_file_merge(&id, "f.txt").await.unwrap();
        assert_eq!(reopened.settings.ignore, IgnorePolicy::Trim);
        let restored = reopened.progress.unwrap();
        assert_eq!(restored.lines, progress.lines);
        assert_eq!(restored.states, progress.states);
        let mut invalid = progress.clone();
        invalid.states[0].end = 99;
        invalid.lines[2] = "stale draft".into();
        assert!(svc.save_file_progress(&id, "f.txt", invalid).await.is_err());
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"edge\nsame\nmanual\n");

        // Changing global defaults must not silently rebind a durable draft.
        svc.end_session(&id);
        settings.ignore = IgnorePolicy::None;
        svc.save_merge_settings(&settings).unwrap();
        let fresh = svc.start_session(&repo, None).await.unwrap();
        let resumed = svc
            .open_file_merge(&fresh.session_id, "f.txt")
            .await
            .unwrap();
        assert_eq!(resumed.settings.ignore, IgnorePolicy::Trim);
        assert_eq!(resumed.progress.unwrap(), restored);
        assert_eq!(git_out(&dir, &["ls-files", "-u"]), index);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);
    }

    #[tokio::test]
    async fn persisted_draft_reopens_in_new_merge_session_without_touching_git() {
        let dir = TempDir::new("durable-merge-draft");
        let app = TempDir::new("durable-merge-store");
        merge_crlf_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let db = app.join("state.db");
        let svc = ConflictsService::new(exec.clone(), Some(Arc::new(Store::open(&db).unwrap())));
        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let mut expected = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap()
            .progress
            .unwrap();
        expected.lines[0] = "saved-result-marker".into();
        expected.states[0].resolved_left = true;
        expected.content_modified = true;
        let index = git_out(&dir, &["ls-files", "-s"]);
        let head = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let original_merge_head = fs::read(repo.git_dir().join("MERGE_HEAD")).unwrap();
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines: expected.lines.clone(),
                states: expected.states.clone(),
                content_modified: true,
            },
        )
        .await
        .unwrap();
        let saved = join_text(&expected.lines, true).into_bytes();
        assert_eq!(read_file_bytes(&dir, "f.txt"), saved);
        // Simulate an interruption between catalog commit and the next
        // worktree write: a catalog contains both hashes but old bytes remain.
        let mut next = expected.lines.clone();
        next[0] = "second-checkpoint-marker".into();
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines: next,
                states: expected.states.clone(),
                content_modified: true,
            },
        )
        .await
        .unwrap();
        assert_ne!(read_file_bytes(&dir, "f.txt"), saved);
        fs::write(dir.join("f.txt"), &saved).unwrap();
        assert!(svc.end_session(&snapshot.session_id));
        drop(svc);

        let reopened =
            ConflictsService::new(exec.clone(), Some(Arc::new(Store::open(&db).unwrap())));
        let mut global = reopened.merge_settings().unwrap();
        let original_ignore = global.ignore;
        global.ignore = IgnorePolicy::Trim;
        reopened.save_merge_settings(&global).unwrap();
        let session = reopened.start_session(&repo, None).await.unwrap();
        let init = reopened
            .open_file_merge(&session.session_id, "f.txt")
            .await
            .unwrap();
        assert_eq!(init.settings.ignore, original_ignore);
        assert_eq!(reopened.merge_settings().unwrap().ignore, global.ignore);
        let progress = init.progress.unwrap();
        assert_eq!(progress, expected);
        assert_eq!(git_out(&dir, &["ls-files", "-s"]), index);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);

        let other = TempDir::new("durable-merge-other-root");
        merge_crlf_repo(&other);
        let other_repo = open_repo(&exec, &other);
        fs::write(other.join("f.txt"), &saved).unwrap();
        let other_session = reopened.start_session(&other_repo, None).await.unwrap();
        let other_error = reopened
            .open_file_merge(&other_session.session_id, "f.txt")
            .await
            .unwrap_err();
        assert!(other_error.to_string().contains("could not verify"));
        assert_eq!(read_file_bytes(&other, "f.txt"), saved);

        // A no-op close may leave outside edits untouched. A close carrying
        // different result text may not write over the on-disk external edit.
        let external = b"external working tree edit\r\n";
        fs::write(dir.join("f.txt"), external).unwrap();
        let mut stale = MergeFinish {
            result: MergeResult::Cancel,
            lines: progress.lines,
            states: progress.states,
            content_modified: progress.content_modified,
        };
        reopened
            .save_file_progress(&session.session_id, "f.txt", stale.clone())
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "f.txt"), external);
        stale.lines[0] = "unsaved newer edit".into();
        let err = reopened
            .save_file_progress(&session.session_id, "f.txt", stale)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("changed outside Rebased"));
        assert_eq!(read_file_bytes(&dir, "f.txt"), external);
        fs::remove_file(dir.join("f.txt")).unwrap();
        let no_write = MergeFinish {
            result: MergeResult::Cancel,
            lines: vec![],
            states: vec![],
            content_modified: false,
        };
        reopened
            .save_file_progress(&session.session_id, "f.txt", no_write)
            .await
            .unwrap();
        assert!(!dir.join("f.txt").exists());
        assert_eq!(git_out(&dir, &["ls-files", "-s"]), index);
        fs::write(dir.join("f.txt"), external).unwrap();
        reopened.end_session(&session.session_id);
        let fresh = reopened.start_session(&repo, None).await.unwrap();
        let mismatch = reopened
            .validate_manual_merge_file(&fresh.session_id, "f.txt")
            .await
            .unwrap_err();
        assert!(mismatch.to_string().contains("changed outside Rebased"));
        assert!(mismatch.to_string().contains("stage only this file"));
        assert!(mismatch.to_string().contains("Continue Merge"));
        assert_eq!(read_file_bytes(&dir, "f.txt"), external);
        assert_eq!(git_out(&dir, &["ls-files", "-s"]), index);

        // Change only a Git index stage; restore the exact old draft bytes.
        // The old marker must not be imported even though HEAD/MERGE_HEAD and bytes match.
        let wrong_stage = git_out(&dir, &["rev-parse", ":1:f.txt"]);
        exec.run_with(
            Some(&dir.0),
            &["update-index", "--index-info"],
            ExecOptions {
                input: Some(format!("100644 {wrong_stage} 3\tf.txt\n").into_bytes()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        fs::write(dir.join("f.txt"), &saved).unwrap();
        let new_session = reopened.start_session(&repo, None).await.unwrap();
        let new_error = reopened
            .open_file_merge(&new_session.session_id, "f.txt")
            .await
            .unwrap_err();
        assert!(new_error.to_string().contains("could not verify"));
        assert_eq!(read_file_bytes(&dir, "f.txt"), saved);
        assert_ne!(git_out(&dir, &["ls-files", "-s"]), index);
        assert_eq!(
            fs::read(repo.git_dir().join("MERGE_HEAD")).unwrap(),
            original_merge_head
        );

        // A new invocation of precisely the same merge is a new operation,
        // even when all refs and stages equal the previous one.
        git(&dir, &["merge", "--abort"]);
        git_conflict(&dir, &["merge", "--no-edit", "feature"]);
        assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), head);
        assert_eq!(git_out(&dir, &["ls-files", "-s"]), index);
        let conflict_markers = read_file_bytes(&dir, "f.txt");
        let redo = reopened.start_session(&repo, None).await.unwrap();
        let redo_progress = reopened
            .open_file_merge(&redo.session_id, "f.txt")
            .await
            .unwrap()
            .progress
            .unwrap();
        assert_ne!(redo_progress.lines, expected.lines);
        assert_eq!(read_file_bytes(&dir, "f.txt"), conflict_markers);
    }

    #[tokio::test]
    async fn save_and_close_progress_resumes_and_revert_restores_conflict() {
        let dir = TempDir::new("save-close");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let row = only_row(&snapshot);
        assert_eq!(row.badge, Some((0, 2)));

        // Fresh window: both conflicts unresolved.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let progress = init.progress.unwrap();
        assert_eq!(
            progress.lines,
            vec![
                "l1".to_string(),
                "l2".to_string(),
                "l3".to_string(),
                "l4".to_string(),
                "l5".to_string(),
                String::new(),
            ]
        );
        assert_states_resolved(&progress.states, &[(false, false), (false, false)]);
        assert!(!progress.content_modified);

        // Frontend: accept left of the first conflict, then "Save and Close".
        let mut lines = progress.lines.clone();
        let mut states = progress.states.clone();
        lines[states[0].start as usize] = "M2".to_string();
        states[0].resolved_left = true;
        states[0].resolved_right = true;
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines,
                states,
                content_modified: true,
            },
        )
        .await
        .unwrap();
        // A modified Save and Close writes the work tree file.
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"l1\nM2\nl3\nl4\nl5\n");

        // Reopening continues exactly from the saved half-merge.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let progress = init.progress.unwrap();
        assert_eq!(
            progress.lines,
            vec![
                "l1".to_string(),
                "M2".to_string(),
                "l3".to_string(),
                "l4".to_string(),
                "l5".to_string(),
                String::new(),
            ]
        );
        assert_states_resolved(&progress.states, &[(true, true), (false, false)]);
        assert!(progress.content_modified);
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(only_row(&snapshot).badge, Some((1, 2)));
        assert!(!snapshot.can_finish);

        // "Revert Conflict Resolution": back to the original conflicted state.
        svc.revert_resolution(&snapshot.session_id, &["f.txt"])
            .await
            .unwrap();
        let worktree = String::from_utf8_lossy(&read_file_bytes(&dir, "f.txt")).into_owned();
        assert!(worktree.contains("<<<<<<<"));
        assert!(worktree.contains(">>>>>>>"));
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let progress = init.progress.unwrap();
        assert_eq!(progress.lines[1], "l2");
        assert_eq!(progress.lines[3], "l4");
        assert_states_resolved(&progress.states, &[(false, false), (false, false)]);
        assert!(!progress.content_modified);
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(only_row(&snapshot).badge, Some((0, 2)));
        assert!(!only_row(&snapshot).reviewed);
    }

    #[tokio::test]
    async fn binary_and_deleted_modified_conflicts_accept_sides_through_git() {
        let dir = TempDir::new("binary-deleted");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert_eq!(snapshot.rows.len(), 3);
        let row = |p: &str| snapshot.rows.iter().find(|r| r.path == p).unwrap();
        assert_eq!(row("t.txt").kind, ConflictKind::Text);
        assert_eq!(row("bin.dat").kind, ConflictKind::Binary);
        assert_eq!(row("del.txt").kind, ConflictKind::DeletedModified);
        // del.txt was deleted in feature (theirs).
        assert_eq!(row("del.txt").yours, SideStatus::Modified);
        assert_eq!(row("del.txt").theirs, SideStatus::Deleted);
        assert!(!row("del.txt").mergeable);
        assert!(row("bin.dat").mergeable);

        // Binary files and deleted/modified files are not mergeable
        // in the window. The native preflight must fail before creating it.
        assert!(svc
            .validate_manual_merge_file(&snapshot.session_id, "t.txt")
            .await
            .is_ok());
        for path in ["bin.dat", "del.txt", "absent.txt"] {
            assert!(svc
                .validate_manual_merge_file(&snapshot.session_id, path)
                .await
                .is_err());
        }
        let err = svc
            .open_file_merge(&snapshot.session_id, "bin.dat")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("binary"));
        let err = svc
            .open_file_merge(&snapshot.session_id, "del.txt")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("deleted/modified"));

        // Accept Theirs (right) of the text file through the model.
        svc.accept_side_quick(&snapshot.session_id, &["t.txt"], Side::Right)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "t.txt"), b"text from feature\n");

        // Accept Yours (left) of the binary and the deleted/modified file.
        // A regular merge: ours = main, theirs = feature.
        svc.accept_side_quick(&snapshot.session_id, &["bin.dat", "del.txt"], Side::Left)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "bin.dat"), b"\x00\x01BIN-main\x04");
        // del.txt was deleted by them: accepting ours keeps the file.
        assert_eq!(read_file_bytes(&dir, "del.txt"), b"d2\n");

        // The git-resolved files left the dialog (live status rows).
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(snapshot.rows.len(), 1);
        assert!(snapshot.rows[0].resolved);
        assert!(snapshot.can_finish);

        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["t.txt".to_string()]);
        assert_eq!(outcome.remaining_conflicts, 0);
        assert!(outcome.completed_operation);
        assert_eq!(
            git_out(&dir, &["log", "-1", "--format=%s"]),
            "merge feature"
        );
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn stash_context_reverses_content_and_skips_operation_continue() {
        let dir = TempDir::new("stash-reverse");
        stash_pop_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let context = stash_context();
        let snapshot = svc.start_session(&repo, Some(context)).await.unwrap();
        // No ongoing operation: the context provides the dialog texts and
        // the reversal.
        assert_eq!(snapshot.text, "Uncommitted changes from the stash");
        assert_eq!(snapshot.yours, "Yours");
        assert_eq!(snapshot.theirs, "Theirs");
        // Stash / Shelf restores reverse the sides even though no rebase is
        // in progress (`detect_operation()` stays `None`).
        assert_eq!(repo.detect_operation(), OngoingOperation::None);
        assert_eq!(
            svc.is_session_reversed(&snapshot.session_id).await,
            Some(true)
        );
        let row = only_row(&snapshot);
        assert_eq!(row.kind, ConflictKind::Text);

        // Reverse: Yours (left) = :3 = the stashed change.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        assert_eq!(init.base, "a\nb\nc\n");
        assert_eq!(init.left, "a\nSTASH\nc\n");
        assert_eq!(init.right, "a\nCOMMITTED\nc\n");
        // The context supplies the pane titles.
        assert_eq!(
            init.titles.left[0].text,
            "Uncommitted changes from the stash"
        );
        assert_eq!(init.titles.right[0].text, "Uncommitted changes");

        // Accept Theirs (right = the committed state) finishes the file.
        svc.accept_side_quick(&snapshot.session_id, &["f.txt"], Side::Right)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"a\nCOMMITTED\nc\n");
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["f.txt".to_string()]);
        assert_eq!(outcome.remaining_conflicts, 0);
        // A Stash / Shelf restore context never continues an operation.
        assert!(!outcome.completed_operation);
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn merge_settings_and_context_lines_persist_in_the_store() {
        let dir = TempDir::new("store");
        let exec = test_executor();
        let store = Arc::new(Store::open(&dir.0.join("state.db")).unwrap());
        let svc = ConflictsService::new(exec.clone(), Some(Arc::clone(&store)));

        // Defaults before anything was persisted.
        assert_eq!(
            svc.merge_settings().unwrap(),
            merge_window::default_merge_settings()
        );
        assert_eq!(svc.context_lines().unwrap(), 4);

        let settings = rebased_types::merge::MergeSettings {
            highlight: HighlightMode::Lines,
            ignore: DIgnorePolicy::Whitespace,
            sync_scroll: false,
            auto_apply: true,
            collapse_unchanged: true,
        };
        svc.save_merge_settings(&settings).unwrap();
        assert_eq!(svc.merge_settings().unwrap(), settings);
        // Stored under the frozen KV key.
        let raw = store.get_kv("merge.settings").unwrap().unwrap();
        assert_eq!(raw["highlight"], "lines");
        assert_eq!(raw["ignore"], "whitespace");
        assert_eq!(raw["syncScroll"], false);
        assert_eq!(raw["autoApply"], true);
        assert_eq!(raw["collapseUnchanged"], true);

        svc.save_context_lines(8).unwrap();
        assert_eq!(svc.context_lines().unwrap(), 8);
        // Invalid values fall back to the default of 4.
        svc.save_context_lines(3).unwrap();
        assert_eq!(svc.context_lines().unwrap(), 4);
        svc.save_context_lines(-1).unwrap();
        assert_eq!(svc.context_lines().unwrap(), -1);
    }

    #[tokio::test]
    async fn start_session_without_conflicts_is_rejected() {
        let dir = TempDir::new("clean");
        git(&dir, &["init", "-q", "-b", "main", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("f.txt"), b"a\n").unwrap();
        commit_all(&dir, "base");
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);
        let err = svc.start_session(&repo, None).await.unwrap_err();
        assert!(err.to_string().contains("no conflicts"));
        // Unknown session ids report NotFound.
        let err = svc.session_snapshot("conflicts-nope").await.unwrap_err();
        assert!(matches!(err, CoreError::NotFound(_)));
    }

    #[tokio::test]
    async fn accept_and_finish_restores_partially_merged_file() {
        // A half-merged file that was never fully resolved is restored to
        // the conflicted state; the resolved one is staged.
        let dir = TempDir::new("restore-partial");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        // Partially resolve t.txt (Save and Close with the left side of
        // its one conflict), leaving bin.dat / del.txt untouched:
        // finishing stages t.txt while the merge stays open.
        let init = svc
            .open_file_merge(&snapshot.session_id, "t.txt")
            .await
            .unwrap();
        let mut progress = init.progress.unwrap();
        let i = progress
            .states
            .iter()
            .position(|s| !s.resolved_left)
            .expect("unresolved change");
        progress.lines[progress.states[i].start as usize] = "text from main".to_string();
        progress.states[i].resolved_left = true;
        progress.states[i].resolved_right = true;
        progress.content_modified = true;
        // Cancel: the file keeps its half-merged state, saved to the tree.
        svc.save_file_progress(
            &snapshot.session_id,
            "t.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines: progress.lines.clone(),
                states: progress.states.clone(),
                content_modified: true,
            },
        )
        .await
        .unwrap();

        // Re-open the file and resolve only through the dialog model, but
        // leave bin.dat / del.txt unresolved: finishing restores the saved
        // partial t.txt? No: t.txt is fully resolved here (both flags set),
        // so it is staged; the remaining conflicts keep the merge open.
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["t.txt".to_string()]);
        assert!(outcome.restored_files.is_empty());
        assert_eq!(outcome.remaining_conflicts, 2);
        assert!(!outcome.completed_operation);
        assert_eq!(read_file_bytes(&dir, "t.txt"), b"text from main\n");
        assert_eq!(git_out(&dir, &["log", "-1", "--format=%s"]), "main work");

        // Now a genuinely partial file: accept one side of one of the two
        // conflicts... use the two-conflict repo instead.
        let dir2 = TempDir::new("restore-partial2");
        merge_two_conflicts_repo(&dir2);
        let repo2 = open_repo(&exec, &dir2);
        let snapshot = svc.start_session(&repo2, None).await.unwrap();
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let mut progress = init.progress.unwrap();
        progress.lines[progress.states[0].start as usize] = "M2".to_string();
        progress.states[0].resolved_left = true;
        progress.states[0].resolved_right = true;
        progress.content_modified = true;
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines: progress.lines.clone(),
                states: progress.states.clone(),
                content_modified: true,
            },
        )
        .await
        .unwrap();
        // Save and Close wrote the partial result.
        assert_eq!(read_file_bytes(&dir2, "f.txt"), b"l1\nM2\nl3\nl4\nl5\n");
        // Accept and Finish with an unresolved change: the saved partial
        // result is discarded and the conflict restored (checkout -m).
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert!(outcome.resolved_files.is_empty());
        assert_eq!(outcome.restored_files, vec!["f.txt".to_string()]);
        assert_eq!(outcome.remaining_conflicts, 1);
        assert!(!outcome.completed_operation);
        let worktree = String::from_utf8_lossy(&read_file_bytes(&dir2, "f.txt")).into_owned();
        assert!(worktree.contains("<<<<<<<"));
        assert_eq!(git_out(&dir2, &["log", "-1", "--format=%s"]), "main work");
    }

    // ------------------------------------------------------------ stage extraction

    /// An add/add conflict: both branches created `n.txt`, so the index has
    /// no stage 1 (base) entry.
    fn add_add_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("a.txt"), b"base\n").unwrap();
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("n.txt"), b"from feature\n").unwrap();
        commit_all(dir, "feature adds n");
        git(dir, &["checkout", "main"]);
        fs::write(dir.join("n.txt"), b"from main\n").unwrap();
        commit_all(dir, "main adds n");
        git_conflict(dir, &["merge", "-m", "merge feature", "feature"]);
    }

    /// A merge whose only conflict is word-level (auto-resolvable).
    fn auto_resolvable_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main", "."]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("size.txt"), b"size = 10 x 20\n").unwrap();
        commit_all(dir, "base");
        git(dir, &["checkout", "-b", "feature"]);
        fs::write(dir.join("size.txt"), b"size = 10 x 40\n").unwrap();
        commit_all(dir, "feature");
        git(dir, &["checkout", "main"]);
        fs::write(dir.join("size.txt"), b"size = 30 x 20\n").unwrap();
        commit_all(dir, "main");
        git_conflict(dir, &["merge", "-m", "merge feature", "feature"]);
    }

    #[tokio::test]
    async fn add_add_conflict_has_an_empty_base_and_merges_both_sides() {
        let dir = TempDir::new("add-add");
        add_add_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let row = only_row(&snapshot);
        assert_eq!(row.path, "n.txt");
        assert_eq!(row.kind, ConflictKind::Text);
        assert_eq!(row.badge, Some((0, 1)));
        assert!(row.mergeable);

        // Stage 1 does not exist: the base pane is empty, both sides are
        // read from :2 / :3.
        assert_eq!(
            git_out(&dir, &["ls-files", "-u", "--", "n.txt"])
                .lines()
                .count(),
            2
        );
        let init = svc
            .open_file_merge(&snapshot.session_id, "n.txt")
            .await
            .unwrap();
        assert_eq!(init.base, "");
        assert_eq!(init.left, "from main\n");
        assert_eq!(init.right, "from feature\n");
        let progress = init.progress.unwrap();
        // The empty base is a single empty line: the whole file is one
        // unresolved change.
        assert_eq!(progress.lines, vec![String::new()]);
        assert_states_resolved(&progress.states, &[(false, false)]);

        svc.accept_side_quick(&snapshot.session_id, &["n.txt"], Side::Right)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "n.txt"), b"from feature\n");
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(only_row(&snapshot).resolved && snapshot.can_finish);
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["n.txt".to_string()]);
        assert_eq!(outcome.remaining_conflicts, 0);
        assert!(outcome.completed_operation);
        assert_eq!(
            git_out(&dir, &["log", "-1", "--format=%s"]),
            "merge feature"
        );
    }

    #[tokio::test]
    async fn quick_accept_never_reuses_a_cached_model_in_a_new_merge() {
        let dir = TempDir::new("accept-new-operation");
        let app = TempDir::new("accept-new-operation-store");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(
            exec,
            Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
        );
        let old = svc.start_session(&repo, None).await.unwrap();
        git(&dir, &["merge", "--abort"]);
        git(&dir, &["checkout", "-qb", "replacement", "feature"]);
        fs::write(dir.join("f.txt"), b"new incoming\n").unwrap();
        commit_all(&dir, "replacement");
        git(&dir, &["checkout", "-q", "main"]);
        git_conflict(&dir, &["merge", "-m", "new operation", "replacement"]);
        let snapshot = || {
            (
                git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]),
                git_out(&dir, &["ls-files", "--stage"]),
                read_file_bytes(&dir, "f.txt"),
            )
        };
        let before = snapshot();
        assert!(svc
            .accept_side_quick(&old.session_id, &["f.txt"], Side::Right)
            .await
            .is_err());
        assert_eq!(snapshot(), before);
        let fresh = svc.start_session(&repo, None).await.unwrap();
        svc.accept_side_quick(&fresh.session_id, &["f.txt"], Side::Right)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"new incoming\n");
        assert_eq!(git_out(&dir, &["ls-files", "--stage"]), before.1);
    }

    #[tokio::test]
    async fn quick_accept_preserves_external_changes_in_rebase_and_stash() {
        for rebase in [true, false] {
            let dir = TempDir::new("accept-external");
            if rebase {
                rebase_repo(&dir);
            } else {
                stash_pop_repo(&dir);
            }
            let exec = test_executor();
            let repo = open_repo(&exec, &dir);
            let svc = service(&exec);
            let session = svc
                .start_session(&repo, (!rebase).then(stash_context))
                .await
                .unwrap();
            let index = git_out(&dir, &["ls-files", "--stage"]);
            fs::write(dir.join("f.txt"), b"external edits\n").unwrap();
            assert!(svc
                .accept_side_quick(&session.session_id, &["f.txt"], Side::Left)
                .await
                .is_err());
            assert_eq!(read_file_bytes(&dir, "f.txt"), b"external edits\n");
            assert_eq!(git_out(&dir, &["ls-files", "--stage"]), index);
            // A reopened session must not bless the same edits when Git
            // still records its original conflict tree.
            svc.end_session(&session.session_id);
            let reopened = svc
                .start_session(&repo, (!rebase).then(stash_context))
                .await
                .unwrap();
            assert!(svc
                .accept_side_quick(&reopened.session_id, &["f.txt"], Side::Right)
                .await
                .is_err());
            assert_eq!(read_file_bytes(&dir, "f.txt"), b"external edits\n");
            assert_eq!(git_out(&dir, &["ls-files", "--stage"]), index);
        }
    }

    #[test]
    fn quick_accept_reads_only_existing_regular_files() {
        let dir = TempDir::new("accept-files");
        fs::create_dir(dir.join("directory")).unwrap();
        fs::write(dir.join("regular"), b"current\n").unwrap();
        assert_eq!(draft_worktree(&dir, "regular").unwrap(), b"current\n");
        assert!(draft_worktree(&dir, "directory").is_err());
        assert!(draft_worktree(&dir, "missing").is_err());
    }

    #[tokio::test]
    async fn managed_delete_modify_keeps_or_deletes_the_git_result_for_either_side() {
        for side in [Side::Left, Side::Right] {
            let dir = TempDir::new("managed-delete-modify");
            let app = TempDir::new("managed-delete-state");
            git(&dir, &["init", "-q", "-b", "main", "."]);
            git(&dir, &["config", "user.email", "test@example.com"]);
            git(&dir, &["config", "user.name", "Test"]);
            fs::write(dir.join("a"), "base a\n").unwrap();
            fs::write(dir.join("b"), "base b\n").unwrap();
            commit_all(&dir, "base");
            git(&dir, &["checkout", "-qb", "feature"]);
            git(&dir, &["rm", "a"]);
            fs::write(dir.join("b"), "feature b\n").unwrap();
            commit_all(&dir, "feature");
            git(&dir, &["checkout", "-q", "main"]);
            git(&dir, &["rm", "b"]);
            fs::write(dir.join("a"), "main a\n").unwrap();
            commit_all(&dir, "main");
            git_conflict(&dir, &["merge", "-m", "merge feature", "feature"]);
            assert_eq!(git_out(&dir, &["status", "--porcelain"]), "UD a\nDU b");
            let exec = test_executor();
            let repo = open_repo(&exec, &dir);
            let svc = ConflictsService::new(
                exec,
                Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
            );
            let session = svc.start_session(&repo, None).await.unwrap();
            let marker = git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
            svc.accept_side_quick(&session.session_id, &["a", "b"], side)
                .await
                .unwrap();
            let (kept, deleted, expected) = match side {
                Side::Left => ("a", "b", "main a"),
                Side::Right => ("b", "a", "feature b"),
            };
            assert_eq!(
                read_file_bytes(&dir, kept),
                format!("{expected}\n").as_bytes()
            );
            assert!(!dir.join(deleted).exists());
            assert_eq!(git_out(&dir, &["ls-files"]), kept);
            assert_eq!(git_out(&dir, &["ls-files", "-u"]), "");
            assert_eq!(git_out(&dir, &["show", &format!(":{kept}")]), expected);
            assert_eq!(git_out(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), marker);
        }
    }

    #[tokio::test]
    async fn managed_delete_rejects_a_missing_rename_source_before_touching_any_selection() {
        let dir = TempDir::new("managed-rename-source");
        let app = TempDir::new("managed-rename-state");
        git(&dir, &["init", "-q", "-b", "main", "."]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        fs::write(dir.join("original"), "unchanged\n").unwrap();
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-qb", "feature"]);
        git(&dir, &["mv", "original", "incoming"]);
        commit_all(&dir, "feature");
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["mv", "original", "local"]);
        commit_all(&dir, "main");
        git_conflict(&dir, &["merge", "-m", "merge feature", "feature"]);
        assert!(git_out(&dir, &["status", "--porcelain"]).contains("DD original"));
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = ConflictsService::new(
            exec,
            Some(Arc::new(Store::open(&app.join("state.db")).unwrap())),
        );
        let session = svc.start_session(&repo, None).await.unwrap();
        let before = git_out(&dir, &["ls-files", "--stage"]);
        for side in [Side::Left, Side::Right] {
            let message = svc
                .accept_side_quick(&session.session_id, &["local", "original"], side)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                message.contains("original") && message.contains("stage"),
                "{message}"
            );
            assert_eq!(git_out(&dir, &["ls-files", "--stage"]), before);
            assert!(!dir.join("original").exists());
            assert_eq!(read_file_bytes(&dir, "local"), b"unchanged\n");
            assert_eq!(read_file_bytes(&dir, "incoming"), b"unchanged\n");
        }
        // Selecting Yours deletes UA incoming; Theirs deletes AU local.
        svc.accept_side_quick(&session.session_id, &["incoming"], Side::Left)
            .await
            .unwrap();
        assert!(!dir.join("incoming").exists());
        assert_eq!(read_file_bytes(&dir, "local"), b"unchanged\n");
        svc.accept_side_quick(&session.session_id, &["local"], Side::Right)
            .await
            .unwrap();
        assert!(!dir.join("local").exists());
        assert_eq!(git_out(&dir, &["ls-files"]), "original");
    }

    #[tokio::test]
    async fn delete_modify_conflict_accepts_the_deleting_side() {
        let dir = TempDir::new("del-accept");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        // del.txt was deleted by "feature" (theirs): accepting theirs
        // removes the file through git (`rm`), not the merge window.
        svc.accept_side_quick(&snapshot.session_id, &["del.txt"], Side::Right)
            .await
            .unwrap();
        assert!(!dir.join("del.txt").exists());
        assert_eq!(git_out(&dir, &["ls-files", "-u", "--", "del.txt"]), "");
        // The file left the dialog; the other conflicts stay open.
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(snapshot.rows.len(), 2);
        assert!(!snapshot.rows.iter().any(|r| r.path == "del.txt"));
        assert!(!snapshot.can_finish);
    }

    // ------------------------------------------------------------ resolve all / live rows

    #[tokio::test]
    async fn resolve_all_simple_reports_nothing_resolved_for_hard_conflicts() {
        let dir = TempDir::new("hard-only");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert!(snapshot.can_resolve_automatically);
        let summary = svc.resolve_all_simple(&snapshot.session_id).await.unwrap();
        assert_eq!(summary.resolved, 0);
        assert_eq!(summary.remaining_conflicts, 2);
        assert_eq!(summary.remaining_files, 1);
        assert_eq!(summary.status, "No conflicts were resolved automatically");
        // The work tree still holds the conflict markers.
        let worktree = String::from_utf8_lossy(&read_file_bytes(&dir, "f.txt")).into_owned();
        assert!(worktree.contains("<<<<<<<"));

        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(snapshot.show_resolved_group);
        assert_eq!(snapshot.status, "No conflicts were resolved automatically");
        // Pressing the action once disables it for non-resolvable files.
        assert!(!snapshot.can_resolve_automatically);
        assert!(!snapshot.can_finish);
    }

    #[tokio::test]
    async fn resolve_all_simple_resolves_word_level_conflicts_and_finishes() {
        let dir = TempDir::new("auto-all");
        auto_resolvable_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert_eq!(only_row(&snapshot).badge, Some((0, 1)));
        let summary = svc.resolve_all_simple(&snapshot.session_id).await.unwrap();
        assert_eq!(summary.resolved, 1);
        assert_eq!(summary.remaining_conflicts, 0);
        assert_eq!(summary.remaining_files, 0);
        assert_eq!(summary.status, "All conflicts were resolved automatically");
        assert_eq!(read_file_bytes(&dir, "size.txt"), b"size = 30 x 40\n");

        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        let row = only_row(&snapshot);
        assert!(row.resolved);
        assert_eq!(row.badge, Some((1, 1)));
        assert!(snapshot.can_finish);
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert_eq!(outcome.resolved_files, vec!["size.txt".to_string()]);
        assert_eq!(outcome.remaining_conflicts, 0);
        assert!(outcome.completed_operation);
        assert_eq!(
            git_out(&dir, &["log", "-1", "--format=%s"]),
            "merge feature"
        );
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn rows_follow_the_live_status_and_resolved_paths_are_ignored() {
        let dir = TempDir::new("live-rows");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert_eq!(snapshot.rows.len(), 3);
        // Resolve t.txt through git, outside the dialog.
        fs::write(dir.join("t.txt"), b"resolved outside\n").unwrap();
        git(&dir, &["add", "t.txt"]);

        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(snapshot.rows.len(), 2);
        assert!(!snapshot.rows.iter().any(|r| r.path == "t.txt"));

        // Actions on a path that is no longer conflicted are no-ops.
        svc.accept_side_quick(&snapshot.session_id, &["t.txt"], Side::Left)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "t.txt"), b"resolved outside\n");
        svc.revert_resolution(&snapshot.session_id, &["t.txt"])
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "t.txt"), b"resolved outside\n");
    }

    #[tokio::test]
    async fn revert_resolution_ignores_binary_files_and_unknown_paths() {
        let dir = TempDir::new("revert-binary");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let before = read_file_bytes(&dir, "bin.dat");
        // bin.dat has no merge model and "nope.txt" is not in the session:
        // both are skipped without an error and without touching the tree.
        svc.revert_resolution(&snapshot.session_id, &["bin.dat", "nope.txt"])
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "bin.dat"), before);
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(snapshot.rows.len(), 3);
        assert!(snapshot.status.is_empty(), "no status was produced");
    }

    #[tokio::test]
    async fn save_file_progress_rejects_unknown_and_non_mergeable_paths() {
        let dir = TempDir::new("save-reject");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let finish = MergeFinish {
            result: MergeResult::Resolved,
            lines: vec![],
            states: vec![],
            content_modified: false,
        };
        let err = svc
            .save_file_progress(&snapshot.session_id, "nope.txt", finish.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not part of session"), "{err}");
        let err = svc
            .save_file_progress(&snapshot.session_id, "bin.dat", finish)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cannot be merged"), "{err}");
        // The binary file was not rewritten.
        assert_eq!(read_file_bytes(&dir, "bin.dat"), b"\x00\x01BIN-main\x04");
    }

    #[tokio::test]
    async fn save_file_progress_without_changes_keeps_the_worktree_conflict() {
        let dir = TempDir::new("cancel-unchanged");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let progress = init.progress.unwrap();
        // Cancelling without changes does not touch the work tree file.
        svc.save_file_progress(
            &snapshot.session_id,
            "f.txt",
            MergeFinish {
                result: MergeResult::Cancel,
                lines: progress.lines.clone(),
                states: progress.states.clone(),
                content_modified: false,
            },
        )
        .await
        .unwrap();
        let worktree = String::from_utf8_lossy(&read_file_bytes(&dir, "f.txt")).into_owned();
        assert!(worktree.contains("<<<<<<<"));
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(only_row(&snapshot).reviewed, "the window was opened");

        // Nothing was saved, so finishing restores nothing and the merge
        // stays open.
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert!(outcome.resolved_files.is_empty());
        assert!(outcome.restored_files.is_empty());
        assert_eq!(outcome.remaining_conflicts, 1);
        assert!(!outcome.completed_operation);
    }

    #[tokio::test]
    async fn revert_after_accepting_a_side_rebuilds_the_conflict() {
        let dir = TempDir::new("revert-accept");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        svc.accept_side_quick(&snapshot.session_id, &["f.txt"], Side::Left)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "f.txt"), b"l1\nM2\nl3\nM4\nl5\n");
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert!(only_row(&snapshot).resolved);
        assert!(snapshot.can_finish);

        // Reverting a saved model result restores the conflicted file with
        // `git checkout -m` and drops the model.
        svc.revert_resolution(&snapshot.session_id, &["f.txt"])
            .await
            .unwrap();
        let worktree = String::from_utf8_lossy(&read_file_bytes(&dir, "f.txt")).into_owned();
        assert!(worktree.contains("<<<<<<<") && worktree.contains(">>>>>>>"));
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        let row = only_row(&snapshot);
        // No merge model until the file is opened again.
        assert_eq!(row.badge, None);
        assert!(!row.resolved && !row.reviewed);
        assert!(!snapshot.can_finish);

        // The model is rebuilt from the stages on the next open.
        let init = svc
            .open_file_merge(&snapshot.session_id, "f.txt")
            .await
            .unwrap();
        let progress = init.progress.unwrap();
        assert_eq!(progress.lines[1], "l2");
        assert_eq!(progress.lines[3], "l4");
        assert_states_resolved(&progress.states, &[(false, false), (false, false)]);
        let snapshot = svc.session_snapshot(&snapshot.session_id).await.unwrap();
        assert_eq!(only_row(&snapshot).badge, Some((0, 2)));
    }

    // ------------------------------------------------------------ path validation

    #[tokio::test]
    async fn session_actions_reject_paths_outside_the_session() {
        let dir = TempDir::new("path-guard");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        let status_before = git_out(&dir, &["status", "--porcelain"]);
        let config_before = fs::read(dir.join(".git").join("config")).unwrap();
        let escaped = dir.parent().unwrap().join(format!(
            "{}-escaped.txt",
            dir.file_name().unwrap().to_string_lossy()
        ));
        let escaped_str = escaped.to_string_lossy().into_owned();

        let attempts = [
            "../escaped.txt",
            "sub/../../escaped.txt",
            &escaped_str.clone(),
            "/etc/passwd",
            ".git/config",
            ".GIT/CONFIG",
        ];
        for path in attempts {
            let err = svc
                .open_file_merge(&snapshot.session_id, path)
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("not part of session"),
                "{path}: {err}"
            );
            let err = svc
                .save_file_progress(
                    &snapshot.session_id,
                    path,
                    MergeFinish {
                        result: MergeResult::Resolved,
                        lines: vec!["pwned".to_string()],
                        states: vec![],
                        content_modified: true,
                    },
                )
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("not part of session"),
                "{path}: {err}"
            );
        }

        // Accept / revert with the same spellings are no-ops.
        svc.accept_side_quick(
            &snapshot.session_id,
            &["../escaped.txt", ".git/config", ".GIT/CONFIG"],
            Side::Left,
        )
        .await
        .unwrap();
        svc.revert_resolution(&snapshot.session_id, &["../escaped.txt"])
            .await
            .unwrap();
        let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
        assert!(outcome.resolved_files.is_empty());
        assert_eq!(outcome.remaining_conflicts, 1);

        // Nothing outside the session was written.
        assert!(!escaped.exists());
        assert_eq!(
            fs::read(dir.join(".git").join("config")).unwrap(),
            config_before
        );
        assert_eq!(git_out(&dir, &["status", "--porcelain"]), status_before);
        assert!(
            String::from_utf8_lossy(&read_file_bytes(&dir, "f.txt")).contains("<<<<<<<"),
            "the conflicting file was not overwritten"
        );
    }

    #[test]
    fn nul_list_terminates_every_path() {
        assert_eq!(nul_list(&[]), Vec::<u8>::new());
        assert_eq!(
            nul_list(&["a.txt".to_string(), "b/c d.txt".to_string()]),
            b"a.txt\0b/c d.txt\0".to_vec()
        );
    }

    #[tokio::test]
    async fn ending_a_session_drops_it_and_unknown_ids_are_not_found() {
        let dir = TempDir::new("end-session");
        merge_two_conflicts_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);

        let snapshot = svc.start_session(&repo, None).await.unwrap();
        assert!(!svc.end_session("conflicts-nope"));
        assert!(svc.end_session(&snapshot.session_id));
        assert!(!svc.end_session(&snapshot.session_id));
        assert!(matches!(
            svc.session_snapshot(&snapshot.session_id).await,
            Err(CoreError::NotFound(_))
        ));
        assert!(matches!(
            svc.accept_and_finish(&snapshot.session_id).await,
            Err(CoreError::NotFound(_))
        ));
        assert!(matches!(
            svc.open_file_merge(&snapshot.session_id, "f.txt").await,
            Err(CoreError::NotFound(_))
        ));
        // A second session is independent of the dropped one.
        let second = svc.start_session(&repo, None).await.unwrap();
        assert_ne!(second.session_id, snapshot.session_id);
        assert_eq!(second.rows.len(), 1);
        assert!(svc.end_session(&second.session_id));
    }
    // Real shelf three-way conflicts use the shelf as Yours (:3). Exercise
    // both choices so accidentally swapping the panes cannot pass.
    #[tokio::test]
    async fn real_shelf_conflict_reverses_both_accept_directions() {
        use crate::commit::shelf::Shelf;
        for (side, expected) in [
            (Side::Left, &b"shelf\n"[..]),
            (Side::Right, &b"current\n"[..]),
        ] {
            let dir = TempDir::new("shelf-session");
            let storage = TempDir::new("shelf-session-storage");
            git(&dir, &["init", "-q", "-b", "main", "."]);
            git(&dir, &["config", "user.email", "test@example.com"]);
            git(&dir, &["config", "user.name", "Test"]);
            fs::write(dir.join("f.txt"), b"base\n").unwrap();
            commit_all(&dir, "base");
            fs::write(dir.join("f.txt"), b"shelf\n").unwrap();
            let exec = test_executor();
            let repo = open_repo(&exec, &dir);
            repo.refresh().await.unwrap();
            let mut shelf = Shelf::new(storage.0.clone()).unwrap();
            let item = shelf
                .shelve(&exec, &repo, &repo.status().changes, "test", true)
                .await
                .unwrap();
            fs::write(dir.join("f.txt"), b"current\n").unwrap();
            git(&dir, &["add", "f.txt"]);
            assert!(shelf
                .unshelve(&exec, &repo, &item.id, None, false)
                .await
                .unwrap());
            let svc = service(&exec);
            let snapshot = svc
                .start_session(&repo, Some(stash_context()))
                .await
                .unwrap();
            let view = svc
                .open_file_merge(&snapshot.session_id, "f.txt")
                .await
                .unwrap();
            assert_eq!(view.left, "shelf\n");
            assert_eq!(view.right, "current\n");
            svc.accept_side_quick(&snapshot.session_id, &["f.txt"], side)
                .await
                .unwrap();
            assert_eq!(read_file_bytes(&dir, "f.txt"), expected);
            let outcome = svc.accept_and_finish(&snapshot.session_id).await.unwrap();
            assert_eq!(outcome.remaining_conflicts, 0);
            assert!(!outcome.completed_operation);
            assert_eq!(read_file_bytes(&dir, "f.txt"), expected);
        }
    }

    // Reversed context also applies to Git's binary and delete/modify stages.
    #[tokio::test]
    async fn reversed_context_selects_binary_and_deleted_stage() {
        let dir = TempDir::new("reverse-binary-delete");
        binary_deleted_repo(&dir);
        let exec = test_executor();
        let repo = open_repo(&exec, &dir);
        let svc = service(&exec);
        let snapshot = svc
            .start_session(&repo, Some(stash_context()))
            .await
            .unwrap();
        svc.accept_side_quick(&snapshot.session_id, &["bin.dat", "del.txt"], Side::Left)
            .await
            .unwrap();
        assert_eq!(read_file_bytes(&dir, "bin.dat"), b"\x00\x01BIN-feature\x03");
        assert!(!dir.join("del.txt").exists());
        assert_eq!(
            git_out(&dir, &["ls-files", "-u", "--", "bin.dat", "del.txt"]),
            ""
        );
        assert_eq!(
            git_out(&dir, &["show", ":bin.dat"]),
            "\0\u{1}BIN-feature\u{3}"
        );
    }
}
