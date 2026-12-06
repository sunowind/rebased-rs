// Quick Open modal of the shell (web/src/shell/QuickOpenModal.tsx): the file list of the repository,
// the path-aware ranking with the basename <mark> highlight, keyboard navigation (arrows, Home /
// End, Enter, Escape), the backdrop close, the MRU order of the empty query and the error state.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RepoListFilesResult } from '../../types/generated';
import { rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { recordQuickOpenMru } from '../../lib/quickOpen';
import { QuickOpenModal } from '../QuickOpenModal';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const FILES = [
  'README.md',
  'web/src/diff/DiffViewer.tsx',
  'web/src/lib/quickOpen.ts',
  'web/src/shell/QuickOpenModal.tsx',
];

const renderModal = () => {
  const onOpenFile = vi.fn();
  const onClose = vi.fn();
  render(<QuickOpenModal root="/repo" onOpenFile={onOpenFile} onClose={onClose} />);
  return { onOpenFile, onClose };
};

const input = () => screen.getByRole('combobox') as HTMLInputElement;
const options = () => screen.getAllByRole('option');
const activePath = () => options().find(o => o.getAttribute('aria-selected') === 'true')?.textContent;

beforeEach(() => {
  rpcTransport.reset();
  localStorage.clear();
  rpcTransport.reply('rows', { start: 0, rows: [], total: 0, done: true, gen: 1 });
  rpcTransport.reply('listFiles', { root: '/repo', files: FILES } satisfies RepoListFilesResult);
});

afterEach(() => {
  cleanup();
});

describe('QuickOpenModal', () => {
  it('lists the repository files after loading them through the repo scope', async () => {
    renderModal();
    expect(screen.getByText('Loading…')).toBeTruthy();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(rpcTransport.paramsOf('listFiles')).toEqual({ root: '/repo' });
    expect(rpcTransport.last('listFiles')?.scope).toBe('repo');
    expect(screen.getByText('4 results')).toBeTruthy();
    // The first row is active and the input keeps the focus.
    expect(activePath()).toContain('README.md');
    expect(document.activeElement).toBe(input());
  });

  it('ranks the matches and highlights the matched characters of the file name', async () => {
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.input(input(), { target: { value: 'quickopenm' } });

    await waitFor(() => expect(options()).toHaveLength(1));
    expect(options()[0].textContent).toContain('QuickOpenModal.tsx');
    // A case-insensitive subsequence match: the whole prefix of the basename is highlighted.
    const marks = [...options()[0].querySelectorAll('mark')].map(m => m.textContent);
    expect(marks.join('')).toBe('QuickOpenM');
    expect(screen.getByText('1 results')).toBeTruthy();
  });

  it('shows "No matching files" for a query without matches', async () => {
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.input(input(), { target: { value: 'zzzz' } });
    await waitFor(() => expect(screen.getByText('No matching files')).toBeTruthy());
    expect(screen.queryAllByRole('option')).toHaveLength(0);
  });

  it('navigates with the arrow keys and opens the active file with Enter', async () => {
    const { onOpenFile, onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));

    fireEvent.keyDown(input(), { key: 'ArrowDown' });
    await waitFor(() => expect(activePath()).toContain('DiffViewer.tsx'));
    fireEvent.keyDown(input(), { key: 'End' });
    await waitFor(() => expect(activePath()).toContain('QuickOpenModal.tsx'));
    fireEvent.keyDown(input(), { key: 'Home' });
    await waitFor(() => expect(activePath()).toContain('README.md'));
    fireEvent.keyDown(input(), { key: 'ArrowUp' });
    // Wraps around to the last row.
    await waitFor(() => expect(activePath()).toContain('QuickOpenModal.tsx'));

    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'web/src/shell/QuickOpenModal.tsx');
    expect(onClose).toHaveBeenCalled();
  });

  it('opens a clicked row and closes with Escape', async () => {
    const { onOpenFile } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.click(options()[1]);
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'web/src/diff/DiffViewer.tsx');
    cleanup();

    const { onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.keyDown(input(), { key: 'Escape' });
    expect(onClose).toHaveBeenCalled();
  });

  it('closes on a backdrop click but not on a click inside the dialog', async () => {
    const { onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.mouseDown(screen.getByRole('dialog'));
    expect(onClose).not.toHaveBeenCalled();

    fireEvent.mouseDown(document.querySelector('.palette-backdrop')!);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('puts the most recently opened files first for the empty query', async () => {
    recordQuickOpenMru('/repo', 'web/src/lib/quickOpen.ts');
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(activePath()).toContain('quickOpen.ts');
    expect(options()[0].textContent).toContain('quickOpen.ts');
  });

  it('shows the transport error instead of the list', async () => {
    rpcTransport.reply('listFiles', () => Promise.reject(new Error('repository is not open')));
    renderModal();
    await waitFor(() => expect(screen.getByText('repository is not open')).toBeTruthy());
    expect(screen.queryAllByRole('option')).toHaveLength(0);
    expect(screen.queryByText('Loading…')).toBeNull();
  });

  it('ignores keys during an IME composition', async () => {
    const { onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.keyDown(input(), { key: 'Escape', isComposing: true });
    expect(onClose).not.toHaveBeenCalled();
  });

  it('offers the keyboard hint in the footer', async () => {
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(screen.getByText('Enter to open · Esc to close')).toBeTruthy();
  });
});
