// Filter bar of a log tab (web/src/log/filterBar.tsx): the debounced text filter with Regex / Match
// Case toggles, the Branch / User / Date / Paths filter chips with their popover pickers (Plan 01
// replaced the host prompts with anchored popovers), the active-chip text and its clear button, and
// the history-mode toolbar.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LogFilters, LogInit, LogUiSettings, RowsResult } from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { closePopup } from '../../lib/menu';
import { FilterBar } from '../filterBar';
import { LogTable } from '../table';
import { createLogStore, LogStoreContext, type LogStore, type LogStoreCallbacks } from '../store';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

// `commands.logTabCall` is the single typed bridge for the dynamic LogService methods; keep the
// original method names in the tests by dispatching on `params.method`. Dedicated commands are
// asserted under their camelCase command names.
const dedicated: Record<string, string> = { action: 'logAction', openDiff: 'logOpenDiff', openBlame: 'logOpenBlame', pickPaths: 'logPickPaths' };
const methodReplies = new Map<string, (p: Record<string, unknown>) => unknown>();
const reply = (method: string, value: unknown | ((p: Record<string, unknown>) => unknown)) => {
  const handler = typeof value === 'function' ? (value as (p: Record<string, unknown>) => unknown) : () => value;
  if (dedicated[method]) rpcTransport.reply(dedicated[method], handler);
  else methodReplies.set(method, handler);
};
const callsOf = (method: string) =>
  dedicated[method] ? rpcTransport.callsOf(dedicated[method]) : rpcTransport.callsOf('logTabCall').filter(c => c.params.method === method);
const last = (method: string) => callsOf(method).pop();
const paramsOf = (method: string) => {
  const c = last(method);
  if (!c) throw new Error(`no call for "${method}"`);
  return (dedicated[method] ? c.params : (c.params.params ?? {})) as Record<string, unknown>;
};
const installTabCall = () => {
  methodReplies.clear();
  rpcTransport.reply('logTabCall', (p: Record<string, unknown>) => {
    const h = methodReplies.get(String(p.method));
    if (!h) return Promise.reject(new Error(`unexpected logTabCall ${String(p.method)}`));
    return h((p.params ?? {}) as Record<string, unknown>);
  });
};


installDomShims();

const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

const settings: LogUiSettings = {
  showBranches: true,
  columns: { author: true, date: true, hash: true, signature: false },
  columnWidths: { author: 120, date: 120, hash: 90, signature: 40 },
  compactRefs: true,
  showTagNames: true,
  showLongEdges: true,
  preferCommitDate: false,
  refsOnLeft: false,
  showDetails: false,
  showRootNames: false,
  highlightMyCommits: true,
  highlightMergeCommits: true,
  highlightCurrentBranch: true,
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
};

const filters = (patch: Partial<LogFilters> = {}): LogFilters => ({
  branches: [],
  users: [],
  paths: [],
  text: '',
  regex: false,
  matchCase: false,
  ...patch,
});

// Matching author, path and branch from the real Git date/text query fixture.
const filtered = { branches: ['main'], users: ['Test'], paths: ['a.txt'] };

const init = (patch: Partial<LogInit> = {}): LogInit => ({
  tabId: 't1',
  mode: 'log',
  title: 'Log',
  repos: [{ root: '/repo', name: 'rebased', head: { branch: 'main', detached: false, operation: 'none' }, color: 1 }],
  multi: false,
  root: '/repo',
  refs: [
    { fullName: 'refs/heads/main', name: 'main', type: 'local', hash: hash(0), current: true },
    { fullName: 'refs/heads/feature/x', name: 'feature/x', type: 'local', hash: hash(1) },
    { fullName: 'refs/remotes/origin/main', name: 'origin/main', type: 'remote', hash: hash(0), remote: 'origin' },
  ],
  head: { branch: 'main', hash: hash(0), detached: false, operation: 'none' },
  filters: filters(),
  options: { sort: 'date', firstParent: false },
  settings,
  me: { name: 'Jane Doe', email: 'jane@example.com' },
  ...patch,
});

let store: LogStore | undefined;

const create = (patch: Partial<LogInit> = {}, cb: LogStoreCallbacks = {}) => {
  store = createLogStore('t1', init(patch), cb);
  return store;
};

const renderBar = (s: LogStore, onGoTo = vi.fn()) => render(
  <LogStoreContext.Provider value={s}>
    <FilterBar onGoTo={onGoTo} />
  </LogStoreContext.Provider>,
);

