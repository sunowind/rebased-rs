import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { createRef } from 'preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { TopToolbar } from '../TopToolbar';

afterEach(cleanup);

describe('repository tab keyboard activation', () => {
  it.each(['Enter', ' '])('does not consume %j from the nested close button', (key) => {
    const onSelectRepo = vi.fn();
    const onCloseRepo = vi.fn();
    const root = '/repo/alpha';
    render(
      <TopToolbar
        repos={[
          { root, name: 'alpha', activeBranch: 'main', headShort: null, ahead: 0, behind: 0, hasTrackedChanges: false },
        ]}
        activeRoot={root}
        consoleVisible={false}
        branchesOpen={false}
        branchPillRef={createRef<HTMLButtonElement>()}
        onSelectRepo={onSelectRepo}
        onCloseRepo={onCloseRepo}
        onPickRepo={vi.fn()}
        onToggleBranches={vi.fn()}
        onFetch={vi.fn()}
        onUpdateProject={vi.fn()}
        onCommit={vi.fn()}
        onPush={vi.fn()}
        onToggleConsole={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );
    const close = screen.getByRole('button', { name: 'Close alpha' });
    close.focus();
    expect(document.activeElement).toBe(close);
    // jsdom does not synthesize keyboard button activation. The default
    // is left to the browser, and the separate click verifies repo scope.
    expect(fireEvent.keyDown(close, { key })).toBe(true);
    expect(onSelectRepo).not.toHaveBeenCalled();
    fireEvent.click(close);
    expect(onCloseRepo).toHaveBeenCalledExactlyOnceWith(root);
    expect(onSelectRepo).not.toHaveBeenCalled();

    const tab = screen.getByRole('tab');
    tab.focus();
    expect(document.activeElement).toBe(tab);
    expect(fireEvent.keyDown(tab, { key })).toBe(false);
    expect(onSelectRepo).toHaveBeenCalledExactlyOnceWith(root);
    expect(onCloseRepo).toHaveBeenCalledTimes(1);
  });

  it('exposes the full branch name in the top toolbar pill tooltip', () => {
    const longBranch = 'feature/very-long-branch-name-that-would-exceed-280px-easily';
    render(
      <TopToolbar
        repos={[
          {
            root: '/repo/alpha',
            name: 'alpha',
            activeBranch: longBranch,
            headShort: null,
            ahead: 1,
            behind: 2,
            hasTrackedChanges: false,
          },
        ]}
        activeRoot="/repo/alpha"
        consoleVisible={false}
        branchesOpen={false}
        branchPillRef={createRef<HTMLButtonElement>()}
        onSelectRepo={vi.fn()}
        onCloseRepo={vi.fn()}
        onPickRepo={vi.fn()}
        onToggleBranches={vi.fn()}
        onFetch={vi.fn()}
        onUpdateProject={vi.fn()}
        onCommit={vi.fn()}
        onPush={vi.fn()}
        onToggleConsole={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );
    const pill = document.querySelector<HTMLButtonElement>('.branch-pill')!;
    expect(pill.textContent).toContain(longBranch);
    expect(pill.getAttribute('data-tip')).toContain(longBranch);
  });

  it('exposes Detached HEAD in the branch pill tooltip when HEAD is detached', () => {
    render(
      <TopToolbar
        repos={[
          {
            root: '/repo/alpha',
            name: 'alpha',
            activeBranch: null,
            headShort: 'abc1234',
            ahead: 0,
            behind: 0,
            hasTrackedChanges: false,
          },
        ]}
        activeRoot="/repo/alpha"
        consoleVisible={false}
        branchesOpen={false}
        branchPillRef={createRef<HTMLButtonElement>()}
        onSelectRepo={vi.fn()}
        onCloseRepo={vi.fn()}
        onPickRepo={vi.fn()}
        onToggleBranches={vi.fn()}
        onFetch={vi.fn()}
        onUpdateProject={vi.fn()}
        onCommit={vi.fn()}
        onPush={vi.fn()}
        onToggleConsole={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );
    const pill = document.querySelector<HTMLButtonElement>('.branch-pill')!;
    expect(pill.textContent).toContain('Detached HEAD');
    expect(pill.getAttribute('data-tip')).toContain('Detached HEAD');
  });

  it('labels the fetch button Fetch for one repo and Fetch All for multiple repos', () => {
    const alpha = {
      root: '/repo/alpha',
      name: 'alpha',
      activeBranch: 'main',
      headShort: null,
      ahead: 0,
      behind: 0,
      hasTrackedChanges: false,
    };
    const beta = {
      root: '/repo/beta',
      name: 'beta',
      activeBranch: 'dev',
      headShort: null,
      ahead: 0,
      behind: 0,
      hasTrackedChanges: false,
    };
    const baseProps = {
      activeRoot: alpha.root,
      consoleVisible: false,
      branchesOpen: false,
      branchPillRef: createRef<HTMLButtonElement>(),
      onSelectRepo: vi.fn(),
      onCloseRepo: vi.fn(),
      onPickRepo: vi.fn(),
      onToggleBranches: vi.fn(),
      onFetch: vi.fn(),
      onUpdateProject: vi.fn(),
      onCommit: vi.fn(),
      onPush: vi.fn(),
      onToggleConsole: vi.fn(),
      onOpenSettings: vi.fn(),
    };

    const { rerender } = render(<TopToolbar {...baseProps} repos={[alpha]} />);
    expect(screen.getByRole('button', { name: 'Fetch' }).getAttribute('data-tip')).toBe('Fetch');
    expect(screen.queryByRole('button', { name: 'Fetch All' })).toBeNull();

    rerender(<TopToolbar {...baseProps} repos={[alpha, beta]} />);
    expect(screen.getByRole('button', { name: 'Fetch All' }).getAttribute('data-tip')).toBe('Fetch All');
    expect(screen.queryByRole('button', { name: 'Fetch' })).toBeNull();
  });
});
