// Mode switch of the shared <DiffViewer />: a working-tree diff offers `Diff | Preview | Edit`, a
// historical commit snapshot only `Diff | Preview`, and a non-previewable file keeps the diff view
// without any switch.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { EditorView } from '@codemirror/view';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FileDiffResult } from '../../types/generated';
import { DiffViewer } from '../DiffViewer';

if (!('ResizeObserver' in globalThis)) {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
}

const transport = vi.hoisted(() => ({ call: vi.fn() }));
vi.mock('../../lib/rpc', () => ({ call: transport.call, persisted: (_k: string, def: unknown) => def, persist: () => undefined }));
vi.mock('../../lib/externalTools', () => ({ openInEditor: vi.fn(), revealInFinder: vi.fn() }));

const callMock = transport.call;

const diff: FileDiffResult = {
  path: 'docs/readme.md',
  binary: false,
  hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: [{ t: '+', s: 'hello' }] }],
  oldTotal: 0,
  newTotal: 1,
};

const fetchDiff = () => Promise.resolve(diff);

beforeEach(() => {
  callMock.mockReset();
  callMock.mockResolvedValue({ root: '/repo', path: 'docs/readme.md', kind: 'text', content: '# readme\n\nhello\n', size: 17, mtimeMs: 1, mime: 'text/markdown', readonly: false });
  let n = 0;
  URL.createObjectURL = vi.fn(() => `blob:mock-${++n}`) as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = vi.fn() as unknown as typeof URL.revokeObjectURL;
});

afterEach(cleanup);

describe('DiffViewer mode switch', () => {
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
    expect(callMock).toHaveBeenCalledWith('readFile', { root: '/repo', path: 'docs/readme.md', rev: 'abc1234' }, 'repo');
    // The diff body stays mounted (hidden) so switching back keeps the virtualized scroll state.
    expect(document.querySelector('.diff-body')?.classList.contains('hidden')).toBe(true);
  });

  it('recomputes the diff after a save in the embedded editor', async () => {
    const fetch = vi.fn(fetchDiff);
    callMock.mockImplementation((method: string) => {
      if (method === 'writeFile') return Promise.resolve({ root: '/repo', path: 'docs/readme.md', size: 9, mtimeMs: 2 });
      return Promise.resolve({ root: '/repo', path: 'docs/readme.md', kind: 'text', content: '# readme\n', size: 9, mtimeMs: 1, mime: 'text/markdown', readonly: false });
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
