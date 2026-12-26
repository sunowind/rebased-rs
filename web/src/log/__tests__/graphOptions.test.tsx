import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { GraphEdge, LogInit, LogOptions, LogUiSettings, RowData, RowsResult } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { FilterBar } from '../filterBar';
import { createLogStore, LogStoreContext, type LogStore } from '../store';
import { LogTable } from '../table';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();
let store: LogStore | undefined;
afterEach(() => {
  store?.stop();
  store = undefined;
  closePopup();
  cleanup();
  rpcTransport.reset();
});

const sha = (n: number) => n.toString(16).padStart(8, '0') + 'c'.repeat(32);
const hashIds = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
const parents = [[1, 5], [2], [3], [4], [9], [6], [7], [8], [9], []];
const titles = [
  'merge',
  'main-04',
  'main-03',
  'main-02',
  'main-01',
  'side-04',
  'side-03',
  'side-02',
  'side-01',
  'base',
];
const date = [...hashIds];
const topo = [0, 5, 6, 7, 8, 1, 2, 3, 4, 9];
const firstParent = [0, 1, 2, 3, 4, 9];
const noMerges = [1, 2, 3, 4, 5, 6, 7, 8, 9];
const collapsed = [0, 1, 4, 5, 8, 9];

const line: GraphEdge = { fromLane: 0, toLane: 0, fromY: 0, toY: 2, color: 0 };
const through = { ...line, fromLane: 1, toLane: 1, color: 1 };
const stub: GraphEdge = { ...through, toY: 1, arrow: 'down', jump: sha(5) };

function rows(sequence: number[], longEdges: boolean): RowData[] {
  return sequence.map((n) => ({
    h: sha(n),
    p: parents[n].map(sha),
    s: titles[n],
    an: 'Fixture Author',
    ae: 'qa@example.invalid',
    at: 1_600_000_000 + n,
    cn: 'Fixture Committer',
    ct: 1_700_000_000 - n,
    refs:
      n === 5
        ? ['refs/tags/side-tag']
        : n === 0
          ? ['HEAD', 'refs/heads/main', 'refs/remotes/origin/main', 'refs/tags/v1', 'refs/tags/v2']
          : [],
    b: true,
    g: {
      lane: 0,
      color: 0,
      width: 2,
      // A compact wire representation of the through-lane and jump stubs
      // the host emits for a long merge edge.
      edges:
        n === 3
          ? longEdges
            ? [line, through]
            : [line]
          : n === 1
            ? longEdges
              ? [line, through]
              : [line, stub]
            : [line],
    },
  }));
}

const initial: LogInit = {
  tabId: 'graph-tab',
  mode: 'log',
  title: 'Log',
  multi: false,
  root: '/fixture',
  repos: [
    {
      root: '/fixture',
      name: 'fixture',
      head: { branch: 'main', hash: sha(0), detached: false, operation: 'none' },
      color: 0,
    },
  ],
  head: { branch: 'main', hash: sha(0), detached: false, operation: 'none' },
  refs: [{ fullName: 'refs/tags/side-tag', name: 'side-tag', type: 'tag', hash: sha(5) }],
  filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
  options: { sort: 'date', firstParent: false },
  settings: {
    showBranches: false,
    columns: { author: true, date: true, hash: true, signature: false },
    columnWidths: { author: 120, date: 120, hash: 90, signature: 40 },
    compactRefs: true,
    showTagNames: true,
    showLongEdges: true,
    preferCommitDate: false,
    refsOnLeft: false,
    showDetails: false,
    showRootNames: false,
    highlightMyCommits: false,
    highlightMergeCommits: false,
    highlightCurrentBranch: false,
    changesGroupByDirectory: true,
    changesGroupByRepository: true,
    showOnlyAffectedChanges: false,
    showDiffPreview: false,
    diffPreviewLocation: 'bottom',
    diffUnified: false,
    diffCollapseUnchanged: true,
    diffPreviewSize: 200,
    branchesGroupByDirectory: true,
    branchesGroupByRepository: true,
    branchesShowTags: true,
    branchesSingleClickFilter: false,
    branchesSingleClickNavigate: false,
    showMyBranches: false,
    rightWidth: 400,
    branchesWidth: 260,
  },
  me: { name: 'Fixture Author', email: 'qa@example.invalid' },
};

