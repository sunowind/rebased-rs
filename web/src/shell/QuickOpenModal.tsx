// <QuickOpenModal /> — the `⌘P` "go to file" popup of the desktop shell (Phase 2B).
//
// It lists the repository-relative paths of the opened repository (`repo.listFiles`) and ranks them
// with the path-aware engine of web/src/lib/quickOpen.ts, so typing `qv` finds
// `web/src/file/FileViewer.tsx`. The rows reuse the command palette chrome (`.palette-*` of
// shell.css) — the two popups must feel like the same widget. The component is a pure UI layer: the
// shell owns the file tab that opening a row creates.
//
// Keyboard model of the palette (ArrowUp / ArrowDown, macOS Ctrl+P / Ctrl+N, Enter, Escape), IME
// composition guard, and the focus of the element that opened the popup is restored on close.

import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import type { RepoListFilesResult } from '../types/generated';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { loadQuickOpenMru, rankQuickOpenFiles } from '../lib/quickOpen';
import { call } from '../lib/rpc';

const LISTBOX_ID = 'quick-open-listbox';
const optionId = (index: number) => `quick-open-option-${index}`;

/** Wraps the given ranges of `text` in `<mark>` (never HTML strings). */
function Highlighted({ text, ranges }: { text: string; ranges: [number, number][] }) {
  if (!ranges.length) return <>{text}</>;
  const out: ComponentChildren[] = [];
  let pos = 0;
  ranges.forEach(([start, end], i) => {
    if (start > pos) out.push(text.slice(pos, start));
    if (end > start) out.push(<mark key={i}>{text.slice(start, end)}</mark>);
    pos = Math.max(pos, end);
  });
  if (pos < text.length) out.push(text.slice(pos));
  return <>{out}</>;
}

/** Splits a path into its parent folder and file name. */
function splitPath(path: string): { dir: string; name: string; baseStart: number } {
  const slash = path.lastIndexOf('/');
  return { dir: slash < 0 ? '' : path.slice(0, slash), name: path.slice(slash + 1), baseStart: slash + 1 };
}

/** Re-bases the path highlight ranges onto the file name (ranges outside it are dropped). */
function basenameRanges(path: string, ranges: [number, number][]): [number, number][] {
  const { baseStart } = splitPath(path);
  const out: [number, number][] = [];
  for (const [start, end] of ranges) {
    const s = Math.max(start, baseStart) - baseStart;
    const e = Math.min(end, path.length) - baseStart;
    if (e > s) out.push([s, e]);
  }
  return out;
}

export interface QuickOpenModalProps {
  /** Absolute root of the repository whose files are listed. */
  root: string;
  /** Opens (or focuses) the file tab of `path`; the shell closes the popup. */
  onOpenFile: (root: string, path: string) => void;
  onClose: () => void;
}

