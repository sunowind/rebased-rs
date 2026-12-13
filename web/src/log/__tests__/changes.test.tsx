// Right panel of the log tab (web/src/log/changes.tsx): the Changed Files tree of the selected
// commit, the selection that drives the embedded diff preview, Previous / Next File across the
// changed files, double click / Ctrl+D opening the diff with the whole file list, F4 opening the
// built-in viewer, and the "Show changes to parents" / "Show changes for all paths" empty states.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  Change,
  DetailsResult,
  FileDiffResult,
  LogInit,
  LogUiSettings,
  RowsResult,
  RowData,
} from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { closePopup } from '../../lib/menu';
import { BranchesPanel } from '../branches';
import { installDomShims } from '../../test/dom';
import { DiffPreview, RightPanel } from '../changes';
import { createLogStore, LogStoreContext, type LogStore, type LogStoreCallbacks } from '../store';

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

installDomShims();

const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

const row = (i: number, extra: Partial<RowData> = {}): RowData => ({
  h: hash(i),
  p: i > 0 ? [hash(i - 1)] : [],
  s: `commit ${i}`,
  an: 'Jane Doe',
  ae: 'jane@example.com',
  at: 1_700_000_000,
  cn: 'Jane Doe',
  ct: 1_700_000_000,
  refs: [],
  g: { lane: 0, color: 0, edges: [], width: 1 },
  b: true,
  ...extra,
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
  ...patch,
});

const init = (patch: Partial<LogInit> = {}): LogInit => ({
  tabId: 't1',
  mode: 'log',
  title: 'Log',
  repos: [{ root: '/repo', name: 'rebased', head: { branch: 'main', detached: false, operation: 'none' }, color: 1 }],
  multi: false,
  root: '/repo',
  refs: [],
  head: { branch: 'main', hash: hash(0), detached: false, operation: 'none' },
  filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
  options: { sort: 'date', firstParent: false },
  settings: settings(),
  me: { name: 'Jane Doe', email: 'jane@example.com' },
  ...patch,
});

const change = (path: string, extra: Partial<Change> = {}): Change => ({ root: '/repo', path, status: 'M', ...extra });

const details = (changes: Change[], extra: Partial<DetailsResult> = {}): DetailsResult => ({
  details: [
    {
      hash: hash(1),
      parents: [hash(0)],
      subject: 'Fix the login flow',
      authorName: 'Jane Doe',
      authorEmail: 'jane@example.com',
      authorDate: 1_700_000_100,
      committerName: 'Jane Doe',
      committerEmail: 'jane@example.com',
      commitDate: 1_700_000_100,
      refs: [],
      root: '/repo',
      body: 'Fix the login flow\n\nDetails in the body.',
    },
  ],
  changes,
  left: 'left-tree',
  right: 'right-tree',
  ...extra,
});

const diff: FileDiffResult = {
  path: 'a.ts',
  binary: false,
  hunks: [
    {
      oldStart: 1,
      oldLines: 1,
      newStart: 1,
      newLines: 1,
      lines: [
        { t: '-', s: 'old' },
        { t: '+', s: 'new' },
      ],
    },
  ],
  oldTotal: 1,
  newTotal: 1,
};

const treeItem = (label: string) => {
  const item = screen.getAllByRole('treeitem').find((el) => el.textContent?.includes(label));
  if (!item) throw new Error(`no tree row for "${label}"`);
  return item;
};

const renderPanel = (store: LogStore, props: { onOpenFile?: () => void } = {}) =>
  render(
    <LogStoreContext.Provider value={store}>
      <RightPanel onOpenFile={props.onOpenFile} />
    </LogStoreContext.Provider>,
  );

const renderPreview = (store: LogStore) =>
  render(
    <LogStoreContext.Provider value={store}>
      <DiffPreview />
    </LogStoreContext.Provider>,
  );

let store: LogStore | undefined;

const create = (patch: Partial<LogInit> = {}, cb: LogStoreCallbacks = {}) => {
  store = createLogStore('t1', init(patch), cb);
  return store;
};

beforeEach(() => {
  rpcTransport.reset();
  installTabCall();
  reply('rows', () => ({ start: 0, rows: [row(0), row(1)], total: 2, done: true, gen: 1 }) satisfies RowsResult);
  reply('fileDiff', diff);
  reply('containingBranches', []);
  reply('setSettings', undefined);
  let n = 0;
  URL.createObjectURL = vi.fn(() => `blob:mock-${++n}`) as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = vi.fn() as unknown as typeof URL.revokeObjectURL;
});

afterEach(() => {
  closePopup();
  cleanup();
  store?.stop();
  store = undefined;
});

