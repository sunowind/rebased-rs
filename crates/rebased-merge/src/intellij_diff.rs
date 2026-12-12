//! Port of `shared/intellijDiff.ts` (Reindexer + MyersLCS) — Wave 5, P4-A.
//!
//! 1:1 port of IntelliJ's `com.intellij.util.diff.Diff.buildChanges`, so that
//! the tie-breaking of equal-length LCS candidates matches IntelliJ's diff and
//! merge results. Pure standard library, zero IO.

/// Port of the TS `Change` interface: a changed region of two sequences.
/// `line0`/`deleted` refer to the first sequence, `line1`/`inserted` to the
/// second; the ranges are half-open `[start, start + count)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffChange {
    /// Start in the first sequence, count of deleted elements.
    pub line0: usize,
    pub deleted: usize,
    /// Start in the second sequence, count of inserted elements.
    pub line1: usize,
    pub inserted: usize,
}

/// The TS `BitSet`, with the same bounds-checked access semantics: reads and
/// writes outside `[0, size)` are silently ignored (a JS out-of-bounds array
/// index is a no-op / `undefined`).
struct BitSet {
    bits: Vec<u8>,
}

impl BitSet {
    fn new(size: usize) -> Self {
        BitSet {
            bits: vec![0; size.max(1)],
        }
    }

    fn get(&self, i: i64) -> bool {
        i >= 0 && (i as usize) < self.bits.len() && self.bits[i as usize] == 1
    }

    fn set(&mut self, from: i64, to: i64, value: bool) {
        let mut i = from;
        while i < to && i >= 0 && (i as usize) < self.bits.len() {
            self.bits[i as usize] = if value { 1 } else { 0 };
            i += 1;
        }
    }

    fn set_bit(&mut self, i: i64) {
        if i >= 0 && (i as usize) < self.bits.len() {
            self.bits[i as usize] = 1;
        }
    }
}

/// Port of the TS `MyersLCS`. `vf`/`vb` are intentionally reused (never reset)
/// across the recursive `run` calls, exactly like the JS `Int32Array`s: the
/// reference implementation relies on the same stale-value reads.
struct MyersLcs<'a> {
    first: &'a [i32],
    second: &'a [i32],
    changes1: BitSet,
    changes2: BitSet,
    vf: Vec<i32>,
    vb: Vec<i32>,
}

impl<'a> MyersLcs<'a> {
    fn new(first: &'a [i32], second: &'a [i32]) -> Self {
        let mut changes1 = BitSet::new(first.len());
        let mut changes2 = BitSet::new(second.len());
        // The JS constructor marks every element as changed; matches are
        // cleared while the LCS runs.
        changes1.set(0, first.len() as i64, true);
        changes2.set(0, second.len() as i64, true);
        MyersLcs {
            first,
            second,
            changes1,
            changes2,
            vf: vec![0; first.len() + second.len() + 1],
            vb: vec![0; first.len() + second.len() + 1],
        }
    }

    fn execute_with_threshold(&mut self) {
        let n = (self.first.len() + self.second.len()) as i64;
        let threshold = (20000 + 10 * ((n as f64).sqrt().floor() as i64)).max(20000);
        if self.first.is_empty() || self.second.is_empty() {
            return;
        }
        self.run(
            0,
            self.first.len() as i64,
            0,
            self.second.len() as i64,
            threshold.min(n),
        );
    }