export function QuickOpenModal({ root, onOpenFile, onClose }: QuickOpenModalProps) {
  const [files, setFiles] = useState<string[] | undefined>();
  const [error, setError] = useState<string | undefined>();
  const [value, setValue] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const restoreRef = useRef<HTMLElement | null>(null);
  /** True once a row was opened: the focus then belongs to the new tab, never to the opener. */
  const openedRef = useRef(false);

  // Most recently opened files of this repository, newest first (empty-query order and tie boost).
  const mru = useMemo(() => loadQuickOpenMru(root), [root]);
  const results = useMemo(() => rankQuickOpenFiles(files ?? [], value, mru), [files, value, mru]);

  // Auto-focus the query field on open and hand the focus back on close (never steal a moved focus).
  useEffect(() => {
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => {
      // Like the command palette: a file was opened, so the editor / tab strip owns the focus.
      if (openedRef.current) return;
      const cur = document.activeElement;
      const focusStillInside = !cur || cur === document.body || Boolean(dialogRef.current?.contains(cur));
      const el = restoreRef.current;
      if (focusStillInside && el && el.isConnected) el.focus({ preventScroll: true });
    };
  }, []);

  // `repo.listFiles` once per open: the list is the whole working tree (tracked + untracked).
  useEffect(() => {
    let live = true;
    setFiles(undefined);
    setError(undefined);
    call<RepoListFilesResult>('listFiles', { root }, 'repo').then(
      res => {
        if (live) setFiles(res?.files ?? []);
      },
      (e: unknown) => {
        if (live) setError(e instanceof Error ? e.message : String(e));
      },
    );
    return () => {
      live = false;
    };
  }, [root]);

  // A new query starts at the best match; a shorter list never keeps a stale selection.
  useEffect(() => setActive(0), [value]);
  useEffect(() => {
    if (active >= results.length) setActive(results.length ? results.length - 1 : 0);
  }, [results.length, active]);

  // Keyboard navigation scrolls the active row into view (jsdom / older webviews may not implement it).
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView?.({ block: 'nearest' });
  }, [active, results.length]);

  const open = (path: string | undefined) => {
    if (!path) return;
    openedRef.current = true;
    onOpenFile(root, path);
    onClose();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    // Do not intercept keys while an IME composition (e.g. Chinese/Japanese input) is active.
    if (e.isComposing || e.keyCode === 229) return;
    const count = results.length;
    const step = (dir: 1 | -1) => {
      if (!count) return;
      setActive(i => (i + dir + count) % count);
    };
    // macOS Emacs/IntelliJ list keys (Ctrl+N / Ctrl+P); elsewhere Ctrl+P is the Quick Open chord.
    if (navigator.platform.startsWith('Mac') && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
      const key = e.key.toLowerCase();
      if (key === 'n' || key === 'p') {
        e.preventDefault();
        e.stopPropagation();
        step(key === 'n' ? 1 : -1);
        return;
      }
    }
    switch (e.key) {
      case 'ArrowDown':
        e.preventDefault();
        step(1);
        return;
      case 'ArrowUp':
        e.preventDefault();
        step(-1);
        return;
      case 'Home':
        e.preventDefault();
        setActive(0);
        return;
      case 'End':
        e.preventDefault();
        setActive(Math.max(0, count - 1));
        return;
      case 'Enter':
        e.preventDefault();
        open(results[active]?.path);
        return;
      case 'Escape':
        e.preventDefault();
        e.stopPropagation();
        onClose();
        return;
      default:
        return;
    }
  };

  const activeId = results.length > 0 ? optionId(Math.min(active, results.length - 1)) : undefined;

  let body: ComponentChildren;
  if (error) {
    body = (
      <div class="palette-empty" role="status">
        {error}
      </div>
    );
  } else if (!files) {
    body = (
      <div class="palette-empty" role="status">
        {t('Loading…')}
      </div>
    );
  } else if (results.length === 0) {
    body = (
      <div class="palette-empty" role="status">
        {t('No matching files')}
      </div>
    );
  } else {
    body = (
      <div ref={listRef} id={LISTBOX_ID} class="palette-list" role="listbox" aria-label={t('Files')}>
        {results.map((entry, index) => {
          const { dir, name } = splitPath(entry.path);
          return (
            <div
              key={entry.path}
              id={optionId(index)}
              role="option"
              aria-selected={index === active}
              data-index={index}
              class={`palette-option ${index === active ? 'active' : ''}`}
              onMouseMove={() => setActive(index)}
              onClick={() => open(entry.path)}
            >
              <FileIcon path={entry.path} />
              <span class="quick-open-text">
                <span class="quick-open-name">
                  <Highlighted text={name} ranges={basenameRanges(entry.path, entry.ranges)} />
                </span>
                {dir && (
                  <span class="quick-open-dir" title={dir}>
                    {dir}
                  </span>
                )}
              </span>
            </div>
          );
        })}
      </div>
    );
  }

  return (
    <div
      class="palette-backdrop"
      onMouseDown={e => {
        // Only the backdrop itself closes: a click inside the dialog must not.
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div ref={dialogRef} class="palette quick-open" role="dialog" aria-modal="true" aria-label={t('Quick Open File')}>
        <div class="palette-search">
          <input
            ref={inputRef}
            class="palette-input"
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={LISTBOX_ID}
            aria-activedescendant={activeId}
            aria-autocomplete="list"
            aria-label={t('Search files by name')}
            placeholder={t('Search files by name')}
            spellcheck={false}
            autocomplete="off"
            value={value}
            onInput={e => setValue((e.target as HTMLInputElement).value)}
            onKeyDown={onKeyDown}
          />
        </div>
        {body}
        <div class="palette-footer">
          <span class="palette-hint">{t('Enter to open · Esc to close')}</span>
          {files && <span class="palette-count">{t('{0} results', results.length)}</span>}
        </div>
      </div>
    </div>
  );
}
