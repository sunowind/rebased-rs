// Quick Open modal of the shell (web/src/shell/QuickOpenModal.tsx): the file list of the repository,
// the path-aware ranking with the basename <mark> highlight, keyboard navigation (arrows, Home /
// End, Enter, Escape), the backdrop close, the MRU order of the empty query and the error state.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RepoListFilesResult } from '../../types/bindings';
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
const activePath = () => options().find((o) => o.getAttribute('aria-selected') === 'true')?.textContent;

beforeEach(() => {
  rpcTransport.reset();
  localStorage.clear();
  rpcTransport.reply('repoListFiles', { root: '/repo', files: FILES } satisfies RepoListFilesResult);
});

afterEach(() => {
  cleanup();
});

describe('QuickOpenModal', () => {
  it('lists the repository files after loading them through the repo scope', async () => {
    renderModal();
    expect(screen.getByText('Loading…')).toBeTruthy();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(rpcTransport.paramsOf('repoListFiles')).toEqual({ root: '/repo' });
    expect(rpcTransport.callsOf('repoListFiles')).toHaveLength(1);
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
    const marks = [...options()[0].querySelectorAll('mark')].map((m) => m.textContent);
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
    rpcTransport.reply('repoListFiles', () => Promise.reject(new Error('repository is not open')));
    const { onOpenFile, onClose } = renderModal();
    await waitFor(() => expect(screen.getByText('repository is not open')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: /By Directory/i }));
    fireEvent.click(screen.getByRole('button', { name: 'All Files' }));
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    expect(screen.getByRole('status').textContent).toBe('repository is not open');
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.queryAllByRole('option')).toHaveLength(0);
    expect(screen.queryByText('Loading…')).toBeNull();
  });

  it('A174: IME confirmation never opens a file or closes until a normal Enter', async () => {
    const { onOpenFile, onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(document.activeElement).toBe(input());
    fireEvent.compositionStart(input());
    fireEvent.keyDown(document.activeElement!, { key: 'Escape', isComposing: true });
    fireEvent.keyDown(document.activeElement!, { key: 'Enter', isComposing: true });
    fireEvent.compositionEnd(input());
    fireEvent.keyDown(document.activeElement!, { key: 'Enter', keyCode: 229 });
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    expect(onOpenFile.mock.calls).toEqual([['/repo', 'README.md']]);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it.each(['MacIntel', 'Win32'])('A165/A166: Ctrl+N and Ctrl+P navigate only on macOS (%s)', async (platform) => {
    const spy = vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);
    try {
      const { onOpenFile, onClose } = renderModal();
      await waitFor(() => expect(options()).toHaveLength(FILES.length));
      expect(document.activeElement).toBe(input());
      const mac = platform === 'MacIntel';
      for (const [key, file] of [
        ['n', 'DiffViewer.tsx'],
        ['p', 'README.md'],
        ['p', 'QuickOpenModal.tsx'],
      ]) {
        expect(fireEvent.keyDown(document.activeElement!, { key, ctrlKey: true })).toBe(!mac);
        expect(activePath()).toContain(mac ? file : 'README.md');
      }
      fireEvent.input(input(), { target: { value: 'zzzz' } });
      for (const key of ['n', 'p', 'Enter'])
        fireEvent.keyDown(document.activeElement!, { key, ctrlKey: key !== 'Enter' });
      expect(screen.queryByRole('option')).toBeNull();
      expect(onOpenFile).not.toHaveBeenCalled();
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });

  const browseShell = async () => {
    const callbacks = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.click(screen.getByRole('button', { name: /By Directory/i }));
    for (const dir of ['web', 'src', 'shell']) fireEvent.click(screen.getByText(dir));
    expect(activePath()).toContain('QuickOpenModal.tsx');
    return callbacks;
  };

  it('A154: All Files clears a directory filter and searches beyond the nested folder', async () => {
    const { onOpenFile, onClose } = await browseShell();
    fireEvent.input(input(), { target: { value: 'README' } });
    expect(screen.getByRole('status').textContent).toBe('No matching items');
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    const all = screen.getByRole('button', { name: 'All Files' });
    all.focus();
    fireEvent.click(all);
    expect(all.getAttribute('aria-pressed')).toBe('true');
    expect(document.activeElement).toBe(input());
    expect(input().value).toBe('');
    expect(options()).toHaveLength(FILES.length);
    fireEvent.input(input(), { target: { value: 'web/src/diff' } });
    expect(activePath()).toContain('DiffViewer.tsx');
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    expect(onOpenFile.mock.calls).toEqual([['/repo', 'web/src/diff/DiffViewer.tsx']]);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(rpcTransport.callsOf('repoListFiles')).toHaveLength(1);
  });

  it('A160: a non-root ancestor resets the filter and shows only its direct children', async () => {
    const { onOpenFile, onClose } = await browseShell();
    fireEvent.input(input(), { target: { value: 'qqq' } });
    const parent = screen.getByRole('button', { name: 'src' });
    expect(parent.title).toBe('web/src');
    parent.focus();
    fireEvent.click(parent);
    expect(document.activeElement).toBe(input());
    expect(input().value).toBe('');
    expect(options().map((o) => o.textContent)).toEqual(['diff1', 'lib1', 'shell1']);
    expect(activePath()).toContain('diff');
    expect(screen.queryByRole('button', { name: 'shell' })).toBeNull();
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('A168: ArrowLeft leaves a directory only for an empty filter and reselects it', async () => {
    const { onOpenFile, onClose } = await browseShell();
    fireEvent.input(input(), { target: { value: 'Quick' } });
    expect(fireEvent.keyDown(document.activeElement!, { key: 'ArrowLeft' })).toBe(true);
    expect(activePath()).toContain('QuickOpenModal.tsx');
    fireEvent.input(input(), { target: { value: '' } });
    expect(fireEvent.keyDown(document.activeElement!, { key: 'ArrowLeft' })).toBe(false);
    expect(options()).toHaveLength(3);
    expect(activePath()).toContain('shell');
    expect(input().getAttribute('aria-activedescendant')).toBe(options()[2].id);
    expect(onOpenFile).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('offers the keyboard hint in the footer', async () => {
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    expect(screen.getByText('Enter to open · Esc to close')).toBeTruthy();
  });

  it('switches to By Directory mode, drills into folders, navigates up, and opens a file', async () => {
    const { onOpenFile, onClose } = renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));

    fireEvent.click(screen.getByRole('button', { name: /By Directory/i }));
    await waitFor(() => expect(options()).toHaveLength(2));
    // Folder `web` (3 files) comes before root `README.md`.
    expect(options()[0].textContent).toContain('web');
    expect(options()[0].textContent).toContain('3');
    expect(options()[1].textContent).toContain('README.md');
    expect(screen.getByText('2 items')).toBeTruthy();

    // Enter drills into `web`, then ArrowRight drills into `web/src`.
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(options()[0].textContent).toContain('src'));
    fireEvent.keyDown(input(), { key: 'ArrowRight' });
    await waitFor(() => expect(options()).toHaveLength(3));
    expect(options().map((o) => o.textContent)).toEqual(['diff1', 'lib1', 'shell1']);

    // Drill into `shell` and open `QuickOpenModal.tsx`.
    fireEvent.keyDown(input(), { key: 'ArrowDown' });
    fireEvent.keyDown(input(), { key: 'ArrowDown' });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(options()).toHaveLength(1));
    expect(options()[0].textContent).toContain('QuickOpenModal.tsx');

    // Backspace when input is empty returns to `web/src` and keeps focus on `shell`.
    fireEvent.keyDown(input(), { key: 'Backspace' });
    await waitFor(() => expect(options()).toHaveLength(3));
    expect(activePath()).toContain('shell');

    // Filter within the current directory (`web/src`).
    fireEvent.input(input(), { target: { value: 'li' } });
    await waitFor(() => expect(options()).toHaveLength(1));
    expect(options()[0].textContent).toContain('lib');
    fireEvent.input(input(), { target: { value: '' } });
    await waitFor(() => expect(options()).toHaveLength(3));

    // Clicking the `..` button steps up to `web` and focuses `src`; breadcrumb `/` jumps to root.
    fireEvent.click(screen.getByRole('button', { name: 'Parent directory' }));
    await waitFor(() => expect(options()).toHaveLength(1));
    expect(activePath()).toContain('src');

    fireEvent.click(screen.getByRole('button', { name: 'Repository root' }));
    await waitFor(() => expect(options()).toHaveLength(2));

    // Drill into `web` -> `src` -> `lib` via click and open `quickOpen.ts`.
    fireEvent.click(options()[0]);
    await waitFor(() => expect(options()[0].textContent).toContain('src'));
    fireEvent.click(options()[0]);
    await waitFor(() => expect(options()).toHaveLength(3));
    fireEvent.click(options()[1]); // `lib`
    await waitFor(() => expect(options()).toHaveLength(1));
    fireEvent.click(options()[0]); // `quickOpen.ts`
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'web/src/lib/quickOpen.ts');
    expect(onClose).toHaveBeenCalled();
  });

  it('enters directory mode when typing a leading slash from an empty search query', async () => {
    renderModal();
    await waitFor(() => expect(options()).toHaveLength(FILES.length));
    fireEvent.input(input(), { target: { value: '/' } });
    await waitFor(() => expect(options()).toHaveLength(2));
    expect(input().value).toBe('');
    expect(screen.getByRole('button', { name: /By Directory/i }).getAttribute('aria-pressed')).toBe('true');
  });
});
