// Settings dialog (Wave 1 P0-D): edits `AppSettings` (docs/CONTRACTS.md §4) and saves it with
// `app.updateSettings`. Renders inside the shell's ModalHost.

import { useRef, useState } from 'preact/hooks';
import { Button, Radio } from '../lib/components';
import { Icon } from '../lib/icons';
import { type Locale, t } from '../lib/l10n';
import type { AppSettings, ExternalEditor, ExternalTerminal, ThemeMode } from '../types/bindings';
import './settingsLayout.css';

const DEFAULT_SETTINGS: AppSettings = {
  gitPath: null,
  themeMode: 'auto',
  consoleLineLimit: 1000,
  externalEditor: 'auto',
  customEditorCommand: null,
  externalTerminal: 'auto',
  customTerminalCommand: null,
};

/** Editor / terminal choices of the two external tool selects, in menu order (evaluated per render for l10n). */
const editorOptions = (): { value: ExternalEditor; label: string }[] => [
  { value: 'auto', label: t('Auto (VS Code / Zed / Cursor)') },
  { value: 'vscode', label: t('VS Code') },
  { value: 'zed', label: t('Zed') },
  { value: 'cursor', label: t('Cursor') },
  { value: 'custom', label: t('Custom') },
];

const terminalOptions = (): { value: ExternalTerminal; label: string }[] => [
  { value: 'auto', label: t('Auto (Herdr / Ghostty / iTerm2 / Terminal)') },
  { value: 'herdr', label: t('Herdr') },
  { value: 'ghostty', label: t('Ghostty') },
  { value: 'iterm2', label: t('iTerm2') },
  { value: 'terminal', label: t('Terminal') },
  { value: 'custom', label: t('Custom') },
];

export interface SettingsModalProps {
  settings: AppSettings | null;
  /** Currently selected UI language (`shell.locale`). */
  locale?: Locale;
  /** Applied only after Save succeeds so Cancel discards language changes. */
  onLocaleChange?: (locale: Locale) => void;
  /** Saves the partial settings; resolves to true on success (errors are toasted by the caller). */
  onSave: (partial: Partial<AppSettings>) => Promise<boolean>;
  close: () => void;
}

