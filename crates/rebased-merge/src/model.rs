//! Port of `shared/mergeModel.ts` — Wave 5, P4-A.
//!
//! Port of IntelliJ's MergeConflictModel / MergeModelBase / TextMergeChange
//! (platform/diff-impl/.../merge) and MergeRangeUtil.getLineMergeType
//! (platform/util/diff), shared by the host, the merge webview and tests.
//!
//! The `l10n` dependency of the TS original is replaced by the hardcoded
//! English messages of `Translate = english` (exactly the strings the golden
//! tests assert).

use serde::{Deserialize, Serialize};

use crate::intellij_diff::build_changes;
use crate::resolve::try_resolve;

/// IntelliJ's "Ignore" diff setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IgnorePolicy {
    None,
    Trim,
    Whitespace,
}

/// The TS `normalizer(p)` applied to one line.
pub fn normalize(s: &str, policy: IgnorePolicy) -> String {
    match policy {
        IgnorePolicy::None => s.to_string(),
        IgnorePolicy::Trim => s.trim().to_string(),
        IgnorePolicy::Whitespace => s
            .chars()
            .filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n'))
            .collect(),
    }
}

/// MergeConflictType.Type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Inserted,
    Deleted,
    Modified,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreeSide {
    Left,
    Base,
    Right,
}

/// A merge change (TextMergeChange + MergeLineFragment): line ranges
/// `[x0, x1)` in the three revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeChange {
    pub index: usize,
    pub base: (usize, usize),
    pub left: (usize, usize),
    pub right: (usize, usize),
    pub kind: ChangeKind,
    /// MergeConflictType.isChange(LEFT / RIGHT)
    pub left_change: bool,
    pub right_change: bool,
    /// Conflict with the TEXT resolution strategy: "Resolve Automatically"
    /// can merge it.
    pub can_resolve: bool,
}

impl MergeChange {
    fn side_range(&self, side: Side) -> (usize, usize) {
        match side {
            Side::Left => self.left,
            Side::Right => self.right,
        }
    }
}

/// Per change state (TextMergeChange.State): result line range and resolved
/// flags. `start`/`end` are i64 so that user-edit shifts never overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeState {
    pub start: i64,
    pub end: i64,
    pub resolved_left: bool,
    pub resolved_right: bool,
    /// One side of a conflict was applied; applying the other side appends
    /// ("isOnesideAppliedConflict").
    pub oneside: bool,
}

/// A line edit of the result: lines `[start, end)` replaced by `lines`,
/// applied in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineEdit {
    pub start: usize,
    pub end: usize,
    pub lines: Vec<String>,
}

/// `MergeModel.stats()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeStats {
    pub changes: usize,
    pub conflicts: usize,
}

// ---------------------------------------------------------------- text

/// The TS `splitText` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitText {
    pub lines: Vec<String>,
    pub crlf: bool,
}

/// Splits text into lines like an IntelliJ document: a trailing newline gives
/// a last empty line, CR LF separators are normalized (and restored on write
/// with [`join_text`]).
pub fn split_text(text: &str) -> SplitText {
    let crlf = text.contains("\r\n");
    let mut lines: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    // \r\n | \r | \n breaks; '\r'/'\n' never split a UTF-8 sequence.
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
    // Unlike split('\n'), the segment after the last break stays — a trailing
    // newline produces a last empty line.
    lines.push(text[start..].to_string());
    SplitText { lines, crlf }
}

