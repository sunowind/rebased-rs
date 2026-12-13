// Standalone blame view (web/src/diff/BlameView.tsx): the annotation gutter (author / date / short
// hash per commit change, age buckets), the line numbers and code text, the click on an annotation
// that links the commit back to the log, the uncommitted (all-zero hash) lines, the colors view
// option, the missing-content state and the external-tool / built-in-viewer entries.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BlameLine } from '../../types/bindings';
import { rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { closePopup } from '../../lib/menu';
import { BlameView } from '../BlameView';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const ZERO = '0'.repeat(40);
const HASH_A = 'a'.repeat(40);
const HASH_B = 'b'.repeat(40);

const blameLine = (line: number, extra: Partial<BlameLine> = {}): BlameLine => ({
  line,
  hash: HASH_A,
  author: 'Jane Doe',
  authorTime: 1_700_000_000,
  summary: 'Fix the login flow',
  filename: 'notes.txt',
  ...extra,
});

const lines: BlameLine[] = [
  blameLine(0),
  blameLine(1),
  blameLine(2, { hash: HASH_B, author: 'John Roe', authorTime: 1_600_000_000, summary: 'Initial import' }),
  blameLine(3, { hash: HASH_B, author: 'John Roe', authorTime: 1_600_000_000, summary: 'Initial import' }),
  blameLine(4, { hash: ZERO, author: 'Not Committed Yet', authorTime: 1_700_000_500, summary: 'uncommitted' }),
];

const content = 'line one\nline two\nline three\nline four\nline five';

const annotations = () => [...document.querySelectorAll<HTMLElement>('.annotate')];
const rows = () => [...document.querySelectorAll<HTMLElement>('.blame-row')];

const renderBlame = (props: Partial<Parameters<typeof BlameView>[0]> = {}) =>
  render(<BlameView path="notes.unknownext" lines={lines} content={content} {...props} />);

beforeEach(() => {
  rpcTransport.reset();
});

afterEach(() => {
  closePopup();
  cleanup();
});

describe('BlameView annotations', () => {
  it('renders the annotations, line numbers and code of every line', () => {
    renderBlame();
    expect(rows()).toHaveLength(5);
    expect(document.querySelectorAll('.blame-row .ln')).toHaveLength(5);
    expect(rows()[0].querySelector('.code')?.textContent).toBe('line one');
    expect(rows()[4].querySelector('.code')?.textContent).toBe('line five');
    expect(rows()[0].querySelector('.ln')?.textContent).toBe('1');
  });

  it('shows the annotation only on the first line of a commit', () => {
    renderBlame();
    expect(annotations()[0].textContent).toContain('Jane');
    expect(annotations()[0].textContent).toContain(HASH_A.slice(0, 8));
    // The second line is still by the same commit: the gutter cell stays empty.
    expect(annotations()[1].textContent?.trim()).toBe('');
    expect(annotations()[2].textContent).toContain('John');
    expect(annotations()[3].textContent?.trim()).toBe('');
  });

  it('keeps the commit summary in the annotation tooltip', () => {
    renderBlame();
    expect(annotations()[0].getAttribute('data-tip')).toBe(`Fix the login flow (Jane Doe, ${HASH_A.slice(0, 8)})`);
  });

  it('reports the commit of a clicked annotation', () => {
    const onSelectCommit = vi.fn();
    renderBlame({ onSelectCommit });
    fireEvent.click(annotations()[0]);
    expect(onSelectCommit).toHaveBeenCalledWith(HASH_A);
    fireEvent.click(annotations()[2]);
    expect(onSelectCommit).toHaveBeenLastCalledWith(HASH_B);
  });

  it('does not link uncommitted (all-zero hash) lines', () => {
    const onSelectCommit = vi.fn();
    renderBlame({ onSelectCommit });
    const uncommitted = rows()[4];
    expect(uncommitted.classList.contains('uncommitted')).toBe(true);
    const cell = uncommitted.querySelector('.annotate')!;
    expect(cell.tagName).toBe('SPAN');
    fireEvent.click(cell);
    expect(onSelectCommit).not.toHaveBeenCalled();
  });

  it('colors the annotations by commit age or by author', async () => {
    renderBlame();
    // Order: the three distinct author times are spread over the eight age buckets.
    expect(annotations()[0].className).toContain('age-2');
    expect(annotations()[2].className).toContain('age-5');
    // Uncommitted lines carry no age color at all.
    expect(annotations()[4].className).not.toContain('age-');

    fireEvent.click(screen.getByRole('button', { name: 'View Options…' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Author' }));
    // By author: each author gets its own bucket regardless of age.
    await waitFor(() => expect(annotations()[0].className).toContain('age-0'));
    expect(annotations()[2].className).toContain('age-3');

    fireEvent.click(screen.getByRole('button', { name: 'View Options…' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Hide' }));
    await waitFor(() => expect(document.querySelector('.annotate.age-0')).toBeNull());
    // The gutter keeps its text, only the age tint is gone.
    expect(document.querySelectorAll('.annotate')).toHaveLength(5);

    fireEvent.click(screen.getByRole('button', { name: 'View Options…' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Order' }));
    expect(annotations()[0].className).toContain('age-2');
    expect(annotations()[2].className).toContain('age-5');
    expect(annotations()[4].className).not.toContain('age-');
    fireEvent.click(screen.getByRole('button', { name: 'View Options…' }));
    const checked = screen.getAllByRole('menuitem').filter((item) => item.querySelector('.menu-icon > *'));
    expect(checked.map((item) => item.textContent)).toEqual(['Order']);
  });

  it('uses current coordinates locally but the owning commit’s path and line for remote blame', () => {
    const root = '/b/project';
    const path = 'src/[x] 文件.txt';
    const filename = 'old/then.txt ';
    const history = lines.map((l) => (l.line === 2 ? { ...l, filename, originalLine: 0 } : l));
    const onOpenFile = vi.fn();
    renderBlame({ repoRoot: root, path, lines: history, onOpenFile });
    const local = { root, path, line: 3 };
    const remote = { root, path: filename, hash: HASH_B, line: 1 };
    const actions = [
      ['Open in Editor at Line 3', 'appOpenInEditor', local],
      ['Reveal in Finder', 'appRevealInFinder', local],
      ['Open in Terminal', 'appOpenInTerminal', local],
      ['Open Remote in Browser', 'appOpenRemoteInBrowser', remote],
    ] as const;
    for (const [name, method, target] of actions) {
      rpcTransport.reply(method, null);
      fireEvent.contextMenu(rows()[2].querySelector('.code')!);
      fireEvent.click(screen.getByRole('menuitem', { name }));
      expect(rpcTransport.paramsOf(method)).toEqual(target);
    }
    fireEvent.contextMenu(rows()[4]);
    expect(screen.queryByRole('menuitem', { name: 'Open Remote in Browser' })).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(rpcTransport.methods()).toEqual(actions.map(([, method]) => method));
    expect(onOpenFile).not.toHaveBeenCalled();
  });

  it('dismisses the stale line menu when the same path switches repositories', () => {
    const { rerender } = renderBlame({ repoRoot: '/a/project' });
    fireEvent.contextMenu(rows()[2]);
    expect(screen.getByRole('menuitem', { name: 'Open in Editor at Line 3' })).toBeTruthy();
    rerender(<BlameView path="notes.unknownext" lines={lines} content={content} repoRoot="/b/project" />);
    expect(screen.queryByRole('menuitem')).toBeNull();
    expect(rpcTransport.calls).toEqual([]);
  });

  it('opens the file in the built-in viewer from the toolbar', () => {
    const onOpenFile = vi.fn();
    renderBlame({ repoRoot: '/repo', onOpenFile });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Source' }));
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'notes.unknownext');
  });

  it('offers Edit Source at the clicked line in the row context menu', async () => {
    const onOpenFile = vi.fn();
    renderBlame({ repoRoot: '/repo', onOpenFile });
    fireEvent.contextMenu(rows()[2]);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Edit Source' }));
    expect(onOpenFile).toHaveBeenCalledWith('/repo', 'notes.unknownext', 3);
  });

  it('shows the file path in the title and the missing-content hint', () => {
    const { unmount } = renderBlame();
    expect(document.querySelector('.diff-title')?.textContent).toContain('notes.unknownext');
    unmount();

    render(<BlameView path="notes.unknownext" lines={[]} content={null} />);
    expect(screen.getByText('File content is unavailable.')).toBeTruthy();
  });

  it('renders an empty content string as one empty line without rows', () => {
    render(<BlameView path="notes.unknownext" lines={[]} content="" />);
    expect(screen.queryByText('File content is unavailable.')).toBeNull();
    expect(rows()).toHaveLength(0);
  });
});
