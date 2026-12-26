// Exercise the mounted merge window with real CodeMirror/WASM and a deferred host transport.
import { undo } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { expect, it, vi } from 'vitest';
import { setLocale } from '../../lib/l10n';
import { rpcTransport } from '../../test/rpcMock';
import { MergeApp } from '../main';
import { init, twoConflicts } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

function defer() {
  let resolve!: () => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<void>((ok, fail) => {
    resolve = ok;
    reject = fail;
  });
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
      fireEvent.click(screen.getByRole('button', { name: 'Use Left File' }));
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
      result: 'CANCEL',
      lines: ['draft-header', 'base', 'footer'],
      contentModified: true,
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

it('keeps a dirty Result on Escape, Continue and backdrop dismissal, then saves the latest edit once', async () => {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={twoConflicts} winId="merge-fixture" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  const type = (insert: string) =>
    act(async () => view.dispatch({ changes: { from: 0, insert }, userEvent: 'input.type' }));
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
    result: 'CANCEL',
    lines: ['last-draft-header', 'base-1', 'anchor', 'base-2'],
    contentModified: true,
  });
});

it.each([
  { side: 'Left', result: 'LEFT', expected: 'header\nleft\nfooter' },
  { side: 'Right', result: 'RIGHT', expected: 'header\nright\nfooter' },
])(
  'keeps a typed draft on Continue, then accepts only the confirmed $side file from the footer',
  async ({ side, result, expected }) => {
    rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
    const { container } = render(<MergeApp init={init} winId="merge-accept" />);
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
    await act(async () => view.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
    // Wait for the draft's checkpoint so a later write cannot be mistaken for that autosave.
    await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1));
    expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
      result: 'CANCEL',
      lines: ['draft-header', 'base', 'footer'],
    });
    const accept = () => {
      const whole = within(screen.getByRole('group', { name: 'Replace Entire Result' }));
      fireEvent.click(whole.getByRole('button', { name: 'Use ' + side + ' File' }));
      return within(screen.getByRole('dialog', { name: 'Use ' + side + ' File' }));
    };
    const keep = accept().getByRole('button', { name: 'Continue Merge' });
    expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
    await act(async () => {
      fireEvent.click(keep);
    });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);

    fireEvent.click(accept().getByRole('button', { name: 'Discard Changes and Accept ' + side }));
    await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
    expect(view.state.doc.toString()).toBe(expected);
    expect(rpcTransport.last('mergeFlushAndClose')?.args).toEqual([
      'merge-accept',
      expect.objectContaining({
        result,
        lines: expected.split('\n'),
        states: [expect.objectContaining({ resolvedLeft: true, resolvedRight: true })],
      }),
    ]);
  },
);

function mountTwoConflicts(iterative: boolean) {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={{ ...twoConflicts, iterative }} winId="merge-apply" />);
  return EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
}

async function expectResolved(lines: string[]) {
  await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
  const resolved = expect.objectContaining({ resolvedLeft: true, resolvedRight: true });
  expect(rpcTransport.last('mergeFlushAndClose')?.args).toEqual([
    'merge-apply',
    expect.objectContaining({ result: 'RESOLVED', lines, states: [resolved, resolved] }),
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
      const currentResult = within(screen.getByRole('group', { name: 'Current Result' }));
      expect(currentResult.getByRole('button', { name: iterative ? 'Save and Close' : 'Cancel' })).toBeTruthy();
      fireEvent.click(currentResult.getByRole('button', { name: 'Apply Result' }));
    } else {
      view.focus();
      expect(
        fireEvent.keyDown(view.contentDOM, {
          key: 'Enter',
          code: 'Enter',
          keyCode: 13,
          ctrlKey: entry === 'Ctrl+Enter',
          metaKey: entry === 'Cmd+Enter',
        }),
      ).toBe(false);
    }
    return within(screen.getByRole('dialog', { name: iterative ? 'Unprocessed Changes' : 'Apply Changes' }));
  };
  fireEvent.click(ask().getByRole('button', { name: iterative ? 'Back to Resolving' : 'Continue Merge' }));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(view.state.doc.toString()).toBe('draft-header\nbase-1\nanchor\nbase-2');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  fireEvent.click(
    ask().getByRole('button', { name: iterative ? 'Save Current Result' : 'Apply Changes and Mark Resolved' }),
  );
  await expectResolved(['draft-header', 'base-1', 'anchor', 'base-2']);
});

