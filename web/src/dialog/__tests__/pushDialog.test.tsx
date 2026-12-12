import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { getDialog, type DialogProps } from '../registry';
import type { PushProps, PushRepo } from '../dialogs/ops/push';
import '../dialogs/ops/push';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();

const commit = (id: string) => ({ hash: id.repeat(40), subject: 'outgoing ' + id, author: 'author ' + id, date: 1 });
const a = '/a/project';
const b = '/b/project';
const repo = (root: string): PushRepo => ({
  root, name: 'project', source: 'main', remote: 'origin', target: 'main',
  remotes: ['origin', 'team'], remoteBranches: { origin: ['main'], team: ['main', 'release'] },
  commits: root === a ? [commit('a')] : [commit('b'), commit('c')],
  isNew: false, hasUpstream: true, checked: true,
});
const change = (root: string, id: string, path: string) => ({ root, hash: commit(id).hash, path, status: 'M' });
const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;
const group = (i: number) => within(document.querySelectorAll<HTMLElement>('.push-row:has(.tree-check)')[i]);
const diff = () => document.querySelector<HTMLButtonElement>('[data-tip="Show Diff"]')!;
const open = () => {
  const Dialog = getDialog('ops.push') as FunctionComponent<DialogProps<PushProps>>;
  const submit = vi.fn(async () => undefined);
  const cancel = vi.fn();
  const props: PushProps = { title: 'Push', tagsMode: 'none', runHooks: true, forceAllowed: true, repos: [repo(a), repo(b)] };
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
  it('disambiguates the roots; only the checked repository can submit its latest reviewed target', async () => {
    const first = deferred<unknown>();
    const latest = deferred<unknown>();
    rpcTransport.reply('dialogMethod', (_params: unknown, call: { args: unknown[] }) =>
      (call.args[2] as { target: string }).target === 'main' ? first.promise : latest.promise);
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
    expect(rpcTransport.callsOf('dialogMethod').map(c => c.args)).toEqual(['main', 'release'].map(target =>
      ['push', 'commits', { root: b, source: 'main', remote: 'team', target }]));
    await act(async () => latest.resolve({ commits: [commit('d')], isNew: false }));
    await act(async () => first.resolve({ commits: [commit('e'), commit('f')], isNew: true }));
    expect(group(1).getByText('release')).toBeTruthy();
    expect(group(1).getByText(b + ':')).toBeTruthy();
    expect(screen.getByText('outgoing d')).toBeTruthy();
    expect(screen.queryByText('outgoing e')).toBeNull();
    fireEvent.click(button('Push'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({
      repos: [{ root: b, source: 'main', remote: 'team', target: 'release', setUpstream: false, isNew: false, count: 1 }],
      force: undefined, tags: 'none', runHooks: true,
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

  it('clears stale changes, ignores older replies, and opens the second file from the selected commit', async () => {
    const first = deferred<unknown>();
    const last = deferred<unknown>();
    const file = change(b, 'c', 'src/second.txt');
    rpcTransport.reply('dialogRebaseCommitChanges', ({ hashes }: { hashes: string[] }) =>
      hashes[0] === commit('a').hash ? [change(a, 'a', 'alpha.txt')] : hashes[0] === commit('b').hash ? first.promise : last.promise);
    open();
    fireEvent.mouseDown(await screen.findByText('alpha.txt'));
    expect(diff().disabled).toBe(false);
    fireEvent.mouseDown(screen.getByText('outgoing b'));
    expect(screen.queryByText('alpha.txt')).toBeNull();
    expect(diff().disabled).toBe(true);
    fireEvent.mouseDown(document.querySelectorAll('.push-left .subject')[2]);
    expect(document.querySelector('.details-pane')?.textContent).toContain('cccccccc');
    expect(rpcTransport.last('dialogRebaseCommitChanges')?.args).toEqual(['push', { root: b, hashes: [commit('c').hash] }]);
    await act(async () => last.resolve([change(b, 'c', 'src/first.txt'), file]));
    await act(async () => first.resolve([change(b, 'b', 'stale.txt')]));
    expect(screen.queryByText('stale.txt')).toBeNull();
    fireEvent.mouseDown(await screen.findByText('second.txt'));
    fireEvent.click(diff());
    expect(rpcTransport.callsOf('dialogRebaseShowDiff').map(c => c.args)).toEqual([['push', { change: file, hash: file.hash }]]);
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
