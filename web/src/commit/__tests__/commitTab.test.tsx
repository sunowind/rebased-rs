// Commit tab of the Commit sidebar (web/src/commit/commitTab.tsx + commitPanel.tsx): the changes
// tree with its tri-state checkboxes and the `setIncluded` round trip, the conflict / ongoing
// operation banners, the Show Diff Preview / Edit Source hand-offs to the shell, and the commit
// message panel (amend target, host-side validation of an empty message, clearing after success).

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Change, CommitViewSettings, CommitViewState } from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { CommitTab } from '../commitTab';
import { CommitSidebar } from '../commitSidebar';
import { changeKey } from '../changesTree';
import * as keys from '../../lib/keys';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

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

const repoInfo = { root: '/repo', name: 'rebased', branch: 'main', headHash: hash(0), operation: 'none' as const };

const commitState = (patch: Partial<CommitViewState> = {}): CommitViewState => {
  const tracked = change('src/app.ts');
  return {
    repos: [repoInfo],
    changelists: [
      { id: 'default', name: 'Default Changelist', isDefault: true, files: [changeKey(tracked)], changes: [tracked] },
    ],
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
  };
};

const treeItem = (label: string) => {
  const item = screen.getAllByRole('treeitem').find((el) => el.textContent?.includes(label));
  if (!item) throw new Error(`no tree row for "${label}"`);
  return item;
};

const checkbox = (label: string) => treeItem(label).querySelector<HTMLInputElement>('input.tree-check')!;

const renderTab = (state: CommitViewState, props: Partial<Parameters<typeof CommitTab>[0]> = {}) =>
  render(<CommitTab state={state} {...props} />);

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.reply('commitIdentity', { name: 'Jane Doe', email: 'jane@example.com', signingEnabled: false });
  rpcTransport.reply('commitCommit', { ok: true });
  rpcTransport.reply('commitAmendMessage', 'Previous commit subject');
});

afterEach(() => {
  cleanup();
});

