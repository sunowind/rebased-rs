// Per-tab store of a Git log tab (docs/CONTRACTS.md §2.3 / §7). The vendor webview used a global
// singleton; the desktop workbench mounts several <LogTabView> instances at once (main log /
// file history / compare refs / filtered tabs), so the state lives in a LogStore class instance
// provided through LogStoreContext, and every RPC call / event goes over the typed `commands` /
// `events` surface, routed by this tab's `tabId`.

import { createContext } from 'preact';
import { useContext, useEffect, useRef, useState } from 'preact/hooks';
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
  RepoHead,
  RowData,
  RowsResult,
  SignatureInfo,
  Value,
} from '../types/bindings';
import { commands, events, fire, listenEvent, persist as persistValue, persisted as persistedValue } from '../lib/rpc';
import { t } from '../lib/l10n';

const CHUNK = 200;
/** Chunk RPCs in flight at once; Cmd+A / large Shift+Click must not flood the bridge. */
const CHUNK_BATCH = 4;

/** State slices of a log tab; components subscribe to the slices they render (see useLogStoreSlice). */
export type LogStoreSlice =
  | 'rows'
  | 'selection'
  | 'details'
  | 'settings'
  | 'filters'
  | 'signatures'
  | 'refs'
  | 'loading';

/** Optional shell callbacks; when absent the store falls back to scoped RPC actions. */
export interface LogStoreCallbacks {
  /** "Open New Git Log Tab": the shell opens a new tab (log.openTab); fallback `action newTab`. */
  onNewTab?: (filters: LogFilters) => void;
  /** Reveal a captured history revision in this repository's main log. */
  onShowInLog?: (hash: string) => void;
  /** A single path, bounded by the captured commit and its ancestors. */
  onFileHistory?: (root: string, path: string, hash: string) => void;
  /** Annotate / blame request; fallback `openBlame { root, path, revision }`. */
  onOpenBlame?: (root: string, path: string, revision: string) => void;
  /** Opens a file diff in the shell's main tab strip; fallback `openDiff` standalone window. */
  onOpenDiff?: (change: Change, left: string, right: string, files?: Change[]) => void;
  /** Surfaces RPC errors from fire-and-forget log actions. */
  onError?: (error: unknown) => void;
}

/** State of one log tab. Components subscribe with useLogStoreSlice(). */
export class LogStore {
  readonly init: LogInit;
  /** Routes every command / event of this tab to its host model. */
  readonly tabId: string;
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
  private myBranchesRequest = 0;
  /** File shown in the diff preview. */
  private detailsHashes?: string[];
  previewChange: Change | undefined;
  /** Changed-file selection belongs to the same loaded details, not to a layout pane. */
  changedFilesSelection?: { details: DetailsResult; keys: Set<string>; files: Change[] };
  total = 0;
  done = false;
  error: string | undefined;
  loading = true;
  /** Bumped when the row cache is cleared, so stale fetches are dropped. */
  generation = 0;
  rows = new Map<number, RowData>();
  lead = -1;
  // Sort/filter changes move the range anchor without changing the selected commit.
  private rangeAnchor?: { hash: string; root?: string };
  get anchor() {
    return this.rangeAnchor ? this.indexOfHash(this.rangeAnchor.hash) : -1;
  }

  private rememberAnchor(row: RowData | undefined) {
    this.rangeAnchor = row && { hash: row.h, root: this.init.multi ? this.repoOf(row)?.root : this.root };
  }
  details: DetailsResult | null = null;
  detailsLoading = false;
  showChangesToParents = false;
  /** Index to scroll to (consumed by the table). */
  scrollTo: number | undefined;
  tableLayoutScroll?: { generation: number; selection: Set<string>; details: DetailsResult | null; top: number };
  /**
   * True as soon as one loaded row is outside the current branch (incremental in ensureRows); the table uses
   * it to decide whether highlighting the current branch is useful, without scanning all rows.
   */
  anyOutsideHead = false;
  /** Widest graph row seen in the cached rows (stable graph column width while scrolling). */
  maxLanes = 1;
  /** Expand All / Collapse All of the changed-files tree, scoped to this tab. */
  readonly treeListeners = new Set<(cmd: 'expand' | 'collapse') => void>();

