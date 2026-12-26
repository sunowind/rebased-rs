import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { DetailsResult, FileDiffResult, LogInit, LogUiSettings, RowData } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { LogTabView } from '../LogTabView';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();

let logPaneWidth = 1040;
beforeEach(() => {
  logPaneWidth = 1040;
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockImplementation(function (this: HTMLElement) {
    return this.classList.contains('log-root') ? logPaneWidth : 600;
  });
});

afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const A = '/fixture/a/project';
const B = '/fixture/b/project';
const sha = (n: number) => n.toString(16).padStart(8, '0') + 'a'.repeat(32);
const widths = { author: 116, date: 137, hash: 102, signature: 41 };
const path = 'subdir/chosen.txt';
const fileKey = (index: number) => sha(index);
const fixtureRows: RowData[] = [3, 2, 1].map((i) => ({
  h: sha(i),
  p: [sha(i - 1)],
  s: `fixture commit ${i}`,
  r: i === 3 ? 1 : 0,
  an: 'Author',
  ae: 'qa@example.invalid',
  at: 1_600_000_000 + i,
  cn: 'Committer',
  ct: 1_700_000_000 + i,
  refs: [],
  b: true,
  g: { lane: 0, color: 0, width: 1, edges: [] },
}));
function settings(overrides: Partial<LogUiSettings> = {}): LogUiSettings {
  return {
    showBranches: false,
    columns: { author: true, date: true, hash: true, signature: false },
    columnWidths: widths,
    compactRefs: true,
    showTagNames: true,
    showLongEdges: false,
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
    showDiffPreview: true,
    diffPreviewLocation: 'bottom',
    diffUnified: false,
    diffCollapseUnchanged: false,
    diffPreviewSize: 240,
    branchesGroupByDirectory: true,
    branchesGroupByRepository: true,
    branchesShowTags: true,
    branchesSingleClickFilter: false,
    branchesSingleClickNavigate: false,
    showMyBranches: false,
    rightWidth: 400,
    branchesWidth: 260,
    ...overrides,
  };
}

const details = (hash: string): DetailsResult => {
  const i = hash === fileKey(3) ? 3 : hash === fileKey(2) ? 2 : 1;
  const root = i === 3 ? B : A;
  return {
    details: [
      {
        hash,
        parents: [fileKey(i - 1)],
        subject: `Detail subject ${i}`,
        body: `Detail subject ${i}\n\nDetail body ${i}`,
        authorName: `Detail author ${i}`,
        authorEmail: `author-${i}@example.invalid`,
        authorDate: 1_600_000_000 + i,
        committerName: `Detail author ${i}`,
        committerEmail: `author-${i}@example.invalid`,
        commitDate: 1_600_000_000 + i,
        refs: [],
        root,
      },
    ],
    left: fileKey(i - 1),
    right: hash,
    changes: [
      { root, path: 'first.txt', status: 'M' },
      { root, path, status: 'M' },
    ],
  };
};
const calls = (method: string) => rpcTransport.callsOf('logTabCall').filter((c) => c.params.method === method);
const last = (method: string) => calls(method).at(-1)?.params.params;

function mockServer(delayedThird?: Promise<DetailsResult>, rows = fixtureRows) {
  let saved = settings();
  rpcTransport.reply('logTabCall', ({ method, params }: Record<string, unknown>) => {
    if (method === 'rows') return { start: 0, rows, total: rows.length, done: true, gen: 1 };
    if (method === 'details') {
      const hash = (params as { hashes: string[] }).hashes[0];
      return hash === fileKey(3) && delayedThird ? delayedThird : details(hash);
    }
    if (method === 'containingBranches') return [];
    if (method === 'fileDiff') {
      const { path, right, root } = params as { path: string; right: string; root: string };
      return {
        path,
        binary: false,
        hunks: [
          {
            oldStart: 1,
            oldLines: 1,
            newStart: 1,
            newLines: 1,
            lines: [
              { t: '-', s: 'old' },
              { t: '+', s: `bytes of ${path} at ${right.slice(0, 8)} in ${root}` },
            ],
          },
        ],
        oldTotal: 1,
        newTotal: 1,
      } satisfies FileDiffResult;
    }
    if (method === 'setSettings') {
      saved = settings({ ...saved, ...(params as { patch: Partial<LogUiSettings> }).patch });
      return undefined;
    }
    throw new Error(`Unexpected Log method: ${method}`);
  });
  rpcTransport.reply('logAction', undefined);
  return () => saved;
}

