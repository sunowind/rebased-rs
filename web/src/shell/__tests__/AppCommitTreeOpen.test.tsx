import { EditorView } from '@codemirror/view';
import { isMac } from '../../lib/keys';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { Change, CommitViewState, DoubleClickAction, RepoSummary } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
});

const first: RepoSummary = {
  root: '/fixture/a/project',
  name: 'project',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: true,
};
const second = { ...first, root: '/fixture/b/project' };
const repos = [first, second];
const path = 'src/nested/[x] 笔记.txt';
const removed = 'src/deleted.txt';
const other = 'src/neighbor.txt';
const changes = repos.flatMap(({ root }): Change[] => [
  { root, path: other, status: 'M' },
  { root, path, status: 'M' },
  { root, path: removed, status: 'D' },
]);
function workspace(doubleClick: DoubleClickAction): CommitViewState {
  return {
    repos: repos.map(({ root, name }) => ({ root, name, branch: 'main', operation: 'none' })),
    changelists: [
      { id: 'default', name: 'Changes', isDefault: true, changes, files: changes.map((c) => c.root + '\0' + c.path) },
    ],
    included: [first.root + '\0' + path],
    conflicts: [],
    ignored: [],
    shelves: [],
    stashes: [],
    unversioned: repos.map(({ root }) => ({ root, path: 'untracked.txt', status: '?' })),
    messageHistory: [],
    options: { author: '', signOff: false, extraMoveCommit: false },
    loading: false,
    settings: {
      doubleClick,
      groupByDirectory: false,
      groupByRepository: false,
      showDiffPreview: false,
      showIgnored: false,
      showRecycledShelves: true,
    },
  };
}

const tree = () => document.querySelector<HTMLElement>('.changes-tree')!;
const row = (name = '[x] 笔记.txt') => within(tree()).getByText(name).closest<HTMLElement>('[role="treeitem"]')!;
const selectedRepo = () =>
  within(screen.getByRole('tablist', { name: 'Open repositories' }))
    .getByRole('tab', { selected: true })
    .getAttribute('data-tip');
const calls = (method: string) => rpcTransport.callsOf(method).map((c) => c.params);
const histories = () => calls('logOpenTab').filter((p) => p.mode === 'history');

async function start(defaultAction: DoubleClickAction, liveLog = false) {
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: first,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: { root: second.root },
    commitReady: { state: workspace(defaultAction), draft: '' },
    commitIdentity: { name: 'Fixture', email: 'test@example.com', signingEnabled: false },
    commitSetSettings: undefined,
    opsWorktrees: ({ root }: { root: string }) => [
      { path: root + '/linked', branch: 'feature', bare: false, detached: false },
    ],
    // Stop at the typed host boundary, without an editor, system window or any real repository.
    logOpenTab: deferred().promise,
    repoReadFile: deferred().promise,
    diffGetDiff: deferred().promise,
    blameBlameFile: [],
    blameFileContent: 'fixture',
  });
  if (liveLog)
    rpcTransport.replies({
      logOpenTab: ({
        repoRoots: [root],
        options,
        filters,
      }: {
        repoRoots: string[];
        options: unknown;
        filters: unknown;
      }) => {
        const head = { branch: 'main', detached: false, operation: 'none' };
        return {
          root,
          options,
          filters,
          head,
          refs: [],
          mode: 'log',
          title: 'Log',
          tabId: root,
          multi: false,
          repos: [{ root, name: 'project', head, color: 1 }],
          me: { name: 'Fixture', email: '' },
          settings: { columns: { author: true }, columnWidths: { author: 120 }, rightWidth: 400 },
        };
      },
      logTabCall: { start: 0, rows: [], total: 0, done: true, gen: 1 },
    });
  await act(async () => {
    render(<App />);
  });
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const b = await tabs.findByRole('tab', { selected: false });
  expect(b.getAttribute('data-tip')).toBe(second.root);
  await act(async () => {
    fireEvent.click(b);
  });
  expect(selectedRepo()).toBe(second.root);
}

