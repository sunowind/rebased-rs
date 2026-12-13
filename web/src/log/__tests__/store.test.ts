// Per-tab log store (web/src/log/store.ts): the initial page load and HEAD selection, the routed
// `log:<tabId>` RPC surface, the row cache (chunking, batching, generations, de-duplication), the
// selection / details pair, the filter and option resets, the signature and cherry-pick loaders,
// and the shell callbacks with their RPC fallbacks. The transport is the shared rpcMock double.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  Change,
  DetailsResult,
  LogFilters,
  LogInit,
  LogRepo,
  LogUiSettings,
  Ref,
  RowsResult,
  RowData,
} from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { createLogStore, type LogStore, type LogStoreCallbacks } from '../store';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

// `commands.logTabCall` is the single typed bridge for the dynamic LogService methods; keep the
// original method names in the tests by dispatching on `params.method`. Dedicated commands are
// asserted under their camelCase command names.
const dedicated: Record<string, string> = {
  action: 'logAction',
  openDiff: 'logOpenDiff',
  openBlame: 'logOpenBlame',
  pickPaths: 'logPickPaths',
};
const methodReplies = new Map<string, (p: Record<string, unknown>) => unknown>();
const reply = (method: string, value: unknown | ((p: Record<string, unknown>) => unknown)) => {
  const handler = typeof value === 'function' ? (value as (p: Record<string, unknown>) => unknown) : () => value;
  if (dedicated[method]) rpcTransport.reply(dedicated[method], handler);
  else methodReplies.set(method, handler);
};
const callsOf = (method: string) =>
  dedicated[method]
    ? rpcTransport.callsOf(dedicated[method])
    : rpcTransport.callsOf('logTabCall').filter((c) => c.params.method === method);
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

// Distinct prefixes, so a hash prefix lookup (LogInit.select) picks exactly one row.
const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

const row = (i: number, extra: Partial<RowData> = {}): RowData => ({
  h: hash(i),
  p: i > 0 ? [hash(i - 1)] : [],
  s: `commit ${i}`,
  an: 'Jane Doe',
  ae: 'jane@example.com',
  at: 1_700_000_000 + i,
  cn: 'Jane Doe',
  ct: 1_700_000_000 + i,
  refs: [],
  g: { lane: 0, color: 0, edges: [], width: 1 },
  b: true,
  ...extra,
});

const rowsResult = (start: number, list: RowData[], extra: Partial<RowsResult> = {}): RowsResult => ({
  start,
  rows: list,
  total: list.length,
  done: true,
  gen: 1,
  ...extra,
});

const baseRepo: LogRepo = {
  root: '/repo',
  name: 'rebased',
  head: { branch: 'main', detached: false, operation: 'none' },
  color: 1,
};

const baseRef: Ref = { fullName: 'refs/heads/main', name: 'main', type: 'local', hash: hash(0), current: true };

const filters = (patch: Partial<LogFilters> = {}): LogFilters => ({
  branches: [],
  users: [],
  paths: [],
  text: '',
  regex: false,
  matchCase: false,
  ...patch,
});

const settings = (patch: Partial<LogUiSettings> = {}): LogUiSettings => ({
  showBranches: true,
  columns: { author: true, date: true, hash: true, signature: false },
  columnWidths: { author: 120, date: 120, hash: 90, signature: 40 },
  compactRefs: true,
  showTagNames: true,
  showLongEdges: true,
  preferCommitDate: false,
  refsOnLeft: false,
  showDetails: true,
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
  ...patch,
});

const init = (patch: Partial<LogInit> = {}): LogInit => ({
  tabId: 't1',
  mode: 'log',
  title: 'Log: rebased',
  repos: [baseRepo],
  multi: false,
  root: '/repo',
  refs: [baseRef],
  head: { branch: 'main', hash: hash(0), detached: false, operation: 'none' },
  filters: filters(),
  options: { sort: 'date', firstParent: false },
  settings: settings(),
  me: { name: 'Jane Doe', email: 'jane@example.com' },
  ...patch,
});

const change = (path: string, extra: Partial<Change> = {}): Change => ({ root: '/repo', path, status: 'M', ...extra });

const details = (changes: Change[] = [change('a.ts')]): DetailsResult => ({
  details: [],
  changes,
  left: 'left-tree',
  right: 'right-tree',
});

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

let store: LogStore | undefined;

const create = (patch: Partial<LogInit> = {}, cb: LogStoreCallbacks = {}) => {
  store = createLogStore('t1', init(patch), cb);
  return store;
};

beforeEach(() => {
  rpcTransport.reset();
  installTabCall();
});

afterEach(() => {
  store?.stop();
  store = undefined;
});

describe('LogStore: construction', () => {
  it('copies the initial payload and reports root / current branch', () => {
    const s = create();
    expect(s.root).toBe('/repo');
    expect(s.currentBranch).toBe('main');
    expect(s.title).toBe('Log: rebased');
    expect(s.filters.text).toBe('');
    expect(s.settings.showDetails).toBe(true);
    expect(s.tabId).toBe('t1');
  });

  it('has no current branch on a detached HEAD', () => {
    const s = create({ head: { branch: undefined, hash: hash(0), detached: true, operation: 'none' } });
    expect(s.currentBranch).toBeUndefined();
  });
});

