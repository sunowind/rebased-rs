// Entry point of the standalone merge window (merge.html, Wave 5 P4-C). The host opens this
// window with `?session=<sessionId>` and the view talks to it over the scoped RPC bridge
// (`merge:<sessionId>`): `getInit` at boot, the debounced `progress` checkpoints, `compare` /
// `saveSettings` and — per docs/CONTRACTS.md §6 — the `merge:closeRequested`
// -> `flushAndClose` close handshake, which flushes the current result lines / states /
// contentModified before the host destroys the window.
//
// Migrated from vendor `src/webview/merge/main.tsx` (Apache-2.0). Differences to the reference:
// the merge algorithm is the synchronous `rebased-merge-wasm` module (see ./wasmBridge.ts), the
// "ask" confirmations are a local modal instead of a host dialog, and clipboard cut/copy/paste go
// through the Tauri clipboard plugin — the VS Code webview key-forwarding workarounds are gone.
//
// `/merge.html?mock=1` boots the built-in UI sandbox (web/src/dev/mockTauri.ts) and, without a
// `session` parameter, falls back to the mock session. The sandbox must install *before* `lib/rpc.ts`
// is evaluated (it captures `inTauriShell` at module-evaluation time), so it and the RPC surface are
// loaded dynamically after the optional install. `import.meta.env.DEV` folds to `false` in the
// production build, which drops the sandbox (and its fixtures) from web/dist.
import { readText as readClipboardText, writeText as writeClipboardText } from '@tauri-apps/plugin-clipboard-manager';
import { render } from 'preact';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import '../lib/base.css';
import './merge.css';
import { ActionButton, Button, Separator, Spacer, Toolbar } from '../lib/components';
import { Icon } from '../lib/icons';
import { type Language, type Locale, getLanguage, onLocaleChange, setLocale, t } from '../lib/l10n';
import { anchorAt, type MenuEntry, showMenu } from '../lib/menu';
import { applyTheme, onThemeChange, theme } from '../lib/theme';
import type {
  CompareMode,
  MergeEditorInit,
  MergeEditorSnapshot,
  MergeResult,
  MergeSettings,
  TitlePart,
} from '../types/bindings';
import { iterativeUnprocessedMessage, MergeController, type Pane, statusText, unprocessedMessage } from './controller';
import { initMergeWasm } from './wasmBridge';

/** Dev sandbox (`?mock=1`): the session the window opens without a `?session=` parameter. */
let mockSessionId: string | undefined;

if (import.meta.env.DEV) {
  const mock = await import('../dev/mockTauri');
  if (mock.installMockTauriIfRequested()) mockSessionId = mock.MOCK_MERGE_SESSION_ID;
}

const { commands, events, listenEvent, inTauriShell, persisted } = await import('../lib/rpc');

function titlePlainText(parts: TitlePart[]): string {
  return parts.map((p) => p.text).join('');
}

function Title({ parts }: { parts: TitlePart[] }) {
  return (
    <span class="mg-title-text">
      {parts.map((p, i) => (p.bold ? <b key={i}>{p.text}</b> : <span key={i}>{p.text}</span>))}
    </span>
  );
}

interface Ask {
  title: string;
  message: string;
  yes: string;
  no: string;
  icon?: 'warning' | 'question';
}

