//! Finds and tracks git repositories (port of the reference
//! `src/git/manager.ts`).
//!
//! Repositories are keyed by their real root, as `git rev-parse
//! --show-toplevel` reports it, so a workspace opened through a symlinked
//! directory does not yield a second copy of the repository.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rebased_types::RepoSummary;
use tokio::sync::broadcast;

use crate::error::CoreError;
use crate::exec::{ExecOptions, GitExecutor};
use crate::repo::paths::{
    file_candidates, is_inside, lexical_absolute, path_relative, resolve_directory_path,
};
use crate::repo::repository::{RepoChangeEvent, Repository};
use crate::store::Store;

/// Capacity of the manager-wide change broadcast channel.
const CHANGE_CHANNEL_CAPACITY: usize = 128;

/// KV key under which the favorite branches of one repository are persisted
/// (a JSON array of full ref names).
fn favorites_kv_key(root: &str) -> String {
    format!("favorites:{root}")
}

/// Default favorites when nothing was persisted yet (parity with the
/// reference).
fn default_favorites() -> HashSet<String> {
    ["refs/heads/main", "refs/heads/master"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Finds and tracks git repositories (VCS roots).
pub struct RepositoryManager {
    exec: GitExecutor,
    store: Option<Arc<Store>>,
    repos: Mutex<HashMap<String, Arc<Repository>>>,
    event_tx: broadcast::Sender<RepoChangeEvent>,
}

impl RepositoryManager {
    /// Creates the manager. `store` persists favorite branches
    /// (`None` keeps favorites in memory only).
    pub fn new(exec: GitExecutor, store: Option<Arc<Store>>) -> RepositoryManager {
        let (event_tx, _) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        RepositoryManager {
            exec,
            store,
            repos: Mutex::new(HashMap::new()),
            event_tx,
        }
    }

    /// The tracked repositories, sorted by root.
    pub fn repositories(&self) -> Vec<Arc<Repository>> {
        let mut repos: Vec<Arc<Repository>> = self
            .repos
            .lock()
            .expect("repos map")
            .values()
            .cloned()
            .collect();
        repos.sort_by(|a, b| a.root().to_string_lossy().cmp(&b.root().to_string_lossy()));
        repos
    }

    /// Summaries of the tracked repositories (`app.repos` payloads).
    pub fn repo_summaries(&self) -> Vec<RepoSummary> {
        self.repositories().iter().map(|r| r.summary()).collect()
    }

    /// Opens a repository by root path (used after clone / init too).
    /// Returns `Ok(None)` when the path is not inside a git repository.
    /// Opening through a symlinked directory yields the same repository as
    /// opening the real path.
    pub async fn open(&self, root: &Path) -> Result<Option<Arc<Repository>>, CoreError> {
        // Key repositories by their real root, as `git rev-parse
        // --show-toplevel` reports it.
        let out = self
            .exec
            .run_with(
                Some(root),
                &["rev-parse", "--show-toplevel"],
                exec_opts(true, true),
            )
            .await?;
        if out.exit_code != 0 {
            return Ok(None);
        }
        let root = resolve_directory_path(Path::new(out.stdout_utf8().trim()));
        let key = root.to_string_lossy().into_owned();
        if let Some(existing) = self.repos.lock().expect("repos map").get(&key) {
            return Ok(Some(existing.clone()));
        }
        let r = self
            .exec
            .run_with(
                Some(&root),
                &["rev-parse", "--absolute-git-dir", "--git-common-dir"],
                exec_opts(true, true),
            )
            .await?;
        if r.exit_code != 0 {
            return Ok(None);
        }
        let stdout = r.stdout_utf8();
        let lines: Vec<&str> = stdout.trim().split('\n').collect();
        let Some(git_dir) = lines.first() else {
            return Ok(None);
        };
        let common_raw = lines.get(1).copied().unwrap_or("");
        let common_dir = lexical_absolute(&root.join(common_raw));
        let repo = Arc::new(Repository::new(
            self.exec.clone(),
            root.clone(),
            PathBuf::from(git_dir),
            common_dir,
        ));
        if let Some(store) = &self.store {
            let favorites = load_favorites(store, &key)?;
            repo.set_favorites(favorites);
        }
        let mut rx = repo.subscribe_changes();
        // Do not publish an incompletely initialized repository. Concurrent
        // opens share the first successfully initialized instance.
        repo.refresh_checked().await?;
        {
            let mut repos = self.repos.lock().expect("repos map");
            if let Some(existing) = repos.get(&key) {
                return Ok(Some(existing.clone()));
            }
            repos.insert(key, Arc::clone(&repo));
        }
        // Forward this repository's change events to the manager channel.
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let _ = event_tx.send(ev);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Some(repo))
    }

    /// Closes the repository at `root` (the real path or an alias). Returns
    /// whether a repository was open. Dropping the repository stops its
    /// watcher and refresh driver.
    pub fn close(&self, root: &str) -> bool {
        let mut repos = self.repos.lock().expect("repos map");
        let key = lexical_absolute(Path::new(root))
            .to_string_lossy()
            .into_owned();
        if repos.remove(&key).is_some() {
            return true;
        }
        let resolved = resolve_directory_path(Path::new(root))
            .to_string_lossy()
            .into_owned();
        repos.remove(&resolved).is_some()
    }

    /// The repository at `root`, if open.
    pub fn get(&self, root: &str) -> Option<Arc<Repository>> {
        let repos = self.repos.lock().expect("repos map");
        let key = lexical_absolute(Path::new(root))
            .to_string_lossy()
            .into_owned();
        if let Some(repo) = repos.get(&key) {
            return Some(Arc::clone(repo));
        }
        if root.is_empty() {
            return None;
        }
        let resolved = resolve_directory_path(Path::new(root));
        let resolved_key = resolved.to_string_lossy().into_owned();
        repos.get(&resolved_key).map(Arc::clone)
    }

    /// Finds the repository that contains a file (seeing through symlinked
    /// directories); among nested repositories the deepest root wins.
    pub fn get_for_file(&self, file: &Path) -> Option<Arc<Repository>> {
        if file.as_os_str().is_empty() {
            return None;
        }
        // Roots are real paths, while editors may show the file through a
        // symlinked directory.
        for candidate in file_candidates(file) {
            let mut best: Option<Arc<Repository>> = None;
            for repo in self.repos.lock().expect("repos map").values() {
                if is_inside(&path_relative(repo.root(), &candidate))
                    && best
                        .as_ref()
                        .is_none_or(|b| repo.root().as_os_str().len() > b.root().as_os_str().len())
                {
                    best = Some(Arc::clone(repo));
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }

    /// Scans `dir` for nested git repositories up to `max_depth` levels of
    /// subdirectories, excluding `node_modules` and `.git` (port of
    /// `findNestedGitDirs`).
    pub fn scan_dir(&self, dir: &Path, max_depth: u32) -> Vec<PathBuf> {
        find_nested_git_dirs(dir, max_depth)
    }

    /// Subscribes to change events of all open (and future) repositories.
    pub fn subscribe_changes(&self) -> broadcast::Receiver<RepoChangeEvent> {
        self.event_tx.subscribe()
    }

    /// Toggles `full_name` (e.g. `refs/heads/master`) as a favorite branch
    /// of the repository at `root`, persists the list and refreshes.
    pub async fn toggle_favorite(&self, root: &str, full_name: &str) -> Result<(), CoreError> {
        let repo = self
            .get(root)
            .ok_or_else(|| CoreError::NotFound(format!("repository not open: {root}")))?;
        let root_str = repo.root().to_string_lossy().into_owned();
        let mut favorites = repo.favorites();
        if !favorites.remove(full_name) {
            favorites.insert(full_name.to_string());
        }
        if let Some(store) = &self.store {
            let mut list: Vec<String> = favorites.iter().cloned().collect();
            list.sort();
            store.set_kv(&favorites_kv_key(&root_str), serde_json::json!(list))?;
        }
        repo.set_favorites(favorites);
        // The change is already persisted; refresh failures are reported by
        // repository health instead of making this mutation look unsuccessful.
        let _ = repo.refresh().await;
        Ok(())
    }
}

/// Quiet `allow_failure` options for manager probes.
fn exec_opts(quiet: bool, allow_failure: bool) -> ExecOptions {
    ExecOptions {
        quiet,
        allow_failure,
        ..ExecOptions::default()
    }
}

/// Loads the persisted favorites of `root`; defaults to main / master.
fn load_favorites(store: &Store, root: &str) -> Result<HashSet<String>, CoreError> {
    let Some(value) = store.get_kv(&favorites_kv_key(root))? else {
        return Ok(default_favorites());
    };
    let list = value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    Ok(list.into_iter().collect())
}

/// Finds git repositories nested below `dir`, at most `depth` levels deep.
pub fn find_nested_git_dirs(dir: &Path, depth: u32) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if depth == 0 {
        return out;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !is_dir || name == "node_modules" || name == ".git" {
            continue;
        }
        let sub = dir.join(entry.file_name());
        if sub.join(".git").exists() {
            out.push(resolve_directory_path(&sub));
        }
        out.extend(find_nested_git_dirs(&sub, depth - 1));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::ShellEnv;
    use rebased_types::{AppSettings, ThemeMode};
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

    /// Unique temp dir (std::env::temp_dir + pid + nanos — no extra deps).
    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-manager-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    async fn init_repo(exec: &GitExecutor, dir: &Path) {
        exec.run(Some(dir), &["init", "."]).await.unwrap();
        exec.run(Some(dir), &["config", "user.email", "test@example.com"])
            .await
            .unwrap();
        exec.run(Some(dir), &["config", "user.name", "Test"])
            .await
            .unwrap();
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        exec.run(Some(dir), &["add", "-A"]).await.unwrap();
        exec.run(Some(dir), &["commit", "-m", "init"])
            .await
            .unwrap();
    }

    /// The fixture of `test/repoPaths.test.ts` (issue #13): a repository
    /// reached through a symlinked directory (`base/home` →
    /// `base/data/home`).
    struct AliasFixture {
        base: PathBuf,
        real_repo: PathBuf,
        alias_repo: PathBuf,
    }

    impl AliasFixture {
        async fn new(exec: &GitExecutor, tag: &str) -> AliasFixture {
            let base = temp_dir(tag);
            let real_home = base.join("data").join("home");
            let alias_home = base.join("home");
            let real_repo = real_home.join("repo");
            let alias_repo = alias_home.join("repo");
            fs::create_dir_all(real_repo.join("src")).unwrap();
            symlink(&real_home, &alias_home).unwrap();
            fs::write(real_repo.join("src").join("a.ts"), "a\n").unwrap();
            fs::write(real_repo.join("..ignored-name.ts"), "x\n").unwrap();
            symlink("src/a.ts", real_repo.join("link.ts")).unwrap();
            init_repo(exec, &real_repo).await;
            AliasFixture {
                base,
                real_repo,
                alias_repo,
            }
        }
    }

    /// A repository opened through a directory alias is keyed by its real
    /// root (repoPaths.test.ts, case 1).
    #[tokio::test]
    async fn open_through_alias_is_keyed_by_the_real_root() {
        let exec = test_executor();
        let fx = AliasFixture::new(&exec, "dedup").await;
        let manager = RepositoryManager::new(exec.clone(), None);
        let repo = manager
            .open(&fx.alias_repo)
            .await
            .unwrap()
            .expect("the alias is a repository");
        assert_eq!(repo.root(), fx.real_repo);
        let again = manager
            .open(&fx.real_repo)
            .await
            .unwrap()
            .expect("the real path is a repository");
        assert!(
            Arc::ptr_eq(&repo, &again),
            "alias and real path are the same repository"
        );
    }

    /// A file opened through a symlinked ancestor belongs to the repository
    /// (repoPaths.test.ts, case 2).
    #[tokio::test]
    async fn file_through_symlinked_ancestor_belongs_to_the_repo() {
        let exec = test_executor();
        let fx = AliasFixture::new(&exec, "file-alias").await;
        let manager = RepositoryManager::new(exec.clone(), None);
        let repo = manager.open(&fx.alias_repo).await.unwrap().unwrap();
        assert_eq!(manager.repositories().len(), 1);

        let file = fx.alias_repo.join("src").join("a.ts");
        assert!(Arc::ptr_eq(&manager.get_for_file(&file).unwrap(), &repo));
        assert_eq!(repo.rel_path(&file), "src/a.ts");
        // The same file through the real path.
        assert!(Arc::ptr_eq(
            &manager
                .get_for_file(&fx.real_repo.join("src").join("a.ts"))
                .unwrap(),
            &repo
        ));
        // The aliased root folder itself.
        assert!(Arc::ptr_eq(
            &manager.get_for_file(&fx.alias_repo).unwrap(),
            &repo
        ));
        assert_eq!(repo.rel_path(&fx.alias_repo), "");
    }

    /// A deleted file below an aliased directory still maps into the
    /// repository (repoPaths.test.ts, case 3).
    #[tokio::test]
    async fn deleted_file_below_alias_still_maps() {
        let exec = test_executor();
        let fx = AliasFixture::new(&exec, "gone").await;
        let manager = RepositoryManager::new(exec.clone(), None);
        let repo = manager.open(&fx.alias_repo).await.unwrap().unwrap();
        let file = fx.alias_repo.join("gone").join("deeper").join("x.ts");
        assert!(Arc::ptr_eq(&manager.get_for_file(&file).unwrap(), &repo));
        assert_eq!(repo.rel_path(&file), "gone/deeper/x.ts");
    }

    /// A tracked symlink keeps its own path, not its target
    /// (repoPaths.test.ts, case 4).
    #[tokio::test]
    async fn tracked_symlink_keeps_own_path() {
        let exec = test_executor();
        let fx = AliasFixture::new(&exec, "leaf").await;
        let manager = RepositoryManager::new(exec.clone(), None);
        let repo = manager.open(&fx.alias_repo).await.unwrap().unwrap();
        let file = fx.alias_repo.join("link.ts");
        assert!(Arc::ptr_eq(&manager.get_for_file(&file).unwrap(), &repo));
        assert_eq!(repo.rel_path(&file), "link.ts");
    }

    /// Files outside the repository stay outside; names starting with ".."
    /// stay inside (repoPaths.test.ts, case 5).
    #[tokio::test]
    async fn outside_files_stay_outside_and_dotdot_names_stay_inside() {
        let exec = test_executor();
        let fx = AliasFixture::new(&exec, "outside").await;
        let manager = RepositoryManager::new(exec.clone(), None);
        manager.open(&fx.alias_repo).await.unwrap().unwrap();
        assert!(manager
            .get_for_file(&fx.base.join("home").join("other.ts"))
            .is_none());
        assert!(manager
            .get_for_file(&fx.base.join("elsewhere").join("x.ts"))
            .is_none());
        assert!(manager.get_for_file(Path::new("")).is_none());
        assert!(manager
            .get_for_file(&fx.alias_repo.join("..ignored-name.ts"))
            .is_some());
    }

    #[tokio::test]
    async fn open_of_a_non_repository_returns_none() {
        let exec = test_executor();
        let dir = temp_dir("notrepo");
        let manager = RepositoryManager::new(exec.clone(), None);
        assert!(manager.open(&dir).await.unwrap().is_none());
        assert!(manager.repositories().is_empty());
    }

    #[tokio::test]
    async fn a_failed_refresh_and_retry_leave_the_other_open_repository_untouched() {
        use crate::ops::test_support::TempDir;

        let exec = test_executor();
        let a = TempDir::new("refresh-unavailable");
        let b = TempDir::new("refresh-other");
        init_repo(&exec, a.path()).await;
        init_repo(&exec, b.path()).await;
        fs::write(b.path().join("a.txt"), "unsaved in B\n").unwrap();
        let manager = RepositoryManager::new(exec, None);
        let other = manager.open(b.path()).await.unwrap().unwrap().summary();
        assert!(other.has_tracked_changes);
        let target = manager.open(a.path()).await.unwrap().unwrap();
        let root = target.summary().root;
        let git = a.path().join(".git");
        let disabled = a.path().join("git-disabled");

        fs::rename(&git, &disabled).unwrap();
        let failed = manager.get(&root).unwrap();
        assert!(failed.refresh_checked().await.is_err());
        assert!(failed.summary().refresh_error.is_some());
        assert!(manager.repo_summaries().contains(&other));

        fs::rename(&disabled, &git).unwrap();
        let recovered = manager.get(&root).unwrap();
        recovered.refresh_checked().await.unwrap();
        assert_eq!(recovered.summary().root, root);
        assert!(recovered.summary().refresh_error.is_none());
        assert_eq!(manager.repo_summaries().len(), 2);
        assert!(manager.repo_summaries().contains(&other));
        assert_eq!(fs::read(b.path().join("a.txt")).unwrap(), b"unsaved in B\n");
    }

    #[tokio::test]
    async fn close_removes_the_repository() {
        let exec = test_executor();
        let dir = temp_dir("close");
        init_repo(&exec, &dir).await;
        let manager = RepositoryManager::new(exec.clone(), None);
        manager.open(&dir).await.unwrap().unwrap();
        assert!(manager.get(&dir.to_string_lossy()).is_some());
        assert!(manager.close(&dir.to_string_lossy()));
        assert!(manager.get(&dir.to_string_lossy()).is_none());
        assert!(manager.repositories().is_empty());
        // Closing again is a no-op.
        assert!(!manager.close(&dir.to_string_lossy()));
    }

    #[tokio::test]
    async fn scan_dir_finds_nested_repositories() {
        let exec = test_executor();
        let base = temp_dir("scan");
        // A direct child repository.
        fs::create_dir_all(base.join("a").join(".git")).unwrap();
        // node_modules is never scanned.
        fs::create_dir_all(base.join("node_modules").join("x").join(".git")).unwrap();
        // Two levels deep.
        fs::create_dir_all(base.join("x").join("y").join(".git")).unwrap();
        // A `.git` file (a linked worktree pointer) counts as a repository.
        let linked = base.join("linked");
        fs::create_dir_all(&linked).unwrap();
        fs::write(linked.join(".git"), "gitdir: /somewhere\n").unwrap();
        // Not a repository.
        fs::create_dir_all(base.join("b").join("src")).unwrap();

        let manager = RepositoryManager::new(exec.clone(), None);
        let found = manager.scan_dir(&base, 1);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&resolve_directory_path(&base.join("a"))));
        assert!(found.contains(&resolve_directory_path(&linked)));

        let found = manager.scan_dir(&base, 2);
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.contains(&resolve_directory_path(&base.join("x").join("y"))));
    }

    #[tokio::test]
    async fn toggle_favorite_persists_through_the_store() {
        let exec = test_executor();
        let dir = temp_dir("favorites");
        init_repo(&exec, &dir).await;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = RepositoryManager::new(exec.clone(), Some(Arc::clone(&store)));
        let repo = manager.open(&dir).await.unwrap().unwrap();

        // Defaults: main / master are favorites (parity with the reference).
        let branch = repo.info().branch.expect("branch");
        let full = format!("refs/heads/{branch}");
        assert!(repo.favorites().contains(&full));
        assert!(repo
            .refs()
            .iter()
            .find(|r| r.full_name == full)
            .expect("branch ref")
            .favorite
            .unwrap_or(false));

        // Toggle off, then on.
        manager
            .toggle_favorite(&dir.to_string_lossy(), &full)
            .await
            .unwrap();
        assert!(!repo.favorites().contains(&full));
        assert!(!repo
            .refs()
            .iter()
            .find(|r| r.full_name == full)
            .expect("branch ref")
            .favorite
            .unwrap_or(true));
        manager
            .toggle_favorite(&dir.to_string_lossy(), &full)
            .await
            .unwrap();
        assert!(repo.favorites().contains(&full));

        // Persisted: a fresh manager over the same store restores the list.
        let manager2 = RepositoryManager::new(exec.clone(), Some(Arc::clone(&store)));
        let repo2 = manager2.open(&dir).await.unwrap().unwrap();
        assert!(repo2.favorites().contains(&full));
        let persisted = store
            .get_kv(&format!("favorites:{}", dir.to_string_lossy()))
            .unwrap()
            .expect("favorites persisted");
        assert!(persisted.to_string().contains(&full));

        // Toggling a repository that is not open fails.
        assert!(manager
            .toggle_favorite("/no/such/repo", "refs/heads/x")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn manager_forwards_repository_events() {
        let exec = test_executor();
        let dir = temp_dir("events");
        init_repo(&exec, &dir).await;
        let manager = RepositoryManager::new(exec.clone(), None);
        let mut rx = manager.subscribe_changes();

        // The initial refresh of `open` is announced.
        let repo = manager.open(&dir).await.unwrap().unwrap();
        let first = tokio::time::timeout(Duration::from_millis(2000), rx.recv())
            .await
            .expect("initial refresh event")
            .unwrap();
        assert_eq!(first.root, dir.to_string_lossy());
        assert!(first.status);
        assert!(first.refs);

        // A tracked work-tree change flows through the repository watcher.
        tokio::time::sleep(Duration::from_millis(400)).await;
        while rx.try_recv().is_ok() {}
        fs::write(dir.join("a.txt"), "changed\n").unwrap();
        let event = tokio::time::timeout(Duration::from_millis(1500), rx.recv())
            .await
            .expect("worktree change event")
            .unwrap();
        assert_eq!(event.root, dir.to_string_lossy());
        assert!(event.status);
        assert!(repo.summary().has_tracked_changes);
    }

    /// A linked worktree shares refs with the common git dir: opening it
    /// yields a repository whose `git_dir != common_dir`, and ref changes
    /// in the main repository notify it.
    #[tokio::test]
    async fn linked_worktree_shares_refs_through_the_common_dir() {
        let exec = test_executor();
        let dir = temp_dir("worktree");
        init_repo(&exec, &dir).await;
        let wt = temp_dir("worktree-wt");
        // `git worktree add` wants a path that does not exist yet.
        let wt_path = wt.parent().unwrap().join(wt.file_name().unwrap());
        exec.run(
            Some(&dir),
            &["worktree", "add", wt_path.to_string_lossy().as_ref()],
        )
        .await
        .unwrap();

        let manager = RepositoryManager::new(exec.clone(), None);
        let repo = manager
            .open(&wt_path)
            .await
            .unwrap()
            .expect("the worktree is a repository");
        assert_ne!(repo.git_dir(), repo.common_dir());
        assert_eq!(repo.common_dir(), dir.join(".git"));
        assert!(repo.git_dir().to_string_lossy().contains(".git/worktrees/"));

        // A ref created in the main repository updates the shared refs and
        // notifies the worktree repository (status untouched).
        let mut rx = manager.subscribe_changes();
        tokio::time::sleep(Duration::from_millis(400)).await;
        while rx.try_recv().is_ok() {}
        exec.run(Some(&dir), &["branch", "from-main"])
            .await
            .unwrap();
        let event = tokio::time::timeout(Duration::from_millis(1500), rx.recv())
            .await
            .expect("a shared refs change must notify the worktree")
            .unwrap();
        assert!(event.refs, "{event:?}");
        assert!(
            !event.status,
            "common refs do not touch the worktree status: {event:?}"
        );
    }

    #[tokio::test]
    async fn closing_repository_stops_watcher_and_event_channels_and_allows_reopen() {
        let exec = test_executor();
        let dir = temp_dir("close-cleanup");
        init_repo(&exec, &dir).await;
        let root_str = dir.to_string_lossy().into_owned();
        let manager = RepositoryManager::new(exec.clone(), None);
        let mut manager_rx = manager.subscribe_changes();

        let repo = manager.open(&dir).await.unwrap().unwrap();
        let mut repo_rx = repo.subscribe_changes();
        let _ = tokio::time::timeout(Duration::from_millis(2000), manager_rx.recv())
            .await
            .expect("initial refresh event")
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        while manager_rx.try_recv().is_ok() {}

        assert!(manager.close(&root_str));
        assert!(manager.get(&root_str).is_none());
        assert!(!manager.close(&root_str));
        drop(repo);

        // Dropping the last Repository reference closes its broadcast channel and exits the driver/watcher.
        let closed = tokio::time::timeout(Duration::from_millis(1000), repo_rx.recv())
            .await
            .expect("repo broadcast channel should close promptly");
        assert!(matches!(
            closed,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        ));

        fs::write(dir.join("after-close.txt"), "ignored\n").unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(manager_rx.try_recv().is_err());

        // Reopening creates a fresh live repository with a working event stream.
        let reopened = manager.open(&dir).await.unwrap().unwrap();
        assert_eq!(reopened.root(), dir.as_path());
        let event = tokio::time::timeout(Duration::from_millis(2000), manager_rx.recv())
            .await
            .expect("reopen refresh event")
            .unwrap();
        assert_eq!(event.root, root_str);
    }
}
