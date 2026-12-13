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
const {
  base,
  left,
  right,
  actions,
}: {
  base: string;
  left: string;
  right: string;
  actions: { button: string; text: string; resolved: number[]; status: string }[];
} = JSON.parse(readFileSync('../tests/fixtures/merge-toolbar.json', 'utf8'));

const button = (name: string) => screen.getByRole<HTMLButtonElement>('button', { name });
const status = () => document.querySelector('.mg-status')?.textContent;
const states = (resolved: number[]) =>
  [1, 3, 5, 7, 9].map((start) => ({
    start,
    end: start + 1,
    resolvedLeft: resolved.includes(start),
    resolvedRight: resolved.includes(start),
    oneside: false,
  }));

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'requestAnimationFrame', 'cancelAnimationFrame'] });
});
afterEach(() => {
  vi.useRealTimers();
});

const settle = () =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(250);
  });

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
  expect(rpcTransport.last('mergeProgress')?.args).toEqual([
    'merge-toolbar',
    {
      editorVersion: init.editorVersion,
      result: 'CANCEL',
      lines: text.split('\n'),
      states: states(resolved),
      contentModified: true,
    },
  ]);
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
}

it.each(actions)('toolbar $button skips hard conflicts and moves to the first remaining hunk', async (action) => {
  const result = await mount();
  const apply = button(action.button);
  const nonConflicting = screen.getByRole('group', { name: 'Apply non-conflicting changes:' });
  expect(nonConflicting.contains(apply)).toBe(action.button !== 'Resolve Simple Conflicts');
  expect(within(nonConflicting).queryByRole('button', { name: 'Use Left File' })).toBeNull();
  expect(apply.disabled).toBe(false);
  fireEvent.click(apply);
  expect(result.state.doc.toString()).toBe(action.text);
  expect(status()).toBe(action.status);
  expect(apply.disabled).toBe(true);
  const next = states(action.resolved).find((s) => !s.resolvedLeft)!;
  expect(result.state.selection.main.head).toBe(result.state.doc.line(next.start + 1).from);
  expect(screen.queryByRole('dialog')).toBeNull();
  await expectProgress(action.text, action.resolved);
});

it('Cancel preserves manual edits and processed hunks; confirmed Revert restores only the base, still unresolved', async () => {
  const result = await mount();
  fireEvent.click(button('Left'));
  act(() => result.dispatch({ changes: { from: 0, insert: 'typed-' }, userEvent: 'input.type' }));
  const draft = 'typed-' + actions.find((a) => a.button === 'Left')!.text;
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
  act(() => {
    expect(undo(result)).toBe(true);
  });
  expect(result.state.doc.toString()).toBe(draft);
  await expectProgress(draft, [1]);
});

const gutter = (pane: 'left' | 'right' | 'result', action: 'apply' | 'ignore' | 'resolve', i: number) =>
  document.querySelector<HTMLButtonElement>(
    `.mg-${pane} .mg-ops-gutter button[data-action="${action}"][data-i="${i}"]`,
  );

