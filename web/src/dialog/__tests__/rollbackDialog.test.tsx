import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deferred } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import type { Change } from '../../types/bindings';
import { changeKey } from '../changesTree';
import { getDialog } from '../registry';
import '../dialogs/commit/changeDialogs';

installDomShims();
afterEach(cleanup);

const root = '/second';
const files: Change[] = [
  { root, path: 'src/nested/chosen[1].txt', status: 'M' },
  { root, path: 'src/nested/chosen1.txt', status: 'M' },
  { root, path: 'new/added.txt', status: 'A' },
  { root, path: 'new/copied.txt', status: 'C', oldPath: 'source.txt' },
];

function open(result: Promise<string | undefined> = Promise.resolve(undefined)) {
  const Dialog = getDialog('commit.rollback')!;
  const cancel = vi.fn();
  const submit = vi.fn(() => result);
  render(
    <Dialog
      dialogId="rollback"
      props={{ files, selected: files.map(changeKey), groupByDirectory: true }}
      cancel={cancel}
      submit={submit}
    />,
  );
  return { submit, cancel };
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;
const remove = () => screen.getByRole('checkbox', { name: 'Delete local copies of added files' }) as HTMLInputElement;
const check = (name: string) =>
  screen
    .getAllByRole('treeitem')
    .find((row) => row.textContent?.includes(name))!
    .querySelector<HTMLInputElement>('input.tree-check')!;
const enter = () => fireEvent.keyDown(document.activeElement!, { key: 'Enter' });

describe('Rollback selection', () => {
  it('B118/B121: remove nested groups, guard empty submission, then restore only one exact path', () => {
    const { submit } = open();
    fireEvent.click(check('nested'));
    expect(check('chosen[1].txt').checked || check('chosen1.txt').checked).toBe(false);
    expect(check('Changes').indeterminate).toBe(true);
    fireEvent.click(check('new'));
    expect(button('Rollback').disabled).toBe(true);
    expect(remove().disabled).toBe(true);
    button('Rollback').click();
    enter();
    expect(submit).not.toHaveBeenCalled();
    fireEvent.click(check('chosen[1].txt'));
    expect(check('nested').indeterminate).toBe(true);
    expect(screen.getByText('1 of 4 files selected')).toBeTruthy();
    fireEvent.click(button('Rollback'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ keys: [changeKey(files[0])], deleteAdded: false });
  });

  it.each([2, 3])('B119/B121: Enter confirms only file %i and its explicit delete opt-in', (index) => {
    const { submit } = open();
    fireEvent.click(check('Changes'));
    fireEvent.click(check(index === 2 ? 'added.txt' : 'copied.txt'));
    expect(remove().disabled).toBe(false);
    expect(remove().checked).toBe(false);
    fireEvent.click(remove());
    remove().focus();
    expect(document.activeElement).toBe(remove());
    enter();
    expect(submit).toHaveBeenCalledExactlyOnceWith({ keys: [changeKey(files[index])], deleteAdded: true });
  });

  it('B119: deselecting all additions and copies retires delete consent even when another is reselected', () => {
    const { submit } = open();
    fireEvent.click(remove());
    fireEvent.click(check('new'));
    expect(remove().disabled).toBe(true);
    expect(remove().checked).toBe(false);
    fireEvent.click(check('copied.txt'));
    expect(remove().checked).toBe(false);
    fireEvent.click(button('Rollback'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({
      keys: [0, 1, 3].map((i) => changeKey(files[i])),
      deleteAdded: false,
    });
  });

  it('B120: Cancel after changing selection and opting into deletion never submits', () => {
    const { submit, cancel } = open();
    fireEvent.click(check('nested'));
    fireEvent.click(remove());
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });

  it('B121: pending rollback cannot be repeated or falsely cancelled; a refusal allows review', async () => {
    const pending = deferred<string | undefined>();
    const { submit, cancel } = open(pending.promise);
    fireEvent.click(remove());
    fireEvent.click(button('Rollback'));
    expect(button('Rollback').disabled).toBe(true);
    expect(button('Cancel').disabled).toBe(true);
    button('Rollback').click();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(submit).toHaveBeenCalledOnce();
    expect(cancel).not.toHaveBeenCalled();
    await act(async () => pending.resolve('Selection changed'));
    expect(screen.getByText('Selection changed')).toBeTruthy();
    expect(button('Cancel').disabled).toBe(false);
    expect(remove().checked).toBe(false);
  });
});
