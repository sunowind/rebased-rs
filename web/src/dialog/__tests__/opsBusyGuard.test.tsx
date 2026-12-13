// Regression tests for the "busy" guard of the Git operation dialogs (df-review bug class: a double
// click or a repeated Enter started the same git command twice, and a refused submit left the primary
// button permanently disabled). Each dialog is rendered through the registry, exactly as <DialogView>
// renders it, so the guard is exercised through the real button / `submit` round trip.

import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { MergeProps } from '../dialogs/ops/mergeRebase';
import '../dialogs/ops/mergeRebase';
import '../dialogs/ops/simple';
import type { DialogProps } from '../registry';
import { getDialog } from '../registry';

// NOTE on failures: the shell's `onSubmit` (App.tsx) catches every transport / host error and resolves
// with the message, so `submit` never rejects in production and a refusal is the real "operation failed"
// path — that is what the re-enable tests below drive. A literal rejection would make the dialogs'
// discarded `void ok()` promise an unhandled rejection (Preact event handlers cannot return it).

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
}

/** A promise the test settles by hand, so the in-flight window of a dialog can be inspected. */
function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

/** Renders a registered dialog the way <DialogView> does. */
function open<P>(kind: string, props: P, submit: DialogProps<P>['submit']) {
  const Dialog = getDialog(kind) as FunctionComponent<DialogProps<P>>;
  if (!Dialog) throw new Error(`dialog "${kind}" is not registered`);
  render(<Dialog props={props} submit={submit} cancel={vi.fn()} dialogId="d1" />);
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;

const resetProps = {
  commits: [
    {
      hash: '0123456789abcdef0123456789abcdef01234567',
      subject: 'Drop the debug print',
      author: 'Jane',
      repo: 'rebased',
    },
  ],
  branch: 'main',
};

const mergeProps: MergeProps = {
  repos: [{ root: '/repo', name: 'rebased', branch: 'main' }],
  root: '/repo',
  branches: { '/repo': [{ value: 'feature/x' }] },
  initialBranch: 'feature/x',
};

afterEach(() => {
  cleanup();
});

describe('ops.reset busy guard', () => {
  it('submits once and disables the primary button while the host is working', async () => {
    const submit = vi.fn(() => deferred<string | undefined>().promise);
    open('ops.reset', resetProps, submit);

    const ok = button('Reset');
    expect(ok.disabled).toBe(false);

    fireEvent.click(ok);
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit).toHaveBeenCalledWith({ mode: 'mixed', target: resetProps.commits[0].hash });

    // Second and third click of a double click: the button is busy, so no extra git operation starts.
    expect(ok.disabled).toBe(true);
    fireEvent.click(ok);
    fireEvent.click(ok);
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it('re-enables the primary button when the submit resolves or the host refuses', async () => {
    const pending = deferred<string | undefined>();
    const submit = vi.fn(() => pending.promise);
    open('ops.reset', resetProps, submit);

    const ok = button('Reset');
    fireEvent.click(ok);
    expect(ok.disabled).toBe(true);

    await act(async () => pending.resolve(undefined));
    expect(ok.disabled).toBe(false);

    // The host's refusal stays visible beside the actions, and the button is usable again.
    const refused = deferred<string | undefined>();
    submit.mockImplementation(() => refused.promise);
    fireEvent.click(ok);
    expect(ok.disabled).toBe(true);
    await act(async () => refused.resolve('reset: working tree is not clean'));
    expect(screen.getByRole('alert').textContent).toBe('reset: working tree is not clean');
    expect(ok.disabled).toBe(false);
    expect(submit).toHaveBeenCalledTimes(2);
  });

  it('submits the hard reset mode through the same guard', async () => {
    const submit = vi.fn(() => deferred<string | undefined>().promise);
    open('ops.reset', { ...resetProps, mode: 'hard' }, submit);

    const hard = button('Hard Reset');
    fireEvent.click(hard);
    fireEvent.click(hard);
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit).toHaveBeenCalledWith({ mode: 'hard', target: resetProps.commits[0].hash });
  });
});

describe('ops.merge busy guard', () => {
  it('submits once, disables the primary button while the merge is in flight and re-enables it after', async () => {
    const pending = deferred<string | undefined>();
    const submit = vi.fn(() => pending.promise);
    open('ops.merge', mergeProps, submit);

    const ok = button('Merge');
    expect(ok.disabled).toBe(false);

    fireEvent.click(ok);
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit).toHaveBeenCalledWith({ root: '/repo', branch: 'feature/x', options: [], message: '' });

    expect(ok.disabled).toBe(true);
    fireEvent.click(ok);
    fireEvent.click(ok);
    expect(submit).toHaveBeenCalledTimes(1);

    await act(async () => pending.resolve(undefined));
    expect(ok.disabled).toBe(false);
  });

  it('re-enables the primary button and shows the message when the host refuses the merge', async () => {
    const pending = deferred<string | undefined>();
    const submit = vi.fn(() => pending.promise);
    open('ops.merge', mergeProps, submit);

    const ok = button('Merge');
    fireEvent.click(ok);
    expect(ok.disabled).toBe(true);

    await act(async () => pending.resolve('merge: local changes would be overwritten'));
    expect(screen.getByText('merge: local changes would be overwritten')).toBeTruthy();
    expect(ok.disabled).toBe(false);

    // The guard is released, so the user can fix the branch and retry.
    fireEvent.click(ok);
    expect(submit).toHaveBeenCalledTimes(2);
  });
});
