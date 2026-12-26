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
  id,
  name,
  isDefault: id === 'active',
  files: root ? [root + '\0a.txt'] : [],
  changes: root ? [{ root, path: 'a.txt', status: 'M' as const }] : [],
});
const target = list('cl-review', 'Review', b);
const state: CommitViewState = {
  repos: [a, b].map((root) => ({ root, name: 'same-name', branch: 'main', operation: 'none' })),
  changelists: [list('default', 'Changes'), list('active', 'Working'), list('other', 'Peer', a), target],
  included: [a + '\0a.txt', b + '\0a.txt'],
  conflicts: [],
  ignored: [],
  shelves: [],
  stashes: [],
  unversioned: [],
  messageHistory: [],
  options: { author: '', signOff: false, extraMoveCommit: false },
  loading: false,
  settings: {
    doubleClick: 'diff',
    groupByDirectory: false,
    groupByRepository: false,
    showDiffPreview: false,
    showIgnored: false,
    showRecycledShelves: true,
  },
};

const item = (name: string) => screen.getByText(name, { selector: '.tree-row *' }).closest<HTMLElement>('.tree-row')!;
const actions = () => rpcTransport.callsOf('commitRemoveChangelist').map((call) => call.params);
const choices = () => screen.queryByRole('menuitem', { name: /^Delete Changelist/ });
type Entry = 'B050 toolbar' | 'B076 context';
function open(entry: Entry, name: string) {
  if (entry === 'B050 toolbar') fireEvent.click(screen.getByRole('button', { name: 'Changelists' }));
  else fireEvent.contextMenu(item(name));
}

async function mount(changelists = state.changelists) {
  const repos = [a, b].map((root) => ({
    root,
    name: 'same-name',
    activeBranch: 'main',
    headShort: null,
    ahead: 0,
    behind: 0,
    hasTrackedChanges: true,
  }));
  rpcTransport.persistedValue('app', 'shell.sidebarVisible', true);
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: repos[1],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    logOpenTab: deferred().promise,
    commitReady: { state: { ...state, changelists }, draft: '' },
    commitIdentity: { name: 'Fixture', email: 'fixture@example.invalid', signingEnabled: false },
  });
  await act(async () => {
    render(<App />);
  });
  await screen.findByText('Working', { selector: '.tree-row *' });
  expect(document.querySelector('.commit-sidebar')?.textContent).not.toContain('Peer');
}

for (const entry of ['B050 toolbar', 'B076 context'] as const) {
  it.each(['Cancel', 'Delete'])(entry + ': %s addresses only the exact nonempty list shown in B', async (answer) => {
    await mount();
    const pending = deferred<void>();
    rpcTransport.replies({
      commitRemoveChangelist: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', {
          kind: 'confirm',
          dialogId: 'delete-cl',
          props: {
            title: 'Delete Changelist',
            message: 'Delete “Review”? Changes will move to “Working”. Files will not be deleted.',
            details: b + '\na.txt',
            buttons: [
              { id: 'Delete', label: 'Delete', primary: false },
              { id: 'Cancel', label: 'Cancel', primary: true },
            ],
          },
        });
        return pending.promise;
      },
      dialogSubmit: ({ button }: { button: string }) => {
        if (button === 'Delete')
          rpcTransport.emitEvent('commitStateEvent', {
            state: {
              ...state,
              changelists: [list('default', 'Changes'), list('active', 'Working', b), list('other', 'Peer', a)],
            },
          });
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
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: answer }));
    });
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

const treeAt = (name: string) => item(name).closest<HTMLElement>('.ui-tree')!;
const activateKey = { key: ' ', code: 'Space', ctrlKey: true };
const editKey = { key: 'F2', code: 'F2' };

