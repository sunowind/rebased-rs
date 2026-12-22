import { deferred } from '../../test/rpcMock';
// Settings dialog of the shell (web/src/shell/SettingsModal.tsx): the fields seeded from the current
// settings (or the defaults), the partial `AppSettings` payload of Save, the custom editor / terminal
// command rows, the console line limit validation, and the failure / Cancel paths.

import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { setLocale } from '../../lib/l10n';
import type { AppSettings } from '../../types/bindings';
import { SettingsModal } from '../SettingsModal';

const appSettings = (patch: Partial<AppSettings> = {}): AppSettings => ({
  gitPath: null,
  themeMode: 'auto',
  consoleLineLimit: 1000,
  externalEditor: 'auto',
  customEditorCommand: null,
  externalTerminal: 'auto',
  customTerminalCommand: null,
  ...patch,
});

const renderModal = (
  settings: AppSettings | null = appSettings(),
  onSave = vi.fn(async (_partial: Partial<AppSettings>) => true),
) => {
  const close = vi.fn();
  render(<SettingsModal settings={settings} onSave={onSave} close={close} />);
  return { onSave, close };
};

const gitPath = () => screen.getByLabelText('Git executable path') as HTMLInputElement;
const lineLimit = () => screen.getByLabelText('Console line limit') as HTMLInputElement;
const saveButton = () => screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;

afterEach(() => {
  cleanup();
});

