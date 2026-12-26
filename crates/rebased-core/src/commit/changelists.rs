//! IntelliJ's ChangeListManager: named changelists, one of them active,
//! new changes go to the active one; also tracks the commit inclusion
//! (checked files) — port of `src/features/commit/changelists.ts`.
//!
//! Persisted into the `Store` KV under `changelists:<workspace>` with the
//! reference's stored shape (`lists` / `activeId` / `assignment`) plus the
//! checked-file set `included` (docs/PLAN.md P2-A).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rebased_types::{Change, ChangelistEntry};
use serde::{Deserialize, Serialize};

use crate::commit::{change_key_of, new_id};
use crate::error::CoreError;
use crate::store::Store;

/// Id of the default changelist.
pub const DEFAULT_ID: &str = "default";
/// Stored name of the default changelist (shown translated in the UI; the
/// core keeps it in English).
pub const DEFAULT_CHANGELIST_NAME: &str = "Changes";

/// KV key of one workspace's changelists.
fn kv_key(workspace: &str) -> String {
    format!("changelists:{workspace}")
}

/// The name shown for a changelist (port of `changelistDisplayName`; the
/// core has no l10n, so the default name stays as stored).
pub fn changelist_display_name(name: &str, _id: &str) -> String {
    name.to_string()
}

/// A named changelist as stored (fields are module-private; the type is
/// public because [`ChangeLists::all`] / [`ChangeLists::active`] expose it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredList {
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comment: Option<String>,
}

/// Persisted shape (camelCase, tolerant of missing fields).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    #[serde(default)]
    lists: Vec<StoredList>,
    #[serde(default)]
    active_id: String,
    #[serde(default)]
    assignment: HashMap<String, String>,
    #[serde(default)]
    included: Vec<String>,
}

/// One named changelist plus the checked-file state.
pub struct ChangeLists {
    lists: Vec<StoredList>,
    active_id: String,
    /// `${root}\0${path}` → changelist id.
    assignment: HashMap<String, String>,
    /// Checked (included into the commit) change keys.
    included: HashSet<String>,
    /// Keys seen in previous `sync` passes (auto-include uses this).
    seen: HashSet<String>,
    /// Include new changes of the active changelist automatically
    /// (`ideagittool.commit.includeActiveChangelist`, off by default).
    pub auto_include: bool,
    store: Arc<Store>,
    key: String,
}

impl ChangeLists {
    /// Loads the changelists of `workspace` from the store (missing or
    /// partially corrupt entries fall back to the defaults: one default
    /// `Changes` list, active, nothing included).
    pub fn new(store: Arc<Store>, workspace: &str) -> ChangeLists {
        let key = kv_key(workspace);
        let stored: Stored = store
            .get_kv(&key)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let lists = if stored.lists.is_empty() {
            vec![StoredList {
                id: DEFAULT_ID.into(),
                name: DEFAULT_CHANGELIST_NAME.into(),
                comment: None,
            }]
        } else {
            stored.lists
        };
        let active_id = if stored.active_id.is_empty() {
            lists[0].id.clone()
        } else {
            lists
                .iter()
                .find(|l| l.id == stored.active_id)
                .map(|l| l.id.clone())
                .unwrap_or_else(|| lists[0].id.clone())
        };
        ChangeLists {
            lists,
            active_id,
            assignment: stored.assignment,
            included: stored.included.into_iter().collect(),
            seen: HashSet::new(),
            auto_include: false,
            store,
            key,
        }
    }

    fn snapshot(&self) -> Stored {
        Stored {
            lists: self.lists.clone(),
            active_id: self.active_id.clone(),
            assignment: self.assignment.clone(),
            included: self.included.iter().cloned().collect(),
        }
    }

    fn save(&self) -> Result<(), CoreError> {
        self.persist(&self.snapshot())
    }

    fn persist(&self, stored: &Stored) -> Result<(), CoreError> {
        let value = serde_json::to_value(stored)
            .map_err(|e| CoreError::Other(format!("changelists not serializable: {e}")))?;
        self.store.set_kv(&self.key, value)
    }

    /// A dialog changes list metadata, membership and active id together.
    /// The checked set and ephemeral sync state stay untouched.
    fn publish(&mut self, next: Stored) -> Result<(), CoreError> {
        self.persist(&next)?;
        self.lists = next.lists;
        self.assignment = next.assignment;
        self.active_id = next.active_id;
        Ok(())
    }

