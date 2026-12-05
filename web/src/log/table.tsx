// The commit table (VcsLogGraphTable): virtualized scrolling, graph column, refs, author / date /
// hash / GPG signature columns with drag resizing, multi-selection with keyboard navigation and
// the multi-root color strip. One instance per <LogTabView>.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { RowData } from '../types/generated';
import { t } from '../lib/l10n';
import { anchorAt } from '../lib/menu';
import { Icon } from '../lib/icons';
import { useDark } from '../lib/theme';
import { GraphCell, graphWidth, ROW_H } from './graph';
import { commitMenu, runCommitAction } from './menus';
import { refLabels, RefLabels } from './refs';
import { useLogStore, type LogStore } from './store';

/** e.g. `2026/3/20, 17:00` (24-hour, local time). */
export function formatDate(sec: number) {
  const d = new Date(sec * 1000);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}/${d.getMonth() + 1}/${d.getDate()}, ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** VcsLogColorManagerFactory.NEW_UI_ROOT_COLORS_OPENED_STATE (light, dark). */
const ROOT_COLORS: [string, string][] = [
  ['#FFE3EA', '#603239'], ['#E3F7E7', '#375239'], ['#E3E1F7', '#383275'], ['#FFEFE3', '#614438'], ['#D5ECEB', '#1D4D4A'],
  ['#FFF5DB', '#5E4D33'], ['#FEE4FF', '#562B58'], ['#E8E2DD', '#624E3F'], ['#D5F2E8', '#0D573C'], ['#EFE5FF', '#3B3147'],
  ['#DAF4F5', '#204145'], ['#ECE0EC', '#503250'], ['#FDF0D7', '#594D36'], ['#EBECF0', '#494B57'],
];

export function rootColor(index: number, dark: boolean) {
  const c = ROOT_COLORS[index % ROOT_COLORS.length];
  return dark ? c[1] : c[0];
}

const SIGNATURE_TEXT: Record<string, string> = {
  G: t('Verified signature'),
  U: t('Signature with unknown validity'),
  X: t('Expired signature'),
  Y: t('Signature made by an expired key'),
  R: t('Signature made by a revoked key'),
  E: t('Signature cannot be checked'),
  B: t('Bad signature'),
};

