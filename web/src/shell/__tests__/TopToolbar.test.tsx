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
});
