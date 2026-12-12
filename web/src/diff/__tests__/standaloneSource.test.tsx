import { EditorView } from '@codemirror/view';
import { act, fireEvent, screen, waitFor } from '@testing-library/preact';
import { render } from 'preact';
import { expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';

const destroy = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ destroy, onCloseRequested: async () => () => undefined }),
}));

it('keeps the working copy alive behind a historical diff and registers its save with the standalone window', async () => {
  installDomShims();
  const root = '/fixture/B/project';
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
    Object.defineProperties(dialog, {
      showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
      close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
    });
    history.replaceState(null, '', '/diff.html?' + new URLSearchParams(params));
    rpcTransport.replies({
      diffGetDiff: {
        path, binary: false, oldTotal: 1, newTotal: 1,
        hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: [{ t: '-', s: 'old' }, { t: '+', s: 'historical' }] }],
      },
      repoReadFile: { root, path, kind: 'text', content: 'working B\n', size: 10, mtimeMs: 111, readonly: false },
      repoWriteFile: { root, path, size: 16, mtimeMs: 222 },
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
    act(() => view.dispatch({ changes: { from: 0, insert: 'typed-' } }));
    fireEvent.click(edit);
    expect(body().classList.contains('hidden')).toBe(false);
    expect(body().textContent).toContain('historical');
    fireEvent.click(edit);
    expect(editor()).toBe(view);
    expect(view.state.doc.toString()).toBe('typed-working B\n');
    expect(rpcTransport.callsOf('repoReadFile').map(c => c.params)).toEqual([{ root, path }]);
    expect(rpcTransport.callsOf('appOpenInEditor')).toHaveLength(0);
    fireEvent.click(edit);
    fireEvent.keyDown(host, { key: 'Escape' });
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(view.state.doc.toString()).toBe('typed-working B\n');
    expect(destroy).not.toHaveBeenCalled();
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    fireEvent.keyDown(host, { key: 'Escape' });
    fireEvent.click(await screen.findByRole('button', { name: 'Save and Close' }));
    await waitFor(() => expect(destroy).toHaveBeenCalledTimes(1));
    expect(rpcTransport.callsOf('repoWriteFile').map(c => c.params)).toEqual([
      { root, path, content: 'typed-working B\n', expectedMtimeMs: 111 },
    ]);
  } finally {
    render(null, host);
    host.remove();
    history.replaceState(null, '', initial);
    document.title = title;
    rpcTransport.reset();
    for (const name of ['showModal', 'close'] as const) {
      if (methods[name]) Object.defineProperty(dialog, name, methods[name]);
      else Reflect.deleteProperty(dialog, name);
    }
  }
});
