import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { render as mount } from 'preact';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { persisted } from '../../lib/rpc';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import type { DiffLine, FileDiffResult } from '../../types/bindings';
import { DiffViewer, HUNK_NAV_EVENT } from '../DiffViewer';

const destroy = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ destroy, onCloseRequested: async () => () => undefined }),
}));

installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
});

const params = { repoRoot: '/owner', path: 'three.txt', before: 'HEAD', after: 'WORKTREE' };
const button = (name: string) => screen.getByRole<HTMLButtonElement>('button', { name });
function threeChanges(context: number): FileDiffResult {
  const spans =
    context === 3
      ? [
          [1, 4],
          [10, 16],
          [22, 25],
        ]
      : [[1, 25]];
  const hunks = spans.map(([start, end]) => {
    const lines: DiffLine[] = [];
    for (let i = start; i <= end; i++) {
      if ([1, 13, 25].includes(i)) lines.push({ t: '-', s: 'old-' + i }, { t: '+', s: 'new-' + i });
      else lines.push({ t: ' ', s: 'unchanged-' + i });
    }
    const size = end - start + 1;
    return { oldStart: start, newStart: start, oldLines: size, newLines: size, lines };
  });
  return { path: params.path, binary: false, oldTotal: 25, newTotal: 25, hunks };
}

it('routes one F7 per step across three differences and lets the Viewer popup own Escape', async () => {
  const initial = location.href;
  const title = document.title;
  const host = document.createElement('div');
  host.id = 'app';
  document.body.append(host);
  const nav = vi.fn();
  window.addEventListener(HUNK_NAV_EVENT, nav);
  try {
    history.replaceState(null, '', '/diff.html?' + new URLSearchParams(params));
    rpcTransport.reply('diffGetDiff', (p: Record<string, unknown>) => threeChanges(Number(p.context)));
    await act(async () => {
      await import('../main');
    });
    await screen.findByText('3 differences');
    expect(rpcTransport.paramsOf('diffGetDiff')).toEqual({ ...params, context: 3 });
    const body = host.querySelector('.diff-body')!;
    const next = button('Next Difference');
    const prev = button('Previous Difference');
    expect(prev.disabled).toBe(true);
    expect(host.querySelector('.diff-row.current')).toBeNull();
    const step = async (line: number, shiftKey = false) => {
      nav.mockClear();
      expect(fireEvent.keyDown(body, { key: 'F7', shiftKey })).toBe(false);
      expect(nav).toHaveBeenCalledTimes(1);
      await waitFor(() =>
        expect(host.querySelector<HTMLElement>('.diff-row.current')?.dataset.block).toBe(
          String([1, 13, 25].indexOf(line)),
        ),
      );
      expect(host.querySelectorAll('.diff-row.current')).toHaveLength(1);
      expect(host.querySelector('.diff-row.current')?.textContent).toContain('new-' + line);
      expect(prev.disabled).toBe(line === 1);
      expect(next.disabled).toBe(line === 25);
    };
    for (const line of [1, 13, 25, 25]) await step(line);
    for (const line of [13, 1, 1]) await step(line, true);
    nav.mockClear();
    for (const modifiers of [{ ctrlKey: true }, { altKey: true }, { metaKey: true }]) {
      fireEvent.keyDown(body, { key: 'F7', ...modifiers });
    }
    fireEvent.click(button('Viewer'));
    const menu = screen.getByRole('menu');
    fireEvent.keyDown(menu, { key: 'F7' });
    fireEvent.keyDown(menu, { key: 'F7', shiftKey: true });
    expect(nav).not.toHaveBeenCalled();
    fireEvent.keyDown(menu, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(destroy).not.toHaveBeenCalled();
    expect(host.querySelector<HTMLElement>('.diff-row.current')?.dataset.block).toBe('0');
    fireEvent.keyDown(body, { key: 'Escape' });
    expect(destroy).toHaveBeenCalledTimes(1);
    expect(rpcTransport.methods().filter((m) => m !== 'appGetState')).toEqual(['diffGetDiff']);
  } finally {
    window.removeEventListener(HUNK_NAV_EVENT, nav);
    mount(null, host);
    host.remove();
    history.replaceState(null, '', initial);
    document.title = title;
  }
});

it('restores collapsed gaps after temporary expansion, without changing the saved preference on gap click', async () => {
  const fetchDiff = vi.fn(async (context: number) => threeChanges(context));
  const open = () => render(<DiffViewer path={params.path} fetchDiff={fetchDiff} />);
  const { unmount } = open();
  const toggle = () => button('Collapse Unchanged Fragments');
  async function check(collapsed: boolean) {
    await waitFor(() => expect(document.querySelectorAll('.diff-gap')).toHaveLength(collapsed ? 2 : 0));
    expect(document.querySelector('.diff-body')?.textContent?.includes('unchanged-7')).toBe(!collapsed);
    expect(toggle().getAttribute('aria-pressed')).toBe(String(collapsed));
    expect(screen.getByText('3 differences')).toBeTruthy();
  }
  await check(true);
  fireEvent.click(toggle());
  await check(false);
  expect(persisted('diff.collapse', null)).toBe(false);
  fireEvent.click(toggle());
  await check(true);
  expect(persisted('diff.collapse', null)).toBe(true);
  fireEvent.click(screen.getAllByRole('button', { name: 'Expand' })[0]);
  await check(false);
  expect(persisted('diff.collapse', null)).toBe(true);
  fireEvent.click(toggle());
  await check(true);
  expect(fetchDiff.mock.calls.map(([size]) => size)).toEqual([3, 1_000_000, 3, 1_000_000, 3]);
  fireEvent.click(toggle());
  await check(false);
  unmount();
  open();
  await check(false);
  expect(rpcTransport.methods()).toEqual([]);
});
