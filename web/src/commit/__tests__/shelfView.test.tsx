import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { CommitViewState, ShelfInfo } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { ShelfTab } from '../shelfTab';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const A = '/fixtures/a/project';
const B = '/fixtures/b/project';
const shelf = (id: string, root: string, deleted = false): ShelfInfo => ({
  id,
  root,
  name: deleted ? 'Archived shelf' : 'Same shelf',
  date: 1,
  deleted,
  files: [
    { root, path: 'added.txt', status: 'A', newBlob: 'c'.repeat(40) },
    { root, path: 'nested/folder/first.txt', status: 'M', oldBlob: 'a'.repeat(40), newBlob: 'b'.repeat(40) },
    { root, path: 'nested/other/second.txt', status: 'M', oldBlob: 'a'.repeat(40), newBlob: 'b'.repeat(40) },
  ],
});
const state: CommitViewState = {
  repos: [A, B].map((root) => ({ root, name: 'project', branch: 'main', headHash: 'a'.repeat(40), operation: 'none' })),
  shelves: [shelf('id-a', A), shelf('id-b', B), shelf('recycled-b', B, true)],
  changelists: [],
  unversioned: [],
  ignored: [],
  conflicts: [],
  included: [],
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
const rows = (name: string) => screen.getAllByText(name, { exact: true }).map((el) => el.closest('[role="treeitem"]')!);
const diff = () => screen.getByRole('button', { name: 'Show Diff' }) as HTMLButtonElement;
const menu = (label: string) => within(screen.getByRole('menu')).getByRole('menuitem', { name: label });

it('Show Diff on one whole shelf chooses its first comparable stored file, not the other repository', () => {
  rpcTransport.reply('commitShelfDiff', undefined);
  render(<ShelfTab state={state} activeRoot={B} />);
  fireEvent.mouseDown(rows('Same shelf')[0]);
  fireEvent.click(diff());
  expect(rpcTransport.paramsOf('commitShelfDiff')).toEqual({ id: 'id-a', path: 'nested/folder/first.txt' });
});

it('checks both View Options and preserves the selected exact file through Directory regrouping', async () => {
  rpcTransport.replies({ commitSetSettings: undefined, commitShelfDiff: undefined });
  rpcTransport.persistedValue('commit', 'shelfExpanded', ['shelf:id-a', 'shelf:id-b', 'recycled']);
  const { rerender } = render(<ShelfTab state={state} activeRoot={B} />);
  fireEvent.mouseDown(rows('second.txt')[0]);
  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  const hasCheck = (label: string) => !!menu(label).querySelector('.menu-icon img[src*="actions/checked"]');
  expect(hasCheck('Directory')).toBe(false);
  expect(hasCheck('Already Unshelved')).toBe(true);
  fireEvent.click(menu('Directory'));
  expect(rpcTransport.paramsOf('commitSetSettings')).toEqual({ groupByDirectory: true });

  const regrouped = { ...state, settings: { ...state.settings, groupByDirectory: true } };
  rerender(
    <ShelfTab
      state={{ ...regrouped, shelves: [state.shelves[1], state.shelves[0], state.shelves[2]] }}
      activeRoot={B}
    />,
  );
  const selected = rows('second.txt').find((el) => el.getAttribute('aria-selected') === 'true');
  expect(selected).toBeTruthy();
  expect(screen.queryByText('first.txt')).toBeNull();
  fireEvent.click(diff());
  expect(rpcTransport.last('commitShelfDiff')?.params).toEqual({ id: 'id-a', path: 'nested/other/second.txt' });

  fireEvent.keyDown(screen.getByRole('tree'), { key: 'd', ctrlKey: true });
  expect(rpcTransport.callsOf('commitShelfDiff').map((call) => call.params)).toEqual([
    { id: 'id-a', path: 'nested/other/second.txt' },
    { id: 'id-a', path: 'nested/other/second.txt' },
  ]);
  fireEvent.mouseDown(selected!);
  fireEvent.keyDown(screen.getByRole('tree'), { key: 'Enter' });
  fireEvent.dblClick(selected!);
  expect(
    rpcTransport
      .callsOf('commitShelfDiff')
      .slice(2)
      .map((call) => call.params),
  ).toEqual([
    { id: 'id-a', path: 'nested/other/second.txt' },
    { id: 'id-a', path: 'nested/other/second.txt' },
  ]);
  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  expect(hasCheck('Directory')).toBe(true);
  expect(hasCheck('Already Unshelved')).toBe(true);
  fireEvent.click(menu('Directory'));
  expect(rpcTransport.last('commitSetSettings')?.params).toEqual({ groupByDirectory: false });
  rerender(<ShelfTab state={state} activeRoot={B} />);
  expect(rows('second.txt')[0].getAttribute('aria-selected')).toBe('true');
});

it('hides and restores Recently Deleted through settings only, with no hidden Show Diff target', async () => {
  rpcTransport.replies({ commitSetSettings: undefined, commitShelfDiff: undefined });
  const { rerender } = render(<ShelfTab state={state} activeRoot={A} />);
  expect(rows('Recently Deleted')[0]).toBeTruthy();
  fireEvent.mouseDown(rows('Archived shelf')[0]);
  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  fireEvent.click(menu('Already Unshelved'));
  expect(rpcTransport.paramsOf('commitSetSettings')).toEqual({ showRecycledShelves: false });
  rerender(
    <ShelfTab state={{ ...state, settings: { ...state.settings, showRecycledShelves: false } }} activeRoot={A} />,
  );
  expect(screen.queryByText('Recently Deleted')).toBeNull();
  expect(diff().disabled).toBe(true);
  fireEvent.click(diff());
  expect(rpcTransport.callsOf('commitShelfDiff')).toHaveLength(0);
  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  await act(async () => {
    fireEvent.click(menu('Already Unshelved'));
  });
  rerender(<ShelfTab state={state} activeRoot={A} />);
  expect(rows('Archived shelf')[0]).toBeTruthy();
  expect(rpcTransport.methods()).toEqual(['commitSetSettings', 'commitSetSettings']);
});

it('does not retarget a removed folder selection to one of its files in flat mode', () => {
  rpcTransport.replies({ commitSetSettings: undefined, commitShelfDiff: undefined });
  const grouped = { ...state, settings: { ...state.settings, groupByDirectory: true } };
  const { rerender } = render(<ShelfTab state={grouped} activeRoot={B} />);
  fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
  fireEvent.mouseDown(rows('folder')[0]);
  expect(diff().disabled).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
  fireEvent.click(menu('Directory'));
  rerender(<ShelfTab state={state} activeRoot={B} />);
  expect(screen.queryByText('folder', { exact: true })).toBeNull();
  expect(diff().disabled).toBe(true);
  fireEvent.keyDown(screen.getByRole('tree'), { key: 'd', ctrlKey: true });
  fireEvent.click(diff());
  expect(rpcTransport.callsOf('commitShelfDiff')).toHaveLength(0);
});
