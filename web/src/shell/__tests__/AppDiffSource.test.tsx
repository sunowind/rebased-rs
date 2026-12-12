import { act, cleanup, fireEvent, render, waitFor, within } from '@testing-library/preact';
import { EditorView } from '@codemirror/view';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import type { LogTabViewProps } from '../../log/LogTabView';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
// Supply the historical selection only. App owns the diff and source tabs.
vi.mock('../../log/LogTabView', () => ({
  LogTabView: ({ tabId, onOpenDiff }: LogTabViewProps) => (
    <button onClick={() => onOpenDiff!({ root: tabId, path, oldPath: 'old.txt', status: 'R' }, 'parent', 'snapshot')}>Historical diff</button>
  ),
}));

installDomShims();
const path = 'docs/当前 file.txt';
const roots = ['/fixture/A/project', '/fixture/B/project'];
const repos = roots.map(root => ({
  root, name: 'project', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: false,
}));
const active = () => document.querySelector<HTMLElement>('.tab-view.active')!;
const tabTitles = () => [...document.querySelectorAll('.tabs .tab-title')].map(el => el.textContent);
const source = () => EditorView.findFromDOM(active().querySelector<HTMLElement>('.cm-editor')!)!;
const target = (root: string) => ({ root, path });

afterEach(() => { closePopup(); cleanup(); rpcTransport.reset(); localStorage.clear(); });

async function start() {
  rpcTransport.replies({
    appGetState: { repos, activeRepo: repos[0], recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [],
    appSetActiveRepo: undefined,
    appRevealInFinder: undefined,
    logOpenTab: (p: Record<string, unknown>) => ({ tabId: (p.repoRoots as string[])[0], title: 'Log', head: { detached: true }, refs: [] }),
    diffGetDiff: {
      path, oldTotal: 1, newTotal: 1, binary: false,
      hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: [{ t: '-', s: 'parent text' }, { t: '+', s: 'snapshot text' }] }],
    },
    repoReadFile: (p: Record<string, unknown>) => ({
      root: p.root, path: p.path, content: 'worktree ' + p.root, kind: 'text', size: 27, mtimeMs: 123, readonly: false,
    }),
  });
  await act(() => { render(<App />); });
}

async function openDiff(root: string) {
  fireEvent.click(document.querySelector('.repo-tab[data-tip="' + root + '"]')!);
  await waitFor(() => expect(active()?.textContent).toContain('Historical diff'));
  fireEvent.click(within(active()).getByRole('button', { name: 'Historical diff' }));
  await waitFor(() => expect(active().querySelector('.diff-body')?.textContent).toContain('snapshot text'));
  expect(rpcTransport.paramsOf('diffGetDiff')).toMatchObject({ repoRoot: root, path, before: 'parent', after: 'snapshot' });
  const body = active().querySelector<HTMLElement>('.diff-body')!;
  body.focus();
  return body;
}

it('opens each distinct worktree tab via toolbar or focused F4, and reveals only the current path', async () => {
  await start();
  for (const root of roots) {
    const body = await openDiff(root);
    fireEvent.click(within(active()).getByRole('button', { name: 'Reveal in Finder' }));
    expect(rpcTransport.paramsOf('appRevealInFinder')).toEqual(target(root));
    if (root === roots[0]) {
      fireEvent.click(within(active()).getByRole('button', { name: 'Edit Source' }));
    } else {
      body.blur();
      fireEvent.keyDown(body, { key: 'F4' });
      body.focus();
      for (const flags of [{ repeat: true }, { altKey: true }, { ctrlKey: true }, { shiftKey: true }, { metaKey: true }, { isComposing: true }, { keyCode: 229 }]) {
        fireEvent.keyDown(body, { key: 'F4', ...flags });
      }
      fireEvent.click(within(active()).getByRole('button', { name: 'Viewer' }));
      fireEvent.keyDown(body, { key: 'F4' });
      act(() => closePopup());
      body.focus();
      expect(tabTitles()).toEqual(['Log', '当前 file.txt']);
      expect(fireEvent.keyDown(body, { key: 'F4' })).toBe(false);
    }
    await waitFor(() => expect(active().querySelector('.cm-editor')).not.toBeNull());
    expect(source().state.doc.toString()).toBe('worktree ' + root);
    expect(tabTitles()).toEqual(['Log', '当前 file.txt', '当前 file.txt']);
    expect(rpcTransport.paramsOf('repoReadFile')).toEqual(target(root));
  }
  expect(rpcTransport.callsOf('appRevealInFinder').map(c => c.params)).toEqual(roots.map(target));
  expect(rpcTransport.callsOf('repoReadFile').map(c => c.params)).toEqual(roots.map(target));
  expect(rpcTransport.callsOf('appOpenInEditor')).toHaveLength(0);
  expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
});

it('shows a missing working copy instead of opening the same path from another repository', async () => {
  await start();
  await openDiff(roots[0]);
  fireEvent.click(within(active()).getByRole('button', { name: 'Edit Source' }));
  await waitFor(() => expect(active().querySelector('.cm-editor')).not.toBeNull());
  rpcTransport.reply('repoReadFile', () => { throw new Error('missing in B'); });
  await openDiff(roots[1]);
  fireEvent.click(within(active()).getByRole('button', { name: 'Edit Source' }));
  await waitFor(() => expect(active().textContent).toContain('missing in B'));
  expect(active().querySelector('.cm-editor')).toBeNull();
  expect(rpcTransport.callsOf('repoReadFile').map(c => c.params)).toEqual(roots.map(target));
  expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
  expect(rpcTransport.callsOf('appOpenInEditor')).toHaveLength(0);
});
