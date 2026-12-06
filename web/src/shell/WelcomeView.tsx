// Welcome view (Wave 1 P0-D), shown while no repository is open: IntelliJ-flavored quick start
// actions and the recent repositories list. `Clone from VCS…` opens the real `ops.clone` dialog;
// `Create New Repository…` is still a placeholder entry for a later wave and says so.

import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { RecentRepo } from '../types/generated';

export interface WelcomeViewProps {
  recent: RecentRepo[];
  onPick: () => void;
  onOpen: (root: string) => void;
  /** Opens the `ops.clone` dialog (the Clone from VCS… entry). */
  onClone: () => void;
  /** Placeholder action of the entries that are not wired yet (kept optional: the entries are disabled). */
  onPlaceholder?: (action: string) => void;
}

export function WelcomeView({ recent, onPick, onOpen, onClone, onPlaceholder }: WelcomeViewProps) {
  return (
    <div class="welcome">
      <div class="welcome-hero">
        <div class="welcome-logo">{t('Rebased')}</div>
        <div class="welcome-subtitle">{t('A native Git workbench')}</div>
        <div class="welcome-actions">
          <button type="button" class="welcome-action" onClick={onPick}>
            <Icon name="general/open" size={20} />
            <span>{t('Open Repository…')}</span>
          </button>
          <button type="button" class="welcome-action" onClick={onClone}>
            <Icon name="general/download" size={20} />
            <span>{t('Clone from VCS…')}</span>
          </button>
          <button
            type="button"
            class="welcome-action"
            disabled
            aria-disabled="true"
            data-tip={t('Coming soon')}
            onClick={() => onPlaceholder?.(t('Create New Repository…'))}
          >
            <Icon name="actions/newFolder" size={20} />
            <span>{t('Create New Repository…')}</span>
            <span class="welcome-action-badge">{t('Coming soon')}</span>
          </button>
        </div>
      </div>
      <div class="welcome-recent">
        <div class="welcome-recent-title">{t('Recent repositories')}</div>
        {recent.length === 0 ? (
          <div class="empty-text">{t('No recent repositories')}</div>
        ) : (
          recent.map(r => (
            <button key={r.root} type="button" class="welcome-recent-item" data-tip={r.root} onClick={() => onOpen(r.root)}>
              <Icon name="nodes/folder" size={20} />
              <span class="welcome-recent-text">
                <span class="name">{r.name}</span>
                <span class="path mono">{r.root}</span>
              </span>
            </button>
          ))
        )}
      </div>
    </div>
  );
}
