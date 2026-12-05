// Settings dialog (Wave 1 P0-D): edits `AppSettings` (docs/CONTRACTS.md §4) and saves it with
// `app.updateSettings`. Renders inside the shell's ModalHost.

import { useState } from 'preact/hooks';
import { Button, Radio } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { AppSettings, ThemeMode } from '../types/generated';

const DEFAULT_SETTINGS: AppSettings = { gitPath: null, themeMode: 'auto', consoleLineLimit: 1000 };

export interface SettingsModalProps {
  settings: AppSettings | null;
  /** Saves the partial settings; resolves to true on success (errors are toasted by the caller). */
  onSave: (partial: Partial<AppSettings>) => Promise<boolean>;
  close: () => void;
}

export function SettingsModal({ settings, onSave, close }: SettingsModalProps) {
  const current = settings ?? DEFAULT_SETTINGS;
  const [gitPath, setGitPath] = useState(current.gitPath ?? '');
  const [themeMode, setThemeMode] = useState<ThemeMode>(current.themeMode);
  const [limit, setLimit] = useState(String(current.consoleLineLimit));
  const [saving, setSaving] = useState(false);

  const save = async () => {
    const parsed = parseInt(limit, 10);
    const partial: Partial<AppSettings> = {
      gitPath: gitPath.trim() === '' ? null : gitPath.trim(),
      themeMode,
      consoleLineLimit: Number.isFinite(parsed) && parsed > 0 ? parsed : current.consoleLineLimit,
    };
    setSaving(true);
    try {
      if (await onSave(partial)) close();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div class="settings-modal">
      <div class="modal-header">
        <span>{t('Settings…')}</span>
        <span class="spacer" />
        <button class="modal-close" onClick={close}>
          <Icon name="general/closeSmall" size={14} />
        </button>
      </div>
      <div class="modal-body">
        <div class="form-row">
          <label for="settings-git-path">{t('Git executable path')}</label>
          <input
            id="settings-git-path"
            class="text-field"
            placeholder={t('Auto-detected')}
            value={gitPath}
            onChange={e => setGitPath((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
        <div class="form-row">
          <label>{t('Theme')}</label>
          <div class="form-controls">
            <Radio name="settings-theme" checked={themeMode === 'auto'} onChange={() => setThemeMode('auto')} label={t('Auto (follow system)')} />
            <Radio name="settings-theme" checked={themeMode === 'light'} onChange={() => setThemeMode('light')} label={t('Light')} />
            <Radio name="settings-theme" checked={themeMode === 'dark'} onChange={() => setThemeMode('dark')} label={t('Dark')} />
          </div>
        </div>
        <div class="form-row">
          <label for="settings-line-limit">{t('Console line limit')}</label>
          <input
            id="settings-line-limit"
            class="text-field narrow"
            value={limit}
            onChange={e => setLimit((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
      </div>
      <div class="modal-footer">
        <Button onClick={close} disabled={saving}>
          {t('Cancel')}
        </Button>
        <Button primary onClick={() => void save()} disabled={saving}>
          {t('Save')}
        </Button>
      </div>
    </div>
  );
}