    fn run(
        &mut self,
        old_start: i64,
        old_end: i64,
        new_start: i64,
        new_end: i64,
        difference_estimate: i64,
    ) {
        if !(old_start < old_end && new_start < new_end) {
            return;
        }
        let old_length = old_end - old_start;
        let new_length = new_end - new_start;
        let mut xx: i64 = -1;
        let mut kk: i64 = -1;
        let mut td: i64 = -1;
        {
            let MyersLcs {
                first,
                second,
                vf,
                vb,
                ..
            } = self;
            let first: &[i32] = first;
            let second: &[i32] = second;
            let vf: &mut Vec<i32> = vf;
            let vb: &mut Vec<i32> = vb;
            let vfg = |v: &Vec<i32>, k: i64| -> i32 { v[k as usize] };
            vf[(new_length + 1) as usize] = 0;
            vb[(new_length + 1) as usize] = 0;
            let half_d = (difference_estimate + 1) / 2;
            'outer: for d in 0..=half_d {
                let l = new_length + (-d).max(-new_length + ((d ^ new_length) & 1));
                let r = new_length + d.min(old_length - ((d ^ old_length) & 1));
                let mut k = l;
                while k <= r {
                    let x = if k == l || (k != r && vfg(vf, k - 1) < vfg(vf, k + 1)) {
                        vfg(vf, k + 1) as i64
                    } else {
                        vfg(vf, k - 1) as i64 + 1
                    };
                    let y = x - k + new_length;
                    let x = x + Self::forward(
                        first,
                        second,
                        old_start + x,
                        new_start + y,
                        (old_end - old_start - x).min(new_end - new_start - y),
                    );
                    vf[k as usize] = x as i32;
                    k += 2;
                }
                if (old_length - new_length) % 2 != 0 {
                    let mut k = l;
                    while k <= r {
                        if old_length - (d - 1) <= k
                            && k <= old_length + (d - 1)
                            && vfg(vf, k) as i64 + vfg(vb, new_length + old_length - k) as i64
                                >= old_length
                        {
                            xx = vfg(vf, k) as i64;
                            kk = k;
                            td = 2 * d - 1;
                            break 'outer;
                        }
                        k += 2;
                    }
                }
                let mut k = l;
                while k <= r {
                    let x = if k == l || (k != r && vfg(vb, k - 1) < vfg(vb, k + 1)) {
                        vfg(vb, k + 1) as i64
                    } else {
                        vfg(vb, k - 1) as i64 + 1
                    };
                    let y = x - k + new_length;
                    let x = x + Self::backward(
                        first,
                        second,
                        old_end - 1 - x,
                        new_end - 1 - y,
                        (old_end - old_start - x).min(new_end - new_start - y),
                    );
                    vb[k as usize] = x as i32;
                    k += 2;
                }
                if (old_length - new_length) % 2 == 0 {
                    let mut k = l;
                    while k <= r {
                        if old_length - d <= k
                            && k <= old_length + d
                            && vfg(vf, old_length + new_length - k) as i64 + vfg(vb, k) as i64
                                >= old_length
                        {
                            xx = old_length - vfg(vb, k) as i64;
                            kk = old_length + new_length - k;
                            td = 2 * d;
                            break 'outer;
                        }
                        k += 2;
                    }
                }
            }
        }
        if td > 1 {
            let yy = xx - kk + new_length;
            let old_diff = (td + 1) / 2;
            if 0 < xx && 0 < yy {
                self.run(
                    old_start,
                    old_start + xx,
                    new_start,
                    new_start + yy,
                    old_diff,
                );
            }
            if old_start + xx < old_end && new_start + yy < new_end {
                self.run(
                    old_start + xx,
                    old_end,
                    new_start + yy,
                    new_end,
                    td - old_diff,
                );
            }
        } else if td >= 0 {
            let mut x = old_start;
            let mut y = new_start;
            while x < old_end && y < new_end {
                let common = Self::forward(
                    self.first,
                    self.second,
                    x,
                    y,
                    (old_end - x).min(new_end - y),
                );
                if common > 0 {
                    self.changes1.set(x, x + common, false);
                    self.changes2.set(y, y + common, false);
                    x += common;
                    y += common;
                } else if old_end - old_start > new_end - new_start {
                    x += 1;
                } else {
                    y += 1;
                }
            }
        }
        // td < 0: the difference is larger than the estimate; everything stays changed.
    }

    /// The TS `forward`: count of equal elements starting at the given indices.
    fn forward(
        first: &[i32],
        second: &[i32],
        old_index: i64,
        new_index: i64,
        max_length: i64,
    ) -> i64 {
        let max_length = max_length
            .min(first.len() as i64 - old_index)
            .min(second.len() as i64 - new_index);
        let mut x = old_index;
        let mut y = new_index;
        while x - old_index < max_length
            && x >= 0
            && y >= 0
            && (x as usize) < first.len()
            && (y as usize) < second.len()
            && first[x as usize] == second[y as usize]
        {
            x += 1;
            y += 1;
        }
        x - old_index
    }

    /// The TS `backward`: count of equal elements ending at the given indices.
    fn backward(
        first: &[i32],
        second: &[i32],
        old_index: i64,
        new_index: i64,
        max_length: i64,
    ) -> i64 {
        let max_length = max_length.min(old_index.min(new_index) + 1);
        let mut x = old_index;
        let mut y = new_index;
        while old_index - x < max_length
            && x >= 0
            && y >= 0
            && (x as usize) < first.len()
            && (y as usize) < second.len()
            && first[x as usize] == second[y as usize]
        {
            x -= 1;
            y -= 1;
        }
        old_index - x
    }
}

