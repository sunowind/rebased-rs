// Component tests of the main-area file tab (Phase 2B). The RPC transport is mocked, so every test
// decides what `repo.readFile` / `repo.writeFile` answer; the CodeMirror document is edited through
// `EditorView.findFromDOM`, which drives the very transactions the user's typing produces.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { insertNewlineAndIndent } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RepoReadFileResult, RepoWriteFileResult } from '../../types/bindings';
import { deferred } from '../../test/rpcMock';
import { FileViewer } from '../FileViewer';

// jsdom has no layout engine; CodeMirror only needs the observer API to exist.
if (!('ResizeObserver' in globalThis)) {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

const transport = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('../../lib/rpc', async () => {
  const base = (await import('../../test/rpcMock')).rpcModule();
  const commands = new Proxy({}, { get: (_t, prop) => (params?: unknown) => transport.invoke(prop, params) });
  return { ...base, commands, persisted: (_k: string, def: unknown) => def, persist: () => undefined };
});

const tools = vi.hoisted(() => ({ openInEditor: vi.fn(), revealInFinder: vi.fn() }));
vi.mock('../../lib/externalTools', () => tools);

const invokeMock = transport.invoke;

const ROOT = '/repo';
const PATH = 'src/fileViewer.ts';

const readResult = (extra: Partial<RepoReadFileResult> = {}): RepoReadFileResult => ({
  root: ROOT,
  path: PATH,
  kind: 'text',
  content: 'const a = 1;\nconst b = 2;\n',
  size: 26,
  mtimeMs: 111,
  mime: 'text/typescript',
  readonly: false,
  ...extra,
});

const writeResult = (mtimeMs = 222): RepoWriteFileResult => ({ root: ROOT, path: PATH, size: 12, mtimeMs });

/** Routes the transport by method: `readFile` and `writeFile` answers are per test. */
function route(answers: {
  read?: (call: number) => RepoReadFileResult | Promise<RepoReadFileResult>;
  write?: (params: Record<string, unknown>) => RepoWriteFileResult | Promise<RepoWriteFileResult>;
}) {
  let reads = 0;
  invokeMock.mockImplementation((method: string, params?: Record<string, unknown>) => {
    if (method === 'repoReadFile') {
      reads++;
      return Promise.resolve(answers.read ? answers.read(reads) : readResult());
    }
    if (method === 'repoWriteFile') return Promise.resolve(answers.write ? answers.write(params ?? {}) : writeResult());
    return Promise.reject(new Error(`unexpected method ${method}`));
  });
}

const editorView = (): EditorView => {
  const el = document.querySelector<HTMLElement>('.cm-editor');
  if (!el) throw new Error('no CodeMirror editor mounted');
  const view = EditorView.findFromDOM(el);
  if (!view) throw new Error('no EditorView for the mounted editor');
  return view;
};

/** Types `text` into the editor through a real transaction (what EditorView.updateListener sees). */
function typeInEditor(text: string) {
  const view = editorView();
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
}

const button = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement;

beforeEach(() => {
  invokeMock.mockReset();
  tools.openInEditor.mockReset();
  tools.revealInFinder.mockReset();
});

afterEach(cleanup);

describe('FileViewer text files', () => {
  it('allows the host to close only after the current edits are saved', async () => {
    let save: (() => Promise<boolean>) | null = null;
    let finish!: (result: RepoWriteFileResult) => void;
    route({
      write: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    render(
      <FileViewer
        root={ROOT}
        path={PATH}
        onRegisterSave={(value) => {
          save = value;
        }}
      />,
    );
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('snapshot A');
    const saving = save!();
    typeInEditor('snapshot B');
    await act(async () => finish(writeResult()));
    expect(await saving).toBe(false);
    expect(editorView().state.doc.toString()).toBe('snapshot B');
  });
  it('keeps edits made during a save dirty until the newer content is saved', async () => {
    let finish!: (result: RepoWriteFileResult) => void;
    const writes: Record<string, unknown>[] = [];
    route({
      write: (params) => {
        writes.push(params);
        return writes.length === 1
          ? new Promise((resolve) => {
              finish = resolve;
            })
          : writeResult(333);
      },
    });
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('snapshot A');
    fireEvent.click(button('Save'));
    typeInEditor('snapshot B');
    await act(async () => finish(writeResult()));
    expect(writes[0].content).toBe('snapshot A');
    expect(editorView().state.doc.toString()).toBe('snapshot B');
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    expect(document.querySelector('.file-dirty-dot')).not.toBeNull();
    fireEvent.click(button('Save'));
    await waitFor(() => expect(writes).toHaveLength(2));
    expect(writes[1]).toMatchObject({ content: 'snapshot B', expectedMtimeMs: 222 });
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
  });

  it('protects the buffer when it returns to the old disk content during a save', async () => {
    let finish!: (result: RepoWriteFileResult) => void;
    route({
      write: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('snapshot A');
    fireEvent.click(button('Save'));
    typeInEditor('const a = 1;\nconst b = 2;\n');
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    await act(async () => finish(writeResult()));
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
  });

  it('ignores a save response after switching documents', async () => {
    let finish!: (result: RepoWriteFileResult) => void;
    route({
      write: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    const onDirtyChange = vi.fn();
    const onSaved = vi.fn();
    const { rerender } = render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} onSaved={onSaved} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('snapshot A');
    fireEvent.click(button('Save'));
    rerender(<FileViewer root={ROOT} path="other.ts" onDirtyChange={onDirtyChange} onSaved={onSaved} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('other edit');
    await act(async () => finish(writeResult()));
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    expect(onSaved).not.toHaveBeenCalled();
    expect(editorView().state.doc.toString()).toBe('other edit');
  });

  it('keeps later edits dirty when a delayed save fails or conflicts', async () => {
    for (const error of [new Error('write failed'), Object.assign(new Error('conflict'), { code: 'file.conflict' })]) {
      let fail!: (error: Error) => void;
      route({
        write: () =>
          new Promise((_resolve, reject) => {
            fail = reject;
          }),
      });
      const onDirtyChange = vi.fn();
      const onError = vi.fn();
      const rendered = render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} onError={onError} />);
      await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
      fireEvent.click(button('Edit'));
      typeInEditor('snapshot A');
      fireEvent.click(button('Save'));
      typeInEditor('snapshot B');
      await act(async () => fail(error));
      expect(editorView().state.doc.toString()).toBe('snapshot B');
      expect(onDirtyChange).toHaveBeenLastCalledWith(true);
      if ('code' in error) expect(screen.getByRole('alert')).toBeTruthy();
      else expect(onError).toHaveBeenCalledWith(error);
      rendered.unmount();
    }
  });

  it('does not notify the host when a pending save completes after unmount', async () => {
    let finish!: (result: RepoWriteFileResult) => void;
    route({
      write: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    const onDirtyChange = vi.fn();
    const onSaved = vi.fn();
    const { unmount } = render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} onSaved={onSaved} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    typeInEditor('snapshot A');
    fireEvent.click(button('Save'));
    unmount();
    onDirtyChange.mockClear();
    await act(async () => finish(writeResult()));
    expect(onDirtyChange).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
  });
  it('loads the file, mounts CodeMirror and starts read-only', async () => {
    route({});
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);

    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(invokeMock).toHaveBeenCalledWith('repoReadFile', { root: ROOT, path: PATH });
    expect(editorView().state.doc.toString()).toBe('const a = 1;\nconst b = 2;\n');
    expect(editorView().state.readOnly).toBe(true);
    // The toolbar offers the edit switch and no read-only badge (the file is writable).
    expect(button('Edit')).toBeTruthy();
    expect(screen.queryByText('Read-only')).toBeNull();
    expect(onDirtyChange).toHaveBeenCalledWith(false);
  });

  it('switches to editing, marks the tab dirty and saves with the optimistic lock', async () => {
    route({});
    const onDirtyChange = vi.fn();
    const onSaved = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} onSaved={onSaved} />);

    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));

    typeInEditor('export const changed = true;\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);

    fireEvent.click(button('Save'));
    await waitFor(() => expect(invokeMock.mock.calls.some((c) => c[0] === 'repoWriteFile')).toBe(true));
    expect(invokeMock).toHaveBeenCalledWith('repoWriteFile', {
      root: ROOT,
      path: PATH,
      content: 'export const changed = true;\n',
      expectedMtimeMs: 111,
    });
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).toBeNull());
    expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    expect(onSaved).toHaveBeenCalledWith(PATH);
  });

  it('returns clean edits to read-only and blocks editor input until explicitly enabled again', async () => {
    route({});
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(editorView().state.readOnly).toBe(true));
    fireEvent.click(button('Edit'));
    expect(editorView().contentDOM.getAttribute('contenteditable')).toBe('true');
    fireEvent.click(button('Read-only'));
    expect(editorView().state.readOnly).toBe(true);
    expect(editorView().contentDOM.getAttribute('contenteditable')).toBe('false');
    expect(insertNewlineAndIndent(editorView())).toBe(false);
    expect(editorView().state.doc.toString()).toBe(readResult().content);
    expect(button('Save').disabled).toBe(true);
    fireEvent.click(button('Edit'));
    act(() => {
      expect(insertNewlineAndIndent(editorView())).toBe(true);
    });
    expect(button('Read-only').disabled).toBe(true);
    button('Read-only').click();
    expect(editorView().state.readOnly).toBe(false);
    expect(button('Save').disabled).toBe(false);
    expect(invokeMock.mock.calls).toEqual([['repoReadFile', { root: ROOT, path: PATH }]]);
  });

  it('cannot leave the edit mode while there are unsaved changes', async () => {
    route({});
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));
    typeInEditor('dirty\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    // The read-only toggle is disabled by the unsaved changes (Save is the way out).
    expect(button('Read-only').disabled).toBe(true);
    expect(button('Save').disabled).toBe(false);
  });

  it('shows a host-side read-only file as read-only, without an edit switch', async () => {
    route({ read: () => readResult({ readonly: true }) });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(screen.getByText('Read-only')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
    expect(editorView().state.readOnly).toBe(true);
  });
});

