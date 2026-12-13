import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { foldField, modelValue } from '../engine';
import { MergeApp } from '../main';
import { init } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

function revision(side: string) {
  const gap = (name: string) => Array.from({ length: 8 }, (_, n) => name + n);
  return [...gap('start'), side + '-1', ...gap('middle'), side + '-2', ...gap('end')].join('\n');
}
const fixture = { ...init, contextLines: 1, base: revision('base'), left: revision('left'), right: revision('right') };

async function mount() {
  rpcTransport.replies({ mergeSaveSettings: undefined });
  const { container } = render(<MergeApp init={fixture} winId="merge-view" />);
  // jsdom reports zero line height during CodeMirror's first measurement.
  container.querySelectorAll<HTMLElement>('.cm-line').forEach((line) => {
    line.getBoundingClientRect = () => new DOMRect(0, 0, 320, 14);
  });
  const pane = (name: string) =>
    EditorView.findFromDOM(container.querySelector<HTMLElement>('.mg-' + name + ' .cm-editor')!)!;
  const left = pane('left'),
    result = pane('result'),
    right = pane('right');
  await waitFor(() => expect(result.state.doc.lineAt(result.state.selection.main.head).text).toBe('base-1'));
  const unchanged = () => {
    expect([left, result, right].map((v) => v.state.doc.toString())).toEqual([
      fixture.left,
      fixture.base,
      fixture.right,
    ]);
    expect(modelValue(result.state).contentModified).toBe(false);
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
  };
  return { left, result, right, unchanged };
}

function context(view: EditorView) {
  // Only the hit-test needs geometry; use the first conflict.
  const hit = vi.spyOn(view, 'posAtCoords').mockReturnValueOnce(view.state.doc.line(9).from);
  try {
    fireEvent.contextMenu(view.contentDOM, { button: 2 });
  } finally {
    hit.mockRestore();
  }
}

const saved = (settings: Partial<typeof init.settings>) =>
  waitFor(() => {
    expect(rpcTransport.last('mergeSaveSettings')?.args).toEqual([
      'merge-view',
      { ...init.settings, ...settings, editorVersion: init.editorVersion },
    ]);
  });

function foldedLines(view: EditorView) {
  const doc = view.state.doc;
  const ranges: number[][] = [];
  view.state.field(foldField).between(0, doc.length, (from, to) => {
    ranges.push([doc.lineAt(from).number, doc.lineAt(to).number]);
  });
  return ranges;
}

it.each(['toolbar', 'context'])(
  'folds the three exact unchanged regions from the %s, then expands only the clicked region',
  async (entry) => {
    const { left, result, right, unchanged } = await mount();
    const name = 'Collapse Unchanged Fragments';
    const button = screen.getByRole('button', { name });
    const toggle = () => {
      if (entry === 'toolbar') fireEvent.click(button);
      else {
        context(result);
        fireEvent.click(screen.getByRole('menuitem', { name }));
      }
    };
    const check = (ranges: number[][]) => {
      for (const view of [left, result, right]) expect(foldedLines(view)).toEqual(ranges);
      unchanged();
    };
    check([]);
    toggle();
    await saved({ collapseUnchanged: true });
    expect(button.getAttribute('aria-pressed')).toBe('true');
    check([
      [1, 7],
      [11, 16],
      [20, 26],
    ]);
    fireEvent.click(right.contentDOM.querySelector('.mg-fold[data-group="1"]')!);
    check([
      [1, 7],
      [20, 26],
    ]);
    expect(rpcTransport.callsOf('mergeSaveSettings')).toHaveLength(1);
    toggle();
    await saved({ collapseUnchanged: false });
    expect(button.getAttribute('aria-pressed')).toBe('false');
    check([]);
  },
);

it.each(['settings', 'context'])('syncs a left pane scroll only while enabled from %s', async (entry) => {
  const { left, result, right, unchanged } = await mount();
  // Let the initial goTo finish synchronizing and release its scroll feedback guard.
  await act(async () => {
    await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
  });
  // jsdom has no viewport. Provide three different extents, not a scroll handler.
  const views = [left, result, right];
  views.forEach((view, i) =>
    Object.defineProperties(view.scrollDOM, {
      clientHeight: { value: 80 - 20 * i },
      scrollHeight: { value: view.state.doc.lines * 14 },
    }),
  );
  const positions = () => views.map((view) => view.scrollDOM.scrollTop);
  const scrollLeftTo = (top: number) => {
    left.scrollDOM.scrollTop = top;
    fireEvent.scroll(left.scrollDOM);
  };
  const item = (checked: boolean) => {
    if (entry === 'settings') fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    else context(left);
    const toggle = screen.getByRole('menuitem', { name: 'Synchronize Scrolling' });
    expect(!!toggle.querySelector('img[src*="/actions/checked"]')).toBe(checked);
    return toggle;
  };
  scrollLeftTo(120);
  expect(positions()).toEqual([120, 0, 0]);
  fireEvent.click(item(false));
  await saved({ syncScroll: true });
  scrollLeftTo(160);
  expect(positions()).toEqual([160, 170, 180]);
  scrollLeftTo(284);
  expect(positions()).toEqual([284, 304, 324]);
  scrollLeftTo(0);
  expect(positions()).toEqual([0, 0, 0]);
  fireEvent.click(item(true));
  await saved({ syncScroll: false });
  scrollLeftTo(284);
  expect(positions()).toEqual([284, 0, 0]);
  item(false);
  unchanged();
});