/// The TS `buildCore`: drops elements that cannot be matched, runs the LCS and
/// maps the changes back to the original sequences.
fn build_core(ints1: &[i32], ints2: &[i32]) -> Vec<DiffChange> {
    let set2: std::collections::HashSet<i32> = ints2.iter().copied().collect();
    let mut old1: Vec<usize> = Vec::new();
    let mut disc1: Vec<i32> = Vec::new();
    for (i, &v) in ints1.iter().enumerate() {
        if set2.contains(&v) {
            disc1.push(v);
            old1.push(i);
        }
    }
    let set1: std::collections::HashSet<i32> = disc1.iter().copied().collect();
    let mut old2: Vec<usize> = Vec::new();
    let mut disc2: Vec<i32> = Vec::new();
    for (i, &v) in ints2.iter().enumerate() {
        if set1.contains(&v) {
            disc2.push(v);
            old2.push(i);
        }
    }
    let len1 = ints1.len();
    let len2 = ints2.len();
    if disc1.is_empty() && disc2.is_empty() {
        return vec![DiffChange {
            line0: 0,
            deleted: len1,
            line1: 0,
            inserted: len2,
        }];
    }

    let mut lcs = MyersLcs::new(&disc1, &disc2);
    lcs.execute_with_threshold();
    let (changes1, changes2) = if disc1.len() == len1 && disc2.len() == len2 {
        // SAFETY-free move out of the temporary: rebuild is not needed, the
        // LCS worked on the full sequences already.
        let l = lcs;
        (l.changes1, l.changes2)
    } else {
        let mut changes1 = BitSet::new(len1);
        let mut changes2 = BitSet::new(len2);
        let increment = |idx: &[usize], i: usize, set: &mut BitSet, length: usize| -> usize {
            if i + 1 < idx.len() {
                set.set(idx[i] as i64 + 1, idx[i + 1] as i64, true);
            } else {
                set.set(idx[i] as i64 + 1, length as i64, true);
            }
            i + 1
        };
        let mut x = 0usize;
        let mut y = 0usize;
        while x < disc1.len() || y < disc2.len() {
            if x < disc1.len()
                && y < disc2.len()
                && !lcs.changes1.get(x as i64)
                && !lcs.changes2.get(y as i64)
            {
                x = increment(&old1, x, &mut changes1, len1);
                y = increment(&old2, y, &mut changes2, len2);
            } else if x < disc1.len() && lcs.changes1.get(x as i64) {
                changes1.set_bit(old1[x] as i64);
                x = increment(&old1, x, &mut changes1, len1);
            } else if y < disc2.len() && lcs.changes2.get(y as i64) {
                changes2.set_bit(old2[y] as i64);
                y = increment(&old2, y, &mut changes2, len2);
            } else {
                break;
            }
        }
        if disc1.is_empty() {
            changes1.set(0, len1 as i64, true);
        } else {
            changes1.set(0, old1[0] as i64, true);
        }
        if disc2.is_empty() {
            changes2.set(0, len2 as i64, true);
        } else {
            changes2.set(0, old2[0] as i64, true);
        }
        (changes1, changes2)
    };

    let mut out: Vec<DiffChange> = Vec::new();
    let mut x = 0usize;
    let mut y = 0usize;
    while x < len1 && y < len2 {
        while x < len1 && y < len2 && !changes1.get(x as i64) && !changes2.get(y as i64) {
            x += 1;
            y += 1;
        }
        let sx = x;
        let sy = y;
        while x < len1 && changes1.get(x as i64) {
            x += 1;
        }
        while y < len2 && changes2.get(y as i64) {
            y += 1;
        }
        if x != sx || y != sy {
            out.push(DiffChange {
                line0: sx,
                deleted: x - sx,
                line1: sy,
                inserted: y - sy,
            });
        }
    }
    if x != len1 || y != len2 {
        out.push(DiffChange {
            line0: x,
            deleted: len1 - x,
            line1: y,
            inserted: len2 - y,
        });
    }
    out
}

/// The TS `id` closure of `buildChanges`: a stable per-value id (only equality
/// matters, the exact numbers are irrelevant).
fn id_of<'a, T: Eq + std::hash::Hash>(
    ids: &mut std::collections::HashMap<&'a T, i32>,
    v: &'a T,
) -> i32 {
    if let Some(&n) = ids.get(v) {
        return n;
    }
    let n = ids.len() as i32 + 1;
    ids.insert(v, n);
    n
}

