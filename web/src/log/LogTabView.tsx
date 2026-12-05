// <LogTabView /> — one Git log tab of the workbench (main log / file history / compare refs /
// filtered tab). The shell mounts one instance per tab and passes the LogInit payload it got from
// `log.openTab`; all state is per-tab (LogStore + LogStoreContext) and all RPC goes over the
// routed instance scope `log:<tabId>` (docs/CONTRACTS.md §2.3 / §7).

import { useEffect, useRef, useState } from 'preact/hooks';
import type { LogFilters, LogInit } from '../types/generated';
import { Split } from '../lib/components';
import { Icon } from '../lib/icons';
import { shortcutKey } from '../lib/keys';
import { t } from '../lib/l10n';
import { onThemeChange } from '../lib/theme';
import { BranchesPanel } from './branches';
import { DiffPreview, RightPanel } from './changes';
import { FilterBar } from './filterBar';
import { updateGraphTheme } from './graph';
import { REF_MASK } from './refs';
import { createLogStore, LogStoreContext, useLogStore } from './store';
import { focusLogTable, LogTable } from './table';
import './log.css';

export interface LogTabViewProps {
  /** Tab id; routes every RPC of this tab to the scope `log:<tabId>`. */
  tabId: string;
  /** Initial payload from `log.openTab` (rows come lazily over `rows`). */
  initial: LogInit;
  /** Opens a new filtered log tab; falls back to the scoped `action newTab` when omitted. */
  onNewTab?: (filters: LogFilters) => void;
  /** Opens the blame view for a file; falls back to the scoped `openBlame` when omitted. */
  onOpenBlame?: (root: string, path: string, revision: string) => void;
}