const searchInput = () => screen.getByPlaceholderText('Text or hash') as HTMLInputElement;
/** The active (value) state of a filter chip row. */
const activeChip = (el: Element | null) => el?.closest('.filter-chip')?.classList.contains('active');
const chip = (name: string) => screen.getByRole('button', { name });

/** The applied filters of the last `setFilters` call. */
const applied = () => paramsOf('setFilters').filters as LogFilters;

beforeEach(() => {
  rpcTransport.reset();
  installTabCall();
  reply('rows', () => ({ start: 0, rows: [], total: 0, done: true, gen: 1 } satisfies RowsResult));
  reply('setFilters', { total: 0, done: true, title: 'Filtered', gen: 2 });
  reply('authors', ['Jane Doe <jane@example.com>', 'John Roe <john@example.com>']);
  reply('pickPaths', ['src/log']);
});

afterEach(() => {
  closePopup();
  cleanup();
  store?.stop();
  store = undefined;
});

describe('FilterBar: text filter', () => {
  it('applies the text filter on Enter', async () => {
    const s = create();
    renderBar(s);
    fireEvent.input(searchInput(), { target: { value: 'login' } });
    fireEvent.keyDown(searchInput(), { key: 'Enter' });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual(filters({ text: 'login' }));
    expect(s.filters.text).toBe('login');
  });

  it('clears the text filter with the inline clear button', async () => {
    const s = create({ filters: filters({ text: 'login' }) });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual(filters({ text: '' }));
  });

  it('toggles Regex and Match Case through the inline buttons', async () => {
    const before = filters({ ...filtered, text: '^Fix [0-9]+$', since: 1_704_067_200, until: 1_704_585_599 });
    const s = create({ filters: before });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Regex' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual({ ...before, regex: true });
    expect(screen.getByRole('button', { name: 'Regex' }).getAttribute('aria-pressed')).toBe('true');

    fireEvent.click(screen.getByRole('button', { name: 'Match Case' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(2));
    expect(applied()).toEqual({ ...before, regex: true, matchCase: true });
    expect(screen.getByRole('button', { name: 'Match Case' }).getAttribute('aria-pressed')).toBe('true');
    expect(searchInput().value).toBe('^Fix [0-9]+$');
  });

  it('Escape clears an applied query and moves the focus to the table otherwise', async () => {
    const s = create({ filters: filters({ text: 'login' }) });
    renderBar(s);
    // The table lives under the tab container that focusLogTable() looks up.
    const tab = document.createElement('div');
    tab.id = 'log-tab-t1';
    const table = document.createElement('div');
    table.className = 'log-table';
    tab.appendChild(table);
    document.body.appendChild(tab);
    const focus = vi.spyOn(table, 'focus');

    fireEvent.keyDown(searchInput(), { key: 'Escape' });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied().text).toBe('');
    expect(focus).not.toHaveBeenCalled();

    fireEvent.keyDown(searchInput(), { key: 'Escape' });
    expect(focus).toHaveBeenCalled();
    tab.remove();
  });
});

describe('FilterBar: branch chip', () => {
  it('lists the local / remote refs and applies the picked branch from the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('Branch')); });

    const menu = screen.getByRole('menu');
    expect(within(menu).getByRole('menuitem', { name: 'HEAD' })).toBeTruthy();
    expect(within(menu).getByRole('menuitem', { name: 'Local' })).toBeTruthy();

    await act(async () => { fireEvent.click(within(menu).getByRole('menuitem', { name: 'Select…' })); });
    const list = screen.getByRole('listbox', { name: 'Filter by Branch' });
    const option = within(list).getByRole('option', { name: /feature\/x/ });
    await act(async () => { fireEvent.click(option); });
    expect(option.getAttribute('aria-selected')).toBe('true');

    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'OK' })); });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied().branches).toEqual(['feature/x']);
    // The menu is closed and the chip shows the active value with a clear button.
    expect(screen.queryByRole('menu')).toBeNull();
    await waitFor(() => expect(activeChip(screen.getByText('feature/x', { exact: false })), 'chip value').toBeTruthy());
    expect(document.querySelector('.filter-chip.active')?.textContent).toContain('feature/x');
  });

  it('filters the branch list by the search box of the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('Branch')); });
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' })); });

    fireEvent.input(within(screen.getByRole('listbox', { name: 'Filter by Branch' }).parentElement as HTMLElement).getByPlaceholderText('Text or hash'), {
      target: { value: 'origin' },
    });
    const list = screen.getByRole('listbox', { name: 'Filter by Branch' });
    expect(within(list).getAllByRole('option')).toHaveLength(1);
    expect(within(list).getByRole('option', { name: /origin\/main/ })).toBeTruthy();
  });

  it('picks HEAD straight from the menu', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('Branch')); });
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: 'HEAD' })); });
    await waitFor(() => expect(applied().branches).toEqual(['HEAD']));
  });

  it('clears the branch filter from the chip', async () => {
    const s = create({ filters: filters({ branches: ['main'] }) });
    const { container } = renderBar(s);
    const active = container.querySelector('.filter-chip.active')!;
    await act(async () => { fireEvent.click(within(active as HTMLElement).getByRole('button', { name: 'Clear' })); });
    await waitFor(() => expect(applied().branches).toEqual([]));
  });
});

