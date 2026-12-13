import { afterEach, expect, it, vi } from 'vitest';
import type { Change, ContextInfo, DetailsResult, RowData } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { changesMenu } from '../menus';
import type { LogStore } from '../store';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();
afterEach(closePopup);

const older = 'a'.repeat(40);
const parent = 'b'.repeat(40);
const later = 'c'.repeat(40);
const change: Change = { root: '/selected-repo', path: 'sub/selected.txt', status: 'M' };
const menuItem = () =>
  [...document.querySelectorAll<HTMLButtonElement>('[role=menuitem]')].find(
    (item) => item.textContent?.trim() === 'Compare Before with Local',
  );
const info: ContextInfo = {
  refs: [],
  inHead: true,
  pushed: false,
  hasMerges: false,
  isHead: false,
  operation: 'none',
};
const initialDetails = {
  details: [{ hash: older, root: change.root, parents: [parent] }],
  left: 'not-the-selected-repository',
  right: 'not-the-selected-commit',
  revs: { [change.root]: { left: parent, right: older } },
  changes: [change],
} as DetailsResult;

it('compares the selected file with its own parent even if the Log selection refreshes while the popup opens', async () => {
  let selection = [{ h: older, p: [parent], r: 1 }] as RowData[];
  let finish!: (value: ContextInfo) => void;
  const sendAction = vi.fn();
  const store = {
    details: initialDetails,
    selection: new Set([older]),
    fileHistoryAction: () => undefined,
    selectedRows: () => selection,
    contextInfo: () =>
      new Promise<ContextInfo>((resolve) => {
        finish = resolve;
      }),
    sendAction,
  } as unknown as LogStore;
  const popup = changesMenu(store, { x: 0, y: 0 }, [change]);
  selection = [{ h: later, p: [older], r: 0 }] as RowData[];
  store.details = { ...initialDetails, left: older, right: later, revs: undefined };
  store.selection = new Set([later]);
  finish(info);
  await popup;

  expect(menuItem()).toBeDefined();
  menuItem()!.click();
  expect(sendAction).toHaveBeenCalledExactlyOnceWith('change', {
    id: 'compareBeforeWithLocal',
    root: change.root,
    changes: [change],
    left: parent,
    right: older,
    hashes: [older],
  });
});

it('does not send a misleading one-path comparison for a renamed historical file', async () => {
  const rename: Change = { ...change, status: 'R', oldPath: 'old-name.txt' };
  const sendAction = vi.fn();
  const store = {
    details: { ...initialDetails, changes: [rename] },
    selection: new Set([older]),
    fileHistoryAction: () => undefined,
    selectedRows: () => [{ h: older, p: [parent] }],
    contextInfo: async () => info,
    sendAction,
  } as unknown as LogStore;
  await changesMenu(store, { x: 0, y: 0 }, [rename]);
  expect(menuItem()).toBeDefined();
  menuItem()!.click();
  expect(sendAction).not.toHaveBeenCalled();
});
