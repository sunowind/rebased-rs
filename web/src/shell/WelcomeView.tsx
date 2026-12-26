// Welcome view (Wave 1 P0-D), shown while no repository is open: IntelliJ-flavored quick start
// actions and the recent repositories list. All three entries are wired: `Open Repository…` picks a
// folder, `Clone from VCS…` opens the real `ops.clone` dialog, and `Create New Repository…` runs
// `ops.init` in a picked folder through the shell (App.tsx).

import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { RecentRepo } from '../types/bindings';
import './welcomeLayout.css';

export interface WelcomeViewProps {
  recent: RecentRepo[];
  onPick: () => void;
  onOpen: (root: string) => void;
  /** Opens the `ops.clone` dialog (the Clone from VCS… entry). */
  onClone: () => void;
  /** Creates a repository in a picked folder (`ops.init`) and opens it. */
  onCreate: () => void;
}

export function WelcomeView({ recent, onPick, onOpen, onClone, onCreate }: WelcomeViewProps) {
  return (
    <div class="shell-welcome welcome-layout">
      <div class="welcome-hero">
        <div class="welcome-logo">{t('Rebased')}</div>
        <div class="welcome-subtitle">{t('A native Git workbench')}</div>
        <div class="welcome-actions">
          <button type="button" class="welcome-action welcome-action-primary" onClick={onPick}>
            <Icon name="general/open" size={20} />
            <span>{t('Open Repository…')}</span>
          </button>
          <button type="button" class="welcome-action" onClick={onClone}>
            <Icon name="general/download" size={20} />
            <span>{t('Clone from VCS…')}</span>
          </button>
          <button type="button" class="welcome-action" onClick={onCreate}>
            <Icon name="actions/newFolder" size={20} />
            <span>{t('Create New Repository…')}</span>
          </button>
        </div>
      </div>
      <div class="welcome-recent">
        <div class="welcome-recent-title">{t('Recent repositories')}</div>
        {recent.length === 0 ? (
          <div class="empty-text">{t('No recent repositories')}</div>
        ) : (
          recent.map((r) => (
            <button
              key={r.root}
              type="button"
              class="welcome-recent-item"
              data-tip={r.root}
              onClick={() => onOpen(r.root)}
            >
              <Icon name="nodes/folder" size={20} />
              <span class="welcome-recent-text">
                <span class="name">{r.name}</span>
                <span class="path ui-mono">{r.root}</span>
              </span>
            </button>
          ))
        )}
      </div>
    </div>
  );
}
