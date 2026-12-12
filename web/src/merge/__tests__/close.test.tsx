// Exercise the mounted merge window with real CodeMirror/WASM and a deferred host transport.
import { readFileSync } from 'node:fs';
import { undo } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import type { MergeInit } from '../../types/bindings';
import { initSync } from '../../wasm/pkg/rebased_merge_wasm.js';
import { MergeApp } from '../main';
import { initMergeWasm } from '../wasmBridge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

beforeAll(async () => {
  initSync({ module: readFileSync('src/wasm/pkg/rebased_merge_wasm_bg.wasm') });
  await initMergeWasm();
  installDomShims();
  // jsdom has no Range geometry for CodeMirror's asynchronous measurements.
  if (!Range.prototype.getClientRects) Object.defineProperty(Range.prototype, 'getClientRects', { value: () => [] });
  if (!Range.prototype.getBoundingClientRect) Object.defineProperty(Range.prototype, 'getBoundingClientRect', { value: () => new DOMRect() });
});
afterEach(() => { cleanup(); rpcTransport.reset(); });

const init: MergeInit = {
  path: 'conflict.txt', fileName: 'conflict.txt',
  titles: { left: [], result: [], right: [] },
  base: 'header\nbase\nfooter', left: 'header\nleft\nfooter', right: 'header\nright\nfooter',
  contextLines: -1, iterative: true,
  settings: { highlight: 'lines', ignore: 'none', syncScroll: false, autoApply: false, collapseUnchanged: false },
};

function defer() {
  let resolve!: () => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<void>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

for (const entry of ['native', 'toolbar']) {
  it(`freezes Result while ${entry} close waits for progress and flush; reopens editing on failure`, async () => {
    const progress = defer();
    const flush = defer();
    rpcTransport.reply('mergeProgress', () => progress.promise);
    rpcTransport.reply('mergeFlushAndClose', () => flush.promise);
    const { container } = render(<MergeApp init={init} winId="merge-fixture" />);
    const result = container.querySelector<HTMLElement>('.mg-result .cm-editor')!;
    const view = EditorView.findFromDOM(result)!;
    const edit = (insert: string) => view.dispatch({ changes: { from: 0, insert }, userEvent: 'input.type' });
    await act(async () => edit('draft-'));
    await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1));

    if (entry === 'native') {
      await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-fixture' }));
      expect(screen.queryByRole('dialog')).toBeNull();
    } else {
      fireEvent.click(screen.getByRole('button', { name: 'Save and Close' }));
      const confirmation = screen.getByRole('dialog');
      fireEvent.click(screen.getByRole('button', { name: 'Accept Left' }));
      expect(screen.getByRole('dialog')).toBe(confirmation);
      expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
      // An OS close request cannot bypass a toolbar confirmation already in progress.
      await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-fixture' }));
      expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
      fireEvent.click(within(confirmation).getByRole('button', { name: 'Save and Close' }));
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    }

    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
    expect(view.contentDOM.getAttribute('aria-readonly')).toBe('true');
    expect(undo(view)).toBe(false);
    await act(async () => edit('waiting-progress-'));
    const accept = container.querySelector('.mg-left .mg-op[data-action=apply]');
    expect(accept).not.toBeNull();
    fireEvent.click(accept!);
    expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
    await act(async () => progress.resolve());
    await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
    expect(rpcTransport.paramsOf('mergeFlushAndClose')).toMatchObject({
      result: 'CANCEL', lines: ['draft-header', 'base', 'footer'], contentModified: true,
    });
    await act(async () => edit('waiting-flush-'));
    expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');

    await act(async () => flush.reject(new Error('Cannot save fixture')));
    expect(screen.getByRole('alert').textContent).toContain('Cannot save fixture');
    expect(view.contentDOM.hasAttribute('aria-readonly')).toBe(false);
    await act(async () => edit('after-error-'));
    expect(view.state.doc.toString()).toBe('after-error-draft-header\nbase\nfooter');
  });
}

const twoConflicts = {
  ...init,
  base: 'header\nbase-1\nanchor\nbase-2',
  left: 'header\nleft-1\nanchor\nleft-2',
  right: 'header\nright-1\nanchor\nright-2',
};

it('keeps a dirty Result on Escape, Continue and backdrop dismissal, then saves the latest edit once', async () => {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={twoConflicts} winId="merge-fixture" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  const type = (insert: string) => act(async () => view.dispatch({ changes: { from: 0, insert }, userEvent: 'input.type' }));
  await type('draft-');
  const ask = () => {
    fireEvent.keyDown(view.contentDOM, { key: 'Escape' });
    return screen.getByRole('dialog', { name: 'Save and Close' });
  };
  const checkDismissed = () => {
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
    expect(view.state.doc.toString()).toBe('draft-header\nbase-1\nanchor\nbase-2');
  };

  const modal = within(ask());
  const cancel = modal.getByRole('button', { name: 'Continue Merge' });
  const save = modal.getByRole('button', { name: 'Save and Close' });
  expect(document.activeElement).toBe(cancel);
  fireEvent.keyDown(cancel, { key: 'Tab', shiftKey: true });
  expect(document.activeElement).toBe(save);
  fireEvent.keyDown(save, { key: 'Tab' });
  expect(document.activeElement).toBe(cancel);
  fireEvent.keyDown(cancel, { key: 'Escape' });
  checkDismissed();

  fireEvent.click(within(ask()).getByRole('button', { name: 'Continue Merge' }));
  checkDismissed();
  fireEvent.mouseDown(ask().parentElement!);
  checkDismissed();

  await type('last-');
  fireEvent.click(within(ask()).getByRole('button', { name: 'Save and Close' }));
  await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
  expect(rpcTransport.paramsOf('mergeFlushAndClose')).toMatchObject({
    result: 'CANCEL', lines: ['last-draft-header', 'base-1', 'anchor', 'base-2'], contentModified: true,
  });
});

