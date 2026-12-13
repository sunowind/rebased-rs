// Welcome view of the shell (web/src/shell/WelcomeView.tsx): the three wired quick-start actions
// (Open Repository… / Clone from VCS… / Create New Repository…) and the recent repositories list.

import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { RecentRepo } from '../../types/bindings';
import { WelcomeView } from '../WelcomeView';

const recent = (patch: Partial<RecentRepo> = {}): RecentRepo =>
  ({ root: '/repo/rebased', name: 'rebased', ...patch }) as RecentRepo;

const renderWelcome = (props: Partial<Parameters<typeof WelcomeView>[0]> = {}) => {
  const handlers = { onPick: vi.fn(), onOpen: vi.fn(), onClone: vi.fn(), onCreate: vi.fn() };
  render(<WelcomeView recent={[]} {...handlers} {...props} />);
  return handlers;
};

afterEach(() => {
  cleanup();
});

describe('WelcomeView', () => {
  it('renders the product name and the three quick-start actions', () => {
    renderWelcome();
    expect(screen.getByText('Rebased')).toBeTruthy();
    expect(screen.getByText('A native Git workbench')).toBeTruthy();
    const open = screen.getByRole('button', { name: 'Open Repository…' });
    expect(open).toBe(screen.getAllByRole('button')[0]);
    expect(open.classList.contains('welcome-action-primary')).toBe(true);
    expect(document.querySelectorAll('.welcome-action-primary')).toHaveLength(1);
    expect(screen.getByRole('button', { name: 'Clone from VCS…' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Create New Repository…' })).toBeTruthy();
  });

  it('routes each action to its handler', () => {
    const handlers = renderWelcome();
    fireEvent.click(screen.getByRole('button', { name: 'Open Repository…' }));
    fireEvent.click(screen.getByRole('button', { name: 'Clone from VCS…' }));
    fireEvent.click(screen.getByRole('button', { name: 'Create New Repository…' }));
    expect(handlers.onPick).toHaveBeenCalledTimes(1);
    expect(handlers.onClone).toHaveBeenCalledTimes(1);
    expect(handlers.onCreate).toHaveBeenCalledTimes(1);
    expect(handlers.onOpen).not.toHaveBeenCalled();
  });

  it('hints that there are no recent repositories', () => {
    renderWelcome();
    expect(screen.getByText('No recent repositories')).toBeTruthy();
  });

  it('lists the recent repositories and opens the clicked one', () => {
    const handlers = renderWelcome({ recent: [recent(), recent({ root: '/repo/other', name: 'other' })] });
    expect(screen.getByText('/repo/rebased')).toBeTruthy();
    expect(screen.getByText('/repo/other')).toBeTruthy();
    expect(screen.queryByText('No recent repositories')).toBeNull();

    const row = screen.getAllByRole('button').find((b) => b.textContent?.includes('/repo/other'))!;
    expect(row.getAttribute('data-tip')).toBe('/repo/other');
    fireEvent.click(row);
    expect(handlers.onOpen).toHaveBeenCalledWith('/repo/other');
  });
});
