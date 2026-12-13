// Branches popup content (web/src/commit/branchesPopupContent.tsx): subscribes to
// `branchesFetchingEvent` so the Fetch button transitions to `Fetching…` while a fetch runs and
// restores once finished, cleaning up both event listeners on unmount.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BranchesState } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { useState } from 'preact/hooks';
import { closePopup } from '../../lib/menu';
import { BranchesPopup } from '../../shell/BranchesPopup';
import { BranchesPopupContent } from '../branchesPopupContent';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const branchesState = (patch: Partial<BranchesState> = {}): BranchesState => ({
  mac: true,
  repos: [
    {
      root: '/repo',
      name: 'rebased',
      branch: 'main',
      operation: 'none',
      recent: [],
      refs: [{ name: 'main', fullName: 'refs/heads/main', type: 'local' }],
    },
  ],
  sync: false,
  common: [],
  top: [],
  settings: {
    groupByDirectory: false,
    groupByRepository: false,
    showRecent: true,
    showTags: true,
    searchActions: true,
    syncControl: false,
  },
  fetching: false,
  ...patch,
});

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.reply('branchesReady', branchesState());
  rpcTransport.reply('branchesFetch', null);
});

afterEach(() => {
  closePopup();
  cleanup();
});

describe('BranchesPopupContent: fetch indicator', () => {
  it('shows Fetching… on branchesFetchingEvent(true) and restores Fetch on (false)', async () => {
    const { container, unmount } = render(<BranchesPopupContent autoFocus={false} />);

    await waitFor(() => {
      expect(container.querySelector('[data-tip="Fetch"]')).toBeTruthy();
    });
    expect(container.querySelector('.branches-fetching')).toBeNull();
    expect(rpcTransport.listenerCount('events', 'branchesStateEvent')).toBe(1);
    expect(rpcTransport.listenerCount('events', 'branchesFetchingEvent')).toBe(1);

    await act(async () => {
      fireEvent.click(container.querySelector('[data-tip="Fetch"]')!);
    });
    expect(rpcTransport.callsOf('branchesFetch')).toHaveLength(1);

    await act(async () => {
      rpcTransport.emitEvent('branchesFetchingEvent', { fetching: true });
    });
    expect(container.querySelector('.branches-fetching')?.getAttribute('data-tip')).toBe('Fetching…');
    expect(container.querySelector('[data-tip="Fetch"]')).toBeNull();

    // A state snapshot with fetching=false must not drop the active spinner until fetching finishes.
    await act(async () => {
      rpcTransport.emitEvent('branchesStateEvent', { state: branchesState({ fetching: false }) });
    });
    expect(container.querySelector('.branches-fetching')).toBeTruthy();

    await act(async () => {
      rpcTransport.emitEvent('branchesFetchingEvent', { fetching: false });
    });
    expect(container.querySelector('.branches-fetching')).toBeNull();
    expect(container.querySelector('[data-tip="Fetch"]')).toBeTruthy();

    unmount();
    expect(rpcTransport.listenerCount('events', 'branchesStateEvent')).toBe(0);
    expect(rpcTransport.listenerCount('events', 'branchesFetchingEvent')).toBe(0);
  });
});