    /// The active changelist.
    pub fn active(&self) -> &StoredList {
        self.lists
            .iter()
            .find(|l| l.id == self.active_id)
            .expect("active changelist exists")
    }

    /// All changelists in stored order.
    pub fn all(&self) -> &[StoredList] {
        &self.lists
    }

    /// The changelist id a change key belongs to (the active one when it
    /// was never moved).
    pub fn list_of(&self, key: &str) -> String {
        match self.assignment.get(key) {
            Some(id) if self.lists.iter().any(|l| &l.id == id) => id.clone(),
            _ => self.active_id.clone(),
        }
    }

    /// Synchronizes with the current local changes: assigns new keys to
    /// the active changelist, prunes assignments and the included set of
    /// vanished files, then returns the changelists with their changes.
    pub fn sync(
        &mut self,
        changes: &[Change],
        unversioned: &[Change],
    ) -> Result<Vec<ChangelistEntry>, CoreError> {
        let mut keys: HashSet<String> = HashSet::new();
        let mut dirty = false;
        let included_before = self.included.clone();
        for c in changes {
            let k = change_key_of(c);
            keys.insert(k.clone());
            if self.auto_include && !self.seen.contains(&k) && self.list_of(&k) == self.active_id {
                self.included.insert(k.clone());
            }
            let valid = self
                .assignment
                .get(&k)
                .is_some_and(|id| self.lists.iter().any(|l| &l.id == id));
            if !valid {
                self.assignment.insert(k.clone(), self.active_id.clone());
                dirty = true;
            }
        }
        for c in unversioned {
            keys.insert(change_key_of(c));
        }
        self.included.retain(|k| keys.contains(k));
        self.seen = keys.clone();
        let assignment_before = self.assignment.len();
        self.assignment.retain(|k, _| keys.contains(k));
        if self.assignment.len() != assignment_before {
            dirty = true;
        }
        if self.included != included_before {
            dirty = true;
        }
        if dirty {
            self.save()?;
        }

        let mut by_list: HashMap<String, Vec<Change>> = self
            .lists
            .iter()
            .map(|l| (l.id.clone(), Vec::new()))
            .collect();
        for c in changes {
            let id = self.list_of(&change_key_of(c));
            by_list.get_mut(&id).expect("list exists").push(c.clone());
        }
        Ok(self
            .lists
            .iter()
            .map(|l| {
                let cs = by_list.get(&l.id).cloned().unwrap_or_default();
                ChangelistEntry {
                    id: l.id.clone(),
                    name: changelist_display_name(&l.name, &l.id),
                    comment: l.comment.clone(),
                    is_default: l.id == self.active_id,
                    files: cs.iter().map(change_key_of).collect(),
                    changes: cs,
                }
            })
            .collect())
    }

    /// The checked (included) change keys.
    pub fn get_included(&self) -> Vec<String> {
        self.included.iter().cloned().collect()
    }

    /// Checks / unchecks the given keys.
    pub fn set_included(&mut self, keys: &[String], value: bool) -> Result<(), CoreError> {
        for k in keys {
            if value {
                self.included.insert(k.clone());
            } else {
                self.included.remove(k);
            }
        }
        self.save()
    }

    /// "Commit File…" replaces the selection only in the affected repositories.
    pub fn set_included_exactly(&mut self, keys: &[String]) -> Result<(), CoreError> {
        let roots: HashSet<_> = keys
            .iter()
            .filter_map(|k| k.split_once('\0').map(|(root, _)| root))
            .collect();
        let mut next = self.snapshot();
        next.included.retain(|k| {
            !k.split_once('\0')
                .is_some_and(|(root, _)| roots.contains(root))
        });
        next.included.extend(keys.iter().cloned());
        self.persist(&next)?;
        self.included = next.included.into_iter().collect();
        Ok(())
    }

    /// Creates a changelist, optionally making it active. Returns its id.
    pub fn add(
        &mut self,
        name: &str,
        comment: Option<&str>,
        make_active: bool,
    ) -> Result<String, CoreError> {
        self.add_with_keys(name, comment, make_active, &[])
    }

    pub(super) fn add_with_keys(
        &mut self,
        name: &str,
        comment: Option<&str>,
        make_active: bool,
        keys: &[String],
    ) -> Result<String, CoreError> {
        let id = new_id("cl");
        let mut next = self.snapshot();
        next.lists.push(StoredList {
            id: id.clone(),
            name: name.to_string(),
            comment: comment.map(str::to_string),
        });
        if make_active {
            next.active_id = id.clone();
        }
        for key in keys {
            next.assignment.insert(key.clone(), id.clone());
        }
        self.publish(next)?;
        Ok(id)
    }

