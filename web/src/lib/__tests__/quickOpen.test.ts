// Tests of the Quick Open engine (web/src/lib/quickOpen.ts): the path-aware fuzzy match, the
// basename / boundary bonuses, the `<mark>` ranges, the MRU-aware ranking and the MRU store.

import { describe, expect, it } from 'vitest';
import {
  fuzzyMatchPath,
  listQuickOpenDirectory,
  loadQuickOpenMru,
  parentQuickOpenDir,
  QUICK_OPEN_MRU_LIMIT,
  quickOpenMruKey,
  rankQuickOpenFiles,
  recordQuickOpenMru,
  splitQuickOpenBreadcrumbs,
  type QuickOpenStorage,
} from '../quickOpen';

const paths = (entries: { path: string }[]) => entries.map((e) => e.path);

/** In-memory stand-in for `localStorage` (the store only needs getItem / setItem). */
function memoryStorage(seed: Record<string, string> = {}): QuickOpenStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(seed));
  return {
    data,
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
}

describe('fuzzyMatchPath', () => {
  it('matches a case-insensitive subsequence and highlights the matched characters', () => {
    const m = fuzzyMatchPath('web/src/lib/quickOpen.ts', 'qo');
    expect(m).not.toBeNull();
    expect(m!.ranges).toEqual([
      [12, 13],
      [17, 18],
    ]);
    expect(m!.ranges.map(([s, e]) => 'web/src/lib/quickOpen.ts'.slice(s, e)).join('')).toBe('qO');
  });

  it('returns null when a character is missing and an empty match for a blank query', () => {
    expect(fuzzyMatchPath('web/src/lib/quickOpen.ts', 'zzz')).toBeNull();
    // Out of order: the query is a subsequence, not a substring.
    expect(fuzzyMatchPath('web/src/lib/quickOpen.ts', 'oq')).toBeNull();
    expect(fuzzyMatchPath('README.md', '')).toEqual({ score: 0, ranges: [] });
    expect(fuzzyMatchPath('README.md', '   ')).toEqual({ score: 0, ranges: [] });
  });

  it('scores a basename hit above the same characters spread over the folders', () => {
    const basename = fuzzyMatchPath('web/src/lib/store.ts', 'store');
    const folders = fuzzyMatchPath('store/src/lib/impl.ts', 'store');
    expect(basename).not.toBeNull();
    expect(folders).not.toBeNull();
    expect(basename!.score).toBeGreaterThan(folders!.score);
  });

  it('rewards the basename prefix and word boundaries', () => {
    const prefix = fuzzyMatchPath('web/src/diff/DiffViewer.tsx', 'diffv');
    const scattered = fuzzyMatchPath('web/src/diff/old-fixed-value.ts', 'diffv');
    expect(prefix!.score).toBeGreaterThan(scattered!.score);
    // A boundary hit (`q` right after `/`) beats a hit in the middle of a word.
    const boundary = fuzzyMatchPath('web/quick.ts', 'q');
    const inner = fuzzyMatchPath('webaquick.ts', 'q');
    expect(boundary!.score).toBeGreaterThan(inner!.score);
  });

  it('merges consecutive matches into one range', () => {
    const m = fuzzyMatchPath('src/fileViewer.css', 'fileviewer');
    expect(m!.ranges).toEqual([[4, 14]]);
  });

  it('prefers the shorter path when everything else matches equally', () => {
    const short = fuzzyMatchPath('src/a.ts', 'a');
    const long = fuzzyMatchPath('src/very/deeply/nested/folder/a.ts', 'a');
    expect(short!.score).toBeGreaterThan(long!.score);
  });
});

