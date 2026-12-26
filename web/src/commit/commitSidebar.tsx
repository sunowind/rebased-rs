// <CommitSidebar /> — the Commit tool window as an embeddable sidebar component of the desktop
// shell: Commit / Shelf / Stash tabs (with change-count badges), the tab state persisted locally.
// Migrated from vendor vs-idea-gittool src/webview/commit/main.tsx (P2-C): no boot.initial (the
// state comes from the routed `commit` scope `ready` call + `state` event), the AI commit message
// generator is removed (docs/PLAN.md §1.2), the Branches tab moved out into <BranchesPopupContent />
// (`branches` scope) and the VS Code `gitCommand` entries became optional shell callbacks.

import { useEffect, useLayoutEffect, useMemo, useState } from 'preact/hooks';
import { ActionButton } from '../lib/components';
import { t } from '../lib/l10n';
import { commands, events, fire, listenEvent, persist, persisted } from '../lib/rpc';
import type { Change, CommitViewState } from '../types/bindings';
import { CommitTab } from './commitTab';
import { ShelfTab } from './shelfTab';
import { StashTab } from './stashTab';
import './commit.css';

export type TabId = 'commit' | 'shelf' | 'stash';

export interface CommitSidebarProps {
  activeRoot?: string;
  /** Initial tab; the last used tab (localStorage) wins when omitted. */
  initialTab?: TabId;
  /** Increments focus the commit message editor (shell "Commit" action). */
  focusMessageToken?: number;
  /** Shows a single file diff in the shell's <DiffViewer />; falls back to the `showDiff` RPC when omitted. */
  onPreviewDiff?(change: Change, files?: Change[]): void;
  /** Notified when the user picks a commit (amend target); lets the shell select it in the Log. */
  onSelectCommit?: (root: string, hash: string) => void;
  /** Opens the blame view of a file; hides the "Annotate with Git Blame" action when omitted. */
  onOpenBlame?: (root: string, path: string) => void;
  /** Opens the file history of a file; hides the "Show History" action when omitted. */
  onShowFileHistory?: (root: string, path: string) => void;
  /**
   * Opens a file in the built-in viewer (`file` tab). `Jump to Source (F4)` / `Edit Source` and the
   * "Show Source on Double-Click" setting prefer it; the external editor stays on the context menu.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
  /** Shows the bottom Git Console; hides the "Show Git Console" options entry when omitted. */
  onShowConsole?: () => void;
  /** Shows the Git Log; hides the "Show Git Log" options entry when omitted. */
  onShowLog?: () => void;
}

// The host publishes one workspace snapshot. Scope it before rendering badges or
// initializing any tab's selection, including when a refresh races a repo switch.
function forRepository(state: CommitViewState, root: string): CommitViewState {
  const matches = (item: { root: string }) => item.root === root;
  const belongs = (key: string) => key.startsWith(`${root}\0`);
  return {
    ...state,
    repos: state.repos.filter(matches),
    changelists: state.changelists
      .filter((list) => list.isDefault || !list.files.length || list.files.some(belongs))
      .map((list) => ({
        ...list,
        changes: list.changes.filter(matches),
        files: list.files.filter(belongs),
      })),
    included: state.included.filter(belongs),
    unversioned: state.unversioned.filter(matches),
    ignored: state.ignored.filter(matches),
    conflicts: state.conflicts.filter(matches),
    shelves: state.shelves.filter(matches),
    stashes: state.stashes.filter(matches),
  };
}

