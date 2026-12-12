import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { RecentRepo, RepoSummary } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
const mainWindow = vi.hoisted(() => ({
  onCloseRequested: vi.fn(async (_listener: (event: { preventDefault(): void }) => void) => () => {}),
  destroy: vi.fn<() => Promise<void>>(),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => mainWindow }));

const repo: RepoSummary = {
  root: '/fixture/project', name: 'project', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: false,
};
const recent: RecentRepo = { root: repo.root, name: repo.name, lastOpenedAt: 100 };
const state = (recentRepos: RecentRepo[] = [], repos: RepoSummary[] = []) => ({
  repos, recentRepos, activeRepo: repos[0] ?? null, theme: { themeClass: 'ij-light', dark: false }, settings: {},
});

afterEach(() => {
  cleanup();
  rpcTransport.reset();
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
  const other = { ...repo, name: 'other', root: '/fixture/other' };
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
