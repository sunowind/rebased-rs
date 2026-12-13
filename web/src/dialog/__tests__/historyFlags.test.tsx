import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { DialogView } from '../frame';
import '../dialogs/ops/mergeRebase';
import '../dialogs/ops/simple';

installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
});

const root = '/B/project';
const click = async (name: string) => {
  await act(async () => { fireEvent.click(screen.getByRole('button', { name })); });
};

it.each(['Soft', 'Mixed', 'Hard', 'Keep'])('C13.21 shows the checkout, commits only the typed target and %s mode', async mode => {
  const submit = vi.fn(async (_value: unknown) => undefined);
  render(<DialogView kind="ops.reset" dialogId="reset-b" props={{ root, branch: 'topic', editable: true, commits: [] }}
    onSubmit={submit} onCancel={vi.fn()} />);
  expect(screen.getByText(root)).toBeTruthy();
  expect(screen.getByText('topic')).toBeTruthy();
  const input = screen.getByRole('textbox');
  expect(input).toHaveProperty('value', 'HEAD');
  expect(screen.getByRole('radio', { name: 'Mixed' })).toHaveProperty('checked', true);
  fireEvent.input(input, { target: { value: '  ' } });
  fireEvent.click(screen.getByRole('radio', { name: mode }));
  const action = mode === 'Hard' ? 'Hard Reset' : 'Reset';
  expect(screen.getByRole('button', { name: action })).toHaveProperty('disabled', true);
  fireEvent.keyDown(input, { key: 'Enter' });
  const target = 'bc'.repeat(20);
  fireEvent.input(input, { target: { value: target } });
  expect(input).toHaveProperty('value', target);
  expect(screen.getByRole('radio', { name: mode })).toHaveProperty('checked', true);
  if (mode === 'Hard') fireEvent.keyDown(input, { key: 'Enter' });
  expect(submit).not.toHaveBeenCalled();
  await click(action);
  expect(submit.mock.calls).toEqual([[{ target, mode: mode.toLowerCase() }]]);
});
