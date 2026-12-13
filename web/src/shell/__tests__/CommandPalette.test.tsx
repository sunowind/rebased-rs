// Component tests of the global command palette (M3.1): rendering / filtering, the `<mark>` highlight,
// the mode prefixes, the listbox keyboard model and the async double-trigger guard.

import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PaletteItem } from '../../lib/commandPalette';
import { CommandPalette } from '../CommandPalette';

afterEach(cleanup);

const item = (id: string, extra: Partial<PaletteItem> = {}): PaletteItem => ({
  id,
  category: 'Git',
  title: id,
  run: vi.fn(),
  ...extra,
});

const baseItems = (): PaletteItem[] => [
  item('git.fetch', { title: 'Fetch', subtitle: '/repo', shortcut: 'Cmd+Shift+F', run: vi.fn() }),
  item('git.push', { title: 'Push…', enTitle: 'Push…', run: vi.fn() }),
  item('branch.main', { category: 'Branch', title: 'main', subtitle: 'origin/main', badge: 'Current', run: vi.fn() }),
  item('branch.feature', { category: 'Branch', title: 'feature/palette', run: vi.fn() }),
  item('repo.one', { category: 'Repo', title: 'rebased-rs', subtitle: '/Users/me/rebased-rs', run: vi.fn() }),
];

const setup = (props: Partial<Parameters<typeof CommandPalette>[0]> = {}) => {
  const onClose = vi.fn();
  const onExecuted = vi.fn();
  const onError = vi.fn();
  const items = props.items ?? baseItems();
  const utils = render(
    <CommandPalette items={items} onClose={onClose} onExecuted={onExecuted} onError={onError} {...props} />,
  );
  return { ...utils, onClose, onExecuted, onError, items };
};

const input = () => screen.getByRole('combobox') as HTMLInputElement;
const optionTexts = () => screen.getAllByRole('option').map((o) => o.textContent ?? '');

describe('CommandPalette rendering', () => {
  it('lists every item, with its category, subtitle, badge and formatted shortcut', () => {
    setup();
    expect(screen.getByRole('dialog', { name: 'Command Palette' })).toBeTruthy();
    expect(screen.getByRole('listbox').id).toBe('palette-listbox');
    expect(optionTexts()).toHaveLength(5);
    expect(optionTexts()[0]).toContain('Fetch');
    expect(optionTexts()[0]).toContain('/repo');
    expect(optionTexts()[2]).toContain('Current');
    // Cmd+Shift+F is rewritten for the platform (⇧⌘F on macOS, Ctrl+Shift+F elsewhere).
    expect(optionTexts()[0]).toMatch(/⇧⌘F|Ctrl\+Shift\+F/);
  });

  it('filters as the query is typed and marks the matched characters of the title', () => {
    setup();
    fireEvent.input(input(), { target: { value: 'console' } });
    expect(screen.queryAllByRole('option')).toHaveLength(0);

    fireEvent.input(input(), { target: { value: 'fe' } });
    expect(optionTexts().some((t) => t.includes('Fetch'))).toBe(true);
    expect(optionTexts().some((t) => t.includes('feature/palette'))).toBe(true);
    const marks = [...document.querySelectorAll('.palette-title mark')].map((m) => m.textContent);
    expect(marks).toContain('Fe');
  });

  it('shows the localized empty state when nothing matches', () => {
    setup();
    fireEvent.input(input(), { target: { value: 'zzzz' } });
    expect(screen.queryAllByRole('option')).toHaveLength(0);
    expect(screen.getByRole('status').textContent).toBe('No matching commands');
  });

  it('distinguishes an empty branch or repository scope from one that is still loading', () => {
    const { rerender, onClose } = setup({ initialPrefix: '@', loadingBranches: true, items: [] });
    expect(screen.getByRole('status').textContent).toBe('Loading…');
    rerender(<CommandPalette items={[]} onClose={onClose} />);
    expect(screen.getByRole('status').textContent).toBe('No matching branches');
    fireEvent.input(input(), { target: { value: '#missing-repo' } });
    expect(screen.getByRole('status').textContent).toBe('No matching repositories');
  });

  it('switches the scope with the mode chips and the keyboard prefixes', () => {
    setup();
    fireEvent.click(screen.getByRole('button', { name: /> Actions/ }));
    expect(input().value).toBe('>');
    expect(optionTexts().every((t) => t.includes('Git'))).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: /@ Branches/ }));
    expect(input().value).toBe('@');
    expect(optionTexts()).toHaveLength(2);

    fireEvent.click(screen.getByRole('button', { name: /# Repositories/ }));
    expect(input().value).toBe('#');
    expect(optionTexts()).toHaveLength(1);
    expect(optionTexts()[0]).toContain('rebased-rs');

    // Typing the prefix by hand has the same effect.
    fireEvent.input(input(), { target: { value: '@feat' } });
    expect(optionTexts()).toHaveLength(1);
  });

  it('starts in the mode of `initialPrefix`', () => {
    setup({ initialPrefix: '@' });
    expect(optionTexts()).toHaveLength(2);
  });
});

