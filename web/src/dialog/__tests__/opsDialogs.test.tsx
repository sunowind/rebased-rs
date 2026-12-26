// Git operation dialogs (web/src/dialog/dialogs/ops): Tag (empty / duplicate name guards, force,
// commit and message), New Branch (name validation, overwrite, checkout) and Interactive Rebase (the
// todo table: pick / edit / reword / squash / fixup / drop, reordering, the squash message, and the
// "cannot drop every commit" guard). Every dialog is rendered through the registry, as <DialogView>
// does.

import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { commands } from '../../lib/rpc';
import { DialogView } from '../frame';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import type { DialogProps } from '../registry';
import { getDialog } from '../registry';
import type { InteractiveRebaseProps } from '../dialogs/ops/interactiveRebase';
import type { NewBranchProps } from '../dialogs/ops/simple';
import '../dialogs/ops/simple';
import '../dialogs/ops/remotes';
import '../dialogs/ops/interactiveRebase';
import '../dialogs/ops/mergeRebase';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

function open<P>(kind: string, props: P, submit = vi.fn(async (_value: unknown) => undefined as string | undefined)) {
  const Dialog = getDialog(kind) as FunctionComponent<DialogProps<P>>;
  if (!Dialog) throw new Error(`dialog "${kind}" is not registered`);
  const cancel = vi.fn();
  render(<Dialog props={props} submit={submit} cancel={cancel} dialogId="d1" />);
  return { submit, cancel };
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.replies({ dialogRebaseCommitChanges: [], dialogRebaseShowDiff: undefined });
});

afterEach(() => {
  closePopup();
  cleanup();
});

it.each(['Cancel', 'Enter', 'Delete'])(
  'C08.19: unmerged confirmation shows the exact repository and tip; %s is explicit',
  async (answer) => {
    const { submit, cancel } = open('ops.notFullyMerged', {
      branch: 'topic',
      base: 'main',
      root: '/b/project',
      commits: [{ hash: hash(2), subject: 'unmerged work', author: 'Fixture', date: 17 }],
    });
    expect(screen.getByText('/b/project')).toBeTruthy();
    expect(screen.getByText(hash(2))).toBeTruthy();
    expect(screen.getByText('unmerged work')).toBeTruthy();
    if (answer === 'Enter') fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    else fireEvent.click(button(answer));
    if (answer === 'Delete') expect(submit).toHaveBeenCalledExactlyOnceWith({ button: 'delete' });
    else {
      expect(submit).not.toHaveBeenCalled();
      expect(cancel).toHaveBeenCalledTimes(1);
    }
  },
);

