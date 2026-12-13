import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { LogInit, RowData } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { createLogStore, LogStoreContext } from '../store';
import { LogTable } from '../table';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
});

it('C04.07 keeps the original repository row and SHA after an async menu lookup', async () => {
  const revision = 'b'.repeat(40);
  const latest = 'a'.repeat(40);
  const rows: RowData[] = (
    [
      [revision, 1, 'B original shared commit'],
      [latest, 0, 'A newer selection'],
    ] as const
  ).map(([h, r, s]) => ({
    h,
    r,
    s,
    p: [],
    refs: [],
    b: true,
    an: 'Fixture',
    ae: 'author@example.invalid',
    cn: 'Fixture',
    at: 1_600_000_000,
    ct: 1_700_000_000,
    g: { lane: 0, color: 0, width: 1, edges: [] },
  }));
  const rootA = '/fixture/A/project';
  const rootB = '/fixture/B/project';
  const head = { hash: latest, branch: 'main', detached: false, operation: 'none' as const };
  const init: LogInit = {
    root: rootA,
    mode: 'log',
    multi: true,
    tabId: 'snapshot',
    title: 'Log',
    head,
    refs: [],
    repos: [
      { root: rootA, head, name: 'project', color: 1 },
      { root: rootB, head: { ...head, hash: revision }, name: 'project', color: 2 },
    ],
    filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
    options: { sort: 'date', firstParent: false },
    me: { name: 'Fixture', email: 'author@example.invalid' },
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
  };
  const context = deferred<unknown>();
  rpcTransport.reply('logTabCall', ({ method }: { method: string }) => {
    if (method === 'rows') return { start: 0, rows, total: rows.length, done: true, gen: 1 };
    if (method === 'context') return context.promise;
    if (method === 'details') return { details: [], changes: [] };
    throw new Error(method);
  });
  rpcTransport.reply('logAction', null);
  const store = createLogStore(init.tabId, init, {});
  try {
    await store.start();
    render(
      <LogStoreContext.Provider value={store}>
        <LogTable />
      </LogStoreContext.Provider>,
    );
    const bRow = screen.getByText('B original shared commit');
    fireEvent.mouseDown(bRow, { button: 2 });
    expect(store.selectedRows().map((row) => row.h)).toEqual([revision]);
    fireEvent.contextMenu(bRow);
    expect(rpcTransport.callsOf('logTabCall').find((call) => call.params.method === 'context')?.params.params).toEqual({
      hashes: [revision],
    });
    fireEvent.mouseDown(screen.getByText('A newer selection'));
    expect(store.selectedRows().map((row) => row.h)).toEqual([latest]);
    await act(async () => {
      context.resolve({
        refs: [],
        inHead: true,
        pushed: false,
        hasMerges: false,
        isHead: false,
        operation: 'none',
      });
    });
    const snapshot = await screen.findByRole('menuitem', { name: 'Preview First Changed File at Revision…' });
    fireEvent.click(snapshot);
    expect(rpcTransport.callsOf('logAction').map((call) => [call.scope, call.params])).toEqual([
      ['snapshot', { command: 'commit', args: { id: 'showRepositoryAtRevision', root: rootB, hashes: [revision] } }],
    ]);
  } finally {
    store.stop();
  }
});
