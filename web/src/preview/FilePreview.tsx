// Dispatcher of the rich media preview: picks the surface for a repository path and reads the text
// when the caller does not already have the buffer (working tree, or one revision of a snapshot).

import type { ComponentChildren } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import type { RepoReadFileResult } from '../types/generated';
import { t } from '../lib/l10n';
import { call } from '../lib/rpc';
import { CsvPreview } from './CsvPreview';
import { errorText, formatBytes } from './format';
import { ImagePreview } from './ImagePreview';
import { MarkdownPreview } from './MarkdownPreview';
import { getPreviewKind, isTabSeparated } from './mediaKind';
import { MermaidBlock } from './MermaidBlock';
import './preview.css';

export interface FilePreviewProps {
  root: string;
  path: string;
  /** Historical revision of a read-only snapshot; empty / undefined for the working tree. */
  rev?: string;
  /** Live buffer of the file when the caller already holds it (editor draft / override). */
  content?: string;
  onError?: (err: unknown) => void;
}

type TextState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; text: string }
  | { status: 'binary' }
  | { status: 'tooLarge'; size: number };

export function FilePreview({ root, path, rev, content, onError }: FilePreviewProps) {
  const kind = getPreviewKind(path);
  const needsText = (kind === 'markdown' || kind === 'mermaid' || kind === 'csv') && content === undefined;
  const [text, setText] = useState<TextState>({ status: 'idle' });
  const callbacks = useRef({ onError });
  callbacks.current = { onError };

  useEffect(() => {
    if (!needsText) {
      setText({ status: 'idle' });
      return;
    }
    let live = true;
    setText({ status: 'loading' });
    void call<RepoReadFileResult>('readFile', { root, path, rev: rev || undefined }, 'repo')
      .then(res => {
        if (!live) return;
        if (res.kind === 'text') setText({ status: 'ready', text: res.content ?? '' });
        else if (res.kind === 'binary') setText({ status: 'binary' });
        else setText({ status: 'tooLarge', size: res.size });
      })
      .catch((e: unknown) => {
        if (!live) return;
        setText({ status: 'error', message: errorText(e) });
        callbacks.current.onError?.(e);
      });
    return () => {
      live = false;
    };
  }, [needsText, root, path, rev]);

  let body: ComponentChildren;
  if (kind === 'image') {
    // A `.svg` is text *and* an image: while the caller holds a buffer, the preview renders that
    // buffer, so an unsaved edit shows up without an extra host round trip.
    const svgOverride = path.toLowerCase().endsWith('.svg') ? content : undefined;
    body = (
      <ImagePreview
        root={root}
        path={path}
        rev={rev}
        contentOverride={svgOverride}
        mimeOverride={svgOverride !== undefined ? 'image/svg+xml' : undefined}
      />
    );
  } else if (kind === 'none') {
    body = (
      <div class="preview-notice">
        <div class="preview-notice-title">{t('No preview is available for this file type.')}</div>
        <div class="preview-notice-text">{path}</div>
      </div>
    );
  } else {
    const source = content !== undefined ? { status: 'ready' as const, text: content } : text;
    if (source.status === 'loading') {
      body = (
        <div class="preview-notice" role="status">
          <span class="spinner" />
          <div class="preview-notice-title">{t('Loading…')}</div>
          <div class="preview-notice-text">{path}</div>
        </div>
      );
    } else if (source.status === 'error') {
      body = (
        <div class="preview-notice" role="alert">
          <div class="preview-notice-title">{t('Cannot show the preview.')}</div>
          <div class="preview-notice-text">{path}</div>
          <div class="preview-notice-text preview-notice-detail">{source.message}</div>
        </div>
      );
    } else if (source.status === 'binary') {
      body = (
        <div class="preview-notice">
          <div class="preview-notice-title">{t('Binary file. No text preview is available.')}</div>
          <div class="preview-notice-text">{path}</div>
        </div>
      );
    } else if (source.status === 'tooLarge') {
      body = (
        <div class="preview-notice">
          <div class="preview-notice-title">{t('File is too large to show the contents.')}</div>
          <div class="preview-notice-text">
            {formatBytes(source.size)} · {path}
          </div>
        </div>
      );
    } else if (source.status === 'ready') {
      if (kind === 'csv') body = <CsvPreview content={source.text} delimiter={isTabSeparated(path) ? '\t' : ','} />;
      else if (kind === 'mermaid') body = <MermaidBlock code={source.text} class="preview-mermaid-file" />;
      else body = <MarkdownPreview content={source.text} root={root} path={path} rev={rev} />;
    } else {
      body = <div class="preview-notice" role="status" />;
    }
  }

  return <div class="preview-root">{body}</div>;
}