describe('CommitSidebar: source groups and view options', () => {
  const staged = change('src/nested/staged.txt', { status: 'A', index: 'A', workTree: 'M' });
  const tracked = change('src/nested/file.txt');
  const other = { ...staged, root: '/other' };
  const untracked = change('new.txt', { status: '?' });
  const ignored = change('ignored.bin', { status: '!' });
  const list = 'Default Changelist';
  const groups = [list, 'Unversioned Files', 'Ignored Files', 'Merge Conflicts'];
  const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
  const toggle = (name: string) => fireEvent.click(treeItem(name).querySelector('.chevron')!);

  async function mount() {
    const changes = [other, staged, tracked];
    const state = commitState({
      repos: [repoInfo, { ...repoInfo, root: other.root }],
      changelists: [{ id: 'default', name: list, isDefault: true, files: changes.map(changeKey), changes }],
      included: [other, staged, untracked].map(changeKey),
      unversioned: [untracked],
      ignored: [ignored],
      conflicts: [change('conflict.txt', { status: 'U' })],
    });
    rpcTransport.replies({ commitReady: { state, draft: '' }, commitSetIncluded: null, commitSetSettings: null });
    const onPreviewDiff = vi.fn();
    render(<CommitSidebar activeRoot={repoInfo.root} onPreviewDiff={onPreviewDiff} />);
    await screen.findByText('staged.txt');
    click('Expand All');
    return { state, onPreviewDiff };
  }

  it('folds each source independently, then collapses and restores all groups without touching checks', async () => {
    await mount();
    const initialChecks = () => {
      expect(checkbox(list).indeterminate).toBe(true);
      expect(checkbox('staged.txt').checked).toBe(true);
      expect(checkbox('file.txt').checked).toBe(false);
      expect(checkbox('new.txt').checked).toBe(true);
      expect(checkbox('ignored.bin')).toBeNull();
      expect(checkbox('conflict.txt')).toBeNull();
    };
    initialChecks();
    const leaves = ['staged.txt', 'new.txt', 'ignored.bin', 'conflict.txt'];
    for (const [index, group] of groups.entries()) {
      toggle(group);
      for (const [i, leaf] of leaves.entries()) {
        expect(screen.queryByText(leaf) !== null).toBe(i !== index);
        expect(treeItem(groups[i]).getAttribute('aria-expanded')).toBe(String(i !== index));
      }
      toggle(group);
      initialChecks();
    }
    click('Collapse All');
    expect(screen.getAllByRole('treeitem')).toHaveLength(groups.length);
    for (const group of groups) expect(treeItem(group).getAttribute('aria-expanded')).toBe('false');
    click('Expand All');
    initialChecks();
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
  });

  it('toggles a staged file and a mixed list without including sibling sources or the other root', async () => {
    await mount();
    const fileKeys = [changeKey(staged)];
    const listKeys = [tracked, staged].map(changeKey);
    for (const [label, value, keys] of [
      ['staged.txt', false, fileKeys],
      ['staged.txt', true, fileKeys],
      [list, true, listKeys],
      [list, false, listKeys],
    ] as const) {
      if (label === list && value) expect(checkbox(list).getAttribute('aria-checked')).toBe('mixed');
      fireEvent.click(checkbox(label));
      expect(rpcTransport.paramsOf('commitSetIncluded')).toEqual({ keys, value });
      expect(checkbox('staged.txt').checked).toBe(value);
      expect(checkbox('file.txt').checked).toBe(label === list && value);
      expect(checkbox('new.txt').checked).toBe(true);
    }
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(4);
    expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
  });

  it('B039: standalone multi-root Repository groups retain checks and the selected same-path change', () => {
    const source = { ...staged, root: '/a' };
    const changes = [staged, source];
    const state = commitState({
      repos: [repoInfo, { ...repoInfo, root: source.root, name: 'alpha', branch: 'other' }],
      changelists: [{ id: 'default', name: list, isDefault: true, files: changes.map(changeKey), changes }],
      included: [changeKey(source)],
    });
    rpcTransport.reply('commitSetSettings', undefined);
    const onPreviewDiff = vi.fn();
    const tab = (groupByRepository: boolean) => (
      <CommitTab
        activeRoot={repoInfo.root}
        onPreviewDiff={onPreviewDiff}
        state={{ ...state, settings: { ...state.settings, groupByRepository } }}
      />
    );
    const { rerender } = render(tab(false));
    const leaves = () => screen.getAllByText('staged.txt').map((el) => el.closest<HTMLElement>('[role="treeitem"]')!);
    fireEvent.mouseDown(leaves()[0]); // /repo starts first, but /a sorts first when grouped.
    for (const enabled of [true, false]) {
      click('View Options');
      const item = screen.getByRole('menuitem', { name: 'Repository' });
      expect(!!item.querySelector('.menu-icon > *')).toBe(!enabled);
      fireEvent.click(item);
      expect(rpcTransport.paramsOf('commitSetSettings')).toEqual({ groupByRepository: enabled });
      rerender(tab(enabled));
      const rows = screen.getAllByRole('treeitem');
      expect(rows.map((el) => el.querySelector('.label')?.textContent)).toEqual(
        enabled ? [list, 'alpha', 'staged.txt', 'rebased', 'staged.txt'] : [list, 'staged.txt', 'staged.txt'],
      );
      if (enabled) {
        expect(checkbox('alpha').checked).toBe(true);
        expect(checkbox('rebased').checked).toBe(false);
      }
      expect(leaves().map((el) => el.querySelector<HTMLInputElement>('.tree-check')!.checked)).toEqual([
        enabled,
        !enabled,
      ]);
      expect(leaves()[Number(enabled)].getAttribute('aria-selected')).toBe('true');
      click('Show Diff');
      expect(onPreviewDiff).toHaveBeenLastCalledWith(staged, expect.any(Array));
    }
    expect(rpcTransport.callsOf('appSetActiveRepo')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitSetSettings')).toHaveLength(2);
  });

  it('round-trips Directory and Ignored Files while keeping the selected nested file and root', async () => {
    const { state, onPreviewDiff } = await mount();
    fireEvent.mouseDown(treeItem('staged.txt'));
    let settings = state.settings;
    for (const [label, patch] of [
      ['Directory', { groupByDirectory: true }],
      ['Ignored Files', { showIgnored: false }],
      ['Ignored Files', { showIgnored: true }],
      ['Directory', { groupByDirectory: false }],
    ] as const) {
      click('View Options');
      fireEvent.click(screen.getByRole('menuitem', { name: label }));
      expect(rpcTransport.paramsOf('commitSetSettings')).toEqual(patch);
      settings = { ...settings, ...patch };
      act(() =>
        rpcTransport.emitEvent('commitStateEvent', {
          state: {
            ...state,
            settings,
            ignored: settings.showIgnored ? [ignored] : [],
          },
        }),
      );
      const directory = screen
        .getAllByRole('treeitem')
        .find((el) => el.querySelector('.label')?.textContent === 'src/nested');
      expect(!!directory).toBe(settings.groupByDirectory);
      expect(screen.queryByText('ignored.bin') !== null).toBe(settings.showIgnored);
      expect(screen.queryByText('Ignored Files') !== null).toBe(settings.showIgnored);
      expect(treeItem('staged.txt').getAttribute('aria-selected')).toBe('true');
      expect(checkbox(list).indeterminate).toBe(true);
      click('Show Diff');
      expect(onPreviewDiff).toHaveBeenLastCalledWith(staged, expect.any(Array));
    }
    expect(onPreviewDiff).toHaveBeenCalledTimes(4);
    expect(rpcTransport.callsOf('commitSetSettings')).toHaveLength(4);
    expect(rpcTransport.callsOf('commitIgnore')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
  });
});

describe('CommitTab: changes tree', () => {
  it('renders the changelist with its file and the empty state below when there is nothing else', () => {
    renderTab(commitState());
    expect(treeItem('Default Changelist').textContent).toContain('1 file');
    expect(treeItem('app.ts').textContent).toContain('app.ts');
  });

  it('renders the unversioned, ignored and conflict groups', () => {
    renderTab(
      commitState({
        unversioned: [change('new.txt', { status: '?' })],
        ignored: [change('build/out.o', { status: '!' })],
        conflicts: [change('src/conflict.ts', { status: 'U' })],
      }),
    );
    expect(treeItem('Unversioned Files').textContent).toContain('1 file');
    expect(treeItem('Ignored Files').textContent).toContain('1 file');
    expect(treeItem('Merge Conflicts').textContent).toContain('1 file');
    expect(within(treeItem('Merge Conflicts')).getByRole('button', { name: 'Resolve' })).toBeTruthy();
  });

  it('checks a file through the tri-state checkbox and sends setIncluded', async () => {
    const state = commitState();
    renderTab(state);
    await act(async () => {
      fireEvent.click(checkbox('app.ts'));
    });
    expect(rpcTransport.paramsOf('commitSetIncluded')).toEqual({
      keys: [changeKey(state.changelists[0].changes[0])],
      value: true,
    });
  });

  it('shows checked files rather than the highlighted row as the submit scope', () => {
    const a = change('a.ts');
    const b = change('b.ts');
    const state = commitState({
      included: [changeKey(a)],
      changelists: [
        { id: 'default', name: 'Default Changelist', isDefault: true, files: [a, b].map(changeKey), changes: [a, b] },
      ],
    });
    renderTab(state, { activeRoot: repoInfo.root });
    fireEvent.click(treeItem('b.ts'));
    expect(screen.getByText('1 file checked')).toBeTruthy();
    expect(screen.getByText('rebased / main')).toBeTruthy();
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
  });

  it('shows a mixed parent checkbox for a partially included changelist and checks the whole list', async () => {
    const first = change('a.ts');
    const second = change('b.ts');
    const state = commitState({
      changelists: [
        {
          id: 'default',
          name: 'Default Changelist',
          isDefault: true,
          files: [changeKey(first), changeKey(second)],
          changes: [first, second],
        },
      ],
      included: [changeKey(first)],
    });
    renderTab(state);
    await waitFor(() => expect(checkbox('Default Changelist').getAttribute('aria-checked')).toBe('mixed'));
    expect(checkbox('a.ts').checked).toBe(true);
    expect(checkbox('b.ts').checked).toBe(false);

    await act(async () => {
      fireEvent.click(checkbox('Default Changelist'));
    });
    expect(rpcTransport.paramsOf('commitSetIncluded').value).toBe(true);
    expect(rpcTransport.paramsOf('commitSetIncluded').keys).toEqual([changeKey(first), changeKey(second)]);
  });

  it('expands and collapses the tree from the toolbar', async () => {
    renderTab(commitState());
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Collapse All' }));
    });
    await waitFor(() => expect(screen.queryByText('app.ts')).toBeNull());
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    });
    await waitFor(() => expect(screen.getByText('app.ts')).toBeTruthy());
  });

  it('opens the selected change as a diff preview in the shell (Show Diff)', async () => {
    const onPreviewDiff = vi.fn();
    const state = commitState();
    renderTab(state, { onPreviewDiff });

    fireEvent.mouseDown(treeItem('app.ts'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Show Diff' }));
    });

    expect(onPreviewDiff).toHaveBeenCalledTimes(1);
    expect(onPreviewDiff.mock.calls[0][0]).toMatchObject({ path: 'src/app.ts' });
  });

  it.each(['Delete', 'Backspace', 'context menu'])('requests deletion of only the targeted file via %s', (entry) => {
    const target = change('dir/[local] file.txt', { status: '?' });
    const untouched = change('keep.txt', { status: '?' });
    rpcTransport.reply('commitDeleteFiles', undefined);
    renderTab(commitState({ unversioned: [target, untouched], included: [changeKey(untouched)] }));
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    const row = treeItem('[local] file.txt');
    if (entry === 'context menu') {
      fireEvent.mouseDown(treeItem('keep.txt'));
      fireEvent.contextMenu(row);
      fireEvent.click(screen.getByRole('menuitem', { name: /^Delete/ }));
    } else {
      fireEvent.mouseDown(row);
      const tree = screen.getByRole('tree');
      if (entry === 'Backspace') {
        const mac = vi.spyOn(keys, 'isMac', 'get').mockReturnValue(true);
        try {
          fireEvent.keyDown(tree, { key: 'Backspace', metaKey: true });
          expect(rpcTransport.callsOf('commitDeleteFiles')).toHaveLength(0);
          fireEvent.keyDown(tree, { key: 'Backspace' });
        } finally {
          mac.mockRestore();
        }
      } else {
        fireEvent.keyDown(tree, { key: 'Delete' });
      }
    }
    expect(rpcTransport.callsOf('commitDeleteFiles')).toHaveLength(1);
    expect(rpcTransport.paramsOf('commitDeleteFiles')).toEqual({ keys: ['/repo\0dir/[local] file.txt'] });
  });

  it.each(['toolbar', 'Ctrl+D', 'Cmd+D', 'context menu'])(
    'previews the exact untracked change via %s without staging it',
    async (entry) => {
      const target = change('notes/[new] scratch.txt', { status: '?' });
      const onPreviewDiff = vi.fn();
      renderTab(commitState({ unversioned: [target] }), { onPreviewDiff });
      const showDiff = screen.getByRole('button', { name: 'Show Diff' }) as HTMLButtonElement;
      expect(showDiff.disabled).toBe(true);
      fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
      const row = treeItem('[new] scratch.txt');
      if (entry === 'context menu') {
        // A right click must target this file, not the previously selected tracked change.
        fireEvent.mouseDown(treeItem('app.ts'));
        fireEvent.contextMenu(row);
        fireEvent.click(screen.getByRole('menuitem', { name: /^Show Diff/ }));
      } else {
        fireEvent.mouseDown(row);
        if (entry === 'toolbar') {
          expect(showDiff.disabled).toBe(false);
          fireEvent.click(showDiff);
        } else {
          fireEvent.keyDown(screen.getByRole('tree'), {
            key: 'd',
            ctrlKey: entry === 'Ctrl+D',
            metaKey: entry === 'Cmd+D',
          });
        }
      }
      await waitFor(() => expect(onPreviewDiff).toHaveBeenCalledTimes(1));
      expect(onPreviewDiff).toHaveBeenCalledWith(target, expect.arrayContaining([target]));
      expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(0);
      expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
    },
  );

  it('keeps the selected tracked and untracked keys when showing their context diff', () => {
    const target = change('notes/scratch.txt', { status: '?' });
    const state = commitState({ unversioned: [target, change('other.txt', { status: '?' })] });
    const onPreviewDiff = vi.fn();
    rpcTransport.reply('commitShowDiff', undefined);
    renderTab(state, { onPreviewDiff });
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    fireEvent.mouseDown(treeItem('app.ts'));
    fireEvent.mouseDown(treeItem('scratch.txt'), { metaKey: true });
    fireEvent.contextMenu(treeItem('scratch.txt'));
    fireEvent.click(screen.getByRole('menuitem', { name: /^Show Diff/ }));

    expect(onPreviewDiff).not.toHaveBeenCalled();
    expect(rpcTransport.paramsOf('commitShowDiff')).toEqual({
      keys: [changeKey(state.changelists[0].changes[0]), changeKey(target)],
    });
    expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(0);
  });

  it('falls back to the host showDiff RPC for several selected files', async () => {
    const state = commitState({
      changelists: [
        {
          id: 'default',
          name: 'Default Changelist',
          isDefault: true,
          files: [changeKey(change('a.ts')), changeKey(change('b.ts'))],
          changes: [change('a.ts'), change('b.ts')],
        },
      ],
    });
    const onPreviewDiff = vi.fn();
    renderTab(state, { onPreviewDiff });

    fireEvent.mouseDown(treeItem('Default Changelist'));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Show Diff' }));
    });

    expect(onPreviewDiff).not.toHaveBeenCalled();
    expect(rpcTransport.paramsOf('commitShowDiff')).toEqual({
      keys: [changeKey(change('a.ts')), changeKey(change('b.ts'))],
    });
  });

  it('opens a file in the built-in viewer on F4 instead of the host openSource', async () => {
    const onOpenFile = vi.fn();
    renderTab(commitState(), { onOpenFile });

    fireEvent.mouseDown(treeItem('app.ts'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'F4' });

    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'src/app.ts');
    expect(rpcTransport.callsOf('commitOpenSource')).toHaveLength(0);
  });

  it('previews the selected file when Show Diff Preview is on', async () => {
    vi.useFakeTimers();
    try {
      const onPreviewDiff = vi.fn();
      const tracked = change('src/app.ts');
      renderTab(commitState({ settings: viewSettings({ showDiffPreview: true }) }), { onPreviewDiff });
      await act(async () => {
        fireEvent.mouseDown(treeItem('app.ts'));
      });
      await act(async () => {
        vi.advanceTimersByTime(200);
      });
      expect(onPreviewDiff).toHaveBeenCalledWith(expect.objectContaining({ path: tracked.path }), expect.any(Array));
    } finally {
      vi.useRealTimers();
    }
  });

  it('shows the ongoing operation banner with continue / skip / abort links', async () => {
    renderTab(
      commitState({
        repos: [
          {
            ...repoInfo,
            operation: 'rebase',
            rebaseAbortToken: 'a',
            rebaseHeadName: 'feature/x',
            operationTarget: 'main',
          },
        ],
      }),
    );
    expect(screen.getByText('Rebasing feature/x onto main')).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Continue Rebase' }));
    });
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'continue',
      root: '/repo',
      expectedOperation: 'rebase',
      rebaseAbortToken: 'a',
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Skip Commit' }));
    });
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(1);
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Skip' }));
    });
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'skip',
      root: '/repo',
      expectedOperation: 'rebase',
      rebaseAbortToken: 'a',
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Abort Rebase' }));
    });
    const warning = screen.getByRole('alertdialog', { name: 'Abort Rebase' });
    expect(warning.textContent).toContain('/repo');
    fireEvent.click(within(warning).getByRole('button', { name: 'Abort' }));
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'abort',
      root: '/repo',
      expectedOperation: 'rebase',
      rebaseAbortToken: 'a',
    });
  });

  it('B093/B094: only advances the active step; cancels a destructive skip on switch and blocks a duplicate click', async () => {
    const a = { ...repoInfo, operation: 'rebase' as const, rebaseAbortToken: 'a' };
    const b = { ...a, root: '/other', rebaseAbortToken: 'b' };
    const response = deferred<null>();
    rpcTransport
      .reply('commitReady', { state: commitState({ repos: [a, b] }), draft: '' })
      .reply('commitOperation', response.promise);
    const { rerender } = render(<CommitSidebar activeRoot={b.root} />);
    const skip = () => fireEvent.click(screen.getByRole('button', { name: 'Skip Commit' }));
    await screen.findByRole('button', { name: 'Skip Commit' });
    skip();
    const prompt = screen.getByRole('alertdialog');
    expect(prompt.textContent).toContain('/other');
    expect(prompt.textContent).toContain('Drop the current commit');
    expect(document.activeElement).toBe(within(prompt).getByRole('button', { name: 'Cancel' }));
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Skip Commit' }));
    skip();
    rerender(<CommitSidebar activeRoot={a.root} />);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
    skip();
    const confirm = within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Skip' });
    act(() => {
      confirm.click();
      confirm.click();
    });
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'skip',
      root: a.root,
      expectedOperation: 'rebase',
      rebaseAbortToken: 'a',
    });
    for (const name of ['Abort Rebase', 'Continue Rebase', 'Skip Commit'])
      expect(screen.getByRole('button', { name })).toHaveProperty('disabled', true);
    await act(async () => {
      response.resolve(null);
    });
    rerender(<CommitSidebar activeRoot={b.root} />);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Continue Rebase' }));
    });
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(2);
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'continue',
      root: b.root,
      expectedOperation: 'rebase',
      rebaseAbortToken: 'b',
    });
  });

  it('B096: resolve follows the active conflict, with and without an operation', async () => {
    const a = { ...repoInfo, operation: 'rebase' as const, rebaseAbortToken: 'a' };
    const b = { ...repoInfo, root: '/other' };
    const conflicts = [a, b].map(({ root }) => change('same.txt', { root, status: 'U' }));
    rpcTransport
      .reply('commitReady', { state: commitState({ repos: [a, b], conflicts }), draft: '' })
      .reply('commitResolveConflicts', null);
    const { rerender } = render(<CommitSidebar activeRoot={b.root} />);
    for (const { root } of [b, a]) {
      rerender(<CommitSidebar activeRoot={root} />);
      const resolve = await screen.findByRole('button', { name: 'Resolve…' });
      expect(resolve.closest('.banner')).not.toBeNull();
      expect(screen.queryByRole('button', { name: 'Continue Rebase' })).toBeNull();
      await act(async () => {
        fireEvent.click(resolve);
      });
      expect(rpcTransport.paramsOf('commitResolveConflicts')).toEqual({ root });
    }
    expect(rpcTransport.callsOf('commitResolveConflicts')).toHaveLength(2);
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
  });

  it('B095: cancels without IPC and only aborts the confirmed repository', async () => {
    const a = { ...repoInfo, operation: 'rebase' as const, rebaseAbortToken: 'a' };
    const b = { ...a, root: '/other', rebaseAbortToken: 'b' };
    const response = deferred<null>();
    rpcTransport
      .reply('commitReady', { state: commitState({ repos: [a, b] }), draft: '' })
      .reply('commitOperation', response.promise);
    const { rerender } = render(<CommitSidebar activeRoot={b.root} />);
    const request = () => fireEvent.click(screen.getByRole('button', { name: 'Abort Rebase' }));
    await screen.findByRole('button', { name: 'Abort Rebase' });
    request();
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
    const warning = screen.getByRole('alertdialog', { name: 'Abort Rebase' });
    expect(warning.textContent).toContain('/other');
    const cancel = within(warning).getByRole('button', { name: 'Cancel' });
    expect(document.activeElement).toBe(cancel);
    fireEvent.click(cancel);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Abort Rebase' }));
    request();
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByRole('alertdialog')).toBeNull();
    request();
    rerender(<CommitSidebar activeRoot={a.root} />);
    rerender(<CommitSidebar activeRoot={b.root} />);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
    request();
    const abort = within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Abort' });
    act(() => {
      abort.click();
      abort.click();
    });
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(screen.getByRole('button', { name: 'Abort Rebase' })).toHaveProperty('disabled', true);
    await act(async () => {
      response.resolve(null);
    });
    expect(screen.getByRole('button', { name: 'Abort Rebase' })).toHaveProperty('disabled', false);
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(1);
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'abort',
      root: '/other',
      expectedOperation: 'rebase',
      rebaseAbortToken: 'b',
    });
  });

  it('B095: drops stale confirmation for a new rebase with the same visible target', () => {
    const a = { ...repoInfo, operation: 'rebase' as const, operationTarget: 'main', rebaseAbortToken: 'old' };
    const { rerender } = renderTab(commitState({ repos: [a] }));
    fireEvent.click(screen.getByRole('button', { name: 'Abort Rebase' }));
    expect(screen.getByRole('alertdialog')).toBeTruthy();
    rerender(<CommitTab state={commitState({ repos: [{ ...a, rebaseAbortToken: 'new' }] })} />);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
  });

  it('B095: refuses unverified rebase and leaves the Merge entry direct', () => {
    const { rerender } = renderTab(commitState({ repos: [{ ...repoInfo, operation: 'rebase' }] }));
    expect(screen.getByRole('button', { name: 'Abort Rebase' })).toHaveProperty('disabled', true);
    expect(screen.getByText('Cannot verify this rebase. Refresh before proceeding.')).toBeTruthy();
    for (const name of ['Skip Commit', 'Continue Rebase'])
      expect(screen.getByRole('button', { name })).toHaveProperty('disabled', true);
    expect(rpcTransport.callsOf('commitOperation')).toHaveLength(0);
    rerender(<CommitTab state={commitState({ repos: [{ ...repoInfo, operation: 'merge' }] })} />);
    fireEvent.click(screen.getByRole('button', { name: 'Abort Merge' }));
    expect(rpcTransport.paramsOf('commitOperation')).toEqual({
      action: 'abort',
      root: '/repo',
      expectedOperation: 'merge',
    });
  });

  it('warns that merge conflicts block the commit and offers to resolve them', async () => {
    renderTab(commitState({ conflicts: [change('src/conflict.ts', { status: 'U' })] }));
    expect(screen.getByText('Cannot proceed due to merge conflicts')).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getAllByRole('button', { name: 'Resolve…' })[0]);
    });
    expect(rpcTransport.callsOf('commitResolveConflicts')).toHaveLength(1);
  });
});