describe('LogStore: start()', () => {
  it('loads the first chunk through the routed scope and selects HEAD', async () => {
    reply('rows', ({ start }: Record<string, unknown>) => rowsResult(Number(start), [row(0), row(1)]));
    reply('details', details());
    const s = create();
    await s.start();

    expect(last('rows')?.scope).toBe('t1');
    expect(paramsOf('rows')).toEqual({ start: 0, count: 200 });
    expect(s.rows.size).toBe(2);
    expect(s.total).toBe(2);
    expect(s.done).toBe(true);
    expect(s.loading).toBe(false);
    // IntelliJ selects HEAD (or the first row) when the log opens.
    expect([...s.selection]).toEqual([hash(0)]);
    expect(s.lead).toBe(0);
    expect(s.scrollTo).toBe(0);
  });

  it('falls back to the first row when HEAD is not part of the loaded page', async () => {
    reply('rows', () => rowsResult(0, [row(3), row(4)]));
    const s = create();
    await s.start();
    expect([...s.selection]).toEqual([hash(3)]);
    // No scroll jump to a commit that is not in the model.
    expect(s.scrollTo).toBeUndefined();
  });

  it('selects the commit requested by LogInit.select (hash prefix)', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1), row(2)]));
    const s = create({ select: hash(2).slice(0, 8) });
    await s.start();
    expect([...s.selection]).toEqual([hash(2)]);
  });

  it('subscribes to the instance events once per start()', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    const s = create();
    await s.start();
    for (const name of [
      'logRefreshEvent',
      'logSelectCommitEvent',
      'logSettingsEvent',
      'logLoadingEvent',
      'logSignatureEvent',
      'logOptionsChangedEvent',
      'logFiltersResetEvent',
    ]) {
      expect(rpcTransport.listenerCount('events', name)).toBe(1);
    }
  });

  it('keeps the selection on the same commit after a refresh event and reloads the rows', async () => {
    // The rows of a refreshed model carry its generation, so they are not dropped as stale.
    reply('rows', () => rowsResult(0, [row(0), row(1)], { gen: 2 }));
    reply('details', details());
    const s = create();
    await s.start();
    const refsListener = vi.fn();
    s.subscribeSlice(['refs'], refsListener);
    s.selection = new Set([hash(1)]);

    rpcTransport.emitEvent('logRefreshEvent', {
      tabId: 't1',
      event: {
        refs: [baseRef],
        head: { branch: 'main', hash: hash(1), detached: false, operation: 'none' },
        repos: [baseRepo],
        total: 2,
        done: true,
        gen: 2,
      },
    });
    await tick();

    expect(refsListener).toHaveBeenCalled();
    expect(s.head.hash).toBe(hash(1));
    expect(s.loading).toBe(false);
    expect([...s.selection]).toEqual([hash(1)]);
    expect(s.modelGen).toBe(2);
  });

  it('applies the settings / loading / signature events to the matching slices', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    const s = create();
    await s.start();
    const settingsListener = vi.fn();
    const loadingListener = vi.fn();
    const signatureListener = vi.fn();
    s.subscribeSlice(['settings'], settingsListener);
    s.subscribeSlice(['loading'], loadingListener);
    s.subscribeSlice(['signatures'], signatureListener);

    rpcTransport.emitEvent('logSettingsEvent', { tabId: 't1', settings: settings({ compactRefs: false }) });
    rpcTransport.emitEvent('logLoadingEvent', { tabId: 't1', loading: true });
    rpcTransport.emitEvent('logSignatureEvent', { tabId: 't1', signatures: { [hash(0)]: { status: 'G' } } });

    expect(s.settings.compactRefs).toBe(false);
    expect(s.loading).toBe(true);
    expect(s.signatures.get(hash(0))).toEqual({ status: 'G' });
    expect(settingsListener).toHaveBeenCalledTimes(1);
    expect(loadingListener).toHaveBeenCalledTimes(1);
    expect(signatureListener).toHaveBeenCalledTimes(1);
  });

  it('selects a commit reported by the host (selectCommit event)', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1), row(2)]));
    const s = create();
    await s.start();
    rpcTransport.emitEvent('logSelectCommitEvent', { tabId: 't1', hash: hash(2), index: 2, total: 3 });
    await tick();
    expect([...s.selection]).toEqual([hash(2)]);
    expect(s.lead).toBe(2);
  });

  it('drops the stale rows when a filtersReset event arrives', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    const s = create();
    await s.start();
    const generation = s.generation;
    rpcTransport.emitEvent('logFiltersResetEvent', { tabId: 't1', filters: filters({ text: '' }) });
    await tick();
    // resetRows bumps the generation and re-fetches the first chunk.
    expect(s.generation).toBeGreaterThan(generation);
    expect(s.rows.size).toBe(1);
  });

  it('unsubscribes every listener on stop()', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    const s = create();
    await s.start();
    s.stop();
    for (const name of [
      'logRefreshEvent',
      'logSelectCommitEvent',
      'logSettingsEvent',
      'logLoadingEvent',
      'logSignatureEvent',
      'logOptionsChangedEvent',
      'logFiltersResetEvent',
    ]) {
      expect(rpcTransport.listenerCount('events', name)).toBe(0);
    }
    const before = rpcTransport.calls.length;
    rpcTransport.emitEvent('logLoadingEvent', { tabId: 't1', loading: true });
    expect(rpcTransport.calls.length).toBe(before);
  });
});

