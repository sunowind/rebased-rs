// <LogTabView /> — one Git log tab of the workbench (main log / file history / compare refs /
// filtered tab). The shell mounts one instance per tab and passes the LogInit payload it got from
// `log.openTab`; all state is per-tab (LogStore + LogStoreContext) and all RPC goes over the
// routed instance scope `log:<tabId>` (docs/CONTRACTS.md §2.3 / §7).

import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { Change, LogFilters, LogInit } from '../types/bindings';
import { Split } from '../lib/components';
import { GitOperationBanner } from '../lib/gitOperationBanner';
import { Icon } from '../lib/icons';
import { shortcutKey } from '../lib/keys';
import { getLanguage, t } from '../lib/l10n';
import { onThemeChange } from '../lib/theme';
import { BranchesPanel } from './branches';
import { DiffPreview, RightPanel } from './changes';
import { FilterBar } from './filterBar';
import { updateGraphTheme } from './graph';
import { REF_MASK } from './refs';
import { createLogStore, LogStoreContext, useLogStoreSlice } from './store';
import { focusLogTable, LogTable } from './table';
import './log.css';

export interface LogTabViewProps {
  /** Tab id; routes every RPC of this tab to the scope `log:<tabId>`. */
  tabId: string;
  active?: boolean;
  /** Initial payload from `log.openTab` (rows come lazily over `rows`). */
  initial: LogInit;
  /** Opens a new filtered log tab; falls back to the scoped `action newTab` when omitted. */
  onNewTab?: (filters: LogFilters) => void;
  /** Reveal a captured history revision in this repository's main log. */
  onShowInLog?: (hash: string) => void;
  /** A single path, bounded by the captured commit and its ancestors. */
  onFileHistory?: (root: string, path: string, hash: string) => void;
  /** Opens the blame view for a file; falls back to the scoped `openBlame` when omitted. */
  onOpenBlame?: (root: string, path: string, revision: string) => void;
  /**
   * Opens a file in the built-in viewer (`file` tab): `Edit Source (F4)`, the changes-browser
   * context menu and the diff-preview toolbar use it; the external editor stays available.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
  /** Opens a file diff in a shell `diff` tab; falls back to the standalone diff window when omitted. */
  onOpenDiff?: (change: Change, left: string, right: string, files?: Change[]) => void;
  /** Lets the shell tab strip refresh this same store while its view is mounted. */
  registerRefresh?: (tabId: string, refresh: () => void) => () => void;
  /** Surfaces RPC errors from fire-and-forget log actions. */
  onError?: (error: unknown) => void;
}

/** "Go To Hash/Branch/Tag" popup (Ctrl+F). */
function GoTo({ onClose }: { onClose: () => void }) {
  const s = useLogStoreSlice(['refs']);
  const [value, setValue] = useState('');
  const [error, setError] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const blurTimer = useRef<number | undefined>(undefined);
  useEffect(() => {
    input.current?.focus();
    return () => clearTimeout(blurTimer.current);
  }, []);
  const go = async () => {
    const q = value.trim();
    if (!q) return;
    const local = s.refs.find((r) => r.name === q)?.hash ?? q;
    const i = s.indexOfHash(local);
    if (i >= 0) {
      clearTimeout(blurTimer.current);
      await s.selectIndex(i);
      onClose();
      focusLogTable(s);
      return;
    }
    const r = await s.findCommit(q);
    if (r) {
      clearTimeout(blurTimer.current);
      await s.selectIndex(r.index, { hash: r.hash });
      onClose();
      focusLogTable(s);
    } else setError(true);
  };
  // The datalist only renders the refs matching the typed text (capped), not every ref of a huge repository.
  const query = value.trim().toLowerCase();
  const matches = (
    query ? s.refs.filter((r) => r.name.toLowerCase().includes(query) || r.hash.startsWith(query)) : s.refs
  ).slice(0, 200);
  return (
    <div class="go-to">
      <input
        ref={input}
        class={`text-field ${error ? 'error' : ''}`}
        placeholder={t('Enter hash or branch/tag name')}
        value={value}
        list={`go-to-refs-${s.init.tabId}`}
        onInput={(e) => {
          setValue((e.currentTarget as HTMLInputElement).value);
          setError(false);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') void go();
          if (e.key === 'Escape') {
            clearTimeout(blurTimer.current);
            onClose();
            focusLogTable(s);
          }
        }}
        onBlur={() => {
          clearTimeout(blurTimer.current);
          blurTimer.current = window.setTimeout(onClose, 150);
        }}
      />
      <datalist id={`go-to-refs-${s.init.tabId}`}>
        {matches.map((r) => (
          <option key={r.fullName} value={r.name} />
        ))}
      </datalist>
    </div>
  );
}

/** "Commits in <b>ref</b> that are not in <b>with</b>", with the ref names in bold in the translated text. */
function commitsNotIn(ref: string, other: string) {
  return t('Commits in {0} that are not in {1}')
    .split(/(\{[01]\})/)
    .map((p, i) => (p === '{0}' ? <b key={i}>{ref}</b> : p === '{1}' ? <b key={i}>{other}</b> : p));
}