describe('Commit tree: Add and Rollback with a mixed selection', () => {
  const roots = ['/a/project', '/b/project'];
  const pick = 'dir/[x] note.txt';
  const also = ':(glob)star*.txt';
  const key = (path: string) => roots[1] + '\0' + path;

  async function open() {
    const changes = roots.map((root) => change('a.txt', { root }));
    const state = commitState({
      repos: roots.map((root) => ({ ...repoInfo, root, name: 'project' })),
      changelists: [{ id: 'default', name: 'Changes', isDefault: true, changes, files: changes.map(changeKey) }],
      unversioned: roots.flatMap((root) =>
        [pick, also, 'dir/x note.txt'].map((path) => change(path, { root, status: '?' })),
      ),
    });
    rpcTransport.replies({
      commitReady: { state, draft: '' },
      commitAddToVcs: null,
      commitRollback: deferred().promise,
    });
    const { rerender } = render(<CommitSidebar activeRoot={roots[1]} />);
    await screen.findByText('a.txt');
    fireEvent.click(await screen.findByRole('button', { name: 'Expand All' }));
    const tree = screen.getByRole('tree');
    tree.focus();
    expect(document.activeElement).toBe(tree);
    return rerender;
  }

  function chord(code: 'KeyA' | 'KeyZ', modifier: string, extra: KeyboardEventInit = {}) {
    fireEvent.keyDown(document.activeElement!, {
      key: code === 'KeyA' ? 'å' : 'Ω',
      code,
      altKey: true,
      [modifier]: true,
      ...extra,
    });
  }

  function selectMixed() {
    fireEvent.mouseDown(treeItem('a.txt'));
    fireEvent.mouseDown(treeItem('[x] note.txt'), { metaKey: true });
    fireEvent.mouseDown(treeItem(also), { metaKey: true });
    expect(screen.getAllByRole('treeitem', { selected: true })).toHaveLength(3);
  }

  function addItem() {
    fireEvent.contextMenu(treeItem('[x] note.txt'));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Git' }));
    return within(screen.getAllByRole('menu')[1]).getByText('Add');
  }

  it.each(['ctrlKey', 'metaKey', 'Git Add'])('B032/B084: %s sends only selected untracked keys', async (entry) => {
    await open();
    selectMixed();
    if (entry === 'Git Add') fireEvent.click(addItem());
    else {
      chord('KeyA', entry, { isComposing: true });
      chord('KeyA', entry, { shiftKey: true });
      chord('KeyA', entry, { ctrlKey: true, metaKey: true });
      chord('KeyA', entry, { repeat: true });
      chord('KeyA', entry);
    }
    expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(1);
    const keys = rpcTransport.paramsOf('commitAddToVcs').keys as string[];
    expect([...keys].sort()).toEqual([key(also), key(pick)].sort());
    expect(rpcTransport.callsOf('commitRollback')).toHaveLength(0);
    expect(rpcTransport.callsOf('commitSetIncluded')).toHaveLength(0);
  });

  it('does not send empty Add requests or retain a stale Git submenu on repository switch', async () => {
    const rerender = await open();
    chord('KeyA', 'ctrlKey');
    fireEvent.mouseDown(treeItem('a.txt'));
    chord('KeyA', 'metaKey');
    selectMixed();
    addItem();
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'a', code: 'KeyA', altKey: true, ctrlKey: true });
    rerender(<CommitSidebar activeRoot={roots[0]} />);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(0);
  });

  it.each(['ctrlKey', 'metaKey', 'toolbar'])(
    'B031/B042: %s requests one rollback dialog for tracked files only',
    async (entry) => {
      await open();
      const button = screen.getByRole('button', { name: 'Rollback…' }) as HTMLButtonElement;
      expect(button.disabled).toBe(true);
      fireEvent.mouseDown(treeItem('[x] note.txt'));
      expect(button.disabled).toBe(true);
      chord('KeyZ', 'ctrlKey');
      expect(rpcTransport.callsOf('commitRollback')).toHaveLength(0);
      selectMixed();
      expect(button.disabled).toBe(false);
      if (entry === 'toolbar') fireEvent.click(button);
      else {
        chord('KeyZ', entry, { shiftKey: true });
        chord('KeyZ', entry, { repeat: true });
        chord('KeyZ', entry);
      }
      expect(rpcTransport.callsOf('commitRollback').map((c) => c.params)).toEqual([{ keys: [key('a.txt')] }]);
      expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
      expect(rpcTransport.callsOf('commitAddToVcs')).toHaveLength(0);
    },
  );
});

