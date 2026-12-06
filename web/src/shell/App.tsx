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

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { CommitSidebar } from '../commit';
import { DialogView } from '../dialog';
import { BlameView } from '../diff/BlameView';
import { DiffViewer } from '../diff/DiffViewer';
import { ActionButton, basename } from '../lib/components';
import { Icon } from '../lib/icons';
import { shortcutKey } from '../lib/keys';
import { t } from '../lib/l10n';
import type { MenuEntry } from '../lib/menu';
import { BrowserPreviewError, CancelledError, call, inTauriShell, on, persist, persisted, send } from '../lib/rpc';
import { applyTheme } from '../lib/theme';
import { LogTabView } from '../log/LogTabView';
import type {
  AppSettings,
  AppState,
  BlameLine,
  Change,
  ConsoleLineEvent,
  FileDiffResult,
  LogCompare,
  LogFilters,
  LogInit,
  LogOptions,
  ProgressEvent,
  RecentRepo,
  RepoSummary,
  Toast,
} from '../types/generated';
import { BranchesPopup } from './BranchesPopup';
import { GitConsole } from './GitConsole';
import { ModalEntry, ModalHost } from './ModalHost';
import { SettingsModal } from './SettingsModal';
import { ShellToast, ShellToastLevel, ToastHost } from './ToastHost';
import { TopToolbar } from './TopToolbar';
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
}

type ShellTab = LogShellTab | BlameShellTab | DiffShellTab;

const isLogTab = (tab: ShellTab): tab is LogShellTab => tab.kind === 'log' || tab.kind === 'history' || tab.kind === 'compare';

