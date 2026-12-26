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
  root: '/fixture/a/project',
  name: 'project',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: true,
};
const second = { ...first, root: '/fixture/b/project', ahead: 1 };
const hash = 'b'.repeat(40);
const push: PushProps = {
  title: 'Push — project',
  tagsMode: 'none',
  runHooks: true,
  forceAllowed: true,
  repos: [
    {
      root: second.root,
      name: second.name,
      source: 'main',
      remote: 'team/origin',
      target: 'integration',
      remotes: ['team/origin'],
      remoteBranches: { 'team/origin': ['integration'] },
      checked: true,
      isNew: false,
      hasUpstream: true,
      commits: [{ hash, subject: 'Only in B', author: 'Fixture', date: 1 }],
    },
  ],
};

it('C12.19 returns Cancel to the same Push instance without rechecking the neighboring root', async () => {
  const pending = deferred<{ ok: boolean; error: string }>();
  const row = push.repos[0];
  rpcTransport.replies({
    appGetState: {
      repos: [first, second],
      activeRepo: first,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogRebaseCommitChanges: [],
    dialogCancel: undefined,
    dialogSubmit: pending.promise,
  });
  await act(async () => {
    render(<App />);
  });
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'selected-push',
      kind: 'ops.push',
      props: { ...push, repos: [{ ...row, root: first.root }, row] },
    }),
  );
  const checks = () => [...document.querySelectorAll<HTMLInputElement>('.push-row .tree-check')];
  const original = checks()[0];
  fireEvent.click(original);
  fireEvent.click(within(screen.getByRole('dialog', { name: push.title })).getByRole('button', { name: 'Push' }));
  const call = rpcTransport.last('dialogSubmit')!;
  expect(call.args?.[0]).toBe('selected-push');
  expect(call.params.repos).toEqual([
    expect.objectContaining({ root: second.root, remote: row.remote, target: row.target }),
  ]);
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'rejection',
      kind: 'ops.pushRejected',
      props: { root: second.root, branch: row.source, remote: row.remote, target: row.target },
    }),
  );
  const prompt = within(screen.getByRole('dialog', { name: 'Push Rejected' }));
  expect(prompt.getByText(second.root)).toBeTruthy();
  expect(original.closest('[inert][hidden]')).toBeTruthy();
  fireEvent.click(prompt.getByRole('button', { name: 'Cancel' }));
  expect(rpcTransport.last('dialogCancel')?.args).toEqual(['rejection']);
  await act(async () => pending.resolve({ ok: false, error: 'No recovery requested.' }));
  expect(checks()[0]).toBe(original);
  expect(document.activeElement === original).toBe(true);
  expect(checks().map((check) => check.checked)).toEqual([false, true]);
  expect(await screen.findByText('No recovery requested.')).toBeTruthy();
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(1);
});

it.each([
  {
    button: 'Update Project',
    action: 'updateProject',
    kind: 'ops.update',
    title: 'Update Project',
    props: { method: 'merge', saveChanges: 'stash', repos: [second.root], canReset: true },
  },
  { button: 'Push', action: 'push', kind: 'ops.push', title: push.title, props: push },
])(
  'shows which same-named repository toolbar $button targets and cancels without submitting',
  async ({ button, action, kind, title, props }) => {
    const pending = deferred<void>();
    const dialogId = 'toolbar-' + action;
    rpcTransport.replies({
      appGetState: {
        repos: [first, second],
        activeRepo: first,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      appSetActiveRepo: { root: second.root },
      branchesRunTop: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', { dialogId, kind, props });
        return pending.promise;
      },
      dialogRebaseCommitChanges: [],
      dialogCancel: () => pending.resolve(),
    });
    await act(async () => {
      render(<App />);
    });
    const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
    const target = await roots.findByRole('tab', { selected: false });
    expect(target.getAttribute('data-tip')).toBe(second.root);
    fireEvent.click(target);
    const trigger = screen.getByRole('button', { name: button });
    fireEvent.click(trigger);
    expect(rpcTransport.callsOf('branchesRunTop').map((c) => c.params)).toEqual([{ action, root: second.root }]);
    const dialog = within(await screen.findByRole('dialog', { name: title }));
    if (kind === 'ops.push') {
      expect(dialog.getByText('main')).toBeTruthy();
      expect(dialog.getByText('team/origin')).toBeTruthy();
      expect(dialog.getByText('integration')).toBeTruthy();
      expect(rpcTransport.last('dialogRebaseCommitChanges')?.args).toEqual([
        dialogId,
        { root: second.root, hashes: [hash], pushPreview: { target: 0, selection: 1 } },
      ]);
    } else {
      expect(dialog.getByRole('button', { name: 'Reset to the Remote Branch' })).toBeTruthy();
      expect(dialog.queryByRole('checkbox', { name: "Don't show again" })).toBeNull();
    }
    expect(dialog.getByText(second.root)).toBeTruthy();
    expect(dialog.queryByText(first.root)).toBeNull();

    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    });
    expect(rpcTransport.callsOf('dialogCancel').map((c) => c.args)).toEqual([[dialogId]]);
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(trigger).toHaveProperty('disabled', false);
    expect(roots.getAllByRole('tab')).toHaveLength(2);
    expect(roots.getByRole('tab', { selected: true })).toBe(target);
  },
);

