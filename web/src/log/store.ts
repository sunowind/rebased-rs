// Per-tab store of a Git log tab (docs/CONTRACTS.md §2.3 / §7). The vendor webview used a global
// singleton; the desktop workbench mounts several <LogTabView> instances at once (main log /
// file history / compare refs / filtered tabs), so the state lives in a LogStore class instance
// provided through LogStoreContext, and every RPC call / event goes over the routed instance scope
// `log:<tabId>` (createScopedRpc, web/src/lib/rpc.ts).

import { createContext } from 'preact';
import { useContext, useEffect, useState } from 'preact/hooks';
import type {
  Change,
  ContextInfo,
  DetailsResult,
  FileDiffResult,
  LogFilters,
  LogInit,
  LogOptions,
  LogRepo,
  LogUiSettings,
  Ref,
  RefreshEvent,
  RepoHead,
  RowData,
  RowsResult,
  SignatureInfo,
} from '../types/generated';
import { createScopedRpc, type ScopedRpc } from '../lib/rpc';

const CHUNK = 200;

/** Optional shell callbacks; when absent the store falls back to scoped RPC actions. */
export interface LogStoreCallbacks {
  /** "Open New Git Log Tab": the shell opens a new tab (log.openTab); fallback `action newTab`. */
  onNewTab?: (filters: LogFilters) => void;
  /** Annotate / blame request; fallback `openBlame { root, path, revision }`. */
  onOpenBlame?: (root: string, path: string, revision: string) => void;
}

/** State of one log tab. Components subscribe with useLogStore(). */
export class LogStore {
  readonly init: LogInit;
  /** RPC surface bound to `log:<tabId>`. */
  readonly rpc: ScopedRpc;
  /** Shell callbacks; <LogTabView> keeps them up to date between renders. */
  readonly cb: LogStoreCallbacks = {};

  settings: LogUiSettings;
  filters: LogFilters;
  options: LogOptions;
  refs: Ref[];
  head: RepoHead;
  repos: LogRepo[];
  title: string;
  /** Generation of the host model the cached rows belong to. */
  modelGen: number | undefined;
  /** GPG signature per hash (GPG Signature column). */
  signatures = new Map<string, SignatureInfo>();
  /** Not Cherry-Picked Commits highlighter: compared branch and the commits not picked yet. */
  cherryPick: { branch: string; nonPicked?: Set<string> } | undefined;
  /** Show My Branches: full ref names (prefixed with root and NUL in a multi-root log). */
  myBranches: Set<string> | undefined;
  /** File shown in the diff preview. */
  previewChange: Change | undefined;
  total = 0;
  done = false;
  error: string | undefined;
  loading = true;
  /** Bumped when the row cache is cleared, so stale fetches are dropped. */
  generation = 0;
  rows = new Map<number, RowData>();
  selection = new Set<string>();
  lead = -1;
  anchor = -1;
  details: DetailsResult | null = null;
  detailsLoading = false;
  showChangesToParents = false;
  /** Index to scroll to (consumed by the table). */
  scrollTo: number | undefined;
  /** Expand All / Collapse All of the changed-files tree, scoped to this tab. */
  readonly treeListeners = new Set<(cmd: 'expand' | 'collapse') => void>();

  private pending = new Set<number>();
  private listeners = new Set<() => void>();
  private unsubs: (() => void)[] = [];
  private sigPending = new Set<string>();
  private detailsTimer: number | undefined;
  private detailsGen = 0;

  constructor(tabId: string, initial: LogInit, cb: LogStoreCallbacks = {}) {
    this.init = initial;
    this.rpc = createScopedRpc(`log:${tabId}`);
    Object.assign(this.cb, cb);
    this.settings = initial.settings;
    this.filters = initial.filters;
    this.options = initial.options;
    this.refs = initial.refs;
    this.head = initial.head;
    this.repos = initial.repos;
    this.title = initial.title;
  }

