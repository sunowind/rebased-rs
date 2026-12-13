// Quick Open (⌘P) engine: path-aware fuzzy matching, MRU-aware ranking and the small per-repository
// MRU store used by <QuickOpenModal /> and the shell.
//
// The matching mirrors the command palette engine (web/src/lib/commandPalette.ts) but scores whole
// repository-relative paths: the basename dominates (a hit inside the file name beats the same hit in
// a parent folder), path boundaries (`/`, `-`, `_`, `.`) and camel-case humps add the readability
// bonus, and consecutive characters are worth more than scattered ones. The matched indices are
// merged into inclusive-exclusive ranges so the modal can wrap them in `<mark>` without any HTML.
//
// Transport-free by design: the shell feeds the `repo.listFiles` paths, the modal renders the result
// and the MRU store only touches `localStorage` (corrupt / unavailable storage degrades to "empty").

/** One scored path: `ranges` are inclusive-exclusive indices of the path, ascending. */
export interface QuickOpenEntry {
  path: string;
  score: number;
  ranges: [number, number][];
}

/** Characters a word may start after; a match starting there reads as a word boundary. */
const PATH_BREAK = /[\/\-_. ]/;
/** Ranges a fuzzy query can return before the merge into `<mark>` ranges. */
const MAX_RANGES = 400;

/** Merges ascending matched indices into inclusive-exclusive ranges. */
function mergeRanges(indices: readonly number[]): [number, number][] {
  const ranges: [number, number][] = [];
  for (const i of indices) {
    const last = ranges[ranges.length - 1];
    if (last && i === last[1]) last[1] = i + 1;
    else ranges.push([i, i + 1]);
  }
  return ranges;
}

/**
 * Case-insensitive subsequence match of `query` against `path`.
 *
 * Returns `null` when the query characters are not all present in order, and an empty match for an
 * empty / blank query. The score rewards, in this order: matches inside the basename, the basename
 * prefix, path / camel-case boundaries, consecutive runs, and short paths (tie-breaker).
 */
export function fuzzyMatchPath(path: string, query: string): { score: number; ranges: [number, number][] } | null {
  const q = query.toLowerCase();
  if (!q.trim()) return { score: 0, ranges: [] };
  const lower = path.toLowerCase();
  const indices: number[] = [];
  let qi = 0;
  for (let i = 0; i < lower.length && qi < q.length; i++) {
    if (lower[i] === q[qi]) {
      indices.push(i);
      qi++;
      // A runaway query must not build an unbounded range list.
      if (indices.length > MAX_RANGES) return null;
    }
  }
  if (qi < q.length) return null;

  const baseStart = path.lastIndexOf('/') + 1;
  let score = 0;
  let streak = 0;
  let inBasename = 0;
  for (let k = 0; k < indices.length; k++) {
    const i = indices[k];
    if (i >= baseStart) inBasename++;
    if (k > 0 && i === indices[k - 1] + 1) {
      streak++;
      score += 8 + streak * 2;
    } else {
      streak = 0;
      score += 1;
    }
    const prev = i > 0 ? path[i - 1] : '';
    if (i === baseStart) score += 16;
    else if (i === 0 || PATH_BREAK.test(prev)) score += 10;
    // Camel-case hump: `qs` finds `quickOpen` inside a longer basename.
    else if (/[a-z]/.test(prev) && /[A-Z]/.test(path[i])) score += 6;
  }
  // Every character of the query living in the file name is what makes Quick Open feel right.
  score += inBasename * 8;
  if (path.slice(baseStart).toLowerCase().startsWith(q)) score += 30;
  // Length tie-breaker: a short, exact-looking path reads as the better match.
  score += Math.max(0, 14 - Math.floor(path.length / 8));
  return { score, ranges: mergeRanges(indices) };
}

/** MRU recency boost: close ties resolve towards recently opened files, never against a much better match. */
const mruBoost = (rank: number) => Math.max(0, 6 - rank);

