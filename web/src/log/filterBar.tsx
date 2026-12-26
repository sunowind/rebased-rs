// Left part of the log toolbar: the text filter (Text / Regex / Match Case), the Branch / User /
// Date / Paths filter chips, Graph Options, View Options, Go To and the New Tab button
// (VcsLogPopupComponent + the log toolbar).

import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { LogFilters } from '../types/bindings';
import { ActionButton } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { type Anchor, anchorBelow, type MenuEntry, showMenu, showPopup } from '../lib/menu';
import { theme } from '../lib/theme';
import { mergeByName } from './branches';
import { graphOptionsMenu, historyPreviewTarget, runCommitAction, viewOptionsMenu } from './menus';
import { PathTreePicker } from './pathTreePicker';
import { focusLogTable, rootColor } from './table';
import { useLogStoreSlice, type LogStore } from './store';
import './filterChip.css';

/** Branches / authors rendered into one filter menu; huge ref lists would freeze the popup DOM. */
const MENU_LIMIT = 200;

/** Keeps the first MENU_LIMIT items and reports how many were left out. */
function limit<T>(items: T[]): { items: T[]; hidden: number } {
  return items.length > MENU_LIMIT
    ? { items: items.slice(0, MENU_LIMIT), hidden: items.length - MENU_LIMIT }
    : { items, hidden: 0 };
}

/** "... and N more items" footer of a truncated menu. */
function moreEntry(hidden: number): MenuEntry {
  return { label: t('{0} more…', hidden), disabled: true };
}

function recent(store: LogStore, key: string): string[][] {
  return store.persisted<string[][]>(`recent:${key}`, []);
}

function remember(store: LogStore, key: string, value: string[]) {
  if (!value.length) return;
  const list = recent(store, key).filter((v) => JSON.stringify(v) !== JSON.stringify(value));
  store.persist(`recent:${key}`, [value, ...list].slice(0, 5));
}

function setFilter(store: LogStore, patch: Partial<LogFilters>) {
  void store.setFilters({ ...store.filters, ...patch });
}

// ---------------------------------------------------------------- Filter popovers
//
// The Branch / User / Date "Select…" entries used to call host prompts (`pickBranches` / `input` /
// `pickDate`), which the host answers with `null` (no native prompt in the frozen contract), so the
// entries silently did nothing. They open a light popover instead (`showPopup` gives the anchored
// frame, the outside-click close and Escape handling).

/** Cancel / OK row of a filter popover. */
function PopupActions({ onCancel, onOk, disabled }: { onCancel: () => void; onOk: () => void; disabled?: boolean }) {
  return (
    <div class="filter-popup-actions">
      <button type="button" class="filter-popup-button" onClick={onCancel}>
        {t('Cancel')}
      </button>
      <button type="button" class="filter-popup-button primary" disabled={disabled} onClick={onOk}>
        {t('OK')}
      </button>
    </div>
  );
}

/** Match the ungrouped Branches pane, but only among roots in the current filter. */
function branchChoices(store: LogStore) {
  const roots = store.filters.roots;
  return mergeByName(roots?.length ? store.refs.filter((r) => roots.includes(r.root ?? store.root)) : store.refs);
}

/** Resolve old quick-filter values only when the active roots identify a single ref. */
function branchResolver(refs: ReturnType<typeof branchChoices>) {
  const known = new Set(refs.map((r) => r.fullName));
  const aliases = new Map<string, string | null>();
  for (const r of refs) aliases.set(r.name, aliases.has(r.name) ? null : r.fullName);
  return (values: string[]) => {
    const selected = new Set<string>();
    const unresolved: string[] = [];
    for (const value of values) {
      const exact =
        value === 'HEAD' || known.has(value) ? value : value.startsWith('refs/') ? null : aliases.get(value);
      if (exact) selected.add(exact);
      else unresolved.push(value);
    }
    return { selected: [...selected], unresolved };
  };
}