it.each(['Cancel', 'Escape', 'unavailable', 'Reset', 'changed'])(
  'opens Update from the palette for the active clone and handles Reset: %s',
  async (outcome) => {
    const update = deferred<void>();
    const answer = deferred<void>();
    const title = 'Reset to the Remote Branch';
    const lost = 'a'.repeat(40);
    const props = { method: 'merge', saveChanges: 'stash', repos: [second.root], canReset: true };
    const open = (dialogId: string, kind: string, props: unknown) =>
      rpcTransport.emitEvent('appDialogOpenEvent', { dialogId, kind, props });
    const close = (dialogId: string) => rpcTransport.emitEvent('appDialogCloseEvent', { dialogId });
    rpcTransport.replies({
      appGetState: {
        repos: [first, second],
        activeRepo: first,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      appSetActiveRepo: { root: second.root },
      branchesRunTop: () => {
        open('update', 'ops.update', props);
        return update.promise;
      },
      dialogSubmit: async (_params: unknown, call: { scope: string }) => {
        if (call.scope === 'confirm') {
          answer.resolve();
          return;
        }
        if (outcome === 'unavailable') throw new Error('Cannot preview the upstream. Reset cancelled.');
        open('confirm', 'confirm', {
          title,
          message: 'Reset branch main?',
          details: second.root + '\nteam/origin/integration\n' + lost + ' Local B',
          buttons: [
            { id: 'Reset', label: 'Reset', primary: true },
            { id: 'Cancel', label: 'Cancel', primary: false },
          ],
        });
        await answer.promise;
        close('confirm');
        if (outcome === 'changed') throw new Error('Reset target changed. Please preview the branch again.');
        close('update');
        update.resolve();
      },
      dialogCancel: (_params: unknown, call: { scope: string }) => {
        if (call.scope === 'confirm') answer.resolve();
        else update.resolve();
      },
    });
    await act(async () => {
      render(<App />);
    });
    const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
    fireEvent.click(await roots.findByRole('tab', { selected: false }));
    act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
    const palette = within(screen.getByRole('dialog', { name: 'Command Palette' }));
    fireEvent.input(palette.getByRole('combobox'), { target: { value: 'Update Project' } });
    const option = palette.getByRole('option', { name: /Update Project/ });
    expect(option.textContent).toContain(second.root);
    fireEvent.click(option);
    const dialog = within(await screen.findByRole('dialog', { name: 'Update Project' }));
    expect(rpcTransport.callsOf('branchesRunTop').map((c) => c.params)).toEqual([
      { action: 'updateProject', root: second.root },
    ]);
    expect(dialog.getByText(second.root)).toBeTruthy();
    expect(dialog.queryByText(first.root)).toBeNull();
    expect(dialog.getByRole('radio', { name: /Merge incoming/ })).toHaveProperty('checked', true);
    fireEvent.click(dialog.getByRole('radio', { name: /Rebase the current/ }));
    expect(dialog.getByRole('radio', { name: /Rebase the current/ })).toHaveProperty('checked', true);
    fireEvent.click(dialog.getByRole('button', { name: title }));
    const confirmReset = outcome === 'Reset' || outcome === 'changed';
    if (outcome === 'unavailable') {
      expect(await dialog.findByText('Cannot preview the upstream. Reset cancelled.')).toBeTruthy();
      expect(screen.queryByRole('dialog', { name: title })).toBeNull();
      fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    } else {
      const confirm = within(await screen.findByRole('dialog', { name: title }));
      expect(screen.queryByRole('dialog', { name: 'Update Project' })).toBeNull();
      expect(dialog.getByText(second.root).closest('[inert][hidden]')).toBeTruthy();
      expect(confirm.getByText(/Local B/).textContent).toBe(
        second.root + '\nteam/origin/integration\n' + lost + ' Local B',
      );
      await act(async () => {
        const choice = confirm.getByRole('button', { name: confirmReset ? 'Reset' : 'Cancel' });
        if (outcome === 'Escape') fireEvent.keyDown(choice, { key: 'Escape' });
        else if (outcome === 'changed') fireEvent.keyDown(document.body, { key: 'Enter' });
        else fireEvent.click(choice);
      });
      if (outcome === 'changed') {
        expect(await dialog.findByText('Reset target changed. Please preview the branch again.')).toBeTruthy();
        expect(dialog.getByRole('button', { name: title })).toHaveProperty('disabled', false);
        expect(dialog.getByRole('radio', { name: /Rebase the current/ })).toHaveProperty('checked', true);
        fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
      }
    }
    expect(screen.queryByRole('dialog', { name: title })).toBeNull();
    expect(screen.queryByRole('dialog', { name: 'Update Project' })).toBeNull();
    const calls: unknown[] = [['update', { method: 'rebase', saveChanges: 'stash', button: 'reset' }]];
    if (outcome === 'Cancel' || confirmReset)
      calls.push(['confirm', { button: confirmReset ? 'Reset' : 'Cancel', checked: false }]);
    expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual(calls);
    expect(rpcTransport.callsOf('dialogCancel').map((c) => c.scope)).toEqual(
      outcome === 'Cancel' || outcome === 'Reset' ? [] : [outcome === 'Escape' ? 'confirm' : 'update'],
    );
  },
);

it('discards a late Reset refusal when the host closed Update and opened another clone', async () => {
  const pending = deferred<void>();
  rpcTransport.replies({
    appGetState: {
      repos: [first, second],
      activeRepo: first,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogSubmit: pending.promise,
  });
  const open = (dialogId: string, root: string) =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId,
      kind: 'ops.update',
      props: { method: 'merge', saveChanges: 'stash', repos: [root], canReset: true },
    });
  await act(async () => {
    render(<App />);
  });
  act(() => open('old', second.root));
  fireEvent.click(screen.getByRole('button', { name: 'Reset to the Remote Branch' }));
  act(() => {
    rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'old' });
    open('new', first.root);
  });
  await act(async () => {
    pending.reject(new Error('Old Reset refused'));
  });
  const dialog = within(screen.getByRole('dialog', { name: 'Update Project' }));
  expect(dialog.getByText(first.root)).toBeTruthy();
  expect(dialog.queryByText(second.root)).toBeNull();
  expect(dialog.queryByText('Old Reset refused')).toBeNull();
  expect(dialog.getByRole('button', { name: 'Reset to the Remote Branch' })).toHaveProperty('disabled', false);
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.scope)).toEqual(['old']);
  act(() => rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'new' }));
  expect(screen.queryByRole('dialog')).toBeNull();
});