describe('RightPanel / ChangesTree', () => {
  it('hints that no commit is selected when the tab has no selection', async () => {
    const s = create();
    await s.start();
    s.selection = new Set();
    s.details = null;
    renderPanel(s);
    expect(screen.getByText('No commits selected')).toBeTruthy();
  });

  it('labels both inspector sections and shows loading until the selected commit arrives', async () => {
    const s = create({ settings: settings({ showDetails: true }) });
    await s.start();
    const result = deferred<DetailsResult>();
    reply('details', () => result.promise);
    s.selection = new Set([hash(1)]);
    renderPanel(s);
    const files = within(screen.getByRole('region', { name: 'Changed Files' }));
    const info = within(screen.getByRole('region', { name: 'Commit Details' }));
    let loading!: Promise<void>;
    act(() => {
      loading = s.loadDetails();
    });
    expect(files.getByRole('status').textContent).toBe('Loading commit details…');
    expect(info.getByRole('status').textContent).toBe('Loading commit details…');
    await act(async () => {
      result.resolve(details([change('a.ts')]));
      await loading;
    });
    expect(files.getByText('a.ts')).toBeTruthy();
    expect(info.getByText('Fix the login flow')).toBeTruthy();
    expect(screen.queryByText('Loading commit details…')).toBeNull();
  });

  it('distinguishes an unavailable commit from a confirmed empty response', async () => {
    const s = create({ settings: settings({ showDetails: true }) });
    await s.start();
    s.selection = new Set([hash(1)]);
    renderPanel(s);
    const files = within(screen.getByRole('region', { name: 'Changed Files' }));
    const info = within(screen.getByRole('region', { name: 'Commit Details' }));
    reply('details', () => Promise.reject(new Error('Git read failed')));
    await act(async () => s.loadDetails());
    expect(files.getByRole('status').textContent).toBe('Commit details unavailable');
    expect(info.getByRole('status').textContent).toBe('Commit details unavailable');
    reply('details', details([], { details: [] }));
    await act(async () => s.loadDetails());
    expect(files.getByText('No changes')).toBeTruthy();
    expect(info.getByRole('status').textContent).toBe('No commit details returned');
  });

  it('lists the changed files with their status and count', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([
      change('a.ts'),
      change('src/b.tsx', { status: 'A' }),
      change('src/deep/c.css', { status: 'D' }),
    ]);
    renderPanel(s);

    expect(screen.getByText('3 files')).toBeTruthy();
    expect(treeItem('a.ts').textContent).toContain('a.ts');
    expect(treeItem('src').textContent).toContain('src');
    expect(treeItem('b.tsx').className).toContain('tree-row');
  });

  it('restores only explicitly selected files and does nothing with no file selection', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('b.ts')]);
    reply('action', null);
    renderPanel(s);

    const restore = screen.getByRole('button', { name: 'Restore Selected Files from Parent' }) as HTMLButtonElement;
    expect(restore.disabled).toBe(true);
    fireEvent.click(restore);
    expect(callsOf('action')).toHaveLength(0);

    fireEvent.mouseDown(treeItem('a.ts'));
    expect(restore.disabled).toBe(false);
    fireEvent.click(restore);
    expect(paramsOf('action')).toMatchObject({
      command: 'change',
      args: { id: 'revertSelected', root: '/repo', changes: [change('a.ts')], left: 'left-tree', hashes: [hash(1)] },
    });
  });

  it('hides the files that do not affect the filtered paths when the setting is on', async () => {
    const s = create({
      filters: { branches: [], users: [], paths: ['src'], text: '', regex: false, matchCase: false },
    });
    await s.start();
    s.settings = settings({ showOnlyAffectedChanges: true });
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('src/b.tsx')]);
    renderPanel(s);
    expect(screen.queryByText('a.ts')).toBeNull();
    expect(treeItem('b.tsx').textContent).toContain('b.tsx');
  });

  it('selecting a file drives the embedded diff preview and the follow-diff host action', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('b.ts')]);
    renderPanel(s);

    fireEvent.mouseDown(treeItem('a.ts'));

    expect(s.previewChange?.path).toBe('a.ts');
    expect(paramsOf('action')).toEqual({
      command: 'change',
      args: {
        id: 'followDiff',
        changes: [expect.objectContaining({ path: 'a.ts' })],
        left: 'left-tree',
        right: 'right-tree',
        hashes: [hash(1)],
      },
    });
  });

  it('offers "Show changes to parents" for a merge commit without conflicts', async () => {
    const s = create();
    reply('rows', () => ({ start: 0, rows: [row(1, { p: [hash(0), hash(2)] })], total: 1, done: true, gen: 1 }));
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([]);
    renderPanel(s);

    expect(screen.getByText('No merged conflicts.')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Show changes to parents' }));
    expect(s.showChangesToParents).toBe(true);
    expect(paramsOf('details')).toEqual({ hashes: [hash(1)], toParents: true });
  });

  it('offers to show all paths when the path filter hides every change', async () => {
    const s = create({
      filters: { branches: [], users: [], paths: ['docs'], text: '', regex: false, matchCase: false },
    });
    await s.start();
    s.settings = settings({ showOnlyAffectedChanges: true });
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')]);
    renderPanel(s);

    expect(screen.getByText('No changes that affect selected paths.')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Show changes for all paths' }));
    expect(s.settings.showOnlyAffectedChanges).toBe(false);
    expect(paramsOf('setSettings')).toEqual({ patch: { showOnlyAffectedChanges: false } });
  });

  it('renders a plain "No changes" for a commit without changes', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([]);
    renderPanel(s);
    expect(screen.getByText('No changes')).toBeTruthy();
  });

  it('opens the diff of the whole file list on Ctrl+D', async () => {
    const onOpenDiff = vi.fn();
    const s = create({}, { onOpenDiff });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('b.ts')]);
    renderPanel(s);

    fireEvent.mouseDown(treeItem('a.ts'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'd', ctrlKey: true });

    expect(onOpenDiff).toHaveBeenCalledTimes(1);
    const [first, left, right, files] = onOpenDiff.mock.calls[0];
    expect(first.path).toBe('a.ts');
    expect([left, right]).toEqual(['left-tree', 'right-tree']);
    expect(files.map((c: Change) => c.path)).toEqual(['a.ts', 'b.ts']);
  });

  it('opens the diff on a double click, passing the whole changed-file list', async () => {
    const onOpenDiff = vi.fn();
    const s = create({}, { onOpenDiff });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('b.ts')]);
    renderPanel(s);

    fireEvent.dblClick(treeItem('b.ts'));

    const [first, , , files] = onOpenDiff.mock.calls[0];
    expect(first.path).toBe('b.ts');
    expect(files.map((c: Change) => c.path)).toEqual(['a.ts', 'b.ts']);
  });

  it('opens the selected source file in the built-in viewer on F4', async () => {
    const onOpenFile = vi.fn();
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts', { status: 'D' }), change('src/b.tsx')]);
    renderPanel(s, { onOpenFile });

    fireEvent.mouseDown(treeItem('b.tsx'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'F4' });

    // Deleted files have nothing to show: the first remaining file is used.
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'src/b.tsx');
  });

  it('keeps the directory visible on Collapse All and restores its children on Expand All', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('src/b.tsx')]);
    renderPanel(s);

    const showDiff = screen.getByRole('button', { name: 'Show Diff' });
    expect(showDiff.hasAttribute('disabled')).toBe(false);
    expect(treeItem('src').getAttribute('aria-expanded')).toBe('true');
    fireEvent.mouseDown(treeItem('b.tsx'));
    expect(s.previewChange?.path).toBe('src/b.tsx');

    fireEvent.click(screen.getByRole('button', { name: 'Collapse All' }));
    // Check the parent while collapsed, not just after expanding again.
    expect(treeItem('src').getAttribute('aria-expanded')).toBe('false');
    expect(screen.queryByText('b.tsx')).toBeNull();
    expect(treeItem('a.ts')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    await waitFor(() => expect(treeItem('src').getAttribute('aria-expanded')).toBe('true'));
    expect(treeItem('b.tsx')).toBeTruthy();
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toMatchObject({
      command: 'change',
      args: {
        id: 'followDiff',
        changes: [change('src/b.tsx')],
        left: 'left-tree',
        right: 'right-tree',
        hashes: [hash(1)],
      },
    });
  });
});