describe('ops.remotes', () => {
  const repos = [
    { root: '/a/project', name: 'project' },
    { root: '/b/project', name: 'project' },
  ];
  const remotes = [
    { root: repos[0].root, repo: 'project', name: 'origin', url: '/a.git' },
    { root: repos[1].root, repo: 'project', name: 'backup', url: '/backup.git' },
    { root: repos[1].root, repo: 'project', name: 'origin', url: '/b.git' },
  ];
  const props = { repos, remotes, initialRoot: repos[1].root };
  const fields = () => screen.getAllByRole('textbox') as HTMLInputElement[];
  const selected = () => document.querySelector('.remote-table tr.selected .ui-mono')?.textContent;

  it('selects a row in the requested repository, then edits the exact clicked row', () => {
    open('ops.remotes', props);
    expect(selected()).toBe('/backup.git');
    fireEvent.mouseDown(screen.getByText('/b.git'));
    expect(selected()).toBe('/b.git');
    fireEvent.click(button('Edit'));
    expect(fields().map((f) => f.value)).toEqual(['origin', '/b.git']);
    expect(screen.getByText('Fetch URL:')).toBeTruthy();
    expect(screen.getByText('/b/project')).toBeTruthy();
    expect(rpcTransport.calls).toEqual([]);
  });

  it('opens the chosen origin in edit mode; Cancel discards the draft and keeps its row selected', () => {
    const { submit, cancel } = open('ops.remotes', { ...props, initialRemote: 'origin', edit: true });
    expect(fields().map((f) => f.value)).toEqual(['origin', '/b.git']);
    fireEvent.input(fields()[1], { target: { value: '/draft.git' } });
    fireEvent.click(button('Cancel'));
    expect(selected()).toBe('/b.git');
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(rpcTransport.calls).toEqual([]);
    expect(submit).not.toHaveBeenCalled();
    expect(cancel).not.toHaveBeenCalled();
  });

  it.each([false, true])('opens Add on the requested repository even if it has no remotes: %s', (empty) => {
    open('ops.remotes', { ...props, remotes: empty ? remotes.slice(0, 1) : remotes });
    if (empty) {
      expect(selected()).toBeUndefined();
      expect(button('Edit').disabled).toBe(true);
      expect(button('Remove').disabled).toBe(true);
    }
    fireEvent.click(button('Add'));
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('/b/project');
    expect(fields().map((f) => f.value)).toEqual([empty ? 'origin' : '', '']);
    fireEvent.click(button('Cancel'));
    expect(selected()).toBe(empty ? undefined : '/backup.git');
    expect(rpcTransport.calls).toEqual([]);
  });

  it('validates Add in the selected repository and only submits the local path after switching', async () => {
    open('ops.remotes', props);
    fireEvent.click(button('Add'));
    const [name, url] = fields();
    const local = '/tmp/local remote.git';
    const invalid = (next: string, path: string, message: string) => {
      fireEvent.input(name, { target: { value: next } });
      fireEvent.input(url, { target: { value: path } });
      fireEvent.click(button('OK'));
      expect(screen.getByText(message)).toBeTruthy();
      expect(rpcTransport.calls).toEqual([]);
    };
    invalid('  ', local, 'Remote name cannot be empty');
    invalid('bad:ref', local, 'Remote name contains illegal characters');
    invalid('backup', '  ', 'Remote URL cannot be empty');
    invalid('backup', local, "Remote name 'backup' is already used");
    // Only B has a backup; changing to A should clear the stale duplicate error.
    fireEvent.change(screen.getByRole('combobox'), { target: { value: '/a/project' } });
    expect(screen.queryByText("Remote name 'backup' is already used")).toBeNull();
    rpcTransport.reply('dialogMethod', [...remotes, { ...remotes[0], name: 'backup', url: local }]);
    fireEvent.click(button('OK'));
    await waitFor(() => expect(selected()).toBe(local));
    expect(rpcTransport.calls.map((c) => c.args)).toEqual([
      [
        'd1',
        'addRemote',
        {
          root: '/a/project',
          oldName: null,
          name: 'backup',
          url: local,
        },
      ],
    ]);
  });

  it('shows the first fetch URL but refuses all edit paths for multiple configured URLs', () => {
    open('ops.remotes', {
      ...props,
      remotes: [...remotes.slice(0, 2), { ...remotes[2], multipleUrls: true }],
      initialRemote: 'origin',
      edit: true,
    });
    expect(selected()).toBe('/b.git');
    expect(screen.getByText(/multiple fetch URLs/)).toBeTruthy();
    expect(button('Edit').disabled).toBe(true);
    fireEvent.dblClick(screen.getByText('/b.git'));
    expect(screen.queryByRole('textbox')).toBeNull();
    fireEvent.mouseDown(screen.getByText('/a.git'));
    expect(button('Edit').disabled).toBe(false);
    expect(screen.queryByText(/multiple fetch URLs/)).toBeNull();
    expect(rpcTransport.calls).toEqual([]);
  });

  it.each([true, false])('keeps the submitted editor exclusive until save settles (success: %s)', async (success) => {
    const pending = deferred<typeof remotes>();
    rpcTransport.reply('dialogMethod', pending.promise);
    const { submit, cancel } = open('ops.remotes', { ...props, initialRemote: 'origin', edit: true });
    fireEvent.input(fields()[1], { target: { value: '/draft.git' } });
    const ok = button('OK');
    fireEvent.click(ok);
    fireEvent.click(ok);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    expect(rpcTransport.calls).toHaveLength(1);
    expect(fields().every((f) => f.disabled)).toBe(true);
    expect(button('Cancel').disabled).toBe(true);
    fireEvent.click(button('Close'));
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(fields()[1].value).toBe('/draft.git');
    await act(async () =>
      success
        ? pending.resolve([...remotes.slice(0, 2), { ...remotes[2], url: '/draft.git' }])
        : pending.reject(new Error('save refused')),
    );
    if (success) {
      expect(selected()).toBe('/draft.git');
    } else {
      expect(screen.getByText('save refused')).toBeTruthy();
      expect(fields()[1].value).toBe('/draft.git');
      expect(fields()[1].disabled).toBe(false);
      fireEvent.click(button('Cancel'));
      expect(selected()).toBe('/b.git');
    }
    expect(submit).not.toHaveBeenCalled();
    expect(cancel).not.toHaveBeenCalled();
  });

  it.each([true, false])(
    'C11.06 prevents row changes or dismissal until remove settles (success: %s)',
    async (success) => {
      const pending = deferred<typeof remotes>();
      rpcTransport.reply('dialogMethod', pending.promise);
      const { submit, cancel } = open('ops.remotes', { ...props, initialRemote: 'origin' });
      fireEvent.mouseDown(screen.getByText('/a.git'));
      fireEvent.mouseDown(screen.getByText('/b.git'));
      fireEvent.click(button('Remove'));
      for (const name of ['Add', 'Edit', 'Remove', 'OK']) expect(button(name).disabled).toBe(true);
      fireEvent.mouseDown(screen.getByText('/a.git'));
      fireEvent.dblClick(screen.getByText('/a.git'));
      fireEvent.click(button('Close'));
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
      expect(selected()).toBe('/b.git');
      expect(rpcTransport.calls.map((c) => c.args)).toEqual([
        ['d1', 'removeRemote', { root: '/b/project', name: 'origin' }],
      ]);
      await act(async () =>
        success ? pending.resolve(remotes.slice(0, 2)) : pending.reject(new Error('remove refused')),
      );
      if (!success) expect(screen.getByText('remove refused')).toBeTruthy();
      expect(selected()).toBe(success ? '/backup.git' : '/b.git');
      expect(screen.getByText('/a.git')).toBeTruthy();
      if (success) expect(screen.queryByText('/b.git')).toBeNull();
      expect(button('Edit').disabled).toBe(false);
      expect(submit).not.toHaveBeenCalled();
      expect(cancel).not.toHaveBeenCalled();
    },
  );

  it('C11.10 retains the edited remote across reordering and closes with OK without replaying the edit', async () => {
    const { submit } = open('ops.remotes', { ...props, initialRemote: 'origin' });
    expect(selected()).toBe('/b.git');
    fireEvent.click(button('Edit'));
    fireEvent.input(fields()[0], { target: { value: 'alpha' } });
    fireEvent.input(fields()[1], { target: { value: '/replacement.git' } });
    rpcTransport.reply('dialogMethod', [
      remotes[0],
      { ...remotes[2], name: 'alpha', url: '/replacement.git' },
      remotes[1],
    ]);
    fireEvent.click(button('OK'));
    await waitFor(() => expect(selected()).toBe('/replacement.git'));
    expect(screen.getByText('/a.git')).toBeTruthy();
    expect(screen.getByText('alpha').closest('tr')?.classList.contains('selected')).toBe(true);
    expect(submit).not.toHaveBeenCalled();
    fireEvent.click(button('OK'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({});
    expect(rpcTransport.calls.map((c) => c.args)).toEqual([
      [
        'd1',
        'editRemote',
        {
          root: '/b/project',
          oldName: 'origin',
          name: 'alpha',
          url: '/replacement.git',
        },
      ],
    ]);
  });
});

describe('ops.tag', () => {
  const props = { root: '/repo', repoName: 'rebased', currentBranch: 'main', tags: ['v1.0'] };

  it('cannot create a tag without a name', async () => {
    const { submit } = open('ops.tag', props);
    expect(screen.getByText('rebased')).toBeTruthy();
    expect(screen.getByText('main')).toBeTruthy();
    expect(button('Create Tag').disabled).toBe(true);
    fireEvent.click(button('Create Tag'));
    // Enter through the dialog frame is a no-op too.
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    expect(submit).not.toHaveBeenCalled();
  });

  it('submits the name, target commit and message', async () => {
    const { submit } = open('ops.tag', props);
    const fields = () => document.querySelectorAll<HTMLInputElement>('input.text-field');
    // The name is trimmed; the second field is the commit to tag.
    fireEvent.input(fields()[0], { target: { value: '  v2.0  ' } });
    await waitFor(() => expect(fields()[0].value).toBe('v2.0'));
    expect(button('Create Tag').disabled).toBe(false);
    fireEvent.input(fields()[1], { target: { value: 'HEAD~2' } });
    fireEvent.input(document.querySelector<HTMLTextAreaElement>('textarea.text-area')!, {
      target: { value: 'Release notes' },
    });
    fireEvent.click(button('Create Tag'));

    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ name: 'v2.0', force: false, commit: 'HEAD~2', message: 'Release notes' }),
    );
  });

  it('C10.09: Force consent is limited to the displayed object and commit', async () => {
    const { submit } = open('ops.tag', {
      ...props,
      commit: hash(3),
      tags: ['one', 'two'],
      tagObjects: { one: hash(1), two: hash(2) },
    });
    const [name, commit] = document.querySelectorAll<HTMLInputElement>('input.text-field');
    const force = screen.getByRole('checkbox', { name: 'Force' }) as HTMLInputElement;
    fireEvent.input(name, { target: { value: 'one' } });
    fireEvent.click(force);
    fireEvent.input(name, { target: { value: 'two' } });
    expect(force.checked).toBe(false);
    expect(screen.getByText(hash(2))).toBeTruthy();
    expect(button('Create Tag').disabled).toBe(true);
    fireEvent.click(force);
    fireEvent.input(commit, { target: { value: 'HEAD~1' } });
    expect(force.checked).toBe(false);
    fireEvent.click(button('Create Tag'));
    expect(submit).not.toHaveBeenCalled();
    fireEvent.input(name, { target: { value: 'fresh' } });
    expect(force.disabled).toBe(true);
    fireEvent.click(button('Create Tag'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ name: 'fresh', commit: 'HEAD~1', force: false, message: '' }),
    );
  });

  it('warns about an existing tag and requires Force to overwrite it', async () => {
    const { submit } = open('ops.tag', props);
    // The first text field is the tag name; the second one is the commit.
    fireEvent.input(document.querySelectorAll<HTMLInputElement>('input.text-field')[0], { target: { value: 'v1.0' } });
    expect(screen.getByText('The tag with the same name exists.')).toBeTruthy();
    expect(button('Create Tag').disabled).toBe(true);

    fireEvent.click(screen.getByRole('checkbox', { name: 'Force' }));
    await waitFor(() => expect(button('Create Tag').disabled).toBe(false));
    fireEvent.click(button('Create Tag'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'v1.0', force: true, commit: '', message: '' }));
  });

  it('shows the error the host returned and stays open', async () => {
    const submit = vi.fn(async () => 'tag already exists on the remote');
    open('ops.tag', props, submit);
    fireEvent.input(document.querySelectorAll<HTMLInputElement>('input.text-field')[0], { target: { value: 'v3.0' } });
    fireEvent.click(button('Create Tag'));
    await waitFor(() => expect(screen.getByText('tag already exists on the remote')).toBeTruthy());
    expect(screen.getByRole('dialog')).toBeTruthy();
  });
});