describe('Commit tree: Copy Path/Reference', () => {
  const path = 'module A/src/[draft] 笔记.txt';
  const variants = [
    ['B065', 'Absolute Path', 'absolute'],
    ['B066', 'File Name', 'name'],
    ['B067', 'Path with Line Number', 'lineNumber'],
    ['B068', 'Path from Content Root', 'contentRoot'],
    ['B069', 'Path From Repository Root', 'repo'],
    ['B070', 'Copy Reference', 'reference'],
  ] as const;

  const fixture = async () => {
    const state = commitState({
      repos: [repoInfo, { ...repoInfo, root: '/other', branch: null }],
      unversioned: ['/repo', '/other'].map((root) => change(path, { root, status: '?' })),
    });
    rpcTransport.reply('commitReady', { state, draft: '' }).reply('commitCopyPath', null);
    const { rerender } = render(<CommitSidebar activeRoot="/repo" />);
    fireEvent.click(await screen.findByRole('button', { name: 'Expand All' }));
    fireEvent.mouseDown(treeItem('app.ts'));
    return rerender;
  };

  const expand = () => {
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    expect(screen.getAllByText('[draft] 笔记.txt')).toHaveLength(1);
    fireEvent.contextMenu(treeItem('[draft] 笔记.txt'));
    const copy = screen.getByRole('menuitem', { name: /^Copy Path\/Reference/ });
    fireEvent.click(copy);
    return within(screen.getAllByRole('menu')[1]);
  };

  it('B064: offers all six formats, cancels safely, and invalidates a stale submenu on root switch', async () => {
    const rerender = await fixture();
    const menu = expand();
    expect(menu.getAllByRole('menuitem').map((item) => item.textContent)).toEqual(variants.map(([, label]) => label));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expand();
    rerender(<CommitSidebar activeRoot="/other" />);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.callsOf('commitCopyPath')).toHaveLength(0);
    fireEvent.click(expand().getByRole('menuitem', { name: 'Copy Reference' }));
    expect(rpcTransport.paramsOf('commitCopyPath')).toEqual({ keys: ['/other\0' + path], kind: 'reference' });
  });

  it.each(variants)('%s: %s sends just the right-clicked file, once', async (_, label, kind) => {
    await fixture();
    const menu = expand();
    expect(rpcTransport.callsOf('commitCopyPath')).toHaveLength(0);
    fireEvent.click(menu.getByRole('menuitem', { name: label }));
    expect(rpcTransport.callsOf('commitCopyPath')).toHaveLength(1);
    expect(rpcTransport.paramsOf('commitCopyPath')).toEqual({ keys: ['/repo\0' + path], kind });
    expect(screen.queryByRole('menu')).toBeNull();
  });
});

describe('Conflict context actions', () => {
  const pick = 'chosen[1].txt';
  const other = 'chosen1.txt';
  const fixture = (resolved = false) => {
    const paths = [pick, other, 'keep.txt'];
    const state = commitState({ repos: [{ ...repoInfo, operation: 'merge' }] });
    if (resolved) {
      const tracked = paths.map((path) => change(path, { index: 'M', workTree: '.' }));
      Object.assign(state.changelists[0], { files: tracked.map(changeKey), changes: tracked });
    } else {
      state.conflicts = paths.map((path) => change(path, { status: 'U' }));
    }
    renderTab(state, { activeRoot: '/repo' });
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
  };
  const mutationCalls = () =>
    rpcTransport.calls.filter((c) =>
      /^commit(MergeConflict|AcceptTheirs|AcceptYours|RevertResolved|Rollback)$/.test(c.method),
    );
  const menu = (name: RegExp) => screen.getByRole('menuitem', { name });

  it('B056: Merge opens the right-clicked conflict instead of the previous selection', () => {
    rpcTransport.reply('commitMergeConflict', { sessionId: 'session' });
    fixture();
    fireEvent.mouseDown(treeItem(other));
    fireEvent.contextMenu(treeItem(pick));
    fireEvent.click(menu(/^Merge…/));
    expect(mutationCalls()).toMatchObject([{ method: 'commitMergeConflict', params: { key: '/repo\0chosen[1].txt' } }]);
  });

  it.each([
    ['B057', /^Accept Theirs/, 'commitAcceptTheirs'],
    ['B058', /^Accept Yours/, 'commitAcceptYours'],
  ] as const)('%s: accepts only the selected conflicts; mixed selection cannot merge', (_, label, method) => {
    rpcTransport.reply(method, undefined);
    fixture();
    fireEvent.mouseDown(treeItem(pick));
    fireEvent.mouseDown(treeItem('keep.txt'), { metaKey: true });
    fireEvent.mouseDown(treeItem('app.ts'), { metaKey: true });
    fireEvent.contextMenu(treeItem(pick));
    expect(screen.queryByRole('menuitem', { name: /^Merge…/ })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: /^Revert Resolved/ })).toBeNull();
    fireEvent.click(menu(label));
    expect(mutationCalls()).toHaveLength(1);
    expect(rpcTransport.paramsOf(method)).toEqual({ keys: ['/repo\0chosen[1].txt', '/repo\0keep.txt'] });
  });

  it.each([
    ['B054', /^Revert Resolved/, 'commitRevertResolved'],
    ['B055', /^Rollback File…/, 'commitRollback'],
    ['B060', /^Rollback…/, 'commitRollback'],
  ] as const)('%s: dismissal is inert and the command uses only the targeted tracked file', (_, label, method) => {
    rpcTransport.reply(method, undefined);
    fixture(true);
    fireEvent.mouseDown(treeItem(other));
    fireEvent.contextMenu(treeItem(pick));
    expect(menu(label)).toBeTruthy();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(mutationCalls()).toHaveLength(0);
    fireEvent.contextMenu(treeItem(pick));
    fireEvent.click(menu(label));
    expect(mutationCalls()).toHaveLength(1);
    expect(rpcTransport.paramsOf(method)).toEqual({ keys: ['/repo\0chosen[1].txt'] });
  });
});

