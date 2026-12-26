// Shared tab/shell types and pure helpers extracted from App.tsx.

import type {
  BlameLine,
  Change,
  ConsoleLineEvent,
  LogCompare,
  LogFilters,
  LogInit,
  LogOptions,
} from '../types/bindings';

export type LogTabKind = 'log' | 'history' | 'compare';

export interface BaseTab {
  /** Shell-side tab id (DOM key; also the stable id of a repository's main log tab). */
  id: string;
  /** Repository the tab belongs to (tabs die with their repository). */
  root: string;
  title: string;
  closable: boolean;
}

export interface LogShellTab extends BaseTab {
  kind: LogTabKind;
  status: 'loading' | 'ready' | 'unavailable';
  /** `log.openTab` payload; absent until the host answered. */
  init?: LogInit;
  /** Request the tab was opened with: retrying must keep filters / compare / selection. */
  filters?: LogFilters;
  compare?: LogCompare;
  select?: string;
  error?: string;
}

export interface BlameShellTab extends BaseTab {
  kind: 'blame';
  status: 'loading' | 'ready' | 'unavailable';
  path: string;
  revision: string;
  lines?: BlameLine[];
  content?: string | null;
  error?: string;
}

export interface DiffShellTab extends BaseTab {
  kind: 'diff';
  change: Change;
  /** Left revision (`HEAD` for working-tree diffs). */
  before: string;
  /** Right revision (`''` for working-tree diffs). */
  after: string;
  /** Sibling changed files for Previous / Next File navigation inside the diff toolbar. */
  files?: Change[];
  /** Unsaved CodeMirror changes in an editable diff tab. */
  dirty?: boolean;
}

export interface FileShellTab extends BaseTab {
  kind: 'file';
  /** Repository-relative path of the opened file. */
  path: string;
  /** 1-based line to scroll to (Jump to Source / Blame line). */
  line?: number;
  /** Incremented on every jump request, so a repeated jump to the same line still scrolls. */
  lineToken: number;
  /** Unsaved CodeMirror changes; a closing tab asks before discarding them. */
  dirty: boolean;
}

export type ShellTab = LogShellTab | BlameShellTab | DiffShellTab | FileShellTab;
export type EditableShellTab = FileShellTab | DiffShellTab;

export const isLogTab = (tab: ShellTab): tab is LogShellTab =>
  tab.kind === 'log' || tab.kind === 'history' || tab.kind === 'compare';

export const TAB_ICON: Record<ShellTab['kind'], string> = {
  log: 'graph/graphLayout',
  history: 'general/history',
  compare: 'vcs/diff',
  blame: 'nodes/annotation',
  diff: 'vcs/diff',
  file: 'fileTypes/text',
};

/** Filters of a fresh log tab (no filtering); the host extends them per tab. */
export const EMPTY_FILTERS: LogFilters = {
  branches: [],
  users: [],
  paths: [],
  text: '',
  regex: false,
  matchCase: false,
};

export const DEFAULT_OPTIONS: LogOptions = { sort: 'topo', firstParent: false };

/** Stable id of the (non-closable) main log tab of a repository. */
export const MAIN_TAB = (root: string) => `main:${root}`;

let nextTabId = 1;
export const newTabId = (kind: string) => `${kind}-${nextTabId++}`;

let nextToastSeq = 1;
export const nextToastId = () => `shell-${nextToastSeq++}`;

/** Auto-dismiss timer of a toast; `paused` keeps the remaining time while the balloon is hovered. */
export interface ToastTimer {
  handle: number;
  deadline: number;
  remaining: number;
  paused: boolean;
}

/** Balloons shown at once; older ones are dropped (and their timers cleared). */
export const TOAST_LIMIT = 7;

export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export const isEditable = (target: EventTarget | null) => {
  const el = target as HTMLElement | null;
  if (!el) return false;
  return (
    el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable === true
  );
};

export interface OpenLogRequest {
  /** Reuse an existing shell tab id (the main log tab, a retry of a failed tab). */
  id?: string;
  kind: LogTabKind;
  root: string;
  title?: string;
  filters?: LogFilters;
  compare?: LogCompare;
  /** Hash to select after loading (link from the Commit sidebar / Blame view). */
  select?: string;
  closable?: boolean;
}

export function boundedHistory(lines: ConsoleLineEvent[], limit?: number) {
  return limit && lines.length > limit ? lines.slice(-limit) : lines;
}

/** Compare target of the `+` menu: the active branch against its upstream (or another ref). */
export function compareTargetOf(activeTab: ShellTab | null): LogCompare | undefined {
  if (!activeTab || !isLogTab(activeTab) || !activeTab.init) return undefined;
  const { head, refs } = activeTab.init;
  if (head.detached || !head.branch) return undefined;
  const tabRefs = refs.filter((r) => !r.root || r.root === activeTab.root);
  const local = tabRefs.find((r) => r.type === 'local' && r.name === head.branch);
  if (!local) return undefined;
  const upstream = local.upstream
    ? (tabRefs.find((r) => r.type === 'remote' && r.name === local.upstream) ??
      tabRefs.find((r) => r.type === 'local' && r.name === local.upstream))
    : undefined;
  const other =
    upstream ?? tabRefs.find((r) => (r.type === 'local' || r.type === 'remote') && r.fullName !== local.fullName);
  return other ? { ref: local.fullName, with: other.fullName } : undefined;
}
