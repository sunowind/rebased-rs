// Desktop workbench shell root (Wave 1 P0-D): classic IntelliJ / Rebased layout — overlay
// TopToolbar, resizable left sidebar (Commit / Shelf / Stash / Worktrees placeholders for Wave 2),
// main area placeholder (the Wave 2 <LogTabView> mount point) and the collapsible, resizable
// Git Console at the bottom. Wires the app.getState bootstrap and the repos / console / toast /
// progress / theme events, plus the global shortcuts (Cmd+O, Cmd+, , Cmd+Shift+C, Esc).

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { BrowserPreviewError, CancelledError, call, inTauriShell, on, persist, persisted, send } from '../lib/rpc';
import { applyTheme } from '../lib/theme';
import type { AppSettings, AppState, ConsoleLineEvent, ProgressEvent, RecentRepo, RepoSummary, Toast } from '../types/generated';
import { GitConsole } from './GitConsole';
import { ModalEntry, ModalHost } from './ModalHost';
import { SettingsModal } from './SettingsModal';
import { ShellToast, ShellToastLevel, ToastHost } from './ToastHost';
import { TopToolbar } from './TopToolbar';
import { WelcomeView } from './WelcomeView';

const SIDEBAR_TABS = [
  { key: 'commit', icon: 'vcs/commit', label: () => t('Commit') },
  { key: 'shelf', icon: 'vcs/shelve', label: () => t('Shelf') },
  { key: 'stash', icon: 'vcsimpl/stash', label: () => t('Stash') },
  { key: 'worktrees', icon: 'nodes/folder', label: () => t('Worktrees') },
] as const;

let nextToastId = 1;
const uid = () => `shell-${nextToastId++}`;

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
  const [sidebarTab, setSidebarTab] = useState<string>('commit');
  const [modals, setModals] = useState<ModalEntry[]>([]);

  // Latest sizes for the drag handlers (state updates are async while dragging).
  const consoleHeightRef = useRef(consoleHeight);
  const sidebarWidthRef = useRef(sidebarWidth);
  const settingsRef = useRef(settings);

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
    pushToast({ id: uid(), level: 'error', title: t('Error'), message: e instanceof Error ? e.message : String(e) });
  };

  const activeRootRef = useRef(activeRoot);
  activeRootRef.current = activeRoot;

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
    offs.push(
      on('menu:toggleConsole', () => {
        setConsoleVisible(v => {
          persist('shell.consoleVisible', !v);
          return !v;
        });
      }),
    );
    offs.push(
      on('menu:closeTab', () => {
        const root = activeRootRef.current;
        if (root) send('closeRepo', { root });
      }),
    );
    offs.push(
      on<RepoSummary[]>('repos', list => {
        setRepos(list);
        setActiveRoot(root => (root && list.some(r => r.root === root) ? root : list[0]?.root ?? null));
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
        pushToast({ id: toast.id || uid(), level, title: toast.title, message: toast.message, durationMs: toast.durationMs });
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

  // Phase 0 placeholder actions (Fetch / Update / Commit / Push / Branches popup / Clone / Init).
  const placeholder = (action: string) => {
    pushToast({ id: uid(), level: 'info', title: action, message: t('{0} is not implemented in this phase yet.', action) });
  };

  // ---------------------------------------------------------------- Settings

  const saveSettings = async (partial: Partial<AppSettings>): Promise<boolean> => {
    try {
      const merged = await call<AppSettings>('updateSettings', partial);
      setSettings(merged);
      pushToast({ id: uid(), level: 'success', title: t('Settings saved') });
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

  const closeTopModal = useCallback(() => setModals(m => m.slice(0, -1)), []);
  const closeModal = useCallback((key: string) => setModals(m => m.filter(x => x.key !== key)), []);

  // ---------------------------------------------------------------- Global shortcuts

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();
      if (mod && !e.shiftKey && !e.altKey && key === 'o') {
        e.preventDefault();
        void pickAndOpenRepo();
      } else if (mod && !e.shiftKey && !e.altKey && key === ',') {
        e.preventDefault();
        openSettings();
      } else if (mod && e.shiftKey && !e.altKey && key === 'c') {
        e.preventDefault();
        toggleConsole();
      }
      // Esc closing the top modal is handled by ModalHost (capture phase), so popups / menus keep their own Esc paths.
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  // ---------------------------------------------------------------- Splitters

  const toggleConsole = () => {
    setConsoleVisible(v => {
      persist('shell.consoleVisible', !v);
      return !v;
    });
  };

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

  const sidebarTabInfo = SIDEBAR_TABS.find(x => x.key === sidebarTab) ?? SIDEBAR_TABS[0];

  return (
    <div class="shell-root">
      <TopToolbar
        repos={repos}
        activeRoot={activeRepo?.root ?? null}
        consoleVisible={consoleVisible}
        onPickRepo={() => void pickAndOpenRepo()}
        onSelectRepo={setActiveRoot}
        onCloseRepo={closeRepo}
        onPlaceholder={placeholder}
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
            <div class="shell-sidebar" style={{ width: `${sidebarWidth}px` }}>
              <div class="side-tabs">
                {SIDEBAR_TABS.map(tab => (
                  <button key={tab.key} class={`side-tab ${sidebarTab === tab.key ? 'active' : ''}`} onClick={() => setSidebarTab(tab.key)}>
                    <Icon name={tab.icon} size={14} />
                    <span>{tab.label()}</span>
                  </button>
                ))}
              </div>
              <div class="side-content">
                <div class="empty-text">{t('The {0} view arrives in Wave 2.', sidebarTabInfo.label())}</div>
              </div>
            </div>
            <div class="shell-side-resizer" onMouseDown={startSidebarDrag} />
            <div class="shell-main">
              {activeRepo ? (
                <>
                  <div class="main-repo-header">
                    <Icon name="nodes/folderGithub" size={20} />
                    <div>
                      <div class="repo-name">{activeRepo.name}</div>
                      <div class="repo-root secondary mono">{activeRepo.root}</div>
                    </div>
                    <div class="repo-meta">
                      <span class="item">
                        <span class="label">{t('Branch')}</span>
                        <span class="value">{activeRepo.activeBranch ?? t('Detached HEAD')}</span>
                      </span>
                      {activeRepo.headShort && (
                        <span class="item">
                          <span class="label">HEAD</span>
                          <span class="value mono">{activeRepo.headShort}</span>
                        </span>
                      )}
                      {(activeRepo.ahead > 0 || activeRepo.behind > 0) && (
                        <span class="item">
                          {activeRepo.behind > 0 && <span>↓{activeRepo.behind}</span>}
                          {activeRepo.ahead > 0 && <span>↑{activeRepo.ahead}</span>}
                        </span>
                      )}
                      {activeRepo.hasTrackedChanges && <span class="item">{t('Has tracked changes')}</span>}
                    </div>
                  </div>
                  <div class="log-mount">
                    <Icon name="graph/graphLayout" size={20} />
                    <div>{t('The commit log graph view mounts here in Wave 2.')}</div>
                  </div>
                </>
              ) : (
                <div class="log-mount">
                  <div>{t('No repository open')}</div>
                </div>
              )}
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
      <ModalHost modals={modals} close={closeModal} closeTop={closeTopModal} />
      <ToastHost toasts={toasts} progress={progress} />
    </div>
  );
}
