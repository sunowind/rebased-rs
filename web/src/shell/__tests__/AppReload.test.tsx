import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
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
  root,
  name: 'reload',
  activeBranch: 'main',
  headShort: null,
  ahead: 0,
  behind: 0,
  hasTrackedChanges: false,
};
const draft = 'typed but not on disk\n';
const reload = () => act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:reload' }));
const confirm = () => within(screen.getByText('Discard & Reload').closest('.shell-confirm')! as HTMLElement);

afterEach(() => {
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
});

async function editFile(file: string, content?: string) {
  act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
  const palette = screen.getByRole('dialog', { name: 'Command Palette' });
  fireEvent.input(within(palette).getByRole('combobox'), { target: { value: 'Quick Open File' } });
  fireEvent.click(await within(palette).findByRole('option', { name: /Quick Open File/ }));
  fireEvent.click(await screen.findByRole('option', { name: new RegExp(file.replace('.', '\\.')) }));
  const active = document.querySelector('.tab-view.active')! as HTMLElement;
  fireEvent.click(await within(active).findByRole('button', { name: 'Edit' }));
  const editor = EditorView.findFromDOM(active.querySelector('.cm-editor')!)!;
  if (content !== undefined)
    act(() => editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: content } }));
  return editor;
}

describe('file tab X', () => {
  const another = 'other.txt';
  const original = 'fixture original' + String.fromCharCode(10);
  const otherDraft = 'keep this neighboring draft';
  const close = (file: string) => fireEvent.click(screen.getByRole('button', { name: 'Close ' + file }));
  const prompt = () => within(screen.getByText('Discard & Close').closest('.shell-confirm')! as HTMLElement);
  const exists = (file: string) => screen.queryByRole('button', { name: 'Close ' + file }) !== null;

  async function fixture(
    dir: string,
    writing: (value: {
      root: string;
      path: string;
      content: string;
    }) => RepoWriteFileResult | Promise<RepoWriteFileResult>,
  ) {
    for (const file of [path, another]) writeFileSync(join(dir, file), original);
    const current = { ...repo, root: dir };
    rpcTransport.replies({
      appGetState: {
        repos: [current],
        activeRepo: current,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      repoListFiles: { root: dir, files: [path, another] },
      repoReadFile: ({ path: file }: { path: string }) =>
        ({
          root: dir,
          path: file,
          kind: 'text',
          content: readFileSync(join(dir, file), 'utf8'),
          size: original.length,
          mtimeMs: 111,
          mime: 'text/plain',
          readonly: false,
        }) satisfies RepoReadFileResult,
      repoWriteFile: writing,
    });
    await act(() => {
      render(<App />);
    });
  }

  it('A176/A177 traps both Tab directions in the dirty-close dialog without changing the draft', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rebased-tab-trap-'));
    try {
      const writing = vi.fn(() => {
        throw new Error('Unexpected write');
      });
      await fixture(dir, writing);
      const editor = await editFile(path, draft);
      editor.focus();
      close(path);
      const first = prompt().getByRole('button', { name: 'Cancel' });
      const last = prompt().getByRole('button', { name: 'Discard & Close' });
      const frame = first.closest<HTMLElement>('.modal-frame')!;
      // jsdom has no layout. Supply rectangles only to this prompt's visible buttons.
      for (const button of prompt().getAllByRole('button')) {
        vi.spyOn(button, 'getClientRects').mockReturnValue([new DOMRect(1, 1, 20, 20)] as unknown as DOMRectList);
      }
      const tab = (from: HTMLElement, to: HTMLElement, shiftKey: boolean) => {
        from.focus();
        expect(document.activeElement).toBe(from);
        expect(fireEvent.keyDown(from, { key: 'Tab', shiftKey })).toBe(false);
        expect(document.activeElement).toBe(to);
        expect(editor.state.doc.toString()).toBe(draft);
        expect(frame.isConnected).toBe(true);
        expect(writing).not.toHaveBeenCalled();
      };
      expect(document.activeElement === frame).toBe(true);
      tab(last, first, false);
      tab(first, last, true);
      // Button-only prompts initially focus the frame. Reverse navigation
      // from that starting point must not fall through to the editor.
      tab(frame, last, true);
      tab(frame, first, false);
      // Leave the interior to normal browser navigation; intercept only wraps.
      const middle = prompt().getByRole('button', { name: 'Save' });
      middle.focus();
      expect(fireEvent.keyDown(middle, { key: 'Tab' })).toBe(true);
      const underlay = vi.fn();
      editor.contentDOM.addEventListener('keydown', underlay);
      tab(editor.contentDOM, first, false);
      tab(editor.contentDOM, last, true);
      expect(underlay).not.toHaveBeenCalled();
      editor.contentDOM.removeEventListener('keydown', underlay);
      fireEvent.click(first);
      expect(document.activeElement === editor.contentDOM).toBe(true);
      expect(exists(path)).toBe(true);
      expect(editor.state.doc.toString()).toBe(draft);
      expect(readFileSync(join(dir, path), 'utf8')).toBe(original);
      expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
      close(path);
      expect(prompt().getByRole('button', { name: 'Save' })).toBeTruthy();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('D-F21.1–.3 closes just the clean file, then preserves a dirty buffer on Cancel and discards it without writing', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rebased-tab-close-'));
    try {
      const writing = vi.fn(() => {
        throw new Error('Unexpected write');
      });
      await fixture(dir, writing);
      await editFile(path);
      close(path);
      expect(exists(path)).toBe(false);
      expect(screen.queryByText('Discard & Close')).toBeNull();
      const active = await editFile(path, draft);
      const neighbor = await editFile(another, otherDraft);
      close(path);
      fireEvent.click(prompt().getByRole('button', { name: 'Cancel' }));
      expect(exists(path)).toBe(true);
      expect(active.state.doc.toString()).toBe(draft);
      expect(readFileSync(join(dir, path), 'utf8')).toBe(original);
      close(path);
      fireEvent.click(prompt().getByRole('button', { name: 'Discard & Close' }));
      expect(exists(path)).toBe(false);
      expect(exists(another)).toBe(true);
      expect(neighbor.state.doc.toString()).toBe(otherDraft);
      expect(readFileSync(join(dir, path), 'utf8')).toBe(original);
      expect(readFileSync(join(dir, another), 'utf8')).toBe(original);
      expect(writing).not.toHaveBeenCalled();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('D-F21.4 leaves the tab open on a Save conflict and only closes it after the selected draft writes', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rebased-tab-save-'));
    try {
      const writing = vi.fn(
        ({ root: requested, path: file, content }: { root: string; path: string; content: string }) => {
          expect([requested, file, content]).toEqual([dir, path, draft]);
          if (writing.mock.calls.length === 1)
            throw Object.assign(new Error('File changed on disk'), { code: 'file.conflict' });
          writeFileSync(join(dir, file), content);
          return { root: dir, path: file, size: content.length, mtimeMs: 222 };
        },
      );
      await fixture(dir, writing);
      const editor = await editFile(path, draft);
      close(path);
      fireEvent.click(prompt().getByRole('button', { name: 'Save' }));
      await waitFor(() => expect(prompt().getByRole('button', { name: 'Save' })).toHaveProperty('disabled', false));
      expect(exists(path)).toBe(true);
      expect(editor.state.doc.toString()).toBe(draft);
      expect(screen.getByRole('button', { name: 'Overwrite Disk' })).toBeTruthy();
      expect(readFileSync(join(dir, path), 'utf8')).toBe(original);
      fireEvent.click(prompt().getByRole('button', { name: 'Save' }));
      await waitFor(() => expect(exists(path)).toBe(false));
      expect(writing).toHaveBeenCalledTimes(2);
      expect(readFileSync(join(dir, path), 'utf8')).toBe(draft);
      expect(readFileSync(join(dir, another), 'utf8')).toBe(original);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('does not close after Escape dismisses a Save that has already begun', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rebased-tab-save-cancel-'));
    try {
      const pending = deferred<RepoWriteFileResult>();
      await fixture(dir, ({ path: file, content }) =>
        pending.promise.then((value) => {
          writeFileSync(join(dir, file), content);
          return value;
        }),
      );
      const editor = await editFile(path, draft);
      close(path);
      fireEvent.click(prompt().getByRole('button', { name: 'Save' }));
      await waitFor(() => expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(1));
      // No tabbable button remains while the save is pending.
      const frame = prompt().getByRole('button', { name: 'Save' }).closest<HTMLElement>('.modal-frame')!;
      for (const button of prompt().getAllByRole('button')) {
        expect(button).toHaveProperty('disabled', true);
        vi.spyOn(button, 'getClientRects').mockReturnValue([new DOMRect(1, 1, 20, 20)] as unknown as DOMRectList);
      }
      for (const shiftKey of [false, true]) {
        expect(fireEvent.keyDown(frame, { key: 'Tab', shiftKey })).toBe(false);
        expect(document.activeElement).toBe(frame);
        expect(editor.state.doc.toString()).toBe(draft);
        expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(1);
      }
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(screen.queryByText('Discard & Close')).toBeNull();
      await act(async () => pending.resolve({ root: dir, path, size: draft.length, mtimeMs: 222 }));
      expect(readFileSync(join(dir, path), 'utf8')).toBe(draft);
      await waitFor(() => expect(document.querySelector('.tab-dirty-dot')).toBeNull());
      expect(exists(path)).toBe(true);
      expect(editor.state.doc.toString()).toBe(draft);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

it('keeps the edited document on menu Reload cancel or an unsuccessful save, without stacking prompts', async () => {
  const pending = deferred<RepoWriteFileResult>();
  rpcTransport.replies({
    appGetState: {
      repos: [repo],
      activeRepo: repo,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    repoListFiles: { root, files: [path] },
    repoReadFile: {
      root,
      path,
      kind: 'text',
      content: 'original\n',
      size: 9,
      mtimeMs: 111,
      mime: 'text/plain',
      readonly: false,
    } satisfies RepoReadFileResult,
    repoWriteFile: pending.promise,
  });

  await act(() => {
    render(<App />);
  });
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
  await act(async () => {
    pending.reject(new Error('Cannot write fixture'));
  });
  await waitFor(() =>
    expect((confirm().getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(false),
  );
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
    appGetState: {
      repos: [repo],
      activeRepo: repo,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    repoListFiles: { root, files: [path, another] },
    repoReadFile: (params: unknown) =>
      ({
        root,
        path: (params as { path: string }).path,
        kind: 'text',
        content: 'original\n',
        size: 9,
        mtimeMs: 111,
        mime: 'text/plain',
        readonly: false,
      }) satisfies RepoReadFileResult,
    repoWriteFile: (params: unknown) => ((params as { path: string }).path === path ? saved : second.promise),
  });

  await act(() => {
    render(<App />);
  });
  await editFile(path, draft);
  const editor = await editFile(another, 'other draft');
  reload();
  fireEvent.click(confirm().getByRole('button', { name: 'Save' }));
  await waitFor(() =>
    expect(rpcTransport.callsOf('repoWriteFile').map((call) => call.params.path)).toEqual([path, another]),
  );
  reload();
  expect(screen.getAllByText('Discard & Reload')).toHaveLength(1);
  expect(confirm().getByRole('button', { name: 'Save' })).toHaveProperty('disabled', true);
  await act(async () => {
    second.reject(new Error('Cannot write the second file'));
  });
  await waitFor(() => expect(confirm().getByRole('button', { name: 'Save' })).toHaveProperty('disabled', false));
  fireEvent.click(confirm().getByRole('button', { name: 'Cancel' }));
  expect(editor.state.doc.toString()).toBe('other draft');
});

it.each(['menu:reload', 'menu:closeTab'] as const)('keeps the current host modal and draft on %s', async (name) => {
  rpcTransport.replies({
    appGetState: {
      repos: [repo],
      activeRepo: repo,
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    repoListFiles: { root, files: [path] },
    repoReadFile: {
      root,
      path,
      kind: 'text',
      content: 'original\n',
      size: 9,
      mtimeMs: 111,
      mime: 'text/plain',
      readonly: false,
    } satisfies RepoReadFileResult,
  });
  await act(() => {
    render(<App />);
  });
  const editor = await editFile(path, draft);
  await act(async () => {
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'keep-reviewed-checkout',
      kind: 'ops.checkoutRevision',
      props: { root, refs: [{ value: 'refs/heads/main' }] },
    });
  });
  const input = screen.getByPlaceholderText('Reference or hash');
  fireEvent.input(input, { target: { value: 'refs/heads/main' } });
  act(() => rpcTransport.emitEvent('appMenuEvent', { name }));
  expect(screen.queryByText('Discard & Reload')).toBeNull();
  expect(screen.queryByText('Discard & Close')).toBeNull();
  expect(screen.getByPlaceholderText('Reference or hash')).toBe(input);
  expect((input as HTMLInputElement).value).toBe('refs/heads/main');
  expect(editor.state.doc.toString()).toBe(draft);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(rpcTransport.callsOf('dialogCancel')).toHaveLength(0);
  expect(rpcTransport.callsOf('appCloseRepo')).toHaveLength(0);
  expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
});

/** jsdom does not navigate, but emits this diagnostic if the browser reload API is called. */
function observeReload() {
  const { virtualConsole } = (
    globalThis as unknown as {
      jsdom: {
        virtualConsole: {
          on: (name: string, fn: (error: Error) => void) => void;
          removeListener: (name: string, fn: (error: Error) => void) => void;
        };
      };
    }
  ).jsdom;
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
      appGetState: {
        repos: [],
        activeRepo: null,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
    });
    await act(() => {
      render(<App />);
    });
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
      appGetState: {
        repos: [repo],
        activeRepo: repo,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      repoListFiles: { root, files: [path] },
      repoReadFile: {
        root,
        path,
        kind: 'text',
        content: 'original\n',
        size: 9,
        mtimeMs: 111,
        mime: 'text/plain',
        readonly: false,
      } satisfies RepoReadFileResult,
      repoWriteFile: pending.promise,
    });
    await act(() => {
      render(<App />);
    });
    const editor = await editFile(path, draft);
    reload();
    fireEvent.click(confirm().getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(1));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByText('Discard & Reload')).toBeNull();
    await act(async () => {
      pending.resolve({ root, path, size: draft.length, mtimeMs: 222 });
    });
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
      appGetState: {
        repos: [],
        activeRepo: null,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      appQuitResponse: pending.promise,
    });
    await act(() => {
      render(<App />);
    });
    request(41);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([41, true]);
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(true);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    rpcTransport.reply('appQuitResponse', current.promise);
    request(43);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([43, true]);
    await act(async () => {
      pending.reject(new Error('Older Quit acknowledgment failed'));
    });
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(true);
    await act(async () => {
      current.reject(new Error('Current Quit acknowledgment failed'));
    });
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(false);
  });

  it('refuses Quit with a real draft without saving, altering or freezing the draft', async () => {
    rpcTransport.replies({
      appGetState: {
        repos: [repo],
        activeRepo: repo,
        recentRepos: [],
        theme: { themeClass: 'ij-light', dark: false },
        settings: {},
      },
      appGetConsoleHistory: [],
      repoListFiles: { root, files: [path] },
      repoReadFile: {
        root,
        path,
        kind: 'text',
        content: 'original\n',
        size: 9,
        mtimeMs: 111,
        mime: 'text/plain',
        readonly: false,
      } satisfies RepoReadFileResult,
      appQuitResponse: undefined,
    });
    await act(() => {
      render(<App />);
    });
    const editor = await editFile(path, draft);
    request(42);
    expect(rpcTransport.last('appQuitResponse')?.args).toEqual([42, false]);
    expect(document.querySelector('.shell-root')?.hasAttribute('inert')).toBe(false);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    expect(editor.state.doc.toString()).toBe(draft);
  });
});