for (const entry of ['B050 toolbar', 'B076 context', 'keyboard'] as const) {
  const toolbar = entry === 'B050 toolbar';
  const editCase = entry === 'keyboard' ? 'B034 F2' : toolbar ? 'B049 toolbar' : 'B078 context';
  const activeCase = entry === 'keyboard' ? 'B035 Ctrl+Space' : toolbar ? 'B051 toolbar' : 'B077 context';
  function selectReview() {
    fireEvent.mouseDown(item(entry === 'B076 context' ? 'Working' : 'Review'));
    if (entry === 'keyboard') {
      const tree = treeAt('Review');
      tree.focus();
      expect(document.activeElement).toBe(tree);
      expect(item('Review').getAttribute('aria-selected')).toBe('true');
    } else open(entry, 'Review');
  }

  it.each(['Cancel', 'OK'])(editCase + ': edit the clicked Review, not the prior selection (%s)', async (answer) => {
    await mount();
    const pending = deferred<void>();
    rpcTransport.replies({
      commitEditChangelist: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', {
          kind: 'commit.changelist',
          dialogId: 'edit-cl',
          props: {
            name: 'Review',
            mode: 'edit',
            existing: ['Changes', 'Working', 'Peer'],
            comment: 'only B\nnotes',
            makeActive: false,
          },
        });
        return pending.promise;
      },
      dialogCancel: () => pending.resolve(),
      dialogSubmit: () => {
        rpcTransport.emitEvent('commitStateEvent', {
          state: {
            ...state,
            changelists: state.changelists.map((l) => (l.id === target.id ? { ...l, name: 'Updated' } : l)),
          },
        });
        pending.resolve();
        return { ok: true };
      },
    });
    selectReview();
    if (entry === 'keyboard') fireEvent.keyDown(treeAt('Review'), editKey);
    else fireEvent.click(editItem()!);
    expect(rpcTransport.callsOf('commitEditChangelist').map((c) => c.params)).toEqual([reviewScope]);
    const edit = within(await screen.findByRole('dialog', { name: 'Edit Changelist' }));
    const [name, comment] = edit.getAllByRole('textbox') as HTMLInputElement[];
    expect([name.value, comment.value]).toEqual(['Review', 'only B\nnotes']);
    expect((edit.getByRole('checkbox') as HTMLInputElement).checked).toBe(false);
    const ok = edit.getByRole('button', { name: 'OK' }) as HTMLButtonElement;
    expect(ok.disabled).toBe(false);
    fireEvent.input(name, { target: { value: 'Peer' } });
    expect(ok.disabled).toBe(true);
    fireEvent.input(name, { target: { value: 'Updated' } });
    await act(async () => {
      fireEvent.click(edit.getByRole('button', { name: answer }));
    });
    expect(screen.queryByRole('dialog')).toBeNull();
    if (answer === 'Cancel') {
      expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
      expect(rpcTransport.callsOf('dialogCancel')).toHaveLength(1);
    } else {
      expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
        'edit-cl',
        { name: 'Updated', comment: 'only B\nnotes', makeActive: false },
      ]);
    }
    expect(item(answer === 'OK' ? 'Updated' : 'Review').textContent).toContain('1 file');
    expect(rpcTransport.callsOf('commitSetActiveChangelist')).toHaveLength(0);
  });

  it(activeCase + ': the newly active marker follows the exact clicked list and cannot repeat', async () => {
    await mount();
    const marker = (name: string) => item(name).querySelector<HTMLElement>('.label')?.style.fontWeight;
    expect(marker('Working')).toBe('600');
    rpcTransport.reply('commitSetActiveChangelist', () => {
      rpcTransport.emitEvent('commitStateEvent', {
        state: { ...state, changelists: state.changelists.map((l) => ({ ...l, isDefault: l.id === target.id })) },
      });
    });
    selectReview();
    await act(async () => {
      if (entry === 'keyboard') fireEvent.keyDown(treeAt('Review'), activateKey);
      else fireEvent.click(setItem()!);
    });
    expect(rpcTransport.callsOf('commitSetActiveChangelist').map((c) => c.params)).toEqual([reviewScope]);
    expect(marker('Review')).toBe('600');
    expect(marker('Working')).not.toBe('600');
    expect(item('Review').textContent).toContain('1 file');
    fireEvent.mouseDown(item('Review'));
    if (entry === 'keyboard') {
      fireEvent.keyDown(treeAt('Review'), activateKey);
      expect(item('Review').querySelector<HTMLInputElement>('.tree-check')!.checked).toBe(true);
      expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
    } else {
      open(entry, 'Review');
      if (toolbar) expect(setItem()?.getAttribute('aria-disabled')).toBe('true');
      else expect(setItem()).toBeNull();
    }
    expect(rpcTransport.callsOf('commitSetActiveChangelist')).toHaveLength(1);
  });

  if (entry === 'keyboard') continue;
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