    /// A changelist by stored or displayed name.
    pub fn find_by_name(&self, name: &str) -> Option<&StoredList> {
        self.lists.iter().find(|l| l.name == name).or_else(|| {
            self.lists
                .iter()
                .find(|l| changelist_display_name(&l.name, &l.id) == name)
        })
    }

    /// The stored name of a changelist by id.
    pub fn name_of(&self, id: &str) -> Option<String> {
        self.lists
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.name.clone())
    }

    pub fn names_except(&self, id: &str) -> Vec<&str> {
        self.lists
            .iter()
            .filter(|l| l.id != id)
            .map(|l| l.name.as_str())
            .collect()
    }

    /// Read the fields shown by Edit without synchronizing (and saving) changes.
    pub fn metadata(&self, id: &str) -> Option<(&str, Option<&str>, bool)> {
        let list = self.lists.iter().find(|l| l.id == id)?;
        Some((&list.name, list.comment.as_deref(), self.active_id == id))
    }

    /// Renames a changelist / sets its comment.
    pub fn edit(&mut self, id: &str, name: &str, comment: Option<&str>) -> Result<(), CoreError> {
        self.edit_with_activation(id, name, comment, false)
    }

    pub fn edit_with_activation(
        &mut self,
        id: &str,
        name: &str,
        comment: Option<&str>,
        make_active: bool,
    ) -> Result<(), CoreError> {
        let mut next = self.snapshot();
        let Some(l) = next.lists.iter_mut().find(|l| l.id == id) else {
            return Ok(());
        };
        l.name = name.to_string();
        l.comment = comment.map(str::to_string);
        if make_active {
            next.active_id = id.to_string();
        }
        self.publish(next)
    }

    /// Removes a changelist; its changes move back to the active (or first
    /// other) list.
    pub fn remove(&mut self, id: &str) -> Result<(), CoreError> {
        if self.lists.len() <= 1 || !self.lists.iter().any(|l| l.id == id) {
            return Ok(());
        }
        let mut next = self.snapshot();
        next.lists.retain(|l| l.id != id);
        if next.active_id == id {
            next.active_id = next.lists[0].id.clone();
        }
        // Persist the actual destination, not a fallback that follows later active changes.
        for list in next.assignment.values_mut() {
            if list == id {
                list.clone_from(&next.active_id);
            }
        }
        self.publish(next)
    }

    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    /// Complete membership, including repositories not shown in the current sidebar.
    pub fn assigned_keys(&self, id: &str) -> Vec<String> {
        self.assignment
            .iter()
            .filter(|(_, list)| list.as_str() == id)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Makes another changelist active (no-op for unknown ids).
    pub fn set_active(&mut self, id: &str) -> Result<(), CoreError> {
        if !self.lists.iter().any(|l| l.id == id) {
            return Ok(());
        }
        let mut next = self.snapshot();
        next.active_id = id.to_string();
        self.publish(next)
    }

    /// Moves change keys into a changelist.
    pub fn move_to(&mut self, keys: &[String], id: &str) -> Result<(), CoreError> {
        for k in keys {
            self.assignment.insert(k.clone(), id.to_string());
        }
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::change_key;
    use rebased_types::ChangeStatus;

    fn change(path: &str) -> Change {
        Change {
            root: "/r".into(),
            path: path.into(),
            old_path: None,
            status: ChangeStatus::Modified,
            index: Some(".".into()),
            work_tree: Some("M".into()),
            additions: None,
            deletions: None,
            binary: None,
        }
    }

    fn key(path: &str) -> String {
        change_key("/r", path)
    }

    fn lists(store: &Arc<Store>) -> ChangeLists {
        ChangeLists::new(Arc::clone(store), "test")
    }

    #[test]
    fn sync_assigns_to_active_and_keeps_files_when_active_changes() {
        // Port of the ChangeLists part of `test/shelf.test.ts`.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut cl = lists(&store);
        let c1 = change("a");
        let c2 = change("b");
        cl.sync(std::slice::from_ref(&c1), &[]).unwrap();
        let id = cl.add("Feature", Some(""), true).unwrap();
        let res = cl.sync(&[c1.clone(), c2.clone()], &[]).unwrap();
        let default = res.iter().find(|l| l.name == "Changes").unwrap();
        assert_eq!(default.files, vec![key("a")]);
        let feature = res.iter().find(|l| l.name == "Feature").unwrap();
        assert_eq!(feature.files, vec![key("b")]);
        assert!(feature.is_default);

        cl.remove(&id).unwrap();
        let after = cl.sync(&[c1, c2], &[]).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].files.len(), 2);
    }

    #[test]
    fn persists_state_across_reload() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        {
            let mut cl = lists(&store);
            let id = cl.add("Feature X", None, true).unwrap();
            cl.move_to(&[key("a")], &id).unwrap();
            cl.set_included(&[key("a"), key("b")], true).unwrap();
        }
        let cl = lists(&store);
        assert_eq!(cl.all().len(), 2);
        assert_eq!(cl.active().name, "Feature X");
        assert_eq!(cl.list_of(&key("a")), cl.all()[1].id);
        assert_eq!(cl.list_of(&key("b")), cl.active_id);
        assert_eq!(cl.get_included().len(), 2);
        // Workspaces are independent.
        let other = ChangeLists::new(Arc::clone(&store), "other");
        assert_eq!(other.all().len(), 1);
        assert_eq!(other.all()[0].name, "Changes");
    }

    #[test]
    fn sync_prunes_assignment_and_included_of_vanished_files() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut cl = lists(&store);
        let id = cl.add("Gone", None, false).unwrap();
        cl.move_to(&[key("a")], &id).unwrap();
        cl.set_included(&[key("a"), key("z")], true).unwrap();

        // Only `b` still exists.
        let res = cl.sync(&[change("b")], &[]).unwrap();
        assert!(cl.get_included().is_empty());
        assert_eq!(cl.assignment.len(), 1, "only b stays assigned");
        assert_eq!(res[0].changes.len(), 1);
        assert_eq!(res[0].changes[0].path, "b");
        assert_eq!(res[0].id, DEFAULT_ID);
    }

    #[test]
    fn set_included_exactly_and_auto_include() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut cl = lists(&store);
        cl.auto_include = true;
        let res = cl.sync(&[change("a"), change("b")], &[]).unwrap();
        // New changes of the active list are included automatically.
        assert_eq!(cl.get_included().len(), 2);
        // Unversioned files are never auto-included (keys only prune).
        let _ = res;

        let other = "/other\0a".to_owned();
        cl.set_included(std::slice::from_ref(&other), true).unwrap();
        cl.set_included_exactly(&[key("a")]).unwrap();
        assert!(cl.get_included().contains(&other));
        cl.set_included(&[other], false).unwrap();
        assert_eq!(cl.get_included(), vec![key("a")]);
        cl.set_included(&[key("a")], false).unwrap();
        assert!(cl.get_included().is_empty());
    }

    #[test]
    fn find_by_name_and_edit() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut cl = lists(&store);
        let id = cl.add("Docs", None, false).unwrap();
        assert_eq!(cl.find_by_name("Docs").unwrap().id, id);
        assert!(cl.find_by_name("nope").is_none());
        cl.edit(&id, "Documentation", Some("work in progress"))
            .unwrap();
        assert_eq!(cl.find_by_name("Documentation").unwrap().id, id);
        assert_eq!(
            cl.find_by_name("Documentation").unwrap().comment.as_deref(),
            Some("work in progress")
        );
        // Unknown ids are no-ops, not errors.
        cl.edit("nope", "x", None).unwrap();
        cl.set_active("nope").unwrap();
        assert_eq!(cl.active().id, DEFAULT_ID);
    }
    // Identical relative names from different repositories are distinct keys
    // and must retain their selection and assignment after reload.
    #[test]
    fn identical_paths_in_separate_roots_keep_independent_assignments() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut first = change("same.txt");
        let mut second = change("same.txt");
        first.root = "/one".into();
        second.root = "/two".into();
        let one = change_key("/one", "same.txt");
        let two = change_key("/two", "same.txt");
        let mut cl = lists(&store);
        cl.sync(&[first.clone(), second.clone()], &[]).unwrap();
        let id = cl.add("Feature", None, false).unwrap();
        cl.move_to(std::slice::from_ref(&one), &id).unwrap();
        cl.set_included(std::slice::from_ref(&two), true).unwrap();
        let mut reloaded = lists(&store);
        reloaded.sync(&[first, second], &[]).unwrap();
        assert_eq!(reloaded.list_of(&one), id);
        assert_eq!(reloaded.list_of(&two), DEFAULT_ID);
        assert_eq!(reloaded.get_included(), vec![two]);
    }
}
