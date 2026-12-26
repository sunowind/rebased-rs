// <CommandPalette /> — the global, keyboard-first command palette (M3.1, `⇧⌘P` / `Ctrl+Shift+P`;
// plain `⌘P` opens the Quick Open file popup instead, see <QuickOpenModal />).
//
// The palette is a pure UI layer: the shell builds the <PaletteItem/> list (its own toolbar, menu and
// shortcut handlers wrapped in `run()` closures), this component owns the query, the mode prefixes
// (`>` actions, `@` branches, `#` repositories), the fuzzy ranking, the highlight of the matched
// characters and the listbox keyboard model. Escape / a backdrop click close it; the focus of the
// element that had it when the palette opened is restored on unmount.

import type { ComponentChildren } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { PaletteCategory, PaletteItem } from '../lib/commandPalette';
import { filterPaletteItems, parsePaletteQuery } from '../lib/commandPalette';
import { formatShortcut } from '../lib/keys';
import { t } from '../lib/l10n';

const LISTBOX_ID = 'palette-listbox';
const optionId = (index: number) => `palette-option-${index}`;

/** Category pill text (plain literals so scripts/l10n-check.mjs sees every translation). */
function categoryLabel(category: PaletteCategory): string {
  switch (category) {
    case 'Action':
      return t('Action');
    case 'Git':
      return t('Git');
    case 'View':
      return t('View');
    case 'Repo':
      return t('Repo');
    case 'Branch':
      return t('Branch');
    case 'Settings':
      return t('Settings');
  }
}

const PREFIX_OF = (mode: 'all' | 'action' | 'branch' | 'repo') =>
  mode === 'action' ? '>' : mode === 'branch' ? '@' : mode === 'repo' ? '#' : '';

/** Renders a title, wrapping the fuzzy-matched character ranges in <mark>. */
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

export interface CommandPaletteProps {
  items: PaletteItem[];
  /** Initial query text: '' (or a schema prefix like '#' / '@') when the shell opens the palette. */
  initialPrefix?: string;
  /** MRU ids, newest first: empty-query ordering and the close-tie boost of the ranking. */
  mruIds?: string[];
  /** The branch items of the active repository are still loading. */
  loadingBranches?: boolean;
  onClose: () => void;
  /** Called with the executed id, right before the palette closes (the shell records the MRU). */
  onExecuted?: (id: string) => void;
  /** A `run()` rejection: the shell shows its toast; the palette still closes. */
  onError?: (err: unknown) => void;
}

