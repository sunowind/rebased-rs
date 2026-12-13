import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { CommitViewState, ShelfInfo } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../../shell/App';
import { ShelfTab } from '../shelfTab';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const rootA = '/fixtures/a/project';
const rootB = '/fixtures/b/project';
const shelf = (id: string, root: string, path: string): ShelfInfo => ({
  id,
  root,
  name: 'Same shelf name',
  date: 1,
  files: [{ root, path, status: 'M' }],
});
const a = shelf('A', rootA, 'src/only-a.txt');
const b = shelf('B', rootB, 'src/only-b.txt');
const state: CommitViewState = {
  repos: [rootA, rootB].map((root) => ({
    root,
    name: 'project',
    branch: 'main',
    headHash: 'a'.repeat(40),
    operation: 'none',
  })),
  shelves: [a, b, { ...shelf('old', rootA, 'archived/old.txt'), deleted: true }],
  changelists: [],
  unversioned: [],
  ignored: [],
  conflicts: [],
  included: [],
  stashes: [],
  messageHistory: [],
  loading: false,
  settings: {
    groupByDirectory: true,
    groupByRepository: true,
    showIgnored: false,
    doubleClick: 'diff',
    showDiffPreview: false,
    showRecycledShelves: true,
  },
  options: { author: '', signOff: false, extraMoveCommit: false },
};
const row = (label: string) => screen.getByText(label, { exact: true }).closest('[role="treeitem"]')!;
const f2 = () => fireEvent.keyDown(screen.getByRole('tree'), { key: 'F2' });

it('renames exactly one Shelf row, never a file, mixed selection, or Recently Deleted group', () => {
  rpcTransport.reply('commitRenameShelf', undefined);
  const { rerender } = render(<ShelfTab state={state} activeRoot={rootA} />);
  fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
  const shelves = screen.getAllByText(a.name).map((el) => el.closest('[role="treeitem"]')!);
  fireEvent.mouseDown(row('only-b.txt'));
  f2();
  fireEvent.mouseDown(row('Recently Deleted'));
  f2();
  fireEvent.mouseDown(shelves[1]);
  fireEvent.mouseDown(row('only-a.txt'), { ctrlKey: true });
  f2();
  fireEvent.mouseDown(shelves[0]);
  fireEvent.mouseDown(shelves[1], { ctrlKey: true });
  f2();
  expect(rpcTransport.callsOf('commitRenameShelf')).toHaveLength(0);

  fireEvent.mouseDown(shelves[0]);
  rerender(<ShelfTab state={{ ...state, shelves: [b, a, state.shelves[2]] }} activeRoot={rootB} />);
  f2();
  expect(rpcTransport.callsOf('commitRenameShelf').map((call) => call.params)).toEqual([{ id: a.id }]);
  rerender(<ShelfTab state={{ ...state, shelves: [b, state.shelves[2]] }} activeRoot={rootB} />);
  f2();
  expect(rpcTransport.callsOf('commitRenameShelf')).toHaveLength(1);
});

it('collapses files and archived children and persists the collapsed tree on remount', () => {
  const { unmount } = render(<ShelfTab state={state} activeRoot={rootB} />);
  fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
  for (const path of ['only-a.txt', 'only-b.txt', 'old.txt']) expect(row(path)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Collapse All' }));
  for (const path of ['only-a.txt', 'only-b.txt', 'old.txt']) expect(screen.queryByText(path)).toBeNull();
  unmount();
  render(<ShelfTab state={state} activeRoot={rootA} />);
  for (const path of ['only-a.txt', 'only-b.txt', 'old.txt']) expect(screen.queryByText(path)).toBeNull();
});

it('preloads the selected Shelf name and cancels a draft without submitting it', async () => {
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
  const open = () =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'rename-shelf',
      kind: 'log.newCommitMessage',
      props: { label: '', message: a.name, shelfRename: true },
    });
  act(open);
  const dialog = () => within(screen.getByRole('dialog', { name: 'Rename Shelved Changelist' }));
  const message = () => dialog().getByRole('textbox') as HTMLTextAreaElement;
  expect(message().value).toBe(a.name);
  fireEvent.input(message(), { target: { value: '   ' } });
  expect((dialog().getByRole('button', { name: 'Rename' }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.input(message(), { target: { value: 'Unsaved draft name' } });
  await act(async () => {
    fireEvent.click(dialog().getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(rpcTransport.last('dialogCancel')?.args).toEqual(['rename-shelf']);
  act(open);
  expect(message().value).toBe(a.name);
});

it('B166/B176: context Rename opens for the clicked shelf, never its file, and submits the new name to that dialog', async () => {
  rpcTransport.replies({
    appGetState: {
      repos: [],
      recentRepos: [],
      activeRepo: null,
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogSubmit: { ok: true },
    commitRenameShelf: ({ id }: { id: string }) =>
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'rename-' + id,
        kind: 'log.newCommitMessage',
        props: { label: '', message: state.shelves.find((s) => s.id === id)!.name, shelfRename: true },
      }),
  });
  await act(() => {
    render(
      <>
        <App />
        <ShelfTab state={state} activeRoot={rootA} />
      </>,
    );
  });
  fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
  const rename = () => screen.getByRole('menuitem', { name: /^Rename…/ });
  fireEvent.contextMenu(row('only-b.txt'));
  expect(rename().getAttribute('aria-disabled') === 'true' || (rename() as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(rename());
  fireEvent.keyDown(document, { key: 'Escape' });
  expect(rpcTransport.callsOf('commitRenameShelf')).toHaveLength(0);

  const shelves = screen.getAllByText(a.name).map((el) => el.closest('[role="treeitem"]')!);
  fireEvent.mouseDown(shelves[0]);
  fireEvent.contextMenu(shelves[1]);
  await act(async () => {
    fireEvent.click(rename());
  });
  expect(rpcTransport.callsOf('commitRenameShelf').map((c) => c.params)).toEqual([{ id: b.id }]);
  const prompt = within(screen.getByRole('dialog', { name: 'Rename Shelved Changelist' }));
  const input = prompt.getByRole('textbox') as HTMLTextAreaElement;
  expect(input.value).toBe(b.name);
  fireEvent.input(input, { target: { value: 'B shelf [reviewed]' } });
  await act(async () => {
    fireEvent.click(prompt.getByRole('button', { name: 'Rename' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
    ['rename-B', { message: 'B shelf [reviewed]' }],
  ]);
  expect(screen.queryByRole('dialog')).toBeNull();
});