pub fn join_text(lines: &[String], crlf: bool) -> String {
    let text = lines.join("\n");
    if crlf {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

/// DiffUtil.getLinesContent: the lines of a range joined by newlines, without
/// a trailing newline (out-of-range ends clamp like `Array.prototype.slice`).
pub fn lines_content(lines: &[String], range: (usize, usize)) -> String {
    let len = lines.len();
    let a = range.0.min(len);
    let b = range.1.min(len);
    if a >= b {
        String::new()
    } else {
        lines[a..b].join("\n")
    }
}

// ---------------------------------------------------------------- building changes

#[derive(Debug, Clone, Copy)]
struct Unchanged {
    s1: usize,
    e1: usize,
    s2: usize,
    /// Kept for 1:1 parity with the TS `Unchanged` interface; mergeFragments
    /// (like its TS counterpart) only reads `s2`.
    #[allow(dead_code)]
    e2: usize,
}

fn unchanged_ranges(a: &[String], b: &[String]) -> Vec<Unchanged> {
    let mut out: Vec<Unchanged> = Vec::new();
    let mut p1 = 0usize;
    let mut p2 = 0usize;
    for c in build_changes(a, b) {
        if c.line0 > p1 {
            out.push(Unchanged {
                s1: p1,
                e1: c.line0,
                s2: p2,
                e2: c.line1,
            });
        }
        p1 = c.line0 + c.deleted;
        p2 = c.line1 + c.inserted;
    }
    if p1 < a.len() {
        out.push(Unchanged {
            s1: p1,
            e1: a.len(),
            s2: p2,
            e2: b.len(),
        });
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Fragment {
    base: (usize, usize),
    left: (usize, usize),
    right: (usize, usize),
}

impl Fragment {
    fn range(&self, side: ThreeSide) -> (usize, usize) {
        match side {
            ThreeSide::Left => self.left,
            ThreeSide::Base => self.base,
            ThreeSide::Right => self.right,
        }
    }
}

/// ComparisonMergeUtil.buildSimple on lines: base ranges unchanged on both
/// sides split the texts, everything else forms merge fragments (touching
/// changes of the two sides form one fragment).
fn merge_fragments(base: &[String], left: &[String], right: &[String]) -> Vec<Fragment> {
    let u1 = unchanged_ranges(base, left);
    let u2 = unchanged_ranges(base, right);
    let mut out: Vec<Fragment> = Vec::new();
    let mut i_l = 0usize;
    let mut i_b = 0usize;
    let mut i_r = 0usize;
    let add = |out: &mut Vec<Fragment>,
               i_l: &mut usize,
               i_b: &mut usize,
               i_r: &mut usize,
               l: usize,
               b: usize,
               r: usize| {
        if *i_l == l && *i_b == b && *i_r == r {
            return;
        }
        out.push(Fragment {
            base: (*i_b, b),
            left: (*i_l, l),
            right: (*i_r, r),
        });
    };
    let mut a = 0usize;
    let mut c = 0usize;
    while a < u1.len() && c < u2.len() {
        let r1 = u1[a];
        let r2 = u2[c];
        if r1.e1 <= r2.s1 {
            a += 1;
            continue;
        }
        if r2.e1 <= r1.s1 {
            c += 1;
            continue;
        }
        let sb = r1.s1.max(r2.s1);
        let eb = r1.e1.min(r2.e1);
        let sl = r1.s2 + (sb - r1.s1);
        let sr = r2.s2 + (sb - r2.s1);
        add(&mut out, &mut i_l, &mut i_b, &mut i_r, sl, sb, sr);
        i_l = sl + (eb - sb);
        i_b = eb;
        i_r = sr + (eb - sb);
        if r1.e1 <= r2.e1 {
            a += 1;
        } else {
            c += 1;
        }
    }
    add(
        &mut out,
        &mut i_l,
        &mut i_b,
        &mut i_r,
        left.len(),
        base.len(),
        right.len(),
    );
    out
}

#[derive(Debug, Clone, Copy)]
struct TypeResult {
    kind: ChangeKind,
    left_change: bool,
    right_change: bool,
    can_resolve: bool,
}

/// `eq` of mergeType: line-by-line comparison, optionally normalized.
fn eq_lines(
    f: &Fragment,
    texts: &Sides,
    a: ThreeSide,
    b: ThreeSide,
    ignore: Option<IgnorePolicy>,
) -> bool {
    let (a0, a1) = f.range(a);
    let (b0, b1) = f.range(b);
    if a1 - a0 != b1 - b0 {
        return false;
    }
    for i in 0..(a1 - a0) {
        let la = texts.line(a, a0 + i);
        let lb = texts.line(b, b0 + i);
        match ignore {
            None => {
                if la != lb {
                    return false;
                }
            }
            Some(p) => {
                if normalize(la, p) != normalize(lb, p) {
                    return false;
                }
            }
        }
    }
    true
}

/// MergeRangeUtil.getLineMergeType.
fn merge_type(f: &Fragment, texts: &Sides, n: IgnorePolicy) -> TypeResult {
    let result = |kind, left_change, right_change, can_resolve| TypeResult {
        kind,
        left_change,
        right_change,
        can_resolve,
    };
    let left_empty = f.left.0 == f.left.1;
    let base_empty = f.base.0 == f.base.1;
    let right_empty = f.right.0 == f.right.1;
    if base_empty {
        if left_empty {
            return result(ChangeKind::Inserted, false, true, false);
        }
        if right_empty {
            return result(ChangeKind::Inserted, true, false, false);
        }
        return if eq_lines(f, texts, ThreeSide::Left, ThreeSide::Right, Some(n)) {
            result(ChangeKind::Inserted, true, true, false)
        } else {
            result(ChangeKind::Conflict, true, true, false)
        };
    }
    if left_empty && right_empty {
        return result(ChangeKind::Deleted, true, true, false);
    }
    let unchanged_left = eq_lines(f, texts, ThreeSide::Base, ThreeSide::Left, Some(n));
    let unchanged_right = eq_lines(f, texts, ThreeSide::Base, ThreeSide::Right, Some(n));
    if unchanged_left && unchanged_right {
        return result(
            ChangeKind::Modified,
            !eq_lines(f, texts, ThreeSide::Base, ThreeSide::Left, None),
            !eq_lines(f, texts, ThreeSide::Base, ThreeSide::Right, None),
            false,
        );
    }
    if unchanged_left {
        return result(
            if right_empty {
                ChangeKind::Deleted
            } else {
                ChangeKind::Modified
            },
            false,
            true,
            false,
        );
    }
    if unchanged_right {
        return result(
            if left_empty {
                ChangeKind::Deleted
            } else {
                ChangeKind::Modified
            },
            true,
            false,
            false,
        );
    }
    if eq_lines(f, texts, ThreeSide::Left, ThreeSide::Right, Some(n)) {
        return result(ChangeKind::Modified, true, true, false);
    }
    let can_resolve = !left_empty
        && !right_empty
        && try_resolve(
            &lines_content(&texts.left, f.left),
            &lines_content(&texts.base, f.base),
            &lines_content(&texts.right, f.right),
        )
        .is_some();
    result(ChangeKind::Conflict, true, true, can_resolve)
}

/// The three revisions of a merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sides {
    pub base: Vec<String>,
    pub left: Vec<String>,
    pub right: Vec<String>,
}

impl Sides {
    fn line(&self, side: ThreeSide, i: usize) -> &String {
        match side {
            ThreeSide::Left => &self.left[i],
            ThreeSide::Base => &self.base[i],
            ThreeSide::Right => &self.right[i],
        }
    }

    fn side(&self, side: Side) -> &Vec<String> {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }
}

/// Builds the merge changes (ComparisonManager.mergeLines + getLineMergeType).
pub fn build_merge_changes(
    base: &[String],
    left: &[String],
    right: &[String],
    ignore: IgnorePolicy,
) -> Vec<MergeChange> {
    let nb: Vec<String> = base.iter().map(|s| normalize(s, ignore)).collect();
    let nl: Vec<String> = left.iter().map(|s| normalize(s, ignore)).collect();
    let nr: Vec<String> = right.iter().map(|s| normalize(s, ignore)).collect();
    let fragments = merge_fragments(&nb, &nl, &nr);
    let texts = Sides {
        base: base.to_vec(),
        left: left.to_vec(),
        right: right.to_vec(),
    };
    let mut out: Vec<MergeChange> = Vec::new();
    for f in fragments {
        let t = merge_type(&f, &texts, ignore);
        if !t.left_change && !t.right_change {
            continue;
        }
        out.push(MergeChange {
            index: out.len(),
            base: f.base,
            left: f.left,
            right: f.right,
            kind: t.kind,
            left_change: t.left_change,
            right_change: t.right_change,
            can_resolve: t.can_resolve,
        });
    }
    out
}

/// [`build_merge_changes`] with the default ignore policy.
pub fn build_merge_changes_default(
    base: &[String],
    left: &[String],
    right: &[String],
) -> Vec<MergeChange> {
    build_merge_changes(base, left, right, IgnorePolicy::None)
}

pub fn initial_states(changes: &[MergeChange]) -> Vec<ChangeState> {
    changes
        .iter()
        .map(|c| ChangeState {
            start: c.base.0 as i64,
            end: c.base.1 as i64,
            resolved_left: false,
            resolved_right: false,
            oneside: false,
        })
        .collect()
}

pub fn is_resolved(s: &ChangeState) -> bool {
    s.resolved_left && s.resolved_right
}

pub fn is_side_resolved(s: &ChangeState, side: Side) -> bool {
    match side {
        Side::Left => s.resolved_left,
        Side::Right => s.resolved_right,
    }
}

pub fn is_change(c: &MergeChange, side: Side) -> bool {
    match side {
        Side::Left => c.left_change,
        Side::Right => c.right_change,
    }
}

// ---------------------------------------------------------------- DiffUtil.updateRangeOnModification

/// The TS return value of `updateRangeOnModification`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModifiedRange {
    pub start: i64,
    pub end: i64,
    pub damaged: bool,
}

pub fn update_range_on_modification(
    start: i64,
    end: i64,
    change_start: i64,
    change_end: i64,
    shift: i64,
) -> ModifiedRange {
    if end <= change_start {
        return ModifiedRange {
            start,
            end,
            damaged: false,
        };
    }
    if start >= change_end {
        return ModifiedRange {
            start: start + shift,
            end: end + shift,
            damaged: false,
        };
    }
    if start <= change_start && end >= change_end {
        return ModifiedRange {
            start,
            end: end + shift,
            damaged: false,
        };
    }
    let new_change_end = change_end + shift;
    if start >= change_start && end <= change_end {
        return ModifiedRange {
            start: new_change_end,
            end: new_change_end,
            damaged: true,
        };
    }
    if start < change_start {
        return ModifiedRange {
            start,
            end: change_start,
            damaged: true,
        };
    }
    ModifiedRange {
        start: new_change_end,
        end: end + shift,
        damaged: true,
    }
}

// ---------------------------------------------------------------- the model

/// MergeConflictModel over a line array. Operations change `lines` and
/// `states` and record the line edits in `edits`, so that an editor can
/// replay them.
#[derive(Debug, Clone)]
pub struct MergeModel {
    pub changes: Vec<MergeChange>,
    pub sides: Sides,
    pub lines: Vec<String>,
    pub states: Vec<ChangeState>,
    pub edits: Vec<LineEdit>,
    /// Set by merge commands (MergeConflictModel.contentModified).
    pub content_modified: bool,
}

impl MergeModel {
    pub fn create(
        base: &[String],
        left: &[String],
        right: &[String],
        ignore: IgnorePolicy,
    ) -> MergeModel {
        let changes = build_merge_changes(base, left, right, ignore);
        MergeModel {
            states: initial_states(&changes),
            changes,
            sides: Sides {
                base: base.to_vec(),
                left: left.to_vec(),
                right: right.to_vec(),
            },
            lines: base.to_vec(),
            edits: Vec::new(),
            content_modified: false,
        }
    }

    /// [`MergeModel::create`] with the default ignore policy.
    pub fn create_default(base: &[String], left: &[String], right: &[String]) -> MergeModel {
        MergeModel::create(base, left, right, IgnorePolicy::None)
    }

    // ------------------------------------------------ queries

    /// The changes that are not fully resolved.
    pub fn unresolved(&self) -> Vec<&MergeChange> {
        self.changes
            .iter()
            .filter(|c| !is_resolved(&self.states[c.index]))
            .collect()
    }

    pub fn stats(&self) -> MergeStats {
        let mut changes = 0usize;
        let mut conflicts = 0usize;
        for c in self.unresolved() {
            if c.kind == ChangeKind::Conflict {
                conflicts += 1;
            } else {
                changes += 1;
            }
        }
        MergeStats { changes, conflicts }
    }

    pub fn resolved_count(&self) -> usize {
        self.changes.len() - self.unresolved().len()
    }

    /// The result text of the change differs from the base (it was edited).
    pub fn is_change_range_modified(&self, i: usize) -> bool {
        let c = &self.changes[i];
        let s = &self.states[i];
        let state_range = (s.start.max(0) as usize, s.end.max(0) as usize);
        lines_content(&self.sides.base, c.base) != lines_content(&self.lines, state_range)
            || (c.base.1 - c.base.0) as i64 != s.end - s.start
    }

    /// MergeConflictModel.canResolveChangeAutomatically.
    pub fn can_resolve_automatically(&self, i: usize, side: ThreeSide) -> bool {
        let c = &self.changes[i];
        let s = &self.states[i];
        if c.kind == ChangeKind::Conflict {
            return side == ThreeSide::Base
                && c.can_resolve
                && !s.resolved_left
                && !s.resolved_right
                && !self.is_change_range_modified(i);
        }
        let is_change_side = match side {
            ThreeSide::Base => true,
            ThreeSide::Left => is_change(c, Side::Left),
            ThreeSide::Right => is_change(c, Side::Right),
        };
        !is_resolved(s) && is_change_side && !self.is_change_range_modified(i)
    }

    pub fn has_non_conflicted_changes(&self, side: ThreeSide) -> bool {
        self.changes.iter().any(|c| {
            c.kind != ChangeKind::Conflict && self.can_resolve_automatically(c.index, side)
        })
    }

    pub fn has_auto_resolvable_changes(&self) -> bool {
        self.changes
            .iter()
            .any(|c| self.can_resolve_automatically(c.index, ThreeSide::Base))
    }

    // ------------------------------------------------ document edits

    /// Replaces result lines `[start, end)` of change `index` and keeps the
    /// other change ranges in sync (MergeModelBase.replaceChange /
    /// appendChange / moveChangesAfterInsertion).
    fn apply_lines(
        &mut self,
        index: usize,
        start: i64,
        end: i64,
        new_lines: Vec<String>,
        keep_start: i64,
    ) {
        let new_len = new_lines.len() as i64;
        let shift = new_len - (end - start);
        let count = (end - start).max(0) as usize;
        let s0 = start.max(0) as usize;
        self.lines.splice(s0..s0 + count, new_lines.iter().cloned());
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.edits.push(LineEdit {
            start: s0,
            end: s0 + count,
            lines: new_lines,
        });
        for (j, s) in self.states.iter_mut().enumerate() {
            if j == index {
                continue;
            }
            if j < index {
                // Changes before stay before the edit.
                s.start = s.start.min(start);
                s.end = s.end.min(start);
            } else if s.start >= end {
                s.start += shift;
                s.end += shift;
            } else {
                s.start = (s.start + shift).max(start + new_len);
                s.end = (s.end + shift).max(s.start);
            }
        }
        let st = &mut self.states[index];
        st.start = keep_start;
        st.end = end + shift;
    }

    /// MergeModelBase.replaceChange.
    fn replace_content(&mut self, i: usize, new_lines: Vec<String>) {
        let s = self.states[i];
        self.apply_lines(i, s.start, s.end, new_lines, s.start);
    }

    /// MergeModelBase.appendChange.
    fn append_content(&mut self, i: usize, new_lines: Vec<String>) {
        let s = self.states[i];
        self.apply_lines(i, s.end, s.end, new_lines, s.start);
    }

    /// Updates the change ranges after an edit of the result made by the
    /// user (MergeModelBase.DocumentListener): `line1`..`line2` is the
    /// affected line range of the old document, `shift` the change of the
    /// line count.
    pub fn on_user_edit(&mut self, line1: i64, line2: i64, shift: i64) {
        for (i, s) in self.states.iter_mut().enumerate() {
            let r = update_range_on_modification(s.start, s.end, line1, line2, shift);
            s.start = r.start;
            s.end = r.end;
            let kind = self.changes[i].kind;
            if s.start == s.end && kind == ChangeKind::Deleted && !is_resolved(s) {
                // MergeConflictModel.MergeModelImpl.processDocumentChange
                s.resolved_left = true;
                s.resolved_right = true;
            }
        }
    }

    /// Applies a batch of user edits `[(line1, line2, shift)]` made in one
    /// go. Every edit's coordinates must be given against the document
    /// **before** the whole batch; the state updates are applied bottom-up
    /// (in reverse line order) so each edit's coordinates stay valid, exactly
    /// like replaying the edits from the last line to the first.
    ///
    /// The caller still mutates `self.lines` itself; this only keeps the
    /// change ranges in sync.
    pub fn apply_user_edits(&mut self, edits: &[(i64, i64, i64)]) {
        let mut sorted: Vec<(i64, i64, i64)> = edits.to_vec();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.0)); // descending, stable for equal starts
        for &(line1, line2, shift) in &sorted {
            self.on_user_edit(line1, line2, shift);
        }
    }

    // ------------------------------------------------ resolving

    pub fn mark_resolved(&mut self, i: usize) {
        let s = &mut self.states[i];
        s.resolved_left = true;
        s.resolved_right = true;
    }

    fn mark_side_resolved(&mut self, i: usize, side: Side) {
        let s = &mut self.states[i];
        if is_resolved(s) {
            return;
        }
        match side {
            Side::Left => s.resolved_left = true,
            Side::Right => s.resolved_right = true,
        }
    }

    /// MergeConflictModel.ignoreChange.
    pub fn ignore_change(&mut self, i: usize, side: Side, resolve_change: bool) {
        let kind = self.changes[i].kind;
        self.content_modified = true;
        if kind != ChangeKind::Conflict || resolve_change {
            self.mark_resolved(i);
        } else {
            self.mark_side_resolved(i, side);
        }
    }

    /// MergeConflictModel.replaceChange: applies a side; returns false when
    /// nothing was done.
    pub fn replace_change(&mut self, i: usize, side: Side, resolve_change: bool) -> bool {
        let c = self.changes[i].clone();
        let s = self.states[i];
        if is_side_resolved(&s, side) {
            return false;
        }
        self.content_modified = true;
        if !is_change(&c, side) {
            self.mark_resolved(i);
            return false;
        }
        let (r0, r1) = c.side_range(side);
        let content: Vec<String> = self.sides.side(side)[r0..r1].to_vec();
        if c.kind == ChangeKind::Conflict {
            if s.oneside {
                self.append_content(i, content);
            } else {
                self.replace_content(i, content);
            }
            let opposite = match side {
                Side::Left => Side::Right,
                Side::Right => Side::Left,
            };
            let (o0, o1) = c.side_range(opposite);
            if resolve_change || o0 == o1 {
                self.mark_resolved(i);
            } else {
                self.states[i].oneside = true;
                self.mark_side_resolved(i, side);
            }
        } else {
            self.replace_content(i, content);
            self.mark_resolved(i);
        }
        true
    }

    /// MergeConflictModel.resolveChangeAutomatically.
    pub fn resolve_change_automatically(&mut self, i: usize, side: ThreeSide) -> bool {
        if !self.can_resolve_automatically(i, side) {
            return false;
        }
        let c = self.changes[i].clone();
        let s = self.states[i];
        if c.kind == ChangeKind::Conflict {
            let resolved = try_resolve(
                &lines_content(&self.sides.left, c.left),
                &lines_content(
                    &self.lines,
                    (s.start.max(0) as usize, s.end.max(0) as usize),
                ),
                &lines_content(&self.sides.right, c.right),
            );
            let Some(resolved) = resolved else {
                return false;
            };
            self.content_modified = true;
            self.replace_content(i, resolved.split('\n').map(str::to_string).collect());
            self.mark_resolved(i);
            return true;
        }
        let master: Side = match side {
            ThreeSide::Left => Side::Left,
            ThreeSide::Right => Side::Right,
            ThreeSide::Base => {
                if c.left_change {
                    Side::Left
                } else {
                    Side::Right
                }
            }
        };
        self.replace_change(i, master, false)
    }

    /// MergeThreesideViewer.applyNonConflictedChanges.
    pub fn apply_non_conflicted_changes(&mut self, side: ThreeSide) {
        let indexes: Vec<usize> = self
            .changes
            .iter()
            .filter(|c| c.kind != ChangeKind::Conflict)
            .map(|c| c.index)
            .collect();
        for i in indexes {
            self.resolve_change_automatically(i, side);
        }
    }

    /// MergeConflictModel.resolveAllChangesAutomatically /
    /// MergeThreesideViewer.applyResolvableConflictedChanges.
    pub fn resolve_all_changes_automatically(&mut self) -> bool {
        let mut any = false;
        for i in 0..self.changes.len() {
            if self.resolve_change_automatically(i, ThreeSide::Base) {
                any = true;
            }
        }
        any
    }

    /// MergeConflictModel.resetResolvedChange (`force` bypasses the
    /// "only reset when fully resolved" guard).
    pub fn reset_resolved_change(&mut self, i: usize, force: bool) {
        let s = self.states[i];
        if !force && !is_resolved(&s) {
            return;
        }
        let c = self.changes[i].clone();
        let base_content: Vec<String> = self.sides.base[c.base.0..c.base.1].to_vec();
        self.replace_content(i, base_content);
        let st = &mut self.states[i];
        st.resolved_left = false;
        st.resolved_right = false;
        st.oneside = false;
    }

    /// MergeConflictModel.resetAllChanges: back to the base text with every
    /// change unresolved.
    pub fn reset_all_changes(&mut self) {
        self.content_modified = true;
        let end = self.lines.len();
        self.edits.push(LineEdit {
            start: 0,
            end,
            lines: self.sides.base.clone(),
        });
        self.lines = self.sides.base.clone();
        self.states = initial_states(&self.changes);
    }

    /// MergeConflictModel.acceptRevisionForSide ("Accept Left" / "Accept
    /// Right").
    pub fn accept_revision_for_side(&mut self, side: Side) {
        self.reset_all_changes();
        for i in 0..self.changes.len() {
            self.replace_change(i, side, true);
        }
    }

    pub fn mark_all_changes_resolved(&mut self) {
        self.content_modified = true;
        for i in 0..self.changes.len() {
            self.mark_resolved(i);
        }
    }

    pub fn take_edits(&mut self) -> Vec<LineEdit> {
        std::mem::take(&mut self.edits)
    }
}

