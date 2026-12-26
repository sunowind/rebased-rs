//! Port of `shared/lineDiff.ts` — Wave 5, P4-A.
//!
//! Line diff (Myers O(ND)) shared by the host and the webviews. Pure standard
//! library, zero IO.

/// A changed region: lines `[a0, a1)` of the old text are replaced by lines
/// `[b0, b1)` of the new text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffBlock {
    pub a0: usize,
    pub a1: usize,
    pub b0: usize,
    pub b1: usize,
}

/// Splits text into lines without the line terminators. A trailing newline
/// does not add an empty line.
pub fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut lines: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    // '\r' and '\n' are single-byte characters, so byte-level scanning never
    // splits a multi-byte UTF-8 sequence.
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            lines.push(text[start..i].to_string());
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            lines.push(text[start..i].to_string());
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    lines.push(text[start..].to_string());
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

const MAX_D: usize = 4000;

/// Returns the changed blocks between `a` and `b`, in order.
pub fn diff_lines(a: &[String], b: &[String]) -> Vec<DiffBlock> {
    // Common prefix / suffix are cheap and make the core much smaller.
    let mut pre = 0usize;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    myers(&a[pre..a.len() - suf], &b[pre..b.len() - suf])
        .into_iter()
        .map(|x| DiffBlock {
            a0: x.a0 + pre,
            a1: x.a1 + pre,
            b0: x.b0 + pre,
            b1: x.b1 + pre,
        })
        .collect()
}

fn myers(a: &[String], b: &[String]) -> Vec<DiffBlock> {
    let n = a.len();
    let m = b.len();
    if n == 0 && m == 0 {
        return Vec::new();
    }
    if n == 0 || m == 0 {
        return vec![DiffBlock {
            a0: 0,
            a1: n,
            b0: 0,
            b1: m,
        }];
    }
    // Hash lines to ints for fast comparison.
    fn id_of<'a>(ids: &mut std::collections::HashMap<&'a String, i32>, s: &'a String) -> i32 {
        if let Some(&v) = ids.get(s) {
            return v;
        }
        let v = ids.len() as i32;
        ids.insert(s, v);
        v
    }
    let mut ids: std::collections::HashMap<&String, i32> = std::collections::HashMap::new();
    let ai: Vec<i32> = a.iter().map(|s| id_of(&mut ids, s)).collect();
    let bi: Vec<i32> = b.iter().map(|s| id_of(&mut ids, s)).collect();
    let max = n + m;
    let off = max as i64;
    let mut v = vec![0i32; 2 * max + 2];
    let mut trace: Vec<Vec<i32>> = Vec::new();
    let mut found: i64 = -1;
    'outer: for d in 0..=(max.min(MAX_D)) as i64 {
        // Backtracking at distance d only reads diagonals in [-d, d].
        trace.push(v[(off - d) as usize..=(off + d) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let x = if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize])
            {
                v[(off + k + 1) as usize] as i64
            } else {
                v[(off + k - 1) as usize] as i64 + 1
            };
            let mut x = x;
            let mut y = x - k;
            while x < n as i64 && y < m as i64 && ai[x as usize] == bi[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x as i32;
            if x >= n as i64 && y >= m as i64 {
                found = d;
                break 'outer;
            }
            k += 2;
        }
    }
    if found < 0 {
        return vec![DiffBlock {
            a0: 0,
            a1: n,
            b0: 0,
            b1: m,
        }];
    }
    // Backtrack to a list of matched pairs.
    let mut matches: Vec<(i64, i64)> = Vec::new();
    let mut x = n as i64;
    let mut y = m as i64;
    for d in (1..=found).rev() {
        let vv = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && vv[(d + k - 1) as usize] < vv[(d + k + 1) as usize]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = vv[(d + prev_k) as usize] as i64;
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            matches.push((x, y));
        }
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        matches.push((x, y));
    }
    matches.reverse();
    let mut blocks: Vec<DiffBlock> = Vec::new();
    let mut pa = 0usize;
    let mut pb = 0usize;
    for (mx, my) in matches {
        if mx as usize > pa || my as usize > pb {
            blocks.push(DiffBlock {
                a0: pa,
                a1: mx as usize,
                b0: pb,
                b1: my as usize,
            });
        }
        pa = mx as usize + 1;
        pb = my as usize + 1;
    }
    if pa < n || pb < m {
        blocks.push(DiffBlock {
            a0: pa,
            a1: n,
            b0: pb,
            b1: m,
        });
    }
    blocks
}