export function CommandPalette({
  items,
  initialPrefix = '',
  mruIds = [],
  loadingBranches = false,
  onClose,
  onExecuted,
  onError,
}: CommandPaletteProps) {
  const [value, setValue] = useState(initialPrefix);
  const [active, setActive] = useState(0);
  const [busy, setBusy] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const busyRef = useRef(false);
  const aliveRef = useRef(true);
  const executedRef = useRef(false);
  /** Element that had the focus when the palette opened; restored on cancel/unmount. */
  const restoreRef = useRef<HTMLElement | null>(null);

  const results = useMemo(() => filterPaletteItems(items, value, mruIds), [items, value, mruIds]);
  const mode = parsePaletteQuery(value).mode;
  const branchLoading = loadingBranches && (mode === 'all' || mode === 'branch');

  // Auto-focus the query field on open and hand the focus back on cancel (never steal focus moved by a command).
  useEffect(() => {
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => {
      aliveRef.current = false;
      if (executedRef.current) return;
      const cur = document.activeElement;
      const focusStillInside = !cur || cur === document.body || Boolean(dialogRef.current?.contains(cur));
      const el = restoreRef.current;
      if (focusStillInside && el && el.isConnected) el.focus();
    };
  }, []);

  // A new query starts at the best match; a shorter list never keeps a stale selection.
  useEffect(() => {
    setActive(0);
  }, [value]);

  useEffect(() => {
    if (active >= results.length) setActive(results.length ? results.length - 1 : 0);
  }, [results.length, active]);

  // Keyboard navigation scrolls the active row into view (jsdom / older webviews may not implement it).
  useEffect(() => {
    const el = listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`);
    el?.scrollIntoView?.({ block: 'nearest' });
  }, [active, results.length]);

  const execute = async (item: PaletteItem | undefined) => {
    // Double-trigger guard: Enter while the async run() is pending must not run it twice.
    if (!item || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      executedRef.current = true;
      await item.run();
      onExecuted?.(item.id);
    } catch (e) {
      onError?.(e);
    } finally {
      busyRef.current = false;
      // A dismissed command still reports its outcome, but must not close a newer palette.
      if (aliveRef.current) {
        setBusy(false);
        onClose();
      }
    }
  };

  const switchMode = (next: 'all' | 'action' | 'branch' | 'repo') => {
    const { query } = parsePaletteQuery(value);
    const text = PREFIX_OF(next) + query;
    setValue(text);
    const input = inputRef.current;
    if (input) {
      input.focus();
      input.setSelectionRange?.(text.length, text.length);
    }
  };

  const onKeyDown = (e: KeyboardEvent) => {
    // Do not intercept keys while an IME composition (e.g. Chinese/Japanese input) is active.
    if (e.isComposing || e.keyCode === 229) return;
    const count = results.length;
    const step = (dir: 1 | -1) => {
      if (!count) return;
      setActive((i) => (i + dir + count) % count);
    };
    // macOS Emacs/IntelliJ list keys (Ctrl+N / Ctrl+P): on Windows/Linux Ctrl+P is the palette toggle chord.
    const mac = navigator.platform.startsWith('Mac');
    if (mac && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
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
        void execute(results[active]?.item);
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

  return (
    <div
      class="palette-backdrop"
      onMouseDown={(e) => {
        // Only the backdrop itself closes: a click inside the dialog must not.
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div ref={dialogRef} class="shell-palette" role="dialog" aria-modal="true" aria-label={t('Command Palette')}>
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
            aria-label={t('Search commands, branches and repositories')}
            placeholder={t('Search commands, branches and repositories')}
            spellcheck={false}
            autocomplete="off"
            value={value}
            onInput={(e) => setValue((e.target as HTMLInputElement).value)}
            onKeyDown={onKeyDown}
          />
        </div>
        <div class="palette-modes" role="group" aria-label={t('Search scope')}>
          <button
            type="button"
            class={`palette-chip ${mode === 'action' ? 'selected' : ''}`}
            aria-pressed={mode === 'action'}
            onClick={() => switchMode('action')}
          >
            <span class="palette-prefix">&gt;</span> {t('Actions')}
          </button>
          <button
            type="button"
            class={`palette-chip ${mode === 'branch' ? 'selected' : ''}`}
            aria-pressed={mode === 'branch'}
            onClick={() => switchMode('branch')}
          >
            <span class="palette-prefix">@</span> {t('Branches')}
          </button>
          <button
            type="button"
            class={`palette-chip ${mode === 'repo' ? 'selected' : ''}`}
            aria-pressed={mode === 'repo'}
            onClick={() => switchMode('repo')}
          >
            <span class="palette-prefix">#</span> {t('Repositories')}
          </button>
          {branchLoading && results.length > 0 && <span class="palette-loading">{t('Loading…')}</span>}
        </div>
        {results.length === 0 ? (
          <div class="palette-empty" role="status">
            {branchLoading
              ? t('Loading…')
              : mode === 'branch'
                ? t('No matching branches')
                : mode === 'repo'
                  ? t('No matching repositories')
                  : t('No matching commands')}
          </div>
        ) : (
          <div ref={listRef} id={LISTBOX_ID} class="palette-list" role="listbox" aria-label={t('Commands')}>
            {results.map((match, index) => (
              <div
                key={match.item.id}
                id={optionId(index)}
                role="option"
                aria-selected={index === active}
                data-index={index}
                class={`palette-option ${index === active ? 'active' : ''}`}
                onMouseMove={() => setActive(index)}
                onClick={() => void execute(match.item)}
              >
                <span class={`palette-category cat-${match.item.category.toLowerCase()}`}>
                  {categoryLabel(match.item.category)}
                </span>
                <span class="palette-text">
                  <span class="palette-title">
                    <Highlighted text={match.item.title} ranges={match.titleRanges} />
                  </span>
                  {match.item.subtitle && (
                    <span class="palette-subtitle" title={match.item.subtitle}>
                      {match.item.subtitle}
                    </span>
                  )}
                </span>
                {match.item.badge && <span class="palette-badge">{match.item.badge}</span>}
                {match.item.shortcut && <span class="palette-shortcut">{formatShortcut(match.item.shortcut)}</span>}
              </div>
            ))}
          </div>
        )}
        <div class="palette-footer">
          <span class="palette-hint">{t('Enter to run · Esc to close')}</span>
          <span class="palette-count">{t('{0} results', results.length)}</span>
          {busy && <span class="palette-busy">{t('Running…')}</span>}
        </div>
      </div>
    </div>
  );
}