function view(tabId: string, initialSettings: LogUiSettings, rebase = false, compare?: LogInit['compare']) {
  const head = { branch: 'main', hash: sha(2), detached: false, operation: 'none' } as const;
  const initial: LogInit = {
    tabId,
    mode: compare ? 'compare' : 'log',
    compare,
    title: 'Log',
    multi: true,
    root: A,
    refs: [],
    head,
    repos: [A, B].map((root, color) => ({
      root,
      name: 'project',
      color,
      head: rebase ? { ...head, detached: true, operation: 'rebase', rebaseAbortToken: 'step-' + color } : head,
    })),
    filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
    options: { sort: 'date', firstParent: false },
    settings: initialSettings,
    me: { name: 'Author', email: 'qa@example.invalid' },
  };
  return render(<LogTabView tabId={tabId} initial={initial} />);
}

it('C07.26: Compare banner shows file comparison is unavailable without disabling Swap Branches', async () => {
  const saved = mockServer();
  view('compare', saved(), false, { ref: sha(2), with: sha(1) });
  await screen.findByText('fixture commit 2');
  const files = screen.getByRole('button', { name: /^Show Files Diff/ }) as HTMLButtonElement;
  expect(files.disabled).toBe(true);
  expect(files.textContent).toContain('Not supported');
  fireEvent.click(files);
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
  fireEvent.click(screen.getByRole('button', { name: 'Swap Branches' }));
  expect(rpcTransport.paramsOf('logAction')).toEqual({
    command: 'command',
    args: {
      id: 'ideagittool.compareRefs',
      args: { root: A, ref: sha(1), with: sha(2) },
    },
  });
});

const layout = async (location: 'Bottom' | 'Right') => {
  const sidebar = document.querySelector<HTMLElement>('.log-right')!;
  fireEvent.click(within(sidebar).getByRole('button', { name: 'View Options' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Configure Layout' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Diff Preview Location' }));
  await act(async () => {
    fireEvent.click(screen.getByRole('menuitem', { name: location }));
  });
};

it('docks the inspector and preview on narrow panes, then restores the saved layout and selection', async () => {
  let resizeLog!: () => void;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private callback: () => void) {}
      observe(element: HTMLElement) {
        if (element.classList.contains('log-root')) resizeLog = this.callback;
      }
      disconnect() {}
    },
  );
  mockServer();
  view('responsive-layout', settings({ showDetails: true, diffPreviewLocation: 'right' }));
  fireEvent.mouseDown(await screen.findByText('fixture commit 2'));
  const inspector = () => screen.getByRole('region', { name: 'Changed Files' });
  const row = () => within(inspector()).getByText('chosen.txt').closest('[role="treeitem"]')!;
  await waitFor(() => expect(row()).toBeTruthy());
  fireEvent.mouseDown(row());
  const assertTarget = (compact: boolean) => {
    const viewer = document.querySelector<HTMLElement>('.diff-viewer')!;
    const previewSplit = viewer.closest('.pane')?.parentElement;
    expect(previewSplit?.classList.contains('vertical')).toBe(compact);
    expect(!!previewSplit?.querySelector('.log-right')).toBe(!compact);
    const layout = inspector().closest('.log-root')!;
    const inspectorSplit = compact
      ? layout.querySelector('.ui-split.vertical')
      : previewSplit?.querySelector('.ui-split');
    expect(inspectorSplit?.lastElementChild?.contains(inspector())).toBe(true);
    expect(row().getAttribute('aria-selected')).toBe('true');
    expect(screen.getByText('fixture commit 2').closest('.log-row')?.getAttribute('aria-selected')).toBe('true');
    expect(within(screen.getByRole('region', { name: 'Commit Details' })).getByText('Detail subject 2')).toBeTruthy();
    expect(last('fileDiff')).toMatchObject({ root: A, path, left: fileKey(1), right: fileKey(2) });
  };
  await waitFor(() => assertTarget(false));
  for (const width of [743, 1040]) {
    await act(async () => {
      logPaneWidth = width;
      resizeLog();
    });
    await waitFor(() => assertTarget(width === 743));
  }
  expect(calls('setSettings')).toEqual([]);
});

