//! Port of `shared/mergeResolve.ts` — Wave 5, P4-A.
//!
//! Port of IntelliJ's MergeResolveUtil ("Resolve Simple Conflicts" / magic
//! wand) with the parts of ByWordRt, ByCharRt, ChunkOptimizer,
//! ComparisonMergeUtil and TrimUtil it depends on.
//!
//! # Offsets are UTF-16 code units
//!
//! The JS reference operates on UTF-16 strings, and so does this port: every
//! text is converted to `Vec<u16>` up front and all `Range`/`MergeRange`
//! offsets are UTF-16 code unit offsets. `inner_differences_utf16` therefore
//! satisfies docs/CONTRACTS.md §1.4 (CodeMirror 6 consumes UTF-16 offsets)
//! without any conversion at the WASM boundary.

use serde::{Deserialize, Serialize};

use crate::intellij_diff::build_changes;

/// The TS `ComparisonPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComparisonPolicy {
    Default,
    IgnoreWhitespaces,
}

/// The errors the JS reference throws (`IllegalState`, `trueEquality
/// required`), surfaced as values instead of exceptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("IllegalState")]
    IllegalState,
    #[error("trueEquality required")]
    TrueEquality,
}

// ---------------------------------------------------------------- UTF-16 core

fn to_utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Chunk boundaries never split a surrogate pair, so this cannot fail for
/// slices produced by this module.
fn from_utf16(u: &[u16]) -> String {
    String::from_utf16(u).expect("slice of a valid UTF-16 encoding")
}

/// The JS `String.prototype.codePointAt`: returns the code point starting at
/// the given code unit offset and how many units it spans.
fn code_point_at(u: &[u16], offset: usize) -> (u32, usize) {
    let hi = u[offset];
    if (0xD800..0xDC00).contains(&hi) && offset + 1 < u.len() {
        let lo = u[offset + 1];
        if (0xDC00..0xE000).contains(&lo) {
            return (
                0x10000 + (((hi as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00)),
                2,
            );
        }
    }
    (hi as u32, 1)
}

/// `String.prototype.slice` semantics: both ends are clamped into `[0, len]`
/// and a reversed range is empty.
fn slice16(u: &[u16], s: i64, e: i64) -> &[u16] {
    let len = u.len() as i64;
    let s = s.clamp(0, len) as usize;
    let e = e.clamp(0, len) as usize;
    &u[s..e.max(s)]
}

// ---------------------------------------------------------------- structures

/// A pair of equal (unchanged) ranges `[s1, e1)` and `[s2, e2)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub s1: i64,
    pub e1: i64,
    pub s2: i64,
    pub e2: i64,
}

/// Three-way range: 1 = left, 2 = base, 3 = right
/// (`ByWordRt.compare(left, base, right)` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeRange {
    pub s1: i64,
    pub e1: i64,
    pub s2: i64,
    pub e2: i64,
    pub s3: i64,
    pub e3: i64,
}

impl MergeRange {
    fn content_range(&self, i: usize) -> (i64, i64) {
        match i {
            0 => (self.s1, self.e1),
            1 => (self.s2, self.e2),
            _ => (self.s3, self.e3),
        }
    }
}

/// FairDiffIterable: the unchanged ranges of two sequences, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iterable2 {
    pub unchanged: Vec<Range>,
    pub len1: i64,
    pub len2: i64,
}

/// The changed (non-equal) ranges of an [`Iterable2`].
fn changes_of(it: &Iterable2) -> Vec<Range> {
    let mut out: Vec<Range> = Vec::new();
    let mut p1 = 0i64;
    let mut p2 = 0i64;
    for u in &it.unchanged {
        if u.s1 > p1 || u.s2 > p2 {
            out.push(Range {
                s1: p1,
                e1: u.s1,
                s2: p2,
                e2: u.s2,
            });
        }
        p1 = u.e1;
        p2 = u.e2;
    }
    if p1 < it.len1 || p2 < it.len2 {
        out.push(Range {
            s1: p1,
            e1: it.len1,
            s2: p2,
            e2: it.len2,
        });
    }
    out
}

/// DiffIterableUtil.ChangeBuilder: collects equal ranges in order.
#[derive(Debug)]
struct ChangeBuilder {
    ranges: Vec<Range>,
    len1: i64,
    len2: i64,
}

impl ChangeBuilder {
    fn new(len1: i64, len2: i64) -> Self {
        ChangeBuilder {
            ranges: Vec::new(),
            len1,
            len2,
        }
    }

    fn mark_equal(&mut self, s1: i64, s2: i64) {
        self.mark_equal_range(s1, s2, s1 + 1, s2 + 1);
    }

    fn mark_equal_range(&mut self, s1: i64, s2: i64, e1: i64, e2: i64) {
        if s1 == e1 && s2 == e2 {
            return;
        }
        if let Some(last) = self.ranges.last_mut() {
            if last.e1 == s1 && last.e2 == s2 {
                last.e1 = e1;
                last.e2 = e2;
                return;
            }
        }
        self.ranges.push(Range { s1, e1, s2, e2 });
    }

    fn finish(self) -> Iterable2 {
        Iterable2 {
            unchanged: self.ranges,
            len1: self.len1,
            len2: self.len2,
        }
    }
}

/// DiffIterableUtil.diff on arbitrary keys.
fn diff_keys(a: &[String], b: &[String]) -> Iterable2 {
    let mut unchanged: Vec<Range> = Vec::new();
    let mut p1 = 0usize;
    let mut p2 = 0usize;
    for c in build_changes(a, b) {
        if c.line0 > p1 {
            unchanged.push(Range {
                s1: p1 as i64,
                e1: c.line0 as i64,
                s2: p2 as i64,
                e2: c.line1 as i64,
            });
        }
        p1 = c.line0 + c.deleted;
        p2 = c.line1 + c.inserted;
    }
    if p1 < a.len() {
        unchanged.push(Range {
            s1: p1 as i64,
            e1: a.len() as i64,
            s2: p2 as i64,
            e2: b.len() as i64,
        });
    }
    Iterable2 {
        unchanged,
        len1: a.len() as i64,
        len2: b.len() as i64,
    }
}

// ---------------------------------------------------------------- characters (TrimUtil)

fn is_space_enter_or_tab_unit(u: u16) -> bool {
    matches!(u, 0x20 | 0x09 | 0x0A | 0x0D) // ' ', '\t', '\n', '\r'
}

pub fn is_punctuation(code: u32) -> bool {
    if code == 95 {
        return false; // '_'
    }
    (33..=47).contains(&code)
        || (58..=64).contains(&code)
        || (91..=96).contains(&code)
        || (123..=126).contains(&code)
}

fn is_white_space_code_point(c: u32) -> bool {
    c < 128 && is_space_enter_or_tab_unit(c as u16)
}

fn is_alpha(c: u32) -> bool {
    if is_white_space_code_point(c) {
        return false;
    }
    !is_punctuation(c)
}

// ---------------------------------------------------------------- continuous scripts

// \p{Script=Han} (BMP part; the non-BMP extensions B-F are covered by the
// `c > 0xFFFF` branch of `is_continuous_script`).
fn is_han(c: u32) -> bool {
    matches!(c,
        0x2E80..=0x2EFF   // CJK Radicals Supplement
        | 0x2F00..=0x2FDF // Kangxi Radicals
        | 0x2FF0..=0x2FFF // Ideographic Description Characters
        | 0x3005..=0x3007
        | 0x3021..=0x3029 // Hangzhou numerals
        | 0x3038..=0x303B
        | 0x3190..=0x319F // Kanbun
        | 0x31C0..=0x31EF // CJK Strokes
        | 0x3220..=0x3247 // Enclosed CJK Letters
        | 0x3280..=0x32B0 // Enclosed CJK Letters and Months
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF   // CJK Compatibility Ideographs
    )
}

fn is_hiragana(c: u32) -> bool {
    (0x3041..=0x309F).contains(&c)
}

fn is_katakana(c: u32) -> bool {
    matches!(c,
        0x30A0..=0x30FF
        | 0x31F0..=0x31FF
        | 0x32D0..=0x32FE
        | 0x3300..=0x3357
        | 0xFF66..=0xFF9D // halfwidth forms
    )
}

fn is_thai(c: u32) -> bool {
    (0x0E01..=0x0E5B).contains(&c)
}

fn is_javanese(c: u32) -> bool {
    (0xA980..=0xA9DF).contains(&c)
}