it.each([editKey, activateKey])(
  'B034/035: $code ignores invalid selections, modified repeats, drafts and a replacement list',
  async (key) => {
    await openScope();
    rpcTransport.replies({
      commitEditChangelist: undefined,
      commitSetActiveChangelist: undefined,
      commitSetIncluded: undefined,
    });
    const tree = treeAt('Review');
    tree.focus();
    const invoke = () => fireEvent.keyDown(tree, key);
    const untouched = () => {
      expect(rpcTransport.callsOf('commitEditChangelist')).toEqual([]);
      expect(rpcTransport.callsOf('commitSetActiveChangelist')).toEqual([]);
      noWrites();
    };
    invoke();
    fireEvent.mouseDown(item(untracked));
    invoke();
    fireEvent.mouseDown(item('Review'));
    fireEvent.mouseDown(item('Working'), { metaKey: true });
    invoke();
    untouched();
    fireEvent.mouseDown(item('Review'));
    messageBox().focus();
    fireEvent.keyDown(messageBox(), key);
    fireEvent.keyDown(tree, key); // synthetic stale event from the now unfocused tree
    tree.focus();
    for (const guard of [
      { repeat: true },
      { altKey: true },
      { shiftKey: true },
      { isComposing: true },
      { keyCode: 229 },
      { metaKey: true },
    ]) {
      fireEvent.keyDown(tree, { ...key, ...guard });
    }
    if (key.key === ' ') fireEvent.keyDown(tree, { key: ' ', metaKey: true });
    else fireEvent.keyDown(tree, { ...key, ctrlKey: true });
    untouched();
    act(() =>
      rpcTransport.emitEvent('commitStateEvent', {
        state: {
          ...scopedState,
          changelists: scopedState.changelists.map((l) => (l.id === target.id ? { ...l, id: 'replacement' } : l)),
        },
      }),
    );
    expect(item('Review').getAttribute('aria-selected')).toBe('false');
    invoke();
    untouched();
    fireEvent.mouseDown(item('Review'));
    invoke();
    const method = key.key === 'F2' ? 'commitEditChangelist' : 'commitSetActiveChangelist';
    expect(rpcTransport.callsOf(method).map((c) => c.params)).toEqual([
      { id: 'replacement', root: b, keys: [...reviewScope.keys, specialKey] },
    ]);
    act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
    expect(item('Peer')).toBeTruthy();
    invoke();
    const newTree = treeAt('Peer');
    newTree.focus();
    fireEvent.keyDown(newTree, key);
    expect(rpcTransport.callsOf(method)).toHaveLength(1);
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
  },
);

it('the shared F2 and Ctrl+Space routes retain the same selected file owner', async () => {
  await mount();
  rpcTransport.replies({ commitEditChangelist: undefined, commitSetActiveChangelist: undefined });
  await screen.findByText('a.txt', { selector: '.tree-row *' });
  fireEvent.mouseDown(item('a.txt'));
  const tree = item('a.txt').closest<HTMLElement>('.ui-tree')!;
  tree.focus();
  expect(document.activeElement).toBe(tree);
  fireEvent.keyDown(tree, { key: 'F2' });
  fireEvent.keyDown(tree, { key: ' ', ctrlKey: true });
  for (const method of ['commitEditChangelist', 'commitSetActiveChangelist']) {
    expect(rpcTransport.callsOf(method).map((c) => c.params)).toEqual([reviewScope]);
  }
});

