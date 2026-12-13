import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { closePopup, showPopup } from '../../lib/menu';
import { DialogFrame, DialogView } from '../frame';
import '../dialogs/commit/conflictsDialog';
import '../dialogs/confirm';
import '../dialogs/log/newCommitMessage';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();
beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.replies({ dialogConflictsOpen: null, dialogConflictsAcceptAndFinish: null });
});
afterEach(() => {
  closePopup();
  cleanup();
});

function open(kind: string, props: unknown) {
  const submit = vi.fn(async (_payload: unknown) => undefined);
  const cancel = vi.fn();
  render(<DialogView kind={kind} props={props} dialogId="active" onSubmit={submit} onCancel={cancel} />);
  return { submit, cancel };
}

const enter = (target: Element, init: KeyboardEventInit = {}) =>
  fireEvent.keyDown(target, { key: 'Enter', cancelable: true, ...init });
const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;
const conflicts = (resolved = false) => ({
  rows: ['a', 'b'].map((key) => ({
    key,
    root: '/repo',
    repoName: 'repo',
    path: key + '.txt',
    kind: 'text',
    yours: 'Yours',
    theirs: 'Theirs',
    resolved,
    reviewed: resolved,
    mergeable: true,
  })),
  text: 'Conflicts',
  yours: 'Yours',
  theirs: 'Theirs',
  showResolvedGroup: true,
  status: 'Review selection',
  allResolvedAndReviewed: resolved,
  canFinish: resolved,
  canResolveAutomatically: false,
  busy: false,
});
const selected = () =>
  Array.from(document.querySelectorAll('.conflicts-file.selected'), (row) => row.getAttribute('data-key'));

describe('DialogFrame Enter', () => {
  it('D-C02.1/D-C04.1: clicking the other text row changes the exact Enter target, once', async () => {
    const { submit } = open('commit.conflicts', conflicts());
    expect(selected()).toEqual(['a']);
    fireEvent.mouseDown(screen.getByText('b.txt'));
    expect(selected()).toEqual(['b']);
    expect(button('Resolve Manually').disabled).toBe(false);
    expect(button('Accept and Finish').disabled).toBe(true);
    const target = document.activeElement!;
    expect(enter(target, { isComposing: true })).toBe(true);
    expect(enter(target, { keyCode: 229 })).toBe(true);
    enter(target, { repeat: true });
    expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(0);
    await act(async () => {
      expect(enter(target)).toBe(false);
    });
    enter(target, { repeat: true });
    expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(1);
    expect(rpcTransport.last('dialogConflictsOpen')?.args).toEqual(['active', { keys: ['b'] }]);
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(0);
    expect(submit).not.toHaveBeenCalled();
  });

  it('D-C03.2: Cmd-clicking off the last selection leaves no implicit Enter target', () => {
    open('commit.conflicts', conflicts());
    fireEvent.mouseDown(screen.getByText('a.txt'), { metaKey: true });
    expect(selected()).toEqual([]);
    expect(button('Resolve Manually').disabled).toBe(true);
    expect(button('Accept and Finish').disabled).toBe(true);
    button('Resolve Manually').click();
    enter(document.activeElement!);
    expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(0);
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(0);
  });

  it('D-C04.3: after review the default action is Finish, not opening another text editor', async () => {
    const { submit } = open('commit.conflicts', conflicts());
    act(() => rpcTransport.emitEvent('dialogRowsEvent', { dialogId: 'active', rows: conflicts(true) }));
    expect(screen.queryByRole('button', { name: 'Resolve Manually' })).toBeNull();
    const finish = button('Accept and Finish');
    expect(finish.disabled).toBe(false);
    finish.focus();
    expect(document.activeElement).toBe(finish);
    // A focused native button can synthesize a click even when onOk is skipped.
    expect(enter(finish, { isComposing: true })).toBe(false);
    expect(enter(finish, { keyCode: 229 })).toBe(false);
    expect(enter(finish, { repeat: true })).toBe(false);
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(0);
    await act(async () => {
      expect(enter(finish)).toBe(false);
    });
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(1);
    expect(rpcTransport.last('dialogConflictsAcceptAndFinish')?.args).toEqual(['active']);
    expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(0);
    expect(submit).not.toHaveBeenCalled();
  });

  it('keeps IME defaults in text inputs and editable regions, not just textareas', () => {
    const ok = vi.fn();
    render(
      <DialogFrame title="Edit" buttons={null} onOk={ok} onCancel={vi.fn()}>
        <input aria-label="Title" />
        <div contentEditable tabIndex={0} aria-label="Details" />
      </DialogFrame>,
    );
    for (const name of ['Title', 'Details']) {
      const field = screen.getByLabelText(name);
      field.focus();
      expect(document.activeElement).toBe(field);
      expect(enter(field, { isComposing: true })).toBe(true);
      expect(enter(field, { keyCode: 229 })).toBe(true);
      expect(ok).not.toHaveBeenCalled();
    }
    const input = screen.getByLabelText('Title');
    input.focus();
    expect(enter(input)).toBe(false);
    expect(ok).toHaveBeenCalledOnce();
  });

  it.each(['ctrlKey', 'metaKey'])(
    'keeps ordinary Enter in the textarea and accepts only deliberate %s+Enter',
    (modifier) => {
      const { submit } = open('log.newCommitMessage', { label: 'Message', message: 'preserve me' });
      const field = screen.getByRole('textbox');
      expect(document.activeElement).toBe(field);
      expect(enter(field)).toBe(true);
      expect(enter(field, { repeat: true })).toBe(true);
      for (const extra of [{ isComposing: true }, { keyCode: 229 }, { repeat: true }]) {
        expect(enter(field, { [modifier]: true, ...extra })).toBe(true);
      }
      expect(submit).not.toHaveBeenCalled();
      expect(enter(field, { [modifier]: true })).toBe(false);
      expect(submit).toHaveBeenCalledExactlyOnceWith({ message: 'preserve me' });
    },
  );

  it('leaves popup selection, secondary activation and Escape with their existing owners', () => {
    const { submit, cancel } = open('confirm', {
      title: 'Preview',
      message: 'Proceed?',
      buttons: [
        { id: 'no', label: 'Cancel' },
        { id: 'ok', label: 'OK', primary: true },
      ],
    });
    const secondary = button('Cancel');
    secondary.focus();
    expect(enter(secondary)).toBe(true);
    showPopup(() => <input aria-label="Popup field" />, { x: 1, y: 1 });
    const inner = screen.getByLabelText('Popup field');
    inner.focus();
    expect(enter(inner)).toBe(true);
    fireEvent.keyDown(inner, { key: 'Escape' });
    expect(screen.queryByLabelText('Popup field')).toBeNull();
    expect(cancel).not.toHaveBeenCalled();
    expect(submit).not.toHaveBeenCalled();
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(cancel).toHaveBeenCalledOnce();
  });
});