// The third block is a hard conflict surrounded by two auto-resolvable
// ones. Plain Accept keeps Append available; Ctrl/Cmd finishes just this block.
for (const action of ['apply', 'ignore'] as const) {
  it.each([
    ['left', 'plain'],
    ['right', 'plain'],
    ['left', 'metaKey'],
    ['right', 'metaKey'],
    ['left', 'ctrlKey'],
    ['right', 'ctrlKey'],
  ] as const)(`gutter ${action} on %s (%s) acts only on the clicked hunk`, async (pane, modifier) => {
    const result = await mount();
    const whole = modifier !== 'plain';
    const keys = whole ? { [modifier]: true } : {};
    const target = gutter(pane, action, 2)!;
    expect(fireEvent.mouseDown(target, keys)).toBe(false);
    fireEvent.click(target, keys);

    const text = action === 'apply' ? base.replace('base-1', pane + '-1') : base;
    const expected = states([]);
    expected[2] = {
      ...expected[2],
      resolvedLeft: whole || pane === 'left',
      resolvedRight: whole || pane === 'right',
      oneside: action === 'apply' && !whole,
    };
    expect(result.state.doc.toString()).toBe(text);
    expect(modelValue(result.state).states).toEqual(expected);
    expect(status()).toBe(whole ? '2 changes, 2 conflicts' : '2 changes, 3 conflicts');
    for (const op of ['apply', 'ignore'] as const) {
      expect(gutter(pane, op, 2)).toBeNull();
      expect(!!gutter(pane === 'left' ? 'right' : 'left', op, 2)).toBe(!whole);
      expect(gutter('left', op, 1)).not.toBeNull();
      expect(gutter('right', op, 3)).not.toBeNull();
    }
    await settle();
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
    expect(rpcTransport.last('mergeProgress')?.args).toEqual([
      'merge-toolbar',
      {
        editorVersion: init.editorVersion,
        result: 'CANCEL',
        lines: text.split('\n'),
        states: expected,
        contentModified: true,
      },
    ]);
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  });
}

it('result gutter Resolve acts on the chosen autoable hunk only, not other easy, hard or edited hunks', async () => {
  const result = await mount();
  expect(gutter('result', 'resolve', 0)).toBeNull();
  expect(gutter('result', 'resolve', 2)).toBeNull();
  expect(gutter('result', 'resolve', 4)).toBeNull();
  act(() =>
    result.dispatch({ changes: { from: result.state.doc.line(8).from, insert: 'manual ' }, userEvent: 'input.type' }),
  );
  expect(gutter('result', 'resolve', 3)).toBeNull();
  expect(gutter('result', 'resolve', 1)).not.toBeNull();
  fireEvent.click(gutter('result', 'resolve', 1)!);
  await expectProgress(
    base.replace('const a = 1, b = 2;', 'const a = 10, b = 20;').replace('const x', 'manual const x'),
    [3],
  );
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
  expect(gutter('result', 'resolve', 1)).toBeNull();
  expect(result.state.doc.toString()).toContain('base-1');
});

it('persisting Auto Apply leaves the active draft alone, initializes a fresh open, and does not rewrite a resumed draft', async () => {
  rpcTransport.reply('mergeSaveSettings', { editorVersion: init.editorVersion });
  const result = await mount();
  fireEvent.click(button('Settings'));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Automatically Apply Non-Conflicting Changes' }));
  await settle();
  const [winId, wire] = rpcTransport.last('mergeSaveSettings')?.args ?? [];
  expect(winId).toBe('merge-toolbar');
  expect(wire).toMatchObject({ autoApply: true, editorVersion: init.editorVersion });
  expect(result.state.doc.toString()).toBe(base);
  const settings = { ...init.settings, autoApply: true };
  const fresh = render(
    <MergeApp
      init={{ ...init, base, left, right, settings, path: 'fresh.txt', fileName: 'fresh.txt' }}
      winId="fresh"
    />,
  );
  await settle();
  const view = EditorView.findFromDOM(fresh.container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  const auto = actions.find((a) => a.button === 'All')!;
  expect(view.state.doc.toString()).toBe(auto.text);
  expect(modelValue(view.state).states).toEqual(states(auto.resolved));
  fresh.unmount();
  const draft = 'typed ' + base;
  const resumed = render(
    <MergeApp
      init={{
        ...init,
        base,
        left,
        right,
        settings,
        progress: {
          lines: draft.split('\n'),
          states: states([3]),
          contentModified: true,
        },
      }}
      winId="resumed"
    />,
  );
  await settle();
  const reopened = EditorView.findFromDOM(resumed.container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  expect(reopened.state.doc.toString()).toBe(draft);
  expect(modelValue(reopened.state).states).toEqual(states([3]));
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
});