const special = '[x] task.txt';
const specialKey = b + '\0' + special;
const untracked = 'other.txt';
const scopedState: CommitViewState = {
  ...state,
  changelists: state.changelists.map((l) =>
    l.id === target.id
      ? {
          ...l,
          changes: [...l.changes, { root: b, path: special, status: 'A' }],
          files: [...l.files, specialKey],
        }
      : l,
  ),
  conflicts: [{ root: b, path: 'conflict.txt', status: 'U' }],
  ignored: [{ root: b, path: 'ignored.log', status: '!' }],
  unversioned: [{ root: b, path: untracked, status: '?' }],
};
const messageBox = () => document.querySelector<HTMLTextAreaElement>('.message-box textarea')!;
const checked = (name: string) => item(name).querySelector<HTMLInputElement>('.tree-check')?.checked;
async function openScope() {
  await mount();
  act(() => rpcTransport.emitEvent('commitStateEvent', { state: scopedState }));
  fireEvent.click(within(document.querySelector('.commit-sidebar')!).getByRole('button', { name: 'Expand All' }));
  expect(checked('a.txt')).toBe(true);
  expect(checked(special)).toBe(false);
  fireEvent.input(messageBox(), { target: { value: 'unfinished draft' } });
}
function selectFiles(...paths: string[]) {
  paths.forEach((path, index) => fireEvent.mouseDown(item(path), { metaKey: index > 0 }));
  fireEvent.contextMenu(item(paths[0]));
}
function gitFiles() {
  fireEvent.click(screen.getByRole('menuitem', { name: 'Git' }));
  return within(screen.getAllByRole('menu')[1]).queryByRole('menuitem', { name: /^Commit Files?…/ });
}
function noWrites() {
  for (const verb of ['commitCommit', 'commitAddToVcs', 'commitSetIncluded', 'commitMoveToChangelist']) {
    expect(rpcTransport.callsOf(verb)).toHaveLength(0);
  }
  expect(messageBox().value).toBe('unfinished draft');
}

it.each(['Cancel', 'OK'])('B075 context New Changelist: %s acts only on selected tracked members', async (answer) => {
  await openScope();
  const pending = deferred<void>();
  rpcTransport.replies({
    commitNewChangelist: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', {
        kind: 'commit.changelist',
        dialogId: 'new-cl',
        props: {
          mode: 'new',
          name: '',
          comment: '',
          makeActive: true,
          existing: scopedState.changelists.map((l) => l.name),
        },
      });
      return pending.promise;
    },
    dialogCancel: () => pending.resolve(),
    dialogSubmit: () => {
      rpcTransport.emitEvent('commitStateEvent', {
        state: {
          ...scopedState,
          changelists: [
            ...state.changelists,
            {
              id: 'created',
              name: 'New review',
              isDefault: false,
              files: [specialKey],
              changes: [{ root: b, path: special, status: 'A' }],
            },
          ],
        },
      });
      pending.resolve();
      return { ok: true };
    },
  });
  selectFiles(special, 'ignored.log', 'conflict.txt', untracked);
  fireEvent.click(screen.getByRole('menuitem', { name: 'New Changelist…' }));
  expect(rpcTransport.callsOf('commitNewChangelist').map((c) => c.params)).toEqual([{ keys: [specialKey] }]);
  const dialog = within(await screen.findByRole('dialog', { name: 'New Changelist' }));
  const [name, comment] = dialog.getAllByRole('textbox');
  const ok = dialog.getByRole('button', { name: 'OK' }) as HTMLButtonElement;
  expect(ok.disabled).toBe(true);
  fireEvent.input(name, { target: { value: '  New review  ' } });
  fireEvent.input(comment, { target: { value: 'exact contents' } });
  fireEvent.click(dialog.getByRole('checkbox', { name: 'Set active' }));
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: answer }));
  });
  if (answer === 'OK') {
    expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
      'new-cl',
      { name: 'New review', comment: 'exact contents', makeActive: false },
    ]);
    expect(item('New review').textContent).toContain('1 file');
    expect(item('Review').textContent).toContain('1 file');
  } else {
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
    expect(rpcTransport.last('dialogCancel')?.args).toEqual(['new-cl']);
    expect(item('Review').textContent).toContain('2 files');
  }
  expect(checked('a.txt')).toBe(true);
  expect(checked(special)).toBe(false);
  noWrites();
});