describe('ops.checkoutRevision', () => {
  const props = {
    root: '/selected/beta',
    refs: [
      { value: 'refs/heads/topic', label: 'refs/heads/topic' },
      { value: 'refs/tags/topic', label: 'refs/tags/topic' },
      { value: 'refs/remotes/origin/main', label: 'origin/main' },
    ],
  };
  const input = () => screen.getByPlaceholderText('Reference or hash') as HTMLInputElement;

  it('keeps the exact tag draft separate from a branch and cancels without invoking checkout', () => {
    const { submit, cancel } = open('ops.checkoutRevision', props);
    expect(button('Checkout').disabled).toBe(true);
    fireEvent.input(input(), { target: { value: 'topic' } });
    expect(screen.getByText('refs/heads/topic')).toBeTruthy();
    expect(screen.queryByText('origin/main')).toBeNull();
    fireEvent.click(screen.getByText('refs/tags/topic'));
    expect(input().value).toBe('refs/tags/topic');
    expect(screen.getByText(props.root)).toBeTruthy();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
    expect(rpcTransport.calls).toEqual([]);
  });

  it.each(['refs/heads/topic', 'refs/tags/topic'])(
    'C10.13 submits the explicitly chosen %s in the bound dialog only once',
    async (reference) => {
      const pending = deferred<string | undefined>();
      const submit = vi.fn((_value: unknown) => pending.promise);
      const { cancel } = open('ops.checkoutRevision', props, submit);
      expect(screen.getByText('/selected/beta')).toBeTruthy();
      fireEvent.input(input(), { target: { value: 'topic' } });
      fireEvent.click(screen.getByText(reference));
      fireEvent.click(button('Checkout'));
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
      expect(submit).toHaveBeenCalledExactlyOnceWith({ ref: reference });
      expect(cancel).not.toHaveBeenCalled();
      await act(async () => {
        pending.resolve(undefined);
      });
    },
  );

  it('shows invalid input feedback and clears it when picking a valid branch', async () => {
    const submit = vi.fn(async (_value: unknown) => 'Unknown or ambiguous revision');
    open('ops.checkoutRevision', props, submit);
    fireEvent.input(input(), { target: { value: '   ' } });
    expect(button('Checkout').disabled).toBe(true);
    fireEvent.input(input(), { target: { value: ' missing ' } });
    fireEvent.click(button('Checkout'));
    await waitFor(() => expect(screen.getByText('Unknown or ambiguous revision')).toBeTruthy());
    expect(submit).toHaveBeenCalledWith({ ref: 'missing' });
    expect(input().value).toBe(' missing ');
    fireEvent.input(input(), { target: { value: 'topic' } });
    fireEvent.click(screen.getByText('refs/heads/topic'));
    expect(screen.queryByText('Unknown or ambiguous revision')).toBeNull();
    fireEvent.click(button('Checkout'));
    await waitFor(() => expect(submit).toHaveBeenLastCalledWith({ ref: 'refs/heads/topic' }));
  });
});

