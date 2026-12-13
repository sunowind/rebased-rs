// Unified-hunk alignment of the diff viewer (web/src/diff/diffAlign.ts): absolute line numbers per
// side, removed+added runs paired as `modified` blocks, the collapsed gaps between / after hunks,
// the block indexes used by F7 navigation, and the cached word-level inner range of modified lines.

import { describe, expect, it } from 'vitest';
import type { DiffHunk, DiffLine, DiffLineKind } from '../../types/bindings';
import { alignHunks, hunkSideLines, innerRangeCached, isGap, type Gap, type Item, type SideRow } from '../diffAlign';

const line = (t: DiffLineKind, s: string): DiffLine => ({ t, s });

const hunk = (oldStart: number, oldLines: number, newStart: number, newLines: number, lines: DiffLine[]): DiffHunk => ({
  oldStart,
  oldLines,
  newStart,
  newLines,
  lines,
});

const sideRows = (items: Item[]): SideRow[] => items.filter((i): i is SideRow => !isGap(i));
const gaps = (items: Item[]): Gap[] => items.filter(isGap);

describe('hunkSideLines', () => {
  it('splits a hunk into the old / new sides with absolute line numbers', () => {
    const h = hunk(10, 3, 20, 3, [line(' ', 'ctx'), line('-', 'old'), line('+', 'new'), line(' ', 'tail')]);
    const sides = hunkSideLines(h);
    expect(sides.old).toEqual([
      { n: 10, s: 'ctx' },
      { n: 11, s: 'old' },
      { n: 12, s: 'tail' },
    ]);
    expect(sides.new).toEqual([
      { n: 20, s: 'ctx' },
      { n: 21, s: 'new' },
      { n: 22, s: 'tail' },
    ]);
  });

  it('starts at oldStart + 1 for a pure insertion (no old lines) and newStart + 1 for a pure deletion', () => {
    expect(hunkSideLines(hunk(5, 0, 5, 1, [line('+', 'added')])).old).toEqual([]);
    expect(hunkSideLines(hunk(5, 1, 5, 0, [line('-', 'gone')])).new).toEqual([]);
  });
});

describe('alignHunks', () => {
  it('pairs a removed run with an added run as one modified block', () => {
    const { items, blocks } = alignHunks([hunk(1, 2, 1, 2, [line('-', 'a'), line('+', 'A')])], 2, 2);
    expect(blocks).toBe(1);
    expect(items).toEqual([
      { kind: 'modified', block: 0, left: { n: 1, s: 'a' }, right: { n: 1, s: 'A' } },
      { gap: 1, oldFrom: 2, newFrom: 2 },
    ]);
  });

  it('keeps the longer side and leaves the shorter side without a filler entry', () => {
    const { items } = alignHunks(
      [hunk(1, 3, 1, 2, [line('-', 'a'), line('-', 'b'), line('-', 'c'), line('+', 'x')])],
      3,
      1,
    );
    const rows = sideRows(items);
    expect(rows.map((r) => [r.left?.s, r.right?.s])).toEqual([
      ['a', 'x'],
      ['b', undefined],
      ['c', undefined],
    ]);
    expect(rows.every((r) => r.kind === 'modified')).toBe(true);
  });

  it('numbers a pure insertion as inserted rows with no left side, and a deletion as deleted rows', () => {
    const inserted = alignHunks([hunk(1, 0, 1, 2, [line('+', 'x'), line('+', 'y')])], 0, 2);
    expect(sideRows(inserted.items)).toEqual([
      { kind: 'inserted', block: 0, left: undefined, right: { n: 1, s: 'x' } },
      { kind: 'inserted', block: 0, left: undefined, right: { n: 2, s: 'y' } },
    ]);
    const deleted = alignHunks([hunk(1, 1, 1, 0, [line('-', 'x')])], 1, 0);
    expect(sideRows(deleted.items)).toEqual([{ kind: 'deleted', block: 0, left: { n: 1, s: 'x' }, right: undefined }]);
  });

  it('emits the gaps between hunks and after the last one, measured on both sides', () => {
    const items = alignHunks(
      [hunk(3, 1, 3, 1, [line(' ', 'same')]), hunk(8, 1, 9, 1, [line(' ', 'other')])],
      10,
      11,
    ).items;
    expect(gaps(items)).toEqual([
      { gap: 2, oldFrom: 1, newFrom: 1 },
      { gap: 4, oldFrom: 4, newFrom: 4 },
      { gap: 2, oldFrom: 9, newFrom: 10 },
    ]);
  });

  it('has no rows for an empty diff and no tail gap without hunks', () => {
    expect(alignHunks([], 5, 5)).toEqual({ items: [], blocks: 0 });
  });

  it('counts the change blocks so Previous / Next Difference can stop at the edges', () => {
    const { blocks } = alignHunks(
      [
        hunk(1, 1, 1, 1, [line('-', 'a'), line('+', 'b')]),
        hunk(5, 1, 5, 1, [line('-', 'c'), line('+', 'd')]),
        hunk(9, 0, 9, 1, [line('+', 'e')]),
      ],
      10,
      10,
    );
    expect(blocks).toBe(3);
  });

  it('does not emit an empty gap for a hunk that starts where the previous one ended', () => {
    const items = alignHunks([hunk(1, 1, 1, 1, [line(' ', 'a')]), hunk(2, 1, 2, 1, [line(' ', 'b')])], 2, 2).items;
    // A zero-length gap is never emitted, and the tail is empty too.
    expect(gaps(items)).toEqual([]);
    expect(sideRows(items).map((r) => r.left?.s)).toEqual(['a', 'b']);
  });
});

describe('innerRangeCached', () => {
  it('returns the unchanged prefix / suffix character range of two modified lines', () => {
    // Common prefix "foo " and suffix " bar" => only "old"/"new" is highlighted.
    expect(innerRangeCached('foo old bar', 'foo new bar')).toEqual([4, 7, 4, 7]);
    expect(innerRangeCached('same text', 'same text')).toEqual([9, 9, 9, 9]);
  });

  it('matches whole words, not single characters', () => {
    // Tokens: ["a", " ", "b"] vs ["a", " ", "c"]: prefix "a " and no shared suffix.
    expect(innerRangeCached('a b', 'a c')).toEqual([2, 3, 2, 3]);
  });

  it('caches the result per line pair (same array instance)', () => {
    const first = innerRangeCached('left 1', 'right 1');
    const second = innerRangeCached('left 1', 'right 1');
    expect(second).toBe(first);
    expect(innerRangeCached('left 1', 'right 2')).not.toBe(first);
  });
});