/// Maps a line range `[start, end)` of `b` to the corresponding range of `a`
/// through the diff, used by "Show History for Selection". Lines inside
/// changed blocks map to the whole block.
pub fn map_range_back(blocks: &[DiffBlock], start: usize, end: usize) -> (usize, usize) {
    let locate = |line: usize| -> (Option<&DiffBlock>, i64) {
        let mut delta = 0i64;
        for bl in blocks {
            if line < bl.b0 {
                break;
            }
            if line < bl.b1 {
                return (Some(bl), delta);
            }
            delta = bl.a1 as i64 - bl.b1 as i64;
        }
        (None, delta)
    };
    let s = locate(start);
    let s2 = match s.0 {
        Some(bl) => bl.a0,
        None => (start as i64 + s.1) as usize,
    };
    if end <= start {
        return (s2, s2);
    }
    let e = locate(end - 1);
    let e2 = match e.0 {
        Some(bl) => bl.a1,
        None => (end as i64 - 1 + e.1 + 1) as usize,
    };
    (s2, s2.max(e2))
}

/// `@@` hunk range of a unified diff: git prints `start,len`, but a single
/// line range as just the 1-based start, and an empty range as `start,0`.
fn hunk_range(s: usize, len: usize) -> String {
    if len == 1 {
        format!("{}", s + 1)
    } else if len > 0 {
        format!("{},{}", s + 1, len)
    } else {
        format!("{},{}", s, len)
    }
}

/// Builds a unified diff (git style, 3 lines of context) of one file.
pub fn unified_diff(
    old_path: Option<&str>,
    new_path: Option<&str>,
    a: &[String],
    b: &[String],
    context: usize,
) -> String {
    let blocks = diff_lines(a, b);
    if blocks.is_empty() && old_path == new_path {
        return String::new();
    }
    let name = new_path.or(old_path).unwrap_or("");
    let mut out = format!(
        "diff --git a/{old} b/{new}\n",
        old = old_path.unwrap_or(name),
        new = new_path.unwrap_or(name)
    );
    if old_path.is_none() {
        out.push_str("new file mode 100644\n");
    }
    if new_path.is_none() {
        out.push_str("deleted file mode 100644\n");
    }
    out.push_str(&format!(
        "--- {}\n+++ {}\n",
        old_path
            .map(|p| format!("a/{p}"))
            .unwrap_or_else(|| "/dev/null".to_string()),
        new_path
            .map(|p| format!("b/{p}"))
            .unwrap_or_else(|| "/dev/null".to_string())
    ));
    // Group blocks into hunks with context.
    let mut i = 0usize;
    while i < blocks.len() {
        let mut j = i;
        while j + 1 < blocks.len() && blocks[j + 1].a0 - blocks[j].a1 <= context * 2 {
            j += 1;
        }
        let a0 = blocks[i].a0.saturating_sub(context);
        let b0 = blocks[i].b0.saturating_sub(context);
        let a1 = (blocks[j].a1 + context).min(a.len());
        let b1 = (blocks[j].b1 + context).min(b.len());
        let mut lines: Vec<String> = Vec::new();
        let mut ap = a0;
        for bl in &blocks[i..=j] {
            while ap < bl.a0 {
                lines.push(format!(" {}", a[ap]));
                ap += 1;
            }
            for line in &a[bl.a0..bl.a1] {
                lines.push(format!("-{line}"));
            }
            for line in &b[bl.b0..bl.b1] {
                lines.push(format!("+{line}"));
            }
            ap = bl.a1;
        }
        while ap < a1 {
            lines.push(format!(" {}", a[ap]));
            ap += 1;
        }
        out.push_str(&format!(
            "@@ -{a_range} +{b_range} @@\n{body}\n",
            a_range = hunk_range(a0, a1 - a0),
            b_range = hunk_range(b0, b1 - b0),
            body = lines.join("\n")
        ));
        i = j + 1;
    }
    out
}

/// [`unified_diff`] with the git default of 3 context lines.
pub fn unified_diff_default(
    old_path: Option<&str>,
    new_path: Option<&str>,
    a: &[String],
    b: &[String],
) -> String {
    unified_diff(old_path, new_path, a, b, 3)
}

#[cfg(test)]
mod tests {

    #[test]
    fn myers_preserves_ambiguous_match_order_and_edge_diagonals() {
        assert_eq!(
            myers(&l("a,b,a"), &l("b,a,b")),
            vec![
                DiffBlock {
                    a0: 0,
                    a1: 1,
                    b0: 0,
                    b1: 0
                },
                DiffBlock {
                    a0: 3,
                    a1: 3,
                    b0: 2,
                    b1: 3
                }
            ]
        );
    }

