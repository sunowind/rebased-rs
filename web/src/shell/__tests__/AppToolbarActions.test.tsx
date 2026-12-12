import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { PushProps } from '../../dialog/dialogs/ops/push';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { RepoSummary } from '../../types/bindings';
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

const first: RepoSummary = {
  root: '/fixture/a/project', name: 'project', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: true,
};
const second = { ...first, root: '/fixture/b/project', ahead: 1 };
const hash = 'b'.repeat(40);
const push: PushProps = {
  title: 'Push — project', tagsMode: 'none', runHooks: true, forceAllowed: true,
  repos: [{
    root: second.root, name: second.name, source: 'main', remote: 'team/origin', target: 'integration',
    remotes: ['team/origin'], remoteBranches: { 'team/origin': ['integration'] },
    checked: true, isNew: false, hasUpstream: true,
    commits: [{ hash, subject: 'Only in B', author: 'Fixture', date: 1 }],
  }],
};

it.each([
  { button: 'Update Project', action: 'updateProject', kind: 'ops.update', title: 'Update Project',
    props: { method: 'merge', saveChanges: 'stash', repos: [second.root], canReset: true } },
  { button: 'Push', action: 'push', kind: 'ops.push', title: push.title, props: push },
])('shows which same-named repository toolbar $button targets and cancels without submitting', async ({ button, action, kind, title, props }) => {
  const pending = deferred<void>();
  const dialogId = 'toolbar-' + action;
  rpcTransport.replies({
    appGetState: { repos: [first, second], activeRepo: first, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [],
    appSetActiveRepo: { root: second.root },
    branchesRunTop: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', { dialogId, kind, props });
      return pending.promise;
    },
    dialogRebaseCommitChanges: [],
    dialogCancel: () => pending.resolve(),
  });
  await act(async () => { render(<App />); });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const target = await roots.findByRole('tab', { selected: false });
  expect(target.getAttribute('data-tip')).toBe(second.root);
  fireEvent.click(target);
  const trigger = screen.getByRole('button', { name: button });
  fireEvent.click(trigger);
  expect(rpcTransport.callsOf('branchesRunTop').map(c => c.params)).toEqual([{ action, root: second.root }]);
  const dialog = within(await screen.findByRole('dialog', { name: title }));
  if (kind === 'ops.push') {
    expect(dialog.getByText('main')).toBeTruthy();
    expect(dialog.getByText('team/origin')).toBeTruthy();
    expect(dialog.getByText('integration')).toBeTruthy();
    expect(rpcTransport.last('dialogRebaseCommitChanges')?.args).toEqual([dialogId, { root: second.root, hashes: [hash], pushPreview: { target: 0, selection: 1 } }]);
  } else {
    expect(dialog.getByRole('button', { name: 'Reset to the Remote Branch' })).toBeTruthy();
  }
  expect(dialog.getByText(second.root)).toBeTruthy();
  expect(dialog.queryByText(first.root)).toBeNull();

  await act(async () => { fireEvent.click(dialog.getByRole('button', { name: 'Cancel' })); });
  expect(rpcTransport.callsOf('dialogCancel').map(c => c.args)).toEqual([[dialogId]]);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(trigger).toHaveProperty('disabled', false);
  expect(roots.getAllByRole('tab')).toHaveLength(2);
  expect(roots.getByRole('tab', { selected: true })).toBe(target);
});

it('disables toolbar Fetch without a repository and issues one workspace fetch while busy', async () => {
  const pending = deferred<{ failures: string[] }>();
  rpcTransport.replies({
    appGetState: { repos: [], activeRepo: null, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [],
    appSetActiveRepo: { root: second.root },
    branchesFetch: () => pending.promise,
  });
  await act(() => { render(<App />); });
  const fetch = screen.getByRole('button', { name: 'Fetch' });
  expect(fetch).toHaveProperty('disabled', true);
  fetch.click();
  expect(rpcTransport.callsOf('branchesFetch')).toHaveLength(0);

  act(() => rpcTransport.emitEvent('appReposEvent', { repos: [first, second] }));
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const target = roots.getByRole('tab', { selected: false });
  fireEvent.click(target);
  expect(fetch).toHaveProperty('disabled', false);
  fireEvent.click(fetch);
  expect(fetch).toHaveProperty('disabled', true);
  fetch.click();
  expect(rpcTransport.callsOf('branchesFetch').map(c => c.args)).toEqual([[]]);
  await act(async () => { pending.resolve({ failures: [] }); });
  expect(fetch).toHaveProperty('disabled', false);
  expect(roots.getByRole('tab', { selected: true })).toBe(target);

  act(() => rpcTransport.emitEvent('appReposEvent', { repos: [second] }));
  await act(async () => { fireEvent.click(fetch); });
  act(() => rpcTransport.emitEvent('appReposEvent', { repos: [] }));
  expect(fetch).toHaveProperty('disabled', true);
  fetch.click();
  expect(rpcTransport.callsOf('branchesFetch').map(c => c.args)).toEqual([[], []]);
  expect(rpcTransport.callsOf('branchesRunTop')).toHaveLength(0);
});
