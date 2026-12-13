import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { MergeProgress } from '../../types/bindings';
import { modelValue } from '../engine';
import { MergeApp } from '../main';
import { createMergeModel } from '../wasmBridge';
import { init } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

const fixture = {
  ...init,
  base: 'header\nedge\nanchor\ninner word\nmiddle\nvalue = base\nfooter',
  left: 'header\n  edge\nanchor\ninner  word\nmiddle\nvalue = left\nfooter',
  right: 'header\nedge\nanchor\ninner word\nmiddle\nvalue = right\nfooter',
};

function mount(restored = false) {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  rpcTransport.reply('mergeSaveSettings', (params: Record<string, unknown>) => Number(params.editorVersion) + 1);
  // A host MergeInit includes progress even for the first open.
  const { lines, states } = createMergeModel(fixture.base, fixture.left, fixture.right, 'none');
  const progress: MergeProgress = { lines, states, contentModified: restored };
  if (restored) {
    lines[0] = 'saved-header';
    states[2].resolvedLeft = true;
  }
  render(<MergeApp init={{ ...fixture, progress, editorVersion: 41 }} winId="merge-policy" />);
  return editor('result');
}

function editor(pane: string) {
  return EditorView.findFromDOM(document.querySelector<HTMLElement>('.mg-' + pane + ' .cm-editor')!)!;
}

function choose(name: string) {
  fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
  fireEvent.click(screen.getByRole('menuitem', { name }));
}

const status = () => document.querySelector('.mg-status')?.textContent;
const type = (view: EditorView, insert: string) =>
  act(() => view.dispatch({ changes: { from: 0, insert }, userEvent: 'input.type' }));

it('rebuilds edge, internal and hard hunks independently for all three whitespace settings', async () => {
  mount();
  let editorVersion = 41;
  for (const [label, ignore, starts] of [
    ['Trim Whitespaces', 'trim', [3, 5]],
    ['Ignore Whitespaces', 'whitespace', [5]],
    ['Do Not Ignore', 'none', [1, 3, 5]],
  ] as const) {
    const previous = editor('result');
    choose(label);
    await waitFor(() => expect(editor('result')).not.toBe(previous));
    expect(rpcTransport.last('mergeSaveSettings')?.args).toEqual([
      'merge-policy',
      { ...init.settings, ignore, editorVersion: editorVersion++ },
    ]);
    const result = editor('result');
    expect(modelValue(result.state).states.map((s) => s.start)).toEqual(starts);
    expect(result.state.doc.toString()).toBe(fixture.base);
    expect(modelValue(result.state).contentModified).toBe(false);
    expect(screen.queryByRole('dialog')).toBeNull();
  }
});

it('keeps a restored draft on Continue and never replays it after confirmed restart', async () => {
  const result = mount(true);
  type(result, 'new-');
  const before = modelValue(result.state);
  await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1));
  expect(rpcTransport.paramsOf('mergeProgress').editorVersion).toBe(41);
  choose('Trim Whitespaces');
  fireEvent.click(screen.getByRole('button', { name: 'Continue Merge' }));
  expect(editor('result')).toBe(result);
  expect(result.state.doc.line(1).text).toBe('new-saved-header');
  expect(modelValue(result.state)).toEqual(before);
  expect(status()).toBe('2 changes, 1 conflict');
  expect(rpcTransport.callsOf('mergeSaveSettings')).toHaveLength(0);
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
  choose('Trim Whitespaces');
  fireEvent.click(screen.getByRole('button', { name: 'Discard Changes and Restart Merge' }));
  await waitFor(() => expect(editor('result')).not.toBe(result));
  const fresh = editor('result');
  expect(fresh.state.doc.toString()).toBe(fixture.base);
  expect(modelValue(fresh.state).contentModified).toBe(false);
  expect(status()).toBe('1 change, 1 conflict');
  await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(2));
  expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
    editorVersion: 42,
    result: 'CANCEL',
    lines: fixture.base.split('\n'),
    contentModified: false,
    states: [
      { start: 3, end: 4 },
      { start: 5, end: 6, resolvedLeft: false, resolvedRight: false },
    ],
  });
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-policy' }));
  await waitFor(() => expect(rpcTransport.paramsOf('mergeFlushAndClose').editorVersion).toBe(42));
});

it('locks Result during an ignore restart and restores the same draft on settings failure', async () => {
  const view = mount(true);
  const save = deferred<void>();
  rpcTransport.reply('mergeSaveSettings', () => save.promise);
  choose('Ignore Whitespaces');
  fireEvent.click(screen.getByRole('button', { name: 'Discard Changes and Restart Merge' }));
  await waitFor(() => expect(rpcTransport.callsOf('mergeSaveSettings')).toHaveLength(1));
  expect(view.contentDOM.getAttribute('aria-readonly')).toBe('true');
  type(view, 'not-accepted-');
  expect(view.state.doc.line(1).text).toBe('saved-header');
  await act(async () => save.reject(new Error('settings unavailable')));
  expect((await screen.findByRole('alert')).textContent).toBe('settings unavailable');
  expect(editor('result')).toBe(view);
  expect(view.contentDOM.hasAttribute('aria-readonly')).toBe(false);
  type(view, 'after-');
  expect(view.state.doc.line(1).text).toBe('after-saved-header');
  await waitFor(() => expect(rpcTransport.paramsOf('mergeProgress').editorVersion).toBe(41));
  expect(status()).toBe('2 changes, 1 conflict');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
});

it('changes word and line decorations, not the draft or the conflict markers', async () => {
  const result = mount(true);
  const before = result.state.doc.toString();
  for (const [label, highlight] of [
    ['Highlight Words', 'words'],
    ['Do Not Highlight', 'none'],
    ['Highlight Lines', 'lines'],
  ] as const) {
    choose(label);
    await waitFor(() => expect(rpcTransport.paramsOf('mergeSaveSettings').highlight).toBe(highlight));
    for (const side of ['left', 'result', 'right']) {
      const view = editor(side);
      const conflict = view.contentDOM.querySelector('.mg-line.mg-conflict');
      expect(conflict).not.toBeNull();
      const words = conflict!.querySelector('.mg-inner-conflict');
      if (highlight === 'words' && side !== 'left')
        expect(words?.textContent).toContain(side === 'result' ? 'base' : side);
      else expect(words).toBeNull();
    }
    expect(result.contentDOM.querySelectorAll('.mg-line.mg-modified')).toHaveLength(highlight === 'none' ? 0 : 2);
    expect(result.state.doc.toString()).toBe(before);
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
  }
});