async function open(
  init: LogInit = initial,
  picked: Promise<{ nonPicked: string[] }> | { nonPicked: string[] } = { nonPicked: [sha(5)] },
  persist?: (patch: Partial<LogUiSettings>) => void,
) {
  let order = date;
  let longEdges = true;
  let gen = 1;
  rpcTransport.reply('logTabCall', ({ method, params }: Record<string, unknown>) => {
    const query = params as Record<string, unknown>;
    if (method === 'rows')
      return { start: 0, rows: rows(order, longEdges), total: order.length, done: true, gen } satisfies RowsResult;
    if (method === 'setOptions') {
      const opt = query.options as LogOptions;
      order = opt.collapseLinear
        ? collapsed
        : opt.noMerges
          ? noMerges
          : opt.firstParent
            ? firstParent
            : opt.sort === 'topo'
              ? topo
              : date;
      return { total: order.length, done: true, gen: ++gen };
    }
    if (method === 'setSettings') {
      const patch = query.patch as Partial<LogUiSettings>;
      longEdges = patch.showLongEdges ?? longEdges;
      persist?.(patch);
      return undefined;
    }
    if (method === 'setFilters') {
      order = [5, 6, 8, 9];
      return { total: order.length, done: true, gen: ++gen, title: 'Comparison' };
    }
    if (method === 'cherryPicked') return picked;
    if (method === 'details') return {};
    throw new Error(`Unexpected Log method: ${method}`);
  });
  const s = createLogStore(init.tabId, init, {});
  store = s;
  await s.start();
  render(
    <LogStoreContext.Provider value={s}>
      <FilterBar onGoTo={vi.fn()} />
      <LogTable />
    </LogStoreContext.Provider>,
  );
  return s;
}

const openMenu = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
const menuItem = (name: string) => screen.getByRole('menuitem', { name });
const choose = async (name: string, menu = 'Graph Options') => {
  openMenu(menu);
  await act(async () => {
    fireEvent.click(menuItem(name));
  });
};
const expectRows = (ids: number[]) =>
  waitFor(() => {
    expect(Array.from(screen.getByRole('grid').querySelectorAll('.log-row .hash'), (el) => el.textContent)).toEqual(
      ids.map((id) => sha(id).slice(0, 8)),
    );
  });

it('projects exact visible SHAs through Commit Date, Topology, First Parent and No Merges', async () => {
  await open();
  await expectRows(date);
  await choose('Topologically');
  await expectRows(topo);
  await choose('By Commit Date');
  await expectRows(date);
  await choose('First Parent');
  await expectRows(firstParent);
  expect(screen.queryByText('side-04')).toBeNull();
  await choose('First Parent');
  await expectRows(date);
  await choose('No Merges');
  await expectRows(noMerges);
  expect(screen.queryByText('merge', { exact: true })).toBeNull();
  expect(screen.getByText('side-tag')).toBeTruthy();
});

it('collapses only the supplied linear interiors and can restore the same order without duplicates', async () => {
  await open();
  await expectRows(date);
  openMenu('Graph Options');
  expect(menuItem('Expand Linear Branches').getAttribute('aria-disabled')).toBe('true');
  await act(async () => {
    fireEvent.click(menuItem('Collapse Linear Branches'));
  });
  await expectRows(collapsed);
  openMenu('Graph Options');
  expect(menuItem('Collapse Linear Branches').getAttribute('aria-disabled')).toBe('true');
  expect(menuItem('Expand Linear Branches').getAttribute('aria-disabled')).toBeNull();
  await act(async () => {
    fireEvent.click(menuItem('Expand Linear Branches'));
  });
  await expectRows(date);
});