it('moves the one live preview between Bottom and Right without changing selected commit or file', async () => {
  const pending = deferred<DetailsResult>();
  const saved = mockServer(pending.promise);
  view('layout', saved());
  fireEvent.mouseDown(await screen.findByText('fixture commit 2'));
  const fileRow = () =>
    within(document.querySelector<HTMLElement>('.log-right')!).getByText('chosen.txt').closest('[role="treeitem"]')!;
  await waitFor(() => expect(fileRow()).toBeTruthy());
  fireEvent.mouseDown(fileRow());
  const sidebar = within(document.querySelector<HTMLElement>('.log-right')!);
  fireEvent.click(sidebar.getByRole('button', { name: 'View Options' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Configure Layout' }));
  await act(async () => {
    fireEvent.click(screen.getByRole('menuitem', { name: 'Show Details' }));
  });
  const commitDetails = () => within(document.querySelector<HTMLElement>('.log-details')!);
  const assertDetails = (i: number) => {
    expect(commitDetails().getByText(`Detail subject ${i}`)).toBeTruthy();
    expect(commitDetails().getByText(`Detail body ${i}`)).toBeTruthy();
    expect(commitDetails().getByText(`<author-${i}@example.invalid>`)).toBeTruthy();
    expect(commitDetails().getByText(fileKey(i).slice(0, 8)).getAttribute('data-tip')).toBe('Copy Revision Number');
  };
  const expectedRequest = { root: A, path, left: fileKey(1), right: fileKey(2), context: 3 };
  const assertPreview = (vertical: boolean) => {
    const viewer = document.querySelector<HTMLElement>('.diff-viewer')!;
    expect(document.querySelectorAll('.diff-viewer')).toHaveLength(1);
    expect(viewer.querySelector('.diff-title')?.getAttribute('title')).toContain(path);
    expect(viewer.textContent).toContain(`bytes of ${path} at ${fileKey(2).slice(0, 8)} in ${A}`);
    expect(fileRow().getAttribute('aria-selected')).toBe('true');
    expect(screen.getByRole('grid').querySelector('[aria-selected="true"] .hash')?.textContent).toBe(
      fileKey(2).slice(0, 8),
    );
    const pane = viewer.closest('.pane')!;
    const split = pane.parentElement!;
    expect(split.classList.contains('vertical')).toBe(vertical);
    expect(split.children[0].querySelector('.log-table')).toBeTruthy();
    expect(!!split.children[0].querySelector('.log-right')).toBe(!vertical);
    expect(split.lastElementChild).toBe(pane);
    expect(last('fileDiff')).toMatchObject(expectedRequest);
    assertDetails(2);
  };
  await waitFor(() => assertPreview(true));
  const grid = screen.getByRole('grid');
  grid.scrollTop = 48;
  fireEvent.scroll(grid);
  for (const location of ['Right', 'Bottom'] as const) {
    const requests = calls('fileDiff').length;
    await layout(location);
    expect(last('setSettings')).toEqual({
      patch: { diffPreviewLocation: location.toLowerCase(), showDiffPreview: true },
    });
    await waitFor(() => assertPreview(location === 'Bottom'));
    expect(screen.getByRole('grid').scrollTop).toBe(48);
    for (const call of calls('fileDiff').slice(requests)) expect(call.params.params).toMatchObject(expectedRequest);
  }

  // A fresh commit's details reset both the file selection and any old
  // layout-only scroll snapshot rather than reusing one from the other root.
  const oldRequests = calls('fileDiff').length;
  fireEvent.mouseDown(screen.getByText('fixture commit 3'));
  await waitFor(() => expect(last('details')).toMatchObject({ hashes: [fileKey(3)] }));
  const assertPendingDetails = () => {
    expect(commitDetails().queryByText('Detail subject 2')).toBeNull();
    expect(commitDetails().queryByText('Detail body 2')).toBeNull();
    expect(commitDetails().queryByText('<author-2@example.invalid>')).toBeNull();
    expect(document.querySelector('.log-details [data-tip="Copy Revision Number"]')).toBeNull();
  };
  assertPendingDetails();
  await layout('Right');
  assertPendingDetails();
  expect(document.querySelector('.diff-viewer')).toBeNull();
  const panel = within(document.querySelector<HTMLElement>('.log-right')!);
  expect((panel.getByRole('button', { name: 'Show Diff' }) as HTMLButtonElement).disabled).toBe(true);
  expect(calls('fileDiff')).toHaveLength(oldRequests);
  await act(async () => {
    pending.resolve(details(fileKey(3)));
  });
  await waitFor(() =>
    expect(last('fileDiff')).toMatchObject({ root: B, path: 'first.txt', left: fileKey(2), right: fileKey(3) }),
  );
  assertDetails(3);
  const logActions = rpcTransport.callsOf('logAction').length;
  fireEvent.click(commitDetails().getByText(fileKey(3).slice(0, 8)));
  expect(rpcTransport.callsOf('logAction').slice(logActions)).toMatchObject([
    { params: { command: 'copy', args: { text: fileKey(3) } } },
  ]);
  expect(fileRow().getAttribute('aria-selected')).toBe('false');
  expect(screen.getByRole('grid').scrollTop).toBe(0);
});

const cssWidth = (col: string) =>
  document.querySelector<HTMLElement>('.table-wrap')!.style.getPropertyValue(`--w-${col}`);
const rightAnchor = (col: 'author' | 'date' | 'hash', w: typeof widths) =>
  3 + w.hash + (col === 'hash' ? 0 : w.date + (col === 'date' ? 0 : w.author));
const resizer = (col: 'author' | 'date' | 'hash', w: typeof widths) =>
  within(screen.getByRole('grid'))
    .getAllByRole('separator')
    .find((h) => h.style.right === `${rightAnchor(col, w)}px`)!;
const drag = (handle: HTMLElement, end: number) => {
  fireEvent.mouseDown(handle, { clientX: 400 });
  fireEvent.mouseMove(document, { clientX: end });
};

it.each(['author', 'date', 'hash'] as const)(
  'drags only the %s header width, clamps it, and reloads persisted widths for a new tab',
  async (col) => {
    const saved = mockServer();
    const first = view('first-tab', saved());
    await screen.findByText('fixture commit 2');
    const handle = resizer(col, widths);
    expect(handle).toBeTruthy();
    drag(handle, 1000);
    expect(cssWidth(col)).toBe('40px');
    expect(calls('setSettings')).toHaveLength(0);
    for (const neighbor of ['author', 'date', 'hash', 'signature'] as const) {
      if (neighbor !== col) expect(cssWidth(neighbor)).toBe(`${widths[neighbor]}px`);
    }
    fireEvent.mouseUp(document, { clientX: 1000 });
    expect(last('setSettings')).toEqual({ patch: { columnWidths: { ...widths, [col]: 40 } } });
    expect(calls('setSettings')).toHaveLength(1);

    drag(resizer(col, saved().columnWidths), -1000);
    expect(cssWidth(col)).toBe('480px');
    fireEvent.mouseUp(document, { clientX: -1000 });
    expect(last('setSettings')).toEqual({ patch: { columnWidths: { ...widths, [col]: 480 } } });
    first.unmount();
    view('second-tab', saved());
    await screen.findByText('fixture commit 2');
    for (const neighbor of ['author', 'date', 'hash', 'signature'] as const) {
      expect(cssWidth(neighbor)).toBe(`${neighbor === col ? 480 : widths[neighbor]}px`);
    }
    expect(calls('setSettings')).toHaveLength(2);
  },
);

it('fits metadata to the log pane without persisting automatic column changes', async () => {
  const refs = ['refs/heads/main', 'refs/remotes/origin/main', 'refs/tags/v1'];
  const rows = fixtureRows.map((row, index) => (index === 0 ? { ...row, refs } : row));
  const saved = mockServer(undefined, rows);
  let resizeLog: (() => void) | undefined;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private readonly callback: () => void) {}
      observe(element: Element) {
        if (element.classList.contains('log-table')) resizeLog = this.callback;
      }
      disconnect() {}
    },
  );

  try {
    view('responsive-log', saved());
    const row = await screen.findByText('fixture commit 3');
    const table = screen.getByRole('grid');
    const grid = within(table);
    let width = 800;
    Object.defineProperty(table, 'clientWidth', { get: () => width });
    const resize = async (value: number) => {
      expect(resizeLog).toBeDefined();
      width = value;
      await act(async () => {
        resizeLog?.();
      });
    };

    expect(grid.getByRole('columnheader', { name: 'Date' })).toBeTruthy();
    await resize(400);
    expect(grid.getByRole('columnheader', { name: 'Subject' })).toBeTruthy();
    expect(grid.getByRole('columnheader', { name: 'Author' })).toBeTruthy();
    expect(grid.queryByRole('columnheader', { name: 'Date' })).toBeNull();
    expect(grid.queryByRole('columnheader', { name: 'Hash' })).toBeNull();
    expect(row.getAttribute('data-tip')).toContain('fixture commit 3');
    expect(row.getAttribute('data-tip')).toContain('refs/tags/v1');
    expect(row.getAttribute('data-tip')).toContain(`Hash: ${rows[0].h}`);

    await resize(800);
    expect(grid.getByRole('columnheader', { name: 'Hash' })).toBeTruthy();
    expect(grid.getByRole('columnheader', { name: 'Date' })).toBeTruthy();
    expect(cssWidth('date')).toBe(`${widths.date}px`);
    expect(calls('setSettings')).toHaveLength(0);
  } finally {
    vi.unstubAllGlobals();
  }
});