describe('ops.update target and refusal', () => {
  it('keeps the exact repository and both refs visible after a refusal, then cancels without retrying', async () => {
    const submit = vi.fn(async () => 'Local changes prevented update');
    const { cancel } = open(
      'ops.update',
      {
        method: 'merge',
        saveChanges: 'stash',
        repos: ['/selected/beta'],
        branch: 'feature/checkout',
        upstream: 'team/release/next',
      },
      submit,
    );
    expect(screen.getByText('/selected/beta')).toBeTruthy();
    expect(screen.getByText('feature/checkout')).toBeTruthy();
    expect(screen.getByText('team/release/next')).toBeTruthy();
    fireEvent.click(button('OK'));
    expect((await screen.findByRole('alert')).textContent).toBe('Local changes prevented update');
    expect(screen.getByText('team/release/next')).toBeTruthy();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).toHaveBeenCalledExactlyOnceWith({ method: 'merge', saveChanges: 'stash' });
  });
});

describe('ops.rebase target summary', () => {
  const root = '/b/project';
  const otherRoot = '/a/project';
  const prefix = 'feature/' + 'customer-billing-integration-'.repeat(5);
  const current = prefix + 'current';
  const otherBranch = prefix + 'elsewhere';
  const upstream = 'refs/remotes/origin/' + prefix + 'upstream';
  const onto = 'refs/heads/' + prefix + 'base';
  const switchTo = 'refs/heads/' + prefix + 'source';
  const props = {
    repos: [
      { root: otherRoot, name: 'project', branch: otherBranch },
      { root, name: 'project', branch: current },
    ],
    root,
    refs: {},
    locals: {},
    initialUpstream: upstream,
  };
  const summary = () => within(screen.getByRole('region', { name: 'Rebase target' }));
  const expectValue = (label: string, expected: string) => {
    expect(summary().getByText(label).nextElementSibling?.textContent).toBe(expected);
  };

  it('shows the complete upstream and updates the disambiguating root and branch without submitting', () => {
    const { submit, cancel } = open('ops.rebase', props);
    expectValue('Repository:', root);
    expectValue('Branch to rebase:', current);
    expectValue('Upstream:', upstream);
    fireEvent.change(screen.getByRole('combobox'), { target: { value: otherRoot } });
    expectValue('Repository:', otherRoot);
    expectValue('Branch to rebase:', otherBranch);
    expectValue('Upstream:', upstream);
    fireEvent.click(button('Cancel'));
    expect(submit).not.toHaveBeenCalled();
    expect(cancel).toHaveBeenCalledOnce();
  });

  it('shows the explicit branch and separates upstream from new base without changing their submitted refs', () => {
    const options = ['onto', 'switch'];
    const { submit } = open('ops.rebase', { ...props, initialOptions: options });
    fireEvent.input(screen.getByPlaceholderText('new base (branch or hash)'), { target: { value: onto } });
    fireEvent.input(screen.getByPlaceholderText('source branch'), { target: { value: switchTo } });
    expectValue('Branch to rebase:', switchTo);
    expectValue('Upstream:', upstream);
    expectValue('New base:', onto);
    fireEvent.click(button('Rebase'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ root, upstream, onto, branch: switchTo, options });
  });

  it('does not present a stale upstream as an operand in root mode', () => {
    const { submit } = open('ops.rebase', { ...props, initialOptions: ['root'] });
    expectValue('Branch to rebase:', current);
    expect(summary().queryByText('Upstream:')).toBeNull();
    expect(summary().queryByText(upstream)).toBeNull();
    fireEvent.click(button('Rebase'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ root, upstream: '', onto: '', branch: '', options: ['root'] });
  });
});