it('switches real SVG graph rows between through-line and jump stub without changing selected SHA order', async () => {
  const s = await open();
  await expectRows(date);
  const graph = (subject: string) =>
    screen.getByText(subject, { exact: true }).closest('[role="row"]')!.querySelector('svg.log-graph')!;
  expect(graph('main-02').querySelectorAll('line')).toHaveLength(2);
  expect(graph('main-04').querySelector('.graph-arrow')).toBeNull();
  await choose('Long Edges', 'View Options');
  await waitFor(() => {
    expect(graph('main-02').querySelectorAll('line')).toHaveLength(1);
    expect(graph('main-04').querySelector('.graph-arrow title')?.textContent).toBe('Jump to Parent');
  });
  const jump = graph('main-04').querySelector('.graph-arrow')!;
  await act(async () => {
    fireEvent.click(jump);
  });
  expect(s.selectedRows().map((row) => row.h)).toEqual([sha(5)]);
  await choose('Long Edges', 'View Options');
  await waitFor(() => expect(graph('main-02').querySelectorAll('line')).toHaveLength(2));
  await expectRows(date);
  expect(s.selectedRows().map((row) => row.h)).toEqual([sha(5)]);
});

it.each([true, false])(
  'toggles tag names but keeps tag markers, tooltips and branches (compact: %s)',
  async (compact) => {
    const s = await open();
    await expectRows(date);
    if (!compact) await choose('Compact References View', 'View Options');
    const row = (id: number) => screen.getByText(titles[id], { exact: true }).closest('[role=row]')!;
    const tags = (id: number) =>
      Array.from(row(id).querySelectorAll('.ref-icon.tag'), (marker) => {
        const label = marker.closest('.ref-label')!;
        return [label.textContent, label.getAttribute('data-tip')];
      });
    const branches = () =>
      Array.from(row(0).querySelectorAll('.ref-label'))
        .filter((label) => !label.querySelector('.tag'))
        .map((label) => label.textContent);
    const expectedBranches = compact ? ['origin & main'] : ['main', 'origin/main'];
    const expectShown = () => {
      expect(tags(0)).toEqual([
        ['v1', 'v1'],
        ['v2', 'v2'],
      ]);
      expect(tags(5)).toEqual([['side-tag', 'side-tag']]);
      expect(branches()).toEqual(expectedBranches);
    };
    expectShown();
    fireEvent.mouseDown(row(5));
    await choose('Tag Names', 'View Options');
    expect(tags(0)).toEqual([['', 'v1, v2']]);
    expect(tags(5)).toEqual([['', 'side-tag']]);
    expect(screen.getByRole('img', { name: 'v1, v2' })).toBeTruthy();
    expect(screen.getByRole('img', { name: 'side-tag' })).toBeTruthy();
    expect(branches()).toEqual(expectedBranches);
    await choose('Tag Names', 'View Options');
    expectShown();
    await expectRows(date);
    expect(s.selectedRows().map((r) => r.h)).toEqual([sha(5)]);
    const patches = rpcTransport
      .callsOf('logTabCall')
      .filter((c) => c.params.method === 'setSettings')
      .map((c) => c.params.params);
    expect(patches.slice(-2)).toEqual([{ patch: { showTagNames: false } }, { patch: { showTagNames: true } }]);
  },
);

const comparisonRef = { fullName: 'refs/heads/compare', name: 'compare', type: 'local', hash: sha(5) } as const;
const comparisonInit = {
  ...initial,
  refs: [comparisonRef, { ...comparisonRef, fullName: 'refs/tags/compare', type: 'tag' as const, hash: sha(1) }],
  filters: { ...initial.filters, users: ['Fixture Author'] },
};
const graphCall = (method: string) =>
  rpcTransport
    .callsOf('logTabCall')
    .filter((c) => c.params.method === method)
    .map((c) => c.params.params);

