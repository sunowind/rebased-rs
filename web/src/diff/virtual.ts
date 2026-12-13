// Windowed rendering helpers of the diff / blame views: fixed row heights (mirrored by diff.css),
// cumulative row offsets, the visible index range and a scroll metric hook. The views mount only
// the rows that intersect the viewport plus a small overscan, and two padding spacers stand in for
// the rest so the scrollbar keeps the height of the entire item list.

import type { JSX, RefObject } from 'preact';
import { useEffect, useState } from 'preact/hooks';

/** Height of one code row in px; must match `--diff-row-height` in diff.css. */
export const ROW_H = 18;
/** Height of one collapsed-fragment row in px; must match `--diff-gap-height` in diff.css. */
export const GAP_H = 22;
/** Extra rows rendered above and below the viewport (smooth scrolling without blank rows). */
const OVERSCAN = 12;
/** Height assumed before the first ResizeObserver callback (roughly one screen of rows). */
const FALLBACK_HEIGHT = 600;

/** Cumulative top offsets of the given row heights; the last entry is the total height. */
export function rowOffsets(heights: readonly number[]): Float64Array {
  const out = new Float64Array(heights.length + 1);
  for (let i = 0; i < heights.length; i++) out[i + 1] = out[i] + heights[i];
  return out;
}

/** Index of the row covering `y` (rows are contiguous and top-aligned); clamped to the list. */
function rowAt(offsets: Float64Array, y: number): number {
  const rows = offsets.length - 1;
  let lo = 0;
  let hi = rows - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (offsets[mid] <= y) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

/** `[first, last)` rows intersecting `[top, top + height)`, widened by the overscan. */
export function visibleRange(
  offsets: Float64Array,
  top: number,
  height: number,
  overscan = OVERSCAN,
): [number, number] {
  const rows = offsets.length - 1;
  if (rows <= 0) return [0, 0];
  const first = Math.max(0, rowAt(offsets, Math.max(0, top)) - overscan);
  const last = Math.min(rows, rowAt(offsets, Math.max(0, top) + height) + 1 + overscan);
  return [first, last];
}

/** `[first, last)` rows of a uniform-height list (blame: one row per line) intersecting the viewport. */
export function uniformRange(
  count: number,
  top: number,
  height: number,
  rowHeight = ROW_H,
  overscan = OVERSCAN,
): [number, number] {
  const y = Math.max(0, top);
  return [
    Math.max(0, Math.floor(y / rowHeight) - overscan),
    Math.min(count, Math.ceil((y + height) / rowHeight) + overscan),
  ];
}

/** Vertical position of a row, for scrolling to it (`Next / Previous Difference`). */
export function rowTop(offsets: Float64Array, index: number): number {
  const rows = offsets.length - 1;
  return offsets[Math.max(0, Math.min(rows - 1, index))] ?? 0;
}

/** Scroll offset / client height of the scroll container. Browsers already coalesce scroll
 * events to one per frame, so the state is updated directly — without a rAF dependency, because
 * background / hidden webviews may throttle animation frames while the rows must keep up. */
export function useScrollMetrics<T extends HTMLElement>(ref: RefObject<T>): { scrollTop: number; height: number } {
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setHeight(el.clientHeight);
    const onScroll = () => setScrollTop((prev) => (prev === el.scrollTop ? prev : el.scrollTop));
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    measure();
    el.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      ro.disconnect();
      el.removeEventListener('scroll', onScroll);
    };
  }, [ref]);
  return { scrollTop, height: height || FALLBACK_HEIGHT };
}

/** Inline CSS custom properties (preact's CSSProperties type has no index signature). */
export function cssVars(vars: Record<string, string>): JSX.CSSProperties {
  return vars as unknown as JSX.CSSProperties;
}

/**
 * Display width of a line in monospace columns: tabs advance to the next multiple of 4 and
 * East-Asian wide characters take two columns. Used to size the horizontally scrolled canvas.
 */
function displayColumns(s: string): number {
  let w = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c === 9) w += 4 - (w % 4);
    else if (c < 0x20) w += 1;
    else if (c >= 0xd800 && c <= 0xdbff)
      w += 2; // surrogate pair: emoji / CJK ext.
    else if (
      c >= 0x1100 &&
      (c <= 0x115f ||
        (c >= 0x2e80 && c <= 0xa4cf) ||
        (c >= 0xac00 && c <= 0xd7a3) ||
        (c >= 0xf900 && c <= 0xfaff) ||
        (c >= 0xfe30 && c <= 0xfe6f) ||
        (c >= 0xff00 && c <= 0xff60) ||
        (c >= 0xffe0 && c <= 0xffe6))
    )
      w += 2;
    else w += 1;
  }
  return w;
}

/** Widest line of a diff row list / file content, capped so a minified bundle cannot blow up. */
const MAX_CANVAS_COLUMNS = 2000;

export function widestColumns(lines: Iterable<string | undefined>, limit = MAX_CANVAS_COLUMNS): number {
  let widest = 0;
  for (const s of lines) {
    if (!s) continue;
    const w = displayColumns(s.length > limit ? s.slice(0, limit) : s);
    if (w > widest) widest = w;
    if (widest >= limit) return limit;
  }
  return widest;
}
