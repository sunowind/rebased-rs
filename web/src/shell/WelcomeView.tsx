// Welcome view (Wave 1 P0-D), shown while no repository is open: IntelliJ-flavored quick start
// actions and the recent repositories list. `Clone` / `Init` are placeholder entries for later waves.

import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { RecentRepo } from '../types/generated';

export interface WelcomeViewProps {
  recent: RecentRepo[];
  onPick: () => void;
  onOpen: (root: string) => void;
  onPlaceholder: (action: string) => void;
}

export function WelcomeView({ recent, onPick, onOpen, onPlaceholder }: WelcomeViewProps) {
  return (
    <div class="welcome">
      <div class="welcome-hero">
        <div class="welcome-logo">{t('Rebased')}</div>
        <div class="welcome-subtitle">{t('A native Git workbench')}</div>
        <div class="welcome-actions">
          <button class="welcome-action" onClick={onPick}>
            <Icon name="general/open" size={20} />
            <span>{t('Open Repository…')}</span>
          </button>
          <button class="welcome-action" onClick={() => onPlaceholder(t('Clone from VCS…'))}>
            <Icon name="general/download" size={20} />
            <span>{t('Clone from VCS…')}</span>
          </button>
          <button class="welcome-action" onClick={() => onPlaceholder(t('Create New Repository…'))}>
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
          recent.map(r => (
            <div key={r.root} class="welcome-recent-item" onClick={() => onOpen(r.root)}>
              <Icon name="nodes/folder" size={20} />
              <div>
                <div class="name">{r.name}</div>
                <div class="path mono">{r.root}</div>
              </div>
            </div>
          ))
        )}
      </div>
    </div>
  );
}
