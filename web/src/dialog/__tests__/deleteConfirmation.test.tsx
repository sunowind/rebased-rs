import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { DialogView } from '../frame';
import '../dialogs/confirm';
import fixture from './deleteConfirmation.json';

installDomShims();
afterEach(cleanup);

// The Rust delete_confirmation_tests assert the same host props and consume
// these exact responses via DialogHost, using two disposable repositories.
function openDelete() {
  const submit = vi.fn(async (_payload: unknown) => undefined);
  const cancel = vi.fn();
  const view = render(
    <DialogView kind="confirm" dialogId="delete" props={fixture.props} onSubmit={submit} onCancel={cancel} />,
  );
  expect(screen.getByRole('dialog', { name: 'Delete Files' })).toBeTruthy();
  expect(screen.getByText('Permanently delete 2 file(s)? This cannot be undone.')).toBeTruthy();
  expect(view.container.querySelector('pre')?.textContent).toBe('/A/repo: a.txt\n/A/repo: dir/[x] local.txt');
  return { submit, cancel };
}

describe('Delete Files confirmation', () => {
  it('B132: Cancel answers the prompt explicitly, rather than submitting its primary action', () => {
    const { submit, cancel } = openDelete();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(submit).toHaveBeenCalledExactlyOnceWith(fixture.Cancel);
    expect(cancel).not.toHaveBeenCalled();
  });

  it('B133: Delete submits only the affirmative answer, not a new selection', () => {
    const { submit, cancel } = openDelete();
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    expect(submit).toHaveBeenCalledExactlyOnceWith(fixture.Delete);
    expect(cancel).not.toHaveBeenCalled();
  });

  it.each(['Escape', 'Close'])('%s dismisses without any button response', (action) => {
    const { submit, cancel } = openDelete();
    if (action === 'Escape') fireEvent.keyDown(document.body, { key: 'Escape' });
    else fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });
});
