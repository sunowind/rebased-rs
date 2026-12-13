import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { screen, waitFor } from '@testing-library/preact';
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

it('C13.47 renders the actual historical blob sides and does not offer a working-tree editor', async () => {
  installDomShims();
  const root = mkdtempSync(join(tmpdir(), 'rebased-rebase-preview-'));
  const git = (args: string[], input?: string) =>
    execFileSync('git', args, {
      cwd: root,
      encoding: 'utf8',
      input,
      env: {
        PATH: process.env.PATH,
        SystemRoot: process.env.SystemRoot,
        HOME: root,
        GIT_CONFIG_NOSYSTEM: '1',
        GIT_CONFIG_GLOBAL: '/dev/null',
        GIT_ALLOW_PROTOCOL: 'file',
      },
    }).trimEnd();
  const url = location.href;
  const title = document.title;
  const app = document.createElement('div');
  app.id = 'app';
  document.body.append(app);
  try {
    git(['init', '-q', '--template=']);
    const name = 'z/[renamed].txt';
    const oldPath = 'z/old.txt';
    const before = git(['hash-object', '-w', '--stdin'], 'B old historical name\n') + '^{blob}';
    const after = git(['hash-object', '-w', '--stdin'], 'B historical renamed name\n') + '^{blob}';
    const objects = git(['count-objects', '-v']);
    history.replaceState(
      null,
      '',
      '/diff.html?' + new URLSearchParams({ repoRoot: root, path: name, oldPath, before, after }),
    );
    rpcTransport.reply('diffGetDiff', (params: Record<string, unknown>) => {
      expect(params).toEqual({ repoRoot: root, path: name, before, after, context: 3 });
      return {
        path: name,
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
              { t: '-', s: git(['cat-file', 'blob', before]) },
              { t: '+', s: git(['cat-file', 'blob', after]) },
            ],
          },
        ],
      };
    });
    await import('../main');
    await waitFor(() => {
      expect(app.querySelector('.diff-body')?.textContent).toContain('B old historical name');
      expect(app.querySelector('.diff-body')?.textContent).toContain('B historical renamed name');
    });
    expect(app.querySelector('.diff-title')?.getAttribute('title')).toContain(oldPath + ' → ' + name);
    expect(screen.queryByRole('button', { name: 'Edit Source' })).toBeNull();
    expect(rpcTransport.callsOf('repoWriteFile')).toHaveLength(0);
    expect(rpcTransport.callsOf('appOpenInEditor')).toHaveLength(0);
    expect(rpcTransport.callsOf('appRevealInFinder')).toHaveLength(0);
    expect(git(['count-objects', '-v'])).toBe(objects);
  } finally {
    render(null, app);
    app.remove();
    history.replaceState(null, '', url);
    document.title = title;
    rpcTransport.reset();
    rmSync(root, { recursive: true, force: true });
  }
});