async function mount(defaultAction: DoubleClickAction) {
  await start(defaultAction);
  await screen.findByText('neighbor.txt');
  fireEvent.mouseDown(row('neighbor.txt'));
}

function options(checked: DoubleClickAction) {
  const tabs = within(document.querySelector<HTMLElement>('.commit-sidebar .tw-tabs')!);
  fireEvent.click(tabs.getByRole('button', { name: 'Options' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Show on Double-Click' }));
  const choices = within(screen.getAllByRole('menu')[1]).getAllByRole('menuitem');
  expect(choices.map((el) => el.textContent)).toEqual(['Show Diff on Double-Click', 'Show Source on Double-Click']);
  expect(choices.map((el) => !!el.querySelector('.menu-icon > *'))).toEqual([checked === 'diff', checked === 'source']);
  return { diff: choices[0], source: choices[1] };
}

function gitMenu(file = row()) {
  fireEvent.contextMenu(file);
  fireEvent.click(screen.getByRole('menuitem', { name: 'Git' }));
  return within(screen.getAllByRole('menu')[1]);
}

async function openRow(entry: 'double-click' | 'Enter', file = row()) {
  tree().focus();
  fireEvent.mouseDown(file);
  expect(file.getAttribute('aria-selected')).toBe('true');
  expect(document.activeElement).toBe(tree());
  await act(async () => {
    if (entry === 'double-click') fireEvent.dblClick(file);
    else fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
  });
}

function checkReads(action: 'diff' | 'source' | 'blame' | 'history' | 'none', root = second.root) {
  expect(calls('repoReadFile')).toEqual(action === 'source' ? [{ root, path }] : []);
  expect(calls('diffGetDiff')).toEqual(
    action === 'diff' ? [{ repoRoot: root, path, before: 'HEAD', after: '', context: expect.any(Number) }] : [],
  );
  const blame = action === 'blame' ? [{ repoRoot: root, path, revision: 'HEAD' }] : [];
  expect(calls('blameBlameFile')).toEqual(blame);
  expect(calls('blameFileContent')).toEqual(blame);
  expect(histories()).toEqual(
    action === 'history'
      ? [
          expect.objectContaining({
            multi: false,
            repoRoots: [root],
            filters: expect.objectContaining({ paths: [path] }),
          }),
        ]
      : [],
  );
  expect(
    rpcTransport
      .methods()
      .filter((m) =>
        /^(commitOpenSource|commitShowDiff|commitSetIncluded|commitCommit|repoWriteFile|appOpenInEditor)/.test(m),
      ),
  ).toEqual([]);
}

describe('Commit tree through the application shell', () => {
  it('B039: active-root Commit never offers Repository grouping even with a saved multi-root setting', async () => {
    await mount('diff');
    const initial = calls('appSetActiveRepo');
    for (const enabled of [false, true]) {
      const state = workspace('diff');
      state.settings.groupByRepository = enabled;
      act(() => rpcTransport.emitEvent('commitStateEvent', { state }));
      const sidebar = within(document.querySelector<HTMLElement>('.commit-sidebar')!);
      fireEvent.click(sidebar.getByRole('button', { name: 'View Options' }));
      expect(screen.getByRole('menuitem', { name: 'Directory' })).toBeTruthy();
      expect(screen.queryByRole('menuitem', { name: 'Repository' })).toBeNull();
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(selectedRepo()).toBe(second.root);
      expect(row().querySelector<HTMLInputElement>('.tree-check')!.checked).toBe(false);
    }
    expect(calls('appSetActiveRepo')).toEqual(initial);
    expect(calls('commitSetSettings')).toEqual([]);
    checkReads('none');
  });

  it('D-C18.2: Commit Merge shows the standalone host refusal on the selected clone without accepting either side', async () => {
    await mount('diff');
    const state = workspace('diff');
    const chosen = 'chosen[1].txt';
    state.conflicts = repos.flatMap(({ root }) =>
      [chosen, 'chosen1.txt'].map((name) => ({ root, path: name, status: 'U' as const })),
    );
    for (const repo of state.repos) repo.operation = 'merge';
    act(() => rpcTransport.emitEvent('commitStateEvent', { state }));
    fireEvent.click(
      within(document.querySelector<HTMLElement>('.commit-sidebar')!).getByRole('button', { name: 'Expand All' }),
    );
    const message =
      'file ' +
      chosen +
      ' cannot be merged in the three-pane window (binary or deleted/modified); accept a side instead';
    rpcTransport.reply('commitMergeConflict', () => {
      rpcTransport.emitEvent('appToastEvent', {
        toast: { id: 'unsupported', level: 'error', title: 'Merge', message },
      });
      throw new Error(message);
    });
    fireEvent.mouseDown(row('chosen1.txt'));
    fireEvent.contextMenu(row(chosen));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /^Merge…/ }));
    });
    expect(calls('commitMergeConflict')).toEqual([{ key: second.root + '\0' + chosen }]);
    expect(document.querySelector('.shell-toast.error .toast-message')?.textContent).toBe(message);
    expect(document.querySelectorAll('.shell-toast')).toHaveLength(1);
    expect(rpcTransport.methods().filter((m) => /^commit(Accept|Rollback|Revert)/.test(m))).toEqual([]);
    expect(selectedRepo()).toBe(second.root);
    expect(row(chosen)).toBeTruthy();
  });

  const showPreview = (enabled: boolean) => {
    const tabs = within(document.querySelector<HTMLElement>('.commit-sidebar .tw-tabs')!);
    fireEvent.click(tabs.getByRole('button', { name: 'Options' }));
    const option = screen.getByRole('menuitem', { name: 'Show Diff Preview' });
    expect(!!option.querySelector('.menu-icon > *')).toBe(!enabled);
    fireEvent.click(option);
    expect(rpcTransport.paramsOf('commitSetSettings')).toEqual({ showDiffPreview: enabled });
    const state = workspace('diff');
    state.settings.showDiffPreview = enabled;
    rpcTransport.reply('commitReady', { state, draft: '' });
    act(() => rpcTransport.emitEvent('commitStateEvent', { state }));
  };
  const previewBody = () => document.querySelector('.tab-view.active .diff-body')?.textContent;
  const advancePreview = async () => {
    act(() => {
      vi.advanceTimersByTime(200);
    });
    // The debounced shell update mounts DiffViewer, which fetches in its own effect.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
  };
  const diff = (file: string, text: string) => ({
    path: file,
    oldTotal: 1,
    newTotal: 1,
    binary: false,
    hunks: [
      {
        oldStart: 1,
        oldLines: 1,
        newStart: 1,
        newLines: 1,
        lines: [
          { t: '-', s: 'base' },
          { t: '+', s: text },
        ],
      },
    ],
  });

  it('B012: Options follows selection, survives a sidebar remount and cancels pending work when disabled', async () => {
    await mount('diff');
    rpcTransport.reply('diffGetDiff', ({ path: file }: { path: string }) => diff(file, 'current ' + file));
    vi.useFakeTimers();
    try {
      await advancePreview();
      expect(calls('diffGetDiff')).toEqual([]);
      showPreview(true);
      await advancePreview();
      expect(previewBody()).toContain('current ' + other);
      expect(calls('diffGetDiff')).toEqual([expect.objectContaining({ repoRoot: second.root, path: other })]);
      const panel = within(document.querySelector<HTMLElement>('.shell-sidebar')!);
      fireEvent.click(panel.getByRole('button', { name: 'Hide' }));
      expect(tree()).toBeNull();
      const rail = within(document.querySelector<HTMLElement>('.side-stripe')!);
      await act(async () => {
        fireEvent.click(rail.getByRole('button', { name: 'Commit' }));
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(calls('commitReady')).toHaveLength(2);
      fireEvent.mouseDown(row());
      await advancePreview();
      expect(previewBody()).toContain('current ' + path);
      const reads = calls('diffGetDiff');
      expect(reads.at(-1)).toMatchObject({ repoRoot: second.root, path });
      fireEvent.mouseDown(row('neighbor.txt'));
      showPreview(false);
      await advancePreview();
      // Turning off auto-follow must not close or replace an existing, potentially editable tab.
      expect(previewBody()).toContain('current ' + path);
      expect(calls('diffGetDiff')).toEqual(reads);
      expect(calls('commitSetSettings')).toEqual([{ showDiffPreview: true }, { showDiffPreview: false }]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('B023: the last selected file wins over delayed replies and queued previews from the other repository', async () => {
    await mount('diff');
    const late = deferred<ReturnType<typeof diff>>();
    rpcTransport.reply('diffGetDiff', ({ repoRoot, path: file }: { repoRoot: string; path: string }) =>
      file === other ? late.promise : diff(file, repoRoot === first.root ? 'A working bytes' : 'B working bytes'),
    );
    vi.useFakeTimers();
    try {
      showPreview(true);
      await advancePreview();
      expect(calls('diffGetDiff')[0]).toMatchObject({ repoRoot: second.root, path: other });
      fireEvent.mouseDown(row());
      await advancePreview();
      expect(previewBody()).toContain('B working bytes');
      await act(async () => {
        late.resolve(diff(other, 'late neighbor'));
      });
      expect(previewBody()).not.toContain('late neighbor');
      expect(previewBody()).toContain('B working bytes');
      fireEvent.mouseDown(row('neighbor.txt'));
      await act(async () => {
        rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root });
      });
      fireEvent.mouseDown(row());
      await advancePreview();
      expect(selectedRepo()).toBe(first.root);
      expect(previewBody()).toContain('A working bytes');
      expect(previewBody()).not.toContain('B working bytes');
      expect(calls('diffGetDiff').map((p) => [p.repoRoot, p.path, p.before, p.after])).toEqual([
        [second.root, other, 'HEAD', ''],
        [second.root, path, 'HEAD', ''],
        [first.root, path, 'HEAD', ''],
      ]);
      expect(
        rpcTransport.methods().filter((m) => /^(commitAddToVcs|commitSetIncluded|commitCommit|repoWriteFile)/.test(m)),
      ).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('B063: Jump to Source opens the right-clicked working file, not the previous selection or deleted path', async () => {
    await mount('diff');
    rpcTransport.reply('repoReadFile', ({ root, path: file }: { root: string; path: string }) => ({
      root,
      path: file,
      content: 'working ' + root,
      kind: 'text',
      size: 26,
      mtimeMs: 123,
      readonly: false,
    }));
    fireEvent.contextMenu(row('deleted.txt'));
    expect(screen.queryByRole('menuitem', { name: /^Jump to Source/ })).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.mouseDown(row('neighbor.txt'));
    fireEvent.contextMenu(row());
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /^Jump to Source/ }));
    });
    await waitFor(() =>
      expect(document.querySelector('.tab-view.active .cm-content')?.textContent).toBe('working ' + second.root),
    );
    checkReads('source');
    expect(selectedRepo()).toBe(second.root);
  });

  it.each([
    { mode: 'diff', entry: 'double-click' },
    { mode: 'diff', entry: 'Enter' },
    { mode: 'source', entry: 'double-click' },
    { mode: 'source', entry: 'Enter' },
  ] as const)(
    'B013–015/B024/B029: $entry honors the selected $mode setting and active clone',
    async ({ mode, entry }) => {
      const initial = mode === 'diff' ? 'source' : 'diff';
      await mount(initial);
      fireEvent.mouseDown(row());
      fireEvent.click(options(initial)[mode]);
      expect(calls('commitSetSettings')).toEqual([{ doubleClick: mode }]);
      act(() => rpcTransport.emitEvent('commitStateEvent', { state: workspace(mode) }));
      options(mode);
      fireEvent.keyDown(document, { key: 'Escape' });
      if (mode === 'source') {
        await openRow(entry, row('deleted.txt'));
        checkReads('none');
      }
      await openRow(entry);
      checkReads(mode);
      expect(selectedRepo()).toBe(second.root);
    },
  );

  it.each([
    { id: 'B086', action: 'blame', label: /^Annotate with Git Blame/ },
    { id: 'B087', action: 'history', label: /^Show History/ },
    { id: 'B088', action: 'diff', label: /^Compare with Same Repository Version/ },
  ] as const)('$id: Git submenu opens only $action for the right-clicked path', async ({ action, label }) => {
    await mount('source');
    const item = gitMenu().getByRole('menuitem', { name: label });
    await act(async () => {
      fireEvent.click(item);
    });
    checkReads(action);
    expect(selectedRepo()).toBe(second.root);
  });

  it('B080 opens the actual Copy as Patch item and sends only explicitly selected keys to the host', async () => {
    await mount('source');
    rpcTransport.reply('commitCopyPatch', undefined);
    fireEvent.mouseDown(row(), { metaKey: true });
    fireEvent.contextMenu(row());
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(calls('commitCopyPatch')).toEqual([]);
    fireEvent.contextMenu(row());
    fireEvent.click(screen.getByRole('menuitem', { name: /^Copy as Patch to Clipboard/ }));
    expect(calls('commitCopyPatch')).toHaveLength(1);
    expect(calls('commitCopyPatch')[0].keys).toEqual(
      expect.arrayContaining([second.root + '\0' + path, second.root + '\0' + other]),
    );
    expect(calls('commitCopyPatch')[0].keys).toHaveLength(2);
    expect(calls('dialogSubmit')).toEqual([]);
  });

  it('hides single-file actions on multi-selection and history/blame on untracked files', async () => {
    await mount('source');
    fireEvent.mouseDown(row(), { metaKey: true });
    expect(within(tree()).getAllByRole('treeitem', { selected: true })).toHaveLength(2);
    const many = gitMenu();
    expect(many.queryByText('Show History')).toBeNull();
    expect(many.queryByText('Annotate with Git Blame')).toBeNull();
    expect(many.queryByText('Compare with Same Repository Version')).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.click(
      within(document.querySelector<HTMLElement>('.commit-sidebar')!).getByRole('button', { name: 'Expand All' }),
    );
    const untracked = gitMenu(row('untracked.txt'));
    expect(untracked.queryByText('Show History')).toBeNull();
    expect(untracked.queryByText('Annotate with Git Blame')).toBeNull();
    checkReads('none');
  });

  it('dismisses the old Git submenu before opening the same path in another clone', async () => {
    await mount('source');
    gitMenu().getByRole('menuitem', { name: /^Show History/ });
    await act(async () => {
      rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root });
    });
    expect(selectedRepo()).toBe(first.root);
    expect(screen.queryByRole('menu')).toBeNull();
    checkReads('none');
    const item = gitMenu().getByRole('menuitem', { name: /^Show History/ });
    await act(async () => {
      fireEvent.click(item);
    });
    checkReads('history', first.root);
  });
});