it('C03.20 selects the exact source branch and dims only the expected source rows', async () => {
  await open(comparisonInit);
  await choose('Not Cherry-Picked Commits', 'View Options');
  await act(async () => {
    fireEvent.click(menuItem('compare'));
  });
  await expectRows([5, 6, 8, 9]);
  expect(graphCall('setFilters')).toEqual([
    { filters: { ...comparisonInit.filters, branches: ['refs/heads/compare'] } },
  ]);
  expect(graphCall('cherryPicked')).toEqual([{ branch: 'refs/heads/compare' }]);
  const dim = (name: string) => screen.getByText(name, { exact: true }).closest('.log-row')?.classList.contains('dim');
  await waitFor(() => {
    expect(dim('side-04')).toBe(false);
    expect(dim('side-03')).toBe(true);
    expect(dim('side-01')).toBe(true);
  });
  await choose('Not Cherry-Picked Commits', 'View Options');
  expect(dim('side-03')).toBe(false);
  expect(graphCall('cherryPicked')).toHaveLength(1);
});

it('C03.20 cannot compare from a detached current HEAD', async () => {
  await open({ ...comparisonInit, head: { ...comparisonInit.head, detached: true, branch: null } });
  openMenu('View Options');
  const item = menuItem('Not Cherry-Picked Commits');
  expect(item.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(item);
  expect(screen.queryByRole('menuitem', { name: 'compare' })).toBeNull();
  expect(graphCall('cherryPicked')).toHaveLength(0);
});

it('C03.08/.12: toggling compact and left independently preserves refs, SHA order and persisted representation', async () => {
  let saved = initial.settings;
  const persist = (patch: Partial<LogUiSettings>) => {
    saved = { ...saved, ...patch };
  };
  let s = await open(initial, undefined, persist);
  const row = (id: number) => screen.getByText(titles[id], { exact: true }).closest('[role=row]')!;
  const assertsRefs = (isCompact: boolean, isLeft: boolean) => {
    const subject = row(0).querySelector('.log-cell.subject')!;
    const text = subject.querySelector('.subject-text')!;
    expect(subject.querySelectorAll('.log-refs')).toHaveLength(1);
    const refs = subject.querySelector('.log-refs')!;
    expect(refs.classList.contains('left')).toBe(isLeft);
    expect([...subject.children].indexOf(refs) < [...subject.children].indexOf(text)).toBe(isLeft);
    const labels = [...refs.querySelectorAll('.ref-label')].map((node) => [
      node.textContent,
      node.getAttribute('data-tip'),
    ]);
    expect(labels).toEqual(
      isCompact
        ? [
            ['origin & main', 'main, origin/main'],
            ['v1', 'v1'],
            ['v2', 'v2'],
          ]
        : [
            ['main', 'main'],
            ['origin/main', 'origin/main'],
            ['v1', 'v1'],
            ['v2', 'v2'],
          ],
    );
    expect(row(5).querySelector('.ref-label')?.getAttribute('data-tip')).toBe('side-tag');
  };
  await expectRows(date);
  fireEvent.mouseDown(row(5));
  assertsRefs(true, false);
  await choose('Compact References View', 'View Options');
  assertsRefs(false, false);
  await choose('References on the Left', 'View Options');
  assertsRefs(false, true);
  await expectRows(date);
  expect(s.selectedRows().map((r) => r.h)).toEqual([sha(5)]);
  expect(graphCall('setSettings')).toEqual([{ patch: { compactRefs: false } }, { patch: { refsOnLeft: true } }]);

  s.stop();
  cleanup();
  s = await open({ ...initial, settings: saved }, undefined, persist);
  assertsRefs(false, true);
  await choose('Compact References View', 'View Options');
  assertsRefs(true, true);
  await choose('References on the Left', 'View Options');
  assertsRefs(true, false);
  await expectRows(date);
  expect(graphCall('setSettings').slice(-2)).toEqual([
    { patch: { compactRefs: true } },
    { patch: { refsOnLeft: false } },
  ]);
  expect(graphCall('setOptions')).toEqual([]);
});