describe('ops.reset from Log', () => {
  it('shows the reviewed commit, branch and repository; changing mode then canceling never submits', () => {
    const commits = [{ hash: hash(3), subject: 'B-target', author: 'Jane Doe', repo: 'beta' }];
    const { submit, cancel } = open('ops.reset', { commits, branch: 'topic', root: '/selected/beta', editable: false });
    expect(screen.getByText('/selected/beta')).toBeTruthy();
    expect(screen.getByText(hash(3).slice(0, 8))).toBeTruthy();
    expect(screen.getByText(hash(3))).toBeTruthy();
    expect(screen.getByText(/B-target/).textContent).toContain('beta');
    expect(screen.getByText('topic')).toBeTruthy();
    expect(screen.queryByRole('textbox')).toBeNull();
    for (const mode of ['Soft', 'Mixed', 'Hard', 'Keep'])
      expect(screen.getByRole('radio', { name: mode })).toBeTruthy();
    fireEvent.click(screen.getByRole('radio', { name: 'Hard' }));
    expect(button('Hard Reset')).toBeTruthy();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
    expect(rpcTransport.calls).toEqual([]);
  });
});

describe('ops.newBranch', () => {
  const props: NewBranchProps = {
    title: 'New Branch',
    okLabel: 'Create',
    mode: 'create',
    initial: 'feature/new',
    locals: ['main', 'feature/login'],
    remotes: ['origin/main'],
    showCheckout: true,
    showOverwrite: true,
    checkout: true,
  };

  const nameInput = () => document.querySelector<HTMLInputElement>('input.text-field')!;

  it.each(['Cancel', 'Rename'])('keeps local Rename scoped to the selected repository on %s', async (action) => {
    const { submit, cancel } = open('ops.newBranch', {
      ...props,
      title: 'Rename Branch',
      root: '/b/project',
      mode: 'rename',
      okLabel: 'Rename',
      checkout: false,
      showCheckout: false,
      showOverwrite: false,
      initial: 'topic',
      renaming: 'topic',
      locals: ['main', 'topic'],
    });
    expect(screen.getByText('/b/project')).toBeTruthy();
    expect(nameInput().value).toBe('topic');
    expect(screen.queryByRole('checkbox')).toBeNull();
    fireEvent.input(nameInput(), { target: { value: 'main' } });
    expect(button('Rename').disabled).toBe(true);
    fireEvent.input(nameInput(), { target: { value: 'renamed' } });
    fireEvent.click(button(action));
    if (action === 'Cancel') {
      expect(cancel).toHaveBeenCalledOnce();
      expect(submit).not.toHaveBeenCalled();
    } else {
      await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'renamed', checkout: false, overwrite: false }));
      expect(cancel).not.toHaveBeenCalled();
    }
  });

  it('discards a valid edited draft at a selected non-HEAD log commit on Cancel', () => {
    const title = "New Branch from '" + hash(3) + "'";
    const { submit, cancel } = open('ops.newBranch', {
      ...props,
      title,
      root: '/selected/beta',
      initial: '',
      showOverwrite: false,
    });
    expect(screen.getByText('/selected/beta')).toBeTruthy();
    expect(screen.getByText(title)).toBeTruthy();
    fireEvent.input(nameInput(), { target: { value: 'from-row' } });
    expect(button('Create').disabled).toBe(false);
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
    expect(rpcTransport.calls).toEqual([]);
  });

  it('submits the prefilled name with Checkout on', async () => {
    const { submit } = open('ops.newBranch', props);
    expect(nameInput().value).toBe('feature/new');
    fireEvent.click(button('Create'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'feature/new', checkout: true, overwrite: false }));
  });

  it('replaces spaces with dashes and refuses an empty name', async () => {
    const { submit } = open('ops.newBranch', { ...props, initial: '' });
    fireEvent.input(nameInput(), { target: { value: 'my new branch' } });
    expect(nameInput().value).toBe('my-new-branch');

    fireEvent.input(nameInput(), { target: { value: '' } });
    expect(screen.getByText('Specify name for the new branch')).toBeTruthy();
    expect(button('Create').disabled).toBe(true);
    fireEvent.click(button('Create'));
    expect(submit).not.toHaveBeenCalled();
  });

  it('validates the branch name (reserved HEAD, invalid characters, remote conflict)', async () => {
    open('ops.newBranch', { ...props, initial: '' });
    fireEvent.input(nameInput(), { target: { value: 'HEAD' } });
    expect(screen.getByText('HEAD is a reserved keyword')).toBeTruthy();

    fireEvent.input(nameInput(), { target: { value: 'bad..name' } });
    expect(screen.getByText('Branch name bad..name is not valid')).toBeTruthy();

    fireEvent.input(nameInput(), { target: { value: 'origin/main' } });
    expect(screen.getByText('Branch name origin/main conflicts with remote branch with the same name')).toBeTruthy();
  });

  it.each(['Create', 'Cancel'])(
    'C10.02–04: changing the destination clears overwrite consent before %s',
    async (action) => {
      const { submit, cancel } = open('ops.newBranch', {
        ...props,
        root: '/other',
        initial: '',
        startHash: hash(3),
        overwriteTips: { main: hash(1), 'feature/login': hash(2) },
      });
      expect(screen.getByText(hash(3))).toBeTruthy();
      const overwrite = () => screen.getByRole('checkbox', { name: 'Overwrite existing branch' }) as HTMLInputElement;
      const edit = (value: string) => fireEvent.input(nameInput(), { target: { value } });
      edit('main');
      fireEvent.click(overwrite());
      expect(overwrite().checked).toBe(true);
      edit('feature/login');
      expect(overwrite().checked).toBe(false);
      expect(screen.getByText(hash(2))).toBeTruthy();
      expect(button('Create').disabled).toBe(true);
      fireEvent.click(overwrite());
      edit('unique');
      expect(overwrite().checked).toBe(false);
      expect(overwrite().disabled).toBe(true);
      fireEvent.click(screen.getByRole('checkbox', { name: 'Checkout branch' }));
      fireEvent.click(button(action));
      if (action === 'Cancel') {
        expect(cancel).toHaveBeenCalledOnce();
        expect(submit).not.toHaveBeenCalled();
      } else {
        await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'unique', checkout: false, overwrite: false }));
        expect(submit).toHaveBeenCalledOnce();
      }
    },
  );

  it('asks to overwrite an existing branch and submits the overwrite flag', async () => {
    const { submit } = open('ops.newBranch', { ...props, initial: 'main' });
    // The warning appears once the name was edited (the prefilled name is not nagged about).
    fireEvent.input(nameInput(), { target: { value: 'main' } });
    expect(screen.getByText('Change the name or overwrite existing branch')).toBeTruthy();
    expect(button('Create').disabled).toBe(true);

    fireEvent.click(screen.getByRole('checkbox', { name: 'Overwrite existing branch' }));
    await waitFor(() => expect(button('Create').disabled).toBe(false));
    fireEvent.click(button('Create'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'main', checkout: true, overwrite: true }));
  });

  it('keeps a rename of the same branch valid and can uncheck Checkout', async () => {
    const { submit } = open('ops.newBranch', { ...props, initial: 'feature/login', renaming: 'feature/login' });
    fireEvent.click(screen.getByRole('checkbox', { name: 'Checkout branch' }));
    expect(button('Create').disabled).toBe(false);
    fireEvent.click(button('Create'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ name: 'feature/login', checkout: false, overwrite: false }),
    );
  });

  it('shows the host refusal inline', async () => {
    open(
      'ops.newBranch',
      props,
      vi.fn(async () => 'refusing to create the branch'),
    );
    fireEvent.click(button('Create'));
    await waitFor(() => expect(screen.getByText('refusing to create the branch')).toBeTruthy());
  });
});