  private pending = new Map<number, Promise<void>>();
  private listeners = new Set<() => void>();
  private sliceListeners = new Map<LogStoreSlice, Set<() => void>>();
  /** Hash -> row index, updated with the row cache so indexOfHash / rootOf stay O(1). */
  private hashToIndex = new Map<string, number>();
  private selectedRowsCache: RowData[] | null = null;
  private _selection = new Set<string>();
  private unsubs: (() => void)[] = [];
  private sigPending = new Set<string>();
  private detailsTimer: number | undefined;
  private detailsGen = 0;
  private active = true;
  private viewEpoch = 0;
  private affectedRequest = 0;
  private refreshRequest = 0;
  private modelMutationTail?: Promise<void>;
  private modelMutationId = 0;
  private filterMutationId = 0;
  private modelMutationLifetime = 0;
  private awaitingModelMutation = false;
  private pendingModelRefresh?: { total: number; done: boolean; gen: number };

  constructor(tabId: string, initial: LogInit, cb: LogStoreCallbacks = {}) {
    this.init = initial;
    this.tabId = tabId;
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

  /** Subscribes to the given state slices only (no re-render on unrelated emits). */
  subscribeSlice(slices: readonly LogStoreSlice[], l: () => void): () => void {
    const sets = slices.map((slice) => {
      let set = this.sliceListeners.get(slice);
      if (!set) this.sliceListeners.set(slice, (set = new Set()));
      set.add(l);
      return set;
    });
    return () => sets.forEach((set) => set.delete(l));
  }

  /** Notifies the global listeners and the given slices (all slices when `slices` is omitted). */
  emit(slices?: readonly LogStoreSlice[]) {
    this.listeners.forEach((l) => l());
    if (slices) for (const slice of slices) this.sliceListeners.get(slice)?.forEach((l) => l());
    else this.sliceListeners.forEach((set) => set.forEach((l) => l()));
  }

  get selection(): Set<string> {
    return this._selection;
  }

  set selection(value: Set<string>) {
    this._selection = value;
    this.selectedRowsCache = null;
  }

  get root() {
    return this.init.root;
  }

  get currentBranch() {
    return this.head.detached ? undefined : (this.head.branch ?? undefined);
  }

  // ---------------------------------------------------------------- Lifecycle

  /** Subscribes to the instance events and loads the first page. Call once after mounting. */
  async start() {
    this.unsubs.push(
      listenEvent(events.logRefreshEvent, async (p) => {
        if (p.tabId !== this.tabId) return;
        const d = p.event;
        if (this.modelGen !== undefined && d.gen < this.modelGen) return;
        this.refs = d.refs;
        this.head = d.head;
        this.repos = d.repos;
        this.emit(['refs']);
        if (this.awaitingModelMutation) {
          if (!this.pendingModelRefresh || d.gen >= this.pendingModelRefresh.gen) this.pendingModelRefresh = d;
          if (this.head.detached) this.cherryPick = undefined;
          return;
        }
        this.resetRows(d.total, d.done, d.gen);
        this.refreshBranchOverlays();
        const { generation, selection } = this;
        const keep = [...selection];
        const stale = () => generation !== this.generation || selection !== this.selection;
        try {
          await this.ensureRows(0, CHUNK);
          if (stale()) return;
          // A fetch can move a selected commit beyond page one. Search only for an
          // unambiguous single SHA; findCommit can expand a collapsed graph.
          const hash = keep[0];
          if (
            keep.length === 1 &&
            !this.init.multi &&
            !this.options.collapseLinear &&
            !this.error &&
            this.indexOfHash(hash) < 0 &&
            (!this.done || this.rows.size < this.total)
          ) {
            const hit = await this.findCommit(hash).catch(() => undefined);
            if (stale()) return;
            if (hit?.hash === hash) {
              await this.ensureRows(hit.index, hit.index + 1);
              if (stale()) return;
              if (this.rows.get(hit.index)?.h === hash) this.scrollTo = hit.index;
            }
          }
          this.reselect(keep);
        } finally {
          if (generation === this.generation) {
            this.loading = false;
            this.emit(['loading']);
          }
        }
      }),
      listenEvent(events.logSelectCommitEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        this.total = Math.max(this.total, p.total);
        void this.selectIndex(p.index, { hash: p.hash });
      }),
      listenEvent(events.logSettingsEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        this.settings = p.settings;
        this.emit(['settings']);
      }),
      listenEvent(events.logLoadingEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        if (this.awaitingModelMutation) return;
        this.loading = p.loading;
        this.emit(['loading']);
      }),
      listenEvent(events.logSignatureEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        for (const [h, info] of Object.entries(p.signatures)) this.signatures.set(h, info);
        this.emit(['signatures']);
      }),
      listenEvent(events.logOptionsChangedEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        this.options = p.options;
        this.resetRows(p.total, p.done, p.gen);
        this.emit(['settings', 'rows']);
      }),
      listenEvent(events.logFiltersResetEvent, (p) => {
        if (p.tabId !== this.tabId) return;
        this.filters = p.filters;
        this.resetRows(0, false);
        void this.ensureRows(0, CHUNK);
        this.emit(['filters', 'rows']);
      }),
    );
    const initialMutation = this.modelMutationId;
    await this.ensureRows(0, CHUNK);
    if (initialMutation !== this.modelMutationId || this.awaitingModelMutation) return;
    this.loading = false;
    if (this.init.select) {
      const r = [...this.rows.values()].find((x) => x.h.startsWith(this.init.select!));
      if (r) await this.selectIndex(this.indexOfHash(r.h));
    } else if (this.rows.size && this.selection.size === 0) {
      // IntelliJ selects HEAD (or the first row) when the log opens.
      const headIdx = this.head.hash ? this.indexOfHash(this.head.hash) : -1;
      await this.selectIndex(headIdx >= 0 ? headIdx : 0, { noScroll: headIdx < 0 });
    }
    this.emit();
  }

  /** Hidden shell tabs remain mounted, but must not steal focus on a late response. */
  setActive(active: boolean) {
    this.active = active;
    if (!active) {
      this.affectedRequest++;
      this.viewEpoch++;
    }
  }

  /** Unsubscribes the instance events (tab closed / unmounted). */
  stop() {
    this.myBranchesRequest++;
    this.modelMutationLifetime++;
    this.modelMutationId++;
    this.awaitingModelMutation = false;
    this.pendingModelRefresh = undefined;
    this.setActive(false);
    this.generation++;
    this.pending.clear();
    this.unsubs.forEach((u) => u());
    this.unsubs = [];
    clearTimeout(this.detailsTimer);
  }

  /** Typed bridge to `LogService::dispatch` for the per-method params (rows / details / ...). */
  private tabCall<T>(method: string, params?: unknown): Promise<T> {
    return commands.logTabCall(this.tabId, { method, params: (params ?? null) as Value }) as unknown as Promise<T>;
  }

  /** Small UI-state persistence bound to this tab's scope. */
  persisted<T>(key: string, def: T): T {
    return persistedValue<T>(key, def, `log:${this.tabId}`);
  }

  persist(key: string, value: unknown): void {
    persistValue(key, value, `log:${this.tabId}`);
  }

  // ---------------------------------------------------------------- Row cache

  resetRows(total: number, done: boolean, modelGen?: number) {
    this.generation++;
    this.modelGen = modelGen;
    this.rows = new Map();
    this.hashToIndex.clear();
    this.selectedRowsCache = null;
    this.anyOutsideHead = false;
    this.maxLanes = 1;
    this.pending.clear();
    this.total = total;
    this.done = done;
    this.error = undefined;
  }

  /** Row index of a hash, O(1) over the row cache. */
  indexOfHash(hash: string): number {
    const i = this.hashToIndex.get(hash);
    return i !== undefined && this.rows.has(i) ? i : -1;
  }

  /** Loads rows [start, end) that are not cached yet, in batches of a few chunk RPCs. */
  async ensureRows(start: number, end: number) {
    if (this.awaitingModelMutation) return;
    const gen = this.generation;
    const first = Math.floor(Math.max(0, start) / CHUNK);
    const last = Math.floor(Math.max(0, end - 1) / CHUNK);
    const chunks: number[] = [];
    for (let c = first; c <= last; c++) {
      if (this.rows.has(c * CHUNK)) continue;
      if (this.done && c * CHUNK >= this.total) continue;
      chunks.push(c);
    }
    // A Cmd+A or a large Shift+Click can request thousands of rows at once: keep at most CHUNK_BATCH RPCs in
    // flight and go through the batches sequentially, so the bridge is not flooded and the first rows paint early.
    for (let k = 0; k < chunks.length; k += CHUNK_BATCH) {
      if (gen !== this.generation) return;
      const batch = chunks.slice(k, k + CHUNK_BATCH).filter((c) => !this.rows.has(c * CHUNK));
      if (!batch.length) continue;
      // Selection and navigation must wait for pages already requested by scrolling.
      await Promise.all(
        batch.map((c) => {
          const pending = this.pending.get(c);
          if (pending) return pending;
          const request = this.fetchChunk(c, gen);
          this.pending.set(c, request);
          return request;
        }),
      );
      if (gen !== this.generation) return;
      this.emit(['rows']);
    }
  }

  /** Fetches one row chunk into the cache (`log:<tabId>` / `rows`). */
  private fetchChunk(chunk: number, gen: number): Promise<void> {
    return this.tabCall<RowsResult>('rows', { start: chunk * CHUNK, count: CHUNK })
      .then((res) => {
        if (gen !== this.generation) return;
        // Rows of another host model generation (a refresh happened meanwhile) must not be mixed in.
        if (this.modelGen === undefined) this.modelGen = res.gen;
        else if (res.gen !== this.modelGen) return;
        res.rows.forEach((r, i) => {
          const index = res.start + i;
          this.rows.set(index, r);
          this.hashToIndex.set(r.h, index);
          if (!r.b) this.anyOutsideHead = true;
          if (r.g.width > this.maxLanes) this.maxLanes = r.g.width;
        });
        this.selectedRowsCache = null;
        this.total = res.total;
        this.done = res.done;
        this.error = res.error ?? undefined;
      })
      .catch((e) => {
        if (gen === this.generation) this.error = e instanceof Error ? e.message : String(e);
      })
      .finally(() => {
        if (gen === this.generation) this.pending.delete(chunk);
      });
  }

  // ---------------------------------------------------------------- Host methods

  /** Dispatch only the model writes in user order. Row loading must not block a later write. */
  private mutateModel<T>(method: string, params: unknown): Promise<T | undefined> {
    const lifetime = this.modelMutationLifetime;
    const invoke = () => (lifetime === this.modelMutationLifetime ? this.tabCall<T>(method, params) : undefined);
    const pending = this.modelMutationTail ? this.modelMutationTail.then(invoke) : Promise.resolve(invoke());
    const tail = pending.then(
      () => undefined,
      () => undefined,
    );
    this.modelMutationTail = tail;
    void tail.then(() => {
      if (this.modelMutationTail === tail) this.modelMutationTail = undefined;
    });
    return pending;
  }

  private beginModelMutation() {
    const id = ++this.modelMutationId;
    this.awaitingModelMutation = true;
    this.loading = true;
    this.resetRows(0, false);
    return id;
  }

  private applyModelMutation(id: number, reply: { total: number; done: boolean; gen: number }) {
    if (id !== this.modelMutationId) return;
    const refresh = this.pendingModelRefresh;
    this.awaitingModelMutation = false;
    this.pendingModelRefresh = undefined;
    const rows = refresh && refresh.gen > reply.gen ? refresh : reply;
    this.resetRows(rows.total, rows.done, rows.gen);
    if (refresh) this.refreshBranchOverlays();
  }

  private refreshBranchOverlays() {
    if (this.head.detached) this.cherryPick = undefined;
    else if (this.cherryPick) void this.loadCherryPicked(this.cherryPick.branch);
    if (this.settings.showMyBranches) void this.loadMyBranches();
  }

  private finishModelMutation(id: number, generation?: number) {
    if (id !== this.modelMutationId || (generation !== undefined && generation !== this.generation)) return;
    this.awaitingModelMutation = false;
    this.pendingModelRefresh = undefined;
    this.loading = false;
    this.emit(['loading']);
  }

  /** Applies new filters (`log:<tabId>` / `setFilters`). */
  async setFilters(filters: LogFilters) {
    const filterId = ++this.filterMutationId;
    const lifetime = this.modelMutationLifetime;
    this.filters = filters;
    const request = this.beginModelMutation();
    const { selection, viewEpoch } = this;
    if (this.cherryPick && !(filters.branches.length === 1 && filters.branches[0] === this.cherryPick.branch))
      this.cherryPick = undefined;
    const pending = this.mutateModel<{ total: number; done: boolean; title: string; gen: number }>('setFilters', {
      filters,
    });
    this.emit(['filters', 'rows', 'loading']);
    let generation: number | undefined;
    try {
      const res = await pending;
      if (!res || lifetime !== this.modelMutationLifetime) return;
      // A newer options change can own the rows while this still supplies the current filter title.
      if (filterId === this.filterMutationId && this.filters === filters) this.title = res.title;
      if (request !== this.modelMutationId) return;
      this.applyModelMutation(request, res);
      generation = this.generation;
      await this.ensureRows(0, CHUNK);
      if (generation !== this.generation || selection !== this.selection) return;
      // A hidden/reopened view still needs to drop filtered-out SHAs and refresh
      // retained details. Do not auto-select the first row or search/scroll off page.
      this.reselect([...selection], this.active && viewEpoch === this.viewEpoch);
    } finally {
      this.finishModelMutation(request, generation);
    }
  }

  /** Applies new graph / sort options (`log:<tabId>` / `setOptions`). */
  async setOptions(options: LogOptions) {
    // Only a sort change preserves the search space. In collapsed graphs findCommit
    // may expand hidden rows, so do not use it there.
    const anchor =
      options.sort !== this.options.sort && this.rangeAnchor && this.selection.has(this.rangeAnchor.hash)
        ? this.rangeAnchor
        : undefined;
    const { selection, viewEpoch } = this;
    this.options = options;
    const request = this.beginModelMutation();
    let gen: number | undefined;
    const stale = () => gen !== this.generation || selection !== this.selection || viewEpoch !== this.viewEpoch;
    const pending = this.mutateModel<{ total: number; done: boolean; gen: number }>('setOptions', { options });
    this.emit(['settings', 'rows', 'loading']);
    try {
      const res = await pending;
      if (!res || request !== this.modelMutationId) return;
      this.applyModelMutation(request, res);
      gen = this.generation;
      await this.ensureRows(0, CHUNK);
      if (stale()) return;
      if (
        anchor?.root &&
        !options.collapseLinear &&
        this.indexOfHash(anchor.hash) < 0 &&
        (!this.done || this.rows.size < this.total)
      ) {
        const hit = await this.findCommit(anchor.hash).catch(() => undefined);
        if (stale()) return;
        if (hit?.hash === anchor.hash) await this.ensureRows(hit.index, hit.index + 1);
        if (stale()) return;
      }
      if (anchor) {
        const index = this.indexOfHash(anchor.hash);
        const row = this.rows.get(index);
        if (!row || !anchor.root || (this.init.multi && this.repoOf(row)?.root !== anchor.root))
          return this.reselect([], false);
        this.scrollTo = index;
      }
      this.reselect([...selection]);
    } finally {
      this.finishModelMutation(request, gen);
    }
  }

  /** Merges a settings patch and persists it on the host (`log:<tabId>` / `setSettings`). */
  updateSettings(patch: Partial<LogUiSettings>) {
    const longEdges = 'showLongEdges' in patch && patch.showLongEdges !== this.settings.showLongEdges;
    this.settings = { ...this.settings, ...patch };
    const saved = this.tabCall<void>('setSettings', { patch });
    if (longEdges) {
      // Graph rows are laid out on the host with the long edge setting: reload them.
      void saved.then(() => {
        this.resetRows(this.total, this.done, this.modelGen);
        void this.ensureRows(Math.max(0, this.lead - CHUNK), this.lead + CHUNK);
      });
    }
    if ('columns' in patch && this.settings.columns.signature)
      void this.loadSignatures([...this.rows.values()].map((r) => r.h));
    this.emit(['settings']);
  }

  /** Asks the host to re-read the repository (`log:<tabId>` / `refresh`, answered by a `refresh` event). */
  refresh() {
    this.loading = true;
    this.emit(['loading']);
    const request = ++this.refreshRequest;
    const generation = this.generation;
    // On failure the host sends no refresh event. Keep the loaded rows and allow retry.
    void this.tabCall('refresh').catch((error) => {
      if (this.awaitingModelMutation || request !== this.refreshRequest || generation !== this.generation) return;
      this.loading = false;
      this.emit(['loading']);
      if (this.active) this.cb.onError?.(error);
    });
  }

  private reselect(keep: string[], fallback = true) {
    const indices = keep.map((h) => this.indexOfHash(h)).filter((i) => i >= 0);
    this.selection = new Set(indices.map((i) => this.rows.get(i)!.h));
    if (indices.length) this.lead = indices[0];
    else if (fallback && this.rows.size) {
      this.lead = 0;
      this.selection = new Set([this.rows.get(0)!.h]);
    } else this.lead = -1;
    if (!this.rangeAnchor || !this.selection.has(this.rangeAnchor.hash)) this.rememberAnchor(this.rows.get(this.lead));
    this.emit(['selection', 'details']);
    void this.loadDetails();
  }

  // ---------------------------------------------------------------- Selection & details

  /** Only publish complete ranges. A rejected page or model mismatch leaves holes. */
  private hashesInRange(start: number, end: number) {
    const hashes = new Set<string>();
    for (let i = start; i < end; i++) {
      const row = this.rows.get(i);
      if (!row) return;
      hashes.add(row.h);
    }
    return hashes;
  }

  selectionGuard() {
    const { generation, selection, viewEpoch } = this;
    return () => generation !== this.generation || selection !== this.selection || viewEpoch !== this.viewEpoch;
  }

  async selectAll() {
    const stale = this.selectionGuard();
    const total = this.total;
    await this.ensureRows(0, total);
    if (stale()) return;
    // The host may discover more commits during the fetch. Include them if already
    // cached; never chase unbounded history or silently publish a partial selection.
    const range = this.hashesInRange(0, this.total);
    if (!range || this.total < total) {
      this.cb.onError?.(new Error(t('Log changed. Select all again.')));
      return;
    }
    this.selection = range;
    this.emit(['selection']);
    this.scheduleDetails();
  }

  async selectIndex(i: number, opts: { hash?: string; shift?: boolean; toggle?: boolean; noScroll?: boolean } = {}) {
    if (i < 0) return;
    const stale = this.selectionGuard();
    if (!this.rows.has(i)) {
      await this.ensureRows(i - CHUNK / 2, i + CHUNK / 2);
      if (stale()) return;
    }
    const row = this.rows.get(i);
    if (!row || (opts.hash && opts.hash !== row.h)) return;
    const anchor = this.anchor;
    if (opts.shift && anchor >= 0) {
      const start = Math.min(anchor, i);
      const end = Math.max(anchor, i) + 1;
      await this.ensureRows(start, end);
      if (stale()) return;
      const range = this.hashesInRange(start, end);
      if (!range) return;
      this.selection = range;
    } else if (opts.toggle) {
      const sel = new Set(this.selection);
      if (sel.has(row.h)) sel.delete(row.h);
      else sel.add(row.h);
      this.selection = sel;
      this.rememberAnchor(row);
    } else {
      this.selection = new Set([row.h]);
      this.rememberAnchor(row);
    }
    this.lead = i;
    if (!opts.noScroll) this.scrollTo = i;
    this.emit(['selection', 'rows']);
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
      this.detailsLoading = false;
      this.setDetails(null);
      this.emit(['details']);
      return;
    }
    this.detailsLoading = true;
    this.emit(['details']);
    try {
      const d = await this.tabCall<DetailsResult>('details', { hashes, toParents: this.showChangesToParents });
      if (gen !== this.detailsGen) return;
      this.setDetails(d, hashes);
    } catch {
      if (gen === this.detailsGen) this.setDetails(null);
    } finally {
      if (gen === this.detailsGen) {
        this.detailsLoading = false;
        this.emit(['details']);
      }
    }
  }

  get detailsMatchSelection(): boolean {
    const hashes = this.detailsHashes;
    return !hashes || (hashes.length === this.selection.size && hashes.every((hash) => this.selection.has(hash)));
  }

  private setDetails(details: DetailsResult | null, hashes?: string[]) {
    if (details !== this.details) {
      this.previewChange = undefined;
      this.changedFilesSelection = undefined;
    }
    this.details = details;
    this.detailsHashes = hashes;
  }

  /** Rows of the selection in index order; cached, since the selection and the row cache rarely change. */
  selectedRows(): RowData[] {
    if (this.selectedRowsCache) return this.selectedRowsCache;
    const picked: { i: number; r: RowData }[] = [];
    for (const h of this.selection) {
      const i = this.hashToIndex.get(h);
      if (i === undefined) continue;
      const r = this.rows.get(i);
      if (r) picked.push({ i, r });
    }
    picked.sort((a, b) => a.i - b.i);
    return (this.selectedRowsCache = picked.map((p) => p.r));
  }

  // ---------------------------------------------------------------- Lookups & data loads

  /** Repository of a row (multi-root log). */
  repoOf(r: RowData): LogRepo | undefined {
    return r.r != null ? this.repos[r.r] : undefined;
  }

  /** Root used for actions on a commit, O(1) over the row cache. */
  rootOf(hash: string): string {
    const i = this.hashToIndex.get(hash);
    const r = i === undefined ? undefined : this.rows.get(i);
    return r ? (this.repoOf(r)?.root ?? this.root) : this.root;
  }

  /** Loads GPG signatures of the given commits (`log:<tabId>` / `signatures`). */
  async loadSignatures(hashes: string[]) {
    const missing = hashes.filter((h) => !this.signatures.has(h) && !this.sigPending.has(h));
    if (!missing.length) return;
    missing.forEach((h) => this.sigPending.add(h));
    try {
      const res = await this.tabCall<Record<string, SignatureInfo>>('signatures', { hashes: missing });
      for (const [h, info] of Object.entries(res)) this.signatures.set(h, info);
    } catch {
      // The column keeps its "unknown" state; the host surfaces the error itself.
    } finally {
      missing.forEach((h) => this.sigPending.delete(h));
      this.emit(['signatures']);
    }
  }

  /** Commits of `branch` not cherry-picked into the current branch (`log:<tabId>` / `cherryPicked`). */
  async loadCherryPicked(branch: string) {
    if (this.head.detached) return;
    const request = { branch };
    this.cherryPick = request;
    this.emit(['rows']);
    try {
      const res = await this.tabCall<{ nonPicked: string[] }>('cherryPicked', { branch });
      if (this.cherryPick === request) {
        this.cherryPick = { branch, nonPicked: new Set(res.nonPicked) };
        this.emit(['rows']);
      }
    } catch (error) {
      if (this.cherryPick !== request) return;
      this.cherryPick = undefined;
      this.emit(['rows']);
      if (this.active) this.cb.onError?.(error);
    }
  }

  /** Local branches with only my commits (`log:<tabId>` / `myBranches`). */
  async loadMyBranches() {
    const request = ++this.myBranchesRequest;
    this.myBranches = undefined;
    this.emit(['refs']);
    try {
      const names = await this.tabCall<string[]>('myBranches');
      if (request !== this.myBranchesRequest) return;
      this.myBranches = new Set(names);
      this.emit(['refs']);
    } catch (error) {
      if (request === this.myBranchesRequest && this.settings.showMyBranches) this.cb.onError?.(error);
    }
  }

  /** Context actions state of commits (`log:<tabId>` / `context`). */
  contextInfo(hashes: string[]) {
    return this.tabCall<ContextInfo>('context', { hashes });
  }

  /** Branches containing a commit (`log:<tabId>` / `containingBranches`). */
  containingBranches(hash: string) {
    return this.tabCall<string[]>('containingBranches', { hash, root: this.rootOf(hash) });
  }

  /** Finds a commit by hash / branch / tag (`log:<tabId>` / `findCommit`). */
  findCommit(query: string, label?: string) {
    return this.tabCall<{ index: number; hash: string } | undefined>('findCommit', { query, label });
  }

  /** Authors of the log (`authors`, through the generic `logTabCall` bridge). */
  authors(): Promise<string[]> {
    return this.tabCall<string[]>('authors');
  }

  /** Native file or folder picker; undefined when the host cancels it. */
  async pickPaths(directories = false): Promise<string[] | undefined> {
    // The log interprets relative paths against its primary, not whichever
    // repository happens to be active in the application shell.
    const { viewEpoch, filters } = this;
    try {
      const paths = await commands.logPickPaths(this.tabId, {
        root: this.root,
        ...(directories ? { directories: true } : {}),
      });
      if (this.active && viewEpoch === this.viewEpoch && filters === this.filters) return paths ?? undefined;
    } catch (error) {
      if (this.active && viewEpoch === this.viewEpoch) this.cb.onError?.(error);
    }
  }

  /** Fetches a file diff for the preview (`log:<tabId>` / `fileDiff`). */
  fileDiff(change: Change, left: string, right: string, context: number) {
    return this.tabCall<FileDiffResult>('fileDiff', {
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
    return commands.logAction(this.tabId, { command, args: (args ?? null) as Value }).catch((e) => {
      this.cb.onError?.(e);
    });
  }

  /** A host-level command (the old VS Code command surface, e.g. ideagittool.fetch). */
  sendCommand(id: string, args?: unknown) {
    return this.sendAction('command', { id, args });
  }

  copyText(text: string) {
    this.sendAction('copy', { text });
  }

  openUrl(url: string) {
    this.sendAction('openUrl', { url });
  }

  /** A history popup can outlive the selection. Query its captured revision on
   * this tab instead of reusing the debounced (possibly stale) details pane. */
  async showAllAffectedFiles(hash: string) {
    if (!this.active || this.init.mode !== 'history' || this.init.multi || !hash) return;
    // Preserve the menu's captured hash, but never reopen a stale Diff if the
    // tab closed, reloaded or changed selection after the user clicked.
    const request = ++this.affectedRequest;
    const generation = this.generation;
    const selection = this.selection;
    const stale = () =>
      this.affectedRequest !== request || this.generation !== generation || this.selection !== selection;
    const root = this.root;
    const path = this.init.filters.paths[0];
    try {
      const d = await this.tabCall<DetailsResult>('details', { hashes: [hash], toParents: false });
      if (stale()) return;
      const commit = d.details[0];
      if (
        d.details.length !== 1 ||
        commit.hash !== hash ||
        commit.root !== root ||
        d.right !== hash ||
        d.changes.some((c) => c.root !== root)
      )
        return;
      const target = d.changes.find((c) => c.path === path || c.oldPath === path) ?? d.changes[0];
      if (!target) throw new Error(t('No changes'));
      this.openDiff(target, d.left, d.right, d.changes);
    } catch (error) {
      if (!stale()) this.cb.onError?.(error);
    }
  }

  /** Opens this file's diff in the shell tab strip when available, otherwise a standalone window. */
  openDiff(change: Change, left: string, right: string, files?: Change[]) {
    if (this.cb.onOpenDiff) this.cb.onOpenDiff(change, left, right, files);
    else this.openDiffWindow(change, left, right);
  }

  /** Explicitly opens this file's diff in a standalone diff window (`log:<tabId>` / `openDiff`). */
  openDiffWindow(change: Change, left: string, right: string) {
    fire(
      commands.logOpenDiff(this.tabId, {
        root: change.root ?? this.root,
        path: change.path,
        oldPath: change.oldPath,
        left,
        right,
      }),
    );
  }

  /** Annotate / blame (`log:<tabId>` / `openBlame`), or the shell's own callback. */
  openBlame(root: string, path: string, revision: string) {
    if (this.cb.onOpenBlame) this.cb.onOpenBlame(root, path, revision);
    else fire(commands.logOpenBlame(this.tabId, { root, path, revision }));
  }

  /** A popup may outlive the row, but not the tab it came from. */
  fileHistoryAction(files: Change[]) {
    const { details, viewEpoch } = this;
    if (
      !this.cb.onFileHistory ||
      !details ||
      !this.detailsMatchSelection ||
      this.detailsLoading ||
      details.toParents ||
      files.length !== 1 ||
      !details.changes.includes(files[0])
    )
      return;
    const { root, path } = files[0];
    const hash = details.revs ? details.revs[root]?.right : details.right;
    if (!root || !path || !hash || !this.selection.has(hash) || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(hash)) return;
    return () => {
      if (this.active && viewEpoch === this.viewEpoch) this.cb.onFileHistory?.(root, path, hash);
    };
  }

  /** Opens a new filtered log tab, or asks the shell to (`action newTab` fallback). */
  newTab(filters: LogFilters = this.filters) {
    if (this.cb.onNewTab) this.cb.onNewTab(filters);
    else this.sendAction('newTab', { filters });
  }

  /** Expand / Collapse All of this tab's changed-files tree. */
  treeCommand(cmd: 'expand' | 'collapse') {
    this.treeListeners.forEach((l) => l(cmd));
  }
}

/** Creates a per-tab store instance bound to the routed scope `log:<tabId>`. */
export function createLogStore(tabId: string, initial: LogInit, cb: LogStoreCallbacks = {}): LogStore {
  return new LogStore(tabId, initial, cb);
}

// ---------------------------------------------------------------- Preact context

export const LogStoreContext = createContext<LogStore | null>(null);

/** The store of the enclosing <LogTabView>; re-renders only when one of `slices` is emitted. */
export function useLogStoreSlice(slices: readonly LogStoreSlice[]): LogStore {
  const store = useContext(LogStoreContext);
  if (!store) throw new Error('useLogStoreSlice: no <LogTabView> above this component');
  const [, set] = useState(0);
  const key = slices.join('|');
  useEffect(() => store.subscribeSlice(slices, () => set((v) => v + 1)), [store, key]);
  return store;
}

/**
 * GPG signature of one commit. Subscribes to the 'signatures' slice only and re-renders only when the
 * signature of `hash` really changed, so the (many) signature cells ignore scrolling / selection emits.
 */
export function useLogSignature(hash: string): SignatureInfo | undefined {
  const store = useContext(LogStoreContext);
  if (!store) throw new Error('useLogSignature: no <LogTabView> above this component');
  const [, bump] = useState(0);
  const seen = useRef<SignatureInfo | undefined>(store.signatures.get(hash));
  seen.current = store.signatures.get(hash);
  useEffect(
    () =>
      store.subscribeSlice(['signatures'], () => {
        const next = store.signatures.get(hash);
        if (next === seen.current) return;
        seen.current = next;
        bump((v) => v + 1);
      }),
    [store, hash],
  );
  return store.signatures.get(hash);
}
