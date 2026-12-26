//! The shelf: IntelliJ's ShelveChangesManager — port of
//! `src/features/commit/shelf.ts`.
//!
//! Every shelved changelist is a binary patch (`<dir>/<id>.patch`) plus
//! metadata in `<dir>/shelf.json`. Unversioned files are included (their
//! blobs are recorded). The storage directory is injectable (production:
//! app data dir; tests: a temp dir).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;

use rebased_types::{Change, ChangeStatus, ShelfFileInfo, ShelfInfo};
use serde::{Deserialize, Serialize};

use crate::commit::git_ops::{self, delete_files_only, rollback_changes};
use crate::commit::patch::{
    apply_patch, build_patch, read_patch_utf8, split_patch, verify_apply_paths, PatchFile,
    PatchPurpose, PatchResult,
};
use crate::commit::{new_id, unix_now_secs};
use crate::error::CoreError;
use crate::exec::GitExecutor;
use crate::repo::{parse_status_v2, Repository, StatusSnapshot};

#[derive(Default)]
pub(crate) struct ShelfApplyOutcome {
    pub conflicts: bool,
    pub applied_paths: Vec<String>,
}

async fn read_worktree_status(
    exec: &GitExecutor,
    repo: &Repository,
) -> Result<StatusSnapshot, CoreError> {
    let output = exec
        .run(
            Some(repo.root()),
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=all",
            ],
        )
        .await?;
    let status = std::str::from_utf8(&output.stdout).map_err(|_| {
        CoreError::Invalid("Cannot determine which shelf paths were applied".into())
    })?;
    Ok(parse_status_v2(&repo.root().to_string_lossy(), status))
}

// This is a structural preflight, not a substitute for Git's apply checks.
fn has_patch_change(section: &str) -> bool {
    let body = || section.lines().skip(1);
    let has = |prefix: &str| body().any(|line| line.starts_with(prefix));
    has("@@ ")
        || (has("GIT binary patch") && (has("literal ") || has("delta ")))
        || has("new file mode ")
        || has("deleted file mode ")
        || (has("old mode ") && has("new mode "))
        || (has("rename from ") && has("rename to "))
        || (has("copy from ") && has("copy to "))
}

// These names become literal Git pathspecs after apply. Unlike a display
// decoder, never drop an escape or substitute a replacement character.
fn shelf_git_path(value: &str) -> Option<String> {
    if !value.starts_with('"') {
        return (!value.is_empty() && !value.contains(['\\', '"', '\0'])).then(|| value.to_owned());
    }
    let mut input = value.strip_prefix('"')?.strip_suffix('"')?.bytes();
    let mut bytes = Vec::with_capacity(value.len());
    while let Some(byte) = input.next() {
        bytes.push(match byte {
            b'"' => return None,
            b'\\' => match input.next()? {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                c @ (b'"' | b'\\') => c,
                high @ b'0'..=b'3' => {
                    let (mid @ b'0'..=b'7', low @ b'0'..=b'7') = (input.next()?, input.next()?)
                    else {
                        return None;
                    };
                    (high - b'0') * 64 + (mid - b'0') * 8 + (low - b'0')
                }
                _ => return None,
            },
            c => c,
        });
    }
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

// Git leaves spaces unquoted, including a literal " b/" in either name.
// Enumerate possible splits; callers must match a unique complete pair.
fn header_pairs(section: &str) -> impl Iterator<Item = (String, String)> + '_ {
    let header = section
        .lines()
        .next()
        .and_then(|s| s.strip_prefix("diff --git "))
        .unwrap_or_default();
    header.match_indices(' ').filter_map(move |(i, _)| {
        let right = &header[i + 1..];
        if !right.starts_with("b/") && !right.starts_with("\"b/") {
            return None;
        }
        let old = shelf_git_path(&header[..i])?;
        let new = shelf_git_path(right)?;
        Some((
            old.strip_prefix("a/")?.to_owned(),
            new.strip_prefix("b/")?.to_owned(),
        ))
    })
}

#[derive(Default)]
struct SectionPaths {
    old_marker: Option<String>,
    new_marker: Option<String>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copy_from: Option<String>,
    copy_to: Option<String>,
    added: bool,
    deleted: bool,
    text_hunk: bool,
}

impl SectionPaths {
    fn parse(section: &str) -> Option<Self> {
        let mut paths = Self::default();
        for line in section.lines().skip(1) {
            // Hunk content may itself look like path metadata. Only the
            // preamble supplies ownership; Git also checks its parsed scope.
            if line.starts_with("@@ ") {
                paths.text_hunk = true;
                break;
            }
            if line == "GIT binary patch" {
                break;
            }
            let (slot, value, marker) = if let Some(v) = line.strip_prefix("--- ") {
                (&mut paths.old_marker, v, true)
            } else if let Some(v) = line.strip_prefix("+++ ") {
                (&mut paths.new_marker, v, true)
            } else if let Some(v) = line.strip_prefix("rename from ") {
                (&mut paths.rename_from, v, false)
            } else if let Some(v) = line.strip_prefix("rename to ") {
                (&mut paths.rename_to, v, false)
            } else if let Some(v) = line.strip_prefix("copy from ") {
                (&mut paths.copy_from, v, false)
            } else if let Some(v) = line.strip_prefix("copy to ") {
                (&mut paths.copy_to, v, false)
            } else {
                if line.starts_with("new file mode ") {
                    if paths.added {
                        return None;
                    }
                    paths.added = true;
                }
                if line.starts_with("deleted file mode ") {
                    if paths.deleted {
                        return None;
                    }
                    paths.deleted = true;
                }
                continue;
            };
            if slot.is_some() {
                return None;
            }
            // Git can delimit unquoted names containing spaces with a tab.
            let value = if marker {
                value.split('\t').next()?
            } else {
                value
            };
            *slot = Some(shelf_git_path(value)?);
        }
        Some(paths)
    }

    fn movement(&self) -> Option<Option<(&str, &str, ChangeStatus)>> {
        match (
            self.rename_from.as_deref(),
            self.rename_to.as_deref(),
            self.copy_from.as_deref(),
            self.copy_to.as_deref(),
        ) {
            (Some(old), Some(new), None, None) => Some(Some((old, new, ChangeStatus::Renamed))),
            (None, None, Some(old), Some(new)) => Some(Some((old, new, ChangeStatus::Copied))),
            (None, None, None, None) => Some(None),
            _ => None,
        }
    }

    fn matches(&self, file: &PatchFile) -> bool {
        let old = file.old_path.as_deref().unwrap_or(&file.path);
        let new = file.path.as_str();
        let added = file.status == ChangeStatus::Added;
        let deleted = file.status == ChangeStatus::Deleted;
        if self.added != added || self.deleted != deleted || (added && deleted) {
            return false;
        }
        match self.movement() {
            Some(Some((source, dest, kind)))
                if source == old
                    && dest == new
                    && file.status == kind
                    && file.old_path.is_some() => {}
            Some(None)
                if file.old_path.is_none()
                    && !matches!(file.status, ChangeStatus::Renamed | ChangeStatus::Copied) => {}
            _ => return false,
        }
        let side = |marker: &str, prefix: &str, path: &str, absent: bool| {
            if absent {
                marker == "/dev/null"
            } else {
                marker.strip_prefix(prefix) == Some(path)
            }
        };
        match (&self.old_marker, &self.new_marker) {
            (Some(before), Some(after)) => {
                side(before, "a/", old, added) && side(after, "b/", new, deleted)
            }
            (None, None) => !self.text_hunk,
            _ => false,
        }
    }
}

// A non-empty raw diff does not prove the patch holds every change.
// Validate the whole shelf before even a partial apply: archiving the
// selected paths also rewrites the remaining sections.
fn checked_sections(patch: &str, files: &[PatchFile]) -> Result<Vec<(String, String)>, CoreError> {
    let mut sections = split_patch(patch);
    let expected: HashMap<_, _> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let invalid = || {
        CoreError::Invalid(
            "Shelf patch has missing, duplicate, or incomplete file sections. No changes applied."
                .into(),
        )
    };
    if files.is_empty() || expected.len() != files.len() || sections.len() != files.len() {
        return Err(invalid());
    }
    let mut seen = HashSet::new();
    for (path, section) in &mut sections {
        let mut pairs = header_pairs(section).filter_map(|(old, new)| {
            let (key, file) = expected.get_key_value(new.as_str())?;
            (old == file.old_path.as_deref().unwrap_or(&file.path)).then_some((*key, *file))
        });
        let (key, file) = pairs.next().ok_or_else(invalid)?;
        if key.is_empty()
            || pairs.next().is_some()
            || !seen.insert(key)
            || !has_patch_change(section)
            || !SectionPaths::parse(section).is_some_and(|paths| paths.matches(file))
        {
            return Err(invalid());
        }
        *path = key.to_owned();
    }
    Ok(sections)
}