describe('FileViewer external changes', () => {
  const readCalls = () => invokeMock.mock.calls.filter((c) => c[0] === 'repoReadFile').length;

  it('refreshes a clean reactivated tab even during the window-focus throttle and preserves dirty input', async () => {
    let disk = 'first B';
    const root = '/b/project';
    route({ read: (call) => readResult({ root, content: disk, mtimeMs: call }) });
    const tab = (active: boolean) => <FileViewer root={root} path={PATH} active={active} />;
    const { rerender } = render(tab(true));
    await waitFor(() => expect(editorView().state.doc.toString()).toBe(disk));
    const now = vi.spyOn(Date, 'now').mockReturnValue(Date.now());
    try {
      await act(async () => {
        window.dispatchEvent(new Event('focus'));
      });
      expect(readCalls()).toBe(2);
      rerender(tab(false));
      disk = 'updated B';
      window.dispatchEvent(new Event('focus'));
      expect(readCalls()).toBe(2);
      await act(async () => {
        rerender(tab(true));
      });
      expect(editorView().state.doc.toString()).toBe(disk);
      expect(document.querySelector('.file-dirty-dot')).toBeNull();
      fireEvent.click(button('Edit'));
      act(() => typeInEditor('unsaved B'));
      rerender(tab(false));
      disk = 'newer external B';
      now.mockReturnValue(Date.now() + 1000);
      await act(async () => {
        rerender(tab(true));
      });
      window.dispatchEvent(new Event('focus'));
      expect(editorView().state.doc.toString()).toBe('unsaved B');
      expect(button('Refresh').disabled).toBe(true);
      expect(invokeMock.mock.calls).toEqual(Array(3).fill(['repoReadFile', { root, path: PATH }]));
    } finally {
      now.mockRestore();
    }
  });

  it.each(['binary', 'error', 'readonly'])(
    'ignores a late %s bootstrap after activation published an editable file',
    async (result) => {
      const first = deferred<RepoReadFileResult>();
      const onError = vi.fn();
      const onDirtyChange = vi.fn();
      route({ read: (n) => (n === 1 ? first.promise : readResult({ content: 'current', mtimeMs: 456 })) });
      const tab = (active: boolean) => (
        <FileViewer root={ROOT} path={PATH} active={active} onDirtyChange={onDirtyChange} onError={onError} />
      );
      const { rerender } = render(tab(false));
      rerender(tab(true));
      await waitFor(() => expect(editorView().state.doc.toString()).toBe('current'));
      fireEvent.click(button('Edit'));
      act(() => typeInEditor('new unsaved draft'));
      const view = editorView();
      await act(async () => {
        if (result === 'error') first.reject(new Error('stale failure'));
        else first.resolve(readResult(result === 'binary' ? { kind: 'binary' } : { readonly: true }));
      });
      expect(onError).not.toHaveBeenCalled();
      expect(editorView()).toBe(view);
      expect(view.state.doc.toString()).toBe('new unsaved draft');
      expect(onDirtyChange).toHaveBeenLastCalledWith(true);
      expect(invokeMock.mock.calls).toEqual(Array(2).fill(['repoReadFile', { root: ROOT, path: PATH }]));
      fireEvent.click(button('Save'));
      await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
      expect(invokeMock).toHaveBeenLastCalledWith('repoWriteFile', {
        root: ROOT,
        path: PATH,
        content: 'new unsaved draft',
        expectedMtimeMs: 456,
      });
    },
  );

  it('still publishes the bootstrap when the overlapping activation fails', async () => {
    const first = deferred<RepoReadFileResult>();
    route({ read: (n) => (n === 1 ? first.promise : Promise.reject(new Error('transient'))) });
    const { rerender } = render(<FileViewer root={ROOT} path={PATH} active={false} />);
    await act(async () => {
      rerender(<FileViewer root={ROOT} path={PATH} />);
    });
    expect(readCalls()).toBe(2);
    await act(async () => {
      first.resolve(readResult({ content: 'available' }));
    });
    expect(editorView().state.doc.toString()).toBe('available');
  });

  it('ignores an older focus response even when a new activation reads unchanged bytes', async () => {
    let finish!: (result: RepoReadFileResult) => void;
    route({
      read: (call) =>
        call === 2
          ? new Promise((resolve) => {
              finish = resolve;
            })
          : readResult(),
    });
    const { rerender } = render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(editorView().state.doc.toString()).toBe(readResult().content));
    window.dispatchEvent(new Event('focus'));
    rerender(<FileViewer root={ROOT} path={PATH} active={false} />);
    const now = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 1000);
    try {
      await act(async () => {
        rerender(<FileViewer root={ROOT} path={PATH} />);
      });
      expect(readCalls()).toBe(3);
      await act(async () => finish(readResult({ content: 'stale B', mtimeMs: 100 })));
      expect(editorView().state.doc.toString()).toBe(readResult().content);
      expect(document.querySelector('.file-dirty-dot')).toBeNull();
    } finally {
      now.mockRestore();
    }
  });

  it('does not apply a stale focus read after a newer edit was saved', async () => {
    let finish!: (result: RepoReadFileResult) => void;
    route({
      read: (call) =>
        call === 1
          ? readResult()
          : new Promise((resolve) => {
              finish = resolve;
            }),
    });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    window.dispatchEvent(new Event('focus'));
    await waitFor(() => expect(readCalls()).toBe(2));
    fireEvent.click(button('Edit'));
    typeInEditor('new saved content');
    fireEvent.click(button('Save'));
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).toBeNull());
    await act(async () => finish(readResult()));
    expect(editorView().state.doc.toString()).toBe('new saved content');
  });

  it('silently reloads an un-dirty document on window focus and stays clean', async () => {
    route({
      read: (call) => (call === 1 ? readResult() : readResult({ content: '// rewritten on disk\n', mtimeMs: 555 })),
    });
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);

    await waitFor(() => expect(editorView().state.doc.toString()).toBe('const a = 1;\nconst b = 2;\n'));
    expect(readCalls()).toBe(1);

    // Coming back from another window: the view re-reads the file and swaps the document in place.
    await act(async () => {
      window.dispatchEvent(new Event('focus'));
      await Promise.resolve();
    });

    await waitFor(() => expect(editorView().state.doc.toString()).toBe('// rewritten on disk\n'));
    expect(readCalls()).toBe(2);
    // The replacement is not a user edit: no dirty marker and no dirty notification.
    expect(document.querySelector('.file-dirty-dot')).toBeNull();
    expect(onDirtyChange).not.toHaveBeenCalledWith(true);
    expect(editorView().state.readOnly).toBe(true);
  });

  it('never overwrites unsaved edits on focus', async () => {
    route({ read: () => readResult() });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));
    typeInEditor('local edit\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());

    await act(async () => {
      window.dispatchEvent(new Event('focus'));
      await Promise.resolve();
    });

    expect(readCalls()).toBe(1);
    expect(editorView().state.doc.toString()).toBe('local edit\n');
    expect(document.querySelector('.file-dirty-dot')).not.toBeNull();
    // A dirty buffer also keeps the toolbar refresh disabled.
    expect(button('Refresh').disabled).toBe(true);
  });
});

