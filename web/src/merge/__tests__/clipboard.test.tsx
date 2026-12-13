import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { beforeEach, expect, it, vi } from 'vitest';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { modelValue } from '../engine';
import { MergeApp } from '../main';
import { twoConflicts } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ readText: vi.fn(), writeText: vi.fn() }));
beforeEach(() => {
  vi.mocked(readText).mockReset().mockResolvedValue('fixture');
  vi.mocked(writeText).mockReset().mockResolvedValue();
});

async function mount() {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={twoConflicts} winId="merge-clipboard" />);
  const editor = (pane: string) =>
    EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-' + pane + ' .cm-editor')!)!;
  const result = editor('result');
  await waitFor(() => expect(result.state.doc.lineAt(result.state.selection.main.head).text).toBe('base-1'));
  return { editor, result };
}

function menu(view: EditorView) {
  const line = view.state.doc.line(4);
  view.dispatch({ selection: { anchor: line.from + 1, head: line.to } });
  const hit = vi.spyOn(view, 'posAtCoords').mockReturnValueOnce(line.from + 2);
  try {
    fireEvent.contextMenu(view.contentDOM, { button: 2 });
  } finally {
    hit.mockRestore();
  }
  return within(screen.getByRole('menu'));
}

it.each([
  { pane: 'left', marker: 'eft-2' },
  { pane: 'result', marker: 'ase-2' },
  { pane: 'right', marker: 'ight-2' },
])('copies only the selected $pane marker and keeps side panes read-only', async ({ pane, marker }) => {
  const { editor, result } = await mount();
  const popup = menu(editor(pane));
  if (pane !== 'result') {
    expect(popup.queryByText('Cut')).toBeNull();
    expect(popup.queryByText('Paste')).toBeNull();
  }
  fireEvent.click(popup.getByText('Copy'));
  expect(writeText).toHaveBeenCalledExactlyOnceWith(marker);
  expect(readText).not.toHaveBeenCalled();
  expect([editor('left'), result, editor('right')].map((v) => v.state.doc.toString())).toEqual([
    twoConflicts.left,
    twoConflicts.base,
    twoConflicts.right,
  ]);
  expect(modelValue(result.state).contentModified).toBe(false);
});

