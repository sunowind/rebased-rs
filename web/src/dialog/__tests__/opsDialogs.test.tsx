// Git operation dialogs (web/src/dialog/dialogs/ops): Tag (empty / duplicate name guards, force,
// commit and message), New Branch (name validation, overwrite, checkout) and Interactive Rebase (the
// todo table: pick / edit / reword / squash / fixup / drop, reordering, the squash message, and the
// "cannot drop every commit" guard). Every dialog is rendered through the registry, as <DialogView>
// does.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import type { DialogProps } from '../registry';
import { getDialog } from '../registry';
import type { InteractiveRebaseProps } from '../dialogs/ops/interactiveRebase';
import type { NewBranchProps } from '../dialogs/ops/simple';
import '../dialogs/ops/simple';
import '../dialogs/ops/interactiveRebase';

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
  cleanup();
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
    fireEvent.input(document.querySelector<HTMLTextAreaElement>('textarea.text-area')!, { target: { value: 'Release notes' } });
    fireEvent.click(button('Create Tag'));

    await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'v2.0', force: false, commit: 'HEAD~2', message: 'Release notes' }));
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
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ name: 'feature/login', checkout: false, overwrite: false }));
  });

  it('shows the host refusal inline', async () => {
    open('ops.newBranch', props, vi.fn(async () => 'refusing to create the branch'));
    fireEvent.click(button('Create'));
    await waitFor(() => expect(screen.getByText('refusing to create the branch')).toBeTruthy());
  });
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
    expect(rows().map(r => r.querySelector('.subject')?.textContent)).toEqual(['second commit', 'first commit']);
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

  it('marks a commit as Drop with the keyboard and submits the todo list', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.keyDown(table(), { key: 'd' });
    await waitFor(() => expect(rows()[0].classList.contains('drop')).toBe(true));

    fireEvent.click(button('Start Rebasing'));
    await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
    const { entries } = submit.mock.calls[0][0] as { entries: { hash: string; action: string }[] };
    // Oldest first: the first commit stays picked, the newest is dropped.
    expect(entries.map(e => [e.hash, e.action])).toEqual([
      [hash(1), 'pick'],
      [hash(2), 'drop'],
    ]);
  });

  it('refuses to drop every commit', async () => {
    const { submit } = open('ops.interactiveRebase', props);
    fireEvent.mouseDown(rows()[0]);
    fireEvent.mouseDown(rows()[1], { ctrlKey: true });
    fireEvent.keyDown(table(), { key: 'd' });
    await waitFor(() => expect(rows().every(r => r.classList.contains('drop'))).toBe(true));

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
    await waitFor(() => expect(rows().map(r => r.querySelector('.subject')?.textContent)).toEqual(['first commit', 'second commit']));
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

  it('cancels a pristine dialog without asking', () => {
    const { cancel } = open('ops.interactiveRebase', props);
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalled();
    expect(screen.queryByText('Discard changes and cancel rebase?')).toBeNull();
  });
});

describe('ops.smartOperation', () => {
  it('hides Force for merge and rebase while keeping Don\'t, Smart, and Cancel', async () => {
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

  it('keeps Force available for checkout', async () => {
    const { submit } = open('ops.smartOperation', {
      operation: 'checkout',
      files: ['a.txt'],
      untracked: false,
    });
    expect(screen.getByText('Git Checkout Problem')).toBeTruthy();
    fireEvent.click(button('Force Checkout'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'force' }));
  });
});
