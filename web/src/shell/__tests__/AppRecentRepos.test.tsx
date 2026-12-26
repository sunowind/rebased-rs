import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { RecentRepo, RepoSummary } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
const mainWindow = vi.hoisted(() => ({
  onCloseRequested: vi.fn(async (_listener: (event: { preventDefault(): void }) => void) => () => {}),
  destroy: vi.fn<() => Promise<void>>(),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => mainWindow }));

installDomShims();

const repo: RepoSummary = {
  root: '/fixture/project',
  name: 'project',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: false,
};
const recent: RecentRepo = { root: repo.root, name: repo.name, lastOpenedAt: 100 };
const other: RepoSummary = { ...repo, root: '/fixture/other', name: 'other' };
const otherRecent: RecentRepo = { ...recent, root: other.root, name: other.name };
const state = (recentRepos: RecentRepo[] = [], repos: RepoSummary[] = []) => ({
  repos,
  recentRepos,
  activeRepo: repos[0] ?? null,
  theme: { themeClass: 'ij-light', dark: false },
  settings: {},
});

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
  mainWindow.onCloseRequested.mockClear();
  mainWindow.destroy.mockReset();
});

it('shows a just-closed repository on Welcome and opens it again without a reload', async () => {
  const opening = deferred<ReturnType<typeof state>>();
  rpcTransport.replies({
    appGetState: state(),
    appGetConsoleHistory: [],
    appPickAndOpenRepo: () => {
      rpcTransport.reply('appGetState', () => opening.promise);
      rpcTransport.emitEvent('appReposEvent', { repos: [repo] });
      return repo;
    },
    appCloseRepo: () => {
      rpcTransport.reply('appGetState', state([recent]));
      rpcTransport.emitEvent('appReposEvent', { repos: [] });
    },
    appOpenRepo: repo,
  });

  await act(() => {
    render(<App />);
  });
  expect(screen.getByText('No recent repositories')).toBeTruthy();
  await act(() => {
    fireEvent.click(
      screen.getAllByRole('button', { name: 'Open Repository…' }).find((button) => button.closest('.shell-welcome'))!,
    );
  });
  expect(screen.getByRole('tab', { name: /project/ }).getAttribute('aria-selected')).toBe('true');
  await act(() => {
    fireEvent.click(screen.getByRole('button', { name: 'Close project' }));
  });
  expect(await screen.findByText('/fixture/project')).toBeTruthy();

  // A read started for the earlier open must not overwrite the newer list on Welcome.
  await act(() => opening.resolve(state([], [repo])));
  await act(() => {
    fireEvent.click(screen.getByText('/fixture/project').closest('button')!);
  });
  expect(rpcTransport.paramsOf('appOpenRepo')).toEqual({ path: '/fixture/project' });
});

it('A92: a native File menu pick opens and visibly selects the exact second repository', async () => {
  const pick = deferred<RepoSummary>();
  rpcTransport.replies({
    appGetState: state([recent], [repo]),
    appGetConsoleHistory: [],
    appPickAndOpenRepo: () => pick.promise,
  });
  await act(async () => {
    render(<App />);
  });
  await act(() => rpcTransport.emitEvent('appReposEvent', { repos: [repo] }));
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();

  await act(() => {
    rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openRepository' });
    rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openRepository' });
  });
  expect(rpcTransport.callsOf('appPickAndOpenRepo')).toHaveLength(1);
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();

  await act(async () => {
    rpcTransport.reply('appGetState', { ...state([recent, otherRecent], [repo, other]), activeRepo: other });
    rpcTransport.emitEvent('appReposEvent', { repos: [repo, other] });
    pick.resolve(other);
    await pick.promise;
  });
  expect((await roots.findByRole('tab', { name: /other/, selected: true })).getAttribute('data-tip')).toBe(other.root);
  expect(roots.getByRole('tab', { name: /project/, selected: false })).toBeTruthy();
  expect(rpcTransport.callsOf('appSetActiveRepo')).toHaveLength(0); // the picker already activated it
});