/** "Rebasing 'main' is in progress [in repo]". */
function operationText(op: string, branch: string | undefined, repo: string | undefined) {
  if (repo !== undefined)
    return branch ? t("{0} '{1}' is in progress in {2}", op, branch, repo) : t('{0} is in progress in {1}', op, repo);
  return branch ? t("{0} '{1}' is in progress", op, branch) : t('{0} is in progress', op);
}

function CompareBanner() {
  const s = useLogStoreSlice(['refs']);
  const c = s.init.compare;
  if (!c) return null;
  const label = (ref: string) => ref.replace(/^refs\/(heads|remotes)\//, '');
  return (
    <div class="ui-banner compare-banner">
      <Icon name="vcs/diff" />
      <span>{commitsNotIn(label(c.ref), label(c.with))}</span>
      <span class="spacer" />
      <button
        type="button"
        class="ui-link"
        onClick={() => s.sendCommand('ideagittool.compareRefs', { root: s.root, ref: c.with, with: c.ref })}
      >
        {t('Swap Branches')}
      </button>
      <button type="button" class="ui-link" disabled>
        {t('Show Files Diff')} ({t('Not supported')})
      </button>
    </div>
  );
}

function OperationBanner() {
  const s = useLogStoreSlice(['refs']);
  if (s.init.mode !== 'log') return null;
  // In a multi-root log every repository with an ongoing operation gets a banner.
  const repos = s.init.multi
    ? s.repos.filter((r) => r.head.operation !== 'none')
    : s.head.operation !== 'none'
      ? [{ root: s.root, name: '', head: s.head }]
      : [];
  const names: Record<string, string> = {
    rebase: t('Rebasing'),
    merge: t('Merging'),
    'cherry-pick': t('Cherry-picking'),
    revert: t('Reverting'),
    bisect: t('Bisecting'),
    am: t('Applying patches'),
  };
  return (
    <>
      {repos.map((r) => {
        const op = r.head.operation;
        const branch = r.head.detached ? undefined : (r.head.branch ?? undefined);
        const label = s.repos.some((other) => other.root !== r.root && other.name === r.name) ? r.root : r.name;
        return (
          <GitOperationBanner
            key={JSON.stringify([r.root, op, r.head.hash, r.head.rebaseAbortToken])}
            repo={{ root: r.root, operation: op, rebaseAbortToken: r.head.rebaseAbortToken }}
            text={operationText(names[op] ?? op, branch, s.init.multi ? label : undefined)}
            logCommand={(id, target) => s.sendCommand(id, target)}
          />
        );
      })}
    </>
  );
}

// Budget room for the subject, filters, and graph using the Log pane itself, not the window width.
const COMPACT_LOG_PANE_WIDTH = 850;

/** Tab content; needs the LogStoreContext provider above it. */
function LogTabBody({ onOpenFile }: { onOpenFile?: (root: string, path: string, line?: number) => void }) {
  const openFile = onOpenFile;
  const s = useLogStoreSlice(['settings', 'refs']);
  const [goTo, setGoTo] = useState(false);
  const settings = s.settings;
  const history = s.init.mode === 'history';
  const allowBranches = !history && s.init.mode !== 'compare';
  const showBranches = settings.showBranches && allowBranches;
  const tabId = s.init.tabId;
  const root = useRef<HTMLDivElement>(null);
  const [compact, setCompact] = useState(false);
  const previewRight = settings.showDiffPreview && settings.diffPreviewLocation === 'right' && !compact;
  const previewBottom = settings.showDiffPreview && !previewRight;

  useLayoutEffect(() => {
    const pane = root.current;
    if (!pane) return;
    const measure = () => {
      if (pane.clientWidth > 0) setCompact(pane.clientWidth < COMPACT_LOG_PANE_WIDTH);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(pane);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    /** Text fields and editors own their keys (typing must never be swallowed by the tab). */
    const isEditable = (target: EventTarget | null) => {
      const el = target as HTMLElement | null;
      if (!el) return false;
      const tag = el.tagName;
      return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable;
    };
    const onKey = (e: KeyboardEvent) => {
      // Several log tabs can be mounted at once. The focused tab always reacts; when the focus is elsewhere
      // (the shell, a toolbar button) the visible tab still handles its shortcuts, unless a modal dialog is
      // open or another text field has the focus.
      const el = document.getElementById(`log-tab-${tabId}`);
      if (!el) return;
      if (!el.contains(e.target as Node)) {
        if (document.querySelector('.modal-backdrop') || isEditable(e.target) || el.getClientRects().length === 0)
          return;
      }
      const ctrl = e.ctrlKey || e.metaKey;
      if (ctrl && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        setGoTo(true);
      } else if (ctrl && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'l') {
        e.preventDefault();
        el.querySelector<HTMLElement>('.text-filter-input')?.focus();
      } else if (ctrl && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'r') {
        e.preventDefault();
        s.refresh();
      } else if (e.altKey && !ctrl && !e.shiftKey && shortcutKey(e) === 'g') {
        if (
          e.defaultPrevented ||
          e.isComposing ||
          e.keyCode === 229 ||
          e.repeat ||
          document.querySelector('.palette-backdrop')
        )
          return;
        e.preventDefault();
        s.newTab();
      } else if (e.key === 'F5' && !ctrl && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        s.refresh();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [tabId]);

  const center = (
    <div class="log-center">
      <FilterBar onGoTo={() => setGoTo(true)} />
      <CompareBanner />
      <OperationBanner />
      <div style={{ position: 'relative', flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
        {goTo && <GoTo onClose={() => setGoTo(false)} />}
        {previewBottom ? (
          <Split
            vertical
            persistKey={compact ? 'logCompactDiffPreviewHeight' : 'diffPreviewSize'}
            initial={compact ? 160 : settings.diffPreviewSize}
            second
            min={80}
          >
            <LogTable />
            <DiffPreview onOpenFile={openFile} />
          </Split>
        ) : (
          <LogTable />
        )}
      </div>
    </div>
  );

  const withRight = (
    <Split
      key={compact ? 'log-inspector-bottom' : 'log-inspector-right'}
      vertical={compact}
      persistKey={compact ? 'logCompactInspectorHeight' : 'rightWidth'}
      initial={compact ? 180 : settings.rightWidth}
      second
      min={compact ? 100 : 160}
      max={compact ? 250 : undefined}
    >
      {center}
      <RightPanel onOpenFile={openFile} compact={compact} />
    </Split>
  );
  // Diff Preview Location: Right puts the preview next to the changes browser.
  const main = previewRight ? (
    <Split persistKey="diffPreviewRightWidth" initial={Math.max(320, settings.diffPreviewSize)} second min={200}>
      {withRight}
      <DiffPreview onOpenFile={openFile} />
    </Split>
  ) : (
    withRight
  );

  return (
    <div class={`log-root${compact ? ' log-root-compact' : ''}`} ref={root}>
      {allowBranches && !showBranches && (
        <div class="branches-stripe">
          <button
            type="button"
            class="stripe-toggle"
            data-tip={t('Show Branches')}
            aria-label={t('Show Branches')}
            aria-expanded={false}
            onClick={() => s.updateSettings({ showBranches: true })}
          >
            <Icon name="general/chevronRight" />
          </button>
          <button
            type="button"
            class="stripe-label"
            lang={getLanguage()}
            data-tip={t('Show Branches')}
            aria-expanded={false}
            onClick={() => s.updateSettings({ showBranches: true })}
          >
            {t('Branches')}
          </button>
        </div>
      )}
      {showBranches ? (
        <Split persistKey="branchesWidth" initial={settings.branchesWidth} min={140} max={compact ? 190 : undefined}>
          <BranchesPanel onHide={() => s.updateSettings({ showBranches: false })} />
          {main}
        </Split>
      ) : (
        main
      )}
    </div>
  );
}

/** One Git log tab. Mount any number of instances; each owns its LogStore and `log:<tabId>` scope. */
export function LogTabView({
  tabId,
  active = true,
  initial,
  onNewTab,
  onShowInLog,
  onFileHistory,
  onOpenBlame,
  onOpenFile,
  onOpenDiff,
  onError,
  registerRefresh,
}: LogTabViewProps) {
  const [store] = useState(() => createLogStore(tabId, initial));

  useLayoutEffect(() => {
    store.setActive(active);
    // Re-activating a hidden log must not invalidate a pending selectCommit page.
    return () => {
      if (active) store.setActive(false);
    };
  }, [store, active]);

  useLayoutEffect(() => registerRefresh?.(tabId, () => store.refresh()), [registerRefresh, tabId, store]);

  // Keep the shell callbacks current without re-creating the store.
  useEffect(() => {
    store.cb.onNewTab = onNewTab;
    store.cb.onShowInLog = onShowInLog;
    store.cb.onFileHistory = onFileHistory;
    store.cb.onOpenBlame = onOpenBlame;
    store.cb.onOpenDiff = onOpenDiff;
    store.cb.onError = onError;
  });

  useEffect(() => {
    void store.start().then(() => focusLogTable(store));
    return () => store.stop();
  }, [store]);

  // Lane colors follow the theme; rows are re-rendered from the cached GraphRow data.
  useEffect(() => {
    updateGraphTheme();
    return onThemeChange(() => {
      updateGraphTheme();
      store.emit();
    });
  }, [store]);

  return (
    <div id={`log-tab-${tabId}`} class="log-tab" style={{ '--ref-mask': REF_MASK() } as any}>
      <LogStoreContext.Provider value={store}>
        <LogTabBody onOpenFile={onOpenFile} />
      </LogStoreContext.Provider>
    </div>
  );
}
