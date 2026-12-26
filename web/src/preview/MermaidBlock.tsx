// Mermaid diagram of a fenced ```mermaid block or of a whole `.mmd` / `.mermaid` file.
//
// `mermaid` is heavy, so it is pulled in with a dynamic import on the first diagram that is
// actually rendered (the bundler keeps it in its own lazy chunk). The rendered SVG is turned into
// a Blob URL and shown as a plain `<img>`: no SVG text ever reaches the document as markup, and the
// script-less image keeps the diagram inert.
//
// Every `mermaid.initialize` / `render` pair runs through one module-level queue, so a theme switch
// can never interleave with a render that is still running (mermaid's config is global state).

import { useEffect, useRef, useState } from 'preact/hooks';
import { t } from '../lib/l10n';
import { useDark } from '../lib/theme';
import { Lightbox } from './Lightbox';

type MermaidApi = typeof import('mermaid')['default'];

let loadPromise: Promise<MermaidApi> | undefined;

/** Loads mermaid once; a failed load is retried by the next diagram. */
function loadMermaid(): Promise<MermaidApi> {
  if (!loadPromise) {
    loadPromise = import('mermaid')
      .then((mod) => mod.default)
      .catch((e: unknown) => {
        loadPromise = undefined;
        throw e;
      });
  }
  return loadPromise;
}

let queue: Promise<unknown> = Promise.resolve();

/** Runs `task` after every queued mermaid task finished (success or failure). */
function enqueue<T>(task: () => Promise<T>): Promise<T> {
  const run = queue.then(task, task);
  queue = run.catch(() => undefined);
  return run;
}

const MAX_MERMAID_SOURCE_LENGTH = 100_000;

let diagramSeq = 0;

/**
 * Intrinsic pixel size of the rendered SVG (`viewBox`), so the `<img>` has a real layout box:
 * mermaid emits `width="100%"`, which a replaced element cannot resolve on its own.
 */
function svgIntrinsicSize(svg: string): { width: number; height: number } | undefined {
  const match = /\bviewBox\s*=\s*"([^"]+)"/i.exec(svg);
  if (!match) return undefined;
  const parts = match[1]
    .trim()
    .split(/[\s,]+/)
    .map(Number);
  if (parts.length !== 4 || !parts.every(Number.isFinite)) return undefined;
  const width = parts[2];
  const height = parts[3];
  return width > 0 && height > 0 ? { width, height } : undefined;
}

export interface MermaidBlockProps {
  /** Mermaid source of the diagram. */
  code: string;
  class?: string;
}

export function MermaidBlock({ code, class: cls }: MermaidBlockProps) {
  const dark = useDark();
  const [url, setUrl] = useState<string | undefined>();
  const [size, setSize] = useState<{ width: number; height: number } | undefined>();
  const [error, setError] = useState<string | undefined>();
  const [rendering, setRendering] = useState(true);
  const [zoomTrigger, setZoomTrigger] = useState<HTMLButtonElement | null>(null);
  /** The Blob URL currently shown; the single owner of its `revokeObjectURL`. */
  const urlRef = useRef<string | undefined>(undefined);
  const idRef = useRef(`rebased-mermaid-${++diagramSeq}`);

  /** Swaps the shown diagram, revoking the URL it replaces (never leaks a Blob URL). */
  const applyUrl = (next: string | undefined) => {
    const prev = urlRef.current;
    if (prev === next) return;
    urlRef.current = next;
    setUrl(next);
    if (prev) URL.revokeObjectURL(prev);
  };

  useEffect(() => {
    let live = true;
    setError(undefined);
    if (code.length > MAX_MERMAID_SOURCE_LENGTH) {
      setZoomTrigger(null);
      applyUrl(undefined);
      setError(`Diagram exceeds maximum source size (${code.length} / ${MAX_MERMAID_SOURCE_LENGTH} characters).`);
      setRendering(false);
      return () => {
        live = false;
      };
    }
    setRendering(true);
    enqueue(async () => {
      const mermaid = await loadMermaid();
      mermaid.initialize({
        startOnLoad: false,
        securityLevel: 'strict',
        suppressErrorRendering: true,
        maxTextSize: 50_000,
        maxEdges: 500,
        theme: dark ? 'dark' : 'default',
        fontFamily: "'Inter', -apple-system, BlinkMacSystemFont, 'Segoe UI', system-ui, sans-serif",
      });
      return mermaid.render(idRef.current, code);
    })
      .then(({ svg }) => {
        const blobUrl = URL.createObjectURL(new Blob([svg], { type: 'image/svg+xml;charset=utf-8' }));
        if (!live) {
          URL.revokeObjectURL(blobUrl);
          return;
        }
        setSize(svgIntrinsicSize(svg));
        applyUrl(blobUrl);
      })
      .catch((e: unknown) => {
        if (!live) return;
        setZoomTrigger(null);
        applyUrl(undefined);
        setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        if (live) setRendering(false);
      });
    return () => {
      live = false;
    };
    // The payload identity is what re-reads; `applyUrl` only touches a ref and the state setter.
  }, [code, dark]);

  // Unmount of the last diagram: the shown Blob URL goes with it.
  useEffect(
    () => () => {
      if (urlRef.current) {
        URL.revokeObjectURL(urlRef.current);
        urlRef.current = undefined;
      }
    },
    [],
  );

  if (error !== undefined) {
    return (
      <div class={`preview-mermaid error ${cls ?? ''}`}>
        <div class="preview-notice-inline" role="alert">
          {t('The Mermaid diagram could not be rendered.')}
          <span class="preview-notice-detail">{error}</span>
        </div>
        <pre class="preview-mermaid-source ui-mono">
          <code>{code}</code>
        </pre>
      </div>
    );
  }

  return (
    <div class={`preview-mermaid ${cls ?? ''}`}>
      {rendering && !url && (
        <div class="preview-notice-inline" role="status">
          <span class="ui-spinner" />
          {t('Rendering diagram…')}
        </div>
      )}
      {url && (
        <>
          <button
            type="button"
            class="preview-mermaid-canvas"
            onClick={(event) => setZoomTrigger(event.currentTarget)}
            data-tip={t('Zoom')}
            aria-label={t('Mermaid diagram')}
          >
            <img src={url} alt={t('Mermaid diagram')} width={size?.width} height={size?.height} draggable={false} />
          </button>
          {zoomTrigger && (
            <Lightbox
              trigger={zoomTrigger}
              src={url}
              alt={t('Mermaid diagram')}
              caption={t('Mermaid diagram')}
              vector
              onClose={() => setZoomTrigger(null)}
            />
          )}
        </>
      )}
    </div>
  );
}