it('C13.22 cancels a Hard Reset to a different commit without touching either repository', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'rebased-reset-cancel-'));
  try {
    const roots = ['a', 'b'].map((side) => join(dir, side, 'project'));
    const git = (cwd: string, ...args: string[]) =>
      execFileSync('git', ['--no-optional-locks', ...args], {
        cwd,
        encoding: 'utf8',
        env: {
          PATH: process.env.PATH,
          SystemRoot: process.env.SystemRoot,
          HOME: dir,
          GIT_CONFIG_NOSYSTEM: '1',
          GIT_AUTHOR_NAME: 'Fixture',
          GIT_COMMITTER_NAME: 'Fixture',
          GIT_AUTHOR_EMAIL: 'fixture@example.invalid',
          GIT_COMMITTER_EMAIL: 'fixture@example.invalid',
        },
      }).trim();
    for (const [n, root] of roots.entries()) {
      mkdirSync(root, { recursive: true });
      git(root, 'init', '-q', '-b', 'main', '--template=');
      for (const stage of ['base', 'tip']) {
        writeFileSync(join(root, 'work.txt'), `${n}:${stage}`);
        git(root, 'add', '--', 'work.txt');
        git(root, 'commit', '-qm', stage);
      }
      git(root, 'config', 'remote.origin.url', join(dir, 'unused.git'));
      git(root, 'config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*');
      git(root, 'update-ref', `refs/remotes/origin/side-${n}`, 'HEAD^');
      git(root, 'branch', '--set-upstream-to', `origin/side-${n}`);
      writeFileSync(join(root, 'work.txt'), `${n}:staged`);
      git(root, 'add', '--', 'work.txt');
      writeFileSync(join(root, 'work.txt'), `${n}:unstaged`);
    }
    const snapshot = () =>
      roots.map((root) => ({
        refs: git(root, 'show-ref', '--head'),
        status: git(root, 'status', '--porcelain=v1'),
        index: readFileSync(join(root, '.git/index')),
        file: readFileSync(join(root, 'work.txt')),
      }));
    const before = snapshot();
    const target = git(roots[1], 'rev-parse', '@{upstream}');
    expect(target).not.toBe(git(roots[1], 'rev-parse', 'HEAD'));
    const onSubmit = vi.fn(async (_value: unknown) => undefined);
    rpcTransport.reply('dialogCancel', undefined);
    render(
      <DialogView
        kind="ops.reset"
        dialogId="reset-b"
        props={{ commits: [], branch: 'main', editable: true }}
        onSubmit={onSubmit}
        onCancel={() => void commands.dialogCancel('reset-b')}
      />,
    );
    const targetBox = screen.getByRole('textbox') as HTMLInputElement;
    fireEvent.input(targetBox, { target: { value: target } });
    fireEvent.click(screen.getByRole('radio', { name: 'Hard' }));
    expect(targetBox.value).toBe(target);
    expect(button('Hard Reset').disabled).toBe(false);
    fireEvent.click(button('Cancel'));
    await waitFor(() => expect(rpcTransport.methods()).toEqual(['dialogCancel']));
    expect(rpcTransport.callsOf('dialogCancel')[0].args).toEqual(['reset-b']);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(snapshot()).toEqual(before);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

describe('ops.interactiveRebase', () => {
  const commits: InteractiveRebaseProps['commits'] = [
    { hash: hash(1), subject: 'first commit', body: 'first commit\n\nbody one', author: 'Jane', date: 1_700_000_000 },
    { hash: hash(2), subject: 'second commit', body: 'second commit', author: 'John', date: 1_700_000_100 },
  ];

  const props: InteractiveRebaseProps = { root: '/repo', commits, base: 'main' };
  const rows = () => [...document.querySelectorAll<HTMLElement>('.irebase-row')];
  const table = () => document.querySelector<HTMLElement>('.irebase-table')!;

  it('lists the commits newest first with every action set to Pick', () => {
    open('ops.interactiveRebase', props);
    expect(rows().map((r) => r.querySelector('.subject')?.textContent)).toEqual(['second commit', 'first commit']);
    expect(rows()[0].classList.contains('pick')).toBe(true);
    // The newest commit is selected, so its details are shown on the right.
    expect(document.querySelector('.details-pane')?.textContent).toContain('John');
    expect(document.querySelector('.details-pane')?.textContent).toContain(hash(2).slice(0, 8));
  });

  it('loads the changes of the selected commit through the dialog RPC', async () => {
    rpcTransport.reply('dialogRebaseCommitChanges', [{ root: '/repo', path: 'src/app.ts', status: 'M' }]);
    open('ops.interactiveRebase', props);
    await waitFor(() => expect(rpcTransport.callsOf('dialogRebaseCommitChanges')).toHaveLength(1));
    expect(rpcTransport.paramsOf('dialogRebaseCommitChanges')).toEqual({ root: '/repo', hashes: [hash(2)] });
    await waitFor(() => expect(screen.getByText('app.ts')).toBeTruthy());
  });

  it('C13.48–49: keeps an edited todo on Continue and submits the visible, not-yet-blurred Reword once in replay order', async () => {
    const saving = deferred<string | undefined>();
    const submit = vi.fn(async (_payload: unknown) => saving.promise);
    const third = { ...commits[1], hash: hash(3), subject: 'third commit', body: 'third commit' };
    const { cancel } = open('ops.interactiveRebase', { ...props, commits: [...commits, third] }, submit);
    fireEvent.keyDown(table(), { key: 'd' });
    fireEvent.mouseDown(rows()[2]);
    fireEvent.keyDown(table(), { key: 'ArrowUp', altKey: true });
    fireEvent.click(button('Cancel'));
    fireEvent.click(button('Continue Rebasing'));
    expect(cancel).not.toHaveBeenCalled();
    expect(submit).not.toHaveBeenCalled();
    expect(rows().map((r) => r.querySelector('.subject')?.textContent)).toEqual([
      'third commit',
      'first commit',
      'second commit',
    ]);
    expect(rows()[0].classList.contains('drop')).toBe(true);
    fireEvent.mouseDown(rows()[1]);
    fireEvent.keyDown(table(), { key: 'r' });
    const input = document.querySelector<HTMLInputElement>('input.reword')!;
    fireEvent.input(input, { target: { value: 'first revised' } });
    const start = button('Start Rebasing');
    fireEvent.click(start);
    const payload = submit.mock.calls[0][0] as { entries: { hash: string; action: string; message?: string }[] };
    expect(payload.entries.map((e) => [e.hash, e.action, e.message])).toEqual([
      [hash(2), 'pick', undefined],
      [hash(1), 'reword', 'first revised\n\nbody one'],
      [hash(3), 'drop', undefined],
    ]);
    expect(button('Cancel').disabled).toBe(true);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByText('Discard changes and cancel rebase?')).toBeNull();
    expect(cancel).not.toHaveBeenCalled();
    expect(submit).toHaveBeenCalledTimes(1);
    await act(async () => saving.resolve('Branch changed'));
    expect(await screen.findByText('Branch changed')).toBeTruthy();
    expect(button('Cancel').disabled).toBe(false);
    fireEvent.click(button('Cancel'));
    fireEvent.click(button('Discard'));
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it('does not silently discard a pending Reword on Cancel', () => {
    const { cancel } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'r' });
    fireEvent.input(document.querySelector<HTMLInputElement>('input.reword')!, { target: { value: 'pending' } });
    fireEvent.click(button('Cancel'));
    expect(cancel).not.toHaveBeenCalled();
    fireEvent.click(button('Continue Rebasing'));
    expect(document.querySelector<HTMLInputElement>('input.reword')!.value).toBe('pending');
  });

  it('marks a commit as Drop with the keyboard and submits the todo list', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'd' });
    await waitFor(() => expect(rows()[0].classList.contains('drop')).toBe(true));

    fireEvent.click(button('Start Rebasing'));
    await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
    const { entries } = submit.mock.calls[0][0] as { entries: { hash: string; action: string }[] };
    // Oldest first: the first commit stays picked, the newest is dropped.
    expect(entries.map((e) => [e.hash, e.action])).toEqual([
      [hash(1), 'pick'],
      [hash(2), 'drop'],
    ]);
  });

  it('refuses to drop every commit', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.mouseDown(rows()[0]);
    fireEvent.mouseDown(rows()[1], { ctrlKey: true });
    fireEvent.keyDown(table(), { key: 'd' });
    await waitFor(() => expect(rows().every((r) => r.classList.contains('drop'))).toBe(true));

    fireEvent.click(button('Start Rebasing'));
    expect(screen.getByText('Cannot drop all commits')).toBeTruthy();
    expect(submit).not.toHaveBeenCalled();
  });

  it('reworks the message of a Reword commit', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'r' });
    const editor = await waitFor(() => document.querySelector<HTMLInputElement>('input.reword')!);
    expect(editor.value).toBe('second commit');

    fireEvent.input(editor, { target: { value: 'second commit (reworked)' } });
    fireEvent.keyDown(editor, { key: 'Enter' });
    await waitFor(() => expect(rows()[0].querySelector('.subject')?.textContent).toBe('second commit (reworked)'));

    fireEvent.click(button('Start Rebasing'));
    await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
    const { entries } = submit.mock.calls[0][0] as { entries: { action: string; message?: string }[] };
    expect(entries[1]).toMatchObject({ action: 'reword', message: 'second commit (reworked)' });
  });

  it('squashes a commit into the previous one and pre-fills the combined message', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 's' });
    const area = await waitFor(() => document.querySelector<HTMLTextAreaElement>('textarea.irebase-reword-area')!);
    expect(area.value).toContain('first commit');
    expect(area.value).toContain('second commit');

    fireEvent.click(button('Start Rebasing'));
    await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
    const { entries } = submit.mock.calls[0][0] as { entries: { hash: string; action: string; message?: string }[] };
    expect(entries[0].action).toBe('pick');
    expect(entries[0].message).toContain('first commit');
    expect(entries[1].action).toBe('squash');
  });

  it('reorders the commits with Alt+Up', async () => {
    open('ops.interactiveRebase', props);
    // Select the older commit (second display row) and move it up (newer).
    fireEvent.mouseDown(rows()[1]);
    fireEvent.keyDown(table(), { key: 'ArrowUp', altKey: true });
    await waitFor(() =>
      expect(rows().map((r) => r.querySelector('.subject')?.textContent)).toEqual(['first commit', 'second commit']),
    );
    // The modified marker offers Reset.
    expect(screen.getByText('Reset')).toBeTruthy();
  });

  it('marks a commit as Stop to Edit with Alt+E and drops the modification on Cancel after confirming', async () => {
    const { cancel } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'e' });
    await waitFor(() => expect(rows()[0].classList.contains('edit')).toBe(true));

    fireEvent.click(button('Cancel'));
    expect(screen.getByText('Discard changes and cancel rebase?')).toBeTruthy();
    fireEvent.click(button('Discard'));
    expect(cancel).toHaveBeenCalled();
  });

  it('C13.46 opens View Git Commands with the edited todo order and does not start the rebase', async () => {
    const { submit, cancel } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'e' });
    fireEvent.keyDown(table(), { key: 'ArrowDown', altKey: true });
    await waitFor(() => expect(rows()[1].classList.contains('edit')).toBe(true));
    await waitFor(() => expect(rpcTransport.callsOf('dialogRebaseCommitChanges')).toHaveLength(1));
    fireEvent.contextMenu(rows()[1]);
    fireEvent.click(await screen.findByRole('menuitem', { name: 'View Git Commands' }));
    const preview = await waitFor(() => {
      const pre = document.querySelector('pre');
      expect(pre).not.toBeNull();
      return pre!;
    });
    expect(preview.textContent?.split(String.fromCharCode(10))).toEqual([
      'edit ' + hash(2).slice(0, 8) + ' second commit',
      'pick ' + hash(1).slice(0, 8) + ' first commit',
    ]);
    expect(rpcTransport.methods()).toEqual(['dialogRebaseCommitChanges']);
    expect(submit).not.toHaveBeenCalled();
    expect(cancel).not.toHaveBeenCalled();
  });

  it('cancels a pristine dialog without asking', () => {
    const { cancel } = open('ops.interactiveRebase', props);
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalled();
    expect(screen.queryByText('Discard changes and cancel rebase?')).toBeNull();
  });
});

