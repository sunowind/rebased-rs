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
import { FileIcon, Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import {
  listQuickOpenDirectory,
  loadQuickOpenMru,
  parentQuickOpenDir,
  rankQuickOpenFiles,
  splitQuickOpenBreadcrumbs,
} from '../lib/quickOpen';
import { commands } from '../lib/rpc';

type QuickOpenMode = 'search' | 'directory';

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
  const [mode, setMode] = useState<QuickOpenMode>('search');
  const [currentDir, setCurrentDir] = useState('');
  const [value, setValue] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const restoreRef = useRef<HTMLElement | null>(null);
  /** When stepping back to a parent folder, restore selection onto the folder we came from. */
  const pendingFocusDirRef = useRef<string | null>(null);
  /** True once a row was opened: the focus then belongs to the new tab, never to the opener. */
  const openedRef = useRef(false);

  // Most recently opened files of this repository, newest first (empty-query order and tie boost).
  const mru = useMemo(() => loadQuickOpenMru(root), [root]);
  const searchResults = useMemo(() => rankQuickOpenFiles(files ?? [], value, mru), [files, value, mru]);
  const dirResults = useMemo(
    () => (mode === 'directory' ? listQuickOpenDirectory(files ?? [], currentDir, value) : []),
    [mode, files, currentDir, value],
  );
  const breadcrumbs = useMemo(() => splitQuickOpenBreadcrumbs(currentDir), [currentDir]);
  const rowCount = mode === 'search' ? searchResults.length : dirResults.length;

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
    commands.repoListFiles({ root }).then(
      (res) => {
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

  // A new query, mode, or directory resets selection (restoring focus onto the exited folder when stepping up).
  useEffect(() => {
    const focusPath = pendingFocusDirRef.current;
    if (mode === 'directory' && focusPath) {
      pendingFocusDirRef.current = null;
      const idx = dirResults.findIndex((item) => item.kind === 'dir' && item.path === focusPath);
      setActive(idx >= 0 ? idx : 0);
      return;
    }
    setActive(0);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only reset selection on query/mode/directory transitions, never on background list updates
  }, [value, mode, currentDir]);

  useEffect(() => {
    if (active >= rowCount) setActive(rowCount ? rowCount - 1 : 0);
  }, [rowCount, active]);

  // Keyboard navigation scrolls the active row into view (jsdom / older webviews may not implement it).
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView?.({ block: 'nearest' });
  }, [active, rowCount]);

  const open = (path: string | undefined) => {
    if (!path) return;
    openedRef.current = true;
    onOpenFile(root, path);
    onClose();
  };

  const focusInput = () => {
    inputRef.current?.focus();
  };

  const switchMode = (next: QuickOpenMode) => {
    if (next === mode) {
      focusInput();
      return;
    }
    pendingFocusDirRef.current = null;
    setMode(next);
    setValue('');
    setActive(0);
    focusInput();
  };

  const enterDirectory = (dirPath: string) => {
    pendingFocusDirRef.current = null;
    setCurrentDir(dirPath);
    setValue('');
    setActive(0);
    focusInput();
  };

  const goParentDirectory = () => {
    if (!currentDir) return;
    pendingFocusDirRef.current = currentDir;
    setCurrentDir(parentQuickOpenDir(currentDir));
    setValue('');
    focusInput();
  };

  const onInput = (nextValue: string) => {
    // Leading `/` in search mode acts like a mode prefix into directory browsing (like `>`/`@`/`#` in CommandPalette).
    if (mode === 'search' && value === '' && nextValue === '/') {
      pendingFocusDirRef.current = null;
      setMode('directory');
      setCurrentDir('');
      setValue('');
      setActive(0);
      return;
    }
    setValue(nextValue);
  };

  const onKeyDown = (e: KeyboardEvent) => {
    // Do not intercept keys while an IME composition (e.g. Chinese/Japanese input) is active.
    if (e.isComposing || e.keyCode === 229) return;
    const count = rowCount;
    const step = (dir: 1 | -1) => {
      if (!count) return;
      setActive((i) => (i + dir + count) % count);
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
      case 'ArrowRight':
        if (mode === 'directory' && value === '') {
          const item = dirResults[active];
          if (item?.kind === 'dir') {
            e.preventDefault();
            enterDirectory(item.path);
          }
        }
        return;
      case 'ArrowLeft':
      case 'Backspace':
        if (mode === 'directory' && value === '' && currentDir !== '') {
          e.preventDefault();
          goParentDirectory();
        }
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
        if (mode === 'search') {
          open(searchResults[active]?.path);
        } else {
          const item = dirResults[active];
          if (item?.kind === 'dir') enterDirectory(item.path);
          else open(item?.path);
        }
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

  const activeId = rowCount > 0 ? optionId(Math.min(active, rowCount - 1)) : undefined;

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
  } else if (rowCount === 0) {
    body = (
      <div class="palette-empty" role="status">
        {mode === 'search' ? t('No matching files') : t('No matching items')}
      </div>
    );
  } else if (mode === 'search') {
    body = (
      <div ref={listRef} id={LISTBOX_ID} class="palette-list" role="listbox" aria-label={t('Files')}>
        {searchResults.map((entry, index) => {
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
  } else {
    body = (
      <div ref={listRef} id={LISTBOX_ID} class="palette-list" role="listbox" aria-label={t('Files')}>
        {dirResults.map((item, index) => (
          <div
            key={`${item.kind}:${item.path}`}
            id={optionId(index)}
            role="option"
            aria-selected={index === active}
            data-index={index}
            class={`palette-option ${index === active ? 'active' : ''}`}
            onMouseMove={() => setActive(index)}
            onClick={() => (item.kind === 'dir' ? enterDirectory(item.path) : open(item.path))}
          >
            {item.kind === 'dir' ? <Icon name="nodes/folder" /> : <FileIcon path={item.path} />}
            <span class="quick-open-text">
              <span class="quick-open-name">
                <Highlighted text={item.name} ranges={item.ranges} />
              </span>
            </span>
            {item.kind === 'dir' && (
              <>
                {item.fileCount !== undefined && <span class="palette-badge">{item.fileCount}</span>}
                <Icon name="general/chevronRight" size={12} class="quick-open-chevron" />
              </>
            )}
          </div>
        ))}
      </div>
    );
  }

  const inputPlaceholder = mode === 'search' ? t('Search files by name') : t('Filter current directory…');

  return (
    <div
      class="palette-backdrop"
      onMouseDown={(e) => {
        // Only the backdrop itself closes: a click inside the dialog must not.
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        ref={dialogRef}
        class="shell-palette quick-open"
        role="dialog"
        aria-modal="true"
        aria-label={t('Quick Open File')}
      >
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
            aria-label={inputPlaceholder}
            placeholder={inputPlaceholder}
            spellcheck={false}
            autocomplete="off"
            value={value}
            onInput={(e) => onInput((e.target as HTMLInputElement).value)}
            onKeyDown={onKeyDown}
          />
        </div>
        <div class="palette-modes" role="group" aria-label={t('Browse mode')}>
          <button
            type="button"
            class={`palette-chip ${mode === 'search' ? 'selected' : ''}`}
            aria-pressed={mode === 'search'}
            onClick={() => switchMode('search')}
          >
            {t('All Files')}
          </button>
          <button
            type="button"
            class={`palette-chip ${mode === 'directory' ? 'selected' : ''}`}
            aria-pressed={mode === 'directory'}
            onClick={() => switchMode('directory')}
          >
            <span class="palette-prefix">/</span> {t('By Directory')}
          </button>
        </div>
        {mode === 'directory' && (
          <div class="quick-open-breadcrumbs" aria-label={t('Directory')}>
            <div class="quick-open-crumbs">
              <button
                type="button"
                class={`quick-open-crumb ${currentDir === '' ? 'current' : ''}`}
                aria-label={t('Repository root')}
                onClick={() => enterDirectory('')}
              >
                /
              </button>
              {breadcrumbs.map((crumb, index) => (
                <span key={crumb.path} class="quick-open-crumb-item">
                  <span class="quick-open-crumb-sep" aria-hidden="true">
                    /
                  </span>
                  <button
                    type="button"
                    class={`quick-open-crumb ${index === breadcrumbs.length - 1 ? 'current' : ''}`}
                    title={crumb.path}
                    onClick={() => enterDirectory(crumb.path)}
                  >
                    {crumb.label}
                  </button>
                </span>
              ))}
            </div>
            {currentDir !== '' && (
              <button
                type="button"
                class="quick-open-up"
                title={t('Parent directory')}
                aria-label={t('Parent directory')}
                onClick={goParentDirectory}
              >
                ..
              </button>
            )}
          </div>
        )}
        {body}
        <div class="palette-footer">
          <span class="palette-hint">
            {mode === 'search'
              ? t('Enter to open · Esc to close')
              : t('Enter to open · Backspace to go up · Esc to close')}
          </span>
          {files && (
            <span class="palette-count">
              {mode === 'search' ? t('{0} results', searchResults.length) : t('{0} items', dirResults.length)}
            </span>
          )}
        </div>
      </div>
    </div>
  );
}