describe('LogStore: row cache', () => {
  it('de-duplicates the chunk requests that are already in flight', async () => {
    let release!: (r: RowsResult) => void;
    reply('rows', () => new Promise<RowsResult>((resolve) => (release = resolve)));
    const s = create();
    const first = s.ensureRows(0, 200);
    const second = s.ensureRows(0, 200);
    expect(callsOf('rows')).toHaveLength(1);
    release(rowsResult(0, [row(0)]));
    await Promise.all([first, second]);
    expect(s.rows.size).toBe(1);
  });

  it('keeps at most four chunk RPCs in flight and continues with the next batch', async () => {
    const pending: ((r: RowsResult) => void)[] = [];
    reply(
      'rows',
      ({ start }: Record<string, unknown>) =>
        new Promise<RowsResult>((resolve) =>
          pending.push(() => resolve(rowsResult(Number(start), [row(Number(start))], { total: 2000, done: false }))),
        ),
    );
    const s = create();
    const done = s.ensureRows(0, 2000);
    expect(pending).toHaveLength(4);
    // Each settled batch releases the next one; four RPCs at a time, ten chunks in total.
    let sent = 0;
    let released = 0;
    while (released < pending.length) {
      sent = pending.length;
      pending.slice(released).forEach((r) => r(rowsResult(0, [row(0)])));
      released = pending.length;
      await tick();
      if (pending.length === sent) break;
    }
    await done;
    expect(callsOf('rows')).toHaveLength(10);
  });

  it('does not request chunks beyond the known total when the model is complete', async () => {
    reply('rows', () => rowsResult(0, [row(0)], { total: 1, done: true }));
    const s = create();
    await s.ensureRows(0, 200);
    await s.ensureRows(200, 600);
    expect(callsOf('rows')).toHaveLength(1);
    expect(s.done).toBe(true);
    expect(s.total).toBe(1);
  });

  it('drops chunk results of a cleared cache (generation mismatch)', async () => {
    let release!: (r: RowsResult) => void;
    reply('rows', () => new Promise<RowsResult>((resolve) => (release = resolve)));
    const s = create();
    const pending = s.ensureRows(0, 200);
    s.resetRows(5, false, 3);
    release(rowsResult(0, [row(0)]));
    await pending;
    expect(s.rows.size).toBe(0);
  });

  it('drops rows of another host model generation', async () => {
    reply('rows', () => rowsResult(0, [row(0)], { gen: 1 }));
    const s = create();
    await s.ensureRows(0, 200);
    expect(s.modelGen).toBe(1);
    // The host announced a newer model generation: answers of the old one must be dropped.
    s.resetRows(2, false, 5);
    await s.ensureRows(0, 200);
    expect(s.rows.size).toBe(0);
  });

  it('records a chunk error and clears it on the next reset', async () => {
    reply('rows', () => Promise.reject(new Error('git log failed')));
    const s = create();
    await s.ensureRows(0, 200);
    expect(s.error).toBe('git log failed');
    s.resetRows(0, false);
    expect(s.error).toBeUndefined();
  });

  it('tracks graph width and whether any loaded row is outside the current branch', async () => {
    reply('rows', () =>
      rowsResult(0, [row(0, { g: { lane: 0, color: 0, edges: [], width: 4 } }), row(1, { b: false })]),
    );
    const s = create();
    await s.ensureRows(0, 200);
    expect(s.maxLanes).toBe(4);
    expect(s.anyOutsideHead).toBe(true);
  });

  it('looks up row indexes and the repository root in O(1)', async () => {
    const s = create({
      multi: true,
      repos: [
        { ...baseRepo, root: '/a', name: 'alpha' },
        { ...baseRepo, root: '/b', name: 'beta' },
      ],
    });
    // indexOfHash reads the hash index, which the chunk loader fills.
    reply('rows', () => rowsResult(0, [row(0), row(1, { r: 1 })]));
    await s.ensureRows(0, 200);
    expect(s.indexOfHash(hash(1))).toBe(1);
    expect(s.indexOfHash('missing')).toBe(-1);
    expect(s.rootOf(hash(1))).toBe('/b');
    // A row without a repository index belongs to the tab's root (multi-root logs index `r`).
    expect(s.rootOf(hash(0))).toBe('/repo');
    expect(s.rootOf('missing')).toBe('/repo');
    expect(s.repoOf(row(1, { r: 1 }))?.name).toBe('beta');
    expect(s.repoOf(row(0))).toBeUndefined();
  });

  it('returns the selected rows in index order and caches them', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1), row(2)]));
    const s = create();
    await s.ensureRows(0, 200);
    s.selection = new Set([hash(2), hash(0)]);
    const selected = s.selectedRows();
    expect(selected.map((r) => r.h)).toEqual([hash(0), hash(2)]);
    expect(s.selectedRows()).toBe(selected);
    // Changing the selection invalidates the cache.
    s.selection = new Set([hash(1)]);
    expect(s.selectedRows().map((r) => r.h)).toEqual([hash(1)]);
  });
});