describe('ops.smartOperation', () => {
  it("hides Force for merge and rebase while keeping Don't, Smart, and Cancel", async () => {
    for (const [operation, title, dontLabel, smartLabel] of [
      ['merge', 'Git Merge Problem', "Don't Merge", 'Smart Merge'],
      ['rebase', 'Git Rebase Problem', "Don't Rebase", 'Smart Rebase'],
    ] as const) {
      const { submit, cancel } = open('ops.smartOperation', {
        operation,
        files: ['a.txt'],
        untracked: false,
      });
      expect(screen.getByText(title)).toBeTruthy();
      expect(screen.queryByRole('button', { name: /Force/ })).toBeNull();
      fireEvent.click(button(dontLabel));
      await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'dont' }));
      fireEvent.click(button(smartLabel));
      await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'smart' }));
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
      expect(cancel).toHaveBeenCalled();
      cleanup();
    }
  });

  it.each(['dont', 'cancel'])(
    'C10.15/.17: checkout Smart %s never offers a broad Force or submits Smart implicitly',
    async (choice) => {
      const { submit, cancel } = open('ops.smartOperation', {
        operation: 'checkout',
        root: '/selected/beta',
        revision: hash(2),
        files: ['nested/blocked.txt'],
        untracked: false,
      });
      expect(screen.getByText('Git Checkout Problem')).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'Force Checkout' })).toBeNull();
      expect(screen.getByText('/selected/beta')).toBeTruthy();
      expect(screen.getByText(hash(2))).toBeTruthy();
      expect(screen.getByText('blocked.txt')).toBeTruthy();
      expect(screen.getByText('nested')).toBeTruthy();
      expect(
        screen.getByText(/Force checkout is unavailable because it can discard changes outside this list\./),
      ).toBeTruthy();
      if (choice === 'dont') {
        fireEvent.click(button("Don't Checkout"));
        await waitFor(() => expect(submit).toHaveBeenCalledExactlyOnceWith({ button: 'dont' }));
        expect(cancel).not.toHaveBeenCalled();
      } else {
        fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
        expect(cancel).toHaveBeenCalledOnce();
        expect(submit).not.toHaveBeenCalled();
      }
    },
  );
});
