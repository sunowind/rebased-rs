import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ContextInfo, RowData } from '../../types/bindings';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { commitMenu } from '../menus';
import type { LogStore } from '../store';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();
afterEach(closePopup);

describe('Log historical push menu', () => {
  it('sends the row and repository captured before an asynchronous refresh', async () => {
    const old = 'a'.repeat(40);
    const refreshed = 'b'.repeat(40);
    let selection = [{ h: old, r: 1 }] as RowData[];
    let finishContext!: (info: ContextInfo) => void;
    const sendAction = vi.fn();
    const repos = [
      { root: '/other', head: { branch: 'other', detached: false } },
      { root: '/requested', head: { branch: 'feature', detached: false } },
    ];
    const store = {
      init: { mode: 'log', repos },
      root: '/other',
      repos,
      head: repos[0].head,
      selectedRows: () => selection,
      contextInfo: () =>
        new Promise<ContextInfo>((resolve) => {
          finishContext = resolve;
        }),
      sendAction,
    } as unknown as LogStore;

    const opened = commitMenu(store, { x: 0, y: 0 });
    selection = [{ h: refreshed, r: 0 }] as RowData[];
    repos[1].head.branch = 'different';
    finishContext({ refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' });
    await opened;

    const item = [...document.querySelectorAll<HTMLElement>('[role=menuitem]')].find((node) =>
      node.textContent?.includes('Push All up to Here…'),
    );
    expect(item).toBeDefined();
    item!.click();
    expect(sendAction).toHaveBeenCalledExactlyOnceWith('commit', {
      id: 'pushUpTo',
      root: '/requested',
      branch: 'feature',
      hashes: [old],
    });
  });
});

describe('File History Get menu', () => {
  it('uses the original revision when history selection changes while the menu opens', async () => {
    const original = 'a'.repeat(40);
    const refreshed = 'b'.repeat(40);
    const later = 'c'.repeat(40);
    let selection = [{ h: original, r: 0 }] as RowData[];
    let finishContext!: (info: ContextInfo) => void;
    const sendAction = vi.fn();
    const contextInfo = vi.fn(
      () =>
        new Promise<ContextInfo>((resolve) => {
          finishContext = resolve;
        }),
    );
    const repos = [{ root: '/history', head: { branch: 'main', detached: false } }];
    const store = {
      init: { mode: 'history', repos },
      root: '/history',
      repos,
      head: repos[0].head,
      selectedRows: () => selection,
      contextInfo,
      sendAction,
    } as unknown as LogStore;

    const opened = commitMenu(store, { x: 0, y: 0 });
    expect(contextInfo).toHaveBeenCalledExactlyOnceWith([original]);
    selection = [{ h: refreshed, r: 0 }] as RowData[];
    finishContext({ refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' });
    await opened;

    const item = [...document.querySelectorAll<HTMLElement>('[role=menuitem]')].find(
      (node) => node.textContent?.trim() === 'Get',
    );
    expect(item).toBeDefined();
    selection = [{ h: later, r: 0 }] as RowData[];
    item!.click();
    expect(sendAction).toHaveBeenCalledExactlyOnceWith('commit', {
      id: 'historyGet',
      hashes: [original],
    });
  });
});

describe('Log Interactive Rebase from Here', () => {
  it('sends the explicitly selected repository, commit and branch snapshot after menu refresh', async () => {
    const selected = 'a'.repeat(40);
    const tip = 'b'.repeat(40);
    const other = 'c'.repeat(40);
    let selection = [{ h: selected, r: 1 }] as RowData[];
    let ready!: (info: ContextInfo) => void;
    const sendAction = vi.fn();
    const repos = [
      { root: '/active', head: { branch: 'main', hash: other, detached: false } },
      { root: '/selected', head: { branch: 'main', hash: tip, detached: false } },
    ];
    const store = {
      init: { mode: 'log', repos },
      root: '/active',
      repos,
      head: repos[0].head,
      selectedRows: () => selection,
      contextInfo: () =>
        new Promise<ContextInfo>((resolve) => {
          ready = resolve;
        }),
      sendAction,
    } as unknown as LogStore;
    const menu = commitMenu(store, { x: 0, y: 0 });
    selection = [{ h: other, r: 0 }] as RowData[];
    repos[1].head.hash = other;
    ready({ refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' });
    await menu;
    const item = [...document.querySelectorAll<HTMLElement>('[role=menuitem]')].find(
      (node) => node.textContent?.trim() === 'Interactively Rebase from Here…',
    );
    expect(item).toBeDefined();
    item!.click();
    expect(sendAction).toHaveBeenCalledExactlyOnceWith('commit', {
      id: 'interactiveRebase',
      root: '/selected',
      hashes: [selected],
      expectedBranch: 'main',
      expectedHead: tip,
    });
  });
});
