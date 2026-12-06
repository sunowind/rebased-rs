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

  const parsed = Number.parseInt(limit, 10);
  const limitValid = /^\d+$/.test(limit.trim()) && Number.isSafeInteger(parsed) && parsed > 0;

  const save = async () => {
    if (!limitValid) return;
    const partial: Partial<AppSettings> = {
      gitPath: gitPath.trim() === '' ? null : gitPath.trim(),
      themeMode,
      consoleLineLimit: parsed,
    };
    setSaving(true);
    try {
      if (await onSave(partial)) close();
    } finally {
      setSaving(false);
    }
  };

  // Enter / Cmd+Enter save the dialog, like the IntelliJ settings dialog; Esc is the ModalHost's.
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key !== 'Enter' || e.shiftKey || e.altKey) return;
    // Buttons handle Enter themselves (Cancel must not turn into Save).
    if ((e.target as HTMLElement | null)?.closest?.('button')) return;
    e.preventDefault();
    void save();
  };

  return (
    <div class="settings-modal" onKeyDown={onKeyDown}>
      <div class="modal-header">
        <span>{t('Settings')}</span>
        <span class="spacer" />
        <button type="button" class="modal-close" aria-label={t('Close')} data-tip={t('Close')} onClick={close}>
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
            onInput={e => setGitPath((e.currentTarget as HTMLInputElement).value)}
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
            type="number"
            min={1}
            step={1}
            inputMode="numeric"
            value={limit}
            aria-invalid={!limitValid}
            aria-describedby={limitValid ? undefined : 'settings-line-limit-error'}
            onInput={e => setLimit((e.currentTarget as HTMLInputElement).value)}
          />
          {!limitValid && (
            <span id="settings-line-limit-error" class="form-error" role="alert">
              {t('Console line limit must be a positive integer')}
            </span>
          )}
        </div>
      </div>
      <div class="modal-footer">
        <Button onClick={close} disabled={saving}>
          {t('Cancel')}
        </Button>
        <Button primary onClick={() => void save()} disabled={saving || !limitValid}>
          {saving ? t('Saving…') : t('Save')}
        </Button>
      </div>
    </div>
  );
}