export function CommitSidebar(props: CommitSidebarProps) {
  const [workspace, setWorkspace] = useState<CommitViewState | undefined>();
  const root = props.activeRoot;
  const state = useMemo(() => (workspace && root ? forRepository(workspace, root) : undefined), [workspace, root]);
  const [draft, setDraft] = useState<string | undefined>(undefined);
  const [tab, setTab] = useState<TabId>(() => props.initialTab ?? persisted<TabId>('tab', 'commit', 'commit'));

  const [editorRequest, setEditorRequest] = useState<number>();
  const show = (id: TabId, focusToken?: number) => {
    setEditorRequest(focusToken);
    setTab(id);
    persist('tab', id, 'commit');
  };

  // A shell Commit command targets the editor, not the last Shelf/Stash tab.
  // Make it visible before the child receives focus; manual tabs cancel it.
  useLayoutEffect(() => {
    if (props.focusMessageToken) show('commit', props.focusMessageToken);
  }, [props.focusMessageToken]);

  useEffect(() => {
    // A state event can arrive before ready returns the saved draft.
    let latest: CommitViewState | undefined;
    let ready = false;
    let cancelled = false;
    const off = listenEvent(events.commitStateEvent, (p) => {
      latest = p.state;
      if (ready && !cancelled) setWorkspace(p.state);
    });
    commands
      .commitReady()
      .then((r) => {
        if (cancelled) return;
        ready = true;
        setWorkspace(latest ?? r.state);
        setDraft(r.draft);
      })
      .catch(() => {
        if (cancelled) return;
        ready = true;
        setWorkspace(latest);
      });
    return () => {
      cancelled = true;
      off();
    };
  }, []);

  // The Branches tab lives in its own `branches` scope popup; the sidebar only has the three tabs.
  const stashCount = state?.stashes.length ?? 0;
  const current = tab;
  const commitCount = state
    ? state.changelists.reduce((n, l) => n + l.changes.length, 0) + state.unversioned.length
    : 0;
  const shelfCount = state ? state.shelves.filter((s) => !s.deleted).length : 0;

  return (
    <div class="commit-sidebar">
      <div class="tw-tabs">
        {/* The tab strip scrolls on its own, so the options button stays reachable in a 180px sidebar. */}
        <div class="commit-tabs">
          <button
            type="button"
            aria-pressed={current === 'commit'}
            class={`tw-tab ${current === 'commit' ? 'selected' : ''}`}
            onClick={() => show('commit')}
          >
            {t('Commit')}
            {commitCount > 0 && <span class="tab-badge">{commitCount}</span>}
          </button>
          <button
            type="button"
            aria-pressed={current === 'shelf'}
            class={`tw-tab ${current === 'shelf' ? 'selected' : ''}`}
            onClick={() => show('shelf')}
          >
            {t('Shelf')}
            {shelfCount > 0 && <span class="tab-badge">{shelfCount}</span>}
          </button>
          <button
            type="button"
            aria-pressed={current === 'stash'}
            class={`tw-tab ${current === 'stash' ? 'selected' : ''}`}
            onClick={() => show('stash')}
          >
            {t('Stash')}
            {stashCount > 0 && <span class="tab-badge">{stashCount}</span>}
          </button>
        </div>
        <ActionButton
          icon="general/moreVertical"
          tip={t('Options')}
          menu={() => [
            {
              label: t('Show Diff Preview'),
              checked: state?.settings.showDiffPreview,
              action: () => fire(commands.commitSetSettings({ showDiffPreview: !state?.settings.showDiffPreview })),
            },
            {
              label: t('Show on Double-Click'),
              children: [
                {
                  label: t('Show Diff on Double-Click'),
                  checked: state?.settings.doubleClick === 'diff',
                  action: () => fire(commands.commitSetSettings({ doubleClick: 'diff' })),
                },
                {
                  label: t('Show Source on Double-Click'),
                  checked: state?.settings.doubleClick === 'source',
                  action: () => fire(commands.commitSetSettings({ doubleClick: 'source' })),
                },
              ],
            },
            ...(props.onShowConsole || props.onShowLog
              ? [
                  { separator: true } as const,
                  ...(props.onShowConsole
                    ? [{ label: t('Show Git Console'), action: () => props.onShowConsole?.() }]
                    : []),
                  ...(props.onShowLog
                    ? [{ label: t('Show Git Log'), icon: 'general/history', action: () => props.onShowLog?.() }]
                    : []),
                ]
              : []),
          ]}
        />
      </div>
      {state && (
        <>
          <div class="tab-body" style={{ display: current === 'commit' ? 'flex' : 'none' }}>
            <CommitTab
              key={root}
              state={state}
              activeRoot={props.activeRoot}
              focusMessageToken={editorRequest === props.focusMessageToken ? editorRequest : undefined}
              draft={draft}
              onPreviewDiff={props.onPreviewDiff}
              onSelectCommit={props.onSelectCommit}
              onOpenBlame={props.onOpenBlame}
              onShowFileHistory={props.onShowFileHistory}
              onOpenFile={props.onOpenFile}
            />
          </div>
          {current === 'shelf' && (
            <div class="tab-body">
              <ShelfTab key={root} activeRoot={root} state={state} />
            </div>
          )}
          {current === 'stash' && (
            <div class="tab-body">
              <StashTab key={root} activeRoot={root} state={state} onOpenFile={props.onOpenFile} />
            </div>
          )}
        </>
      )}
      {root && !state && <div class="empty-text">{t('Loading…')}</div>}
    </div>
  );
}