describe('Move to Another Changelist', () => {
  const fixture = () => {
    const state = commitState({ unversioned: [change('note.txt', { status: '?' })] });
    state.changelists.push(
      { id: 'later', name: 'Later', isDefault: false, files: [], changes: [] },
      { id: 'review', name: 'Review', isDefault: false, files: [], changes: [] },
    );
    rpcTransport.reply('commitMoveToChangelist', undefined);
    return state;
  };
  const shortcut = () =>
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'µ', code: 'KeyM', altKey: true, shiftKey: true });
  const item = (name: string) => screen.getByRole('menuitem', { name });

  it.each(['B033 keyboard', 'B052 toolbar', 'B061 context'])(
    '%s chooses another list before moving only the tracked key',
    (entry) => {
      renderTab(fixture(), { activeRoot: '/repo' });
      fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
      fireEvent.mouseDown(treeItem('app.ts'));
      fireEvent.mouseDown(treeItem('note.txt'), { metaKey: true });
      if (entry === 'B033 keyboard') shortcut();
      else {
        if (entry === 'B052 toolbar') fireEvent.click(screen.getByRole('button', { name: 'Changelists' }));
        else fireEvent.contextMenu(treeItem('app.ts'));
        fireEvent.click(screen.getByRole('menuitem', { name: /^Move to Another Changelist/ }));
      }
      expect(rpcTransport.callsOf('commitMoveToChangelist')).toHaveLength(0);
      expect(screen.queryByRole('menuitem', { name: 'Default Changelist' })).toBeNull();
      expect(item('Later')).toBeTruthy();
      if (entry === 'B033 keyboard') {
        for (const key of ['ArrowDown', 'ArrowDown', 'Enter']) fireEvent.keyDown(document.activeElement!, { key });
        expect(document.activeElement).toBe(screen.getByRole('tree'));
        expect(rpcTransport.callsOf('commitShowDiff')).toHaveLength(0);
      } else fireEvent.click(item('Review'));
      expect(rpcTransport.callsOf('commitMoveToChangelist')).toHaveLength(1);
      expect(rpcTransport.paramsOf('commitMoveToChangelist')).toEqual({
        keys: ['/repo\0src/app.ts'],
        listId: 'review',
      });
    },
  );

  it('B131: dismissal and a repository switch never move a captured key', () => {
    const state = fixture();
    const { rerender } = renderTab(state, { activeRoot: '/repo' });
    fireEvent.mouseDown(treeItem('app.ts'));
    const tree = screen.getByRole('tree');
    tree.focus();
    const hotkey = { key: 'µ', code: 'KeyM', altKey: true, shiftKey: true };
    fireEvent.keyDown(document.activeElement!, { ...hotkey, metaKey: true });
    expect(screen.queryByRole('menu')).toBeNull();
    fireEvent.keyDown(document.activeElement!, hotkey);
    expect(item('Review')).toBeTruthy();
    expect(document.activeElement?.classList.contains('commit-move-picker')).toBe(true);
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(tree);
    fireEvent.keyDown(document.activeElement!, hotkey);
    expect(item('Later')).toBeTruthy();
    rerender(<CommitTab state={state} activeRoot="/other" />);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).not.toBe(tree);
    expect(rpcTransport.callsOf('commitMoveToChangelist')).toHaveLength(0);
  });

  it.each(['toolbar', 'context'])('invalidates the %s destination when the repository changes', (entry) => {
    const state = fixture();
    const { rerender } = renderTab(state, { activeRoot: '/repo' });
    fireEvent.mouseDown(treeItem('app.ts'));
    if (entry === 'toolbar') fireEvent.click(screen.getByRole('button', { name: 'Changelists' }));
    else fireEvent.contextMenu(treeItem('app.ts'));
    fireEvent.click(screen.getByRole('menuitem', { name: /^Move to Another Changelist/ }));
    expect(item('Review')).toBeTruthy();
    rerender(<CommitTab state={state} activeRoot="/other" />);
    if (entry === 'context') expect(screen.queryByRole('menu')).toBeNull();
    else if (screen.queryByRole('menuitem', { name: 'Review' })) fireEvent.click(item('Review'));
    expect(rpcTransport.callsOf('commitMoveToChangelist')).toHaveLength(0);
  });

  it('B053: dropping a mixed selection moves only tracked keys directly, without a chooser', () => {
    const state = fixture();
    state.ignored = [change('ignored.log', { status: '!' })];
    state.conflicts = [change('conflicted.ts', { status: 'U' })];
    const unrelated = change('unrelated.txt');
    state.changelists[0].changes.push(unrelated);
    state.changelists[0].files.push(changeKey(unrelated));
    renderTab(state);
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    fireEvent.mouseDown(treeItem('app.ts'));
    for (const file of ['note.txt', 'ignored.log', 'conflicted.ts']) {
      fireEvent.mouseDown(treeItem(file), { metaKey: true });
    }
    const data = new Map<string, string>();
    const dataTransfer = { setData: data.set.bind(data), getData: data.get.bind(data) };
    fireEvent.dragStart(treeItem('app.ts'), { dataTransfer });
    expect(JSON.parse(data.get('application/x-tree-keys')!)).toHaveLength(4);
    fireEvent.drop(treeItem('Later'), { dataTransfer });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.paramsOf('commitMoveToChangelist')).toEqual({ keys: ['/repo\0src/app.ts'], listId: 'later' });
  });

  it('does not offer a destination for an untracked file or the only source list', () => {
    renderTab(commitState({ unversioned: [change('note.txt', { status: '?' })] }));
    fireEvent.click(screen.getByRole('button', { name: 'Expand All' }));
    for (const file of ['note.txt', 'app.ts']) {
      fireEvent.mouseDown(treeItem(file));
      shortcut();
      expect(screen.queryByRole('menu')).toBeNull();
    }
    expect(rpcTransport.callsOf('commitMoveToChangelist')).toHaveLength(0);
  });
});