describe('rankQuickOpenFiles', () => {
  const files = [
    'README.md',
    'web/src/App.tsx',
    'web/src/lib/quickOpen.ts',
    'web/src/file/FileViewer.tsx',
    'docs/CONTRACTS.md',
  ];

  it('lists the MRU files first for a blank query, then the host order', () => {
    const ranked = rankQuickOpenFiles(files, '', ['docs/CONTRACTS.md', 'web/src/file/FileViewer.tsx']);
    expect(paths(ranked)).toEqual([
      'docs/CONTRACTS.md',
      'web/src/file/FileViewer.tsx',
      'README.md',
      'web/src/App.tsx',
      'web/src/lib/quickOpen.ts',
    ]);
    expect(ranked.every((e) => e.ranges.length === 0)).toBe(true);
  });

  it('drops MRU entries the repository no longer has', () => {
    const ranked = rankQuickOpenFiles(files, '', ['gone/Ghost.ts', 'README.md']);
    expect(paths(ranked)[0]).toBe('README.md');
    expect(paths(ranked)).not.toContain('gone/Ghost.ts');
    expect(ranked).toHaveLength(files.length);
  });

  it('sorts matching files by score and keeps the highlight ranges of the path', () => {
    const ranked = rankQuickOpenFiles(files, 'fileviewer');
    expect(paths(ranked)).toEqual(['web/src/file/FileViewer.tsx']);
    // Leftmost greedy match: the `file` folder plus `Viewer`, i.e. the whole query.
    const joined = ranked[0].ranges.map(([s, e]) => ranked[0].path.slice(s, e)).join('');
    expect(joined.toLowerCase()).toBe('fileviewer');

    const inner = rankQuickOpenFiles(files, 'viewer');
    const body = inner[0].ranges
      .map(([s, e]) => inner[0].path.slice(s, e))
      .join('')
      .toLowerCase();
    expect(body).toBe('viewer');

    const opener = rankQuickOpenFiles(files, 'qo');
    expect(paths(opener)).toEqual(['web/src/lib/quickOpen.ts']);
  });

  it('breaks close ties towards the recently opened file', () => {
    const rivals = ['src/a/thing.ts', 'src/b/thing.ts'];
    expect(paths(rankQuickOpenFiles(rivals, 'thing', []))).toEqual(rivals);
    expect(paths(rankQuickOpenFiles(rivals, 'thing', ['src/b/thing.ts']))).toEqual([
      'src/b/thing.ts',
      'src/a/thing.ts',
    ]);
  });

  it('caps the list at the limit (100 by default)', () => {
    const many = Array.from({ length: 260 }, (_, i) => `dir/file-${i}.ts`);
    expect(rankQuickOpenFiles(many, '')).toHaveLength(100);
    expect(rankQuickOpenFiles(many, '', [])).toHaveLength(100);
    expect(rankQuickOpenFiles(many, 'file')).toHaveLength(100);
    expect(rankQuickOpenFiles(many, '', [], 5)).toHaveLength(5);
    expect(rankQuickOpenFiles(many, 'file-1', [], 3)).toHaveLength(3);
  });

  it('returns nothing for a query no path matches', () => {
    expect(rankQuickOpenFiles(files, 'zzz')).toEqual([]);
  });
});

