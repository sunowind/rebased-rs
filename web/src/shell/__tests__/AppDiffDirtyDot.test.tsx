import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import type { LogTabViewProps } from '../../log/LogTabView';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { BlameLine } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
vi.mock('../../log/LogTabView', () => ({
  LogTabView: ({ tabId, onOpenDiff, onOpenBlame }: LogTabViewProps) => (
    <>
      <button onClick={() => onOpenDiff!({ root: tabId, path: 'file.txt', status: 'M' }, 'HEAD', '')}>Open Diff</button>
      <button onClick={() => onOpenBlame!(tabId, 'file.txt', 'HEAD')}>Open Blame</button>
    </>
  ),
}));
vi.mock('../../diff/DiffViewer', () => ({
  DiffViewer: ({ onDirtyChange }: { onDirtyChange?: (dirty: boolean) => void }) => (
    <>
      <button onClick={() => onDirtyChange?.(true)}>Mark Dirty</button>
      <button onClick={() => onDirtyChange?.(false)}>Mark Clean</button>
    </>
  ),
}));

installDomShims();

const repo = {
  root: '/repo',
  name: 'repo',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: false,
};

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

async function start() {
  rpcTransport.replies({
    appGetState: {
      repos: [repo],
      activeRepo: repo,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    logOpenTab: (p: Record<string, unknown>) => ({
      tabId: (p.repoRoots as string[])[0],
      title: 'Log',
      head: { detached: true },
      refs: [],
    }),
  });
  await act(() => {
    render(<App />);
  });
}

it('shows and clears the dirty indicator dot on editable DiffShellTabs', async () => {
  await start();
  fireEvent.click(await screen.findByRole('button', { name: 'Open Diff' }));
  const diffTab = () =>
    within(document.querySelector<HTMLElement>('.tab-strip .tabs')!).getByRole('tab', { name: /file\.txt/ });
  expect(diffTab().querySelector('.tab-dirty-dot')).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Mark Dirty' }));
  await waitFor(() => expect(diffTab().querySelector('.tab-dirty-dot')).not.toBeNull());

  fireEvent.click(screen.getByRole('button', { name: 'Mark Clean' }));
  await waitFor(() => expect(diffTab().querySelector('.tab-dirty-dot')).toBeNull());
});

it('fetches blame data concurrently and ignores stale responses for a closed tab', async () => {
  await start();
  const blameRes = deferred<BlameLine[]>();
  const contentRes = deferred<string>();
  rpcTransport.reply('blameBlameFile', () => blameRes.promise);
  rpcTransport.reply('blameFileContent', () => contentRes.promise);

  fireEvent.click(await screen.findByRole('button', { name: 'Open Blame' }));
  await waitFor(() => {
    expect(rpcTransport.callsOf('blameBlameFile')).toHaveLength(1);
    expect(rpcTransport.callsOf('blameFileContent')).toHaveLength(1);
  });

  const blameTab = within(document.querySelector<HTMLElement>('.tab-strip .tabs')!).getByRole('tab', {
    name: /file\.txt/,
  });
  fireEvent.click(within(blameTab).getByRole('button'));
  expect(
    within(document.querySelector<HTMLElement>('.tab-strip .tabs')!).queryByRole('tab', { name: /file\.txt/ }),
  ).toBeNull();

  await act(async () => {
    blameRes.resolve([]);
    contentRes.resolve('line 1');
  });
  expect(
    within(document.querySelector<HTMLElement>('.tab-strip .tabs')!).queryByRole('tab', { name: /file\.txt/ }),
  ).toBeNull();
});