describe('CommandPalette keyboard model', () => {
  it('moves the selection with ArrowDown / ArrowUp and wraps around', () => {
    setup();
    const active = () => screen.getAllByRole('option').findIndex((o) => o.getAttribute('aria-selected') === 'true');
    expect(active()).toBe(0);

    fireEvent.keyDown(input(), { key: 'ArrowDown' });
    expect(active()).toBe(1);
    fireEvent.keyDown(input(), { key: 'ArrowUp' });
    fireEvent.keyDown(input(), { key: 'ArrowUp' });
    expect(active()).toBe(4);

    fireEvent.keyDown(input(), { key: 'Home' });
    expect(active()).toBe(0);
    fireEvent.keyDown(input(), { key: 'End' });
    expect(active()).toBe(4);
  });

  it('moves the selection with Ctrl+N / Ctrl+P on macOS only', () => {
    const platform = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    try {
      setup();
      const active = () => screen.getAllByRole('option').findIndex((o) => o.getAttribute('aria-selected') === 'true');
      fireEvent.keyDown(input(), { key: 'n', ctrlKey: true });
      expect(active()).toBe(1);
      fireEvent.keyDown(input(), { key: 'p', ctrlKey: true });
      expect(active()).toBe(0);
    } finally {
      platform.mockRestore();
    }
  });

  it('ignores Enter during IME composition', () => {
    const { onClose, items } = setup();
    fireEvent.keyDown(input(), { key: 'Enter', isComposing: true });
    expect(items[0].run).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('does not steal focus moved by an executed command on unmount', async () => {
    const opener = document.createElement('button');
    const target = document.createElement('input');
    document.body.append(opener, target);
    opener.focus();
    const { onClose, unmount } = setup({
      items: [item('focus.target', { title: 'Focus Target', run: () => target.focus() })],
    });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await vi.waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    unmount();
    expect(document.activeElement).toBe(target);
    opener.remove();
    target.remove();
  });

  it('runs the selected item with Enter, reports it and closes', async () => {
    const { onClose, onExecuted, items } = setup();
    fireEvent.keyDown(input(), { key: 'ArrowDown' });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(items[1].run).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(onExecuted).toHaveBeenCalledWith('git.push'));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('closes on Escape and restores the focus of the opener', async () => {
    const opener = document.createElement('button');
    document.body.appendChild(opener);
    opener.focus();
    const { onClose, unmount } = setup();
    expect(document.activeElement).toBe(input());

    fireEvent.keyDown(input(), { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    unmount();
    expect(document.activeElement).toBe(opener);
    opener.remove();
  });
});

describe('CommandPalette execution', () => {
  it('A143: clicking a filtered, non-active result runs just that command once', async () => {
    const { items, onClose, onExecuted, onError } = setup();
    expect(document.activeElement).toBe(input());
    fireEvent.input(input(), { target: { value: '>zzz' } });
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    expect(screen.queryByRole('option')).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.input(input(), { target: { value: '>' } });
    const row = screen.getByRole('option', { name: /Push/ });
    expect(row.getAttribute('aria-selected')).toBe('false');
    fireEvent.mouseDown(row);
    fireEvent.click(row);
    await vi.waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(items.map((command) => vi.mocked(command.run).mock.calls.length)).toEqual([0, 1, 0, 0, 0]);
    expect(onExecuted.mock.calls).toEqual([['git.push']]);
    expect(onError).not.toHaveBeenCalled();
  });

  it.each(['>', '>zzz'])('A144: only the backdrop dismisses %s, without dispatching', (query) => {
    const opener = document.createElement('button');
    document.body.appendChild(opener);
    try {
      opener.focus();
      const { items, onClose, onExecuted, unmount } = setup();
      fireEvent.input(input(), { target: { value: query } });
      expect(screen.queryAllByRole('option')).toHaveLength(query === '>' ? 2 : 0);
      fireEvent.mouseDown(screen.getByRole('dialog'));
      expect(onClose).not.toHaveBeenCalled();
      fireEvent.mouseDown(document.querySelector('.palette-backdrop')!);
      expect(onClose).toHaveBeenCalledTimes(1);
      unmount();
      expect(document.activeElement).toBe(opener);
      expect(onExecuted).not.toHaveBeenCalled();
      items.forEach((command) => expect(command.run).not.toHaveBeenCalled());
    } finally {
      opener.remove();
    }
  });

  it.each(['resolve', 'reject'])('A144: a dismissed command cannot close a reopened palette on %s', async (outcome) => {
    let finish!: () => void;
    const failure = new Error('fetch failed');
    const run = vi.fn(
      () =>
        new Promise<void>((resolve, reject) => {
          finish = () => (outcome === 'resolve' ? resolve() : reject(failure));
        }),
    );
    const { onClose, onError, onExecuted, unmount } = setup({ items: [item('pending', { run })] });
    fireEvent.click(screen.getByRole('option'));
    fireEvent.mouseDown(document.querySelector('.palette-backdrop')!);
    expect(onClose).toHaveBeenCalledTimes(1);
    unmount();
    setup({ onClose });
    finish();
    await vi.waitFor(() => expect(outcome === 'resolve' ? onExecuted : onError).toHaveBeenCalledTimes(1));
    expect(onExecuted.mock.calls).toEqual(outcome === 'resolve' ? [['pending']] : []);
    expect(onError.mock.calls).toEqual(outcome === 'reject' ? [[failure]] : []);
    expect(run).toHaveBeenCalledTimes(1);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(input());
  });

  it('never runs an async item twice while it is pending, and closes once it settles', async () => {
    let settle: () => void = () => undefined;
    const run = vi.fn(() => new Promise<void>((resolve) => (settle = resolve)));
    const { onClose, onExecuted } = setup({ items: [item('slow', { title: 'Slow', run })] });

    fireEvent.keyDown(input(), { key: 'Enter' });
    fireEvent.keyDown(input(), { key: 'Enter' });
    fireEvent.click(screen.getAllByRole('option')[0]);
    expect(run).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();

    settle();
    await vi.waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(onExecuted).toHaveBeenCalledWith('slow');
  });

  it('passes a rejected run() to onError and still closes', async () => {
    const failure = new Error('checkout failed');
    const { onClose, onError, onExecuted } = setup({
      items: [item('branch.main', { category: 'Branch', title: 'main', run: () => Promise.reject(failure) })],
    });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await vi.waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(onError).toHaveBeenCalledWith(failure);
    expect(onExecuted).not.toHaveBeenCalled();
  });
});