describe('FilterBar: user chip', () => {
  it('lists the authors of the log and applies the picked user', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('User')); });
    await waitFor(() => expect(screen.getByRole('menuitem', { name: /John Roe/ })).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: /John Roe/ })); });
    await waitFor(() => expect(applied().users).toEqual(['John Roe']));
  });

  it('accepts a comma separated list in the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('User')); });
    await waitFor(() => expect(screen.getByRole('menuitem', { name: 'Select…' })).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' })); });

    const input = screen.getByPlaceholderText('me, Jane Doe');
    fireEvent.input(input, { target: { value: ' Jane , John,  ' } });
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'OK' })); });
    await waitFor(() => expect(applied().users).toEqual(['Jane', 'John']));
  });
});

describe('FilterBar: date chip', () => {
  it.each([
    ['Last 24 hours', 1_704_585_600],
    ['Last 7 days', 1_704_067_200],
  ] as const)('applies the exact %s boundary and drops an old end date', async (label, since) => {
    const clock = vi.spyOn(Date, 'now').mockReturnValue(1_704_672_000_999);
    try {
      renderBar(create({ filters: filters({ ...filtered, until: 1_700_000_000 }) }));
      await act(async () => { fireEvent.click(screen.getByRole('button', { name: /^Date:/ })); });
      await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: label })); });
      expect(callsOf('setFilters')).toHaveLength(1);
      expect(applied()).toEqual(filters({ ...filtered, since }));
      expect(screen.getByText(label)).toBeTruthy();
    } finally {
      clock.mockRestore();
    }
  });

  it('applies a since / until range and rejects an inverted one', async () => {
    const s = create({ filters: filters(filtered) });
    renderBar(s);
    await act(async () => { fireEvent.click(chip('Date')); });
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' })); });

    const [since, until] = screen.getAllByDisplayValue('') as HTMLInputElement[];
    fireEvent.input(since, { target: { value: '2024-01-01' } });
    fireEvent.input(until, { target: { value: '2023-12-31' } });
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'OK' })); });
    expect(screen.getByText('The start date is after the end date')).toBeTruthy();
    expect(callsOf('setFilters')).toHaveLength(0);

    fireEvent.input(until, { target: { value: '2024-01-06' } });
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'OK' })); });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    const expectedSince = Math.floor(new Date(2024, 0, 1).getTime() / 1000);
    const expectedUntil = Math.floor(new Date(2024, 0, 6, 23, 59, 59).getTime() / 1000);
    expect(applied()).toEqual(filters({ ...filtered, since: expectedSince, until: expectedUntil }));
  });

  it('discards both custom date edits on Cancel without reloading or changing the chip', async () => {
    const before = filters({
      ...filtered,
      since: new Date(2024, 0, 1).getTime() / 1000,
      until: new Date(2024, 0, 6, 23, 59, 59).getTime() / 1000,
    });
    const s = create({ filters: before });
    renderBar(s);
    const dateChip = () => screen.getByRole('button', { name: /^Date:/ });
    const label = dateChip().textContent;
    fireEvent.click(dateChip());
    fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    fireEvent.input(screen.getByDisplayValue('2024-01-01'), { target: { value: '2024-05-02' } });
    fireEvent.input(screen.getByDisplayValue('2024-01-06'), { target: { value: '2024-05-03' } });
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByDisplayValue('2024-05-02')).toBeNull();
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(callsOf('rows')).toHaveLength(0);
    expect(s.filters).toEqual(before);
    expect(dateChip().textContent).toBe(label);
  });

  it('clears only the date range, leaving all other active chips in place', async () => {
    const s = create({ filters: filters({ ...filtered, since: 1_704_067_200, until: 1_704_585_599 }) });
    renderBar(s);
    const dateChip = screen.getByRole('button', { name: /^Date:/ });
    await act(async () => { fireEvent.click(within(dateChip).getByRole('button', { name: 'Clear' })); });
    expect(applied()).toEqual(filters(filtered));
    expect(activeChip(chip('Date'))).toBe(false);
    for (const value of ['main', 'Test', 'a.txt']) expect(activeChip(screen.getByText(value))).toBe(true);
  });
});