it.each([
  ['Merge', 'apply'],
  ['Merge', 'remove'],
  ['Rebase', 'apply'],
  ['Rebase', 'remove'],
  ['Rebase', 'cancel'],
])('routes palette %s to the selected clone and honors visible options: %s', async (label, action) => {
  const pending = deferred<void>();
  const merge = label === 'Merge';
  const root = second.root;
  const dialogId = 'palette-' + label;
  const refs = [
    { label: 'origin/integration', value: 'refs/remotes/origin/integration' },
    { label: 'feature/B', value: 'refs/heads/feature/B' },
    { label: 'feature/old', value: 'refs/heads/feature/old' },
    { label: 'base/B', value: 'refs/heads/base/B' },
  ];
  const props = {
    root,
    repos: [{ root, name: 'project', branch: 'main' }],
    ...(merge ? { branches: { [root]: refs } } : { refs: { [root]: refs }, locals: { [root]: [] } }),
  };
  rpcTransport.replies({
    appGetState: {
      repos: [first, second],
      activeRepo: first,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: { root },
    branchesRunTop: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', { dialogId, kind: 'ops.' + label.toLowerCase(), props });
      return pending.promise;
    },
    dialogSubmit: () => {
      pending.resolve();
      return { ok: true };
    },
    dialogCancel: () => pending.resolve(),
  });
  await act(async () => {
    render(<App />);
  });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(await roots.findByRole('tab', { selected: false }));
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const palette = within(screen.getByRole('dialog', { name: 'Command Palette' }));
  fireEvent.input(palette.getByRole('combobox'), { target: { value: label } });
  const option = palette.getByRole('option', { name: new RegExp('^Git *' + label + '…') });
  expect(option.textContent).toContain(root);
  fireEvent.click(option);
  const dialog = within(await screen.findByRole('dialog', { name: merge ? 'Merge into main' : 'Rebase' }));
  expect(rpcTransport.callsOf('branchesRunTop').map((c) => c.params)).toEqual([{ action: label.toLowerCase(), root }]);
  const pick = async (placeholder: string, search: string, value: string) => {
    const field = dialog.getByPlaceholderText(placeholder);
    if (action === 'cancel') {
      expect(fireEvent.keyDown(field, { key: 'ArrowDown', isComposing: true })).toBe(true);
      expect(fireEvent.keyDown(field, { key: 'ArrowDown', keyCode: 229 })).toBe(true);
      expect(document.querySelector('.combo-popup')).toBeNull();
      expect(fireEvent.keyDown(field, { key: 'ArrowDown' })).toBe(false);
      expect(await screen.findByText('feature/old', { selector: '.combo-popup .menu-text' })).toBeTruthy();
    }
    if (action === 'remove') {
      fireEvent.input(field, { target: { value: '/old' } });
      expect(await screen.findByText('feature/old', { selector: '.combo-popup .menu-text' })).toBeTruthy();
    }
    fireEvent.input(field, { target: { value: search } });
    const match = await screen.findByText(value, { selector: '.combo-popup .menu-text' });
    expect(screen.queryByText('feature/old', { selector: '.combo-popup .menu-text' })).toBeNull();
    if (action === 'remove') {
      fireEvent.keyDown(field, { key: 'Enter', isComposing: true });
      expect(field).toHaveProperty('value', search);
      fireEvent.keyDown(field, { key: 'Enter' });
    } else fireEvent.click(match);
    expect(field).toHaveProperty('value', refs.find((item) => item.label === value)!.value);
    expect(document.querySelector('.combo-popup')).toBeNull();
  };
  const message = 'Combine B\n\nOnly the selected feature';
  const flag = merge ? '-m' : '--onto';
  if (!merge) {
    expect(dialog.getByText('main')).toBeTruthy();
    expect(dialog.getByPlaceholderText('branch or hash')).toHaveProperty('value', '');
  }
  await pick(
    merge ? 'Specify branch' : 'branch or hash',
    merge ? 're/B' : 'integr',
    merge ? 'feature/B' : 'origin/integration',
  );
  fireEvent.click(dialog.getByText('Modify options'));
  fireEvent.click(await screen.findByText(flag, { selector: '.menu-text' }));
  if (merge) {
    fireEvent.input(dialog.getByPlaceholderText('Commit message'), { target: { value: message } });
  } else {
    expect(dialog.getByPlaceholderText('old base (branch or hash)')).toHaveProperty(
      'value',
      'refs/remotes/origin/integration',
    );
    fireEvent.click(dialog.getByRole('button', { name: label }));
    expect(dialog.getByText('Select a new base')).toBeTruthy();
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
    await pick('new base (branch or hash)', 'ase/B', 'base/B');
  }
  if (action === 'remove') fireEvent.click(dialog.getByRole('button', { name: 'Remove ' + flag }));
  const visibleRoot = dialog.queryByText(root);
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: action === 'cancel' ? 'Cancel' : label }));
  });
  const apply = action === 'apply';
  const payload = merge
    ? { root, branch: 'refs/heads/feature/B', options: apply ? ['commit-msg'] : [], message: apply ? message : '' }
    : {
        root,
        upstream: 'refs/remotes/origin/integration',
        options: apply ? ['onto'] : [],
        onto: apply ? 'refs/heads/base/B' : '',
        branch: '',
      };
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual(
    action === 'cancel' ? [] : [[dialogId, payload]],
  );
  expect(rpcTransport.callsOf('dialogCancel').map((c) => c.scope)).toEqual(action === 'cancel' ? [dialogId] : []);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(visibleRoot).toBeTruthy();
  expect(document.querySelector('.combo-popup')).toBeNull();
});

