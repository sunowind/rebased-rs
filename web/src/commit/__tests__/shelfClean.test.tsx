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

const A = '/fixtures/a/project';
const B = '/fixtures/b/project';
const row = (id: string, root: string, deleted: boolean): ShelfInfo => ({
  id,
  root,
  name: id,
  date: 1,
  files: [{ root, path: 'a.txt', status: 'M' }],
  deleted,
});
const state: CommitViewState = {
  repos: [A, B].map((root) => ({ root, name: 'project', branch: 'main', headHash: 'a'.repeat(40), operation: 'none' })),
  shelves: [row('Live A', A, false), row('Live B', B, false), row('Recycle A', A, true), row('Recycle B', B, true)],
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
    groupByRepository: true,
    showIgnored: false,
    doubleClick: 'diff',
    showDiffPreview: false,
    showRecycledShelves: true,
  },
  options: { author: '', signOff: false, extraMoveCommit: false },
};
const openMenu = () => {
  fireEvent.contextMenu(screen.getByText('Live B'));
  return screen.getByRole('menuitem', { name: 'Clean Already Unshelved…' });
};

it.each(['Clean', 'Cancel', 'Escape'])(
  'uses the active root from the Shelf context menu and sends only the actual %s choice',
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
      dialogSubmit: { ok: true },
      dialogCancel: undefined,
      commitCleanShelves: () =>
        rpcTransport.emitEvent('appDialogOpenEvent', {
          dialogId: 'clean',
          kind: 'confirm',
          props: {
            title: 'Clean Shelf',
            message: `Permanently delete 1 shelf from Recently Deleted in ${A}?`,
            details: 'Recycle A (test-id-a)',
            icon: 'warning',
            buttons: [
              { id: 'Clean', label: 'Clean', primary: true },
              { id: 'Cancel', label: 'Cancel' },
            ],
          },
        }),
    });
    await act(() => {
      render(
        <>
          <App />
          <ShelfTab state={state} activeRoot={A} />
        </>,
      );
    });
    await act(async () => {
      fireEvent.click(openMenu());
    });
    expect(rpcTransport.last('commitCleanShelves')?.params).toEqual({ root: A });
    const prompt = within(screen.getByRole('dialog', { name: 'Clean Shelf' }));
    expect(prompt.getByText(`Permanently delete 1 shelf from Recently Deleted in ${A}?`)).toBeTruthy();
    expect(prompt.getByText('Recycle A (test-id-a)')).toBeTruthy();
    expect(prompt.queryByText('Recycle B')).toBeNull();
    if (choice === 'Escape') {
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(rpcTransport.last('dialogCancel')?.args).toEqual(['clean']);
      expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
    } else {
      await act(async () => {
        fireEvent.click(prompt.getByRole('button', { name: choice }));
      });
      expect(rpcTransport.last('dialogSubmit')?.args).toEqual(['clean', { button: choice, checked: false }]);
    }
  },
);

it('disables Clean when the other similarly named repository alone has recycled shelves', () => {
  rpcTransport.reply('commitCleanShelves', undefined);
  render(<ShelfTab activeRoot={A} state={{ ...state, shelves: state.shelves.filter((s) => s.id !== 'Recycle A') }} />);
  const item = openMenu();
  expect(item.getAttribute('aria-disabled') === 'true' || (item as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(item);
  expect(rpcTransport.callsOf('commitCleanShelves')).toHaveLength(0);
});
