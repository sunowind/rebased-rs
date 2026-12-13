// Health warning banner for active repository watch / refresh failures.

import { t } from '../lib/l10n';
import type { RepoSummary } from '../types/bindings';

export interface RepoHealthBannerProps {
  repo: Pick<RepoSummary, 'root' | 'watchError' | 'refreshError'>;
  onRefresh: (root: string) => void;
}

export function RepoHealthBanner({ repo, onRefresh }: RepoHealthBannerProps) {
  if (!repo.watchError && !repo.refreshError) return null;
  return (
    <div class="shell-health-warning" role="alert">
      {repo.watchError
        ? t('File watching failed. Repository status may be out of date; reopen the repository to restart watching.')
        : t('Repository refresh failed. Displayed status may be out of date.')}{' '}
      <button type="button" onClick={() => onRefresh(repo.root)}>
        {t('Refresh')}
      </button>
    </div>
  );
}
