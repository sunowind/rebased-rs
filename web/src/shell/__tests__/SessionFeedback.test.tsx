import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { AppSettings, ConsoleLineEvent } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

const line = (text: string): ConsoleLineEvent => ({ kind: 'out', text, ts: 1, repoRoot: null });

async function mount(history: ConsoleLineEvent[] | Promise<ConsoleLineEvent[]> = []) {
  rpcTransport.persistedValue('app', 'shell.consoleVisible', true);
  let settings: AppSettings = {
    gitPath: null,
    themeMode: 'auto',
    consoleLineLimit: 3,
    externalEditor: 'auto',
    externalTerminal: 'auto',
    customEditorCommand: null,
    customTerminalCommand: null,
  };
  rpcTransport.replies({
    appUpdateSettings: (patch: Partial<AppSettings>) => {
      settings = { ...settings, ...patch };
      return settings;
    },
    appGetState: {
      repos: [],
      activeRepo: null,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings,
    },
    appGetConsoleHistory: history,
    appClearConsole: undefined,
  });
  await act(() => {
    render(<App />);
  });
}

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

const consoleView = () => within(document.querySelector<HTMLElement>('.git-console')!);
const visible = () =>
  [...document.querySelectorAll('.git-console .console-text')].map((element) => element.textContent);
const emit = (text: string) => rpcTransport.emitEvent('appConsoleEvent', { line: line(text) });

it('A58 clears existing output and keeps only the newest events within the configured cap', async () => {
  await mount([line('old 1'), line('old 2')]);
  await waitFor(() => expect(visible()).toEqual(['old 1', 'old 2']));
  fireEvent.click(consoleView().getByRole('button', { name: 'Clear' }));
  expect(rpcTransport.callsOf('appClearConsole')).toHaveLength(1);
  expect(visible()).toEqual([]);
  act(() => {
    for (const n of [1, 2, 3, 4, 5]) emit('new ' + n);
  });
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
    rpcTransport.emitEvent('appToastEvent', {
      toast: { id: 'notice-a', level: 'info', title: 'First notice', durationMs: 60_000 },
    });
    rpcTransport.emitEvent('appToastEvent', {
      toast: { id: 'notice-b', level: 'error', title: 'Second notice', durationMs: 60_000 },
    });
  });
  const first = screen.getByText('First notice').closest<HTMLElement>('.shell-toast')!;
  const second = screen.getByText('Second notice').closest<HTMLElement>('.shell-toast')!;
  fireEvent.click(within(first).getByRole('button', { name: 'Dismiss' }));
  expect(screen.queryByText('First notice')).toBeNull();
  expect(screen.getByText('Second notice').closest('.shell-toast')).toBe(second);
  fireEvent.click(within(second).getByRole('button', { name: 'Dismiss' }));
  expect(screen.queryByText('Second notice')).toBeNull();
});

const openSettings = () => act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openSettings' }));
const saveSettings = async () => {
  await act(async () => {
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  });
  await waitFor(() => expect(screen.queryByLabelText('Git executable path')).toBeNull());
};

it('A27: surfaces a missing Git executable on Open and allows clearing the override', async () => {
  await mount();
  const git = () => screen.getByLabelText('Git executable path') as HTMLInputElement;
  openSettings();
  fireEvent.input(git(), { target: { value: '  /fixture/no-git  ' } });
  await saveSettings();
  expect(rpcTransport.paramsOf('appUpdateSettings').gitPath).toBe('/fixture/no-git');
  rpcTransport.reply('appPickAndOpenRepo', () => {
    throw new Error('Cannot run git: No such file or directory');
  });
  fireEvent.click(
    within(document.querySelector<HTMLElement>('.shell-welcome')!).getByRole('button', { name: 'Open Repository…' }),
  );
  expect((await screen.findByText('Cannot run git: No such file or directory')).closest('.shell-toast')).not.toBeNull();
  openSettings();
  expect(git().value).toBe('/fixture/no-git');
  fireEvent.input(git(), { target: { value: '   ' } });
  await saveSettings();
  expect(rpcTransport.paramsOf('appUpdateSettings').gitPath).toBeNull();
  openSettings();
  expect(git().value).toBe('');
  expect(git().placeholder).toBe('Auto-detected');
});

it('A31: reducing the saved limit trims visible history immediately and caps later events', async () => {
  await mount([line('old'), line('middle'), line('new')]);
  await waitFor(() => expect(visible()).toEqual(['old', 'middle', 'new']));
  openSettings();
  fireEvent.input(screen.getByLabelText('Console line limit'), { target: { value: '2' } });
  await saveSettings();
  expect(visible()).toEqual(['middle', 'new']);
  act(() => emit('last'));
  expect(visible()).toEqual(['new', 'last']);
  openSettings();
  expect((screen.getByLabelText('Console line limit') as HTMLInputElement).value).toBe('2');
});

it('A31: a late startup history cannot undo a smaller limit saved while it loaded', async () => {
  const pending = deferred<ConsoleLineEvent[]>();
  await mount(pending.promise);
  await waitFor(() => expect(rpcTransport.callsOf('appGetConsoleHistory')).toHaveLength(1));
  openSettings();
  fireEvent.input(screen.getByLabelText('Console line limit'), { target: { value: '1' } });
  await saveSettings();
  await act(async () => pending.resolve([line('old'), line('latest')]));
  expect(visible()).toEqual(['latest']);
});

it('A31: a rejected settings write does not discard any console history', async () => {
  await mount([line('old'), line('middle'), line('new')]);
  await waitFor(() => expect(visible()).toEqual(['old', 'middle', 'new']));
  rpcTransport.reply('appUpdateSettings', () => {
    throw new Error('Save refused');
  });
  openSettings();
  fireEvent.input(screen.getByLabelText('Console line limit'), { target: { value: '1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect(await screen.findByText('Save refused')).toBeTruthy();
  expect(screen.getByLabelText('Console line limit')).toBeTruthy();
  expect(visible()).toEqual(['old', 'middle', 'new']);
  act(() => emit('last'));
  expect(visible()).toEqual(['middle', 'new', 'last']);
});
