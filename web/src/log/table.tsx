// The commit table (VcsLogGraphTable): virtualized scrolling, graph column, refs, author / date /
// hash / GPG signature columns with drag resizing, multi-selection with keyboard navigation and
// the multi-root color strip. One instance per <LogTabView>.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { memo } from 'preact/compat';
import type { LogRepo, LogUiSettings, RowData } from '../types/bindings';
import { t } from '../lib/l10n';
import { anchorAt } from '../lib/menu';
import { Icon } from '../lib/icons';
import { useDark } from '../lib/theme';
import { GraphCell, graphWidth, ROW_H } from './graph';
import { commitMenu, runCommitAction } from './menus';
import { refLabels, RefLabels } from './refs';
import { useLogSignature, useLogStoreSlice, type LogStore } from './store';
import './logSubject.css';

let dateFormat: Intl.DateTimeFormat | undefined;

/** e.g. `2026/3/20 17:00` (24-hour, local time), localized through Intl.DateTimeFormat. */
export function formatDate(sec: number) {
  dateFormat ??= new Intl.DateTimeFormat(undefined, {
    year: 'numeric',
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
  return dateFormat.format(new Date(sec * 1000));
}

/** VcsLogColorManagerFactory.NEW_UI_ROOT_COLORS_OPENED_STATE (light, dark). */
const ROOT_COLORS: [string, string][] = [
  ['#FFE3EA', '#603239'],
  ['#E3F7E7', '#375239'],
  ['#E3E1F7', '#383275'],
  ['#FFEFE3', '#614438'],
  ['#D5ECEB', '#1D4D4A'],
  ['#FFF5DB', '#5E4D33'],
  ['#FEE4FF', '#562B58'],
  ['#E8E2DD', '#624E3F'],
  ['#D5F2E8', '#0D573C'],
  ['#EFE5FF', '#3B3147'],
  ['#DAF4F5', '#204145'],
  ['#ECE0EC', '#503250'],
  ['#FDF0D7', '#594D36'],
  ['#EBECF0', '#494B57'],
];

export function rootColor(index: number, dark: boolean) {
  const c = ROOT_COLORS[index % ROOT_COLORS.length];
  return dark ? c[1] : c[0];
}

function signatureText(status: string): string {
  switch (status) {
    case 'G':
      return t('Verified signature');
    case 'U':
      return t('Signature with unknown validity');
    case 'X':
      return t('Expired signature');
    case 'Y':
      return t('Signature made by an expired key');
    case 'R':
      return t('Signature made by a revoked key');
    case 'E':
      return t('Signature cannot be checked');
    case 'B':
      return t('Bad signature');
    default:
      return t('Signed');
  }
}

/**
 * GPG Signature column cell (git4idea GitCommitSignatureLogColumn). Subscribes to the signature slice
 * alone, so scrolling / selection never re-renders the signature cells of the visible rows.
 */
function SignatureCell({ hash }: { hash: string }) {
  const sig = useLogSignature(hash);
  const text =
    sig && sig.status !== 'N'
      ? `${signatureText(sig.status)}${sig.signer ? `\n${sig.signer}` : ''}${sig.key ? `\n${t('Key: {0}', sig.key)}` : ''}`
      : undefined;
  return (
    <div class="log-cell signature" style={{ width: 'var(--w-signature)' }} data-tip={text} role="gridcell">
      {sig && sig.status === 'G' && <Icon name="git/verified" />}
      {sig && sig.status !== 'G' && sig.status !== 'N' && <Icon name="git/signed" />}
    </div>
  );
}

/** Focuses this tab's commit table (after opening the log, Esc from a popup). */
export function focusLogTable(store: LogStore) {
  const el = document.getElementById(`log-tab-${store.init.tabId}`)?.querySelector<HTMLElement>('.log-table');
  el?.focus({ preventScroll: true });
}

/** Navigates to a commit by hash (long edge arrows). */
async function jumpTo(store: LogStore, hash: string) {
  const i = store.indexOfHash(hash);
  if (i >= 0) return store.selectIndex(i);
  const r = await store.findCommit(hash);
  if (r) await store.selectIndex(r.index, { hash: r.hash });
}

function isMine(store: LogStore, r: RowData) {
  const me = store.init.me;
  // Like the log's "me" filter, prefer the configured email; a shared name alone is ambiguous.
  // The host trims both values when reading Git config.
  return me.email ? r.ae === me.email : !!me.name && r.an === me.name;
}

interface LogRowProps {
  store: LogStore;
  i: number;
  r: RowData;
  selected: boolean;
  highlightBranch: boolean;
  bold: boolean;
  dim: boolean;
  joinedTop: boolean;
  joinedBottom: boolean;
  repo: LogRepo | undefined;
  gw: number;
  dark: boolean;
  settings: LogUiSettings;
  visibleCols: LogUiSettings['columns'];
  currentBranch: string | undefined;
}

/** One commit row. Memoized: scrolling / selection only re-renders the rows whose props changed. */
function LogRow({
  store: s,
  i,
  r,
  selected,
  highlightBranch,
  bold,
  dim,
  joinedTop,
  joinedBottom,
  repo,
  gw,
  dark,
  settings,
  visibleCols: cols,
  currentBranch,
}: LogRowProps) {
  const labels = refLabels(r.refs, {
    compact: settings.compactRefs,
    showTagNames: settings.showTagNames,
    currentBranch,
  });
  const author = r.an + (r.an !== r.cn ? '*' : '');
  const date = settings.preferCommitDate ? r.ct : r.at;
  // Refs can be visually clipped even when the subject itself fits. Compact mode also puts any
  // automatically hidden metadata here; the commit inspector remains the source for signature details.
  const subjectTip = [
    r.s,
    r.refs.length ? r.refs.join(', ') : '',
    settings.columns.author && !cols.author ? `${t('Author')}: ${r.an} <${r.ae}>` : '',
    settings.columns.date && !cols.date ? `${t('Date')}: ${formatDate(date)}` : '',
    settings.columns.hash && !cols.hash ? `${t('Hash')}: ${r.h}` : '',
  ]
    .filter(Boolean)
    .join('\n');

  return (
    <div
      class={`log-row ${selected ? 'selected' : ''} ${highlightBranch && r.b ? 'current-branch' : ''} ${dim ? 'dim' : ''} ${bold ? 'bold' : ''}`}
      style={{ transform: `translateY(${i * ROW_H + 2}px)` }}
      role="row"
      aria-rowindex={i + 1}
      aria-selected={selected}
      data-index={i}
      onMouseDown={(e) => {
        if (e.button === 2 && selected) return;
        void s.selectIndex(i, { shift: e.shiftKey, toggle: e.ctrlKey || e.metaKey, noScroll: true });
      }}
      onDblClick={() => runCommitAction(s, s.init.mode === 'history' ? 'historyDiff' : 'showDiff')}
      onContextMenu={(e) => {
        e.preventDefault();
        void commitMenu(s, anchorAt(e));
      }}
    >
      {repo && (
        <div
          class={`log-cell root ${settings.showRootNames ? 'named' : ''} ${joinedTop ? 'joined-top' : ''} ${joinedBottom ? 'joined-bottom' : ''}`}
          style={{ background: rootColor(repo.color, dark) }}
          data-tip={`${repo.name}\n${repo.root}`}
        >
          {settings.showRootNames ? repo.name : ''}
        </div>
      )}
      <div class="log-cell subject" role="gridcell">
        <GraphCell
          row={r.g}
          width={gw}
          head={repo ? r.h === repo.head.hash : r.h === s.head.hash}
          onJump={(h) => void jumpTo(s, h)}
        />
        {settings.refsOnLeft && <RefLabels labels={labels} left />}
        <span class="subject-text" data-tip={subjectTip}>
          {r.s}
        </span>
        {!settings.refsOnLeft && <RefLabels labels={labels} />}
      </div>
      {cols.author && (
        <div
          class="log-cell author"
          style={{ width: 'var(--w-author)' }}
          data-tip={`${r.an} <${r.ae}>${r.an !== r.cn ? `\n${t('committed by {0}', r.cn)}` : ''}`}
          role="gridcell"
        >
          {author}
        </div>
      )}
      {cols.date && (
        <div class="log-cell date" style={{ width: 'var(--w-date)' }} role="gridcell">
          {formatDate(date)}
        </div>
      )}
      {cols.hash && (
        <div class="log-cell hash" style={{ width: 'var(--w-hash)' }} role="gridcell">
          {r.h.slice(0, 8)}
        </div>
      )}
      {cols.signature && <SignatureCell hash={r.h} />}
    </div>
  );
}

const LogRowMemo = memo(LogRow);

/** Height of the sticky column header row (px). */
const HEADER_H = 24;
/** Column widths are clamped by a drag, so one column cannot swallow the whole table. */
const MAX_COL_W = 480;
const COMPACT_TABLE_W = 600;
const SUBJECT_RESERVE_W = 230;
const COLUMN_ORDER = ['author', 'date', 'hash', 'signature'] as const;

function fitColumns(settings: LogUiSettings, width: number, rootWidth: number) {
  if (width >= COMPACT_TABLE_W) return settings.columns;
  const columns = { ...settings.columns };
  let budget = Math.max(0, width - rootWidth - SUBJECT_RESERVE_W - 12);
  for (const column of COLUMN_ORDER) {
    const w = settings.columnWidths[column];
    columns[column] = columns[column] && w <= budget;
    if (columns[column]) budget -= w;
  }
  return columns;
}

/** The commit table (VcsLogGraphTable): graph + subject with references, author, date, hash. */
export function LogTable() {
  const s = useLogStoreSlice(['rows', 'selection', 'settings', 'filters', 'loading']);
  const ref = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(600);
  const [width, setWidth] = useState(800);
  const wrap = useRef<HTMLDivElement>(null);
  const frame = useRef(0);
  const checkingReword = useRef(false);
  const cancelResize = useRef<(() => void) | undefined>(undefined);
  useLayoutEffect(() => () => cancelResize.current?.(), []);
  const settings = s.settings;
  const dark = useDark();

  useLayoutEffect(() => {
    const el = ref.current!;
    const saved = s.tableLayoutScroll;
    if (saved?.generation === s.generation && saved.selection === s.selection && saved.details === s.details) {
      el.scrollTop = saved.top;
      setScrollTop(el.scrollTop);
    }
    const ro = new ResizeObserver(() => {
      setHeight(el.clientHeight);
      setWidth(el.clientWidth);
    });
    ro.observe(el);
    return () => {
      ro.disconnect();
      cancelAnimationFrame(frame.current);
    };
  }, [s]);

  // Scroll requests from the store (navigation, keyboard).
  useEffect(() => {
    if (s.scrollTo === undefined) return;
    const el = ref.current!;
    const i = s.scrollTo;
    s.scrollTo = undefined;
    // Rows start below the sticky header inside the scroll container.
    const top = i * ROW_H + HEADER_H;
    if (top < el.scrollTop + HEADER_H) el.scrollTop = Math.max(0, top - HEADER_H - ROW_H);
    else if (top + ROW_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_H * 3 - el.clientHeight;
  });

  const first = Math.max(0, Math.floor((scrollTop - HEADER_H) / ROW_H) - 10);
  const last = Math.min(s.total, Math.ceil((scrollTop - HEADER_H + height) / ROW_H) + 10);

  useEffect(() => {
    void s.ensureRows(first, last + (s.done ? 0 : 1));
  }, [first, last, s.total, s.generation]);

  const visible: { i: number; r: RowData | undefined }[] = [];
  for (let i = first; i < last; i++) visible.push({ i, r: s.rows.get(i) });

  useEffect(() => {
    if (settings.columns.signature) void s.loadSignatures(visible.map((v) => v.r?.h).filter((h): h is string => !!h));
  }, [first, last, s.rows.size, s.generation, settings.columns.signature]);

  const cw = settings.columnWidths;
  const multiRoot = s.init.multi;
  const rootWidth = multiRoot ? (settings.showRootNames ? 100 : 10) : 0;
  const compact = width < COMPACT_TABLE_W;
  const cols = useMemo(() => fitColumns(settings, width, rootWidth), [settings, width, rootWidth]);
  // The graph column keeps the width of the widest loaded row (quantized), so scrolling rows with fewer lanes
  // does not shift every column left and right. In a narrow table it gives way to the subject text instead of
  // eating the whole subject cell.
  const fixedCols =
    rootWidth +
    (cols.author ? cw.author : 0) +
    (cols.date ? cw.date : 0) +
    (cols.hash ? cw.hash : 0) +
    (cols.signature ? cw.signature : 0) +
    12;
  const graphMax = Math.max(40, Math.min(Math.max(60, width * 0.4), width - fixedCols - 140));
  const gw = Math.min(graphWidth(Math.ceil(s.maxLanes / 2) * 2), graphMax);
  const currentBranch = s.currentBranch;
  const filteredToHead =
    s.filters.branches.length === 1 && (s.filters.branches[0] === 'HEAD' || s.filters.branches[0] === currentBranch);
  // Like IntelliJ, the current branch is only highlighted when the log also shows commits outside of it;
  // when every loaded commit is in the current branch the highlight would only hide the selection.
  const highlightBranch =
    settings.highlightCurrentBranch && !filteredToHead && s.init.mode === 'log' && s.anyOutsideHead;

  const onScroll = () => {
    if (!ref.current) return;
    s.tableLayoutScroll = {
      generation: s.generation,
      selection: s.selection,
      details: s.details,
      top: ref.current.scrollTop,
    };
    if (frame.current) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = 0;
      if (ref.current) setScrollTop(ref.current.scrollTop);
    });
  };

  // Match the menu eligibility before opening a reword editor. The active host
  // repository can still be the previous clone while a tab switch is pending.
  const reword = async () => {
    const rows = s.selectedRows();
    if (checkingReword.current || rows.length !== 1 || s.selection.size !== 1) return;
    const [row] = rows;
    const root = row.r != null ? s.repos[row.r]?.root : s.init.multi ? undefined : s.root;
    if (!root) return;
    const stale = s.selectionGuard();
    const hashes = [row.h];
    checkingReword.current = true;
    try {
      const info = await s.contextInfo(hashes);
      if (
        stale() ||
        document.activeElement !== ref.current ||
        !info.inHead ||
        info.mixedRoots ||
        info.operation !== 'none'
      )
        return;
      s.sendAction('commit', { id: 'reword', root, hashes });
    } catch (error) {
      if (!stale()) s.cb.onError?.(error);
    } finally {
      checkingReword.current = false;
    }
  };

  const onKey = (e: KeyboardEvent) => {
    const i = s.lead;
    const page = Math.max(1, Math.floor(height / ROW_H) - 1);
    const go = (j: number) => {
      e.preventDefault();
      void s.selectIndex(Math.max(0, Math.min(s.total - 1, j)), { shift: e.shiftKey });
    };
    const ctrl = e.ctrlKey || e.metaKey;
    switch (e.key) {
      case 'ArrowDown':
        return go(i + 1);
      case 'ArrowUp':
        return go(i - 1);
      case 'PageDown':
        return go(i + page);
      case 'PageUp':
        return go(i - page);
      case 'Home':
        return go(0);
      case 'End':
        return go(s.total - 1);
      case 'ArrowRight':
        e.preventDefault();
        return void goToRelative(s, 'parent');
      case 'ArrowLeft':
        e.preventDefault();
        return void goToRelative(s, 'child');
      case 'Enter':
      case 'F4':
        e.preventDefault();
        return runCommitAction(s, s.init.mode === 'history' ? 'historyDiff' : 'showDiff');
      case 'F2':
        if (e.isComposing || e.keyCode === 229 || ctrl || e.altKey || e.shiftKey) return;
        e.preventDefault();
        if (!e.repeat) void reword();
        return;
      case 'ContextMenu': {
        e.preventDefault();
        const row = ref.current!.querySelector('.log-row.selected');
        const r = row?.getBoundingClientRect();
        void commitMenu(s, r ? { x: r.left + 40, y: r.bottom } : { x: 100, y: 100 });
        return;
      }
    }
    // Cmd+Shift+C belongs to the Git Console of the shell; only plain Cmd+C copies the hashes.
    if (ctrl && !e.shiftKey && e.key.toLowerCase() === 'c') {
      e.preventDefault();
      s.copyText(
        s
          .selectedRows()
          .map((r) => r.h)
          .join(' '),
      );
    } else if (ctrl && !e.shiftKey && e.key.toLowerCase() === 'd') {
      e.preventDefault();
      runCommitAction(s, s.init.mode === 'history' ? 'historyDiff' : 'showDiff');
    } else if (ctrl && !e.shiftKey && e.key.toLowerCase() === 'a') {
      e.preventDefault();
      void s.selectAll();
    }
  };

  const startResize = (col: 'author' | 'date' | 'hash', e: MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    cancelResize.current?.();
    const startX = e.clientX;
    const startW = cw[col];
    let latest = startW;
    const move = (ev: MouseEvent) => {
      latest = Math.min(MAX_COL_W, Math.max(40, startW - (ev.clientX - startX)));
      // The dragged column follows through a CSS variable: no store emit and no row re-render per mousemove.
      wrap.current?.style.setProperty(`--w-${col}`, `${latest}px`);
    };
    const cleanup = () => {
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', up);
      wrap.current?.style.setProperty(`--w-${col}`, `${startW}px`);
      cancelResize.current = undefined;
    };
    const up = () => {
      cleanup();
      // Persist once (the host answers with a settings event, which re-renders from the stored widths).
      s.updateSettings({ columnWidths: { ...s.settings.columnWidths, [col]: latest } });
    };
    cancelResize.current = cleanup;
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', up);
  };

  // Right edges of the fixed columns, for the invisible resize handles.
  const resizers: { col: 'author' | 'date' | 'hash'; right: number }[] = [];
  let right = 6 + (cols.signature ? cw.signature : 0);
  if (cols.hash) {
    resizers.push({ col: 'hash', right: right + cw.hash });
    right += cw.hash;
  }
  if (cols.date) {
    resizers.push({ col: 'date', right: right + cw.date });
    right += cw.date;
  }
  if (cols.author) resizers.push({ col: 'author', right: right + cw.author });

  const emptyFilters =
    !s.filters.text &&
    !s.filters.users.length &&
    !s.filters.paths.length &&
    !s.filters.roots?.length &&
    !s.filters.branches.length &&
    !s.filters.since &&
    !s.filters.until;
  // Column widths live in CSS variables on the table: a drag rewrites them without re-rendering the rows.
  const widthVars = {
    '--w-author': `${cw.author}px`,
    '--w-date': `${cw.date}px`,
    '--w-hash': `${cw.hash}px`,
    '--w-signature': `${cw.signature}px`,
  } as Record<string, string>;

  return (
    <div class="table-wrap" ref={wrap} style={widthVars}>
      {s.loading && <div class="loading-bar" />}
      <div
        class={`log-table${compact ? ' log-table-narrow' : ''}`}
        ref={ref}
        tabIndex={0}
        role="grid"
        aria-rowcount={s.total}
        aria-label={t('Commits')}
        onScroll={onScroll}
        onKeyDown={onKey}
      >
        {/* Sticky header inside the scroll container: its widths and the resize handles cannot drift from the rows. */}
        <div class="log-header" role="row" style={{ height: `${HEADER_H}px` }}>
          {multiRoot && <div class={`log-cell root-head ${settings.showRootNames ? 'named' : ''}`} />}
          <div class="log-cell subject" role="columnheader">
            {t('Subject')}
          </div>
          {cols.author && (
            <div class="log-cell author" style={{ width: 'var(--w-author)' }} role="columnheader">
              {t('Author')}
            </div>
          )}
          {cols.date && (
            <div class="log-cell date" style={{ width: 'var(--w-date)' }} role="columnheader">
              {t('Date')}
            </div>
          )}
          {cols.hash && (
            <div class="log-cell hash" style={{ width: 'var(--w-hash)' }} role="columnheader">
              {t('Hash')}
            </div>
          )}
          {cols.signature && (
            <div class="log-cell signature" style={{ width: 'var(--w-signature)' }} role="columnheader">
              {t('Signature')}
            </div>
          )}
          {resizers.map((rz) => (
            <div
              key={rz.col}
              class="col-resizer"
              role="separator"
              aria-orientation="vertical"
              style={{ right: `${rz.right - 3}px` }}
              onMouseDown={(e) => startResize(rz.col, e)}
            />
          ))}
        </div>
        <div style={{ height: `${Math.max(s.total, 0) * ROW_H + 8}px`, position: 'relative' }} role="rowgroup">
          {visible.map(({ i, r }) => {
            if (!r)
              return (
                <div
                  key={`p${i}`}
                  class="log-row placeholder"
                  style={{ transform: `translateY(${i * ROW_H + 2}px)` }}
                />
              );
            const merge = r.p.length > 1;
            const picked = !!s.cherryPick?.nonPicked && !s.cherryPick.nonPicked.has(r.h);
            const repo = s.repoOf(r);
            const bold = (settings.highlightMyCommits && isMine(s, r)) || (settings.highlightMergeCommits && merge);
            // Merged commits are only dimmed when they are not bold (Merge Commits highlighter off).
            const dim = (merge || picked) && (picked || !(settings.highlightMergeCommits && merge));
            return (
              <LogRowMemo
                key={r.h}
                store={s}
                i={i}
                r={r}
                selected={s.selection.has(r.h)}
                highlightBranch={highlightBranch}
                bold={bold}
                dim={dim}
                joinedTop={s.rows.get(i - 1)?.r === r.r}
                joinedBottom={s.rows.get(i + 1)?.r === r.r}
                repo={repo}
                gw={gw}
                dark={dark}
                settings={settings}
                visibleCols={cols}
                currentBranch={currentBranch}
              />
            );
          })}
        </div>
      </div>
      {!s.loading && s.total === 0 && (
        <div class="table-status" role="status" aria-live="polite">
          {s.error ? (
            <span class="error-text">{s.error}</span>
          ) : !emptyFilters ? (
            <>
              {t('No commits matching filters')}
              <br />
              <button
                type="button"
                class="ui-link"
                onClick={() =>
                  void s.setFilters({
                    ...s.filters,
                    branches: [],
                    users: [],
                    paths: [],
                    roots: [],
                    text: '',
                    since: undefined,
                    until: undefined,
                  })
                }
              >
                {t('Reset filters')}
              </button>
            </>
          ) : (
            <>
              {t('No changes committed.')}
              <br />
              <button type="button" class="ui-link" onClick={() => s.sendCommand('ideagittool.commit')}>
                {t('Commit local changes')}
              </button>
            </>
          )}
        </div>
      )}
    </div>
  );
}

/** Go to Parent / Child Commit (Right / Left keys). */
export async function goToRelative(store: LogStore, dir: 'parent' | 'child', row = store.rows.get(store.lead)) {
  if (!row || (store.init.multi && !store.repoOf(row))) return;
  // A popup may outlive its keyboard lead or even its model. Never follow another clone's edge.
  const origin = store.indexOfHash(row.h);
  if (store.rows.get(origin) !== row) return;
  if (dir === 'parent') {
    const p = row.p[0];
    if (!p) return;
    const selection = store.selection;
    let i = store.indexOfHash(p);
    for (let n = 0; i < 0 && n < 20 && !store.done; n++) {
      await store.ensureRows(origin, origin + 400 * (n + 1));
      if (store.rows.get(origin) !== row || store.selection !== selection) return;
      i = store.indexOfHash(p);
    }
    if (i >= 0 && store.rows.get(i)?.r === row.r) await store.selectIndex(i);
  } else {
    for (let i = origin - 1; i >= 0; i--) {
      const r = store.rows.get(i);
      if (r && r.r === row.r && r.p.includes(row.h)) return store.selectIndex(i);
    }
  }
}
