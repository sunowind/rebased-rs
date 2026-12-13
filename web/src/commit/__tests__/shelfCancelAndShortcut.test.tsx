import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { Change, CommitViewState, ShelfInfo } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../../shell/App';
import { changeKey } from '../changesTree';
import { CommitTab } from '../commitTab';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const A = '/fixtures/a/project';
const B = '/fixtures/b/project';
const files: Change[] = [
  { root: A, path: 'same.txt', status: 'M' },
  { root: A, path: 'neighbor.txt', status: 'M' },
  { root: B, path: 'same.txt', status: 'M' },
];
const state: CommitViewState = {
  repos: [A, B].map((root) => ({ root, name: 'project', branch: 'main', headHash: 'a'.repeat(40), operation: 'none' })),
  changelists: [
    { id: 'default', name: 'Default Changes', isDefault: true, changes: files, files: files.map(changeKey) },
  ],
  shelves: [],
  unversioned: [],
  ignored: [],
  conflicts: [],
  included: [changeKey(files[2])],
  stashes: [],
  messageHistory: [],
  loading: false,
  settings: {
    groupByDirectory: false,
    groupByRepository: false,
    showIgnored: false,
    doubleClick: 'diff',
    showDiffPreview: false,
    showRecycledShelves: true,
  },
  options: { author: '', signOff: false, extraMoveCommit: false },
};
it.each(['ctrlKey', 'metaKey'] as const)(
  'tree %s+Shift+H shelves only the actual selection without opening a naming dialog',
  async (modifier) => {
    rpcTransport.replies({
      commitShelveSilently: undefined,
      commitIdentity: { name: 'Test', email: 'qa@example.invalid' },
    });
    const { rerender } = render(<CommitTab state={state} activeRoot={B} />);
    const shortcut = () => fireEvent.keyDown(screen.getByRole('tree'), { key: 'H', [modifier]: true, shiftKey: true });
    shortcut();
    expect(rpcTransport.callsOf('commitShelveSilently')).toHaveLength(0);
    const selected = screen.getAllByText('same.txt', { exact: true })[0].closest('[role="treeitem"]')!;
    fireEvent.mouseDown(selected);
    await act(async () => {
      shortcut();
    });
    expect(rpcTransport.callsOf('commitShelveSilently').map((call) => call.params)).toEqual([
      { keys: [changeKey(files[0])] },
    ]);
    expect(rpcTransport.callsOf('commitShelve')).toHaveLength(0);
    expect(screen.queryByRole('dialog', { name: 'Shelve Changes' })).toBeNull();

    rerender(
      <CommitTab
        state={{
          ...state,
          changelists: [{ ...state.changelists[0], changes: files.slice(1), files: files.slice(1).map(changeKey) }],
        }}
        activeRoot={B}
      />,
    );
    shortcut();
    expect(rpcTransport.callsOf('commitShelveSilently')).toHaveLength(1);
  },
);

it('Shelve Silently toolbar also uses the highlighted file, not the checked file in the active repository', async () => {
  rpcTransport.replies({
    commitShelveSilently: undefined,
    commitIdentity: { name: 'Test', email: 'qa@example.invalid' },
  });
  render(<CommitTab state={state} activeRoot={B} />);
  const toolbar = screen.getByRole('button', { name: 'Shelve Silently' }) as HTMLButtonElement;
  expect(toolbar.disabled).toBe(true);
  const selected = screen.getAllByText('same.txt', { exact: true })[0].closest('[role="treeitem"]')!;
  fireEvent.mouseDown(selected);
  expect(toolbar.disabled).toBe(false);
  await act(async () => {
    fireEvent.click(toolbar);
  });
  expect(rpcTransport.callsOf('commitShelveSilently').map((call) => call.params)).toEqual([
    { keys: [changeKey(files[0])] },
  ]);
  expect(rpcTransport.callsOf('commitShelve')).toHaveLength(0);
});

it.each(['Cancel', 'Escape'])(
  'Unshelve %s discards edits to files, destination and remove policy without submitting',
  async (choice) => {
    rpcTransport.replies({
      appGetState: {
        repos: [],
        recentRepos: [],
        activeRepo: null,
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      dialogCancel: undefined,
    });
    await act(() => {
      render(<App />);
    });
    const shelf: ShelfInfo = { id: 'selected-shelf-a', root: A, name: 'Same shelf', date: 1, files: files.slice(0, 2) };
    act(() =>
      rpcTransport.emitEvent('appDialogOpenEvent', {
        kind: 'commit.unshelve',
        dialogId: 'unshelve-a',
        props: {
          shelf,
          selected: ['same.txt', 'neighbor.txt'],
          changelists: ['Initial list', 'Another list'],
          changelist: 'Initial list',
        },
      }),
    );
    const dialog = within(screen.getByRole('dialog', { name: 'Unshelve Changes' }));
    const box = dialog.getByText('same.txt', { exact: true }).closest('[role="treeitem"]')!.querySelector('input');
    expect(box?.checked).toBe(true);
    fireEvent.click(box!);
    expect(box?.checked).toBe(false);
    const destination = document.querySelector<HTMLInputElement>('input[list="changelist-names"]')!;
    fireEvent.input(destination, { target: { value: 'Another list' } });
    const remove = dialog.getByRole('checkbox', {
      name: 'Remove successfully applied files from the shelf',
    }) as HTMLInputElement;
    expect(remove.checked).toBe(true);
    fireEvent.click(remove);
    expect(remove.checked).toBe(false);
    expect(destination.value).toBe('Another list');
    await act(async () => {
      if (choice === 'Escape') fireEvent.keyDown(document, { key: 'Escape' });
      else fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    });
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitUnshelveSilently')).toHaveLength(0);
    expect(rpcTransport.last('dialogCancel')?.args).toEqual(['unshelve-a']);
    expect(screen.queryByRole('dialog', { name: 'Unshelve Changes' })).toBeNull();
  },
);