describe('FileViewer save conflicts', () => {
  const conflict = () => Object.assign(new Error('File was modified on disk'), { code: 'file.conflict' });

  it('opens the conflict banner and forces the write with Overwrite Disk', async () => {
    const writes: Record<string, unknown>[] = [];
    route({
      write: (params) => {
        writes.push(params);
        if (writes.length === 1) throw conflict();
        return writeResult(333);
      },
    });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));

    typeInEditor('local edit\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    fireEvent.click(button('Save'));

    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('This file has changed on disk since you opened it.'),
    );
    expect(writes[0].expectedMtimeMs).toBe(111);

    fireEvent.click(screen.getByRole('button', { name: 'Overwrite Disk' }));
    await waitFor(() => expect(writes).toHaveLength(2));
    // Forcing the write drops the optimistic lock on purpose.
    expect(writes[1]).toEqual({ root: ROOT, path: PATH, content: 'local edit\n', expectedMtimeMs: undefined });
    await waitFor(() => expect(screen.queryByText('This file has changed on disk since you opened it.')).toBeNull());
    expect(document.querySelector('.file-dirty-dot')).toBeNull();
  });

  it('reloads the disk content with Reload from Disk, dropping the local edits', async () => {
    route({
      read: (call) => (call === 1 ? readResult() : readResult({ content: 'disk content\n', mtimeMs: 999 })),
      write: () => {
        throw conflict();
      },
    });
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));

    typeInEditor('local edit\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    fireEvent.click(button('Save'));
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('changed on disk'));

    fireEvent.click(screen.getByRole('button', { name: 'Reload from Disk' }));
    await waitFor(() => expect(editorView().state.doc.toString()).toBe('disk content\n'));
    expect(document.querySelector('.file-dirty-dot')).toBeNull();
    expect(screen.queryByText('This file has changed on disk since you opened it.')).toBeNull();
    expect(onDirtyChange).toHaveBeenLastCalledWith(false);
  });

  it('preserves the unsaved draft when Reload from Disk fails and allows retry', async () => {
    route({
      read: (call) => {
        if (call === 2) throw new Error('File no longer exists');
        return call === 1 ? readResult() : readResult({ content: 'recovered disk content\n', mtimeMs: 999 });
      },
      write: () => {
        throw conflict();
      },
    });
    const onDirtyChange = vi.fn();
    render(<FileViewer root={ROOT} path={PATH} onDirtyChange={onDirtyChange} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));
    typeInEditor('unsaved draft\n');
    await waitFor(() => expect(button('Save').disabled).toBe(false));
    fireEvent.click(button('Save'));
    await waitFor(() => expect(button('Reload from Disk')).toBeTruthy());

    fireEvent.click(button('Reload from Disk'));
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('File no longer exists'));
    expect(editorView().state.doc.toString()).toBe('unsaved draft\n');
    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    expect(button('Save').disabled).toBe(false);
    expect(button('Refresh').disabled).toBe(true);

    fireEvent.click(button('Reload from Disk'));
    await waitFor(() => expect(editorView().state.doc.toString()).toBe('recovered disk content\n'));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(onDirtyChange).toHaveBeenLastCalledWith(false);
  });

  it('keeps the banner open with Close and stays in the edit mode', async () => {
    route({
      write: () => {
        throw conflict();
      },
    });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));
    typeInEditor('local edit\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    fireEvent.click(button('Save'));
    await waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(editorView().state.readOnly).toBe(false);
    expect(editorView().state.doc.toString()).toBe('local edit\n');
  });
});