it.each(['Merge', 'Rebase'])('rejects a typed ambiguous ref then submits qualified %s selections', async (label) => {
  const root = second.root;
  const merge = label === 'Merge';
  const tag = 'refs/tags/topic';
  const head = 'refs/heads/topic';
  const source = 'refs/heads/source';
  const props = {
    root,
    repos: [{ root, name: 'project', branch: 'main' }],
    branches: { [root]: [{ value: head }] },
    refs: { [root]: [{ value: head }, { value: tag }] },
    locals: { [root]: [{ value: source }] },
  };
  const error = 'Unknown or ambiguous revision. Select a full ref.';
  rpcTransport.replies({
    appGetState: {
      repos: [first, second],
      activeRepo: second,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogSubmit: (value: { upstream?: string; branch?: string }) => {
      if ((merge ? value.branch : value.upstream) === 'topic') throw new Error(error);
      return { ok: true };
    },
  });
  await act(async () => {
    render(<App />);
  });
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: 'history', kind: 'ops.' + label.toLowerCase(), props }),
  );
  const dialog = within(screen.getByRole('dialog', { name: merge ? 'Merge into main' : 'Rebase' }));
  const field = dialog.getByPlaceholderText(merge ? 'Specify branch' : 'branch or hash');
  fireEvent.input(field, { target: { value: 'topic' } });
  fireEvent.keyDown(field, { key: 'Escape' });
  fireEvent.click(dialog.getByRole('button', { name: label }));
  expect(await dialog.findByText(error)).toBeTruthy();
  const pick = async (input: HTMLElement, value: string) => {
    fireEvent.keyDown(input, { key: 'ArrowDown' });
    fireEvent.click(await screen.findByText(value, { selector: '.combo-popup .menu-text' }));
    expect(input).toHaveProperty('value', value);
  };
  await pick(field, merge ? head : tag);
  if (!merge) {
    for (const flag of ['--onto', 'Select another branch to rebase']) {
      fireEvent.click(dialog.getByText('Modify options'));
      fireEvent.click(await screen.findByText(flag, { selector: '.menu-text' }));
    }
    await pick(dialog.getByPlaceholderText('new base (branch or hash)'), head);
    await pick(dialog.getByPlaceholderText('source branch'), source);
  }
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: label }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(2);
  expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
    'history',
    merge
      ? { root, branch: head, options: [], message: '' }
      : { root, upstream: tag, onto: head, branch: source, options: ['onto', 'switch'] },
  ]);
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('disables toolbar Fetch without a repository and issues one workspace fetch while busy', async () => {
  const pending = deferred<{ failures: string[] }>();
  rpcTransport.replies({
    appGetState: {
      repos: [],
      activeRepo: null,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: { root: second.root },
    branchesFetch: () => pending.promise,
  });
  await act(() => {
    render(<App />);
  });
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
  expect(rpcTransport.callsOf('branchesFetch').map((c) => c.args)).toEqual([[]]);
  await act(async () => {
    pending.resolve({ failures: [] });
  });
  expect(fetch).toHaveProperty('disabled', false);
  expect(roots.getByRole('tab', { selected: true })).toBe(target);

  act(() => rpcTransport.emitEvent('appReposEvent', { repos: [second] }));
  await act(async () => {
    fireEvent.click(fetch);
  });
  act(() => rpcTransport.emitEvent('appReposEvent', { repos: [] }));
  expect(fetch).toHaveProperty('disabled', true);
  fetch.click();
  expect(rpcTransport.callsOf('branchesFetch').map((c) => c.args)).toEqual([[], []]);
  expect(rpcTransport.callsOf('branchesRunTop')).toHaveLength(0);
});

async function paletteOperation(
  action: 'pull' | 'manageRemotes' | 'updateProject',
  kind: string,
  props: unknown,
  failure?: string,
) {
  const pending = deferred<void>();
  const label = { pull: 'Pull', manageRemotes: 'Manage Remotes', updateProject: 'Update Project' }[action];
  rpcTransport.replies({
    appGetState: {
      repos: [first, second],
      activeRepo: first,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: deferred().promise,
    logOpenTab: deferred().promise,
    branchesRunTop: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: action, kind, props });
      return pending.promise;
    },
    dialogSubmit: () => {
      if (failure) throw new Error(failure);
      pending.resolve();
      return { ok: true };
    },
    dialogCancel: () => pending.resolve(),
  });
  await act(async () => {
    render(<App />);
  });
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(await roots.findByRole('tab', { selected: false }));
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const palette = within(screen.getByRole('dialog', { name: 'Command Palette' }));
  fireEvent.input(palette.getByRole('combobox'), { target: { value: label } });
  const option = palette.getByRole('option', {
    name: action === 'updateProject' ? /Update Project/ : new RegExp('^Git *' + label + '…'),
  });
  expect(option.textContent).toContain(second.root);
  fireEvent.click(option);
  const dialog = await screen.findByRole('dialog', {
    name: action === 'pull' ? 'Pull to main' : action === 'updateProject' ? 'Update Project' : 'Git Remotes',
  });
  expect(rpcTransport.callsOf('branchesRunTop').map((c) => c.params)).toEqual([{ action, root: second.root }]);
  return within(dialog);
}

