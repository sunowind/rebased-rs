import { EditorView } from '@codemirror/view';
import { act, fireEvent, render, screen } from '@testing-library/preact';
import { expect, it, vi } from 'vitest';
import { rpcTransport } from '../../test/rpcMock';
import { MergeApp } from '../main';
import { twoConflicts } from './mountedMerge';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

it.each([
  ['Left and Middle', 'left-result'],
  ['Right and Middle', 'result-right'],
  ['Left and Right', 'left-right'],
  ['Base and Left', 'base-left'],
  ['Base and Result', 'base-result'],
  ['Base and Right', 'base-right'],
])('Compare Contents: %s captures the requested panes at click time, before any save', (label, mode) => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'requestAnimationFrame', 'cancelAnimationFrame'] });
  try {
    rpcTransport.replies({ mergeCompare: undefined });
    render(<MergeApp init={{ ...twoConflicts, editorVersion: 23 }} winId="compare-owner" />);
    const view = EditorView.findFromDOM(document.querySelector<HTMLElement>('.mg-result .cm-editor')!)!;
    act(() => view.dispatch({ changes: { from: 0, insert: 'unsaved 🐈\n' }, userEvent: 'input.type' }));
    const text = 'unsaved 🐈\n' + twoConflicts.base;
    fireEvent.click(screen.getByRole('button', { name: 'Compare Contents' }));
    fireEvent.click(screen.getByRole('menuitem', { name: label }));
    expect(rpcTransport.callsOf('mergeCompare')).toHaveLength(1);
    expect(rpcTransport.last('mergeCompare')?.args).toEqual([
      'compare-owner',
      {
        mode,
        editorVersion: 23,
        ...(mode.includes('result') ? { result: text } : {}),
      },
    ]);
    expect(view.state.doc.toString()).toBe(text);
    expect(rpcTransport.callsOf('mergeProgress')).toHaveLength(0);
    expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
    expect(screen.queryByRole('menu')).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it('reports a refused comparison without exposing the draft or offering to discard it', async () => {
  rpcTransport.reply('mergeCompare', () => {
    throw new Error('private text');
  });
  render(<MergeApp init={twoConflicts} winId="compare-owner" />);
  fireEvent.click(screen.getByRole('button', { name: 'Compare Contents' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Base and Result' }));
  expect((await screen.findByRole('alert')).textContent).toBe('Cannot show diff');
  expect(screen.queryByRole('button', { name: 'Discard & Close' })).toBeNull();
  expect(rpcTransport.callsOf('mergeFlushAndClose')).toHaveLength(0);
});