describe('BranchesPopup: scoped keyboard navigation and dismissal', () => {
  const local = (name: string) => ({
    name,
    fullName: 'refs/heads/' + name,
    type: 'local' as const,
    current: name === 'main',
    hash: 'a'.repeat(40),
  });
  const show = async (long = false, remote = false) => {
    const repos = ['alpha', 'beta'].map((name, i) => ({
      ...branchesState().repos[0],
      name,
      root: '/' + name,
      headHash: (i ? 'b' : 'c').repeat(40),
      refs: [
        local('main'),
        { ...local('topic'), upstream: 'origin/topic' },
        ...(remote
          ? [
              {
                type: 'remote' as const,
                name: 'origin/topic',
                fullName: 'refs/remotes/origin/topic',
                remote: 'origin',
                hash: (i ? 'd' : 'e').repeat(40),
              },
            ]
          : []),
        ...(i ? [local('release')] : long ? Array.from({ length: 40 }, (_, n) => local('extra' + (n + 1))) : []),
      ],
    }));
    rpcTransport.reply('branchesReady', branchesState({ repos, top: [{ label: 'New Branch…', action: 'create' }] }));
    const close = vi.fn();
    function Host() {
      const [open, setOpen] = useState(true);
      return (
        <>
          <button type="button">Outside</button>
          {open && (
            <BranchesPopup
              anchor={new DOMRect(20, 10, 75, 30)}
              onClose={() => {
                close();
                setOpen(false);
              }}
            />
          )}
        </>
      );
    }
    render(<Host />);
    const search = (await screen.findByRole('textbox')) as HTMLInputElement;
    await waitFor(() => expect(document.activeElement).toBe(search));
    const list = screen.getByRole('listbox', { name: 'Branches' });
    const key = (key: string) => {
      fireEvent.keyDown(document.activeElement!, { key });
      // jsdom does not emit scroll after a programmatic scrollTop change.
      fireEvent.scroll(list);
    };
    const selected = () => within(list).getByRole('option', { selected: true }).getAttribute('data-id');
    const query = (value: string) => fireEvent.input(search, { target: { value } });
    return { close, search, list, key, selected, query };
  };

  it('C09.24: common stars change only the differing clones; submenu requires an explicit repository', async () => {
    const grouped = (both: boolean) =>
      branchesState({
        sync: true,
        repos: ['alpha', 'beta'].map((name, i) => ({
          ...branchesState().repos[0],
          name,
          root: '/' + name,
          refs: [{ ...local('topic'), favorite: !i || both }, ...(i ? [local('release')] : [])],
        })),
        common: [{ ...local('topic'), hash: null, favorite: both }],
      });
    const onError = vi.fn();
    rpcTransport.replies({
      branchesReady: grouped(false),
      branchesRunRef: null,
      branchesToggleFavorite: null,
      branchesRefActions: [{ label: 'Checkout', action: 'checkout' }],
    });
    render(<BranchesPopupContent onError={onError} />);
    const list = await screen.findByRole('listbox');
    const row = (id: string) => list.querySelector<HTMLElement>('[data-id="' + id + '"]')!;
    const common = () => row('*|local|refs/heads/topic');
    const star = () => common().querySelector('button')!;
    expect(within(list).getAllByText('topic')).toHaveLength(1);
    expect(within(list).queryByText('release')).toBeNull();
    fireEvent.contextMenu(common());
    expect(onError).toHaveBeenCalledOnce();
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
    const set = (root: string, arg: string) => ({ action: 'toggleFavorite', root, name: 'topic', type: 'local', arg });
    const requests = () => rpcTransport.callsOf('branchesRunRef').map((c) => c.params);
    await act(async () => {
      fireEvent.click(star());
    });
    expect(requests()).toEqual([set('/beta', 'add')]);
    act(() => rpcTransport.emitEvent('branchesStateEvent', { state: grouped(true) }));
    expect(star().getAttribute('aria-label')).toBe('Remove from Favorites');
    await act(async () => {
      fireEvent.click(star());
    });
    expect(requests()).toEqual([set('/beta', 'add'), set('/alpha', 'remove'), set('/beta', 'remove')]);
    fireEvent.click(row('/beta|repo'));
    expect(within(list).getAllByText('topic')).toHaveLength(2);
    expect(within(list).getByText('release')).toBeTruthy();
    fireEvent.contextMenu(row('/beta|local|refs/heads/topic'));
    expect(await screen.findByRole('menuitem', { name: 'Checkout' })).toBeTruthy();
    expect(rpcTransport.paramsOf('branchesRefActions')).toEqual({ root: '/beta', type: 'local', name: 'topic' });
    expect(requests()).toHaveLength(3);
    expect(rpcTransport.callsOf('branchesSetSetting')).toHaveLength(0);
    expect(rpcTransport.callsOf('branchesToggleFavorite')).toHaveLength(0);
  });

  it('matches branches and repository names without leaving unrelated rows or a phantom selection', async () => {
    const { list, query, selected } = await show();
    query('RELease');
    await waitFor(() => expect(selected()).toBe('/beta|local|refs/heads/release'));
    expect(within(list).queryByText('alpha')).toBeNull();
    expect(within(list).getByText('beta')).toBeTruthy();
    query('alpha');
    expect(within(list).queryByText('beta')).toBeNull();
    expect(within(list).getByText('alpha')).toBeTruthy();
    query('zzz');
    expect(within(list).getByText('Nothing found')).toBeTruthy();
    expect(within(list).queryAllByRole('option')).toHaveLength(0);
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
  });

  it('skips separators and wraps between the first action and the last eligible ref', async () => {
    const { key, selected } = await show();
    key('Home');
    expect(selected()).toBe('action:New Branch…');
    key('ArrowDown');
    expect(selected()).toBe('/alpha|repo');
    key('ArrowUp');
    expect(selected()).toBe('action:New Branch…');
    key('ArrowUp');
    expect(selected()).toBe('/beta|local|refs/heads/topic');
    key('ArrowDown');
    expect(selected()).toBe('action:New Branch…');
    key('End');
    expect(selected()).toBe('/beta|local|refs/heads/topic');
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
  });

  it.each([
    ["Tracked Branch 'origin/topic'…", 'ideagittool.branch.trackRemote'],
    ['Push…', 'ideagittool.branch.push'],
    ['Update', 'ideagittool.branch.update'],
  ])('C09.22/23: %s opens only for the focused non-current branch in the second clone', async (label, action) => {
    const { key, selected, list } = await show(true);
    rpcTransport.reply('branchesRefActions', [{ label, action }]);
    rpcTransport.reply('branchesRunRef', null);
    list.focus();
    key('End');
    expect(list.scrollTop).toBeGreaterThan(0);
    const addr = { root: '/beta', type: 'local', name: 'topic' };
    const open = async () => {
      await act(async () => {
        key('Enter');
        await Promise.resolve();
      });
      expect(selected()).toBe('/beta|local|refs/heads/topic');
      expect(rpcTransport.paramsOf('branchesRefActions')).toEqual(addr);
      return screen.findByRole('menuitem', { name: label });
    };
    await open();
    key('Escape');
    expect(document.activeElement).toBe(list);
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(0);
    fireEvent.click(await open());
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(1);
    expect(rpcTransport.paramsOf('branchesRunRef')).toEqual({
      ...addr,
      action,
      ...(label === 'Push…'
        ? {}
        : {
            currentBranch: 'main',
            expectedHead: 'b'.repeat(40),
            expectedHash: 'a'.repeat(40),
            arg: 'origin/topic',
          }),
    });
  });

  it('pages through a virtual list and back while the list retains focus', async () => {
    const { key, selected, list } = await show(true);
    list.focus();
    key('Home');
    key('PageDown');
    expect(selected()).toBe('/alpha|local|refs/heads/extra20');
    key('PageDown');
    expect(selected()).toBe('/beta|local|refs/heads/main');
    const down = list.scrollTop;
    expect(down).toBeGreaterThan(0);
    key('PageUp');
    expect(selected()).toBe('/alpha|local|refs/heads/extra20');
    key('PageUp');
    expect(selected()).toBe('action:New Branch…');
    expect(list.scrollTop).toBe(0);
    expect(document.activeElement).toBe(list);
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
  });

  it.each(['Enter', 'ArrowRight'])('opens only the chosen root’s ref submenu on %s', async (shortcut) => {
    const { key, selected, search, list } = await show();
    rpcTransport.reply('branchesRefActions', [{ label: 'Compare with Current', action: 'compare' }]);
    key('End');
    expect(selected()).toBe('/beta|local|refs/heads/topic');
    expect(document.activeElement).toBe(search);
    fireEvent.keyDown(search, { key: shortcut, isComposing: true });
    expect(rpcTransport.callsOf('branchesRefActions')).toHaveLength(0);
    await act(async () => {
      key(shortcut);
      await Promise.resolve();
    });
    expect(await screen.findByRole('menuitem', { name: 'Compare with Current' })).toBeTruthy();
    expect(rpcTransport.paramsOf('branchesRefActions')).toEqual({ root: '/beta', type: 'local', name: 'topic' });
    key('ArrowDown');
    expect(selected()).toBe('/beta|local|refs/heads/topic');
    key('Escape');
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(list);
    expect(rpcTransport.methods()).toEqual(['branchesReady', 'branchesRefActions']);
  });

  it.each([
    { key: 'Enter', isComposing: true },
    { key: 'Escape', isComposing: true },
    { key: 'Enter', keyCode: 229 },
    { key: 'Escape', keyCode: 229 },
  ])('leaves an active ref menu untouched during composition: %o', async (ime) => {
    const { key, search, close } = await show();
    rpcTransport.reply('branchesRefActions', [{ label: 'Compare with Current', action: 'compare' }]);
    rpcTransport.reply('branchesRunRef', null);
    key('End');
    await act(async () => {
      key('Enter');
      await Promise.resolve();
    });
    key('ArrowDown');
    const allowed = fireEvent.keyDown(search, { ...ime, cancelable: true });
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(0);
    expect(screen.getByRole('menuitem', { name: 'Compare with Current' })).toBeTruthy();
    expect(allowed).toBe(true);
    expect(close).not.toHaveBeenCalled();
    key(ime.key);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(ime.key === 'Enter' ? 1 : 0);
    if (ime.key === 'Enter') {
      expect(rpcTransport.paramsOf('branchesRunRef')).toEqual({
        root: '/beta',
        type: 'local',
        name: 'topic',
        action: 'compare',
        currentBranch: 'main',
        expectedHead: 'b'.repeat(40),
        expectedHash: 'a'.repeat(40),
      });
    }
    expect(close).not.toHaveBeenCalled();
  });

  it.each([
    ["Rebase 'main' onto 'topic'", 'ideagittool.branch.rebaseCurrentOnto'],
    ["Merge 'topic' into 'main'", 'ideagittool.branch.mergeIntoCurrent'],
  ])('C08.13/14: %s carries the branch popup snapshot for the second clone', async (label, action) => {
    const { key } = await show();
    rpcTransport.reply('branchesRefActions', [{ label, action }]);
    rpcTransport.reply('branchesRunRef', null);
    key('End');
    await act(async () => {
      key('Enter');
      await Promise.resolve();
    });
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(1);
    expect(rpcTransport.paramsOf('branchesRunRef')).toEqual({
      root: '/beta',
      type: 'local',
      name: 'topic',
      action,
      currentBranch: 'main',
      expectedHead: 'b'.repeat(40),
      expectedHash: 'a'.repeat(40),
    });
  });

  it.each([
    ["Checkout and Rebase onto 'main'", 'ideagittool.branch.checkoutAndRebase', {}],
    ['Checkout and Update', 'ideagittool.branch.checkoutAndUpdate', { arg: 'origin/topic' }],
  ] as const)('C08.07/08: %s pins the checkout and its intended second operation', async (label, action, extra) => {
    const { key } = await show();
    rpcTransport.reply('branchesRefActions', [{ label, action }]);
    rpcTransport.reply('branchesRunRef', null);
    key('End');
    await act(async () => {
      key('Enter');
      await Promise.resolve();
    });
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(1);
    expect(rpcTransport.paramsOf('branchesRunRef')).toEqual({
      root: '/beta',
      type: 'local',
      name: 'topic',
      action,
      currentBranch: 'main',
      expectedHead: 'b'.repeat(40),
      expectedHash: 'a'.repeat(40),
      ...extra,
    });
  });

  it.each(['Merge', 'Rebase'])('C08.20/21: Pull using %s sends exactly the clicked popup ref to B', async (mode) => {
    const { key } = await show(false, true);
    const label = "Pull into 'main' Using " + mode;
    const action = 'ideagittool.branch.pull' + mode;
    rpcTransport.reply('branchesRefActions', [{ label, action }]);
    rpcTransport.reply('branchesRunRef', null);
    key('End');
    await act(async () => {
      key('Enter');
      await Promise.resolve();
    });
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
    expect(rpcTransport.callsOf('branchesRunRef')).toHaveLength(1);
    expect(rpcTransport.paramsOf('branchesRunRef')).toEqual({
      root: '/beta',
      type: 'remote',
      name: 'origin/topic',
      action,
      currentBranch: 'main',
      expectedHead: 'b'.repeat(40),
      expectedHash: 'd'.repeat(40),
    });
  });

  it('walks to the enclosing section and collapses only that repository’s rows', async () => {
    const { list, key, selected } = await show();
    list.focus();
    key('End');
    key('ArrowLeft');
    expect(selected()).toBe('/beta|local|section');
    key('ArrowLeft');
    expect(within(list).getAllByText('topic')).toHaveLength(1);
    expect(within(list).queryByText('release')).toBeNull();
    key('ArrowLeft');
    expect(selected()).toBe('/beta|repo');
    expect(document.activeElement).toBe(list);
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
  });

  it('clears the query before closing on a second Escape', async () => {
    const { search, query, close, key } = await show();
    query('topic');
    expect(search.value).toBe('topic');
    key('Escape');
    expect(search.value).toBe('');
    expect(document.activeElement).toBe(search);
    expect(close).not.toHaveBeenCalled();
    key('Escape');
    expect(close).toHaveBeenCalledOnce();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(rpcTransport.methods()).toEqual(['branchesReady']);
  });

  it('ignores a menu response if keyboard selection has since moved to another branch', async () => {
    const { key, selected } = await show();
    const pending = deferred<{ label: string }[]>();
    rpcTransport.reply('branchesRefActions', pending.promise);
    key('End');
    key('Enter');
    key('ArrowUp');
    expect(selected()).toBe('/beta|local|refs/heads/release');
    await act(async () => {
      pending.resolve([{ label: 'Stale Action' }]);
      await pending.promise;
    });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.methods()).toEqual(['branchesReady', 'branchesRefActions']);
  });

  it('dismisses on outside press without reopening a late branch submenu', async () => {
    const { close, key, search } = await show();
    const pending = deferred<{ label: string }[]>();
    rpcTransport.reply('branchesRefActions', pending.promise);
    // The shell deliberately installs outside-click handling on the next task.
    await new Promise((resolve) => window.setTimeout(resolve));
    fireEvent.mouseDown(search);
    expect(close).not.toHaveBeenCalled();
    key('End');
    key('Enter');
    expect(rpcTransport.paramsOf('branchesRefActions')).toMatchObject({ root: '/beta', name: 'topic' });
    fireEvent.mouseDown(screen.getByText('Outside'));
    expect(close).toHaveBeenCalledOnce();
    expect(screen.queryByRole('dialog')).toBeNull();
    await act(async () => {
      pending.resolve([{ label: 'Stale Action' }]);
      await pending.promise;
    });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.methods()).toEqual(['branchesReady', 'branchesRefActions']);
  });
});