describe('DiffPreview', () => {
  it('shows the first changed file of the commit and switches with Next / Previous File', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts'), change('src/b.tsx')]);
    const { container } = renderPreview(s);

    // The first file is previewed without a selection in the tree.
    await waitFor(() => expect(container.querySelector('.diff-row')).not.toBeNull());
    expect(screen.getByText('a.ts')).toBeTruthy();
    const prev = screen.getByRole('button', { name: 'Previous File' });
    const next = screen.getByRole('button', { name: 'Next File' });
    expect(prev.hasAttribute('disabled')).toBe(true);
    expect(next.hasAttribute('disabled')).toBe(false);

    fireEvent.click(next);
    await waitFor(() => expect(s.previewChange?.path).toBe('src/b.tsx'));
    await waitFor(() => expect(container.querySelector('.diff-title')?.getAttribute('title')).toContain('src/b.tsx'));
    expect(screen.getByRole('button', { name: 'Next File' }).hasAttribute('disabled')).toBe(true);
    expect(screen.getByRole('button', { name: 'Previous File' }).hasAttribute('disabled')).toBe(false);

    fireEvent.click(screen.getByRole('button', { name: 'Previous File' }));
    await waitFor(() => expect(s.previewChange?.path).toBe('a.ts'));
  });

  it('sends the file diff request with the commit revisions of the row repository', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')], { revs: {} });
    renderPreview(s);
    await waitFor(() => expect(callsOf('fileDiff').length).toBeGreaterThan(0));
    expect(paramsOf('fileDiff')).toEqual({
      root: '/repo',
      path: 'a.ts',
      oldPath: undefined,
      left: 'left-tree',
      right: 'right-tree',
      context: 3,
    });
  });

  it('says "No file selected" when the commit has no changes', () => {
    const s = create();
    s.details = details([]);
    const { container } = renderPreview(s);
    expect(container.textContent).toContain('No file selected');
  });

  it('opens the diff in a standalone window from the preview toolbar', async () => {
    const s = create();
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')]);
    renderPreview(s);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Open in New Window' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Open in New Window' }));
    expect(paramsOf('openDiff')).toEqual({
      root: '/repo',
      path: 'a.ts',
      oldPath: undefined,
      left: 'left-tree',
      right: 'right-tree',
    });
  });
});

