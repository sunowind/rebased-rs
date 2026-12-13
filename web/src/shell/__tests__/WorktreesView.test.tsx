// Component tests for the Worktrees tool window (Wave 3 P3-C). The RPC transport is replaced by a
// manual promise queue so every test decides when (and in which order) the host answers — that is
// what makes the repo-switch race and the load-guard regressions observable.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { WorktreeInfo } from '../../types/bindings';
import { WorktreesView } from '../WorktreesView';
import { closePopup, showMenu } from '../../lib/menu';
import { RpcCallError } from '../../lib/rpc';
import { installDomShims } from '../../test/dom';

installDomShims();

interface PendingCall {
  root: string;
  /** Full params of the call (`{ root, op, path? }`), so mutations can be asserted. */
  params: Record<string, unknown>;
  resolve: (rows: unknown) => void;
  reject: (e: unknown) => void;
}

const rpc = vi.hoisted(() => ({
  calls: [] as PendingCall[],
  invoke: vi.fn(),
}));

// `commands.opsWorktrees(...)` never settles on its own here: the test resolves it.
vi.mock('../../lib/rpc', async () => {
  const base = (await import('../../test/rpcMock')).rpcModule();
  const commands = new Proxy({}, { get: (_t, prop) => (params?: unknown) => rpc.invoke(prop, params) });
  return { ...base, commands, persisted: (_k: string, def: unknown) => def, persist: () => undefined };
});

const worktree = (path: string, extra: Partial<WorktreeInfo> = {}): WorktreeInfo => ({
  path,
  head: '0123456789abcdef0123456789abcdef01234567',
  branch: `branch-${path.split('/').pop()}`,
  bare: false,
  detached: false,
  ...extra,
});

const roots = () => rpc.calls.map((c) => c.root);
const pending = (root: string): PendingCall => {
  const call = rpc.calls.filter((c) => c.root === root).pop();
  if (!call) throw new Error(`no pending RPC for ${root}`);
  return call;
};

/** Settles a pending RPC and lets Preact flush the resulting state updates. */
const settle = async (root: string, rows: WorktreeInfo[] | Error) => {
  await act(async () => {
    const call = pending(root);
    if (rows instanceof Error) call.reject(rows);
    else call.resolve(rows);
  });
};

beforeEach(() => {
  rpc.calls.length = 0;
  rpc.invoke.mockReset();
  rpc.invoke.mockImplementation(
    (_method: string, params: { root: string } & Record<string, unknown>) =>
      new Promise<unknown>((resolve, reject) => {
        rpc.calls.push({ root: params.root, params, resolve, reject });
      }),
  );
});

afterEach(() => {
  closePopup();
  cleanup();
});

