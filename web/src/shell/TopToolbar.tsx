// Top toolbar of the macOS desktop shell (Wave 1 P0-D): 38px tall, fused with the overlay title bar
// (76px safe area for the traffic lights, empty areas carry data-tauri-drag-region). Shows the open
// repository tabs, the current branch pill (placeholder for the Phase 3 Branches popup), the quick
// VCS actions (Fetch / Update / Commit / Push — placeholders until their waves), the Git Console
// toggle and the Settings button.

import { ActionButton, Separator } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { RepoSummary } from '../types/generated';

export interface TopToolbarProps {
  repos: RepoSummary[];
  /** Root of the selected repository tab; null while none is open. */
  activeRoot: string | null;
  consoleVisible: boolean;
  onPickRepo: () => void;
  onSelectRepo: (root: string) => void;
  onCloseRepo: (root: string) => void;
  /** A Phase 0 placeholder action was clicked; the shell shows a "not implemented yet" toast. */
  onPlaceholder: (action: string) => void;
  onToggleConsole: () => void;
  onOpenSettings: () => void;
}

export function TopToolbar(props: TopToolbarProps) {
  const { repos, activeRoot } = props;
  const active = repos.find(r => r.root === activeRoot) ?? null;
  return (
    <div class="top-toolbar" data-tauri-drag-region>
      {/* macOS traffic-light safe area (titleBarStyle: Overlay). */}
      <div class="titlebar-safe" data-tauri-drag-region />
      <div class="repo-tabs">
        {repos.map(repo => (
          <div
            key={repo.root}
            class={`repo-tab ${repo.root === activeRoot ? 'active' : ''}`}
            onClick={() => props.onSelectRepo(repo.root)}
          >
            <span class="name">{repo.name}</span>
            <button
              class="close"
              data-tip={t('Close {0}', repo.name)}
              onClick={e => {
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
      <Separator />
      {active && (
        <button class="branch-pill" data-tip={t('Branches')} onClick={() => props.onPlaceholder(t('Branches'))}>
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
      <ActionButton icon="vcs/fetch" tip={t('Fetch')} onClick={() => props.onPlaceholder(t('Fetch'))} />
      <ActionButton icon="vcs/update" tip={t('Update Project')} onClick={() => props.onPlaceholder(t('Update Project'))} />
      <ActionButton icon="vcs/commit" tip={t('Commit')} onClick={() => props.onPlaceholder(t('Commit'))} />
      <ActionButton icon="vcs/push" tip={t('Push')} onClick={() => props.onPlaceholder(t('Push'))} />
      <Separator />
      <ActionButton icon="general/listFiles" tip={t('Git Console')} shortcut="Ctrl+Shift+C" toggled={props.consoleVisible} onClick={props.onToggleConsole} />
      <ActionButton icon="general/settings" tip={t('Settings…')} shortcut="Cmd+," onClick={props.onOpenSettings} />
    </div>
  );
}