describe('RightPanel details', () => {
  it('renders the commit message, hash, author and the containing branches', async () => {
    reply('containingBranches', ['main', 'feature/x']);
    const s = create({ settings: settings({ showDetails: true }) });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')]);
    const { container } = renderPanel(s);

    expect(screen.getByText('Fix the login flow')).toBeTruthy();
    expect(screen.getByText('Details in the body.')).toBeTruthy();
    expect(container.querySelector('.hash')?.textContent).toBe(hash(1).slice(0, 8));
    await waitFor(() => expect(container.querySelector('.branch-list')?.textContent).toContain('main, feature/x'));
    expect(paramsOf('containingBranches')).toEqual({ hash: hash(1), root: '/repo' });
  });

  it('renders a body link as a clickable URL and copies the hash from the details', async () => {
    const s = create({ settings: settings({ showDetails: true }) });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')]);
    s.details.details[0].body = 'Fix the login flow\n\nSee https://example.com/pr/1 for the review';
    const { container } = renderPanel(s);

    const link = container.querySelector('.body a');
    expect(link?.textContent).toBe('https://example.com/pr/1');
    fireEvent.click(link!);
    expect(paramsOf('action')).toMatchObject({ command: 'openUrl', args: { url: 'https://example.com/pr/1' } });

    fireEvent.click(container.querySelector<HTMLElement>('.hash')!);
    expect(paramsOf('action')).toMatchObject({ command: 'copy', args: { text: hash(1) } });
  });

  it('says a commit is not in any branch', async () => {
    reply('containingBranches', []);
    const s = create({ settings: settings({ showDetails: true }) });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([change('a.ts')]);
    renderPanel(s);
    await waitFor(() => expect(screen.getByText('Not in any branch')).toBeTruthy());
  });
});

const sameNameRoots = ['/fixtures/a/project', '/fixtures/b/project'];
const sharedHead = { branch: 'main', detached: false, operation: 'none' } as const;
const duplicateRepos = sameNameRoots.map((root, color) => ({ root, name: 'project', head: sharedHead, color }));

it('copies the clicked repository and keeps both identical relative paths in tree order', async () => {
  const [a, b] = sameNameRoots;
  reply('action', undefined);
  const s = create({
    root: a,
    repos: duplicateRepos,
    multi: true,
    settings: settings({ changesGroupByRepository: true }),
  });
  await s.start();
  const path = 'src/[x] 文件 .txt';
  const first = change(path, { root: a });
  const second = change(path, { root: b });
  s.selection = new Set([hash(0), hash(1)]);
  s.details = details([first, change('src/other.txt', { root: b }), second]);
  renderPanel(s);
  const files = () =>
    screen.getAllByRole('treeitem').filter((n) => n.getAttribute('data-tip')?.startsWith(path + '\n'));
  const copy = async (label: string) => {
    fireEvent.contextMenu(files()[1]);
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
  };
  expect(files()).toHaveLength(2);
  await copy('Copy Absolute Path');
  expect(paramsOf('action')).toMatchObject({ command: 'change', args: { id: 'copyAbsolutePath', changes: [second] } });
  fireEvent.mouseDown(files()[1]);
  fireEvent.mouseDown(files()[0], { metaKey: true });
  const start = callsOf('action').length;
  await copy('Copy Path');
  await copy('Copy Absolute Path');
  fireEvent.keyDown(screen.getByRole('tree'), { key: 'c', metaKey: true });
  expect(
    callsOf('action')
      .slice(start)
      .map((c) => c.params),
  ).toMatchObject(
    ['copyPath', 'copyAbsolutePath', 'copyPath'].map((id) => ({
      command: 'change',
      args: { id, changes: [first, second] },
    })),
  );
});

it('groups duplicate paths by repository and captures a single Changed Files popup target and its own historical range', async () => {
  const [a, b] = sameNameRoots;
  const onOpenDiff = vi.fn();
  const onFileHistory = vi.fn();
  reply('context', null);
  reply('action', undefined);
  const s = create(
    { root: a, repos: duplicateRepos, multi: true, settings: settings({ changesGroupByRepository: false }) },
    { onOpenDiff, onFileHistory },
  );
  await s.start();
  const target = change('z/same.txt', { root: b });
  const sibling = change('a/b-first.txt', { root: b });
  const duplicate = change('z/same.txt', { root: a });
  const aRange = { left: hash(10), right: hash(11) };
  const bRange = { left: hash(20), right: hash(21) };
  const initialDetails = details([duplicate, sibling, target], { ...aRange, revs: { [a]: aRange, [b]: bRange } });
  s.selection = new Set([aRange.right, bRange.right]);
  s.details = initialDetails;
  renderPanel(s);

  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Group By' }));
  await act(async () => {
    fireEvent.click(screen.getByRole('menuitem', { name: 'Repository' }));
  });
  expect(paramsOf('setSettings')).toEqual({ patch: { changesGroupByRepository: true } });
  const group = (root: string) => screen.getAllByRole('treeitem').find((n) => n.getAttribute('data-tip') === root)!;
  for (const root of sameNameRoots) expect(group(root).textContent).toContain('project');
  const files = () =>
    screen.getAllByRole('treeitem').filter((n) => n.getAttribute('data-tip')?.startsWith('z/same.txt\n'));
  expect(files()).toHaveLength(2);
  fireEvent.click(group(a).querySelector('.chevron')!);
  expect(files()).toHaveLength(1);
  fireEvent.mouseDown(files()[0]);
  fireEvent.click(group(a).querySelector('.chevron')!);
  expect(files().map((f) => f.getAttribute('aria-selected'))).toEqual(['false', 'true']);

  const menuCalls = callsOf('action').length;
  for (const label of [
    'Show Diff',
    'Compare with Local',
    'Open Repository Version',
    'History Up to Here',
    'Get \\(Preview Only\\)',
  ]) {
    act(() => {
      s.selection = new Set([aRange.right, bRange.right]);
      s.details = initialDetails;
      s.emit(['details', 'selection']);
    });
    fireEvent.contextMenu(files()[1]);
    const item = await screen.findByRole('menuitem', { name: new RegExp(`^${label}`) });
    act(() => {
      s.selection = new Set([hash(31)]);
      s.details = details([duplicate], { left: hash(30), right: hash(31) });
      s.emit(['details', 'selection']);
    });
    fireEvent.click(item);
  }
  expect(onFileHistory).toHaveBeenCalledExactlyOnceWith(b, target.path, bRange.right);
  expect(onOpenDiff).toHaveBeenCalledExactlyOnceWith(target, bRange.left, bRange.right, [sibling, target]);
  expect(
    callsOf('action')
      .slice(menuCalls)
      .map((c) => c.params),
  ).toEqual([
    { command: 'change', args: { id: 'compareWithLocal', root: b, changes: [target], right: bRange.right } },
    { command: 'change', args: { id: 'openRepositoryVersion', root: b, changes: [target], right: bRange.right } },
    { command: 'change', args: { id: 'get', root: b, changes: [target], right: bRange.right } },
  ]);
});

