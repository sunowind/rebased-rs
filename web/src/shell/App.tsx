// Desktop workbench shell root (Wave 1 P0-D, fully wired in Wave 3 P3-C): the classic IntelliJ /
// Rebased layout — overlay <TopToolbar/>, resizable left tool window (<CommitSidebar/> or the
// Worktrees view), a multi-tab main area (one <LogTabView/> per Git log tab plus blame / diff preview
// tabs) and the collapsible, resizable Git Console at the bottom.
//
// Wiring:
//  - repositories: `app.getState` bootstrap + `repos` / `console` / `toast` / `progress` / `theme` events;
//  - log tabs: `log.openTab` (mode log / fileHistory / compareRefs) → `<LogTabView/>`, `log:<tabId>`
//    `refresh` / `selectRow` / `closeTab` from the shell side;
//  - blame tabs: `blame.blameFile` (+ optional `blame.fileContent`) → `<BlameView/>`;
//  - the floating `<BranchesPopup/>` under the branch pill (`Ctrl+V` / `Cmd+Shift+\``);
//  - backend dialogs: `dialog:open` / `dialog:close` events → the <ModalHost/> stack with <DialogView/>.
//
// The host namespaces of the later waves answer `unimplemented` outside their wave (docs/CONTRACTS.md
// §2.3) and the browser preview rejects every call: a tab that cannot get its payload shows the
// host's message with a retry action instead of a blank/frozen workbench.

import { open as openNativeFolder } from '@tauri-apps/plugin-dialog';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { CommitSidebar } from '../commit';
import { DialogView } from '../dialog';
import { BlameView } from '../diff/BlameView';
import { DiffViewer } from '../diff/DiffViewer';
import { historicalRenameOldPath } from '../diff/historicalRename';
import { FileViewer } from '../file/FileViewer';
import { ActionButton, basename } from '../lib/components';
import type { PaletteItem } from '../lib/commandPalette';
import { loadPaletteMru, recordPaletteMru } from '../lib/commandPalette';
import { Icon } from '../lib/icons';
import { isMac, shortcutKey } from '../lib/keys';
import type { Language, Locale } from '../lib/l10n';
import { getLanguage, onLocaleChange, setLocale, t } from '../lib/l10n';
import type { MenuEntry } from '../lib/menu';
import { recordQuickOpenMru } from '../lib/quickOpen';
import {
  BrowserPreviewError,
  CancelledError,
  commands,
  events,
  listenEvent,
  fire,
  inTauriShell,
  persist,
  persisted,
} from '../lib/rpc';
import { applyTheme } from '../lib/theme';
import { LogTabView } from '../log/LogTabView';
import type {
  ActionItem,
  AppSettings,
  BlameLine,
  BranchesRepo,
  BranchesState,
  BranchRef,
  Change,
  ConsoleLineEvent,
  LogCompare,
  LogFilters,
  LogInit,
  LogOptions,
  OpsCloneParams,
  ProgressEvent,
  RecentRepo,
  RepoSummary,
  Value,
} from '../types/bindings';
import { BranchesPopup } from './BranchesPopup';
import { CommandPalette } from './CommandPalette';
import { GitConsole } from './GitConsole';
import { type ModalEntry, ModalHost } from './ModalHost';
import { QuickOpenModal } from './QuickOpenModal';
import { RepoHealthBanner } from './RepoHealthBanner';
import { SettingsModal } from './SettingsModal';
import { type ShellToast, type ShellToastLevel, ToastHost } from './ToastHost';
import { TopToolbar } from './TopToolbar';
import type { ToolbarBusy } from './TopToolbar';
import { WelcomeView } from './WelcomeView';
import { WorktreesView } from './WorktreesView';

// ---------------------------------------------------------------- Tab model

type LogTabKind = 'log' | 'history' | 'compare';

interface BaseTab {
  /** Shell-side tab id (DOM key; also the stable id of a repository's main log tab). */
  id: string;
  /** Repository the tab belongs to (tabs die with their repository). */
  root: string;
  title: string;
  closable: boolean;
}

interface LogShellTab extends BaseTab {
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

interface BlameShellTab extends BaseTab {
  kind: 'blame';
  status: 'loading' | 'ready' | 'unavailable';
  path: string;
  revision: string;
  lines?: BlameLine[];
  content?: string | null;
  error?: string;
}

interface DiffShellTab extends BaseTab {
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

interface FileShellTab extends BaseTab {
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

type ShellTab = LogShellTab | BlameShellTab | DiffShellTab | FileShellTab;
type EditableShellTab = FileShellTab | DiffShellTab;

const isLogTab = (tab: ShellTab): tab is LogShellTab =>
  tab.kind === 'log' || tab.kind === 'history' || tab.kind === 'compare';

const TAB_ICON: Record<ShellTab['kind'], string> = {
  log: 'graph/graphLayout',
  history: 'general/history',
  compare: 'vcs/diff',
  blame: 'nodes/annotation',
  diff: 'vcs/diff',
  file: 'fileTypes/text',
};

/** Filters of a fresh log tab (no filtering); the host extends them per tab. */
const EMPTY_FILTERS: LogFilters = { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false };
const DEFAULT_OPTIONS: LogOptions = { sort: 'topo', firstParent: false };

/** Stable id of the (non-closable) main log tab of a repository. */
const MAIN_TAB = (root: string) => `main:${root}`;

let nextTabId = 1;
const newTabId = (kind: string) => `${kind}-${nextTabId++}`;

let nextToastSeq = 1;
const nextToastId = () => `shell-${nextToastSeq++}`;

/** Auto-dismiss timer of a toast; `paused` keeps the remaining time while the balloon is hovered. */
interface ToastTimer {
  handle: number;
  deadline: number;
  remaining: number;
  paused: boolean;
}

/** Balloons shown at once; older ones are dropped (and their timers cleared). */
const TOAST_LIMIT = 7;

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * Palette entry of one branch / remote branch / tag: the checkout is exactly the `branches.runRef`
 * call of <BranchesPopupContent/>, and its rejection reaches the palette's onError (shell toast).
 */
function branchItem(repo: BranchesState['repos'][number], ref: BranchRef): PaletteItem {
  const { root, name: repoName } = repo;
  const badge = ref.current
    ? t('Current')
    : ref.type === 'remote'
      ? t('Remote')
      : ref.type === 'tag'
        ? t('Tag')
        : undefined;
  return {
    id: `branch:${root}:${ref.type}:${ref.name}`,
    category: 'Branch',
    title: ref.name,
    subtitle: ref.upstream ?? (ref.type === 'local' ? repoName : root),
    badge,
    keywords: ['branch', 'checkout', 'switch', ref.type],
    run: () => {
      if (ref.current) return undefined;
      return commands
        .branchesRunRef({
          root,
          name: ref.name,
          type: ref.type,
          action: 'checkout',
          currentBranch: repo.branch,
          expectedHead: repo.headHash,
          expectedHash: ref.hash,
        })
        .then(() => undefined);
    },
  };
}

const isEditable = (target: EventTarget | null) => {
  const el = target as HTMLElement | null;
  if (!el) return false;
  return (
    el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable === true
  );
};

interface OpenLogRequest {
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

function boundedHistory(lines: ConsoleLineEvent[], limit?: number) {
  return limit && lines.length > limit ? lines.slice(-limit) : lines;
}

export function App() {
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [activeRoot, setActiveRoot] = useState<string | null>(null);
  const [recentRepos, setRecentRepos] = useState<RecentRepo[]>([]);
  const recentRequest = useRef(0);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [consoleLines, setConsoleLines] = useState<ConsoleLineEvent[]>([]);
  const consoleClearEpoch = useRef(0);
  const [toasts, setToasts] = useState<ShellToast[]>([]);
  // `progress` notifications are not part of the typed event contract; the host never emits them.
  const progress: ProgressEvent[] = [];
  // The Git Console starts collapsed so the workbench owns >=80% of the canvas on first launch
  // (and on the 1024x680 minimum window); the last explicit toggle is remembered.
  const [consoleVisible, setConsoleVisible] = useState<boolean>(() => persisted('shell.consoleVisible', false));
  const [consoleHeight, setConsoleHeight] = useState<number>(() => persisted('shell.consoleHeight', 220));
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => persisted('shell.sidebarWidth', 280));
  const [sidebarVisible, setSidebarVisible] = useState<boolean>(() => persisted('shell.sidebarVisible', true));
  const [sideView, setSideView] = useState<'commit' | 'worktrees'>(() => {
    const saved = persisted<string>('shell.sideView', 'commit');
    return saved === 'worktrees' ? 'worktrees' : 'commit';
  });
  const [commitFocus, setCommitFocus] = useState<{ root: string; token: number }>();
  const [modals, setModals] = useState<ModalEntry[]>([]);
  const [branchesAnchor, setBranchesAnchor] = useState<{ root: string; rect: DOMRect } | null>(null);
  // Global command palette (M3.1): `null` = closed, `''` = open with an empty query (a leading `>` /
  // `@` / `#` of the input switches the mode inside the component).
  const [palettePrefix, setPalettePrefix] = useState<string | null>(null);
  // Quick Open (⌘P): the root whose files are listed, or null while the popup is closed.
  const [quickOpenRoot, setQuickOpenRoot] = useState<string | null>(null);
  const [paletteMru, setPaletteMru] = useState<string[]>(() => loadPaletteMru());
  // Branches model of the palette (`branches.ready`), fetched lazily when the palette opens.
  const [paletteBranches, setPaletteBranches] = useState<BranchesState | null>(null);
  const [paletteBranchesLoading, setPaletteBranchesLoading] = useState(false);
  const [locale, setLocaleState] = useState<Locale>(() => {
    const saved = persisted<Locale>('shell.locale', 'system');
    return saved === 'en' || saved === 'zh-cn' ? saved : 'system';
  });
  const localeRef = useRef(locale);
  const [tabs, setTabs] = useState<ShellTab[]>([]);
  const [tabOrder, setTabOrder] = useState<Record<string, string[]>>({});
  const [draggingTabId, setDraggingTabId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<{ id: string; after: boolean } | null>(null);
  const dragTabRef = useRef<{ root: string; id: string } | null>(null);
  const dragFromCloseRef = useRef(false);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);
  const savedTabIdRef = useRef<string | null>(persisted<string | null>('shell.activeTabId', null));

  // Latest values for the handlers (state updates are async; shortcuts / events need the current one).
  const consoleHeightRef = useRef(consoleHeight);
  const sidebarWidthRef = useRef(sidebarWidth);
  const settingsRef = useRef(settings);
  const activeRootRef = useRef(activeRoot);
  const tabsRef = useRef<ShellTab[]>(tabs);
  // Opening a Log allocates a host model even if its loading tab has since closed.
  const pendingLogs = useRef(new Map<string, LogShellTab>());
  const pendingBlames = useRef(new Map<string, BlameShellTab>());
  const showLogTimerRef = useRef<number | undefined>(undefined);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const logRefreshRef = useRef(new Map<string, () => void>());
  const fileDirtyRef = useRef(new Map<string, boolean>());
  const fileSaveRef = useRef(new Map<string, () => Promise<boolean>>());
  const closingConfirmedRef = useRef(false);
  const quitHoldRef = useRef(false);
  const activeTabIdRef = useRef(activeTabId);
  const activeTabByRootRef = useRef(new Map<string, string>());
  const closeRepoRef = useRef<(root: string) => void>(() => undefined);
  const branchPillRef = useRef<HTMLButtonElement>(null);
  const modalsRef = useRef<ModalEntry[]>(modals);
  // In-flight guard for the top toolbar actions: a second click must not stack another fetch/update.
  const toolbarBusyRef = useRef<ToolbarBusy>({});
  const [toolbarBusy, setToolbarBusy] = useState<ToolbarBusy>({});
  activeRootRef.current = activeRoot;
  tabsRef.current = tabs;
  activeTabIdRef.current = activeTabId;
  modalsRef.current = modals;

