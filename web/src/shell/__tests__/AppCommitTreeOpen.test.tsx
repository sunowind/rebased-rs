import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { Change, CommitViewState, DoubleClickAction, RepoSummary } from '../../types/bindings';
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

const first: RepoSummary = {
  root: '/fixture/a/project', name: 'project', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: true,
};
const second = { ...first, root: '/fixture/b/project' };
const repos = [first, second];
const path = 'src/nested/[x] 笔记.txt';
const removed = 'src/deleted.txt';
const other = 'src/neighbor.txt';
const changes = repos.flatMap(({ root }): Change[] => [
  { root, path: other, status: 'M' }, { root, path, status: 'M' }, { root, path: removed, status: 'D' },
]);
function workspace(doubleClick: DoubleClickAction): CommitViewState {
  return {
    repos: repos.map(({ root, name }) => ({ root, name, branch: 'main', operation: 'none' })),
    changelists: [{ id: 'default', name: 'Changes', isDefault: true, changes, files: changes.map(c => c.root + '\0' + c.path) }],
    included: [first.root + '\0' + path], conflicts: [], ignored: [], shelves: [], stashes: [],
    unversioned: repos.map(({ root }) => ({ root, path: 'untracked.txt', status: '?' })),
    messageHistory: [], options: { author: '', signOff: false, extraMoveCommit: false }, loading: false,
    settings: {
      doubleClick, groupByDirectory: false, groupByRepository: false,
      showDiffPreview: false, showIgnored: false, showRecycledShelves: true,
    },
  };
}

const tree = () => document.querySelector<HTMLElement>('.changes-tree')!;
const row = (name = '[x] 笔记.txt') => within(tree()).getByText(name).closest<HTMLElement>('[role="treeitem"]')!;
const selectedRepo = () => within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', { selected: true }).getAttribute('data-tip');
const calls = (method: string) => rpcTransport.callsOf(method).map(c => c.params);
const histories = () => calls('logOpenTab').filter(p => p.mode === 'history');

