// Commit dialogs (web/src/dialog/dialogs/commit): Rollback Changes (include list, "delete local
// copies of added files", empty-selection guard), Shelve Changes (message + include list) and the
// iterative Conflicts dialog (unresolved / resolved groups, inline Accept Yours / Theirs, Resolve
// Manually, Accept and Finish, Resolve All Simple Conflicts) rendered through the registry.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import type { FunctionComponent } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Change } from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import type { DialogProps } from '../registry';
import { getDialog } from '../registry';
import { changeKey } from '../changesTree';
import '../dialogs/commit';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const change = (path: string, extra: Partial<Change> = {}): Change => ({ root: '/repo', path, status: 'M', ...extra });

function open<P>(kind: string, props: P, submit: DialogProps<P>['submit'] = vi.fn(async () => undefined)) {
  const Dialog = getDialog(kind) as FunctionComponent<DialogProps<P>>;
  if (!Dialog) throw new Error(`dialog "${kind}" is not registered`);
  const cancel = vi.fn();
  render(<Dialog props={props} submit={submit} cancel={cancel} dialogId="d1" />);
  return { submit, cancel };
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;

const treeItem = (label: string) => {
  const item = screen.getAllByRole('treeitem').find((el) => el.textContent?.includes(label));
  if (!item) throw new Error(`no tree row for "${label}"`);
  return item;
};

const checkbox = (label: string) => treeItem(label).querySelector<HTMLInputElement>('input.tree-check')!;

beforeEach(() => {
  rpcTransport.reset();
  // The interactive Conflicts dialog talks to its host instance over `dialog:<id>`.
  rpcTransport.replies({
    dialogConflictsOpen: undefined,
    dialogConflictsAccept: undefined,
    dialogConflictsAcceptAndFinish: undefined,
    dialogClose: undefined,
    dialogConflictsRevert: undefined,
    dialogConflictsResolveAutomatically: undefined,
  });
});

afterEach(() => {
  closePopup();
  cleanup();
});

describe('commit.createPatch', () => {
  it('offers only encodings that can be imported and falls back from legacy selection', async () => {
    const file = { ...change('café.txt'), key: '/repo:café.txt' };
    const { submit } = open('commit.createPatch', {
      files: [file],
      selected: [file.key],
      path: '/tmp/changes.patch',
      basePath: '/repo',
      encoding: 'utf16le',
      groupByDirectory: false,
      reverse: false,
      toClipboard: false,
    });
    const selector = screen.getByRole('combobox') as HTMLSelectElement;
    expect([...selector.options].map((option) => option.textContent)).toEqual(['UTF-8', 'US-ASCII']);
    expect(selector.value).toBe('utf8');
    fireEvent.click(button('Create Patch'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith(expect.objectContaining({ encoding: 'utf8' })));
  });
  it('shows only the shelf scope and submits a narrow selection before Native Save', async () => {
    const file = { ...change('shelf-file.txt'), key: 'shelf-file.txt' };
    const { submit } = open('commit.createPatch', {
      files: [file],
      selected: [file.key],
      path: '',
      basePath: '',
      encoding: 'utf8',
      groupByDirectory: false,
      reverse: false,
      toClipboard: false,
      shelfScope: true,
      rootLabel: 'Patch snapshot · /repo',
    });
    expect(screen.getByText('Patch snapshot · /repo')).toBeTruthy();
    expect(screen.getByText('1 of 1 file selected')).toBeTruthy();
    expect(screen.queryByText('Base path:')).toBeNull();
    expect(screen.queryByText('Reverse patch')).toBeNull();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(button('Create Patch').disabled).toBe(false);
    fireEvent.click(checkbox('shelf-file.txt'));
    expect(button('Create Patch').disabled).toBe(true);
    fireEvent.click(checkbox('shelf-file.txt'));
    fireEvent.click(button('Create Patch'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        keys: [file.key],
        toClipboard: false,
        encoding: 'utf8',
      }),
    );
  });

  it('suppresses duplicate Shelf Create Patch requests while Native Save is open and re-enables after cancel', async () => {
    const file = { ...change('shelf-file.txt'), key: 'shelf-file.txt' };
    const native = deferred<string | undefined>();
    const submit = vi.fn(() => native.promise);
    open(
      'commit.createPatch',
      {
        files: [file],
        selected: [file.key],
        path: '',
        basePath: '',
        encoding: 'utf8',
        groupByDirectory: false,
        reverse: false,
        toClipboard: false,
        shelfScope: true,
      },
      submit,
    );
    fireEvent.click(button('Create Patch'));
    expect(button('Create Patch').disabled).toBe(true);
    expect(button('Cancel').disabled).toBe(true);
    fireEvent.click(button('Create Patch'));
    expect(submit).toHaveBeenCalledOnce();
    await act(async () => {
      native.resolve(undefined);
    });
    expect(button('Create Patch').disabled).toBe(false);
  });

  it('cancels the shelf scope dialog without requesting a patch output', () => {
    const { submit, cancel } = open('commit.createPatch', {
      files: [],
      selected: [],
      path: '',
      basePath: '',
      shelfScope: true,
      encoding: 'utf8',
      groupByDirectory: false,
      reverse: false,
      toClipboard: false,
    });
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });
});

describe('commit.rollback', () => {
  const first = change('src/app.ts');
  const added = change('src/new.ts', { status: 'A' });
  const props = { files: [first, added], selected: [changeKey(first), changeKey(added)], groupByDirectory: false };

  it('B055/B060: cancel with a single tracked selection never submits rollback', () => {
    const { cancel, submit } = open('commit.rollback', { ...props, files: [first], selected: [changeKey(first)] });
    expect(checkbox('app.ts').checked).toBe(true);
    expect(screen.queryByText('new.ts')).toBeNull();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });

  it('lists the changes with their include checkboxes', () => {
    open('commit.rollback', props);
    expect(screen.getByText('2 of 2 files selected')).toBeTruthy();
    expect(checkbox('app.ts').checked).toBe(true);
    expect(button('Rollback').disabled).toBe(false);
  });

  it('submits the included keys', async () => {
    const { submit } = open('commit.rollback', props);
    fireEvent.click(button('Rollback'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ keys: [changeKey(first), changeKey(added)], deleteAdded: false }),
    );
  });

  it('refuses an empty include list', async () => {
    const { submit } = open('commit.rollback', { ...props, selected: [] });
    expect(screen.getByText('0 of 2 files selected')).toBeTruthy();
    expect(button('Rollback').disabled).toBe(true);
    // A disabled button does not react to a real click.
    button('Rollback').click();
    expect(submit).not.toHaveBeenCalled();
  });

  it('only offers "delete local copies" for an included added file', async () => {
    const { submit } = open('commit.rollback', { ...props, selected: [changeKey(first)] });
    const deleteAdded = screen.getByRole('checkbox', {
      name: 'Delete local copies of added files',
    }) as HTMLInputElement;
    expect(deleteAdded.disabled).toBe(true);

    fireEvent.click(checkbox('new.ts'));
    await waitFor(() => expect(deleteAdded.disabled).toBe(false));
    fireEvent.click(deleteAdded);
    fireEvent.click(button('Rollback'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ keys: [changeKey(first), changeKey(added)], deleteAdded: true }),
    );
  });

  it('shows the host error inline', async () => {
    open(
      'commit.rollback',
      props,
      vi.fn(async () => 'could not revert src/app.ts'),
    );
    fireEvent.click(button('Rollback'));
    await waitFor(() => expect(screen.getByText('could not revert src/app.ts')).toBeTruthy());
  });
});