describe('FileViewer fallbacks', () => {
  it('explains binary files and offers the external-editor actions', async () => {
    // A raster image is not a binary dead end anymore: it has its own preview. Any other binary
    // file (here an archive) still degrades to the notice with the external-editor fallbacks.
    route({
      read: () => readResult({ kind: 'binary', content: null, size: 2048, mime: 'application/zip', readonly: true }),
    });
    render(<FileViewer root={ROOT} path="assets/archive.zip" />);

    await waitFor(() => expect(screen.getByText('Binary file. No text preview is available.')).toBeTruthy());
    // The path shows up in the toolbar and again in the notice.
    expect(screen.getAllByText('assets/archive.zip').length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText('2.0 KB · application/zip')).toBeTruthy();
    expect(document.querySelector('.cm-editor')).toBeNull();

    fireEvent.click(button('Open in Editor'));
    expect(tools.openInEditor).toHaveBeenCalledWith({ root: ROOT, path: 'assets/archive.zip' });
    fireEvent.click(button('Reveal in Finder'));
    expect(tools.revealInFinder).toHaveBeenCalledWith({ root: ROOT, path: 'assets/archive.zip' });
  });

  it('explains oversized files', async () => {
    route({
      read: () => readResult({ kind: 'tooLarge', content: null, size: 5 * 1024 * 1024, mime: null, readonly: true }),
    });
    render(<FileViewer root={ROOT} path={PATH} />);
    await waitFor(() => expect(screen.getByText('File is too large to show the contents.')).toBeTruthy());
    expect(screen.getByText('5.0 MB')).toBeTruthy();
    expect(button('Open in Editor')).toBeTruthy();
  });

  it('replaces a missing-file error with the retried same-root file via the card Refresh', async () => {
    const root = '/b/project';
    const message = 'file not found: ' + PATH;
    route({
      read: (call) => (call === 1 ? Promise.reject(new Error(message)) : readResult({ root, content: 'recovered B' })),
    });
    const onError = vi.fn();
    render(<FileViewer root={root} path={PATH} onError={onError} />);
    const card = await screen.findByRole('alert');
    expect(card.textContent).toContain(message);
    expect(document.querySelector('.cm-editor')).toBeNull();
    fireEvent.click(within(card).getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(editorView().state.doc.toString()).toBe('recovered B'));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByText(message)).toBeNull();
    expect(onError).toHaveBeenCalledTimes(1);
    expect(invokeMock.mock.calls).toEqual(Array(2).fill(['repoReadFile', { root, path: PATH }]));
  });
});

