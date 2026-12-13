// Tests of the command palette engine (M3.1): prefix parsing, fuzzy scoring / highlight ranges,
// mode filtering, MRU ranking and the resiliency of the MRU store.

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  PALETTE_MRU_KEY,
  PALETTE_MRU_LIMIT,
  type PaletteItem,
  type PaletteStorage,
  filterPaletteItems,
  fuzzyMatch,
  loadPaletteMru,
  parsePaletteQuery,
  recordPaletteMru,
} from '../commandPalette';

/** In-memory `localStorage` stand-in; `failGet` / `failSet` make it throw like a locked-down sandbox. */
function memoryStorage(
  seed?: Record<string, string>,
  opts: { failGet?: boolean; failSet?: boolean } = {},
): PaletteStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(seed ?? {}));
  return {
    data,
    getItem(key: string) {
      if (opts.failGet) throw new Error('storage disabled');
      return data.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      if (opts.failSet) throw new Error('quota exceeded');
      data.set(key, value);
    },
  };
}

const item = (id: string, extra: Partial<PaletteItem> = {}): PaletteItem => ({
  id,
  category: 'Git',
  title: id,
  run: () => undefined,
  ...extra,
});

const ids = (matches: { item: PaletteItem }[]) => matches.map((m) => m.item.id);

describe('parsePaletteQuery', () => {
  it('reads the mode prefix and drops the blanks after it', () => {
    expect(parsePaletteQuery('>push')).toEqual({ mode: 'action', query: 'push' });
    expect(parsePaletteQuery('@ main')).toEqual({ mode: 'branch', query: 'main' });
    expect(parsePaletteQuery('#  web')).toEqual({ mode: 'repo', query: 'web' });
  });

  it('keeps plain queries in all mode and trims their leading blanks', () => {
    expect(parsePaletteQuery('rebase')).toEqual({ mode: 'all', query: 'rebase' });
    expect(parsePaletteQuery('   fetch')).toEqual({ mode: 'all', query: 'fetch' });
    expect(parsePaletteQuery('')).toEqual({ mode: 'all', query: '' });
  });

  it('treats a bare prefix as an empty query of its mode', () => {
    expect(parsePaletteQuery('>')).toEqual({ mode: 'action', query: '' });
    expect(parsePaletteQuery('@ ')).toEqual({ mode: 'branch', query: '' });
  });
});

describe('fuzzyMatch', () => {
  it('matches case-insensitively and reports the merged ranges', () => {
    expect(fuzzyMatch('fetch', 'FETCH')).toEqual({ score: expect.any(Number), ranges: [[0, 5]] });
    // Non-adjacent hits stay separate marks: 'abc' in 'a-bc' -> [0,1) and [2,4).
    expect(fuzzyMatch('abc', 'a-bc')?.ranges).toEqual([
      [0, 1],
      [2, 4],
    ]);
    expect(fuzzyMatch('', 'anything')).toEqual({ score: 0, ranges: [] });
  });

  it('returns null when the letters are missing or out of order', () => {
    expect(fuzzyMatch('xyz', 'Fetch')).toBeNull();
    expect(fuzzyMatch('cba', 'abc')).toBeNull();
  });

  it('ranks consecutive, word-boundary and prefix matches above scattered ones', () => {
    const contiguous = fuzzyMatch('abc', 'abc')!.score;
    const boundaries = fuzzyMatch('abc', 'a-b-c')!.score;
    const scattered = fuzzyMatch('abc', 'axbxc')!.score;
    expect(contiguous).toBeGreaterThan(boundaries);
    expect(boundaries).toBeGreaterThan(scattered);
  });

  it('breaks remaining ties towards the shorter target', () => {
    const short = fuzzyMatch('log', 'Log')!.score;
    const long = fuzzyMatch('log', 'Log of the repository')!.score;
    expect(short).toBeGreaterThan(long);
  });
});