it('A92: cancelling or rejecting the native File picker preserves the current repo', async () => {
  rpcTransport.replies({
    appGetState: state([recent, otherRecent], [repo, other]),
    appGetConsoleHistory: [],
    appPickAndOpenRepo: null,
  });
  await act(async () => {
    render(<App />);
  });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const choose = () => act(async () => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openRepository' }));
  await choose();
  expect(rpcTransport.callsOf('appPickAndOpenRepo')).toHaveLength(1);
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(screen.queryByText(/not a git repository/)).toBeNull();

  rpcTransport.reply('appPickAndOpenRepo', () => {
    throw new Error('not a git repository: /fixture/not-git');
  });
  await choose();
  expect(await screen.findByText('not a git repository: /fixture/not-git')).toBeTruthy();
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(rpcTransport.callsOf('appSetActiveRepo')).toHaveLength(0);
});

it('opens the refused linked worktree and switches to Commit for that directory', async () => {
  const linked = { ...repo, root: '/fixture/linked-worktree', name: 'linked-worktree', activeBranch: 'pr-11' };
  const removeError = `fatal: '${linked.root}' contains modified or untracked files, use --force to delete it`;
  rpcTransport.replies({
    appGetState: state([], [repo]),
    appGetConsoleHistory: [],
    opsWorktrees: (params: { op: string }) =>
      params.op === 'remove'
        ? { status: 'error', output: removeError }
        : [
            { path: repo.root, branch: 'main', bare: false, detached: false },
            { path: linked.root, branch: 'pr-11', bare: false, detached: false },
          ],
    appOpenRepo: () => {
      rpcTransport.emitEvent('appReposEvent', { repos: [repo, linked] });
      return linked;
    },
  });
  await act(() => {
    render(<App />);
  });
  await act(() => rpcTransport.emitEvent('appReposEvent', { repos: [repo] }));
  fireEvent.click(screen.getByRole('button', { name: 'Worktrees', pressed: false }));
  const row = (await screen.findByText(linked.root)).closest('.worktrees-row')!;
  fireEvent.click(within(row as HTMLElement).getByRole('button', { name: 'Remove…' }));
  fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Open Worktree' }));

  expect(rpcTransport.callsOf('appOpenRepo')).toHaveLength(1);
  expect(rpcTransport.paramsOf('appOpenRepo')).toEqual({ path: linked.root });
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  expect(await tabs.findByRole('tab', { name: /linked-worktree/, selected: true })).toBeTruthy();
  expect(tabs.getByRole('tab', { name: /project/, selected: false })).toBeTruthy();
  const worktreesTab = screen.getByRole('button', { name: 'Worktrees', pressed: false });
  expect(within(worktreesTab.parentElement!).getByRole('button', { name: 'Commit', pressed: true })).toBeTruthy();
});

it('does not apply the active repo from a recents snapshot', async () => {
  rpcTransport.replies({
    appGetState: state([], [repo, other]),
    appGetConsoleHistory: [],
    appSetActiveRepo: other,
  });

  await act(() => {
    render(<App />);
  });
  const refresh = deferred<ReturnType<typeof state>>();
  rpcTransport.reply('appGetState', () => refresh.promise);
  await act(() => {
    rpcTransport.emitEvent('appReposEvent', { repos: [repo, other] });
  });
  await act(() => {
    fireEvent.click(screen.getByRole('tab', { name: /other/ }));
  });
  await act(() => {
    refresh.resolve(state([recent], [repo, other]));
  });
  expect(screen.getByRole('tab', { name: /other/ }).getAttribute('aria-selected')).toBe('true');
});

it('finishes a clean close once and accepts a new request if destruction fails', async () => {
  rpcTransport.replies({ appGetState: state(), appGetConsoleHistory: [] });
  const pending = deferred<void>();
  mainWindow.destroy.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(undefined);
  await act(() => {
    render(<App />);
  });
  const request = mainWindow.onCloseRequested.mock.calls[0][0];
  const preventDefault = vi.fn();
  await act(() => {
    request({ preventDefault });
    request({ preventDefault });
  });
  expect(preventDefault).toHaveBeenCalledTimes(2);
  expect(mainWindow.destroy).toHaveBeenCalledTimes(1);

  await act(() => pending.reject(new Error('Cannot close fixture window')));
  expect(await screen.findByText('Cannot close fixture window')).toBeTruthy();
  await act(() => request({ preventDefault }));
  expect(mainWindow.destroy).toHaveBeenCalledTimes(2);
});

function palette(query: string) {
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const dialog = within(screen.getByRole('dialog', { name: 'Command Palette' }));
  fireEvent.input(dialog.getByRole('combobox'), { target: { value: query } });
  return dialog;
}

async function openFile(root: string, path: string) {
  rpcTransport.replies({
    repoListFiles: { root, files: [path] },
    repoReadFile: {
      root,
      path,
      kind: 'text',
      content: 'file\n',
      size: 5,
      mtimeMs: 111,
      mime: 'text/plain',
      readonly: false,
    },
  });
  fireEvent.click(palette('Quick Open File').getByRole('option', { name: /Quick Open File/ }));
  const name = new RegExp(path.replace('.', '\\.'));
  fireEvent.click(await screen.findByRole('option', { name }));
  expect(rpcTransport.paramsOf('repoListFiles')).toEqual({ root });
  expect(rpcTransport.paramsOf('repoReadFile')).toEqual({ root, path });
  expect(screen.getByRole('tab', { name, selected: true })).toBeTruthy();
}

it('closes the active second repository from the palette, restores the first file and reopens the second without its old tabs', async () => {
  const both = state([recent, otherRecent], [repo, other]);
  rpcTransport.replies({
    appGetState: both,
    appGetConsoleHistory: [],
    appSetActiveRepo: (params: unknown) => params,
    appCloseRepo: () => {
      rpcTransport.reply('appGetState', state([otherRecent, recent], [repo]));
      rpcTransport.emitEvent('appReposEvent', { repos: [repo] });
    },
    appOpenRepo: () => {
      rpcTransport.reply('appGetState', { ...both, activeRepo: other });
      rpcTransport.emitEvent('appReposEvent', { repos: [repo, other] });
      return other;
    },
  });
  await act(() => {
    render(<App />);
  });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  await openFile(repo.root, 'first.txt');
  fireEvent.click(roots.getByRole('tab', { name: /other/ }));
  await openFile(other.root, 'second.txt');

  const close = palette('Close Current Repository').getByRole('option', { name: /Close Current Repository/ });
  expect(close.textContent).toContain(other.root);
  await act(async () => {
    fireEvent.click(close);
  });
  expect(rpcTransport.callsOf('appCloseRepo').map((c) => c.params)).toEqual([{ root: other.root }]);
  expect(roots.getAllByRole('tab')).toHaveLength(1);
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(screen.getByRole('tab', { name: /first\.txt/, selected: true })).toBeTruthy();
  expect(screen.queryByRole('tab', { name: /second\.txt/ })).toBeNull();

  const reopen = palette('#other').getByRole('option', { name: /\/fixture\/other/ });
  fireEvent.click(reopen);
  expect(rpcTransport.callsOf('appOpenRepo').map((c) => c.params)).toEqual([{ path: other.root }]);
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(await roots.findByRole('tab', { name: /other/, selected: true })).toBeTruthy();
  expect(screen.queryByRole('tab', { name: /second\.txt/ })).toBeNull();
  const switchBack = palette('#project').getByRole('option', { name: /\/fixture\/project/ });
  fireEvent.click(switchBack);
  expect(rpcTransport.callsOf('appSetActiveRepo').map((c) => c.params)).toEqual([
    { root: other.root },
    { root: repo.root },
  ]);
  expect(rpcTransport.callsOf('appOpenRepo')).toHaveLength(1);
  expect(screen.getByRole('tab', { name: /first\.txt/, selected: true })).toBeTruthy();
});

it('reports an unavailable palette recent without replacing or duplicating either open repository', async () => {
  const stale = { ...recent, name: 'missing', root: '/fixture/missing' };
  rpcTransport.replies({
    appGetState: { ...state([stale, recent, otherRecent], [repo, other]), activeRepo: other },
    appGetConsoleHistory: [],
    appOpenRepo: () => {
      throw new Error('not a git repository: /fixture/missing');
    },
  });
  await act(() => {
    render(<App />);
  });
  const missing = palette('#missing').getByRole('option', { name: /\/fixture\/missing/ });
  fireEvent.click(missing);
  expect(await screen.findByText('not a git repository: /fixture/missing')).toBeTruthy();
  expect(rpcTransport.callsOf('appOpenRepo').map((c) => c.params)).toEqual([{ path: stale.root }]);
  expect(rpcTransport.callsOf('appSetActiveRepo')).toHaveLength(0);
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(roots.getByRole('tab', { name: /project/, selected: false })).toBeTruthy();
  expect(roots.getByRole('tab', { name: /other/, selected: true })).toBeTruthy();
});

it('retries only the unavailable repository and keeps a late refresh error off the other root', async () => {
  const failed = { ...repo, refreshError: 'git status failed' };
  const unavailable = { ...state([], [other, failed]), activeRepo: failed };
  const pending = deferred<void>();
  rpcTransport.replies({
    appGetState: unavailable,
    appGetConsoleHistory: [],
    appSetActiveRepo: (params: unknown) => params,
    appRefreshRepo: () => pending.promise,
  });
  await act(() => {
    render(<App />);
  });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const warning = 'Repository refresh failed. Displayed status may be out of date.';
  const refresh = () => fireEvent.click(within(screen.getByRole('alert')).getByRole('button', { name: 'Refresh' }));

  expect((await screen.findByRole('alert')).textContent).toContain(warning);
  refresh();
  expect(rpcTransport.callsOf('appRefreshRepo').map((c) => c.args)).toEqual([[repo.root]]);
  fireEvent.click(roots.getByRole('tab', { name: /other/ }));
  await act(async () => {
    pending.reject(new Error('git status failed'));
    rpcTransport.emitEvent('appReposEvent', { repos: unavailable.repos });
  });
  expect(roots.getByRole('tab', { name: /other/, selected: true })).toBeTruthy();
  expect(screen.queryByRole('alert')).toBeNull();

  fireEvent.click(roots.getByRole('tab', { name: /project/ }));
  expect(screen.getByRole('alert').textContent).toContain(warning);
  rpcTransport.reply('appRefreshRepo', null);
  await act(async () => {
    refresh();
  });
  expect(screen.getByRole('alert').textContent).toContain(warning);
  await act(async () => {
    rpcTransport.emitEvent('appReposEvent', { repos: [other, repo] });
  });
  expect(screen.queryByRole('alert')).toBeNull();
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(rpcTransport.callsOf('appRefreshRepo').map((c) => c.args)).toEqual([[repo.root], [repo.root]]);
  expect(rpcTransport.callsOf('appSetActiveRepo').map((c) => c.params)).toEqual([
    { root: other.root },
    { root: repo.root },
  ]);
});

async function chooseAction(title: string) {
  const dialog = palette(title);
  await act(async () => {
    fireEvent.click(dialog.getByRole('option', { name: new RegExp(title.replace(/[.]/g, '\\.')) }));
  });
}

const workspace = () => within(screen.getByRole('tablist', { name: 'Open tabs' }));
const repoTabs = () => within(screen.getByRole('tablist', { name: 'Open repositories' }));
const activePanel = () => document.querySelector<HTMLElement>('.tab-view.active')!;
const zeroWrites = () => {
  expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
  expect(rpcTransport.callsOf('appUpdateSettings')).toHaveLength(0);
};

async function openWorkspace() {
  let n = 0;
  rpcTransport.replies({
    appGetState: state([], [repo, other]),
    appGetConsoleHistory: [],
    appSetActiveRepo: undefined,
    appUpdateSettings: undefined,
    commitReady: {
      draft: '',
      state: {
        repos: [repo, other].map((r) => ({ root: r.root, name: r.name, branch: 'main', operation: 'none' })),
        changelists: [],
        included: [],
        conflicts: [],
        ignored: [],
        unversioned: [],
        shelves: [],
        stashes: [],
        messageHistory: [],
        options: { author: '', signOff: false, extraMoveCommit: false },
        settings: {
          groupByDirectory: false,
          groupByRepository: false,
          showIgnored: false,
          doubleClick: 'diff',
          showDiffPreview: false,
        },
        loading: false,
      },
    },
    commitIdentity: { name: 'Fixture', email: 'fixture@example.invalid' },
    opsWorktrees: ({ root }: { root: string }) => [
      { path: root + '/linked', branch: 'feature', bare: false, detached: false },
    ],
    logOpenTab: ({
      repoRoots: [root],
      options,
      filters,
    }: {
      repoRoots: string[];
      options: unknown;
      filters: unknown;
    }) => {
      const tabId = 'fixture-log-' + ++n;
      const name = root === repo.root ? 'A' : 'B';
      const head = { branch: 'main', hash: 'a'.repeat(40), operation: 'none', detached: false };
      return {
        tabId,
        title: name + ' Log ' + n,
        root,
        options,
        filters,
        refs: [],
        head,
        mode: 'log',
        multi: false,
        repos: [{ root, name, color: 0, head }],
        me: { name: '', email: '' },
        settings: { columns: { author: true }, columnWidths: { author: 120 }, rightWidth: 400 },
      };
    },
    logTabCall: ({ method }: { method: string }) =>
      method === 'rows' ? { rows: [], start: 0, total: 0, done: true, gen: 1 } : undefined,
    logCloseTab: undefined,
  });
  rpcTransport
    .persistedValue('app', 'shell.sidebarVisible', false)
    .persistedValue('commit', 'message:' + repo.root, 'A draft')
    .persistedValue('commit', 'message:' + other.root, 'B draft');
  await act(async () => {
    render(<App />);
  });
}

it('A14/A19: Palette switches an already-open repository and restores its exact active workspace tab', async () => {
  await openWorkspace();
  await openFile(repo.root, 'first.txt');
  const pickRepo = (name: string) => {
    const row = palette('#' + name)
      .getAllByRole('option', { name: new RegExp(name) })
      .find((option) => option.querySelector('.palette-badge'));
    expect(row).toBeTruthy();
    return row!;
  };
  const bRow = pickRepo('other');
  expect(bRow.textContent).toContain('Open');
  await act(async () => {
    fireEvent.click(bRow);
  });
  expect(repoTabs().getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(other.root);
  await openFile(other.root, 'second.txt');
  const tab = await workspace().findByRole('tab', { name: /^B Log/ });
  fireEvent.mouseDown(tab);
  expect(tab.getAttribute('aria-selected')).toBe('true');
  expect(activePanel().querySelector('[id^="log-tab"]')).not.toBeNull();
  fireEvent.mouseDown(workspace().getByRole('tab', { name: /second\.txt/ }));
  expect(activePanel().querySelector('.cm-editor')).not.toBeNull();
  const aRow = pickRepo('project');
  expect(aRow.textContent).toContain('Open');
  await act(async () => {
    fireEvent.click(aRow);
  });
  expect(workspace().getByRole('tab', { name: /first\.txt/, selected: true })).toBeTruthy();
  expect(workspace().queryByRole('tab', { name: /second\.txt/ })).toBeNull();
  expect(pickRepo('project').textContent).toContain('Current');
  fireEvent.keyDown(screen.getByRole('combobox'), { key: 'Escape' });
  const toB = pickRepo('other');
  await act(async () => {
    fireEvent.click(toB);
  });
  expect(workspace().getByRole('tab', { name: /second\.txt/, selected: true })).toBeTruthy();
  expect(rpcTransport.callsOf('appSetActiveRepo').map((c) => c.params)).toEqual([
    { root: other.root },
    { root: repo.root },
    { root: other.root },
  ]);
  expect(rpcTransport.callsOf('appOpenRepo')).toHaveLength(0);
  zeroWrites();
});

it('A26: the actual Palette Settings action opens one focused settings dialog without saving preferences', async () => {
  await openWorkspace();
  await chooseAction('Open Settings…');
  const settings = (await screen.findAllByRole('dialog')).filter((dialog) =>
    within(dialog).queryByRole('textbox', { name: 'Git executable path' }),
  );
  expect(settings).toHaveLength(1);
  await waitFor(() => expect(settings[0].contains(document.activeElement)).toBe(true));
  expect(screen.queryByRole('dialog', { name: 'Command Palette' })).toBeNull();
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  expect(screen.queryByRole('textbox', { name: 'Git executable path' })).toBeNull();
  zeroWrites();
});

it('A62–A69: each sidebar control and Palette companion uses the active repository and keeps console separate', async () => {
  await openWorkspace();
  fireEvent.click(repoTabs().getByRole('tab', { name: /other/ }));
  const rail = () => within(document.querySelector<HTMLElement>('.side-stripe')!);
  const sidebar = () => document.querySelector<HTMLElement>('.shell-sidebar')!;
  const head = () => within(sidebar().querySelector<HTMLElement>('.side-head')!);
  const draft = () => within(sidebar()).getByRole('textbox', { name: 'Commit Message' });
  const assertWorktrees = async () => {
    expect(head().getByRole('button', { name: 'Worktrees' }).getAttribute('aria-pressed')).toBe('true');
    expect(await within(sidebar()).findByText(other.root + '/linked')).toBeTruthy();
    expect(within(sidebar()).queryByText(repo.root + '/linked')).toBeNull();
  };
  fireEvent.click(rail().getByRole('button', { name: 'Commit' }));
  expect(await within(sidebar()).findByRole('textbox', { name: 'Commit Message' })).toHaveProperty('value', 'B draft');
  fireEvent.click(head().getByRole('button', { name: 'Worktrees' }));
  await assertWorktrees();
  fireEvent.click(head().getByRole('button', { name: 'Commit' }));
  expect(head().getByRole('button', { name: 'Commit' }).getAttribute('aria-pressed')).toBe('true');
  expect(draft()).toHaveProperty('value', 'B draft');
  fireEvent.click(head().getByRole('button', { name: 'Hide' }));
  expect(sidebar()).toBeNull();
  fireEvent.click(rail().getByRole('button', { name: 'Worktrees' }));
  await assertWorktrees();
  await chooseAction('Toggle Commit Sidebar');
  expect(sidebar()).toBeNull();
  await chooseAction('Toggle Commit Sidebar');
  await assertWorktrees();
  fireEvent.click(head().getByRole('button', { name: 'Hide' }));
  await chooseAction('Open Worktrees');
  await assertWorktrees();
  expect(rpcTransport.callsOf('opsWorktrees').at(-1)?.params).toEqual({ root: other.root, op: 'list' });
  expect(repoTabs().getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(other.root);
  expect(document.querySelector('.git-console')).toBeNull();
  await chooseAction('Toggle Git Console');
  expect(document.querySelector('.git-console')).not.toBeNull();
  await chooseAction('Toggle Git Console');
  expect(document.querySelector('.git-console')).toBeNull();
  await assertWorktrees();
  zeroWrites();
});

it('A70/A71/A72: palette opens the exact file and an extra log; Close leaves the permanent main unlike the native menu route', async () => {
  await openWorkspace();
  fireEvent.click(repoTabs().getByRole('tab', { name: /other/ }));
  await openFile(other.root, 'second.txt');
  await chooseAction('Open New Git Log Tab');
  const calls = rpcTransport.callsOf('logOpenTab');
  expect(calls.map((c) => c.params?.repoRoots)).toEqual([[repo.root], [other.root], [other.root]]);
  const extra = workspace().getByRole('tab', { name: /B Log 3/, selected: true });
  expect(within(extra).getByRole('button', { name: 'Close B Log 3' })).toBeTruthy();
  expect(within(workspace().getByRole('tab', { name: /B Log 2/ })).queryByRole('button')).toBeNull();
  await chooseAction('Close Current Tab');
  expect(workspace().queryByRole('tab', { name: /B Log 3/ })).toBeNull();
  expect(rpcTransport.callsOf('logCloseTab').map((c) => c.params)).toEqual([{ tabId: 'fixture-log-3' }]);
  fireEvent.mouseDown(workspace().getByRole('tab', { name: /B Log 2/ }));
  await chooseAction('Close Current Tab');
  expect(workspace().getByRole('tab', { name: /B Log 2/, selected: true })).toBeTruthy();
  expect(rpcTransport.callsOf('appCloseRepo')).toHaveLength(0);
  rpcTransport.reply('appCloseRepo', () => rpcTransport.emitEvent('appReposEvent', { repos: [repo] }));
  await act(async () => {
    rpcTransport.emitEvent('appMenuEvent', { name: 'menu:closeTab' });
  });
  expect(rpcTransport.callsOf('appCloseRepo').map((c) => c.params)).toEqual([{ root: other.root }]);
  expect(repoTabs().getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(repo.root);
  zeroWrites();
});
