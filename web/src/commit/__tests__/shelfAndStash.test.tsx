// Shelf and Stash tabs of the Commit tool window (web/src/commit/shelfTab.tsx / stashTab.tsx):
// rendering of the shelves / stashes and their files, the empty states, the Apply / Pop and
// Unshelve / Delete / Show Diff actions (each one a routed `commit` RPC), and the multi-repository
// grouping of stashes.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Change, CommitViewSettings, CommitViewState, ShelfInfo, StashInfo } from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { FileViewer } from '../../file/FileViewer';
import { CommitSidebar } from '../commitSidebar';
import { changeKey } from '../changesTree';
import { ShelfTab } from '../shelfTab';
import { StashTab, type StashFile } from '../stashTab';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

vi.mock('../../lib/keys', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../lib/keys')>()),
  isMac: true,
}));

installDomShims();

const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

const change = (path: string, extra: Partial<Change> = {}): Change => ({ root: '/repo', path, status: 'M', ...extra });

const viewSettings = (patch: Partial<CommitViewSettings> = {}): CommitViewSettings => ({
  groupByDirectory: false,
  groupByRepository: false,
  showIgnored: true,
  doubleClick: 'diff',
  showDiffPreview: false,
  showRecycledShelves: true,
  ...patch,
});

const repoInfo = (root = '/repo', name = 'rebased') => ({
  root,
  name,
  branch: 'main',
  headHash: hash(0),
  operation: 'none' as const,
});

const commitState = (patch: Partial<CommitViewState> = {}): CommitViewState => ({
  repos: [repoInfo()],
  changelists: [],
  unversioned: [],
  ignored: [],
  conflicts: [],
  included: [],
  settings: viewSettings(),
  options: { author: '', signOff: false, extraMoveCommit: false },
  shelves: [],
  stashes: [],
  messageHistory: [],
  loading: false,
  ...patch,
});

const shelf = (patch: Partial<ShelfInfo> = {}): ShelfInfo => ({
  id: 'shelf-1',
  root: '/repo',
  name: 'login fix',
  date: 1_700_000_000,
  files: [
    { root: '/repo', path: 'src/app.ts', status: 'M' },
    { root: '/repo', path: 'src/login.ts', status: 'M' },
  ],
  ...patch,
});

const stash = (patch: Partial<StashInfo> = {}): StashInfo => ({
  index: 0,
  ref: 'stash@{0}',
  hash: hash(9),
  message: 'WIP login',
  branch: 'main',
  date: 1_700_000_000,
  root: '/repo',
  repoName: 'rebased',
  ...patch,
});

const stashFile = (path: string, extra: Partial<StashFile> = {}): StashFile => ({
  ...change(path),
  left: 'left-tree',
  right: 'right-tree',
  ...extra,
});

const treeItem = (label: string) => {
  const item = screen.getAllByRole('treeitem').find((el) => el.textContent?.includes(label));
  if (!item) throw new Error(`no tree row for "${label}"`);
  return item;
};

/** Opens the given shelf nodes through the persisted expansion state of the tab. */
const expandShelves = (...keys: string[]) =>
  rpcTransport.persistedValue('commit', 'shelfExpanded', ['recycled', ...keys]);

const renderShelf = (state: CommitViewState) => render(<ShelfTab state={state} />);

const renderStash = (
  state: CommitViewState,
  props: { onOpenFile?: (root: string, path: string, line?: number) => void } = {},
) => render(<StashTab state={state} {...props} />);

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.reply('commitStashFiles', [stashFile('src/app.ts')]);
  rpcTransport.reply('commitShelfDiff', undefined);
  rpcTransport.reply('commitSetSettings', undefined);
});

afterEach(() => {
  cleanup();
});

