// Image / SVG preview: one `<img>` over a Blob URL of the raw bytes, a compact metadata bar and
// click-to-zoom. Raster images are never decoded as text; an SVG is rendered from the current
// editor buffer when the viewer hands one over, so unsaved edits show up without an extra RPC.
//
// The Blob URL lifetime is owned by the effect below: it is revoked on unmount and whenever the
// file / revision / override changes.

import { useEffect, useRef, useState } from 'preact/hooks';
import { Button } from '../lib/components';
import { openInEditor, revealInFinder } from '../lib/externalTools';
import { t } from '../lib/l10n';
import { commands } from '../lib/rpc';
import { Lightbox } from './Lightbox';
import { base64ToBlobUrl } from './mediaKind';
import { errorText, formatBytes } from './format';

export interface ImagePreviewProps {
  root: string;
  path: string;
  /** Historical revision of a read-only snapshot; empty / undefined for the working tree. */
  rev?: string;
  /** Live text of an SVG buffer (the editor's current document), rendered instead of the RPC read. */
  contentOverride?: string;
  /** MIME of the override payload; defaults to `image/svg+xml`. */
  mimeOverride?: string;
}

type ImageState =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'tooLarge'; size: number; mime: string | null }
  | { status: 'ready'; url: string; size: number; mime: string | null; width?: number; height?: number };

export function ImagePreview({ root, path, rev, contentOverride, mimeOverride }: ImagePreviewProps) {
  const [state, setState] = useState<ImageState>({ status: 'loading' });
  const [zoomTrigger, setZoomTrigger] = useState<HTMLButtonElement | null>(null);
  const caption = rev ? `${path} @ ${rev}` : path;
  /** The URL of the current state, revoked when it is replaced (see `apply`). */
  const urlRef = useRef<string | undefined>(undefined);

  const apply = (next: ImageState) => {
    const prev = urlRef.current;
    const nextUrl = next.status === 'ready' ? next.url : undefined;
    urlRef.current = nextUrl;
    setState(next);
    if (prev && prev !== nextUrl) URL.revokeObjectURL(prev);
  };

  useEffect(() => {
    let live = true;
    setZoomTrigger(null);
    setState({ status: 'loading' });
    if (contentOverride !== undefined) {
      // An edited SVG: render the buffer as-is, no round trip to the host.
      const mime = mimeOverride ?? 'image/svg+xml';
      const blob = new Blob([contentOverride], { type: mime });
      const url = URL.createObjectURL(blob);
      apply({ status: 'ready', url, size: blob.size, mime });
      return () => {
        live = false;
        URL.revokeObjectURL(url);
        if (urlRef.current === url) urlRef.current = undefined;
      };
    }
    void commands
      .repoReadFileBytes({ root, path, rev: rev || undefined })
      .then((res) => {
        if (!live) return;
        if (res.tooLarge) {
          apply({ status: 'tooLarge', size: res.size, mime: res.mime });
          return;
        }
        if (!res.base64) {
          apply({ status: 'error', message: t('No image data is available for this file.') });
          return;
        }
        const mime = res.mime ?? 'application/octet-stream';
        apply({ status: 'ready', url: base64ToBlobUrl(res.base64, mime), size: res.size, mime });
      })
      .catch((e: unknown) => {
        if (live) apply({ status: 'error', message: errorText(e) });
      });
    return () => {
      live = false;
    };
    // The payload identity is what re-reads; the state swap keeps the Blob URL lifetime below.
  }, [root, path, rev, contentOverride, mimeOverride]);

  // Last owner of the shown URL: nothing outlives the component.
  useEffect(
    () => () => {
      if (urlRef.current) {
        URL.revokeObjectURL(urlRef.current);
        urlRef.current = undefined;
      }
    },
    [],
  );

  const onLoad = (e: Event) => {
    const img = e.currentTarget as HTMLImageElement;
    const width = img.naturalWidth;
    const height = img.naturalHeight;
    if (!width || !height) return;
    setState((prev) => (prev.status === 'ready' ? { ...prev, width, height } : prev));
  };

  if (state.status === 'loading') {
    return (
      <div class="preview-notice" role="status">
        <span class="ui-spinner" />
        <div class="preview-notice-title">{t('Loading…')}</div>
        <div class="preview-notice-text">{path}</div>
      </div>
    );
  }

  if (state.status === 'error') {
    return (
      <div class="preview-notice" role="alert">
        <div class="preview-notice-title">{t('Cannot show this image.')}</div>
        <div class="preview-notice-text">{path}</div>
        <div class="preview-notice-text preview-notice-detail">{state.message}</div>
      </div>
    );
  }

  if (state.status === 'tooLarge') {
    return (
      <div class="preview-notice">
        <div class="preview-notice-title">{t('This image is too large to preview.')}</div>
        <div class="preview-notice-text">
          {formatBytes(state.size)}
          {state.mime ? ` · ${state.mime}` : ''}
        </div>
        {!rev && (
          <div class="preview-notice-actions">
            <Button onClick={() => openInEditor({ root, path })}>{t('Open in Editor')}</Button>
            <Button onClick={() => revealInFinder({ root, path })}>{t('Reveal in Finder')}</Button>
          </div>
        )}
      </div>
    );
  }

  const meta = [
    state.width && state.height ? t('{0} × {1} px', state.width, state.height) : '',
    formatBytes(state.size),
    state.mime ?? '',
  ].filter(Boolean);

  return (
    <div class="preview-image">
      <div class="preview-image-meta">
        {meta.map((part) => (
          <span class="preview-meta-item" key={part}>
            {part}
          </span>
        ))}
      </div>
      <button
        type="button"
        class="preview-image-canvas"
        onClick={(event) => setZoomTrigger(event.currentTarget)}
        data-tip={t('Zoom')}
        aria-label={t('Zoom')}
      >
        <img src={state.url} alt={caption} draggable={false} onLoad={onLoad} />
      </button>
      {zoomTrigger && (
        <Lightbox
          trigger={zoomTrigger}
          src={state.url}
          alt={caption}
          caption={caption}
          onClose={() => setZoomTrigger(null)}
        />
      )}
    </div>
  );
}
