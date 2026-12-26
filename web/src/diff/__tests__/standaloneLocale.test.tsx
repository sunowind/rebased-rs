import { act, cleanup, screen, waitFor } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { setLocale } from '../../lib/l10n';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ destroy: vi.fn(async () => undefined), onCloseRequested: async () => () => undefined }),
}));

installDomShims();

afterEach(async () => {
  cleanup();
  rpcTransport.reset();
  await setLocale('en');
});

it('loads persisted shell.locale and re-renders standalone diff window when the bundle arrives', async () => {
  const initialHref = location.href;
  const host = document.createElement('div');
  host.id = 'app';
  document.body.append(host);
  const originalFetch = globalThis.fetch;
  globalThis.fetch = vi.fn(
    async () =>
      new Response(JSON.stringify({ 'Loading…': '加载中…' }), {
        status: 200,
      }),
  );
  try {
    history.replaceState(
      null,
      '',
      '/diff.html?' + new URLSearchParams({ mode: 'blame', repoRoot: '/repo', path: 'a.txt' }),
    );
    rpcTransport.persistedValue('app', 'shell.locale', 'zh-cn');
    rpcTransport.reply('blameBlameFile', new Promise(() => undefined));
    rpcTransport.reply('blameFileContent', new Promise(() => undefined));
    await act(async () => {
      await import('../main');
    });
    await waitFor(() => {
      expect(screen.getByText('加载中…')).toBeTruthy();
      expect(document.documentElement.lang).toBe('zh-CN');
    });
  } finally {
    globalThis.fetch = originalFetch;
    history.replaceState(null, '', initialHref);
    host.remove();
  }
});