export function MergeApp({ init, winId }: { init: MergeEditorInit; winId: string }) {
  const editorVersion = useRef(init.editorVersion);
  const ctl = useRef<MergeController>();
  if (!ctl.current) ctl.current = new MergeController(init, init.settings, theme.dark);
  const c = ctl.current;
  const [appliedLang, setAppliedLang] = useState<Language>(() => getLanguage());
  const [, setTick] = useState(0);
  const [settings, setSettings] = useState<MergeSettings>(init.settings);
  const [balloon, setBalloon] = useState(false);
  const [ask, setAsk] = useState<{ a: Ask; answer: (v: boolean) => void } | undefined>();
  const hosts = {
    left: useRef<HTMLDivElement>(null),
    result: useRef<HTMLDivElement>(null),
    right: useRef<HTMLDivElement>(null),
  };
  const d1 = useRef<SVGSVGElement>(null);
  const d2 = useRef<SVGSVGElement>(null);
  const askRef = useRef<HTMLDivElement>(null);
  const prevFocusRef = useRef<HTMLElement | null>(null);
  const wasDone = useRef(false);
  const finished = useRef(false);

  const [saveError, setSaveError] = useState<string>();
  const [actionError, setActionError] = useState<string>();
  const pendingProgress = useRef(Promise.resolve<unknown>(undefined));
  const confirming = useRef(false);
  const startClose = () => {
    if (finished.current || changingIgnore.current || confirming.current) return false;
    finished.current = true;
    c.setResultLocked(true);
    setSaveError(undefined);
    return true;
  };
  const flushClose = async (result: MergeResult, discard = false) => {
    try {
      await pendingProgress.current;
      await commands.mergeFlushAndClose(
        winId,
        discard
          ? { editorVersion: editorVersion.current, result: 'CANCEL', lines: [], states: [], contentModified: false }
          : {
              editorVersion: editorVersion.current,
              result,
              lines: c.resultLines(),
              states: c.states,
              contentModified: c.contentModified,
            },
      );
    } catch (error) {
      c.setResultLocked(false);
      finished.current = false;
      showSaveError(error);
    }
  };
  const changingIgnore = useRef(false);
  const showSaveError = (error: unknown) =>
    setSaveError(typeof error === 'object' && error && 'message' in error ? String(error.message) : String(error));

  /** Local confirmation modal (DialogWrapper.MessengerProvider.ask of the reference). */
  const askConfirm = (a: Ask): Promise<boolean> =>
    new Promise<boolean>((resolve) => {
      if (confirming.current || finished.current) {
        resolve(false);
        return;
      }
      confirming.current = true;
      prevFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      setAsk({
        a,
        answer: (v) => {
          confirming.current = false;
          resolve(v);
          setAsk(undefined);
          const prev = prevFocusRef.current;
          prevFocusRef.current = null;
          if (prev && prev.isConnected) requestAnimationFrame(() => prev.focus());
        },
      });
    });

  // Follow the active UI language and re-render once an async bundle finishes loading.
  useEffect(() => onLocaleChange(setAppliedLang), []);
  useEffect(() => {
    document.documentElement.lang = appliedLang === 'zh-cn' ? 'zh-CN' : 'en';
  }, [appliedLang]);

  // Live theme updates arrive as the typed `appThemeEvent`; initial theme is applied in boot().
  useEffect(() => onThemeChange((dark) => c.setDark(dark)), [c]);
  useEffect(() => listenEvent(events.appThemeEvent, (p) => applyTheme(p.theme)), []);

  // The window-close handshake (docs/CONTRACTS.md §6): iterative merges flush the draft directly;
  // non-iterative merges with unsaved edits confirm like Cancel instead of discarding silently.
  useEffect(
    () =>
      listenEvent(events.mergeCloseRequestedEvent, (p) => {
        if (p.sessionId !== winId || finished.current || changingIgnore.current) return;
        if (confirming.current) {
          // Focus the open confirmation modal instead of silently dropping native close or bypassing it.
          askRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
          return;
        }
        if (!init.iterative && c.contentModified) {
          void latestRef.current.finish('CANCEL');
          return;
        }
        if (startClose()) void flushClose('CANCEL');
      }),
    [winId, init.iterative, c],
  );

  useLayoutEffect(() => {
    c.mount({ left: hosts.left.current!, result: hosts.result.current!, right: hosts.right.current! }, [
      d1.current!,
      d2.current!,
    ]);
    wasDone.current = c.stats.changes === 0 && c.stats.conflicts === 0;
    // Mount precedes the edit subscription: render the loaded model without checkpointing it.
    setTick((n) => n + 1);
    let progressTimer = 0;
    const off = c.onChange(() => {
      setTick((n) => n + 1);
      // The host keeps the latest progress: closing the tab acts as "Cancel" / "Save and Close".
      clearTimeout(progressTimer);
      progressTimer = window.setTimeout(() => {
        if (finished.current || changingIgnore.current) return;
        const snapshot: MergeEditorSnapshot = {
          editorVersion: editorVersion.current,
          result: 'CANCEL',
          lines: c.resultLines(),
          states: c.states,
          contentModified: c.contentModified,
        };
        pendingProgress.current = pendingProgress.current.then(() => {
          if (finished.current || changingIgnore.current) return;
          return commands.mergeProgress(winId, snapshot).catch(showSaveError);
        });
      }, 150);
      // MergeThreesideViewer.onChangeResolved: "All changes have been processed" balloon.
      const s = c.stats;
      const done = s.changes === 0 && s.conflicts === 0;
      if (done && !wasDone.current) setBalloon(true);
      if (!done) setBalloon(false);
      wasDone.current = done;
    });
    return () => {
      clearTimeout(progressTimer);
      off();
      c.destroy();
    };
  }, []);

  const s = c.views ? c.stats : { changes: 0, conflicts: 0 };
  const done = s.changes === 0 && s.conflicts === 0;

  const discardAfterSaveError = async () => {
    if (finished.current || changingIgnore.current) return;
    if (
      !(await askConfirm({
        title: t('Discard & Close'),
        message: t('Close without saving your changes?'),
        yes: t('Discard & Close'),
        no: t('Continue Merge'),
      }))
    )
      return;
    if (startClose()) await flushClose('CANCEL', true);
  };

  const saveSettings = (next: MergeSettings) => {
    if (changingIgnore.current || finished.current) return;
    setSettings(next);
    c.settings = next;
    pendingProgress.current = pendingProgress.current
      .then(() => commands.mergeSaveSettings(winId, { ...next, editorVersion: editorVersion.current }))
      .catch(showSaveError);
  };

  const finish = async (result: MergeResult) => {
    if (finished.current || changingIgnore.current || confirming.current) return;
    if (result === 'RESOLVED') {
      const st = c.stats;
      if (st.changes > 0 || st.conflicts > 0) {
        const ok = init.iterative
          ? await askConfirm({
              title: t('Unprocessed Changes'),
              message: iterativeUnprocessedMessage(st.conflicts, st.changes),
              yes: t('Save Current Result'),
              no: t('Back to Resolving'),
              icon: 'warning',
            })
          : await askConfirm({
              title: t('Apply Changes'),
              message: unprocessedMessage(st),
              yes: t('Apply Changes and Mark Resolved'),
              no: t('Continue Merge'),
            });
        if (!ok || finished.current || changingIgnore.current) return;
        c.markAllResolved();
      }
    } else if (result === 'LEFT' || result === 'RIGHT') {
      const left = result === 'LEFT';
      if (c.contentModified) {
        const ok = await askConfirm({
          title: left ? t('Use Left File') : t('Use Right File'),
          message: left
            ? t('There are unsaved changes in the result file. Discard changes and accept left anyway?')
            : t('There are unsaved changes in the result file. Discard changes and accept right anyway?'),
          yes: left ? t('Discard Changes and Accept Left') : t('Discard Changes and Accept Right'),
          no: t('Continue Merge'),
        });
        if (!ok || finished.current || changingIgnore.current) return;
      }
      c.acceptSide(result === 'LEFT' ? 'left' : 'right');
    } else if (c.contentModified) {
      const ok = init.iterative
        ? await askConfirm({
            title: t('Save and Close'),
            message: t('Save current progress and close the merge window?'),
            yes: t('Save and Close'),
            no: t('Continue Merge'),
            icon: 'question',
          })
        : await askConfirm({
            title: t('Cancel Merge'),
            message: t('There are unsaved changes in the result file. Discard changes and cancel merge anyway?'),
            yes: t('Discard Changes and Cancel Merge'),
            no: t('Continue Merge'),
          });
      if (!ok) return;
    }
    if (startClose()) await flushClose(result);
  };

  const compare = (mode: CompareMode) => {
    if (finished.current || confirming.current || changingIgnore.current) return;
    const usesResult = mode === 'left-result' || mode === 'result-right' || mode === 'base-result';
    setActionError(undefined);
    void commands
      .mergeCompare(winId, {
        mode,
        editorVersion: editorVersion.current,
        ...(usesResult ? { result: c.views.result.state.doc.toString() } : {}),
      })
      .catch(() => setActionError(t('Cannot show diff')));
  };

  const compareMenu = (): MenuEntry[] => [
    { separator: true, label: t('Compare Contents') },
    { label: t('Left and Middle'), icon: 'diff/compare4LeftMiddle', action: () => compare('left-result') },
    { label: t('Right and Middle'), icon: 'diff/compare4MiddleRight', action: () => compare('result-right') },
    { label: t('Left and Right'), icon: 'diff/compare4LeftRight', action: () => compare('left-right') },
    { label: t('Base and Left'), icon: 'diff/compare4LeftBottom', action: () => compare('base-left') },
    { label: t('Base and Result'), icon: 'diff/compare4MiddleBottom', action: () => compare('base-result') },
    { label: t('Base and Right'), icon: 'diff/compare4RightBottom', action: () => compare('base-right') },
  ];

  const changeIgnore = async (ignore: MergeSettings['ignore']) => {
    if (ignore === settings.ignore || changingIgnore.current || finished.current) return;
    if (c.contentModified) {
      const ok = await askConfirm({
        title: t('Restart Merge'),
        message: t(
          'Changing highlighting requires the file merge restart. Discard unsaved changes and restart merge anyway?',
        ),
        yes: t('Discard Changes and Restart Merge'),
        no: t('Continue Merge'),
      });
      if (!ok) return;
    }
    if (changingIgnore.current || finished.current) return;
    const next = { ...settings, ignore };
    changingIgnore.current = true;
    c.setResultLocked(true);
    try {
      // Drain earlier progress and block pending callbacks while binding the
      // new editor model to its host-side whitespace setting.
      await pendingProgress.current;
      editorVersion.current = await commands.mergeSaveSettings(winId, {
        ...next,
        editorVersion: editorVersion.current,
      });
      // The remount is synchronous; unlock before it can auto-apply non-conflicting hunks.
      c.setResultLocked(false);
      setSettings(next);
      c.restart(next);
    } catch (error) {
      c.setResultLocked(false);
      showSaveError(error);
    } finally {
      changingIgnore.current = false;
    }
    setTick((n) => n + 1);
  };

  const toggleCollapse = () => {
    const next = { ...settings, collapseUnchanged: !settings.collapseUnchanged };
    saveSettings(next);
    c.setCollapse(next.collapseUnchanged);
  };
  const toggleSync = () => saveSettings({ ...settings, syncScroll: !settings.syncScroll });

  /** The gear: editor settings and the diff settings (ignore / highlighting policy). */
  const settingsMenu = (): MenuEntry[] => [
    {
      label: t('Synchronize Scrolling'),
      icon: 'actions/synchronizeScrolling',
      checked: settings.syncScroll,
      action: toggleSync,
    },
    {
      label: t('Automatically Apply Non-Conflicting Changes'),
      checked: settings.autoApply,
      action: () => saveSettings({ ...settings, autoApply: !settings.autoApply }),
    },
    { separator: true, label: t('Ignore') },
    ...(
      [
        ['none', t('Do Not Ignore')],
        ['trim', t('Trim Whitespaces')],
        ['whitespace', t('Ignore Whitespaces')],
      ] as const
    ).map(([p, label]) => ({ label, checked: settings.ignore === p, action: () => void changeIgnore(p) })),
    { separator: true, label: t('Highlighting') },
    ...(
      [
        ['lines', t('Highlight Lines')],
        ['words', t('Highlight Words')],
        ['none', t('Do Not Highlight')],
      ] as const
    ).map(([h, label]) => ({
      label,
      checked: settings.highlight === h,
      action: () => {
        saveSettings({ ...settings, highlight: h });
        c.setHighlight(h);
      },
    })),
  ];

  const revert = async () => {
    const ok = await askConfirm({
      title: t('Confirm Revert'),
      message: t('All changes will be reverted. The file will return to its original conflicted state.'),
      yes: t('Revert'),
      no: t('Cancel'),
      icon: 'question',
    });
    if (ok) c.revertAll();
  };

  // Cut / Copy / Paste through the Tauri clipboard plugin (the reference routed them through the
  // host because VS Code's webview never forwards them; a Tauri webview is a plain browser context).
  const clipboardAction = async (pane: Pane, action: 'cut' | 'copy' | 'paste') => {
    const busy = () => finished.current || confirming.current || changingIgnore.current;
    if (busy() || (pane !== 'result' && action !== 'copy')) return;
    const current = c.beginClipboardRequest();
    setActionError(undefined);
    let text: string;
    try {
      if (action === 'paste') text = await readClipboardText();
      else {
        text = c.copyText(pane);
        await writeClipboardText(text);
      }
    } catch {
      if (current()) setActionError(t('Could not access the clipboard.'));
      return;
    }
    // A delayed cut may become a copy, but must never delete a newer selection or draft.
    if (!text || action === 'copy' || !current() || busy()) return;
    if (action === 'cut') c.deleteCutSelection();
    else c.paste(text);
  };
  const clipboardItems = (pane: Pane) => ({
    cut: { label: t('Cut'), icon: 'general/cut', shortcut: 'Ctrl+X', action: () => void clipboardAction(pane, 'cut') },
    copy: {
      label: t('Copy'),
      icon: 'general/copy',
      shortcut: 'Ctrl+C',
      action: () => void clipboardAction(pane, 'copy'),
    },
    paste: {
      label: t('Paste'),
      icon: 'general/paste',
      shortcut: 'Cmd+V',
      action: () => void clipboardAction(pane, 'paste'),
    },
  });

  // Move focus into the confirmation dialog when opened (safe/cancel button first).
  useEffect(() => {
    if (!ask) return;
    const dialog = askRef.current;
    if (!dialog) return;
    const firstBtn = dialog.querySelector<HTMLButtonElement>('button:not(:disabled)');
    firstBtn?.focus();
  }, [ask]);

  // Keep latest handlers in refs so DOM event listeners stay bound cleanly without thrashing per keystroke.
  const latestRef = useRef({ toggleCollapse, toggleSync, clipboardItems, finish, ask, balloon });
  latestRef.current = { toggleCollapse, toggleSync, clipboardItems, finish, ask, balloon };

  // Gutter operations, folded fragments and the editor context menus.
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      const target = e.target as Element;
      if (target.closest('.mg-op') || target.closest('.mg-fold')) {
        // Prevent CodeMirror from moving caret/selection on gutter or fold button mousedown.
        e.preventDefault();
        e.stopPropagation();
      }
    };
    const onClick = (e: MouseEvent) => {
      const target = e.target as Element;
      const op = target.closest('.mg-op') as HTMLElement | null;
      if (op) {
        e.preventDefault();
        e.stopPropagation();
        const i = +op.dataset.i!;
        const action = op.dataset.action;
        const side = op.dataset.side as 'left' | 'right';
        // Cmd (Ctrl) held: resolve the whole conflict instead of one side (ModifierProvider).
        const resolve = e.ctrlKey || e.metaKey;
        if (action === 'apply') c.apply(i, side, resolve);
        else if (action === 'ignore') c.ignore(i, side, resolve);
        else if (action === 'resolve') c.resolve(i);
        return;
      }
      const fold = target.closest('.mg-fold') as HTMLElement | null;
      if (fold) {
        e.preventDefault();
        c.expandFold(+fold.dataset.group!);
      }
    };
    const onContext = (e: MouseEvent) => {
      const host = (e.target as Element).closest('[data-pane]') as HTMLElement | null;
      if (!host) return;
      e.preventDefault();
      const pane = host.dataset.pane as Pane;
      const v = c.views[pane];
      // Like IntelliJ, a right click outside the selection moves the caret first.
      const pos = v.posAtCoords({ x: e.clientX, y: e.clientY });
      if (pos !== null && !v.state.selection.ranges.some((r) => pos >= r.from && pos <= r.to))
        v.dispatch({ selection: { anchor: pos } });
      const { clipboardItems: getClipboard, toggleCollapse: doCollapse, toggleSync: doSync } = latestRef.current;
      showMenu(
        c.contextMenu(pane, {
          clipboard: getClipboard(pane),
          toggleCollapse: doCollapse,
          toggleSync: doSync,
        }),
        anchorAt(e),
      );
    };
    const root = document.querySelector('.mg-panes')!;
    root.addEventListener('mousedown', onDown as EventListener, true);
    root.addEventListener('click', onClick as EventListener, true);
    root.addEventListener('contextmenu', onContext as EventListener);
    return () => {
      root.removeEventListener('mousedown', onDown as EventListener, true);
      root.removeEventListener('click', onClick as EventListener, true);
      root.removeEventListener('contextmenu', onContext as EventListener);
    };
  }, [c, init.fileName, winId]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const { ask: currentAsk, balloon: currentBalloon, finish: doFinish } = latestRef.current;
      // The confirmation modal traps Tab and cancels on Escape; native button activation handles Enter/Space safely.
      if (currentAsk) {
        if (e.key === 'Escape') {
          e.preventDefault();
          currentAsk.answer(false);
        } else if (e.key === 'Tab' && askRef.current) {
          const focusable = Array.from(
            askRef.current.querySelectorAll<HTMLElement>('button:not(:disabled), [tabindex]:not([tabindex="-1"])'),
          );
          if (focusable.length) {
            const first = focusable[0];
            const last = focusable[focusable.length - 1];
            if (e.shiftKey && document.activeElement === first) {
              e.preventDefault();
              last.focus();
            } else if (!e.shiftKey && document.activeElement === last) {
              e.preventDefault();
              first.focus();
            }
          }
        }
        return;
      }
      if (document.querySelector('.ui-popup')) return;
      if (e.key === 'F7' && !e.ctrlKey && !e.altKey && !e.metaKey) {
        e.preventDefault();
        c.navigate(e.shiftKey ? -1 : 1);
      } else if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
        e.preventDefault();
        void doFinish('RESOLVED');
      } else if (e.key === 'Escape') {
        e.preventDefault();
        if (currentBalloon) setBalloon(false);
        else void doFinish('CANCEL');
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [c]);

  const ready = !!c.views;
  return (
    <div class="mg-root">
      <Toolbar class="mg-toolbar">
        <ActionButton
          icon="general/up"
          tip={t('Previous Difference')}
          shortcut="Shift+F7"
          disabled={!ready || done}
          onClick={() => c.navigate(-1)}
        />
        <ActionButton
          icon="general/down"
          tip={t('Next Difference')}
          shortcut="F7"
          disabled={!ready || done}
          onClick={() => c.navigate(1)}
        />
        <Separator />
        <ActionButton icon="vcs/diff" tip={t('Compare Contents')} disabled={!ready} menu={compareMenu} />
        {init.contextLines !== -1 && (
          <ActionButton
            icon="general/collapseAll"
            tip={t('Collapse Unchanged Fragments')}
            toggled={settings.collapseUnchanged}
            onClick={toggleCollapse}
          />
        )}
        <Separator />
        <div class="mg-action-group mg-toolbar-group" role="group" aria-label={t('Apply non-conflicting changes:')}>
          <span class="mg-toolbar-label">{t('Apply non-conflicting changes:')}</span>
          <button
            type="button"
            class="mg-text-action"
            disabled={!ready || !c.hasNonConflicting('left')}
            data-tip={t('Apply Non-Conflicting Changes from the Left Side')}
            onClick={() => c.applyNonConflicting('left')}
          >
            <Icon name="diff/applyNotConflictsLeft" />
            {t('Left')}
          </button>
          <button
            type="button"
            class="mg-text-action"
            disabled={!ready || !c.hasNonConflicting('base')}
            data-tip={t('Apply All Non-Conflicting Changes')}
            onClick={() => c.applyNonConflicting('base')}
          >
            <Icon name="diff/applyNotConflicts" />
            {t('All')}
          </button>
          <button
            type="button"
            class="mg-text-action"
            disabled={!ready || !c.hasNonConflicting('right')}
            data-tip={t('Apply Non-Conflicting Changes from the Right Side')}
            onClick={() => c.applyNonConflicting('right')}
          >
            <Icon name="diff/applyNotConflictsRight" />
            {t('Right')}
          </button>
        </div>
        <Separator />
        <ActionButton
          icon="diff/magicResolveToolbar"
          tip={t('Resolve Simple Conflicts')}
          disabled={!ready || !c.hasResolvable()}
          onClick={() => c.resolveSimpleConflicts()}
        />
        <ActionButton
          icon="diff/revert@14x14"
          tip={t('Revert Conflict Resolution')}
          disabled={!ready || !c.contentModified}
          onClick={() => void revert()}
        />
        <Spacer />
        <span class={`mg-status ${done ? 'done' : s.conflicts > 0 ? 'has-conflicts' : ''}`} aria-live="polite">
          {done && <Icon name="general/greenCheckmark" />}
          {statusText(s)}
        </span>
        <ActionButton icon="general/settings" tip={t('Settings')} menu={settingsMenu} />
      </Toolbar>
      <div class="mg-titles">
        <div class="mg-title" data-tip={titlePlainText(init.titles.left)}>
          <Title parts={init.titles.left} />
        </div>
        <div class="mg-title-gap" />
        <div class="mg-title" data-tip={titlePlainText(init.titles.result)}>
          <Title parts={init.titles.result} />
        </div>
        <div class="mg-title-gap" />
        <div class="mg-title" data-tip={titlePlainText(init.titles.right)}>
          <Title parts={init.titles.right} />
        </div>
      </div>
      <div class="mg-panes">
        {balloon && (
          <div class="mg-balloon" role="status">
            <Icon name="general/greenCheckmark" />
            <div>
              <div class="mg-balloon-title">{t('All changes have been processed')}</div>
              <button type="button" class="ui-link" onClick={() => void finish('RESOLVED')}>
                {t('Apply Result')}
              </button>
            </div>
            <button
              type="button"
              class="action-button"
              data-tip={t('Close')}
              aria-label={t('Close')}
              onClick={() => setBalloon(false)}
            >
              <Icon name="general/closeSmall" />
            </button>
          </div>
        )}
        <div class="mg-pane mg-left" data-pane="left">
          <div class="mg-host" ref={hosts.left} />
        </div>
        <svg class="mg-divider" ref={d1} />
        <div class="mg-pane mg-result" data-pane="result">
          <div class="mg-host" ref={hosts.result} />
        </div>
        <svg class="mg-divider" ref={d2} />
        <div class="mg-pane mg-right" data-pane="right">
          <div class="mg-host" ref={hosts.right} />
        </div>
      </div>
      {!saveError && actionError && (
        <div class="mg-save-error">
          <span role="alert">{actionError}</span>
          <Button onClick={() => setActionError(undefined)}>{t('Close')}</Button>
        </div>
      )}
      {saveError && (
        <div class="mg-save-error">
          <span role="alert">{saveError}</span>
          <Button onClick={() => void discardAfterSaveError()}>{t('Discard & Close')}</Button>
        </div>
      )}
      <div class="mg-south">
        <div class="mg-action-group" role="group" aria-label={t('Replace Entire Result')}>
          <span class="mg-toolbar-label">{t('Replace Entire Result')}</span>
          <Button onClick={() => void finish('LEFT')}>{t('Use Left File')}</Button>
          <Button onClick={() => void finish('RIGHT')}>{t('Use Right File')}</Button>
        </div>
        <div class="mg-action-group mg-current-result" role="group" aria-label={t('Current Result')}>
          <Button onClick={() => void finish('CANCEL')}>{init.iterative ? t('Save and Close') : t('Cancel')}</Button>
          <Button primary shortcut="Ctrl+Enter" onClick={() => void finish('RESOLVED')}>
            {t('Apply Result')}
          </Button>
        </div>
      </div>
      {ask && (
        <div
          class="mg-ask-overlay"
          onMouseDown={(e) => {
            if (e.target === e.currentTarget) ask.answer(false);
          }}
        >
          <div
            ref={askRef}
            class="mg-ask"
            role="dialog"
            aria-modal="true"
            aria-labelledby="mg-ask-title"
            aria-describedby="mg-ask-message"
          >
            <div id="mg-ask-title" class="mg-ask-title">
              <Icon name={ask.a.icon === 'question' ? 'general/questionDialog' : 'general/warningDialog'} />
              <span>{ask.a.title}</span>
            </div>
            <div id="mg-ask-message" class="mg-ask-message">
              {ask.a.message}
            </div>
            <div class="mg-ask-buttons">
              <Button onClick={() => ask.answer(false)}>{ask.a.no}</Button>
              <Button primary onClick={() => ask.answer(true)}>
                {ask.a.yes}
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------- boot

/** Boots the window: WASM module + `getInit` + host theme + persisted locale in parallel, then the three-pane editor. */
async function boot(): Promise<void> {
  const root = document.getElementById('app')!;
  const savedLocale = persisted<Locale>('shell.locale', 'system');
  const locale: Locale = savedLocale === 'en' || savedLocale === 'zh-cn' ? savedLocale : 'system';
  const localePromise = setLocale(locale);
  if (!inTauriShell) {
    await localePromise;
    render(
      <div class="mg-empty">
        {t(
          'Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.',
        )}
      </div>,
      root,
    );
    return;
  }
  const appStatePromise = commands
    .appGetState()
    .then((s) => {
      applyTheme(s.theme);
      return s;
    })
    .catch(() => undefined);
  const query = new URLSearchParams(window.location.search);
  const sessionId = query.get('session') ?? mockSessionId ?? null;
  if (!sessionId) {
    await Promise.all([appStatePromise, localePromise]);
    render(<div class="mg-empty">{t('Missing URL parameters: {0}', 'session')}</div>, root);
    return;
  }
  try {
    const [, init] = await Promise.all([
      initMergeWasm(),
      commands.mergeGetInit(sessionId),
      appStatePromise,
      localePromise,
    ]);
    render(<MergeApp init={init} winId={sessionId} />, root);
  } catch (e) {
    await Promise.all([appStatePromise, localePromise]);
    render(
      <div class="mg-empty">
        {t('Error')}: {e instanceof Error ? e.message : String(e)}
      </div>,
      root,
    );
  }
}

if (document.getElementById('app')) void boot();
