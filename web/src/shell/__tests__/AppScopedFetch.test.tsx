import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const a = '/fixture/a/project';
const b = '/fixture/b/project';
const repos = [a, b].map(root => ({
  root, name: 'project', activeBranch: 'main', headShort: null, ahead: 0, behind: 0, hasTrackedChanges: true,
}));
const pane = (id: string) => document.querySelector<HTMLElement>('#log-tab-' + id + ' .branches-panel')!;
const failure = 'Fetch failed for ' + b + '. Check remote settings and retry.';

async function mount() {
  const pending = deferred<void>();
  rpcTransport.persistedValue('app', 'shell.sidebarVisible', false);
  rpcTransport.replies({
    appGetState: { repos, activeRepo: repos[0], recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [], appSetActiveRepo: deferred().promise, branchesReady: deferred().promise,
    logOpenTab: ({ repoRoots: [root], filters, options }: { repoRoots: string[]; filters: unknown; options: unknown }) => {
      const tabId = root === a ? 'A' : 'B';
      const hash = tabId.toLowerCase().repeat(40);
      const head = { hash, branch: 'main', detached: false, operation: 'none' };
      return {
        root, options, filters, head, mode: 'log', title: tabId, tabId, multi: false,
        repos: [{ root, name: 'project', head, color: 1 }], me: { name: 'Fixture', email: '' },
        refs: [
          { root, type: 'local', name: 'main', fullName: 'refs/heads/main', current: true, hash },
          { root, type: 'local', name: 'topic', fullName: 'refs/heads/topic', hash },
          { root, type: 'remote', name: 'origin/topic', fullName: 'refs/remotes/origin/topic', remote: 'origin', hash },
          { root, type: 'tag', name: 'topic', fullName: 'refs/tags/topic', hash },
        ],
        settings: { columns: { hash: true }, columnWidths: { hash: 90 }, rightWidth: 400, showDetails: false, showBranches: true, branchesShowTags: true },
      };
    },
    logTabCall: { start: 0, rows: [], total: 0, done: true, gen: 1 },
    branchesRunTop: pending.promise, logAction: pending.promise, branchesFetch: pending.promise,
  });
  await act(async () => { render(<App />); });
  await waitFor(() => expect(pane('A')).toBeTruthy());
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(tabs.getByRole('tab', { selected: false }));
  await waitFor(() => expect(rpcTransport.callsOf('logTabCall').some(c => c.scope === 'B' && c.params.method === 'rows')).toBe(true));
  expect(tabs.getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(b);
  expect(pane('B').closest('.tab-view.active')).not.toBeNull();
  return pending;
}

it('C07.17: Branches Fetch addresses this tab and its repository, not the active host fallback, and reports errors', async () => {
  const pending = await mount();
  const ui = within(pane('B'));
  expect(ui.getByText('topic')).toBeTruthy();
  expect(ui.getByText('origin')).toBeTruthy();
  fireEvent.click(ui.getByRole('button', { name: 'Fetch' }));
  expect(rpcTransport.callsOf('logAction').map(c => [c.scope, c.params])).toEqual([
    ['B', { command: 'command', args: { id: 'ideagittool.fetch', args: { root: b } } }],
  ]);
  expect(rpcTransport.callsOf('branchesFetch')).toEqual([]);
  await act(async () => pending.reject(new Error(failure)));
  expect(await screen.findByText(failure)).toBeTruthy();
});

it('C12.02: Fetch in the palette advertises B, cancels without dispatch and never requests a workspace-wide fetch', async () => {
  const pending = await mount();
  const open = () => {
    act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
    const panel = within(screen.getByRole('dialog', { name: 'Command Palette' }));
    const input = panel.getByRole('combobox');
    fireEvent.input(input, { target: { value: 'Fetch' } });
    const item = panel.getByRole('option', { name: /^Git *Fetch/ });
    expect(item.textContent).toContain(b);
    return { item, input };
  };
  fireEvent.keyDown(open().input, { key: 'Escape' });
  expect(rpcTransport.callsOf('branchesRunTop')).toEqual([]);
  expect(rpcTransport.callsOf('branchesFetch')).toEqual([]);
  const { item } = open();
  await act(async () => { fireEvent.click(item); });
  expect(rpcTransport.callsOf('branchesRunTop').map(c => c.params)).toEqual([{ action: 'fetch', root: b }]);
  expect(rpcTransport.callsOf('branchesFetch')).toEqual([]);
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
  await act(async () => pending.reject(new Error(failure)));
  expect(await screen.findByText(failure)).toBeTruthy();
});