it('takes independent Branches tree local and tag popup routes for the same short name in the selected repository', async () => {
  reply('action', undefined);
  const refs = duplicateRepos.flatMap(({ root }, i) =>
    (['local', 'tag'] as const).map((type, kind) => ({
      root,
      type,
      name: 'shared',
      fullName: type === 'local' ? 'refs/heads/shared' : 'refs/tags/shared',
      hash: hash(10 * i + kind + 1),
    })),
  );
  const s = create({ root: sameNameRoots[0], repos: duplicateRepos, multi: true, refs });
  await s.start();
  render(
    <LogStoreContext.Provider value={s}>
      <BranchesPanel onHide={() => {}} />
    </LogStoreContext.Provider>,
  );
  const toggle = (node: Element) => fireEvent.click(node.querySelector('.chevron')!);
  toggle(treeItem('Tags'));
  const groups = screen.getAllByRole('treeitem').filter((n) => n.getAttribute('data-tip') === sameNameRoots[1]);
  expect(groups).toHaveLength(2);
  for (const group of groups) toggle(group);
  const names = screen.getAllByText('shared');
  expect(names).toHaveLength(2);
  for (const name of names) {
    fireEvent.contextMenu(name.closest('[role="treeitem"]')!);
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Show Diff with Working Tree' }));
  }
  const root = sameNameRoots[1];
  expect(callsOf('action').map((c) => c.params)).toEqual([
    { command: 'branch', args: { id: 'showDiffWithWorkingTree', root, name: 'shared', type: 'local' } },
    {
      command: 'command',
      args: { id: 'ideagittool.branch.showDiffWithWorkingTree', args: { root, name: 'shared', type: 'tag' } },
    },
  ]);
});