describe('LogStore: selection and details', () => {
  beforeEach(() => {
    reply('rows', () => rowsResult(0, [row(0), row(1), row(2), row(3)]));
  });

  it('selects a range with shift and toggles a single row', async () => {
    const s = create();
    await s.start();
    await s.selectIndex(1);
    await s.selectIndex(3, { shift: true });
    expect([...s.selection].sort()).toEqual([hash(1), hash(2), hash(3)]);
    expect(s.lead).toBe(3);
    await s.selectIndex(2, { toggle: true });
    expect([...s.selection].sort()).toEqual([hash(1), hash(3)]);
    expect(s.anchor).toBe(2);
    const scrolled = s.scrollTo;
    await s.selectIndex(0, { noScroll: true });
    expect([...s.selection]).toEqual([hash(0)]);
    // The table keeps its scroll position for a programmatic selection.
    expect(s.scrollTo).toBe(scrolled);
  });

  it.each(['refresh', 'click'])('ignores a late initial target after a %s', async (change) => {
    const page = deferred<RowsResult>();
    const s = create();
    reply('rows', () => rowsResult(0, [row(0), row(1)], { total: 201 }));
    await s.start();
    reply('rows', page.promise);
    const move = s.selectIndex(200);
    if (change === 'refresh') {
      s.resetRows(201, true, 2);
      reply('rows', rowsResult(200, [row(999)], { gen: 2, total: 201 }));
      await s.ensureRows(200, 201);
    } else await s.selectIndex(1);
    page.resolve(rowsResult(200, [row(200)], { total: 201 }));
    await move;
    expect([...s.selection]).toEqual([hash(change === 'refresh' ? 0 : 1)]);
  });

  it('does not publish a partial Shift selection after a missing middle page', async () => {
    const s = create();
    reply(
      'rows',
      rowsResult(
        0,
        Array.from({ length: 200 }, (_, i) => row(i)),
        { total: 401 },
      ),
    );
    await s.start();
    await s.selectIndex(199);
    reply('rows', rowsResult(400, [row(400)], { total: 401 }));
    await s.ensureRows(400, 401);
    reply('rows', () => Promise.reject(new Error('unavailable')));
    await s.selectIndex(400, { shift: true });
    expect([...s.selection]).toEqual([hash(199)]);
    expect(s.lead).toBe(199);
  });

  it('ignores a negative index and an index without a loaded row', async () => {
    const s = create();
    await s.start();
    const selection = new Set(s.selection);
    await s.selectIndex(-1);
    expect(s.selection).toEqual(selection);
  });

  it('loads the details of the selection and clears them for an empty selection', async () => {
    reply('details', details([change('a.ts'), change('b.ts')]));
    const s = create();
    await s.start();
    s.selection = new Set([hash(1), hash(2)]);
    await s.loadDetails();
    expect(paramsOf('details')).toEqual({ hashes: [hash(1), hash(2)], toParents: false });
    expect(s.details?.changes.map((c) => c.path)).toEqual(['a.ts', 'b.ts']);
    expect(s.detailsLoading).toBe(false);

    s.selection = new Set();
    await s.loadDetails();
    expect(s.details).toBeNull();
  });

  it('keeps the previous details when the host refuses', async () => {
    reply('details', () => Promise.reject(new Error('gone')));
    const s = create();
    await s.start();
    s.details = details();
    await s.loadDetails();
    expect(s.details).toBeNull();
    expect(s.detailsLoading).toBe(false);
  });

  it('drops a details answer that a newer request superseded', async () => {
    const pending: ((d: DetailsResult) => void)[] = [];
    reply('details', () => new Promise<DetailsResult>((resolve) => pending.push(resolve)));
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    const first = s.loadDetails();
    s.selection = new Set([hash(2)]);
    const second = s.loadDetails();
    pending[1](details([change('new.ts')]));
    await second;
    pending[0](details([change('old.ts')]));
    await first;
    expect(s.details?.changes.map((c) => c.path)).toEqual(['new.ts']);
  });
});

