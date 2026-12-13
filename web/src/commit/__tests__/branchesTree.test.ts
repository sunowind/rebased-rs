// Branches popup tree builder (web/src/commit/branchesTree.ts): speed-search matching, natural name
// ordering, grouping by directory / remote, the Recent / Local / Remote / Tags sections, multi-repo
// and synchronous-control layouts, and the two "nothing found" hints. Pure functions, no DOM.

import { describe, expect, it } from 'vitest';
import type {
  ActionItem,
  BranchesRepo,
  BranchesSettings,
  BranchesState,
  BranchRef,
  BranchRefKind,
} from '../../types/bindings';
import { buildBranchRows, compareRefNames, matchText, type BranchRow } from '../branchesTree';

const ref = (name: string, type: BranchRefKind = 'local', extra: Partial<BranchRef> = {}): BranchRef => ({
  name,
  fullName: type === 'local' ? `refs/heads/${name}` : type === 'remote' ? `refs/remotes/${name}` : `refs/tags/${name}`,
  type,
  ...extra,
});

const settings = (patch: Partial<BranchesSettings> = {}): BranchesSettings => ({
  groupByDirectory: false,
  groupByRepository: false,
  showRecent: true,
  showTags: true,
  searchActions: true,
  syncControl: false,
  ...patch,
});

const repo = (patch: Partial<BranchesRepo> = {}): BranchesRepo => ({
  root: '/repo',
  name: 'rebased',
  branch: 'main',
  operation: 'none',
  recent: [],
  refs: [],
  ...patch,
});

const state = (
  repos: BranchesRepo[],
  patch: Partial<BranchesState> = {},
  s: Partial<BranchesSettings> = {},
): BranchesState => ({
  mac: true,
  repos,
  sync: false,
  common: [],
  top: [],
  settings: settings(s),
  fetching: false,
  ...patch,
});

const rows = (s: BranchesState, query = '', expanded: Record<string, boolean> = {}): BranchRow[] =>
  buildBranchRows(s, { query, expanded });

/** Compact description of the rows, in order: `branch:` / `section:` / `folder:` / `repo:` / `action:` / `sep` / `empty:`. */
const shape = (list: BranchRow[]): string[] =>
  list.map((r) => {
    switch (r.kind) {
      case 'branch':
        return `branch:${r.label}`;
      case 'section':
        return `section:${r.label}${r.expanded ? '' : '(collapsed)'}`;
      case 'folder':
        return `folder:${r.label}${r.expanded ? '' : '(collapsed)'}`;
      case 'repo':
        return `repo:${r.label}${r.expanded ? '' : '(collapsed)'}`;
      case 'action':
        return `action:${r.item.label}`;
      case 'separator':
        return 'sep';
      case 'empty':
        return `empty:${r.label}`;
    }
  });

const branchNames = (list: BranchRow[]): string[] => list.flatMap((r) => (r.kind === 'branch' ? [r.label] : []));

const action: ActionItem = { label: 'Update Project…', icon: 'vcs/update' };

describe('matchText (speed search)', () => {
  it('matches a plain substring and returns the matched character indexes', () => {
    expect(matchText('feature/login', 'log')).toEqual([8, 9, 10]);
    expect(matchText('Feature/Login', 'FEAT')).toEqual([0, 1, 2, 3]);
  });

  it('matches letters in order (MinusculeMatcher subsequence) for non-contiguous queries', () => {
    expect(matchText('feature/login', 'flg')).toEqual([0, 8, 10]);
  });

  it('treats a blank query as a match of everything and a missing subsequence as no match', () => {
    expect(matchText('main', '   ')).toEqual([]);
    expect(matchText('main', 'xyz')).toBeUndefined();
  });
});

describe('compareRefNames', () => {
  it('orders digit runs numerically, so 3.2 comes before 3.10', () => {
    expect(compareRefNames('release/3.2', 'release/3.10')).toBeLessThan(0);
    expect([...['3.10', '3.2', '3.1']].sort(compareRefNames)).toEqual(['3.1', '3.2', '3.10']);
  });
});

