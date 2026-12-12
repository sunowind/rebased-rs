import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { EditorView } from '@codemirror/view';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { RepoReadFileResult, RepoSummary, RepoWriteFileResult } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

const root = '/fixture/reload';
const path = 'draft.txt';
const repo: RepoSummary = {
  root, name: 'reload', activeBranch: 'main', headShort: null,
  ahead: 0, behind: 0, hasTrackedChanges: false,
};
const draft = 'typed but not on disk\n';
const reload = () => act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:reload' }));
const confirm = () => within(screen.getByText('Discard & Reload').closest('.shell-confirm')! as HTMLElement);

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

async function editFile(file: string, content: string) {
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const palette = screen.getByRole('dialog', { name: 'Command Palette' });
  fireEvent.input(within(palette).getByRole('combobox'), { target: { value: 'Quick Open File' } });
  fireEvent.click(await within(palette).findByRole('option', { name: /Quick Open File/ }));
  fireEvent.click(await screen.findByRole('option', { name: new RegExp(file.replace('.', '\\.')) }));
  const active = document.querySelector('.tab-view.active')! as HTMLElement;
  fireEvent.click(await within(active).findByRole('button', { name: 'Edit' }));
  const editor = EditorView.findFromDOM(active.querySelector('.cm-editor')!)!;
  act(() => editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: content } }));
  return editor;
}