it.each(['merge', 'rebase', 'refused'])(
  'C13.04/05/08/09: Update Project reviews the checkout and submits %s once',
  async (mode) => {
    const failure =
      mode === 'refused'
        ? 'reject-merge: Local changes were not fully restored (stash ' + hash + '). MERGE_HEAD'
        : undefined;
    const dialog = await paletteOperation(
      'updateProject',
      'ops.update',
      {
        repos: [second.root],
        method: 'merge',
        saveChanges: 'stash',
        branch: 'main',
        upstream: 'refs/remotes/team/release',
      },
      failure,
    );
    expect(dialog.getByText(second.root)).toBeTruthy();
    expect(dialog.queryByText(first.root)).toBeNull();
    expect(dialog.getByText('Current branch:').parentElement?.textContent).toContain('main');
    expect(dialog.getByText('Upstream branch:').parentElement?.textContent).toContain('refs/remotes/team/release');
    const merge = dialog.getByRole('radio', { name: /Merge incoming/ });
    const rebase = dialog.getByRole('radio', { name: /Rebase the current/ });
    expect(merge).toHaveProperty('checked', true);
    fireEvent.click(rebase);
    if (mode !== 'rebase') fireEvent.click(merge);
    expect(rebase).toHaveProperty('checked', mode === 'rebase');
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: 'OK' }));
    });
    expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
      ['updateProject', { method: mode === 'rebase' ? 'rebase' : 'merge', saveChanges: 'stash' }],
    ]);
    if (failure) {
      expect(await dialog.findByText(failure, { selector: '.dialog-error' })).toBeTruthy();
      expect(dialog.getByText(second.root)).toBeTruthy();
      await act(async () => {
        fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
      });
      expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(1);
    }
    expect(screen.queryByRole('dialog')).toBeNull();
  },
);

