import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

it.each(['success', 'restore failed'])(
  'C10.16 Smart Checkout keeps the reviewed revision and reports the host result: %s',
  async (outcome) => {
    const first = {
      root: '/fixture/a/project',
      name: 'project',
      activeBranch: 'main',
      headShort: null,
      ahead: 0,
      behind: 0,
      hasTrackedChanges: true,
    };
    const second = { ...first, root: '/fixture/b/project' };
    const ref = 'refs/heads/topic';
    const revision = 'b'.repeat(40);
    const retained = 'c'.repeat(40);
    const pending = deferred<null>();
    rpcTransport.replies({
      appGetState: {
        repos: [first, second],
        activeRepo: first,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      dialogSubmit: (_value: unknown, call: { scope: string }) => {
        if (call.scope === 'checkout-b') {
          rpcTransport.emitEvent('appDialogOpenEvent', {
            dialogId: 'smart-b',
            kind: 'ops.smartOperation',
            props: {
              operation: 'checkout',
              root: second.root,
              revision,
              files: ['nested/blocked.txt'],
              untracked: false,
            },
          });
          return pending.promise;
        }
        rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'smart-b' });
        return null;
      },
    });
    await act(async () => {
      render(<App />);
    });
    act(() =>
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'checkout-b',
        kind: 'ops.checkoutRevision',
        props: { root: second.root, refs: [{ value: ref }] },
      }),
    );
    const field = screen.getByPlaceholderText('Reference or hash');
    fireEvent.input(field, { target: { value: 'topic' } });
    fireEvent.click(screen.getByText(ref));
    fireEvent.click(screen.getByRole('button', { name: 'Checkout' }));
    const smart = within(await screen.findByRole('dialog', { name: 'Git Checkout Problem' }));
    expect(field.closest('[hidden][inert]')).toBeTruthy();
    expect(smart.getByText(second.root)).toBeTruthy();
    expect(smart.queryByText(first.root)).toBeNull();
    expect(smart.getByText(revision)).toBeTruthy();
    expect(smart.getByText('nested')).toBeTruthy();
    expect(smart.getByText('blocked.txt')).toBeTruthy();
    expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([['checkout-b', { ref }]]);
    await act(async () => {
      fireEvent.click(smart.getByRole('button', { name: 'Smart Checkout' }));
    });
    expect(screen.queryByRole('dialog', { name: 'Git Checkout Problem' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Checkout' })).toHaveProperty('disabled', true);
    expect(screen.getByPlaceholderText('Reference or hash')).toBe(field);
    const recovery = 'Could not fully restore stash ' + retained + '. No automatic drop or retry.';
    await act(async () => {
      if (outcome === 'success') {
        rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'checkout-b' });
        pending.resolve(null);
      } else pending.reject(new Error(recovery));
    });
    if (outcome === 'success') {
      expect(screen.queryByRole('dialog')).toBeNull();
    } else {
      expect(await screen.findByText(recovery)).toBeTruthy();
      expect(screen.getByPlaceholderText('Reference or hash')).toHaveProperty('value', ref);
      expect(screen.getByText(second.root)).toBeTruthy();
    }
    expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
      ['checkout-b', { ref }],
      ['smart-b', { button: 'smart' }],
    ]);
    expect(rpcTransport.callsOf('dialogCancel')).toHaveLength(0);
  },
);

it('Smart Merge preserves the reviewed B ref and parent on a deferred stale-source refusal', async () => {
  const a = {
    root: '/fixture/a/project',
    name: 'project',
    activeBranch: 'main',
    headShort: null,
    ahead: 0,
    behind: 0,
    hasTrackedChanges: true,
  };
  const b = { ...a, root: '/fixture/b/project' };
  const branch = 'refs/heads/topic';
  const revision = branch + ' (' + 'b'.repeat(40) + ')';
  const pending = deferred<null>();
  rpcTransport.replies({
    appGetState: {
      repos: [a, b],
      activeRepo: a,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogSubmit: (_value: unknown, call: { scope: string }) => {
      if (call.scope === 'merge-b') {
        rpcTransport.emitEvent('appDialogOpenEvent', {
          dialogId: 'smart-b',
          kind: 'ops.smartOperation',
          props: { operation: 'merge', root: b.root, revision, files: ['a.txt'], untracked: false },
        });
        return pending.promise;
      }
      rpcTransport.emitEvent('appDialogCloseEvent', { dialogId: 'smart-b' });
      return null;
    },
  });
  await act(async () => {
    render(<App />);
  });
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'merge-b',
      kind: 'ops.merge',
      props: {
        root: b.root,
        repos: [{ root: b.root, branch: 'main', name: 'project' }],
        branches: { [b.root]: [{ value: branch }] },
      },
    }),
  );
  const field = screen.getByPlaceholderText('Specify branch');
  fireEvent.input(field, { target: { value: branch } });
  fireEvent.click(screen.getByRole('button', { name: 'Merge' }));
  const smart = within(await screen.findByRole('dialog', { name: 'Git Merge Problem' }));
  expect(field.closest('[hidden][inert]')).toBeTruthy();
  expect(smart.getByText(b.root)).toBeTruthy();
  expect(smart.queryByText(a.root)).toBeNull();
  expect(smart.getByText(revision)).toBeTruthy();
  expect(smart.getByText('a.txt')).toBeTruthy();
  await act(async () => {
    fireEvent.click(smart.getByRole('button', { name: 'Smart Merge' }));
  });
  expect(screen.getByRole('button', { name: 'Merge' })).toHaveProperty('disabled', true);
  const error = 'The merge source or operation changed. Reopen the dialog and review the revision.';
  await act(async () => {
    pending.reject(new Error(error));
  });
  expect(await screen.findByText(error)).toBeTruthy();
  expect(screen.getByPlaceholderText('Specify branch')).toBe(field);
  expect(field).toHaveProperty('value', branch);
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
    ['merge-b', { root: b.root, branch, options: [], message: '' }],
    ['smart-b', { button: 'smart' }],
  ]);
});