/** "Go To Hash/Branch/Tag" popup (Ctrl+F). */
function GoTo({ onClose }: { onClose: () => void }) {
  const s = useLogStore();
  const [value, setValue] = useState('');
  const [error, setError] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => input.current?.focus(), []);
  const go = async () => {
    const q = value.trim();
    if (!q) return;
    const local = s.refs.find(r => r.name === q)?.hash ?? q;
    const i = s.indexOfHash(local);
    if (i >= 0) {
      await s.selectIndex(i);
      onClose();
      return;
    }
    const r = await s.findCommit(q);
    if (r) {
      await s.selectIndex(r.index, { hash: r.hash });
      onClose();
    } else setError(true);
  };
  return (
    <div class="go-to">
      <input
        ref={input}
        class={`text-field ${error ? 'error' : ''}`}
        placeholder={t('Enter hash or branch/tag name')}
        value={value}
        list={`go-to-refs-${s.init.tabId}`}
        onInput={e => {
          setValue((e.currentTarget as HTMLInputElement).value);
          setError(false);
        }}
        onKeyDown={e => {
          if (e.key === 'Enter') void go();
          if (e.key === 'Escape') {
            onClose();
            focusLogTable(s);
          }
        }}
        onBlur={() => setTimeout(onClose, 150)}
      />
      <datalist id={`go-to-refs-${s.init.tabId}`}>
        {s.refs.map(r => (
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
  if (repo !== undefined) return branch ? t("{0} '{1}' is in progress in {2}", op, branch, repo) : t('{0} is in progress in {1}', op, repo);
  return branch ? t("{0} '{1}' is in progress", op, branch) : t('{0} is in progress', op);
}

function CompareBanner() {
  const s = useLogStore();
  const c = s.init.compare;
  if (!c) return null;
  return (
    <div class="banner compare-banner">
      <Icon name="vcs/diff" />
      <span>
        {commitsNotIn(c.ref, c.with)}
      </span>
      <span class="spacer" />
      <span class="link" onClick={() => s.sendCommand('ideagittool.compareRefs', { root: s.root, ref: c.with, with: c.ref })}>
        {t('Swap Branches')}
      </span>
      <span class="link" onClick={() => s.sendCommand('ideagittool.compareRefs.files', { root: s.root, ref: c.ref, with: c.with })}>
        {t('Show Files Diff')}
      </span>
    </div>
  );
}

function OperationBanner() {
  const s = useLogStore();
  if (s.init.mode !== 'log') return null;
  // In a multi-root log every repository with an ongoing operation gets a banner.
  const repos = s.init.multi ? s.repos.filter(r => r.head.operation !== 'none') : s.head.operation !== 'none' ? [{ root: s.root, name: '', head: s.head }] : [];
  const names: Record<string, string> = { rebase: t('Rebasing'), merge: t('Merging'), 'cherry-pick': t('Cherry-picking'), revert: t('Reverting'), bisect: t('Bisecting'), am: t('Applying patches') };
  return (
    <>
      {repos.map(r => {
        const op = r.head.operation;
        const branch = r.head.detached ? undefined : r.head.branch;
        return (
          <div class="banner warning" key={r.root}>
            <span>
              {operationText(names[op] ?? op, branch, s.init.multi ? r.name : undefined)}
            </span>
            <span class="spacer" />
            {op !== 'bisect' && (
              <>
                <span class="link" onClick={() => s.sendCommand('ideagittool.continueOperation', { root: r.root })}>
                  {t('Continue')}
                </span>
                {op === 'rebase' && (
                  <span class="link" onClick={() => s.sendCommand('ideagittool.skipCommit', { root: r.root })}>
                    {t('Skip')}
                  </span>
                )}
                <span class="link" onClick={() => s.sendCommand('ideagittool.abortOperation', { root: r.root })}>
                  {t('Abort')}
                </span>
              </>
            )}
          </div>
        );
      })}
    </>
  );
}

/** Tab content; needs the LogStoreContext provider above it. */
function LogTabBody() {
  const s = useLogStore();
  const [goTo, setGoTo] = useState(false);
  const settings = s.settings;
  const history = s.init.mode === 'history';
  const showBranches = settings.showBranches && !history;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Several log tabs can be mounted at once: only the focused tab reacts.
      const el = document.getElementById(`log-tab-${s.init.tabId}`);
      if (!el || !el.contains(e.target as Node)) return;
      const ctrl = e.ctrlKey || e.metaKey;
      if (ctrl && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        setGoTo(true);
      } else if (ctrl && e.key.toLowerCase() === 'l') {
        e.preventDefault();
        document.getElementById(`log-tab-${s.init.tabId}`)?.querySelector<HTMLElement>('.text-filter-input')?.focus();
      } else if (e.altKey && shortcutKey(e) === 'g') {
        e.preventDefault();
        s.newTab();
      } else if (e.key === 'F5') {
        e.preventDefault();
        s.refresh();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);

  const center = (
    <div class="center">
      <FilterBar onGoTo={() => setGoTo(true)} />
      <CompareBanner />
      <OperationBanner />
      <div style={{ position: 'relative', flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
        {goTo && <GoTo onClose={() => setGoTo(false)} />}
        {settings.showDiffPreview && settings.diffPreviewLocation === 'bottom' ? (
          <Split vertical persistKey="diffBottom" initial={settings.diffPreviewSize} second min={80}>
            <LogTable />
            <DiffPreview />
          </Split>
        ) : (
          <LogTable />
        )}
      </div>
    </div>
  );

  const withRight = (
    <Split persistKey="right" initial={settings.rightWidth} second min={160}>
      {center}
      <RightPanel />
    </Split>
  );
  // Diff Preview Location: Right puts the preview next to the changes browser.
  const main =
    settings.showDiffPreview && settings.diffPreviewLocation === 'right' ? (
      <Split persistKey="diffRight" initial={Math.max(320, settings.diffPreviewSize)} second min={200}>
        {withRight}
        <DiffPreview />
      </Split>
    ) : (
      withRight
    );

  return (
    <div class="log-root">
      {!history && !showBranches && (
        <div class="branches-stripe">
          <span class="stripe-toggle" data-tip={t('Show Branches')} onClick={() => s.updateSettings({ showBranches: true })}>
            <Icon name="general/chevronRight" />
          </span>
          <span class="stripe-label" onClick={() => s.updateSettings({ showBranches: true })}>
            {t('Branches')}
          </span>
        </div>
      )}
      {showBranches ? (
        <Split persistKey="branches" initial={settings.branchesWidth} min={140}>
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
export function LogTabView({ tabId, initial, onNewTab, onOpenBlame }: LogTabViewProps) {
  const [store] = useState(() => createLogStore(tabId, initial));

  // Keep the shell callbacks current without re-creating the store.
  useEffect(() => {
    store.cb.onNewTab = onNewTab;
    store.cb.onOpenBlame = onOpenBlame;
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
        <LogTabBody />
      </LogStoreContext.Provider>
    </div>
  );
}
