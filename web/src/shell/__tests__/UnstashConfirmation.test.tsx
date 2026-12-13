import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));

afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const alpha = { ref: 'stash@{0}', hash: 'a'.repeat(40), index: 0, message: 'alpha work', date: 1 };
const beta = { ...alpha, hash: 'b'.repeat(40), message: 'beta work' };
const older = { ...beta, ref: 'stash@{1}', index: 1, hash: 'c'.repeat(40), message: 'older beta work' };
const unstash = () => within(screen.getByRole('dialog', { name: 'Unstash Changes' }));

// Use the shell stack: rendering Unstash in isolation misses parent remounts when the host opens a confirm.
it.each([
  ['Drop', 'Cancel'],
  ['Drop', 'Delete'],
  ['Clear', 'Escape'],
  ['Clear', 'Delete'],
])('keeps the selected repository through Unstash → %s → %s', async (action, choice) => {
  const result = deferred<(typeof beta)[]>();
  const method = 'dialogStash' + action;
  rpcTransport.replies({
    appGetState: {
      repos: [],
      recentRepos: [],
      activeRepo: null,
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogStashList: [beta, older],
    [method]: result.promise,
    dialogSubmit: { ok: true },
    dialogCancel: undefined,
  });
  await act(() => {
    render(<App />);
  });
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'parent',
      kind: 'commit.unstash',
      props: {
        repos: [
          { root: '/a', name: 'alpha' },
          { root: '/b', name: 'beta' },
        ],
        root: '/a',
        stashes: [alpha],
      },
    }),
  );
  const root = unstash().getByRole('combobox') as HTMLSelectElement;
  fireEvent.change(root, { target: { value: '/b' } });
  fireEvent.mouseDown(await unstash().findByText(older.message));
  fireEvent.click(unstash().getByRole('button', { name: action }));
  expect(rpcTransport.last(method)?.args).toEqual([
    'parent',
    action === 'Drop' ? { root: '/b', ref: older.hash } : { root: '/b' },
  ]);

  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'confirm',
      kind: 'confirm',
      props: {
        title: 'Delete Stashes',
        message: 'Delete from /b?',
        buttons: [
          { id: 'Delete', label: 'Delete', primary: true },
          { id: 'Cancel', label: 'Cancel' },
        ],
      },
    }),
  );
  const prompt = within(screen.getByRole('dialog', { name: 'Delete Stashes' }));
  expect(screen.queryByRole('dialog', { name: 'Unstash Changes' })).toBeNull();
  expect(root.closest('[hidden][inert]')).toBeTruthy();
  expect(document.activeElement).not.toBe(root);
  if (choice === 'Escape') {
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(rpcTransport.last('dialogCancel')?.args).toEqual(['confirm']);
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  } else {
    await act(async () => {
      if (action === 'Clear') fireEvent.keyDown(document.body, { key: 'Enter' });
      else fireEvent.click(prompt.getByRole('button', { name: choice }));
    });
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(1);
    expect(rpcTransport.last('dialogSubmit')?.args).toEqual(['confirm', { button: choice, checked: false }]);
  }
  // The nested prompt closes before the parent command returns the refreshed stash list.
  expect(root.value).toBe('/b');
  expect(unstash().getByRole('combobox')).toBe(root);
  expect(root.closest('[hidden], [inert]')).toBeNull();
  expect(document.activeElement).toBe(root);
  expect((unstash().getByRole('button', { name: 'Apply Stash' }) as HTMLButtonElement).disabled).toBe(true);
  const remaining = choice !== 'Delete' ? [beta, older] : action === 'Drop' ? [beta] : [];
  await act(async () => {
    result.resolve(remaining);
  });
  expect(unstash().queryByText(alpha.message)).toBeNull();
  expect(
    unstash()
      .queryAllByRole('row')
      .map((row) => row.textContent),
  ).toEqual(remaining.map((s) => s.ref + s.message));
  expect((unstash().getByRole('button', { name: 'Apply Stash' }) as HTMLButtonElement).disabled).toBe(
    !remaining.length,
  );
  expect(rpcTransport.callsOf(method)).toHaveLength(1);
});

it('pins Unstash details and both View triggers to the selected hash through refresh and repository switches', async () => {
  const oldA = deferred<(typeof alpha)[]>();
  const currentB = deferred<(typeof beta)[]>();
  const delayedView = deferred<unknown>();
  const newest = { ...beta, hash: 'd'.repeat(40), message: 'newer beta work' };
  const movedBeta = { ...beta, ref: 'stash@{1}', index: 1 };
  const movedOlder = { ...older, ref: 'stash@{2}', index: 2 };
  const props = {
    repos: [
      { root: '/a/project', name: 'project' },
      { root: '/b/project', name: 'project' },
    ],
    root: '/b/project',
    stashes: [beta, older],
  };
  const open = () =>
    rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: 'parent', kind: 'commit.unstash', props });
  rpcTransport.replies({
    appGetState: {
      repos: [],
      recentRepos: [],
      activeRepo: null,
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogStashList: currentB.promise,
    dialogStashView: delayedView.promise,
  });
  await act(() => {
    render(<App />);
  });
  act(open);
  const row = (message: string) => unstash().getByText(message).closest('tr')!;
  const view = () => unstash().getByRole('button', { name: 'View' }) as HTMLButtonElement;
  fireEvent.mouseDown(row(older.message));
  expect(row(older.message).classList.contains('selected')).toBe(true);
  expect(row(beta.message).classList.contains('selected')).toBe(false);
  act(open);
  expect(view().disabled).toBe(true);
  await act(async () => {
    currentB.resolve([newest, movedBeta, movedOlder]);
  });
  expect(row(older.message).textContent).toContain('stash@{2}');
  expect(row(older.message).classList.contains('selected')).toBe(true);
  expect(row(beta.message).classList.contains('selected')).toBe(false);
  fireEvent.click(view());
  expect(rpcTransport.last('dialogStashView')?.args).toEqual(['parent', { root: '/b/project', hash: older.hash }]);
  rpcTransport.reply('dialogStashList', oldA.promise);
  const root = unstash().getByRole('combobox');
  fireEvent.change(root, { target: { value: '/a/project' } });
  expect(view().disabled).toBe(true);
  rpcTransport.reply('dialogStashList', [beta, older]);
  fireEvent.change(root, { target: { value: '/b/project' } });
  await unstash().findByText(beta.message);
  await act(async () => {
    oldA.resolve([alpha]);
  });
  expect(unstash().queryByText(alpha.message)).toBeNull();
  rpcTransport.reply('dialogStashView', []);
  fireEvent.dblClick(row(older.message));
  expect(rpcTransport.last('dialogStashView')?.args).toEqual(['parent', { root: '/b/project', hash: older.hash }]);
  await act(async () => {
    delayedView.reject({ message: 'old View error' });
  });
  expect(unstash().queryByText('old View error')).toBeNull();
  rpcTransport.reply('dialogStashView', () => Promise.reject({ message: 'selected stash is gone' }));
  fireEvent.click(view());
  expect(await unstash().findByText('selected stash is gone')).toBeTruthy();
  fireEvent.mouseDown(row(older.message));
  rpcTransport.reply('dialogStashList', [beta]);
  await act(async () => {
    open();
  });
  expect(unstash().queryByText(older.message)).toBeNull();
  expect(row(beta.message).classList.contains('selected')).toBe(false);
  expect(view().disabled).toBe(true);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
});