/** Multi-select of the loaded refs, replacing the host `pickBranches` prompt. */
function BranchPicker({ store, close }: { store: LogStore; close: () => void }) {
  const [refs] = useState(() => branchChoices(store));
  const [initial] = useState(() => branchResolver(refs)(store.filters.branches));
  const [sel, setSel] = useState(initial.selected);
  const [unresolved, setUnresolved] = useState(initial.unresolved);
  const [query, setQuery] = useState('');
  const q = query.trim().toLowerCase();
  // HEAD is a quick choice but need not appear in for-each-ref. Never silently
  // keep it when the user opens the picker to replace it with another branch.
  const choices =
    initial.selected.includes('HEAD') && !refs.some((r) => r.fullName === 'HEAD')
      ? [{ name: 'HEAD', fullName: 'HEAD', type: '' }, ...refs]
      : refs;
  const matches = q ? choices.filter((r) => r.name.toLowerCase().includes(q)) : choices;
  const shown = matches.slice(0, MENU_LIMIT);
  const apply = () => {
    if (unresolved.length) return;
    remember(store, 'branch', sel);
    setFilter(store, { branches: sel });
    close();
  };
  return (
    <div class="filter-popup">
      <div class="filter-popup-title">{t('Filter by Branch')}</div>
      <input
        class="text-field filter-popup-search"
        placeholder={t('Text or hash')}
        value={query}
        autofocus
        spellcheck={false}
        onInput={(e) => setQuery((e.currentTarget as HTMLInputElement).value)}
        onKeyDown={(e) => {
          if (e.isComposing || e.keyCode === 229 || e.key !== 'Enter') return;
          e.preventDefault();
          apply();
        }}
      />
      <div class="filter-popup-list" role="listbox" aria-multiselectable="true" aria-label={t('Filter by Branch')}>
        {shown.map((r) => {
          const on = sel.includes(r.fullName);
          return (
            <button
              key={r.fullName}
              type="button"
              class={`filter-popup-row ${on ? 'selected' : ''}`}
              role="option"
              aria-selected={on}
              onClick={() => setSel((prev) => (on ? prev.filter((x) => x !== r.fullName) : [...prev, r.fullName]))}
            >
              <span class="filter-popup-check">{on && <Icon name="general/greenCheckmark" size={12} />}</span>
              <span class="filter-popup-name">{r.name}</span>
              <span class="filter-popup-hint">{r.type}</span>
            </button>
          );
        })}
        {shown.length === 0 && <div class="empty-text">{t('Nothing found')}</div>}
      </div>
      {matches.length > shown.length && (
        <div class="filter-popup-more">{t('{0} more…', matches.length - shown.length)}</div>
      )}
      {unresolved.length > 0 && (
        <div class="filter-popup-error" role="alert">
          {t('Missing or ambiguous refs: {0}', unresolved.join(', '))}{' '}
          <button type="button" class="filter-popup-button" onClick={() => setUnresolved([])}>
            {t('Clear')}
          </button>
        </div>
      )}
      <PopupActions onCancel={close} onOk={apply} disabled={unresolved.length > 0} />
    </div>
  );
}

/** Free-text user filter (comma separated values), replacing the host `input` prompt. */
function UserPrompt({ store, close }: { store: LogStore; close: () => void }) {
  const [value, setValue] = useState(store.filters.users.join(', '));
  const apply = () => {
    const users = value
      .split(',')
      .map((x) => x.trim())
      .filter(Boolean);
    remember(store, 'user', users);
    setFilter(store, { users });
    close();
  };
  return (
    <div class="filter-popup">
      <div class="filter-popup-title">{t('Filter by User')}</div>
      <div class="filter-popup-prompt">{t('Select one or more values separated with commas')}</div>
      <input
        class="text-field filter-popup-search"
        value={value}
        autofocus
        spellcheck={false}
        placeholder="me, Jane Doe"
        onInput={(e) => setValue((e.currentTarget as HTMLInputElement).value)}
        onKeyDown={(e) => {
          if (e.isComposing || e.keyCode === 229 || e.key !== 'Enter') return;
          e.preventDefault();
          apply();
        }}
      />
      <PopupActions onCancel={close} onOk={apply} />
    </div>
  );
}