describe('ShelfTab', () => {
  it('hints that nothing is shelved yet', () => {
    renderShelf(commitState());
    expect(screen.getByText('No shelved changes')).toBeTruthy();
    expect(screen.getByText('Use Shelve Changes in the Commit tab to put changes aside')).toBeTruthy();
  });

  it('renders the shelves with their files and file count', () => {
    renderShelf(commitState({ shelves: [shelf()] }));
    // The count is the tooltip; the hint column shows the shelving date.
    expect(treeItem('login fix').getAttribute('data-tip')).toBe('2 files');
    expect(treeItem('login fix').textContent).not.toContain('app.ts');
    expandShelves('shelf:shelf-1');
    cleanup();
    renderShelf(commitState({ shelves: [shelf()] }));
    expect(treeItem('app.ts')).toBeTruthy();
    expect(treeItem('login.ts')).toBeTruthy();
  });

  it('shows the deleted shelves in "Recently Deleted" and hides them with the setting off', () => {
    const state = commitState({ shelves: [shelf(), shelf({ id: 'gone', name: 'old shelf', deleted: true })] });
    const { unmount } = renderShelf(state);
    expect(treeItem('Recently Deleted').textContent).toContain('1 changelist');
    unmount();

    renderShelf(commitState({ shelves: state.shelves, settings: viewSettings({ showRecycledShelves: false }) }));
    expect(screen.queryByText('Recently Deleted')).toBeNull();
    expect(screen.queryByText('old shelf')).toBeNull();
  });

  it('unshelves the selected shelf silently', async () => {
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.mouseDown(treeItem('login fix'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Unshelve Silently' }));
    });
    expect(rpcTransport.paramsOf('commitUnshelveSilently')).toEqual({ ids: ['shelf-1'] });
  });

  it('unshelves only the selected files of a shelf', async () => {
    expandShelves('shelf:shelf-1');
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.mouseDown(treeItem('app.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Unshelve Silently' }));
    });
    expect(rpcTransport.paramsOf('commitUnshelveSilently')).toEqual({ ids: ['shelf-1'], paths: ['src/app.ts'] });
  });

  it('routes Shelf Create and Copy Patch context actions with the exact file scope or no subset for the shelf', async () => {
    rpcTransport.replies({ commitShelfCreatePatch: undefined, commitShelfCopyPatch: undefined });
    expandShelves('shelf:shelf-1');
    renderShelf(commitState({ shelves: [shelf()] }));
    for (const [name, method] of [
      ['Create Patch…', 'commitShelfCreatePatch'],
      ['Copy as Patch to Clipboard', 'commitShelfCopyPatch'],
    ] as const) {
      fireEvent.contextMenu(treeItem('app.ts'));
      await act(async () => {
        fireEvent.click(screen.getByRole('menuitem', { name }));
      });
      expect(rpcTransport.paramsOf(method)).toEqual({ id: 'shelf-1', paths: ['src/app.ts'] });
      fireEvent.contextMenu(treeItem('login fix'));
      await act(async () => {
        fireEvent.click(screen.getByRole('menuitem', { name }));
      });
      expect(JSON.parse(JSON.stringify(rpcTransport.paramsOf(method)))).toEqual({ id: 'shelf-1' });
    }
  });

  it('opens Unshelve with only the selected shelf file from the context menu or shortcut', async () => {
    expandShelves('shelf:shelf-1');
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.contextMenu(treeItem('app.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /^Unshelve…/ }));
    });
    expect(rpcTransport.paramsOf('commitUnshelve')).toEqual({ id: 'shelf-1', paths: ['src/app.ts'] });

    fireEvent.mouseDown(treeItem('login.ts'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'u', metaKey: true, shiftKey: true });
    await waitFor(() => expect(rpcTransport.callsOf('commitUnshelve')).toHaveLength(2));
    expect(rpcTransport.last('commitUnshelve')?.params).toEqual({ id: 'shelf-1', paths: ['src/login.ts'] });
  });

  it('B156: Ctrl+Shift+U opens only one visible shelf or file scope, never a cross-shelf selection', async () => {
    const second = shelf({ id: 'second', name: 'other shelf', files: [change('only-second.ts')] });
    expandShelves('shelf:shelf-1', 'shelf:second');
    rpcTransport.reply('commitUnshelve', undefined);
    renderShelf(commitState({ shelves: [shelf(), second] }));
    const open = () => fireEvent.keyDown(screen.getByRole('tree'), { key: 'U', ctrlKey: true, shiftKey: true });
    fireEvent.mouseDown(treeItem('app.ts'));
    fireEvent.mouseDown(treeItem('only-second.ts'), { ctrlKey: true });
    open();
    fireEvent.mouseDown(treeItem('login fix'));
    fireEvent.mouseDown(treeItem('other shelf'), { ctrlKey: true });
    open();
    expect(rpcTransport.callsOf('commitUnshelve')).toHaveLength(0);
    fireEvent.mouseDown(treeItem('other shelf'));
    open();
    fireEvent.mouseDown(treeItem('login.ts'));
    open();
    expect(rpcTransport.callsOf('commitUnshelve').map((c) => c.params)).toEqual([
      { id: second.id },
      { id: 'shelf-1', paths: ['src/login.ts'] },
    ]);
    expect(rpcTransport.callsOf('commitUnshelveSilently')).toHaveLength(0);
  });

  it('shows the diff of the first selected file', async () => {
    expandShelves('shelf:shelf-1');
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.mouseDown(treeItem('login.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Show Diff' }));
    });
    expect(rpcTransport.paramsOf('commitShelfDiff')).toEqual({ id: 'shelf-1', path: 'src/login.ts' });
  });

  it('B162: compares the context-clicked shelf file with local rather than showing its stored diff', async () => {
    expandShelves('shelf:shelf-1');
    rpcTransport.reply('commitShelfCompareWithLocal', undefined);
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.mouseDown(treeItem('app.ts'));
    fireEvent.contextMenu(treeItem('login.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Compare with Local' }));
    });
    expect(rpcTransport.paramsOf('commitShelfCompareWithLocal')).toEqual({ id: 'shelf-1', path: 'src/login.ts' });
    expect(rpcTransport.callsOf('commitShelfDiff')).toHaveLength(0);
  });

  it('B161: Show Diff from the shelf context menu opens the stored diff for the selected file', async () => {
    expandShelves('shelf:shelf-1');
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.contextMenu(treeItem('login.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /^Show Diff/ }));
    });
    expect(rpcTransport.paramsOf('commitShelfDiff')).toEqual({ id: 'shelf-1', path: 'src/login.ts' });
    expect(rpcTransport.callsOf('commitShelfCompareWithLocal')).toHaveLength(0);
  });

  it('deletes the selected shelf with the Delete key', async () => {
    renderShelf(commitState({ shelves: [shelf()] }));
    fireEvent.mouseDown(treeItem('login fix'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'Delete' });
    await waitFor(() => expect(rpcTransport.callsOf('commitDeleteShelves')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitDeleteShelves')).toEqual({ ids: ['shelf-1'] });
  });

  it('B160: Restore only targets explicitly selected deleted shelves, not a file or a live neighbor', async () => {
    expandShelves('shelf:gone');
    rpcTransport.reply('commitRestoreShelves', undefined);
    renderShelf(commitState({ shelves: [shelf(), shelf({ id: 'gone', name: 'old shelf', deleted: true })] }));
    fireEvent.contextMenu(treeItem('login.ts'));
    const restore = screen.queryByRole('menuitem', { name: 'Restore' });
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(restore).toBeNull();
    fireEvent.mouseDown(treeItem('login fix'));
    fireEvent.mouseDown(treeItem('old shelf'), { ctrlKey: true });
    fireEvent.contextMenu(treeItem('old shelf'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Restore' }));
    });
    expect(rpcTransport.callsOf('commitRestoreShelves').map((c) => c.params)).toEqual([{ ids: ['gone'] }]);
    expect(rpcTransport.callsOf('commitUnshelve')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitUnshelveSilently')).toHaveLength(0);
  });

  it('toggles the directory grouping from the view options', async () => {
    renderShelf(commitState({ shelves: [shelf()] }));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Directory' }));
    });
    expect(rpcTransport.paramsOf('commitSetSettings')).toEqual({ groupByDirectory: true });
  });
});