describe('filterPaletteItems', () => {
  const items: PaletteItem[] = [
    item('git.fetch', { title: 'Fetch', enTitle: 'Fetch', keywords: ['pull', 'download'] }),
    item('git.push', { title: '推送…', enTitle: 'Push…', keywords: ['push'] }),
    item('view.console', { category: 'View', title: 'Toggle Git Console', keywords: ['terminal'] }),
    item('settings.theme', { category: 'Settings', title: 'Theme: Dark', keywords: ['appearance'] }),
    item('repo.one', { category: 'Repo', title: 'rebased-rs', subtitle: '/Users/me/rebased-rs' }),
    item('branch.main', { category: 'Branch', title: 'main', subtitle: 'origin/main' }),
    item('branch.feature', { category: 'Branch', title: 'feature/palette', subtitle: 'origin/feature/palette' }),
  ];

  it('filters by the mode of the prefix', () => {
    expect(ids(filterPaletteItems(items, '>', []))).toEqual([
      'git.fetch',
      'git.push',
      'view.console',
      'settings.theme',
    ]);
    expect(ids(filterPaletteItems(items, '@', []))).toEqual(['branch.main', 'branch.feature']);
    expect(ids(filterPaletteItems(items, '#', []))).toEqual(['repo.one']);
    expect(filterPaletteItems(items, '', [])).toHaveLength(items.length);
  });

  it('lists the MRU items first for an empty query, without duplicates, capped by the limit', () => {
    expect(ids(filterPaletteItems(items, '', ['branch.main', 'git.push']))).toEqual([
      'branch.main',
      'git.push',
      'git.fetch',
      'view.console',
      'settings.theme',
      'repo.one',
      'branch.feature',
    ]);
    // Unknown ids of a stale MRU are ignored; the limit truncates the tail.
    expect(ids(filterPaletteItems(items, '', ['gone', 'git.fetch'], 2))).toEqual(['git.fetch', 'git.push']);
  });

  it('matches English titles and keyword aliases of localized items', () => {
    // The zh-cn UI shows 推送…, but an English query and the alias must still find it.
    expect(ids(filterPaletteItems(items, 'push', []))).toEqual(['git.push']);
    expect(ids(filterPaletteItems(items, 'appearance', []))).toEqual(['settings.theme']);
    // Subtitle-only matches rank, but highlight nothing in the title.
    const [subtitleMatch] = filterPaletteItems(items, 'origin/feature', []);
    expect(subtitleMatch.item.id).toBe('branch.feature');
    expect(subtitleMatch.titleRanges).toEqual([]);
  });

  it('returns title ranges only when the title itself matched', () => {
    const [match] = filterPaletteItems(items, 'console', []);
    expect(match.item.id).toBe('view.console');
    // "Toggle Git Console" -> the trailing word is highlighted.
    expect(match.titleRanges).toEqual([[11, 18]]);
    expect(filterPaletteItems(items, 'zzz', [])).toEqual([]);
  });

  it('prefers the better match over a recent one, but boosts close ties', () => {
    const tie: PaletteItem[] = [item('a', { title: 'Fetch' }), item('b', { title: 'Fetch' })];
    expect(ids(filterPaletteItems(tie, 'fetch', ['b']))[0]).toBe('b');
    // A much better (prefix, shorter) match still wins over the MRU entry.
    const mixed: PaletteItem[] = [
      item('long', { title: 'Update the Project from the Remote' }),
      item('short', { title: 'Push' }),
    ];
    expect(ids(filterPaletteItems(mixed, 'push', ['long']))[0]).toBe('short');
  });
});

describe('palette MRU store', () => {
  it('records newest first, deduplicates and caps the list', () => {
    const storage = memoryStorage();
    expect(recordPaletteMru('a', storage)).toEqual(['a']);
    expect(recordPaletteMru('b', storage)).toEqual(['b', 'a']);
    expect(recordPaletteMru('a', storage)).toEqual(['a', 'b']);
    for (let i = 0; i < 30; i++) recordPaletteMru(`id-${i}`, storage);
    const stored = JSON.parse(storage.data.get(PALETTE_MRU_KEY) as string) as string[];
    expect(stored).toHaveLength(PALETTE_MRU_LIMIT);
    expect(stored[0]).toBe('id-29');
  });

  it('survives missing, corrupt and throwing storage', () => {
    expect(loadPaletteMru(memoryStorage())).toEqual([]);
    expect(loadPaletteMru(memoryStorage({ [PALETTE_MRU_KEY]: 'not json' }))).toEqual([]);
    expect(loadPaletteMru(memoryStorage({ [PALETTE_MRU_KEY]: '{"a":1}' }))).toEqual([]);
    // Non-string entries and duplicates are dropped instead of breaking the palette.
    expect(loadPaletteMru(memoryStorage({ [PALETTE_MRU_KEY]: '["a",1,null,"a","b"]' }))).toEqual(['a', 'b']);
    expect(loadPaletteMru(null)).toEqual([]);
    expect(loadPaletteMru(memoryStorage({}, { failGet: true }))).toEqual([]);
    // A failing write still returns the in-memory list for this session.
    expect(recordPaletteMru('a', memoryStorage({}, { failSet: true }))).toEqual(['a']);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('falls back to localStorage when no storage is passed', () => {
    const setItem = vi.spyOn(Storage.prototype, 'setItem');
    const getItem = vi.spyOn(Storage.prototype, 'getItem');
    localStorage.clear();
    expect(recordPaletteMru('shell.fetch')).toEqual(['shell.fetch']);
    expect(setItem).toHaveBeenCalledWith(PALETTE_MRU_KEY, '["shell.fetch"]');
    expect(loadPaletteMru()).toEqual(['shell.fetch']);
    expect(getItem).toHaveBeenCalledWith(PALETTE_MRU_KEY);
  });
});
