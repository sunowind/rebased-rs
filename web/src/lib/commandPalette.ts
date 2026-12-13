// Global command palette engine (M3.1): prefix parsing, fuzzy matching with highlight ranges, the
// mode / MRU aware ranking used by <CommandPalette/>, and the small MRU store.
//
// The palette is deliberately transport-free: every item carries its own `run()` closure, so the
// shell registers the same handlers its toolbar / menus / shortcuts already use. That keeps the
// palette a pure UI layer over the existing RPC surface (no new host endpoints).

export type PaletteCategory = 'Action' | 'Git' | 'View' | 'Repo' | 'Branch' | 'Settings';

/** Target list of a query prefix: `>` actions, `@` branches, `#` repositories, plain text = all. */
export type PaletteMode = 'all' | 'action' | 'branch' | 'repo';

export interface PaletteItem {
  /** Stable id across sessions (the MRU store keeps it). */
  id: string;
  category: PaletteCategory;
  /** Localized display title. */
  title: string;
  /** English title, matched too, so an English query finds a localized UI. */
  enTitle?: string;
  /** Muted second line: repository path, upstream, current tag, … */
  subtitle?: string;
  /** Extra aliases (`wt`, `pull`, `amend`, `theme`, …). */
  keywords?: string[];
  /** Raw shortcut string, rendered by formatShortcut(). */
  shortcut?: string;
  /** Small right-aligned tag: 'Current', 'Remote', 'Open'. */
  badge?: string;
  run: () => void | Promise<void>;
}

export interface PaletteMatch {
  item: PaletteItem;
  score: number;
  /** Inclusive-exclusive ranges of `item.title` that matched; empty when the title did not match. */
  titleRanges: [number, number][];
}

export interface FuzzyMatch {
  score: number;
  ranges: [number, number][];
}

/** Characters a word may start after; starting there scores a bonus (`wt` finds "Open Worktrees"). */
const WORD_BREAK = /[\s\-_/.]/;

/** Parses the mode prefix of the raw input; leading blanks after the prefix are dropped. */
export function parsePaletteQuery(raw: string): { mode: PaletteMode; query: string } {
  const text = raw ?? '';
  const head = text.charAt(0);
  const mode: PaletteMode = head === '>' ? 'action' : head === '@' ? 'branch' : head === '#' ? 'repo' : 'all';
  const body = mode === 'all' ? text : text.slice(1);
  // A bare prefix (`>`) lists everything of its mode; stray leading blanks must not kill the match.
  return { mode, query: body.replace(/^\s+/, '') };
}

/** Merges ascending matched indices into inclusive-exclusive ranges for `<mark>` rendering. */
function mergeRanges(indices: number[]): [number, number][] {
  const ranges: [number, number][] = [];
  for (const i of indices) {
    const last = ranges[ranges.length - 1];
    if (last && i === last[1]) last[1] = i + 1;
    else ranges.push([i, i + 1]);
  }
  return ranges;
}

/**
 * Case-insensitive subsequence match with a readability-oriented score: consecutive characters and
 * word-boundary hits (start of the text, or after space / `-` / `_` / `/` / `.`) score best, an exact
 * prefix scores best of all, and shorter targets win the remaining ties.
 *
 * Returns `null` when `letter`s are not all present in order, and an empty match for an empty query.
 */
export function fuzzyMatch(query: string, text: string): FuzzyMatch | null {
  const q = query.toLowerCase();
  if (!q) return { score: 0, ranges: [] };
  const t = text.toLowerCase();
  const indices: number[] = [];
  let qi = 0;
  for (let i = 0; i < t.length && qi < q.length; i++) {
    if (t[i] === q[qi]) {
      indices.push(i);
      qi++;
    }
  }
  if (qi < q.length) return null;

  let score = 0;
  let streak = 0;
  for (let k = 0; k < indices.length; k++) {
    const i = indices[k];
    if (k > 0 && i === indices[k - 1] + 1) {
      streak++;
      score += 6 + streak * 2;
    } else {
      streak = 0;
      score += 1;
    }
    // Word boundary: first character, or right after a separator.
    if (i === 0 || WORD_BREAK.test(t[i - 1])) score += 10;
  }
  if (t.startsWith(q)) score += 30;
  // Length tie-breaker: a short, exact-looking target reads as the better match.
  score += Math.max(0, 12 - Math.floor(t.length / 8));

  return { score, ranges: mergeRanges(indices) };
}

/** Categories each mode lists (`action` keeps the non-repository commands). */
const MODE_CATEGORIES: Record<PaletteMode, PaletteCategory[] | null> = {
  all: null,
  action: ['Action', 'Git', 'View', 'Settings'],
  branch: ['Branch'],
  repo: ['Repo'],
};