/**
 * Ranks `files` for a Quick Open query.
 *
 * - Blank query: the MRU paths that still exist first (most recent first), then the remaining files
 *   in the order the host listed them; capped at `limit` (default 100).
 * - Non-blank query: only matching paths, best score first, with a small MRU boost on close ties.
 */
export function rankQuickOpenFiles(
  files: readonly string[],
  query: string,
  mruPaths: readonly string[] = [],
  limit = 100,
): QuickOpenEntry[] {
  const cap = Math.max(0, limit);
  if (!cap) return [];
  const mruRank = new Map<string, number>();
  for (const p of mruPaths) if (!mruRank.has(p)) mruRank.set(p, mruRank.size);

  if (!query.trim()) {
    const remaining = new Set(files);
    const out: QuickOpenEntry[] = [];
    for (const p of mruPaths) {
      if (!remaining.delete(p)) continue;
      out.push({ path: p, score: 0, ranges: [] });
      if (out.length >= cap) return out;
    }
    for (const p of files) {
      if (!remaining.delete(p)) continue;
      out.push({ path: p, score: 0, ranges: [] });
      if (out.length >= cap) return out;
    }
    return out;
  }

  const scored: { entry: QuickOpenEntry; rank: number; index: number }[] = [];
  files.forEach((path, index) => {
    const m = fuzzyMatchPath(path, query);
    if (!m) return;
    const rank = mruRank.get(path);
    scored.push({
      entry: { path, score: m.score + (rank === undefined ? 0 : mruBoost(rank)), ranges: m.ranges },
      rank: rank ?? Number.MAX_SAFE_INTEGER,
      index,
    });
  });
  scored.sort((a, b) => b.entry.score - a.entry.score || a.rank - b.rank || a.index - b.index);
  return scored.slice(0, cap).map((s) => s.entry);
}

// ---------------------------------------------------------------- Directory browse

/** One entry (immediate child folder or file) in the Quick Open directory browser. */
export interface QuickOpenDirectoryItem {
  kind: 'dir' | 'file';
  /** Repository-relative path (without leading/trailing slashes). */
  path: string;
  /** Basename of the folder or file. */
  name: string;
  /** Descendant file count for folders; undefined for files. */
  fileCount?: number;
  /** Matched highlight ranges inside `name` when filtering in directory mode. */
  ranges: [number, number][];
}

function normalizeDir(dir: string): string {
  return dir.replace(/^\/+|\/+$/g, '');
}