describe('SettingsModal', () => {
  it('seeds the fields from the current settings', () => {
    renderModal(appSettings({ gitPath: '/usr/local/bin/git', themeMode: 'dark', consoleLineLimit: 5000 }));
    expect(gitPath().value).toBe('/usr/local/bin/git');
    expect(lineLimit().value).toBe('5000');
    expect((screen.getByRole('radio', { name: 'Dark' }) as HTMLInputElement).checked).toBe(true);
    expect((screen.getByRole('radio', { name: 'Auto (follow system)' }) as HTMLInputElement).checked).toBe(false);
  });

  it('groups appearance, Git and Console, and external tools by their visible headings', () => {
    renderModal();
    const appearance = within(screen.getByRole('region', { name: 'Appearance' }));
    expect(appearance.getByRole('radiogroup', { name: 'Theme' })).toBeTruthy();
    const git = within(screen.getByRole('region', { name: 'Git and Console' }));
    expect(git.getByLabelText('Git executable path')).toBeTruthy();
    expect(git.getByLabelText('Console line limit')).toBeTruthy();
    const tools = within(screen.getByRole('region', { name: 'External Tools' }));
    expect(tools.getByLabelText('External editor')).toBeTruthy();
    expect(tools.getByLabelText('External terminal')).toBeTruthy();
  });

  it('falls back to the defaults when no settings are loaded yet', () => {
    renderModal(null);
    expect(gitPath().value).toBe('');
    expect(gitPath().placeholder).toBe('Auto-detected');
    expect(lineLimit().value).toBe('1000');
    expect((screen.getByRole('radio', { name: 'Auto (follow system)' }) as HTMLInputElement).checked).toBe(true);
  });

  it('saves the edited settings as a partial payload and closes on success', async () => {
    const { onSave, close } = renderModal();
    fireEvent.input(gitPath(), { target: { value: ' /opt/homebrew/bin/git ' } });
    fireEvent.click(screen.getByRole('radio', { name: 'Light' }));
    fireEvent.input(lineLimit(), { target: { value: '250' } });
    fireEvent.change(screen.getByLabelText('External editor'), { target: { value: 'zed' } });
    fireEvent.change(screen.getByLabelText('External terminal'), { target: { value: 'ghostty' } });

    fireEvent.click(saveButton());
    await waitFor(() =>
      expect(onSave).toHaveBeenCalledWith({
        gitPath: '/opt/homebrew/bin/git',
        themeMode: 'light',
        consoleLineLimit: 250,
        externalEditor: 'zed',
        customEditorCommand: null,
        externalTerminal: 'ghostty',
        customTerminalCommand: null,
      }),
    );
    await waitFor(() => expect(close).toHaveBeenCalled());
  });

  it('clears the git path and the custom commands when the fields are emptied', async () => {
    const { onSave } = renderModal(
      appSettings({
        gitPath: '/git',
        externalEditor: 'custom',
        customEditorCommand: 'code',
        externalTerminal: 'custom',
        customTerminalCommand: 'ghostty',
      }),
    );
    const command = screen.getByLabelText('Editor command');
    fireEvent.input(command, { target: { value: '   ' } });
    fireEvent.input(gitPath(), { target: { value: '   ' } });
    fireEvent.click(saveButton());
    await waitFor(() => expect(onSave).toHaveBeenCalled());
    expect(onSave.mock.calls[0][0]).toMatchObject({
      gitPath: null,
      customEditorCommand: null,
      externalTerminal: 'custom',
      customTerminalCommand: 'ghostty',
    });
  });

  it('reveals the custom command rows only for the Custom choices', () => {
    renderModal();
    expect(screen.queryByLabelText('Editor command')).toBeNull();
    expect(screen.queryByLabelText('Terminal command')).toBeNull();
    fireEvent.change(screen.getByLabelText('External editor'), { target: { value: 'custom' } });
    expect(screen.getByLabelText('Editor command')).toBeTruthy();
    fireEvent.change(screen.getByLabelText('External terminal'), { target: { value: 'custom' } });
    expect(screen.getByLabelText('Terminal command')).toBeTruthy();
    // The editor command field is prefilled from the settings when present.
    fireEvent.input(document.querySelector<HTMLInputElement>('#settings-editor-command')!, {
      target: { value: 'code --goto {path}:{line}' },
    });
    fireEvent.change(screen.getByLabelText('External editor'), { target: { value: 'vscode' } });
    expect(document.querySelector('#settings-editor-command')).toBeNull();
  });

  it.each([
    ['A32', 'External editor', 'externalEditor', 'auto', 'Auto (VS Code / Zed / Cursor)', 'editor'],
    ['A33', 'External editor', 'externalEditor', 'vscode', 'VS Code', 'editor'],
    ['A34', 'External editor', 'externalEditor', 'zed', 'Zed', 'editor'],
    ['A35', 'External editor', 'externalEditor', 'cursor', 'Cursor', 'editor'],
    ['A38', 'External terminal', 'externalTerminal', 'auto', 'Auto (Herdr / Ghostty / iTerm2 / Terminal)', 'terminal'],
    ['A39', 'External terminal', 'externalTerminal', 'herdr', 'Herdr', 'terminal'],
    ['A40', 'External terminal', 'externalTerminal', 'ghostty', 'Ghostty', 'terminal'],
    ['A41', 'External terminal', 'externalTerminal', 'iterm2', 'iTerm2', 'terminal'],
    ['A42', 'External terminal', 'externalTerminal', 'terminal', 'Terminal', 'terminal'],
  ] as const)('%s sends and reopens the selected %s value', async (_case, field, key, value, label, customKind) => {
    const saved = vi.fn(async (_partial: Partial<AppSettings>) => true);
    const original = appSettings({
      externalEditor: 'custom',
      customEditorCommand: 'fixture editor',
      externalTerminal: 'custom',
      customTerminalCommand: 'fixture terminal',
    });
    const { close } = renderModal(original, saved);
    const select = () => screen.getByLabelText(field) as HTMLSelectElement;
    const command = () => document.querySelector('#settings-' + customKind + '-command');
    expect(select().value).toBe('custom');
    expect(command()).not.toBeNull();
    expect((within(select()).getByRole('option', { name: label }) as HTMLOptionElement).value).toBe(value);
    fireEvent.change(select(), { target: { value } });
    expect(command()).toBeNull();
    fireEvent.click(saveButton());
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(saved).toHaveBeenCalledExactlyOnceWith({ ...original, [key]: value });
    cleanup();
    renderModal({ ...original, ...saved.mock.calls[0][0] });
    expect(select().value).toBe(value);
    expect(command()).toBeNull();
    fireEvent.change(select(), { target: { value: 'custom' } });
    expect((command() as HTMLInputElement)?.value).toBe('fixture ' + customKind);
  });

  it('A36/A43 saves and reopens both custom command templates without swapping them', async () => {
    const { close, onSave } = renderModal();
    const editor = () => document.querySelector<HTMLInputElement>('#settings-editor-command');
    const terminal = () => document.querySelector<HTMLInputElement>('#settings-terminal-command');
    const editorValue = 'fixture-editor --goto "{path}:{line}"';
    const terminalValue = 'fixture-terminal --cwd "{dir}"';
    expect(editor()).toBeNull();
    expect(terminal()).toBeNull();
    fireEvent.change(screen.getByLabelText('External editor'), { target: { value: 'custom' } });
    fireEvent.input(editor()!, { target: { value: ' ' + editorValue + ' ' } });
    expect(terminal()).toBeNull();
    fireEvent.change(screen.getByLabelText('External terminal'), { target: { value: 'custom' } });
    fireEvent.input(terminal()!, { target: { value: ' ' + terminalValue + ' ' } });
    fireEvent.click(saveButton());
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(onSave).toHaveBeenCalledExactlyOnceWith(
      appSettings({
        externalEditor: 'custom',
        externalTerminal: 'custom',
        customEditorCommand: editorValue,
        customTerminalCommand: terminalValue,
      }),
    );
    cleanup();
    renderModal(appSettings(onSave.mock.calls[0][0]));
    expect((screen.getByLabelText('External editor') as HTMLSelectElement).value).toBe('custom');
    expect((screen.getByLabelText('External terminal') as HTMLSelectElement).value).toBe('custom');
    expect(editor()?.value).toBe(editorValue);
    expect(terminal()?.value).toBe(terminalValue);
    fireEvent.change(screen.getByLabelText('External terminal'), { target: { value: 'auto' } });
    expect(terminal()).toBeNull();
    expect(editor()?.value).toBe(editorValue);
  });

  it.each(['', '0', '-1', '1.5', '4294967296'])('A31 refuses the out-of-range console line limit %j', async (value) => {
    const { onSave } = renderModal();
    fireEvent.input(lineLimit(), { target: { value } });
    expect(screen.getByRole('alert').textContent).toBe(
      value === '4294967296'
        ? 'Console line limit cannot exceed 4294967295'
        : 'Console line limit must be a positive integer',
    );
    expect(saveButton().disabled).toBe(true);
    expect(lineLimit().getAttribute('aria-invalid')).toBe('true');
    expect(lineLimit().nextElementSibling).toBe(screen.getByRole('alert'));
    expect(lineLimit().getAttribute('aria-describedby')).toBe(screen.getByRole('alert').id);

    fireEvent.click(saveButton());
    expect(onSave).not.toHaveBeenCalled();

    fireEvent.input(lineLimit(), { target: { value: '12' } });
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
    expect(saveButton().disabled).toBe(false);
  });

  it('stays open and re-enables Save when the host refuses the update', async () => {
    const onSave = vi.fn(async () => false);
    const { close } = renderModal(appSettings(), onSave);
    fireEvent.click(saveButton());
    await waitFor(() => expect(onSave).toHaveBeenCalled());
    await waitFor(() => expect(saveButton().disabled).toBe(false));
    expect(close).not.toHaveBeenCalled();
  });

  it.each([false, true])('deduplicates pending Save with metaKey=%s and allows retry', async (metaKey) => {
    const pending = deferred<boolean>();
    const onSave = vi.fn().mockReturnValueOnce(pending.promise).mockResolvedValueOnce(true);
    const { close } = renderModal(appSettings(), onSave);
    const save = saveButton();
    fireEvent.keyDown(gitPath(), { key: 'Enter', metaKey });
    fireEvent.keyDown(gitPath(), { key: 'Enter', metaKey });
    fireEvent.click(save);
    expect(onSave).toHaveBeenCalledTimes(1);
    pending.resolve(false);
    await waitFor(() => expect(saveButton().disabled).toBe(false));
    expect(close).not.toHaveBeenCalled();
    fireEvent.keyDown(gitPath(), { key: 'Enter', metaKey });
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(onSave).toHaveBeenCalledTimes(2);
  });

  it('saves on Enter outside of the buttons and cancels with Close', async () => {
    const { onSave, close } = renderModal();
    fireEvent.keyDown(document.querySelector('.settings-modal')!, { key: 'Enter' });
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    // A successful save closes the dialog; Esc is left to the modal host.
    await waitFor(() => expect(close).toHaveBeenCalledTimes(1));

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(close).toHaveBeenCalledTimes(2);
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(close).toHaveBeenCalledTimes(3);
  });

  it('seeds Language from locale, discards changes on Cancel, and applies on Save without touching AppSettings', async () => {
    const onSave = vi.fn(async (_partial: Partial<AppSettings>) => true);
    const onLocaleChange = vi.fn();
    const close = vi.fn();
    render(
      <SettingsModal
        settings={appSettings()}
        locale="en"
        onLocaleChange={onLocaleChange}
        onSave={onSave}
        close={close}
      />,
    );
    const language = within(screen.getByRole('radiogroup', { name: 'Language' }));
    expect((language.getByRole('radio', { name: 'English' }) as HTMLInputElement).checked).toBe(true);
    expect(screen.getByText(/Native macOS menu bar items remain in English/)).toBeTruthy();

    fireEvent.click(language.getByRole('radio', { name: 'Simplified Chinese' }));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onLocaleChange).not.toHaveBeenCalled();

    cleanup();
    render(
      <SettingsModal
        settings={appSettings()}
        locale="en"
        onLocaleChange={onLocaleChange}
        onSave={onSave}
        close={close}
      />,
    );
    const reopened = within(screen.getByRole('radiogroup', { name: 'Language' }));
    fireEvent.click(reopened.getByRole('radio', { name: 'Simplified Chinese' }));
    fireEvent.click(saveButton());
    await waitFor(() => expect(onLocaleChange).toHaveBeenCalledExactlyOnceWith('zh-cn'));
    expect(onSave.mock.calls[0]?.[0]).not.toHaveProperty('locale');
  });

  it('updates editor and terminal option labels after switching locale to zh-cn', async () => {
    const zh = (await import('../../../l10n/bundle.l10n.zh-cn.json')).default;
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => ({ ok: true, json: async () => zh })),
    );
    await setLocale('zh-cn');
    try {
      renderModal();
      expect(screen.getByRole('option', { name: zh['Terminal'] })).toBeTruthy();
      expect(screen.getByRole('option', { name: zh['Auto (VS Code / Zed / Cursor)'] })).toBeTruthy();
    } finally {
      await setLocale('en');
      vi.unstubAllGlobals();
    }
  });

  it('does not apply Language when Save fails', async () => {
    const onSave = vi.fn(async () => false);
    const onLocaleChange = vi.fn();
    render(
      <SettingsModal
        settings={appSettings()}
        locale="en"
        onLocaleChange={onLocaleChange}
        onSave={onSave}
        close={vi.fn()}
      />,
    );
    const language = within(screen.getByRole('radiogroup', { name: 'Language' }));
    fireEvent.click(language.getByRole('radio', { name: 'Simplified Chinese' }));
    fireEvent.click(saveButton());
    await waitFor(() => expect(onSave).toHaveBeenCalledOnce());
    expect(onLocaleChange).not.toHaveBeenCalled();
  });
});
