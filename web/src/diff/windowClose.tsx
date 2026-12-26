import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { t } from '../lib/l10n';
import { errorText } from '../preview/format';

type Save = () => Promise<boolean>;

/** Both Escape and macOS's native close button consult the same live editor state. */
export function useDiffWindowClose(enabled: boolean, path: string | undefined) {
  const dirty = useRef(false);
  const save = useRef<Save | null>(null);
  const closing = useRef(false);
  const saving = useRef(false);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string>();
  const prompt = useRef<HTMLDialogElement>(null);

  const onDirtyChange = useCallback((value: boolean) => {
    dirty.current = value;
  }, []);
  const onRegisterSave = useCallback((value: Save | null) => {
    save.current = value;
  }, []);
  const onError = useCallback((error: unknown) => {
    setFailure(errorText(error));
  }, []);
  const closeApprovedWindow = useCallback(() => {
    if (!enabled || closing.current) return;
    closing.current = true;
    // This guard has already approved the close. Destroy directly using the existing Tauri
    // capability; close() requires a separate permission and would run the guard again.
    void getCurrentWindow()
      .destroy()
      .catch((error) => {
        closing.current = false;
        onError(error);
      });
  }, [enabled, onError]);

  const requestClose = useCallback(() => {
    if (!enabled || closing.current || saving.current) return;
    if (dirty.current) setConfirming(true);
    else closeApprovedWindow();
  }, [enabled, closeApprovedWindow]);

  useEffect(() => {
    if (!enabled) return;
    let live = true;
    let unlisten: (() => void) | undefined;
    void getCurrentWindow()
      .onCloseRequested((event) => {
        if (closing.current || !dirty.current) return;
        event.preventDefault();
        requestClose();
      })
      .then((off) => {
        if (live) unlisten = off;
        else off();
      })
      .catch((error) => {
        if (live) onError(error);
      });
    return () => {
      live = false;
      unlisten?.();
    };
  }, [enabled, onError, requestClose]);

  useEffect(() => {
    if (!enabled) return;
    const onKey = (event: KeyboardEvent) => {
      if (
        event.key !== 'Escape' ||
        event.defaultPrevented ||
        prompt.current?.open ||
        document.querySelector('.ui-popup')
      )
        return;
      event.preventDefault();
      requestClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [enabled, requestClose]);

  useLayoutEffect(() => {
    if (!confirming || !prompt.current) return;
    const dialog = prompt.current;
    dialog.showModal();
    return () => {
      if (dialog.open) dialog.close();
    };
  }, [confirming]);

  const cancel = () => {
    if (!saving.current) setConfirming(false);
  };
  const discard = () => {
    if (saving.current) return;
    setConfirming(false);
    closeApprovedWindow();
  };
  const saveAndClose = async () => {
    if (saving.current) return;
    saving.current = true;
    setBusy(true);
    setFailure(undefined);
    try {
      // FileViewer also checks for edits made while the write was in flight.
      if (save.current && (await save.current()) && !dirty.current) closeApprovedWindow();
    } catch (error) {
      onError(error);
    } finally {
      saving.current = false;
      setBusy(false);
      // A failed/conflicted write leaves FileViewer mounted. Dismiss the prompt to expose the
      // editor's conflict notice and its recovery actions instead of trapping it behind the modal.
      setConfirming(false);
    }
  };

  return {
    onDirtyChange,
    onRegisterSave,
    onError,
    notice: failure ? (
      <div class="diff-close-notice" role="alert">
        <span>
          {t('Error')}: {failure}
        </span>
        <button type="button" class="ui-btn" onClick={() => setFailure(undefined)}>
          {t('Dismiss')}
        </button>
      </div>
    ) : null,
    confirmation: confirming ? (
      <dialog
        class="diff-close-confirm"
        ref={prompt}
        aria-labelledby="diff-close-title"
        onCancel={(event) => {
          event.preventDefault();
          cancel();
        }}
      >
        <h2 id="diff-close-title">{t('Unsaved changes in {0}', path ?? '')}</h2>
        <p>{t('The editor has changes that are not saved to disk yet.')}</p>
        <div class="diff-close-actions">
          <button type="button" class="ui-btn" autofocus disabled={busy} onClick={cancel}>
            {t('Cancel')}
          </button>
          <button type="button" class="ui-btn" disabled={busy} onClick={discard}>
            {t('Discard & Close')}
          </button>
          <button type="button" class="ui-btn primary" disabled={busy} onClick={() => void saveAndClose()}>
            {t('Save and Close')}
          </button>
        </div>
      </dialog>
    ) : null,
  };
}
