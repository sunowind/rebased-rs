import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { GraphEdge, LogInit, LogOptions, RowData, RowsResult } from '../../types/bindings';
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
const titles = ['merge', 'main-04', 'main-03', 'main-02', 'main-01', 'side-04', 'side-03', 'side-02', 'side-01', 'base'];
const date = [...hashIds];
const topo = [0, 5, 6, 7, 8, 1, 2, 3, 4, 9];
const firstParent = [0, 1, 2, 3, 4, 9];
const noMerges = [1, 2, 3, 4, 5, 6, 7, 8, 9];
const collapsed = [0, 1, 4, 5, 8, 9];

const line: GraphEdge = { fromLane: 0, toLane: 0, fromY: 0, toY: 2, color: 0 };
const through = { ...line, fromLane: 1, toLane: 1, color: 1 };
const stub: GraphEdge = { ...through, toY: 1, arrow: 'down', jump: sha(5) };

function rows(sequence: number[], longEdges: boolean): RowData[] {
  return sequence.map(n => ({
    h: sha(n), p: parents[n].map(sha), s: titles[n],
    an: 'Fixture Author', ae: 'qa@example.invalid', at: 1_600_000_000 + n,
    cn: 'Fixture Committer', ct: 1_700_000_000 - n,
    refs: n === 5 ? ['refs/tags/side-tag'] : [], b: true,
    g: {
      lane: 0, color: 0, width: 2,
      // A compact wire representation of the through-lane and jump stubs
      // the host emits for a long merge edge.
      edges: n === 3 ? longEdges ? [line, through] : [line]
        : n === 1 ? longEdges ? [line, through] : [line, stub] : [line],
    },
  }));
}

const initial: LogInit = {
  tabId: 'graph-tab', mode: 'log', title: 'Log', multi: false, root: '/fixture',
  repos: [{ root: '/fixture', name: 'fixture', head: { branch: 'main', hash: sha(0), detached: false, operation: 'none' }, color: 0 }],
  head: { branch: 'main', hash: sha(0), detached: false, operation: 'none' },
  refs: [{ fullName: 'refs/tags/side-tag', name: 'side-tag', type: 'tag', hash: sha(5) }],
  filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
  options: { sort: 'date', firstParent: false },
  settings: {
    showBranches: false, columns: { author: true, date: true, hash: true, signature: false },
    columnWidths: { author: 120, date: 120, hash: 90, signature: 40 },
    compactRefs: true, showTagNames: true, showLongEdges: true, preferCommitDate: false, refsOnLeft: false,
    showDetails: false, showRootNames: false, highlightMyCommits: false, highlightMergeCommits: false, highlightCurrentBranch: false,
    changesGroupByDirectory: true, changesGroupByRepository: true, showOnlyAffectedChanges: false,
    showDiffPreview: false, diffPreviewLocation: 'bottom', diffUnified: false, diffCollapseUnchanged: true, diffPreviewSize: 200,
    branchesGroupByDirectory: true, branchesGroupByRepository: true, branchesShowTags: true,
    branchesSingleClickFilter: false, branchesSingleClickNavigate: false, showMyBranches: false, rightWidth: 400, branchesWidth: 260,
  },
  me: { name: 'Fixture Author', email: 'qa@example.invalid' },
};

async function open() {
  let order = date;
  let longEdges = true;
  let gen = 1;
  rpcTransport.reply('logTabCall', ({ method, params }: Record<string, unknown>) => {
    const query = params as Record<string, unknown>;
    if (method === 'rows') return { start: 0, rows: rows(order, longEdges), total: order.length, done: true, gen } satisfies RowsResult;
    if (method === 'setOptions') {
      const opt = query.options as LogOptions;
      order = opt.collapseLinear ? collapsed : opt.noMerges ? noMerges : opt.firstParent ? firstParent : opt.sort === 'topo' ? topo : date;
      return { total: order.length, done: true, gen: ++gen };
    }
    if (method === 'setSettings') {
      longEdges = !!(query.patch as { showLongEdges: boolean }).showLongEdges;
      return undefined;
    }
    if (method === 'details') return {};
    throw new Error(`Unexpected Log method: ${method}`);
  });
  const s = createLogStore(initial.tabId, initial, {});
  store = s;
  await s.start();
  render(<LogStoreContext.Provider value={s}><FilterBar onGoTo={vi.fn()} /><LogTable /></LogStoreContext.Provider>);
  return s;
}

const openMenu = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
const menuItem = (name: string) => screen.getByRole('menuitem', { name });
const choose = async (name: string, menu = 'Graph Options') => {
  openMenu(menu);
  await act(async () => { fireEvent.click(menuItem(name)); });
};
const expectRows = (ids: number[]) => waitFor(() => {
  expect(Array.from(screen.getByRole('grid').querySelectorAll('.log-row .hash'), el => el.textContent)).toEqual(ids.map(id => sha(id).slice(0, 8)));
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
  await act(async () => { fireEvent.click(menuItem('Collapse Linear Branches')); });
  await expectRows(collapsed);
  openMenu('Graph Options');
  expect(menuItem('Collapse Linear Branches').getAttribute('aria-disabled')).toBe('true');
  expect(menuItem('Expand Linear Branches').getAttribute('aria-disabled')).toBeNull();
  await act(async () => { fireEvent.click(menuItem('Expand Linear Branches')); });
  await expectRows(date);
});

it('switches real SVG graph rows between through-line and jump stub without changing selected SHA order', async () => {
  const s = await open();
  await expectRows(date);
  const graph = (subject: string) => screen.getByText(subject, { exact: true }).closest('[role="row"]')!.querySelector('svg.graph')!;
  expect(graph('main-02').querySelectorAll('line')).toHaveLength(2);
  expect(graph('main-04').querySelector('.graph-arrow')).toBeNull();
  await choose('Long Edges', 'View Options');
  await waitFor(() => {
    expect(graph('main-02').querySelectorAll('line')).toHaveLength(1);
    expect(graph('main-04').querySelector('.graph-arrow title')?.textContent).toBe('Jump to Parent');
  });
  const jump = graph('main-04').querySelector('.graph-arrow')!;
  await act(async () => { fireEvent.click(jump); });
  expect(s.selectedRows().map(row => row.h)).toEqual([sha(5)]);
  await choose('Long Edges', 'View Options');
  await waitFor(() => expect(graph('main-02').querySelectorAll('line')).toHaveLength(2));
  await expectRows(date);
  expect(s.selectedRows().map(row => row.h)).toEqual([sha(5)]);
});