it('C13.06: Update stays explicit across Palette and Toolbar; no silent preference is offered or submitted', async () => {
  const target = { root: second.root, action: 'updateProject' };
  const props = { repos: [second.root], method: 'merge', saveChanges: 'stash', canReset: true };
  const paletteDialog = await paletteOperation('updateProject', 'ops.update', props);
  expect(paletteDialog.queryByRole('checkbox')).toBeNull();
  expect(paletteDialog.queryByText(/don.t show again/i)).toBeNull();
  fireEvent.click(paletteDialog.getByRole('radio', { name: /Rebase the current/ }));
  await act(async () => {
    fireEvent.click(paletteDialog.getByRole('button', { name: 'OK' }));
  });
  expect(screen.queryByRole('dialog')).toBeNull();
  const submitted = [['updateProject', { method: 'rebase', saveChanges: 'stash' }]];
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual(submitted);

  const again = deferred<void>();
  rpcTransport.replies({
    branchesRunTop: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: 'second-update', kind: 'ops.update', props });
      return again.promise;
    },
    dialogCancel: () => again.resolve(),
  });
  fireEvent.click(screen.getByRole('button', { name: 'Update Project' }));
  const toolbarDialog = within(await screen.findByRole('dialog', { name: 'Update Project' }));
  expect(rpcTransport.callsOf('branchesRunTop').map((c) => c.params)).toEqual([target, target]);
  expect(toolbarDialog.getByText(second.root)).toBeTruthy();
  expect(toolbarDialog.queryByRole('checkbox')).toBeNull();
  expect(toolbarDialog.getByRole('radio', { name: /Merge incoming/ })).toHaveProperty('checked', true);
  await act(async () => {
    fireEvent.click(toolbarDialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogCancel').map((c) => c.args)).toEqual([['second-update']]);
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual(submitted);
  expect(rpcTransport.callsOf('appUpdateSettings')).toHaveLength(0);
});

it('C13.09: retains an actionable recovery error after the Update dialog has closed', async () => {
  const root = second.root;
  const dialog = await paletteOperation('updateProject', 'ops.update', {
    repos: [root],
    method: 'merge',
    saveChanges: 'stash',
    branch: 'main',
    upstream: 'refs/remotes/team/release',
  });
  const message =
    root + '\nUpdate completed, but restoring local changes needs attention. Could not fully restore stash ' + hash;
  rpcTransport.reply('dialogSubmit', () => {
    rpcTransport.emitEvent('appToastEvent', {
      toast: { id: 'restore', level: 'error', title: 'Update Project', message },
    });
    rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'updateProject' });
  });
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'OK' }));
  });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.querySelector('.shell-toast.error .toast-message')?.textContent).toBe(message);
  expect(document.querySelector('.shell-toast.info')).toBeNull();
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(1);
});

