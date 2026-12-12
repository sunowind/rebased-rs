//! Symlink-aware path resolution (port of the reference `src/git/paths.ts`).
//!
//! Git reports repository roots through `realpath`, while editors often show
//! files through symlinked directory aliases; these helpers translate between
//! the two spellings.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// Makes `p` absolute and resolves `.` / `..` lexically (the semantics of
/// Node's `path.resolve`): no symlink resolution, the result may contain
/// symlinked components.
pub fn lexical_absolute(p: &Path) -> PathBuf {
    let mut out = if p.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    for comp in p.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => {}
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
        }
    }
    out
}

/// `path.relative(base, target)` of Node: the component-wise relative path
/// from `base` to `target` (both lexically resolved first). Never escapes its
/// base by construction — callers check with [`is_inside`].
pub fn path_relative(base: &Path, target: &Path) -> PathBuf {
    let base = lexical_absolute(base);
    let target = lexical_absolute(target);
    let bc: Vec<_> = base.components().collect();
    let tc: Vec<_> = target.components().collect();
    let mut common = 0;
    while common < bc.len() && common < tc.len() && bc[common] == tc[common] {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..bc.len() {
        out.push("..");
    }
    for c in &tc[common..] {
        out.push(c.as_os_str());
    }
    out
}

/// Resolves symlinks in a directory path (e.g. `/home/x` → `/data/home/x`),
/// the way Git reports repository roots. Missing trailing parts (a deleted
/// folder) are kept as they are.
pub fn resolve_directory_path(dir: &Path) -> PathBuf {
    let abs = lexical_absolute(dir);
    let mut existing = abs.clone();
    loop {
        match fs::canonicalize(&existing) {
            Ok(real) => {
                let rel = path_relative(&existing, &abs);
                if rel.as_os_str().is_empty() {
                    return real;
                }
                return real.join(&rel);
            }
            Err(e) => {
                let up = match e.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                        existing.parent().map(|p| p.to_path_buf())
                    }
                    _ => None,
                };
                match up {
                    // Walk upwards until an existing ancestor is found.
                    Some(parent) if parent != existing => existing = parent,
                    _ => return abs,
                }
            }
        }
    }
}

/// `rel` (from [`path_relative`]) does not leave its base.
pub fn is_inside(rel: &Path) -> bool {
    rel != Path::new("..") && !rel.starts_with("../") && !rel.is_absolute()
}

/// Spellings of a file to match against repository roots, cheapest first: as
/// given, then with symlinked parent directories resolved (keeping a symlinked
/// file itself, which Git tracks by its own path), then fully resolved (a
/// folder that is itself an alias).
pub fn file_candidates(file: &Path) -> Vec<PathBuf> {
    let abs = lexical_absolute(file);
    let mut out = vec![abs.clone()];
    let Some(name) = abs.file_name() else {
        // No leaf component (e.g. `/`): only the fully resolved spelling.
        let resolved = resolve_directory_path(&abs);
        if resolved != abs {
            out.push(resolved);
        }
        return out;
    };
    let parent = abs.parent().unwrap_or(Path::new("/"));
    let parent_resolved = resolve_directory_path(parent).join(name);
    if parent_resolved != abs {
        out.push(parent_resolved.clone());
    }
    let resolved = resolve_directory_path(&abs);
    if resolved != abs && resolved != parent_resolved {
        out.push(resolved);
    }
    out
}

