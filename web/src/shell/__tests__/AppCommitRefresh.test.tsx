import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { Change, CommitViewState, RepoSummary } from '../../types/bindings';
import { App } from '../App';
import rows from './commitRefresh.json';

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

const a = '/A/repo';
const b = '/B/repo';
const repos: RepoSummary[] = [a, b].map(root => ({
  root, name: 'repo', activeBranch: 'main', headShort: null, ahead: 0, behind: 0, hasTrackedChanges: true,
}));

// The host regression checks these exact rows against two real Git repositories.
function workspace(phase: keyof typeof rows): CommitViewState {
  const changes = phase === 'conflicts' ? [] : rows[phase] as Change[];
  const conflicts = phase === 'conflicts' ? rows.conflicts as Change[] : [];
  return {
    repos: repos.map(({ root, name }) => ({ root, name, branch: 'main', operation: conflicts.length ? 'merge' : 'none' })),
    changelists: [{ id: 'default', name: 'Changes', isDefault: true, changes, files: changes.map(c => c.root + '\0' + c.path) }],
    included: [], conflicts, ignored: [], shelves: [], stashes: [], unversioned: [],
    messageHistory: [], options: { author: '', signOff: false, extraMoveCommit: false }, loading: false,
    settings: {
      doubleClick: 'diff', groupByDirectory: false, groupByRepository: false,
      showDiffPreview: false, showIgnored: false, showRecycledShelves: true,
    },
  };
}

const tree = () => within(document.querySelector<HTMLElement>('.changes-tree')!);
const toolbar = (name: string) => within(document.querySelector<HTMLElement>('.changes-toolbar')!).getByRole('button', { name });
const row = (name: string) => tree().getByText(name).closest<HTMLElement>('[role="treeitem"]')!;
const calls = (method: string) => rpcTransport.callsOf(method).map(c => c.params);