/// The BMP part of `\p{Nd}` (decimal digits). Rust's stdlib has no Nd query;
/// `char::is_numeric` (category N) is a superset that also contains the
/// letter numbers (Nl: '〇', Hangzhou numerals, Roman numerals) and other
/// numbers (No: '½', '²'), which the JS reference treats as continuous
/// script characters, so the BMP uses this explicit table instead.
fn is_decimal_number_bmp(c: u32) -> bool {
    matches!(c,
        0x0030..=0x0039
        | 0x0660..=0x0669
        | 0x06F0..=0x06F9
        | 0x07C0..=0x07C9
        | 0x0966..=0x096F
        | 0x09E6..=0x09EF
        | 0x0A66..=0x0A6F
        | 0x0AE6..=0x0AEF
        | 0x0B66..=0x0B6F
        | 0x0BE6..=0x0BEF
        | 0x0C66..=0x0C6F
        | 0x0CE6..=0x0CEF
        | 0x0D66..=0x0D6F
        | 0x0DE6..=0x0DEF
        | 0x0E50..=0x0E59
        | 0x0ED0..=0x0ED9
        | 0x0F20..=0x0F29
        | 0x1040..=0x1049
        | 0x1090..=0x1099
        | 0x17E0..=0x17E9
        | 0x1810..=0x1819
        | 0x1946..=0x194F
        | 0x19D0..=0x19D9
        | 0x1A80..=0x1A89
        | 0x1A90..=0x1A99
        | 0x1B50..=0x1B59
        | 0x1BB0..=0x1BB9
        | 0x1C40..=0x1C49
        | 0x1C50..=0x1C59
        | 0xA620..=0xA629
        | 0xA8D0..=0xA8D9
        | 0xA900..=0xA909
        | 0xA9D0..=0xA9D9
        | 0xA9F0..=0xA9F9
        | 0xAA50..=0xAA59
        | 0xABF0..=0xABF9
        | 0xFF10..=0xFF19
    )
}

/// The JS `isContinuousScript` (TrimUtil): characters of the "continuous"
/// scripts (Han/Hiragana/Katakana/Thai/Javanese, plus every other
/// non-alphabetic non-BMP character) never join Latin words.
///
/// `\p{Nd}` is checked with an explicit BMP table (see
/// [`is_decimal_number_bmp`]); for non-BMP code points `char::is_numeric`
/// (category N) stands in for Nd — only exotic non-BMP Nl/No code points
/// could differ from the JS reference, which real-world text never hits.
fn is_continuous_script(c: u32) -> bool {
    if c < 128 {
        return false;
    }
    let ch = char::from_u32(c);
    if c <= 0xFFFF {
        if is_decimal_number_bmp(c) {
            return false;
        }
    } else if ch.is_some_and(char::is_numeric) {
        return false;
    }
    if c > 0xFFFF {
        return true;
    }
    if is_han(c) || is_hiragana(c) || is_katakana(c) || is_thai(c) || is_javanese(c) {
        return true;
    }
    !ch.is_some_and(char::is_alphabetic)
}

// ---------------------------------------------------------------- inline chunks (ByWordRt.getInlineChunks)

/// A word or single continuous-script character of a text. `start`/`end` are
/// UTF-16 code unit offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineChunk {
    pub newline: bool,
    pub start: usize,
    pub end: usize,
    pub key: String,
}

fn get_inline_chunks_u16(u: &[u16]) -> Vec<InlineChunk> {
    let mut chunks: Vec<InlineChunk> = Vec::new();
    let mut word_start: Option<usize> = None;
    let mut offset = 0usize;
    while offset < u.len() {
        let (ch, count) = code_point_at(u, offset);
        let alpha = is_alpha(ch);
        let word_part = alpha && !is_continuous_script(ch);
        if word_part {
            if word_start.is_none() {
                word_start = Some(offset);
            }
        } else {
            if let Some(ws) = word_start.take() {
                chunks.push(InlineChunk {
                    newline: false,
                    start: ws,
                    end: offset,
                    key: from_utf16(&u[ws..offset]),
                });
            }
            if alpha {
                chunks.push(InlineChunk {
                    newline: false,
                    start: offset,
                    end: offset + count,
                    key: from_utf16(&u[offset..offset + count]),
                });
            } else if ch == 10 {
                chunks.push(InlineChunk {
                    newline: true,
                    start: offset,
                    end: offset + 1,
                    key: "\n".to_string(),
                });
            }
        }
        offset += count;
    }
    if let Some(ws) = word_start {
        chunks.push(InlineChunk {
            newline: false,
            start: ws,
            end: u.len(),
            key: from_utf16(&u[ws..]),
        });
    }
    chunks
}

/// The TS `getInlineChunks`: the words and single continuous-script
/// characters of a text. All offsets are UTF-16 code unit offsets.
pub fn get_inline_chunks(text: &str) -> Vec<InlineChunk> {
    get_inline_chunks_u16(&to_utf16(text))
}

fn chunk_keys(words: &[InlineChunk]) -> Vec<String> {
    words.iter().map(|w| w.key.clone()).collect()
}

// ---------------------------------------------------------------- whitespace / equality

fn is_equal_texts16(a: &[u16], b: &[u16], policy: ComparisonPolicy) -> bool {
    match policy {
        ComparisonPolicy::Default => a == b,
        ComparisonPolicy::IgnoreWhitespaces => a
            .iter()
            .copied()
            .filter(|&u| !is_space_enter_or_tab_unit(u))
            .eq(b
                .iter()
                .copied()
                .filter(|&u| !is_space_enter_or_tab_unit(u))),
    }
}

// ---------------------------------------------------------------- ChunkOptimizer.WordChunkOptimizer

fn get_chunk(words: &[InlineChunk], i: i64) -> Option<&InlineChunk> {
    if i >= 0 && (i as usize) < words.len() {
        Some(&words[i as usize])
    } else {
        None
    }
}

fn expand_forward_list(
    d1: &[InlineChunk],
    d2: &[InlineChunk],
    s1: i64,
    s2: i64,
    e1: i64,
    e2: i64,
) -> i64 {
    let old = s1;
    let mut s1 = s1;
    let mut s2 = s2;
    while s1 < e1
        && s2 < e2
        && s1 < d1.len() as i64
        && s2 < d2.len() as i64
        && d1[s1 as usize].key == d2[s2 as usize].key
    {
        s1 += 1;
        s2 += 1;
    }
    s1 - old
}

fn expand_backward_list(
    d1: &[InlineChunk],
    d2: &[InlineChunk],
    s1: i64,
    s2: i64,
    e1: i64,
    e2: i64,
) -> i64 {
    let old = e1;
    let mut e1 = e1;
    let mut e2 = e2;
    while s1 < e1
        && s2 < e2
        && e1 > 0
        && e2 > 0
        && (e1 - 1) < d1.len() as i64
        && (e2 - 1) < d2.len() as i64
        && d1[(e1 - 1) as usize].key == d2[(e2 - 1) as usize].key
    {
        e1 -= 1;
        e2 -= 1;
    }
    old - e1
}

fn is_separated_with_whitespace(text: &[u16], w1: &InlineChunk, w2: &InlineChunk) -> bool {
    if w1.newline || w2.newline {
        return true;
    }
    let mut i = w1.end as i64;
    while i < w2.start as i64 {
        if text
            .get(i as usize)
            .is_some_and(|&u| is_space_enter_or_tab_unit(u))
        {
            return true;
        }
        i += 1;
    }
    false
}

fn find_sequence_edge_shift(
    text: &[u16],
    words: &[InlineChunk],
    offset: i64,
    count: i64,
    left_to_right: bool,
) -> i64 {
    for i in 0..count {
        let (w1i, w2i) = if left_to_right {
            (offset + i, offset + i + 1)
        } else {
            (offset - i - 1, offset - i)
        };
        if let (Some(w1), Some(w2)) = (get_chunk(words, w1i), get_chunk(words, w2i)) {
            if is_separated_with_whitespace(text, w1, w2) {
                return i + 1;
            }
        }
    }
    -1
}