function compareNames(a: string, b: string): number {
  const la = a.toLowerCase();
  const lb = b.toLowerCase();
  if (la < lb) return -1;
  if (la > lb) return 1;
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Returns the parent repository-relative directory, or `''` at the repository root. */
export function parentQuickOpenDir(dir: string): string {
  const clean = normalizeDir(dir);
  const slash = clean.lastIndexOf('/');
  return slash < 0 ? '' : clean.slice(0, slash);
}

/** Splits a repository-relative directory into clickable breadcrumb segments. */
export function splitQuickOpenBreadcrumbs(dir: string): { label: string; path: string }[] {
  const clean = normalizeDir(dir);
  if (!clean) return [];
  const parts = clean.split('/').filter(Boolean);
  return parts.map((label, index) => ({
    label,
    path: parts.slice(0, index + 1).join('/'),
  }));
}

/**
 * Lists immediate child folders and files of `currentDir`.
 *
 * - Blank query: folders first (alphabetical), then files (alphabetical), capped at `limit` (500).
 * - Non-blank query: fuzzy-matches `query` against immediate folder/file names inside `currentDir`,
 *   ranked by score descending, then folders before files, then name ascending.
 */
export function listQuickOpenDirectory(
  files: readonly string[],
  currentDir: string,
  query: string,
  limit = 500,
): QuickOpenDirectoryItem[] {
  const cap = Math.max(0, limit);
  if (!cap) return [];

  const dir = normalizeDir(currentDir);
  const prefix = dir ? `${dir}/` : '';
  const dirCounts = new Map<string, number>();
  const directFiles = new Map<string, string>();

  for (const path of files) {
    if (prefix && !path.startsWith(prefix)) continue;
    const rest = path.slice(prefix.length);
    if (!rest) continue;
    const slash = rest.indexOf('/');
    if (slash >= 0) {
      const name = rest.slice(0, slash);
      if (!name) continue;
      dirCounts.set(name, (dirCounts.get(name) ?? 0) + 1);
    } else if (!directFiles.has(rest)) {
      directFiles.set(rest, path);
    }
  }

  const dirs: QuickOpenDirectoryItem[] = [...dirCounts.entries()]
    .sort(([a], [b]) => compareNames(a, b))
    .map(([name, fileCount]) => ({
      kind: 'dir',
      path: `${prefix}${name}`,
      name,
      fileCount,
      ranges: [],
    }));

  const children: QuickOpenDirectoryItem[] = [...directFiles.entries()]
    .sort(([a], [b]) => compareNames(a, b))
    .map(([name, path]) => ({
      kind: 'file',
      path,
      name,
      ranges: [],
    }));

  if (!query.trim()) {
    return [...dirs, ...children].slice(0, cap);
  }

  const scored: { item: QuickOpenDirectoryItem; score: number }[] = [];
  for (const item of [...dirs, ...children]) {
    const m = fuzzyMatchPath(item.name, query);
    if (!m) continue;
    scored.push({
      item: { ...item, ranges: m.ranges },
      score: m.score,
    });
  }
  scored.sort(
    (a, b) =>
      b.score - a.score ||
      (a.item.kind === b.item.kind ? 0 : a.item.kind === 'dir' ? -1 : 1) ||
      compareNames(a.item.name, b.item.name),
  );
  return scored.slice(0, cap).map((s) => s.item);
}

// ---------------------------------------------------------------- MRU store

/** Files kept in the Quick Open MRU list of one repository. */
export const QUICK_OPEN_MRU_LIMIT = 20;

/** `localStorage` key of the Quick Open MRU list of one repository root. */
export const quickOpenMruKey = (root: string) => `rebased.quickOpen.mru:${root}`;

/** Minimal storage surface: the real `localStorage` or a test double. */
export type QuickOpenStorage = Pick<Storage, 'getItem' | 'setItem'>;

function defaultStorage(): QuickOpenStorage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    // Accessing localStorage throws in some private-mode sandboxes.
    return null;
  }
}

/** Reads the MRU paths of a repository; missing / corrupt / throwing storage degrades to an empty list. */
export function loadQuickOpenMru(root: string, storage?: QuickOpenStorage | null): string[] {
  const store = storage === undefined ? defaultStorage() : storage;
  if (!store) return [];
  try {
    const raw = store.getItem(quickOpenMruKey(root));
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const seen = new Set<string>();
    const paths: string[] = [];
    for (const entry of parsed) {
      if (typeof entry !== 'string' || !entry || seen.has(entry)) continue;
      seen.add(entry);
      paths.push(entry);
      if (paths.length === QUICK_OPEN_MRU_LIMIT) break;
    }
    return paths;
  } catch {
    return [];
  }
}

/** Moves `path` to the front of the repository MRU list (deduplicated, capped) and returns the new list. */
export function recordQuickOpenMru(root: string, path: string, storage?: QuickOpenStorage | null): string[] {
  const store = storage === undefined ? defaultStorage() : storage;
  const next = [path, ...loadQuickOpenMru(root, store).filter((p) => p !== path)].slice(0, QUICK_OPEN_MRU_LIMIT);
  if (store) {
    try {
      store.setItem(quickOpenMruKey(root), JSON.stringify(next));
    } catch {
      // Storage unavailable / full: the in-memory list still works for this session.
    }
  }
  return next;
}
