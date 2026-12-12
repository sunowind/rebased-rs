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

const editItem = () => screen.queryByRole('menuitem', { name: /^Edit Changelist/ });
const setItem = () => screen.queryByRole('menuitem', { name: /^Set Active Changelist/ });
const reviewScope = { id: 'cl-review', root: b, keys: [b + '\0a.txt'] };

for (const entry of ['B050 toolbar', 'B076 context'] as const) {
  const toolbar = entry === 'B050 toolbar';
  const editCase = toolbar ? 'B049 toolbar' : 'B078 context';
  const activeCase = toolbar ? 'B051 toolbar' : 'B077 context';
  function selectReview() {
    fireEvent.mouseDown(item(toolbar ? 'Review' : 'Working'));
    open(entry, 'Review');
  }

  it.each(['Cancel', 'OK'])(editCase + ': edit the clicked Review, not the prior selection (%s)', async answer => {
    await mount();
    const pending = deferred<void>();
    rpcTransport.replies({
      commitEditChangelist: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', {
          kind: 'commit.changelist', dialogId: 'edit-cl', props: {
            name: 'Review', mode: 'edit', existing: ['Changes', 'Working', 'Peer'], comment: 'only B\nnotes', makeActive: false,
          },
        });
        return pending.promise;
      },
      dialogCancel: () => pending.resolve(),
      dialogSubmit: () => {
        rpcTransport.emitEvent('commitStateEvent', { state: { ...state,
          changelists: state.changelists.map(l => l.id === target.id ? { ...l, name: 'Updated' } : l),
        } });
        pending.resolve();
        return { ok: true };
      },
    });
    selectReview();
    fireEvent.click(editItem()!);
    expect(rpcTransport.callsOf('commitEditChangelist').map(c => c.params)).toEqual([reviewScope]);
    const edit = within(await screen.findByRole('dialog', { name: 'Edit Changelist' }));
    const [name, comment] = edit.getAllByRole('textbox') as HTMLInputElement[];
    expect([name.value, comment.value]).toEqual(['Review', 'only B\nnotes']);
    expect((edit.getByRole('checkbox') as HTMLInputElement).checked).toBe(false);
    const ok = edit.getByRole('button', { name: 'OK' }) as HTMLButtonElement;
    expect(ok.disabled).toBe(false);
    fireEvent.input(name, { target: { value: 'Peer' } });
    expect(ok.disabled).toBe(true);
    fireEvent.input(name, { target: { value: 'Updated' } });
    await act(async () => { fireEvent.click(edit.getByRole('button', { name: answer })); });
    expect(screen.queryByRole('dialog')).toBeNull();
    if (answer === 'Cancel') {
      expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
      expect(rpcTransport.callsOf('dialogCancel')).toHaveLength(1);
    } else {
      expect(rpcTransport.last('dialogSubmit')?.args).toEqual(['edit-cl', { name: 'Updated', comment: 'only B\nnotes', makeActive: false }]);
    }
    expect(item(answer === 'OK' ? 'Updated' : 'Review').textContent).toContain('1 file');
    expect(rpcTransport.callsOf('commitSetActiveChangelist')).toHaveLength(0);
  });

  it(activeCase + ': the newly active marker follows the exact clicked list and cannot repeat', async () => {
    await mount();
    const marker = (name: string) => item(name).querySelector<HTMLElement>('.label')?.style.fontWeight;
    expect(marker('Working')).toBe('600');
    rpcTransport.reply('commitSetActiveChangelist', () => {
      rpcTransport.emitEvent('commitStateEvent', { state: { ...state,
        changelists: state.changelists.map(l => ({ ...l, isDefault: l.id === target.id })),
      } });
    });
    selectReview();
    await act(async () => { fireEvent.click(setItem()!); });
    expect(rpcTransport.callsOf('commitSetActiveChangelist').map(c => c.params)).toEqual([reviewScope]);
    expect(marker('Review')).toBe('600');
    expect(marker('Working')).not.toBe('600');
    expect(item('Review').textContent).toContain('1 file');
    fireEvent.mouseDown(item('Review'));
    open(entry, 'Review');
    if (toolbar) expect(setItem()?.getAttribute('aria-disabled')).toBe('true');
    else expect(setItem()).toBeNull();
    expect(rpcTransport.callsOf('commitSetActiveChangelist')).toHaveLength(1);
  });

  it(editCase + '/' + activeCase + ': no ambiguous target and no stale popup after switching', async () => {
    await mount();
    if (toolbar) {
      open(entry, 'Review');
      for (const option of [editItem(), setItem()]) expect(option?.getAttribute('aria-disabled')).toBe('true');
      closePopup();
    }
    fireEvent.mouseDown(item('Review'));
    fireEvent.mouseDown(item('Working'), { metaKey: true });
    open(entry, 'Review');
    for (const option of [editItem(), setItem()]) {
      if (toolbar) expect(option?.getAttribute('aria-disabled')).toBe('true');
      else expect(option).toBeNull();
    }
    closePopup();
    selectReview();
    const stale = [editItem()!, setItem()!];
    act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
    expect(item('Peer')).toBeTruthy();
    for (const action of stale) fireEvent.click(action);
    expect(rpcTransport.callsOf('commitSetActiveChangelist')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitEditChangelist')).toHaveLength(0);
  });
}

it('the shared F2 and Ctrl+Space routes retain the same selected file owner', async () => {
  await mount();
  rpcTransport.replies({ commitEditChangelist: undefined, commitSetActiveChangelist: undefined });
  await screen.findByText('a.txt', { selector: '.tree-row *' });
  fireEvent.mouseDown(item('a.txt'));
  const tree = item('a.txt').closest<HTMLElement>('.tree')!;
  tree.focus();
  expect(document.activeElement).toBe(tree);
  fireEvent.keyDown(tree, { key: 'F2' });
  fireEvent.keyDown(tree, { key: ' ', ctrlKey: true });
  for (const method of ['commitEditChangelist', 'commitSetActiveChangelist']) {
    expect(rpcTransport.callsOf(method).map(c => c.params)).toEqual([reviewScope]);
  }
});