describe('StashTab', () => {
  it('hints that nothing is stashed and offers to stash the changes', async () => {
    renderStash(commitState());
    expect(screen.getByText('No stashes or shelves added.')).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Stash Changes…' }));
    });
    expect(rpcTransport.callsOf('commitStashChanges')).toHaveLength(1);
  });

  it('renders the stash list and the files of the first stash', async () => {
    renderStash(commitState({ stashes: [stash()] }));
    expect(treeItem('WIP login').textContent).toContain('WIP login');
    await waitFor(() => expect(treeItem('app.ts')).toBeTruthy());
    expect(rpcTransport.paramsOf('commitStashFiles')).toEqual({ root: '/repo', ref: hash(9) });
  });

  it('shows a spinner while the stash files load and "No changes" for an empty stash', async () => {
    rpcTransport.reply('commitStashFiles', []);
    const { container } = renderStash(commitState({ stashes: [stash()] }));
    expect(container.querySelector('.ui-spinner')).toBeTruthy();
    await waitFor(() => expect(container.textContent).toContain('No changes'));
  });

  it('loads the files of the selected stash', async () => {
    rpcTransport.reply('commitStashFiles', ({ ref: h }: Record<string, unknown>) =>
      h === hash(8) ? [stashFile('src/other.ts')] : [stashFile('src/app.ts')],
    );
    renderStash(
      commitState({
        stashes: [stash(), stash({ index: 1, ref: 'stash@{1}', hash: hash(8), message: 'second stash' })],
      }),
    );
    await waitFor(() => expect(treeItem('app.ts')).toBeTruthy());
    fireEvent.mouseDown(treeItem('second stash'));
    await waitFor(() => expect(treeItem('other.ts')).toBeTruthy());
    expect(rpcTransport.last('commitStashFiles')?.params).toEqual({ root: '/repo', ref: hash(8) });
  });

  it.each(['double click', 'Ctrl+D', 'context Show Diff', 'context Compare with Local'] as const)(
    'opens the requested stash row first file even while its files are pending (%s)',
    async (entry) => {
      const a = stash({ root: '/a', message: 'stash A' });
      // Equal SHA in separate clones is possible, but a diff still belongs to the chosen root.
      const b = stash({ root: '/b', message: 'stash B', hash: entry === 'Ctrl+D' ? a.hash : hash(8) });
      const firstA = stashFile('src/first.ts', { root: a.root, left: `${a.hash}^1`, right: a.hash });
      const firstB = stashFile('src/first.ts', { root: b.root, left: `${b.hash}^1`, right: b.hash });
      const pending = deferred<StashFile[]>();
      rpcTransport.reply('commitStashFiles', ({ root }: Record<string, unknown>) =>
        root === b.root ? pending.promise : [firstA],
      );
      rpcTransport.reply('commitStashDiff', undefined);
      renderStash(commitState({ repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')], stashes: [a, b] }));
      await waitFor(() => expect(treeItem('first.ts')).toBeTruthy());

      if (entry === 'double click') {
        // Preact's testing-library compatibility helper uses its own event
        // aliases; dispatch the native event the shared Tree listens for.
        fireEvent(treeItem('stash B'), new MouseEvent('dblclick', { bubbles: true }));
      }
      if (entry === 'Ctrl+D') {
        fireEvent.mouseDown(treeItem('stash B'));
        fireEvent.keyDown(screen.getAllByRole('tree')[0], { key: 'd', ctrlKey: true });
      }
      if (entry === 'context Compare with Local') {
        fireEvent.contextMenu(treeItem('stash B'));
        fireEvent.click(screen.getByRole('menuitem', { name: 'Compare with Local' }));
      }
      if (entry === 'context Show Diff') {
        fireEvent.contextMenu(treeItem('stash B'));
        fireEvent.click(screen.getByRole('menuitem', { name: /^Show Diff/ }));
      }
      expect(rpcTransport.callsOf('commitStashDiff')).toHaveLength(0);
      await act(async () => {
        pending.resolve([firstB, { ...firstB, path: 'src/second.ts' }]);
      });
      await waitFor(() => expect(rpcTransport.callsOf('commitStashDiff')).toHaveLength(1));
      expect(rpcTransport.paramsOf('commitStashDiff')).toEqual({
        file: firstB,
        ...(entry === 'context Compare with Local' ? { withLocal: 'after' } : {}),
      });
      expect(rpcTransport.last('commitStashFiles')?.params).toEqual({ root: b.root, ref: b.hash });
    },
  );

  it('does not open a pending diff after the requested stash disappears', async () => {
    const a = stash({ root: '/a', message: 'stash A' });
    const b = stash({ root: '/b', message: 'stash B', hash: hash(8) });
    const pending = deferred<StashFile[]>();
    rpcTransport.reply('commitStashFiles', ({ root }: Record<string, unknown>) =>
      root === b.root ? pending.promise : [stashFile('a.txt', { root: a.root })],
    );
    rpcTransport.reply('commitStashDiff', undefined);
    const state = commitState({ repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')], stashes: [a, b] });
    const { rerender } = renderStash(state);
    await waitFor(() => expect(treeItem('a.txt')).toBeTruthy());
    fireEvent(treeItem('stash B'), new MouseEvent('dblclick', { bubbles: true }));
    expect(rpcTransport.last('commitStashFiles')?.params).toEqual({ root: b.root, ref: b.hash });
    rerender(<StashTab state={{ ...state, stashes: [a] }} />);
    await act(async () => {
      pending.resolve([stashFile('b.txt', { root: b.root })]);
    });
    expect(rpcTransport.callsOf('commitStashDiff')).toHaveLength(0);
  });

  it.each([
    ['file double click', undefined],
    ['file Ctrl+D', undefined],
    ['Show Diff', undefined],
    ['Compare with Local', 'after'],
    ['Compare Before with Local', 'before'],
  ] as const)('opens the non-first file with the exact captured stash sides (%s)', async (entry, withLocal) => {
    const a = stash({ root: '/a', message: 'stash A' });
    const b = stash({ root: '/b', message: 'stash B', hash: hash(8) });
    const sharedPath = 'src/selected.ts';
    const firstB = stashFile('src/first.ts', { root: b.root, left: `${b.hash}^1`, right: b.hash });
    const selectedB = stashFile(sharedPath, { root: b.root, left: `${b.hash}^1`, right: b.hash });
    rpcTransport.reply('commitStashFiles', ({ root }: Record<string, unknown>) =>
      root === b.root
        ? [firstB, selectedB]
        : [stashFile(sharedPath, { root: a.root, left: `${a.hash}^1`, right: a.hash })],
    );
    rpcTransport.reply('commitStashDiff', undefined);
    renderStash(commitState({ repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')], stashes: [a, b] }));
    await waitFor(() => expect(treeItem('selected.ts')).toBeTruthy());
    fireEvent.mouseDown(treeItem('stash B'));
    await waitFor(() => expect(treeItem('first.ts')).toBeTruthy());
    const target = treeItem('selected.ts');
    if (entry === 'file double click') {
      fireEvent(target, new MouseEvent('dblclick', { bubbles: true }));
    } else if (entry === 'file Ctrl+D') {
      fireEvent.mouseDown(target);
      fireEvent.keyDown(screen.getAllByRole('tree')[1], { key: 'd', ctrlKey: true });
    } else {
      fireEvent.contextMenu(target);
      fireEvent.click(screen.getByRole('menuitem', { name: new RegExp(`^${entry}`) }));
    }
    await waitFor(() => expect(rpcTransport.callsOf('commitStashDiff')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitStashDiff')).toEqual({
      file: selectedB,
      ...(withLocal ? { withLocal } : {}),
    });
  });

  it('applies and pops the selected stash from the buttons', async () => {
    renderStash(commitState({ stashes: [stash()] }));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    });
    expect(rpcTransport.paramsOf('commitStashApply')).toEqual({ root: '/repo', ref: hash(9), pop: false });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Pop' }));
    });
    expect(rpcTransport.paramsOf('commitStashApply')).toEqual({ root: '/repo', ref: hash(9), pop: true });
  });

  it('drops a stash with the Delete key and applies it with Cmd+Enter', async () => {
    renderStash(commitState({ stashes: [stash()] }));
    fireEvent.mouseDown(treeItem('WIP login'));
    fireEvent.keyDown(screen.getAllByRole('tree')[0], { key: 'Delete' });
    await waitFor(() => expect(rpcTransport.callsOf('commitStashDrop')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitStashDrop')).toEqual({ root: '/repo', ref: hash(9) });

    fireEvent.keyDown(screen.getAllByRole('tree')[0], { key: 'Enter', metaKey: true });
    await waitFor(() => expect(rpcTransport.callsOf('commitStashApply')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitStashApply')).toEqual({ root: '/repo', ref: hash(9), pop: false });
  });

  it.each(['Ctrl+Enter', 'context Pop', 'context Apply'] as const)(
    'binds %s to the selected stash OID and originating repository',
    async (entry) => {
      const a = stash({ root: '/a', message: 'target stash' });
      const b = stash({ root: '/b', message: 'same ordinal in other repo', hash: hash(8) });
      const state = commitState({ repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')], stashes: [a, b] });
      const { rerender } = render(<StashTab state={state} activeRoot="/b" />);
      if (entry === 'Ctrl+Enter') {
        fireEvent.mouseDown(treeItem(a.message));
        fireEvent.keyDown(screen.getAllByRole('tree')[0], { key: 'Enter', ctrlKey: true });
      } else {
        fireEvent.contextMenu(treeItem(a.message));
        const newer = { ...a, hash: hash(7), message: 'new stash occupies old position' };
        rerender(
          <StashTab state={{ ...state, stashes: [newer, { ...a, ref: 'stash@{1}', index: 1 }, b] }} activeRoot="/b" />,
        );
        await act(async () => {
          fireEvent.click(screen.getByRole('menuitem', { name: entry === 'context Pop' ? 'Pop' : 'Apply' }));
        });
      }
      expect(rpcTransport.paramsOf('commitStashApply')).toEqual({
        root: a.root,
        ref: a.hash,
        pop: entry === 'context Pop',
      });
    },
  );

  it('opens Unstash for the captured stash hash after an ordinal reshuffle', async () => {
    const selected = stash({ root: '/a/project', message: 'original target' });
    const other = stash({ root: '/b/project', message: 'other root', hash: hash(8) });
    const newer = { ...selected, hash: hash(7), message: 'new occupant' };
    const state = commitState({
      repos: [repoInfo('/a/project', 'project'), repoInfo('/b/project', 'project')],
      stashes: [selected, other],
    });
    rpcTransport.reply('commitUnstashAs', undefined);
    const { rerender } = render(<StashTab state={state} activeRoot="/b/project" />);
    fireEvent.contextMenu(treeItem(selected.message));
    rerender(
      <StashTab
        state={{ ...state, stashes: [newer, { ...selected, ref: 'stash@{1}', index: 1 }, other] }}
        activeRoot="/b/project"
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Unstash…' }));
    });
    expect(rpcTransport.paramsOf('commitUnstashAs')).toEqual({ root: '/a/project', ref: selected.hash });
    expect(rpcTransport.callsOf('commitStashApply')).toHaveLength(0);
  });

  it('B191/B198: compare the first item, edit the clicked renamed file at its working-tree path, refuse deleted or vanished rows', async () => {
    const a = stash({ root: '/a/project', message: 'stash A' });
    const b = stash({ root: '/b/project', message: 'stash B' });
    const first = stashFile('first.txt', { root: b.root, left: b.hash + '^1', right: b.hash });
    const renamed = { ...first, path: 'new.txt', oldPath: 'old.txt', status: 'R' as const };
    const state = commitState({ repos: [repoInfo(a.root), repoInfo(b.root)], stashes: [a, b] });
    rpcTransport.replies({
      commitStashFiles: ({ root }: Record<string, unknown>) =>
        root === b.root
          ? [first, renamed, { ...first, path: 'gone.txt', status: 'D' }]
          : [{ ...renamed, root: a.root }],
      commitStashDiff: undefined,
      repoReadFile: {
        root: b.root,
        path: renamed.path,
        kind: 'text',
        content: 'working tree B',
        size: 14,
        readonly: false,
        mtimeMs: 9,
      },
    });
    const onOpenFile = vi.fn((root: string, path: string) => {
      render(<FileViewer root={root} path={path} />);
    });
    const { rerender } = renderStash(state, { onOpenFile });
    await screen.findByText('new.txt');
    fireEvent.mouseDown(treeItem('stash B'));
    await screen.findByText('first.txt');
    fireEvent.mouseDown(treeItem('new.txt'));
    fireEvent.contextMenu(treeItem('stash B'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Compare with Local' }));
    });
    expect(rpcTransport.paramsOf('commitStashDiff')).toEqual({ file: first, withLocal: 'after' });
    const edit = () => screen.getByRole('menuitem', { name: /^Edit Source/ });
    fireEvent.contextMenu(treeItem('gone.txt'));
    expect(edit().getAttribute('aria-disabled')).toBe('true');
    fireEvent.click(edit());
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onOpenFile).not.toHaveBeenCalled();

    fireEvent.mouseDown(treeItem('first.txt'));
    fireEvent.contextMenu(treeItem('new.txt'));
    rerender(
      <StashTab state={{ ...state, stashes: [a, { ...b, ref: 'stash@{1}', index: 1 }] }} onOpenFile={onOpenFile} />,
    );
    await act(async () => {
      fireEvent.click(edit());
    });
    await waitFor(() => expect(document.querySelector('.cm-content')?.textContent).toBe('working tree B'));
    expect(onOpenFile.mock.calls).toEqual([[b.root, renamed.path]]);
    expect(rpcTransport.paramsOf('repoReadFile')).toEqual({ root: b.root, path: renamed.path });

    fireEvent.contextMenu(treeItem('new.txt'));
    rerender(<StashTab state={{ ...state, stashes: [a, { ...b, hash: hash(11) }] }} onOpenFile={onOpenFile} />);
    await act(async () => {
      fireEvent.click(edit());
    });
    expect(onOpenFile).toHaveBeenCalledTimes(1);
    expect(rpcTransport.callsOf('commitOpenSource')).toHaveLength(0);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
  });

  it('B191/B198: does not substitute the first selected row for an ambiguous multi-selection', async () => {
    const a = stash({ message: 'first stash' });
    const b = stash({ message: 'second stash', hash: hash(8) });
    const onOpenFile = vi.fn();
    rpcTransport.reply('commitStashFiles', [stashFile('a.txt'), stashFile('z.txt')]);
    renderStash(commitState({ stashes: [a, b] }), { onOpenFile });
    await screen.findByText('a.txt');
    for (const [first, second, name] of [
      ['a.txt', 'z.txt', /^Edit Source/],
      [a.message, b.message, /^Compare with Local/],
    ] as const) {
      fireEvent.mouseDown(treeItem(first));
      fireEvent.mouseDown(treeItem(second), { ctrlKey: true });
      fireEvent.contextMenu(treeItem(second));
      const entry = screen.getByRole('menuitem', { name });
      const disabled = entry.getAttribute('aria-disabled');
      await act(async () => {
        fireEvent.click(entry);
      });
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(disabled).toBe('true');
    }
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(rpcTransport.callsOf('commitStashDiff')).toHaveLength(0);
  });

  it('B198: refuses an unverified stash row even if the visible list has not refreshed yet', async () => {
    const selected = stash();
    const onOpenFile = vi.fn();
    renderStash(commitState({ stashes: [selected] }), { onOpenFile });
    await screen.findByText('app.ts');
    rpcTransport.reply('commitStashFiles', () => {
      throw new Error('stash no longer exists');
    });
    fireEvent.contextMenu(treeItem('app.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /^Edit Source/ }));
    });
    expect(rpcTransport.last('commitStashFiles')?.params).toEqual({ root: selected.root, ref: selected.hash });
    expect(screen.getByRole('alert').textContent).toMatch(/verify the selected stash/);
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(rpcTransport.callsOf('commitOpenSource')).toHaveLength(0);
  });

  it('shows the diff of a stash file and edits it in the built-in viewer on F4', async () => {
    const onOpenFile = vi.fn();
    renderStash(commitState({ stashes: [stash()] }), { onOpenFile });
    await waitFor(() => expect(treeItem('app.ts')).toBeTruthy());
    fireEvent.mouseDown(treeItem('app.ts'));
    fireEvent.keyDown(screen.getAllByRole('tree')[1], { key: 'F4' });
    await waitFor(() => expect(onOpenFile).toHaveBeenCalledWith('/repo', 'src/app.ts'));
  });

  it('does not open a deleted file in the viewer', async () => {
    rpcTransport.reply('commitStashFiles', [stashFile('src/gone.ts', { status: 'D' })]);
    const onOpenFile = vi.fn();
    renderStash(commitState({ stashes: [stash()] }), { onOpenFile });
    await waitFor(() => expect(treeItem('gone.ts')).toBeTruthy());
    fireEvent.mouseDown(treeItem('gone.ts'));
    fireEvent.keyDown(screen.getAllByRole('tree')[1], { key: 'F4' });
    expect(onOpenFile).not.toHaveBeenCalled();
  });

  it('groups the stashes by repository in a multi-root project', async () => {
    renderStash(
      commitState({
        repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')],
        stashes: [
          stash({ root: '/a' }),
          stash({ index: 1, ref: 'stash@{1}', hash: hash(8), message: 'beta work', root: '/b' }),
        ],
      }),
    );
    expect(treeItem('alpha')).toBeTruthy();
    expect(treeItem('beta')).toBeTruthy();
    expect(within(treeItem('beta')).getByText('beta')).toBeTruthy();
  });

  it('routes macOS Backspace to the selected immutable stash in its actual repository', async () => {
    const a = stash({ root: '/a', message: 'selected stash' });
    const b = stash({ root: '/b', message: 'other stash', hash: hash(8) });
    render(
      <StashTab
        activeRoot="/b"
        state={commitState({
          repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')],
          stashes: [a, b],
        })}
      />,
    );
    fireEvent.mouseDown(treeItem(a.message));
    await act(async () => {
      fireEvent.keyDown(screen.getAllByRole('tree')[0], { key: 'Backspace' });
    });
    expect(rpcTransport.paramsOf('commitStashDrop')).toEqual({ root: '/a', ref: a.hash });
  });

  it('uses the context row root for Clear instead of the active repository', async () => {
    const a = stash({ root: '/a', message: 'selected stash' });
    const b = stash({ root: '/b', message: 'other stash', hash: hash(8) });
    render(
      <StashTab
        activeRoot="/b"
        state={commitState({
          repos: [repoInfo('/a', 'alpha'), repoInfo('/b', 'beta')],
          stashes: [a, b],
        })}
      />,
    );
    fireEvent.contextMenu(treeItem(a.message));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Clear Stashes in alpha' }));
    });
    expect(rpcTransport.paramsOf('commitStashClear')).toEqual({ root: '/a' });
  });

  it('offers Pop / Apply / Drop from the stash context menu', async () => {
    renderStash(commitState({ stashes: [stash()] }));
    fireEvent.contextMenu(treeItem('WIP login'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Drop' }));
    });
    expect(rpcTransport.paramsOf('commitStashDrop')).toEqual({ root: '/repo', ref: hash(9) });
  });
});

describe('CommitSidebar repository switches', () => {
  it('scopes changes, drafts and submitted keys even after a workspace refresh', async () => {
    const a = change('a.txt');
    const b = change('b.txt', { root: '/repo-copy' });
    const included = [changeKey(a), changeKey(b)];
    const state = commitState({
      repos: [repoInfo(), repoInfo(b.root, 'copy')],
      changelists: [{ id: 'default', isDefault: true, name: 'Changes', files: included, changes: [a, b] }],
      unversioned: [change('new.txt', { status: '?' })],
      included,
    });
    rpcTransport.reply('commitReady', { state, draft: 'legacy' }).reply('commitCommit', { ok: true });
    const { rerender } = render(<CommitSidebar activeRoot={a.root} />);
    const message = () => screen.getByLabelText('Commit Message') as HTMLTextAreaElement;
    await screen.findByText('a.txt');
    expect(message().value).toBe('legacy');
    expect(screen.getByText('Commit', { selector: '.tw-tab' }).textContent).toBe('Commit2');
    fireEvent.input(message(), { target: { value: 'draft A' } });
    rerender(<CommitSidebar activeRoot={b.root} />);
    act(() => rpcTransport.emitEvent('commitStateEvent', { state }));
    expect(screen.queryByText('a.txt')).toBeNull();
    expect(screen.getByText('b.txt')).toBeTruthy();
    expect(screen.getByText('Commit', { selector: '.tw-tab' }).textContent).toBe('Commit1');
    expect(message().value).toBe('');
    fireEvent.input(message(), { target: { value: 'only B' } });
    await act(async () => {
      fireEvent.keyDown(message(), { key: 'Enter', metaKey: true });
    });
    expect(rpcTransport.paramsOf('commitCommit').keys).toEqual([changeKey(b)]);
    rerender(<CommitSidebar activeRoot={a.root} />);
    expect(message().value).toBe('draft A');
  });

  it('B165: Shelf Import follows the displayed clone, closing stale menus when switching roots', async () => {
    const [a, b] = ['/fixtures/a/project', '/fixtures/b/project'];
    const state = commitState({
      repos: [repoInfo(a, 'project'), repoInfo(b, 'project')],
      shelves: [a, b].map((root) =>
        shelf({ id: root, root, name: 'same shelf', files: [{ root, path: 'target.txt', status: 'M' }] }),
      ),
    });
    rpcTransport.replies({ commitReady: { state, draft: '' }, commitImportPatches: null });
    const panel = (activeRoot: string) => <CommitSidebar activeRoot={activeRoot} initialTab="shelf" />;
    const { rerender } = render(panel(a));
    await waitFor(() => expect(treeItem('same shelf')).toBeTruthy());
    const open = () => {
      fireEvent.contextMenu(treeItem('same shelf'));
      return screen.getByRole('menuitem', { name: 'Import Patches…' });
    };
    const old = open();
    rerender(panel(b));
    expect(old.isConnected).toBe(false);
    expect(rpcTransport.callsOf('commitImportPatches')).toHaveLength(0);
    await act(async () => {
      fireEvent.click(open());
    });
    expect(rpcTransport.callsOf('commitImportPatches').map((c) => c.params)).toEqual([{ root: b }]);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(treeItem('same shelf')).toBeTruthy();
    expect(rpcTransport.callsOf('commitUnshelve')).toHaveLength(0);
  });

  it('scopes stash content and offers stash creation whether or not the current repo has stashes', async () => {
    const state = commitState({
      repos: [repoInfo(), repoInfo('/other', 'other')],
      shelves: [shelf(), shelf({ root: '/other', id: 'other', name: 'other shelf' })],
      stashes: [stash()],
    });
    rpcTransport.reply('commitReady', { state, draft: '' });
    const { rerender } = render(<CommitSidebar activeRoot="/repo" initialTab="shelf" />);
    await waitFor(() => expect(treeItem('login fix')).toBeTruthy());
    const sidebar = () => document.querySelector('.commit-sidebar')!.textContent!;
    expect(sidebar()).not.toContain('other shelf');
    rerender(<CommitSidebar activeRoot="/other" />);
    expect(sidebar()).toContain('other shelf');
    expect(sidebar()).not.toContain('login fix');
    fireEvent.click(screen.getByText('Stash'));
    expect(screen.getByText('No stashes or shelves added.')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Stash Changes…' }));
    await waitFor(() => expect(rpcTransport.callsOf('commitStashChanges')).toHaveLength(1));
    expect(rpcTransport.last('commitStashChanges')?.params).toEqual({ root: '/other' });

    rerender(<CommitSidebar activeRoot="/repo" />);
    await waitFor(() => expect(sidebar()).toContain('WIP login'));
    fireEvent.click(screen.getByRole('button', { name: 'Stash Changes…' }));
    await waitFor(() => expect(rpcTransport.callsOf('commitStashChanges')).toHaveLength(2));
    expect(rpcTransport.last('commitStashChanges')?.params).toEqual({ root: '/repo' });

    rerender(<CommitSidebar activeRoot="/other" />);
    expect(sidebar()).not.toContain('WIP login');
    expect(screen.getByText('No stashes or shelves added.')).toBeTruthy();
  });
});
