//! `git status --porcelain=v2 -z` parsing (port of `parseStatusV2` in the
//! reference `src/git/repository.ts`).

use rebased_types::{Change, ChangeStatus};

use crate::exec::split_nul;

/// Parsed working tree state of one repository.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatusSnapshot {
    /// Tracked changes (modified / added / deleted / renamed / copied /
    /// type-changed / unmerged).
    pub changes: Vec<Change>,
    /// Untracked files.
    pub unversioned: Vec<Change>,
    /// Ignored files (only with `--ignored=matching`).
    pub ignored: Vec<Change>,
    /// Unmerged paths (also present in `changes`).
    pub conflicts: Vec<Change>,
}

/// Parses `git status --porcelain=v2 -z` output rooted at `root`.
pub fn parse_status_v2(root: &str, out: &str) -> StatusSnapshot {
    let mut snapshot = StatusSnapshot::default();
    let entries = split_nul(out);
    let mut i = 0;
    while i < entries.len() {
        let e = entries[i];
        let Some(kind) = e.as_bytes().first() else {
            i += 1;
            continue;
        };
        match kind {
            b'1' => {
                // 1 XY sub mH mI mW hH hI path
                if let Some((xy, path)) = split_record(e, 9) {
                    snapshot.changes.push(change_from_xy(root, xy, path, None));
                }
            }
            b'2' => {
                // 2 XY sub mH mI mW hH hI Xscore path\0origPath
                if let Some((xy, path)) = split_record(e, 10) {
                    let orig = entries.get(i + 1).copied();
                    let mut c = change_from_xy(root, xy, path, None);
                    // Rename / copy records carry the previous path next.
                    if c.status == ChangeStatus::Modified {
                        c.status = ChangeStatus::Renamed;
                    }
                    c.old_path = orig.map(str::to_string);
                    snapshot.changes.push(c);
                    i += 1;
                }
            }
            b'u' => {
                // u XY sub m1 m2 m3 mW h1 h2 h3 path
                if let Some((xy, path)) = split_record(e, 11) {
                    let c = Change {
                        root: root.to_string(),
                        path: path.to_string(),
                        old_path: None,
                        status: ChangeStatus::Unmerged,
                        index: Some(xy[..1].to_string()),
                        work_tree: Some(xy[1..2].to_string()),
                        additions: None,
                        deletions: None,
                        binary: None,
                    };
                    snapshot.conflicts.push(c.clone());
                    snapshot.changes.push(c);
                }
            }
            b'?' => {
                snapshot.unversioned.push(Change {
                    root: root.to_string(),
                    path: e[2..].to_string(),
                    old_path: None,
                    status: ChangeStatus::Unversioned,
                    index: None,
                    work_tree: None,
                    additions: None,
                    deletions: None,
                    binary: None,
                });
            }
            b'!' => {
                snapshot.ignored.push(Change {
                    root: root.to_string(),
                    path: e[2..].to_string(),
                    old_path: None,
                    status: ChangeStatus::Ignored,
                    index: None,
                    work_tree: None,
                    additions: None,
                    deletions: None,
                    binary: None,
                });
            }
            _ => {}
        }
        i += 1;
    }
    snapshot
}

/// Splits a porcelain record into its XY field and the path (the remainder
/// after the `fields_before_path`-th space — paths may contain spaces).
fn split_record(e: &str, fields_before_path: usize) -> Option<(&str, &str)> {
    let mut parts = e.splitn(fields_before_path, ' ');
    // Skip the record kind, take XY; `splitn` stops at the last field
    // boundary, so the final piece keeps any spaces of the path intact.
    let _kind = parts.next()?;
    let xy = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    if rest.len() != fields_before_path - 2 || xy.len() < 2 {
        return None;
    }
    let path = *rest.last().unwrap();
    Some((xy, path))
}

fn change_from_xy(root: &str, xy: &str, path: &str, old_path: Option<&str>) -> Change {
    Change {
        root: root.to_string(),
        path: path.to_string(),
        old_path: old_path.map(str::to_string),
        status: status_from_xy(xy),
        index: Some(xy[..1].to_string()),
        work_tree: Some(xy[1..2].to_string()),
        additions: None,
        deletions: None,
        binary: None,
    }
}