describe('CommitPanel', () => {
  const messageBox = () => screen.getByLabelText('Commit Message') as HTMLTextAreaElement;
  const commitButton = () => screen.getByRole('button', { name: 'Commit' }) as HTMLButtonElement;

  it('commits the typed message with the included keys and clears it on success', async () => {
    const state = commitState({ included: [changeKey(change('src/app.ts'))] });
    renderTab(state);
    await act(async () => {
      fireEvent.input(messageBox(), { target: { value: 'Fix the login flow' } });
    });
    await act(async () => {
      fireEvent.click(commitButton());
    });
    await waitFor(() => expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitCommit')).toEqual({
      message: 'Fix the login flow',
      amend: false,
      amendHash: undefined,
      amendRoot: undefined,
      push: false,
      noVerify: false,
      keys: [changeKey(change('src/app.ts'))],
    });
    await waitFor(() => expect(messageBox().value).toBe(''));
  });

  it('keeps the message and shows the host error when the commit is refused (empty message)', async () => {
    rpcTransport.reply('commitCommit', { ok: false, error: 'Commit message is empty' });
    renderTab(commitState());
    await act(async () => {
      fireEvent.click(commitButton());
    });
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('Commit message is empty'));
    expect(rpcTransport.paramsOf('commitCommit').message).toBe('');
  });

  it('offers a --no-verify retry when a Git hook rejected the commit', async () => {
    rpcTransport.reply('commitCommit', ({ noVerify }: Record<string, unknown>) =>
      noVerify ? { ok: true } : { ok: false, error: 'pre-commit hook failed', hookFailed: true, retryToken: 'ticket' },
    );
    renderTab(commitState());
    await act(async () => {
      fireEvent.input(messageBox(), { target: { value: 'Try again' } });
    });
    await act(async () => {
      fireEvent.click(commitButton());
    });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' })).toBeTruthy());
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' }));
    });
    await waitFor(() => expect(rpcTransport.callsOf('commitCommit')).toHaveLength(2));
    expect(rpcTransport.last('commitCommit')?.params.noVerify).toBe(true);
    await waitFor(() => expect(messageBox().value).toBe(''));
  });

  it('commits and pushes from the second button', async () => {
    renderTab(commitState());
    await act(async () => {
      fireEvent.input(messageBox(), { target: { value: 'Push me' } });
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Commit and Push…' }));
    });
    await waitFor(() => expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1));
    expect(rpcTransport.paramsOf('commitCommit').push).toBe(true);
  });

  it('keeps a new commit draft typed while Commit and Push is pending', async () => {
    let finish!: (result: { ok: boolean }) => void;
    rpcTransport.reply(
      'commitCommit',
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    renderTab(commitState());
    fireEvent.input(messageBox(), { target: { value: 'first commit' } });
    fireEvent.click(screen.getByRole('button', { name: 'Commit and Push…' }));
    await waitFor(() => expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1));
    expect(screen.getByRole('button', { name: 'Committing and pushing…' })).toHaveProperty('disabled', true);
    fireEvent.input(messageBox(), { target: { value: 'next draft' } });
    await act(async () => finish({ ok: true }));
    expect(messageBox().value).toBe('next draft');
  });

  it('switches to Amend and restores the draft when unchecked', async () => {
    renderTab(commitState());
    await act(async () => {
      fireEvent.input(messageBox(), { target: { value: 'Draft message' } });
    });
    const amend = screen.getByRole('checkbox', { name: 'Amend' }) as HTMLInputElement;
    await act(async () => {
      fireEvent.click(amend);
    });
    await waitFor(() => expect(messageBox().value).toBe('Previous commit subject'));
    expect(screen.getByRole('button', { name: 'Amend Commit' })).toBeTruthy();
    await act(async () => {
      fireEvent.click(amend);
    });
    await waitFor(() => expect(messageBox().value).toBe('Draft message'));
  });

  it('ignores an amend message that arrives after the user cancels', async () => {
    let finish!: (message: string) => void;
    rpcTransport.reply(
      'commitAmendMessage',
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    renderTab(commitState());
    fireEvent.input(messageBox(), { target: { value: 'my draft' } });
    const amend = screen.getByRole('checkbox', { name: 'Amend' });
    fireEvent.click(amend);
    fireEvent.click(amend);
    await act(async () => finish('old commit message'));
    expect(messageBox().value).toBe('my draft');
  });

  it('shows the configured Git identity and the signing state', async () => {
    rpcTransport.reply('commitIdentity', {
      name: 'Jane Doe',
      email: 'jane@example.com',
      signingEnabled: true,
      gpgFormat: 'ssh',
      signingKey: 'AAAAB3NZA',
    });
    renderTab(commitState());
    await waitFor(() => expect(screen.getByText('Jane Doe <jane@example.com>')).toBeTruthy());
    expect(screen.getByText('Signed')).toBeTruthy();
  });

  it('loads the active repository identity and the matching amend message', async () => {
    const repoB = { ...repoInfo, root: '/other', name: 'other', branch: 'feature', headHash: hash(2) };
    rpcTransport.reply('commitIdentity', ({ root }: Record<string, unknown>) => ({
      name: root === '/other' ? 'Other Author' : 'Jane Doe',
      email: 'author@example.com',
      signingEnabled: root === '/other',
    }));
    rpcTransport.reply('commitAmendMessage', ({ root }: Record<string, unknown>) =>
      root === '/other' ? 'Other message' : 'First message',
    );
    const { rerender } = renderTab(commitState({ repos: [repoInfo, repoB] }), { activeRoot: '/repo' });
    await waitFor(() => expect(screen.getByText('Jane Doe <author@example.com>')).toBeTruthy());
    rerender(<CommitTab state={commitState({ repos: [repoInfo, repoB] })} activeRoot="/other" />);
    await waitFor(() => expect(screen.getByText('Other Author <author@example.com>')).toBeTruthy());
    fireEvent.click(screen.getByRole('checkbox', { name: 'Amend' }));
    await waitFor(() => expect(messageBox().value).toBe('Other message'));
    expect(rpcTransport.paramsOf('commitAmendMessage')).toMatchObject({ root: '/other', hash: hash(2) });
    expect(screen.getByRole('button', { name: 'Choose the commit to amend' }).textContent).toContain(
      'other · feature · ',
    );
  });

  it('warns when no Git identity is configured', async () => {
    rpcTransport.reply('commitIdentity', { name: '', email: '', signingEnabled: false });
    renderTab(commitState());
    await waitFor(() => expect(screen.getByText('Git identity not configured')).toBeTruthy());
    expect(screen.getByText('Unsigned')).toBeTruthy();
  });

  describe('Commit shortcuts', () => {
    const fixture = async () => {
      const peer = { ...repoInfo, root: '/other', name: 'other' };
      const target = change('src/app.ts', { root: peer.root });
      const changes = [change('src/app.ts'), target, change('src/skip.ts', { root: peer.root })];
      const state = commitState({
        repos: [repoInfo, peer],
        changelists: [
          { id: 'default', name: 'Default Changelist', isDefault: true, changes, files: changes.map(changeKey) },
        ],
        included: [changeKey(changes[0]), changeKey(target)],
      });
      rpcTransport.reply('commitReady', { state, draft: '' });
      render(<CommitSidebar activeRoot={peer.root} />);
      const editor = await screen.findByLabelText('Commit Message');
      editor.focus();
      fireEvent.input(editor, { target: { value: 'Keyboard' } });
      return { editor, tree: screen.getByRole('tree') };
    };
    const press = (event: KeyboardEventInit) => fireEvent.keyDown(document.activeElement!, event);

    describe.each(['ctrlKey', 'metaKey'])('%s', (modifier) => {
      it.each([
        ['B027 tree Enter', { key: 'Enter' }, false],
        ['B100 editor Enter', { key: 'Enter' }, false],
        ['B101 editor K', { key: 'k', code: 'KeyK' }, false],
        ['B102 editor Shift+K', { key: 'K', code: 'KeyK', shiftKey: true }, true],
        ['B103 editor Alt+K', { key: 'Dead', code: 'KeyK', altKey: true }, true],
      ] as const)('%s dispatches one scoped commit with hooks enabled', async (entry, event, push) => {
        const pending = deferred<{ ok: boolean }>();
        rpcTransport.reply('commitCommit', pending.promise);
        const { editor, tree } = await fixture();
        const target = entry.startsWith('B027') ? tree : editor;
        target.focus();
        expect(document.activeElement).toBe(target);
        const chord = { ...event, [modifier]: true };
        const shell = vi.fn();
        window.addEventListener('keydown', shell);
        try {
          expect(press(chord)).toBe(false);
          press(chord);
          expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1);
          expect(rpcTransport.paramsOf('commitCommit')).toEqual({
            message: 'Keyboard',
            amend: false,
            amendHash: undefined,
            amendRoot: undefined,
            keys: ['/other\0src/app.ts'],
            push,
            noVerify: false,
          });
          await act(async () => pending.resolve({ ok: true }));
          expect(messageBox().value).toBe('');
          expect(screen.queryByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' })).toBeNull();
          press({ ...chord, repeat: true });
          expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1);
          expect(shell).not.toHaveBeenCalled();
        } finally {
          window.removeEventListener('keydown', shell);
        }
      });

      it('B028: K from the tree focuses the editor; holding K does not commit', async () => {
        const { editor, tree } = await fixture();
        tree.focus();
        const chord = { key: 'k', code: 'KeyK', [modifier]: true };
        const shell = vi.fn();
        window.addEventListener('keydown', shell);
        try {
          press(chord);
          expect(document.activeElement).toBe(editor);
          press({ ...chord, repeat: true });
          expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
          expect(shell).not.toHaveBeenCalled();
        } finally {
          window.removeEventListener('keydown', shell);
        }
      });
    });

    it.each(['tree', 'editor'] as const)('blocks unintended shortcuts in the %s and behind a modal', async (field) => {
      const target = (await fixture())[field];
      target.focus();
      for (const key of ['Enter', 'k']) {
        expect(press({ key, ctrlKey: true, isComposing: true })).toBe(true);
        expect(press({ key, metaKey: true, keyCode: 229 })).toBe(true);
        press({ key, ctrlKey: true, metaKey: true });
        press({ key, ctrlKey: true, shiftKey: true, altKey: true });
      }
      press({ key: 'Enter', metaKey: true, shiftKey: true });
      press({ key: 'Enter', ctrlKey: true, altKey: true });
      expect(document.activeElement).toBe(target);
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      expect(rpcTransport.callsOf('commitShowDiff')).toHaveLength(0);

      const modal = document.createElement('div');
      modal.className = 'modal-backdrop';
      document.body.append(modal);
      try {
        press({ key: 'Enter', metaKey: true });
        press({ key: 'k', metaKey: true, shiftKey: field === 'editor' });
        expect(document.activeElement).toBe(target);
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      } finally {
        modal.remove();
      }
    });

    it.each(['selection', 'pending draft', 'amend', 'options', 'HEAD'] as const)(
      'B117: changing %s invalidates Skip Hooks without losing the draft',
      async (reason) => {
        const state = commitState({ included: [changeKey(change('src/app.ts'))] });
        const rejection = deferred<{ ok: boolean; hookFailed: boolean; error: string; retryToken: string }>();
        rpcTransport.reply('commitCommit', rejection.promise).reply('commitSetIncluded', null);
        const { rerender } = renderTab(state, { activeRoot: '/repo' });
        const editor = messageBox();
        editor.focus();
        fireEvent.input(editor, { target: { value: 'working draft' } });
        press({ key: 'K', ctrlKey: true, shiftKey: true });
        const retry = () => screen.queryByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' });
        if (reason === 'pending draft') fireEvent.input(editor, { target: { value: 'next draft' } });
        await act(async () =>
          rejection.resolve({ ok: false, hookFailed: true, error: 'pre-commit refused', retryToken: 'ticket' }),
        );
        if (reason !== 'pending draft') expect(retry()).toBeTruthy();
        if (reason === 'selection') fireEvent.click(checkbox('app.ts'));
        if (reason === 'amend') {
          rpcTransport.reply('commitAmendMessage', deferred<string>().promise);
          fireEvent.click(screen.getByRole('checkbox', { name: 'Amend' }));
        }
        if (reason === 'options')
          rerender(<CommitTab state={{ ...state, options: { ...state.options, signOff: true } }} activeRoot="/repo" />);
        if (reason === 'HEAD')
          rerender(<CommitTab state={{ ...state, repos: [{ ...repoInfo, headHash: hash(1) }] }} activeRoot="/repo" />);
        expect(retry()).toBeNull();
        expect(screen.getByRole('alert').textContent).toContain('commit again with hooks enabled');
        expect(editor.value).toBe(reason === 'pending draft' ? 'next draft' : 'working draft');
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1);
      },
    );

    it('B117: no retry for a partial commit or a host rejection of a stale token', async () => {
      rpcTransport.reply('commitCommit', { ok: false, hookFailed: true, error: 'Committed A; B failed' });
      await fixture();
      const submit = () => press({ key: 'Enter', metaKey: true });
      const retry = () => screen.queryByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' });
      submit();
      await screen.findByText('Committed A; B failed');
      expect(retry()).toBeNull();
      rpcTransport.reply('commitCommit', ({ retryToken }: Record<string, unknown>) =>
        retryToken === 'ticket'
          ? {
              ok: false,
              hookFailed: false,
              error: 'Commit details changed. Review and commit again with hooks enabled.',
            }
          : { ok: false, hookFailed: true, error: 'pre-commit refused', retryToken: 'ticket' },
      );
      submit();
      fireEvent.click(await screen.findByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' }));
      await screen.findByText(/commit again with hooks enabled/);
      expect(retry()).toBeNull();
      expect(messageBox().value).toBe('Keyboard');
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(3);
    });

    it('B117: explicit Skip Hooks retry keeps the failed shortcut’s push intent and selected keys', async () => {
      rpcTransport.reply('commitCommit', ({ noVerify }: Record<string, unknown>) =>
        noVerify
          ? { ok: true }
          : { ok: false, hookFailed: true, error: 'pre-commit hook failed', retryToken: 'ticket' },
      );
      await fixture();
      press({ key: 'K', metaKey: true, shiftKey: true });
      const retry = await screen.findByRole('button', { name: 'Skip Hooks & Retry (--no-verify)' });
      expect(messageBox().value).toBe('Keyboard');
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1);
      const first = rpcTransport.paramsOf('commitCommit');
      expect(first).toMatchObject({ push: true, noVerify: false, keys: ['/other\0src/app.ts'] });
      fireEvent.click(retry);
      await waitFor(() => expect(messageBox().value).toBe(''));
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(2);
      expect(rpcTransport.paramsOf('commitCommit')).toEqual({ ...first, noVerify: true, retryToken: 'ticket' });
    });
  });

  describe('Commit options', () => {
    const peer = { ...repoInfo, root: '/peer', branch: 'feature' };
    const gear = () => screen.getByRole('button', { name: 'Show Commit Options' });
    const author = () => screen.getByLabelText('Author:') as HTMLInputElement;
    const signOff = () => screen.getByRole('checkbox', { name: 'Sign-off commit' }) as HTMLInputElement;
    const moves = () =>
      screen.getByRole('checkbox', { name: 'Create extra commit with file movements' }) as HTMLInputElement;
    const press = (key: string, extra: KeyboardEventInit = {}) =>
      fireEvent.keyDown(document.activeElement!, { key, ...extra });
    const setup = async (included: string[] = []) => {
      rpcTransport
        .reply('commitReady', { state: commitState({ repos: [repoInfo, peer], included }), draft: 'keep me' })
        .reply('commitIdentity', ({ root }: Record<string, unknown>) =>
          root === peer.root
            ? { name: 'Bob', email: 'bob@example.com', signingEnabled: false }
            : { name: 'Alice', email: 'alice@example.com', signingEnabled: false },
        )
        .reply('commitDefaultAuthor', 'Alice <alice@example.com>')
        .reply('commitSetOptions', null);
      const view = render(<CommitSidebar activeRoot={peer.root} />);
      await screen.findByLabelText('Commit Message');
      messageBox().focus();
      return view;
    };

    it.each(['gear', 'ctrlKey', 'metaKey'])(
      'B111/B112/B116: %s opens the active identity, plain Enter only closes options',
      async (entry) => {
        await setup();
        const shell = vi.fn();
        window.addEventListener('keydown', shell);
        try {
          if (entry === 'gear') fireEvent.click(gear());
          else expect(press('o', { [entry]: true })).toBe(false);
          expect(shell).not.toHaveBeenCalled();
          expect(document.activeElement).toBe(author());
          expect(signOff().checked).toBe(false);
          expect(moves().checked).toBe(false);
          await waitFor(() => expect(author().placeholder).toBe('Bob <bob@example.com>'));
          expect(signOff().closest('label')?.getAttribute('data-tip')).toContain(
            'Signed-off-by: Bob <bob@example.com>',
          );
          expect(screen.getByText(/shared across repositories/i)).toBeTruthy();
          expect(press('Enter', { isComposing: true })).toBe(true);
          expect(press('Enter', { keyCode: 229 })).toBe(true);
          expect(document.activeElement).toBe(author());
          press('Enter');
          expect(screen.queryByLabelText('Author:')).toBeNull();
          expect(document.activeElement).toBe(entry === 'gear' ? gear() : messageBox());
          expect(messageBox().value).toBe('keep me');
          expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
          expect(rpcTransport.callsOf('commitSetOptions')).toHaveLength(0);
        } finally {
          window.removeEventListener('keydown', shell);
        }
      },
    );

    it('B112: ignores composition, extra modifiers, repeats and modal backdrops', async () => {
      await setup();
      for (const extra of [
        { repeat: true },
        { ctrlKey: true },
        { shiftKey: true },
        { altKey: true },
        { isComposing: true },
        { keyCode: 229 },
      ]) {
        press('o', { code: 'KeyO', metaKey: true, ...extra });
        expect(screen.queryByLabelText('Author:')).toBeNull();
      }
      const backdrop = document.createElement('div');
      backdrop.className = 'modal-backdrop';
      document.body.append(backdrop);
      try {
        press('o', { ctrlKey: true });
        expect(screen.queryByLabelText('Author:')).toBeNull();
      } finally {
        backdrop.remove();
      }
    });

    it('B113: serializes author edits, blocks early commits and reports a failed write without erasing the draft', async () => {
      await setup();
      const first = deferred<null>();
      const second = deferred<null>();
      let writes = 0;
      rpcTransport.reply('commitSetOptions', () => (++writes === 1 ? first.promise : second.promise));
      press('o', { metaKey: true });
      fireEvent.input(author(), { target: { value: 'R' } });
      fireEvent.input(author(), { target: { value: 'Re' } });
      press('Enter', { metaKey: true });
      expect(document.activeElement).toBe(author());
      press('Enter');
      await waitFor(() => expect(writes).toBe(1));
      expect(document.activeElement).toBe(messageBox());
      press('Enter', { metaKey: true });
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      await act(async () => first.resolve(null));
      await waitFor(() => expect(writes).toBe(2));
      expect(rpcTransport.callsOf('commitSetOptions').map((call) => call.params)).toEqual([
        { author: 'R' },
        { author: 'Re' },
      ]);
      await act(async () => second.reject(new Error('storage unavailable')));
      expect((await screen.findByRole('alert')).textContent).toContain('Could not save commit options');
      expect(messageBox().value).toBe('keep me');
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
    });

    it.each(['switch root', 'reopen sidebar'])(
      'B113: %s keeps shared author writes ordered and blocks both commit routes until drained',
      async (mode) => {
        const view = await setup(['/repo\0src/app.ts']);
        const first = deferred<null>();
        const second = deferred<null>();
        let writes = 0;
        rpcTransport.reply('commitSetOptions', () => (++writes === 1 ? first.promise : second.promise));
        const edit = (value: string) => {
          fireEvent.click(gear());
          fireEvent.input(author(), { target: { value } });
          press('Enter');
        };
        const buttons = () => Array.from(document.querySelectorAll<HTMLButtonElement>('.commit-buttons button.btn'));
        const expectBlocked = () => {
          expect(buttons().map((button) => button.disabled)).toEqual([true, true]);
          for (const button of buttons()) button.click();
          messageBox().focus();
          press('Enter', { metaKey: true });
          press('K', { code: 'KeyK', ctrlKey: true, shiftKey: true });
          expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
        };
        edit('Older author');
        await waitFor(() => expect(writes).toBe(1));
        if (mode === 'switch root') view.rerender(<CommitSidebar activeRoot="/repo" />);
        else {
          view.unmount();
          render(<CommitSidebar activeRoot="/repo" />);
          await screen.findByLabelText('Commit Message');
        }
        fireEvent.input(messageBox(), { target: { value: 'Target draft' } });
        expect(checkbox('app.ts').checked).toBe(true);
        expectBlocked();
        edit('Newer author');
        await act(async () => {});
        expect(writes).toBe(1);
        if (mode === 'reopen sidebar') await act(async () => first.reject(new Error('old write rejected')));
        else await act(async () => first.resolve(null));
        await waitFor(() => expect(writes).toBe(2));
        expect(screen.queryByRole('alert')).toBeNull();
        expect(rpcTransport.callsOf('commitSetOptions').map((call) => call.params)).toEqual([
          { author: 'Older author' },
          { author: 'Newer author' },
        ]);
        expectBlocked();
        await act(async () => second.resolve(null));
        await waitFor(() => expect(buttons().map((button) => button.disabled)).toEqual([false, false]));
        const push = mode === 'reopen sidebar';
        fireEvent.click(buttons()[push ? 1 : 0]);
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(1);
        expect(rpcTransport.paramsOf('commitCommit')).toMatchObject({
          message: 'Target draft',
          keys: ['/repo\0src/app.ts'],
          push,
        });
      },
    );

    it('B113–115: sends only edited fields, reflects shared persistence, and retires the old popup on a root switch', async () => {
      const { rerender } = await setup();
      fireEvent.click(gear());
      const override = 'Reviewer <review@example.com>';
      fireEvent.input(author(), { target: { value: override } });
      fireEvent.click(signOff());
      fireEvent.click(moves());
      expect(author().value).toBe(override);
      expect(signOff().checked && moves().checked).toBe(true);
      await waitFor(() =>
        expect(rpcTransport.callsOf('commitSetOptions').map((call) => call.params)).toEqual([
          { author: override },
          { signOff: true },
          { extraMoveCommit: true },
        ]),
      );
      const options = { author: override, signOff: true, extraMoveCommit: true };
      act(() =>
        rpcTransport.emitEvent('commitStateEvent', { state: commitState({ repos: [repoInfo, peer], options }) }),
      );
      rerender(<CommitSidebar activeRoot="/repo" />);
      expect(screen.queryByLabelText('Author:')).toBeNull();
      fireEvent.click(gear());
      await waitFor(() => expect(author().placeholder).toBe('Alice <alice@example.com>'));
      expect(author().value).toBe(override);
      expect(signOff().checked && moves().checked).toBe(true);
      fireEvent.input(author(), { target: { value: '' } });
      fireEvent.click(signOff());
      fireEvent.click(moves());
      await waitFor(() =>
        expect(
          rpcTransport
            .callsOf('commitSetOptions')
            .slice(3)
            .map((call) => call.params),
        ).toEqual([{ author: '' }, { signOff: false }, { extraMoveCommit: false }]),
      );
      press('Escape');
      expect(screen.queryByLabelText('Author:')).toBeNull();
      expect(rpcTransport.callsOf('commitSetOptions')).toHaveLength(6);
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
    });
  });

  describe('Amend and draft menus', () => {
    const peer = { ...repoInfo, root: '/peer', branch: 'feature', headHash: hash(2) };
    const choices = [
      { root: '/repo', hash: hash(0), subject: 'unrelated', author: 'Other', date: 1 },
      { root: peer.root, hash: peer.headHash, subject: 'tip', author: 'Lee', date: 3 },
      { root: peer.root, hash: hash(1), subject: 'older', author: 'Lee', date: 2 },
    ];
    const amend = () => screen.getByRole('checkbox', { name: 'Amend' }) as HTMLInputElement;
    const choose = () => screen.getByRole('button', { name: 'Choose the commit to amend' }) as HTMLButtonElement;
    const history = () => screen.getByRole('button', { name: 'Commit Message History' });
    const chord = (code: 'KeyM' | 'KeyH', extra: KeyboardEventInit = {}) =>
      fireEvent.keyDown(document.activeElement!, { key: code === 'KeyM' ? 'µ' : '˙', altKey: true, code, ...extra });
    const typeDraft = () => {
      messageBox().focus();
      fireEvent.input(messageBox(), { target: { value: 'draft' } });
    };

    it.each(['merge', 'unborn'])('B104/B105: %s disables Amend on every entry', (scenario) => {
      const current =
        scenario === 'merge' ? { ...peer, operation: 'merge' as const } : { ...peer, headHash: undefined };
      renderTab(commitState({ repos: [repoInfo, current] }), { activeRoot: peer.root });
      typeDraft();
      expect(amend().disabled).toBe(true);
      expect(choose().disabled).toBe(true);
      chord('KeyM');
      expect(rpcTransport.callsOf('commitAmendMessage')).toHaveLength(0);
      expect(amend().checked).toBe(false);
      expect(messageBox().value).toBe('draft');
    });

    it.each(['checkbox', 'Alt+M'])(
      'B104/B105: %s uses only the active HEAD, restores the draft and never commits while loading',
      async (entry) => {
        const pending = deferred<string>();
        rpcTransport.reply('commitAmendMessage', pending.promise);
        renderTab(commitState({ repos: [{ ...repoInfo, operation: 'merge' }, peer] }), { activeRoot: peer.root });
        typeDraft();
        const toggle = () => (entry === 'checkbox' ? fireEvent.click(amend()) : chord('KeyM'));
        toggle();
        expect(rpcTransport.paramsOf('commitAmendMessage')).toEqual({ root: peer.root, hash: peer.headHash });
        fireEvent.keyDown(messageBox(), { key: 'Enter', metaKey: true });
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
        await act(async () => pending.resolve('tip\n\nfull message'));
        expect(messageBox().value).toBe('tip\n\nfull message');
        expect(amend().checked).toBe(true);
        chord('KeyM', { repeat: true });
        expect(amend().checked).toBe(true);
        toggle();
        expect(amend().checked).toBe(false);
        expect(messageBox().value).toBe('draft');
      },
    );

    it('B104: carries the captured tip and branch even on ordinary Amend', async () => {
      renderTab(commitState({ repos: [peer] }), { activeRoot: peer.root });
      fireEvent.click(amend());
      await waitFor(() => expect(messageBox().value).toBe('Previous commit subject'));
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: 'Amend Commit' }));
      });
      expect(rpcTransport.paramsOf('commitCommit')).toMatchObject({
        amend: true,
        amendHash: peer.headHash,
        amendRoot: peer.root,
        expectedAmendHead: peer.headHash,
        expectedAmendBranch: 'feature',
        push: false,
        noVerify: false,
      });
    });

    it.each(['root', 'HEAD'])('B104: a late message after a %s change never replaces the draft', async (reason) => {
      const pending = deferred<string>();
      rpcTransport
        .reply('commitAmendMessage', pending.promise)
        .reply('commitReady', { state: commitState({ repos: [repoInfo, peer] }), draft: '' });
      const { rerender } = render(<CommitSidebar activeRoot={peer.root} />);
      await screen.findByLabelText('Commit Message');
      typeDraft();
      fireEvent.click(amend());
      if (reason === 'root') {
        rerender(<CommitSidebar activeRoot="/repo" />);
        typeDraft();
      } else {
        act(() =>
          rpcTransport.emitEvent('commitStateEvent', {
            state: commitState({ repos: [{ ...peer, headHash: hash(5) }] }),
          }),
        );
      }
      await act(async () => pending.resolve('outdated message'));
      expect(messageBox().value).toBe('draft');
      expect(amend().checked).toBe(false);
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
    });

    it('B104: failed Amend read keeps the typed draft and leaves no armed target', async () => {
      const pending = deferred<string>();
      rpcTransport.reply('commitAmendMessage', pending.promise);
      renderTab(commitState());
      typeDraft();
      fireEvent.click(amend());
      await act(async () => pending.reject(new Error('closed')));
      expect(messageBox().value).toBe('draft');
      expect(amend().checked).toBe(false);
      expect(screen.getByRole('alert').textContent).toMatch(/could not load/i);
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
    });

    it.each(['failure', 'new input', 'switch HEAD', 'switch roots'])(
      'B107: a second preview cannot strand the first subject in a regular commit (%s)',
      async (reason) => {
        const pending = deferred<string>();
        const state = commitState({ repos: [repoInfo, peer] });
        rpcTransport
          .reply('commitReady', { state, draft: '' })
          .reply('commitAmendCandidates', choices)
          .reply('commitAmendMessage', ({ hash }: Record<string, unknown>) =>
            hash === peer.headHash ? 'first preview' : pending.promise,
          );
        const { rerender } = render(<CommitSidebar activeRoot={peer.root} />);
        await screen.findByLabelText('Commit Message');
        typeDraft();
        fireEvent.click(amend());
        await waitFor(() => expect(messageBox().value).toBe('first preview'));
        fireEvent.click(choose());
        fireEvent.click(await screen.findByRole('menuitem', { name: /older/ }));
        expect(rpcTransport.callsOf('commitAmendMessage')).toHaveLength(2);
        if (reason === 'switch roots') {
          rerender(<CommitSidebar activeRoot="/repo" />);
          fireEvent.input(messageBox(), { target: { value: 'other draft' } });
          await act(async () => pending.resolve('late preview'));
          expect(messageBox().value).toBe('other draft');
          rerender(<CommitSidebar activeRoot={peer.root} />);
        } else if (reason === 'switch HEAD') {
          act(() =>
            rpcTransport.emitEvent('commitStateEvent', {
              state: { ...state, repos: [repoInfo, { ...peer, headHash: hash(8) }] },
            }),
          );
          await act(async () => pending.resolve('late preview'));
        } else {
          if (reason === 'new input') fireEvent.input(messageBox(), { target: { value: 'new text' } });
          await act(async () => pending.reject(new Error('unavailable')));
          expect(screen.getByRole('alert').textContent).toMatch(/could not load/i);
        }
        expect(messageBox().value).toBe(reason === 'new input' ? 'new text' : 'draft');
        expect(amend().checked).toBe(false);
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      },
    );

    it('B106/B107: picks only this root’s older commit and submits its exact identity plus the observed tip', async () => {
      const onSelectCommit = vi.fn();
      rpcTransport
        .reply('commitAmendCandidates', choices)
        .reply('commitAmendMessage', 'older\n\nfull body')
        .reply('commitCommit', {
          ok: false,
          error: 'Amending an older commit and pushing in one step is unavailable.',
        });
      renderTab(commitState({ repos: [repoInfo, peer] }), { activeRoot: peer.root, onSelectCommit });
      typeDraft();
      fireEvent.click(choose());
      const older = await screen.findByRole('menuitem', { name: /older/ });
      expect(screen.getAllByRole('menuitem')).toHaveLength(2);
      expect(screen.queryByText('unrelated')).toBeNull();
      expect(older.textContent).toContain('/peer · 0001ffff Lee');
      fireEvent.click(older);
      await waitFor(() => expect(messageBox().value).toBe('older\n\nfull body'));
      expect(rpcTransport.paramsOf('commitAmendMessage')).toEqual({ root: peer.root, hash: hash(1) });
      expect(onSelectCommit).toHaveBeenCalledWith(peer.root, hash(1));
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      fireEvent.click(screen.getByRole('button', { name: 'Amend Commit and Push…' }));
      await screen.findByRole('alert');
      expect(rpcTransport.paramsOf('commitCommit')).toMatchObject({
        amend: true,
        amendRoot: peer.root,
        amendHash: hash(1),
        expectedAmendHead: peer.headHash,
        expectedAmendBranch: 'feature',
        message: 'older\n\nfull body',
        push: true,
        noVerify: false,
      });
      expect(messageBox().value).toBe('older\n\nfull body');
      fireEvent.click(amend());
      expect(messageBox().value).toBe('draft');
    });

    it.each(['pending', 'open'])('B106: switching repository discards a %s candidate menu', async (phase) => {
      const candidates = deferred<typeof choices>();
      rpcTransport
        .reply('commitAmendCandidates', candidates.promise)
        .reply('commitReady', { state: commitState({ repos: [repoInfo, peer] }), draft: '' });
      const { rerender } = render(<CommitSidebar activeRoot={peer.root} />);
      await screen.findByLabelText('Commit Message');
      fireEvent.click(choose());
      if (phase === 'open') {
        await act(async () => candidates.resolve(choices));
        await screen.findByRole('menuitem', { name: /older/ });
      }
      rerender(<CommitSidebar activeRoot="/repo" />);
      typeDraft();
      if (phase === 'pending') await act(async () => candidates.resolve(choices));
      expect(screen.queryByRole('menu')).toBeNull();
      expect(messageBox().value).toBe('draft');
      expect(rpcTransport.callsOf('commitAmendMessage')).toHaveLength(0);
    });

    it.each(['candidates', 'history'])('B106/B108: %s has an inert empty placeholder', async (kind) => {
      rpcTransport.reply('commitAmendCandidates', [choices[0]]);
      renderTab(commitState({ repos: [repoInfo, peer] }), { activeRoot: peer.root });
      typeDraft();
      fireEvent.click(kind === 'history' ? history() : choose());
      const empty = await screen.findByRole('menuitem', { name: kind === 'history' ? 'No messages' : 'No commits' });
      expect(empty.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(empty);
      expect(messageBox().value).toBe('draft');
      expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      expect(rpcTransport.callsOf('commitAmendMessage')).toHaveLength(0);
      fireEvent.keyDown(document, { key: 'Escape' });
    });

    it.each(['button', 'Alt+H'])(
      'B108–110: %s previews a summary and loads the whole second entry without committing',
      async (entry) => {
        const full = 'Second message\n\nmulti-line body\nlast line';
        renderTab(commitState({ messageHistory: ['First message', full] }));
        typeDraft();
        for (const extra of [
          { repeat: true },
          { ctrlKey: true },
          { shiftKey: true },
          { isComposing: true },
          { keyCode: 229 },
        ]) {
          chord('KeyH', extra);
          chord('KeyM', extra);
        }
        expect(screen.queryByRole('menu')).toBeNull();
        expect(rpcTransport.callsOf('commitAmendMessage')).toHaveLength(0);
        if (entry === 'button') fireEvent.click(history());
        else chord('KeyH');
        const second = await screen.findByRole('menuitem', { name: /Second message/ });
        expect(second.textContent).toContain('…');
        expect(second.textContent).not.toContain('multi-line body');
        fireEvent.click(second);
        expect(messageBox().value).toBe(full);
        expect(screen.queryByRole('menu')).toBeNull();
        expect(rpcTransport.callsOf('commitCommit')).toHaveLength(0);
      },
    );
  });
});