/// Metadata record persisted in `shelf.json` (camelCase, mirrors the
/// reference `StoredShelf`).
/// A shelved changelist as stored in `shelf.json` (fields are
/// module-private; the type is public because [`Shelf::get`] exposes it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredShelf {
    id: String,
    root: String,
    name: String,
    date: i64,
    files: Vec<PatchFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted: Option<bool>,
}

/// A shelf id names a file (`<id>.patch`) below the storage directory, so it
/// must stay a single, plain path component: ASCII alphanumerics, `_` and
/// `-` only. This refuses `/`, `\`, `..` and every other path-traversal
/// character before an id reaches [`Shelf::patch_path`].
fn validate_shelf_id(id: &str) -> Result<(), CoreError> {
    if !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Ok(());
    }
    Err(CoreError::Invalid(format!("invalid shelf id: {id:?}")))
}

/// The shelf storage: `<dir>/{id}.patch` + `shelf.json`.
pub struct Shelf {
    dir: PathBuf,
    items: Vec<StoredShelf>,
}

pub(super) struct PreparedShelf<'a> {
    repo: &'a Repository,
    changes: &'a [Change],
    rollback: bool,
    result: PatchResult,
}

impl Shelf {
    /// Opens (creating if needed) the shelf directory and loads
    /// `shelf.json` (missing / corrupt → empty shelf).
    pub fn new(dir: PathBuf) -> Result<Shelf, CoreError> {
        std::fs::create_dir_all(&dir)?;
        let items = std::fs::read_to_string(dir.join("shelf.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Ok(Shelf { dir, items })
    }

    fn save(&self) -> Result<(), CoreError> {
        let text = serde_json::to_string_pretty(&self.items)
            .map_err(|e| CoreError::Other(format!("shelf not serializable: {e}")))?;
        std::fs::write(self.dir.join("shelf.json"), text)?;
        Ok(())
    }

    /// `<dir>/<id>.patch`; the id must already be validated (see
    /// [`validate_shelf_id`]) so that the path stays inside the shelf dir.
    fn patch_path(&self, id: &str) -> Result<PathBuf, CoreError> {
        validate_shelf_id(id)?;
        Ok(self.dir.join(format!("{id}.patch")))
    }

    /// The stored patch text of a shelf (empty when the file is gone or the
    /// id is not a plain shelf id).
    pub fn read_patch(&self, id: &str) -> String {
        let path = match self.patch_path(id) {
            Ok(path) => path,
            Err(_) => return String::new(),
        };
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// The shelves, newest first, mapped onto the wire `ShelfInfo` DTOs.
    pub fn list(&self) -> Vec<ShelfInfo> {
        let mut items = self.items.clone();
        items.sort_by_key(|a| std::cmp::Reverse(a.date));
        items
            .into_iter()
            .map(|s| ShelfInfo {
                id: s.id,
                root: s.root.clone(),
                name: s.name,
                date: s.date,
                deleted: s.deleted,
                files: s
                    .files
                    .into_iter()
                    .map(|f| ShelfFileInfo {
                        root: s.root.clone(),
                        path: f.path,
                        old_path: f.old_path,
                        status: f.status,
                        index: None,
                        work_tree: None,
                        additions: None,
                        deletions: None,
                        binary: f.binary,
                        old_blob: f.old_blob,
                        new_blob: f.new_blob,
                    })
                    .collect(),
            })
            .collect()
    }

    /// A shelf by id (`None` for an id that is not a plain shelf id).
    pub fn get(&self, id: &str) -> Option<&StoredShelf> {
        validate_shelf_id(id).ok()?;
        self.items.iter().find(|s| s.id == id)
    }

    /// The root of a shelf (for finding its repository).
    pub fn root_of(&self, id: &str) -> Option<&str> {
        self.get(id).map(|s| s.root.as_str())
    }

    /// Saves changes to the shelf; when `rollback`, reverts them in the
    /// work tree (Shelve Changes). Unversioned files are deleted from disk
    /// when rolling back, like the reference.
    pub async fn shelve(
        &mut self,
        exec: &GitExecutor,
        repo: &Repository,
        changes: &[Change],
        name: &str,
        rollback: bool,
    ) -> Result<ShelfInfo, CoreError> {
        let prepared = Self::prepare(exec, repo, changes, rollback).await?;
        self.store_prepared(exec, prepared, name).await
    }

    /// Prepare every root before saving a patch or rolling back the first one.
    pub(super) async fn prepare<'a>(
        exec: &GitExecutor,
        repo: &'a Repository,
        changes: &'a [Change],
        rollback: bool,
    ) -> Result<PreparedShelf<'a>, CoreError> {
        #[cfg(not(unix))]
        if rollback && !changes.is_empty() {
            return Err(CoreError::Invalid(
                "safe deletion is not supported on this platform".into(),
            ));
        }
        if rollback {
            let head = git_ops::has_head(exec, repo).await?;
            git_ops::require_file_targets(exec, repo, &crate::commit::change_paths(changes), head)
                .await?;
            git_ops::require_unoccupied_rollback_sources(repo, changes)?;
        }
        let result = build_patch(exec, repo, changes, PatchPurpose::Shelf { rollback }).await?;
        if result.files.is_empty() {
            return Err(CoreError::Invalid(
                "The selected changes affect only directories and no files, so they cannot be shelved"
                    .into(),
            ));
        }
        checked_sections(&result.patch, &result.files)?;
        Ok(PreparedShelf {
            repo,
            changes,
            rollback,
            result,
        })
    }

    pub(super) async fn store_prepared(
        &mut self,
        exec: &GitExecutor,
        prepared: PreparedShelf<'_>,
        name: &str,
    ) -> Result<ShelfInfo, CoreError> {
        let PreparedShelf {
            repo,
            changes,
            rollback,
            result,
        } = prepared;
        let id = new_id("shelf");
        std::fs::write(self.patch_path(&id)?, &result.patch)?;
        let item = StoredShelf {
            id: id.clone(),
            root: repo.root().to_string_lossy().into_owned(),
            name: {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    "Shelved changes".to_string()
                } else {
                    trimmed.to_string()
                }
            },
            date: unix_now_secs(),
            files: result.files,
            deleted: None,
        };
        self.items.push(item);
        self.save()?;
        if rollback {
            rollback_changes(exec, repo, changes, true).await?;
            let unversioned: Vec<String> = changes
                .iter()
                .filter(|c| c.status == ChangeStatus::Unversioned)
                .map(|c| c.path.clone())
                .collect();
            delete_files_only(repo, &unversioned)?;
        }
        Ok(self
            .list()
            .into_iter()
            .find(|s| s.id == id)
            .expect("just added"))
    }

    pub(super) fn validated_sections(
        &self,
        id: &str,
        paths: Option<&[String]>,
    ) -> Result<Vec<(String, String)>, CoreError> {
        let item = self
            .get(id)
            .ok_or_else(|| CoreError::NotFound(format!("Shelved changeList {id} not found")))?;
        if paths.is_some_and(|selected| {
            selected
                .iter()
                .any(|name| !item.files.iter().any(|file| file.path == *name))
        }) {
            return Err(CoreError::Invalid(
                "The selected shelf files have changed. Refresh the shelf and try again.".into(),
            ));
        }
        checked_sections(&self.read_patch(id), &item.files)
    }

    pub(super) async fn preflight_unshelve(
        &self,
        exec: &GitExecutor,
        repo: &Repository,
        id: &str,
        paths: Option<&[String]>,
    ) -> Result<(), CoreError> {
        let item = self
            .get(id)
            .ok_or_else(|| CoreError::NotFound(format!("Shelf {id} not found")))?;
        if item.root != repo.root().to_string_lossy() {
            return Err(CoreError::Invalid(
                "Shelf belongs to another repository".into(),
            ));
        }
        let sections = self.validated_sections(id, paths)?;
        let (patch, files) = selected_patch(&sections, &item.files, paths);
        if patch.is_empty() {
            return Ok(());
        }
        verify_apply_paths(exec, repo, &patch, &files).await
    }

