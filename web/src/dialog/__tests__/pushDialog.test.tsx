import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { getDialog, type DialogProps } from '../registry';
import type { PushProps, PushRepo } from '../dialogs/ops/push';
import '../dialogs/ops/push';
import '../dialogs/ops/simple';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();

const commit = (id: string) => ({ hash: id.repeat(40), subject: 'outgoing ' + id, author: 'author ' + id, date: 1 });
const a = '/a/project';
const b = '/b/project';
const repo = (root: string): PushRepo => ({
  root,
  name: 'project',
  source: 'main',
  remote: 'origin',
  target: 'main',
  remotes: ['origin', 'team'],
  remoteBranches: { origin: ['main'], team: ['main', 'release'] },
  commits: root === a ? [commit('a')] : [commit('b'), commit('c')],
  isNew: false,
  hasUpstream: true,
  checked: true,
});
const change = (root: string, id: string, path: string) => ({ root, hash: commit(id).hash, path, status: 'M' });
const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;
const group = (i: number) => within(document.querySelectorAll<HTMLElement>('.push-row:has(.tree-check)')[i]);
const diff = () => document.querySelector<HTMLButtonElement>('[data-tip="Show Diff"]')!;
const open = (error?: string) => {
  const Dialog = getDialog('ops.push') as FunctionComponent<DialogProps<PushProps>>;
  const submit = vi.fn(async () => error);
  const cancel = vi.fn();
  const props: PushProps = {
    title: 'Push',
    tagsMode: 'none',
    runHooks: true,
    forceAllowed: true,
    repos: [repo(a), repo(b)],
  };
  const view = render(<Dialog dialogId="push" props={props} submit={submit} cancel={cancel} />);
  return { submit, cancel, unmount: view.unmount };
};
const chooseTeam = (i = 1) => {
  fireEvent.click(group(i).getByText('origin'));
  fireEvent.click(screen.getByRole('menuitem', { name: 'team' }));
};
const editTarget = (next: string) => {
  fireEvent.click(group(1).getByText('main', { selector: '.editable' }));
  const input = document.querySelector<HTMLInputElement>('.push-target input')!;
  fireEvent.input(input, { target: { value: next } });
  fireEvent.keyDown(input, { key: 'Enter' });
};

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.replies({ dialogRebaseCommitChanges: [], dialogRebaseShowDiff: undefined });
});
afterEach(cleanup);