/** `YYYY-MM-DD` of a date input, in the local timezone (`toISOString` would shift the day). */
function dateInput(ts?: number): string {
  if (ts === undefined) return '';
  const d = new Date(ts * 1000);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** Epoch seconds of a `YYYY-MM-DD` value (`until` covers the whole day), or undefined when empty. */
function parseDateInput(value: string, endOfDay: boolean): number | undefined {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!m) return undefined;
  const d = endOfDay ? new Date(+m[1], +m[2] - 1, +m[3], 23, 59, 59) : new Date(+m[1], +m[2] - 1, +m[3]);
  return Number.isNaN(d.getTime()) ? undefined : Math.floor(d.getTime() / 1000);
}

/** Since / until date range, replacing the two host `pickDate` prompts. */
function DateRangePicker({ store, close }: { store: LogStore; close: () => void }) {
  const [since, setSince] = useState(dateInput(store.filters.since ?? undefined));
  const [until, setUntil] = useState(dateInput(store.filters.until ?? undefined));
  const [error, setError] = useState<string>();
  const apply = () => {
    const from = parseDateInput(since, false);
    const to = parseDateInput(until, true);
    if (from !== undefined && to !== undefined && from > to) {
      setError(t('The start date is after the end date'));
      return;
    }
    setFilter(store, { since: from, until: to });
    close();
  };
  return (
    <div class="filter-popup">
      <div class="filter-popup-title">{t('Filter by Date')}</div>
      <label class="filter-popup-field">
        <span>{t('Since')}</span>
        <input
          class="text-field"
          type="date"
          value={since}
          onInput={(e) => setSince((e.currentTarget as HTMLInputElement).value)}
        />
      </label>
      <label class="filter-popup-field">
        <span>{t('Until')}</span>
        <input
          class="text-field"
          type="date"
          value={until}
          onInput={(e) => setUntil((e.currentTarget as HTMLInputElement).value)}
        />
      </label>
      {error && <div class="filter-popup-error">{error}</div>}
      <PopupActions onCancel={close} onOk={apply} />
    </div>
  );
}

/**
 * Shorten the display, not the query. Local branches with a remote-like name can
 * collide with a remote-tracking branch; keep both namespaces visible then.
 */