it('C06.08 Edit Source menu only opens the exact live B file and never dispatches an external fallback', async () => {
  const [a, b] = sameNameRoots;
  const onOpenFile = vi.fn();
  reply('context', null);
  reply('action', undefined);
  const s = create({ root: a, repos: duplicateRepos, multi: true });
  await s.start();
  const edit = change('z/same.txt', { root: b, oldPath: 'z/prior.txt', status: 'R' });
  const removed = change('z/removed.txt', { root: b, status: 'D' });
  const duplicate = change(edit.path, { root: a });
  const loaded = details([duplicate, edit, removed], { right: hash(1) });
  s.selection = new Set([hash(1)]);
  s.details = loaded;
  renderPanel(s, { onOpenFile });
  const popup = async (item: HTMLElement) => {
    fireEvent.contextMenu(item);
    return screen.findByRole('menuitem', { name: /^Edit Source/ });
  };
  const same = () =>
    screen.getAllByRole('treeitem').filter((n) => n.getAttribute('data-tip')?.startsWith('z/same.txt\n'))[1];
  const rpcCount = () => callsOf('action').filter((c) => (c.params.args as { id: string }).id === 'editSource').length;

  fireEvent.click(await popup(same()));
  expect(onOpenFile).toHaveBeenCalledExactlyOnceWith(b, edit.path);

  const deleted = await popup(treeItem(removed.path.split('/').at(-1)!));
  expect(deleted.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(deleted);
  closePopup();

  const stale = await popup(same());
  act(() => {
    s.selection = new Set([hash(0)]);
    s.details = details([duplicate], { right: hash(0) });
    s.emit(['details', 'selection']);
  });
  fireEvent.click(stale);
  expect(onOpenFile).toHaveBeenCalledExactlyOnceWith(b, edit.path);
  expect(rpcCount()).toBe(0);
});

it('keeps deleted files out of preview actions and drops history from an old tab activation', async () => {
  const onFileHistory = vi.fn();
  reply('context', null);
  const s = create({}, { onFileHistory });
  await s.start();
  s.selection = new Set([hash(1)]);
  s.details = details([change('gone.txt', { status: 'D' })], { right: hash(1) });
  renderPanel(s);
  expect(screen.getByRole('button', { name: 'History Up to Here' }).hasAttribute('disabled')).toBe(true);
  fireEvent.contextMenu(treeItem('gone.txt'));
  const history = await screen.findByRole('menuitem', { name: 'History Up to Here' });
  for (const name of ['Open Repository Version', 'Get (Preview Only)']) {
    expect(screen.getByRole('menuitem', { name }).getAttribute('aria-disabled')).toBe('true');
  }
  s.setActive(false);
  s.setActive(true);
  fireEvent.click(history);
  expect(onFileHistory).not.toHaveBeenCalled();
});

describe('Changed Files scoped history edit', () => {
  const selected = change('[x] task', { root: '/B/project' });
  const neighbor = change('x task', { root: '/B/project' });
  const labels = ['Drop Selected Changes', 'Extract Selected Changes to Separate Commit…'];
  const enabled = { refs: [], inHead: true, pushed: false, hasMerges: false, operation: 'none', isHead: false };
  const edits = () =>
    callsOf('action')
      .map((c) => c.params)
      .filter((p) => ['extractSelected', 'dropSelected'].includes((p.args as { id: string }).id));
  async function open() {
    reply('action', null);
    reply('context', enabled);
    reply('rows', { start: 0, rows: [row(2, { r: 0 }), row(1, { r: 1 })], total: 2, done: true, gen: 1 });
    const s = create({
      root: '/A/project',
      multi: true,
      repos: ['/A/project', '/B/project'].map((root, i) => ({
        root,
        name: 'project',
        color: i,
        head: { branch: 'main', hash: hash(8 + i), detached: false, operation: 'none' },
      })),
    });
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([selected, neighbor], { left: hash(0), right: hash(1) });
    s.details.details[0].root = selected.root;
    renderPanel(s);
    return s;
  }

  it.each(labels)('C06.14/15 %s pins B and only its clicked file, not the previously selected row', async (name) => {
    await open();
    fireEvent.mouseDown(treeItem(neighbor.path));
    fireEvent.contextMenu(treeItem(selected.path));
    const item = await screen.findByRole('menuitem', { name });
    expect(item.getAttribute('aria-disabled')).not.toBe('true');
    fireEvent.click(item);
    expect(edits()).toEqual([
      {
        command: 'change',
        args: {
          id: name === labels[0] ? 'dropSelected' : 'extractSelected',
          root: selected.root,
          hashes: [hash(1)],
          left: hash(0),
          right: hash(1),
          expectedHead: hash(9),
          expectedBranch: 'main',
          changes: [selected],
        },
      },
    ]);
  });

  it.each(labels)('C06.14/15 %s never combines stale B paths with a new selected hash', async (name) => {
    const s = await open();
    fireEvent.contextMenu(treeItem(selected.path));
    const item = await screen.findByRole('menuitem', { name });
    act(() => {
      s.selection = new Set([hash(2)]);
      s.details = details([change('different')], { right: hash(2), left: hash(1) });
      s.emit(['selection', 'details']);
    });
    fireEvent.click(item);
    expect(edits()).toHaveLength(0);
  });

  it('C06.15 refuses extracting every file; both actions reject group rows and ineligible context', async () => {
    await open();
    fireEvent.mouseDown(treeItem(selected.path));
    fireEvent.mouseDown(treeItem(neighbor.path), { metaKey: true });
    fireEvent.contextMenu(treeItem(selected.path));
    expect((await screen.findByRole('menuitem', { name: labels[1] })).getAttribute('aria-disabled')).toBe('true');
    closePopup();
    fireEvent.contextMenu(treeItem('2 files'));
    for (const name of labels)
      expect((await screen.findByRole('menuitem', { name })).getAttribute('aria-disabled')).toBe('true');
    closePopup();
    for (const extra of [{ operation: 'merge' }, { hasMerges: true }, { inHead: false }, { mixedRoots: true }]) {
      reply('context', { ...enabled, ...extra });
      fireEvent.contextMenu(treeItem(selected.path));
      for (const name of labels)
        expect((await screen.findByRole('menuitem', { name })).getAttribute('aria-disabled')).toBe('true');
      closePopup();
    }
    expect(edits()).toHaveLength(0);
  });
});

it.each([
  ['C06.11', 'Parent', 'revertSelected'],
  ['C06.12', 'Commit', 'applySelected'],
])('%s: context menu is pinned to the explicit file and %s/commit pair', async (_row, side, id) => {
  const s = create();
  await s.start();
  s.selection = new Set([hash(1)]);
  const explicit = change('right/[target].txt');
  const sibling = change('left/neighbor.txt');
  s.details = details([sibling, explicit], { left: hash(0), right: hash(1) });
  reply('context', null);
  reply('action', null);
  renderPanel(s);
  fireEvent.mouseDown(treeItem('neighbor.txt'));
  fireEvent.contextMenu(treeItem('[target].txt'));
  const menu = await screen.findByRole('menuitem', { name: 'Restore Selected Files from ' + side });
  fireEvent.mouseDown(treeItem('neighbor.txt'));
  fireEvent.click(menu);
  expect(paramsOf('action')).toMatchObject({
    command: 'change',
    args: { id, root: '/repo', changes: [explicit], left: hash(0), right: hash(1), hashes: [hash(1)] },
  });
});

it('does not offer historic restores for a renamed file under one-sided leaf semantics', async () => {
  const s = create();
  await s.start();
  s.selection = new Set([hash(1)]);
  s.details = details([change('right/new.txt', { status: 'R', oldPath: 'left/old.txt' }), change('left/neighbor.txt')]);
  reply('context', null);
  reply('action', null);
  renderPanel(s);
  fireEvent.contextMenu(treeItem('new.txt'));
  for (const side of ['Parent', 'Commit']) {
    const item = await screen.findByRole('menuitem', { name: 'Restore Selected Files from ' + side });
    expect(item.getAttribute('aria-disabled')).toBe('true');
  }
});

it('C06.22: the context toggle and each same-path leaf compare its actual merge parent', async () => {
  const b = '/other';
  const commit = hash(3);
  const left = hash(1);
  const right = hash(2);
  const pick = change('z/sub/same.txt', { root: b });
  const sibling = change('a/neighbor.txt', { root: b });
  const expected = [left, right].map((parent) => ({ parent, changes: [{ ...sibling }, { ...pick }] }));
  const commitData = { ...details([]).details[0], hash: commit, parents: [left, right], root: b };
  const merged = details([sibling, pick], { details: [commitData], left, right: commit });
  const onOpenDiff = vi.fn();
  const s = create(
    { multi: true, repos: [init().repos[0], { ...init().repos[0], root: b, color: 2 }] },
    { onOpenDiff },
  );
  reply('context', null);
  reply('rows', { start: 0, rows: [row(3, { r: 1, p: [left, right] })], total: 1, done: true, gen: 1 });
  reply('details', ({ toParents }: Record<string, unknown>) =>
    toParents ? { ...merged, toParents: expected } : merged,
  );
  reply('fileDiff', ({ left: parent, path }: Record<string, unknown>) => ({
    ...diff,
    path,
    hunks: [
      {
        ...diff.hunks[0],
        lines: [
          { t: '-', s: `bytes from ${parent}` },
          { t: '+', s: 'merge result' },
        ],
      },
    ],
  }));
  await s.start();
  s.selection = new Set([commit]);
  await s.loadDetails();
  render(
    <LogStoreContext.Provider value={s}>
      <RightPanel />
      <DiffPreview />
    </LogStoreContext.Provider>,
  );
  fireEvent.contextMenu(treeItem('same.txt'));
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Show Changes to Parents' }));
  await waitFor(() => expect(screen.getAllByText('same.txt')).toHaveLength(2));
  expect(paramsOf('details')).toEqual({ hashes: [commit], toParents: true });
  const tree = within(screen.getByRole('tree'));
  const leaves = tree.getAllByText('same.txt');
  for (const [i, parent] of [left, right].entries()) {
    const leaf = leaves[i].closest('[role=treeitem]')!;
    fireEvent.mouseDown(leaf);
    await waitFor(() =>
      expect(paramsOf('fileDiff')).toMatchObject({ root: b, path: pick.path, left: parent, right: commit }),
    );
    expect(screen.getByText(`bytes from ${parent}`)).toBeTruthy();
    fireEvent.dblClick(leaf);
    expect(onOpenDiff).toHaveBeenCalledTimes(i + 1);
    expect(onOpenDiff).toHaveBeenLastCalledWith(expected[i].changes[1], parent, commit, expected[i].changes);
  }
  fireEvent.contextMenu(leaves[1]);
  const show = await screen.findByRole('menuitem', { name: /^Show Diff/ });
  expect(show.getAttribute('aria-disabled')).not.toBe('true');
  fireEvent.click(show);
  expect(onOpenDiff).toHaveBeenCalledTimes(3);
  expect(onOpenDiff).toHaveBeenLastCalledWith(expected[1].changes[1], right, commit, expected[1].changes);
  fireEvent.keyDown(screen.getByRole('tree'), { key: 'd', ctrlKey: true });
  expect(onOpenDiff).toHaveBeenCalledTimes(4);
  expect(onOpenDiff).toHaveBeenLastCalledWith(expected[1].changes[1], right, commit, expected[1].changes);
  fireEvent.click(screen.getByRole('button', { name: 'Show Diff' }));
  expect(onOpenDiff).toHaveBeenCalledTimes(5);
  expect(onOpenDiff).toHaveBeenLastCalledWith(expected[1].changes[1], right, commit, expected[1].changes);
  const opened = onOpenDiff.mock.calls.length;
  fireEvent.mouseDown(leaves[0], { ctrlKey: true, metaKey: true });
  expect(screen.getByRole('button', { name: 'Show Diff' }).hasAttribute('disabled')).toBe(true);
  fireEvent.keyDown(screen.getByRole('tree'), { key: 'd', ctrlKey: true });
  expect(onOpenDiff).toHaveBeenCalledTimes(opened);
  fireEvent.mouseDown(leaves[1]);
  fireEvent.contextMenu(leaves[1]);
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Show Changes to Parents' }));
  await waitFor(() => expect(tree.getAllByText('same.txt')).toHaveLength(1));
  expect(paramsOf('details')).toEqual({ hashes: [commit], toParents: false });
});

it('C06.23: changing Directory grouping preserves the exact selected file despite an identical basename', async () => {
  const b = '/other';
  const s = create({}, {});
  await s.start();
  s.selection = new Set([hash(1)]);
  s.details = details([change('alpha/same.txt', { root: b }), change('z/beta/same.txt', { root: b })]);
  reply('setSettings', null);
  renderPanel(s);
  const tree = within(screen.getByRole('tree'));
  const wanted = () => tree.getAllByText('same.txt')[1].closest('[role=treeitem]')!;
  fireEvent.mouseDown(wanted());
  expect(wanted().getAttribute('aria-selected')).toBe('true');
  expect(tree.getByText('z/beta', { selector: '.label' })).toBeTruthy();
  const toggle = async () => {
    fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Group By' }));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Directory' }));
    });
  };
  await toggle();
  expect(tree.queryByText('z/beta', { selector: '.label' })).toBeNull();
  expect(wanted().textContent).toContain('z/beta');
  expect(wanted().getAttribute('aria-selected')).toBe('true');
  expect(s.previewChange).toMatchObject({ root: b, path: 'z/beta/same.txt' });
  await toggle();
  expect(tree.getByText('z/beta', { selector: '.label' })).toBeTruthy();
  expect(wanted().getAttribute('aria-selected')).toBe('true');
  expect(s.selection).toEqual(new Set([hash(1)]));
  expect(paramsOf('setSettings')).toEqual({ patch: { changesGroupByDirectory: true } });
});