// ---------------------------------------------------------------- texts (DiffBundle)

/// merge.differences.status.text: "2 changes, 1 conflict" / "No changes, No
/// conflicts".
pub fn status_text(s: &MergeStats) -> String {
    let ch = match s.changes {
        0 => "No changes".to_string(),
        1 => "1 change".to_string(),
        n => format!("{n} changes"),
    };
    let co = match s.conflicts {
        0 => "No conflicts".to_string(),
        1 => "1 conflict".to_string(),
        n => format!("{n} conflicts"),
    };
    format!("{ch}, {co}")
}

/// merge.dialog.apply.partially.resolved.changes.confirmation.message.
pub fn unprocessed_message(s: &MergeStats) -> String {
    let ch = match s.changes {
        0 => String::new(),
        1 => "one change".to_string(),
        n => format!("{n} changes"),
    };
    let co = match s.conflicts {
        0 => String::new(),
        1 => "one conflict".to_string(),
        n => format!("{n} conflicts"),
    };
    let what = if !ch.is_empty() && !co.is_empty() {
        format!("{ch} and {co}")
    } else if !ch.is_empty() {
        ch
    } else {
        co
    };
    if s.changes + s.conflicts == 1 {
        format!("There is {what} left unprocessed.\nSave changes and mark the conflict resolved anyway?")
    } else {
        format!("There are {what} left unprocessed.\nSave changes and mark the conflict resolved anyway?")
    }
}

