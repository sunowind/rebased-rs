// Shared DOM and real WASM setup. Each spec mocks only the host transport before importing MergeApp.
import { readFileSync } from 'node:fs';
import { cleanup } from '@testing-library/preact';
import { afterEach, beforeAll } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import type { MergeEditorInit } from '../../types/bindings';
import { initSync } from '../../wasm/pkg/rebased_merge_wasm.js';
import { initMergeWasm } from '../wasmBridge';

beforeAll(async () => {
  initSync({ module: readFileSync('src/wasm/pkg/rebased_merge_wasm_bg.wasm') });
  await initMergeWasm();
  installDomShims();
  // jsdom has no Range geometry for CodeMirror's asynchronous measurements.
  if (!Range.prototype.getClientRects) Object.defineProperty(Range.prototype, 'getClientRects', { value: () => [] });
  if (!Range.prototype.getBoundingClientRect)
    Object.defineProperty(Range.prototype, 'getBoundingClientRect', { value: () => new DOMRect() });
});
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
});

export const init: MergeEditorInit = {
  editorVersion: 1,
  path: 'conflict.txt',
  fileName: 'conflict.txt',
  titles: { left: [], result: [], right: [] },
  base: 'header\nbase\nfooter',
  left: 'header\nleft\nfooter',
  right: 'header\nright\nfooter',
  contextLines: -1,
  iterative: true,
  settings: { highlight: 'lines', ignore: 'none', syncScroll: false, autoApply: false, collapseUnchanged: false },
};

export const twoConflicts = {
  ...init,
  base: 'header\nbase-1\nanchor\nbase-2',
  left: 'header\nleft-1\nanchor\nleft-2',
  right: 'header\nright-1\nanchor\nright-2',
};
