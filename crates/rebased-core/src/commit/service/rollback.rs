//! The dialog authorizes the file versions it showed, not a later selection
//! with coincidentally identical path keys. This value never crosses IPC.
use super::*;

#[derive(PartialEq)]
struct Leaf {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn leaf(path: &Path) -> Result<Option<Leaf>, CoreError> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() || m.is_symlink() => Ok(Some(Leaf {
            len: m.len(),
            modified: m.modified()?,
            #[cfg(unix)]
            identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })),
        Ok(_) => Err(stale()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn stale() -> CoreError {
    CoreError::Invalid("The rollback selection changed. Refresh and try again.".into())
}

pub struct RollbackSnapshot {
    repo: Arc<Repository>,
    head: Option<String>,
    branch: Option<String>,
    files: Vec<Change>,
    targets: HashMap<String, (Vec<String>, Option<Leaf>)>,
}

impl RollbackSnapshot {
    pub fn files(&self) -> &[Change] {
        &self.files
    }
}

impl CommitService {
    pub async fn rollback_snapshot(&self, keys: &[String]) -> Result<RollbackSnapshot, CoreError> {
        let (repo, files) = self.tracked_selection(keys).await?;
        repo.load_info().await?;
        let info = repo.info();
        let mut paths = Vec::new();
        for file in &files {
            paths.push(file.path.clone());
            if file.status == ChangeStatus::Renamed {
                paths.push(file.old_path.clone().ok_or_else(stale)?);
            }
        }
        let mut records =
            git_ops::require_file_targets(&self.exec, &repo, &paths, info.head_hash.is_some())
                .await?;
        let mut targets = HashMap::new();
        for path in paths {
            let entry = records.remove(&path).unwrap_or_default();
            let current = leaf(&repo.root().join(&path))?;
            if targets.insert(path, (entry, current)).is_some() {
                return Err(stale());
            }
        }
        Ok(RollbackSnapshot {
            repo,
            head: info.head_hash,
            branch: info.branch,
            files,
            targets,
        })
    }

    pub async fn rollback_confirmed(
        &mut self,
        expected: &RollbackSnapshot,
        keys: &[String],
        delete_added: bool,
    ) -> Result<(), CoreError> {
        // Verify the entire submitted subset before the first index or worktree write.
        // Git cannot lock out external editors between verification and rollback.
        let now = self.rollback_snapshot(keys).await?;
        let added = |c: &Change| matches!(c.status, ChangeStatus::Added | ChangeStatus::Copied);
        if !Arc::ptr_eq(&now.repo, &expected.repo)
            || now.head != expected.head
            || now.branch != expected.branch
            || now.files.iter().any(|c| !expected.files.contains(c))
            || now
                .targets
                .iter()
                .any(|(path, state)| expected.targets.get(path) != Some(state))
            || (delete_added
                && (!now.files.iter().any(added)
                    || now.files.iter().any(|c| {
                        c.status == ChangeStatus::Unmerged || (now.head.is_none() && !added(c))
                    })))
        {
            return Err(stale());
        }
        now.repo
            .batch(git_ops::rollback_changes(
                &self.exec,
                &now.repo,
                &now.files,
                delete_added,
            ))
            .await
    }
}