    /// Applies shelved files to the work tree. `paths` limits the files
    /// (the whole shelf otherwise). Applied files are removed from the
    /// shelf when `remove_applied`; an emptied shelf goes to Recently
    /// Deleted. Returns whether applying ended with conflicts.
    pub async fn unshelve(
        &mut self,
        exec: &GitExecutor,
        repo: &Repository,
        id: &str,
        paths: Option<&[String]>,
        remove_applied: bool,
    ) -> Result<bool, CoreError> {
        Ok(self
            .unshelve_with_outcome(exec, repo, id, paths, remove_applied)
            .await?
            .conflicts)
    }

    pub(crate) async fn unshelve_with_outcome(
        &mut self,
        exec: &GitExecutor,
        repo: &Repository,
        id: &str,
        paths: Option<&[String]>,
        remove_applied: bool,
    ) -> Result<ShelfApplyOutcome, CoreError> {
        validate_shelf_id(id)?;
        let Some(idx) = self.items.iter().position(|s| s.id == id) else {
            return Err(CoreError::NotFound(format!(
                "Shelved changeList {id} not found"
            )));
        };
        if self.items[idx].root != repo.root().to_string_lossy() {
            return Err(CoreError::Invalid(
                "Shelf belongs to another repository".into(),
            ));
        }
        let sections = self.validated_sections(id, paths)?;
        let (patch, files) = selected_patch(&sections, &self.items[idx].files, paths);
        if patch.trim().is_empty() {
            return Ok(ShelfApplyOutcome::default());
        }
        let before = read_worktree_status(exec, repo).await?;
        let dirty: HashSet<&str> = before
            .changes
            .iter()
            .chain(&before.unversioned)
            .flat_map(|change| [Some(change.path.as_str()), change.old_path.as_deref()])
            .flatten()
            .collect();
        let conflicts = apply_patch(exec, repo, &patch, &files).await?;
        let after = read_worktree_status(exec, repo).await?;
        // A selected name alone is not evidence of an applied change. Keep
        // no-op, conflicted and preexisting dirty paths on the original shelf.
        let files: Vec<_> = files
            .into_iter()
            .filter(|f| {
                !dirty.contains(f.path.as_str())
                    && f.old_path.as_deref().is_none_or(|old| !dirty.contains(old))
                    && !after.conflicts.iter().any(|change| {
                        change.path == f.path || f.old_path.as_deref() == Some(&change.path)
                    })
                    && after.changes.iter().any(|change| change.path == f.path)
            })
            .collect();
        if remove_applied && !files.is_empty() {
            if files.len() == self.items[idx].files.len() {
                // The whole shelf was applied.
                self.items[idx].deleted = Some(true);
            } else {
                // Applied files move to a new entry in Recently Deleted,
                // the rest stays.
                let applied_id = new_id("shelf-applied");
                let applied_patch: String = sections
                    .iter()
                    .filter(|(path, _)| files.iter().any(|file| &file.path == path))
                    .map(|(_, section)| section.as_str())
                    .collect();
                std::fs::write(self.patch_path(&applied_id)?, applied_patch)?;
                let (root, name, date) = {
                    let item = &self.items[idx];
                    (item.root.clone(), item.name.clone(), item.date)
                };
                self.items.push(StoredShelf {
                    id: applied_id,
                    root,
                    name,
                    date,
                    files: files.clone(),
                    deleted: Some(true),
                });
                let remaining: Vec<PatchFile> = self.items[idx]
                    .files
                    .iter()
                    .filter(|f| !files.contains(f))
                    .cloned()
                    .collect();
                let remaining_patch: String = sections
                    .iter()
                    .filter(|(path, _)| remaining.iter().any(|file| &file.path == path))
                    .map(|(_, section)| section.as_str())
                    .collect();
                std::fs::write(self.patch_path(id)?, remaining_patch)?;
                self.items[idx].files = remaining;
            }
        }
        self.save()?;
        Ok(ShelfApplyOutcome {
            conflicts,
            applied_paths: files.into_iter().map(|file| file.path).collect(),
        })
    }

    /// Rename without publishing the candidate until its metadata is on disk.
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), CoreError> {
        validate_shelf_id(id)?;
        let index = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| CoreError::NotFound("The selected shelf no longer exists".into()))?;
        if self.items[index].name == name {
            return Ok(());
        }
        let mut candidate = self.items.clone();
        candidate[index].name = name.to_string();
        self.replace_metadata(candidate)
    }

    fn replace_metadata(&mut self, candidate: Vec<StoredShelf>) -> Result<(), CoreError> {
        let text = serde_json::to_string_pretty(&candidate)
            .map_err(|e| CoreError::Other(format!("shelf not serializable: {e}")))?;
        // Never truncate the previous metadata on a failed write. The temp
        // file stays in this directory so the final replacement is atomic.
        let temporary = self.dir.join(new_id("shelf-metadata-tmp"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) =
            written.and_then(|_| std::fs::rename(&temporary, self.dir.join("shelf.json")))
        {
            let _ = std::fs::remove_file(&temporary);
            return Err(error.into());
        }
        self.items = candidate;
        Ok(())
    }

    /// Delete moves to Recently Deleted; deleting an already deleted
    /// shelf (or `permanently`) removes it for good.
    pub fn delete(&mut self, ids: &[String], permanently: bool) -> Result<(), CoreError> {
        for id in ids {
            validate_shelf_id(id)?;
        }
        for id in ids {
            let Some(idx) = self.items.iter().position(|s| &s.id == id) else {
                continue;
            };
            if self.items[idx].deleted == Some(true) || permanently {
                self.items.remove(idx);
                let _ = std::fs::remove_file(self.patch_path(id)?);
            } else {
                self.items[idx].deleted = Some(true);
            }
        }
        self.save()
    }

    /// Removes files from a shelved changelist; an emptied shelf goes to
    /// Recently Deleted.
    pub fn delete_files(&mut self, id: &str, paths: &[String]) -> Result<(), CoreError> {
        validate_shelf_id(id)?;
        let Some(idx) = self.items.iter().position(|s| s.id == id) else {
            return Ok(());
        };
        let sections = self.validated_sections(id, Some(paths))?;
        self.items[idx].files.retain(|f| !paths.contains(&f.path));
        if self.items[idx].files.is_empty() {
            return self.delete(&[id.to_string()], false);
        }
        let patch: String = sections
            .iter()
            .filter(|(path, _)| !paths.contains(path))
            .map(|(_, section)| section.as_str())
            .collect();
        std::fs::write(self.patch_path(id)?, patch)?;
        self.save()
    }

    /// Restores shelves from Recently Deleted.
    pub fn restore(&mut self, ids: &[String]) -> Result<(), CoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut candidate = self.items.clone();
        for id in ids {
            validate_shelf_id(id)?;
            let item = candidate
                .iter_mut()
                .find(|s| s.id == *id && s.deleted == Some(true))
                .ok_or_else(|| {
                    CoreError::Invalid(
                        "The selected shelves changed. Refresh and try again.".into(),
                    )
                })?;
            item.deleted = None;
        }
        self.replace_metadata(candidate)
    }

    /// Permanently deletes all applied (Recently Deleted) shelves.
    pub fn clean_deleted(&mut self, root: &str) -> Result<(), CoreError> {
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|s| s.root == root && s.deleted == Some(true))
            .map(|s| s.id.clone())
            .collect();
        self.delete(&ids, true)
    }

    /// Patch text of some files of a shelf (the whole patch otherwise).
    pub fn patch_for(&self, id: &str, paths: Option<&[String]>) -> String {
        let Some(paths) = paths else {
            return self.read_patch(id);
        };
        let Ok(sections) = self.validated_sections(id, Some(paths)) else {
            return String::new();
        };
        paths
            .iter()
            .map(|p| {
                sections
                    .iter()
                    .find(|(k, _)| k == p)
                    .map(|(_, s)| s.as_str())
                    .unwrap_or("")
            })
            .collect::<Vec<_>>()
            .join("")
    }

    /// Imports a patch file into the shelf as a new shelved changelist.
    pub fn import_patch(&mut self, root: &str, name: &str, patch: &str) -> Result<(), CoreError> {
        self.import_selection(root, [Ok((name.to_string(), patch.to_string()))])
    }

    // The picker is one decision. Stream and validate one file at a time,
    // publish metadata once, and clean up only the files this call created.
    fn import_selection(
        &mut self,
        root: &str,
        patches: impl IntoIterator<Item = Result<(String, String), CoreError>>,
    ) -> Result<(), CoreError> {
        let mut created = Vec::new();
        let result = (|| {
            let mut candidate = self.items.clone();
            for selected in patches {
                let (name, patch) = selected?;
                let row = Self::import_entry(root, &name, &patch)?;
                let path = self.patch_path(&row.id)?;
                let mut output = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                created.push(path);
                output.write_all(patch.as_bytes())?;
                output.sync_all()?;
                candidate.push(row);
            }
            if !created.is_empty() {
                self.replace_metadata(candidate)?;
            }
            Ok(())
        })();
        if result.is_err() {
            for path in created {
                let _ = std::fs::remove_file(path);
            }
        }
        result
    }

    fn import_entry(root: &str, name: &str, patch: &str) -> Result<StoredShelf, CoreError> {
        let invalid = || {
            CoreError::Invalid(format!(
            "{name} does not contain complete, unambiguous Git patch file sections. Choose a patch created by Git or Rebased."
        ))
        };
        let mut files = Vec::new();
        for (_, section) in split_patch(patch) {
            let paths = SectionPaths::parse(&section).ok_or_else(invalid)?;
            let (path, old_path, status) = match paths.movement().ok_or_else(invalid)? {
                Some((old, path, status)) => (path.to_owned(), Some(old.to_owned()), status),
                None => {
                    // Without rename or copy metadata, only a unique symmetric
                    // Git header is admissible.
                    let mut same = header_pairs(&section).filter(|(old, new)| old == new);
                    let (_, path) = same.next().ok_or_else(invalid)?;
                    if same.next().is_some() {
                        return Err(invalid());
                    }
                    let status = if paths.added {
                        ChangeStatus::Added
                    } else if paths.deleted {
                        ChangeStatus::Deleted
                    } else {
                        ChangeStatus::Modified
                    };
                    (path, None, status)
                }
            };
            let (old_blob, new_blob) = section
                .lines()
                .find_map(|l| l.strip_prefix("index "))
                .and_then(parse_index_blobs)
                .unwrap_or((None, None));
            files.push(PatchFile {
                path,
                old_path,
                status,
                old_blob,
                new_blob,
                binary: None,
            });
        }
        checked_sections(patch, &files).map_err(|_| invalid())?;
        Ok(StoredShelf {
            id: new_id("shelf"),
            root: root.to_string(),
            name: name.to_string(),
            date: unix_now_secs(),
            files,
            deleted: None,
        })
    }
}

