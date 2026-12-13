import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deferred } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { getDialog } from '../registry';
import '../dialogs/commit/changeDialogs';

installDomShims();
afterEach(cleanup);

const draft = { mode: 'new', name: '', comment: '', makeActive: true, existing: ['Changes'] };
const saved = { ...draft, mode: 'edit', name: 'Review', comment: '  first\n第二行  \n', makeActive: false };
const open = (props = draft, result: Promise<string | undefined> = Promise.resolve(undefined)) => {
  const Dialog = getDialog('commit.changelist')!;
  const submit = vi.fn((_payload: unknown) => result);
  const cancel = vi.fn();
  const view = render(<Dialog dialogId="changelist" props={props} cancel={cancel} submit={submit} />);
  const [name, comment] = screen.getAllByRole('textbox') as HTMLInputElement[];
  const active = screen.getByRole('checkbox', { name: 'Set active' }) as HTMLInputElement;
  const ok = screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement;
  const dismiss = screen.getByRole('button', { name: 'Cancel' }) as HTMLButtonElement;
  return { ...view, name, comment, active, ok, dismiss, submit, cancel };
};

const type = (target: Element, value: string) => fireEvent.input(target, { target: { value } });
const enter = (target: Element, extra: KeyboardEventInit = {}) => fireEvent.keyDown(target, { key: 'Enter', ...extra });

describe('New/Edit Changelist', () => {
  it('B127: submit a trimmed name and an untrimmed multiline comment, reopen, and clear with Cmd+Enter', () => {
    const create = open();
    expect(create.active.checked).toBe(true);
    expect(document.activeElement).toBe(create.name);
    for (const invalid of ['  ', ' Changes ']) {
      type(create.name, invalid);
      expect(create.ok.disabled).toBe(true);
      enter(create.name);
      expect(create.submit).not.toHaveBeenCalled();
    }
    type(create.name, '  Review ');
    type(create.comment, saved.comment);
    fireEvent.click(create.active);
    create.comment.focus();
    enter(create.comment);
    expect(create.submit).not.toHaveBeenCalled();
    fireEvent.click(create.ok);
    const payload = { name: saved.name, comment: saved.comment, makeActive: false };
    expect(create.submit).toHaveBeenCalledExactlyOnceWith(payload);
    create.unmount();
    const edit = open({ ...saved, ...payload });
    expect(edit.comment.value).toBe(saved.comment);
    expect(edit.active.checked).toBe(false);
    type(edit.comment, '');
    fireEvent.click(edit.active);
    edit.comment.focus();
    enter(edit.comment, { metaKey: true });
    expect(edit.submit).toHaveBeenCalledExactlyOnceWith({ name: 'Review', comment: '', makeActive: true });
  });

  it.each([draft, saved])('B129: $mode Cancel discards all three fields', (props) => {
    const view = open(props);
    type(view.name, 'Discard this');
    type(view.comment, 'Unpublished text');
    fireEvent.click(view.active);
    fireEvent.click(view.dismiss);
    expect(view.cancel).toHaveBeenCalledOnce();
    expect(view.submit).not.toHaveBeenCalled();
    view.unmount();
    const reopened = open(props);
    expect([reopened.name.value, reopened.comment.value, reopened.active.checked]).toEqual([
      props.name,
      props.comment,
      props.makeActive,
    ]);
  });

  it('B127/B129: Enter during composition is not confirmation; pending requests cannot be repeated or falsely cancelled', async () => {
    const pending = deferred<string | undefined>();
    const view = open({ ...saved, makeActive: true }, pending.promise);
    expect(view.active.disabled).toBe(true);
    enter(view.name, { isComposing: true });
    enter(view.name, { keyCode: 229 });
    enter(view.name, { repeat: true });
    expect(view.submit).not.toHaveBeenCalled();
    enter(view.name);
    enter(view.name);
    view.ok.click();
    fireEvent.keyDown(view.name, { key: 'Escape' });
    expect(view.submit).toHaveBeenCalledOnce();
    expect(view.cancel).not.toHaveBeenCalled();
    expect(view.ok.disabled && view.dismiss.disabled && view.comment.disabled).toBe(true);
    await act(async () => pending.resolve('The changelist changed.'));
    expect(screen.getByText('The changelist changed.')).toBeTruthy();
    expect(view.comment.value).toBe(saved.comment);
    expect(view.dismiss.disabled).toBe(false);
  });
});