function branchFilterText(store: LogStore): string | undefined {
  const selected = store.filters.branches;
  if (!selected.length) return;
  const shortRef = (ref: string) => ref.replace(/^refs\/(?:heads|remotes)\//, '');
  const aliases = new Map<string, Set<string>>();
  const roots = store.filters.roots;
  const add = (full: string) => {
    const label = shortRef(full);
    const refs = aliases.get(label) ?? new Set<string>();
    refs.add(full);
    aliases.set(label, refs);
  };
  for (const ref of store.refs) {
    if (!roots?.length || roots.includes(ref.root ?? store.root)) add(ref.fullName);
  }
  for (const ref of selected) add(ref);
  return selected
    .map((full) => {
      const label = shortRef(full);
      return (aliases.get(label)?.size ?? 0) > 1 ? full : label;
    })
    .join(', ');
}

/** Native sibling buttons: keyboard activation of Clear cannot open the filter menu. */
function FilterChip({
  name,
  value,
  fullValue = value,
  onOpen,
  onClear,
  tip,
}: {
  name: string;
  value?: string;
  fullValue?: string;
  onOpen: (el: HTMLElement) => void;
  onClear: () => void;
  tip: string;
}) {
  const anchor = useRef<HTMLSpanElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const clearLabel = t('Clear {0} filter', name);
  const fullLabel = fullValue ? `${name}: ${fullValue}` : undefined;
  return (
    <span class={`filter-chip ${value ? 'active' : ''}`} ref={anchor}>
      <button
        type="button"
        class="filter-chip-trigger"
        ref={trigger}
        data-tip={fullLabel ?? tip}
        title={fullLabel}
        aria-label={value ? `${name}: ${value}` : name}
        aria-haspopup="menu"
        onClick={(e) => onOpen(anchor.current ?? e.currentTarget)}
      >
        {value ? (
          <>
            <span>{name}:&nbsp;</span>
            <span class="value">{value}</span>
          </>
        ) : (
          <>
            <span>{name}</span>
            <Icon name="general/chevronDown" />
          </>
        )}
      </button>
      {value && (
        <button
          type="button"
          class="filter-chip-clear"
          data-tip={clearLabel}
          aria-label={clearLabel}
          onClick={() => {
            // Clearing removes this button; move focus to its retained sibling.
            trigger.current?.focus();
            onClear();
          }}
        >
          <Icon name="general/closeSmall" />
        </button>
      )}
    </span>
  );
}

function SearchField() {
  const s = useLogStoreSlice(['filters']);
  const [text, setText] = useState(s.filters.text);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  useEffect(() => setText(s.filters.text), [s.filters.text]);
  const apply = (v: string) => {
    clearTimeout(timer.current);
    if (v !== s.filters.text) setFilter(s, { text: v });
  };
  return (
    <div class="search-field" data-tip={t('Filter by Commit Message or Hashes')}>
      <Icon name="general/search" />
      <input
        class="text-filter-input"
        placeholder={t('Text or hash')}
        value={text}
        spellcheck={false}
        onInput={(e) => {
          const v = (e.currentTarget as HTMLInputElement).value;
          setText(v);
          clearTimeout(timer.current);
          timer.current = window.setTimeout(() => apply(v), 600);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') apply(text);
          else if (e.key === 'Escape') {
            if (text) {
              setText('');
              apply('');
            } else focusLogTable(s);
          } else if (e.key === 'ArrowDown') {
            // Move the focus to the table instead of letting the input scroll / move its caret.
            e.preventDefault();
            focusLogTable(s);
          }
        }}
      />
      {text && (
        <button
          type="button"
          class="inline-toggle"
          data-tip={t('Clear')}
          aria-label={t('Clear')}
          onClick={() => (setText(''), apply(''))}
        >
          <Icon name="general/closeSmall" />
        </button>
      )}
      <button
        type="button"
        class={`inline-toggle ${s.filters.regex ? 'on' : ''}`}
        data-tip={t('Regex')}
        aria-label={t('Regex')}
        aria-pressed={!!s.filters.regex}
        onClick={() => setFilter(s, { regex: !s.filters.regex })}
      >
        <Icon name="inline/regex" />
      </button>
      <button
        type="button"
        class={`inline-toggle ${s.filters.matchCase ? 'on' : ''}`}
        data-tip={t('Match Case')}
        aria-label={t('Match Case')}
        aria-pressed={!!s.filters.matchCase}
        onClick={() => setFilter(s, { matchCase: !s.filters.matchCase })}
      >
        <Icon name="inline/matchCase" />
      </button>
    </div>
  );
}

function branchMenu(store: LogStore, anchor: Anchor): MenuEntry[] {
  const refs = branchChoices(store);
  const pick = (v: string[]) => () => {
    remember(store, 'branch', v);
    setFilter(store, { branches: v });
  };
  const locals = refs.filter((r) => r.type === 'local');
  const remotes = refs.filter((r) => r.type === 'remote');
  const tags = refs.filter((r) => r.type === 'tag');
  const favorites = refs.filter((r) => r.favorite).map((r) => r.fullName);
  const rec = recent(store, 'branch');
  const entries: MenuEntry[] = [
    {
      label: t('Select…'),
      action: () =>
        showPopup((close) => <BranchPicker store={store} close={close} />, anchor, { class: 'filter-popup-host' }),
    },
    { separator: true },
    { label: 'HEAD', action: pick(['HEAD']) },
  ];
  if (favorites.length) {
    const multi = store.init.multi && (store.filters.roots?.length || store.repos.length) > 1;
    entries.push({
      label: multi ? t('Favorites in all matching repositories') : t('Favorites'),
      hint: favorites.join(', '),
      action: pick(favorites),
    });
  }
  if (rec.length) {
    entries.push({ separator: true, label: t('Recent') });
    const resolve = branchResolver(refs);
    for (const r of rec) {
      const { selected, unresolved } = resolve(r);
      const label = r.join(', ');
      entries.push(unresolved.length ? { label, disabled: true } : { label, action: pick(selected) });
    }
  }
  entries.push({ separator: true });
  const localLimit = limit(locals);
  entries.push({
    label: t('Local'),
    children: [
      ...localLimit.items.map((r) => ({
        label: r.name,
        icon: r.favorite ? 'nodes/star' : undefined,
        action: pick([r.fullName]),
      })),
      ...(localLimit.hidden ? [moreEntry(localLimit.hidden)] : []),
    ],
  });
  const byRemote = new Map<string, typeof remotes>();
  for (const r of remotes) {
    const remote = r.remote ?? '';
    if (!byRemote.has(remote)) byRemote.set(remote, []);
    byRemote.get(remote)!.push(r);
  }
  for (const [remote, branches] of byRemote) {
    const { items, hidden } = limit(branches);
    entries.push({
      label: remote,
      children: [
        ...items.map((r) => ({ label: r.name, action: pick([r.fullName]) })),
        ...(hidden ? [moreEntry(hidden)] : []),
      ],
    });
  }
  if (tags.length) {
    const { items, hidden } = limit(tags);
    entries.push({
      label: t('Tags'),
      children: [
        ...items.map((r) => ({ label: r.name, icon: 'nodes/tag', action: pick([r.fullName]) })),
        ...(hidden ? [moreEntry(hidden)] : []),
      ],
    });
  }
  return entries;
}

async function userMenu(store: LogStore, anchor: Anchor): Promise<MenuEntry[]> {
  const authors = await store.authors();
  const pick = (v: string[]) => () => {
    remember(store, 'user', v);
    setFilter(store, { users: v });
  };
  const rec = recent(store, 'user');
  const entries: MenuEntry[] = [
    {
      label: t('Select…'),
      action: () =>
        showPopup((close) => <UserPrompt store={store} close={close} />, anchor, { class: 'filter-popup-host' }),
    },
    { separator: true },
    { label: 'me', action: pick(['me']) },
  ];
  if (rec.length) {
    entries.push({ separator: true, label: t('Recent') });
    for (const r of rec) entries.push({ label: r.join(', '), action: pick(r) });
  }
  entries.push({ separator: true });
  const lim = limit(authors);
  for (const a of lim.items) {
    const identity = /^(.*?)\s*<([^<>]+)>$/.exec(a);
    const name = identity?.[1] || a;
    const email = identity?.[2];
    entries.push({ label: name, hint: email, action: pick([email ? `<${email}>` : name]) });
  }
  if (lim.hidden) entries.push(moreEntry(lim.hidden));
  return entries;
}

function dateMenu(store: LogStore, anchor: Anchor): MenuEntry[] {
  const now = Math.floor(Date.now() / 1000);
  return [
    { label: t('Last 24 hours'), action: () => setFilter(store, { since: now - 86400, until: undefined }) },
    { label: t('Last 7 days'), action: () => setFilter(store, { since: now - 7 * 86400, until: undefined }) },
    {
      label: t('Select…'),
      action: () =>
        showPopup((close) => <DateRangePicker store={store} close={close} />, anchor, { class: 'filter-popup-host' }),
    },
  ];
}

function pathsMenu(store: LogStore, anchor: Anchor): MenuEntry[] {
  const rec = recent(store, 'paths');
  const apply = (paths: string[], save: boolean) => {
    // An absolute file from a sibling root must stay absolute. Reject a stale
    // or external group as a whole rather than silently dropping some files.
    const valid = paths.every((path) => {
      const file = path.replace(/\\/g, '/');
      if (!file) return false;
      const hasUnsafeSegment = (rel: string) => {
        const parts = rel.split('/');
        return parts.includes('..') || parts.some((seg) => seg.toLowerCase() === '.git');
      };
      if (!/^(?:[A-Za-z]:)?\//.test(file)) {
        return !hasUnsafeSegment(file) && store.repos.some((r) => r.root === store.root);
      }
      return store.repos.some((r) => {
        const rootPrefix = `${r.root.replace(/\\/g, '/').replace(/\/$/, '')}/`;
        return file.startsWith(rootPrefix) && !hasUnsafeSegment(file.slice(rootPrefix.length));
      });
    });
    if (!valid) return store.cb.onError?.(new Error(t('Select paths from repositories in this log.')));
    if (save) remember(store, 'paths', paths);
    setFilter(store, { paths });
  };
  const entries: MenuEntry[] = [
    {
      label: t('Select…'),
      action: async () => {
        const v = await store.pickPaths();
        if (v?.length) apply(v, true);
      },
    },
    {
      label: t('Select Folders…'),
      action: async () => {
        const v = await store.pickPaths(true);
        if (v?.length) apply(v, true);
      },
    },
    {
      label: t('Select in Tree…'),
      action: () =>
        showPopup((close) => <PathTreePicker store={store} onApply={(v) => apply(v, true)} close={close} />, anchor, {
          class: 'filter-popup-host path-tree-popup-host',
        }),
    },
  ];
  if (rec.length) {
    entries.push({ separator: true, label: t('Recent') });
    for (const r of rec) entries.push({ label: r.join(', '), action: () => apply(r, false) });
  }
  if (store.init.multi) {
    // Roots of the multi-root log (VcsLogStructureFilter roots). Shown roots are checked.
    const all = store.repos.map((r) => r.root);
    const shown = store.filters.roots?.length ? store.filters.roots : all;
    entries.push({ separator: true, label: t('Roots') });
    for (const r of store.repos) {
      const on = shown.includes(r.root);
      entries.push({
        label: r.name,
        checked: on,
        color: rootColor(r.color, theme.dark),
        hint: r.root,
        action: () => {
          const next = on ? shown.filter((x) => x !== r.root) : [...shown, r.root];
          if (!next.length) return;
          setFilter(store, { roots: next.length === all.length ? [] : next });
        },
      });
    }
  }
  return entries;
}

function pathsText(store: LogStore, f: LogFilters): string | undefined {
  const names = (f.roots ?? []).map((root) => store.repos.find((r) => r.root === root)?.name ?? root);
  const paths = f.paths.map((p) =>
    p.startsWith('/') || /^[a-zA-Z]:/.test(p) ? p.slice(p.replace(/\\/g, '/').lastIndexOf('/') + 1) : p,
  );
  const all = [...names, ...paths];
  return all.length ? all.join(', ') : undefined;
}

function dateText(f: LogFilters) {
  const d = (ts: number) => new Date(ts * 1000).toLocaleDateString();
  const now = Date.now() / 1000;
  if (f.since && !f.until) {
    if (Math.abs(now - 86400 - f.since) < 120) return t('Last 24 hours');
    if (Math.abs(now - 7 * 86400 - f.since) < 120) return t('Last 7 days');
    return t('Since {0}', d(f.since));
  }
  if (f.since && f.until) return `${d(f.since)} - ${d(f.until)}`;
  if (f.until) return t('Until {0}', d(f.until));
  return undefined;
}

/** Left part of the log toolbar: text filter, filter components, graph options and new tab. */
export function FilterBar({ onGoTo }: { onGoTo: () => void }) {
  const s = useLogStoreSlice(['filters', 'selection', 'rows', 'refs']);
  const f = s.filters;
  const branchText = useMemo(() => branchFilterText(s), [s, s.refs, f.branches, f.roots]);
  const graphRef = useRef<HTMLSpanElement>(null);
  const history = s.init.mode === 'history';
  const selectedNotInHead = s.selectedRows().some((r) => !r.b);
  return (
    <div class="filter-bar">
      <div class="log-filters">
        <SearchField />
        {s.init.mode !== 'compare' && (
          <FilterChip
            name={t('Branch')}
            tip={t('Filter by Branch')}
            value={branchText}
            fullValue={f.branches.join(', ')}
            onOpen={(el) => {
              const anchor = anchorBelow(el);
              showMenu(branchMenu(s, anchor), anchor);
            }}
            onClear={() => setFilter(s, { branches: [] })}
          />
        )}
        {!history && (
          <FilterChip
            name={t('User')}
            tip={t('Filter by User')}
            value={f.users.length ? f.users.join(', ') : undefined}
            onOpen={async (el) => {
              const anchor = anchorBelow(el);
              showMenu(await userMenu(s, anchor), anchor);
            }}
            onClear={() => setFilter(s, { users: [] })}
          />
        )}
        {!history && (
          <FilterChip
            name={t('Date')}
            tip={t('Filter by Date')}
            value={dateText(f)}
            onOpen={(el) => {
              const anchor = anchorBelow(el);
              showMenu(dateMenu(s, anchor), anchor);
            }}
            onClear={() => setFilter(s, { since: undefined, until: undefined })}
          />
        )}
        {!history && (
          <FilterChip
            name={t('Paths')}
            tip={t('Filter by Paths')}
            value={pathsText(s, f)}
            fullValue={f.paths.length ? f.paths.join(', ') : undefined}
            onOpen={(el) => {
              const anchor = anchorBelow(el);
              showMenu(pathsMenu(s, anchor), anchor);
            }}
            onClear={() => setFilter(s, { paths: [], roots: [] })}
          />
        )}
        {!history && (
          <span ref={graphRef}>
            <ActionButton
              icon="vcslog/intelliSort"
              tip={t('Graph Options')}
              toggled={
                s.options.sort !== 'date' || s.options.firstParent || !!s.options.noMerges || !!s.options.collapseLinear
              }
              menu={() => graphOptionsMenu(s)}
            />
          </span>
        )}
        {!history && <span class="toolbar-separator" />}
        {!history && (
          <ActionButton
            icon="general/openNewTab"
            tip={t('Open New Git Log Tab')}
            shortcut="Alt+G"
            onClick={() => s.newTab()}
          />
        )}
      </div>
      {history ? (
        <>
          <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={() => s.refresh()} />
          <ActionButton
            icon="vcs/diff"
            tip={t('Show Diff')}
            shortcut="Ctrl+D"
            disabled={!historyPreviewTarget(s)}
            onClick={() => runCommitAction(s, 'historyDiff')}
          />
          <ActionButton
            icon="vcs/changes"
            tip={t('Show All Affected Files')}
            disabled={s.selection.size !== 1}
            onClick={() => {
              if (s.selection.size === 1) void s.showAllAffectedFiles([...s.selection][0]);
            }}
          />
          <ActionButton icon="general/show" tip={t('View Options')} menu={() => viewOptionsMenu(s)} />
          <ActionButton
            icon="toolwindows/vcs"
            tip={t('Show in VCS Log')}
            disabled={s.selection.size !== 1}
            onClick={() => runCommitAction(s, 'showInLog')}
          />
        </>
      ) : (
        <>
          <ActionButton icon="general/refresh" tip={t('Refresh')} shortcut="F5" onClick={() => s.refresh()} />
          <ActionButton
            icon="dvcs/cherryPick"
            tip={t('Cherry-Pick')}
            disabled={!selectedNotInHead || s.head.operation !== 'none'}
            onClick={() => runCommitAction(s, 'cherryPick')}
          />
          <ActionButton icon="general/show" tip={t('View Options')} menu={() => viewOptionsMenu(s)} />
          <ActionButton icon="general/search" tip={t('Go To Hash/Branch/Tag')} shortcut="Ctrl+F" onClick={onGoTo} />
        </>
      )}
    </div>
  );
}
