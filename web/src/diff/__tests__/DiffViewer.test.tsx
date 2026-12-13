// Mode switch of the shared <DiffViewer />: a working-tree diff offers `Diff | Preview | Edit`, a
// historical commit snapshot only `Diff | Preview`, and a non-previewable file keeps the diff view
// without any switch.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { EditorView } from '@codemirror/view';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FileDiffResult } from '../../types/bindings';
import { DiffViewer } from '../DiffViewer';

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
vi.mock('../../lib/externalTools', () => ({ openInEditor: vi.fn(), revealInFinder: vi.fn() }));

const invokeMock = transport.invoke;

const diff: FileDiffResult = {
  path: 'docs/readme.md',
  binary: false,
  hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: [{ t: '+', s: 'hello' }] }],
  oldTotal: 0,
  newTotal: 1,
};

const fetchDiff = () => Promise.resolve(diff);

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue({
    root: '/repo',
    path: 'docs/readme.md',
    kind: 'text',
    content: '# readme\n\nhello\n',
    size: 17,
    mtimeMs: 1,
    mime: 'text/markdown',
    readonly: false,
  });
  let n = 0;
  URL.createObjectURL = vi.fn(() => `blob:mock-${++n}`) as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = vi.fn() as unknown as typeof URL.revokeObjectURL;
});

afterEach(cleanup);