async function mount(defaultAction: DoubleClickAction) {
  rpcTransport.replies({
    appGetState: { repos, activeRepo: first, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [], appSetActiveRepo: { root: second.root },
    commitReady: { state: workspace(defaultAction), draft: '' },
    commitIdentity: { name: 'Fixture', email: 'test@example.com', signingEnabled: false },
    commitSetSettings: undefined,
    // Stop at the typed host boundary, without an editor, system window or any real repository.
    logOpenTab: deferred().promise, repoReadFile: deferred().promise,
    diffGetDiff: deferred().promise, blameBlameFile: [], blameFileContent: 'fixture',
  });
  await act(async () => { render(<App />); });
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const b = await tabs.findByRole('tab', { selected: false });
  expect(b.getAttribute('data-tip')).toBe(second.root);
  await act(async () => { fireEvent.click(b); });
  expect(selectedRepo()).toBe(second.root);
  await screen.findByText('neighbor.txt');
  fireEvent.mouseDown(row('neighbor.txt'));
}

function options(checked: DoubleClickAction) {
  const tabs = within(document.querySelector<HTMLElement>('.commit-sidebar .tw-tabs')!);
  fireEvent.click(tabs.getByRole('button', { name: 'Options' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Show on Double-Click' }));
  const choices = within(screen.getAllByRole('menu')[1]).getAllByRole('menuitem');
  expect(choices.map(el => el.textContent)).toEqual(['Show Diff on Double-Click', 'Show Source on Double-Click']);
  expect(choices.map(el => !!el.querySelector('.menu-icon > *'))).toEqual([checked === 'diff', checked === 'source']);
  return { diff: choices[0], source: choices[1] };
}

function gitMenu(file = row()) {
  fireEvent.contextMenu(file);
  fireEvent.click(screen.getByRole('menuitem', { name: 'Git' }));
  return within(screen.getAllByRole('menu')[1]);
}

async function openRow(entry: 'double-click' | 'Enter', file = row()) {
  tree().focus();
  fireEvent.mouseDown(file);
  expect(file.getAttribute('aria-selected')).toBe('true');
  expect(document.activeElement).toBe(tree());
  await act(async () => {
    if (entry === 'double-click') fireEvent.dblClick(file);
    else fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
  });
}

function checkReads(action: 'diff' | 'source' | 'blame' | 'history' | 'none', root = second.root) {
  expect(calls('repoReadFile')).toEqual(action === 'source' ? [{ root, path }] : []);
  expect(calls('diffGetDiff')).toEqual(action === 'diff' ? [{ repoRoot: root, path, before: 'HEAD', after: '', context: expect.any(Number) }] : []);
  const blame = action === 'blame' ? [{ repoRoot: root, path, revision: 'HEAD' }] : [];
  expect(calls('blameBlameFile')).toEqual(blame);
  expect(calls('blameFileContent')).toEqual(blame);
  expect(histories()).toEqual(action === 'history' ? [expect.objectContaining({
    multi: false, repoRoots: [root], filters: expect.objectContaining({ paths: [path] }),
  })] : []);
  expect(rpcTransport.methods().filter(m => /^(commitOpenSource|commitShowDiff|commitSetIncluded|commitCommit|repoWriteFile|appOpenInEditor)/.test(m))).toEqual([]);
}

describe('Commit tree through the application shell', () => {
  it.each([
    { mode: 'diff', entry: 'double-click' }, { mode: 'diff', entry: 'Enter' },
    { mode: 'source', entry: 'double-click' }, { mode: 'source', entry: 'Enter' },
  ] as const)('B013–015/B024/B029: $entry honors the selected $mode setting and active clone', async ({ mode, entry }) => {
    const initial = mode === 'diff' ? 'source' : 'diff';
    await mount(initial);
    fireEvent.mouseDown(row());
    fireEvent.click(options(initial)[mode]);
    expect(calls('commitSetSettings')).toEqual([{ doubleClick: mode }]);
    act(() => rpcTransport.emitEvent('commitStateEvent', { state: workspace(mode) }));
    options(mode);
    fireEvent.keyDown(document, { key: 'Escape' });
    if (mode === 'source') {
      await openRow(entry, row('deleted.txt'));
      checkReads('none');
    }
    await openRow(entry);
    checkReads(mode);
    expect(selectedRepo()).toBe(second.root);
  });

  it.each([
    { id: 'B086', action: 'blame', label: /^Annotate with Git Blame/ },
    { id: 'B087', action: 'history', label: /^Show History/ },
    { id: 'B088', action: 'diff', label: /^Compare with Same Repository Version/ },
  ] as const)('$id: Git submenu opens only $action for the right-clicked path', async ({ action, label }) => {
    await mount('source');
    const item = gitMenu().getByRole('menuitem', { name: label });
    await act(async () => { fireEvent.click(item); });
    checkReads(action);
    expect(selectedRepo()).toBe(second.root);
  });

  it('hides single-file actions on multi-selection and history/blame on untracked files', async () => {
    await mount('source');
    fireEvent.mouseDown(row(), { metaKey: true });
    expect(within(tree()).getAllByRole('treeitem', { selected: true })).toHaveLength(2);
    const many = gitMenu();
    expect(many.queryByText('Show History')).toBeNull();
    expect(many.queryByText('Annotate with Git Blame')).toBeNull();
    expect(many.queryByText('Compare with Same Repository Version')).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.click(within(document.querySelector<HTMLElement>('.commit-sidebar')!).getByRole('button', { name: 'Expand All' }));
    const untracked = gitMenu(row('untracked.txt'));
    expect(untracked.queryByText('Show History')).toBeNull();
    expect(untracked.queryByText('Annotate with Git Blame')).toBeNull();
    checkReads('none');
  });

  it('dismisses the old Git submenu before opening the same path in another clone', async () => {
    await mount('source');
    gitMenu().getByRole('menuitem', { name: /^Show History/ });
    await act(async () => { rpcTransport.emitEvent('appActiveRepoEvent', { root: first.root }); });
    expect(selectedRepo()).toBe(first.root);
    expect(screen.queryByRole('menu')).toBeNull();
    checkReads('none');
    const item = gitMenu().getByRole('menuitem', { name: /^Show History/ });
    await act(async () => { fireEvent.click(item); });
    checkReads('history', first.root);
  });
});
