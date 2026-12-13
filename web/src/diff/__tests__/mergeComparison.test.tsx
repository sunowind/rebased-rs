import { fireEvent, screen, waitFor } from '@testing-library/preact';
import { render } from 'preact';
import { expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => undefined }),
}));

it('opens a standalone Merge snapshot read-only and keeps the same panes when expanding context', async () => {
  installDomShims();
  const params = { repoRoot: '/owner', path: 'draft.md', before: 'MERGE:2', after: 'MERGE:RESULT' };
  const initial = location.href;
  const title = document.title;
  const host = document.createElement('div');
  host.id = 'app';
  document.body.append(host);
  try {
    history.replaceState(null, '', '/diff.html?' + new URLSearchParams(params));
    rpcTransport.reply('diffGetDiff', {
      path: params.path,
      binary: false,
      oldTotal: 1,
      newTotal: 1,
      hunks: [
        {
          oldStart: 1,
          oldLines: 1,
          newStart: 1,
          newLines: 1,
          lines: [
            { t: '-', s: 'pinned-left' },
            { t: '+', s: 'live-result' },
          ],
        },
      ],
    });
    await import('../main');
    await waitFor(() => expect(host.querySelector('.diff-body')?.textContent).toContain('live-result'));
    expect(host.querySelector('.diff-body')?.textContent).toContain('pinned-left');
    expect(rpcTransport.paramsOf('diffGetDiff')).toEqual({ ...params, context: 3 });
    expect(screen.queryByRole('button', { name: /Edit|Save|Preview|Apply|Reveal in Finder/ })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Collapse Unchanged Fragments' }));
    await waitFor(() => expect(rpcTransport.callsOf('diffGetDiff')).toHaveLength(2));
    expect(rpcTransport.paramsOf('diffGetDiff')).toMatchObject(params);
    expect(Number(rpcTransport.paramsOf('diffGetDiff').context)).toBeGreaterThan(3);
    expect(rpcTransport.callsOf('repoReadFile')).toHaveLength(0);
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
  } finally {
    render(null, host);
    host.remove();
    history.replaceState(null, '', initial);
    document.title = title;
    rpcTransport.reset();
  }
});