const TAB_ICON: Record<ShellTab['kind'], string> = {
  log: 'graph/graphLayout',
  history: 'general/history',
  compare: 'vcs/diff',
  blame: 'nodes/annotation',
  diff: 'vcs/diff',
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

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

const isEditable = (target: EventTarget | null) => {
  const el = target as HTMLElement | null;
  if (!el) return false;
  return el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable === true;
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

export function App() {
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [activeRoot, setActiveRoot] = useState<string | null>(null);
  const [recentRepos, setRecentRepos] = useState<RecentRepo[]>([]);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [consoleLines, setConsoleLines] = useState<ConsoleLineEvent[]>([]);
  const [toasts, setToasts] = useState<ShellToast[]>([]);
  const [progress, setProgress] = useState<ProgressEvent[]>([]);
  const [consoleVisible, setConsoleVisible] = useState<boolean>(() => persisted('shell.consoleVisible', true));
  const [consoleHeight, setConsoleHeight] = useState<number>(() => persisted('shell.consoleHeight', 220));
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => persisted('shell.sidebarWidth', 260));
  const [sidebarVisible, setSidebarVisible] = useState<boolean>(() => persisted('shell.sidebarVisible', true));
  const [sideView, setSideView] = useState<'commit' | 'worktrees'>('commit');
  const [focusMessageToken, setFocusMessageToken] = useState(0);
  const [modals, setModals] = useState<ModalEntry[]>([]);
  const [branchesAnchor, setBranchesAnchor] = useState<DOMRect | null>(null);
  const [tabs, setTabs] = useState<ShellTab[]>([]);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);

  // Latest values for the handlers (state updates are async; shortcuts / events need the current one).
  const consoleHeightRef = useRef(consoleHeight);
  const sidebarWidthRef = useRef(sidebarWidth);
  const settingsRef = useRef(settings);
  const activeRootRef = useRef(activeRoot);
  const tabsRef = useRef<ShellTab[]>(tabs);
  const activeTabIdRef = useRef(activeTabId);
  const branchPillRef = useRef<HTMLButtonElement>(null);
  activeRootRef.current = activeRoot;
  tabsRef.current = tabs;
  activeTabIdRef.current = activeTabId;

  useEffect(() => {
    settingsRef.current = settings;
  }, [settings]);

  const activeRepo = repos.find(r => r.root === activeRoot) ?? repos[0] ?? null;

  // ---------------------------------------------------------------- Toasts

  const toastTimers = useRef(new Map<string, number>());

  const dismissToast = (id: string) => {
    const timer = toastTimers.current.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      toastTimers.current.delete(id);
    }
    setToasts(ts => ts.filter(x => x.id !== id));
  };

  const pushToast = (toast: ShellToast) => {
    setToasts(ts => [...ts.slice(-7), toast]);
    const timer = window.setTimeout(() => dismissToast(toast.id), toast.durationMs ?? 5000);
    toastTimers.current.set(toast.id, timer);
  };

  /** Toasts a failure unless it is a cancellation (silent) or the browser-preview state (bannered). */
  const reportError = (e: unknown) => {
    if (e instanceof CancelledError || e instanceof BrowserPreviewError) return;
    pushToast({ id: nextToastId(), level: 'error', title: t('Error'), message: errorText(e) });
  };

  // ---------------------------------------------------------------- Tab plumbing

  const patchLogTab = useCallback((id: string, update: (tab: LogShellTab) => LogShellTab) => {
    setTabs(ts => ts.map(x => (x.id === id && isLogTab(x) ? update(x) : x)));
  }, []);

  const patchBlameTab = useCallback((id: string, update: (tab: BlameShellTab) => BlameShellTab) => {
    setTabs(ts => ts.map(x => (x.id === id && x.kind === 'blame' ? update(x) : x)));
  }, []);

  const closeTab = useCallback((id: string) => {
    const tab = tabsRef.current.find(x => x.id === id);
    if (!tab || !tab.closable) return;
    // Log tabs own a host model: release it before dropping the view.
    if (isLogTab(tab) && tab.init) send('closeTab', { tabId: tab.init.tabId }, 'log');
    setTabs(ts => ts.filter(x => x.id !== id));
  }, []);

  /** Opens (or reopens, when `id` is reused) a log / file history / compare refs tab via `log.openTab`. */
  const openLogTab = useCallback(
    async (req: OpenLogRequest) => {
      const id = req.id ?? newTabId(req.kind);
      const previous = tabsRef.current.find(x => x.id === id);
      if (previous && isLogTab(previous) && previous.init) send('closeTab', { tabId: previous.init.tabId }, 'log');
      const tab: LogShellTab = {
        id,
        kind: req.kind,
        root: req.root,
        title: req.title ?? t('Log'),
        closable: req.closable ?? true,
        status: 'loading',
      };
      setTabs(ts => [...ts.filter(x => x.id !== id), tab]);
      setActiveTabId(id);
      try {
        const init = await call<LogInit>(
          'openTab',
          {
            mode: req.kind,
            repoRoots: [req.root],
            multi: false,
            filters: req.filters ?? { ...EMPTY_FILTERS },
            options: { ...DEFAULT_OPTIONS },
            compare: req.compare,
            select: req.select,
          },
          'log',
        );
        patchLogTab(id, x => ({ ...x, status: 'ready', init, title: init.title || x.title }));
      } catch (e) {
        patchLogTab(id, x => ({ ...x, status: 'unavailable', error: errorText(e) }));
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
      setTabs(ts => [...ts.filter(x => x.id !== id), tab]);
      setActiveTabId(id);
      try {
        const lines = await call<BlameLine[]>('blameFile', { repoRoot: root, path, revision }, 'blame');
        // The code column is optional: a host without `fileContent` degrades to the annotation only.
        const content = await call<string>('fileContent', { repoRoot: root, path, revision }, 'blame').catch(() => null);
        patchBlameTab(id, x => ({ ...x, status: 'ready', lines, content }));
      } catch (e) {
        patchBlameTab(id, x => ({ ...x, status: 'unavailable', error: errorText(e) }));
      }
    },
    [patchBlameTab],
  );

  /** Shows a single local change in the main area; the diff preview tab is reused, like IntelliJ's. */
  const previewDiff = useCallback((change: Change) => {
    const existing = tabsRef.current.find(x => x.kind === 'diff');
    const id = existing?.id ?? newTabId('diff');
    const tab: DiffShellTab = { id, kind: 'diff', root: change.root, title: basename(change.path), closable: true, change };
    setTabs(ts => (existing ? ts.map(x => (x.id === id ? tab : x)) : [...ts, tab]));
    setActiveTabId(id);
  }, []);

  /** Links a commit of the Commit sidebar / Blame view into the log: selects it in the main log tab. */
  const selectCommit = useCallback(
    (root: string, hash: string) => {
      const id = MAIN_TAB(root);
      const tab = tabsRef.current.find(x => x.id === id);
      if (!tab || !isLogTab(tab) || !tab.init) {
        // No live main log tab yet: open one that selects the commit after its first page.
        void openLogTab({ id, kind: 'log', root, title: t('Log'), select: hash, closable: false });
        return;
      }
      setActiveTabId(id);
      // `log:<tabId>` / `selectRow { hash }` is the frozen instance method (docs/CONTRACTS.md §7).
      // Hosts that do not route it yet fall back to reopening the tab with `select`, so the commit
      // still shows up selected instead of the request vanishing.
      call('selectRow', { hash }, `log:${tab.init.tabId}`).catch(() => {
        void openLogTab({ id, kind: 'log', root, title: t('Log'), select: hash, closable: false });
      });
    },
    [openLogTab],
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
    if (tabsRef.current.some(x => x.id === id)) setActiveTabId(id);
    else void openLogTab({ id, kind: 'log', root, title: t('Log'), closable: false });
    window.setTimeout(() => document.querySelector<HTMLElement>('.tab-view.active .log-table')?.focus({ preventScroll: true }), 0);
  }, [openLogTab]);

  // ---------------------------------------------------------------- Modals (dialog stack)

  const closeModal = useCallback((key: string) => setModals(m => m.filter(x => x.key !== key)), []);
  const closeTopModal = useCallback(() => setModals(m => m.slice(0, -1)), []);

  /** Pushes a backend dialog (`dialog:open`) onto the <ModalHost/> stack. */
  const openDialog = useCallback((dialogId: string, kind: string, props: unknown) => {
    const key = `dialog:${dialogId}`;
    setModals(m =>
      m.some(x => x.key === key)
        ? m
        : [
            ...m,
            {
              key,
              render: close => (
                <DialogView
                  kind={kind}
                  props={props}
                  dialogId={dialogId}
                  onSubmit={async value => {
                    // `dialog:<id>` / `submit`: the host validates and either resolves (it then emits
                    // `dialog:close`, which pops this entry) or reports why it refused.
                    try {
                      const res = await call<{ ok: boolean; error?: string } | null>('submit', value, key);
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
                    send('cancel', undefined, key);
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
      on('menu:openSettings', () => {
        setModals(m =>
          m.some(x => x.key === 'settings')
            ? m
            : [...m, { key: 'settings', render: close => <SettingsModal settings={settingsRef.current} onSave={saveSettings} close={close} /> }],
        );
      }),
    );
    offs.push(on('menu:toggleConsole', toggleConsole));
    offs.push(
      on('menu:closeTab', () => {
        // ⌘W closes the active tab; the main log tab is permanent, so it falls back to closing the repo.
        const tab = tabsRef.current.find(x => x.id === activeTabIdRef.current);
        if (tab?.closable) closeTab(tab.id);
        else {
          const root = activeRootRef.current;
          if (root) send('closeRepo', { root });
        }
      }),
    );
    offs.push(
      on<RepoSummary[]>('repos', list => {
        setRepos(list);
        setActiveRoot(root => (root && list.some(r => r.root === root) ? root : (list[0]?.root ?? null)));
      }),
    );
    offs.push(
      on<string>('activeRepo', root => {
        if (!root) return;
        setActiveRoot(root);
        const id = MAIN_TAB(root);
        if (tabsRef.current.some(x => x.id === id)) setActiveTabId(id);
      }),
    );
    offs.push(
      on<ConsoleLineEvent>('console', line =>
        setConsoleLines(lines => {
          const next = [...lines, line];
          const limit = settingsRef.current?.consoleLineLimit;
          return limit && next.length > limit ? next.slice(next.length - limit) : next;
        }),
      ),
    );
    offs.push(
      on<Toast>('toast', toast => {
        // The backend severity (ToastLevel) maps onto the shell's balloon levels.
        const level: ShellToastLevel = toast.level === 'error' ? 'error' : toast.level === 'warn' ? 'warning' : 'info';
        pushToast({ id: toast.id || nextToastId(), level, title: toast.title, message: toast.message, durationMs: toast.durationMs });
      }),
    );
    offs.push(
      on<ProgressEvent>('progress', p =>
        setProgress(list => {
          const i = list.findIndex(x => x.id === p.id);
          if (p.done) {
            if (i < 0) return list;
            const next = list.slice();
            next[i] = p;
            window.setTimeout(() => setProgress(l => l.filter(x => x.id !== p.id)), 1500);
            return next;
          }
          if (i < 0) return [...list.slice(-4), p];
          const next = list.slice();
          next[i] = p;
          return next;
        }),
      ),
    );
    // The host opens / closes its floating dialogs by id (docs/CONTRACTS.md §3.2 dialog bridge).
    offs.push(
      on<{ dialogId: string; kind: string; props: unknown }>('dialog:open', d => {
        if (d?.dialogId && d.kind) openDialog(d.dialogId, d.kind, d.props);
      }),
    );
    offs.push(
      on<{ dialogId?: string } | string>('dialog:close', d => {
        const id = typeof d === 'string' ? d : d?.dialogId;
        if (id) closeModal(`dialog:${id}`);
      }),
    );
    if (inTauriShell) {
      void (async () => {
        try {
          const state = await call<AppState>('getState');
          applyTheme(state.theme);
          setRepos(state.repos);
          setActiveRoot(state.activeRepo?.root ?? state.repos[0]?.root ?? null);
          setRecentRepos(state.recentRepos);
          setSettings(state.settings);
          settingsRef.current = state.settings;
          setConsoleLines(await call<ConsoleLineEvent[]>('getConsoleHistory'));
        } catch (e) {
          reportError(e);
        }
      })();
    }
    return () => offs.forEach(off => off());
  }, []);

  // The active repository always has its (non-closable) main log tab.
  useEffect(() => {
    const root = activeRepo?.root;
    if (!root) return;
    const id = MAIN_TAB(root);
    if (tabsRef.current.some(x => x.id === id)) return;
    void openLogTab({ id, kind: 'log', root, title: t('Log'), closable: false });
  }, [activeRepo?.root, openLogTab]);

  // Tabs die with their repository (the log model of a closed repo is gone).
  useEffect(() => {
    const roots = new Set(repos.map(r => r.root));
    setTabs(ts => (ts.every(x => roots.has(x.root)) ? ts : ts.filter(x => roots.has(x.root))));
  }, [repos]);

  // Keep the tab strip pointed at an existing tab.
  useEffect(() => {
    if (!tabs.length) {
      if (activeTabId !== null) setActiveTabId(null);
      return;
    }
    if (activeTabId === null || !tabs.some(x => x.id === activeTabId)) setActiveTabId(tabs[tabs.length - 1].id);
  }, [tabs, activeTabId]);

  // ---------------------------------------------------------------- Repo actions

  const pickAndOpenRepo = async () => {
    try {
      const repo = await call<RepoSummary | null>('pickAndOpenRepo');
      if (repo) setActiveRoot(repo.root); // the repos event brings the full list
    } catch (e) {
      reportError(e);
    }
  };

  const openRepo = async (path: string) => {
    try {
      const repo = await call<RepoSummary>('openRepo', { path });
      setActiveRoot(repo.root);
    } catch (e) {
      reportError(e);
    }
  };

  const closeRepo = (root: string) => {
    send('closeRepo', { root }); // activeRoot falls back via the repos event
  };

  const clearConsole = () => {
    send('clearConsole');
    setConsoleLines([]);
  };

  // Clone / Init are still backend-owned placeholders of the welcome view.
  const placeholder = (action: string) => {
    pushToast({ id: nextToastId(), level: 'info', title: action, message: t('{0} is not implemented in this phase yet.', action) });
  };

  // ---------------------------------------------------------------- Settings

  const saveSettings = async (partial: Partial<AppSettings>): Promise<boolean> => {
    try {
      const merged = await call<AppSettings>('updateSettings', partial);
      setSettings(merged);
      pushToast({ id: nextToastId(), level: 'success', title: t('Settings saved') });
      return true;
    } catch (e) {
      reportError(e);
      return false;
    }
  };

  const openSettings = () => {
    if (modals.some(m => m.key === 'settings')) return;
    setModals(m => [...m, { key: 'settings', render: close => <SettingsModal settings={settings} onSave={saveSettings} close={close} /> }]);
  };

  // ---------------------------------------------------------------- Workbench actions

  const toggleConsole = useCallback(() => {
    setConsoleVisible(v => {
      persist('shell.consoleVisible', !v);
      return !v;
    });
  }, []);

  const toggleSidebar = useCallback(() => {
    setSidebarVisible(v => {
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
    setFocusMessageToken(n => n + 1);
  }, []);

  /** `branches` scope top actions: Update Project / Push (Fetch has its own method). */
  const runTopAction = useCallback((action: 'updateProject' | 'push') => {
    const root = activeRootRef.current;
    if (!root) return;
    send('runTop', { action, root }, 'branches');
  }, []);

  const selectRepo = useCallback((root: string) => {
    setActiveRoot(root);
    send('setActiveRepo', { root });
  }, []);

  const fetchBranches = useCallback(() => {
    if (!activeRootRef.current) return;
    send('fetch', undefined, 'branches');
  }, []);

  /** Floating branches popup, anchored under the pill (also `Ctrl+V` / `Cmd+Shift+\``). */
  const toggleBranches = useCallback(() => {
    const pill = branchPillRef.current;
    if (!pill) return;
    setBranchesAnchor(a => (a ? null : pill.getBoundingClientRect()));
  }, []);

  const closeBranches = useCallback(() => setBranchesAnchor(null), []);

  // ---------------------------------------------------------------- Global shortcuts

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();
      const editable = isEditable(e.target);
      // IntelliJ macOS: ⌃V is the branches popup (⌘V stays paste; text fields keep their keys).
      const branchesChord = (e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey && key === 'v' && !editable) ||
        (mod && e.shiftKey && !e.altKey && e.code === 'Backquote');
      if (branchesChord) {
        e.preventDefault();
        toggleBranches();
      } else if (e.altKey && !mod && !e.shiftKey && shortcutKey(e) === 'g' && !(e.target as Element | null)?.closest?.('.log-tab')) {
        // Alt+G opens a new filtered log tab; inside a log tab <LogTabView/> handles it itself.
        e.preventDefault();
        openNewLogTab();
      } else if (mod && !e.shiftKey && !e.altKey && key === 'o') {
        e.preventDefault();
        void pickAndOpenRepo();
      } else if (mod && !e.shiftKey && !e.altKey && key === ',') {
        e.preventDefault();
        openSettings();
      } else if (mod && e.shiftKey && !e.altKey && key === 'c') {
        e.preventDefault();
        toggleConsole();
      } else if (mod && !e.shiftKey && !e.altKey && key === 't') {
        e.preventDefault();
        runTopAction('updateProject');
      } else if (mod && !e.shiftKey && !e.altKey && key === 'k') {
        e.preventDefault();
        focusCommit();
      } else if (mod && e.shiftKey && !e.altKey && key === 'k') {
        e.preventDefault();
        runTopAction('push');
      } else if (mod && !e.shiftKey && !e.altKey && key === '9') {
        e.preventDefault();
        showLog();
      }
      // Esc: modal host, popups and menus keep their own paths (capture phase, topmost first).
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  // ---------------------------------------------------------------- Splitters

  const startSidebarDrag = (e: MouseEvent) => {
    e.preventDefault();
    const move = (ev: MouseEvent) => {
      const w = Math.max(180, Math.min(480, ev.clientX));
      sidebarWidthRef.current = w;
      setSidebarWidth(w);
    };
    const up = () => {
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', up);
      persist('shell.sidebarWidth', sidebarWidthRef.current);
    };
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', up);
  };

  const startConsoleDrag = (e: MouseEvent) => {
    e.preventDefault();
    const anchor = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const move = (ev: MouseEvent) => {
      const h = Math.max(120, Math.min(anchor.bottom - 38, anchor.bottom - ev.clientY));
      consoleHeightRef.current = h;
      setConsoleHeight(h);
    };
    const up = () => {
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', up);
      persist('shell.consoleHeight', consoleHeightRef.current);
    };
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', up);
  };

  // ---------------------------------------------------------------- Render

  const activeTab = tabs.find(x => x.id === activeTabId) ?? null;
  /** The file the active tab shows (diff / blame), for the History / Blame entries of the `+` menu. */
  const activeFile = activeTab?.kind === 'diff' ? activeTab.change.path : activeTab?.kind === 'blame' ? activeTab.path : undefined;
  /** Compare target of the `+` menu: the active branch against its upstream (or another ref). */
  const compareTarget = ((): LogCompare | undefined => {
    if (!activeTab || !isLogTab(activeTab) || !activeTab.init) return undefined;
    const { head, refs } = activeTab.init;
    if (head.detached || !head.branch) return undefined;
    const local = refs.find(r => r.type === 'local' && r.name === head.branch);
    const upstream = local?.upstream ? refs.find(r => r.name === local.upstream) : undefined;
    const other = upstream ?? refs.find(r => (r.type === 'local' || r.type === 'remote') && r.name !== head.branch);
    return other ? { ref: head.branch, with: other.name } : undefined;
  })();
  const activeLogReady = activeTab !== null && isLogTab(activeTab) && activeTab.status === 'ready' && activeTab.init !== undefined;

  const plusMenu = (): MenuEntry[] => {
    const root = activeRepo?.root;
    return [
      { label: t('Open New Git Log Tab'), icon: TAB_ICON.log, disabled: !root, action: openNewLogTab },
      {
        label: t('Show in File History'),
        icon: TAB_ICON.history,
        disabled: !root || !activeFile,
        action: () => {
          if (root && activeFile) void openLogTab({ kind: 'history', root, filters: { ...EMPTY_FILTERS, paths: [activeFile] } });
        },
      },
      {
        label: t('Compare Branches'),
        icon: TAB_ICON.compare,
        disabled: !root || !compareTarget,
        action: () => {
          if (root && compareTarget) void openLogTab({ kind: 'compare', root, compare: compareTarget });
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
    if (activeTab && isLogTab(activeTab) && activeTab.init) send('refresh', undefined, `log:${activeTab.init.tabId}`);
  };

  return (
    <div class="shell-root">
      <TopToolbar
        repos={repos}
        activeRoot={activeRepo?.root ?? null}
        consoleVisible={consoleVisible}
        branchesOpen={branchesAnchor !== null}
        branchPillRef={branchPillRef}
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
          {t('Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.')}
        </div>
      )}
      <div class="shell-body">
        {repos.length === 0 ? (
          <WelcomeView recent={recentRepos} onPick={() => void pickAndOpenRepo()} onOpen={root => void openRepo(root)} onPlaceholder={placeholder} />
        ) : (
          <>
            {sidebarVisible ? (
              <>
                <div class="shell-sidebar" style={{ width: `${sidebarWidth}px` }}>
                  <div class="side-head">
                    <button
                      class={`side-switch ${sideView === 'commit' ? 'selected' : ''}`}
                      data-tip={t('Commit')}
                      onClick={() => setSideView('commit')}
                    >
                      <Icon name="vcs/commit" size={14} />
                    </button>
                    <button
                      class={`side-switch ${sideView === 'worktrees' ? 'selected' : ''}`}
                      data-tip={t('Worktrees')}
                      onClick={() => setSideView('worktrees')}
                    >
                      <Icon name="nodes/folder" size={14} />
                    </button>
                    <span class="spacer" />
                    <button class="side-switch" data-tip={t('Hide')} onClick={toggleSidebar}>
                      <Icon name="general/chevronLeft" size={14} />
                    </button>
                  </div>
                  <div class="side-body">
                    <div class="side-view" style={{ display: sideView === 'commit' ? 'flex' : 'none' }}>
                      <CommitSidebar
                        focusMessageToken={focusMessageToken}
                        onPreviewDiff={previewDiff}
                        onSelectCommit={selectCommit}
                        onOpenBlame={(root, path) => void openBlameTab(root, path, 'HEAD')}
                        onShowFileHistory={(root, path) => void openLogTab({ kind: 'history', root, filters: { ...EMPTY_FILTERS, paths: [path] } })}
                        onShowConsole={showConsole}
                        onShowLog={showLog}
                      />
                    </div>
                    <div class="side-view" style={{ display: sideView === 'worktrees' ? 'flex' : 'none' }}>
                      <WorktreesView root={activeRepo?.root} />
                    </div>
                  </div>
                </div>
                <div class="shell-side-resizer" onMouseDown={startSidebarDrag} />
              </>
            ) : (
              <div class="side-stripe">
                <button class="side-stripe-button" data-tip={t('Commit')} onClick={toggleSidebar}>
                  <Icon name="vcs/commit" size={14} />
                </button>
                <button
                  class="side-stripe-button"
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
                <div class="tabs">
                  {tabs.map(tab => (
                    <div
                      key={tab.id}
                      class={`tab ${tab.id === activeTabId ? 'active' : ''}`}
                      data-tip={tab.title}
                      onMouseDown={() => setActiveTabId(tab.id)}
                    >
                      <Icon name={TAB_ICON[tab.kind]} size={14} />
                      <span class="tab-title">{tab.title}</span>
                      {tab.closable && (
                        <button
                          class="tab-close"
                          data-tip={t('Close {0}', tab.title)}
                          onClick={e => {
                            e.stopPropagation();
                            closeTab(tab.id);
                          }}
                        >
                          <Icon name="general/closeSmall" size={12} />
                        </button>
                      )}
                    </div>
                  ))}
                </div>
                <ActionButton icon="general/add" tip={t('Open New Git Log Tab')} menu={plusMenu} />
                <span class="tab-strip-spacer" />
                {activeLogReady && <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={refreshActiveTab} />}
              </div>
              <div class="tab-views">
                {tabs.map(tab => (
                  <div key={tab.id} class={`tab-view ${tab.id === activeTabId ? 'active' : ''}`}>
                    {tab.kind === 'diff' ? (
                      <DiffTabView tab={tab} />
                    ) : tab.kind === 'blame' ? (
                      tab.lines ? (
                        <BlameView
                          path={tab.path}
                          lines={tab.lines}
                          content={tab.content ?? undefined}
                          onSelectCommit={hash => selectCommit(tab.root, hash)}
                        />
                      ) : (
                        <TabNotice
                          icon={TAB_ICON.blame}
                          title={tab.title}
                          message={tab.status === 'loading' ? t('Loading…') : tab.error}
                          onRetry={tab.error ? () => void openBlameTab(tab.root, tab.path, tab.revision, tab.id) : undefined}
                        />
                      )
                    ) : tab.init && tab.status === 'ready' ? (
                      <LogTabView
                        key={tab.init.tabId}
                        tabId={tab.init.tabId}
                        initial={tab.init}
                        onNewTab={filters => void openLogTab({ kind: 'log', root: tab.root, filters })}
                        onOpenBlame={(root, path, revision) => void openBlameTab(root, path, revision)}
                      />
                    ) : (
                      <TabNotice
                        icon={TAB_ICON[tab.kind]}
                        title={tab.title}
                        message={tab.status === 'loading' ? t('Loading…') : tab.error}
                        onRetry={
                          tab.error
                            ? () => void openLogTab({ id: tab.id, kind: tab.kind, root: tab.root, title: tab.title, closable: tab.closable })
                            : undefined
                        }
                      />
                    )}
                  </div>
                ))}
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
      {branchesAnchor && <BranchesPopup anchor={branchesAnchor} onClose={closeBranches} />}
      <ModalHost modals={modals} close={closeModal} closeTop={closeTopModal} />
      <ToastHost toasts={toasts} progress={progress} />
    </div>
  );
}

/** Empty / failed tab body: what the tab waits for, plus its host message and a retry action. */
function TabNotice({ icon, title, message, onRetry }: { icon: string; title: string; message?: string; onRetry?: () => void }) {
  return (
    <div class="tab-notice">
      <Icon name={icon} size={20} />
      <div class="tab-notice-title">{title}</div>
      {message && <div class="tab-notice-message">{message}</div>}
      {onRetry && <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={onRetry} />}
    </div>
  );
}

/** Diff preview tab: a single local change (HEAD ↔ working tree) in the shell's <DiffViewer/>. */
function DiffTabView({ tab }: { tab: DiffShellTab }) {
  const change = tab.change;
  const fetchDiff = useCallback(
    (context: number) =>
      call<FileDiffResult>(
        'getDiff',
        { repoRoot: change.root, path: change.path, oldPath: change.oldPath, before: 'HEAD', after: '', context },
        'diff',
      ),
    [change.root, change.path, change.oldPath],
  );
  return <DiffViewer path={change.path} oldPath={change.oldPath} fetchDiff={fetchDiff} />;
}
