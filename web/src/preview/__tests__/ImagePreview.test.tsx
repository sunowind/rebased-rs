// Image / SVG preview: the Blob URL of `repo.readFileBytes`, its revoke on unmount, the oversized
// fallback, the SVG buffer override and the metadata bar of the zoomable canvas.

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ImagePreview } from '../ImagePreview';

const transport = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('../../lib/rpc', async () => {
  const base = (await import('../../test/rpcMock')).rpcModule();
  const commands = new Proxy({}, { get: (_t, prop) => (params?: unknown) => transport.invoke(prop, params) });
  return { ...base, commands, persisted: (_k: string, def: unknown) => def, persist: () => undefined };
});

const tools = vi.hoisted(() => ({ openInEditor: vi.fn(), revealInFinder: vi.fn() }));
vi.mock('../../lib/externalTools', () => tools);

const invokeMock = transport.invoke;
const urlApi = { create: vi.fn(), revoke: vi.fn() };

beforeEach(() => {
  invokeMock.mockReset();
  tools.openInEditor.mockReset();
  tools.revealInFinder.mockReset();
  let n = 0;
  urlApi.create.mockReset();
  urlApi.revoke.mockReset();
  urlApi.create.mockImplementation(() => `blob:mock-${++n}`);
  URL.createObjectURL = urlApi.create as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = urlApi.revoke as unknown as typeof URL.revokeObjectURL;
});

afterEach(cleanup);

const bytes = (extra: Record<string, unknown> = {}) => ({
  root: '/repo',
  path: 'assets/logo.png',
  base64: 'aGk=',
  size: 2048,
  mime: 'image/png',
  tooLarge: false,
  ...extra,
});

describe('ImagePreview', () => {
  it('renders the raw bytes as a Blob URL image and revokes it on unmount', async () => {
    invokeMock.mockResolvedValue(bytes());
    const { unmount } = render(<ImagePreview root="/repo" path="assets/logo.png" />);

    await waitFor(() => expect(document.querySelector('.preview-image-canvas img')).not.toBeNull());
    expect(invokeMock).toHaveBeenCalledWith('repoReadFileBytes', {
      root: '/repo',
      path: 'assets/logo.png',
      rev: undefined,
    });
    const img = document.querySelector<HTMLImageElement>('.preview-image-canvas img')!;
    expect(img.getAttribute('src')).toBe('blob:mock-1');
    expect(img.getAttribute('alt')).toBe('assets/logo.png');
    // Metadata bar: size and MIME before the natural size is known.
    expect(document.querySelector('.preview-image-meta')?.textContent).toContain('2.0 KB');
    expect(document.querySelector('.preview-image-meta')?.textContent).toContain('image/png');

    unmount();
    expect(urlApi.revoke).toHaveBeenCalledWith('blob:mock-1');
  });

  it('shows the pixel size once the image is loaded and zooms into the lightbox', async () => {
    invokeMock.mockResolvedValue(bytes());
    render(<ImagePreview root="/repo" path="assets/logo.png" />);
    await waitFor(() => expect(document.querySelector('.preview-image-canvas img')).not.toBeNull());

    const img = document.querySelector<HTMLImageElement>('.preview-image-canvas img')!;
    Object.defineProperty(img, 'naturalWidth', { value: 640 });
    Object.defineProperty(img, 'naturalHeight', { value: 480 });
    fireEvent.load(img);
    await waitFor(() => expect(document.querySelector('.preview-image-meta')?.textContent).toContain('640 × 480 px'));

    fireEvent.click(screen.getByRole('button', { name: 'Zoom' }));
    expect(screen.getByRole('dialog')).toBeTruthy();
    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });

  it('offers the external-editor fallbacks for an oversized image', async () => {
    invokeMock.mockResolvedValue(bytes({ base64: null, size: 12 * 1024 * 1024, tooLarge: true }));
    render(<ImagePreview root="/repo" path="assets/logo.png" />);

    await waitFor(() => expect(screen.getByText('This image is too large to preview.')).toBeTruthy());
    expect(screen.getByText('12 MB', { exact: false })).toBeTruthy();
    expect(document.querySelector('.preview-image-canvas')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Open in Editor' }));
    expect(tools.openInEditor).toHaveBeenCalledWith({ root: '/repo', path: 'assets/logo.png' });
    fireEvent.click(screen.getByRole('button', { name: 'Reveal in Finder' }));
    expect(tools.revealInFinder).toHaveBeenCalledWith({ root: '/repo', path: 'assets/logo.png' });
  });

  it('hides the external-editor fallbacks for a revision snapshot', async () => {
    invokeMock.mockResolvedValue(bytes({ base64: null, size: 11 * 1024 * 1024, tooLarge: true }));
    render(<ImagePreview root="/repo" path="assets/logo.png" rev="abc1234" />);
    await waitFor(() => expect(screen.getByText('This image is too large to preview.')).toBeTruthy());
    expect(screen.queryByRole('button', { name: 'Open in Editor' })).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith('repoReadFileBytes', {
      root: '/repo',
      path: 'assets/logo.png',
      rev: 'abc1234',
    });
  });

  it('renders an edited SVG buffer without a host round trip', async () => {
    render(
      <ImagePreview
        root="/repo"
        path="assets/icon.svg"
        contentOverride={'<svg xmlns="http://www.w3.org/2000/svg"/>'}
        rev="HEAD"
      />,
    );
    await waitFor(() => expect(document.querySelector('.preview-image-canvas img')).not.toBeNull());
    expect(invokeMock).not.toHaveBeenCalled();
    expect(document.querySelector<HTMLImageElement>('.preview-image-canvas img')!.getAttribute('src')).toBe(
      'blob:mock-1',
    );
  });

  it('reports a read error instead of an empty canvas', async () => {
    invokeMock.mockRejectedValue(new Error('file not found: assets/logo.png'));
    render(<ImagePreview root="/repo" path="assets/logo.png" />);
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('file not found: assets/logo.png'));
    expect(screen.getByText('Cannot show this image.')).toBeTruthy();
  });
});