describe('commit.shelve', () => {
  const first = change('src/app.ts');
  const props = { files: [first], selected: [changeKey(first)], name: 'Login fix', groupByDirectory: false };

  it('submits the include list and the edited shelf name', async () => {
    const { submit } = open('commit.shelve', props);
    const name = document.querySelector<HTMLTextAreaElement>('textarea.text-area')!;
    expect(name.value).toBe('Login fix');
    fireEvent.input(name, { target: { value: 'Login fix (v2)' } });
    fireEvent.click(button('Shelve Changes'));
    await waitFor(() => expect(submit).toHaveBeenCalledWith({ keys: [changeKey(first)], name: 'Login fix (v2)' }));
  });

  it('cannot shelve without included changes', async () => {
    open('commit.shelve', { ...props, selected: [] });
    expect(button('Shelve Changes').disabled).toBe(true);
    fireEvent.click(checkbox('app.ts'));
    await waitFor(() => expect(button('Shelve Changes').disabled).toBe(false));
  });
});

describe('commit.unshelve target', () => {
  it('shows the shelf repository before selecting where to apply, and Cancel does not submit', () => {
    const { submit, cancel } = open('commit.unshelve', {
      shelf: { id: 'shelf-id', root: '/fixture/selected-repo', name: 'Preserved changes', date: 0, files: [] },
      selected: [],
      changelists: ['Default'],
      changelist: 'Default',
    });
    expect(screen.getByText('/fixture/selected-repo')).toBeTruthy();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledOnce();
    expect(submit).not.toHaveBeenCalled();
  });
});

describe('commit.stash', () => {
  const props = { repos: [{ root: '/repo', name: 'rebased', branch: 'main' }], root: '/repo' };

  it('submits the root, message and the two checkboxes', async () => {
    const { submit } = open('commit.stash', props);
    expect(screen.getByText('main')).toBeTruthy();
    expect((document.querySelector('select.combo') as HTMLSelectElement).disabled).toBe(true);

    fireEvent.input(screen.getByPlaceholderText('Enter stash message here'), { target: { value: 'wip' } });
    fireEvent.click(screen.getByRole('checkbox', { name: 'Keep index' }));
    fireEvent.click(screen.getByRole('checkbox', { name: 'Include untracked' }));
    fireEvent.click(button('Create Stash'));

    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ root: '/repo', message: 'wip', keepIndex: true, includeUntracked: true }),
    );
  });

  it('lets the user pick the repository of a multi-root project', async () => {
    const { submit } = open('commit.stash', {
      repos: [
        { root: '/a', name: 'alpha', branch: 'main' },
        { root: '/b', name: 'beta', branch: 'dev' },
      ],
      root: '/a',
    });
    const select = screen.getByRole('combobox', { name: 'Git root:' }) as HTMLSelectElement;
    expect(select.disabled).toBe(false);
    fireEvent.change(select, { target: { value: '/b' } });
    await waitFor(() => expect(screen.getByText('dev')).toBeTruthy());
    expect(select.title).toBe('/b');
    fireEvent.click(button('Create Stash'));
    await waitFor(() =>
      expect(submit).toHaveBeenCalledWith({ root: '/b', message: '', keepIndex: false, includeUntracked: false }),
    );
  });
});