it('keeps the edited document on menu Reload cancel or an unsuccessful save, without stacking prompts', async () => {
  const pending = deferred<RepoWriteFileResult>();
  rpcTransport.replies({
    appGetState: { repos: [repo], activeRepo: repo, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [],
    repoListFiles: { root, files: [path] },
    repoReadFile: { root, path, kind: 'text', content: 'original\n', size: 9, mtimeMs: 111, mime: 'text/plain', readonly: false } satisfies RepoReadFileResult,
    repoWriteFile: pending.promise,
  });

  await act(() => { render(<App />); });
  const editor = await editFile(path, draft);

  reload();
  fireEvent.click(confirm().getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByText('Discard & Reload')).toBeNull();
  expect(editor.state.doc.toString()).toBe(draft);
  expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);

  reload();
  fireEvent.click(confirm().getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(1));
  expect(rpcTransport.paramsOf('repoWriteFile')).toMatchObject({ root, path, content: draft });
  reload();
  expect(screen.getAllByText('Discard & Reload')).toHaveLength(1);
  await act(async () => { pending.reject(new Error('Cannot write fixture')); });
  await waitFor(() => expect((confirm().getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(confirm().getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByText('Discard & Reload')).toBeNull();
  expect(editor.state.doc.toString()).toBe(draft);
  act(() => editor.dispatch({ changes: { from: 0, insert: 'still editable: ' } }));
  expect(editor.state.doc.toString()).toBe('still editable: ' + draft);
});

it('does not stack another Reload prompt after the first of two files saves', async () => {
  const second = deferred<RepoWriteFileResult>();
  const another = 'other.txt';
  const saved = { root, path, size: 56, mtimeMs: 222 };
  rpcTransport.replies({
    appGetState: { repos: [repo], activeRepo: repo, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [],
    repoListFiles: { root, files: [path, another] },
    repoReadFile: (params: unknown) => ({ root, path: (params as { path: string }).path, kind: 'text', content: 'original\n', size: 9, mtimeMs: 111, mime: 'text/plain', readonly: false } satisfies RepoReadFileResult),
    repoWriteFile: (params: unknown) => (params as { path: string }).path === path ? saved : second.promise,
  });

  await act(() => { render(<App />); });
  await editFile(path, draft);
  const editor = await editFile(another, 'other draft');
  reload();
  fireEvent.click(confirm().getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(rpcTransport.callsOf('repoWriteFile').map(call => call.params.path)).toEqual([path, another]));
  reload();
  expect(screen.getAllByText('Discard & Reload')).toHaveLength(1);
  expect(confirm().getByRole('button', { name: 'Save' })).toHaveProperty('disabled', true);
  await act(async () => { second.reject(new Error('Cannot write the second file')); });
  await waitFor(() => expect(confirm().getByRole('button', { name: 'Save' })).toHaveProperty('disabled', false));
  fireEvent.click(confirm().getByRole('button', { name: 'Cancel' }));
  expect(editor.state.doc.toString()).toBe('other draft');
});

/** jsdom does not navigate, but emits this diagnostic if the browser reload API is called. */
function observeReload() {
  const { virtualConsole } = (globalThis as unknown as {
    jsdom: { virtualConsole: { on: (name: string, fn: (error: Error) => void) => void; removeListener: (name: string, fn: (error: Error) => void) => void } };
  }).jsdom;
  const reloads = vi.fn();
  const onError = (error: Error) => {
    if (error.message.includes('navigation to another Document')) reloads();
  };
  virtualConsole.on('jsdomError', onError);
  return { reloads, stop: () => virtualConsole.removeListener('jsdomError', onError) };
}

it('reloads a clean workspace immediately without saving or prompting', async () => {
  const { reloads, stop } = observeReload();
  try {
    rpcTransport.replies({
      appGetState: { repos: [], activeRepo: null, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
      appGetConsoleHistory: [],
    });
    await act(() => { render(<App />); });
    reload();
    expect(reloads).toHaveBeenCalledOnce();
    expect(screen.queryByText('Discard & Reload')).toBeNull();
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
  } finally {
    stop();
  }
});

it('does not reload after Escape dismisses the confirmation with a save pending', async () => {
  const { reloads, stop } = observeReload();
  try {
    const pending = deferred<RepoWriteFileResult>();
    rpcTransport.replies({
      appGetState: { repos: [repo], activeRepo: repo, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
      appGetConsoleHistory: [],
      repoListFiles: { root, files: [path] },
      repoReadFile: { root, path, kind: 'text', content: 'original\n', size: 9, mtimeMs: 111, mime: 'text/plain', readonly: false } satisfies RepoReadFileResult,
      repoWriteFile: pending.promise,
    });
    await act(() => { render(<App />); });
    const editor = await editFile(path, draft);
    reload();
    fireEvent.click(confirm().getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(1));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByText('Discard & Reload')).toBeNull();
    await act(async () => { pending.resolve({ root, path, size: draft.length, mtimeMs: 222 }); });
    expect(reloads).not.toHaveBeenCalled();
    expect(editor.state.doc.toString()).toBe(draft);
  } finally {
    stop();
  }
});

describe('native Quit readiness', () => {
  const request = (requestId: number) => act(() => rpcTransport.emitEvent('quitRequestedEvent', { requestId }));

  it('acknowledges a clean shell and holds interaction without closing any tabs', async () => {
    const pending = deferred<void>();
    const current = deferred<void>();
    rpcTransport.replies({
      appGetState: { repos: [], activeRepo: null, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
      appGetConsoleHistory: [],
      appQuitResponse: pending.promise,
    });
    await act(() => { render(<App />); });
    request(41);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([41, true]);
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(true);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    rpcTransport.reply('appQuitResponse', current.promise);
    request(43);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([43, true]);
    await act(async () => { pending.reject(new Error('Older Quit acknowledgment failed')); });
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(true);
    await act(async () => { current.reject(new Error('Current Quit acknowledgment failed')); });
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(false);
  });

  it('refuses Quit with a real draft without saving, altering or freezing the draft', async () => {
    rpcTransport.replies({
      appGetState: { repos: [repo], activeRepo: repo, recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
      appGetConsoleHistory: [],
      repoListFiles: { root, files: [path] },
      repoReadFile: { root, path, kind: 'text', content: 'original\n', size: 9, mtimeMs: 111, mime: 'text/plain', readonly: false } satisfies RepoReadFileResult,
      appQuitResponse: undefined,
    });
    await act(() => { render(<App />); });
    const editor = await editFile(path, draft);
    request(42);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([42, false]);
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(false);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    expect(editor.state.doc.toString()).toBe(draft);
  });
});