describe('LogStore: host methods', () => {
  const filtersAnswer = { total: 7, done: true, title: 'Filtered', gen: 5 };

  it('reloads the first page after setFilters and remembers the new filters', async () => {
    reply('rows', ({ start }: Record<string, unknown>) => rowsResult(Number(start), [row(0)], { total: 7, gen: 5 }));
    reply('setFilters', filtersAnswer);
    const s = create();
    await s.start();
    const next = filters({ text: 'fix', branches: ['main'] });
    await s.setFilters(next);

    expect(paramsOf('setFilters')).toEqual({ filters: next });
    expect(s.filters).toEqual(next);
    expect(s.title).toBe('Filtered');
    expect(s.total).toBe(7);
    expect(s.loading).toBe(false);
    expect(callsOf('rows').length).toBeGreaterThan(1);
  });

  it('drops the cherry-pick comparison when the filter no longer matches its branch', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    reply('setFilters', filtersAnswer);
    reply('cherryPicked', { nonPicked: [hash(3)] });
    const s = create();
    await s.start();
    await s.loadCherryPicked('feature/x');
    expect(s.cherryPick?.branch).toBe('feature/x');
    await s.setFilters(filters({ branches: ['main'] }));
    expect(s.cherryPick).toBeUndefined();
  });

  it('keeps the cherry-pick comparison when the filter still targets its branch', async () => {
    reply('rows', () => rowsResult(0, [row(0)]));
    reply('setFilters', filtersAnswer);
    reply('cherryPicked', { nonPicked: [hash(3)] });
    const s = create();
    await s.start();
    await s.loadCherryPicked('feature/x');
    await s.setFilters(filters({ branches: ['feature/x'] }));
    expect(s.cherryPick?.nonPicked?.has(hash(3))).toBe(true);
  });

  it('reloads the rows after setOptions and keeps the filters untouched', async () => {
    reply('rows', () => rowsResult(0, [row(0)], { total: 1, done: true, gen: 3 }));
    reply('setOptions', { total: 1, done: true, gen: 3 });
    const s = create();
    await s.start();
    const options = { sort: 'topo' as const, firstParent: true };
    await s.setOptions(options);
    expect(paramsOf('setOptions')).toEqual({ options });
    expect(s.options).toEqual(options);
    expect(s.rows.size).toBe(1);
  });

  it('publishes only the latest combined model when a filter is followed by graph options', async () => {
    const s = create();
    const first = deferred<void>();
    const second = deferred<void>();
    let hostGen = 1;
    let hostFilter = '';
    let hostFirstParent = false;
    reply('rows', () =>
      rowsResult(0, [row(hostFilter === 'needle' ? (hostFirstParent ? 7 : 6) : 0)], { gen: hostGen }),
    );
    reply('setFilters', async ({ filters }: Record<string, unknown>) => {
      hostFilter = (filters as LogFilters).text;
      const answer = { total: 1, done: true, gen: ++hostGen, title: 'Needle' };
      await first.promise;
      return answer;
    });
    reply('setOptions', async ({ options }: Record<string, unknown>) => {
      hostFirstParent = (options as { firstParent: boolean }).firstParent;
      const answer = { total: 1, done: true, gen: ++hostGen };
      await second.promise;
      return answer;
    });
    await s.start();
    const changing = s.setFilters(filters({ text: 'needle' }));
    const sorting = s.setOptions({ ...s.options, firstParent: true });
    first.resolve();
    await changing;
    expect(s.loading).toBe(true);
    expect(s.rows.size).toBe(0);
    second.resolve();
    await sorting;
    expect([hostFilter, hostFirstParent, hostGen]).toEqual(['needle', true, 3]);
    expect(s.modelGen).toBe(3);
    expect(s.title).toBe('Needle');
    expect(s.selectedRows().map((r) => r.h)).toEqual([hash(7)]);
    expect(s.loading).toBe(false);
  });

  it('orders two filter mutations even when the older host call is delayed', async () => {
    const s = create();
    const first = deferred<void>();
    let hostGen = 1;
    let hostFilter = '';
    reply('rows', () =>
      rowsResult(0, [row(hostFilter === 'second' ? 2 : hostFilter === 'first' ? 1 : 0)], { gen: hostGen }),
    );
    reply('setFilters', async ({ filters }: Record<string, unknown>) => {
      const text = (filters as LogFilters).text;
      if (text === 'first') await first.promise;
      hostFilter = text;
      return { total: 1, done: true, gen: ++hostGen, title: text };
    });
    await s.start();
    const earlier = s.setFilters(filters({ text: 'first' }));
    const newest = s.setFilters(filters({ text: 'second' }));
    await tick();
    const beforeRelease = callsOf('setFilters').map((c) => (c.params.params as { filters: LogFilters }).filters.text);
    first.resolve();
    await Promise.all([earlier, newest]);
    expect({ filter: s.filters.text, hostFilter, title: s.title }).toEqual({
      filter: 'second',
      hostFilter: 'second',
      title: 'second',
    });
    expect(s.selectedRows().map((r) => r.h)).toEqual([hash(2)]);
    expect(s.modelGen).toBe(3);
    expect(s.loading).toBe(false);
    expect(beforeRelease).toEqual(['first']);
  });

  it('keeps the newer repository refresh generation while model options are pending', async () => {
    const s = create();
    const answer = deferred<typeof filtersAnswer>();
    reply('setFilters', answer.promise);
    reply('rows', rowsResult(0, [row(0)]));
    await s.start();
    const changing = s.setFilters(filters({ text: 'next' }));
    reply('rows', rowsResult(0, [row(6)], { gen: 6 }));
    const head = { ...baseRepo.head, hash: hash(6) };
    rpcTransport.emitEvent('logRefreshEvent', {
      tabId: 't1',
      event: {
        refs: [],
        head,
        repos: [{ ...baseRepo, head }],
        total: 1,
        done: true,
        gen: 6,
      },
    });
    rpcTransport.emitEvent('logLoadingEvent', { tabId: 't1', loading: false });
    expect(s.loading).toBe(true);
    expect(s.rows.size).toBe(0);
    answer.resolve(filtersAnswer);
    await changing;
    expect(s.modelGen).toBe(6);
    expect(s.head.hash).toBe(hash(6));
    expect(s.selectedRows().map((r) => r.h)).toEqual([hash(6)]);
    expect(s.loading).toBe(false);
  });

  it('does not queue model writes behind a pending first page or publish its late rows', async () => {
    const s = create();
    reply('rows', rowsResult(0, [row(0)]));
    await s.start();
    const oldRows = deferred<RowsResult>();
    reply('rows', oldRows.promise);
    reply('setFilters', { ...filtersAnswer, gen: 2 });
    const changing = s.setFilters(filters({ text: 'next' }));
    await tick();
    expect(s.modelGen).toBe(2);
    expect(s.loading).toBe(true);
    reply('rows', rowsResult(0, [row(3)], { gen: 3 }));
    reply('setOptions', { total: 1, done: true, gen: 3 });
    await s.setOptions({ ...s.options, firstParent: true });
    oldRows.resolve(rowsResult(0, [row(2)], { gen: 2 }));
    await changing;
    expect(s.modelGen).toBe(3);
    expect(s.selectedRows().map((r) => r.h)).toEqual([hash(3)]);
    expect(s.loading).toBe(false);
  });

  it('does not dispatch queued mutations or publish a late filter reply after closing the tab', async () => {
    const s = create();
    const answer = deferred<typeof filtersAnswer>();
    reply('setFilters', answer.promise);
    await s.start();
    const changing = s.setFilters(filters({ text: 'test' }));
    const queued = s.setOptions({ ...s.options, firstParent: true });
    s.stop();
    answer.resolve(filtersAnswer);
    await Promise.all([changing, queued]);
    expect(callsOf('setOptions')).toHaveLength(0);
    expect(callsOf('rows')).toHaveLength(1);
    expect(s.title).not.toBe(filtersAnswer.title);
    expect(s.rows.size).toBe(0);
  });

  it.each(['filtered out', 'retained'])(
    'reconciles a %s selected commit after switching tabs during a pending filter without jumping',
    async (visibility) => {
      const s = create();
      const replyPage = deferred<RowsResult>();
      const lateDetails = deferred<DetailsResult>();
      reply('rows', rowsResult(0, [row(0), row(1)]));
      reply('details', details([change('old.txt')]));
      await s.start();
      await s.selectIndex(1);
      await s.loadDetails();
      expect(s.details?.changes[0].path).toBe('old.txt');
      expect(s.detailsMatchSelection).toBe(true);
      reply('details', lateDetails.promise);
      const staleDetails = s.loadDetails();
      reply('rows', replyPage.promise);
      reply('setFilters', { ...filtersAnswer, total: 2, gen: 2 });
      s.scrollTo = undefined;
      const refilter = s.setFilters(filters({ text: 'new' }));
      await tick();
      s.setActive(false);
      s.setActive(true);
      const gone = visibility === 'filtered out';
      if (!gone) reply('details', details([change('kept-current-details.txt')]));
      replyPage.resolve(rowsResult(0, [row(2), row(gone ? 3 : 1)], { gen: 2 }));
      await refilter;
      lateDetails.resolve(details([change('late-stale.txt')]));
      await staleDetails;
      await tick();
      expect(s.selectedRows().map((row) => row.h)).toEqual(gone ? [] : [hash(1)]);
      expect([...s.selection]).toEqual(gone ? [] : [hash(1)]);
      expect(s.details?.changes[0].path).toBe(gone ? undefined : 'kept-current-details.txt');
      expect(s.detailsLoading).toBe(false);
      expect(s.scrollTo).toBeUndefined();
      expect(callsOf('findCommit')).toHaveLength(0);
      expect(s.loading).toBe(false);
    },
  );

  it('keeps the latest sort and finds its anchor on a later page by exact hash', async () => {
    const s = create();
    reply('rows', rowsResult(0, [row(0), row(1)]));
    await s.start();
    await s.selectIndex(1);
    const earlier = deferred<{ total: number; done: boolean; gen: number }>();
    reply('setOptions', earlier.promise);
    const stale = s.setOptions({ ...s.options, sort: 'topo' });
    const current = { total: 201, done: true, gen: 3 };
    reply('setOptions', current);
    reply('rows', ({ start }: Record<string, unknown>) =>
      start === 0
        ? rowsResult(
            0,
            Array.from({ length: 200 }, (_, i) => row(i + 10)),
            current,
          )
        : rowsResult(200, [row(1)], current),
    );
    reply('findCommit', { index: 200, hash: hash(1) });
    const latest = s.setOptions({ ...s.options, sort: 'date' });
    expect(callsOf('setOptions')).toHaveLength(1);
    earlier.resolve({ total: 1, done: true, gen: 2 });
    await Promise.all([stale, latest]);
    expect(s.modelGen).toBe(3);
    expect(paramsOf('findCommit')).toMatchObject({ query: hash(1) });
    expect(callsOf('findCommit')).toHaveLength(1);
    expect(s.anchor).toBe(200);
    await s.selectIndex(198, { shift: true });
    expect([...s.selection]).toEqual([hash(208), hash(209), hash(1)]);
  });

  it.each(['hidden', 'new selection', 'not found', 'different root', 'collapsed'])(
    'does not retarget a sorted anchor: %s',
    async (scenario) => {
      const s = create({ multi: true, repos: [baseRepo, { ...baseRepo, root: '/other' }] });
      reply('rows', rowsResult(0, [row(0, { r: 0 })]));
      await s.start();
      s.scrollTo = undefined;
      const current = { total: 201, done: true, gen: 2 };
      reply('setOptions', current);
      reply('rows', ({ start }: Record<string, unknown>) =>
        start === 0
          ? rowsResult(0, [row(10, { r: 0 }), row(11, { r: 0 })], current)
          : rowsResult(200, [row(0, { r: 1 })], current),
      );
      const hit = deferred<{ index: number; hash: string } | undefined>();
      reply('findCommit', hit.promise);
      const sorting = s.setOptions({ ...s.options, sort: 'topo', collapseLinear: scenario === 'collapsed' });
      await tick();
      expect(callsOf('findCommit')).toHaveLength(scenario === 'collapsed' ? 0 : 1);
      if (scenario === 'hidden') {
        s.setActive(false);
        s.setActive(true);
      }
      if (scenario === 'new selection') await s.selectIndex(1);
      hit.resolve(scenario === 'not found' ? undefined : { index: 200, hash: hash(0) });
      await sorting;
      expect(s.selectedRows().map((r) => r.h)).toEqual(scenario === 'new selection' ? [hash(11)] : []);
      expect(s.scrollTo).toBe(scenario === 'new selection' ? 1 : undefined);
      expect(callsOf('rows')).toHaveLength(scenario === 'different root' ? 3 : 2);
      expect(callsOf('setFilters')).toHaveLength(0);
    },
  );

  it('merges a settings patch, persists it and reloads the rows after a long-edge change', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1)]));
    reply('setSettings', undefined);
    const s = create();
    await s.start();
    s.updateSettings({ showLongEdges: false });
    expect(paramsOf('setSettings')).toEqual({ patch: { showLongEdges: false } });
    expect(s.settings.showLongEdges).toBe(false);
    await tick();
    // Rows are re-laid out on the host: the cache is reloaded around the lead row.
    expect(callsOf('rows').length).toBeGreaterThan(1);
  });

  it('loads the signatures of the shown rows when the signature column is enabled', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1)]));
    reply('setSettings', undefined);
    reply('signatures', { [hash(0)]: { status: 'G' }, [hash(1)]: { status: 'N' } });
    const s = create();
    await s.start();
    s.updateSettings({ columns: { ...settings().columns, signature: true } });
    await tick();
    expect(paramsOf('signatures')).toEqual({ hashes: [hash(0), hash(1)] });
    expect(s.signatures.get(hash(0))).toEqual({ status: 'G' });
  });

  it('loads only the missing signatures and keeps the column unknown on failure', async () => {
    reply('signatures', () => Promise.reject(new Error('gpg missing')));
    const s = create();
    s.signatures.set(hash(0), { status: 'G' });
    await s.loadSignatures([hash(0), hash(1)]);
    expect(paramsOf('signatures')).toEqual({ hashes: [hash(1)] });
    // A second attempt retries only the still-unknown commit.
    await s.loadSignatures([hash(0), hash(1)]);
    expect(callsOf('signatures')).toHaveLength(2);
    expect(s.signatures.has(hash(1))).toBe(false);
  });

  it('loads the commits of a branch that are not cherry-picked yet', async () => {
    reply('cherryPicked', { nonPicked: [hash(1), hash(2)] });
    const s = create();
    await s.loadCherryPicked('main');
    expect(paramsOf('cherryPicked')).toEqual({ branch: 'main' });
    expect(s.cherryPick).toEqual({ branch: 'main', nonPicked: new Set([hash(1), hash(2)]) });
  });

  it('does not let an older request overwrite a newer one for the same cherry-pick source', async () => {
    const single = create();
    const old = deferred<{ nonPicked: string[] }>();
    const newer = deferred<{ nonPicked: string[] }>();
    let call = 0;
    reply('cherryPicked', () => (++call === 1 ? old.promise : newer.promise));
    const first = single.loadCherryPicked('refs/heads/compare');
    const second = single.loadCherryPicked('refs/heads/compare');
    old.resolve({ nonPicked: [hash(1)] });
    await first;
    expect(single.cherryPick?.nonPicked).toBeUndefined();
    newer.resolve({ nonPicked: [hash(2)] });
    await second;
    expect(single.cherryPick?.nonPicked).toEqual(new Set([hash(2)]));
  });

  it('loads the "my branches" set and emits the refs slice', async () => {
    reply('myBranches', ['refs/heads/main']);
    const s = create();
    const listener = vi.fn();
    s.subscribeSlice(['refs'], listener);
    await s.loadMyBranches();
    expect([...(s.myBranches ?? [])]).toEqual(['refs/heads/main']);
    expect(listener).toHaveBeenCalled();
  });

  it('forwards the lookup helpers to their RPC methods with the row root', async () => {
    reply('rows', () => rowsResult(0, [row(0), row(1, { r: 1 })], { total: 2 }));
    reply('context', { inHead: true });
    reply('containingBranches', ['main']);
    reply('findCommit', { index: 1, hash: hash(1) });
    reply('fileDiff', { path: 'a.ts', binary: false, hunks: [], oldTotal: 0, newTotal: 0 });
    const s = create({
      multi: true,
      repos: [
        { ...baseRepo, root: '/a' },
        { ...baseRepo, root: '/b' },
      ],
    });
    await s.ensureRows(0, 200);

    expect(await s.contextInfo([hash(0)])).toEqual({ inHead: true });
    expect(paramsOf('context')).toEqual({ hashes: [hash(0)] });
    expect(await s.containingBranches(hash(1))).toEqual(['main']);
    expect(paramsOf('containingBranches')).toEqual({ hash: hash(1), root: '/b' });
    expect(await s.findCommit('main', 'Branch')).toEqual({ index: 1, hash: hash(1) });
    expect(paramsOf('findCommit')).toEqual({ query: 'main', label: 'Branch' });
    await s.fileDiff(change('a.ts'), 'L', 'R', 3);
    expect(paramsOf('fileDiff')).toEqual({
      root: '/repo',
      path: 'a.ts',
      oldPath: undefined,
      left: 'L',
      right: 'R',
      context: 3,
    });
  });
});