describe('commit.unstash', () => {
  const alpha = { ref: 'stash@{0}', hash: 'a'.repeat(40), index: 0, message: 'alpha work', date: 1 };
  const beta = { ...alpha, hash: 'b'.repeat(40), message: 'beta work' };
  const props = {
    repos: [
      { root: '/a', name: 'alpha' },
      { root: '/b', name: 'beta' },
    ],
    root: '/a',
    stashes: [alpha],
  };
  const switchTo = (root: string) => fireEvent.change(screen.getByRole('combobox'), { target: { value: root } });

  it('sends the same immutable stash identity from the legacy Unstash Drop dialog', async () => {
    const stash = { ref: 'stash@{0}', hash: 'd'.repeat(40), message: 'same title' };
    rpcTransport.reply('dialogStashList', [stash]);
    rpcTransport.reply('dialogStashDrop', [stash]);
    open('commit.unstash', {
      repos: [{ root: '/repo', name: 'repo' }],
      root: '/repo',
      stashes: [stash],
    });
    await waitFor(() => expect(button('Drop').disabled).toBe(false));
    fireEvent.click(button('Drop'));
    await waitFor(() => expect(rpcTransport.callsOf('dialogStashDrop')).toHaveLength(1));
    expect(rpcTransport.paramsOf('dialogStashDrop')).toEqual({ root: '/repo', ref: stash.hash });
  });

  it('preselects the requested hash under its new ordinal without falling back when unavailable', async () => {
    const moved = { ...alpha, ref: 'stash@{1}', index: 1 };
    for (const [stashes, available] of [
      [[beta, moved], true],
      [[beta], false],
      [[beta, moved, { ...moved, ref: 'stash@{2}' }], false],
    ] as const) {
      open('commit.unstash', { ...props, hash: alpha.hash, stashes });
      expect(screen.getByText(beta.message).closest('tr')?.classList.contains('selected')).toBe(false);
      expect(button('View').disabled).toBe(!available);
      if (available) {
        expect(screen.getByText(alpha.message).closest('tr')?.classList.contains('selected')).toBe(true);
        rpcTransport.reply('dialogStashView', []);
        fireEvent.click(button('View'));
        expect(rpcTransport.paramsOf('dialogStashView')).toEqual({ root: '/a', hash: alpha.hash });
      }
      cleanup();
    }
  });

  it.each(['Apply Stash', 'Pop Stash', 'Branch', 'Cancel'] as const)(
    'uses exact displayed stash identity after reshuffling for %s',
    async (action) => {
      const moved = { ...alpha, ref: 'stash@{1}', index: 1 };
      const submit = vi.fn(async () => 'review the current stash state');
      const { cancel } = open('commit.unstash', { ...props, hash: alpha.hash, stashes: [beta, moved] }, submit);
      fireEvent.click(screen.getByRole('checkbox', { name: 'Reinstate index' }));
      if (action === 'Pop Stash' || action === 'Branch')
        fireEvent.click(screen.getByRole('checkbox', { name: 'Pop stash' }));
      if (action === 'Branch') {
        fireEvent.input(screen.getByRole('textbox'), { target: { value: 'restored-target' } });
        expect((screen.getByRole('checkbox', { name: 'Pop stash' }) as HTMLInputElement).disabled).toBe(true);
        expect((screen.getByRole('checkbox', { name: 'Reinstate index' }) as HTMLInputElement).disabled).toBe(true);
      }
      fireEvent.click(button(action));
      if (action === 'Cancel') {
        expect(cancel).toHaveBeenCalledTimes(1);
        expect(submit).not.toHaveBeenCalled();
        return;
      }
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        root: '/a',
        ref: alpha.hash,
        pop: action === 'Pop Stash',
        reinstateIndex: action !== 'Branch',
        branch: action === 'Branch' ? 'restored-target' : '',
      });
      expect(await screen.findByText('review the current stash state')).toBeTruthy();
    },
  );

  it('blocks actions on the previous repository until the selected stash list arrives', async () => {
    const pending = deferred<(typeof beta)[]>();
    rpcTransport.reply('dialogStashList', pending.promise);
    const { submit } = open('commit.unstash', props);
    switchTo('/b');
    button('Apply Stash').click();
    expect(submit).not.toHaveBeenCalled();
    expect(screen.queryByText(alpha.message)).toBeNull();
    for (const action of ['Apply Stash', 'View', 'Drop', 'Clear']) expect(button(action).disabled).toBe(true);

    await act(async () => {
      pending.resolve([beta]);
    });
    expect(screen.getByText(beta.message)).toBeTruthy();
    fireEvent.click(button('Apply Stash'));
    expect(submit).toHaveBeenCalledWith({ root: '/b', ref: beta.hash, branch: '', pop: false, reinstateIndex: false });
  });

  it.each(['Drop', 'Clear'])('ignores a late %s result after switching repositories', async (action) => {
    const pending = deferred<(typeof alpha)[]>();
    const command = 'dialogStash' + action;
    rpcTransport.reply(command, pending.promise).reply('dialogStashList', [beta]);
    open('commit.unstash', props);
    fireEvent.click(button(action));
    expect(rpcTransport.paramsOf(command)).toEqual(
      action === 'Drop' ? { root: '/a', ref: alpha.hash } : { root: '/a' },
    );
    switchTo('/b');
    await screen.findByText(beta.message);
    await act(async () => {
      pending.resolve([]);
    });
    expect(screen.getByText(beta.message)).toBeTruthy();
  });

  it.each(['Drop', 'Clear'])('waits for %s to settle before reloading a revisited root', async (action) => {
    const pending = deferred<(typeof alpha)[]>();
    rpcTransport.reply('dialogStash' + action, pending.promise).reply('dialogStashList', [beta]);
    open('commit.unstash', props);
    fireEvent.click(button(action));
    switchTo('/b');
    await screen.findByText(beta.message);
    rpcTransport.reply('dialogStashList', [alpha]);
    switchTo('/a');
    await act(async () => {});
    expect(button('Apply Stash').disabled).toBe(true);
    expect(rpcTransport.callsOf('dialogStashList').map((c) => c.params.root)).toEqual(['/b']);

    rpcTransport.reply('dialogStashList', [{ ...alpha, message: 'replacement at same ref' }]);
    await act(async () => {
      pending.resolve([]);
    });
    await screen.findByText('replacement at same ref');
    expect(rpcTransport.callsOf('dialogStashList').map((c) => c.params.root)).toEqual(['/b', '/a']);
  });

  it('locks repository and actions during Apply until the host reports failure', async () => {
    const pending = deferred<string | undefined>();
    const submit = vi.fn(() => pending.promise);
    const { cancel } = open('commit.unstash', props, submit);
    const apply = button('Apply Stash');
    act(() => {
      apply.click();
      apply.click();
    });
    expect(submit).toHaveBeenCalledTimes(1);
    expect((screen.getByRole('combobox') as HTMLSelectElement).disabled).toBe(true);
    for (const action of ['Apply Stash', 'Drop', 'Clear', 'Cancel']) expect(button(action).disabled).toBe(true);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(cancel).not.toHaveBeenCalled();
    await act(async () => {
      pending.resolve('Apply failed');
    });
    expect(screen.getByText('Apply failed')).toBeTruthy();
    expect((screen.getByRole('combobox') as HTMLSelectElement).disabled).toBe(false);
    expect(button('Apply Stash').disabled).toBe(false);
  });

  it('leaves actions disabled on a failed switch and recovers when switching back', async () => {
    rpcTransport.reply('dialogStashList', () => {
      throw new Error('Cannot load beta');
    });
    open('commit.unstash', props);
    switchTo('/b');
    await screen.findByText('Cannot load beta');
    expect(button('Apply Stash').disabled).toBe(true);
    expect(screen.queryByText(alpha.message)).toBeNull();
    rpcTransport.reply('dialogStashList', [alpha]);
    switchTo('/a');
    await screen.findByText(alpha.message);
    expect(screen.queryByText('Cannot load beta')).toBeNull();
    expect(button('Apply Stash').disabled).toBe(false);
  });

  it('ignores late lists from both previous selections after A → B → A', async () => {
    const first = deferred<(typeof alpha)[]>();
    const second = deferred<(typeof beta)[]>();
    rpcTransport.reply('dialogStashList', first.promise);
    open('commit.unstash', props);
    act(() => rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: 'd1' }));
    rpcTransport.reply('dialogStashList', second.promise);
    switchTo('/b');
    rpcTransport.reply('dialogStashList', [{ ...alpha, message: 'new alpha work' }]);
    switchTo('/a');
    await screen.findByText('new alpha work');
    await act(async () => {
      second.resolve([beta]);
    });
    expect(screen.queryByText(beta.message)).toBeNull();
    await act(async () => {
      first.resolve([alpha]);
    });
    expect(screen.getByText('new alpha work')).toBeTruthy();
    expect(rpcTransport.callsOf('dialogStashList').map((c) => c.params.root)).toEqual(['/a', '/b', '/a']);
  });
});

