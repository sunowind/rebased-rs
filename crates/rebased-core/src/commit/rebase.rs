//! A Commit-banner confirmation covers a particular observed rebase, not just a path.
//! Read small Git-owned files relative to open, no-follow directories. In particular,
//! the same commits can immediately start a *new* rebase after an external abort.

use crate::repo::Repository;
use rebased_types::{OngoingOperation, RepoInfo};

#[cfg(unix)]
pub(super) fn snapshot(repo: &Repository, info: &RepoInfo) -> Option<(String, String)> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::fs::{File, Metadata};
    use std::hash::{BuildHasher, Hash, Hasher, RandomState};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    use std::sync::OnceLock;

    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK);
    fn id(m: &Metadata) -> (u64, u64, i64, i64) {
        (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
    }
    fn marker(dir: &File, name: &str, hasher: &mut impl Hasher) -> Option<String> {
        let file = File::from(openat(dir, name, FLAGS, Mode::empty()).ok()?);
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 4096 {
            return None;
        }
        let mut text = String::new();
        file.take(4097).read_to_string(&mut text).ok()?;
        if text.len() as u64 != meta.len() {
            return None;
        }
        (name, id(&meta), &text).hash(hasher);
        Some(text.trim_end_matches('\n').to_owned())
    }
    fn oid(s: &str) -> bool {
        matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    if info.operation != OngoingOperation::Rebase || !info.detached {
        return None;
    }
    let git = File::from(open(repo.git_dir(), FLAGS | OFlags::DIRECTORY, Mode::empty()).ok()?);
    let absent = |name| {
        matches!(
            rustix::fs::statat(&git, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        )
    };
    let (mode, progress) = match (absent("rebase-merge"), absent("rebase-apply")) {
        (false, true) => ("rebase-merge", ["msgnum", "end"]),
        (true, false) => ("rebase-apply", ["next", "last"]),
        _ => return None,
    };
    let dir = File::from(openat(&git, mode, FLAGS | OFlags::DIRECTORY, Mode::empty()).ok()?);
    let generation = id(&dir.metadata().ok()?);
    // Process-local equality tag, not an authorization credential.
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    let mut hash = KEYS.get_or_init(RandomState::new).build_hasher();
    (repo.root(), repo.git_dir(), mode, generation).hash(&mut hash);
    if mode == "rebase-apply" {
        marker(&dir, "rebasing", &mut hash)?;
        if !absent("rebase-apply/applying") {
            return None;
        }
    }
    let head = marker(&git, "HEAD", &mut hash)?;
    let original = marker(&dir, "orig-head", &mut hash)?;
    let onto = marker(&dir, "onto", &mut hash)?;
    let name = marker(&dir, "head-name", &mut hash)?;
    if !oid(&head)
        || !oid(&original)
        || !oid(&onto)
        || Some(head.as_str()) != info.head_hash.as_deref()
        || (name != "detached HEAD" && !name.starts_with("refs/heads/"))
        || Some(name.strip_prefix("refs/heads/").unwrap_or(&name))
            != info.rebase_head_name.as_deref()
    {
        return None;
    }
    for file in progress {
        marker(&dir, file, &mut hash)?.parse::<u32>().ok()?;
    }
    if id(&dir.metadata().ok()?) != generation {
        return None;
    }
    Some((onto, format!("{:016x}", hash.finish())))
}

#[cfg(not(unix))]
pub(super) fn snapshot(_: &Repository, _: &RepoInfo) -> Option<(String, String)> {
    None
}
