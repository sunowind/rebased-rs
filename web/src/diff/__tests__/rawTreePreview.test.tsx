import { fireEvent, screen, waitFor } from '@testing-library/preact';
import { render } from 'preact';
import { expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    destroy: async () => undefined,
    onCloseRequested: async () => () => undefined,
  }),
}));

it('C04.07: the explicit raw-tree preview has no source editor, local-file link, or write route', async () => {
  installDomShims();
  const root = '/fixture/B/project';
  const path = 'docs/[preview].txt';
  const before = 'a'.repeat(40) + '^{tree}';
  const after = 'b'.repeat(40) + '^{tree}';
  const previous = location.href;
  const title = document.title;
  const container = document.createElement('div');
  container.id = 'app';
  document.body.append(container);
  try {
    history.replaceState(null, '', '/diff.html?' + new URLSearchParams({ repoRoot: root, path, before, after }));
    rpcTransport.reply('diffGetDiff', {
      path,
      binary: false,
      oldTotal: 0,
      newTotal: 1,
      hunks: [{ oldStart: 0, oldLines: 0, newStart: 1, newLines: 1, lines: [{ t: '+', s: 'raw committed B file' }] }],
    });
    await import('../main');
    await waitFor(() => expect(container.querySelector('.diff-body')?.textContent).toContain('raw committed B file'));
    expect(rpcTransport.paramsOf('diffGetDiff')).toEqual({ repoRoot: root, path, before, after, context: 3 });
    expect(screen.queryByRole('button', { name: 'Edit Source' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Reveal in Finder' })).toBeNull();
    fireEvent.keyDown(container.querySelector('.diff-body')!, { key: 'F4' });
    expect(container.querySelector('.cm-editor')).toBeNull();
    for (const method of ['repoReadFile', 'repoWriteFile', 'appOpenInEditor', 'appRevealInFinder']) {
      expect(rpcTransport.callsOf(method)).toHaveLength(0);
    }
  } finally {
    render(null, container);
    container.remove();
    history.replaceState(null, '', previous);
    document.title = title;
    rpcTransport.reset();
  }
});