async function start(state: CommitViewState) {
  rpcTransport.replies({
    appGetState: { repos, activeRepo: repos[0], recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [], appSetActiveRepo: undefined, commitReady: { state, draft: '' },
    commitIdentity: { name: 'Fixture', email: 'test@example.com', signingEnabled: false },
    commitSetSettings: undefined, commitRefresh: undefined, commitResolveConflicts: undefined, dialogClose: undefined, dialogCancel: undefined,
    logOpenTab: deferred().promise,
  });
  await act(async () => { render(<App />); });
  await screen.findByText(state.conflicts.length ? 'only-A.txt' : 'old.txt');
}

async function switchTo(root: string) {
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const other = tabs.getByRole('tab', { selected: false });
  expect(other.getAttribute('data-tip')).toBe(root);
  await act(async () => { fireEvent.click(other); });
  expect(tabs.getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(root);
}

function emit(state: CommitViewState) {
  act(() => rpcTransport.emitEvent('commitStateEvent', { state }));
}

function submenu(file: string) {
  fireEvent.contextMenu(row(file));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Git' }));
  return within(screen.getAllByRole('menu')[1]);
}

describe('Commit tree refresh and conflict routes', () => {
  it('B037: scoped View Options groups by directory and shows ignored files only after the event', async () => {
    const initial = workspace('before');
    await start(initial);
    const options = (directory: boolean, ignored: boolean) => {
      fireEvent.click(toolbar('View Options'));
      const menu = screen.getByRole('menu');
      // Each sidebar is scoped to one repository, even when two are open.
      expect(Array.from(menu.children, el => el.textContent)).toEqual(['Group By', 'Directory', 'Show', 'Ignored Files']);
      const items = within(menu).getAllByRole('menuitem');
      expect(items.map(el => !!el.querySelector('img[src*="actions/checked"]'))).toEqual([directory, ignored]);
      return items;
    };
    expect(row('old.txt').textContent).toContain('dir');
    fireEvent.click(options(false, false)[0]);
    expect(calls('commitSetSettings')).toEqual([{ groupByDirectory: true }]);
    const grouped = { ...initial, settings: { ...initial.settings, groupByDirectory: true } };
    emit(grouped);
    expect(row('dir').getAttribute('aria-expanded')).toBe('true');
    expect(row('old.txt').textContent).not.toContain('dir');
    fireEvent.click(options(true, false)[1]);
    expect(tree().queryByText('Ignored Files')).toBeNull();
    emit({ ...grouped, settings: { ...grouped.settings, showIgnored: true },
      ignored: [{ root: a, path: 'cache-A.txt', status: '!' }, { root: b, path: 'cache-B.txt', status: '!' }] });
    expect(row('Ignored Files').getAttribute('aria-expanded')).toBe('false');
    fireEvent.click(toolbar('Expand All'));
    expect(row('cache-A.txt')).toBeTruthy();
    expect(tree().queryByText('cache-B.txt')).toBeNull();
    fireEvent.click(options(true, true)[1]);
    emit(grouped);
    expect(tree().queryByText('Ignored Files')).toBeNull();
    fireEvent.click(options(true, false)[0]);
    emit(initial);
    expect(row('old.txt').textContent).toContain('dir');
    expect(calls('commitSetSettings')).toEqual([
      { groupByDirectory: true }, { showIgnored: true }, { showIgnored: false }, { groupByDirectory: false },
    ]);
  });

  it.each(['B041 toolbar', 'B082 context'])('%s: refresh replaces clean rows and preserves the other root', async entry => {
    await start(workspace('before'));
    expect(row('old.txt').getAttribute('data-tip')).toBe('Modified · dir/old.txt');
    if (entry === 'B041 toolbar') fireEvent.click(toolbar('Refresh'));
    else {
      fireEvent.contextMenu(row('old.txt'));
      fireEvent.click(screen.getByRole('menuitem', { name: 'Refresh' }));
    }
    expect(rpcTransport.callsOf('commitRefresh').map(c => c.args)).toEqual([[]]);
    if (entry === 'B082 context') await switchTo(b);
    emit(workspace('after'));
    const changed = () => {
      expect(tree().queryByText('old.txt')).toBeNull();
      expect(row('a.txt').getAttribute('data-tip')).toBe('Modified · a.txt');
      expect(row('added.txt').getAttribute('data-tip')).toBe('Added · dir/added.txt');
    };
    if (entry === 'B041 toolbar') {
      changed();
      await switchTo(b);
    }
    expect(row('old.txt').getAttribute('data-tip')).toBe('Modified · dir/old.txt');
    expect(tree().queryByText('a.txt')).toBeNull();
    expect(tree().queryByText('added.txt')).toBeNull();
    await switchTo(a);
    changed();
    expect(calls('commitRefresh')).toHaveLength(1);
  });

  it.each(['B090 submenu', 'B092 banner'])('%s: resolve only the visible conflicting repository', async entry => {
    await start(workspace('conflicts'));
    const resolve = () => entry === 'B090 submenu'
      ? submenu('a.txt').getByRole('menuitem', { name: 'Resolve Conflicts…' })
      : within(document.querySelector<HTMLElement>('.operation-banner')!).getByRole('button', { name: 'Resolve…' });
    expect(row('only-A.txt').getAttribute('data-tip')).toBe('Conflict · only-A.txt');
    expect(tree().queryByText('only-B.txt')).toBeNull();
    if (entry === 'B090 submenu') resolve();
    await switchTo(b);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(tree().queryByText('only-A.txt')).toBeNull();
    expect(row('only-B.txt').getAttribute('data-tip')).toBe('Conflict · only-B.txt');
    fireEvent.click(resolve());
    expect(calls('commitResolveConflicts')).toEqual([{ root: b }]);
    const dialogId = 'fixture-b';
    act(() => rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId, kind: 'commit.conflicts',
      props: {
        text: 'Two conflicts', yours: 'Yours', theirs: 'Theirs', status: '', busy: false,
        rows: rows.conflicts.filter(c => c.root === b).map(({ root, path }) => ({
          root, path, key: root + '\0' + path, repoName: 'repo', kind: 'text',
          yours: 'modified', theirs: 'modified', resolved: false, mergeable: true, reviewed: false,
        })),
      },
    }));
    const dialog = await screen.findByRole('dialog', { name: 'Conflicts' });
    expect(within(dialog).getByText('a.txt')).toBeTruthy();
    expect(within(dialog).getByText('only-B.txt')).toBeTruthy();
    expect(within(dialog).queryByText('only-A.txt')).toBeNull();
    fireEvent.click(within(dialog.querySelector<HTMLElement>('.dialog-south')!).getByRole('button', { name: 'Close' }));
    expect(rpcTransport.callsOf('dialogClose').map(c => c.args)).toEqual([[dialogId, null]]);
    act(() => rpcTransport.emitEvent('appDialogCloseEvent', { dialogId }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(rpcTransport.methods().filter(m => m.startsWith('dialogConflicts'))).toEqual([]);
    await switchTo(a);
    fireEvent.click(resolve());
    expect(calls('commitResolveConflicts')).toEqual([{ root: b }, { root: a }]);
    const mixed = workspace('conflicts');
    mixed.conflicts = mixed.conflicts.filter(c => c.root === b);
    mixed.changelists = workspace('before').changelists;
    emit(mixed);
    expect(screen.queryByRole('button', { name: 'Resolve…' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Continue Merge' })).toBeTruthy();
    expect(submenu('old.txt').queryByText('Resolve Conflicts…')).toBeNull();
    expect(rpcTransport.methods().filter(m => /^commit(Operation|Accept|MergeConflict|RevertResolved)/.test(m))).toEqual([]);
  });
});