/// Path of `file` relative to the repository `root`, seeing through directory
/// aliases (forward slashes). `None` when the file is outside the root.
pub fn relative_to_root(root: &Path, file: &Path) -> Option<String> {
    for candidate in file_candidates(file) {
        let rel = path_relative(root, &candidate);
        if is_inside(&rel) {
            return Some(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Unique temp dir (std::env::temp_dir + pid + nanos — no extra deps).
    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rebased-core-paths-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The fixture of `test/repoPaths.test.ts` (issue #13): a repository
    /// reached through a symlinked directory (`base/home` → `base/data/home`).
    struct AliasFixture {
        base: PathBuf,
        real_repo: PathBuf,
        alias_repo: PathBuf,
    }

    impl AliasFixture {
        fn new(tag: &str) -> AliasFixture {
            let base = fs::canonicalize(temp_dir(tag)).unwrap();
            let real_home = base.join("data").join("home");
            let alias_home = base.join("home");
            let real_repo = real_home.join("repo");
            let alias_repo = alias_home.join("repo");
            fs::create_dir_all(real_repo.join("src")).unwrap();
            symlink(&real_home, &alias_home).unwrap();
            fs::write(real_repo.join("src").join("a.ts"), "a\n").unwrap();
            // A file whose name starts with "..": relative paths must not
            // treat it as an escape.
            fs::write(real_repo.join("..ignored-name.ts"), "x\n").unwrap();
            // A tracked leaf symlink keeps its own path, not its target.
            symlink("src/a.ts", real_repo.join("link.ts")).unwrap();
            AliasFixture {
                base,
                real_repo,
                alias_repo,
            }
        }
    }

    #[test]
    fn outside_symlink_candidates_distinguish_leaf_from_ancestor() {
        let fx = AliasFixture::new("outside-links");
        let outside = fx.base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("file"), b"outside\n").unwrap();
        symlink(&outside, fx.real_repo.join("external-dir")).unwrap();
        symlink(outside.join("file"), fx.real_repo.join("external-file")).unwrap();
        let leaf = file_candidates(&fx.real_repo.join("external-file"));
        assert_eq!(leaf[0], fx.real_repo.join("external-file"));
        assert!(leaf.contains(&outside.join("file")));
        let ancestor = file_candidates(&fx.real_repo.join("external-dir/file"));
        assert!(ancestor.contains(&outside.join("file")));
        assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside\n");
        // Membership helpers report spellings, not authorization to write.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.real_repo.join("../outside/file")),
            None
        );
        for path in [
            ".GiT/config",
            "nested/.GiT/config",
            "../outside/file",
            "nested/../../outside/file",
        ] {
            assert!(
                crate::commit::git_ops::validate_rel_path(path).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn resolve_directory_path_through_alias_is_the_real_path() {
        let fx = AliasFixture::new("resolve");
        assert_eq!(resolve_directory_path(&fx.alias_repo), fx.real_repo);
    }

    #[test]
    fn resolve_directory_path_of_missing_dir_keeps_tail() {
        // A deleted folder below the alias: the existing prefix resolves,
        // the missing tail is kept as-is.
        let fx = AliasFixture::new("missing");
        let gone = fx.alias_repo.join("gone").join("deeper");
        assert_eq!(
            resolve_directory_path(&gone),
            fx.real_repo.join("gone/deeper")
        );
    }

    #[test]
    fn resolve_directory_path_of_existing_path_is_canonical() {
        let dir = fs::canonicalize(temp_dir("plain")).unwrap();
        assert_eq!(resolve_directory_path(&dir), dir);
        // Dot / dot-dot segments resolve lexically.
        let dotted = dir.join("sub").join("..").join(".");
        assert_eq!(resolve_directory_path(&dotted), dir);
    }

    #[test]
    fn is_inside_boundaries() {
        assert!(is_inside(Path::new("")));
        assert!(is_inside(Path::new("src/a.ts")));
        // Names starting with ".." stay inside (only a real parent escape
        // leaves the base).
        assert!(is_inside(Path::new("..ignored-name.ts")));
        assert!(!is_inside(Path::new("..")));
        assert!(!is_inside(Path::new("../x")));
        assert!(!is_inside(Path::new("/abs")));
    }

    #[test]
    fn file_candidates_plain_file_has_one_spelling() {
        let dir = fs::canonicalize(temp_dir("cand-plain")).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, "x").unwrap();
        assert_eq!(file_candidates(&file), vec![file.clone()]);
    }

    #[test]
    fn file_candidates_through_alias_resolves_parents() {
        let fx = AliasFixture::new("cand-alias");
        let file = fx.alias_repo.join("src").join("a.ts");
        let spellings = file_candidates(&file);
        // As given + parents resolved (the leaf itself is not a symlink).
        assert_eq!(spellings, vec![file.clone(), fx.real_repo.join("src/a.ts")]);
    }

    #[test]
    fn file_candidates_of_a_leaf_symlink_keeps_it_own_path() {
        let fx = AliasFixture::new("cand-leaf");
        let file = fx.alias_repo.join("link.ts");
        let spellings = file_candidates(&file);
        // As given (through the alias), parents resolved (the symlink path
        // itself, which Git tracks), and fully resolved (the target).
        assert_eq!(
            spellings,
            vec![
                file.clone(),
                fx.real_repo.join("link.ts"),
                fx.real_repo.join("src").join("a.ts"),
            ]
        );
    }

    #[test]
    fn relative_to_root_sees_through_the_alias() {
        let fx = AliasFixture::new("rel-alias");
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.alias_repo.join("src").join("a.ts")),
            Some("src/a.ts".into())
        );
        // The aliased root folder itself maps to the empty relative path.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.alias_repo),
            Some("".into())
        );
        // A tracked symlink keeps its own path, not its target.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.alias_repo.join("link.ts")),
            Some("link.ts".into())
        );
    }

    #[test]
    fn relative_to_root_of_deleted_file_below_alias_still_maps() {
        let fx = AliasFixture::new("rel-gone");
        assert_eq!(
            relative_to_root(
                &fx.real_repo,
                &fx.alias_repo.join("gone").join("deeper").join("x.ts")
            ),
            Some("gone/deeper/x.ts".into())
        );
    }

    #[test]
    fn relative_to_root_outside_stays_outside() {
        let fx = AliasFixture::new("rel-out");
        // Sibling of the aliased home: outside.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.base.join("home").join("other.ts")),
            None
        );
        // Somewhere else entirely: outside.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.base.join("elsewhere").join("x.ts")),
            None
        );
        // A name starting with ".." is inside, not an escape.
        assert_eq!(
            relative_to_root(&fx.real_repo, &fx.alias_repo.join("..ignored-name.ts")),
            Some("..ignored-name.ts".into())
        );
    }
}