it.each(['Cmd+D', 'toolbar', 'double click'])(
  'C06 historical rename: %s opens the selected older B file and only B navigation',
  async (entry) => {
    const a = change('a/other.txt');
    const b = change('z/target.txt', { root: '/other', oldPath: 'z/original.txt', status: 'R' });
    const neighbor = change('z/neighbor.txt', { root: '/other' });
    const onOpenDiff = vi.fn();
    const s = create(
      {
        multi: true,
        repos: [init().repos[0], { ...init().repos[0], root: '/other', name: 'same-name project', color: 2 }],
      },
      { onOpenDiff },
    );
    await s.start();
    s.selection = new Set([hash(1)]);
    s.details = details([a, neighbor, b], {
      revs: { '/repo': { left: hash(5), right: hash(6) }, '/other': { left: hash(2), right: hash(1) } },
    });
    renderPanel(s);
    fireEvent.mouseDown(treeItem('target.txt'));
    if (entry === 'Cmd+D') {
      const tree = screen.getByRole('tree');
      tree.focus();
      fireEvent.keyDown(tree, { metaKey: true, key: 'd' });
    } else if (entry === 'double click') fireEvent.dblClick(treeItem('target.txt'));
    else fireEvent.click(screen.getByRole('button', { name: 'Show Diff' }));
    expect(onOpenDiff).toHaveBeenCalledExactlyOnceWith(b, hash(2), hash(1), [neighbor, b]);
    expect(callsOf('action').map((call) => (call.params.args as { id: string }).id)).toEqual(['followDiff']);
  },
);

