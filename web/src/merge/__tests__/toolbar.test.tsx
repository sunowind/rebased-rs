import { readFileSync } from 'node:fs';
import { undo } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { modelValue } from '../engine';
import { MergeApp } from '../main';
import { createMergeModel } from '../wasmBridge';
import { init } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

// The Rust host test replays these same expected snapshots against a real Git conflict.
// Hunks at 1 and 9 are one-sided, 3 and 7 word-mergeable, and 5 is a hard conflict.
const { base, left, right, actions }: {
  base: string; left: string; right: string;
  actions: { button: string; text: string; resolved: number[]; status: string }[];
} = JSON.parse(readFileSync('../tests/fixtures/merge-toolbar.json', 'utf8'));

const button = (name: string) => screen.getByRole<HTMLButtonElement>('button', { name });
const status = () => document.querySelector('.mg-status')?.textContent;
const states = (resolved: number[]) => [1, 3, 5, 7, 9].map(start => ({
  start, end: start + 1, resolvedLeft: resolved.includes(start), resolvedRight: resolved.includes(start), oneside: false,
}));

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'requestAnimationFrame', 'cancelAnimationFrame'] });
});
afterEach(() => { vi.useRealTimers(); });

const settle = () => act(async () => { await vi.advanceTimersByTimeAsync(250); });

async function mount() {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const model = createMergeModel(base, left, right, 'none');
  const progress = { lines: model.lines, states: model.states, contentModified: false };
  render(<MergeApp init={{ ...init, base, left, right, progress }} winId="merge-toolbar" />);
  await settle();
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
  expect(status()).toBe('2 changes, 3 conflicts');
  return EditorView.findFromDOM(document.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
}

async function expectProgress(text: string, resolved: number[]) {
  await settle();
  expect(rpcTransport.last('mergeProgress')?.args).toEqual(['merge-toolbar', {
    editorVersion: init.editorVersion, result: 'CANCEL', lines: text.split('\n'), states: states(resolved), contentModified: true,
  }]);
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
}

it.each(actions)('toolbar $button skips hard conflicts and moves to the first remaining hunk', async action => {
  const result = await mount();
  const apply = button(action.button);
  expect(apply.disabled).toBe(false);
  fireEvent.click(apply);
  expect(result.state.doc.toString()).toBe(action.text);
  expect(status()).toBe(action.status);
  expect(apply.disabled).toBe(true);
  const next = states(action.resolved).find(s => !s.resolvedLeft)!;
  expect(result.state.selection.main.head).toBe(result.state.doc.line(next.start + 1).from);
  expect(screen.queryByRole('dialog')).toBeNull();
  await expectProgress(action.text, action.resolved);
});

it('Cancel preserves manual edits and processed hunks; confirmed Revert restores only the base, still unresolved', async () => {
  const result = await mount();
  fireEvent.click(button('Left'));
  act(() => result.dispatch({ changes: { from: 0, insert: 'typed-' }, userEvent: 'input.type' }));
  const draft = 'typed-' + actions.find(a => a.button === 'Left')!.text;
  await expectProgress(draft, [1]);
  const before = rpcTransport.callsOf('mergeProgress').length;
  const answer = (name: string) => {
    fireEvent.click(button('Revert Conflict Resolution'));
    const dialog = screen.getByRole('dialog', { name: 'Confirm Revert' });
    fireEvent.click(within(dialog).getByRole('button', { name }));
  };
  answer('Cancel');
  await settle();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(result.state.doc.toString()).toBe(draft);
  expect(modelValue(result.state).states).toEqual(states([1]));
  expect(status()).toBe('1 change, 3 conflicts');
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(before);
  answer('Revert');
  await expectProgress(base, []);
  expect(result.state.doc.toString()).toBe(base);
  expect(status()).toBe('2 changes, 3 conflicts');
  expect(modelValue(result.state).states).toEqual(states([]));
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(before + 1);
  act(() => { expect(undo(result)).toBe(true); });
  expect(result.state.doc.toString()).toBe(draft);
  await expectProgress(draft, [1]);
});