it('C12.28: a failed local Pull leaves the selected root, remote, branch and reason visible', async () => {
  const root = second.root;
  const failure = 'fatal: /fixture/b/missing-team.git does not appear to be a git repository';
  const dialog = await paletteOperation(
    'pull',
    'ops.pull',
    {
      root,
      repos: [{ root, name: second.name, branch: 'main' }],
      remotes: { [root]: ['team'] },
      defaultRemote: { [root]: 'team' },
      defaultBranch: { [root]: 'release' },
      remoteBranches: { [root]: { team: ['release'] } },
    },
    failure,
  );
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Pull' }));
  });
  expect(await dialog.findByText(failure, { selector: '.dialog-error' })).toBeTruthy();
  expect(dialog.getByText(root)).toBeTruthy();
  expect(dialog.getByRole('combobox')).toHaveProperty('value', 'team');
  expect(dialog.getByPlaceholderText('Branch')).toHaveProperty('value', 'release');
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
    ['pull', { root, remote: 'team', branch: 'release', options: [] }],
  ]);
});

it('C11.02: Manage Remotes selects and edits the active clone’s origin only', async () => {
  const repos = [first, second];
  const remotes = repos.map(({ name, root }) => ({ root, repo: name, name: 'origin', url: root + '.git' }));
  const root = second.root;
  const url = '/fixture/b/new.git';
  rpcTransport.replies({ dialogMethod: [remotes[0], { ...remotes[1], url }] });
  const dialog = await paletteOperation('manageRemotes', 'ops.remotes', { repos, initialRoot: root, remotes });
  const selected = () => document.querySelector('.remote-table tr.selected')?.textContent;
  expect(selected()).toBe(root + 'origin' + remotes[1].url);
  fireEvent.click(dialog.getByRole('button', { name: 'Edit' }));
  const edit = within(await screen.findByRole('dialog', { name: 'Edit Remote' }));
  expect(edit.getByText(root)).toBeTruthy();
  fireEvent.input(edit.getByDisplayValue(remotes[1].url), { target: { value: url } });
  await act(async () => {
    fireEvent.click(edit.getByRole('button', { name: 'OK' }));
  });
  expect(rpcTransport.callsOf('dialogMethod').map((c) => c.args)).toEqual([
    ['manageRemotes', 'editRemote', { root, oldName: 'origin', name: 'origin', url }],
  ]);
  expect(selected()).toBe(root + 'origin' + url);
  const manager = within(await screen.findByRole('dialog', { name: 'Git Remotes' }));
  expect(manager.getByText(remotes[0].url)).toBeTruthy();
  await act(async () => {
    fireEvent.click(manager.getByRole('button', { name: 'OK' }));
  });
  expect(screen.queryByRole('dialog')).toBeNull();
});