const inMode = (category: PaletteCategory, mode: PaletteMode) => {
  const allowed = MODE_CATEGORIES[mode];
  return allowed === null || allowed.includes(category);
};

/** Scores one item: the best of title / enTitle / subtitle / keywords, plus the title ranges. */
function matchItem(item: PaletteItem, query: string): { score: number; ranges: [number, number][] } | null {
  const fields = [item.title, item.enTitle, item.subtitle, ...(item.keywords ?? [])].filter(
    (f): f is string => typeof f === 'string' && f.length > 0,
  );
  let best: number | null = null;
  for (const field of fields) {
    const m = fuzzyMatch(query, field);
    if (m && (best === null || m.score > best)) best = m.score;
  }
  if (best === null) return null;
  // Highlight only what the title itself matched; the payload title stays the source of truth.
  const titleMatch = fuzzyMatch(query, item.title);
  return { score: best, ranges: titleMatch?.ranges ?? [] };
}

/** MRU recency boost: close ties resolve towards recently used commands, never against a much better match. */
const mruBoost = (rank: number) => Math.max(0, 4 - rank);

/**
 * Filters and ranks the palette for a raw query.
 *
 * - Empty query: MRU order first, then registration order, capped at `limit`.
 * - Non-empty query: only matching items, best score first (with a small MRU boost on close ties).
 */
export function filterPaletteItems(
  items: PaletteItem[],
  rawQuery: string,
  mruIds: string[],
  limit = 50,
): PaletteMatch[] {
  const { mode, query } = parsePaletteQuery(rawQuery);
  const mruRank = new Map<string, number>();
  mruIds.forEach((id, rank) => {
    if (!mruRank.has(id)) mruRank.set(id, rank);
  });
  const pool = items.filter((item) => inMode(item.category, mode));

  if (!query) {
    const byId = new Map(pool.map((item) => [item.id, item]));
    const ordered: PaletteItem[] = [];
    for (const id of mruIds) {
      const item = byId.get(id);
      if (item) {
        ordered.push(item);
        byId.delete(id);
      }
    }
    for (const item of pool) if (byId.has(item.id)) ordered.push(item);
    return ordered.slice(0, limit).map((item) => ({ item, score: 0, titleRanges: [] }));
  }

  const scored: { item: PaletteItem; score: number; titleRanges: [number, number][]; index: number; rank: number }[] =
    [];
  pool.forEach((item, index) => {
    const m = matchItem(item, query);
    if (!m) return;
    const rank = mruRank.get(item.id);
    const score = m.score + (rank === undefined ? 0 : mruBoost(rank));
    scored.push({ item, score, titleRanges: m.ranges, index, rank: rank ?? Number.MAX_SAFE_INTEGER });
  });
  scored.sort((a, b) => b.score - a.score || a.rank - b.rank || a.index - b.index);
  return scored.slice(0, limit).map(({ item, score, titleRanges }) => ({ item, score, titleRanges }));
}

// ---------------------------------------------------------------- MRU store

/** `localStorage` key of the palette MRU list (ids, newest first). */
export const PALETTE_MRU_KEY = 'rebased.palette.mru';
/** Entries kept in the MRU list. */
export const PALETTE_MRU_LIMIT = 20;

/** Minimal storage surface: the real `localStorage` or a test double. */
export type PaletteStorage = Pick<Storage, 'getItem' | 'setItem'>;

function defaultStorage(): PaletteStorage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    // Accessing localStorage throws in some private-mode sandboxes.
    return null;
  }
}

/** Reads the MRU list; missing / corrupt / throwing storage degrades to an empty list. */
export function loadPaletteMru(storage?: PaletteStorage | null): string[] {
  const store = storage === undefined ? defaultStorage() : storage;
  if (!store) return [];
  try {
    const raw = store.getItem(PALETTE_MRU_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const seen = new Set<string>();
    const ids: string[] = [];
    for (const entry of parsed) {
      if (typeof entry !== 'string' || seen.has(entry)) continue;
      seen.add(entry);
      ids.push(entry);
      if (ids.length === PALETTE_MRU_LIMIT) break;
    }
    return ids;
  } catch {
    return [];
  }
}

/** Moves `id` to the front of the MRU list (deduplicated, capped) and returns the new list. */
export function recordPaletteMru(id: string, storage?: PaletteStorage | null): string[] {
  const store = storage === undefined ? defaultStorage() : storage;
  const next = [id, ...loadPaletteMru(store).filter((x) => x !== id)].slice(0, PALETTE_MRU_LIMIT);
  if (store) {
    try {
      store.setItem(PALETTE_MRU_KEY, JSON.stringify(next));
    } catch {
      // Storage unavailable / full: the in-memory list still works for this session.
    }
  }
  return next;
}