it('does not write an unfinished width drag after its Log tab has closed', async () => {
  const saved = mockServer();
  const handle = view('closing-tab', saved());
  await screen.findByText('fixture commit 2');
  drag(resizer('author', widths), 450);
  handle.unmount();
  fireEvent.mouseMove(document, { clientX: 800 });
  fireEvent.mouseUp(document, { clientX: 800 });
  expect(calls('setSettings')).toHaveLength(0);
});

it('C13.32–34: Log targets the clicked step in the second same-name repo; Skip and Abort require distinct confirmations', async () => {
  const saved = mockServer();
  const { container } = view('rebase', saved(), true);
  await screen.findByText('fixture commit 2');
  const clicked = (name: string) =>
    within(screen.getByText('Rebasing is in progress in ' + B).closest<HTMLElement>('.ui-banner')!).getByRole(
      'button',
      {
        name,
      },
    );
  const expected = { root: B, expectedOperation: 'rebase', rebaseAbortToken: 'step-1' };
  await act(async () => {
    fireEvent.click(clicked('Continue'));
  });
  expect(rpcTransport.paramsOf('logAction')).toEqual({
    command: 'command',
    args: { id: 'ideagittool.continueOperation', args: expected },
  });
  for (const [name, id] of [
    ['Skip', 'skipCommit'],
    ['Abort', 'abortOperation'],
  ]) {
    const count = rpcTransport.callsOf('logAction').length;
    fireEvent.click(clicked(name));
    const warning = screen.getByRole('alertdialog');
    expect(warning.textContent).toContain(B);
    expect(warning.textContent).not.toContain(A);
    fireEvent.click(within(warning).getByRole('button', { name: 'Cancel' }));
    expect(rpcTransport.callsOf('logAction')).toHaveLength(count);
    fireEvent.click(clicked(name));
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name }));
    });
    expect(rpcTransport.callsOf('logAction')).toHaveLength(count + 1);
    expect(rpcTransport.paramsOf('logAction')).toEqual({
      command: 'command',
      args: { id: 'ideagittool.' + id, args: expected },
    });
  }
  expect(container.querySelectorAll('[role="alertdialog"]')).toHaveLength(0);
});

