import { readFileSync } from 'node:fs';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { getLanguage, setLocale, t } from '../../lib/l10n';
import { persisted } from '../../lib/rpc';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { AppSettings } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

const bundle = JSON.parse(readFileSync('l10n/bundle.l10n.zh-cn.json', 'utf8'));
const theme = (dark: boolean) => ({ dark, themeClass: dark ? 'ij-dark' : 'ij-light' });
const welcome = () => within(document.querySelector<HTMLElement>('.shell-welcome')!);
const options = async (query: string) => {
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const dialog = within(screen.getByRole('dialog', { name: t('Command Palette') }));
  fireEvent.input(dialog.getByRole('combobox'), { target: { value: query } });
  return dialog;
};

async function select(title: string) {
  const palette = await options(title);
  const item = palette
    .getAllByRole('option')
    .find((row) => row.querySelector('.palette-title')?.textContent === t(title));
  expect(item).toBeTruthy();
  await act(async () => {
    fireEvent.click(item!);
  });
  expect(screen.queryByRole('dialog')).toBeNull();
}

function host(initial: AppSettings['themeMode'] = 'light', autoDark = false) {
  let settings = { themeMode: initial, consoleLineLimit: 987 };
  const dark = () => settings.themeMode === 'dark' || (settings.themeMode === 'auto' && autoDark);
  rpcTransport.replies({
    appGetState: () => ({
      repos: [],
      activeRepo: null,
      recentRepos: [],
      settings: { ...settings },
      theme: theme(dark()),
    }),
    appGetConsoleHistory: [],
    appUpdateSettings: (patch: Partial<AppSettings>) => {
      settings = { ...settings, ...patch };
      rpcTransport.emitEvent('appThemeEvent', { theme: theme(dark()) });
      return { ...settings };
    },
  });
  return () => settings;
}

async function mount() {
  let mounted!: ReturnType<typeof render>;
  await act(async () => {
    mounted = render(<App />);
  });
  expect(document.querySelector('.shell-welcome')).not.toBeNull();
  return mounted;
}

afterEach(async () => {
  cleanup();
  rpcTransport.reset();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  await setLocale('en');
});

const assertTheme = (on: boolean) => {
  for (const node of [document.documentElement, document.body]) {
    expect(node.classList.contains(on ? 'ij-dark' : 'ij-light')).toBe(true);
    expect(node.classList.contains(on ? 'ij-light' : 'ij-dark')).toBe(false);
  }
  expect(document.documentElement.style.colorScheme).toBe(on ? 'dark' : 'light');
  expect(document.querySelector<HTMLMetaElement>('meta[data-rebased-active]')?.content).toBe(
    on ? '#232528' : '#f3f4f6',
  );
};

it.each([
  { id: 'A28', radio: 'Auto (follow system)', mode: 'auto', dark: true, initial: 'light' },
  { id: 'A29', radio: 'Light', mode: 'light', dark: false, initial: 'dark' },
  { id: 'A30', radio: 'Dark', mode: 'dark', dark: true, initial: 'light' },
] as const)(
  '$id: Settings → $radio survives a shell remount and reopens checked',
  async ({ radio, mode, dark, initial }) => {
    const persisted = host(initial, true);
    const first = await mount();
    const open = () => fireEvent.click(screen.getByRole('button', { name: 'Settings…' }));
    const option = () => screen.getByRole('radio', { name: radio }) as HTMLInputElement;
    assertTheme(!dark);
    open();
    expect(option().checked).toBe(false);
    fireEvent.click(option());
    expect(option().checked).toBe(true);
    assertTheme(!dark);
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(persisted()).toMatchObject({ themeMode: mode, consoleLineLimit: 987 });
    assertTheme(dark);
    if (mode === 'auto') {
      // Host event only: no macOS appearance change is simulated at the OS level.
      act(() => rpcTransport.emitEvent('appThemeEvent', { theme: theme(false) }));
      assertTheme(false);
      expect(persisted().themeMode).toBe('auto');
    }
    first.unmount();
    await mount();
    assertTheme(dark);
    open();
    expect(option().checked).toBe(true);
    expect(rpcTransport.callsOf('appGetState')).toHaveLength(2);
    expect(rpcTransport.callsOf('appUpdateSettings')).toHaveLength(1);
  },
);