for (const action of ['Cut', 'Paste'] as const) {
  function pending() {
    const transfer = deferred<string>();
    if (action === 'Cut') vi.mocked(writeText).mockImplementationOnce(() => transfer.promise.then(() => undefined));
    else vi.mocked(readText).mockReturnValueOnce(transfer.promise);
    return transfer;
  }

  it(action + ' waits for the clipboard and replaces just the selection in Result', async () => {
    const { editor, result } = await mount();
    const transfer = pending();
    fireEvent.click(menu(result).getByText(action));
    if (action === 'Cut') expect(writeText).toHaveBeenCalledExactlyOnceWith('ase-2');
    else expect(readText).toHaveBeenCalledTimes(1);
    expect(result.state.doc.toString()).toBe(twoConflicts.base);
    expect(modelValue(result.state).contentModified).toBe(false);
    await act(async () => transfer.resolve('fixture'));
    const expected = 'header\nbase-1\nanchor\nb' + (action === 'Paste' ? 'fixture' : '');
    expect(result.state.doc.toString()).toBe(expected);
    expect(editor('left').state.doc.toString()).toBe(twoConflicts.left);
    expect(editor('right').state.doc.toString()).toBe(twoConflicts.right);
    await waitFor(() =>
      expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
        contentModified: true,
        lines: expected.split('\n'),
      }),
    );
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  });

  it(action + ' preserves the selection and shows one non-destructive error on denial', async () => {
    const { result } = await mount();
    const transfer = pending();
    fireEvent.click(menu(result).getByText(action));
    await act(async () => transfer.reject(new Error('fixture denied')));
    expect(result.state.doc.toString()).toBe(twoConflicts.base);
    expect(result.state.sliceDoc(result.state.selection.main.from, result.state.selection.main.to)).toBe('ase-2');
    expect(modelValue(result.state).contentModified).toBe(false);
    expect((await screen.findByRole('alert')).textContent).toContain('clipboard');
    expect(screen.queryByRole('button', { name: 'Discard & Close' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  });

  it(action + ' never starts a new transfer while closing', async () => {
    const { result } = await mount();
    const flush = deferred<void>();
    rpcTransport.reply('mergeFlushAndClose', () => flush.promise);
    await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-clipboard' }));
    expect(result.contentDOM.getAttribute('aria-readonly')).toBe('true');
    fireEvent.click(menu(result).getByText(action));
    expect(readText).not.toHaveBeenCalled();
    expect(writeText).not.toHaveBeenCalled();
    expect(result.state.doc.toString()).toBe(twoConflicts.base);
    await act(async () => flush.resolve());
  });

  it(action + ' does not edit in the background or steal focus from another pane', async () => {
    const { result, editor } = await mount();
    result.focus();
    const transfer = pending();
    fireEvent.click(menu(result).getByText(action));
    const side = editor(action === 'Cut' ? 'left' : 'right');
    side.focus();
    expect(document.activeElement).toBe(side.contentDOM);
    await act(async () => transfer.resolve('fixture'));
    expect(document.activeElement).toBe(side.contentDOM);
    expect(result.state.doc.toString()).toBe(twoConflicts.base);
    expect(modelValue(result.state).contentModified).toBe(false);
  });

  it.each(['selection change', 'selection round trip', 'document edit', 'failed close'])(
    action + ' ignores a late transfer after a %s',
    async (change) => {
      const { result } = await mount();
      const transfer = pending();
      fireEvent.click(menu(result).getByText(action));
      if (change === 'selection change' || change === 'selection round trip') {
        const original = result.state.selection;
        const line = result.state.doc.line(2);
        result.dispatch({ selection: { anchor: line.from, head: line.to } });
        if (change === 'selection round trip') result.dispatch({ selection: original });
      } else if (change === 'document edit') {
        act(() => result.dispatch({ changes: { from: 0, to: 1, insert: 'H' }, userEvent: 'input.type' }));
      } else {
        rpcTransport.reply('mergeFlushAndClose', () => Promise.reject(new Error('save denied')));
        await act(async () => rpcTransport.emitEvent('mergeCloseRequestedEvent', { sessionId: 'merge-clipboard' }));
        expect((await screen.findByRole('alert')).textContent).toBe('save denied');
        expect(rpcTransport.paramsOf('mergeFlushAndClose').lines).toEqual(twoConflicts.base.split('\n'));
      }
      const before = result.state.selection;
      await act(async () => transfer.resolve('fixture'));
      expect(result.state.doc.toString()).toBe(
        change === 'document edit' ? 'H' + twoConflicts.base.slice(1) : twoConflicts.base,
      );
      expect(result.state.selection.eq(before)).toBe(true);
      expect(modelValue(result.state).contentModified).toBe(change === 'document edit');
    },
  );
}

it('does not delete the Result selection when Paste reads an empty clipboard', async () => {
  const { result } = await mount();
  vi.mocked(readText).mockResolvedValueOnce('');
  await act(async () => {
    fireEvent.click(menu(result).getByText('Paste'));
  });
  expect(result.state.doc.toString()).toBe(twoConflicts.base);
  expect(modelValue(result.state).contentModified).toBe(false);
});

it.each([
  { firstSettles: 'older', latest: 'new' },
  { firstSettles: 'newer', latest: 'new' },
  { firstSettles: 'newer', latest: '' },
])(
  'only the newest Paste can write (first settled: $firstSettles, newest value: "$latest")',
  async ({ firstSettles, latest }) => {
    const { result } = await mount();
    const oldRead = deferred<string>(),
      newRead = deferred<string>();
    vi.mocked(readText).mockReturnValueOnce(oldRead.promise).mockReturnValueOnce(newRead.promise);
    fireEvent.click(menu(result).getByText('Paste'));
    fireEvent.click(menu(result).getByText('Paste'));
    expect(readText).toHaveBeenCalledTimes(2);
    const expected = latest ? 'header\nbase-1\nanchor\nbnew' : twoConflicts.base;
    if (firstSettles === 'older') {
      await act(async () => oldRead.resolve('stale'));
      expect(result.state.doc.toString()).toBe(twoConflicts.base);
      await act(async () => newRead.resolve(latest));
    } else {
      await act(async () => newRead.resolve(latest));
      expect(result.state.doc.toString()).toBe(expected);
      await act(async () => oldRead.resolve('stale'));
    }
    expect(result.state.doc.toString()).toBe(expected);
    expect(modelValue(result.state).contentModified).toBe(!!latest);
  },
);