describe('WorktreesView', () => {
  it('shows the loading hint until the host answers, then renders the worktree rows', async () => {
    render(<WorktreesView root="/repo" />);

    expect(screen.getByText('Loading…')).toBeTruthy();
    expect(roots()).toEqual(['/repo']);

    await settle('/repo', [
      worktree('/repo'),
      worktree('/repo/build', { branch: 'feature/x' }),
      worktree('/repo/detached', { branch: null, detached: true, head: 'deadbeefcafe1234' }),
      worktree('/repo/locked', { locked: 'on a usb stick' }),
      worktree('/repo/stale', { prunable: 'gone' }),
    ]);

    await waitFor(() => expect(screen.getByText('/repo/build')).toBeTruthy());
    expect(screen.getByText('branch-repo')).toBeTruthy();
    expect(screen.getByText('feature/x')).toBeTruthy();
    // Detached worktrees have no branch to name; locked / prunable ones carry a reason badge.
    expect(screen.getByText('Detached HEAD')).toBeTruthy();
    expect(screen.getByText('on a usb stick')).toBeTruthy();
    expect(screen.getByText('/repo/locked').closest('.worktrees-path')?.getAttribute('title')).toBe('/repo/locked');
    expect(screen.getByText('gone')).toBeTruthy();
    expect(screen.queryByText('Loading…')).toBeNull();
    expect(screen.queryByText('Nothing found')).toBeNull();
  });

  it('renders the empty hint when the repository has no linked worktrees', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', []);

    await waitFor(() => expect(screen.getByText('Nothing found')).toBeTruthy());
    expect(screen.queryByText('Loading…')).toBeNull();
  });

  it('renders the host error instead of pretending the list is empty, with a working retry', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', new Error('git worktree list failed'));

    await waitFor(() => expect(screen.getByText('git worktree list failed')).toBeTruthy());
    expect(screen.getByText('Error')).toBeTruthy();
    expect(screen.queryByText('Nothing found')).toBeNull();

    // Both the toolbar and the error box offer a Refresh button; the error box one is the retry.
    const retry = () =>
      within(screen.getByText('Error').closest('.worktrees-empty') as HTMLElement).getByRole('button', {
        name: 'Refresh',
      });
    fireEvent.click(retry());
    expect(roots()).toEqual(['/repo', '/repo']);
    expect(screen.getByText('git worktree list failed')).toBeTruthy();
    expect(retry()).toHaveProperty('disabled', true);

    await settle('/repo', new Error('repository is unavailable'));
    expect(screen.queryByText('git worktree list failed')).toBeNull();
    expect(screen.getByText('repository is unavailable')).toBeTruthy();
    fireEvent.click(retry());
    expect(screen.getByText('repository is unavailable')).toBeTruthy();
    expect(roots()).toEqual(['/repo', '/repo', '/repo']);

    await settle('/repo', [worktree('/repo')]);
    await waitFor(() => expect(screen.getByText('/repo')).toBeTruthy());
    expect(screen.queryByText('repository is unavailable')).toBeNull();
    expect(screen.queryByText('Error')).toBeNull();
  });

  it('clears the previous repository error on switch and ignores its late retry failure', async () => {
    const { rerender } = render(<WorktreesView root="/a" />);
    await settle('/a', new Error('A failed'));
    const errorBox = screen.getByText('A failed').closest('.worktrees-empty') as HTMLElement;
    fireEvent.click(within(errorBox).getByRole('button', { name: 'Refresh' }));
    expect(screen.getByText('A failed')).toBeTruthy();

    rerender(<WorktreesView root="/b" />);
    expect(screen.queryByText('A failed')).toBeNull();
    expect(screen.getByText('Loading…')).toBeTruthy();
    await settle('/b', new Error('B failed'));
    await settle('/a', new Error('A retry failed'));
    expect(screen.getByText('B failed')).toBeTruthy();
    expect(screen.queryByText('A retry failed')).toBeNull();
    expect(roots()).toEqual(['/a', '/a', '/b']);
  });

  it('does not call the host without an open repository', async () => {
    render(<WorktreesView root={undefined} />);

    await waitFor(() => expect(screen.getByText('Nothing found')).toBeTruthy());
    expect(roots()).toEqual([]);
    expect((screen.getByRole('button', { name: 'Refresh' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('loads the new repository when root switches and ignores the stale response of the old one', async () => {
    const { rerender } = render(<WorktreesView root="/repo-a" />);
    expect(roots()).toEqual(['/repo-a']);

    // The switch happens while /repo-a is still in flight: /repo-b must be requested on its own.
    rerender(<WorktreesView root="/repo-b" />);
    expect(roots()).toEqual(['/repo-a', '/repo-b']);

    await settle('/repo-b', [worktree('/repo-b')]);
    await waitFor(() => expect(screen.getByText('/repo-b')).toBeTruthy());

    // The late answer of the abandoned repository must not overwrite the current list...
    await settle('/repo-a', [worktree('/repo-a')]);
    expect(screen.queryByText('/repo-a')).toBeNull();
    expect(screen.getByText('/repo-b')).toBeTruthy();
    expect(screen.queryByText('Loading…')).toBeNull();

    // Fail an actual pending request, not the already settled first load of B.
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    rerender(<WorktreesView root="/repo-c" />);
    expect(roots()).toEqual(['/repo-a', '/repo-b', '/repo-b', '/repo-c']);
    await settle('/repo-c', [worktree('/repo-c')]);
    await waitFor(() => expect(screen.getByText('/repo-c')).toBeTruthy());

    await settle('/repo-b', new Error('repo-b is gone'));
    expect(screen.queryByText('repo-b is gone')).toBeNull();
    expect(screen.queryByText('Error')).toBeNull();
    expect(screen.getByText('/repo-c')).toBeTruthy();
  });

  it('does not let an earlier visit to the same root replace its current worktree list', async () => {
    const { rerender } = render(<WorktreesView root="/a" />);
    const first = pending('/a');
    rerender(<WorktreesView root="/b" />);
    rerender(<WorktreesView root="/a" />);
    await settle('/a', [worktree('/a/current')]);
    await act(async () => first.resolve([worktree('/a/outdated')]));
    expect(screen.getByText('/a/current')).toBeTruthy();
    expect(screen.queryByText('/a/outdated')).toBeNull();
  });

  it('ignores the double click on Refresh while a manual load is in flight', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', [worktree('/repo')]);
    await waitFor(() => expect(screen.getByText('/repo')).toBeTruthy());

    const refresh = screen.getByRole('button', { name: 'Refresh' }) as HTMLButtonElement;
    fireEvent.click(refresh);
    expect(roots()).toHaveLength(2);
    expect(refresh.disabled).toBe(true);

    // Second click of a double click: either swallowed by the disabled button or by the load guard.
    fireEvent.click(refresh);
    fireEvent.click(refresh);
    expect(roots()).toHaveLength(2);

    await settle('/repo', [worktree('/repo'), worktree('/repo/second')]);
    await waitFor(() => expect(screen.getByText('/repo/second')).toBeTruthy());
    expect(refresh.disabled).toBe(false);
    expect(roots()).toHaveLength(2);
  });

  it('removes a linked worktree only after the inline confirmation, then reloads the list', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', [worktree('/repo'), worktree('/repo/build')]);
    await waitFor(() => expect(screen.getByText('/repo/build')).toBeTruthy());

    const mainRow = screen.getByText('branch-repo').closest('.worktrees-row') as HTMLElement;
    const linkedRow = screen.getByText('branch-build').closest('.worktrees-row') as HTMLElement;
    expect(within(mainRow).getByRole('button', { name: 'The main worktree cannot be removed' })).toHaveProperty(
      'disabled',
      true,
    );

    fireEvent.click(within(linkedRow).getByRole('button', { name: 'Remove…' }));
    expect(screen.getByRole('alertdialog', { name: 'Remove Worktree' })).toBeTruthy();
    // Opening the prompt is not a mutation: the host is not called yet.
    expect(roots()).toEqual(['/repo']);

    fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(pending('/repo').params).toMatchObject({ root: '/repo', op: 'remove', path: '/repo/build' });

    await act(async () => pending('/repo').resolve(null));
    await act(async () => pending('/repo').resolve([worktree('/repo')]));

    await waitFor(() => expect(screen.queryByText('/repo/build')).toBeNull());
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(screen.queryByText('Error')).toBeNull();
  });

  it.each(['outcome', 'rejection', 'ignored files'])(
    'keeps the list and offers to open the exact worktree after a removal refusal (%s)',
    async (kind) => {
      const onOpenWorktree = vi.fn();
      render(<WorktreesView root="/repo" onOpenWorktree={onOpenWorktree} />);
      const linked = '/private/tmp/a-long-path/pr-11';
      await settle('/repo', [worktree('/repo'), worktree(linked, { branch: 'pr-11' }), worktree('/other')]);
      const row = screen.getByText(linked).closest('.worktrees-row') as HTMLElement;
      fireEvent.click(within(row).getByRole('button', { name: 'Remove…' }));
      const dialog = screen.getByRole('alertdialog');
      expect(within(dialog).getByText('Remove worktree “pr-11”?')).toBeTruthy();
      expect(within(dialog).getByText(linked)).toBeTruthy();
      fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));
      const request = pending('/repo');
      expect(request.params).toEqual({ root: '/repo', op: 'remove', path: linked });
      const error = `fatal: '${linked}' contains modified or untracked files, use --force to delete it`;
      await act(async () => {
        if (kind === 'ignored files') request.reject(new RpcCallError('worktree.ignoredFiles', 'host refusal', false));
        else if (kind === 'rejection') request.reject(new Error(error));
        else request.resolve({ status: 'error', message: 'git worktree remove failed', output: error });
      });

      expect(screen.getByText('/repo')).toBeTruthy();
      expect(screen.getByText('/other')).toBeTruthy();
      expect(within(row).getByRole('alert').textContent).toBe(
        kind === 'ignored files'
          ? 'This worktree contains ignored files. It was not removed.'
          : 'This worktree has modified or untracked files. It was not removed.',
      );
      expect(screen.queryByText(error)).toBeNull();
      const recovery = within(row).getByRole('button', { name: 'Open Worktree' });
      fireEvent.click(recovery);
      expect(onOpenWorktree).toHaveBeenCalledExactlyOnceWith(linked);
      expect(rpc.calls.map((c) => c.params)).toEqual([{ root: '/repo', op: 'list' }, request.params]);
    },
  );

  it('cancels the remove confirmation with Escape without calling the host', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', [worktree('/repo'), worktree('/repo/build')]);
    await waitFor(() => expect(screen.getByText('branch-build')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Remove…' }));
    expect(screen.getByRole('alertdialog')).toBeTruthy();
    await act(async () => {
      fireEvent.keyDown(document, { key: 'Escape' });
    });
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(roots()).toEqual(['/repo']);
  });

  it('discards a pending Remove prompt when switching repositories, even on returning', async () => {
    const { rerender } = render(<WorktreesView root="/a" />);
    await settle('/a', [worktree('/a'), worktree('/a/linked')]);
    fireEvent.click(screen.getByRole('button', { name: 'Remove…' }));
    expect(screen.getByRole('alertdialog').textContent).toContain('/a/linked');

    rerender(<WorktreesView root="/b" />);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    await settle('/b', [worktree('/b'), worktree('/b/linked')]);
    fireEvent.click(screen.getByRole('button', { name: 'Remove…' }));
    expect(screen.getByRole('alertdialog').textContent).toContain('/b/linked');
    rerender(<WorktreesView root="/a" />);
    await settle('/a', [worktree('/a'), worktree('/a/linked')]);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(rpc.calls.map((c) => c.params)).toEqual(['/a', '/b', '/a'].map((root) => ({ root, op: 'list' })));
  });

  it.each(['success', 'refusal', 'rejection'])(
    'ignores a late Remove %s after switching repositories',
    async (result) => {
      const { rerender } = render(<WorktreesView root="/a" />);
      await settle('/a', [worktree('/a/linked')]);
      fireEvent.click(screen.getByRole('button', { name: 'Remove…' }));
      fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
      const removal = pending('/a');
      expect(removal.params).toEqual({ root: '/a', op: 'remove', path: '/a/linked' });

      rerender(<WorktreesView root="/b" />);
      await settle('/b', [worktree('/b/linked')]);
      await act(async () => {
        if (result === 'rejection') removal.reject(new Error('A unavailable'));
        else removal.resolve(result === 'success' ? null : { status: 'error', message: 'A busy' });
      });
      expect(roots()).toEqual(['/a', '/a', '/b']);
      expect(screen.queryByText('Error')).toBeNull();
      expect(screen.getByText('/b/linked')).toBeTruthy();
    },
  );

  it('prunes stale worktree records from the toolbar and reports a host refusal', async () => {
    render(<WorktreesView root="/repo" />);
    await settle('/repo', [worktree('/repo'), worktree('/repo/stale', { prunable: 'gone' })]);
    await waitFor(() => expect(screen.getByText('gone')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Prune Stale Worktrees' }));
    expect(pending('/repo').params).toMatchObject({ root: '/repo', op: 'prune' });

    await act(async () => pending('/repo').resolve({ status: 'error', message: 'fatal: not a git repository' }));
    await waitFor(() => expect(screen.getByText('fatal: not a git repository')).toBeTruthy());
    expect(screen.getByText('Error')).toBeTruthy();
  });
});

describe('B221/B225 worktree context menu', () => {
  const main = worktree('/main/project', { head: '1'.repeat(40) });
  const linked = worktree('/linked/project', { head: '2'.repeat(40) });
  const label = 'Open Remote in Browser';
  const context = (path: string) => fireEvent.contextMenu(screen.getByText(path));
  const choose = (path: string, name = label) => {
    context(path);
    const item = screen.getByRole('menuitem', { name });
    expect(item.getAttribute('aria-disabled')).not.toBe('true');
    fireEvent.click(item);
  };
  const show = async () => {
    const view = render(<WorktreesView root={main.path} />);
    await settle(main.path, [main, linked]);
    return view;
  };

  it.each([main, linked])(
    'B221 binds all four menu entries to $path, with the revision only on Remote',
    async (row) => {
      await show();
      context(row.path);
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(rpc.invoke).toHaveBeenCalledTimes(1);
      for (const name of ['Open in Editor', 'Reveal in Finder', 'Open in Terminal', label]) choose(row.path, name);
      expect(rpc.invoke.mock.calls).toEqual([
        ['opsWorktrees', { root: main.path, op: 'list' }],
        ['appOpenInEditor', { root: row.path }],
        ['appRevealInFinder', { root: row.path }],
        ['appOpenInTerminal', { root: row.path }],
        ['appOpenRemoteInBrowser', { root: row.path, hash: row.head }],
      ]);
    },
  );

  it.each(['switch', 'refresh', 'unmount'])('B221 closes only the worktree menu on %s', async (action) => {
    const view = await show();
    context(linked.path);
    expect(screen.getByRole('menuitem', { name: label })).toBeTruthy();
    if (action === 'switch') view.rerender(<WorktreesView root="/other" />);
    else if (action === 'refresh') fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    else view.unmount();
    expect(screen.queryByRole('menuitem', { name: label })).toBeNull();
    expect(rpc.invoke.mock.calls.every(([method]) => method === 'opsWorktrees')).toBe(true);
  });

  it.each(['the repository has no remote', 'unrecognized remote URL: /private/path.git'])(
    'B225 reports %s on the linked row without exposing the remote or replacing the list',
    async (reason) => {
      await show();
      choose(linked.path);
      await settle(linked.path, new Error(reason));
      const row = screen.getByText(linked.path).closest<HTMLElement>('.worktrees-row')!;
      expect(within(row).getByRole('alert').textContent).toMatch(/browser.*remote/i);
      expect(screen.queryByText(/private\/path/)).toBeNull();
      expect(screen.getByText(main.path)).toBeTruthy();
      expect(rpc.invoke).toHaveBeenCalledTimes(2);
      choose(linked.path);
      await act(async () => pending(linked.path).resolve(undefined));
      expect(screen.queryByRole('alert')).toBeNull();
      expect(rpc.invoke.mock.calls.slice(1)).toEqual(
        [1, 2].map(() => ['appOpenRemoteInBrowser', { root: linked.path, hash: linked.head }]),
      );
    },
  );

  it('B221 does not close another popup when its panel unmounts', async () => {
    const view = await show();
    context(linked.path);
    showMenu([{ label: 'Unrelated', action: () => {} }], { x: 0, y: 0 });
    view.unmount();
    expect(screen.getByRole('menuitem', { name: 'Unrelated' })).toBeTruthy();
  });

  it('B225 ignores a late failure after a newer row opens successfully', async () => {
    await show();
    choose(linked.path);
    choose(main.path);
    await act(async () => pending(main.path).resolve(undefined));
    await settle(linked.path, new Error('no remote'));
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('B225 does not attach an earlier failure to a newer visit to the same repository', async () => {
    const view = await show();
    choose(linked.path);
    const late = pending(linked.path);
    view.rerender(<WorktreesView root="/other" />);
    view.rerender(<WorktreesView root={main.path} />);
    await settle(main.path, [main, linked]);
    await act(async () => late.reject(new Error('no remote')));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByText(linked.path)).toBeTruthy();
  });
});
