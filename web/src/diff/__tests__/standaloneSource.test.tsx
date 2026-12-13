import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { EditorView } from '@codemirror/view';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/preact';
import { render } from 'preact';
import { expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';

const destroy = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    destroy,
    onCloseRequested: async (callback: typeof onCloseRequested) => {
      onCloseRequested = callback;
      return () => undefined;
    },
  }),
}));

// Exercise the listener registered by the standalone window, not physical macOS chrome.
let onCloseRequested: (event: { preventDefault(): void }) => void;
function requestNativeClose() {
  const preventDefault = vi.fn();
  act(() => onCloseRequested({ preventDefault }));
  return preventDefault;
}

function tempWorktree(root: string, path: string) {
  // Never inherit a hook's GIT_INDEX_FILE or GIT_DIR.
  const git = (...args: string[]) =>
    execFileSync('git', args, {
      cwd: root,
      encoding: 'utf8',
      env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HOME: root, GIT_CONFIG_NOSYSTEM: '1' },
    });
  const file = join(root, path);
  const read = () => readFileSync(file, 'utf8');
  const staged = () => git('show', ':' + path);
  git('init', '-q', '--template=');
  mkdirSync(join(root, 'docs'));
  writeFileSync(file, 'staged B\n');
  git('add', '--', path);
  writeFileSync(file, 'working B\n');
  const mtimeMs = statSync(file).mtimeMs;
  rpcTransport.reply('repoReadFile', () => ({
    root,
    path,
    kind: 'text',
    content: read(),
    size: statSync(file).size,
    mtimeMs,
    readonly: false,
  }));
  rpcTransport.reply('repoWriteFile', ({ content }: Record<string, unknown>) => {
    writeFileSync(file, String(content));
    return { root, path, size: statSync(file).size, mtimeMs: statSync(file).mtimeMs };
  });
  return { read, staged, mtimeMs };
}

async function checkDirtyClose(view: EditorView, disk: ReturnType<typeof tempWorktree>, path: string) {
  const unchanged = () => {
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(view.contentDOM.isConnected).toBe(true);
    expect(view.state.doc.toString()).toBe('typed-working B\n');
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    expect(disk.read()).toBe('working B\n');
    expect(disk.staged()).toBe('staged B\n');
  };
  const cancel = async () => {
    const dialog = await screen.findByRole('dialog', { name: 'Unsaved changes in ' + path });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    unchanged();
  };
  view.focus();
  fireEvent.keyDown(view.contentDOM, { key: 'Escape' });
  await cancel();
  expect(requestNativeClose()).toHaveBeenCalledTimes(1);
  await cancel();
  expect(destroy).not.toHaveBeenCalled();
  expect(screen.queryByRole('alert')).toBeNull();

  destroy.mockRejectedValueOnce(new Error('Window could not close'));
  expect(requestNativeClose()).toHaveBeenCalledTimes(1);
  fireEvent.click(await screen.findByRole('button', { name: 'Discard & Close' }));
  const alert = await screen.findByRole('alert');
  expect(alert.textContent).toContain('Window could not close');
  unchanged();
  fireEvent.click(within(alert).getByRole('button', { name: 'Dismiss' }));
  expect(screen.queryByRole('alert')).toBeNull();
  unchanged();
  // Dismiss must not grant approval or clear the dirty bit on the next request.
  expect(requestNativeClose()).toHaveBeenCalledTimes(1);
  await cancel();
  expect(destroy).toHaveBeenCalledTimes(1);
}

it('guards the same unsaved worktree buffer through standalone close, retry and explicit save', async () => {
  installDomShims();
  const root = mkdtempSync(join(tmpdir(), 'rebased-standalone-'));
  const path = 'docs/当前 file.txt';
  const params = { repoRoot: root, path, oldPath: 'old.txt', before: 'parent', after: 'snapshot' };
  const initial = location.href;
  const title = document.title;
  const host = document.createElement('div');
  host.id = 'app';
  document.body.append(host);
  const dialog = HTMLDialogElement.prototype;
  const methods = Object.getOwnPropertyDescriptors(dialog);
  try {
    const disk = tempWorktree(root, path);
    Object.defineProperties(dialog, {
      showModal: {
        configurable: true,
        value(this: HTMLDialogElement) {
          this.open = true;
        },
      },
      close: {
        configurable: true,
        value(this: HTMLDialogElement) {
          this.open = false;
        },
      },
    });
    history.replaceState(null, '', '/diff.html?' + new URLSearchParams(params));
    rpcTransport.replies({
      diffGetDiff: {
        path,
        binary: false,
        oldTotal: 1,
        newTotal: 1,
        hunks: [
          {
            oldStart: 1,
            oldLines: 1,
            newStart: 1,
            newLines: 1,
            lines: [
              { t: '-', s: 'old' },
              { t: '+', s: 'historical' },
            ],
          },
        ],
      },
      appRevealInFinder: undefined,
    });
    await import('../main');
    const body = () => host.querySelector<HTMLElement>('.diff-body')!;
    await waitFor(() => expect(body()?.textContent).toContain('historical'));
    fireEvent.click(screen.getByRole('button', { name: 'Reveal in Finder' }));
    expect(rpcTransport.paramsOf('appRevealInFinder')).toEqual({ root, path });
    const edit = screen.getByRole('button', { name: 'Edit Source' });
    fireEvent.click(edit);
    await waitFor(() => expect(host.querySelector('.cm-editor')).not.toBeNull());
    const editor = () => EditorView.findFromDOM(host.querySelector<HTMLElement>('.cm-editor')!)!;
    const view = editor();
    expect(view.state.doc.toString()).toBe('working B\n');
    expect(view.state.readOnly).toBe(false);
    expect(requestNativeClose()).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(destroy).not.toHaveBeenCalled();
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    expect(disk.read()).toBe('working B\n');
    expect(disk.staged()).toBe('staged B\n');
    act(() => view.dispatch({ changes: { from: 0, insert: 'typed-' } }));
    await checkDirtyClose(view, disk, path);
    fireEvent.click(edit);
    expect(body().classList.contains('hidden')).toBe(false);
    expect(body().textContent).toContain('historical');
    fireEvent.click(edit);
    expect(editor()).toBe(view);
    expect(view.state.doc.toString()).toBe('typed-working B\n');
    expect(rpcTransport.callsOf('repoReadFile').map((c) => c.params)).toEqual([{ root, path }]);
    expect(rpcTransport.callsOf('appOpenInEditor')).toHaveLength(0);
    fireEvent.click(edit);
    fireEvent.keyDown(host, { key: 'Escape' });
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(view.state.doc.toString()).toBe('typed-working B\n');
    expect(destroy).toHaveBeenCalledTimes(1);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    fireEvent.keyDown(host, { key: 'Escape' });
    fireEvent.click(await screen.findByRole('button', { name: 'Save and Close' }));
    await waitFor(() => expect(destroy).toHaveBeenCalledTimes(2));
    expect(disk.read()).toBe('typed-working B\n');
    expect(disk.staged()).toBe('staged B\n');
    expect(rpcTransport.callsOf('repoWriteFile').map((c) => c.params)).toEqual([
      { root, path, content: 'typed-working B\n', expectedMtimeMs: disk.mtimeMs },
    ]);
  } finally {
    render(null, host);
    host.remove();
    history.replaceState(null, '', initial);
    document.title = title;
    rpcTransport.reset();
    rmSync(root, { recursive: true, force: true });
    for (const name of ['showModal', 'close'] as const) {
      if (methods[name]) Object.defineProperty(dialog, name, methods[name]);
      else Reflect.deleteProperty(dialog, name);
    }
  }
});
