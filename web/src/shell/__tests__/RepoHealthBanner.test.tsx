import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { RepoSummary } from '../../types/bindings';
import { RepoHealthBanner } from '../RepoHealthBanner';

const repoSummary = (
  patch: Partial<Pick<RepoSummary, 'root' | 'watchError' | 'refreshError'>> = {},
): Pick<RepoSummary, 'root' | 'watchError' | 'refreshError'> => ({
  root: '/repo/rebased',
  watchError: null,
  refreshError: null,
  ...patch,
});

afterEach(() => {
  cleanup();
});

describe('RepoHealthBanner', () => {
  it('renders nothing when both watchError and refreshError are null', () => {
    render(<RepoHealthBanner repo={repoSummary()} onRefresh={vi.fn()} />);
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('shows refreshError banner, triggers manual refresh, and hides on recovery', () => {
    const onRefresh = vi.fn();
    const { rerender } = render(
      <RepoHealthBanner repo={repoSummary({ refreshError: 'git status failed' })} onRefresh={onRefresh} />,
    );

    const alert = screen.getByRole('alert');
    expect(alert.className).toBe('shell-health-warning');
    expect(alert.textContent).toContain('Repository refresh failed. Displayed status may be out of date.');

    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(onRefresh).toHaveBeenCalledWith('/repo/rebased');

    rerender(<RepoHealthBanner repo={repoSummary({ refreshError: null })} onRefresh={onRefresh} />);
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('shows watchError banner, triggers manual refresh, and stays visible across refreshError recovery', () => {
    const onRefresh = vi.fn();
    const { rerender } = render(
      <RepoHealthBanner
        repo={repoSummary({ watchError: 'FSEvents failed', refreshError: 'refresh failed' })}
        onRefresh={onRefresh}
      />,
    );

    const alert = screen.getByRole('alert');
    expect(alert.textContent).toContain(
      'File watching failed. Repository status may be out of date; reopen the repository to restart watching.',
    );

    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(onRefresh).toHaveBeenCalledWith('/repo/rebased');

    rerender(
      <RepoHealthBanner
        repo={repoSummary({ watchError: 'FSEvents failed', refreshError: null })}
        onRefresh={onRefresh}
      />,
    );
    expect(screen.getByRole('alert').textContent).toContain('File watching failed.');
  });
});