    #[test]
    fn large_input_with_sparse_changes() {
        // Full-width snapshots would require over 3 GiB.
        let a = vec![String::from("a"); 200_000];
        let mut b = a.clone();
        b[..1000].fill("b".into());
        assert_eq!(
            myers(&a, &b),
            vec![
                DiffBlock {
                    a0: 0,
                    a1: 0,
                    b0: 0,
                    b1: 1000
                },
                DiffBlock {
                    a0: 199_000,
                    a1: 200_000,
                    b0: 200_000,
                    b1: 200_000
                }
            ]
        );
    }

    use super::*;

    fn l(s: &str) -> Vec<String> {
        if s.is_empty() {
            Vec::new()
        } else {
            s.split(',').map(String::from).collect()
        }
    }

    fn sl(s: &str) -> Vec<String> {
        split_lines(s)
    }

    #[test]
    fn diff_lines_finds_inserted_deleted_and_modified_blocks() {
        let a = l("a,b,c,d,e");
        let b = l("a,B,c,e,f");
        assert_eq!(
            diff_lines(&a, &b),
            vec![
                DiffBlock {
                    a0: 1,
                    a1: 2,
                    b0: 1,
                    b1: 2
                },
                DiffBlock {
                    a0: 3,
                    a1: 4,
                    b0: 3,
                    b1: 3
                },
                DiffBlock {
                    a0: 5,
                    a1: 5,
                    b0: 4,
                    b1: 5
                },
            ]
        );
        assert_eq!(diff_lines(&a, &a), Vec::<DiffBlock>::new());
        assert_eq!(
            diff_lines(&[], &["x".to_string()]),
            vec![DiffBlock {
                a0: 0,
                a1: 0,
                b0: 0,
                b1: 1
            }]
        );
    }

    #[test]
    fn diff_of_many_edits_reproduces_the_target() {
        let a: Vec<String> = (0..300).map(|i| format!("line {}", i % 37)).collect();
        let b: Vec<String> = a
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 7 != 0)
            .map(|(_, l)| l.clone())
            .enumerate()
            .map(|(i, l)| if i % 11 == 0 { format!("{l}!") } else { l })
            .collect();
        let blocks = diff_lines(&a, &b);
        let mut out: Vec<String> = Vec::new();
        let mut pa = 0usize;
        for bl in &blocks {
            out.extend_from_slice(&a[pa..bl.a0]);
            out.extend_from_slice(&b[bl.b0..bl.b1]);
            pa = bl.a1;
        }
        out.extend_from_slice(&a[pa..]);
        assert_eq!(out, b);
    }

    #[test]
    fn map_range_back_follows_insertions_above_the_range() {
        let a = l("x,y,z");
        let b = l("new,new2,x,y,z");
        assert_eq!(map_range_back(&diff_lines(&a, &b), 3, 5), (1, 3));
    }

    #[test]
    fn unified_diff_produces_a_git_style_hunk() {
        let d = unified_diff_default(
            Some("f.txt"),
            Some("f.txt"),
            &sl("a\nb\nc\n"),
            &sl("a\nB\nc\n"),
        );
        assert_eq!(
            d,
            "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
        );
    }

    #[test]
    fn split_lines_handles_all_breaks_and_trailing_newline() {
        assert_eq!(sl("a\nb\n"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(sl("a\r\nb"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(sl("a\rb"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(sl(""), Vec::<String>::new());
        // In contrast to split_text, a trailing newline does NOT add a line.
        assert_eq!(sl("a\n").len(), 1);
    }
    #[test]
    fn maps_inserted_and_deleted_boundaries_and_documents_final_newline() {
        let blocks = diff_lines(&l("a,b,c"), &l("a,x,y,b,c"));
        assert_eq!(map_range_back(&blocks, 1, 3), (1, 1));
        assert_eq!(map_range_back(&blocks, 0, 4), (0, 2));
        let deleted = diff_lines(&l("a,b,c,d"), &l("a,d"));
        assert_eq!(map_range_back(&deleted, 1, 2), (3, 4));
        assert_eq!(map_range_back(&deleted, 1, 1), (3, 3));
        // split_lines intentionally discards terminal line separators.
        assert_eq!(
            unified_diff_default(Some("f"), Some("f"), &sl("a\n"), &sl("a")),
            ""
        );
        assert_eq!(
            unified_diff_default(Some("f"), Some("f"), &sl("a\n"), &sl("b")),
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n"
        );
    }
}
