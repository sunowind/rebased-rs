import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { useState } from 'preact/hooks';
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
// Track mounted component state per tab to verify drag reordering never remounts or loses Log state.
vi.mock('../../log/LogTabView', () => ({
  LogTabView: ({ tabId, initial, onNewTab }: LogTabViewProps) => {
    const [note, setNote] = useState(`${tabId}-state`);
    return (
      <div data-log-instance={tabId} data-mode={initial.mode}>
        <input aria-label={`note-${tabId}`} value={note} onInput={(e) => setNote(e.currentTarget.value)} />
        <button type="button" onClick={() => onNewTab?.(initial.filters)}>
          new-log-{tabId}
        </button>
      </div>
    );
  },
}));

installDomShims();

const roots = ['/fixture/alpha', '/fixture/beta'];
const repos = roots.map((root, i) => ({
  root,
  name: i === 0 ? 'alpha' : 'beta',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: false,
}));

const tabStrip = () => within(document.querySelector<HTMLElement>('.tab-strip .tabs')!);
const tabTitles = () => [...document.querySelectorAll('.tab-strip .tabs .tab-title')].map((el) => el.textContent);
const tabByTitle = (title: string) =>
  tabStrip()
    .getAllByRole('tab')
    .find((el) => el.querySelector('.tab-title')?.textContent === title)!;

function mockRect(el: HTMLElement, left: number, width: number) {
  Object.defineProperty(el, 'getBoundingClientRect', {
    configurable: true,
    value: () => ({ left, top: 0, width, height: 24, right: left + width, bottom: 24, x: left, y: 0, toJSON() {} }),
  });
}

function dragEvent(type: string, target: HTMLElement, clientX?: number) {
  // jsdom lacks DragEvent, so @testing-library/dom's fireEvent drops MouseEvent coordinates.
  const ev = new MouseEvent(type, { bubbles: true, cancelable: true, clientX: clientX ?? 0 });
  act(() => {
    target.dispatchEvent(ev);
  });
  return ev;
}

function dragTab(source: HTMLElement, target: HTMLElement, clientX: number) {
  dragEvent('dragstart', source);
  dragEvent('dragover', target, clientX);
  dragEvent('drop', target, clientX);
  dragEvent('dragend', source);
}

afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

async function mountWithThreeLogTabs() {
  let seq = 0;
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: repos[0],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: undefined,
    logOpenTab: (p: Record<string, unknown>) => {
      seq += 1;
      const mode = p.mode === 'compare' ? 'compare' : 'log';
      const title = mode === 'compare' ? 'main vs origin/main' : seq === 1 ? 'Log' : `Log ${seq}`;
      return {
        tabId: `tab-${seq}`,
        mode,
        root: (p.repoRoots as string[])[0],
        title,
        head: { detached: false, branch: 'main', hash: 'a'.repeat(40), operation: 'none' },
        refs: [
          {
            name: 'main',
            fullName: 'refs/heads/main',
            type: 'local',
            hash: 'a'.repeat(40),
            upstream: 'origin/main',
            root: (p.repoRoots as string[])[0],
          },
          {
            name: 'origin/main',
            fullName: 'refs/remotes/origin/main',
            type: 'remote',
            remote: 'origin',
            hash: 'b'.repeat(40),
            root: (p.repoRoots as string[])[0],
          },
        ],
        filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
        options: { sort: 'date', firstParent: false },
        settings: {},
        repos: [],
        multi: false,
      };
    },
    logCloseTab: undefined,
  });
  await act(async () => {
    render(<App />);
  });
  await waitFor(() => expect(tabTitles()).toEqual(['Log']));
  // Open an extra Log tab and a Compare tab via the public shell UI entry points.
  fireEvent.click(document.querySelector<HTMLButtonElement>('[data-log-instance="tab-1"] button')!);
  await waitFor(() => expect(tabTitles()).toEqual(['Log', 'Log 2']));
  fireEvent.click(
    document.querySelector<HTMLButtonElement>('.tab-strip .action-button[aria-label="Open New Git Log Tab"]')!,
  );
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Compare Branches' }));
  await waitFor(() => expect(tabTitles()).toEqual(['Log', 'Log 2', 'main vs origin/main']));
}

it('reorders Log and comparison tabs horizontally while preserving active tab and mounted state', async () => {
  await mountWithThreeLogTabs();

  const viewBefore = document.querySelector<HTMLElement>('[data-log-instance="tab-2"]')!;
  const input = viewBefore.querySelector('input') as HTMLInputElement;
  fireEvent.input(input, { target: { value: 'custom-filter-state' } });

  const logTab = tabByTitle('Log');
  const log2Tab = tabByTitle('Log 2');
  const compareTab = tabByTitle('main vs origin/main');
  expect(compareTab.getAttribute('aria-selected')).toBe('true');

  mockRect(logTab, 0, 100);
  mockRect(log2Tab, 100, 100);
  mockRect(compareTab, 200, 140);

  // Drag comparison tab to the left half of "Log" -> moves before "Log".
  dragTab(compareTab, logTab, 20);
  expect(tabTitles()).toEqual(['main vs origin/main', 'Log', 'Log 2']);
  expect(tabByTitle('main vs origin/main').getAttribute('aria-selected')).toBe('true');

  // Drag "Log" to the right half of "Log 2" -> moves after "Log 2".
  mockRect(tabByTitle('Log'), 140, 100);
  mockRect(tabByTitle('Log 2'), 240, 100);
  dragTab(tabByTitle('Log'), tabByTitle('Log 2'), 320);
  expect(tabTitles()).toEqual(['main vs origin/main', 'Log 2', 'Log']);

  // The mounted Log view DOM node and its local state remain intact.
  const viewAfter = document.querySelector<HTMLElement>('[data-log-instance="tab-2"]')!;
  expect(viewAfter).toBe(viewBefore);
  expect((viewAfter.querySelector('input') as HTMLInputElement).value).toBe('custom-filter-state');

  // Dropping on itself or dragging starting on the close button does not reorder or close tabs.
  const closeBtn = tabByTitle('Log 2').querySelector<HTMLButtonElement>('.tab-close')!;
  fireEvent.mouseDown(closeBtn);
  const startEv = new Event('dragstart', { bubbles: true, cancelable: true });
  tabByTitle('Log 2').dispatchEvent(startEv);
  expect(startEv.defaultPrevented).toBe(true);
  fireEvent.drop(tabByTitle('Log'), { clientX: 20 });
  expect(tabTitles()).toEqual(['main vs origin/main', 'Log 2', 'Log']);

  // An external drop without an active in-strip tab drag is ignored.
  dragEvent('dragover', tabByTitle('Log'), 10);
  dragEvent('drop', tabByTitle('Log'), 10);
  expect(tabTitles()).toEqual(['main vs origin/main', 'Log 2', 'Log']);
});