/// The TS `getShift` closure. An out-of-bounds `words[touch_start - 1]`
/// throws a TypeError in JS (caught by `tryResolve`); we mirror it with
/// [`ResolveError::IllegalState`].
#[allow(clippy::too_many_arguments)]
fn get_shift(
    touch_left: bool,
    equal_forward: i64,
    equal_backward: i64,
    r2: Range,
    text1: &[u16],
    text2: &[u16],
    words1: &[InlineChunk],
    words2: &[InlineChunk],
) -> Result<i64, ResolveError> {
    let (words, text) = if touch_left {
        (words1, text1)
    } else {
        (words2, text2)
    };
    let touch_start = if touch_left { r2.s1 } else { r2.s2 };
    let w1 = get_chunk(words, touch_start - 1).ok_or(ResolveError::IllegalState)?;
    let w2 = get_chunk(words, touch_start).ok_or(ResolveError::IllegalState)?;
    if is_separated_with_whitespace(text, w1, w2) {
        return Ok(0);
    }
    let left = find_sequence_edge_shift(text, words, touch_start, equal_forward, true);
    if left > 0 {
        return Ok(left);
    }
    let right = find_sequence_edge_shift(text, words, touch_start - 1, equal_backward, false);
    if right > 0 {
        return Ok(-right);
    }
    Ok(0)
}

/// The TS `process` closure: recursively merges/shifts the last two ranges.
fn process(
    ranges: &mut Vec<Range>,
    text1: &[u16],
    text2: &[u16],
    words1: &[InlineChunk],
    words2: &[InlineChunk],
) -> Result<(), ResolveError> {
    if ranges.len() < 2 {
        return Ok(());
    }
    let r1 = ranges[ranges.len() - 2];
    let r2 = ranges[ranges.len() - 1];
    if r1.e1 != r2.s1 && r1.e2 != r2.s2 {
        return Ok(());
    }
    let count1 = r1.e1 - r1.s1;
    let count2 = r2.e1 - r2.s1;
    let equal_forward =
        expand_forward_list(words1, words2, r1.e1, r1.e2, r1.e1 + count2, r1.e2 + count2);
    let equal_backward =
        expand_backward_list(words1, words2, r2.s1 - count1, r2.s2 - count1, r2.s1, r2.s2);
    if equal_forward == 0 && equal_backward == 0 {
        return Ok(());
    }
    if equal_forward == count2 {
        let new_r = Range {
            s1: r1.s1,
            e1: r1.e1 + count2,
            s2: r1.s2,
            e2: r1.e2 + count2,
        };
        let n = ranges.len();
        ranges.splice(n - 2..n, [new_r]);
        return process(ranges, text1, text2, words1, words2);
    }
    if equal_backward == count1 {
        let new_r = Range {
            s1: r2.s1 - count1,
            e1: r2.e1,
            s2: r2.s2 - count1,
            e2: r2.e2,
        };
        let n = ranges.len();
        ranges.splice(n - 2..n, [new_r]);
        return process(ranges, text1, text2, words1, words2);
    }
    let touch_left = r1.e1 == r2.s1;
    let shift = get_shift(
        touch_left,
        equal_forward,
        equal_backward,
        r2,
        text1,
        text2,
        words1,
        words2,
    )?;
    if shift != 0 {
        let ra = Range {
            s1: r1.s1,
            e1: r1.e1 + shift,
            s2: r1.s2,
            e2: r1.e2 + shift,
        };
        let rb = Range {
            s1: r2.s1 + shift,
            e1: r2.e1,
            s2: r2.s2 + shift,
            e2: r2.e2,
        };
        let n = ranges.len();
        ranges.splice(n - 2..n, [ra, rb]);
    }
    Ok(())
}

fn optimize_word_chunks(
    text1: &[u16],
    text2: &[u16],
    words1: &[InlineChunk],
    words2: &[InlineChunk],
    it: &Iterable2,
) -> Result<Iterable2, ResolveError> {
    let mut ranges: Vec<Range> = Vec::new();
    for r in &it.unchanged {
        ranges.push(*r);
        process(&mut ranges, text1, text2, words1, words2)?;
    }
    let unchanged: Vec<Range> = ranges.into_iter().filter(|r| r.e1 > r.s1).collect();
    Ok(Iterable2 {
        unchanged,
        len1: words1.len() as i64,
        len2: words2.len() as i64,
    })
}

// ---------------------------------------------------------------- punctuation (ByCharRt.comparePunctuation)

fn compare_punctuation(text1: &[u16], text2: &[u16]) -> Iterable2 {
    let mut p1: Vec<usize> = Vec::new();
    let mut p2: Vec<usize> = Vec::new();
    for (i, &u) in text1.iter().enumerate() {
        if is_punctuation(u as u32) {
            p1.push(i);
        }
    }
    for (i, &u) in text2.iter().enumerate() {
        if is_punctuation(u as u32) {
            p2.push(i);
        }
    }
    let keys1: Vec<String> = p1.iter().map(|&i| from_utf16(&text1[i..i + 1])).collect();
    let keys2: Vec<String> = p2.iter().map(|&i| from_utf16(&text2[i..i + 1])).collect();
    let it = diff_keys(&keys1, &keys2);
    let mut b = ChangeBuilder::new(text1.len() as i64, text2.len() as i64);
    for r in &it.unchanged {
        for i in 0..(r.e1 - r.s1) {
            b.mark_equal(
                p1[(r.s1 + i) as usize] as i64,
                p2[(r.s2 + i) as usize] as i64,
            );
        }
    }
    b.finish()
}

/// Compare one sequence with two others as if they were one
/// (`ByWordRt.comparePunctuation2Side`).
fn compare_punctuation2_side(
    text1: &[u16],
    text21: &[u16],
    text22: &[u16],
) -> (Iterable2, Iterable2) {
    let mut combined: Vec<u16> = Vec::with_capacity(text21.len() + text22.len());
    combined.extend_from_slice(text21);
    combined.extend_from_slice(text22);
    let changes = compare_punctuation(text1, &combined);
    let offset = text21.len() as i64;
    let mut r1: Vec<Range> = Vec::new();
    let mut r2: Vec<Range> = Vec::new();
    for ch in &changes.unchanged {
        if ch.e2 <= offset {
            r1.push(*ch);
        } else if ch.s2 >= offset {
            r2.push(Range {
                s1: ch.s1,
                e1: ch.e1,
                s2: ch.s2 - offset,
                e2: ch.e2 - offset,
            });
        } else {
            let len2 = offset - ch.s2;
            r1.push(Range {
                s1: ch.s1,
                e1: ch.s1 + len2,
                s2: ch.s2,
                e2: offset,
            });
            r2.push(Range {
                s1: ch.s1 + len2,
                e1: ch.e1,
                s2: 0,
                e2: ch.e2 - offset,
            });
        }
    }
    (
        Iterable2 {
            unchanged: r1,
            len1: text1.len() as i64,
            len2: text21.len() as i64,
        },
        Iterable2 {
            unchanged: r2,
            len1: text1.len() as i64,
            len2: text22.len() as i64,
        },
    )
}

// ---------------------------------------------------------------- ByWordRt.AdjustmentPunctuationMatcher

fn match_range(
    builder: &mut ChangeBuilder,
    text1: &[u16],
    text2: &[u16],
    s1: i64,
    s2: i64,
    e1: i64,
    e2: i64,
) {
    if s1 == e1 && s2 == e2 {
        return;
    }
    let ch = compare_punctuation(slice16(text1, s1, e1), slice16(text2, s2, e2));
    for r in &ch.unchanged {
        builder.mark_equal_range(s1 + r.s1, s2 + r.s2, s1 + r.e1, s2 + r.e2);
    }
}

#[allow(clippy::too_many_arguments)]
fn match_complex_range_left(
    builder: &mut ChangeBuilder,
    text1: &[u16],
    text2: &[u16],
    s1: i64,
    e1: i64,
    s12: i64,
    e12: i64,
    s22: i64,
    e22: i64,
) {
    let (a, b) = compare_punctuation2_side(
        slice16(text1, s1, e1),
        slice16(text2, s12, e12),
        slice16(text2, s22, e22),
    );
    for r in &a.unchanged {
        builder.mark_equal_range(s1 + r.s1, s12 + r.s2, s1 + r.e1, s12 + r.e2);
    }
    for r in &b.unchanged {
        builder.mark_equal_range(s1 + r.s1, s22 + r.s2, s1 + r.e1, s22 + r.e2);
    }
}

#[allow(clippy::too_many_arguments)]
fn match_complex_range_right(
    builder: &mut ChangeBuilder,
    text1: &[u16],
    text2: &[u16],
    s2: i64,
    e2: i64,
    s11: i64,
    e11: i64,
    s21: i64,
    e21: i64,
) {
    let (a, b) = compare_punctuation2_side(
        slice16(text2, s2, e2),
        slice16(text1, s11, e11),
        slice16(text1, s21, e21),
    );
    for r in &a.unchanged {
        builder.mark_equal_range(s11 + r.s2, s2 + r.s1, s11 + r.e2, s2 + r.e1);
    }
    for r in &b.unchanged {
        builder.mark_equal_range(s21 + r.s2, s2 + r.s1, s21 + r.e2, s2 + r.e1);
    }
}