describe('commit.conflicts', () => {
  const row = (key: string, path: string, extra: Partial<Record<string, unknown>> = {}) => ({
    key,
    root: '/repo',
    repoName: 'rebased',
    path,
    kind: 'text',
    yours: 'Yours',
    theirs: 'Theirs',
    resolved: false,
    mergeable: true,
    reviewed: false,
    ...extra,
  });

  const payload = (extra: Partial<Record<string, unknown>> = {}) => ({
    rows: [
      row('a', 'src/app.ts', { badge: { resolved: 1, total: 3 } }),
      row('b', 'src/login.ts'),
      row('c', 'src/other.ts', { resolved: true }),
    ],
    text: '3 conflicts detected',
    yours: 'Yours',
    theirs: 'Theirs',
    showResolvedGroup: true,
    status: '1 of 3 files resolved',
    allResolvedAndReviewed: false,
    canFinish: false,
    canResolveAutomatically: true,
    busy: false,
    ...extra,
  });

  it('renders the description, the unresolved / resolved groups and the badges', () => {
    open('commit.conflicts', payload());
    expect(screen.getByText('3 conflicts detected')).toBeTruthy();
    expect(screen.getByText('Unresolved')).toBeTruthy();
    expect(screen.getByText('Resolved')).toBeTruthy();
    expect(screen.getByText('2 files')).toBeTruthy();
    expect(screen.getByText('1/3')).toBeTruthy();
    expect(screen.getByText('1 of 3 files resolved')).toBeTruthy();
    expect(button('Accept and Finish').disabled).toBe(true);
  });

  it('accepts Yours / Theirs for the selected row', async () => {
    open('commit.conflicts', payload());
    // The first unresolved file is selected and shows the inline Accept buttons.
    const accepts = screen.getAllByRole('button', { name: 'Accept' });
    expect(accepts).toHaveLength(2);
    await act(async () => {
      fireEvent.click(accepts[0]);
    });
    expect(rpcTransport.paramsOf('dialogConflictsAccept')).toEqual({ keys: ['a'], yours: true });
    await act(async () => {
      fireEvent.click(accepts[1]);
    });
    expect(rpcTransport.paramsOf('dialogConflictsAccept')).toEqual({ keys: ['a'], yours: false });
  });

  const conflictRow = (path: string) => screen.getByText(path).closest('tr')!;
  const openMenu = (item: Element) => {
    fireEvent.mouseDown(item, { button: 2 });
    fireEvent.contextMenu(item);
  };

  const selectedConflictKeys = () =>
    Array.from(document.querySelectorAll<HTMLElement>('.conflicts-file.selected'), (el) => el.dataset.key);

  it.each([
    ['D-C07', 'keep.txt', 'binary', 'Yours', true],
    ['D-C08', 'chosen[1].txt', 'deletedModified', 'Theirs', false],
  ] as const)(
    '%s: inline %s accepts only the hovered side, not a previous multi-selection',
    async (_, path, kind, side, yours) => {
      const neighbors = ['chosen1.txt', 'other.txt'].map((name) => row('/repo\0' + name, name));
      const picked = row('/repo\0' + path, path, {
        kind,
        mergeable: kind === 'binary',
        yours: 'modified',
        theirs: yours ? 'modified' : 'deleted',
      });
      const pending = deferred<void>();
      rpcTransport.reply('dialogConflictsAccept', pending.promise);
      open('commit.conflicts', payload({ rows: [...neighbors, picked], status: '', showResolvedGroup: false }));
      fireEvent.mouseDown(conflictRow(neighbors[0].path));
      fireEvent.mouseDown(conflictRow(neighbors[1].path), { metaKey: true });
      expect(selectedConflictKeys()).toEqual(neighbors.map((n) => n.key));
      const target = conflictRow(path);
      fireEvent.mouseEnter(target);
      const header = screen.getByRole('columnheader', { name: side }) as HTMLTableCellElement;
      const cell = target.cells[header.cellIndex];
      expect(within(cell).getByText(yours ? 'modified' : 'deleted')).toBeTruthy();
      const accept = within(cell).getByRole('button', { name: 'Accept' });
      fireEvent.mouseDown(accept);
      fireEvent.click(accept);
      expect(accept).toHaveProperty('disabled', true);
      expect(rpcTransport.calls).toMatchObject([
        { scope: 'd1', method: 'dialogConflictsAccept', params: { keys: [picked.key], yours } },
      ]);
      await act(async () => {
        pending.resolve();
      });
      expect(screen.getByText(path)).toBeTruthy(); // the displayed list follows the host, not the RPC return
      act(() =>
        rpcTransport.emitEvent('dialogRowsEvent', {
          dialogId: 'd1',
          rows: payload({ rows: neighbors, showResolvedGroup: false, status: '' }),
        }),
      );
      expect(screen.queryByText(path)).toBeNull();
      for (const n of neighbors) expect(conflictRow(n.path)).toBeTruthy();
      expect(button('Accept and Finish').disabled).toBe(true);
      expect(rpcTransport.calls).toHaveLength(1);
    },
  );

  it('Cmd toggles individual text files in both directions and opens only the remaining selection', async () => {
    const files = ['a.ts', 'b.ts', 'c.ts'].map((path) => row('/repo\0' + path, path));
    open('commit.conflicts', payload({ rows: files }));
    const toggle = (path: string) => fireEvent.mouseDown(conflictRow(path), { metaKey: true });
    toggle('c.ts');
    expect(selectedConflictKeys()).toEqual([files[0].key, files[2].key]);
    toggle('a.ts');
    expect(selectedConflictKeys()).toEqual([files[2].key]);
    toggle('c.ts');
    expect(selectedConflictKeys()).toEqual([]);
    expect(button('Resolve Manually').disabled).toBe(true);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    expect(rpcTransport.calls).toHaveLength(0);
    toggle('c.ts');
    toggle('a.ts');
    expect(button('Resolve Manually').disabled).toBe(false);
    await act(async () => {
      fireEvent.click(button('Resolve Manually'));
    });
    expect(rpcTransport.calls).toMatchObject([
      { scope: 'd1', method: 'dialogConflictsOpen', params: { keys: [files[0].key, files[2].key] } },
    ]);
  });

  it('shrinks a reverse Shift range from the original anchor, including only visible file rows', async () => {
    open('commit.conflicts', payload());
    fireEvent.mouseDown(conflictRow('src/other.ts'));
    fireEvent.mouseDown(conflictRow('src/app.ts'), { shiftKey: true });
    expect(selectedConflictKeys()).toEqual(['a', 'b', 'c']);
    fireEvent.mouseDown(conflictRow('src/login.ts'), { shiftKey: true });
    expect(selectedConflictKeys()).toEqual(['b', 'c']);
    await act(async () => {
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    });
    expect(rpcTransport.calls).toMatchObject([
      { scope: 'd1', method: 'dialogConflictsOpen', params: { keys: ['b', 'c'] } },
    ]);
  });

  it('starts a fresh Shift range if the previous selection is hidden by a collapsed group', async () => {
    open('commit.conflicts', payload());
    fireEvent.mouseDown(conflictRow('src/other.ts'));
    fireEvent.click(screen.getByText('Resolved'));
    expect(button('Resolve Manually').disabled).toBe(true);
    fireEvent.mouseDown(conflictRow('src/app.ts'), { shiftKey: true });
    expect(selectedConflictKeys()).toEqual(['a']);
    fireEvent.mouseDown(conflictRow('src/login.ts'), { shiftKey: true });
    expect(selectedConflictKeys()).toEqual(['a', 'b']);
    fireEvent.click(screen.getByText('Resolved'));
    expect(selectedConflictKeys()).toEqual(['a', 'b']);
    await act(async () => {
      fireEvent.click(button('Resolve Manually'));
    });
    expect(rpcTransport.calls).toMatchObject([
      { scope: 'd1', method: 'dialogConflictsOpen', params: { keys: ['a', 'b'] } },
    ]);
  });

  it('collapses each group independently without changing counts or acting on a partial selection', () => {
    open('commit.conflicts', payload());
    fireEvent.mouseDown(conflictRow('src/other.ts'), { metaKey: true });
    for (const group of ['Resolved', 'Unresolved']) {
      fireEvent.click(screen.getByText(group));
      expect(screen.queryByText('src/app.ts') !== null).toBe(group === 'Resolved');
      expect(screen.queryByText('src/login.ts') !== null).toBe(group === 'Resolved');
      expect(screen.queryByText('src/other.ts') !== null).toBe(group === 'Unresolved');
      expect(within(screen.getByText('Resolved').closest('tr')!).getByText('1 file')).toBeTruthy();
      expect(within(screen.getByText('Unresolved').closest('tr')!).getByText('2 files')).toBeTruthy();
      expect(screen.getByText('1 of 3 files resolved')).toBeTruthy();
      expect(button(group === 'Resolved' ? 'Resolve Manually' : 'Review Changes').disabled).toBe(true);
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
      fireEvent.click(screen.getByText(group));
      expect(selectedConflictKeys()).toEqual(['a', 'c']);
      expect(screen.getByText('1/3')).toBeTruthy();
      expect(screen.getByText('src/login.ts')).toBeTruthy();
      expect(button('Resolve Manually').disabled).toBe(false);
    }
    expect(rpcTransport.calls).toHaveLength(0);
  });

  it('reviews only the selected resolved-but-unreviewed file and waits for a host snapshot before claiming review', async () => {
    const key = '/repo\0src/chosen[1].ts';
    const reviewed = row('/repo\0src/chosen1.ts', 'src/chosen1.ts', { resolved: true, reviewed: true });
    const chosen = row(key, 'src/chosen[1].ts', { resolved: true, reviewed: false, badge: { resolved: 1, total: 1 } });
    const current = payload({
      rows: [reviewed, chosen],
      status: '2 of 2 files resolved',
      canFinish: true,
      canResolveAutomatically: false,
    });
    open('commit.conflicts', current);
    fireEvent.mouseDown(conflictRow(chosen.path));
    expect(button('Review Changes').disabled).toBe(false);
    await act(async () => {
      fireEvent.click(button('Review Changes'));
    });
    expect(rpcTransport.calls).toMatchObject([{ scope: 'd1', method: 'dialogConflictsOpen', params: { keys: [key] } }]);
    expect(selectedConflictKeys()).toEqual([key]);
    expect(button('Review Changes').disabled).toBe(false);
    expect(screen.queryByText('All conflicts have been resolved')).toBeNull();
    act(() =>
      rpcTransport.emitEvent('dialogRowsEvent', {
        dialogId: 'd1',
        rows: {
          ...current,
          rows: [reviewed, { ...chosen, reviewed: true }],
          allResolvedAndReviewed: true,
        },
      }),
    );
    expect(screen.queryByRole('button', { name: 'Review Changes' })).toBeNull();
    expect(screen.getByText('All conflicts have been resolved')).toBeTruthy();
    expect(button('Accept and Finish').disabled).toBe(false);
    expect(rpcTransport.calls).toHaveLength(1);
  });

  it.each([
    ['Yours', true],
    ['Theirs', false],
  ] as const)('accepts %s from the context menu for exactly two unresolved keys', async (side, yours) => {
    const paths = ['chosen[1].txt', 'chosen1.txt', 'keep.txt'];
    open('commit.conflicts', payload({ rows: paths.map((path) => row('/repo\0' + path, path)) }));
    fireEvent.mouseDown(conflictRow(paths[0]));
    fireEvent.mouseDown(conflictRow(paths[2]), { metaKey: true });
    openMenu(conflictRow(paths[0]));
    const entry = screen.getByRole('menuitem', { name: 'Accept ‘' + side + '’' });
    await act(async () => {
      fireEvent.click(entry);
    });
    expect(rpcTransport.calls).toMatchObject([
      {
        scope: 'd1',
        method: 'dialogConflictsAccept',
        params: { keys: ['/repo\0chosen[1].txt', '/repo\0keep.txt'], yours },
      },
    ]);
    expect(screen.getByRole('dialog')).toBeTruthy();
  });

  it('does not offer either side on a mixed selection or hidden conflicts', () => {
    open('commit.conflicts', payload());
    const assertDisabled = () => {
      for (const name of ['Accept ‘Yours’', 'Accept ‘Theirs’']) {
        expect(screen.getByRole('menuitem', { name }).getAttribute('aria-disabled')).toBe('true');
      }
      closePopup();
    };
    fireEvent.mouseDown(conflictRow('src/other.ts'), { metaKey: true });
    openMenu(conflictRow('src/app.ts'));
    assertDisabled();
    fireEvent.mouseDown(conflictRow('src/app.ts'));
    fireEvent.click(screen.getByText('Unresolved'));
    expect(screen.queryByText('src/app.ts')).toBeNull();
    openMenu(screen.getByText('Unresolved'));
    assertDisabled();
    expect(rpcTransport.calls).toHaveLength(0);
  });

  it('guards an in-flight context accept and shows the refusal without closing', async () => {
    const pending = deferred<void>();
    rpcTransport.reply('dialogConflictsAccept', () => pending.promise);
    open('commit.conflicts', payload());
    openMenu(conflictRow('src/app.ts'));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Accept ‘Yours’' }));
    const close = within(document.querySelector<HTMLElement>('.dialog-title')!).getByRole('button', { name: 'Close' });
    close.click();
    expect(rpcTransport.callsOf('dialogClose')).toHaveLength(0);
    expect(button('Resolve Manually').disabled).toBe(true);
    await act(async () => {
      pending.reject(new Error('The selected conflict changed.'));
    });
    expect(await screen.findByText('The selected conflict changed.')).toBeTruthy();
    expect(button('Resolve Manually').disabled).toBe(false);
    expect(rpcTransport.callsOf('dialogConflictsAccept')).toHaveLength(1);
  });

  it.each(['title', 'Escape'])('dismisses only Conflicts via %s without accepting or finishing', async (entry) => {
    const parent = open('commit.conflicts', payload());
    const frame = screen.getByRole('dialog');
    if (entry === 'title') {
      fireEvent.click(
        within(frame.querySelector<HTMLElement>('.dialog-title')!).getByRole('button', { name: 'Close' }),
      );
    } else {
      const container = frame.querySelector<HTMLElement>('.conflicts-box')!;
      const outer = vi.fn();
      frame.addEventListener('keydown', outer);
      openMenu(conflictRow('src/app.ts'));
      expect(screen.getByRole('menu')).toBeTruthy();
      fireEvent.keyDown(container, { key: 'Escape' });
      expect(screen.queryByRole('menu')).toBeNull();
      expect(rpcTransport.calls).toHaveLength(0);
      container.focus();
      expect(document.activeElement).toBe(container);
      fireEvent.keyDown(container, { key: 'Escape' });
      expect(outer).not.toHaveBeenCalled();
    }
    expect(rpcTransport.calls).toMatchObject([{ method: 'dialogClose', args: ['d1', null] }]);
    expect(parent.submit).not.toHaveBeenCalled();
    expect(parent.cancel).not.toHaveBeenCalled();
  });

  it('resolves the selected files manually and closes the dialog', async () => {
    const { cancel } = open('commit.conflicts', payload());
    await act(async () => {
      fireEvent.click(button('Resolve Manually'));
    });
    expect(rpcTransport.paramsOf('dialogConflictsOpen')).toEqual({ keys: ['a'] });
    // The title bar also has a Close button: use the one of the button row.
    const south = document.querySelector('.dialog-south') as HTMLElement;
    await act(async () => {
      fireEvent.click(within(south).getByRole('button', { name: 'Close' }));
    });
    expect(rpcTransport.callsOf('dialogClose')).toHaveLength(1);
    // The host closes the dialog through its event.
    expect(cancel).not.toHaveBeenCalled();
  });

  it.each(['binary', 'deletedModified'])(
    'keeps side selection usable instead of offering a text editor for %s',
    async (kind) => {
      open(
        'commit.conflicts',
        payload({ rows: [row('a', 'conflicted-file', { kind, mergeable: kind === 'binary' })] }),
      );
      expect(button('Resolve Manually').disabled).toBe(true);
      expect(screen.getByText('Accept a side to resolve binary or deleted/modified files.')).toBeTruthy();
      await act(async () => {
        fireEvent.click(button('Resolve Manually'));
        fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
        fireEvent.dblClick(screen.getByText('conflicted-file').closest('tr')!);
      });
      expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(0);
      await act(async () => {
        fireEvent.click(screen.getAllByRole('button', { name: 'Accept' })[0]);
      });
      expect(rpcTransport.paramsOf('dialogConflictsAccept')).toEqual({ keys: ['a'], yours: true });
    },
  );

  it('blocks mixed manual selection but double-click opens only the clicked text file', async () => {
    open('commit.conflicts', payload({ rows: [row('a', 'a.bin', { kind: 'binary' }), row('b', 'b.txt')] }));
    const text = screen.getByText('b.txt').closest('tr')!;
    fireEvent.mouseDown(text, { metaKey: true });
    expect(button('Resolve Manually').disabled).toBe(true);
    await act(async () => {
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    });
    expect(rpcTransport.callsOf('dialogConflictsOpen')).toHaveLength(0);
    await act(async () => {
      fireEvent.dblClick(text);
    });
    expect(rpcTransport.paramsOf('dialogConflictsOpen')).toEqual({ keys: ['b'] });
  });

  it('keeps manual review and partial Revert scoped after resolving simple conflicts', async () => {
    const pending = deferred<void>();
    rpcTransport.reply('dialogConflictsRevert', () => pending.promise);
    const path = 'chosen[1].txt';
    const key = '/repo\0' + path;
    const { cancel } = open(
      'commit.conflicts',
      payload({
        rows: [row(key, path), row('/repo\0chosen1.txt', 'chosen1.txt'), row('/repo\0keep.txt', 'keep.txt')],
      }),
    );
    await act(async () => {
      fireEvent.click(button('Resolve All Simple Conflicts'));
    });
    expect(rpcTransport.callsOf('dialogConflictsResolveAutomatically')).toMatchObject([{ scope: 'd1' }]);
    await act(async () => {
      rpcTransport.emitEvent('dialogRowsEvent', {
        dialogId: 'd1',
        rows: payload({
          rows: [
            row(key, path, { badge: { resolved: 1, total: 2 } }),
            row('/repo\0chosen1.txt', 'chosen1.txt', { resolved: true, badge: { resolved: 1, total: 1 } }),
            row('/repo\0keep.txt', 'keep.txt', { badge: { resolved: 0, total: 1 } }),
          ],
          canResolveAutomatically: false,
          status: '2 conflicts resolved. 2 conflicts in 2 files still require attention',
        }),
      });
    });
    expect(button('Resolve All Simple Conflicts').disabled).toBe(true);
    expect(button('Accept and Finish').disabled).toBe(true);
    expect(conflictRow(path).textContent).toContain('1/2');
    fireEvent.mouseDown(conflictRow('chosen1.txt'));
    expect(button('Review Changes').disabled).toBe(false);
    openMenu(conflictRow(path));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Revert Conflict Resolution' }));
    expect(rpcTransport.callsOf('dialogConflictsRevert')).toMatchObject([{ scope: 'd1', params: { keys: [key] } }]);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(rpcTransport.callsOf('dialogClose')).toHaveLength(0);
    expect(button('Resolve Manually').disabled).toBe(true);
    await act(async () => {
      pending.reject(new Error('Changed outside Rebased'));
    });
    expect(await screen.findByText('Changed outside Rebased')).toBeTruthy();
    expect(button('Resolve Manually').disabled).toBe(false);
    expect(conflictRow(path).textContent).toContain('1/2');
    expect(cancel).not.toHaveBeenCalled();
  });

  it.each([
    ['dialogConflictsResolveAutomatically', 'Resolve All Simple Conflicts'],
    ['dialogConflictsAcceptAndFinish', 'Accept and Finish'],
  ] as const)('shows a guarded Git refusal from %s and keeps the dialog open', async (command, name) => {
    const reason = 'The file changed outside Rebased; stage only this file, then use Continue Merge.';
    rpcTransport.reply(command, () => Promise.reject({ message: reason }));
    const { cancel } = open('commit.conflicts', payload({ canFinish: true }));
    await act(async () => {
      fireEvent.click(button(name));
    });
    expect(await screen.findByText(reason)).toBeTruthy();
    expect(screen.getByRole('dialog')).toBeTruthy();
    expect(cancel).not.toHaveBeenCalled();
  });

  it('does not announce completion or dismiss when Git stops at the next conflict', async () => {
    const pending = deferred<void>();
    rpcTransport.reply('dialogConflictsAcceptAndFinish', () => pending.promise);
    const { cancel } = open(
      'commit.conflicts',
      payload({
        rows: [row('a', 'src/app.ts', { resolved: true, reviewed: true })],
        allResolvedAndReviewed: true,
        canFinish: true,
        canResolveAutomatically: false,
        status: 'All conflicts were resolved automatically',
      }),
    );
    fireEvent.click(button('Accept and Finish'));
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(1);
    const message = 'Git stopped at the next conflict. Close and reopen Conflicts.';
    await act(async () => {
      pending.reject({ message });
    });
    expect(await screen.findByText(message)).toBeTruthy();
    expect(screen.queryByText('All conflicts have been resolved')).toBeNull();
    expect(screen.queryByText('All conflicts were resolved automatically')).toBeNull();
    expect(rpcTransport.callsOf('dialogClose')).toHaveLength(0);
    expect(cancel).not.toHaveBeenCalled();
  });

  it('disables Resolve All Simple Conflicts without simple conflicts and finishes only when allowed', async () => {
    const { submit } = open(
      'commit.conflicts',
      payload({ canResolveAutomatically: false, canFinish: true, allResolvedAndReviewed: true }),
    );
    expect(button('Resolve All Simple Conflicts').disabled).toBe(true);
    expect(screen.getByText('All conflicts have been resolved')).toBeTruthy();
    // Fully resolved: the dialog offers only Close / Accept and Finish.
    expect(screen.queryByRole('button', { name: 'Resolve Manually' })).toBeNull();
    await act(async () => {
      fireEvent.click(button('Accept and Finish'));
    });
    expect(rpcTransport.callsOf('dialogConflictsAcceptAndFinish')).toHaveLength(1);
    // Enter on the frame triggers the same action.
    await act(async () => {
      fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Enter' });
    });
    expect(submit).not.toHaveBeenCalled();
  });

  it('updates the rows when the host pushes a new state and keeps the selection', async () => {
    open('commit.conflicts', payload());
    await act(async () => {
      rpcTransport.emitEvent('dialogRowsEvent', {
        dialogId: 'd1',
        rows: payload({ rows: [row('a', 'src/app.ts', { resolved: true })], status: 'resolved' }),
      });
    });
    await waitFor(() => expect(screen.getByText('resolved')).toBeTruthy());
    expect(screen.queryByText('src/login.ts')).toBeNull();
    expect(document.querySelector('.conflicts-file')?.classList.contains('selected')).toBe(true);
  });

  it('offers Revert Conflict Resolution for a partly merged file', async () => {
    open('commit.conflicts', payload({ rows: [row('a', 'src/app.ts', { badge: { resolved: 1, total: 3 } })] }));
    const table = document.querySelector('.conflicts-table tbody')!;
    fireEvent.contextMenu(table, { clientX: 10, clientY: 10 });
    const item = screen.getByRole('menuitem', { name: 'Revert Conflict Resolution' });
    expect(item.getAttribute('aria-disabled')).toBeNull();
    await act(async () => {
      fireEvent.click(item);
    });
    expect(rpcTransport.paramsOf('dialogConflictsRevert')).toEqual({ keys: ['a'] });
  });

  it('groups the conflicts by directory from the view options', async () => {
    open('commit.conflicts', payload());
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'View Options' }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Group by directory' }));
    });
    // The folder row groups the files; the rows show the base name only.
    await waitFor(() => expect(document.querySelector('.conflicts-table')?.textContent).toContain('src'));
    expect(document.querySelector('.conflicts-table')?.textContent).not.toContain('src/app.ts');
  });
});
