// Alignment of unified diff hunks for the side-by-side / unified diff viewer.
// Migrated from vendor `src/webview/log/diffAlign.ts` (Apache-2.0) and adapted to the
// generated DTOs (`DiffHunk` / `DiffLine`, web/src/types/generated.ts). Phase 1 keeps the
// prefix/suffix token matching of `innerRange`; Phase 4 upgrades it to rebased-merge-wasm
// ByWord highlighting (UTF-16 offsets, see docs/PLAN.md Wave 5).

import type { DiffHunk } from '../types/generated';

export type Kind = 'equal' | 'inserted' | 'deleted' | 'modified';

/** One visual line of the side-by-side viewer. Missing sides are fillers. */
export interface SideRow {
  kind: Kind;
  left?: { n: number; s: string };
  right?: { n: number; s: string };
  /** Index of the change block, for previous / next difference navigation. */
  block?: number;
}

export interface Gap {
  gap: number;
  /** Line numbers of the first hidden line on both sides. */
  oldFrom: number;
  newFrom: number;
}

export type Item = SideRow | Gap;

export const isGap = (i: Item): i is Gap => (i as Gap).gap !== undefined;

/** The lines of one hunk, split into the old / new side with their absolute line numbers. */
export function hunkSideLines(h: DiffHunk): { old: { n: number; s: string }[]; new: { n: number; s: string }[] } {
  let oldLine = h.oldLines === 0 ? h.oldStart + 1 : h.oldStart;
  let newLine = h.newLines === 0 ? h.newStart + 1 : h.newStart;
  const old: { n: number; s: string }[] = [];
  const new_: { n: number; s: string }[] = [];
  for (const l of h.lines) {
    if (l.t === '+') new_.push({ n: newLine++, s: l.s });
    else if (l.t === '-') old.push({ n: oldLine++, s: l.s });
    else {
      old.push({ n: oldLine++, s: l.s });
      new_.push({ n: newLine++, s: l.s });
    }
  }
  return { old, new: new_ };
}

/** Builds aligned rows from unified hunks; runs of removed + added lines are paired as modifications. */
export function alignHunks(hunks: DiffHunk[], oldTotal: number, newTotal: number): { items: Item[]; blocks: number } {
  const items: Item[] = [];
  let oldLine = 1;
  let newLine = 1;
  let blocks = 0;
  for (const h of hunks) {
    const skipped = h.oldStart - oldLine;
    if (skipped > 0) items.push({ gap: skipped, oldFrom: oldLine, newFrom: newLine });
    oldLine = h.oldLines === 0 ? h.oldStart + 1 : h.oldStart;
    newLine = h.newLines === 0 ? h.newStart + 1 : h.newStart;
    let i = 0;
    while (i < h.lines.length) {
      const l = h.lines[i];
      if (l.t === ' ') {
        items.push({ kind: 'equal', left: { n: oldLine++, s: l.s }, right: { n: newLine++, s: l.s } });
        i++;
        continue;
      }
      const removed: string[] = [];
      const added: string[] = [];
      while (i < h.lines.length && h.lines[i].t === '-') removed.push(h.lines[i++].s);
      while (i < h.lines.length && h.lines[i].t === '+') added.push(h.lines[i++].s);
      const kind: Kind = removed.length && added.length ? 'modified' : removed.length ? 'deleted' : 'inserted';
      const block = blocks++;
      for (let k = 0; k < Math.max(removed.length, added.length); k++) {
        items.push({
          kind,
          block,
          left: k < removed.length ? { n: oldLine++, s: removed[k] } : undefined,
          right: k < added.length ? { n: newLine++, s: added[k] } : undefined,
        });
      }
    }
  }
  const tail = Math.max(oldTotal - oldLine + 1, newTotal - newLine + 1);
  if (hunks.length && tail > 0) items.push({ gap: tail, oldFrom: oldLine, newFrom: newLine });
  return { items, blocks };
}

/** Common prefix / suffix of two lines, by word, for the inline highlighting of modified lines. */
export function innerRange(a: string, b: string): [number, number, number, number] {
  const tokens = (s: string) => s.match(/\w+|\s+|[^\w\s]/g) ?? [];
  const ta = tokens(a);
  const tb = tokens(b);
  let p = 0;
  while (p < ta.length && p < tb.length && ta[p] === tb[p]) p++;
  let q = 0;
  while (q < ta.length - p && q < tb.length - p && ta[ta.length - 1 - q] === tb[tb.length - 1 - q]) q++;
  const len = (list: string[], from: number, to: number) => list.slice(from, to).join('').length;
  const aStart = len(ta, 0, p);
  const bStart = len(tb, 0, p);
  return [aStart, a.length - len(ta, ta.length - q, ta.length), bStart, b.length - len(tb, tb.length - q, tb.length)];
}

/** `innerRange` results reused across renders / scroll windows (bounded, cleared when full). */
const INNER_CACHE_LIMIT = 20_000;
const innerCache = new Map<string, [number, number, number, number]>();

export function innerRangeCached(a: string, b: string): [number, number, number, number] {
  const key = `${a}\u0000${b}`;
  const hit = innerCache.get(key);
  if (hit) return hit;
  if (innerCache.size >= INNER_CACHE_LIMIT) innerCache.clear();
  const value = innerRange(a, b);
  innerCache.set(key, value);
  return value;
}