/// Status letter of an XY pair, like the file colors in IntelliJ.
fn status_from_xy(xy: &str) -> ChangeStatus {
    let b = xy.as_bytes();
    let (x, y) = (b[0], b[1]);
    if x == b'A' && y != b'D' {
        ChangeStatus::Added
    } else if x == b'D' || y == b'D' {
        ChangeStatus::Deleted
    } else if x == b'R' {
        ChangeStatus::Renamed
    } else if x == b'C' {
        ChangeStatus::Copied
    } else if x == b'T' || y == b'T' {
        ChangeStatus::TypeChanged
    } else {
        ChangeStatus::Modified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/repo";

    fn path_of(c: &Change) -> &str {
        &c.path
    }

    #[test]
    fn parses_modified_added_deleted_and_type_change() {
        let out = "\
1 .M N... 100644 100644 100644 1111111 2222222 modified.txt\0\
1 A. N... 000000 100644 100644 0000000 3333333 added.txt\0\
1 D. N... 100644 000000 000000 4444444 0000000 deleted.txt\0\
1 .D N... 100644 000000 000000 5555555 0000000 wt-deleted.txt\0\
1 T. N... 100644 100644 100644 6666666 7777777 typechange.txt\0";
        let s = parse_status_v2(ROOT, out);
        assert_eq!(s.changes.len(), 5);
        assert_eq!(s.unversioned.len(), 0);

        assert_eq!(path_of(&s.changes[0]), "modified.txt");
        assert_eq!(s.changes[0].status, ChangeStatus::Modified);
        assert_eq!(s.changes[0].index.as_deref(), Some("."));
        assert_eq!(s.changes[0].work_tree.as_deref(), Some("M"));
        assert_eq!(s.changes[0].root, ROOT);

        assert_eq!(s.changes[1].status, ChangeStatus::Added);
        assert_eq!(s.changes[1].index.as_deref(), Some("A"));
        assert_eq!(s.changes[1].work_tree.as_deref(), Some("."));

        assert_eq!(s.changes[2].status, ChangeStatus::Deleted);
        assert_eq!(s.changes[3].status, ChangeStatus::Deleted);
        assert_eq!(s.changes[3].work_tree.as_deref(), Some("D"));

        assert_eq!(s.changes[4].status, ChangeStatus::TypeChanged);
    }

    #[test]
    fn parses_rename_and_copy_with_orig_path() {
        let out = "\
2 R. N... 100644 100644 100644 8888888 9999999 R100 new name.txt\0old name.txt\0\
2 C. N... 100644 100644 100644 8888888 9999999 C95 copy.txt\0orig.txt\0";
        let s = parse_status_v2(ROOT, out);
        assert_eq!(s.changes.len(), 2);
        assert_eq!(path_of(&s.changes[0]), "new name.txt");
        assert_eq!(s.changes[0].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(s.changes[0].status, ChangeStatus::Renamed);
        assert_eq!(s.changes[1].status, ChangeStatus::Copied);
        assert_eq!(s.changes[1].old_path.as_deref(), Some("orig.txt"));
    }

    #[test]
    fn parses_unmerged_conflicts_into_both_lists() {
        let out = "\
u UU N... 100644 100644 100644 100644 aaaaaaa bbbbbbb ccccccc both.txt\0\
u AA N... 100644 100644 000000 000000 aaaaaaa bbbbbbb 0000000 add-add.txt\0";
        let s = parse_status_v2(ROOT, out);
        assert_eq!(s.changes.len(), 2);
        assert_eq!(s.conflicts.len(), 2);
        assert_eq!(s.conflicts[0].path, "both.txt");
        assert_eq!(s.conflicts[0].status, ChangeStatus::Unmerged);
        assert_eq!(s.conflicts[0].index.as_deref(), Some("U"));
        assert_eq!(s.conflicts[0].work_tree.as_deref(), Some("U"));
        assert_eq!(s.conflicts[1].index.as_deref(), Some("A"));
        assert_eq!(s.conflicts[1].work_tree.as_deref(), Some("A"));
    }

    #[test]
    fn parses_unversioned_and_ignored() {
        let out = "? untracked dir/\0? untracked.txt\0! build/\0! target/debug.txt\0";
        let s = parse_status_v2(ROOT, out);
        assert_eq!(s.unversioned.len(), 2);
        assert_eq!(s.unversioned[0].path, "untracked dir/");
        assert_eq!(s.unversioned[1].path, "untracked.txt");
        assert_eq!(s.unversioned[0].status, ChangeStatus::Unversioned);
        assert_eq!(s.ignored.len(), 2);
        assert_eq!(s.ignored[1].path, "target/debug.txt");
        assert_eq!(s.ignored[0].status, ChangeStatus::Ignored);
        // Unversioned / ignored carry no index letters.
        assert!(s.unversioned[0].index.is_none());
        assert!(s.ignored[0].work_tree.is_none());
    }

    #[test]
    fn parses_paths_with_spaces_and_chinese() {
        let out = "\
1 .M N... 100644 100644 100644 1111111 2222222 path with spaces.txt\0\
1 .M N... 100644 100644 100644 1111111 2222222 中 文 路径.txt\0\
? new dir/新建 文件.txt\0";
        let s = parse_status_v2(ROOT, out);
        assert_eq!(path_of(&s.changes[0]), "path with spaces.txt");
        assert_eq!(path_of(&s.changes[1]), "中 文 路径.txt");
        assert_eq!(s.unversioned[0].path, "new dir/新建 文件.txt");
    }

    #[test]
    fn empty_and_garbage_input_is_tolerated() {
        let s = parse_status_v2(ROOT, "");
        assert_eq!(s, StatusSnapshot::default());
        // Unknown record kinds are skipped.
        let s = parse_status_v2(ROOT, "# branch.oid 1111111\0# branch.head master\0");
        assert_eq!(s, StatusSnapshot::default());
    }
}