describe('Quick Open MRU store', () => {
  const root = '/Users/dev/Projects/rebased-rs';

  it('moves the path to the front, deduplicates and caps the list', () => {
    const store = memoryStorage();
    recordQuickOpenMru(root, 'a.ts', store);
    recordQuickOpenMru(root, 'b.ts', store);
    const list = recordQuickOpenMru(root, 'a.ts', store);
    expect(list).toEqual(['a.ts', 'b.ts']);
    expect(JSON.parse(store.data.get(quickOpenMruKey(root))!)).toEqual(['a.ts', 'b.ts']);

    for (let i = 0; i < QUICK_OPEN_MRU_LIMIT + 5; i++) recordQuickOpenMru(root, `f-${i}.ts`, store);
    const capped = loadQuickOpenMru(root, store);
    expect(capped).toHaveLength(QUICK_OPEN_MRU_LIMIT);
    expect(capped[0]).toBe(`f-${QUICK_OPEN_MRU_LIMIT + 4}.ts`);
  });

  it('keeps one list per repository root', () => {
    const store = memoryStorage();
    recordQuickOpenMru('/repo/one', 'a.ts', store);
    recordQuickOpenMru('/repo/two', 'b.ts', store);
    expect(loadQuickOpenMru('/repo/one', store)).toEqual(['a.ts']);
    expect(loadQuickOpenMru('/repo/two', store)).toEqual(['b.ts']);
  });

  it('degrades to an empty list for missing, corrupt or throwing storage', () => {
    expect(loadQuickOpenMru(root, null)).toEqual([]);
    expect(loadQuickOpenMru(root, memoryStorage())).toEqual([]);
    expect(loadQuickOpenMru(root, memoryStorage({ [quickOpenMruKey(root)]: 'not json' }))).toEqual([]);
    expect(loadQuickOpenMru(root, memoryStorage({ [quickOpenMruKey(root)]: JSON.stringify({ a: 1 }) }))).toEqual([]);
    // Non-strings / duplicates in a hand-edited list are dropped.
    expect(
      loadQuickOpenMru(root, memoryStorage({ [quickOpenMruKey(root)]: JSON.stringify(['a.ts', 'a.ts', 7, 'b.ts']) })),
    ).toEqual(['a.ts', 'b.ts']);
    const throwing: QuickOpenStorage = {
      getItem: () => {
        throw new Error('private mode');
      },
      setItem: () => {
        throw new Error('private mode');
      },
    };
    expect(loadQuickOpenMru(root, throwing)).toEqual([]);
    expect(recordQuickOpenMru(root, 'a.ts', throwing)).toEqual(['a.ts']);
  });
});

describe('listQuickOpenDirectory & path helpers', () => {
  const treeFiles = [
    'README.md',
    'Cargo.toml',
    'web/src/shell/QuickOpenModal.tsx',
    'web/src/shell/App.tsx',
    'web/src/lib/quickOpen.ts',
    'web/package.json',
    'docs/ROADMAP.md',
  ];

  it('lists immediate folders first with file counts, then root files alphabetically', () => {
    const items = listQuickOpenDirectory(treeFiles, '', '');
    expect(items.map((i) => `${i.kind}:${i.name}:${i.fileCount ?? ''}`)).toEqual([
      'dir:docs:1',
      'dir:web:4',
      'file:Cargo.toml:',
      'file:README.md:',
    ]);
  });

  it('lists immediate children of a nested directory and normalizes slashes', () => {
    const items = listQuickOpenDirectory(treeFiles, '/web/src/', '');
    expect(items.map((i) => `${i.kind}:${i.path}:${i.fileCount ?? ''}`)).toEqual([
      'dir:web/src/lib:1',
      'dir:web/src/shell:2',
    ]);

    const shellItems = listQuickOpenDirectory(treeFiles, 'web/src/shell', '');
    expect(shellItems.map((i) => `${i.kind}:${i.name}`)).toEqual(['file:App.tsx', 'file:QuickOpenModal.tsx']);
  });

  it('filters immediate entries by name and keeps highlight ranges', () => {
    const items = listQuickOpenDirectory(treeFiles, 'web/src/shell', 'qom');
    expect(items).toHaveLength(1);
    expect(items[0].path).toBe('web/src/shell/QuickOpenModal.tsx');
    expect(items[0].ranges.map(([s, e]) => items[0].name.slice(s, e)).join('')).toBe('QOM');
  });

  it('computes parent directories and breadcrumbs', () => {
    expect(parentQuickOpenDir('')).toBe('');
    expect(parentQuickOpenDir('web')).toBe('');
    expect(parentQuickOpenDir('web/src/shell')).toBe('web/src');
    expect(splitQuickOpenBreadcrumbs('')).toEqual([]);
    expect(splitQuickOpenBreadcrumbs('/web/src/shell/')).toEqual([
      { label: 'web', path: 'web' },
      { label: 'src', path: 'web/src' },
      { label: 'shell', path: 'web/src/shell' },
    ]);
  });
});