fn selected_patch(
    sections: &[(String, String)],
    files: &[PatchFile],
    paths: Option<&[String]>,
) -> (String, Vec<PatchFile>) {
    let includes = |path: &String| paths.is_none_or(|ps| ps.contains(path));
    let patch = sections
        .iter()
        .filter(|(path, _)| includes(path))
        .map(|(_, section)| section.as_str())
        .collect();
    let files = files
        .iter()
        .filter(|file| includes(&file.path))
        .cloned()
        .collect();
    (patch, files)
}

/// `index <hex>..<hex>` blob hashes (all-zero hashes → `None`).
fn parse_index_blobs(rest: &str) -> Option<(Option<String>, Option<String>)> {
    let dotdot = rest.find("..")?;
    let old = &rest[..dotdot];
    let after = &rest[dotdot + 2..];
    let hex_len = after
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(after.len());
    let new = &after[..hex_len];
    let is_zero = |s: &str| !s.is_empty() && s.bytes().all(|b| b == b'0');
    Some((
        (!is_zero(old)).then(|| old.to_string()),
        (!is_zero(new)).then(|| new.to_string()),
    ))
}

/// Allows applying a patch that lives as a file on disk (Import Patches…).
pub async fn import_patch_files(
    shelf: &mut Shelf,
    root: &str,
    files: &[PathBuf],
) -> Result<(), CoreError> {
    shelf.import_selection(
        root,
        files.iter().map(|file| {
            let name = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "imported".into());
            Ok((name, read_patch_utf8(file)?))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::patch::CreatePatchOptions;
    use crate::commit::testutil::{
        commit_all, find, init_repo, open_repo, out, test_executor, TempDir,
    };
    use std::fs;

    #[test]
    fn shelf_section_checks_all_declared_paths() {
        let file = PatchFile {
            path: "dir with space/界.txt".into(),
            old_path: Some("previous.txt".into()),
            status: ChangeStatus::Renamed,
            old_blob: None,
            new_blob: None,
            binary: None,
        };
        let mut paths = SectionPaths {
            old_marker: Some("a/previous.txt".into()),
            new_marker: Some("b/dir with space/界.txt".into()),
            rename_from: Some("previous.txt".into()),
            rename_to: Some("dir with space/界.txt".into()),
            text_hunk: true,
            ..Default::default()
        };
        assert!(paths.matches(&file));
        paths.new_marker = Some("b/unselected.txt".into());
        assert!(!paths.matches(&file));
        paths.new_marker = Some("b/dir with space/界.txt".into());
        paths.rename_from = Some("unselected.txt".into());
        assert!(!paths.matches(&file));
        paths.rename_from = Some("previous.txt".into());
        paths.old_marker = None;
        assert!(!paths.matches(&file));
    }

    #[tokio::test]
    async fn shelf_rejects_unbound_selection_without_writing_git_or_shelf() {
        let exec = test_executor();
        let fixture = TempDir::new("shelf-path-owner");
        let storage = TempDir::new("shelf-path-owner-storage");
        let root = fixture.path();
        init_repo(&exec, root).await;
        std::fs::write(root.join("selected.txt"), "baseline\n").unwrap();
        std::fs::write(root.join("neighbor.txt"), "untouched\n").unwrap();
        commit_all(&exec, root, "base").await;
        std::fs::write(root.join("selected.txt"), "selected edit\n").unwrap();
        let repo = open_repo(&exec, root);
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let id = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "ownership", true)
            .await
            .unwrap()
            .id
            .clone();
        let saved_patch = shelf.read_patch(&id);
        let snapshot = || {
            [".git/HEAD", ".git/index", "selected.txt", "neighbor.txt"]
                .map(|p| std::fs::read(root.join(p)).unwrap())
        };
        let original = snapshot();
        let meta = std::fs::read(storage.path().join("shelf.json")).unwrap();
        let mut mismatched = shelf.get(&id).unwrap().files.clone();
        mismatched[0].path = "neighbor.txt".into();
        assert!(apply_patch(&exec, &repo, &saved_patch, &mismatched)
            .await
            .is_err());
        assert_eq!(snapshot(), original);
        assert_eq!(
            std::fs::read(storage.path().join("shelf.json")).unwrap(),
            meta
        );
        assert_eq!(shelf.read_patch(&id), saved_patch);
        shelf
            .unshelve(&exec, &repo, &id, Some(&["selected.txt".to_string()]), true)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("selected.txt")).unwrap(),
            "selected edit\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("neighbor.txt")).unwrap(),
            "untouched\n"
        );
    }

    #[tokio::test]
    async fn shelf_owns_paths_for_real_git_empty_add_and_delete() {
        let exec = test_executor();
        let temp = TempDir::new("shelf-add-delete-paths");
        let storage = TempDir::new("shelf-add-delete-data");
        let root = temp.path();
        init_repo(&exec, root).await;
        std::fs::write(root.join("remove this.txt"), b"retained baseline\n").unwrap();
        std::fs::write(root.join("untouched.txt"), b"keep\n").unwrap();
        commit_all(&exec, root, "base").await;
        std::fs::remove_file(root.join("remove this.txt")).unwrap();
        std::fs::write(root.join("空 file.txt"), b"").unwrap();
        let repo = open_repo(&exec, root);
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "add and delete", true)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("remove this.txt")).unwrap(),
            b"retained baseline\n"
        );
        assert!(!root.join("空 file.txt").exists());
        assert!(!shelf
            .unshelve(&exec, &repo, &item.id, None, true)
            .await
            .unwrap());
        assert!(!root.join("remove this.txt").exists());
        assert_eq!(std::fs::read(root.join("空 file.txt")).unwrap(), b"");
        assert_eq!(
            std::fs::read(root.join("untouched.txt")).unwrap(),
            b"keep\n"
        );
    }

    /// All local changes + unversioned files of a refreshed repo.
    fn local_changes(repo: &Repository) -> Vec<Change> {
        let snap = repo.status();
        let mut all = snap.changes.clone();
        all.extend(snap.unversioned.clone());
        all
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shelf_round_trips_original_bytes_despite_display_only_diff_settings() {
        let exec = test_executor();
        let a = TempDir::new("shelf-convert-a");
        let b = TempDir::new("shelf-convert-b");
        let storage = TempDir::new("shelf-convert-storage");
        for root in [a.path(), b.path()] {
            init_repo(&exec, root).await;
            fs::write(
                root.join(".gitattributes"),
                "f diff=summary\ng diff=summary\n",
            )
            .unwrap();
            for path in ["f", "g", "peer"] {
                fs::write(root.join(path), "title\nOLD\n").unwrap();
            }
            commit_all(&exec, root, "base").await;
            // Legitimate display conversions hide the second line. A shelf must not.
            exec.run(
                Some(root),
                &["config", "diff.summary.textconv", "head -n 1"],
            )
            .await
            .unwrap();
            exec.run(Some(root), &["config", "diff.noprefix", "true"])
                .await
                .unwrap();
            for path in ["f", "g", "peer"] {
                fs::write(root.join(path), format!("title\nNEW {path}\n")).unwrap();
            }
            exec.run(Some(root), &["add", "--", "f"]).await.unwrap();
        }
        let snapshot = || {
            [".git/HEAD", ".git/index", "f", "g", "peer"]
                .map(|p| fs::read(a.path().join(p)).unwrap())
        };
        let untouched = snapshot();
        let repo = open_repo(&exec, b.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "safe", true)
            .await
            .unwrap();
        let patch = shelf.read_patch(&item.id);
        assert_eq!(item.files.len(), 3);
        for path in ["f", "g", "peer"] {
            assert_eq!(fs::read(b.path().join(path)).unwrap(), b"title\nOLD\n");
            assert!(
                patch.contains(&format!("diff --git a/{path} b/{path}\n")),
                "missing section {path}"
            );
            assert!(patch.contains(&format!("-OLD\n+NEW {path}\n")));
        }
        assert!(!shelf
            .unshelve(&exec, &repo, &item.id, None, true)
            .await
            .unwrap());
        for path in ["f", "g", "peer"] {
            assert_eq!(
                fs::read_to_string(b.path().join(path)).unwrap(),
                format!("title\nNEW {path}\n")
            );
        }
        assert_eq!(snapshot(), untouched);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shelf_matches_complete_header_pairs_even_when_paths_contain_the_separator() {
        let exec = test_executor();
        let dir = TempDir::new("shelf-ambiguous");
        let storage = TempDir::new("shelf-ambiguous-storage");
        init_repo(&exec, dir.path()).await;
        fs::create_dir(dir.path().join("nested b")).unwrap();
        // Git's unquoted header also contains " b/" inside the filename.
        for file in ["nested b/f", "f", "原名"] {
            fs::write(dir.path().join(file), format!("old {file}\n")).unwrap();
        }
        commit_all(&exec, dir.path(), "base").await;
        for file in ["nested b/f", "f"] {
            fs::write(dir.path().join(file), format!("keep {file}\n")).unwrap();
        }
        exec.run(Some(dir.path()), &["mv", "原名", "nested b/new"])
            .await
            .unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let result = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "spaces", true)
            .await
            .unwrap();
        let selected = ["nested b/f".to_owned()];
        let text = shelf.patch_for(&result.id, Some(&selected));
        assert!(text.contains("+keep nested b/f"));
        assert!(!text.contains("+keep f") && !text.contains("rename to"));
        let bytes = |file: &str| fs::read_to_string(dir.path().join(file)).unwrap();
        assert_eq!(bytes("nested b/f"), "old nested b/f\n");
        assert!(!shelf
            .unshelve(&exec, &repo, &result.id, Some(&selected), true)
            .await
            .unwrap());
        assert_eq!(bytes("nested b/f"), "keep nested b/f\n");
        assert_eq!(bytes("f"), "old f\n");
        assert_eq!(bytes("原名"), "old 原名\n");
        assert!(!shelf
            .unshelve(&exec, &repo, &result.id, None, true)
            .await
            .unwrap());
        assert_eq!(bytes("f"), "keep f\n");
        assert_eq!(bytes("nested b/new"), "old 原名\n");
        assert!(!dir.path().join("原名").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shelf_refuses_multiple_matching_path_pairs_before_saving_or_reverting_any_file() {
        let exec = test_executor();
        let dir = TempDir::new("shelf-collision");
        let storage = TempDir::new("shelf-collision-storage");
        let root = dir.path();
        init_repo(&exec, root).await;
        fs::create_dir(root.join("a b")).unwrap();
        fs::create_dir(root.join("b b")).unwrap();
        fs::write(root.join("a"), "first\n").unwrap();
        fs::write(root.join("a b/b"), "second\n").unwrap();
        commit_all(&exec, root, "base").await;
        // Both renames produce the same unquoted header "a/a b/b b/c".
        for (old, new) in [("a", "b b/c"), ("a b/b", "c")] {
            exec.run(Some(root), &["mv", old, new]).await.unwrap();
        }
        let repo = open_repo(&exec, root);
        repo.refresh().await.unwrap();
        let changes = local_changes(&repo);
        let snapshot =
            || [".git/HEAD", ".git/index", "b b/c", "c"].map(|p| fs::read(root.join(p)).unwrap());
        let before = snapshot();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let ambiguous = exec
            .run(Some(root), &["diff", "--cached", "--binary", "-M", "HEAD"])
            .await
            .unwrap()
            .stdout_utf8();
        assert_eq!(ambiguous.matches("diff --git a/a b/b b/c\n").count(), 2);
        assert!(shelf
            .import_patch(&root.to_string_lossy(), "ambiguous", &ambiguous)
            .is_err());
        let result = shelf
            .shelve(&exec, &repo, &changes, "ambiguous", true)
            .await;
        assert_eq!(snapshot(), before);
        assert!(result.unwrap_err().to_string().contains("patch"));
        assert!(!root.join("a").exists() && !root.join("a b/b").exists());
        assert!(shelf.list().is_empty());
        assert!(fs::read_dir(storage.path()).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unshelve_rejects_inconsistent_sections_before_applying_even_a_valid_peer() {
        let exec = test_executor();
        let dir = TempDir::new("shelf-missing");
        let storage = TempDir::new("shelf-missing-storage");
        init_repo(&exec, dir.path()).await;
        for file in ["f", "peer"] {
            fs::write(dir.path().join(file), "old\n").unwrap();
        }
        commit_all(&exec, dir.path(), "base").await;
        for file in ["f", "peer"] {
            fs::write(dir.path().join(file), "new\n").unwrap();
        }
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let id = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "test", true)
            .await
            .unwrap()
            .id;
        let patch = shelf.read_patch(&id);
        let snapshot = || {
            [".git/HEAD", ".git/index", "f", "peer"].map(|p| fs::read(dir.path().join(p)).unwrap())
        };
        let before = snapshot();
        let metadata = fs::read(storage.path().join("shelf.json")).unwrap();
        let peer = shelf.patch_for(&id, Some(&["peer".into()]));
        assert!(shelf
            .unshelve(
                &exec,
                &repo,
                &id,
                Some(&["peer".into(), "gone".into()]),
                true
            )
            .await
            .is_err());
        assert_eq!(snapshot(), before);
        for invalid in [
            String::new(),
            peer.clone(),
            format!("{patch}{peer}"),
            format!("diff --git a/f b/f\n{peer}"),
            patch.replace("a/f b/f", "f f"),
            patch.replace("a/f b/f", "a/unrelated b/f"),
            patch.replace("a/f b/f", "a/f b/other b/f"),
        ] {
            fs::write(shelf.patch_path(&id).unwrap(), &invalid).unwrap();
            assert!(shelf.delete_files(&id, &["peer".into()]).is_err());
            for selected in [None, Some(&["peer".to_string()][..])] {
                let err = shelf
                    .unshelve(&exec, &repo, &id, selected, true)
                    .await
                    .unwrap_err();
                assert!(err.to_string().contains("patch"));
                assert_eq!(snapshot(), before);
                assert_eq!(
                    fs::read(storage.path().join("shelf.json")).unwrap(),
                    metadata
                );
                assert_eq!(shelf.read_patch(&id), invalid);
                assert_eq!(shelf.list().len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn shelve_unshelve_lifecycle_with_untracked_and_binary() {
        // Port of `test/shelf.test.ts` "shelve, partially unshelve…",
        // extended with a binary file.
        let dir = TempDir::new("shelf");
        let storage = TempDir::new("shelf-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        fs::write(dir.path().join("a.txt"), "A\n").unwrap();
        fs::write(dir.path().join("b.txt"), "B\n").unwrap();
        fs::write(dir.path().join("new.txt"), "new\n").unwrap();
        fs::write(dir.path().join("blob.bin"), [9u8, 8, 7, 6]).unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();

        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "my shelf", true)
            .await
            .unwrap();
        repo.refresh().await.unwrap();
        assert_eq!(
            repo.status().changes.len() + repo.status().unversioned.len(),
            0,
            "work tree reverted"
        );
        let mut paths: Vec<String> = item.files.iter().map(|f| f.path.clone()).collect();
        paths.sort();
        assert_eq!(paths, vec!["a.txt", "b.txt", "blob.bin", "new.txt"]);

        // Partial unshelve: the applied part goes to Recently Deleted.
        shelf
            .unshelve(
                &exec,
                &repo,
                &item.id,
                Some(&["a.txt".into(), "new.txt".into()]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "A\n");
        assert_eq!(fs::read_to_string(dir.path().join("b.txt")).unwrap(), "b\n");
        // A restored addition must have the expected bytes in both places.
        assert_eq!(fs::read(dir.path().join("new.txt")).unwrap(), b"new\n");
        assert_eq!(out(&exec, dir.path(), &["show", ":new.txt"]).await, "new");
        let list = shelf.list();
        let remaining = list.iter().find(|s| s.id == item.id).unwrap();
        let remaining_paths: Vec<String> = remaining.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            remaining_paths,
            vec!["b.txt".to_string(), "blob.bin".to_string()],
            "remaining files: {:?}",
            remaining.files
        );
        assert!(
            list.iter()
                .any(|s| s.deleted == Some(true) && s.files.len() == 2),
            "applied part is in Recently Deleted: {:?}",
            list
        );

        // Reload from disk keeps the state.
        let mut again = Shelf::new(storage.path().to_path_buf()).unwrap();
        assert_eq!(again.list().len(), 2);
        again
            .unshelve(&exec, &repo, &item.id, None, true)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("b.txt")).unwrap(), "B\n");
        assert_eq!(
            fs::read(dir.path().join("blob.bin")).unwrap(),
            vec![9u8, 8, 7, 6]
        );
        assert!(again.list().iter().all(|s| s.deleted == Some(true)));
        again.clean_deleted("/another-repository").unwrap();
        assert_eq!(again.list().len(), 2);
        again.clean_deleted(&item.root).unwrap();
        assert!(again.list().is_empty());
        // Unshelving everything leaves the restored changes in the work
        // tree (text files modified, untracked files re-added by the
        // unshelve, like IntelliJ's).
        let status = out(&exec, dir.path(), &["status", "--porcelain"]).await;
        for path in ["a.txt", "b.txt", "blob.bin", "new.txt"] {
            assert!(status.contains(path), "{path} missing from: {status}");
        }
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "A\n");
    }

    #[tokio::test]
    async fn rename_restore_delete_and_delete_files() {
        let dir = TempDir::new("shelf-ops");
        let storage = TempDir::new("shelf-ops-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("a.txt"), "A\n").unwrap();
        fs::write(dir.path().join("b.txt"), "B\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();

        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "to rename", true)
            .await
            .unwrap();
        repo.refresh().await.unwrap();

        shelf.rename(&item.id, "renamed").unwrap();
        assert_eq!(shelf.get(&item.id).unwrap().name, "renamed");

        // Remove one file from the shelf; the other stays.
        shelf
            .delete_files(&item.id, &["a.txt".to_string()])
            .unwrap();
        assert_eq!(shelf.get(&item.id).unwrap().files.len(), 1);
        assert_eq!(shelf.get(&item.id).unwrap().files[0].path, "b.txt");

        // Soft delete → Recently Deleted; restore brings it back.
        shelf.delete(std::slice::from_ref(&item.id), false).unwrap();
        assert_eq!(shelf.get(&item.id).unwrap().deleted, Some(true));
        // A stale multi-selection must not restore whichever rows survived.
        let metadata = storage.path().join("shelf.json");
        let before = fs::read(&metadata).unwrap();
        assert!(shelf.restore(&[item.id.clone(), "missing".into()]).is_err());
        assert_eq!(shelf.get(&item.id).unwrap().deleted, Some(true));
        assert_eq!(fs::read(&metadata).unwrap(), before);
        let backup = storage.path().join("previous.json");
        fs::rename(&metadata, &backup).unwrap();
        fs::create_dir(&metadata).unwrap();
        assert!(shelf.restore(std::slice::from_ref(&item.id)).is_err());
        assert_eq!(shelf.get(&item.id).unwrap().deleted, Some(true));
        fs::remove_dir(&metadata).unwrap();
        fs::rename(&backup, &metadata).unwrap();
        shelf.restore(std::slice::from_ref(&item.id)).unwrap();
        assert_eq!(shelf.get(&item.id).unwrap().deleted, None);

        // Deleting the last file soft-deletes the shelf; permanent delete
        // removes the patch file too.
        shelf
            .delete_files(&item.id, &["b.txt".to_string()])
            .unwrap();
        assert_eq!(shelf.get(&item.id).unwrap().deleted, Some(true));
        shelf.delete(std::slice::from_ref(&item.id), true).unwrap();
        assert!(shelf.get(&item.id).is_none());
        assert!(!storage.path().join(format!("{}.patch", item.id)).exists());
        assert!(shelf.list().is_empty());
    }

    #[tokio::test]
    async fn malformed_and_legacy_patch_files_cannot_create_an_empty_shelf() {
        let storage = TempDir::new("shelf-unsupported-import");
        let shelf_dir = storage.path().join("shelf");
        let mut shelf = Shelf::new(shelf_dir.clone()).unwrap();
        let entries = fs::read_dir(&shelf_dir).unwrap().count();
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let utf16le = patch
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let latin1 = patch.replace("+new", "+café");
        let latin1 = latin1.chars().map(|c| c as u8).collect::<Vec<_>>();
        for (name, bytes, message) in [
            ("legacy-utf16", utf16le, "UTF-8"),
            ("legacy-latin1", latin1, "UTF-8"),
            ("empty", Vec::new(), "Git patch"),
            ("duplicate", patch.repeat(2).into_bytes(), "Git patch"),
            (
                "not-a-patch",
                "just notes with 中文".as_bytes().to_vec(),
                "Git patch",
            ),
            (
                "header-only",
                b"diff --git a/a.txt b/a.txt\nindex 123..456 100644\n".to_vec(),
                "Git patch",
            ),
        ] {
            let file = storage.path().join(format!("{name}.patch"));
            fs::write(&file, bytes).unwrap();
            let error = import_patch_files(&mut shelf, "/fixture", &[file])
                .await
                .expect_err("unsupported or empty patch must not report success");
            assert!(error.to_string().contains(message), "{error}");
            assert!(shelf.list().is_empty());
            assert_eq!(fs::read_dir(&shelf_dir).unwrap().count(), entries);
        }
    }

    #[tokio::test]
    async fn shelf_import_rejects_the_whole_file_selection_without_leaking_partial_shelves() {
        let storage = TempDir::new("shelf-batch");
        let dir = storage.path().join("shelf");
        let mut shelf = Shelf::new(dir.clone()).unwrap();
        let valid = storage.path().join("literal [1].patch");
        let bad = storage.path().join("other.patch");
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        fs::write(&valid, patch).unwrap();
        for malformed in [&[0xffu8][..], b"plain text"] {
            fs::write(&bad, malformed).unwrap();
            assert!(
                import_patch_files(&mut shelf, "/b", &[valid.clone(), bad.clone()])
                    .await
                    .is_err()
            );
            assert!(shelf.list().is_empty());
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }

        // Failure to publish metadata must not surface a ghost shelf or leave patches behind.
        fs::create_dir(dir.join("shelf.json")).unwrap();
        fs::write(&bad, patch).unwrap();
        assert!(import_patch_files(&mut shelf, "/b", &[valid, bad])
            .await
            .is_err());
        assert!(shelf.list().is_empty());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn import_accepts_git_metadata_only_changes_and_binary_payload() {
        let storage = TempDir::new("shelf-valid-sections");
        let mut shelf = Shelf::new(storage.path().join("shelf")).unwrap();
        let patch = concat!(
            "diff --git a/empty.txt b/empty.txt\nnew file mode 100644\nindex 0000000..e69de29\n",
            "diff --git a/removed.txt b/removed.txt\ndeleted file mode 100644\nindex e69de29..0000000\n",
            "diff --git a/old.txt b/new.txt\nsimilarity index 100%\nrename from old.txt\nrename to new.txt\n",
            "diff --git a/tool b/tool\nold mode 100644\nnew mode 100755\n",
        );
        shelf.import_patch("/fixture", "metadata", patch).unwrap();
        let saved = shelf.list();
        assert_eq!(
            saved[0]
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["empty.txt", "removed.txt", "new.txt", "tool"]
        );
        assert!(has_patch_change(
            "diff --git a/data b/data\nGIT binary patch\nliteral 0\nHcmV?d00001\n"
        ));
        assert!(!has_patch_change(
            "diff --git a/data b/data\nGIT binary patch\n"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn imported_git_escapes_never_retarget_the_plain_name_neighbor() {
        let exec = test_executor();
        let source = TempDir::new("shelf-quoted-source");
        let target = TempDir::new("shelf-quoted-target");
        let storage = TempDir::new("shelf-quoted-store");
        for dir in [source.path(), target.path()] {
            init_repo(&exec, dir).await;
            fs::write(dir.join("old\rx"), "source\n").unwrap();
            fs::write(dir.join("oldrx"), "neighbor\n").unwrap();
            commit_all(&exec, dir, "base").await;
        }
        exec.run(Some(source.path()), &["mv", "old\rx", "renamed"])
            .await
            .unwrap();
        let patch = exec
            .run(
                Some(source.path()),
                &["diff", "--binary", "--cached", "-M", "HEAD"],
            )
            .await
            .unwrap()
            .stdout_utf8();
        assert!(patch.contains("rename from \"old\\rx\""));
        let dir = target.path();
        fs::write(dir.join("oldrx"), "index only\n").unwrap();
        exec.run(Some(dir), &["add", "--", "oldrx"]).await.unwrap();
        fs::write(dir.join("oldrx"), "unstaged neighbor\n").unwrap();
        let neighbor = ["ls-files", "--stage", "-z", "--", "oldrx"];
        let index_before = exec.run(Some(dir), &neighbor).await.unwrap().stdout;
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let root = dir.to_string_lossy();
        let repo = open_repo(&exec, dir);
        shelf.import_patch(&root, "quoted", &patch).unwrap();
        let row = shelf.list().remove(0);
        assert!(!shelf
            .unshelve(&exec, &repo, &row.id, None, false)
            .await
            .unwrap());
        assert_eq!(
            exec.run(Some(dir), &neighbor).await.unwrap().stdout,
            index_before
        );
        assert_eq!(out(&exec, dir, &["show", ":oldrx"]).await, "index only");
        assert_eq!(fs::read(dir.join("oldrx")).unwrap(), b"unstaged neighbor\n");
        assert_eq!(row.files[0].old_path.as_deref(), Some("old\rx"));
        assert!(!dir.join("old\rx").exists());
        assert_eq!(fs::read(dir.join("renamed")).unwrap(), b"source\n");
        assert_eq!(out(&exec, dir, &["show", ":renamed"]).await, "source");
        assert_eq!(out(&exec, dir, &["ls-files", "--", "old\rx"]).await, "");
    }

    #[test]
    fn shelf_rejects_lossy_or_invalid_git_path_escapes_before_publishing() {
        let storage = TempDir::new("shelf-quoted-invalid");
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        for bad in ["\\377", "\\777", "\\0", "\\000", "\\q", "\\12"] {
            let patch = format!("diff --git \"a/name{bad}\" b/new\nsimilarity index 100%\nrename from \"name{bad}\"\nrename to new\n");
            assert!(shelf.import_patch("/fixture", "bad", &patch).is_err());
        }
        assert!(shelf.list().is_empty());
        assert!(fs::read_dir(storage.path()).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn import_and_reopen_preserve_git_quoted_renames_copies_and_literal_path_separators() {
        let exec = test_executor();
        let source = TempDir::new("shelf-git-source");
        let target = TempDir::new("shelf-git-target");
        let storage = TempDir::new("shelf-git-import");
        for dir in [source.path(), target.path()] {
            init_repo(&exec, dir).await;
            fs::create_dir(dir.join("nested b")).unwrap();
            for file in ["原名", "复制", "nested b/f", "f"] {
                fs::write(dir.join(file), format!("base {file}\n")).unwrap();
            }
            commit_all(&exec, dir, "base").await;
        }
        let src = source.path();
        fs::rename(src.join("原名"), src.join("renamed")).unwrap();
        fs::copy(src.join("复制"), src.join("nested b/copied")).unwrap();
        fs::write(src.join("nested b/f"), "new\n").unwrap();
        exec.run(Some(src), &["add", "-A"]).await.unwrap();
        let patch = exec
            .run(
                Some(src),
                &[
                    "-c",
                    "core.quotePath=true",
                    "diff",
                    "--cached",
                    "--binary",
                    "-M",
                    "-C",
                    "--find-copies-harder",
                    "HEAD",
                ],
            )
            .await
            .unwrap()
            .stdout_utf8();
        assert!(patch.contains("rename from \"") && patch.contains("copy from \""));
        let root = target.path();
        let path = storage.path().join("changes.patch");
        fs::write(&path, &patch).unwrap();
        let shelf_dir = storage.path().join("shelves");
        let mut shelf = Shelf::new(shelf_dir.clone()).unwrap();
        import_patch_files(&mut shelf, &root.to_string_lossy(), &[path])
            .await
            .unwrap();
        let mut shelf = Shelf::new(shelf_dir).unwrap();
        let item = shelf.list().remove(0);
        let repo = open_repo(&exec, root);
        assert!(!shelf
            .unshelve(&exec, &repo, &item.id, None, false)
            .await
            .unwrap());
        assert_eq!(
            fs::read_to_string(root.join("renamed")).unwrap(),
            "base 原名\n"
        );
        assert!(!root.join("原名").exists());
        for path in ["复制", "nested b/copied"] {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "base 复制\n");
        }
        assert_eq!(
            fs::read_to_string(root.join("nested b/f")).unwrap(),
            "new\n"
        );
        assert_eq!(fs::read_to_string(root.join("f")).unwrap(), "base f\n");
        let copied = item
            .files
            .iter()
            .find(|f| f.path == "nested b/copied")
            .unwrap();
        assert_eq!(copied.old_path.as_deref(), Some("复制"));
        assert_eq!(copied.status, ChangeStatus::Copied);
        assert!(item
            .files
            .iter()
            .any(|f| f.path == "renamed" && f.old_path.as_deref() == Some("原名")));
    }

    #[tokio::test]
    async fn import_patch_creates_a_new_shelf_and_unshelves() {
        let dir = TempDir::new("shelf-import");
        let storage = TempDir::new("shelf-import-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let tracked = "café 中文 😀\n";
        fs::write(dir.path().join("a.txt"), tracked).unwrap();
        fs::write(dir.path().join("extra.txt"), "extra\n").unwrap();

        // Produce a patch, then reset the work tree.
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let changes = local_changes(&repo);
        let result = crate::commit::patch::create_patch_from_changes(
            &exec,
            &repo,
            &changes,
            &CreatePatchOptions::default(),
        )
        .await
        .unwrap();
        assert!(result.patch.contains("+café 中文 😀"));
        let patch_path = storage.path().join("changes.patch");
        fs::write(&patch_path, &result.patch).unwrap();
        rollback_changes(&exec, &repo, &changes, true)
            .await
            .unwrap();
        crate::commit::git_ops::delete_paths(&repo, &["extra.txt".to_string()]).unwrap();
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");

        let mut shelf = Shelf::new(storage.path().join("shelf").to_path_buf()).unwrap();
        import_patch_files(
            &mut shelf,
            &dir.path().to_string_lossy(),
            std::slice::from_ref(&patch_path),
        )
        .await
        .unwrap();
        let list = shelf.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "changes");
        let imported = &list[0];
        let a = imported.files.iter().find(|f| f.path == "a.txt").unwrap();
        assert_eq!(a.status, ChangeStatus::Modified);
        assert!(a.old_blob.is_some() && a.new_blob.is_some());
        let extra = imported
            .files
            .iter()
            .find(|f| f.path == "extra.txt")
            .unwrap();
        assert_eq!(extra.status, ChangeStatus::Added);
        assert!(extra.new_blob.is_some());

        let tracked_index = out(&exec, dir.path(), &["ls-files", "--stage", "--", "a.txt"]).await;
        shelf
            .unshelve(&exec, &repo, &imported.id, None, false)
            .await
            .unwrap();
        assert_eq!(
            fs::read(dir.path().join("a.txt")).unwrap(),
            tracked.as_bytes()
        );
        assert_eq!(
            out(&exec, dir.path(), &["ls-files", "--stage", "--", "a.txt"]).await,
            tracked_index
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("extra.txt")).unwrap(),
            "extra\n"
        );
    }

    #[tokio::test]
    async fn patch_for_selects_sections() {
        let dir = TempDir::new("shelf-patchfor");
        let storage = TempDir::new("shelf-patchfor-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("b.txt"), "b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("a.txt"), "A\n").unwrap();
        fs::write(dir.path().join("b.txt"), "B\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "both", true)
            .await
            .unwrap();

        let whole = shelf.patch_for(&item.id, None);
        assert!(whole.contains("a.txt") && whole.contains("b.txt"));
        let only_a = shelf.patch_for(&item.id, Some(&["a.txt".to_string()]));
        assert!(only_a.contains("a.txt"));
        assert!(!only_a.contains("diff --git a/b.txt"));
        let missing = shelf.patch_for(&item.id, Some(&["nope.txt".to_string()]));
        assert!(missing.is_empty());
    }

    #[tokio::test]
    async fn shelve_of_only_directories_is_rejected() {
        let dir = TempDir::new("shelf-empty");
        let storage = TempDir::new("shelf-empty-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();

        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let err = shelf
            .shelve(&exec, &repo, &[], "nothing", true)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Invalid(_)));
    }

    /// Shelve of an explicit selection rolls back only that selection.
    #[tokio::test]
    async fn shelve_selection_only_touchs_selected_changes() {
        let dir = TempDir::new("shelf-select");
        let storage = TempDir::new("shelf-select-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("keep.txt"), "keep\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        fs::write(dir.path().join("a.txt"), "A\n").unwrap();
        fs::write(dir.path().join("keep.txt"), "KEEP\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let selected = vec![find(&repo.status().changes, "a.txt").clone()];

        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        shelf
            .shelve(&exec, &repo, &selected, "just a", true)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "a\n");
        // The unselected change survives in the work tree.
        assert_eq!(
            fs::read_to_string(dir.path().join("keep.txt")).unwrap(),
            "KEEP\n"
        );
        // `out` trims, so the unstaged " M" shows as "M".
        assert_eq!(
            out(&exec, dir.path(), &["status", "--porcelain"]).await,
            "M keep.txt"
        );
    }

    #[test]
    fn shelf_ids_cannot_escape_the_storage_dir() {
        let storage = TempDir::new("shelf-ids");
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        for bad in [
            "../escape",
            "a/b",
            "..",
            ".",
            "",
            "a\\b",
            "/etc/passwd",
            "shelf-1\nexec",
        ] {
            assert!(validate_shelf_id(bad).is_err(), "{bad:?} accepted");
        }
        // What `new_id("shelf")` produces is accepted.
        assert!(validate_shelf_id("shelf-1a2b3c_4-5").is_ok());

        // Every public id entry point refuses a traversing id.
        let escape = "../escape".to_string();
        assert!(shelf.read_patch(&escape).is_empty());
        assert!(shelf.patch_for(&escape, None).is_empty());
        assert!(shelf.get(&escape).is_none());
        assert!(shelf.root_of(&escape).is_none());
        assert!(matches!(
            shelf.rename(&escape, "x").unwrap_err(),
            CoreError::Invalid(_)
        ));
        assert!(matches!(
            shelf
                .delete(std::slice::from_ref(&escape), false)
                .unwrap_err(),
            CoreError::Invalid(_)
        ));
        assert!(matches!(
            shelf.restore(&["a/b".into()]).unwrap_err(),
            CoreError::Invalid(_)
        ));
        assert!(matches!(
            shelf.delete_files(&escape, &[]).unwrap_err(),
            CoreError::Invalid(_)
        ));
        // Nothing was written outside the storage dir.
        assert!(!storage
            .path()
            .parent()
            .unwrap()
            .join("escape.patch")
            .exists());
        let written: Vec<String> = fs::read_dir(storage.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            written.iter().all(|name| !name.ends_with(".patch")),
            "{written:?}"
        );
    }

    #[tokio::test]
    async fn unshelve_rejects_a_traversing_id() {
        let dir = TempDir::new("shelf-bad-id");
        let storage = TempDir::new("shelf-bad-id-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        for bad in ["../escape", "a/b"] {
            let err = shelf
                .unshelve(&exec, &repo, bad, None, true)
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::Invalid(_)), "{bad:?} → {err:?}");
        }
    }
    // A partial 3-way result archives only the clean file and keeps the
    // conflict's original patch available after reopening Shelf.
    #[tokio::test]
    async fn mixed_unshelve_archives_only_clean_apply_and_keeps_conflict_on_reload() {
        let dir = TempDir::new("shelf-conflict-recovery");
        let storage = TempDir::new("shelf-conflict-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a"), b"base\n").unwrap();
        fs::write(dir.path().join("b"), b"base b\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("a"), b"shelved\n").unwrap();
        fs::write(dir.path().join("b"), b"shelved b\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().to_path_buf()).unwrap();
        let item = shelf
            .shelve(&exec, &repo, &local_changes(&repo), "conflict", true)
            .await
            .unwrap();
        let original_patch = shelf.read_patch(&item.id);
        let sections = split_patch(&original_patch);
        fs::write(dir.path().join("a"), b"current\n").unwrap();
        exec.run(Some(dir.path()), &["add", "a"]).await.unwrap();
        let outcome = shelf
            .unshelve_with_outcome(&exec, &repo, &item.id, None, true)
            .await
            .unwrap();
        assert!(outcome.conflicts);
        assert_eq!(outcome.applied_paths, ["b"]);
        assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"shelved b\n");
        assert_eq!(
            out(&exec, dir.path(), &["ls-files", "-u", "--", "a"])
                .await
                .lines()
                .count(),
            3
        );
        let mut reloaded = Shelf::new(storage.path().to_path_buf()).unwrap();
        assert_ne!(reloaded.get(&item.id).unwrap().deleted, Some(true));
        assert_eq!(
            reloaded.read_patch(&item.id),
            sections.iter().find(|(path, _)| path == "a").unwrap().1
        );
        let archive = reloaded
            .list()
            .into_iter()
            .find(|entry| entry.deleted == Some(true))
            .unwrap();
        assert_eq!(archive.files.len(), 1);
        assert_eq!(archive.files[0].path, "b");
        assert_eq!(
            reloaded.read_patch(&archive.id),
            sections.iter().find(|(path, _)| path == "b").unwrap().1
        );
        exec.run(Some(dir.path()), &["reset", "--hard", "HEAD"])
            .await
            .unwrap();
        assert!(!reloaded
            .unshelve(&exec, &repo, &item.id, None, false)
            .await
            .unwrap());
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"shelved\n");
    }

    // An inaccessible shelf directory must fail before rollback, preserving
    // the user's worktree and existing index bytes.
    #[tokio::test]
    async fn shelf_write_failure_leaves_changes_intact() {
        let dir = TempDir::new("shelf-io-recovery");
        let storage = TempDir::new("shelf-io-storage");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a"), b"base\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("a"), b"index\n").unwrap();
        exec.run(Some(dir.path()), &["add", "a"]).await.unwrap();
        fs::write(dir.path().join("a"), b"worktree\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let mut shelf = Shelf::new(storage.path().join("missing-parent")).unwrap();
        // Point storage at a regular file, deterministically causing ENOTDIR.
        let blocker = storage.path().join("blocker");
        fs::write(&blocker, b"file").unwrap();
        shelf.dir = blocker;
        assert!(shelf
            .shelve(&exec, &repo, &local_changes(&repo), "fails", true)
            .await
            .is_err());
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"worktree\n");
        assert_eq!(out(&exec, dir.path(), &["show", ":a"]).await, "index");
    }
}