it.each([
  { side: 'Left', result: 'LEFT', expected: 'header\nleft\nfooter' },
  { side: 'Right', result: 'RIGHT', expected: 'header\nright\nfooter' },
])('keeps a typed draft on Continue, then accepts only the confirmed $side file from the footer', async ({ side, result, expected }) => {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={init} winId="merge-accept" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  await act(async () => view.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
  // Wait for the draft's checkpoint so a later write cannot be mistaken for that autosave.
  await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1));
  expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
    result: 'CANCEL', lines: ['draft-header', 'base', 'footer'],
  });
  const accept = () => {
    fireEvent.click(screen.getByRole('button', { name: 'Accept ' + side }));
    return within(screen.getByRole('dialog', { name: 'Accept ' + side }));
  };
  const keep = accept().getByRole('button', { name: 'Continue Merge' });
  expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  await act(async () => { fireEvent.click(keep); });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);

  fireEvent.click(accept().getByRole('button', { name: 'Discard Changes and Accept ' + side }));
  await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
  expect(view.state.doc.toString()).toBe(expected);
  expect(rpcTransport.last('mergeFlushAndClose')?.args).toEqual([
    'merge-accept', expect.objectContaining({
      result, lines: expected.split('\n'), states: [expect.objectContaining({ resolvedLeft: true, resolvedRight: true })],
    }),
  ]);
});

function mountTwoConflicts(iterative: boolean) {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={{ ...twoConflicts, iterative }} winId="merge-apply" />);
  return EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
}

async function expectResolved(lines: string[]) {
  await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
  const resolved = expect.objectContaining({ resolvedLeft: true, resolvedRight: true });
  expect(rpcTransport.last('mergeFlushAndClose')?.args).toEqual([
    'merge-apply', expect.objectContaining({ result: 'RESOLVED', lines, states: [resolved, resolved] }),
  ]);
}

it.each([
  { entry: 'footer', iterative: true },
  { entry: 'Cmd+Enter', iterative: true },
  { entry: 'Ctrl+Enter', iterative: false },
])('preserves the typed Result on back and applies it once from $entry', async ({ entry, iterative }) => {
  const view = mountTwoConflicts(iterative);
  await act(async () => view.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
  const ask = () => {
    if (entry === 'footer') {
      fireEvent.click(screen.getByRole('button', { name: 'Apply Changes' }));
    } else {
      view.focus();
      expect(fireEvent.keyDown(view.contentDOM, {
        key: 'Enter', code: 'Enter', keyCode: 13, ctrlKey: entry === 'Ctrl+Enter', metaKey: entry === 'Cmd+Enter',
      })).toBe(false);
    }
    return within(screen.getByRole('dialog', { name: iterative ? 'Unprocessed Changes' : 'Apply Changes' }));
  };
  fireEvent.click(ask().getByRole('button', { name: iterative ? 'Back to Resolving' : 'Continue Merge' }));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(view.state.doc.toString()).toBe('draft-header\nbase-1\nanchor\nbase-2');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  fireEvent.click(ask().getByRole('button', { name: iterative ? 'Save Current Result' : 'Apply Changes and Mark Resolved' }));
  await expectResolved(['draft-header', 'base-1', 'anchor', 'base-2']);
});

it.each(['Apply Changes', 'Close', 'Escape'])('handles %s on the completion balloon without losing the mixed Result', async entry => {
  const view = mountTwoConflicts(true);
  fireEvent.click(document.querySelector('.mg-left .mg-op[data-action=apply][data-i="0"]')!, { metaKey: true });
  fireEvent.click(document.querySelector('.mg-right .mg-op[data-action=apply][data-i="1"]')!, { metaKey: true });
  const balloon = within(await screen.findByRole('status'));
  const mixed = ['header', 'left-1', 'anchor', 'right-2'];
  expect(view.state.doc.toString()).toBe(mixed.join('\n'));
  if (entry === 'Apply Changes') {
    fireEvent.click(balloon.getByRole('button', { name: entry }));
    await expectResolved(mixed);
    return;
  }
  if (entry === 'Escape') fireEvent.keyDown(view.contentDOM, { key: 'Escape' });
  else fireEvent.click(balloon.getByRole('button', { name: 'Close' }));
  expect(screen.queryByRole('status')).toBeNull();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  expect(view.state.doc.toString()).toBe(mixed.join('\n'));
  await act(async () => view.dispatch({ changes: { from: 0, insert: 'after-' }, userEvent: 'input.type' }));
  expect(view.state.doc.toString()).toBe('after-' + mixed.join('\n'));
});