describe('buildBranchRows: single repository', () => {
  const single = (patch: Partial<BranchesRepo> = {}, s: Partial<BranchesSettings> = {}) =>
    state(
      [
        repo({
          refs: [
            ref('master'),
            ref('feature/login'),
            ref('feature/logout'),
            ref('origin/main', 'remote', { remote: 'origin' }),
            ref('v1.0', 'tag'),
          ],
          ...patch,
        }),
      ],
      {},
      s,
    );

  it('renders the Local / Remote / Tags sections with the refs below them', () => {
    expect(shape(rows(single()))).toEqual([
      'section:Local',
      'branch:feature/login',
      'branch:feature/logout',
      'branch:master',
      'section:Remote',
      'branch:origin/main',
      'section:Tags',
      'branch:v1.0',
    ]);
  });

  it('keeps the current branch first and favourites before the alphabetical rest', () => {
    const s = state([
      repo({
        refs: [
          ref('zeta'),
          ref('alpha'),
          ref('current', 'local', { current: true }),
          ref('fav', 'local', { favorite: true }),
        ],
      }),
    ]);
    expect(branchNames(rows(s))).toEqual(['current', 'fav', 'alpha', 'zeta']);
  });

  it('groups refs by directory, collapsed unless opened (or on the current branch path)', () => {
    const s = state(
      [repo({ refs: [ref('feature/login'), ref('feature/ui/button'), ref('fix/crash')] })],
      {},
      { groupByDirectory: true },
    );
    expect(shape(rows(s))).toEqual(['section:Local', 'folder:feature(collapsed)', 'folder:fix(collapsed)']);
    expect(shape(rows(s, '', { 'local|dir:feature': true, 'local|dir:feature/ui': true }))).toEqual([
      'section:Local',
      'folder:feature',
      'folder:ui',
      'branch:button',
      'branch:login',
      'folder:fix(collapsed)',
    ]);
    // The tree keeps the leaf label only; the full ref name is on the branch row.
    const leaf = buildBranchRows(s, {
      query: '',
      expanded: { 'local|dir:feature': true, 'local|dir:feature/ui': true },
    }).find((r) => r.kind === 'branch' && r.label === 'login');
    expect(leaf && leaf.kind === 'branch' ? leaf.ref.fullName : undefined).toBe('refs/heads/feature/login');
  });

  it('opens the directories that contain the current branch by default', () => {
    const s = state(
      [repo({ refs: [ref('feature/login'), ref('feature/ui/button', 'local', { current: true })] })],
      {},
      { groupByDirectory: true },
    );
    expect(shape(rows(s))).toEqual(['section:Local', 'folder:feature', 'folder:ui', 'branch:button', 'branch:login']);
  });

  it('strips the remote name and groups remote branches by remote', () => {
    const s = state(
      [
        repo({
          refs: [
            ref('origin/main', 'remote', { remote: 'origin' }),
            ref('origin/feature/x', 'remote', { remote: 'origin' }),
            ref('upstream/main', 'remote', { remote: 'upstream' }),
          ],
        }),
      ],
      {},
      { groupByDirectory: true },
    );
    expect(shape(rows(s))).toEqual([
      'section:Remote',
      'folder:origin',
      'folder:feature(collapsed)',
      'branch:main',
      'folder:upstream',
      'branch:main',
    ]);
  });

  it('shows the Recent section only for configured recent branches and hides Tags when Show Tags is off', () => {
    const withRecent = state([
      repo({ refs: [ref('master'), ref('feature/login')], recent: ['feature/login', 'gone'] }),
    ]);
    expect(shape(rows(withRecent))).toEqual([
      'section:Recent',
      'branch:feature/login',
      'section:Local',
      'branch:feature/login',
      'branch:master',
    ]);
    const withoutRecent = state(
      [repo({ refs: [ref('master')], recent: ['feature/login'] })],
      {},
      { showRecent: false },
    );
    expect(shape(rows(withoutRecent))).toEqual(['section:Local', 'branch:master']);
    const withoutTags = state([repo({ refs: [ref('master'), ref('v1.0', 'tag')] })], {}, { showTags: false });
    expect(shape(rows(withoutTags))).toEqual(['section:Local', 'branch:master']);
  });

  it('keeps a collapsed section that has refs and drops one that has none', () => {
    const s = state([repo({ refs: [ref('master')] })]);
    expect(shape(rows(s, '', { 'local|section': false }))).toEqual(['section:Local(collapsed)']);
    expect(shape(rows(s, '', { 'tags|section': false }))).toEqual(['section:Local', 'branch:master']);
  });
});

describe('buildBranchRows: search', () => {
  const s = () =>
    state([repo({ refs: [ref('master'), ref('feature/login'), ref('feature/logout')], recent: ['feature/login'] })], {
      top: [action, { label: '', separator: true }, { label: 'Push…' }],
    });

  it('keeps only the matching branches and expands their directories', () => {
    expect(shape(rows(s(), 'log'))).toEqual([
      'section:Recent',
      'branch:feature/login',
      'section:Local',
      'branch:feature/login',
      'branch:feature/logout',
    ]);
  });

  it('drops actions when "Add in Search Results: Actions" is off', () => {
    const st = state([repo({ refs: [ref('master')] })], { top: [action] }, { searchActions: false });
    expect(shape(rows(st, 'master'))).toEqual(['section:Local', 'branch:master']);
  });

  it('hints "Nothing found" when nothing matches and "Branch not found" when only the actions match', () => {
    expect(shape(rows(state([repo({ refs: [ref('master')] })]), 'zzz'))).toEqual(['empty:Nothing found']);
    expect(shape(rows(s(), 'push'))).toEqual(['action:Push…', 'sep', 'empty:Branch not found']);
  });

  it('matches directory names, not only the leaf label', () => {
    const st = state([repo({ refs: [ref('feature/login')] })], {}, { groupByDirectory: true });
    expect(branchNames(rows(st, 'feature'))).toEqual(['login']);
    expect(branchNames(rows(st, 'feat/log'))).toEqual(['login']);
  });
});