it.each(['Cancel', 'Pull'])(
  'C12.22–25/27: Palette Pull keeps the displayed root, remote, branch and flag on %s',
  async (choice) => {
    const root = second.root;
    const dialog = await paletteOperation('pull', 'ops.pull', {
      root,
      repos: [{ root, name: second.name, branch: 'main' }],
      remotes: { [root]: ['origin', 'team/origin'] },
      defaultRemote: { [root]: 'team/origin' },
      defaultBranch: { [root]: 'review' },
      remoteBranches: {
        [root]: { origin: ['topic/nested', 'origin-only'], 'team/origin': ['review', 'topic/nested', 'team-only'] },
      },
    });
    const remote = dialog.getByRole('combobox');
    expect(remote).toHaveProperty('value', 'team/origin');
    expect(dialog.getByPlaceholderText('Branch')).toHaveProperty('value', 'review');
    fireEvent.change(remote, { target: { value: 'origin' } });
    const branch = dialog.getByPlaceholderText('Branch');
    expect(branch).toHaveProperty('value', '');
    expect(dialog.getByRole('button', { name: 'Pull' })).toHaveProperty('disabled', true);
    fireEvent.keyDown(branch, { key: 'ArrowDown' });
    expect(await screen.findByText('origin-only', { selector: '.combo-popup .menu-text' })).toBeTruthy();
    expect(screen.queryByText('team-only', { selector: '.combo-popup .menu-text' })).toBeNull();
    fireEvent.input(branch, { target: { value: 'topic/' } });
    fireEvent.click(await screen.findByText('topic/nested', { selector: '.combo-popup .menu-text' }));
    expect(branch).toHaveProperty('value', 'topic/nested');
    fireEvent.click(dialog.getByText('Modify options'));
    fireEvent.click(await screen.findByText('--ff-only', { selector: '.menu-text' }));
    fireEvent.click(dialog.getByText('Modify options'));
    const incompatible = await screen.findByText('--rebase', { selector: '.menu-text' });
    expect(incompatible.closest('[role=menuitem]')?.getAttribute('aria-disabled')).toBe('true');
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(dialog.getByText(root).parentElement?.textContent).toBe(root + ' · main');
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: choice }));
    });
    expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual(
      choice === 'Pull' ? [['pull', { root, remote: 'origin', branch: 'topic/nested', options: ['ff-only'] }]] : [],
    );
    expect(rpcTransport.callsOf('dialogCancel').map((c) => c.scope)).toEqual(choice === 'Cancel' ? ['pull'] : []);
    expect(screen.queryByRole('dialog')).toBeNull();
  },
);

it('does not present a missing upstream as another clone of the branch on origin', async () => {
  const root = second.root;
  const dialog = await paletteOperation('pull', 'ops.pull', {
    root,
    repos: [{ root, name: second.name, branch: 'main' }],
    remotes: { [root]: ['origin'] },
    defaultRemote: { [root]: '' },
    defaultBranch: { [root]: 'review' },
    remoteBranches: { [root]: { origin: ['review'] } },
  });
  expect(dialog.getByRole('combobox')).toHaveProperty('value', '');
  expect(dialog.getByRole('button', { name: 'Pull' })).toHaveProperty('disabled', true);
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
});