/// iterative.merge.dialog.apply.partially.resolved.changes.confirmation.message.
pub fn iterative_unprocessed_message(conflicts: usize, changes: usize) -> String {
    let co = match conflicts {
        0 => String::new(),
        1 => "1 unresolved conflict".to_string(),
        n => format!("{n} unresolved conflicts"),
    };
    let ch = match changes {
        0 => String::new(),
        1 => "1 unprocessed change".to_string(),
        n => format!("{n} unprocessed changes"),
    };
    let what = if !co.is_empty() && !ch.is_empty() {
        format!("{co} and {ch}")
    } else if !co.is_empty() {
        co
    } else {
        ch
    };
    let singular = if conflicts == 0 {
        changes <= 1
    } else {
        changes == 0
    };
    if singular {
        format!("{what} still remains. The file will be saved exactly as shown in the Result pane.")
    } else {
        format!("{what} still remain. The file will be saved exactly as shown in the Result pane.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(s: &str) -> Vec<String> {
        if s.is_empty() {
            Vec::new()
        } else {
            s.split(',').map(String::from).collect()
        }
    }

    fn m(base: &str, left: &str, right: &str) -> MergeModel {
        MergeModel::create_default(&l(base), &l(left), &l(right))
    }

    fn kinds(ch: &[MergeChange]) -> Vec<ChangeKind> {
        ch.iter().map(|c| c.kind).collect()
    }

    fn flags(ch: &[MergeChange]) -> Vec<(ChangeKind, bool, bool)> {
        ch.iter()
            .map(|c| (c.kind, c.left_change, c.right_change))
            .collect()
    }

    #[test]
    fn golden_change_kinds_follow_get_line_merge_type() {
        let base = l("a,b,c,d,e,f");
        let left = l("a,B,c,d,e,f,g");
        let right = l("a,b,c,e,f");
        let ch = build_merge_changes_default(&base, &left, &right);
        assert_eq!(
            flags(&ch),
            vec![
                (ChangeKind::Modified, true, false),
                (ChangeKind::Deleted, false, true),
                (ChangeKind::Inserted, true, false),
            ]
        );
        assert_eq!(ch[0].base, (1, 2));
        assert_eq!(ch[2].left, (6, 7));
    }

    #[test]
    fn golden_identical_changes_and_conflicts() {
        assert_eq!(
            flags(&build_merge_changes_default(
                &l("a,b,c"),
                &l("a,X,c"),
                &l("a,X,c")
            )),
            vec![(ChangeKind::Modified, true, true)]
        );
        let conflict = build_merge_changes_default(&l("a,b,c"), &l("a,X,c"), &l("a,Y,c"));
        assert_eq!(conflict[0].kind, ChangeKind::Conflict);
        assert!(!conflict[0].can_resolve);
    }

    #[test]
    fn golden_conflict_in_different_words_resolves_automatically() {
        let mut model = MergeModel::create_default(
            &["const x = 1, y = 2;".to_string()],
            &["const x = 10, y = 2;".to_string()],
            &["const x = 1, y = 20;".to_string()],
        );
        assert_eq!(model.changes[0].kind, ChangeKind::Conflict);
        assert!(model.changes[0].can_resolve);
        assert!(model.resolve_change_automatically(0, ThreeSide::Base));
        assert_eq!(model.lines, vec!["const x = 10, y = 20;".to_string()]);
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 0,
                conflicts: 0
            }
        );
    }

    #[test]
    fn golden_apply_both_sides_replace_then_append() {
        let mut model = m("a,b,c", "a,L,c", "a,R,c");
        assert!(model.replace_change(0, Side::Left, false));
        assert_eq!(model.lines, l("a,L,c"));
        assert!(model.states[0].resolved_left);
        assert!(model.states[0].oneside);
        assert!(model.replace_change(0, Side::Right, false));
        assert_eq!(model.lines, l("a,L,R,c"));
        assert_eq!((model.states[0].start, model.states[0].end), (1, 3));
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 0,
                conflicts: 0
            }
        );
    }

    #[test]
    fn golden_ctrl_click_accepts_one_side_and_resolves() {
        let mut model = m("a,b,c", "a,L,c", "a,R,c");
        model.replace_change(0, Side::Right, true);
        assert_eq!(model.lines, l("a,R,c"));
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 0,
                conflicts: 0
            }
        );
    }

    #[test]
    fn golden_ranges_of_later_changes_move_with_the_edits() {
        let mut model = m("a,b,c,d,e", "a,b1,b2,b3,c,d,e", "a,b,c,d,E");
        assert_eq!(
            kinds(&model.changes),
            vec![ChangeKind::Modified, ChangeKind::Modified]
        );
        model.apply_non_conflicted_changes(ThreeSide::Left);
        assert_eq!(model.lines, l("a,b1,b2,b3,c,d,e"));
        assert_eq!((model.states[1].start, model.states[1].end), (6, 7));
        model.apply_non_conflicted_changes(ThreeSide::Base);
        assert_eq!(model.lines, l("a,b1,b2,b3,c,d,E"));
    }

    #[test]
    fn golden_user_edits_intellij_range_update_rules() {
        assert_eq!(
            update_range_on_modification(5, 8, 1, 2, 2),
            ModifiedRange {
                start: 7,
                end: 10,
                damaged: false
            }
        );
        assert_eq!(
            update_range_on_modification(5, 8, 6, 7, 1),
            ModifiedRange {
                start: 5,
                end: 9,
                damaged: false
            }
        );
        assert_eq!(
            update_range_on_modification(5, 8, 4, 6, -1),
            ModifiedRange {
                start: 5,
                end: 7,
                damaged: true
            }
        );
        let mut model = m("a,b,c,d", "a,b,c,d", "a,x,c");
        // right: b -> x, d deleted
        assert_eq!(
            kinds(&model.changes),
            vec![ChangeKind::Modified, ChangeKind::Deleted]
        );
        // The user deletes line 3 ("d") by hand: the deleted change becomes
        // resolved.
        model.lines.remove(3);
        model.on_user_edit(2, 4, -1);
        assert_eq!(model.states[1].start, model.states[1].end);
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 1,
                conflicts: 0
            }
        );
    }

    #[test]
    fn golden_hand_edited_change_is_no_longer_applied_automatically() {
        let mut model = m("a,b,c", "a,B,c", "a,b,c");
        model.lines[1] = "edited".to_string();
        model.on_user_edit(1, 2, 0);
        assert!(model.is_change_range_modified(0));
        assert!(!model.has_non_conflicted_changes(ThreeSide::Base));
    }

    #[test]
    fn golden_accept_a_side_resets_and_applies_every_change() {
        let mut model = m("a,b,c,d", "a,L,c,d", "a,R,c,D");
        model.replace_change(0, Side::Right, true);
        model.accept_revision_for_side(Side::Left);
        assert_eq!(model.lines, l("a,L,c,d"));
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 0,
                conflicts: 0
            }
        );
    }

    #[test]
    fn golden_document_lines_keep_final_newline_and_crlf() {
        let t = split_text("a\r\nb\r\n");
        assert_eq!(
            t.lines,
            vec!["a".to_string(), "b".to_string(), String::new()]
        );
        assert_eq!(join_text(&t.lines, t.crlf), "a\r\nb\r\n");
        let mut model = MergeModel::create_default(
            &split_text("a\nb\nx\n").lines,
            &split_text("a\nB\nx\n").lines,
            &split_text("a\nb\nx\nc\n").lines,
        );
        model.apply_non_conflicted_changes(ThreeSide::Base);
        assert_eq!(join_text(&model.lines, false), "a\nB\nx\nc\n");
    }

    #[test]
    fn golden_intellij_status_texts() {
        assert_eq!(
            status_text(&MergeStats {
                changes: 2,
                conflicts: 1
            }),
            "2 changes, 1 conflict"
        );
        assert_eq!(
            status_text(&MergeStats {
                changes: 0,
                conflicts: 0
            }),
            "No changes, No conflicts"
        );
        assert_eq!(
            unprocessed_message(&MergeStats { changes: 2, conflicts: 1 }),
            "There are 2 changes and one conflict left unprocessed.\nSave changes and mark the conflict resolved anyway?"
        );
        assert_eq!(
            iterative_unprocessed_message(1, 2),
            "1 unresolved conflict and 2 unprocessed changes still remain. The file will be saved exactly as shown in the Result pane."
        );
        assert_eq!(
            iterative_unprocessed_message(0, 1),
            "1 unprocessed change still remains. The file will be saved exactly as shown in the Result pane."
        );
    }

    // ---------------------------------------------------------------- extra

    #[test]
    fn apply_user_edits_applies_original_coordinates_bottom_up() {
        let mut model = m("a,b,c,d,e", "a,b,C,D,e", "a,b,c,d,e");
        assert_eq!(kinds(&model.changes), vec![ChangeKind::Modified]);
        assert_eq!((model.states[0].start, model.states[0].end), (2, 4));
        // The user deletes 'a' (line 0) and 'c','d','e' (lines 2..5) in one
        // batch; both edits are given in pre-batch coordinates and the result
        // only keeps 'b'. The collapsed change range must end up after 'b'.
        model.lines = l("b");
        model.apply_user_edits(&[(0, 1, -1), (2, 5, -3)]);
        assert_eq!((model.states[0].start, model.states[0].end), (1, 1));
        assert_eq!(model.stats().changes, 1);
    }

    #[test]
    fn reset_resolved_change_restores_base_and_flags() {
        let mut model = m("a,b,c", "a,L,c", "a,R,c");
        // Without force, a oneside conflict is not fully resolved yet.
        model.replace_change(0, Side::Left, false);
        model.reset_resolved_change(0, false);
        assert_eq!(model.lines, l("a,L,c"));
        model.reset_resolved_change(0, true);
        assert_eq!(model.lines, l("a,b,c"));
        assert!(!model.states[0].resolved_left);
        assert!(!model.states[0].resolved_right);
        assert!(!model.states[0].oneside);
        // Fully resolved changes reset without force.
        model.replace_change(0, Side::Right, true);
        model.reset_resolved_change(0, false);
        assert_eq!(model.lines, l("a,b,c"));
        assert_eq!(model.stats().conflicts, 1);
    }

    #[test]
    fn take_edits_drains_the_edit_log() {
        let mut model = m("a,b,c", "a,B,c", "a,b,c");
        model.resolve_change_automatically(0, ThreeSide::Base);
        let edits = model.take_edits();
        assert_eq!(
            edits,
            vec![LineEdit {
                start: 1,
                end: 2,
                lines: vec!["B".to_string()]
            }]
        );
        assert_eq!(model.take_edits(), Vec::<LineEdit>::new());
    }
    #[test]
    fn accepts_right_then_left_and_preserves_eol_contract() {
        let mut model = m("a,b,c", "a,L,c", "a,R,c");
        assert!(model.replace_change(0, Side::Right, false));
        assert_eq!(model.lines, l("a,R,c"));
        assert!(model.states[0].resolved_right && model.states[0].oneside);
        assert!(model.replace_change(0, Side::Left, false));
        assert_eq!(model.lines, l("a,R,L,c"));
        assert_eq!((model.states[0].start, model.states[0].end), (1, 3));
        assert_eq!(
            model.stats(),
            MergeStats {
                changes: 0,
                conflicts: 0
            }
        );
        assert_eq!(
            join_text(&split_text("a\r\nb\r\n").lines, true),
            "a\r\nb\r\n"
        );
        assert_eq!(join_text(&split_text("a\nb").lines, false), "a\nb");
    }
}
