import { describe, expect, it } from 'vitest';
import { formatHintFor, formatShortcutFor, speedSearchBackspace } from '../shortcutText';

describe('formatShortcutFor (macOS)', () => {
  it('prints ⌘ for Ctrl / Cmd and drops the modifier-plus separator', () => {
    expect(formatShortcutFor('Ctrl+K', true)).toBe('⌘K');
    expect(formatShortcutFor('Cmd+,', true)).toBe('⌘,');
  });

  it('orders ⌥ before ⇧ before ⌘, as IntelliJ renders ⌘ combos', () => {
    expect(formatShortcutFor('Ctrl+Shift+K', true)).toBe('⇧⌘K');
    expect(formatShortcutFor('Cmd+Shift+Alt+K', true)).toBe('⌥⇧⌘K');
    expect(formatShortcutFor('Alt+Shift+K', true)).toBe('⌥⇧K');
  });

  it('maps arrows to glyphs and keeps ⌃ where the mac binding stays on Control', () => {
    expect(formatShortcutFor('Alt+Down', true)).toBe('⌥↓');
    expect(formatShortcutFor('Ctrl+Left', true)).toBe('⌘←');
    expect(formatShortcutFor('Ctrl+Space', true)).toBe('⌃Space');
    expect(formatShortcutFor('Ctrl+V', true)).toBe('⌃V');
  });

  it('renders Delete as ⌫ and passes unknown / single / empty keys through', () => {
    expect(formatShortcutFor('Delete', true)).toBe('⌫');
    expect(formatShortcutFor('Enter', true)).toBe('Enter');
    expect(formatShortcutFor('F5', true)).toBe('F5');
    expect(formatShortcutFor('', true)).toBe('');
  });
});

describe('formatShortcutFor (Windows / Linux)', () => {
  it('prints Ctrl for Cmd, keeps the plain text form and never reorders or translates', () => {
    expect(formatShortcutFor('Ctrl+K', false)).toBe('Ctrl+K');
    expect(formatShortcutFor('Cmd+,', false)).toBe('Ctrl+,');
    expect(formatShortcutFor('Ctrl+Shift+K', false)).toBe('Ctrl+Shift+K');
    expect(formatShortcutFor('Shift+Ctrl+K', false)).toBe('Shift+Ctrl+K');
    expect(formatShortcutFor('Alt+Enter', false)).toBe('Alt+Enter');
    expect(formatShortcutFor('Enter', false)).toBe('Enter');
    expect(formatShortcutFor('', false)).toBe('');
  });
});

describe('formatHintFor', () => {
  it('rewrites every combo inside a sentence on macOS', () => {
    expect(formatHintFor('Press Ctrl+Enter to apply changes', true)).toBe('Press ⌘Enter to apply changes');
    expect(formatHintFor('Use Ctrl+Shift+K or Alt+Enter', true)).toBe('Use ⇧⌘K or ⌥Enter');
    expect(formatHintFor('Nothing to see here', true)).toBe('Nothing to see here');
    expect(formatHintFor('', true)).toBe('');
  });

  it('rewrites Cmd combos to Ctrl outside macOS and leaves plain text alone', () => {
    expect(formatHintFor('Press Cmd+Enter to apply changes', false)).toBe('Press Ctrl+Enter to apply changes');
    expect(formatHintFor('Nothing to see here', false)).toBe('Nothing to see here');
  });
});

describe('speedSearchBackspace', () => {
  const key = (k: string, mods: Partial<Record<'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey', boolean>> = {}) => ({ key: k, ...mods });

  it('claims a plain Backspace while a query is typed, and only then', () => {
    expect(speedSearchBackspace(key('Backspace'), 'feat')).toBe(true);
    // An empty query leaves ⌫ to the tab (delete the selection), so it must not be claimed.
    expect(speedSearchBackspace(key('Backspace'), '')).toBe(false);
    expect(speedSearchBackspace(key('Delete'), 'feat')).toBe(false);
    expect(speedSearchBackspace(key('Backspace', { metaKey: true }), 'feat')).toBe(false);
    expect(speedSearchBackspace(key('Backspace', { ctrlKey: true }), 'feat')).toBe(false);
    expect(speedSearchBackspace(key('Backspace', { altKey: true }), 'feat')).toBe(false);
    expect(speedSearchBackspace(key('Backspace', { shiftKey: true }), 'feat')).toBe(false);
  });
});