  useEffect(() => {
    settingsRef.current = settings;
  }, [settings]);

  const activateTabForRoot = useCallback((root: string, id: string) => {
    activeTabByRootRef.current.set(root, id);
    if (!activeRootRef.current || activeRootRef.current === root) setActiveTabId(id);
  }, []);

  const switchToRepoTab = useCallback((root: string) => {
    const repoTabs = tabsRef.current.filter((x) => x.root === root);
    const preferred = activeTabByRootRef.current.get(root);
    const target =
      (preferred && repoTabs.some((x) => x.id === preferred) ? preferred : null) ??
      repoTabs.find((x) => x.id === MAIN_TAB(root))?.id ??
      repoTabs[repoTabs.length - 1]?.id ??
      null;
    setActiveTabId(target);
  }, []);

  const activeRepo = repos.find((r) => r.root === activeRoot) ?? repos[0] ?? null;
  const visibleTabs = useMemo(() => {
    if (!activeRepo) return [];
    const rootTabs = tabs.filter((x) => x.root === activeRepo.root);
    const order = tabOrder[activeRepo.root];
    if (!order?.length) return rootTabs;
    const rank = new Map(order.map((id, i) => [id, i]));
    return [...rootTabs].sort(
      (a, b) => (rank.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (rank.get(b.id) ?? Number.MAX_SAFE_INTEGER),
    );
  }, [tabs, activeRepo?.root, tabOrder]);

  const reorderTab = useCallback((root: string, fromId: string, toId: string, after: boolean) => {
    if (fromId === toId) return;
    setTabOrder((prev) => {
      const rootTabs = tabsRef.current.filter((x) => x.root === root);
      const current = prev[root];
      const rank = current?.length ? new Map(current.map((id, i) => [id, i])) : null;
      const ids = (
        rank
          ? [...rootTabs].sort(
              (a, b) => (rank.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (rank.get(b.id) ?? Number.MAX_SAFE_INTEGER),
            )
          : rootTabs
      ).map((x) => x.id);
      const fromIdx = ids.indexOf(fromId);
      if (fromIdx < 0 || !ids.includes(toId)) return prev;
      ids.splice(fromIdx, 1);
      const targetIdx = ids.indexOf(toId);
      ids.splice(after ? targetIdx + 1 : targetIdx, 0, fromId);
      return { ...prev, [root]: ids };
    });
  }, []);

  const clearTabDrag = useCallback(() => {
    dragTabRef.current = null;
    dragFromCloseRef.current = false;
    setDraggingTabId(null);
    setDropTarget(null);
  }, []);

  // ---------------------------------------------------------------- Toasts

  const toastTimers = useRef(new Map<string, ToastTimer>());
  const toastsRef = useRef<ShellToast[]>([]);

  const dismissToast = useCallback((id: string) => {
    const timer = toastTimers.current.get(id);
    if (timer) {
      clearTimeout(timer.handle);
      toastTimers.current.delete(id);
    }
    const next = toastsRef.current.filter((x) => x.id !== id);
    toastsRef.current = next;
    setToasts(next);
  }, []);

  /** Starts (or restarts) the auto-dismiss timer of a toast. */
  const armToast = (id: string, ms: number) => {
    const previous = toastTimers.current.get(id);
    if (previous) clearTimeout(previous.handle);
    const handle = window.setTimeout(() => dismissToast(id), ms);
    toastTimers.current.set(id, { handle, deadline: performance.now() + ms, remaining: ms, paused: false });
  };

  const pushToast = (toast: ShellToast) => {
    // Dropped toasts must not leave their timers behind.
    const overflow = toastsRef.current.length + 1 - TOAST_LIMIT;
    if (overflow > 0) {
      for (const dropped of toastsRef.current.slice(0, overflow)) {
        const timer = toastTimers.current.get(dropped.id);
        if (timer) {
          clearTimeout(timer.handle);
          toastTimers.current.delete(dropped.id);
        }
      }
    }
    const next = [...toastsRef.current.slice(-(TOAST_LIMIT - 1)), toast];
    toastsRef.current = next;
    setToasts(next);
    armToast(toast.id, toast.durationMs ?? 5000);
  };

  /** Hovering a balloon pauses its auto-dismiss, so it can be read and dismissed by hand. */
  const pauseToast = (id: string) => {
    const timer = toastTimers.current.get(id);
    if (!timer || timer.paused) return;
    clearTimeout(timer.handle);
    timer.paused = true;
    timer.remaining = Math.max(300, timer.deadline - performance.now());
  };

  const resumeToast = (id: string) => {
    const timer = toastTimers.current.get(id);
    if (!timer || !timer.paused) return;
    timer.paused = false;
    timer.handle = window.setTimeout(() => dismissToast(id), timer.remaining);
    timer.deadline = performance.now() + timer.remaining;
  };

  /** Toasts a failure unless it is a cancellation (silent) or the browser-preview state (bannered). */
  const reportError = (e: unknown) => {
    if (e instanceof CancelledError || e instanceof BrowserPreviewError) return;
    pushToast({ id: nextToastId(), level: 'error', title: t('Error'), message: errorText(e) });
  };
  const reportErrorRef = useRef(reportError);
  reportErrorRef.current = reportError;

  // ---------------------------------------------------------------- Tab plumbing

  const registerLogRefresh = useCallback((tabId: string, refresh: () => void) => {
    const handlers = logRefreshRef.current;
    handlers.set(tabId, refresh);
    return () => {
      if (handlers.get(tabId) === refresh) handlers.delete(tabId);
    };
  }, []);

  const patchLogTab = useCallback((id: string, update: (tab: LogShellTab) => LogShellTab) => {
    setTabs((ts) => ts.map((x) => (x.id === id && isLogTab(x) ? update(x) : x)));
  }, []);

  const patchBlameTab = useCallback((id: string, update: (tab: BlameShellTab) => BlameShellTab) => {
    setTabs((ts) => ts.map((x) => (x.id === id && x.kind === 'blame' ? update(x) : x)));
  }, []);

  /** Removes a tab without any question (the confirmation, if any, already happened). */
  const dropTab = useCallback((id: string) => {
    const tab = tabsRef.current.find((x) => x.id === id);
    if (!tab) return;
    pendingLogs.current.delete(id);
    pendingBlames.current.delete(id);
    // Log tabs own a host model: release it before dropping the view.
    if (isLogTab(tab) && tab.init) fire(commands.logCloseTab({ tabId: tab.init.tabId }));
    fileDirtyRef.current.delete(id);
    fileSaveRef.current.delete(id);
    setTabs((ts) => ts.filter((x) => x.id !== id));
    setTabOrder((prev) => {
      const order = prev[tab.root];
      if (!order?.includes(id)) return prev;
      return { ...prev, [tab.root]: order.filter((x) => x !== id) };
    });
  }, []);

  const protectFileTabs = useCallback(
    (scope: (tab: EditableShellTab) => boolean, proceed: () => void, discardLabel?: string) => {
      const dirty = () =>
        tabsRef.current.filter(
          (tab): tab is EditableShellTab =>
            (tab.kind === 'file' || tab.kind === 'diff') &&
            scope(tab) &&
            (fileDirtyRef.current.get(tab.id) ?? Boolean(tab.dirty)),
        );
      const affected = dirty();
      if (!affected.length) {
        proceed();
        return;
      }
      const key = `confirm-close:${affected.map((tab) => tab.id).join('|')}`;
      const confirmation: ModalEntry = {
        key,
        render: (close) => (
          <UnsavedChangesDialog
            title={affected.map((tab) => tab.title).join(', ')}
            path={affected.map((tab) => (tab.kind === 'file' ? tab.path : tab.change.path)).join('\n')}
            discardLabel={discardLabel}
            onDiscard={() => {
              close();
              proceed();
            }}
            onCancel={close}
            onSave={async () => {
              // An in-flight write can finish after Escape. Do not begin another
              // write or close/reload anything after the user dismissed this prompt.
              const stillConfirmed = () => modalsRef.current.includes(confirmation);
              for (const tab of dirty()) {
                if (!stillConfirmed()) return false;
                const save = fileSaveRef.current.get(tab.id);
                if (!save || !(await save())) return false;
              }
              if (dirty().length || !stillConfirmed()) return false;
              close();
              proceed();
              return true;
            }}
          />
        ),
      };
      setModals((m) => (m.some((x) => x.key === key) ? m : [...m, confirmation]));
    },
    [],
  );

  useEffect(() => {
    if (!inTauriShell) return;
    let live = true;
    let unlisten: (() => void) | undefined;
    const window = getCurrentWindow();
    void window
      .onCloseRequested((event) => {
        event.preventDefault();
        if (closingConfirmedRef.current) return;
        protectFileTabs(
          () => true,
          () => {
            closingConfirmedRef.current = true;
            // Finish the intercepted request once, just as Tauri does after an unprevented close.
            void window.destroy().catch((error) => {
              closingConfirmedRef.current = false;
              reportErrorRef.current(error);
            });
          },
        );
      })
      .then((off) => {
        if (live) unlisten = off;
        else off();
      })
      .catch((error) => reportErrorRef.current(error));
    return () => {
      live = false;
      unlisten?.();
    };
  }, [protectFileTabs]);

  useEffect(() => {
    let heldRequest: number | undefined;
    const release = (requestId = heldRequest) => {
      if (requestId !== heldRequest) return;
      heldRequest = undefined;
      quitHoldRef.current = false;
      document.querySelector('.shell-root')?.removeAttribute('inert');
    };
    let timer: number | undefined;
    const off = listenEvent(events.quitRequestedEvent, ({ requestId }) => {
      const dirty = tabsRef.current.some(
        (tab) =>
          (tab.kind === 'file' || tab.kind === 'diff') && (fileDirtyRef.current.get(tab.id) ?? Boolean(tab.dirty)),
      );
      const ready =
        !dirty &&
        !closingConfirmedRef.current &&
        !modalsRef.current.some((modal) => modal.key.startsWith('confirm-close:'));
      if (ready) {
        heldRequest = requestId;
        quitHoldRef.current = true;
        document.querySelector('.shell-root')?.setAttribute('inert', '');
        window.clearTimeout(timer);
        // If the response is stale or the host rejects Quit, restore input.
        timer = window.setTimeout(() => release(requestId), 2000);
      }
      void commands.appQuitResponse(requestId, ready).catch((error) => {
        reportErrorRef.current(error);
        release(requestId);
      });
    });
    return () => {
      off();
      window.clearTimeout(timer);
      release();
    };
  }, []);

  const closeTab = useCallback(
    (id: string) => {
      const tab = tabsRef.current.find((x) => x.id === id);
      if (!tab || !tab.closable) return;
      // An edited file must never lose its CodeMirror buffer on a stray ⌘W / close click.
      if (tab.kind === 'file' || tab.kind === 'diff') {
        protectFileTabs(
          (file) => file.id === id,
          () => dropTab(id),
        );
        return;
      }
      dropTab(id);
    },
    [dropTab, protectFileTabs],
  );

  /** Opens (or reopens, when `id` is reused) a log / file history / compare refs tab via `log.openTab`. */
  const openLogTab = useCallback(
    async (req: OpenLogRequest) => {
      const id = req.id ?? newTabId(req.kind);
      const previous = tabsRef.current.find((x) => x.id === id);
      if (previous && isLogTab(previous) && previous.init) fire(commands.logCloseTab({ tabId: previous.init.tabId }));
      const tab: LogShellTab = {
        id,
        kind: req.kind,
        root: req.root,
        title: req.title ?? t('Log'),
        closable: req.closable ?? true,
        status: 'loading',
        filters: req.filters,
        compare: req.compare,
        select: req.select,
      };
      pendingLogs.current.set(id, tab);
      setTabs((ts) => [...ts.filter((x) => x.id !== id), tab]);
      activateTabForRoot(req.root, id);
      try {
        const init = await commands.logOpenTab({
          mode: req.kind,
          repoRoots: [req.root],
          multi: false,
          filters: req.filters ?? { ...EMPTY_FILTERS },
          options: { ...DEFAULT_OPTIONS },
          compare: req.compare,
          select: req.select,
        });
        if (pendingLogs.current.get(id) !== tab) {
          fire(commands.logCloseTab({ tabId: init.tabId }));
          return;
        }
        patchLogTab(id, (x) => ({ ...x, status: 'ready', init, title: init.title || x.title }));
      } catch (e) {
        if (pendingLogs.current.get(id) === tab)
          patchLogTab(id, (x) => ({ ...x, status: 'unavailable', error: errorText(e) }));
      } finally {
        if (pendingLogs.current.get(id) === tab) pendingLogs.current.delete(id);
      }
    },
    [patchLogTab],
  );

  /** Opens a blame tab for a file (`blame.blameFile` + the optional `blame.fileContent` code column). */
  const openBlameTab = useCallback(
    async (root: string, path: string, revision: string, replaceId?: string) => {
      const id = replaceId ?? newTabId('blame');
      const tab: BlameShellTab = {
        id,
        kind: 'blame',
        root,
        title: basename(path),
        closable: true,
        status: 'loading',
        path,
        revision,
      };
      pendingBlames.current.set(id, tab);
      setTabs((ts) => [...ts.filter((x) => x.id !== id), tab]);
      activateTabForRoot(root, id);
      try {
        const [lines, content] = await Promise.all([
          commands.blameBlameFile({ repoRoot: root, path, revision }),
          // The code column is optional: a host without `fileContent` degrades to the annotation only.
          commands.blameFileContent({ repoRoot: root, path, revision }).catch(() => null),
        ]);
        if (pendingBlames.current.get(id) !== tab) return;
        patchBlameTab(id, (x) => ({ ...x, status: 'ready', lines, content }));
      } catch (e) {
        if (pendingBlames.current.get(id) !== tab) return;
        patchBlameTab(id, (x) => ({ ...x, status: 'unavailable', error: errorText(e) }));
      } finally {
        if (pendingBlames.current.get(id) === tab) pendingBlames.current.delete(id);
      }
    },
    [activateTabForRoot, patchBlameTab],
  );

  /** Shows a single local change in the main area; the working-tree diff preview tab is reused per repository. */
  const previewDiff = useCallback(
    (change: Change, files?: Change[]) => {
      const existing = tabsRef.current.find(
        (x): x is DiffShellTab => x.kind === 'diff' && x.after === '' && x.root === change.root,
      );
      const id = existing?.id ?? newTabId('diff');
      const sameFile = Boolean(
        existing && existing.change.root === change.root && existing.change.path === change.path,
      );
      const tab: DiffShellTab = {
        id,
        kind: 'diff',
        root: change.root,
        title: basename(change.path),
        closable: true,
        change,
        before: 'HEAD',
        after: '',
        files,
        dirty: sameFile ? existing?.dirty : false,
      };
      const apply = () => {
        if (!sameFile) fileDirtyRef.current.delete(id);
        setTabs((ts) => (existing ? ts.map((x) => (x.id === id ? tab : x)) : [...ts, tab]));
        activateTabForRoot(change.root, id);
      };
      if (existing && !sameFile) protectFileTabs((file) => file.id === id, apply);
      else apply();
    },
    [activateTabForRoot, protectFileTabs],
  );

  /** Opens (or re-activates) a `diff` tab for a commit / revision file diff in the main tab strip. */
  const openDiffTab = useCallback(
    (change: Change, before: string, after: string, files?: Change[]) => {
      const existing = tabsRef.current.find(
        (x): x is DiffShellTab =>
          x.kind === 'diff' &&
          x.root === change.root &&
          x.change.path === change.path &&
          x.change.oldPath === change.oldPath &&
          x.before === before &&
          x.after === after,
      );
      if (existing) {
        if (files) setTabs((ts) => ts.map((x) => (x.id === existing.id && x.kind === 'diff' ? { ...x, files } : x)));
        activateTabForRoot(change.root, existing.id);
        return;
      }
      const id = newTabId('diff');
      const tab: DiffShellTab = {
        id,
        kind: 'diff',
        root: change.root,
        title: basename(change.path),
        closable: true,
        change,
        before,
        after,
        files,
      };
      setTabs((ts) => [...ts, tab]);
      activateTabForRoot(change.root, id);
    },
    [activateTabForRoot],
  );

  /** Switches a diff tab in place to another file from its `files` list (Previous / Next File). */
  const switchDiffTabFile = useCallback(
    (tabId: string, next: Change) => {
      protectFileTabs(
        (tab) => tab.id === tabId,
        () =>
          setTabs((ts) =>
            ts.map((x) =>
              x.id === tabId && x.kind === 'diff'
                ? { ...x, root: next.root, title: basename(next.path), change: next }
                : x,
            ),
          ),
      );
    },
    [protectFileTabs],
  );

  /**
   * Opens (or re-activates) the `file` tab of a repository path — Quick Open, Jump to Source (F4),
   * the blame / diff toolbars and the palette all end up here. `line` scrolls and focuses the editor.
   */
  const openFileTab = useCallback(
    (root: string, path: string, line?: number) => {
      recordQuickOpenMru(root, path);
      const existing = tabsRef.current.find(
        (x): x is FileShellTab => x.kind === 'file' && x.root === root && x.path === path,
      );
      if (existing) {
        setTabs((ts) =>
          ts.map((x) =>
            x.id === existing.id && x.kind === 'file'
              ? { ...x, line: line ?? x.line, lineToken: line === undefined ? x.lineToken : x.lineToken + 1 }
              : x,
          ),
        );
        activateTabForRoot(root, existing.id);
        return;
      }
      const id = newTabId('file');
      const tab: FileShellTab = {
        id,
        kind: 'file',
        root,
        title: basename(path),
        closable: true,
        path,
        line,
        lineToken: line === undefined ? 0 : 1,
        dirty: false,
      };
      setTabs((ts) => [...ts, tab]);
      activateTabForRoot(root, id);
    },
    [activateTabForRoot],
  );

  /** <FileViewer/> and editable <DiffViewer/> report dirty state here, for the tab marker and close guard. */
  const setFileTabDirty = useCallback((id: string, dirty: boolean) => {
    fileDirtyRef.current.set(id, dirty);
    setTabs((ts) =>
      ts.map((x) =>
        x.id === id && (x.kind === 'file' || x.kind === 'diff') && Boolean(x.dirty) !== dirty ? { ...x, dirty } : x,
      ),
    );
  }, []);

  /** Links a commit of the Commit sidebar / Blame view into the log: selects it in the main log tab. */
  const selectCommit = useCallback(
    (root: string, hash: string, sourceTabId?: string) => {
      const current = () => activeRootRef.current === root && activeTabIdRef.current === sourceTabId;
      if (sourceTabId && !current()) return;
      const id = MAIN_TAB(root);
      const tab = tabsRef.current.find((x) => x.id === id);
      if (!tab || !isLogTab(tab) || !tab.init) {
        // No live main log tab yet: open one that selects the commit after its first page.
        void openLogTab({ id, kind: 'log', root, title: t('Log'), select: hash, closable: false });
        return;
      }
      if (sourceTabId) {
        // The same SHA can also be present in the source history or another repository.
        // Address only this root's main log, without resetting a user's existing filters.
        const tabId = tab.init.tabId;
        void commands
          .logSelectRow(tabId, { hash })
          .then((result) => {
            if (!current() || !tabsRef.current.some((x) => x.id === id && isLogTab(x) && x.init?.tabId === tabId))
              return;
            if (!result.selected) {
              reportErrorRef.current(new Error(t('Commit {0} is not visible in the main log.', hash.slice(0, 8))));
              return;
            }
            activateTabForRoot(root, id);
            window.requestAnimationFrame(() => {
              const el = document.getElementById('log-tab-' + tabId);
              if (el?.closest('.tab-view.active'))
                el.querySelector<HTMLElement>('.log-table')?.focus({ preventScroll: true });
            });
          })
          .catch((error) => {
            if (current()) reportErrorRef.current(error);
          });
        return;
      }
      setActiveRoot(root);
      activateTabForRoot(root, id);
      // `log:<tabId>` / `selectRow { hash }` is the frozen instance method (docs/CONTRACTS.md §7).
      // Hosts that do not route it yet fall back to reopening the tab with `select`, so the commit
      // still shows up selected instead of the request vanishing.
      commands.logSelectRow(tab.init.tabId, { hash }).catch(() => {
        void openLogTab({ id, kind: 'log', root, title: t('Log'), select: hash, closable: false });
      });
    },
    [activateTabForRoot, openLogTab],
  );

  /** New filtered log tab from the active tab's filters (`+` / `Option+G`). */
  const openNewLogTab = useCallback(() => {
    const root = activeRootRef.current;
    if (!root) return;
    const source = tabsRef.current.find((x): x is LogShellTab => isLogTab(x) && !!x.init && x.root === root);
    void openLogTab({ kind: 'log', root, filters: source?.init?.filters });
  }, [openLogTab]);

  /** Shows / focuses the main log tab of the active repository (`Cmd+9`, Commit sidebar "Show Git Log"). */
  const showLog = useCallback(() => {
    const root = activeRootRef.current;
    if (!root) return;
    const id = MAIN_TAB(root);
    if (tabsRef.current.some((x) => x.id === id)) activateTabForRoot(root, id);
    else void openLogTab({ id, kind: 'log', root, title: t('Log'), closable: false });
    window.clearTimeout(showLogTimerRef.current);
    showLogTimerRef.current = window.setTimeout(() => {
      showLogTimerRef.current = undefined;
      document.querySelector<HTMLElement>('.tab-view.active .log-table')?.focus({ preventScroll: true });
    }, 0);
  }, [activateTabForRoot, openLogTab]);

  // ---------------------------------------------------------------- Modals (dialog stack)

  const closeModal = useCallback((key: string) => setModals((m) => m.filter((x) => x.key !== key)), []);
  const closeTopModal = useCallback(() => setModals((m) => m.slice(0, -1)), []);

  /** Pushes a backend dialog (`dialog:open`) onto the <ModalHost/> stack. */
  const openDialog = useCallback((dialogId: string, kind: string, props: unknown) => {
    const key = `dialog:${dialogId}`;
    setModals((m) =>
      m.some((x) => x.key === key)
        ? m
        : [
            ...m,
            {
              key,
              kind,
              // Keep the submitting instance (including checked Push roots) across its own prompt.
              keepMountedUnder:
                kind === 'ops.push'
                  ? 'ops.pushRejected'
                  : kind === 'ops.checkoutRevision' || kind === 'ops.merge'
                    ? 'ops.smartOperation'
                    : kind === 'commit.unstash' || kind === 'ops.update'
                      ? 'confirm'
                      : undefined,
              render: (close) => (
                <DialogView
                  kind={kind}
                  props={props}
                  dialogId={dialogId}
                  onSubmit={async (value) => {
                    // `dialog:<id>` / `submit`: the host validates and either resolves (it then emits
                    // `dialog:close`, which pops this entry) or reports why it refused.
                    try {
                      const res = (await commands.dialogSubmit(dialogId, value as Value)) as {
                        ok?: boolean;
                        error?: string;
                      } | null;
                      if (res?.ok === true) {
                        close();
                        return undefined;
                      }
                      if (res?.ok === false) return res.error ?? t('Error');
                      // No `{ ok }` envelope (host resolves itself and sends `dialog:close`): keep the
                      // dialog mounted, a "handled, keep open" answer must not desync the shell.
                      return undefined;
                    } catch (e) {
                      return errorText(e);
                    }
                  }}
                  onCancel={() => {
                    fire(commands.dialogCancel(dialogId));
                    close();
                  }}
                />
              ),
            },
          ],
    );
  }, []);

  // ---------------------------------------------------------------- Bootstrap + events

  useEffect(() => {
    const offs: (() => void)[] = [];
    offs.push(
      listenEvent(events.appMenuEvent, (p) => {
        if (quitHoldRef.current) return;
        switch (p.name) {
          case 'menu:openRepository':
            // Share the picker and its activation step with the palette and toolbar.
            void shortcuts.current.pickAndOpenRepo();
            break;
          case 'menu:openSettings':
            if (modalsRef.current.length || document.querySelector('.palette-backdrop')) return;
            setModals((m) =>
              m.some((x) => x.key === 'settings')
                ? m
                : [
                    ...m,
                    {
                      key: 'settings',
                      render: (close) => (
                        <SettingsModal
                          settings={settingsRef.current}
                          locale={localeRef.current}
                          onLocaleChange={setLocaleState}
                          onSave={saveSettings}
                          close={close}
                        />
                      ),
                    },
                  ],
            );
            break;
          case 'menu:toggleConsole':
            toggleConsole();
            break;
          // View > Command Palette… opens (never toggles) the palette: a menu click and the key chord can
          // therefore never cancel each other into a no-op.
          case 'menu:openCommandPalette':
            if (modalsRef.current.length) return;
            // The two popups never stack: the menu command closes Quick Open like the ⇧⌘P chord does.
            setQuickOpenRoot(null);
            setPalettePrefix((prev) => (prev === null ? '' : prev));
            break;
          case 'menu:reload':
            // Native menu commands must respect a modal's ownership just like keyboard events.
            if (modalsRef.current.length) break;
            protectFileTabs(
              () => true,
              () => window.location.reload(),
              t('Discard & Reload'),
            );
            break;
          case 'menu:closeTab': {
            if (modalsRef.current.length) break;
            // ⌘W closes the active tab; the main log tab is permanent, so it falls back to closing the repo.
            const tab = tabsRef.current.find(
              (x) => x.id === activeTabIdRef.current && x.root === activeRootRef.current,
            );
            if (tab?.closable) closeTab(tab.id);
            else {
              const root = activeRootRef.current;
              if (root) closeRepoRef.current(root);
            }
            break;
          }
        }
      }),
    );
    offs.push(
      listenEvent(events.appReposEvent, (p) => {
        setRepos(p.repos);
        setActiveRoot((root) => (root && p.repos.some((r) => r.root === root) ? root : (p.repos[0]?.root ?? null)));
        // Repo updates do not include persistent recents. Refresh just that list,
        // so the snapshot cannot override a tab selection made in the meantime.
        const request = ++recentRequest.current;
        void commands.appGetState().then((state) => {
          if (request === recentRequest.current) setRecentRepos(state.recentRepos);
        }, reportError);
      }),
    );
    offs.push(
      listenEvent(events.appActiveRepoEvent, (p) => {
        const root = p.root;
        if (!root) return;
        setActiveRoot(root);
        switchToRepoTab(root);
      }),
    );
    offs.push(
      listenEvent(events.appConsoleEvent, (p) =>
        setConsoleLines((lines) => boundedHistory([...lines, p.line], settingsRef.current?.consoleLineLimit)),
      ),
    );
    offs.push(
      listenEvent(events.appToastEvent, (p) => {
        const toast = p.toast;
        // The backend severity (ToastLevel) maps onto the shell's balloon levels.
        const level: ShellToastLevel = toast.level === 'error' ? 'error' : toast.level === 'warn' ? 'warning' : 'info';
        pushToast({
          id: toast.id || nextToastId(),
          level,
          title: toast.title,
          message: toast.message ?? undefined,
          durationMs: toast.durationMs ?? undefined,
        });
      }),
    );
    // Live theme updates now arrive as the typed `appThemeEvent` (the legacy dispatcher is gone).
    offs.push(listenEvent(events.appThemeEvent, (p) => applyTheme(p.theme)));
    // The host opens / closes its floating dialogs by id (docs/CONTRACTS.md §3.2 dialog bridge).
    offs.push(
      listenEvent(events.appDialogOpenEvent, (d) => {
        if (d?.dialogId && d.kind) openDialog(d.dialogId, d.kind, d.props);
      }),
    );
    offs.push(
      listenEvent(events.appDialogCloseEvent, (d) => {
        if (d.dialogId) closeModal(`dialog:${d.dialogId}`);
      }),
    );
    if (inTauriShell) {
      void (async () => {
        try {
          const request = ++recentRequest.current;
          const clearEpoch = consoleClearEpoch.current;
          const state = await commands.appGetState();
          applyTheme(state.theme);
          setRepos(state.repos);
          setActiveRoot(state.activeRepo?.root ?? state.repos[0]?.root ?? null);
          if (request === recentRequest.current) setRecentRepos(state.recentRepos);
          setSettings(state.settings);
          settingsRef.current = state.settings;
          const history = await commands.appGetConsoleHistory();
          if (clearEpoch === consoleClearEpoch.current) {
            setConsoleLines(boundedHistory(history, settingsRef.current?.consoleLineLimit));
          }
        } catch (e) {
          reportError(e);
        }
      })();
    }
    return () => {
      recentRequest.current++;
      pendingLogs.current.clear();
      pendingBlames.current.clear();
      window.clearTimeout(showLogTimerRef.current);
      showLogTimerRef.current = undefined;
      dragCleanupRef.current?.();
      offs.forEach((off) => off());
    };
  }, []);

  // The active repository always has its (non-closable) main log tab.
  useEffect(() => {
    const root = activeRepo?.root;
    if (!root) return;
    const id = MAIN_TAB(root);
    if (tabsRef.current.some((x) => x.id === id)) return;
    void openLogTab({ id, kind: 'log', root, title: t('Log'), closable: false });
  }, [activeRepo?.root, openLogTab]);

  // Tabs die with their repository (the log model of a closed repo is gone).
  useEffect(() => {
    const roots = new Set(repos.map((r) => r.root));
    setTabs((ts) => {
      if (ts.every((x) => roots.has(x.root))) return ts;
      for (const tab of ts) {
        if (!roots.has(tab.root)) {
          pendingLogs.current.delete(tab.id);
          pendingBlames.current.delete(tab.id);
          fileDirtyRef.current.delete(tab.id);
          fileSaveRef.current.delete(tab.id);
          activeTabByRootRef.current.delete(tab.root);
        }
      }
      return ts.filter((x) => roots.has(x.root));
    });
  }, [repos]);

  // Persist left sidebar view and active workspace tab across reloads.
  useEffect(() => {
    persist('shell.sideView', sideView);
  }, [sideView]);

  // Track the actually loaded bundle language so switching locale re-renders translated labels after fetch.
  const [appliedLang, setAppliedLang] = useState<Language>(() => getLanguage());
  useEffect(() => onLocaleChange(setAppliedLang), []);

  // The UI language of the workbench (palette "Language: …" entries and Settings; 'system' follows the OS).
  useEffect(() => {
    localeRef.current = locale;
    persist('shell.locale', locale);
    void setLocale(locale);
  }, [locale]);

  useEffect(() => {
    document.documentElement.lang = appliedLang === 'zh-cn' ? 'zh-CN' : 'en';
  }, [appliedLang]);

  // The palette lists the branches of the open repositories: fetched only while it is open (and again
  // when the active repository changed), so the workbench never pays for the popup's model up front.
  const paletteOpen = palettePrefix !== null;
  useEffect(() => {
    const root = activeRepo?.root;
    if (!root) {
      setPaletteBranches(null);
      setPaletteBranchesLoading(false);
      return;
    }
    if (!paletteOpen || !inTauriShell) {
      setPaletteBranchesLoading(false);
      return;
    }
    let cancelled = false;
    setPaletteBranchesLoading(true);
    commands
      .branchesReady()
      .then(
        (state) => {
          if (!cancelled) setPaletteBranches(state);
        },
        () => {
          if (!cancelled) setPaletteBranches(null);
        },
      )
      .finally(() => {
        if (!cancelled) setPaletteBranchesLoading(false);
      });
    return () => {
      cancelled = true;
      setPaletteBranchesLoading(false);
    };
  }, [paletteOpen, activeRepo?.root]);

  useEffect(() => {
    if (activeTabId) persist('shell.activeTabId', activeTabId);
  }, [activeTabId]);

  // Keep the tab strip pointed at an existing tab of the active repository (restoring the last persisted tab when available).
  useEffect(() => {
    if (!visibleTabs.length) {
      if (activeTabId !== null) setActiveTabId(null);
      return;
    }
    if (savedTabIdRef.current && visibleTabs.some((x) => x.id === savedTabIdRef.current)) {
      const target = savedTabIdRef.current;
      savedTabIdRef.current = null;
      if (activeTabId !== target) setActiveTabId(target);
      return;
    }
    if (activeTabId === null || !visibleTabs.some((x) => x.id === activeTabId)) {
      const root = activeRepo?.root ?? visibleTabs[0].root;
      const preferred = activeTabByRootRef.current.get(root);
      const fallback =
        (preferred && visibleTabs.some((x) => x.id === preferred) ? preferred : null) ??
        visibleTabs.find((x) => x.id === MAIN_TAB(root))?.id ??
        visibleTabs[visibleTabs.length - 1].id;
      setActiveTabId(fallback);
    } else if (activeRepo) {
      activeTabByRootRef.current.set(activeRepo.root, activeTabId);
    }
  }, [visibleTabs, activeTabId, activeRepo?.root]);

  // ---------------------------------------------------------------- Repo actions

  const pickingRepo = useRef(false);
  const pickAndOpenRepo = async () => {
    if (pickingRepo.current) return;
    pickingRepo.current = true;
    try {
      const repo = await commands.appPickAndOpenRepo();
      if (repo) setActiveRoot(repo.root); // the repos event brings the full list
    } catch (e) {
      reportError(e);
    } finally {
      pickingRepo.current = false;
    }
  };

  const openRepo = async (path: string, showCommit = false) => {
    try {
      const repo = await commands.appOpenRepo({ path });
      setActiveRoot(repo.root);
      if (showCommit) setSideView('commit');
    } catch (e) {
      reportError(e);
    }
  };

  const closeRepo = (root: string) => {
    protectFileTabs(
      (tab) => tab.root === root,
      () => fire(commands.appCloseRepo({ root })),
    );
  };
  closeRepoRef.current = closeRepo;

  const clearConsole = () => {
    consoleClearEpoch.current++;
    fire(commands.appClearConsole());
    setConsoleLines([]);
  };

  /**
   * Welcome view "Create New Repository…": pick a folder, `git init` it (`ops.init`) and open it as
   * the active repository. Failures (not writable, not empty, no Git) surface as an error toast.
   */
  const createRepository = async () => {
    if (!inTauriShell) {
      pushToast({
        id: nextToastId(),
        level: 'info',
        title: t('Create New Repository…'),
        message: t('The desktop backend is not connected in the browser preview.'),
      });
      return;
    }
    let picked: string | string[] | null;
    try {
      picked = await openNativeFolder({
        directory: true,
        multiple: false,
        title: t('Select a folder for the new repository'),
      });
    } catch (e) {
      reportError(e);
      return;
    }
    if (typeof picked !== 'string' || !picked) return;
    try {
      // `ops.init` runs `git init` in the folder and opens it on the host side already.
      await commands.opsInit({ dir: picked });
      pushToast({ id: nextToastId(), level: 'success', title: t('Repository created'), message: picked });
    } catch (e) {
      reportError(e);
      return;
    }
    // Make it the active repository (also refreshes the shell's repository list via `repos`).
    await openRepo(picked);
  };

  /** Welcome view "Clone from VCS…": the existing `ops.clone` dialog, committing through `ops.clone`. */
  const openCloneDialog = async () => {
    if (modals.some((m) => m.key === 'dialog:clone')) return;
    // Clone next to the most recent repository; without one, pick the destination folder up front.
    // (The dialog's own Browse… button picks a folder through the Tauri dialog plugin.)
    let parent = recentRepos[0]?.root.replace(/[\\/][^\\/]+$/, '') ?? '';
    if (!parent && inTauriShell) {
      try {
        const picked = await openNativeFolder({
          directory: true,
          multiple: false,
          title: t('Select a folder for the cloned repository'),
        });
        if (typeof picked !== 'string') return;
        parent = picked;
      } catch (e) {
        reportError(e);
        return;
      }
    }
    setModals((m) => [
      ...m,
      {
        key: 'dialog:clone',
        render: (close) => (
          <DialogView
            kind="ops.clone"
            props={{ parent }}
            onSubmit={async (value) => {
              try {
                await commands.opsClone(value as OpsCloneParams);
                close();
                pushToast({ id: nextToastId(), level: 'success', title: t('Repository cloned') });
                // `ops.clone` does not broadcast `repos`; refresh the workbench state after it opened the clone.
                const request = ++recentRequest.current;
                void commands.appGetState().then(
                  (state) => {
                    setRepos(state.repos);
                    if (request === recentRequest.current) setRecentRepos(state.recentRepos);
                    setActiveRoot(state.activeRepo?.root ?? state.repos[0]?.root ?? null);
                  },
                  (e) => reportError(e),
                );
                return undefined;
              } catch (e) {
                return errorText(e);
              }
            }}
            onCancel={() => close()}
          />
        ),
      },
    ]);
  };

  // ---------------------------------------------------------------- Settings

  const saveSettings = async (partial: Partial<AppSettings>): Promise<boolean> => {
    try {
      const merged = await commands.appUpdateSettings(partial);
      settingsRef.current = merged;
      setSettings(merged);
      setConsoleLines((lines) => boundedHistory(lines, merged.consoleLineLimit));
      pushToast({ id: nextToastId(), level: 'success', title: t('Settings saved') });
      return true;
    } catch (e) {
      reportError(e);
      return false;
    }
  };

  const openSettings = () => {
    if (modals.some((m) => m.key === 'settings')) return;
    setModals((m) => [
      ...m,
      {
        key: 'settings',
        render: (close) => (
          <SettingsModal
            settings={settings}
            locale={locale}
            onLocaleChange={setLocaleState}
            onSave={saveSettings}
            close={close}
          />
        ),
      },
    ]);
  };

  // ---------------------------------------------------------------- Workbench actions

  const toggleConsole = useCallback(() => {
    setConsoleVisible((v) => {
      persist('shell.consoleVisible', !v);
      return !v;
    });
  }, []);

  const toggleSidebar = useCallback(() => {
    setSidebarVisible((v) => {
      persist('shell.sidebarVisible', !v);
      return !v;
    });
  }, []);

  const showConsole = useCallback(() => {
    persist('shell.consoleVisible', true);
    setConsoleVisible(true);
  }, []);

  /** Top toolbar "Commit" (⌘K): shows the Commit tool window and focuses its message editor. */
  const focusCommit = useCallback(() => {
    persist('shell.sidebarVisible', true);
    setSidebarVisible(true);
    setSideView('commit');
    const root = activeRootRef.current;
    if (root) setCommitFocus((previous) => ({ root, token: (previous?.token ?? 0) + 1 }));
  }, []);

  // A request may outlive commitReady. Never replay it on another repository
  // or an ordinary rail reopen after hiding the sidebar.
  useEffect(() => {
    if (commitFocus && (!sidebarVisible || sideView !== 'commit' || commitFocus.root !== activeRepo?.root)) {
      setCommitFocus(undefined);
    }
  }, [commitFocus, sidebarVisible, sideView, activeRepo?.root]);

  /** Runs one toolbar action at most once at a time, so double-clicks never stack host calls. */
  const runToolbarAction = useCallback(async (key: keyof ToolbarBusy, task: () => Promise<unknown>) => {
    if (toolbarBusyRef.current[key]) return;
    toolbarBusyRef.current = { ...toolbarBusyRef.current, [key]: true };
    setToolbarBusy(toolbarBusyRef.current);
    try {
      await task();
    } catch {
      // Host failures arrive on the toast channel; a toolbar action never throws into the UI.
    } finally {
      toolbarBusyRef.current = { ...toolbarBusyRef.current, [key]: false };
      setToolbarBusy(toolbarBusyRef.current);
    }
  }, []);

  // The popup's destructive actions use the same reviewed operation/step as the
  // Commit banner, never the global runTop route or a newly selected repository.
  const popupOperation = (repo: BranchesRepo, item: ActionItem) => {
    const { root, operation: expectedOperation, rebaseAbortToken } = repo;
    const current = () => activeRootRef.current === root && !quitHoldRef.current;
    if (!current() || modalsRef.current.length || branchPopup?.root !== root) return;
    if (item.action === 'ideagittool.resolveConflicts') {
      fire(commands.commitResolveConflicts({ root }));
      return;
    }
    if (expectedOperation === 'rebase' && !rebaseAbortToken) return;
    const target = { root, expectedOperation, rebaseAbortToken };
    if (item.action === 'ideagittool.continueOperation') {
      fire(commands.commitOperation({ ...target, action: 'continue' }));
      return;
    }
    if (item.action !== 'ideagittool.abortOperation' && item.action !== 'ideagittool.skipCommit') return;
    const skip = item.action === 'ideagittool.skipCommit';
    let submitted = false;
    const confirmation: ModalEntry = {
      key: 'confirm-popup-operation',
      render: (close) => (
        <div class="shell-confirm" role="alertdialog" aria-label={item.label}>
          <div class="shell-confirm-title">{item.label}</div>
          <div class="shell-confirm-hint commit-abort-warning">
            {skip
              ? t('Drop the current commit from the rebase in {0}? Local changes may be lost.', root)
              : t('{0} in {1}? Local changes may be lost.', item.label, root)}
          </div>
          <div class="shell-confirm-actions">
            <button type="button" class="btn" onClick={close}>
              {t('Cancel')}
            </button>
            <button
              type="button"
              class="btn"
              onClick={() => {
                if (submitted || modalsRef.current.at(-1) !== confirmation) return;
                submitted = true;
                close();
                if (current()) fire(commands.commitOperation({ ...target, action: skip ? 'skip' : 'abort' }));
              }}
            >
              {skip ? t('Skip') : t('Abort')}
            </button>
          </div>
        </div>
      ),
    };
    setModals((existing) => (existing.length ? existing : [confirmation]));
  };

  /** `branches` scope top actions: the ones that open a webview dialog. */
  const runTopAction = useCallback(
    (
      action:
        | 'updateProject'
        | 'push'
        | 'pull'
        | 'merge'
        | 'rebase'
        | 'reset'
        | 'manageRemotes'
        | 'checkoutTagOrRevision',
    ) => {
      const root = activeRootRef.current;
      if (!root) return;
      if (action === 'updateProject' || action === 'push') {
        const key: keyof ToolbarBusy = action === 'updateProject' ? 'update' : 'push';
        void runToolbarAction(key, () => commands.branchesRunTop({ action, root }));
      } else {
        void commands.branchesRunTop({ action, root }).catch(reportError);
      }
    },
    [runToolbarAction],
  );

  const selectRepo = useCallback(
    (root: string) => {
      setActiveRoot(root);
      switchToRepoTab(root);
      fire(commands.appSetActiveRepo({ root }));
    },
    [switchToRepoTab],
  );

  const fetchBranches = useCallback(() => {
    if (!activeRootRef.current) return;
    void runToolbarAction('fetch', () => commands.branchesFetch());
  }, [runToolbarAction]);

  /** Floating branches popup, anchored under the pill (also `Ctrl+V` / `Cmd+Shift+\``). */
  const toggleBranches = useCallback(() => {
    const pill = branchPillRef.current;
    const root = activeRootRef.current;
    if (!pill || !root) return;
    setBranchesAnchor((a) => (a ? null : { root, rect: pill.getBoundingClientRect() }));
  }, []);

  const closeBranches = useCallback(() => setBranchesAnchor(null), []);
  const branchPopup = branchesAnchor?.root === activeRepo?.root ? branchesAnchor : null;
  useEffect(() => {
    if (branchesAnchor && !branchPopup) closeBranches();
  }, [branchesAnchor, branchPopup, closeBranches]);

  // ---------------------------------------------------------------- Command palette

  const togglePalette = useCallback(() => {
    // The two popups never stack: opening the palette closes Quick Open (and vice versa).
    setQuickOpenRoot(null);
    setPalettePrefix((prev) => (prev === null ? '' : null));
  }, []);

  /** ⌘P / the palette's "Quick Open File": lists the files of the active repository. */
  const openQuickOpen = useCallback(() => {
    const root = activeRootRef.current;
    if (!root) return;
    setPalettePrefix(null);
    setQuickOpenRoot(root);
  }, []);

  /** Palette entries run the very handlers of the toolbar / menus / shortcuts (no host duplication). */
  const paletteHandlers = useRef({
    runTopAction,
    focusCommit,
    toggleBranches,
    toggleConsole,
    toggleSidebar,
    openNewLogTab,
    openSettings,
    saveSettings,
    pickAndOpenRepo,
    openRepo,
    closeRepo,
    selectRepo,
    closeTab,
    openQuickOpen,
  });
  paletteHandlers.current = {
    runTopAction,
    focusCommit,
    toggleBranches,
    toggleConsole,
    toggleSidebar,
    openNewLogTab,
    openSettings,
    saveSettings,
    pickAndOpenRepo,
    openRepo,
    closeRepo,
    selectRepo,
    closeTab,
    openQuickOpen,
  };

  /** "Open Worktrees": the Worktrees tool window replaces the Commit sidebar view. */
  const openWorktrees = () => {
    persist('shell.sidebarVisible', true);
    setSidebarVisible(true);
    setSideView('worktrees');
  };

  /** "Close Current Tab": the permanent main log tab is left alone (⌘W then closes its repository). */
  const closeActiveTab = () => {
    const tab = tabsRef.current.find((x) => x.id === activeTabIdRef.current && x.root === activeRootRef.current);
    if (tab?.closable) closeTab(tab.id);
  };

  // The whole palette catalogue; rebuilt when the repository / branch / tab / language state changes.
  const paletteItems = useMemo<PaletteItem[]>(() => {
    const h = paletteHandlers.current;
    const root = activeRepo?.root ?? null;
    const items: PaletteItem[] = [];

    // These palette actions advertise a particular root. Keep the toolbar's busy
    // guard but surface a rejected request, including failure to open a preview.
    const scopedAction = (action: 'fetch' | 'push') => {
      if (!root || activeRootRef.current !== root) return;
      void runToolbarAction(action, () => commands.branchesRunTop({ action, root }).catch(reportErrorRef.current));
    };

    // ---- Git ----
    items.push(
      {
        id: 'git.fetch',
        category: 'Git',
        title: t('Fetch'),
        enTitle: 'Fetch',
        subtitle: root ?? undefined,
        keywords: ['fetch', 'pull', 'download', 'origin'],
        run: () => scopedAction('fetch'),
      },
      {
        id: 'git.updateProject',
        category: 'Git',
        title: t('Update Project'),
        enTitle: 'Update Project',
        subtitle: root ?? undefined,
        keywords: ['pull', 'update', 'merge', 'rebase', 'up'],
        shortcut: 'Cmd+T',
        run: () => h.runTopAction('updateProject'),
      },
      {
        id: 'git.commit',
        category: 'Git',
        title: t('Commit…'),
        enTitle: 'Commit…',
        subtitle: root ?? undefined,
        keywords: ['commit', 'changelist', 'message'],
        shortcut: 'Cmd+K',
        run: h.focusCommit,
      },
      {
        id: 'git.push',
        category: 'Git',
        title: t('Push…'),
        enTitle: 'Push…',
        subtitle: root ?? undefined,
        keywords: ['push', 'upload', 'remote'],
        shortcut: 'Cmd+Shift+K',
        run: () => scopedAction('push'),
      },
      {
        id: 'git.pull',
        category: 'Git',
        title: t('Pull…'),
        enTitle: 'Pull…',
        subtitle: root ?? undefined,
        keywords: ['pull', 'download', 'fetch', 'remote', 'incoming'],
        run: () => h.runTopAction('pull'),
      },
      {
        id: 'git.merge',
        category: 'Git',
        title: t('Merge…'),
        enTitle: 'Merge…',
        subtitle: root ?? undefined,
        keywords: ['merge', 'branch', 'combine'],
        run: () => h.runTopAction('merge'),
      },
      {
        id: 'git.rebase',
        category: 'Git',
        title: t('Rebase…'),
        enTitle: 'Rebase…',
        subtitle: root ?? undefined,
        keywords: ['rebase', 'onto', 'upstream'],
        run: () => h.runTopAction('rebase'),
      },
      {
        id: 'git.checkoutRevision',
        category: 'Git',
        title: t('Checkout Tag or Revision…'),
        enTitle: 'Checkout Tag or Revision…',
        subtitle: root ?? undefined,
        keywords: ['checkout', 'tag', 'revision', 'hash', 'detached'],
        run: () => h.runTopAction('checkoutTagOrRevision'),
      },
      {
        id: 'git.resetHead',
        category: 'Git',
        title: t('Reset HEAD…'),
        enTitle: 'Reset HEAD…',
        subtitle: root ?? undefined,
        keywords: ['reset', 'head', 'soft', 'mixed', 'hard'],
        run: () => h.runTopAction('reset'),
      },
      {
        id: 'git.manageRemotes',
        category: 'Git',
        title: t('Manage Remotes…'),
        enTitle: 'Manage Remotes…',
        subtitle: root ?? undefined,
        keywords: ['remote', 'remotes', 'origin', 'url', 'add'],
        run: () => h.runTopAction('manageRemotes'),
      },
      {
        id: 'git.interactiveRebase',
        category: 'Git',
        title: t('Interactive Rebase…'),
        enTitle: 'Interactive Rebase…',
        subtitle: root ?? undefined,
        keywords: ['rebase', 'squash', 'edit', 'todo', 'rewrite'],
        run: async () => {
          if (root) await commands.opsRebase({ root, interactive: true });
        },
      },
      {
        id: 'git.resolveConflicts',
        category: 'Git',
        title: t('Resolve Conflicts…'),
        enTitle: 'Resolve Conflicts…',
        subtitle: root ?? undefined,
        keywords: ['conflict', 'merge', 'resolve', 'ours', 'theirs'],
        run: async () => {
          await commands.commitResolveConflicts(root ? { root } : {});
        },
      },
      {
        id: 'git.branches',
        category: 'Git',
        title: t('Branches…'),
        enTitle: 'Branches…',
        subtitle: root ?? undefined,
        keywords: ['branch', 'checkout', 'switch', 'popup'],
        shortcut: 'Ctrl+V',
        run: h.toggleBranches,
      },
    );

    // ---- Repositories ----
    items.push({
      id: 'repo.open',
      category: 'Repo',
      title: t('Open Repository…'),
      enTitle: 'Open Repository…',
      keywords: ['open', 'add', 'folder', 'clone'],
      shortcut: 'Cmd+O',
      run: () => void h.pickAndOpenRepo(),
    });
    if (root) {
      items.push({
        id: 'repo.closeCurrent',
        category: 'Repo',
        title: t('Close Current Repository'),
        enTitle: 'Close Current Repository',
        subtitle: root,
        keywords: ['close', 'remove', 'eject'],
        run: () => h.closeRepo(root),
      });
    }
    for (const repo of repos) {
      items.push({
        id: `repo:open:${repo.root}`,
        category: 'Repo',
        title: repo.name,
        subtitle: repo.root,
        badge: repo.root === root ? t('Current') : t('Open'),
        keywords: ['repo', 'repository', 'switch', repo.name],
        run: () => h.selectRepo(repo.root),
      });
    }
    const openRoots = new Set(repos.map((r) => r.root));
    for (const recent of recentRepos) {
      if (openRoots.has(recent.root)) continue;
      items.push({
        id: `repo:recent:${recent.root}`,
        category: 'Repo',
        title: recent.name,
        subtitle: recent.root,
        keywords: ['recent', 'repo', 'repository', recent.name],
        run: () => void h.openRepo(recent.root),
      });
    }

    // ---- Branches / tags of the open repositories (branches.ready model) ----
    for (const repoState of paletteBranches?.repos ?? []) {
      for (const ref of repoState.refs) {
        items.push(branchItem(repoState, ref));
      }
    }

    // ---- View ----
    items.push(
      {
        id: 'view.sidebar',
        category: 'View',
        title: t('Toggle Commit Sidebar'),
        enTitle: 'Toggle Commit Sidebar',
        keywords: ['panel', 'sidebar', 'hide', 'show', 'toolwindow'],
        run: h.toggleSidebar,
      },
      {
        id: 'view.worktrees',
        category: 'View',
        title: t('Open Worktrees'),
        enTitle: 'Open Worktrees',
        keywords: ['wt', 'worktree', 'sidebar', 'folders'],
        run: openWorktrees,
      },
      {
        id: 'view.console',
        category: 'View',
        title: t('Toggle Git Console'),
        enTitle: 'Toggle Git Console',
        keywords: ['console', 'terminal', 'output', 'log'],
        shortcut: 'Cmd+Shift+C',
        run: h.toggleConsole,
      },
      {
        id: 'view.newLogTab',
        category: 'View',
        title: t('Open New Git Log Tab'),
        enTitle: 'Open New Git Log Tab',
        keywords: ['log', 'tab', 'new', 'graph'],
        shortcut: 'Alt+G',
        run: h.openNewLogTab,
      },
      {
        id: 'view.quickOpen',
        category: 'View',
        title: t('Quick Open File'),
        enTitle: 'Quick Open File',
        subtitle: root ?? undefined,
        keywords: ['file', 'open', 'find', 'go to', 'quick', 'source'],
        shortcut: 'Cmd+P',
        run: h.openQuickOpen,
      },
      {
        id: 'view.closeTab',
        category: 'View',
        title: t('Close Current Tab'),
        enTitle: 'Close Current Tab',
        keywords: ['tab', 'close'],
        shortcut: 'Cmd+W',
        run: closeActiveTab,
      },
    );

    // ---- Settings ----
    items.push(
      {
        id: 'settings.open',
        category: 'Settings',
        title: t('Open Settings…'),
        enTitle: 'Open Settings…',
        keywords: ['preferences', 'settings', 'options'],
        shortcut: 'Cmd+,',
        run: h.openSettings,
      },
      {
        id: 'settings.theme.auto',
        category: 'Settings',
        title: t('Theme: Auto'),
        enTitle: 'Theme: Auto',
        keywords: ['theme', 'appearance', 'system'],
        run: () => void h.saveSettings({ themeMode: 'auto' }),
      },
      {
        id: 'settings.theme.light',
        category: 'Settings',
        title: t('Theme: Light'),
        enTitle: 'Theme: Light',
        keywords: ['theme', 'appearance', 'day'],
        run: () => void h.saveSettings({ themeMode: 'light' }),
      },
      {
        id: 'settings.theme.dark',
        category: 'Settings',
        title: t('Theme: Dark'),
        enTitle: 'Theme: Dark',
        keywords: ['theme', 'appearance', 'night'],
        run: () => void h.saveSettings({ themeMode: 'dark' }),
      },
      {
        id: 'settings.language.system',
        category: 'Settings',
        title: t('Language: System'),
        enTitle: 'Language: System',
        keywords: ['language', 'locale', 'english', 'chinese', '中文'],
        run: () => setLocaleState('system'),
      },
      {
        id: 'settings.language.en',
        category: 'Settings',
        title: t('Language: English'),
        enTitle: 'Language: English',
        keywords: ['language', 'locale', 'english'],
        run: () => setLocaleState('en'),
      },
      {
        id: 'settings.language.zh',
        category: 'Settings',
        title: t('Language: Chinese'),
        enTitle: 'Language: Chinese',
        keywords: ['language', 'locale', 'chinese', '中文'],
        run: () => setLocaleState('zh-cn'),
      },
    );

    return items;
    // `t()` inside the memo re-runs after the new locale bundle finishes loading (`appliedLang`).
  }, [activeRepo?.root, repos, recentRepos, paletteBranches, locale, appliedLang]);

  // ---------------------------------------------------------------- Global shortcuts

  // Stable ref: the listener is registered once, while it always sees the latest handlers.
  const shortcuts = useRef({
    toggleBranches,
    openNewLogTab,
    pickAndOpenRepo,
    openSettings,
    toggleConsole,
    runTopAction,
    focusCommit,
    showLog,
    togglePalette,
    openQuickOpen,
  });
  shortcuts.current = {
    toggleBranches,
    openNewLogTab,
    pickAndOpenRepo,
    openSettings,
    toggleConsole,
    runTopAction,
    focusCommit,
    showLog,
    togglePalette,
    openQuickOpen,
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // A modal dialog owns the keyboard (its frame handles Esc / Enter, the host traps Tab).
      if (quitHoldRef.current || modalsRef.current.length > 0) return;
      // A visible Log can already have claimed Option+G at the document layer.
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat || (e.ctrlKey && e.metaKey)) return;
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();
      // The native Branches accelerator is forwarded directly to window, not the focused field.
      const editable = isEditable(e.target instanceof Element ? e.target : document.activeElement);
      const actions = shortcuts.current;
      // ⌘P / ⇧⌘P on macOS (Ctrl+P / Ctrl+Shift+P elsewhere): ⌘P opens Quick Open, ⇧⌘P the command
      // palette — before any focus check, so it also opens from editors without colliding with the
      // macOS Ctrl+P cursor-up.
      const paletteChord = (isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey) && !e.altKey && key === 'p';
      if (paletteChord) {
        e.preventDefault();
        if (e.shiftKey) actions.togglePalette();
        else actions.openQuickOpen();
        return;
      }
      // Both palettes are modal except for their own mode-switch chords.
      if (document.querySelector('.palette-backdrop')) return;
      // IntelliJ macOS: ⌃V is the branches popup (⌘V stays paste; text fields keep their keys).
      const branchesChord =
        (e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey && key === 'v' && !editable) ||
        (mod && e.shiftKey && !e.altKey && e.code === 'Backquote');
      if (branchesChord) {
        e.preventDefault();
        actions.toggleBranches();
      } else if (
        e.altKey &&
        !mod &&
        !e.shiftKey &&
        shortcutKey(e) === 'g' &&
        !(e.target as Element | null)?.closest?.('.log-tab')
      ) {
        // Alt+G opens a new filtered log tab; inside a log tab <LogTabView/> handles it itself.
        e.preventDefault();
        actions.openNewLogTab();
      } else if (mod && !e.shiftKey && !e.altKey && key === 'o') {
        e.preventDefault();
        void actions.pickAndOpenRepo();
      } else if (mod && !e.shiftKey && !e.altKey && key === ',') {
        e.preventDefault();
        actions.openSettings();
      } else if (mod && e.shiftKey && !e.altKey && key === 'c') {
        e.preventDefault();
        actions.toggleConsole();
      } else if (mod && !e.shiftKey && !e.altKey && key === 't') {
        e.preventDefault();
        actions.runTopAction('updateProject');
      } else if (mod && !e.shiftKey && !e.altKey && key === 'k') {
        e.preventDefault();
        if (activeRootRef.current) actions.focusCommit();
      } else if (mod && e.shiftKey && !e.altKey && key === 'k') {
        e.preventDefault();
        actions.runTopAction('push');
      } else if (mod && !e.shiftKey && !e.altKey && key === '9') {
        e.preventDefault();
        actions.showLog();
      }
      // Esc: modal host, popups and menus keep their own paths (capture phase, topmost first).
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  // ---------------------------------------------------------------- Splitters

  const startSidebarDrag = (e: MouseEvent) => {
    e.preventDefault();
    dragCleanupRef.current?.();
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';
    let finished = false;
    const move = (ev: MouseEvent) => {
      const maxW = Math.max(200, Math.min(480, Math.floor(window.innerWidth * 0.4)));
      const w = Math.max(180, Math.min(maxW, ev.clientX));
      sidebarWidthRef.current = w;
      setSidebarWidth(w);
    };
    const finish = () => {
      if (finished) return;
      finished = true;
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', finish);
      window.removeEventListener('blur', finish);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      if (dragCleanupRef.current === finish) dragCleanupRef.current = null;
      persist('shell.sidebarWidth', sidebarWidthRef.current);
    };
    dragCleanupRef.current = finish;
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', finish);
    window.addEventListener('blur', finish);
  };

  const startConsoleDrag = (e: MouseEvent) => {
    e.preventDefault();
    dragCleanupRef.current?.();
    const startY = e.clientY;
    const startHeight = consoleHeightRef.current;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;
    // Dragging the splitter must not select text or flicker the cursor over the webview.
    document.body.style.cursor = 'row-resize';
    document.body.style.userSelect = 'none';
    let finished = false;
    const move = (ev: MouseEvent) => {
      // Height follows the pointer delta (never the absolute window position of the splitter).
      const max = Math.max(120, startHeight + startY - 38);
      const h = Math.max(120, Math.min(max, startHeight + (startY - ev.clientY)));
      consoleHeightRef.current = h;
      setConsoleHeight(h);
    };
    const finish = () => {
      if (finished) return;
      finished = true;
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', finish);
      window.removeEventListener('blur', finish);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      if (dragCleanupRef.current === finish) dragCleanupRef.current = null;
      persist('shell.consoleHeight', consoleHeightRef.current);
    };
    dragCleanupRef.current = finish;
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', finish);
    window.addEventListener('blur', finish);
  };

  // ---------------------------------------------------------------- Render

  const activeTab = visibleTabs.find((x) => x.id === activeTabId) ?? null;
  /** The file the active tab shows (diff / blame), for the History / Blame entries of the `+` menu. */
  const activeFile =
    activeTab?.kind === 'diff'
      ? activeTab.change.path
      : activeTab?.kind === 'blame' || activeTab?.kind === 'file'
        ? activeTab.path
        : undefined;
  /** Compare target of the `+` menu: the active branch against its upstream (or another ref). */
  const compareTarget = ((): LogCompare | undefined => {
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
  })();
  const activeLogReady =
    activeTab !== null && isLogTab(activeTab) && activeTab.status === 'ready' && activeTab.init !== undefined;

  const plusMenu = (): MenuEntry[] => {
    const root = activeRepo?.root;
    return [
      { label: t('Open New Git Log Tab'), icon: TAB_ICON.log, disabled: !root, action: openNewLogTab },
      {
        label: t('Show in File History'),
        icon: TAB_ICON.history,
        disabled: !root || !activeFile,
        action: () => {
          if (root && activeFile)
            void openLogTab({ kind: 'history', root, filters: { ...EMPTY_FILTERS, paths: [activeFile] } });
        },
      },
      {
        label: t('Compare Branches'),
        icon: TAB_ICON.compare,
        disabled: !compareTarget,
        action: () => {
          if (activeTab && isLogTab(activeTab) && compareTarget)
            void openLogTab({ kind: 'compare', root: activeTab.root, compare: compareTarget });
        },
      },
      {
        label: t('Annotate with Git Blame'),
        icon: TAB_ICON.blame,
        disabled: !root || !activeFile,
        action: () => {
          if (root && activeFile) void openBlameTab(root, activeFile, 'HEAD');
        },
      },
    ];
  };

  const refreshActiveTab = () => {
    // Share the mounted store's loading, stale response and error handling with the Log toolbar.
    if (activeTab && isLogTab(activeTab) && activeTab.init) logRefreshRef.current.get(activeTab.init.tabId)?.();
  };

  return (
    <div class="shell-root">
      <TopToolbar
        repos={repos}
        activeRoot={activeRepo?.root ?? null}
        consoleVisible={consoleVisible}
        branchesOpen={branchPopup !== null}
        branchPillRef={branchPillRef}
        busy={toolbarBusy}
        onPickRepo={() => void pickAndOpenRepo()}
        onSelectRepo={selectRepo}
        onCloseRepo={closeRepo}
        onToggleBranches={toggleBranches}
        onFetch={fetchBranches}
        onUpdateProject={() => runTopAction('updateProject')}
        onCommit={focusCommit}
        onPush={() => runTopAction('push')}
        onToggleConsole={toggleConsole}
        onOpenSettings={openSettings}
      />
      {!inTauriShell && (
        <div class="preview-banner">
          {t(
            'Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.',
          )}
        </div>
      )}
      {activeRepo && <RepoHealthBanner repo={activeRepo} onRefresh={(root) => fire(commands.appRefreshRepo(root))} />}
      <div class="shell-body">
        {repos.length === 0 ? (
          <WelcomeView
            recent={recentRepos}
            onPick={() => void pickAndOpenRepo()}
            onOpen={(root) => void openRepo(root)}
            onClone={openCloneDialog}
            onCreate={() => void createRepository()}
          />
        ) : (
          <>
            {sidebarVisible ? (
              <>
                <div class="shell-sidebar" style={{ width: `${sidebarWidth}px` }}>
                  <div class="side-head">
                    <button
                      class={`side-switch ${sideView === 'commit' ? 'selected' : ''}`}
                      aria-label={t('Commit')}
                      aria-pressed={sideView === 'commit'}
                      data-tip={t('Commit')}
                      onClick={() => setSideView('commit')}
                    >
                      <Icon name="vcs/commit" size={14} />
                    </button>
                    <button
                      class={`side-switch ${sideView === 'worktrees' ? 'selected' : ''}`}
                      aria-label={t('Worktrees')}
                      aria-pressed={sideView === 'worktrees'}
                      data-tip={t('Worktrees')}
                      onClick={() => setSideView('worktrees')}
                    >
                      <Icon name="nodes/folder" size={14} />
                    </button>
                    <span class="spacer" />
                    <button class="side-switch" aria-label={t('Hide')} data-tip={t('Hide')} onClick={toggleSidebar}>
                      <Icon name="general/chevronLeft" size={14} />
                    </button>
                  </div>
                  <div class="side-body">
                    <div class="side-view" style={{ display: sideView === 'commit' ? 'flex' : 'none' }}>
                      <CommitSidebar
                        activeRoot={activeRepo?.root}
                        focusMessageToken={
                          commitFocus && commitFocus.root === activeRepo?.root && sideView === 'commit'
                            ? commitFocus.token
                            : undefined
                        }
                        onPreviewDiff={previewDiff}
                        onSelectCommit={selectCommit}
                        onOpenBlame={(root, path) => void openBlameTab(root, path, 'HEAD')}
                        onShowFileHistory={(root, path) =>
                          void openLogTab({ kind: 'history', root, filters: { ...EMPTY_FILTERS, paths: [path] } })
                        }
                        onShowConsole={showConsole}
                        onShowLog={showLog}
                        onOpenFile={openFileTab}
                      />
                    </div>
                    <div class="side-view" style={{ display: sideView === 'worktrees' ? 'flex' : 'none' }}>
                      <WorktreesView root={activeRepo?.root} onOpenWorktree={(path) => void openRepo(path, true)} />
                    </div>
                  </div>
                </div>
                <div class="shell-side-resizer" onMouseDown={startSidebarDrag} />
              </>
            ) : (
              <div class="side-stripe">
                <button
                  class="side-stripe-button"
                  aria-label={t('Commit')}
                  data-tip={t('Commit')}
                  onClick={() => {
                    persist('shell.sidebarVisible', true);
                    setSidebarVisible(true);
                    setSideView('commit');
                  }}
                >
                  <Icon name="vcs/commit" size={14} />
                </button>
                <button
                  class="side-stripe-button"
                  aria-label={t('Worktrees')}
                  data-tip={t('Worktrees')}
                  onClick={() => {
                    persist('shell.sidebarVisible', true);
                    setSidebarVisible(true);
                    setSideView('worktrees');
                  }}
                >
                  <Icon name="nodes/folder" size={14} />
                </button>
              </div>
            )}
            <div class="shell-main">
              <div class="tab-strip">
                <div class="tabs" role="tablist" aria-label={t('Open tabs')}>
                  {visibleTabs.map((tab) => {
                    const dropClass =
                      dropTarget?.id === tab.id ? (dropTarget.after ? 'tab-drop-after' : 'tab-drop-before') : '';
                    return (
                      <div
                        key={tab.id}
                        role="tab"
                        tabIndex={0}
                        draggable
                        aria-selected={tab.id === activeTabId}
                        class={`tab ${tab.id === activeTabId ? 'active' : ''} ${draggingTabId === tab.id ? 'tab-dragging' : ''} ${dropClass}`}
                        data-tip={repos.length > 1 && activeRepo ? `${activeRepo.name}: ${tab.title}` : tab.title}
                        onMouseDown={() => {
                          dragFromCloseRef.current = false;
                          activateTabForRoot(tab.root, tab.id);
                        }}
                        onDragStart={(e) => {
                          if (dragFromCloseRef.current) {
                            e.preventDefault();
                            dragFromCloseRef.current = false;
                            return;
                          }
                          dragTabRef.current = { root: tab.root, id: tab.id };
                          setDraggingTabId(tab.id);
                          setDropTarget(null);
                          if (e.dataTransfer) {
                            e.dataTransfer.effectAllowed = 'move';
                            e.dataTransfer.setData('text/plain', tab.id);
                          }
                        }}
                        onDragOver={(e) => {
                          const dragging = dragTabRef.current;
                          if (!dragging || dragging.root !== tab.root || dragging.id === tab.id) return;
                          e.preventDefault();
                          if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                          const rect = e.currentTarget.getBoundingClientRect();
                          const after = e.clientX >= rect.left + rect.width / 2;
                          setDropTarget((prev) =>
                            prev?.id === tab.id && prev.after === after ? prev : { id: tab.id, after },
                          );
                        }}
                        onDragLeave={(e) => {
                          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                            setDropTarget((prev) => (prev?.id === tab.id ? null : prev));
                          }
                        }}
                        onDrop={(e) => {
                          const dragging = dragTabRef.current;
                          if (!dragging || dragging.root !== tab.root || dragging.id === tab.id) return;
                          e.preventDefault();
                          const rect = e.currentTarget.getBoundingClientRect();
                          const after = e.clientX >= rect.left + rect.width / 2;
                          reorderTab(tab.root, dragging.id, tab.id, after);
                          clearTabDrag();
                        }}
                        onDragEnd={clearTabDrag}
                        onKeyDown={(e) => {
                          if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                            e.preventDefault();
                            activateTabForRoot(tab.root, tab.id);
                          }
                        }}
                      >
                        <Icon name={TAB_ICON[tab.kind]} size={14} />
                        <span class="tab-title">{tab.title}</span>
                        {(tab.kind === 'file' || tab.kind === 'diff') && tab.dirty && (
                          <span
                            class="tab-dirty-dot"
                            aria-label={t('Unsaved changes')}
                            data-tip={t('Unsaved changes')}
                          />
                        )}
                        {tab.closable && (
                          <button
                            type="button"
                            class="tab-close"
                            draggable={false}
                            aria-label={t('Close {0}', tab.title)}
                            data-tip={t('Close {0}', tab.title)}
                            onMouseDown={(e) => {
                              dragFromCloseRef.current = true;
                              e.stopPropagation();
                            }}
                            onDragStart={(e) => {
                              e.preventDefault();
                              e.stopPropagation();
                            }}
                            onClick={(e) => {
                              dragFromCloseRef.current = false;
                              e.stopPropagation();
                              closeTab(tab.id);
                            }}
                          >
                            <Icon name="general/closeSmall" size={12} />
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
                <ActionButton icon="general/add" tip={t('Open New Git Log Tab')} menu={plusMenu} />
                <span class="tab-strip-spacer" />
                {activeLogReady && (
                  <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={refreshActiveTab} />
                )}
              </div>
              <div class="tab-views">
                {tabs.map((tab) => {
                  const isActive = tab.id === activeTabId && tab.root === activeRepo?.root;
                  return (
                    <div key={tab.id} class={`tab-view ${isActive ? 'active' : ''}`}>
                      {tab.kind === 'file' ? (
                        <FileViewer
                          root={tab.root}
                          path={tab.path}
                          line={tab.line}
                          lineToken={tab.lineToken}
                          active={isActive}
                          onDirtyChange={(dirty) => setFileTabDirty(tab.id, dirty)}
                          onRegisterSave={(save) => {
                            if (save) fileSaveRef.current.set(tab.id, save);
                            else fileSaveRef.current.delete(tab.id);
                          }}
                          onError={reportError}
                          onSaved={(path) =>
                            pushToast({
                              id: nextToastId(),
                              level: 'success',
                              title: t('Saved'),
                              message: path,
                              durationMs: 2000,
                            })
                          }
                        />
                      ) : tab.kind === 'diff' ? (
                        <DiffTabView
                          tab={tab}
                          onOpenFile={openFileTab}
                          onSelectFile={(next) => switchDiffTabFile(tab.id, next)}
                          onDirtyChange={(dirty) => setFileTabDirty(tab.id, dirty)}
                          onRegisterSave={(save) => {
                            if (save) fileSaveRef.current.set(tab.id, save);
                            else fileSaveRef.current.delete(tab.id);
                          }}
                          onError={reportError}
                        />
                      ) : tab.kind === 'blame' ? (
                        tab.lines ? (
                          <BlameView
                            path={tab.path}
                            lines={tab.lines}
                            content={tab.content ?? undefined}
                            repoRoot={tab.root}
                            onSelectCommit={(hash) => selectCommit(tab.root, hash, tab.id)}
                            onOpenFile={openFileTab}
                          />
                        ) : (
                          <TabNotice
                            icon={TAB_ICON.blame}
                            title={tab.title}
                            message={tab.status === 'loading' ? t('Loading…') : tab.error}
                            onRetry={
                              tab.error ? () => void openBlameTab(tab.root, tab.path, tab.revision, tab.id) : undefined
                            }
                          />
                        )
                      ) : tab.init && tab.status === 'ready' ? (
                        <LogTabView
                          key={tab.init.tabId}
                          tabId={tab.init.tabId}
                          active={isActive}
                          initial={tab.init}
                          registerRefresh={registerLogRefresh}
                          onShowInLog={(hash) => selectCommit(tab.root, hash, tab.id)}
                          onFileHistory={(root, path, hash) =>
                            void openLogTab({
                              kind: 'history',
                              root,
                              filters: { ...EMPTY_FILTERS, paths: [path], branches: [hash] },
                            })
                          }
                          onNewTab={(filters) => void openLogTab({ kind: 'log', root: tab.root, filters })}
                          onOpenBlame={(root, path, revision) => void openBlameTab(root, path, revision)}
                          onOpenFile={openFileTab}
                          onOpenDiff={(change, left, right, files) =>
                            openDiffTab(
                              { ...change, root: change.root ?? tab.root },
                              left,
                              right,
                              files?.map((c) => ({ ...c, root: c.root ?? tab.root })),
                            )
                          }
                          onError={reportError}
                        />
                      ) : (
                        <TabNotice
                          icon={TAB_ICON[tab.kind]}
                          title={tab.title}
                          message={tab.status === 'loading' ? t('Loading…') : tab.error}
                          onRetry={
                            tab.error
                              ? () =>
                                  void openLogTab({
                                    id: tab.id,
                                    kind: tab.kind,
                                    root: tab.root,
                                    title: tab.title,
                                    closable: tab.closable,
                                    // A retried history / compare tab must keep its filters and refs.
                                    filters: tab.filters,
                                    compare: tab.compare,
                                    select: tab.select,
                                  })
                              : undefined
                          }
                        />
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          </>
        )}
      </div>
      {consoleVisible && (
        <>
          <div class="shell-console-resizer" onMouseDown={startConsoleDrag} />
          <div class="shell-console" style={{ height: `${consoleHeight}px` }}>
            <GitConsole lines={consoleLines} onClear={clearConsole} onCollapse={toggleConsole} />
          </div>
        </>
      )}
      {branchPopup && (
        <BranchesPopup
          root={branchPopup.root}
          onOperation={popupOperation}
          anchor={branchPopup.rect}
          onClose={closeBranches}
          onError={reportError}
          onRunTop={(action) => {
            if (activeRootRef.current !== branchPopup.root || quitHoldRef.current || modalsRef.current.length) return;
            // Commit is a local focus request, not an asynchronous global shortcut on a potentially different root.
            if (action === 'ideagittool.commit' || action === 'commit') focusCommit();
            else fire(commands.branchesRunTop({ action, root: branchPopup.root }));
          }}
        />
      )}
      {palettePrefix !== null && (
        <CommandPalette
          items={paletteItems}
          initialPrefix={palettePrefix}
          mruIds={paletteMru}
          loadingBranches={paletteBranchesLoading}
          onClose={() => setPalettePrefix(null)}
          onExecuted={(id) => setPaletteMru(recordPaletteMru(id))}
          onError={reportError}
        />
      )}
      {quickOpenRoot && (
        <QuickOpenModal
          root={quickOpenRoot}
          onOpenFile={(root, path) => openFileTab(root, path)}
          onClose={() => setQuickOpenRoot(null)}
        />
      )}
      <ModalHost modals={modals} close={closeModal} closeTop={closeTopModal} />
      <ToastHost
        toasts={toasts}
        progress={progress}
        onDismiss={dismissToast}
        onPause={pauseToast}
        onResume={resumeToast}
      />
    </div>
  );
}

/** Empty / failed tab body: what the tab waits for, plus its host message and a retry action. */
function TabNotice({
  icon,
  title,
  message,
  onRetry,
}: {
  icon: string;
  title: string;
  message?: string;
  onRetry?: () => void;
}) {
  return (
    <div class="tab-notice">
      <Icon name={icon} size={20} />
      <div class="tab-notice-title">{title}</div>
      {message && <div class="tab-notice-message">{message}</div>}
      {onRetry && <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={onRetry} />}
    </div>
  );
}

/** Diff tab: working-tree (`after === ''`) or historical commit diff in the shell's <DiffViewer/>. */
function DiffTabView({
  tab,
  onOpenFile,
  onSelectFile,
  onDirtyChange,
  onRegisterSave,
  onError,
}: {
  tab: DiffShellTab;
  onOpenFile?: (root: string, path: string, line?: number) => void;
  onSelectFile?: (change: Change) => void;
  onDirtyChange?: (dirty: boolean) => void;
  onRegisterSave?: (save: (() => Promise<boolean>) | null) => void;
  onError?: (err: unknown) => void;
}) {
  const { change, before, after, files } = tab;
  const sourcePath = historicalRenameOldPath(change.path, change.oldPath ?? undefined, before, after);
  const fetchDiff = useCallback(
    (context: number) =>
      commands.diffGetDiff({
        repoRoot: change.root,
        path: change.path,
        before,
        after,
        context,
        ...(sourcePath ? { oldPath: sourcePath } : {}),
      }),
    [change.root, change.path, sourcePath, before, after],
  );
  const editable = after === '';
  const rev = editable ? undefined : change.status === 'D' ? before : after;
  const fileIndex = files?.findIndex((c) => c.path === change.path && c.root === change.root) ?? -1;
  const hasFileNav = !!files && files.length > 0 && !!onSelectFile;
  return (
    <DiffViewer
      onDirtyChange={onDirtyChange}
      onRegisterSave={onRegisterSave}
      onError={onError}
      path={change.path}
      oldPath={change.oldPath ?? undefined}
      fetchDiff={fetchDiff}
      repoRoot={sourcePath ? undefined : change.root}
      onOpenFile={sourcePath ? undefined : onOpenFile}
      rev={rev}
      editable={editable}
      canPrevFile={hasFileNav && fileIndex > 0}
      canNextFile={hasFileNav && fileIndex >= 0 && fileIndex < files.length - 1}
      onPrevFile={hasFileNav ? () => files[fileIndex - 1] && onSelectFile(files[fileIndex - 1]) : undefined}
      onNextFile={hasFileNav ? () => files[fileIndex + 1] && onSelectFile(files[fileIndex + 1]) : undefined}
    />
  );
}

/** "Unsaved changes in <file>" of a dirty `file` tab: Discard & Close, or keep editing. */
function UnsavedChangesDialog({
  title,
  path,
  discardLabel,
  onDiscard,
  onCancel,
  onSave,
}: {
  title: string;
  path: string;
  discardLabel?: string;
  onDiscard: () => void;
  onCancel: () => void;
  onSave: () => Promise<boolean>;
}) {
  const [saving, setSaving] = useState(false);
  return (
    <div class="shell-confirm">
      <div class="shell-confirm-title">{t('Unsaved changes in {0}', title)}</div>
      <div class="shell-confirm-message" data-tip={path}>
        {path}
      </div>
      <div class="shell-confirm-hint">{t('The editor has changes that are not saved to disk yet.')}</div>
      <div class="shell-confirm-actions">
        <button type="button" class="btn" disabled={saving} onClick={onCancel}>
          {t('Cancel')}
        </button>
        <button
          type="button"
          class="btn"
          disabled={saving}
          onClick={() => {
            setSaving(true);
            void onSave().finally(() => setSaving(false));
          }}
        >
          {t('Save')}
        </button>
        <button type="button" class="btn primary" disabled={saving} onClick={onDiscard}>
          {discardLabel ?? t('Discard & Close')}
        </button>
      </div>
    </div>
  );
}
