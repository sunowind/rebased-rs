// Windowed rendering helpers of the diff / blame views (web/src/diff/virtual.ts): cumulative row
// offsets, the visible index window with overscan, uniform blame ranges, scroll targets, the
// monospace column measurement behind the horizontal canvas, and the row heights mirrored by
// diff.css (a mismatch would offset every window).

import { describe, expect, it } from 'vitest';
import { GAP_H, ROW_H, cssVars, rowOffsets, rowTop, uniformRange, visibleRange, widestColumns } from '../virtual';

const uniform = (count: number, h = ROW_H) => rowOffsets(Array.from({ length: count }, () => h));

describe('row geometry constants', () => {
  it('keeps ROW_H / GAP_H in sync with the CSS custom properties of diff.css', () => {
    expect(ROW_H).toBe(18);
    expect(GAP_H).toBe(22);
  });
});

describe('rowOffsets', () => {
  it('accumulates the heights and ends with the total height', () => {
    expect([...rowOffsets([18, 22, 18])]).toEqual([0, 18, 40, 58]);
    expect([...rowOffsets([])]).toEqual([0]);
  });
});

describe('visibleRange', () => {
  it('returns the rows intersecting the viewport plus the overscan on both sides', () => {
    const offsets = uniform(100);
    // 18px rows: rows 0..9 cover the first 180px; 12 overscan rows above (clamped) and below.
    expect(visibleRange(offsets, 0, 180)).toEqual([0, 23]);
    expect(visibleRange(offsets, 180, 180)).toEqual([0, 33]);
  });

  it('clamps the window to the list bounds', () => {
    const offsets = uniform(10);
    expect(visibleRange(offsets, 0, 180)).toEqual([0, 10]);
    expect(visibleRange(offsets, 10_000, 180, 0)).toEqual([9, 10]);
  });

  it('returns an empty range for an empty list and honours a custom overscan', () => {
    expect(visibleRange(rowOffsets([]), 0, 100)).toEqual([0, 0]);
    expect(visibleRange(uniform(100), 180, 180, 0)).toEqual([10, 21]);
  });

  it('accounts for taller gap rows when the window starts on one', () => {
    const offsets = rowOffsets([22, 22, 18]); // two collapsed fragments, then a code row
    expect(visibleRange(offsets, 0, 44, 0)).toEqual([0, 3]);
    expect(visibleRange(offsets, 22, 22, 0)).toEqual([1, 3]);
  });
});

describe('uniformRange', () => {
  it('computes the visible blame rows of a uniform-height list', () => {
    expect(uniformRange(1000, 0, 180, ROW_H, 0)).toEqual([0, 10]);
    expect(uniformRange(1000, 180, 180, ROW_H, 0)).toEqual([10, 20]);
  });

  it('adds the overscan and clamps to the line count', () => {
    expect(uniformRange(5, 0, 180)).toEqual([0, 5]);
    expect(uniformRange(1000, 0, 180)).toEqual([0, 22]);
  });

  it('is empty for a file without lines', () => {
    expect(uniformRange(0, 0, 180)).toEqual([0, 0]);
  });
});

describe('rowTop', () => {
  it('returns the scroll offset of a row and clamps out-of-range indexes', () => {
    const offsets = rowOffsets([18, 22, 18]);
    expect(rowTop(offsets, 0)).toBe(0);
    expect(rowTop(offsets, 1)).toBe(18);
    expect(rowTop(offsets, 2)).toBe(40);
    expect(rowTop(offsets, 99)).toBe(40);
    expect(rowTop(offsets, -3)).toBe(0);
  });
});

describe('widestColumns', () => {
  it('counts characters, advancing tabs to the next multiple of 4', () => {
    expect(widestColumns(['abcd', 'ab\tc'])).toBe(5);
    expect(widestColumns(['\tx'])).toBe(5);
    expect(widestColumns(['a\tb'])).toBe(5);
  });

  it('counts East-Asian wide characters as two columns', () => {
    expect(widestColumns(['变更'])).toBe(4);
    expect(widestColumns(['abc变更'])).toBe(7);
  });

  it('skips missing lines, caps the measurement and stops at the cap', () => {
    expect(widestColumns([undefined, '', 'abc'])).toBe(3);
    expect(widestColumns(['abcdefghij'], 4)).toBe(4);
    expect(widestColumns([], 10)).toBe(0);
  });
});

describe('cssVars', () => {
  it('passes the custom properties through untouched', () => {
    expect(cssVars({ '--diff-ln': '60px' })).toEqual({ '--diff-ln': '60px' });
  });
});