it.each(['Apply Result', 'Close', 'Escape'])(
  'handles %s on the completion balloon without losing the mixed Result',
  async (entry) => {
    const view = mountTwoConflicts(true);
    fireEvent.click(document.querySelector('.mg-left .mg-op[data-action=apply][data-i="0"]')!, { metaKey: true });
    fireEvent.click(document.querySelector('.mg-right .mg-op[data-action=apply][data-i="1"]')!, { metaKey: true });
    const balloon = within(await screen.findByRole('status'));
    const mixed = ['header', 'left-1', 'anchor', 'right-2'];
    expect(view.state.doc.toString()).toBe(mixed.join('\n'));
    if (entry === 'Apply Result') {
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
  },
);

it('shows both conflicts on first load and navigates their Result lines from the toolbar', async () => {
  const view = mountTwoConflicts(true);
  const caretLine = () => view.state.doc.lineAt(view.state.selection.main.head).text;
  const previous = screen.getByRole('button', { name: 'Previous Difference' });
  const next = screen.getByRole('button', { name: 'Next Difference' });
  expect(document.querySelector('.mg-status')?.textContent).toBe('No changes, 2 conflicts');
  expect(next).toHaveProperty('disabled', false);
  expect(previous).toHaveProperty('disabled', false);
  expect(screen.getByRole('button', { name: 'Compare Contents' })).toHaveProperty('disabled', false);
  expect(screen.getByRole('button', { name: 'Revert Conflict Resolution' })).toHaveProperty('disabled', true);
  await waitFor(() => expect(caretLine()).toBe('base-1'));
  fireEvent.click(next);
  expect(caretLine()).toBe('base-2');
  fireEvent.click(previous);
  expect(caretLine()).toBe('base-1');
  expect(view.state.doc.toString()).toBe(twoConflicts.base);
});

it.each([false, true])('shows restored counts and dirty actions on first render (complete: %s)', (complete) => {
  const progress = {
    lines: ['draft-header', 'left-1', 'anchor', complete ? 'right-2' : 'base-2'],
    states: [
      { start: 1, end: 2, resolvedLeft: true, resolvedRight: true, oneside: false },
      { start: 3, end: 4, resolvedLeft: complete, resolvedRight: complete, oneside: false },
    ],
    contentModified: true,
  };
  const { container } = render(<MergeApp init={{ ...twoConflicts, progress }} winId="merge-restored" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  expect(view.state.doc.toString()).toBe(progress.lines.join('\n'));
  expect(container.querySelector('.mg-status')?.textContent).toBe(
    complete ? 'No changes, No conflicts' : 'No changes, 1 conflict',
  );
  expect(screen.getByRole('button', { name: 'Revert Conflict Resolution' })).toHaveProperty('disabled', false);
  expect(screen.getByRole('button', { name: 'Previous Difference' })).toHaveProperty('disabled', complete);
  expect(screen.getByRole('button', { name: 'Next Difference' })).toHaveProperty('disabled', complete);
  expect(screen.queryByRole('status')).toBeNull();
  expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
});

it('does not checkpoint initial scrolling, but persists a resolution even without a text edit', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'requestAnimationFrame', 'cancelAnimationFrame'] });
  try {
    const view = mountTwoConflicts(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(view.state.doc.lineAt(view.state.selection.main.head).text).toBe('base-1');
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Next Difference' }));
    act(() => rpcTransport.emitEvent('appThemeEvent', { theme: { themeClass: 'ij-dark', dark: true } }));
    act(() => rpcTransport.emitEvent('appThemeEvent', { theme: { themeClass: 'ij-light', dark: false } }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(view.state.doc.lineAt(view.state.selection.main.head).text).toBe('base-2');
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
    fireEvent.click(document.querySelector('.mg-left .mg-op[data-action=ignore][data-i="0"]')!, { metaKey: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
    expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
      lines: ['header', 'base-1', 'anchor', 'base-2'],
      states: [
        { resolvedLeft: true, resolvedRight: true },
        { resolvedLeft: false, resolvedRight: false },
      ],
    });
    act(() => {
      expect(undo(view)).toBe(true);
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(2);
    expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
      lines: ['header', 'base-1', 'anchor', 'base-2'],
      states: [
        { resolvedLeft: false, resolvedRight: false },
        { resolvedLeft: false, resolvedRight: false },
      ],
    });
  } finally {
    vi.useRealTimers();
  }
});

it('prompts for confirmation on native close for a dirty non-iterative merge', async () => {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={{ ...init, iterative: false }} winId="merge-non-iter" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  await act(async () => view.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
  await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-non-iter' }));
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  const dialog = within(await screen.findByRole('dialog', { name: 'Cancel Merge' }));
  fireEvent.click(dialog.getByRole('button', { name: 'Continue Merge' }));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(view.state.doc.toString()).toBe('draft-header\nbase\nfooter');
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);

  await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-non-iter' }));
  const confirm = within(await screen.findByRole('dialog', { name: 'Cancel Merge' }));
  fireEvent.click(confirm.getByRole('button', { name: 'Discard Changes and Cancel Merge' }));
  await waitFor(() => expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(1));
  expect(rpcTransport.paramsOf('mergeFlushAndClose')).toMatchObject({ result: 'CANCEL', contentModified: true });
});

it('focuses an open confirmation dialog when native close arrives', async () => {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={init} winId="merge-focus-ask" />);
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
  await act(async () => view.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
  fireEvent.click(screen.getByRole('button', { name: 'Save and Close' }));
  const dialog = screen.getByRole('dialog', { name: 'Save and Close' });
  view.focus();
  expect(dialog.contains(document.activeElement)).toBe(false);
  await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-focus-ask' }));
  expect(dialog.contains(document.activeElement)).toBe(true);
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
});

it('re-renders translated controls when locale changes after mount', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = vi.fn(async () => new Response(JSON.stringify({ 'Apply Result': '应用结果' }), { status: 200 }));
  try {
    await setLocale('en');
    render(<MergeApp init={init} winId="merge-l10n" />);
    expect(screen.getByRole('button', { name: 'Apply Result' })).toBeTruthy();
    await act(async () => {
      await setLocale('zh-cn');
    });
    await waitFor(() => expect(screen.getByRole('button', { name: '应用结果' })).toBeTruthy());
    expect(document.documentElement.lang).toBe('zh-CN');
  } finally {
    await act(async () => {
      await setLocale('en');
    });
    globalThis.fetch = originalFetch;
  }
});
