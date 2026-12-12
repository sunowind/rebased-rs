import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { CommitViewState } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
});

const a = '/A/same-name';
const b = '/B/same-name';
const list = (id: string, name: string, root?: string) => ({
  id, name, isDefault: id === 'active',
  files: root ? [root + '\0a.txt'] : [],
  changes: root ? [{ root, path: 'a.txt', status: 'M' as const }] : [],
});
const target = list('cl-review', 'Review', b);
const state: CommitViewState = {
  repos: [a, b].map(root => ({ root, name: 'same-name', branch: 'main', operation: 'none' })),
  changelists: [list('default', 'Changes'), list('active', 'Working'), list('other', 'Peer', a), target],
  included: [a + '\0a.txt', b + '\0a.txt'], conflicts: [], ignored: [], shelves: [], stashes: [], unversioned: [],
  messageHistory: [], options: { author: '', signOff: false, extraMoveCommit: false }, loading: false,
  settings: { doubleClick: 'diff', groupByDirectory: false, groupByRepository: false, showDiffPreview: false, showIgnored: false, showRecycledShelves: true },
};

const item = (name: string) => screen.getByText(name, { selector: '.tree-row *' }).closest<HTMLElement>('.tree-row')!;
const actions = () => rpcTransport.callsOf('commitRemoveChangelist').map(call => call.params);
const choices = () => screen.queryByRole('menuitem', { name: /^Delete Changelist/ });
type Entry = 'B050 toolbar' | 'B076 context';
function open(entry: Entry, name: string) {
  if (entry === 'B050 toolbar') fireEvent.click(screen.getByRole('button', { name: 'Changelists' }));
  else fireEvent.contextMenu(item(name));
}

async function mount(changelists = state.changelists) {
  const repos = [a, b].map(root => ({ root, name: 'same-name', activeBranch: 'main', headShort: null,
    ahead: 0, behind: 0, hasTrackedChanges: true }));
  rpcTransport.persistedValue('app', 'shell.sidebarVisible', true);
  rpcTransport.replies({
    appGetState: { repos, activeRepo: repos[1], recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [], logOpenTab: deferred().promise,
    commitReady: { state: { ...state, changelists }, draft: '' },
    commitIdentity: { name: 'Fixture', email: 'fixture@example.invalid', signingEnabled: false },
  });
  await act(async () => { render(<App />); });
  await screen.findByText('Working', { selector: '.tree-row *' });
  expect(document.querySelector('.commit-sidebar')?.textContent).not.toContain('Peer');
}

for (const entry of ['B050 toolbar', 'B076 context'] as const) {
  it.each(['Cancel', 'Delete'])(entry + ': %s addresses only the exact nonempty list shown in B', async answer => {
    await mount();
    const pending = deferred<void>();
    rpcTransport.replies({
      commitRemoveChangelist: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', {
          kind: 'confirm', dialogId: 'delete-cl', props: {
            title: 'Delete Changelist', message: 'Delete “Review”? Changes will move to “Working”. Files will not be deleted.',
            details: b + '\na.txt', buttons: [
              { id: 'Delete', label: 'Delete', primary: false }, { id: 'Cancel', label: 'Cancel', primary: true },
            ],
          },
        });
        return pending.promise;
      },
      dialogSubmit: ({ button }: { button: string }) => {
        if (button === 'Delete') rpcTransport.emitEvent('commitStateEvent', { state: {
          ...state, changelists: [list('default', 'Changes'), list('active', 'Working', b), list('other', 'Peer', a)],
        } });
        pending.resolve();
        return { ok: true };
      },
    });
    // Context events can arrive without a preceding pointer-down (keyboard invocation).
    fireEvent.mouseDown(item(entry === 'B050 toolbar' ? 'Review' : 'Working'));
    open(entry, 'Review');
    fireEvent.click(choices()!);
    expect(actions()).toEqual([{ id: 'cl-review', root: b, keys: [b + '\0a.txt'] }]);
    const dialog = within(await screen.findByRole('dialog', { name: 'Delete Changelist' }));
    expect(dialog.getByText(/move to “Working”/)).toBeTruthy();
    expect(dialog.getByText(/same-name/, { selector: 'pre' }).textContent).toBe(b + '\na.txt');
    expect(item('Review').textContent).toContain('1 file');
    await act(async () => { fireEvent.click(dialog.getByRole('button', { name: answer })); });
    expect(rpcTransport.last('dialogSubmit')?.args).toEqual(['delete-cl', { button: answer, checked: false }]);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.querySelector('.commit-sidebar')?.textContent?.includes('Review')).toBe(answer === 'Cancel');
    expect(item(answer === 'Cancel' ? 'Review' : 'Working').textContent).toContain('1 file');
    expect(item('a.txt').querySelector<HTMLInputElement>('.tree-check')?.checked).toBe(true);
    expect(rpcTransport.callsOf('commitDeleteFiles')).toEqual([]);
  });

  it(entry + ': rejects protected lists and ambiguous selection; a switched-out popup is inert', async () => {
    await mount();
    for (const name of ['Changes', 'Working', 'Review']) {
      fireEvent.mouseDown(item(name));
      if (name === 'Review') fireEvent.mouseDown(item('Working'), { metaKey: true });
      open(entry, name);
      if (entry === 'B076 context') expect(choices()).toBeNull();
      else expect(choices()?.getAttribute('aria-disabled')).toBe('true');
      closePopup();
    }
    fireEvent.mouseDown(item('Review'));
    open(entry, 'Review');
    expect(choices()).toBeTruthy();
    act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
    expect(item('Peer')).toBeTruthy();
    if (choices()) fireEvent.click(choices()!);
    expect(actions()).toEqual([]);
  });

  it(entry + ': the only list cannot be deleted', async () => {
    await mount([list('active', 'Working', b)]);
    fireEvent.mouseDown(item('Working'));
    open(entry, 'Working');
    if (entry === 'B076 context') expect(choices()).toBeNull();
    else expect(choices()?.getAttribute('aria-disabled')).toBe('true');
    expect(actions()).toEqual([]);
  });
}