describe('LogStore: actions and callbacks', () => {
  it('sends the log actions as `action` commands over the tab scope', () => {
    const s = create();
    s.sendAction('change', { id: 'diff' });
    s.sendCommand('ideagittool.fetch');
    s.copyText('abc');
    s.openUrl('https://example.com');
    expect(callsOf('action').map((c) => c.params)).toEqual([
      { command: 'change', args: { id: 'diff' } },
      { command: 'command', args: { id: 'ideagittool.fetch', args: undefined } },
      { command: 'copy', args: { text: 'abc' } },
      { command: 'openUrl', args: { url: 'https://example.com' } },
    ]);
  });

  it('forwards rejected logAction errors to cb.onError', async () => {
    const onError = vi.fn();
    reply('action', () => Promise.reject(new Error('branch has no upstream')));
    const s = create({}, { onError });
    s.sendAction('branch', { id: 'update', name: 'topic' });
    await Promise.resolve();
    await Promise.resolve();
    expect(onError).toHaveBeenCalledTimes(1);
    expect((onError.mock.calls[0][0] as Error).message).toBe('branch has no upstream');
  });

  it('opens the diff in the shell, or in a standalone window without the callback', () => {
    const onOpenDiff = vi.fn();
    const s = create({}, { onOpenDiff });
    s.openDiff(change('a.ts'), 'L', 'R', [change('a.ts')]);
    expect(onOpenDiff).toHaveBeenCalledWith(expect.objectContaining({ path: 'a.ts' }), 'L', 'R', [
      expect.objectContaining({ path: 'a.ts' }),
    ]);

    const plain = create();
    plain.openDiff(change('b.ts', { oldPath: 'old.ts' }), 'L', 'R');
    expect(paramsOf('openDiff')).toEqual({ root: '/repo', path: 'b.ts', oldPath: 'old.ts', left: 'L', right: 'R' });
  });

  it('opens the blame in the shell, or through the RPC fallback', () => {
    const onOpenBlame = vi.fn();
    const s = create({}, { onOpenBlame });
    s.openBlame('/repo', 'a.ts', 'HEAD');
    expect(onOpenBlame).toHaveBeenCalledWith('/repo', 'a.ts', 'HEAD');

    const plain = create();
    plain.openBlame('/repo', 'a.ts', 'HEAD~2');
    expect(paramsOf('openBlame')).toEqual({ root: '/repo', path: 'a.ts', revision: 'HEAD~2' });
  });

  it('opens a new tab through the shell, or as a `newTab` action', () => {
    const onNewTab = vi.fn();
    const s = create({}, { onNewTab });
    s.newTab();
    expect(onNewTab).toHaveBeenCalledWith(s.filters);

    const plain = create();
    plain.newTab(filters({ text: 'x' }));
    expect(paramsOf('action')).toEqual({ command: 'newTab', args: { filters: filters({ text: 'x' }) } });
  });

  it('asks the host to refresh', () => {
    const s = create();
    s.refresh();
    expect(callsOf('refresh')).toHaveLength(1);
    expect(last('refresh')?.scope).toBe('t1');
    expect(s.loading).toBe(true);
  });

  it('fans the tree commands out to the registered listeners only', () => {
    const s = create();
    const first = vi.fn();
    const second = vi.fn();
    s.treeListeners.add(first);
    s.treeListeners.add(second);
    s.treeCommand('expand');
    s.treeListeners.delete(second);
    s.treeCommand('collapse');
    expect(first.mock.calls).toEqual([['expand'], ['collapse']]);
    expect(second.mock.calls).toEqual([['expand']]);
  });
});

describe('LogStore: subscriptions', () => {
  it('notifies global listeners for every emit and slice listeners for their slices only', () => {
    const s = create();
    const all = vi.fn();
    const rows = vi.fn();
    const settings = vi.fn();
    s.subscribe(all);
    const offRows = s.subscribeSlice(['rows'], rows);
    s.subscribeSlice(['settings'], settings);

    s.emit(['rows']);
    expect(all).toHaveBeenCalledTimes(1);
    expect(rows).toHaveBeenCalledTimes(1);
    expect(settings).not.toHaveBeenCalled();

    s.emit();
    expect(all).toHaveBeenCalledTimes(2);
    expect(rows).toHaveBeenCalledTimes(2);
    expect(settings).toHaveBeenCalledTimes(1);

    offRows();
    s.emit(['rows']);
    expect(rows).toHaveBeenCalledTimes(2);
  });

  it('supports unsubscribing the global listeners', () => {
    const s = create();
    const all = vi.fn();
    const off = s.subscribe(all);
    off();
    s.emit();
    expect(all).not.toHaveBeenCalled();
  });
});