export function SettingsModal({ settings, locale = 'system', onLocaleChange, onSave, close }: SettingsModalProps) {
  const current = settings ?? DEFAULT_SETTINGS;
  const [gitPath, setGitPath] = useState(current.gitPath ?? '');
  const [themeMode, setThemeMode] = useState<ThemeMode>(current.themeMode);
  const [selectedLocale, setSelectedLocale] = useState<Locale>(locale);
  const [limit, setLimit] = useState(String(current.consoleLineLimit));
  const [editor, setEditor] = useState<ExternalEditor>(current.externalEditor ?? 'auto');
  const [editorCommand, setEditorCommand] = useState(current.customEditorCommand ?? '');
  const [terminal, setTerminal] = useState<ExternalTerminal>(current.externalTerminal ?? 'auto');
  const [terminalCommand, setTerminalCommand] = useState(current.customTerminalCommand ?? '');
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);

  const parsed = Number.parseInt(limit, 10);
  const exceedsHostLimit = parsed > 0xffff_ffff; // AppSettings.consoleLineLimit is a u32.
  const limitValid = /^\d+$/.test(limit.trim()) && Number.isSafeInteger(parsed) && parsed > 0 && !exceedsHostLimit;

  const save = async () => {
    if (!limitValid || savingRef.current) return;
    const partial: Partial<AppSettings> = {
      gitPath: gitPath.trim() === '' ? null : gitPath.trim(),
      themeMode,
      consoleLineLimit: parsed,
      externalEditor: editor,
      customEditorCommand: editorCommand.trim() === '' ? null : editorCommand.trim(),
      externalTerminal: terminal,
      customTerminalCommand: terminalCommand.trim() === '' ? null : terminalCommand.trim(),
    };
    savingRef.current = true;
    setSaving(true);
    try {
      if (await onSave(partial)) {
        if (selectedLocale !== locale) onLocaleChange?.(selectedLocale);
        close();
      }
    } finally {
      savingRef.current = false;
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
        <section class="settings-section" aria-labelledby="settings-section-appearance">
          <h2 id="settings-section-appearance" class="settings-section-heading">
            {t('Appearance')}
          </h2>
          <div class="form-row">
            <span id="settings-theme-label" class="settings-row-label">
              {t('Theme')}
            </span>
            <div class="form-controls" role="radiogroup" aria-labelledby="settings-theme-label">
              <Radio
                name="settings-theme"
                checked={themeMode === 'auto'}
                onChange={() => setThemeMode('auto')}
                label={t('Auto (follow system)')}
              />
              <Radio
                name="settings-theme"
                checked={themeMode === 'light'}
                onChange={() => setThemeMode('light')}
                label={t('Light')}
              />
              <Radio
                name="settings-theme"
                checked={themeMode === 'dark'}
                onChange={() => setThemeMode('dark')}
                label={t('Dark')}
              />
            </div>
          </div>
          <div class="form-row">
            <span id="settings-language-label" class="settings-row-label">
              {t('Language')}
            </span>
            <div class="settings-field-stack">
              <div class="form-controls" role="radiogroup" aria-labelledby="settings-language-label">
                <Radio
                  name="settings-language"
                  checked={selectedLocale === 'system'}
                  onChange={() => setSelectedLocale('system')}
                  label={t('Follow system')}
                />
                <Radio
                  name="settings-language"
                  checked={selectedLocale === 'en'}
                  onChange={() => setSelectedLocale('en')}
                  label={t('English')}
                />
                <Radio
                  name="settings-language"
                  checked={selectedLocale === 'zh-cn'}
                  onChange={() => setSelectedLocale('zh-cn')}
                  label={t('Simplified Chinese')}
                />
              </div>
              <span class="settings-row-note">
                {t('Applies immediately to the workspace. Native macOS menu bar items remain in English.')}
              </span>
            </div>
          </div>
        </section>
        <section class="settings-section" aria-labelledby="settings-section-git">
          <h2 id="settings-section-git" class="settings-section-heading">
            {t('Git and Console')}
          </h2>
          <div class="form-row">
            <label for="settings-git-path">{t('Git executable path')}</label>
            <input
              id="settings-git-path"
              data-dialog-initial-focus
              class="text-field"
              placeholder={t('Auto-detected')}
              value={gitPath}
              onInput={(e) => setGitPath((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
          <div class="form-row">
            <label for="settings-line-limit">{t('Console line limit')}</label>
            <div class="settings-field-stack">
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
                onInput={(e) => setLimit((e.currentTarget as HTMLInputElement).value)}
              />
              {!limitValid && (
                <span id="settings-line-limit-error" class="form-error" role="alert">
                  {exceedsHostLimit
                    ? t('Console line limit cannot exceed 4294967295')
                    : t('Console line limit must be a positive integer')}
                </span>
              )}
            </div>
          </div>
        </section>
        <section class="settings-section" aria-labelledby="settings-section-tools">
          <h2 id="settings-section-tools" class="settings-section-heading">
            {t('External Tools')}
          </h2>
          <div class="form-row">
            <label for="settings-external-editor">{t('External editor')}</label>
            <select
              id="settings-external-editor"
              class="text-field select-field"
              value={editor}
              onChange={(e) => setEditor((e.currentTarget as HTMLSelectElement).value as ExternalEditor)}
            >
              {editorOptions().map((o) => (
                <option value={o.value}>{o.label}</option>
              ))}
            </select>
          </div>
          {editor === 'custom' && (
            <div class="form-row">
              <label for="settings-editor-command">{t('Editor command')}</label>
              <input
                id="settings-editor-command"
                class="text-field ui-mono"
                placeholder="code --goto {path}:{line}"
                value={editorCommand}
                onInput={(e) => setEditorCommand((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          )}
          <div class="form-row">
            <label for="settings-external-terminal">{t('External terminal')}</label>
            <select
              id="settings-external-terminal"
              class="text-field select-field"
              value={terminal}
              onChange={(e) => setTerminal((e.currentTarget as HTMLSelectElement).value as ExternalTerminal)}
            >
              {terminalOptions().map((o) => (
                <option value={o.value}>{o.label}</option>
              ))}
            </select>
          </div>
          {terminal === 'custom' && (
            <div class="form-row">
              <label for="settings-terminal-command">{t('Terminal command')}</label>
              <input
                id="settings-terminal-command"
                class="text-field ui-mono"
                placeholder="ghostty --working-directory={dir}"
                value={terminalCommand}
                onInput={(e) => setTerminalCommand((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          )}
        </section>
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