/// The `lastStart1..lastEnd2` "forward gap" bookkeeping of
/// `matchAdjustmentDelimiters` (-1 = unset).
#[derive(Debug, Clone, Copy)]
struct LastGap {
    s1: i64,
    s2: i64,
    e1: i64,
    e2: i64,
}

impl LastGap {
    fn unset() -> Self {
        LastGap {
            s1: -1,
            s2: -1,
            e1: -1,
            e2: -1,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn match_backward_range(
    builder: &mut ChangeBuilder,
    text1: &[u16],
    text2: &[u16],
    s1: i64,
    s2: i64,
    e1: i64,
    e2: i64,
    last: LastGap,
) -> Result<(), ResolveError> {
    if last.s1 == s1 && last.s2 == s2 {
        match_range(builder, text1, text2, s1, s2, e1, e2);
        return Ok(());
    }
    if last.s1 < s1 && last.s2 < s2 {
        match_range(builder, text1, text2, last.s1, last.s2, last.e1, last.e2);
        match_range(builder, text1, text2, s1, s2, e1, e2);
        return Ok(());
    }
    if last.s1 == s1 && last.e1 == e1 {
        match_complex_range_left(builder, text1, text2, s1, e1, last.s2, last.e2, s2, e2);
    } else if last.s2 == s2 && last.e2 == e2 {
        match_complex_range_right(builder, text1, text2, s2, e2, last.s1, last.e1, s1, e1);
    } else {
        return Err(ResolveError::IllegalState);
    }
    Ok(())
}

/// The TS `matchBackward`: matches the gap before chunk pair `(i1, i2)`.
#[allow(clippy::too_many_arguments)]
fn match_backward_fn(
    builder: &mut ChangeBuilder,
    text1: &[u16],
    text2: &[u16],
    words1: &[InlineChunk],
    words2: &[InlineChunk],
    last: &mut LastGap,
    i1: i64,
    i2: i64,
) -> Result<(), ResolveError> {
    let s1 = if i1 == 0 {
        0
    } else {
        words1[(i1 - 1) as usize].end as i64
    };
    let s2 = if i2 == 0 {
        0
    } else {
        words2[(i2 - 1) as usize].end as i64
    };
    let e1 = if i1 == words1.len() as i64 {
        text1.len() as i64
    } else {
        words1[i1 as usize].start as i64
    };
    let e2 = if i2 == words2.len() as i64 {
        text2.len() as i64
    } else {
        words2[i2 as usize].start as i64
    };
    match_backward_range(builder, text1, text2, s1, s2, e1, e2, *last)?;
    *last = LastGap::unset();
    Ok(())
}

/// The TS `matchForward`: remembers the gap after chunk pair `(i1, i2)`.
fn match_forward_fn(
    last: &mut LastGap,
    words1: &[InlineChunk],
    words2: &[InlineChunk],
    len1: i64,
    len2: i64,
    i1: i64,
    i2: i64,
) {
    last.s1 = if i1 == -1 {
        0
    } else {
        words1[i1 as usize].end as i64
    };
    last.s2 = if i2 == -1 {
        0
    } else {
        words2[i2 as usize].end as i64
    };
    last.e1 = if i1 + 1 == words1.len() as i64 {
        len1
    } else {
        words1[(i1 + 1) as usize].start as i64
    };
    last.e2 = if i2 + 1 == words2.len() as i64 {
        len2
    } else {
        words2[(i2 + 1) as usize].start as i64
    };
}

fn match_adjustment_delimiters(
    text1: &[u16],
    text2: &[u16],
    words1: &[InlineChunk],
    words2: &[InlineChunk],
    changes: &Iterable2,
) -> Result<Iterable2, ResolveError> {
    let len1 = text1.len() as i64;
    let len2 = text2.len() as i64;
    let mut builder = ChangeBuilder::new(len1, len2);
    let mut last = LastGap::unset();

    match_forward_fn(&mut last, words1, words2, len1, len2, -1, -1);
    for ch in &changes.unchanged {
        let mut i = 0i64;
        while i < ch.e1 - ch.s1 {
            let i1 = ch.s1 + i;
            let i2 = ch.s2 + i;
            match_backward_fn(
                &mut builder,
                text1,
                text2,
                words1,
                words2,
                &mut last,
                i1,
                i2,
            )?;
            builder.mark_equal_range(
                words1[i1 as usize].start as i64,
                words2[i2 as usize].start as i64,
                words1[i1 as usize].end as i64,
                words2[i2 as usize].end as i64,
            );
            match_forward_fn(&mut last, words1, words2, len1, len2, i1, i2);
            i += 1;
        }
    }
    match_backward_fn(
        &mut builder,
        text1,
        text2,
        words1,
        words2,
        &mut last,
        words1.len() as i64,
        words2.len() as i64,
    )?;
    Ok(builder.finish())
}

// ---------------------------------------------------------------- whitespace correctors (ByWordRt / TrimUtil)

fn expand_ignored_forward2(t1: &[u16], t2: &[u16], s1: i64, s2: i64, e1: i64, e2: i64) -> i64 {
    let old = s1;
    let mut s1 = s1;
    let mut s2 = s2;
    while s1 < e1
        && s2 < e2
        && t1.get(s1 as usize) == t2.get(s2 as usize)
        && t1
            .get(s1 as usize)
            .is_some_and(|&u| is_space_enter_or_tab_unit(u))
    {
        s1 += 1;
        s2 += 1;
    }
    s1 - old
}

fn expand_ignored_backward2(t1: &[u16], t2: &[u16], s1: i64, s2: i64, e1: i64, e2: i64) -> i64 {
    let old = e1;
    let mut e1 = e1;
    let mut e2 = e2;
    while s1 < e1
        && s2 < e2
        && t1.get((e1 - 1) as usize) == t2.get((e2 - 1) as usize)
        && t1
            .get((e1 - 1) as usize)
            .is_some_and(|&u| is_space_enter_or_tab_unit(u))
    {
        e1 -= 1;
        e2 -= 1;
    }
    old - e1
}

fn trim_start(t: &[u16], s: i64, e: i64) -> i64 {
    let mut s = s;
    while s < e
        && t.get(s as usize)
            .is_some_and(|&u| is_space_enter_or_tab_unit(u))
    {
        s += 1;
    }
    s
}

fn trim_end(t: &[u16], s: i64, e: i64) -> i64 {
    let mut e = e;
    while s < e
        && t.get((e - 1) as usize)
            .is_some_and(|&u| is_space_enter_or_tab_unit(u))
    {
        e -= 1;
    }
    e
}

fn correct2(text1: &[u16], text2: &[u16], it: &Iterable2, policy: ComparisonPolicy) -> Vec<Range> {
    let mut out: Vec<Range> = Vec::new();
    for r in changes_of(it) {
        match policy {
            ComparisonPolicy::Default => {
                let end_cut = expand_ignored_backward2(text1, text2, r.s1, r.s2, r.e1, r.e2);
                let start_cut = expand_ignored_forward2(
                    text1,
                    text2,
                    r.s1,
                    r.s2,
                    r.e1 - end_cut,
                    r.e2 - end_cut,
                );
                let x = Range {
                    s1: r.s1 + start_cut,
                    e1: r.e1 - end_cut,
                    s2: r.s2 + start_cut,
                    e2: r.e2 - end_cut,
                };
                if x.s1 != x.e1 || x.s2 != x.e2 {
                    out.push(x);
                }
            }
            ComparisonPolicy::IgnoreWhitespaces => {
                let f = expand_ignored_forward2(text1, text2, r.s1, r.s2, r.e1, r.e2);
                let mut s1 = r.s1 + f;
                let mut s2 = r.s2 + f;
                let b = expand_ignored_backward2(text1, text2, s1, s2, r.e1, r.e2);
                let mut e1 = r.e1 - b;
                let mut e2 = r.e2 - b;
                s1 = trim_start(text1, s1, e1);
                e1 = trim_end(text1, s1, e1);
                s2 = trim_start(text2, s2, e2);
                e2 = trim_end(text2, s2, e2);
                if (s1 != e1 || s2 != e2)
                    && !is_equal_texts16(
                        slice16(text1, s1, e1),
                        slice16(text2, s2, e2),
                        ComparisonPolicy::IgnoreWhitespaces,
                    )
                {
                    out.push(Range { s1, e1, s2, e2 });
                }
            }
        }
    }
    out
}

fn expand_ignored3(t1: &[u16], t2: &[u16], t3: &[u16], r: &MergeRange, forward: bool) -> i64 {
    if forward {
        let old = r.s1;
        let mut s1 = r.s1;
        let mut s2 = r.s2;
        let mut s3 = r.s3;
        while s1 < r.e1
            && s2 < r.e2
            && s3 < r.e3
            && t1.get(s1 as usize) == t2.get(s2 as usize)
            && t1.get(s1 as usize) == t3.get(s3 as usize)
            && t1
                .get(s1 as usize)
                .is_some_and(|&u| is_space_enter_or_tab_unit(u))
        {
            s1 += 1;
            s2 += 1;
            s3 += 1;
        }
        s1 - old
    } else {
        let old = r.e1;
        let mut e1 = r.e1;
        let mut e2 = r.e2;
        let mut e3 = r.e3;
        while r.s1 < e1
            && r.s2 < e2
            && r.s3 < e3
            && t1.get((e1 - 1) as usize) == t2.get((e2 - 1) as usize)
            && t1.get((e1 - 1) as usize) == t3.get((e3 - 1) as usize)
            && t1
                .get((e1 - 1) as usize)
                .is_some_and(|&u| is_space_enter_or_tab_unit(u))
        {
            e1 -= 1;
            e2 -= 1;
            e3 -= 1;
        }
        old - e1
    }
}

fn is_empty3(r: &MergeRange) -> bool {
    r.s1 == r.e1 && r.s2 == r.e2 && r.s3 == r.e3
}

fn correct3(
    t1: &[u16],
    t2: &[u16],
    t3: &[u16],
    conflicts: &[MergeRange],
    policy: ComparisonPolicy,
) -> Vec<MergeRange> {
    let mut out: Vec<MergeRange> = Vec::new();
    for r in conflicts {
        match policy {
            ComparisonPolicy::Default => {
                let end_cut = expand_ignored3(t1, t2, t3, r, false);
                let reduced = MergeRange {
                    e1: r.e1 - end_cut,
                    e2: r.e2 - end_cut,
                    e3: r.e3 - end_cut,
                    ..*r
                };
                let start_cut = expand_ignored3(t1, t2, t3, &reduced, true);
                let x = MergeRange {
                    s1: r.s1 + start_cut,
                    e1: r.e1 - end_cut,
                    s2: r.s2 + start_cut,
                    e2: r.e2 - end_cut,
                    s3: r.s3 + start_cut,
                    e3: r.e3 - end_cut,
                };
                if !is_empty3(&x) {
                    out.push(x);
                }
            }
            ComparisonPolicy::IgnoreWhitespaces => {
                let f = expand_ignored3(t1, t2, t3, r, true);
                let a = MergeRange {
                    s1: r.s1 + f,
                    s2: r.s2 + f,
                    s3: r.s3 + f,
                    ..*r
                };
                let b = expand_ignored3(t1, t2, t3, &a, false);
                let mut x = MergeRange {
                    e1: a.e1 - b,
                    e2: a.e2 - b,
                    e3: a.e3 - b,
                    ..a
                };
                x.s1 = trim_start(t1, x.s1, x.e1);
                x.e1 = trim_end(t1, x.s1, x.e1);
                x.s2 = trim_start(t2, x.s2, x.e2);
                x.e2 = trim_end(t2, x.s2, x.e2);
                x.s3 = trim_start(t3, x.s3, x.e3);
                x.e3 = trim_end(t3, x.s3, x.e3);
                let s1 = slice16(t1, x.s1, x.e1);
                let s2 = slice16(t2, x.s2, x.e2);
                let s3 = slice16(t3, x.s3, x.e3);
                let equal = is_equal_texts16(s2, s1, ComparisonPolicy::IgnoreWhitespaces)
                    && is_equal_texts16(s2, s3, ComparisonPolicy::IgnoreWhitespaces);
                if !is_empty3(&x) && !equal {
                    out.push(x);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- ComparisonMergeUtil.buildSimple

/// Combines base->left and base->right into merge ranges (left, base, right).
fn build_simple(f1: &Iterable2, f2: &Iterable2) -> Vec<MergeRange> {
    fn process(out: &mut Vec<MergeRange>, s1: i64, s2: i64, s3: i64, e1: i64, e2: i64, e3: i64) {
        if s1 == e1 && s2 == e2 && s3 == e3 {
            return;
        }
        out.push(MergeRange {
            s1,
            e1,
            s2,
            e2,
            s3,
            e3,
        });
    }
    let mut out: Vec<MergeRange> = Vec::new();
    let mut i1 = 0i64;
    let mut i2 = 0i64;
    let mut i3 = 0i64;
    let mut a = 0usize;
    let mut b = 0usize;
    let u1 = &f1.unchanged;
    let u2 = &f2.unchanged;
    while a < u1.len() && b < u2.len() {
        let r1 = u1[a];
        let r2 = u2[b];
        if r1.e1 <= r2.s1 {
            a += 1;
            continue;
        }
        if r2.e1 <= r1.s1 {
            b += 1;
            continue;
        }
        let start_base = r1.s1.max(r2.s1);
        let end_base = r1.e1.min(r2.e1);
        let count = end_base - start_base;
        let start_left = r1.s2 + (start_base - r1.s1);
        let start_right = r2.s2 + (start_base - r2.s1);
        process(&mut out, i1, i2, i3, start_left, start_base, start_right);
        i1 = start_left + count;
        i2 = end_base;
        i3 = start_right + count;
        if r1.e1 <= r2.e1 {
            a += 1;
        } else {
            b += 1;
        }
    }
    process(&mut out, i1, i2, i3, f1.len2, f1.len1, f2.len2);
    out
}

// ---------------------------------------------------------------- ByWordRt.compare

/// Two-way word comparison: changed ranges (1 = text1, 2 = text2).
fn compare_words2_u16(
    text1: &[u16],
    text2: &[u16],
    policy: ComparisonPolicy,
) -> Result<Vec<Range>, ResolveError> {
    let w1 = get_inline_chunks_u16(text1);
    let w2 = get_inline_chunks_u16(text2);
    let mut ch = diff_keys(&chunk_keys(&w1), &chunk_keys(&w2));
    ch = optimize_word_chunks(text1, text2, &w1, &w2, &ch)?;
    let delimiters = match_adjustment_delimiters(text1, text2, &w1, &w2, &ch)?;
    Ok(correct2(text1, text2, &delimiters, policy))
}

/// Two-way word comparison: changed ranges (1 = text1, 2 = text2), UTF-16
/// code unit offsets.
pub fn compare_words2(
    text1: &str,
    text2: &str,
    policy: ComparisonPolicy,
) -> Result<Vec<Range>, ResolveError> {
    compare_words2_u16(&to_utf16(text1), &to_utf16(text2), policy)
}

/// Three-way word comparison of left, base, right: conflicting ranges
/// (1 = left, 2 = base, 3 = right).
fn compare_words3_u16(
    left: &[u16],
    base: &[u16],
    right: &[u16],
    policy: ComparisonPolicy,
) -> Result<Vec<MergeRange>, ResolveError> {
    let wl = get_inline_chunks_u16(left);
    let wb = get_inline_chunks_u16(base);
    let wr = get_inline_chunks_u16(right);
    let mut c1 = diff_keys(&chunk_keys(&wb), &chunk_keys(&wl));
    c1 = optimize_word_chunks(base, left, &wb, &wl, &c1)?;
    let it1 = match_adjustment_delimiters(base, left, &wb, &wl, &c1)?;
    let mut c2 = diff_keys(&chunk_keys(&wb), &chunk_keys(&wr));
    c2 = optimize_word_chunks(base, right, &wb, &wr, &c2)?;
    let it2 = match_adjustment_delimiters(base, right, &wb, &wr, &c2)?;
    let conflicts = build_simple(&it1, &it2);
    Ok(correct3(left, base, right, &conflicts, policy))
}

/// Three-way word comparison of left, base, right: conflicting ranges
/// (1 = left, 2 = base, 3 = right), UTF-16 code unit offsets.
pub fn compare_words3(
    left: &str,
    base: &str,
    right: &str,
    policy: ComparisonPolicy,
) -> Result<Vec<MergeRange>, ResolveError> {
    compare_words3_u16(&to_utf16(left), &to_utf16(base), &to_utf16(right), policy)
}

// ---------------------------------------------------------------- MergeRangeUtil.getWordMergeType

/// The TS `ConflictType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictType {
    pub conflict: bool,
    pub left: bool,
    pub right: bool,
}

/// `texts` is `[left, base, right]`.
fn word_merge_type(
    r: &MergeRange,
    texts: [&[u16]; 3],
    policy: ComparisonPolicy,
) -> Result<ConflictType, ResolveError> {
    let eq = |a: usize, b: usize| -> bool {
        let (sa, ea) = r.content_range(a);
        let (sb, eb) = r.content_range(b);
        is_equal_texts16(slice16(texts[a], sa, ea), slice16(texts[b], sb, eb), policy)
    };
    let is_left_empty = r.s1 == r.e1;
    let is_base_empty = r.s2 == r.e2;
    let is_right_empty = r.s3 == r.e3;
    if is_base_empty {
        if is_left_empty {
            return Ok(ConflictType {
                conflict: false,
                left: false,
                right: true,
            });
        }
        if is_right_empty {
            return Ok(ConflictType {
                conflict: false,
                left: true,
                right: false,
            });
        }
        return Ok(if eq(0, 2) {
            ConflictType {
                conflict: false,
                left: true,
                right: true,
            }
        } else {
            ConflictType {
                conflict: true,
                left: true,
                right: true,
            }
        });
    }
    if is_left_empty && is_right_empty {
        return Ok(ConflictType {
            conflict: false,
            left: true,
            right: true,
        });
    }
    let unchanged_left = eq(1, 0);
    let unchanged_right = eq(1, 2);
    if unchanged_left && unchanged_right {
        return Err(ResolveError::TrueEquality);
    }
    if unchanged_left {
        return Ok(ConflictType {
            conflict: false,
            left: false,
            right: true,
        });
    }
    if unchanged_right {
        return Ok(ConflictType {
            conflict: false,
            left: true,
            right: false,
        });
    }
    if eq(0, 2) {
        return Ok(ConflictType {
            conflict: false,
            left: true,
            right: true,
        });
    }
    Ok(ConflictType {
        conflict: true,
        left: true,
        right: true,
    })
}

// ---------------------------------------------------------------- MergeResolveUtil

/// The TS `simpleResolve`: word-level merge; `Ok(None)` when the conflict
/// cannot be resolved.
fn simple_resolve(
    left: &[u16],
    base: &[u16],
    right: &[u16],
    policy: ComparisonPolicy,
) -> Result<Option<String>, ResolveError> {
    let texts = [left, base, right];
    let changes = compare_words3_u16(left, base, right, policy)?;
    let mut out: Vec<u16> = Vec::new();
    let mut l1 = 0i64;
    let mut l2 = 0i64;
    let mut l3 = 0i64;
    for f in &changes {
        // appendBase(next(f.s1, f.s2, f.s3))
        let r = MergeRange {
            s1: l1,
            e1: f.s1,
            s2: l2,
            e2: f.s2,
            s3: l3,
            e3: f.s3,
        };
        l1 = f.s1;
        l2 = f.s2;
        l3 = f.s3;
        append_base(&mut out, left, base, right, texts, &r)?;
        // conflict = next(f.e1, f.e2, f.e3)
        let conflict = MergeRange {
            s1: l1,
            e1: f.e1,
            s2: l2,
            e2: f.e2,
            s3: l3,
            e3: f.e3,
        };
        l1 = f.e1;
        l2 = f.e2;
        l3 = f.e3;
        let t = word_merge_type(&conflict, texts, policy)?;
        if t.conflict {
            return Ok(None);
        }
        // TS: append(conflict, t.left ? 0 : 2) — side 0 slices left with
        // s1/e1, side 2 slices right with s3/e3.
        let (cs, ce) = if t.left {
            (conflict.s1, conflict.e1)
        } else {
            (conflict.s3, conflict.e3)
        };
        let src = if t.left { left } else { right };
        out.extend_from_slice(slice16(src, cs, ce));
    }
    let r = MergeRange {
        s1: l1,
        e1: left.len() as i64,
        s2: l2,
        e2: base.len() as i64,
        s3: l3,
        e3: right.len() as i64,
    };
    append_base(&mut out, left, base, right, texts, &r)?;
    Ok(Some(from_utf16(&out)))
}

/// The TS `appendBase` closure of `simpleResolve`.
fn append_base(
    out: &mut Vec<u16>,
    left: &[u16],
    base: &[u16],
    right: &[u16],
    texts: [&[u16]; 3],
    r: &MergeRange,
) -> Result<(), ResolveError> {
    if is_empty3(r) {
        return Ok(());
    }
    let b = slice16(base, r.s2, r.e2);
    if b == slice16(left, r.s1, r.e1) && b == slice16(right, r.s3, r.e3) {
        out.extend_from_slice(b);
        return Ok(());
    }
    let t = word_merge_type(r, texts, ComparisonPolicy::Default)?;
    if t.left {
        out.extend_from_slice(slice16(left, r.s1, r.e1));
    } else if t.right {
        out.extend_from_slice(slice16(right, r.s3, r.e3));
    } else {
        out.extend_from_slice(b);
    }
    Ok(())
}

/// The TS `inserted` closure of `greedyResolve`.
fn inserted(fr: &[Range], s: usize, e: usize, text: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for f in &fr[s..e] {
        out.extend_from_slice(slice16(text, f.s2, f.e2));
    }
    out
}

/// The TS `greedyResolve`: merges non-conflicting word-level changes in the
/// order they appear in the base.
fn greedy_resolve(
    left: &[u16],
    base: &[u16],
    right: &[u16],
    policy: ComparisonPolicy,
) -> Result<Option<String>, ResolveError> {
    let f1 = compare_words2_u16(base, left, policy)?;
    let f2 = compare_words2_u16(base, right, policy)?;
    let mut out: Vec<u16> = Vec::new();
    let mut last_base = 0i64;
    let mut i1 = 0usize;
    let mut i2 = 0usize;
    loop {
        let c1 = f1.get(i1).map(|r| r.s1).unwrap_or(-1);
        let c2 = f2.get(i2).map(|r| r.s1).unwrap_or(-1);
        let append_base_to = |out: &mut Vec<u16>, last_base: &mut i64, end: i64| {
            if *last_base == end {
                return;
            }
            out.extend_from_slice(slice16(base, *last_base, end));
            *last_base = end;
        };
        if c1 == -1 && c2 == -1 {
            append_base_to(&mut out, &mut last_base, base.len() as i64);
            break;
        }
        if c1 != -1 && c2 != -1 {
            append_base_to(&mut out, &mut last_base, c1.min(c2));
        } else {
            append_base_to(&mut out, &mut last_base, if c1 != -1 { c1 } else { c2 });
        }
        let mut base_end = last_base;
        let mut e1 = i1;
        let mut e2 = i2;
        loop {
            let n1 = f1.get(e1);
            let n2 = f2.get(e2);
            if let Some(&n1) = n1 {
                if n1.s1 <= base_end {
                    base_end = base_end.max(n1.e1);
                    e1 += 1;
                    continue;
                }
            }
            if let Some(&n2) = n2 {
                if n2.s1 <= base_end {
                    base_end = base_end.max(n2.e1);
                    e2 += 1;
                    continue;
                }
            }
            break;
        }
        let ins1 = inserted(&f1, i1, e1, left);
        let ins2 = inserted(&f2, i2, e2, right);
        i1 = e1;
        i2 = e2;
        last_base = base_end;
        if ins1.is_empty() && ins2.is_empty() {
            continue;
        }
        if ins2.is_empty() {
            out.extend_from_slice(&ins1);
            continue;
        }
        if ins1.is_empty() {
            out.extend_from_slice(&ins2);
            continue;
        }
        if is_equal_texts16(&ins1, &ins2, policy) {
            out.extend_from_slice(if ins1.len() <= ins2.len() {
                &ins1
            } else {
                &ins2
            });
            continue;
        }
        return Ok(None);
    }
    Ok(Some(from_utf16(&out)))
}

/// MergeResolveUtil.tryResolve: word-level merge of a conflict; `None` when
/// it cannot be resolved.
pub fn try_resolve(left: &str, base: &str, right: &str) -> Option<String> {
    let l = to_utf16(left);
    let b = to_utf16(base);
    let r = to_utf16(right);
    match simple_resolve(&l, &b, &r, ComparisonPolicy::Default) {
        Ok(Some(s)) => Some(s),
        // The JS try/catch: a thrown error skips the 'ignoreWhitespaces'
        // attempt entirely (None is Option's default).
        Ok(None) => {
            simple_resolve(&l, &b, &r, ComparisonPolicy::IgnoreWhitespaces).unwrap_or_default()
        }
        Err(_) => None,
    }
}

/// MergeResolveUtil.tryGreedyResolve.
pub fn try_greedy_resolve(left: &str, base: &str, right: &str) -> Option<String> {
    let l = to_utf16(left);
    let b = to_utf16(base);
    let r = to_utf16(right);
    match greedy_resolve(&l, &b, &r, ComparisonPolicy::Default) {
        Ok(Some(s)) => Some(s),
        Ok(None) => {
            greedy_resolve(&l, &b, &r, ComparisonPolicy::IgnoreWhitespaces).unwrap_or_default()
        }
        Err(_) => None,
    }
}

/// Word-level inner differences of a change
/// (MergeInnerDifferences of DiffUtil.compareThreesideInner): character
/// ranges relative to each text. The base gets every fragment, a side only
/// the fragments it changed.
///
/// All offsets are **UTF-16 code unit offsets** (docs/CONTRACTS.md §1.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InnerDifferences {
    pub left: Vec<(usize, usize)>,
    pub base: Vec<(usize, usize)>,
    pub right: Vec<(usize, usize)>,
}

fn pair_at(s: i64, e: i64) -> (usize, usize) {
    (s.max(0) as usize, e.max(0) as usize)
}

pub fn inner_differences_utf16(
    left: &str,
    base: &str,
    right: &str,
    policy: ComparisonPolicy,
) -> InnerDifferences {
    let l = to_utf16(left);
    let b = to_utf16(base);
    let r = to_utf16(right);
    let texts = [&l[..], &b[..], &r[..]];
    let mut out = InnerDifferences::default();
    let fragments = match compare_words3_u16(&l, &b, &r, policy) {
        Ok(f) => f,
        Err(_) => {
            return InnerDifferences {
                left: vec![(0, l.len())],
                base: vec![(0, b.len())],
                right: vec![(0, r.len())],
            };
        }
    };
    for f in &fragments {
        let t = match word_merge_type(f, texts, policy) {
            Ok(t) => t,
            Err(_) => ConflictType {
                conflict: false,
                left: true,
                right: true,
            },
        };
        if f.e2 > f.s2 {
            out.base.push(pair_at(f.s2, f.e2));
        }
        if t.left && f.e1 > f.s1 {
            out.left.push(pair_at(f.s1, f.e1));
        }
        if t.right && f.e3 > f.s3 {
            out.right.push(pair_at(f.s3, f.e3));
        }
    }
    out
}

/// `inner_differences_utf16` with the default comparison policy.
pub fn inner_differences(left: &str, base: &str, right: &str) -> InnerDifferences {
    inner_differences_utf16(left, base, right, ComparisonPolicy::Default)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------------------------------------------------------------- golden: mergeResolve.test.ts

    fn simple(base: &str, left: &str, right: &str, expected: Option<&str>) {
        assert_eq!(
            try_resolve(left, base, right).as_deref(),
            expected,
            "simple: {base:?} {left:?} {right:?}"
        );
    }

    fn greedy(base: &str, left: &str, right: &str, expected: Option<&str>) {
        assert_eq!(
            try_greedy_resolve(left, base, right).as_deref(),
            expected,
            "greedy: {base:?} {left:?} {right:?}"
        );
    }

    fn both(base: &str, left: &str, right: &str, expected: Option<&str>) {
        simple(base, left, right, expected);
        greedy(base, left, right, expected);
    }

    #[test]
    fn golden_simple() {
        both("", "", "", Some(""));
        both("x x x", "x x x", "x x x", Some("x x x"));
        both("x x x", "x Y x", "x x x", Some("x Y x"));
        both("x x", "x x", "x Y x", Some("x Y x"));
        both("x X x", "x x", "x X x", Some("x x"));
    }

    #[test]
    fn golden_same_modification() {
        both("x x x", "x Y x", "x Y x", Some("x Y x"));
        both("x x", "x Y x", "x Y x", Some("x Y x"));
        both("x X x", "x x", "x x", Some("x x"));
    }

    #[test]
    fn golden_non_conflicting_changes() {
        both("x x x", "x Y x x", "x x Z x", Some("x Y x Z x"));
        both("x", "x Y", "Z x", Some("Z x Y"));
        both("x x", "x", "Z x x", Some("Z x"));
    }

    #[test]
    fn golden_failure() {
        both("x x x", "x Y x", "x Z x", None);
        both("x x", "x Y x", "x Z x", None);
    }

    #[test]
    fn golden_non_failure_conflicts_greedy() {
        greedy("x X x", "x x", "x X Y x", Some("x Y x"));
        greedy("x X x", "x x", "x Y X x", Some("x Y x"));
        greedy("x X Y x", "x X x", "x Y x", Some("x x"));
        greedy("x X Y Z x", "x X x", "x Z x", Some("x x"));
        greedy(
            "x A B C D E F G H K x",
            "x C F K x",
            "x A D H x",
            Some("x x"),
        );
    }

    #[test]
    fn golden_confusing_conflicts() {
        greedy("x X x", "x x", "x Z x", Some("xZ x"));
        greedy("x X X x", "x X Y X x", "x x", Some("x Y x"));
        greedy("x X x", "x x", "x Y x", Some("xY x"));
        greedy("x X X x", "x Y x", "x X Y x", Some("x Y x"));
        // IDEA-200696
        both(
            "version: 1.0.0",
            "version: 2.0.0",
            "version: 1.0.4",
            Some("version: 2.0.4"),
        );
    }

    #[test]
    fn golden_regressions() {
        both("i\n", "i", "\ni", Some("i"));
        simple("Y X Y", "Y C\nX\nC Y", "Y \nX\n Y", Some("Y \nC\nX\nC Y"));
        both(
            REGRESSION_BASE,
            REGRESSION_LEFT,
            REGRESSION_RIGHT,
            Some(REGRESSION_EXPECTED),
        );
    }

    // The four template literals of the last `both(...)` of
    // test/mergeResolve.test.ts, byte-exact.
    const REGRESSION_BASE: &str = concat!(
        "
",
        "  public static class ChangeData {
",
        "    @NotNull public final ChangeKind kind;
",
        "    public final int otherPath;
",
        "
",
        "    public ChangeData(@NotNull ChangeKind kind, int otherPath) {
",
        "      this.kind = kind;
",
        "      this.otherPath = otherPath;
",
        "    }
",
        "
",
        "    public boolean isRename() {
",
        "      return kind.equals(ChangeKind.RENAMED_FROM) || kind.equals(ChangeKind.RENAMED_TO);
",
        "    }
",
        "
",
        "    @Override
",
        "    public int hashCode() {
",
        "      return Objects.hash(kind, otherPath);
",
        "    }
",
        "  }
",
        "
",
        "  private enum ChangeKind {
",
        "    MODIFIED((byte)0),
",
        "    RENAMED_FROM((byte)1),
",
        "    RENAMED_TO((byte)2);"
    );
    const REGRESSION_LEFT: &str = concat!(
        "
",
        "  public enum ChangeKind {
",
        "    NOT_CHANGED((byte)-1),
",
        "    MODIFIED((byte)0),
",
        "    ADDED((byte)1),
",
        "    REMOVED((byte)2);"
    );
    const REGRESSION_RIGHT: &str = concat!(
        "
",
        "  public static class ChangeData {
",
        "  @NotNull public final ChangeKind kind;
",
        "  public final int otherPath;
",
        "
",
        "  public ChangeData(@NotNull ChangeKind kind, int otherPath) {
",
        "    this.kind = kind;
",
        "    this.otherPath = otherPath;
",
        "  }
",
        "
",
        "  public boolean isRename() {
",
        "    return kind.equals(ChangeKind.RENAMED_FROM) || kind.equals(ChangeKind.RENAMED_TO);
",
        "  }
",
        "
",
        "  @Override
",
        "  public int hashCode() {
",
        "    return Objects.hash(kind, otherPath);
",
        "  }
",
        "}
",
        "
",
        "private enum ChangeKind {
",
        "  MODIFIED((byte)0),
",
        "  RENAMED_FROM((byte)1),
",
        "  RENAMED_TO((byte)2);"
    );
    const REGRESSION_EXPECTED: &str = concat!(
        "
",
        "  public enum ChangeKind {
",
        "    NOT_CHANGED((byte)-1),
",
        "  MODIFIED((byte)0),
",
        "  ADDED((byte)1),
",
        "  REMOVED((byte)2);"
    );

    // ---------------------------------------------------------------- extra: character classification

    #[test]
    fn punctuation_table_matches_trim_util() {
        // ASCII punctuation ranges, '_' excluded.
        for c in [33u32, 47, 58, 64, 91, 96, 123, 126] {
            assert!(is_punctuation(c), "{c}");
        }
        for c in [32u32, 95, 48, 57, 65, 90, 97, 122, 0, 31, 127, 128, 0x4E00] {
            assert!(!is_punctuation(c), "{c}");
        }
    }

    #[test]
    fn continuous_script_latin_and_ascii_are_word_parts() {
        assert!(!is_continuous_script('a' as u32));
        assert!(!is_continuous_script('Z' as u32));
        assert!(!is_continuous_script('0' as u32));
        assert!(!is_continuous_script(0xE9)); // 'é', alphabetic Latin
    }

    #[test]
    fn continuous_script_han() {
        assert!(is_continuous_script('漢' as u32)); // U+6F22
        assert!(is_continuous_script('々' as u32)); // U+3005
        assert!(is_continuous_script('〇' as u32)); // U+3007
    }

    #[test]
    fn continuous_script_hiragana_and_katakana() {
        assert!(is_continuous_script('あ' as u32)); // U+3042
        assert!(is_continuous_script('ア' as u32)); // U+30A2
    }

    #[test]
    fn continuous_script_thai_javanese_and_non_bmp() {
        assert!(is_continuous_script('ก' as u32)); // U+0E01 Thai
        assert!(is_continuous_script(0xA9B2)); // Javanese HA
        assert!(is_continuous_script(0x1F600)); // emoji is non-BMP non-alphabetic
    }

    // ---------------------------------------------------------------- extra: ByWordRt.getInlineChunks

    #[test]
    fn inline_chunks_split_english_words_and_skip_punctuation() {
        let chunks = get_inline_chunks("foo, bar baz");
        let keys: Vec<&str> = chunks.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, vec!["foo", "bar", "baz"]);
        assert_eq!(
            chunks.iter().map(|c| (c.start, c.end)).collect::<Vec<_>>(),
            vec![(0, 3), (5, 8), (9, 12)]
        );
        assert!(chunks.iter().all(|c| !c.newline));
    }

    #[test]
    fn inline_chunks_split_cjk_into_single_characters() {
        let chunks = get_inline_chunks("漢字abc");
        let keys: Vec<&str> = chunks.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, vec!["漢", "字", "abc"]);
        assert_eq!(
            chunks.iter().map(|c| (c.start, c.end)).collect::<Vec<_>>(),
            vec![(0, 1), (1, 2), (2, 5)]
        );
    }

    #[test]
    fn inline_chunks_flag_newlines() {
        let chunks = get_inline_chunks("a\nb");
        assert_eq!(chunks.len(), 3);
        assert!(chunks[1].newline);
        assert_eq!(chunks[1].key, "\n");
        assert!(!chunks[0].newline);
        assert!(!chunks[2].newline);
    }

    #[test]
    fn inline_chunks_use_utf16_offsets_for_emoji() {
        let chunks = get_inline_chunks("😀x");
        // The emoji occupies two UTF-16 code units; 'x' starts at unit 2,
        // not at byte offset 4.
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].start, chunks[0].end), (0, 2));
        assert_eq!((chunks[1].start, chunks[1].end), (2, 3));
        assert_eq!(chunks[0].key, "😀");
    }

    #[test]
    fn inline_chunks_keep_a_trailing_word() {
        let chunks = get_inline_chunks("  hello");
        assert_eq!(chunks.len(), 1);
        assert_eq!((chunks[0].start, chunks[0].end), (2, 7));
        assert_eq!(chunks[0].key, "hello");
    }

    // ---------------------------------------------------------------- extra: ByWordRt.compareWords2 / ChunkOptimizer

    #[test]
    fn compare_words2_of_identical_texts_is_empty() {
        assert_eq!(
            compare_words2("hello world", "hello world", ComparisonPolicy::Default).unwrap(),
            Vec::<Range>::new()
        );
    }

    #[test]
    fn compare_words2_replaces_the_changed_word() {
        // Delimiters and ChunkOptimizer trim the 'x X x' -> 'x x' change down
        // to the 'X' word; the trailing whitespace correction makes the left
        // range empty at its end (both values verified against the JS
        // reference).
        assert_eq!(
            compare_words2("x X x", "x x", ComparisonPolicy::Default).unwrap(),
            vec![Range {
                s1: 1,
                e1: 3,
                s2: 1,
                e2: 1
            }]
        );
    }

    // ---------------------------------------------------------------- extra: Magic Resolve

    #[test]
    fn try_resolve_conflicting_single_words_fails() {
        assert_eq!(try_resolve("X", "a", "B"), None);
    }

    #[test]
    fn try_resolve_accepts_whitespace_only_changes() {
        // 'default' comparison sees "x  y" != "x y", so the whole text is one
        // changed fragment and the left revision wins.
        assert_eq!(try_resolve("x  y", "x y", "x y"), Some("x  y".to_string()));
    }

    // ---------------------------------------------------------------- extra: inner differences (UTF-16)

    #[test]
    fn inner_differences_of_a_full_word_conflict() {
        let d = inner_differences("aaXbb", "aaYbb", "aaZbb");
        assert_eq!(d.left, vec![(0, 5)]);
        assert_eq!(d.base, vec![(0, 5)]);
        assert_eq!(d.right, vec![(0, 5)]);
    }

    #[test]
    fn inner_differences_of_conflicting_numbers() {
        let d = inner_differences("x = 1;", "x = 2;", "x = 3;");
        assert_eq!(d.left, vec![(4, 5)]);
        assert_eq!(d.base, vec![(4, 5)]);
        assert_eq!(d.right, vec![(4, 5)]);
    }

    #[test]
    fn inner_differences_offsets_are_utf16_code_units() {
        // 'x 😀1;': the digit is the 5th UTF-16 code unit (byte offset would
        // be 8); all three sides are flagged.
        let d = inner_differences("x 😀1;", "x 😀2;", "x 😀3;");
        assert_eq!(d.left, vec![(4, 5)]);
        assert_eq!(d.base, vec![(4, 5)]);
        assert_eq!(d.right, vec![(4, 5)]);
    }

    #[test]
    fn inner_differences_flag_only_the_side_that_changed() {
        // left == base: only base and right get the fragment.
        let d = inner_differences("x = 2;", "x = 2;", "x = 3;");
        assert_eq!(d.left, Vec::<(usize, usize)>::new());
        assert_eq!(d.base, vec![(4, 5)]);
        assert_eq!(d.right, vec![(4, 5)]);
    }

    #[test]
    fn inner_differences_of_a_resolvable_conflict_stay_split_by_policy() {
        // The same text IntelliJ can auto-resolve still reports the two
        // conflicting fragments with the default policy: the base gets both,
        // each side only the one it changed (values verified against the JS
        // reference).
        let d = inner_differences(
            "const x = 10, y = 2;",
            "const x = 1, y = 2;",
            "const x = 1, y = 20;",
        );
        assert_eq!(d.left, vec![(10, 12)]);
        assert_eq!(d.base, vec![(10, 11), (17, 18)]);
        assert_eq!(d.right, vec![(17, 19)]);
    }

    #[test]
    fn resolve_error_is_displayable() {
        assert_eq!(ResolveError::IllegalState.to_string(), "IllegalState");
        assert_eq!(
            ResolveError::TrueEquality.to_string(),
            "trueEquality required"
        );
    }
    #[test]
    fn cjk_and_multiple_emoji_ranges_cover_all_three_sides() {
        let texts = ["量😀 = 🦄;", "量😀 = 🎉;", "量😀 = 🚀;"];
        let d = inner_differences(texts[0], texts[1], texts[2]);
        assert_eq!(d.left, vec![(6, 8)]);
        assert_eq!(d.base, vec![(6, 8)]);
        assert_eq!(d.right, vec![(6, 8)]);
        for (text, expected) in texts.iter().zip(["🦄", "🎉", "🚀"]) {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(String::from_utf16(&utf16[6..8]).unwrap(), expected);
        }
    }
}