/** GPG Signature column cell (git4idea GitCommitSignatureLogColumn). */
function SignatureCell({ hash, width }: { hash: string; width: number }) {
  const store = useLogStore();
  const sig = store.signatures.get(hash);
  const text = sig && sig.status !== 'N' ? `${SIGNATURE_TEXT[sig.status] ?? t('Signed')}${sig.signer ? `\n${sig.signer}` : ''}${sig.key ? `\n${t('Key: {0}', sig.key)}` : ''}` : undefined;
  return (
    <div class="cell signature" style={{ width: `${width}px` }} data-tip={text}>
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
  return (me.email && r.ae === me.email) || (me.name && r.an === me.name);
}

/** The commit table (VcsLogGraphTable): graph + subject with references, author, date, hash. */
export function LogTable() {
  const s = useLogStore();
  const ref = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(600);
  const [width, setWidth] = useState(800);
  const [sbw, setSbw] = useState(0);
  const settings = s.settings;
  const dark = useDark();

  useLayoutEffect(() => {
    const el = ref.current!;
    const ro = new ResizeObserver(() => {
      setHeight(el.clientHeight);
      setWidth(el.clientWidth);
      setSbw(el.offsetWidth - el.clientWidth);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Scroll requests from the store (navigation, keyboard).
  useEffect(() => {
    if (s.scrollTo === undefined) return;
    const el = ref.current!;
    const i = s.scrollTo;
    s.scrollTo = undefined;
    const top = i * ROW_H;
    if (top < el.scrollTop) el.scrollTop = Math.max(0, top - ROW_H * 2);
    else if (top + ROW_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_H * 3 - el.clientHeight;
  });

  const first = Math.max(0, Math.floor(scrollTop / ROW_H) - 10);
  const last = Math.min(s.total, Math.ceil((scrollTop + height) / ROW_H) + 10);

  useEffect(() => {
    void s.ensureRows(first, last + (s.done ? 0 : 1));
  }, [first, last, s.total, s.generation]);

  const visible: { i: number; r: RowData | undefined }[] = [];
  for (let i = first; i < last; i++) visible.push({ i, r: s.rows.get(i) });

  useEffect(() => {
    if (settings.columns.signature) void s.loadSignatures(visible.map(v => v.r?.h).filter((h): h is string => !!h));
  }, [first, last, s.rows.size, s.generation, settings.columns.signature]);

  const lanes = useMemo(() => Math.max(1, ...visible.map(v => v.r?.g.width ?? 1)), [first, last, s.rows.size, s.generation]);
  const gw = Math.min(graphWidth(lanes), Math.max(60, width * 0.4));
  const cols = settings.columns;
  const cw = settings.columnWidths;
  const currentBranch = s.currentBranch;
  const filteredToHead = s.filters.branches.length === 1 && (s.filters.branches[0] === 'HEAD' || s.filters.branches[0] === currentBranch);
  // Like IntelliJ, the current branch is only highlighted when the log also shows commits outside of it;
  // when every loaded commit is in the current branch the highlight would only hide the selection.
  const anyOutsideHead = useMemo(() => {
    for (const r of s.rows.values()) if (!r.b) return true;
    return false;
  }, [s.rows.size, s.generation]);
  const highlightBranch = settings.highlightCurrentBranch && !filteredToHead && s.init.mode === 'log' && anyOutsideHead;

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
        e.preventDefault();
        return runCommitAction(s, 'reword');
      case 'ContextMenu': {
        e.preventDefault();
        const row = ref.current!.querySelector('.log-row.selected');
        const r = row?.getBoundingClientRect();
        void commitMenu(s, r ? { x: r.left + 40, y: r.bottom } : { x: 100, y: 100 });
        return;
      }
    }
    if (ctrl && e.key.toLowerCase() === 'c') {
      e.preventDefault();
      s.copyText(s.selectedRows().map(r => r.h).join(' '));
    } else if (ctrl && e.key.toLowerCase() === 'd') {
      e.preventDefault();
      runCommitAction(s, s.init.mode === 'history' ? 'historyDiff' : 'showDiff');
    } else if (ctrl && e.key.toLowerCase() === 'a') {
      e.preventDefault();
      void (async () => {
        await s.ensureRows(0, s.total);
        s.selection = new Set([...s.rows.values()].map(r => r.h));
        s.emit();
        s.scheduleDetails();
      })();
    }
  };

  const startResize = (col: 'author' | 'date' | 'hash', e: MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = cw[col];
    const move = (ev: MouseEvent) => {
      s.settings = { ...s.settings, columnWidths: { ...s.settings.columnWidths, [col]: Math.max(40, startW - (ev.clientX - startX)) } };
      s.emit();
    };
    const up = () => {
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', up);
      // The resize mutated the local settings directly; persist the new widths on the host.
      s.updateSettings({ columnWidths: s.settings.columnWidths });
    };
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

  return (
    <div class="table-wrap">
      {s.loading && <div class="loading-bar" />}
      <div
        class="log-table"
        ref={ref}
        tabIndex={0}
        onScroll={e => setScrollTop((e.currentTarget as HTMLElement).scrollTop)}
        onKeyDown={onKey}
      >
        <div style={{ height: `${Math.max(s.total, 0) * ROW_H + 8}px`, position: 'relative' }}>
          {visible.map(({ i, r }) => {
            if (!r) return <div key={`p${i}`} class="log-row" style={{ top: `${i * ROW_H + 2}px` }} />;
            const labels = refLabels(r.refs, { compact: settings.compactRefs, showTagNames: settings.showTagNames, currentBranch });
            const merge = r.p.length > 1;
            const picked = !!s.cherryPick?.nonPicked && !s.cherryPick.nonPicked.has(r.h);
            const dim = merge || picked;
            const bold = (settings.highlightMyCommits && isMine(s, r)) || (settings.highlightMergeCommits && merge);
            const cls = [
              'log-row',
              s.selection.has(r.h) ? 'selected' : '',
              highlightBranch && r.b ? 'current-branch' : '',
              dim && (picked || !(settings.highlightMergeCommits && merge)) ? 'dim' : '',
              bold ? 'bold' : '',
            ].join(' ');
            const author = r.an + (r.an !== r.cn ? '*' : '');
            const date = settings.preferCommitDate ? r.ct : r.at;
            const repo = s.repoOf(r);
            return (
              <div
                key={r.h}
                class={cls}
                style={{ top: `${i * ROW_H + 2}px` }}
                onMouseDown={e => {
                  if (e.button === 2 && s.selection.has(r.h)) return;
                  void s.selectIndex(i, { shift: e.shiftKey, toggle: e.ctrlKey || e.metaKey, noScroll: true });
                }}
                onDblClick={() => runCommitAction(s, s.init.mode === 'history' ? 'historyDiff' : 'showDiff')}
                onContextMenu={e => {
                  e.preventDefault();
                  void commitMenu(s, anchorAt(e));
                }}
              >
                {repo && (
                  <div
                    class={`cell root ${settings.showRootNames ? 'named' : ''} ${s.rows.get(i - 1)?.r === r.r ? 'joined-top' : ''} ${s.rows.get(i + 1)?.r === r.r ? 'joined-bottom' : ''}`}
                    style={{ background: rootColor(repo.color, dark) }}
                    data-tip={`${repo.name}\n${repo.root}`}
                  >
                    {settings.showRootNames ? repo.name : ''}
                  </div>
                )}
                <div class="cell subject">
                  <GraphCell row={r.g} width={gw} head={repo ? r.h === repo.head.hash : r.h === s.head.hash} onJump={h => void jumpTo(s, h)} />
                  {settings.refsOnLeft && <RefLabels labels={labels} left />}
                  <span class="subject-text" data-tip={r.s.length > 80 ? r.s : undefined}>
                    {r.s}
                  </span>
                  {!settings.refsOnLeft && <RefLabels labels={labels} />}
                </div>
                {cols.author && (
                  <div class="cell author" style={{ width: `${cw.author}px` }} data-tip={`${r.an} <${r.ae}>${r.an !== r.cn ? `\n${t('committed by {0}', r.cn)}` : ''}`}>
                    {author}
                  </div>
                )}
                {cols.date && (
                  <div class="cell date" style={{ width: `${cw.date}px` }}>
                    {formatDate(date)}
                  </div>
                )}
                {cols.hash && (
                  <div class="cell hash" style={{ width: `${cw.hash}px` }}>
                    {r.h.slice(0, 8)}
                  </div>
                )}
                {cols.signature && <SignatureCell hash={r.h} width={cw.signature} />}
              </div>
            );
          })}
        </div>
      </div>
      {resizers.map(rz => (
        <div key={rz.col} class="col-resizer" style={{ right: `${rz.right + sbw - 3}px` }} onMouseDown={e => startResize(rz.col, e)} />
      ))}
      {!s.loading && s.total === 0 && (
        <div class="table-status">
          {s.error ? <span class="error-text">{s.error}</span> : s.filters.text || s.filters.users.length || s.filters.paths.length || s.filters.branches.length || s.filters.since || s.filters.until ? (
            <>
              {t('No commits matching filters')}
              <br />
              <span class="link" onClick={() => void s.setFilters({ ...s.filters, branches: [], users: [], paths: [], text: '', since: undefined, until: undefined })}>
                {t('Reset filters')}
              </span>
            </>
          ) : (
            <>
              {t('No changes committed.')}
              <br />
              <span class="link" onClick={() => s.sendCommand('ideagittool.commit')}>
                {t('Commit local changes')}
              </span>
            </>
          )}
        </div>
      )}
    </div>
  );
}

/** Go to Parent / Child Commit (Right / Left keys). */
export async function goToRelative(store: LogStore, dir: 'parent' | 'child') {
  const row = store.rows.get(store.lead);
  if (!row) return;
  if (dir === 'parent') {
    const p = row.p[0];
    if (!p) return;
    let i = store.indexOfHash(p);
    for (let n = 0; i < 0 && n < 20 && !store.done; n++) {
      await store.ensureRows(store.lead, store.lead + 400 * (n + 1));
      i = store.indexOfHash(p);
    }
    if (i >= 0) await store.selectIndex(i);
  } else {
    for (let i = store.lead - 1; i >= 0; i--) {
      const r = store.rows.get(i);
      if (r?.p.includes(row.h)) return store.selectIndex(i);
    }
  }
}