it('C03.21 and C03.22 hide and restore the same selected details and inline diff independently', async () => {
  const saved = mockServer();
  view('layout-toggles', saved());
  fireEvent.mouseDown(await screen.findByText('fixture commit 3'));
  const sidebar = () => within(document.querySelector<HTMLElement>('.log-right')!);
  const file = () => sidebar().getByText('chosen.txt').closest('[role="treeitem"]')!;
  await waitFor(() => expect(file()).toBeTruthy());
  fireEvent.mouseDown(file());
  const toggle = async (name: string) => {
    fireEvent.click(sidebar().getByRole('button', { name: 'View Options' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Configure Layout' }));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name }));
    });
  };
  const target = { root: B, path, left: fileKey(2), right: fileKey(3), context: 3 };
  const expected = `bytes of ${path} at ${fileKey(3).slice(0, 8)} in ${B}`;
  const preview = () => document.querySelector('.diff-viewer');
  await waitFor(() => expect(preview()?.textContent).toContain(expected));
  const beforeActions = rpcTransport.callsOf('logAction').slice();
  await toggle('Show Details');
  expect(document.querySelector('.log-details')?.textContent).toContain('Detail body 3');
  await toggle('Show Details');
  expect(document.querySelector('.log-details')).toBeNull();
  expect(preview()?.textContent).toContain(expected);
  await toggle('Show Details');
  expect(document.querySelector('.log-details')?.textContent).toContain('<author-3@example.invalid>');
  await toggle('Show Diff Preview');
  expect(preview()).toBeNull();
  expect(file().getAttribute('aria-selected')).toBe('true');
  expect(document.querySelector('.log-details')?.textContent).toContain('Detail body 3');
  await toggle('Show Diff Preview');
  await waitFor(() => expect(preview()?.textContent).toContain(expected));
  expect(calls('setSettings').map((call) => call.params.params)).toEqual([
    { patch: { showDetails: true } },
    { patch: { showDetails: false } },
    { patch: { showDetails: true } },
    { patch: { showDiffPreview: false } },
    { patch: { showDiffPreview: true } },
  ]);
  expect(last('fileDiff')).toMatchObject(target);
  expect(screen.getByRole('grid').querySelector('[aria-selected="true"] .hash')?.textContent).toBe(
    fileKey(3).slice(0, 8),
  );
  expect(saved()).toMatchObject({ showDetails: true, showDiffPreview: true });
  expect(rpcTransport.callsOf('logAction')).toEqual(beforeActions);
});