describe('Push preview owns its repository, destination and files', () => {
  it.each(['latest first', 'original first'])(
    'only the checked root can submit its latest reviewed target: %s',
    async (order) => {
      const first = deferred<unknown>();
      const latest = deferred<unknown>();
      rpcTransport.reply('dialogMethod', (_params: unknown, call: { args: unknown[] }) =>
        (call.args[2] as { target: string }).target === 'main' ? first.promise : latest.promise,
      );
      const { submit } = open();
      fireEvent.click(group(0).getByRole('checkbox'));
      chooseTeam();
      expect(group(1).getByText('team')).toBeTruthy();
      expect(button('Push').disabled).toBe(true);
      expect(button('More options').disabled).toBe(true);
      expect(screen.queryByText('outgoing b')).toBeNull();
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
      expect(submit).not.toHaveBeenCalled();
      editTarget('release');
      expect(rpcTransport.callsOf('dialogMethod').map((c) => c.args)).toEqual(
        ['main', 'release'].map((target, index) => [
          'push',
          'commits',
          { root: b, source: 'main', remote: 'team', target, targetGeneration: index + 1 },
        ]),
      );
      const original = () => first.resolve({ commits: [commit('e'), commit('f')], isNew: true });
      if (order === 'original first') {
        await act(async () => original());
        expect(button('Push').disabled).toBe(true);
        expect(screen.queryByText('outgoing e')).toBeNull();
      }
      await act(async () => latest.resolve({ commits: [commit('d')], isNew: false }));
      if (order === 'latest first') await act(async () => original());
      expect(rpcTransport.last('dialogRebaseCommitChanges')?.params).toMatchObject({
        root: b,
        hashes: [commit('d').hash],
        pushPreview: { target: 2 },
      });
      expect(group(1).getByText('release')).toBeTruthy();
      const scope = within(screen.getByRole('region', { name: 'Push targets' }));
      expect(scope.getByText(b)).toBeTruthy();
      expect(scope.getByText('main → team/release')).toBeTruthy();
      expect(scope.queryByText(a)).toBeNull();
      expect(group(1).getByText(b + ':')).toBeTruthy();
      expect(screen.getByText('outgoing d')).toBeTruthy();
      expect(screen.queryByText('outgoing e')).toBeNull();
      fireEvent.click(button('Push'));
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        repos: [
          { root: b, source: 'main', remote: 'team', target: 'release', setUpstream: false, isNew: false, count: 1 },
        ],
        force: undefined,
        tags: 'none',
        runHooks: true,
      });
    },
  );

  it.each(['none', 'current', 'all', 'Cancel'])(
    'C12.13/.14 Push tags: %s preserves the only checked destination',
    async (mode) => {
      rpcTransport.reply('dialogMethod', { commits: [commit('b')], isNew: false });
      const { submit, cancel } = open();
      fireEvent.click(group(0).getByRole('checkbox'));
      chooseTeam();
      editTarget('release');
      await screen.findByText('outgoing b');
      const tags = screen.getByRole('checkbox', { name: 'Push tags:' }) as HTMLInputElement;
      const choice = screen.getByRole('combobox') as HTMLSelectElement;
      expect(tags.checked).toBe(false);
      expect(choice.disabled).toBe(true);
      fireEvent.click(tags);
      expect(choice.disabled).toBe(false);
      expect(choice.selectedOptions[0].textContent).toBe('All');
      fireEvent.change(choice, { target: { value: 'current' } });
      expect(choice.selectedOptions[0].textContent).toBe('Current Branch');
      if (mode === 'all') fireEvent.change(choice, { target: { value: 'all' } });
      if (mode === 'none') fireEvent.click(tags);
      expect(choice.disabled).toBe(mode === 'none');
      expect(submit).not.toHaveBeenCalled();
      if (mode === 'Cancel') {
        fireEvent.click(button('Cancel'));
        expect(cancel).toHaveBeenCalledOnce();
        expect(submit).not.toHaveBeenCalled();
        return;
      }
      fireEvent.click(button('Push'));
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        repos: [
          { root: b, source: 'main', remote: 'team', target: 'release', setUpstream: false, isNew: false, count: 1 },
        ],
        tags: mode,
        force: undefined,
        runHooks: true,
      });
    },
  );

  it('C12.13/.14 keeps tag mode and the exact checked root on rejection without retrying on Cancel', async () => {
    const { submit, cancel } = open('Tag update refused');
    fireEvent.click(group(0).getByRole('checkbox'));
    fireEvent.click(screen.getByRole('checkbox', { name: 'Push tags:' }));
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'current' } });
    fireEvent.click(button('Push'));
    expect(await screen.findByText('Tag update refused')).toBeTruthy();
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('current');
    expect((screen.getByRole('checkbox', { name: 'Push tags:' }) as HTMLInputElement).checked).toBe(true);
    expect((group(0).getByRole('checkbox') as HTMLInputElement).checked).toBe(false);
    expect((group(1).getByRole('checkbox') as HTMLInputElement).checked).toBe(true);
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).toHaveBeenCalledExactlyOnceWith({
      repos: [
        { root: b, source: 'main', remote: 'origin', target: 'main', setUpstream: false, isNew: false, count: 2 },
      ],
      tags: 'current',
      force: undefined,
      runHooks: true,
    });
  });

  it.each(['Push', 'Force Push'])(
    'C12.16/.17 sends only the checked root and visible destination for %s',
    async (action) => {
      rpcTransport.reply('dialogMethod', { commits: [commit('b')], isNew: false });
      const { submit } = open();
      fireEvent.click(group(0).getByRole('checkbox'));
      chooseTeam();
      editTarget('release');
      await screen.findByText('outgoing b');
      expect(group(1).getByText(b + ':')).toBeTruthy();
      expect(group(1).getByText('team')).toBeTruthy();
      expect(group(1).getByText('release')).toBeTruthy();
      if (action === 'Force Push') {
        fireEvent.click(button('More options'));
        expect(submit).not.toHaveBeenCalled();
        fireEvent.click(screen.getByRole('menuitem', { name: action }));
      } else fireEvent.click(button('Push'));
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        repos: [
          { root: b, source: 'main', remote: 'team', target: 'release', setUpstream: false, isNew: false, count: 1 },
        ],
        force: action === 'Force Push' ? 'lease' : undefined,
        tags: 'none',
        runHooks: true,
      });
    },
  );

  it.each(['Cancel', 'Merge', 'Rebase'])('C12.19/.20 shows the rejected route before explicit %s', async (action) => {
    const Dialog = getDialog('ops.pushRejected')!;
    const submit = vi.fn(async () => undefined);
    const cancel = vi.fn();
    render(
      <Dialog
        dialogId="rejected"
        props={{ root: b, branch: 'main', remote: 'team', target: 'release' }}
        submit={submit}
        cancel={cancel}
      />,
    );
    expect(screen.getByText(b)).toBeTruthy();
    expect(screen.getByText('main → team/release')).toBeTruthy();
    expect(submit).not.toHaveBeenCalled();
    await act(async () => {
      fireEvent.click(button(action));
    });
    if (action === 'Cancel') {
      expect(cancel).toHaveBeenCalledTimes(1);
      expect(submit).not.toHaveBeenCalled();
    } else {
      expect(cancel).not.toHaveBeenCalled();
      expect(submit).toHaveBeenCalledExactlyOnceWith({ button: action.toLowerCase(), remember: false });
    }
  });

  it.each([true, false])('C12.15 scopes the Run Git hooks setting to the checked push: %s', (runHooks) => {
    const { submit } = open();
    fireEvent.click(group(0).getByRole('checkbox'));
    const hooks = screen.getByRole('checkbox', { name: 'Run Git hooks' }) as HTMLInputElement;
    expect(hooks.checked).toBe(true);
    if (!runHooks) fireEvent.click(hooks);
    expect(hooks.checked).toBe(runHooks);
    fireEvent.click(button('Push'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({
      repos: [
        { root: b, source: 'main', remote: 'origin', target: 'main', setUpstream: false, isNew: false, count: 2 },
      ],
      force: undefined,
      tags: 'none',
      runHooks,
    });
  });

  it('does not let another checked root mask a pending or failed preview; switching targets retries', async () => {
    const pending = deferred<unknown>();
    rpcTransport.reply('dialogMethod', pending.promise);
    const { submit } = open();
    chooseTeam();
    expect(button('Push').disabled).toBe(true);
    await act(async () => pending.reject(new Error('preview refused')));
    expect(screen.getByText(/preview refused/)).toBeTruthy();
    expect(button('Push').disabled).toBe(true);
    expect(screen.queryByText('outgoing b')).toBeNull();
    rpcTransport.reply('dialogMethod', { commits: [commit('e')], isNew: false });
    editTarget('release');
    expect(await screen.findByText('outgoing e')).toBeTruthy();
    expect(screen.queryByText(/preview refused/)).toBeNull();
    expect(button('Push').disabled).toBe(false);
    expect(submit).not.toHaveBeenCalled();
  });

  it('moves the preview to an included repo on uncheck and ignores the old file response', async () => {
    const old = deferred<unknown>();
    rpcTransport.reply('dialogRebaseCommitChanges', ({ root }: { root: string }) =>
      root === a ? old.promise : [change(b, 'b', 'beta.txt')],
    );
    const { submit } = open();
    const checkbox = group(0).getByRole('checkbox');
    fireEvent.mouseDown(checkbox);
    fireEvent.click(checkbox);
    expect(await screen.findByText('beta.txt')).toBeTruthy();
    expect(rpcTransport.last('dialogRebaseCommitChanges')?.params).toMatchObject({
      root: b,
      hashes: [commit('b').hash],
    });
    await act(async () => old.resolve([change(a, 'a', 'alpha.txt')]));
    expect(screen.queryByText('alpha.txt')).toBeNull();
    fireEvent.click(button('Push'));
    expect(submit.mock.calls).toHaveLength(1);
    expect(submit).toHaveBeenCalledWith(expect.objectContaining({ repos: [expect.objectContaining({ root: b })] }));
  });

  it('labels an explicitly inspected unchecked repo and clears the preview if the last target is unchecked', async () => {
    rpcTransport.reply('dialogRebaseCommitChanges', ({ root }: { root: string }) =>
      root === a ? [change(a, 'a', 'alpha.txt')] : [change(b, 'b', 'beta.txt')],
    );
    const { submit } = open();
    fireEvent.click(group(0).getByRole('checkbox'));
    await screen.findByText('beta.txt');
    fireEvent.mouseDown(screen.getByText('outgoing a', { selector: '.subject' }));
    expect(await screen.findByText('alpha.txt')).toBeTruthy();
    expect(screen.getByText('Not selected for push')).toBeTruthy();
    fireEvent.click(button('Push'));
    expect(submit).toHaveBeenCalledWith(expect.objectContaining({ repos: [expect.objectContaining({ root: b })] }));

    fireEvent.mouseDown(screen.getByText('outgoing b', { selector: '.subject' }));
    await screen.findByText('beta.txt');
    fireEvent.click(group(1).getByRole('checkbox'));
    expect(screen.queryByText('beta.txt')).toBeNull();
    expect(screen.getByText('No commits selected')).toBeTruthy();
    expect(button('Push').disabled).toBe(true);
    fireEvent.click(group(0).getByRole('checkbox'));
    expect(await screen.findByText('alpha.txt')).toBeTruthy();
    expect(screen.queryByText('Not selected for push')).toBeNull();
  });

  it('clears stale changes, ignores older replies, and opens the second file from the selected commit', async () => {
    const first = deferred<unknown>();
    const last = deferred<unknown>();
    const file = change(b, 'c', 'src/second.txt');
    rpcTransport.reply('dialogRebaseCommitChanges', ({ hashes }: { hashes: string[] }) =>
      hashes[0] === commit('a').hash
        ? [change(a, 'a', 'alpha.txt')]
        : hashes[0] === commit('b').hash
          ? first.promise
          : last.promise,
    );
    open();
    fireEvent.mouseDown(await screen.findByText('alpha.txt'));
    expect(diff().disabled).toBe(false);
    fireEvent.mouseDown(screen.getByText('outgoing b'));
    expect(screen.queryByText('alpha.txt')).toBeNull();
    expect(diff().disabled).toBe(true);
    fireEvent.mouseDown(document.querySelectorAll('.push-left .subject')[2]);
    expect(document.querySelector('.details-pane')?.textContent).toContain('cccccccc');
    const pushPreview = { target: 0, selection: 3 };
    expect(rpcTransport.last('dialogRebaseCommitChanges')?.args).toEqual([
      'push',
      { root: b, hashes: [commit('c').hash], pushPreview },
    ]);
    await act(async () => last.resolve([change(b, 'c', 'src/first.txt'), file]));
    await act(async () => first.resolve([change(b, 'b', 'stale.txt')]));
    expect(screen.queryByText('stale.txt')).toBeNull();
    fireEvent.mouseDown(await screen.findByText('second.txt'));
    fireEvent.click(diff());
    expect(rpcTransport.callsOf('dialogRebaseShowDiff').map((c) => c.args)).toEqual([
      ['push', { change: file, hash: file.hash, pushPreview }],
    ]);
  });

  it('binds the file to its selection generation even when the right SHA and path stay the same', async () => {
    const same = change(b, 'b', 'shared.txt');
    rpcTransport.reply('dialogRebaseCommitChanges', [same]);
    open();
    const commits = document.querySelectorAll('.push-left .subject');
    fireEvent.mouseDown(commits[1]);
    fireEvent.mouseDown(await screen.findByText('shared.txt'));
    fireEvent.click(diff());
    fireEvent.mouseDown(commits[2], { metaKey: true });
    fireEvent.mouseDown(await screen.findByText('shared.txt'));
    fireEvent.click(diff());
    expect(rpcTransport.callsOf('dialogRebaseShowDiff').map((c) => c.args)).toEqual(
      [2, 3].map((selection) => ['push', { change: same, hash: same.hash, pushPreview: { target: 0, selection } }]),
    );
  });

  it('cancels while recomputing without submitting or continuing to load changed files', async () => {
    const late = deferred<unknown>();
    rpcTransport.reply('dialogMethod', late.promise);
    const { cancel, submit, unmount } = open();
    chooseTeam();
    const requests = rpcTransport.calls.length;
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledTimes(1);
    unmount();
    await act(async () => late.resolve({ commits: [commit('f')], isNew: true }));
    expect(rpcTransport.calls).toHaveLength(requests);
    expect(submit).not.toHaveBeenCalled();
  });
});