describe('buildBranchRows: multiple repositories', () => {
  it('renders one expanded repository group per repo when synchronous control is off', () => {
    const s = state([
      repo({ root: '/a', name: 'alpha', refs: [ref('main')] }),
      repo({ root: '/b', name: 'beta', refs: [ref('main')] }),
    ]);
    expect(shape(rows(s))).toEqual([
      'repo:alpha',
      'section:Local',
      'branch:main',
      'repo:beta',
      'section:Local',
      'branch:main',
    ]);
    // Branch rows remember their repository root: the actions run in that repository.
    const first = rows(s).find((r) => r.kind === 'branch');
    expect(first && first.kind === 'branch' ? first.root : undefined).toBe('/a');
  });

  it('shows the common refs first and collapses the repository groups with synchronous control', () => {
    const s = state(
      [
        repo({ root: '/a', name: 'alpha', refs: [ref('main')] }),
        repo({ root: '/b', name: 'beta', refs: [ref('main')] }),
      ],
      { sync: true, common: [ref('main', 'local', { current: true })] },
    );
    expect(shape(rows(s))).toEqual(['section:Local', 'branch:main', 'repo:alpha(collapsed)', 'repo:beta(collapsed)']);
    expect(shape(rows(s, '', { '/a|repo': true, '/b|repo': true }))).toEqual([
      'section:Local',
      'branch:main',
      'repo:alpha',
      'section:Local',
      'branch:main',
      'repo:beta',
      'section:Local',
      'branch:main',
    ]);
    // Common branches have no root: their actions apply to every repository.
    const common = rows(s).find((r) => r.kind === 'branch');
    expect(common && common.kind === 'branch' ? common.root : undefined).toBeUndefined();
    expect(common && common.kind === 'branch' ? common.id : undefined).toBe('*|local|refs/heads/main');
  });

  it('keeps the top actions with their trailing separator and never ends on a separator', () => {
    const s = state([repo({ refs: [ref('main')] })], { top: [{ label: 'Fetch All', icon: 'vcs/fetch' }] });
    expect(shape(rows(s)).slice(0, 2)).toEqual(['action:Fetch All', 'sep']);
    const noRefs = state([repo({ refs: [] })], { top: [{ label: 'Fetch All' }, { label: '', separator: true }] });
    expect(shape(rows(noRefs))).toEqual(['action:Fetch All']);
  });
});

// Equivalent fixture and ordering from vs-idea-gittool test/branchActions.test.ts.
it('renders the complete grouped fixture with indentation and searches actions', () => {
  const s = state(
    [
      repo({
        root: '/r',
        name: 'r',
        recent: ['dev'],
        refs: [
          ref('pgs/prompt_opt', 'local', { current: true }),
          ref('pgs/antispam'),
          ref('dev', 'local', { favorite: true }),
          ref('origin/dev', 'remote', { remote: 'origin' }),
          ref('v1', 'tag'),
        ],
      }),
    ],
    {
      top: [
        { label: 'Update Project…' },
        { label: 'Commit…' },
        { label: 'Push…' },
        { label: '', separator: true },
        { label: 'New Branch…' },
        { label: 'Checkout Tag or Revision…' },
      ],
    },
    { groupByDirectory: true, groupByRepository: true, syncControl: true },
  );
  const text = rows(s).map((r) =>
    r.kind === 'separator'
      ? '—'
      : r.kind === 'action'
        ? r.item.label
        : r.kind === 'empty'
          ? r.label
          : `${'  '.repeat(r.depth)}${r.label}`,
  );
  expect(text).toEqual([
    'Update Project…',
    'Commit…',
    'Push…',
    '—',
    'New Branch…',
    'Checkout Tag or Revision…',
    '—',
    'Recent',
    '  dev',
    'Local',
    '  pgs',
    '    prompt_opt',
    '    antispam',
    '  dev',
    'Remote',
    '  origin',
    '    dev',
    'Tags',
    '  v1',
  ]);
  const found = rows(s, 'anti', { 'local|dir:pgs': false }).filter((r) => r.kind === 'branch');
  expect(found).toHaveLength(1);
  expect(found[0].kind === 'branch' && found[0].match).toEqual([0, 1, 2, 3]);
  expect(rows(s, 'push').some((r) => r.kind === 'action' && r.item.label === 'Push…')).toBe(true);
});

it('sorts complete version names numerically including suffixes and leading zeros', () => {
  const names = ['3.2.0.0-dev', '3.10.0.0-release', '3.1.1.0-qa', '3.10.0.0-dev', '2.5.0.0-release', '3.1.0.0-dev'];
  expect(names.sort(compareRefNames)).toEqual([
    '2.5.0.0-release',
    '3.1.0.0-dev',
    '3.1.1.0-qa',
    '3.2.0.0-dev',
    '3.10.0.0-dev',
    '3.10.0.0-release',
  ]);
  expect(compareRefNames('v02', 'v2')).toBe(0);
  expect(compareRefNames('v2-rc1', 'v2-rc10')).toBeLessThan(0);
});
