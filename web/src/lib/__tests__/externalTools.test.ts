import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { MenuEntry, MenuItem } from '../menu';

// The host bridges these actions over `app_*` commands; the transport itself is out of scope here,
// so the test asserts exactly which typed command + params the webview sends (the host validates them again).
import { rpcTransport } from '../../test/rpcMock';

vi.mock('../rpc', async () => (await import('../../test/rpcMock')).rpcModule());

import {
  externalToolEntries,
  openInEditor,
  openInTerminal,
  openRemoteInBrowser,
  revealInFinder,
} from '../externalTools';

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.replies({
    appOpenInEditor: null,
    appRevealInFinder: null,
    appOpenInTerminal: null,
    appOpenRemoteInBrowser: null,
  });
});

/** The entry list is a `MenuEntry[]`; these helpers keep the label / action assertions strict. */
const labels = (entries: MenuEntry[]) => entries.map((e) => (e as MenuItem).label);
const item = (entries: MenuEntry[], label: string): MenuItem => {
  const found = entries.find((e) => (e as MenuItem).label === label) as MenuItem | undefined;
  if (!found) throw new Error(`no menu entry labelled '${label}'`);
  return found;
};

describe('openInEditor / revealInFinder / openInTerminal / openRemoteInBrowser', () => {
  it('forwards only the parameters each action needs', () => {
    openInEditor({ root: '/repo' });
    expect(rpcTransport.paramsOf('appOpenInEditor')).toEqual({ root: '/repo' });

    openInEditor({ root: '/repo', path: 'web/src/shell/App.tsx', line: 12 });
    expect(rpcTransport.paramsOf('appOpenInEditor')).toEqual({
      root: '/repo',
      path: 'web/src/shell/App.tsx',
      line: 12,
    });

    // Line 1 must survive (a truthiness check would silently drop it).
    openInEditor({ root: '/repo', path: 'README.md', line: 1 });
    expect(rpcTransport.paramsOf('appOpenInEditor')).toEqual({ root: '/repo', path: 'README.md', line: 1 });

    openRemoteInBrowser({ root: '/repo', hash: '0123456789abcdef', remote: 'upstream' });
    expect(rpcTransport.paramsOf('appOpenRemoteInBrowser')).toEqual({
      root: '/repo',
      hash: '0123456789abcdef',
      remote: 'upstream',
    });

    expect(rpcTransport.calls).toHaveLength(4);
  });

  it('dispatches the three local tools to their own methods', () => {
    revealInFinder({ root: '/repo', path: 'docs' });
    expect(rpcTransport.paramsOf('appRevealInFinder')).toEqual({ root: '/repo', path: 'docs' });

    openInTerminal({ root: '/repo' });
    expect(rpcTransport.paramsOf('appOpenInTerminal')).toEqual({ root: '/repo' });
    expect(rpcTransport.calls).toHaveLength(2);
  });
});

describe('externalToolEntries', () => {
  it('builds the four workbench entries in order, with their icons', () => {
    const entries = externalToolEntries({ root: '/repo' });
    expect(labels(entries)).toEqual([
      'Open in Editor',
      'Reveal in Finder',
      'Open in Terminal',
      'Open Remote in Browser',
    ]);
    expect(entries.map((e) => (e as MenuItem).icon)).toEqual([
      'general/edit',
      'nodes/folder',
      'toolwindows/run',
      'toolwindows/web',
    ]);
  });

  it('names the line in the editor entry and lets the caller override it', () => {
    expect(labels(externalToolEntries({ root: '/repo', path: 'a.ts', line: 42 }))[0]).toBe('Open in Editor at Line 42');

    const entries = externalToolEntries({ root: '/repo', path: 'a.ts', line: 42 }, { line: 7 });
    expect(labels(entries)[0]).toBe('Open in Editor at Line 7');
    item(entries, 'Open in Editor at Line 7').action?.();
    expect(rpcTransport.paramsOf('appOpenInEditor')).toEqual({ root: '/repo', path: 'a.ts', line: 7 });
  });

  it('hides the remote entry when there is no commit / remote context', () => {
    expect(labels(externalToolEntries({ root: '/repo' }, { remote: false }))).toEqual([
      'Open in Editor',
      'Reveal in Finder',
      'Open in Terminal',
    ]);
    expect(labels(externalToolEntries({ root: '/repo' }, { remote: true }))).toHaveLength(4);
  });

  it('dispatches each entry with the target it was built from', () => {
    const target = { root: '/worktrees/feature', path: 'lib.rs', line: 3, hash: 'abcdef1234', remote: 'origin' };
    const entries = externalToolEntries(target);

    // Every entry forwards only the fields that action accepts.
    item(entries, 'Open in Editor at Line 3').action?.();
    expect(rpcTransport.paramsOf('appOpenInEditor')).toEqual({ root: target.root, path: 'lib.rs', line: 3 });

    item(entries, 'Reveal in Finder').action?.();
    expect(rpcTransport.paramsOf('appRevealInFinder')).toEqual({ root: target.root, path: 'lib.rs', line: 3 });

    item(entries, 'Open in Terminal').action?.();
    expect(rpcTransport.paramsOf('appOpenInTerminal')).toEqual({ root: target.root, path: 'lib.rs', line: 3 });

    item(entries, 'Open Remote in Browser').action?.();
    expect(rpcTransport.paramsOf('appOpenRemoteInBrowser')).toEqual({
      root: target.root,
      path: 'lib.rs',
      line: 3,
      hash: 'abcdef1234',
      remote: 'origin',
    });

    expect(rpcTransport.calls).toHaveLength(4);
  });
});
