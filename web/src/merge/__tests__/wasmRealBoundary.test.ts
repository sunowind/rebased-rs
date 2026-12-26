// Independent expectations adapted from vs-idea-gittool v0.5.0 mergeModel,
// mergeResolve and lineDiff tests (Apache-2.0), plus UTF-16 and editor boundaries.
import { readFileSync } from 'node:fs';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { EditorState, Transaction } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { history, undo, redo, isolateHistory } from '@codemirror/commands';
import { installDomShims } from '../../test/dom';
import { buildDecorations, modelExtension, modelValue, runCommand } from '../engine';
import { MergeController } from '../controller';
import { computeInnerDifferences, createMergeModel, initMergeWasm, runMergeCommand } from '../wasmBridge';
import type { MergeWasmApi } from '../wasmBridge';
import init, { initSync } from '../../wasm/pkg/rebased_merge_wasm.js';

let api: MergeWasmApi;
beforeAll(async () => {
  // Instantiate the actual wasm-pack output from bytes; the bridge imports the same module.
  const bytes = readFileSync('src/wasm/pkg/rebased_merge_wasm_bg.wasm');
  initSync({ module: bytes });
  await init();
  api = await initMergeWasm();
  installDomShims();
});

describe('actual wasm-bindgen boundary', () => {
  it('preserves model golden cases, command order and unresolvable input', () => {
    const m = createMergeModel('a\nb\nc', 'a\nL\nc', 'a\nR\nc', 'none');
    expect(m.changes).toMatchObject([
      { base: [1, 2], left: [1, 2], right: [1, 2], kind: 'conflict', canResolve: false },
    ]);
    const auto = runMergeCommand(m, { kind: 'resolveChangeAuto', index: 0 });
    expect(auto.lines).toEqual(['a', 'b', 'c']);
    expect(auto.resolvedCount).toBe(0);
    const right = runMergeCommand(m, { kind: 'replaceChange', index: 0, side: 'right' });
    const left = runMergeCommand({ ...m, ...right }, { kind: 'replaceChange', index: 0, side: 'left' });
    expect(left.lines).toEqual(['a', 'R', 'L', 'c']);
    expect(left.states[0]).toMatchObject({ start: 1, end: 3, resolvedLeft: true, resolvedRight: true });
    const simple = createMergeModel('const x = 1, y = 2;', 'const x = 10, y = 2;', 'const x = 1, y = 20;', 'none');
    expect(simple.changes[0].canResolve).toBe(true);
    expect(runMergeCommand(simple, { kind: 'resolveChangeAuto', index: 0 }).lines).toEqual(['const x = 10, y = 20;']);
  });

  it('caches serialized changes and sides across repeated commands with the same identity', () => {
    const m = createMergeModel('a\nb\nc', 'a\nL\nc', 'a\nR\nc', 'none');
    const spy = vi.spyOn(JSON, 'stringify');
    try {
      const right = runMergeCommand(m, { kind: 'replaceChange', index: 0, side: 'right' });
      const firstCalls = spy.mock.calls.map((c) => c[0]);
      expect(firstCalls).toContain(m.changes);
      expect(firstCalls).toContain(m.sides);

      spy.mockClear();
      const left = runMergeCommand({ ...m, ...right }, { kind: 'replaceChange', index: 0, side: 'left' });
      const secondCalls = spy.mock.calls.map((c) => c[0]);
      expect(secondCalls).not.toContain(m.changes);
      expect(secondCalls).not.toContain(m.sides);
      expect(left.lines).toEqual(['a', 'R', 'L', 'c']);
    } finally {
      spy.mockRestore();
    }
  });

  it('exposes EOL, trailing newline, diff and error contracts', () => {
    for (const [base, left, right, expected, crlf] of [
      ['', '', '', '', false],
      ['a\nb\n', 'a\nb\n', 'a\nb\n', 'a\nb\n', false],
      ['a\r\nb\r\n', 'a\nb\n', 'a\nb', 'a\r\nb\r\n', true],
      ['a\nb', 'a\r\nb', 'a\nb', 'a\r\nb', true],
    ] as const) {
      const m = createMergeModel(base, left, right, 'none');
      expect(m.crlf).toBe(crlf);
      expect(api.join_text_with_eol(JSON.stringify(m.lines), m.crlf)).toBe(expected);
    }
    expect(JSON.parse(api.compute_line_diff('a\nb\nc', 'a\nB\nc\nd'))).toEqual([
      { a0: 1, a1: 2, b0: 1, b1: 2 },
      { a0: 3, a1: 3, b0: 3, b1: 4 },
    ]);
    expect(JSON.parse(api.compute_line_diff('', 'x'))).toEqual([{ a0: 0, a1: 0, b0: 0, b1: 1 }]);
    expect(() => api.run_merge_command('{', '{}')).toThrow();
    expect(() =>
      runMergeCommand(createMergeModel('a', 'b', 'c', 'none'), { kind: 'markResolved', index: 99 }),
    ).toThrow();
  });

  it('uses UTF-16 offsets on all three sides and positions decorations', () => {
    const texts = { base: '量😀 = 🎉;', left: '量😀 = 🦄;', right: '量😀 = 🚀;' };
    const d = computeInnerDifferences(texts.base, texts.left, texts.right, 'default');
    for (const side of ['base', 'left', 'right'] as const) {
      expect(d[side]).toEqual([[6, 8]]);
      expect(texts[side].slice(...d[side][0])).toBe({ base: '🎉', left: '🦄', right: '🚀' }[side]);
      const doc = EditorState.create({ doc: texts[side] }).doc;
      const decorations = buildDecorations(
        doc,
        [{ l0: 0, l1: 1, kind: 'conflict', resolved: false, inner: d[side] }],
        'words',
      );
      const ranges: [number, number][] = [];
      decorations.between(0, doc.length, (from, to) => {
        if (to > from) ranges.push([from, to]);
      });
      expect(ranges).toEqual([[6, 8]]);
    }
  });

  it('keeps editor text and model history together across commands and manual edits', () => {
    const m = createMergeModel('a\nb\nc\nd\ne', 'a\nL\nc\nd\ne', 'a\nR\nc\nd\nE', 'none');
    const view = new EditorView({
      state: EditorState.create({
        doc: m.lines.join('\n'),
        extensions: [
          history(),
          modelExtension(m.changes, { states: m.states, contentModified: m.contentModified }, m.sides),
        ],
      }),
    });
    const snapshot = () => ({ doc: view.state.doc.toString(), ...structuredClone(modelValue(view.state)) });
    try {
      const initial = snapshot();
      runCommand(view, m.changes, m.sides, { kind: 'replaceChange', index: 0, side: 'right' });
      const afterCommand = snapshot();
      expect(afterCommand.doc).toBe('a\nR\nc\nd\ne');
      expect(afterCommand.states[0]).toMatchObject({ start: 1, end: 2, resolvedRight: true, oneside: true });
      view.dispatch({
        changes: [
          { from: 0, insert: 'head\n' },
          { from: view.state.doc.length, insert: '\nend' },
        ],
        annotations: [Transaction.userEvent.of('input'), isolateHistory.of('full')],
      });
      const afterMulti = snapshot();
      expect(afterMulti.doc).toBe('head\na\nR\nc\nd\ne\nend');
      expect(afterMulti.states[0]).toMatchObject({ start: 2, end: 3 });
      const start = view.state.doc.line(2).from;
      const end = view.state.doc.line(4).to;
      view.dispatch({
        changes: { from: start, to: end, insert: '手😀' },
        annotations: [Transaction.userEvent.of('input'), isolateHistory.of('full')],
      });
      const afterCross = snapshot();
      expect(afterCross.doc).toBe('head\n手😀\nd\ne\nend');
      expect(afterCommand.contentModified).toBe(true);
      expect(afterCross.contentModified).toBe(true);
      expect(undo(view)).toBe(true);
      expect(snapshot()).toEqual(afterMulti);
      expect(undo(view)).toBe(true);
      expect(snapshot()).toEqual(afterCommand);
      expect(undo(view)).toBe(true);
      expect(snapshot()).toEqual(initial);
      expect(redo(view)).toBe(true);
      expect(snapshot()).toEqual(afterCommand);
      expect(redo(view)).toBe(true);
      expect(snapshot()).toEqual(afterMulti);
      expect(redo(view)).toBe(true);
      expect(snapshot()).toEqual(afterCross);
    } finally {
      view.destroy();
    }
  });
  it('marks direct Result edits dirty, but not initialization or programmatic transactions', () => {
    const m = createMergeModel('base', 'left', 'right', 'none');
    const view = new EditorView({
      state: EditorState.create({
        doc: m.lines.join('\n'),
        extensions: [history(), modelExtension(m.changes, m, m.sides)],
      }),
    });
    const text = () => view.state.doc.toString();
    const dirty = () => modelValue(view.state).contentModified;
    try {
      expect(text()).toBe('base');
      expect(dirty()).toBe(false);
      view.dispatch({ selection: { anchor: 1 }, userEvent: 'select' });
      expect(dirty()).toBe(false);
      view.dispatch({ changes: { from: 0, insert: 'sync-' }, annotations: Transaction.addToHistory.of(false) });
      expect(text()).toBe('sync-base');
      expect(dirty()).toBe(false);

      view.dispatch({ changes: { from: 5, insert: 'typed-' }, userEvent: 'input.type' });
      expect(text()).toBe('sync-typed-base');
      expect(dirty()).toBe(true);
      expect(undo(view)).toBe(true);
      expect(text()).toBe('sync-base');
      expect(dirty()).toBe(false);
      expect(redo(view)).toBe(true);
      expect(text()).toBe('sync-typed-base');
      expect(dirty()).toBe(true);
      expect(undo(view)).toBe(true);
      view.dispatch({ changes: { from: 5, to: 6 }, userEvent: 'delete.forward' });
      expect(text()).toBe('sync-ase');
      expect(dirty()).toBe(true);
      expect(undo(view)).toBe(true);
      expect(dirty()).toBe(false);
      view.dispatch({ changes: { from: 5, insert: 'pasted-' }, userEvent: 'input.paste' });
      expect(text()).toBe('sync-pasted-base');
      expect(dirty()).toBe(true);
    } finally {
      view.destroy();
    }
  });

  it('reports real controller stats across command undo and redo', () => {
    const settings = {
      highlight: 'lines' as const,
      ignore: 'none' as const,
      syncScroll: false,
      autoApply: false,
      collapseUnchanged: false,
    };
    const base = 'a\nb\nc';
    const controller = new MergeController(
      {
        path: 'f',
        fileName: 'f',
        titles: { left: [], result: [], right: [] },
        base,
        left: 'a\nL\nc',
        right: 'a\nR\nc',
        settings,
        contextLines: 1,
        iterative: false,
      },
      settings,
      false,
    );
    const root = document.createElement('div');
    document.body.appendChild(root);
    const host = () => {
      const outer = document.createElement('div');
      const inner = document.createElement('div');
      root.appendChild(outer);
      outer.appendChild(inner);
      return inner;
    };
    const hosts = { left: host(), result: host(), right: host() };
    const dividers: [SVGSVGElement, SVGSVGElement] = [
      document.createElementNS('http://www.w3.org/2000/svg', 'svg'),
      document.createElementNS('http://www.w3.org/2000/svg', 'svg'),
    ];
    try {
      controller.mount(hosts, dividers);
      expect(controller.stats).toEqual({ changes: 0, conflicts: 1 });
      controller.apply(0, 'right', true);
      expect(controller.resultLines()).toEqual(['a', 'R', 'c']);
      expect(controller.stats).toEqual({ changes: 0, conflicts: 0 });
      controller.undo();
      expect(controller.resultLines()).toEqual(['a', 'b', 'c']);
      expect(controller.stats).toEqual({ changes: 0, conflicts: 1 });
      controller.redo();
      expect(controller.resultLines()).toEqual(['a', 'R', 'c']);
      expect(controller.stats).toEqual({ changes: 0, conflicts: 0 });
    } finally {
      controller.destroy();
      root.remove();
    }
  });
});
