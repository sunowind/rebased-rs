import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { GitConsole } from '../GitConsole';

installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
});

describe('Git Console readability', () => {
  it('distinguishes filtered-out output from a console with no history', () => {
    render(
      <GitConsole
        lines={[{ kind: 'err', repoRoot: '/fixture', ts: 1, text: 'Git could not read this ref' }]}
        onClear={() => {}}
        onCollapse={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Show line kinds' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Errors' }));
    expect(screen.getByRole('status').textContent).toBe('No lines match the selected kinds.');
    expect(screen.queryByText('Git could not read this ref')).toBeNull();
  });

  it('keeps the numeric exit status and emphasizes only nonzero completion', () => {
    render(
      <GitConsole
        lines={[
          { kind: 'done', repoRoot: '/fixture', ts: 1, exitCode: 0, text: 'fetch completed' },
          { kind: 'done', repoRoot: '/fixture', ts: 2, exitCode: 128, text: 'push failed' },
        ]}
        onClear={() => {}}
        onCollapse={() => {}}
      />,
    );
    expect(screen.getByText('Exit code 0').classList.contains('console-exit-failed')).toBe(false);
    expect(screen.getByText('Exit code 128').classList.contains('console-exit-failed')).toBe(true);
  });
});
