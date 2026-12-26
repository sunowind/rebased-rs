// Top toolbar of the macOS desktop shell (Wave 3 P3-C): 38px tall, fused with the overlay title bar
// (76px safe area for the traffic lights, empty areas carry data-tauri-drag-region). Shows the open
// repository tabs, the current branch pill (opens the floating <BranchesPopup /> right below it) and
// the quick VCS actions (Fetch / Update / Commit / Push) wired to their real host actions, plus the
// Git Console toggle and the Settings button.

import type { RefObject } from 'preact';
import { ActionButton, Separator } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { RepoSummary } from '../types/bindings';
import './shellNavigation.css';

export interface TopToolbarProps {
  repos: RepoSummary[];
  /** Root of the selected repository tab; null while none is open. */
  activeRoot: string | null;
  consoleVisible: boolean;
  /** The floating branches popup is open (the pill is shown pressed). */
  branchesOpen: boolean;
  /** Attached to the branch pill, so the shell anchors the popup directly under it. */
  branchPillRef: RefObject<HTMLButtonElement>;
  /** Actions currently in flight: their button is disabled and shows the spinner. */
  busy?: ToolbarBusy;
  onPickRepo: () => void;
  onSelectRepo: (root: string) => void;
  onCloseRepo: (root: string) => void;
  /** Opens / closes the floating branches popup (also `Ctrl+V` / `Cmd+Shift+\``). */
  onToggleBranches: () => void;
  onFetch: () => void;
  onUpdateProject: () => void;
  onCommit: () => void;
  onPush: () => void;
  onToggleConsole: () => void;
  onOpenSettings: () => void;
}

/** In-flight top toolbar actions; a key is true while its host call is still running. */
export interface ToolbarBusy {
  fetch?: boolean;
  update?: boolean;
  push?: boolean;
}

export function TopToolbar(props: TopToolbarProps) {
  const { repos, activeRoot } = props;
  const active = repos.find((r) => r.root === activeRoot) ?? null;
  return (
    <div class="top-toolbar" data-tauri-drag-region>
      {/* macOS traffic-light safe area (titleBarStyle: Overlay). */}
      <div class="titlebar-safe" data-tauri-drag-region />
      <div class="repo-tabs" role="tablist" aria-label={t('Open repositories')}>
        {repos.map((repo) => (
          <div
            key={repo.root}
            role="tab"
            tabIndex={0}
            aria-selected={repo.root === activeRoot}
            class={`repo-tab ${repo.root === activeRoot ? 'active' : ''}`}
            data-tip={repo.root}
            onClick={() => props.onSelectRepo(repo.root)}
            onKeyDown={(e) => {
              if (e.target !== e.currentTarget) return;
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                props.onSelectRepo(repo.root);
              }
            }}
          >
            <span class="name">{repo.name}</span>
            <button
              type="button"
              class="close"
              aria-label={t('Close {0}', repo.name)}
              data-tip={t('Close {0}', repo.name)}
              onClick={(e) => {
                e.stopPropagation();
                props.onCloseRepo(repo.root);
              }}
            >
              <Icon name="general/closeSmall" size={12} />
            </button>
          </div>
        ))}
        <ActionButton icon="general/add" tip={t('Open Repository…')} onClick={props.onPickRepo} />
      </div>
      {/* Keep the draggable title-bar region to the right of the pill; no separator without a repository. */}
      {active && <Separator />}
      {active && (
        <button
          ref={props.branchPillRef}
          type="button"
          class={`branch-pill ${props.branchesOpen ? 'open' : ''}`}
          aria-haspopup="dialog"
          aria-expanded={props.branchesOpen}
          data-tip={`${active.activeBranch ?? t('Detached HEAD')} — ${t('Branches…')}`}
          data-shortcut="Ctrl+V"
          onClick={props.onToggleBranches}
        >
          <Icon name="dvcs/currentBranchLabel" size={14} />
          <span class="name">{active.activeBranch ?? t('Detached HEAD')}</span>
          {(active.ahead > 0 || active.behind > 0) && (
            <span class="ahead-behind">
              {active.behind > 0 && <span>↓{active.behind}</span>}
              {active.ahead > 0 && <span>↑{active.ahead}</span>}
            </span>
          )}
        </button>
      )}
      <div class="drag-fill" data-tauri-drag-region />
      <ActionButton
        icon="vcs/fetch"
        tip={repos.length > 1 ? t('Fetch All') : t('Fetch')}
        busy={props.busy?.fetch}
        disabled={!active}
        onClick={props.onFetch}
      />
      <ActionButton
        icon="vcs/update"
        tip={t('Update Project')}
        shortcut="Ctrl+T"
        busy={props.busy?.update}
        disabled={!active}
        onClick={props.onUpdateProject}
      />
      <ActionButton icon="vcs/commit" tip={t('Commit')} shortcut="Ctrl+K" disabled={!active} onClick={props.onCommit} />
      <ActionButton
        icon="vcs/push"
        tip={t('Push')}
        shortcut="Ctrl+Shift+K"
        busy={props.busy?.push}
        disabled={!active}
        onClick={props.onPush}
      />
      <Separator />
      <ActionButton
        icon="general/listFiles"
        tip={t('Git Console')}
        shortcut="Ctrl+Shift+C"
        toggled={props.consoleVisible}
        onClick={props.onToggleConsole}
      />
      <ActionButton icon="general/settings" tip={t('Settings…')} shortcut="Cmd+," onClick={props.onOpenSettings} />
    </div>
  );
}
