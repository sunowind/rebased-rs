import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { MenuEntry, MenuItem } from '../menu';

// The host bridges these actions over `app.*` RPCs; the transport itself is out of scope here, so the
// test asserts exactly which method + params the webview sends (the host validates them again).
vi.mock('../rpc', () => ({ send: vi.fn() }));

import { externalToolEntries, openInEditor, openInTerminal, openRemoteInBrowser, revealInFinder } from '../externalTools';
import { send } from '../rpc';

const sendMock = vi.mocked(send);

beforeEach(() => {
  sendMock.mockClear();
});

/** The entry list is a `MenuEntry[]`; these helpers keep the label / action assertions strict. */
const labels = (entries: MenuEntry[]) => entries.map(e => (e as MenuItem).label);
const item = (entries: MenuEntry[], label: string): MenuItem => {
  const found = entries.find(e => (e as MenuItem).label === label) as MenuItem | undefined;
  if (!found) throw new Error(`no menu entry labelled '${label}'`);
  return found;
};

describe('openInEditor / revealInFinder / openInTerminal / openRemoteInBrowser', () => {
  it('forwards only the parameters each action needs', () => {
    openInEditor({ root: '/repo' });
    expect(sendMock).toHaveBeenLastCalledWith('openInEditor', { root: '/repo' });

    openInEditor({ root: '/repo', path: 'web/src/shell/App.tsx', line: 12 });
    expect(sendMock).toHaveBeenLastCalledWith('openInEditor', { root: '/repo', path: 'web/src/shell/App.tsx', line: 12 });

    // Line 1 must survive (a truthiness check would silently drop it).
    openInEditor({ root: '/repo', path: 'README.md', line: 1 });
    expect(sendMock).toHaveBeenLastCalledWith('openInEditor', { root: '/repo', path: 'README.md', line: 1 });

    openRemoteInBrowser({ root: '/repo', hash: '0123456789abcdef', remote: 'upstream' });
    expect(sendMock).toHaveBeenLastCalledWith('openRemoteInBrowser', { root: '/repo', hash: '0123456789abcdef', remote: 'upstream' });

    expect(sendMock).toHaveBeenCalledTimes(4);
  });

  it('dispatches the three local tools to their own methods', () => {
    revealInFinder({ root: '/repo', path: 'docs' });
    expect(sendMock).toHaveBeenLastCalledWith('revealInFinder', { root: '/repo', path: 'docs' });

    openInTerminal({ root: '/repo' });
    expect(sendMock).toHaveBeenLastCalledWith('openInTerminal', { root: '/repo' });
    expect(sendMock).toHaveBeenCalledTimes(2);
  });
});

describe('externalToolEntries', () => {
  it('builds the four workbench entries in order, with their icons', () => {
    const entries = externalToolEntries({ root: '/repo' });
    expect(labels(entries)).toEqual(['Open in Editor', 'Reveal in Finder', 'Open in Terminal', 'Open Remote in Browser']);
    expect(entries.map(e => (e as MenuItem).icon)).toEqual(['general/edit', 'nodes/folder', 'toolwindows/run', 'toolwindows/web']);
  });

  it('names the line in the editor entry and lets the caller override it', () => {
    expect(labels(externalToolEntries({ root: '/repo', path: 'a.ts', line: 42 }))[0]).toBe('Open in Editor at Line 42');

    const entries = externalToolEntries({ root: '/repo', path: 'a.ts', line: 42 }, { line: 7 });
    expect(labels(entries)[0]).toBe('Open in Editor at Line 7');
    item(entries, 'Open in Editor at Line 7').action?.();
    expect(sendMock).toHaveBeenLastCalledWith('openInEditor', { root: '/repo', path: 'a.ts', line: 7 });
  });

  it('hides the remote entry when there is no commit / remote context', () => {
    expect(labels(externalToolEntries({ root: '/repo' }, { remote: false }))).toEqual(['Open in Editor', 'Reveal in Finder', 'Open in Terminal']);
    expect(labels(externalToolEntries({ root: '/repo' }, { remote: true }))).toHaveLength(4);
  });

  it('dispatches each entry with the target it was built from', () => {
    const target = { root: '/worktrees/feature', path: 'lib.rs', line: 3, hash: 'abcdef1234', remote: 'origin' };
    const entries = externalToolEntries(target);

    // Every entry forwards the whole target; the host picks the fields each tool needs.
    item(entries, 'Open in Editor at Line 3').action?.();
    expect(sendMock).toHaveBeenLastCalledWith('openInEditor', expect.objectContaining({ root: target.root, path: 'lib.rs', line: 3 }));

    item(entries, 'Reveal in Finder').action?.();
    expect(sendMock).toHaveBeenLastCalledWith('revealInFinder', expect.objectContaining({ root: target.root }));

    item(entries, 'Open in Terminal').action?.();
    expect(sendMock).toHaveBeenLastCalledWith('openInTerminal', expect.objectContaining({ root: target.root }));

    item(entries, 'Open Remote in Browser').action?.();
    expect(sendMock).toHaveBeenLastCalledWith('openRemoteInBrowser', { root: target.root, path: 'lib.rs', line: 3, hash: 'abcdef1234', remote: 'origin' });

    expect(sendMock).toHaveBeenCalledTimes(4);
  });
});