describe('FileViewer rich media preview', () => {
  const blobUrls = { create: vi.fn(), revoke: vi.fn() };

  beforeEach(() => {
    let n = 0;
    blobUrls.create.mockReset();
    blobUrls.revoke.mockReset();
    blobUrls.create.mockImplementation(() => `blob:mock-${++n}`);
    URL.createObjectURL = blobUrls.create as unknown as typeof URL.createObjectURL;
    URL.revokeObjectURL = blobUrls.revoke as unknown as typeof URL.revokeObjectURL;
  });

  it.each([
    ['docs/locked.md', '# Snapshot\n', 'Snapshot'],
    ['docs/locked.csv', 'name,score\nSnapshot,42\n', 'Snapshot'],
  ])('D-F11.3: Code opens %s as read-only and Preview preserves the document', async (path, content, label) => {
    route({ read: () => readResult({ path, content, readonly: true }) });
    render(<FileViewer root={ROOT} path={path} />);
    await screen.findByText(label);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
    fireEvent.click(button('Code'));
    expect(document.querySelector('.preview-root')).toBeNull();
    expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(false);
    expect(editorView().state.doc.toString()).toBe(content);
    expect(editorView().state.readOnly).toBe(true);
    expect(editorView().contentDOM.getAttribute('contenteditable')).toBe('false');
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
    fireEvent.click(button('Preview'));
    expect(document.querySelector('.preview-root')?.textContent).toContain(label);
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('repoReadFile', { root: ROOT, path });
  });

  it.each([
    ['draft.md', '# Old', '# Current draft'],
    ['draft.csv', 'name,id\nOld,1', 'name,id\nCurrent draft,1'],
  ])('D-F11.3: %s Preview uses the unsaved buffer without writing it', async (path, original, draft) => {
    route({ read: () => readResult({ path, content: original }) });
    render(<FileViewer root={ROOT} path={path} />);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Code' })).toBeNull();
    fireEvent.click(button('Edit'));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));
    typeInEditor(draft);
    fireEvent.click(button('Preview'));
    expect(document.querySelector('.preview-root')?.textContent).toContain('Current draft');
    expect(document.querySelector('.file-dirty-dot')).not.toBeNull();
    expect(invokeMock.mock.calls.map((call) => call[0])).toEqual(['repoReadFile']);
    fireEvent.click(button('Edit'));
    expect(editorView().state.doc.toString()).toBe(draft);
  });

  it('opens a Markdown file in the preview and switches to the editor and back', async () => {
    route({ read: () => readResult({ path: 'docs/readme.md', content: '# Title\n\nbody\n', mtimeMs: 111 }) });
    render(<FileViewer root={ROOT} path="docs/readme.md" />);

    // A previewable file starts on its rendered preview; the editor is mounted but hidden.
    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('Title'));
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(true);
    expect(editorView().state.readOnly).toBe(true);

    fireEvent.click(button('Edit'));
    await waitFor(() => expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(false));
    await waitFor(() => expect(editorView().state.readOnly).toBe(false));

    typeInEditor('# Title\n\nedited in the editor\n');
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());
    fireEvent.click(button('Save'));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('repoWriteFile', {
        root: ROOT,
        path: 'docs/readme.md',
        content: '# Title\n\nedited in the editor\n',
        expectedMtimeMs: 111,
      }),
    );
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).toBeNull());

    // Back to the preview: it renders the current buffer (the just-saved text), not the old read.
    fireEvent.click(button('Preview'));
    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('Title'));
    expect(document.querySelector('.preview-markdown')?.textContent).toContain('edited in the editor');
    expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(true);
  });

  it('renders a raster image instead of the binary notice and reads no text', async () => {
    invokeMock.mockImplementation((method: string) => {
      if (method === 'repoReadFileBytes')
        return Promise.resolve({
          root: ROOT,
          path: 'assets/logo.png',
          base64: 'aGk=',
          size: 2048,
          mime: 'image/png',
          tooLarge: false,
        });
      return Promise.reject(new Error(`unexpected method ${method}`));
    });
    render(<FileViewer root={ROOT} path="assets/logo.png" />);

    await waitFor(() => expect(document.querySelector('.preview-image-canvas img')).not.toBeNull());
    expect(invokeMock).not.toHaveBeenCalledWith('repoReadFile', expect.anything());
    expect(screen.queryByText('Binary file. No text preview is available.')).toBeNull();
    expect(document.querySelector('.cm-editor')).toBeNull();
    // No Preview | Edit switch: there is no text form of a raster image.
    expect(screen.queryByRole('button', { name: 'Preview' })).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith('repoReadFileBytes', {
      root: ROOT,
      path: 'assets/logo.png',
      rev: undefined,
    });
  });

  it('never re-reads a raster image on window focus or tab activation', async () => {
    invokeMock.mockImplementation((method: string) => {
      if (method === 'repoReadFileBytes')
        return Promise.resolve({
          root: ROOT,
          path: 'assets/logo.png',
          base64: 'aGk=',
          size: 2048,
          mime: 'image/png',
          tooLarge: false,
        });
      return Promise.reject(new Error(`unexpected method ${method}`));
    });
    const { rerender } = render(<FileViewer root={ROOT} path="assets/logo.png" active={false} />);
    await waitFor(() => expect(document.querySelector('.preview-image-canvas img')).not.toBeNull());
    const before = invokeMock.mock.calls.length;

    // The tab becomes active again and the window regains the focus: a raster image has no text
    // document, so neither trigger may fire `repo.readFile`.
    rerender(<FileViewer root={ROOT} path="assets/logo.png" active />);
    await act(async () => {
      window.dispatchEvent(new Event('focus'));
      await Promise.resolve();
    });

    expect(invokeMock.mock.calls.length).toBe(before);
    expect(invokeMock).not.toHaveBeenCalledWith('repoReadFile', expect.anything());
  });

  it('opens a requested line on the code surface of a Markdown file', async () => {
    route({ read: () => readResult({ path: 'docs/readme.md', content: '# Title\n\nbody\n' }) });
    render(<FileViewer root={ROOT} path="docs/readme.md" line={3} lineToken={1} />);

    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    await waitFor(() => expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(false));
    expect(document.querySelector('.preview-markdown')).toBeNull();
  });
});