describe('Commit sidebar entry points', () => {
  const panel = () => within(document.querySelector<HTMLElement>('.shell-sidebar')!);
  const rail = () => within(document.querySelector<HTMLElement>('.side-stripe')!);
  const message = () => panel().getByRole('textbox', { name: 'Commit Message' });

  async function collapsed(last: 'commit' | 'worktrees') {
    rpcTransport
      .persistedValue('app', 'shell.sidebarVisible', false)
      .persistedValue('app', 'shell.sideView', last)
      .persistedValue('commit', 'message:' + first.root, 'A draft')
      .persistedValue('commit', 'message:' + second.root, 'B draft');
    await start('diff');
    expect(document.querySelector('.shell-sidebar')).toBeNull();
    expect(calls('opsWorktrees')).toEqual([]);
  }

  async function palette(text: string) {
    act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
    const dialog = within(screen.getByRole('dialog', { name: 'Command Palette' }));
    fireEvent.input(dialog.getByRole('combobox'), { target: { value: text } });
    const option = dialog.getByRole('option', { name: new RegExp(text) });
    if (text === 'Commit…') expect(option.textContent).toContain(selectedRepo()!);
    await act(async () => {
      fireEvent.click(option);
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  }

  it('B001: Commit on the collapsed rail replaces the previously visible Worktrees', async () => {
    await collapsed('worktrees');
    await act(async () => {
      fireEvent.click(rail().getByRole('button', { name: 'Commit' }));
    });
    expect(await panel().findByRole('textbox', { name: 'Commit Message' })).toHaveProperty('value', 'B draft');
    expect(panel().getByRole('button', { name: 'Worktrees' })).toHaveProperty('ariaPressed', 'false');
    expect(selectedRepo()).toBe(second.root);
  });

  it.each(['B003 rail', 'B005 palette'])('%s opens Worktrees on B and follows the next active clone', async (entry) => {
    await collapsed('commit');
    if (entry === 'B003 rail') {
      await act(async () => {
        fireEvent.click(rail().getByRole('button', { name: 'Worktrees' }));
      });
    } else await palette('Open Worktrees');
    const list = await panel().findByText(second.root + '/linked');
    expect(list.closest<HTMLElement>('.side-view')?.style.display).toBe('flex');
    expect(panel().queryByRole('textbox', { name: 'Commit Message' })).toBeNull();
    expect(calls('opsWorktrees')).toEqual([{ root: second.root, op: 'list' }]);
    await act(async () => {
      rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root });
    });
    await panel().findByText(first.root + '/linked');
    expect(panel().queryByText(second.root + '/linked')).toBeNull();
    expect(calls('opsWorktrees')).toEqual([
      { root: second.root, op: 'list' },
      { root: first.root, op: 'list' },
    ]);
  });

  it.each(['commit', 'shelf', 'stash'])(
    'B006: the palette restores the visible B editor from saved %s without replaying focus on A',
    async (tab) => {
      rpcTransport.persistedValue('commit', 'tab', tab);
      await collapsed('worktrees');
      await palette('Commit…');
      await screen.findByText('neighbor.txt');
      expect(message()).toHaveProperty('value', 'B draft');
      await waitFor(() => expect(document.activeElement).toBe(message()));
      const next = within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', {
        selected: false,
      });
      next.focus();
      await act(async () => {
        fireEvent.click(next);
      });
      expect(selectedRepo()).toBe(first.root);
      expect(message()).toHaveProperty('value', 'A draft');
      expect(document.activeElement).not.toBe(message());
      expect(calls('commitCommit')).toEqual([]);
    },
  );

  it('B006: a new command on A focuses A; ordinary rail reopen preserves the user’s Shelf choice', async () => {
    await collapsed('worktrees');
    await palette('Commit…');
    await waitFor(() => expect(document.activeElement).toBe(message()));
    await act(async () => {
      rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root });
    });
    fireEvent.click(panel().getByRole('button', { name: 'Shelf' }));
    await palette('Commit…');
    expect(message()).toHaveProperty('value', 'A draft');
    await waitFor(() => expect(document.activeElement).toBe(message()));
    fireEvent.click(panel().getByRole('button', { name: 'Shelf' }));
    fireEvent.click(panel().getByRole('button', { name: 'Hide' }));
    await act(async () => {
      fireEvent.click(rail().getByRole('button', { name: 'Commit' }));
    });
    expect(panel().getByRole('button', { name: 'Shelf' }).getAttribute('aria-pressed')).toBe('true');
    expect(panel().queryByRole('textbox', { name: 'Commit Message' })).toBeNull();
  });

  it('B006: a late ready result cannot carry a B focus request to A or back', async () => {
    await collapsed('worktrees');
    const ready = deferred<unknown>();
    rpcTransport.reply('commitReady', ready.promise);
    await palette('Commit…');
    await act(async () => {
      rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root });
    });
    await act(async () => {
      ready.resolve({ state: workspace('diff'), draft: '' });
    });
    expect(message()).toHaveProperty('value', 'A draft');
    expect(document.activeElement).not.toBe(message());
    await act(async () => {
      rpcTransport.emitEvent('appActiveRepoEvent', { root: second.root });
    });
    expect(message()).toHaveProperty('value', 'B draft');
    expect(document.activeElement).not.toBe(message());
  });

  it('B006: choosing Stash while the editor is loading cancels pending focus', async () => {
    await collapsed('commit');
    const ready = deferred<unknown>();
    rpcTransport.reply('commitReady', ready.promise);
    await palette('Commit…');
    const stash = panel().getByRole('button', { name: 'Stash' });
    stash.focus();
    fireEvent.click(stash);
    await act(async () => {
      ready.resolve({ state: workspace('diff'), draft: '' });
    });
    expect(stash.getAttribute('aria-pressed')).toBe('true');
    expect(document.activeElement).toBe(stash);
    expect(panel().queryByRole('textbox', { name: 'Commit Message' })).toBeNull();
  });

  function showOptions() {
    const tabs = within(document.querySelector<HTMLElement>('.commit-sidebar .tw-tabs')!);
    const trigger = tabs.getByRole('button', { name: 'Options' });
    fireEvent.click(trigger);
    expect(trigger.getAttribute('aria-expanded')).toBe('true');
    return within(screen.getByRole('menu'));
  }

  it('B011/B016: resize to the minimum 180px and use Options to show the bottom Git Console', async () => {
    await mount('diff');
    expect(document.querySelector('.shell-console')).toBeNull();
    fireEvent.mouseDown(document.querySelector('.shell-side-resizer')!);
    fireEvent.mouseMove(document, { clientX: 10 });
    fireEvent.mouseUp(document);
    expect(document.querySelector<HTMLElement>('.shell-sidebar')?.style.width).toBe('180px');
    fireEvent.click(showOptions().getByText('Show Git Console'));
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.querySelector('.shell-console .git-console .title')?.textContent).toBe('Git Console');
    expect(selectedRepo()).toBe(second.root);
  });

  it('D-F01: F4, Blame line and Quick Open reuse one working file per clone', async () => {
    await start('source');
    rpcTransport.replies({
      repoReadFile: ({ root }: { root: string }) => ({
        root,
        path,
        kind: 'text',
        content: root + '\nworking two\nworking three',
        size: 50,
        mtimeMs: 123,
        readonly: false,
      }),
      repoListFiles: ({ root }: { root: string }) => ({ root, files: [other, path] }),
      blameBlameFile: [
        {
          hash: 'b'.repeat(40),
          line: 2,
          originalLine: 0,
          filename: other,
          author: 'Blake',
          authorTime: 1234,
          summary: 'target',
        },
      ],
      blameFileContent: 'one\ntwo\nhistorical three',
    });
    const current = () => document.querySelector<HTMLElement>('.tab-view.active .file-viewer .cm-content');
    const quick = async () => {
      fireEvent.keyDown(window, { key: 'p', ctrlKey: !isMac, metaKey: isMac });
      fireEvent.click(await screen.findByRole('option', { name: /笔记/ }));
      await waitFor(() => expect(current()).toBeTruthy());
    };
    fireEvent.mouseDown(row());
    fireEvent.keyDown(tree(), { key: 'F4' });
    await waitFor(() => expect(current()?.textContent).toContain(second.root));
    const original = current()!;
    fireEvent.click(gitMenu().getByRole('menuitem', { name: /^Annotate with Git Blame/ }));
    fireEvent.contextMenu(await screen.findByText('historical three'));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Edit Source' }));
    await waitFor(() => expect(document.activeElement).toBe(original));
    const view = EditorView.findFromDOM(original)!;
    expect(view.state.doc.lineAt(view.state.selection.main.head).text).toBe('working three');
    await quick();
    expect(current()).toBe(original);
    fireEvent.click(
      within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', { selected: false }),
    );
    await quick();
    expect(current()).not.toBe(original);
    expect(current()?.textContent).toContain(first.root);
    expect(calls('repoListFiles')).toEqual([{ root: second.root }, { root: first.root }]);
    expect(document.querySelectorAll('.tab-view .file-viewer .cm-content')).toHaveLength(2);
    expect(calls('repoWriteFile')).toEqual([]);
  });

  it('D-B03: Blame waits for its own main log and stays put for filtered or stale results', async () => {
    await start('diff', true);
    const hash = 'b'.repeat(40);
    rpcTransport.replies({
      blameBlameFile: [{ hash, line: 2, filename: path, author: 'Blake', authorTime: 1234, summary: 'target' }],
      blameFileContent: 'one\ntwo\ntarget',
      logSelectRow: { selected: false },
    });
    fireEvent.click(gitMenu().getByRole('menuitem', { name: /^Annotate with Git Blame/ }));
    const annotation = await screen.findByRole('button', { name: /Blake/ });
    const select = async () => {
      await act(async () => {
        fireEvent.click(annotation);
      });
      expect(rpcTransport.last('logSelectRow')).toMatchObject({ scope: second.root, params: { hash } });
    };

    await select();
    expect(annotation.closest('.tab-view.active')).toBeTruthy();
    await screen.findByText('Commit bbbbbbbb is not visible in the main log.');
    const pending = deferred<{ selected: boolean }>();
    rpcTransport.reply('logSelectRow', pending.promise);
    await select();
    expect(annotation.closest('.tab-view.active')).toBeTruthy();
    fireEvent.click(
      within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', { selected: false }),
    );
    await act(async () => {
      pending.resolve({ selected: true });
    });
    expect(selectedRepo()).toBe(first.root);
    fireEvent.click(
      within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', { selected: false }),
    );
    expect(annotation.closest('.tab-view.active')).toBeTruthy();

    rpcTransport.reply('logSelectRow', { selected: true });
    await select();
    const target = document.getElementById('log-tab-' + second.root)!.querySelector<HTMLElement>('.log-table')!;
    await waitFor(() => expect(document.activeElement).toBe(target));
    expect(target.closest('.tab-view.active')).toBeTruthy();
    expect(selectedRepo()).toBe(second.root);
    expect(calls('logOpenTab').map((call) => call.repoRoots)).toEqual([[first.root], [second.root]]);
    checkReads('blame');
  });

  it('B017: Show Git Log restores the active clone’s main log and focuses its table', async () => {
    await start('source', true);
    await screen.findByText('neighbor.txt');
    const table = document.getElementById('log-tab-' + second.root)!.querySelector<HTMLElement>('.log-table')!;
    expect(table.closest('.tab-view.active')).toBeTruthy();
    await openRow('Enter');
    expect(table.closest('.tab-view.active')).toBeNull();
    expect(calls('repoReadFile')).toEqual([{ root: second.root, path }]);
    fireEvent.click(showOptions().getByText('Show Git Log'));
    expect(table.closest('.tab-view.active')).toBeTruthy();
    await waitFor(() => expect(document.activeElement).toBe(table));
    expect(selectedRepo()).toBe(second.root);
    expect(calls('logOpenTab').map((call) => call.repoRoots)).toEqual([[first.root], [second.root]]);
  });
});
