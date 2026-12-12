import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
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
  root: '/fixture/project', name: 'project', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: false,
};
const recent: RecentRepo = { root: repo.root, name: repo.name, lastOpenedAt: 100 };
const other: RepoSummary = { ...repo, root: '/fixture/other', name: 'other' };
const otherRecent: RecentRepo = { ...recent, root: other.root, name: other.name };
const state = (recentRepos: RecentRepo[] = [], repos: RepoSummary[] = []) => ({
  repos, recentRepos, activeRepo: repos[0] ?? null, theme: { themeClass: 'ij-light', dark: false }, settings: {},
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

  await act(() => { render(<App />); });
  expect(screen.getByText('No recent repositories')).toBeTruthy();
  await act(() => {
    fireEvent.click(screen.getAllByRole('button', { name: 'Open Repository…' }).find(button => button.closest('.welcome'))!);
  });
  expect(screen.getByRole('tab', { name: /project/ }).getAttribute('aria-selected')).toBe('true');
  await act(() => { fireEvent.click(screen.getByRole('button', { name: 'Close project' })); });
  expect(await screen.findByText('/fixture/project')).toBeTruthy();

  // A read started for the earlier open must not overwrite the newer list on Welcome.
  await act(() => opening.resolve(state([], [repo])));
  await act(() => { fireEvent.click(screen.getByText('/fixture/project').closest('button')!); });
  expect(rpcTransport.paramsOf('appOpenRepo')).toEqual({ path: '/fixture/project' });
});

it('does not apply the active repo from a recents snapshot', async () => {
  rpcTransport.replies({
    appGetState: state([], [repo, other]),
    appGetConsoleHistory: [],
    appSetActiveRepo: other,
  });

  await act(() => { render(<App />); });
  const refresh = deferred<ReturnType<typeof state>>();
  rpcTransport.reply('appGetState', () => refresh.promise);
  await act(() => { rpcTransport.emitEvent('appReposEvent', { repos: [repo, other] }); });
  await act(() => { fireEvent.click(screen.getByRole('tab', { name: /other/ })); });
  await act(() => { refresh.resolve(state([recent], [repo, other])); });
  expect(screen.getByRole('tab', { name: /other/ }).getAttribute('aria-selected')).toBe('true');
});

it('finishes a clean close once and accepts a new request if destruction fails', async () => {
  rpcTransport.replies({ appGetState: state(), appGetConsoleHistory: [] });
  const pending = deferred<void>();
  mainWindow.destroy.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(undefined);
  await act(() => { render(<App />); });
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
    repoReadFile: { root, path, kind: 'text', content: 'file\n', size: 5, mtimeMs: 111, mime: 'text/plain', readonly: false },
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
  await act(() => { render(<App />); });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  await openFile(repo.root, 'first.txt');
  fireEvent.click(roots.getByRole('tab', { name: /other/ }));
  await openFile(other.root, 'second.txt');

  const close = palette('Close Current Repository').getByRole('option', { name: /Close Current Repository/ });
  expect(close.textContent).toContain(other.root);
  await act(async () => { fireEvent.click(close); });
  expect(rpcTransport.callsOf('appCloseRepo').map(c => c.params)).toEqual([{ root: other.root }]);
  expect(roots.getAllByRole('tab')).toHaveLength(1);
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(screen.getByRole('tab', { name: /first\.txt/, selected: true })).toBeTruthy();
  expect(screen.queryByRole('tab', { name: /second\.txt/ })).toBeNull();

  const reopen = palette('#other').getByRole('option', { name: /\/fixture\/other/ });
  fireEvent.click(reopen);
  expect(rpcTransport.callsOf('appOpenRepo').map(c => c.params)).toEqual([{ path: other.root }]);
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(await roots.findByRole('tab', { name: /other/, selected: true })).toBeTruthy();
  expect(screen.queryByRole('tab', { name: /second\.txt/ })).toBeNull();
  const switchBack = palette('#project').getByRole('option', { name: /\/fixture\/project/ });
  fireEvent.click(switchBack);
  expect(rpcTransport.callsOf('appSetActiveRepo').map(c => c.params)).toEqual([{ root: other.root }, { root: repo.root }]);
  expect(rpcTransport.callsOf('appOpenRepo')).toHaveLength(1);
  expect(screen.getByRole('tab', { name: /first\.txt/, selected: true })).toBeTruthy();
});

it('reports an unavailable palette recent without replacing or duplicating either open repository', async () => {
  const stale = { ...recent, name: 'missing', root: '/fixture/missing' };
  rpcTransport.replies({
    appGetState: { ...state([stale, recent, otherRecent], [repo, other]), activeRepo: other },
    appGetConsoleHistory: [],
    appOpenRepo: () => { throw new Error('not a git repository: /fixture/missing'); },
  });
  await act(() => { render(<App />); });
  const missing = palette('#missing').getByRole('option', { name: /\/fixture\/missing/ });
  fireEvent.click(missing);
  expect(await screen.findByText('not a git repository: /fixture/missing')).toBeTruthy();
  expect(rpcTransport.callsOf('appOpenRepo').map(c => c.params)).toEqual([{ path: stale.root }]);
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
  await act(() => { render(<App />); });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const warning = 'Repository refresh failed. Displayed status may be out of date.';
  const refresh = () => fireEvent.click(within(screen.getByRole('alert')).getByRole('button', { name: 'Refresh' }));

  expect((await screen.findByRole('alert')).textContent).toContain(warning);
  refresh();
  expect(rpcTransport.callsOf('appRefreshRepo').map(c => c.args)).toEqual([[repo.root]]);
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
  await act(async () => { refresh(); });
  expect(screen.getByRole('alert').textContent).toContain(warning);
  await act(async () => { rpcTransport.emitEvent('appReposEvent', { repos: [other, repo] }); });
  expect(screen.queryByRole('alert')).toBeNull();
  expect(roots.getByRole('tab', { name: /project/, selected: true })).toBeTruthy();
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(rpcTransport.callsOf('appRefreshRepo').map(c => c.args)).toEqual([[repo.root], [repo.root]]);
  expect(rpcTransport.callsOf('appSetActiveRepo').map(c => c.params)).toEqual([{ root: other.root }, { root: repo.root }]);
});
