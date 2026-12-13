import { act, cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../App';

// Keep the real storage adapter across remounts, with a fresh transport each time.
vi.mock('../../lib/rpc', async () => {
  const { persist, persisted } = await vi.importActual<typeof import('../../lib/rpc')>('../../lib/rpc');
  return { ...(await import('../../test/rpcMock')).rpcModule(), persist, persisted };
});
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const pane = (name: string) => document.querySelector<HTMLElement>('.shell-' + name)!;
async function mount() {
  cleanup();
  rpcTransport.reset();
  const repo = {
    name: 'layout',
    root: '/fixture/layout',
    activeBranch: 'main',
    ahead: 0,
    behind: 0,
    hasTrackedChanges: false,
  };
  rpcTransport.replies({
    appGetState: {
      repos: [repo],
      activeRepo: repo,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
  });
  await act(async () => {
    render(<App />);
  });
}

function drag(splitter: string, start: MouseEventInit, end: MouseEventInit) {
  const before = [document.body.style.cursor, document.body.style.userSelect];
  fireEvent.mouseDown(pane(splitter), start);
  fireEvent.mouseMove(document, end);
  fireEvent.mouseUp(document, end);
  expect([document.body.style.cursor, document.body.style.userSelect]).toEqual(before);
  // Pointer movement after mouseup must not continue resizing the pane.
  fireEvent.mouseMove(document, { clientX: 333, clientY: 333 });
}

it('A60 console height follows the pointer delta, clamps at both ends and survives a shell remount', async () => {
  await mount();
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:toggleConsole' }));
  const height = () => pane('console').style.height;
  expect(height()).toBe('220px');
  for (const [from, to, expected] of [
    [500, 435, 285],
    [435, -100, 682],
    [38, 850, 120],
  ]) {
    drag('console-resizer', { clientY: from }, { clientY: to });
    expect(height()).toBe(expected + 'px');
    expect(localStorage.getItem('rebased:app:shell.consoleHeight')).toBe(String(expected));
    await mount();
    expect(height()).toBe(expected + 'px');
    expect(pane('sidebar').style.width).toBe('280px');
  }
});

it('A61 sidebar width obeys the viewport and absolute bounds across remounts', async () => {
  await mount();
  const width = () => pane('sidebar').style.width;
  expect(width()).toBe('280px');
  for (const [viewport, to, expected] of [
    [1000, 337, 337],
    [1000, 990, 400],
    [1600, 980, 480],
    [1600, 10, 180],
  ]) {
    vi.stubGlobal('innerWidth', viewport);
    drag('side-resizer', { clientX: 280 }, { clientX: to });
    expect(width()).toBe(expected + 'px');
    expect(localStorage.getItem('rebased:app:shell.sidebarWidth')).toBe(String(expected));
    await mount();
    expect(width()).toBe(expected + 'px');
    expect(pane('console')).toBeNull();
  }
});