it('C06.05 uses the first visible file if no file is selected and refuses mixed-root or stale selection', async () => {
  const a = change('a/primary.txt');
  const b = change('z/secondary.txt', { root: '/other' });
  const onOpenDiff = vi.fn();
  const head = init().repos[0].head;
  const s = create(
    { multi: true, repos: [init().repos[0], { head, root: '/other', name: 'same-name project', color: 2 }] },
    { onOpenDiff },
  );
  reply('details', () =>
    details([a, b], {
      left: hash(2),
      right: hash(1),
      revs: { '/repo': { left: hash(2), right: hash(1) }, '/other': { left: hash(6), right: hash(7) } },
    }),
  );
  await s.start();
  s.selection = new Set([hash(1)]);
  await s.loadDetails();
  renderPanel(s);
  const button = () => screen.getByRole('button', { name: 'Show Diff' });
  expect(button().hasAttribute('disabled')).toBe(false);
  fireEvent.click(button());
  expect(onOpenDiff).toHaveBeenCalledExactlyOnceWith(a, hash(2), hash(1), [a]);
  fireEvent.mouseDown(treeItem('primary.txt'));
  fireEvent.mouseDown(treeItem('secondary.txt'), { metaKey: true, ctrlKey: true });
  expect(button().hasAttribute('disabled')).toBe(true);
  fireEvent.click(button());
  fireEvent.keyDown(screen.getByRole('tree'), { metaKey: true, key: 'd' });
  expect(onOpenDiff).toHaveBeenCalledTimes(1);
  expect(callsOf('action').map((call) => (call.params.args as { id: string }).id)).toEqual(['followDiff']);
  await act(async () => {
    s.selection = new Set([hash(0)]);
    s.emit(['selection']);
  });
  expect(button().hasAttribute('disabled')).toBe(true);
});