it.each([
  { id: 'A51', title: 'Theme: Auto', mode: 'auto', dark: true, initial: 'light' },
  { id: 'A52', title: 'Theme: Light', mode: 'light', dark: false, initial: 'dark' },
  { id: 'A53', title: 'Theme: Dark', mode: 'dark', dark: true, initial: 'light' },
] as const)(
  '$id: $title applies one settings write, updates the mounted chrome, and reloads host state',
  async ({ title, mode, dark, initial }) => {
    rpcTransport.persistedValue('app', 'shell.locale', 'en');
    const persisted = host(initial, true);
    const first = await mount();
    assertTheme(!dark);
    await select(title);
    assertTheme(dark);
    expect(rpcTransport.callsOf('appUpdateSettings').map((call) => call.params)).toEqual([{ themeMode: mode }]);
    expect(persisted()).toEqual({ themeMode: mode, consoleLineLimit: 987 });
    first.unmount();
    // Erase the first render's styles so the next App must re-read the fake host.
    document.documentElement.classList.remove('ij-light', 'ij-dark');
    document.body.classList.remove('ij-light', 'ij-dark');
    await mount();
    assertTheme(dark);
    expect(rpcTransport.callsOf('appGetState')).toHaveLength(2);
    expect(rpcTransport.callsOf('appUpdateSettings')).toHaveLength(1);
  },
);

it('A54–A56: palette language is latest-wins, updates existing chrome, and reloads the preference', async () => {
  const delivered = deferred<Response>();
  const fetchBundle = vi.fn((_url: URL) => delivered.promise);
  vi.stubGlobal('fetch', fetchBundle);
  const browserLanguage = vi.spyOn(navigator, 'language', 'get').mockReturnValue('zh-CN');
  vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['zh-CN']);
  rpcTransport.persistedValue('app', 'shell.locale', 'en');
  host();
  let mounted = await mount();
  const assertWelcome = (lang: 'en' | 'zh-cn') => {
    expect(getLanguage()).toBe(lang);
    const label = lang === 'en' ? 'No recent repositories' : bundle['No recent repositories'];
    expect(welcome().getByText(label)).toBeTruthy();
    expect(t('No recent repositories')).toBe(label);
  };
  assertWelcome('en');
  await select('Language: Chinese');
  expect(fetchBundle).toHaveBeenCalledTimes(1);
  expect(String(fetchBundle.mock.calls[0])).toContain('bundle.l10n.zh-cn.json');
  // A slow translation must not publish after the user chooses English.
  await select('Language: English');
  await act(async () => {
    delivered.resolve({ ok: true, json: async () => bundle } as Response);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  assertWelcome('en');

  const remount = async () => {
    mounted.unmount();
    mounted = await mount();
  };
  await select('Language: Chinese');
  await waitFor(() => assertWelcome('zh-cn'));
  await setLocale('en');
  await remount();
  await waitFor(() => assertWelcome('zh-cn'));
  expect(persisted('shell.locale', 'system')).toBe('zh-cn');

  await select('Language: English');
  await waitFor(() => assertWelcome('en'));
  await setLocale('zh-cn');
  await remount();
  await waitFor(() => assertWelcome('en'));
  expect(persisted('shell.locale', 'system')).toBe('en');

  await select('Language: System');
  await waitFor(() => assertWelcome('zh-cn'));
  expect(persisted('shell.locale', 'en')).toBe('system');
  browserLanguage.mockReturnValue('en-US');
  vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US']);
  await remount();
  await waitFor(() => assertWelcome('en'));
  expect(rpcTransport.callsOf('appUpdateSettings')).toHaveLength(0);
});