describe('FilterBar: paths chip', () => {
  it('applies the paths picked on the host and shows them on the chip', async () => {
    const s = create();
    renderBar(s);
    await act(async () => { fireEvent.click(chip('Paths')); });
    await act(async () => { fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' })); });
    await waitFor(() => expect(applied().paths).toEqual(['src/log']));
    await waitFor(() => expect(document.querySelector('.filter-chip.active')?.textContent).toContain('src/log'));
  });

  it('shows a path as its short name and the roots of a multi-root log by repository name', () => {
    const s = create({
      multi: true,
      repos: [
        { root: '/repo', name: 'rebased', head: { branch: 'main', detached: false, operation: 'none' }, color: 1 },
        { root: '/other', name: 'other', head: { branch: 'main', detached: false, operation: 'none' }, color: 2 },
      ],
      filters: filters({ paths: ['/repo/src/log/filterBar.tsx'], roots: ['/other'] }),
    });
    renderBar(s);
    const active = document.querySelector('.filter-chip.active');
    expect(active?.textContent).toContain('other');
    expect(active?.textContent).toContain('filterBar.tsx');
  });
});

describe('empty log: Reset filters', () => {
  it.each<[string, Partial<LogFilters>]>([
    ['roots only', {}],
    ['roots and other predicates', { branches: ['main'], users: ['John'], paths: ['a.txt'], text: 'missing', since: 1, until: 2 }],
  ])('restores commits outside the selected roots (%s)', async (_, patch) => {
    const s = create({
      multi: true,
      repos: [
        ...init().repos,
        { root: '/other', name: 'other', head: { branch: 'main', detached: false, operation: 'none' }, color: 2 },
      ],
      filters: filters({ ...patch, roots: ['/other'], regex: true, matchCase: true }),
    });
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    expect(activeChip(screen.getByText(/other/))).toBe(true);
    expect(screen.queryByRole('button', { name: 'Commit local changes' })).toBeNull();
    // Only the previously hidden repository has a commit.
    reply('setFilters', { total: 1, done: true, title: 'Log', gen: 2 });
    reply('rows', {
      start: 0, total: 1, done: true, gen: 2,
      rows: [{
        h: hash(0), p: [], s: 'Previously hidden commit', r: 0, b: true, refs: [],
        an: 'Jane', ae: 'jane@example.com', cn: 'Jane', at: 1700000000, ct: 1700000000,
        g: { lane: 0, color: 0, edges: [], width: 1 },
      }],
    } satisfies RowsResult);

    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Reset filters' })); });
    expect(applied()).toEqual(filters({ roots: [], regex: true, matchCase: true }));
    expect(document.querySelector('.filter-chip.active')).toBeNull();
    expect(searchInput().value).toBe('');
    expect(await within(screen.getByRole('grid')).findByText('Previously hidden commit')).toBeTruthy();
    expect(within(screen.getByRole('grid')).getByText(hash(0).slice(0, 8))).toBeTruthy();
    expect(s.repos.map(r => r.root)).toEqual(['/repo', '/other']);
  });
});

describe('FilterBar: history mode', () => {
  it.each(['toolbar', 'context menu'])('opens all affected files for the captured revision via %s', async entry => {
    const onOpenDiff = vi.fn();
    const s = create({ mode: 'history', filters: filters({ paths: ['a.txt'] }), settings: { ...settings, showOnlyAffectedChanges: true } }, { onOpenDiff });
    const files = [
      { root: '/repo', path: '0-sibling.txt', status: 'A' },
      { root: '/repo', path: 'a.txt', status: 'M' },
    ];
    reply('rows', {
      start: 0, total: 2, done: true, gen: 1,
      rows: ['later', 'two paths'].map((subject, i) => ({
        h: hash(i), p: [hash(i + 1)], s: subject, b: true, refs: [],
        an: 'Jane', ae: 'jane@example.com', cn: 'Jane', at: 1700000000, ct: 1700000000,
        g: { lane: 0, color: 0, edges: [], width: 1 },
      })),
    } satisfies RowsResult);
    reply('context', { refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' });
    reply('details', ({ hashes }: { hashes: string[] }) => ({
      details: [{ hash: hashes[0], parents: [hash(2)], root: '/repo' }],
      changes: files, left: hash(2), right: hashes[0],
    }));
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    const button = screen.getByRole('button', { name: 'Show All Affected Files' }) as HTMLButtonElement;
    const selected = screen.getByText('two paths');
    fireEvent.mouseDown(screen.getByText('later'), { ctrlKey: true });
    expect(button.disabled).toBe(true); // Empty.
    fireEvent.mouseDown(screen.getByText('later'));
    fireEvent.mouseDown(selected, { ctrlKey: true });
    expect(button.disabled).toBe(true); // Multiple.
    if (entry === 'context menu') {
      fireEvent.contextMenu(selected);
      const disabled = await screen.findByRole('menuitem', { name: 'Show All Affected Files' });
      expect(disabled.getAttribute('aria-disabled')).toBe('true');
      closePopup();
    }
    fireEvent.mouseDown(selected);
    expect(button.disabled).toBe(false);
    if (entry === 'toolbar') {
      fireEvent.click(button);
    } else {
      fireEvent.contextMenu(selected);
      const item = await screen.findByRole('menuitem', { name: 'Show All Affected Files' });
      await act(async () => { await s.selectIndex(0); }); // Selection changed while the menu was open.
      fireEvent.click(item);
    }
    await waitFor(() => expect(onOpenDiff).toHaveBeenCalledExactlyOnceWith(files[1], hash(2), hash(1), files));
    expect(callsOf('details').some(c => c.scope === 't1' && (c.params.params as { hashes: string[] }).hashes[0] === hash(1))).toBe(true);
    expect(callsOf('action')).toHaveLength(0);
    expect(s.settings.showOnlyAffectedChanges).toBe(true);
  });

  it.each(['closed', 'refreshed', 'reselected', 'hidden and reactivated'])('ignores a late affected files result after the tab is %s', async reason => {
    const onOpenDiff = vi.fn();
    const onError = vi.fn();
    const s = create({ mode: 'history', filters: filters({ paths: ['a.txt'] }) }, { onOpenDiff, onError });
    const request = deferred<unknown>();
    reply('details', () => request.promise);
    s.selection = new Set([hash(1)]);
    const opening = s.showAllAffectedFiles(hash(1));
    expect(paramsOf('details')).toEqual({ hashes: [hash(1)], toParents: false });
    if (reason === 'closed') s.stop();
    if (reason === 'hidden and reactivated') {
      s.setActive(false);
      s.setActive(true);
    }
    if (reason === 'refreshed') s.resetRows(0, false);
    if (reason === 'reselected') s.selection = new Set([hash(0)]);
    request.resolve({
      details: [{ hash: hash(1), parents: [hash(2)], root: '/repo' }],
      changes: [{ root: '/repo', path: 'a.txt', status: 'M' }],
      left: hash(2), right: hash(1),
    });
    await opening;
    expect(onOpenDiff).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
  });

  it('does not mix affected files from another repository into the history tab', async () => {
    const onOpenDiff = vi.fn();
    const s = create({ mode: 'history', filters: filters({ paths: ['a.txt'] }) }, { onOpenDiff });
    reply('details', {
      details: [{ hash: hash(1), parents: [hash(2)], root: '/repo' }],
      changes: [{ root: '/repo', path: 'a.txt', status: 'M' }, { root: '/other', path: 'b.txt', status: 'A' }],
      left: hash(2), right: hash(1),
    });
    await s.showAllAffectedFiles(hash(1));
    expect(onOpenDiff).not.toHaveBeenCalled();
    expect(callsOf('openDiff')).toHaveLength(0);
  });

  it('hides the commit filters and shows the history actions', () => {
    const s = create({ mode: 'history' });
    renderBar(s);
    expect(screen.queryByRole('button', { name: 'User' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Date' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Paths' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Branch' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Show in VCS Log' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Cherry-Pick' })).toBeNull();
  });
});

describe('FilterBar: toolbar actions', () => {
  it('opens a new log tab through the shell callback', async () => {
    const onNewTab = vi.fn();
    const s = create({}, { onNewTab });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Open New Git Log Tab' }));
    expect(onNewTab).toHaveBeenCalledWith(s.filters);
  });

  it('falls back to the host `newTab` action and forwards Go To', async () => {
    const onGoTo = vi.fn();
    const s = create();
    renderBar(s, onGoTo);
    fireEvent.click(screen.getByRole('button', { name: 'Open New Git Log Tab' }));
    expect(paramsOf('action')).toMatchObject({ command: 'newTab' });
    fireEvent.click(screen.getByRole('button', { name: 'Go To Hash/Branch/Tag' }));
    expect(onGoTo).toHaveBeenCalled();
  });

  it('refreshes the log from the toolbar', () => {
    const s = create();
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(callsOf('refresh')).toHaveLength(1);
  });
});