it.each([false, true])(
  'B083 Git Commit File(s): wait for exact inclusion before focusing (multi=%s)',
  async (multi) => {
    await openScope();
    const pending = deferred<void>();
    rpcTransport.reply('commitSetIncludedExactly', () => pending.promise);
    fireEvent.mouseDown(item('a.txt'));
    if (multi) selectFiles(special, 'ignored.log', 'conflict.txt', untracked);
    else fireEvent.contextMenu(item(special));
    const entry = gitFiles()!;
    expect(entry.textContent).toContain(multi ? 'Commit Files…' : 'Commit File…');
    fireEvent.click(entry);
    const keys = multi ? [specialKey, b + '\0' + untracked] : [specialKey];
    expect(rpcTransport.callsOf('commitSetIncludedExactly').map((c) => c.params)).toEqual([{ keys }]);
    expect(checked('a.txt')).toBe(true);
    expect(document.activeElement).not.toBe(messageBox());
    const buttons = document.querySelectorAll<HTMLButtonElement>('.commit-buttons button:not(.action-button)');
    expect(buttons.length).toBe(2);
    buttons.forEach((button) => expect(button.disabled).toBe(true));
    fireEvent.keyDown(messageBox(), { key: 'Enter', metaKey: true });
    noWrites();
    await act(async () => {
      rpcTransport.emitEvent('commitStateEvent', { state: { ...scopedState, included: [a + '\0a.txt', ...keys] } });
      pending.resolve();
    });
    expect(checked('a.txt')).toBe(false);
    expect(checked(special)).toBe(true);
    expect(checked(untracked)).toBe(multi);
    expect(document.activeElement).toBe(messageBox());
    noWrites();
  },
);

it('B083 Git Commit File(s): conflicts/ignored alone cannot clear checks, and a refusal keeps the old selection', async () => {
  await openScope();
  selectFiles('conflict.txt', 'ignored.log');
  expect(gitFiles()).toBeNull();
  closePopup();
  expect(rpcTransport.callsOf('commitSetIncludedExactly')).toHaveLength(0);
  rpcTransport.reply('commitSetIncludedExactly', () => Promise.reject(new Error('Fixture refused')));
  selectFiles(special);
  const action = gitFiles()!;
  await act(async () => {
    fireEvent.click(action);
  });
  expect(rpcTransport.callsOf('commitSetIncludedExactly')).toHaveLength(1);
  expect(checked('a.txt')).toBe(true);
  expect(checked(special)).toBe(false);
  expect(document.activeElement).not.toBe(messageBox());
  noWrites();
});

it('B083 Git Commit Files: a late success cannot steal focus or apply B’s checks to A', async () => {
  await openScope();
  const pending = deferred<void>();
  rpcTransport.reply('commitSetIncludedExactly', () => pending.promise);
  selectFiles(special);
  fireEvent.click(gitFiles()!);
  expect(rpcTransport.callsOf('commitSetIncludedExactly')).toHaveLength(1);
  act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
  await screen.findByText('a.txt', { selector: '.tree-row *' });
  expect(item('Peer')).toBeTruthy();
  const tree = item('Peer').closest<HTMLElement>('.ui-tree')!;
  tree.focus();
  await act(async () => {
    pending.resolve();
  });
  expect(document.activeElement).toBe(tree);
  expect(checked('a.txt')).toBe(true);
  expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
});
