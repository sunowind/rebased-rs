// Exercise the real externalTools bridge, stopping before any host launcher.
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { FileViewer } from '../FileViewer';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
installDomShims();

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  rpcTransport.reset();
});

it.each([
  ['binary', 'bin', 'Binary file. No text preview is available.'],
  ['tooLarge', 'txt', 'File is too large to show the contents.'],
  ['raster', 'png', 'image/png'],
] as const)(
  'routes %s actions to the current literal file, ignoring a late same-path read',
  async (kind, ext, notice) => {
    vi.stubGlobal(
      'URL',
      class extends URL {
        static createObjectURL() {
          return 'blob:fixture';
        }
        static revokeObjectURL() {}
      },
    );
    const path = 'assets/[x] 文件.' + ext;
    const a = { root: '/a/project', path };
    const b = { root: '/b/project', path };
    const late = deferred<unknown>();
    const raster = kind === 'raster';
    const read = raster ? 'repoReadFileBytes' : 'repoReadFile';
    const response = raster
      ? { ...b, mime: 'image/png', base64: 'aGk=', size: 2, tooLarge: false }
      : { ...b, kind, content: null, readonly: true, size: kind === 'binary' ? 10 : 5 * 1024 * 1024 };
    rpcTransport.replies({
      [read]: ({ root }: { root: string }) => (root === a.root ? late.promise : response),
      appOpenInEditor: null,
      appRevealInFinder: null,
    });

    const { rerender } = render(<FileViewer {...a} />);
    rerender(<FileViewer {...b} />);
    await screen.findByText(notice);
    await act(async () => {
      late.reject(new Error('missing file in A'));
    });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByText(notice)).toBeTruthy();
    const controls = within(
      document.querySelector<HTMLElement>(raster ? '.file-viewer-toolbar' : '.file-viewer-notice-actions')!,
    );
    fireEvent.click(controls.getByRole('button', { name: 'Open in Editor' }));
    expect(rpcTransport.methods()).toEqual([read, read, 'appOpenInEditor']);
    fireEvent.click(controls.getByRole('button', { name: 'Reveal in Finder' }));
    expect(rpcTransport.methods()).toEqual([read, read, 'appOpenInEditor', 'appRevealInFinder']);
    expect(rpcTransport.calls.map((call) => call.params)).toEqual([a, b, b, b]);
  },
);
