// Small always-on dialogs: the generic message dialog (`confirm`) and the commit message editor of
// "Extract Selected Changes to Separate Commit…" (`log.newCommitMessage`), rendered through the
// registry exactly as <DialogView> does.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import type { DialogProps } from '../registry';
import { getDialog } from '../registry';
import '../dialogs/confirm';
import '../dialogs/log/newCommitMessage';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

function open<P>(kind: string, props: P, submit: DialogProps<P>['submit'] = vi.fn(async () => undefined)) {
  const Dialog = getDialog(kind) as FunctionComponent<DialogProps<P>>;
  if (!Dialog) throw new Error(`dialog "${kind}" is not registered`);
  const cancel = vi.fn();
  render(<Dialog props={props} submit={submit} cancel={cancel} dialogId="d1" />);
  return { submit, cancel };
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;

afterEach(() => {
  cleanup();
});

describe('confirm', () => {
  const props = {
    title: 'Delete Branch',
    message: 'Delete the branch feature/x?',
    icon: 'warning',
    buttons: [
      { id: 'cancel', label: 'Cancel' },
      { id: 'delete', label: 'Delete', primary: true },
    ],
    checkbox: 'Do not ask again',
    details: 'feature/x is merged into main',
  };

  it('renders the message, the details and the buttons', () => {
    open('confirm', props);
    expect(screen.getByRole('dialog', { name: 'Delete Branch' })).toBeTruthy();
    expect(screen.getByText('Delete the branch feature/x?')).toBeTruthy();
    expect(screen.getByText('feature/x is merged into main')).toBeTruthy();
    expect(button('Cancel')).toBeTruthy();
    expect(button('Delete')).toBeTruthy();
  });

  it('submits the clicked button id', async () => {
    const { submit } = open('confirm', props);
    fireEvent.click(button('Delete'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'delete', checked: false }));
  });

  it('reports the "do not ask again" checkbox state', async () => {
    const { submit } = open('confirm', props);
    fireEvent.click(screen.getByRole('checkbox', { name: 'Do not ask again' }));
    fireEvent.click(button('Cancel'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'cancel', checked: true }));
  });

  it('runs the primary button on Enter', async () => {
    const { submit } = open('confirm', props);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ button: 'delete', checked: false }));
  });

  it('cancels on Escape', () => {
    const { cancel } = open('confirm', props);
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(cancel).toHaveBeenCalled();
  });

  it('renders without checkbox or details', () => {
    open('confirm', {
      title: 'Notice',
      message: 'Nothing to see',
      buttons: [{ id: 'ok', label: 'OK', primary: true }],
    });
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(document.querySelector('pre')).toBeNull();
  });
});

describe('log.newCommitMessage', () => {
  const props = {
    label: 'Changes extracted from commit abc12345 by Jane',
    message: 'Original subject\n\nOriginal body',
  };

  it('prefills the editor and submits the edited message', async () => {
    const { submit } = open('log.newCommitMessage', props);
    expect(screen.getByText('Changes extracted from commit abc12345 by Jane')).toBeTruthy();
    const area = screen.getByRole('textbox') as HTMLTextAreaElement;
    expect(area.value).toBe('Original subject\n\nOriginal body');

    fireEvent.input(area, { target: { value: 'Extracted change' } });
    fireEvent.click(button('OK'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ message: 'Extracted change' }));
  });

  it('cannot submit a blank message', async () => {
    const { submit } = open('log.newCommitMessage', props);
    const area = screen.getByRole('textbox') as HTMLTextAreaElement;
    fireEvent.input(area, { target: { value: '   ' } });
    expect(button('OK').disabled).toBe(true);
    button('OK').click();
    expect(submit).not.toHaveBeenCalled();
  });

  it('shows the host error and clears it as soon as the message changes', async () => {
    const submit = vi.fn(async () => 'the commit message is empty');
    open('log.newCommitMessage', props, submit);
    const area = screen.getByRole('textbox') as HTMLTextAreaElement;
    fireEvent.input(area, { target: { value: '' } });
    // The dialog's own guard keeps Enter from an empty message; force the primary button with text.
    fireEvent.input(area, { target: { value: 'x' } });
    fireEvent.click(button('OK'));
    await waitFor(() => expect(screen.getByText('the commit message is empty')).toBeTruthy());
    fireEvent.input(area, { target: { value: 'fixed' } });
    await waitFor(() => expect(screen.queryByText('the commit message is empty')).toBeNull());
  });

  it('uses the custom OK label', () => {
    open('log.newCommitMessage', { ...props, okText: 'Extract' });
    expect(button('Extract')).toBeTruthy();
  });
});

describe('Squash Commits review', () => {
  const props = {
    squash: true,
    label: 'Combine the marked commits on this branch.',
    details: 'Repository: /fixture/project\nSquash older\nSquash newer\nKeep tip',
    message: 'Original combined message',
  };

  it.each(['Escape', 'default', 'explicit'])('uses %s without submitting a rewrite', (key) => {
    const { submit, cancel } = open('log.newCommitMessage', props);
    const editor = screen.getByRole('textbox');
    expect(screen.getByRole('dialog', { name: 'Squash Commits…' }).querySelector('pre')?.textContent).toBe(
      props.details,
    );
    if (key === 'Escape') fireEvent.keyDown(editor, { key: 'Escape' });
    else if (key === 'default') fireEvent.keyDown(editor, { key: 'Enter', metaKey: true });
    else fireEvent.click(button('Cancel'));
    expect(submit).not.toHaveBeenCalled();
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it('only sends the edited message on the explicit Squash button', async () => {
    const { submit, cancel } = open('log.newCommitMessage', props);
    const editor = screen.getByRole('textbox');
    fireEvent.input(editor, { target: { value: '   ' } });
    expect(button('Squash Commits…').disabled).toBe(true);
    fireEvent.input(editor, { target: { value: 'edited\n\nbody' } });
    fireEvent.click(button('Squash Commits…'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledExactlyOnceWith({ button: 'Squash Commits', message: 'edited\n\nbody' }),
    );
    expect(cancel).not.toHaveBeenCalled();
  });
});

describe('dialog registry', () => {
  it('resolves the always-on dialogs and reports an unknown kind', () => {
    expect(getDialog('confirm')).toBeTruthy();
    expect(getDialog('log.newCommitMessage')).toBeTruthy();
    expect(getDialog('does.not.exist')).toBeUndefined();
    // Rendering the unknown kind through the view paints a readable hint instead of crashing.
    expect(rpcTransport.calls).toHaveLength(0);
  });
});

it('C06.15 shows the reviewed paths and only explicit Extract returns a message to the rewrite', async () => {
  const props = {
    extract: true,
    label: 'Split this commit?',
    details: 'Repository: /B\nSelected files:\ntask[1].txt',
    okText: 'Extract Selected Changes',
    message: 'Extracted changes',
  };
  const first = open('log.newCommitMessage', props);
  expect(screen.getByText(/task\[1\].txt/).textContent).toBe(props.details);
  fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter', metaKey: true });
  expect(first.cancel).toHaveBeenCalledOnce();
  expect(first.submit).not.toHaveBeenCalled();
  cleanup();
  const second = open('log.newCommitMessage', props);
  const area = screen.getByRole('textbox');
  fireEvent.input(area, { target: { value: '   ' } });
  expect(button(props.okText).disabled).toBe(true);
  fireEvent.input(area, { target: { value: 'Only selected' } });
  fireEvent.click(button(props.okText));
  await waitFor(() =>
    expect(second.submit).toHaveBeenCalledExactlyOnceWith({ button: props.okText, message: 'Only selected' }),
  );
});
