import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterAll, expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { modelValue } from '../engine';
import { MergeApp } from '../main';
import { twoConflicts } from './mountedMerge';

// CodeMirror resolves Mod at module load. Exercise both Command and physical Control on macOS.
const platform = vi.hoisted(() => vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel'));
afterAll(() => {
  platform.mockRestore();
});
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

const panes = ['left', 'result', 'right'] as const;
const marker = (view: EditorView) => view.state.doc.lineAt(view.state.selection.main.head).text;

const threeConflicts = {
  ...twoConflicts,
  base: twoConflicts.base + '\nseparator\nbase-3',
  left: twoConflicts.left + '\nseparator\nleft-3',
  right: twoConflicts.right + '\nseparator\nright-3',
};

async function mount(fixture = twoConflicts) {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  const { container } = render(<MergeApp init={fixture} winId="merge-keys" />);
  const pane = (side: string) =>
    EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-' + side + ' .cm-editor')!)!;
  const result = pane('result');
  await waitFor(() => expect(marker(result)).toBe('base-1'));
  return { result, pane };
}

it.each([
  { shiftKey: false, expected: 'base-2' },
  { shiftKey: true, expected: 'base-3' },
])('navigates exactly once on F7 (shift: $shiftKey) in Result and from the toolbar', async ({ shiftKey, expected }) => {
  const { result } = await mount(threeConflicts);
  for (const target of [result.contentDOM, screen.getByRole('button', { name: 'Next Difference' })]) {
    result.dispatch({ selection: { anchor: result.state.doc.line(2).from } });
    target.focus();
    expect(document.activeElement).toBe(target);
    expect(fireEvent.keyDown(target, { key: 'F7', keyCode: 118, shiftKey })).toBe(false);
    expect(marker(result)).toBe(expected);
  }
  expect(result.state.doc.toString()).toBe(threeConflicts.base);
  expect(modelValue(result.state).contentModified).toBe(false);
});

it('leaves modified F7 and popups alone; plain navigation does not checkpoint the draft', async () => {
  const { result } = await mount(threeConflicts);
  result.focus();
  act(() => result.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
  await waitFor(() => expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1));
  const f7 = { key: 'F7', keyCode: 118 };
  for (const modifier of ['altKey', 'metaKey', 'ctrlKey']) {
    expect(fireEvent.keyDown(result.contentDOM, { ...f7, [modifier]: true })).toBe(true);
    expect(marker(result)).toBe('base-1');
  }
  fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
  expect(screen.getByRole('menu')).toBeTruthy();
  fireEvent.keyDown(result.contentDOM, f7);
  expect(marker(result)).toBe('base-1');
  fireEvent.keyDown(document, { key: 'Escape' });
  expect(screen.queryByRole('menu')).toBeNull();
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  try {
    fireEvent.keyDown(result.contentDOM, f7);
    expect(marker(result)).toBe('base-2');
    fireEvent.keyDown(result.contentDOM, f7);
    expect(marker(result)).toBe('base-3');
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(result.state.doc.toString()).toBe('draft-' + threeConflicts.base);
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

for (const modifier of ['metaKey', 'ctrlKey']) {
  it(modifier + '+Alt+Up/Down moves Result from each focused pane without editing it', async () => {
    const { result, pane } = await mount(threeConflicts);
    for (const side of panes) {
      const editor = pane(side);
      for (const key of ['ArrowDown', 'ArrowUp']) {
        editor.focus();
        expect(document.activeElement).toBe(editor.contentDOM);
        expect(
          fireEvent.keyDown(editor.contentDOM, {
            [modifier]: true,
            altKey: true,
            key,
            keyCode: key === 'ArrowDown' ? 40 : 38,
          }),
        ).toBe(false);
        expect(marker(result)).toBe(key === 'ArrowDown' ? 'base-2' : 'base-1');
        expect(document.activeElement).toBe(result.contentDOM);
      }
    }
    expect(result.state.doc.toString()).toBe(threeConflicts.base);
    expect(modelValue(result.state).contentModified).toBe(false);
  });

  it.each([
    { key: 'r', side: 'left', forbidden: 'right', macChar: '®' },
    { key: 'a', side: 'right', forbidden: 'left', macChar: 'å' },
  ])(
    modifier + '+Alt+$key applies only the second $side hunk in allowed panes',
    async ({ key, side, forbidden, macChar }) => {
      const { result, pane } = await mount();
      act(() => result.dispatch({ changes: { from: 0, insert: 'draft-' }, userEvent: 'input.type' }));
      const shortcut = {
        [modifier]: true,
        altKey: true,
        key: modifier === 'metaKey' ? macChar : key,
        keyCode: key.toUpperCase().charCodeAt(0),
      };
      const perform = (editor: EditorView) => {
        editor.focus();
        editor.dispatch({ selection: { anchor: editor.state.doc.line(4).from } });
        expect(document.activeElement).toBe(editor.contentDOM);
        expect(fireEvent.keyDown(editor.contentDOM, shortcut)).toBe(false);
      };
      const before = modelValue(result.state);
      perform(pane(forbidden));
      expect(modelValue(result.state)).toEqual(before);
      expect(result.state.doc.toString()).toBe('draft-' + twoConflicts.base);
      for (const editor of [pane(side), result]) {
        perform(editor);
        expect(result.state.doc.toString()).toBe('draft-header\nbase-1\nanchor\n' + side + '-2');
        expect(modelValue(result.state).states).toMatchObject([
          { resolvedLeft: false, resolvedRight: false },
          { resolvedLeft: side === 'left', resolvedRight: side === 'right', oneside: true },
        ]);
        expect(fireEvent.keyDown(result.contentDOM, { key: 'z', keyCode: 90, metaKey: true })).toBe(false);
        expect(result.state.doc.toString()).toBe('draft-' + twoConflicts.base);
        expect(modelValue(result.state)).toEqual(before);
      }
      expect(fireEvent.keyDown(result.contentDOM, { key, keyCode: shortcut.keyCode })).toBe(true);
      expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
    },
  );
}