describe('DiffViewer mode switch', () => {
  it('shows the file name and keeps both full rename paths and the two navigation scopes', async () => {
    const previous = vi.fn();
    render(
      <DiffViewer
        path="long/destination/report.ts"
        oldPath="long/source/source.ts"
        fetchDiff={fetchDiff}
        onPrevFile={previous}
        canPrevFile
      />,
    );
    const name = screen.getByText('report.ts');
    expect(name.closest('.diff-title')?.getAttribute('title')).toBe(
      'long/source/source.ts → long/destination/report.ts',
    );
    const differences = screen.getByRole('group', { name: 'Difference navigation' });
    const files = screen.getByRole('group', { name: 'File navigation' });
    expect(within(differences).getByRole('button', { name: 'Next Difference' })).toBeTruthy();
    fireEvent.click(within(files).getByRole('button', { name: 'Previous File' }));
    expect(previous).toHaveBeenCalledOnce();
    await waitFor(() => expect(screen.getByText('1 difference')).toBeTruthy());
  });

  it('offers Diff | Preview | Edit for a working-tree diff', async () => {
    render(<DiffViewer path="docs/readme.md" fetchDiff={fetchDiff} repoRoot="/repo" editable />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Diff' })).toBeTruthy());
    expect(screen.getByRole('button', { name: 'Preview' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Edit' })).toBeTruthy();
    // The diff itself is the initial surface.
    expect(screen.getByRole('button', { name: 'Diff' }).getAttribute('aria-pressed')).toBe('true');
  });

  it('hides Edit for a read-only commit snapshot', async () => {
    render(<DiffViewer path="docs/readme.md" fetchDiff={fetchDiff} repoRoot="/repo" rev="abc1234" editable={false} />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Diff' })).toBeTruthy());
    expect(screen.getByRole('button', { name: 'Preview' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
  });

  it('B161: raw shelf blobs do not expose a broken revision preview or the local editor', async () => {
    render(
      <DiffViewer path="docs/readme.md" fetchDiff={fetchDiff} repoRoot="/repo" rev={'a'.repeat(40) + '^{blob}'} />,
    );
    await waitFor(() => expect(document.querySelector('.diff-body')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Preview' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Edit Source' })).toBeNull();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it('offers no switch at all for a file without a preview', async () => {
    render(<DiffViewer path="src/main.ts" fetchDiff={fetchDiff} repoRoot="/repo" editable />);
    await waitFor(() => expect(document.querySelector('.diff-body')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Diff' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Preview' })).toBeNull();
  });

  it('renders the rich media preview of the file', async () => {
    render(<DiffViewer path="docs/readme.md" fetchDiff={fetchDiff} repoRoot="/repo" rev="abc1234" />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Preview' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Preview' }));

    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('readme'));
    // Historical snapshot: the preview reads the blob of that revision.
    expect(invokeMock).toHaveBeenCalledWith('repoReadFile', { root: '/repo', path: 'docs/readme.md', rev: 'abc1234' });
    // The diff body stays mounted (hidden) so switching back keeps the virtualized scroll state.
    expect(document.querySelector('.diff-body')?.classList.contains('hidden')).toBe(true);
  });

  it('D-D01.1: Diff segment returns from historical Preview to the same revision and file', async () => {
    const root = '/B/project';
    const path = 'docs/readme.md';
    const revision = 'b'.repeat(40);
    const fetch = vi.fn(async () => ({
      ...diff,
      hunks: [{ ...diff.hunks[0], lines: [{ t: '+' as const, s: 'B historical hunk' }] }],
    }));
    invokeMock.mockResolvedValue({ root, path, kind: 'text', content: '# B historical blob\n', readonly: true });
    const onOpenFile = vi.fn();
    render(<DiffViewer path={path} fetchDiff={fetch} repoRoot={root} rev={revision} onOpenFile={onOpenFile} />);
    const body = () => document.querySelector('.diff-body');
    await waitFor(() => expect(body()?.textContent).toContain('B historical hunk'));
    fireEvent.click(screen.getByRole('button', { name: 'Preview' }));
    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('B historical blob'));
    expect(body()?.classList.contains('hidden')).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Diff' }));
    expect(screen.getByRole('button', { name: 'Diff' }).getAttribute('aria-pressed')).toBe('true');
    expect(body()?.classList.contains('hidden')).toBe(false);
    expect(body()?.textContent).toContain('B historical hunk');
    expect(document.querySelector('.preview-markdown')).toBeNull();
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(invokeMock.mock.calls).toEqual([['repoReadFile', { root, path, rev: revision }]]);
  });

  it('D-D01.1: Diff segment preserves the working editor draft and dirty state without auto-save', async () => {
    const root = '/B/project';
    const path = 'docs/readme.md';
    const fetch = vi.fn(fetchDiff);
    const dirty = vi.fn();
    const onOpenFile = vi.fn();
    render(
      <DiffViewer
        path={path}
        fetchDiff={fetch}
        repoRoot={root}
        editable
        onDirtyChange={dirty}
        onOpenFile={onOpenFile}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!;
    act(() => {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: '# only B dirty draft\n' } });
    });
    expect(dirty).toHaveBeenLastCalledWith(true);
    const dirtyCalls = dirty.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: 'Diff' }));
    expect(screen.getByRole('button', { name: 'Diff' }).getAttribute('aria-pressed')).toBe('true');
    expect(document.querySelector('.diff-body')?.classList.contains('hidden')).toBe(false);
    expect(view.dom.closest('.diff-embedded')?.classList.contains('hidden')).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    expect(EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)).toBe(view);
    expect(view.state.doc.toString()).toBe('# only B dirty draft\n');
    expect(dirty).toHaveBeenCalledTimes(dirtyCalls);
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(invokeMock.mock.calls).toEqual([['repoReadFile', { root, path }]]);
  });

  it('refetches a rename that became untracked without unmounting its working draft', async () => {
    const root = '/repo';
    const path = diff.path;
    const dirty = vi.fn();
    const register = vi.fn();
    const replacement = { ...diff, hunks: [{ ...diff.hunks[0], lines: [{ t: '+' as const, s: 'untracked bytes' }] }] };
    const fetch = vi.fn(fetchDiff).mockResolvedValueOnce(diff).mockResolvedValue(replacement);
    const props = {
      repoRoot: root,
      path,
      editable: true,
      onOpenFile: vi.fn(),
      fetchDiff: fetch,
      onDirtyChange: dirty,
      onRegisterSave: register,
    };
    const { rerender } = render(<DiffViewer {...props} oldPath="before.md" />);
    await waitFor(() => expect(document.querySelector('.diff-body')?.textContent).toContain('hello'));
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!;
    act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: '# keep this draft' } }));
    expect(dirty).toHaveBeenLastCalledWith(true);
    const save = register.mock.calls.at(-1)![0];
    expect(save).toBeTypeOf('function');

    await act(async () => {
      rerender(<DiffViewer {...props} />);
    });
    expect(fetch).toHaveBeenCalledTimes(2);
    await waitFor(() => expect(document.querySelector('.diff-body')?.textContent).toContain('untracked bytes'));
    expect(document.querySelector('.cm-editor')).toBe(view.dom);
    expect(view.state.doc.toString()).toBe('# keep this draft');
    expect(dirty).toHaveBeenLastCalledWith(true);
    expect(register).toHaveBeenLastCalledWith(save);
    expect(invokeMock.mock.calls).toEqual([['repoReadFile', { root, path }]]);
    invokeMock.mockResolvedValueOnce({ root, path, size: 17, mtimeMs: 22 });
    await act(async () => {
      expect(await save()).toBe(true);
    });
    expect(invokeMock).toHaveBeenLastCalledWith('repoWriteFile', {
      root,
      path,
      content: '# keep this draft',
      expectedMtimeMs: 1,
    });
    expect(dirty).toHaveBeenLastCalledWith(false);
  });

  it('D-D01.1: Next File with the same path in another repository hides the stale hunk', async () => {
    const path = 'docs/readme.md';
    const rev = 'b'.repeat(40);
    const inRepo = (label: string): FileDiffResult => ({
      ...diff,
      hunks: [{ ...diff.hunks[0], lines: [{ t: '+', s: label }] }],
    });
    let resolveB!: (value: FileDiffResult) => void;
    const fetchA = vi.fn(async () => inRepo('ONLY A HUNK'));
    const fetchB = vi.fn(
      () =>
        new Promise<FileDiffResult>((resolve) => {
          resolveB = resolve;
        }),
    );
    invokeMock.mockImplementation(async (_method, { root }) => ({
      root,
      path,
      kind: 'text',
      content: `# ${root} preview\n`,
      readonly: true,
    }));
    const onOpenFile = vi.fn();
    const advance = () =>
      rerender(<DiffViewer path={path} fetchDiff={fetchB} repoRoot="/B/project" rev={rev} onOpenFile={onOpenFile} />);
    const { rerender } = render(
      <DiffViewer
        path={path}
        fetchDiff={fetchA}
        repoRoot="/A/project"
        rev={rev}
        onOpenFile={onOpenFile}
        onNextFile={advance}
        canNextFile
      />,
    );
    const body = () => document.querySelector('.diff-body');
    await waitFor(() => expect(body()?.textContent).toContain('ONLY A HUNK'));
    fireEvent.click(screen.getByRole('button', { name: 'Preview' }));
    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('/A/project preview'));
    fireEvent.click(screen.getByRole('button', { name: 'Diff' }));
    expect(body()?.textContent).toContain('ONLY A HUNK');
    fireEvent.click(screen.getByRole('button', { name: 'Next File' }));
    expect(screen.getByRole('button', { name: 'Diff' }).getAttribute('aria-pressed')).toBe('true');
    expect(document.querySelector('.preview-markdown')).toBeNull();
    expect(body()?.textContent).not.toContain('ONLY A HUNK');
    expect(body()?.textContent).toContain('Loading');
    await act(async () => {
      resolveB(inRepo('ONLY B HUNK'));
    });
    expect(body()?.textContent).toContain('ONLY B HUNK');
    fireEvent.click(screen.getByRole('button', { name: 'Preview' }));
    await waitFor(() => expect(document.querySelector('.preview-markdown h1')?.textContent).toBe('/B/project preview'));
    fireEvent.click(screen.getByRole('button', { name: 'Diff' }));
    expect(body()?.textContent).toContain('ONLY B HUNK');
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(invokeMock.mock.calls).toEqual([
      ['repoReadFile', { root: '/A/project', path, rev }],
      ['repoReadFile', { root: '/B/project', path, rev }],
    ]);
  });

  it('recomputes the diff after a save in the embedded editor', async () => {
    const fetch = vi.fn(fetchDiff);
    invokeMock.mockImplementation((method: string) => {
      if (method === 'repoWriteFile')
        return Promise.resolve({ root: '/repo', path: 'docs/readme.md', size: 9, mtimeMs: 2 });
      return Promise.resolve({
        root: '/repo',
        path: 'docs/readme.md',
        kind: 'text',
        content: '# readme\n',
        size: 9,
        mtimeMs: 1,
        mime: 'text/markdown',
        readonly: false,
      });
    });
    render(<DiffViewer path="docs/readme.md" fetchDiff={fetch} repoRoot="/repo" editable />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Edit' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));

    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!;
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: '# edited\n' } });
    await waitFor(() => expect(document.querySelector('.file-dirty-dot')).not.toBeNull());

    const before = fetch.mock.calls.length;
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(fetch.mock.calls.length).toBeGreaterThan(before));
  });

  it('opens the embedded editor in edit mode', async () => {
    render(<DiffViewer path="docs/readme.md" fetchDiff={fetchDiff} repoRoot="/repo" editable />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Edit' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));

    await waitFor(() => expect(document.querySelector('.file-viewer')).not.toBeNull());
    // No duplicated path block: the diff toolbar already shows the file.
    expect(document.querySelector('.file-viewer-title')).toBeNull();
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(document.querySelector('.file-viewer-cm')?.classList.contains('hidden')).toBe(false);
  });

  it('routes the toolbar edit button only to the built-in viewer and omits Open in Editor', async () => {
    const onOpenFile = vi.fn();
    render(<DiffViewer path="src/main.ts" fetchDiff={fetchDiff} repoRoot="/repo" onOpenFile={onOpenFile} />);
    await waitFor(() => expect(document.querySelector('.diff-body')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Open in Editor' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Edit Source' }));
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'src/main.ts');
  });

  it('toggles the embedded editor in a standalone diff window (no onOpenFile)', async () => {
    render(<DiffViewer path="src/main.ts" fetchDiff={fetchDiff} repoRoot="/repo" />);
    await waitFor(() => expect(document.querySelector('.diff-body')).not.toBeNull());
    const btn = screen.getByRole('button', { name: 'Edit Source' });
    fireEvent.click(btn);
    await waitFor(() => expect(document.querySelector('.cm-editor')).not.toBeNull());
    expect(document.querySelector('.diff-body')?.classList.contains('hidden')).toBe(true);
    fireEvent.click(btn);
    expect(document.querySelector('.diff-body')?.classList.contains('hidden')).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// File navigation, layout and hunk navigation of the shared viewer (Wave 4). The embedded log /
// commit preview drives Previous / Next File; the standalone window drives F7 through the diff.
// ---------------------------------------------------------------------------

const twoBlocks: FileDiffResult = {
  path: 'a.ts',
  binary: false,
  hunks: [
    {
      oldStart: 1,
      oldLines: 1,
      newStart: 1,
      newLines: 1,
      lines: [
        { t: '-', s: 'old one' },
        { t: '+', s: 'new one' },
      ],
    },
    {
      oldStart: 3,
      oldLines: 1,
      newStart: 3,
      newLines: 1,
      lines: [
        { t: '-', s: 'old two' },
        { t: '+', s: 'new two' },
      ],
    },
  ],
  oldTotal: 3,
  newTotal: 3,
};

describe('DiffViewer file navigation', () => {
  it('renders Previous / Next File with the boundary states and routes the clicks', async () => {
    const onPrevFile = vi.fn();
    const onNextFile = vi.fn();
    render(
      <DiffViewer
        path="a.ts"
        fetchDiff={() => Promise.resolve(twoBlocks)}
        repoRoot="/repo"
        onPrevFile={onPrevFile}
        onNextFile={onNextFile}
        canPrevFile={false}
        canNextFile
      />,
    );
    await waitFor(() => expect(document.querySelector('.diff-row')).not.toBeNull());

    const prev = screen.getByRole('button', { name: 'Previous File' });
    const next = screen.getByRole('button', { name: 'Next File' });
    expect(prev.hasAttribute('disabled')).toBe(true);
    expect(next.hasAttribute('disabled')).toBe(false);
    fireEvent.click(next);
    expect(onNextFile).toHaveBeenCalledTimes(1);
    expect(onPrevFile).not.toHaveBeenCalled();
  });

  it('hides the file navigation when no handler is given', async () => {
    render(<DiffViewer path="a.ts" fetchDiff={() => Promise.resolve(twoBlocks)} repoRoot="/repo" />);
    await waitFor(() => expect(document.querySelector('.diff-row')).not.toBeNull());
    expect(screen.queryByRole('button', { name: 'Next File' })).toBeNull();
  });

  it('renders both code columns of a modified row side by side', async () => {
    render(<DiffViewer path="a.ts" fetchDiff={() => Promise.resolve(twoBlocks)} repoRoot="/repo" />);
    await waitFor(() => expect(document.querySelector('.diff-row')).not.toBeNull());
    // Side-by-side is the default layout: removed on the left, added on the right.
    expect(document.querySelector('.diff-body')?.classList.contains('side')).toBe(true);
    const modified = document.querySelectorAll('.diff-row.modified')[0];
    expect(modified.querySelector('.code.left')?.textContent).toBe('old one');
    expect(modified.querySelector('.code.right')?.textContent).toBe('new one');
    // Every row carries both line-number columns.
    expect(modified.querySelectorAll('.ln')).toHaveLength(2);
  });

  it('switches to the unified layout from the viewer menu', async () => {
    render(<DiffViewer path="a.ts" fetchDiff={() => Promise.resolve(twoBlocks)} repoRoot="/repo" />);
    await waitFor(() => expect(document.querySelector('.diff-row')).not.toBeNull());
    fireEvent.click(screen.getByRole('button', { name: 'Viewer' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Unified viewer' }));
    await waitFor(() => expect(document.querySelector('.diff-body')?.classList.contains('unified')).toBe(true));
    const signs = [...document.querySelectorAll('.diff-row .sign')].map((s) => s.textContent);
    // The unchanged line between the two blocks is a collapsed gap row, not a code row.
    expect(signs).toEqual(['-', '+', '-', '+']);
    expect(document.querySelector('.diff-gap')).not.toBeNull();
  });

  it('navigates between the difference blocks and reports their count', async () => {
    render(<DiffViewer path="a.ts" fetchDiff={() => Promise.resolve(twoBlocks)} repoRoot="/repo" />);
    await waitFor(() => expect(screen.getByText('2 differences')).toBeTruthy());
    const prevDiff = screen.getByRole('button', { name: 'Previous Difference' }) as HTMLButtonElement;
    const nextDiff = screen.getByRole('button', { name: 'Next Difference' }) as HTMLButtonElement;
    expect(prevDiff.disabled).toBe(true);
    expect(nextDiff.disabled).toBe(false);

    fireEvent.click(nextDiff);
    await waitFor(() => expect(document.querySelector('.diff-row.current')?.getAttribute('data-block')).toBe('0'));
    expect(screen.getByText('Difference 1 of 2')).toBeTruthy();
    // No block before the first one, but the second Next is still available.
    expect((screen.getByRole('button', { name: 'Previous Difference' }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Next Difference' }));
    await waitFor(() => expect(document.querySelector('.diff-row.current')?.getAttribute('data-block')).toBe('1'));
    expect(screen.getByText('Difference 2 of 2')).toBeTruthy();
    expect((screen.getByRole('button', { name: 'Next Difference' }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('button', { name: 'Previous Difference' }) as HTMLButtonElement).disabled).toBe(false);
  });

  it('expands a collapsed unchanged fragment with the full context', async () => {
    const fetch = vi.fn((context: number) =>
      Promise.resolve<FileDiffResult>(
        context > 100
          ? {
              ...twoBlocks,
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 3,
                  newStart: 1,
                  newLines: 3,
                  lines: [
                    { t: '-', s: 'old one' },
                    { t: '+', s: 'new one' },
                    { t: ' ', s: 'filler' },
                  ],
                },
              ],
              oldTotal: 3,
              newTotal: 3,
            }
          : {
              ...twoBlocks,
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 1,
                  newStart: 1,
                  newLines: 1,
                  lines: [
                    { t: '-', s: 'old one' },
                    { t: '+', s: 'new one' },
                  ],
                },
              ],
              oldTotal: 40,
              newTotal: 40,
            },
      ),
    );
    render(<DiffViewer path="a.ts" fetchDiff={fetch} repoRoot="/repo" />);
    await waitFor(() => expect(document.querySelector('.diff-gap')).not.toBeNull());
    expect(fetch.mock.calls[0][0]).toBe(3);
    fireEvent.click(document.querySelector<HTMLElement>('.diff-gap')!);
    await waitFor(() => expect(fetch.mock.calls.some((c) => c[0] > 1000)).toBe(true));
  });

  it('shows the diff error instead of the rows when the host refuses', async () => {
    render(<DiffViewer path="a.ts" fetchDiff={() => Promise.reject(new Error('git diff failed'))} repoRoot="/repo" />);
    await waitFor(() => expect(screen.getByText('Cannot show diff')).toBeTruthy());
    expect(document.querySelector('.diff-error')?.textContent).toBe('git diff failed');
  });

  it('renders the binary and too-large placeholders', async () => {
    const { unmount } = render(
      <DiffViewer path="a.bin" fetchDiff={() => Promise.resolve({ ...twoBlocks, binary: true })} repoRoot="/repo" />,
    );
    await waitFor(() => expect(screen.getByText('Binary files differ')).toBeTruthy());
    unmount();
    render(
      <DiffViewer path="big.ts" fetchDiff={() => Promise.resolve({ ...twoBlocks, tooLarge: true })} repoRoot="/repo" />,
    );
    await waitFor(() => expect(screen.getByText('File is too large to show the difference.')).toBeTruthy());
  });
});
