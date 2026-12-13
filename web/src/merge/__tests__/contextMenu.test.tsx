import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { MergeApp } from '../main';
import { twoConflicts } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

function editor(pane: string) {
  return EditorView.findFromDOM(document.querySelector<HTMLElement>('.mg-' + pane + ' .cm-editor')!)!;
}

async function openDraft(fixture = twoConflicts) {
  rpcTransport.replies({ mergeProgress: undefined, mergeFlushAndClose: undefined });
  render(<MergeApp init={fixture} winId="merge-menu" />);
  const result = editor('result');
  await waitFor(() => expect(result.state.doc.lineAt(result.state.selection.main.head).number).toBe(2));
  // Shift both Result ranges by a line; side selections still use their original coordinates.
  act(() => result.dispatch({ changes: { from: 0, insert: 'draft\n' }, userEvent: 'input.type' }));
  return result;
}

function context(view: EditorView, line: number) {
  // jsdom has no layout. Replace only the pixel-to-offset lookup, not the selection or popup.
  const pos = view.state.doc.line(line).from + 1;
  const hit = vi.spyOn(view, 'posAtCoords').mockReturnValueOnce(pos);
  try {
    fireEvent.contextMenu(view.contentDOM, { clientX: 8, clientY: 75, button: 2 });
    expect(hit).toHaveBeenCalledWith({ x: 8, y: 75 });
    expect(screen.getByRole('menu')).toBeTruthy();
  } finally {
    hit.mockRestore();
  }
  return pos;
}

const open = { resolvedLeft: false, resolvedRight: false, oneside: false };
const resolved = { resolvedLeft: true, resolvedRight: true, oneside: false };
const acceptedLeft = { resolvedLeft: true, resolvedRight: false, oneside: true };
const acceptedRight = { resolvedLeft: false, resolvedRight: true, oneside: true };

async function expectDraft(result: EditorView, first: string, second: string, flags: typeof open) {
  const lines = ['draft', 'header', first, 'anchor', second];
  expect(result.state.doc.toString()).toBe(lines.join('\n'));
  await waitFor(() =>
    expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
      result: 'CANCEL',
      contentModified: true,
      lines,
      states: [
        { start: 2, end: 3, ...open },
        { start: 4, end: 5, ...flags },
      ],
    }),
  );
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
}

it.each([
  { pane: 'left', action: 'Accept', text: 'left-2', flags: acceptedLeft },
  { pane: 'right', action: 'Accept', text: 'right-2', flags: acceptedRight },
  { pane: 'result', action: 'Accept Left Side', text: 'left-2', flags: acceptedLeft },
  { pane: 'result', action: 'Accept Right Side', text: 'right-2', flags: acceptedRight },
  { pane: 'result', action: 'Resolve using Left', text: 'left-2', flags: resolved },
  { pane: 'result', action: 'Resolve using Right', text: 'right-2', flags: resolved },
  { pane: 'left', action: 'Ignore', text: 'base-2', flags: { ...open, resolvedLeft: true } },
  { pane: 'right', action: 'Ignore', text: 'base-2', flags: { ...open, resolvedRight: true } },
  { pane: 'result', action: 'Ignore', text: 'base-2', flags: resolved },
])(
  '$pane menu: $action affects the right-clicked conflict, not the old selection',
  async ({ pane, action, text, flags }) => {
    const result = await openDraft();
    const view = editor(pane);
    const first = view.state.doc.line(pane === 'result' ? 3 : 2);
    view.dispatch({ selection: { anchor: first.from, head: first.to } });
    const second = pane === 'result' ? 5 : 4;
    const hit = context(view, second);
    expect(view.state.selection.main).toMatchObject({ from: hit, to: hit });
    expect(screen.queryByRole('menuitem', { name: 'Resolve Automatically' })).toBeNull();
    fireEvent.click(within(screen.getByRole('menu')).getByText(action));
    expect(screen.queryByRole('menu')).toBeNull();
    await expectDraft(result, 'base-1', text, flags);
    context(view, second);
    expect(within(screen.getByRole('menu')).queryByText(action)).toBeNull();
  },
);

it('auto-resolves only the chosen eligible conflict and excludes a manually edited Result', async () => {
  const first = 'const a = 1, b = 2;';
  const result = await openDraft({
    ...twoConflicts,
    base: 'header\n' + first + '\nanchor\nconst x = 3, y = 4;',
    left: 'header\nconst a = 10, b = 2;\nanchor\nconst x = 30, y = 4;',
    right: 'header\nconst a = 1, b = 20;\nanchor\nconst x = 3, y = 40;',
  });
  const auto = { name: 'Resolve Automatically' };
  context(result, 3);
  expect(screen.getByRole('menuitem', auto)).toBeTruthy();
  context(result, 5);
  fireEvent.click(screen.getByRole('menuitem', auto));
  await expectDraft(result, first, 'const x = 30, y = 40;', resolved);
  context(result, 5);
  expect(screen.queryByRole('menuitem', auto)).toBeNull();
  expect(screen.queryByRole('menuitem', { name: 'Ignore' })).toBeNull();
  act(() =>
    result.dispatch({ changes: { from: result.state.doc.line(3).from, insert: '// ' }, userEvent: 'input.type' }),
  );
  context(result, 3);
  expect(screen.queryByRole('menuitem', auto)).toBeNull();
  expect(screen.getByRole('menuitem', { name: 'Ignore' })).toBeTruthy();
  await expectDraft(result, '// ' + first, 'const x = 30, y = 40;', resolved);
});

it.each([false, true])(
  'keeps an existing Result selection on right click (includes second line: %s)',
  async (includeSecond) => {
    const result = await openDraft();
    const anchor = result.state.doc.line(3).from;
    const second = result.state.doc.line(5);
    const head = includeSecond ? second.to : second.from;
    result.dispatch({ selection: { anchor, head } });
    context(result, 4); // unchanged line inside the selection; not a conflict by itself
    expect(result.state.selection.main).toMatchObject({ anchor, head });
    fireEvent.click(within(screen.getByRole('menu')).getByText('Accept Left Side'));
    const lines = ['draft', 'header', 'left-1', 'anchor', includeSecond ? 'left-2' : 'base-2'];
    expect(result.state.doc.toString()).toBe(lines.join('\n'));
    await waitFor(() =>
      expect(rpcTransport.paramsOf('mergeProgress')).toMatchObject({
        lines,
        states: [acceptedLeft, includeSecond ? acceptedLeft : open],
      }),
    );
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  },
);
