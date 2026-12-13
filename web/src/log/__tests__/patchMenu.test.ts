import { afterEach, expect, it, vi } from 'vitest';
import type { Change, ContextInfo, DetailsResult, RowData } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { changesMenu, commitMenu } from '../menus';
import type { LogStore } from '../store';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();
afterEach(closePopup);

const original = 'a'.repeat(40);
const later = 'b'.repeat(40);
const parent = 'c'.repeat(40);
const root = '/bound-repo';
const anchor = { x: 0, y: 0 };
const info: ContextInfo = {
  refs: [],
  inHead: true,
  pushed: false,
  hasMerges: false,
  isHead: false,
  operation: 'none',
};
const patchItem = () =>
  [...document.querySelectorAll<HTMLElement>('[role=menuitem]')].find(
    (item) => item.textContent?.trim() === 'Create Patch…',
  );
const selected: Change = { root, path: 'sub/selected.txt', status: 'M' };
const unselected: Change = { root, path: 'unselected.txt', status: 'M' };

it('Changed Files → Create Patch sends only checked provenance from the opened popup', async () => {
  let selection = [{ h: original, p: [parent], r: 1 }] as RowData[];
  let finish!: (context: ContextInfo) => void;
  const sendAction = vi.fn();
  const store = {
    details: {
      details: [{ hash: original, root, parents: [parent] }],
      left: parent,
      right: original,
      changes: [selected, unselected],
    } as DetailsResult,
    selection: new Set([original]),
    selectedRows: () => selection,
    contextInfo: () =>
      new Promise<ContextInfo>((resolve) => {
        finish = resolve;
      }),
    sendAction,
  } as unknown as LogStore;
  const popup = changesMenu(store, anchor, [selected, unselected], undefined, [selected]);
  selection = [{ h: later, p: [original], r: 0 }] as RowData[];
  store.details = { ...store.details!, left: original, right: later };
  store.selection = new Set([later]);
  finish(info);
  await popup;
  expect(patchItem()).toBeDefined();
  patchItem()?.click();
  expect(sendAction).toHaveBeenCalledExactlyOnceWith('change', {
    id: 'createPatch',
    root,
    left: parent,
    right: original,
    hashes: [original],
    changes: [selected],
  });
});

it('File History → Create Patch uses the captured row, not the current selection after popup refresh', async () => {
  let selection = [{ h: original, r: 0 }] as RowData[];
  let finish!: (context: ContextInfo) => void;
  const sendAction = vi.fn();
  const repos = [{ root, head: { branch: 'main', detached: false } }];
  const store = {
    init: { mode: 'history', repos },
    root,
    repos,
    head: repos[0].head,
    selectedRows: () => selection,
    contextInfo: () =>
      new Promise<ContextInfo>((resolve) => {
        finish = resolve;
      }),
    sendAction,
  } as unknown as LogStore;
  const popup = commitMenu(store, anchor);
  selection = [{ h: later, r: 0 }] as RowData[];
  finish(info);
  await popup;
  expect(patchItem()).toBeDefined();
  patchItem()?.click();
  expect(sendAction).toHaveBeenCalledExactlyOnceWith('commit', { id: 'createPatch', hashes: [original] });
});

it('Log → Create Patch keeps its same-repo commits when the visible selection changes', async () => {
  const bound = [
    { h: later, p: [original], r: 1 },
    { h: original, p: [parent], r: 1 },
  ] as RowData[];
  let selection = bound;
  let finish!: (result: ContextInfo) => void;
  const sendAction = vi.fn();
  const head = { branch: 'main', detached: false };
  const repos = [
    { root: '/other', head },
    { root, head },
  ];
  const store = {
    init: { mode: 'log', repos, multi: true },
    root: '/other',
    repos,
    head,
    selectedRows: () => selection,
    contextInfo: () =>
      new Promise<ContextInfo>((resolve) => {
        finish = resolve;
      }),
    sendAction,
  } as unknown as LogStore;
  const popup = commitMenu(store, anchor);
  selection = [{ ...bound[0], h: parent, p: [], r: 0 }];
  finish(info);
  await popup;
  const item = patchItem();
  expect(item).toBeDefined();
  item?.click();
  expect(sendAction).toHaveBeenCalledExactlyOnceWith('commit', { id: 'createPatch', root, hashes: [later, original] });
});

it('Log → Create Patch disables a cross-repository selection rather than borrowing an active root', async () => {
  const head = { branch: 'main', detached: false };
  const repos = [
    { root: '/other', head },
    { root, head },
  ];
  const sendAction = vi.fn();
  const store = {
    init: { mode: 'log', repos, multi: true },
    root: '/other',
    repos,
    head,
    selectedRows: () => [
      { h: later, p: [parent], r: 0 },
      { h: original, p: [parent], r: 1 },
    ],
    contextInfo: async () => ({ ...info, mixedRoots: true }),
    sendAction,
  } as unknown as LogStore;
  await commitMenu(store, anchor);
  const item = [...document.querySelectorAll<HTMLElement>('[role=menuitem]')].find(
    (el) => el.querySelector('.menu-text')?.firstChild?.textContent === 'Create Patch…',
  );
  expect(item?.getAttribute('aria-disabled')).toBe('true');
  expect(item?.textContent).toContain('Select commits from one repository');
  item?.click();
  expect(sendAction).not.toHaveBeenCalled();
});
