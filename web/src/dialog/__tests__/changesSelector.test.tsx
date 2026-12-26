import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import type { Change } from '../../types/bindings';
import { ChangesSelector } from '../dialogs/commit/changesSelector';

installDomShims();
afterEach(cleanup);

it('expands newly created directory groups immediately without stale closures or pending timers', () => {
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  try {
    const files: Change[] = [
      { root: '/repo', path: 'src/nested/alpha.ts', status: 'M' },
      { root: '/repo', path: 'docs/guide.md', status: 'M' },
    ];
    const { unmount } = render(
      <ChangesSelector
        files={files}
        included={new Set()}
        onIncludedChange={() => undefined}
        groupByDirectory={false}
      />,
    );
    const rowCount = () => screen.getAllByRole('treeitem').length;
    expect(rowCount()).toBe(3);

    setTimeoutSpy.mockClear();
    act(() => {
      fireEvent.click(screen.getByRole('button', { name: 'Group By Directory' }));
    });
    // Root + docs + src/nested + 2 leaf files, all expanded synchronously with no timer.
    expect(rowCount()).toBe(5);
    expect(screen.getByText('src/nested')).toBeTruthy();
    expect(screen.getByText('alpha.ts')).toBeTruthy();
    expect(screen.getByText('docs')).toBeTruthy();
    expect(screen.getByText('guide.md')).toBeTruthy();
    expect(setTimeoutSpy).not.toHaveBeenCalled();
    unmount();
  } finally {
    setTimeoutSpy.mockRestore();
  }
});
