import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { ConsoleLineEvent } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

const line = (text: string): ConsoleLineEvent => ({ kind: 'out', text, ts: 1, repoRoot: null });

async function mount(history: ConsoleLineEvent[] | Promise<ConsoleLineEvent[]> = []) {
  rpcTransport.persistedValue('app', 'shell.consoleVisible', true);
  rpcTransport.replies({
    appGetState: {
      repos: [], activeRepo: null, recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false }, settings: { consoleLineLimit: 3 },
    },
    appGetConsoleHistory: history,
    appClearConsole: undefined,
  });
  await act(() => { render(<App />); });
}

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

const consoleView = () => within(document.querySelector<HTMLElement>('.git-console')!);
const visible = () => [...document.querySelectorAll('.git-console .console-text')].map(element => element.textContent);
const emit = (text: string) => rpcTransport.emitEvent('appConsoleEvent', { line: line(text) });

it('A58 clears existing output and keeps only the newest events within the configured cap', async () => {
  await mount([line('old 1'), line('old 2')]);
  await waitFor(() => expect(visible()).toEqual(['old 1', 'old 2']));
  fireEvent.click(consoleView().getByRole('button', { name: 'Clear' }));
  expect(rpcTransport.callsOf('appClearConsole')).toHaveLength(1);
  expect(visible()).toEqual([]);
  act(() => { for (const n of [1, 2, 3, 4, 5]) emit('new ' + n); });
  expect(visible()).toEqual(['new 3', 'new 4', 'new 5']);
});

it('does not resurrect output cleared while the opening snapshot is still pending', async () => {
  const pending = deferred<ConsoleLineEvent[]>();
  await mount(pending.promise);
  await waitFor(() => expect(rpcTransport.callsOf('appGetConsoleHistory')).toHaveLength(1));
  fireEvent.click(consoleView().getByRole('button', { name: 'Clear' }));
  act(() => emit('post-clear'));
  expect(visible()).toEqual(['post-clear']);
  await act(async () => pending.resolve([line('stale initial snapshot')]));
  await waitFor(() => expect(visible()).toEqual(['post-clear']));
});

it('A73 dismisses only the chosen toast with a separate mounted sibling', async () => {
  await mount();
  act(() => {
    rpcTransport.emitEvent('appToastEvent', { toast: { id: 'notice-a', level: 'info', title: 'First notice', durationMs: 60_000 } });
    rpcTransport.emitEvent('appToastEvent', { toast: { id: 'notice-b', level: 'error', title: 'Second notice', durationMs: 60_000 } });
  });
  const first = screen.getByText('First notice').closest<HTMLElement>('.toast')!;
  const second = screen.getByText('Second notice').closest<HTMLElement>('.toast')!;
  fireEvent.click(within(first).getByRole('button', { name: 'Dismiss' }));
  expect(screen.queryByText('First notice')).toBeNull();
  expect(screen.getByText('Second notice').closest('.toast')).toBe(second);
  fireEvent.click(within(second).getByRole('button', { name: 'Dismiss' }));
  expect(screen.queryByText('Second notice')).toBeNull();
});