  subscribe(l: () => void) {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  emit() {
    this.listeners.forEach(l => l());
  }

  get root() {
    return this.init.root;
  }

  get currentBranch() {
    return this.head.detached ? undefined : this.head.branch;
  }

  // ---------------------------------------------------------------- Lifecycle

  /** Subscribes to the instance events and loads the first page. Call once after mounting. */
  async start() {
    this.unsubs.push(
      this.rpc.on<RefreshEvent>('refresh', async d => {
        this.refs = d.refs;
        this.head = d.head;
        this.repos = d.repos;
        const keep = [...this.selection];
        this.resetRows(d.total, d.done, d.gen);
        if (this.cherryPick) void this.loadCherryPicked(this.cherryPick.branch);
        if (this.myBranches) void this.loadMyBranches();
        await this.ensureRows(0, CHUNK);
        this.loading = false;
        // Keep the selection on the same commits when they are still loaded.
        this.reselect(keep);
      }),
      this.rpc.on<{ hash: string; index: number; total: number }>('selectCommit', d => {
        this.total = Math.max(this.total, d.total);
        void this.selectIndex(d.index, { hash: d.hash });
      }),
      this.rpc.on<LogUiSettings>('settings', s => {
        this.settings = s;
        this.emit();
      }),
      this.rpc.on<{ loading: boolean }>('loading', d => {
        this.loading = d.loading;
        this.emit();
      }),
      this.rpc.on<Record<string, SignatureInfo>>('signature', d => {
        for (const [h, info] of Object.entries(d)) this.signatures.set(h, info);
        this.emit();
      }),
      this.rpc.on<{ options: LogOptions; total: number; done: boolean; gen: number }>('optionsChanged', d => {
        this.options = d.options;
        this.resetRows(d.total, d.done, d.gen);
        this.emit();
      }),
      this.rpc.on<{ filters: LogFilters }>('filtersReset', d => {
        this.filters = d.filters;
        this.resetRows(0, false);
        void this.ensureRows(0, CHUNK);
      }),
    );
    await this.ensureRows(0, CHUNK);
    this.loading = false;
    if (this.init.select) {
      const r = [...this.rows.values()].find(x => x.h.startsWith(this.init.select!));
      if (r) await this.selectIndex(this.indexOfHash(r.h));
    } else if (this.rows.size && this.selection.size === 0) {
      // IntelliJ selects HEAD (or the first row) when the log opens.
      const headIdx = this.head.hash ? this.indexOfHash(this.head.hash) : -1;
      await this.selectIndex(headIdx >= 0 ? headIdx : 0, { noScroll: headIdx < 0 });
    }
    this.emit();
  }

  /** Unsubscribes the instance events (tab closed / unmounted). */
  stop() {
    this.unsubs.forEach(u => u());
    this.unsubs = [];
    clearTimeout(this.detailsTimer);
  }

  // ---------------------------------------------------------------- Row cache

  resetRows(total: number, done: boolean, modelGen?: number) {
    this.generation++;
    this.modelGen = modelGen;
    this.rows = new Map();
    this.pending.clear();
    this.total = total;
    this.done = done;
    this.error = undefined;
  }

  indexOfHash(hash: string): number {
    for (const [i, r] of this.rows) if (r.h === hash) return i;
    return -1;
  }

  /** Loads rows [start, end) that are not cached yet. */
  async ensureRows(start: number, end: number) {
    const gen = this.generation;
    const first = Math.floor(Math.max(0, start) / CHUNK);
    const last = Math.floor(Math.max(0, end - 1) / CHUNK);
    const tasks: Promise<void>[] = [];
    for (let c = first; c <= last; c++) {
      if (this.pending.has(c) || this.rows.has(c * CHUNK)) continue;
      if (this.done && c * CHUNK >= this.total) continue;
      this.pending.add(c);
      tasks.push(
        this.rpc
          .call<RowsResult>('rows', { start: c * CHUNK, count: CHUNK })
          .then(res => {
            if (gen !== this.generation) return;
            // Rows of another host model generation (a refresh happened meanwhile) must not be mixed in.
            if (this.modelGen === undefined) this.modelGen = res.gen;
            else if (res.gen !== this.modelGen) return;
            res.rows.forEach((r, i) => this.rows.set(res.start + i, r));
            this.total = res.total;
            this.done = res.done;
            this.error = res.error;
          })
          .catch(e => {
            if (gen === this.generation) this.error = e instanceof Error ? e.message : String(e);
          })
          .finally(() => {
            if (gen === this.generation) this.pending.delete(c);
          }),
      );
    }
    if (tasks.length) {
      await Promise.all(tasks);
      if (gen === this.generation) this.emit();
    }
  }

  // ---------------------------------------------------------------- Host methods

  /** Applies new filters (`log:<tabId>` / `setFilters`). */
  async setFilters(filters: LogFilters) {
    this.filters = filters;
    this.loading = true;
    this.resetRows(0, false);
    this.emit();
    try {
      const res = await this.rpc.call<{ total: number; done: boolean; title: string; gen: number }>('setFilters', { filters });
      this.title = res.title;
      this.resetRows(res.total, res.done, res.gen);
      if (this.cherryPick && !(filters.branches.length === 1 && filters.branches[0] === this.cherryPick.branch)) this.cherryPick = undefined;
      await this.ensureRows(0, CHUNK);
    } finally {
      this.loading = false;
    }
    const keep = [...this.selection];
    this.reselect(keep);
  }

  /** Applies new graph / sort options (`log:<tabId>` / `setOptions`). */
  async setOptions(options: LogOptions) {
    this.options = options;
    this.loading = true;
    this.resetRows(0, false);
    this.emit();
    try {
      const res = await this.rpc.call<{ total: number; done: boolean; gen: number }>('setOptions', { options });
      this.resetRows(res.total, res.done, res.gen);
      await this.ensureRows(0, CHUNK);
    } finally {
      this.loading = false;
    }
    const keep = [...this.selection];
    this.reselect(keep);
  }

  /** Merges a settings patch and persists it on the host (`log:<tabId>` / `setSettings`). */
  updateSettings(patch: Partial<LogUiSettings>) {
    const longEdges = 'showLongEdges' in patch && patch.showLongEdges !== this.settings.showLongEdges;
    this.settings = { ...this.settings, ...patch };
    const saved = this.rpc.call<void>('setSettings', { patch });
    if (longEdges) {
      // Graph rows are laid out on the host with the long edge setting: reload them.
      void saved.then(() => {
        this.resetRows(this.total, this.done, this.modelGen);
        void this.ensureRows(Math.max(0, this.lead - CHUNK), this.lead + CHUNK);
      });
    }
    if ('columns' in patch && this.settings.columns.signature) void this.loadSignatures([...this.rows.values()].map(r => r.h));
    this.emit();
  }

  /** Asks the host to re-read the repository (`log:<tabId>` / `refresh`, answered by a `refresh` event). */
  refresh() {
    this.loading = true;
    this.emit();
    this.rpc.send('refresh');
  }

  private reselect(keep: string[]) {
    const indices = keep.map(h => this.indexOfHash(h)).filter(i => i >= 0);
    this.selection = new Set(indices.map(i => this.rows.get(i)!.h));
    if (indices.length) this.lead = indices[0];
    else if (this.rows.size) {
      this.lead = 0;
      this.selection = new Set([this.rows.get(0)!.h]);
    }
    this.emit();
    void this.loadDetails();
  }

  // ---------------------------------------------------------------- Selection & details

  async selectIndex(i: number, opts: { hash?: string; shift?: boolean; toggle?: boolean; noScroll?: boolean } = {}) {
    if (i < 0) return;
    if (!this.rows.has(i)) await this.ensureRows(i - CHUNK / 2, i + CHUNK / 2);
    const row = this.rows.get(i);
    if (!row) return;
    if (opts.shift && this.anchor >= 0) {
      const sel = new Set<string>();
      await this.ensureRows(Math.min(this.anchor, i), Math.max(this.anchor, i) + 1);
      for (let j = Math.min(this.anchor, i); j <= Math.max(this.anchor, i); j++) {
        const r = this.rows.get(j);
        if (r) sel.add(r.h);
      }
      this.selection = sel;
    } else if (opts.toggle) {
      const sel = new Set(this.selection);
      if (sel.has(row.h)) sel.delete(row.h);
      else sel.add(row.h);
      this.selection = sel;
      this.anchor = i;
    } else {
      this.selection = new Set([row.h]);
      this.anchor = i;
    }
    this.lead = i;
    if (!opts.noScroll) this.scrollTo = i;
    this.emit();
    this.scheduleDetails();
  }

  scheduleDetails() {
    clearTimeout(this.detailsTimer);
    this.detailsTimer = window.setTimeout(() => void this.loadDetails(), 80);
  }

  /** Loads the details of the selection (`log:<tabId>` / `details`). */
  async loadDetails() {
    const hashes = [...this.selection];
    const gen = ++this.detailsGen;
    if (!hashes.length) {
      this.details = null;
      this.emit();
      return;
    }
    this.detailsLoading = true;
    this.emit();
    try {
      const d = await this.rpc.call<DetailsResult>('details', { hashes, toParents: this.showChangesToParents });
      if (gen !== this.detailsGen) return;
      this.details = d;
    } catch {
      if (gen === this.detailsGen) this.details = null;
    } finally {
      if (gen === this.detailsGen) {
        this.detailsLoading = false;
        this.emit();
      }
    }
  }

  selectedRows(): RowData[] {
    const out: RowData[] = [];
    for (const [, r] of [...this.rows].sort((a, b) => a[0] - b[0])) if (this.selection.has(r.h)) out.push(r);
    return out;
  }

  // ---------------------------------------------------------------- Lookups & data loads

  /** Repository of a row (multi-root log). */
  repoOf(r: RowData): LogRepo | undefined {
    return r.r !== undefined ? this.repos[r.r] : undefined;
  }

  /** Root used for actions on a commit. */
  rootOf(hash: string): string {
    for (const r of this.rows.values()) if (r.h === hash) return this.repoOf(r)?.root ?? this.root;
    return this.root;
  }

  /** Loads GPG signatures of the given commits (`log:<tabId>` / `signatures`). */
  async loadSignatures(hashes: string[]) {
    const missing = hashes.filter(h => !this.signatures.has(h) && !this.sigPending.has(h));
    if (!missing.length) return;
    missing.forEach(h => this.sigPending.add(h));
    try {
      const res = await this.rpc.call<Record<string, SignatureInfo>>('signatures', { hashes: missing });
      for (const [h, info] of Object.entries(res)) this.signatures.set(h, info);
    } catch {
      // The column keeps its "unknown" state; the host surfaces the error itself.
    } finally {
      missing.forEach(h => this.sigPending.delete(h));
      this.emit();
    }
  }

  /** Commits of `branch` not cherry-picked into the current branch (`log:<tabId>` / `cherryPicked`). */
  async loadCherryPicked(branch: string) {
    this.cherryPick = { branch };
    this.emit();
    const res = await this.rpc.call<{ nonPicked: string[] }>('cherryPicked', { branch });
    if (this.cherryPick?.branch === branch) {
      this.cherryPick = { branch, nonPicked: new Set(res.nonPicked) };
      this.emit();
    }
  }

  /** Local branches with only my commits (`log:<tabId>` / `myBranches`). */
  async loadMyBranches() {
    this.myBranches = new Set(await this.rpc.call<string[]>('myBranches'));
    this.emit();
  }

  /** Context actions state of commits (`log:<tabId>` / `context`). */
  contextInfo(hashes: string[]) {
    return this.rpc.call<ContextInfo>('context', { hashes });
  }

  /** Branches containing a commit (`log:<tabId>` / `containingBranches`). */
  containingBranches(hash: string) {
    return this.rpc.call<string[]>('containingBranches', { hash, root: this.rootOf(hash) });
  }

  /** Finds a commit by hash / branch / tag (`log:<tabId>` / `findCommit`). */
  findCommit(query: string, label?: string) {
    return this.rpc.call<{ index: number; hash: string } | undefined>('findCommit', { query, label });
  }

  /** Fetches a file diff for the preview (`log:<tabId>` / `fileDiff`). */
  fileDiff(change: Change, left: string, right: string, context: number) {
    return this.rpc.call<FileDiffResult>('fileDiff', {
      root: change.root ?? this.root,
      path: change.path,
      oldPath: change.oldPath,
      left,
      right,
      context,
    });
  }

  // ---------------------------------------------------------------- Actions

  /** Runs a log action on the host (`log:<tabId>` / `action { command, args }`). */
  sendAction(command: string, args?: unknown) {
    this.rpc.send('action', { command, args });
  }

  /** A host-level command (the old VS Code command surface, e.g. ideagittool.fetch). */
  sendCommand(id: string, args?: unknown) {
    this.sendAction('command', { id, args });
  }

  copyText(text: string) {
    this.sendAction('copy', { text });
  }

  openUrl(url: string) {
    this.sendAction('openUrl', { url });
  }

  /** Opens this file's diff in the standalone diff window (`log:<tabId>` / `openDiff`). */
  openDiff(change: Change, left: string, right: string) {
    this.rpc.send('openDiff', {
      root: change.root ?? this.root,
      path: change.path,
      oldPath: change.oldPath,
      left,
      right,
    });
  }

  /** Annotate / blame (`log:<tabId>` / `openBlame`), or the shell's own callback. */
  openBlame(root: string, path: string, revision: string) {
    if (this.cb.onOpenBlame) this.cb.onOpenBlame(root, path, revision);
    else this.rpc.send('openBlame', { root, path, revision });
  }

  /** Opens a new filtered log tab, or asks the shell to (`action newTab` fallback). */
  newTab(filters: LogFilters = this.filters) {
    if (this.cb.onNewTab) this.cb.onNewTab(filters);
    else this.sendAction('newTab', { filters });
  }

  /** Expand / Collapse All of this tab's changed-files tree. */
  treeCommand(cmd: 'expand' | 'collapse') {
    this.treeListeners.forEach(l => l(cmd));
  }
}

/** Creates a per-tab store instance bound to the routed scope `log:<tabId>`. */
export function createLogStore(tabId: string, initial: LogInit, cb: LogStoreCallbacks = {}): LogStore {
  return new LogStore(tabId, initial, cb);
}

// ---------------------------------------------------------------- Preact context

export const LogStoreContext = createContext<LogStore | null>(null);

/** The store of the enclosing <LogTabView>; re-renders on every store emit. */
export function useLogStore(): LogStore {
  const store = useContext(LogStoreContext);
  if (!store) throw new Error('useLogStore: no <LogTabView> above this component');
  const [, set] = useState(0);
  useEffect(() => store.subscribe(() => set(v => v + 1)), [store]);
  return store;
}