/// Diff.buildChanges on sequences of comparable keys. Returns the changes in
/// order; equal prefix/suffix regions are trimmed before the core diff.
pub fn build_changes<T: Eq + std::hash::Hash>(a: &[T], b: &[T]) -> Vec<DiffChange> {
    let mut start = 0usize;
    let min = a.len().min(b.len());
    while start < min && a[start] == b[start] {
        start += 1;
    }
    let mut end = 0usize;
    while end < min - start && a[a.len() - 1 - end] == b[b.len() - 1 - end] {
        end += 1;
    }
    let l1 = a.len() - start - end;
    let l2 = b.len() - start - end;
    if l1 == 0 || l2 == 0 {
        if l1 == 0 && l2 == 0 {
            return Vec::new();
        }
        return vec![DiffChange {
            line0: start,
            deleted: l1,
            line1: start,
            inserted: l2,
        }];
    }
    let mut ids: std::collections::HashMap<&T, i32> = std::collections::HashMap::new();
    let i1: Vec<i32> = a[start..start + l1]
        .iter()
        .map(|v| id_of(&mut ids, v))
        .collect();
    let i2: Vec<i32> = b[start..start + l2]
        .iter()
        .map(|v| id_of(&mut ids, v))
        .collect();
    build_core(&i1, &i2)
        .into_iter()
        .map(|c| DiffChange {
            line0: c.line0 + start,
            deleted: c.deleted,
            line1: c.line1 + start,
            inserted: c.inserted,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_identical_sequences_have_no_changes() {
        assert!(build_changes::<i32>(&[], &[]).is_empty());
        let a = vec!["x".to_string(), "y".to_string()];
        assert!(build_changes(&a, &a).is_empty());
    }

    #[test]
    fn middle_replacement_is_one_change() {
        let a = ["a", "b", "c"];
        let b = ["a", "X", "c"];
        assert_eq!(
            build_changes(&a, &b),
            vec![DiffChange {
                line0: 1,
                deleted: 1,
                line1: 1,
                inserted: 1
            }]
        );
    }

    #[test]
    fn pure_insertion_and_deletion() {
        let a = ["a", "c"];
        let b = ["a", "b", "c"];
        assert_eq!(
            build_changes(&a, &b),
            vec![DiffChange {
                line0: 1,
                deleted: 0,
                line1: 1,
                inserted: 1
            }]
        );
        assert_eq!(
            build_changes(&b, &a),
            vec![DiffChange {
                line0: 1,
                deleted: 1,
                line1: 1,
                inserted: 0
            }]
        );
    }

    #[test]
    fn reindexer_drops_unmatchable_elements() {
        // 'Z' (index 1) exists only in a, 'Y' (b index 2) only in b: the
        // Reindexer strips both before running the LCS.
        let a = ["a", "Z", "b", "c"];
        let b = ["a", "b", "Y", "c"];
        assert_eq!(
            build_changes(&a, &b),
            vec![
                DiffChange {
                    line0: 1,
                    deleted: 1,
                    line1: 1,
                    inserted: 0
                },
                DiffChange {
                    line0: 3,
                    deleted: 0,
                    line1: 2,
                    inserted: 1
                },
            ]
        );
    }

    #[test]
    fn prefix_suffix_trim_handles_fully_trimmed_middles() {
        // After trimming the common 'a' prefix and 'a' suffix, the middle
        // 'b' is deleted (l2 == 0 branch of buildChanges).
        let a = ["a", "b", "a"];
        let b = ["a", "a"];
        assert_eq!(
            build_changes(&a, &b),
            vec![DiffChange {
                line0: 1,
                deleted: 1,
                line1: 1,
                inserted: 0
            }]
        );
    }

    #[test]
    fn changes_reconstruct_the_second_sequence() {
        let a: Vec<i32> = (0..200).map(|i| i % 13).collect();
        let b: Vec<i32> = (0..180).map(|i| (i * 7 + 3) % 13).collect();
        let changes = build_changes(&a, &b);
        let mut out: Vec<i32> = Vec::new();
        let mut x = 0usize;
        let mut y = 0usize;
        for c in &changes {
            // The unchanged gap before each change has the same length in
            // both sequences.
            assert_eq!(c.line0 - x, c.line1 - y);
            while x < c.line0 {
                out.push(a[x]);
                x += 1;
                y += 1;
            }
            out.extend_from_slice(&b[c.line1..c.line1 + c.inserted]);
            x += c.deleted;
            y += c.inserted;
        }
        while x < a.len() {
            out.push(a[x]);
            x += 1;
            y += 1;
        }
        assert_eq!(y, b.len());
        assert_eq!(out, b);
    }
}
