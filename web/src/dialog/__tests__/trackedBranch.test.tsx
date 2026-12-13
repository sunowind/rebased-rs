import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { getDialog, type DialogProps } from '../registry';
import '../dialogs/ops/trackedBranch';

installDomShims();
afterEach(cleanup);

const first = 'refs/remotes/origin/main';
const second = 'refs/remotes/origin/develop';
const props = {
  root: '/target-repo',
  branch: 'feature',
  current: 'origin/main',
  initial: first,
  choices: [
    { value: first, label: 'origin/main' },
    { value: second, label: 'origin/develop' },
  ],
};

function open(overrides: Partial<typeof props> = {}) {
  const Dialog = getDialog('ops.trackedBranch') as FunctionComponent<DialogProps<typeof props>>;
  const submit = vi.fn(async (_value: unknown) => undefined);
  const cancel = vi.fn();
  render(<Dialog props={{ ...props, ...overrides }} dialogId="track-test" submit={submit} cancel={cancel} />);
  return { submit, cancel };
}

describe('Log tracked branch picker', () => {
  it('opens on the current upstream without submitting; cancel does not submit', () => {
    const { submit, cancel } = open();
    expect(screen.getByText('/target-repo')).toBeTruthy();
    expect(screen.getByText('feature')).toBeTruthy();
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe(first);
    expect((screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    fireEvent.change(screen.getByRole('combobox'), { target: { value: second } });
    expect((screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });

  it('submits only an explicitly chosen remote ref', async () => {
    const { submit } = open({ initial: '' });
    const confirm = screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement;
    expect(confirm.disabled).toBe(true);
    fireEvent.change(screen.getByRole('combobox'), { target: { value: second } });
    expect(submit).not.toHaveBeenCalled();
    expect(confirm.disabled).toBe(false);
    fireEvent.click(confirm);
    await waitFor(() => expect(submit).toHaveBeenCalledExactlyOnceWith({ upstream: second }));
  });
});
