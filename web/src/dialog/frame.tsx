// IntelliJ DialogWrapper look for the floating modal dialogs: a window with a title bar, content
// with 16px insets and a south panel with buttons on the right (OK is the default button;
// Escape cancels, Enter / Cmd+Enter inside text areas confirms). Adapted from the VS Code extension
// dialog webview (vendor `webview/dialog/frame.tsx`) for the desktop shell:
//   - no backdrop: the shell's <ModalHost> centers the dialog and dims the workbench;
//   - Escape is intercepted in the capture phase so the host's global Esc-close does not fire twice,
//     and popups (menus, combo completions) close alone, IntelliJ-style;
//   - the host `dialogId` (registry.ts) is handed to the registered component by <DialogView> below.

import type { ComponentChildren, JSX } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { closePopup } from '../lib/menu';
import { getDialog } from './registry';

// ---------------------------------------------------------------- Keyboard handling (topmost dialog only)

interface FrameSlot {
  esc: (e: KeyboardEvent) => void;
  enter: (e: KeyboardEvent) => void;
}

/** Open dialogs, bottom first; only the topmost one receives keys. */
const frames: FrameSlot[] = [];

/** Esc claims of widgets in the topmost dialog that consume Escape locally (inline editors). */
const escClaims: (() => boolean)[] = [];

let keysInstalled = false;

function installKeys(): void {
  if (keysInstalled) return;
  keysInstalled = true;
  // Capture phase: must run before <ModalHost>'s Esc listener (registered on the same node later,
  // because child effects flush before the host's) and before any inner element sees the key.
  document.addEventListener('keydown', onCaptureKey, true);
  // Bubble phase: inner widgets (inline editors) handle Enter first; `stopPropagation` / `preventDefault`
  // keep us out, and buttons keep their native Enter activation.
  document.addEventListener('keydown', onBubbleKey, false);
}

function onCaptureKey(e: KeyboardEvent): void {
  frames[frames.length - 1]?.esc(e);
}

function onBubbleKey(e: KeyboardEvent): void {
  frames[frames.length - 1]?.enter(e);
}

/**
 * Registers a local Escape consumer with the topmost dialog frame while `active`: the claim runs
 * instead of cancelling the dialog (cancel inline editing, close an inner editor). Returns true
 * when the claim consumed the Escape.
 */
export function useEscClaim(active: boolean, claim: () => boolean): void {
  const claimRef = useRef(claim);
  claimRef.current = claim;
  useEffect(() => {
    if (!active) return;
    const entry = () => claimRef.current();
    escClaims.push(entry);
    return () => {
      const i = escClaims.indexOf(entry);
      if (i >= 0) escClaims.splice(i, 1);
    };
  }, [active]);
}

// ---------------------------------------------------------------- DialogFrame

/**
 * IntelliJ DialogWrapper look: a window with a title bar, content with 16px insets and a
 * south panel with buttons on the right (OK is the default button, Enter triggers it, Escape cancels).
 */
export function DialogFrame({
  title,
  children,
  buttons,
  left,
  width = 560,
  height,
  onCancel,
  /** Default action for Enter (Ctrl+Enter / Cmd+Enter inside text areas). */
  onOk,
  okDisabled,
  error,
  resizable,
}: {
  title: string;
  children: ComponentChildren;
  /** Buttons rendered on the right of the south panel. */
  buttons: ComponentChildren;
  /** Elements on the left of the south panel (help, links). */
  left?: ComponentChildren;
  width?: number | string;
  height?: number | string;
  onCancel: () => void;
  onOk?: () => void;
  okDisabled?: boolean;
  error?: string;
  resizable?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const slot = useRef<FrameSlot | null>(null);
  if (!slot.current) slot.current = { esc: () => undefined, enter: () => undefined };

  useEffect(() => {
    installKeys();
    const s = slot.current!;
    frames.push(s);
    return () => {
      const i = frames.indexOf(s);
      if (i >= 0) frames.splice(i, 1);
    };
  }, []);

  // Refresh the key handlers after every render so they close over the latest callbacks.
  useEffect(() => {
    const s = slot.current!;
    s.esc = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      // A popup (menu, combo completion) is open: Esc closes just the popup, IntelliJ-style.
      if (document.querySelector('.ui-popup')) {
        e.preventDefault();
        e.stopImmediatePropagation();
        closePopup();
        return;
      }
      // A widget of this dialog claims Escape (inline editor).
      for (let i = escClaims.length - 1; i >= 0; i--) {
        if (escClaims[i]()) {
          e.preventDefault();
          e.stopImmediatePropagation();
          return;
        }
      }
      e.preventDefault();
      e.stopImmediatePropagation(); // <ModalHost> also listens for Esc: cancel exactly once.
      onCancel();
    };
    s.enter = (e: KeyboardEvent) => {
      if (e.key !== 'Enter' || onOk === undefined || okDisabled) return;
      if (document.querySelector('.ui-popup')) return;
      if (e.defaultPrevented) return; // an inline editor applied the Enter itself
      const el = e.target as HTMLElement;
      if (el.tagName === 'BUTTON' && !el.classList.contains('primary')) return; // native activation
      if (e.isComposing || e.keyCode === 229 || e.repeat) {
        // Keep IME and multiline editing native, but suppress the implicit
        // click that Enter would still generate on a focused primary button.
        if (el.tagName === 'BUTTON' && el === document.activeElement) e.preventDefault();
        return;
      }
      const inTextArea = el.tagName === 'TEXTAREA';
      if (!inTextArea || e.ctrlKey || e.metaKey) {
        e.preventDefault();
        onOk();
      }
    };
  });

  useEffect(() => {
    const first = ref.current?.querySelector<HTMLElement>(
      '[autofocus], input:not([type=checkbox]):not([type=radio]), textarea, select, .ui-tree',
    );
    first?.focus();
  }, []);

  const style: JSX.CSSProperties = { width: typeof width === 'number' ? `${width}px` : width };
  if (height) style.height = typeof height === 'number' ? `${height}px` : height;
  return (
    <div class={`dialog-root ${resizable ? 'resizable' : ''}`} style={style} ref={ref} role="dialog" aria-label={title}>
      <div class="dialog-title">
        <span>{title}</span>
        <span class="spacer" />
        <button type="button" class="action-button" data-tip={t('Close')} aria-label={t('Close')} onClick={onCancel}>
          <Icon name="general/close" />
        </button>
      </div>
      <div class="dialog-content">{children}</div>
      {error && (
        <div class="dialog-error" role="alert">
          {error}
        </div>
      )}
      <div class="dialog-south">
        <div class="dialog-south-left">{left}</div>
        <div class="dialog-buttons">{buttons}</div>
      </div>
    </div>
  );
}

/** Form row with a right-aligned label column, like IntelliJ's Kotlin UI DSL `row("Label:") { }`. */
export function Row({
  label,
  children,
  top,
  labelFor,
}: {
  label?: ComponentChildren;
  children: ComponentChildren;
  top?: boolean;
  labelFor?: string;
}) {
  return (
    <div class={`form-row ${top ? 'top' : ''}`}>
      {label !== undefined && (
        <label class="form-label" for={labelFor}>
          {label}
        </label>
      )}
      <div class="form-field">{children}</div>
    </div>
  );
}

export function Group({ title, children }: { title: ComponentChildren; children: ComponentChildren }) {
  return (
    <div class="form-group">
      <div class="form-group-title">{title}</div>
      {children}
    </div>
  );
}

// ---------------------------------------------------------------- DialogView

/**
 * Message used when a dialog is mounted on its own (<DialogView> without a host instance): such a
 * dialog has no `dialog:<id>` backend to reach, so its interactive `dialog_*` commands cannot run.
 * Kept as the same host-connection hint the detached RPC surface used before the typed migration.
 */
export function detachedDialogMessage(): string {
  return t('This dialog is not connected to the host: close it and reopen it from the workbench.');
}

/** Renders any registered dialog for <ModalHost>: `onSubmit` validates on the host (error text when it refused), `onCancel` dismisses. */
export function DialogView({
  kind,
  props,
  dialogId,
  onSubmit,
  onCancel,
}: {
  kind: string;
  props: unknown;
  /** Instance id of the dialog: scopes the RPC to `dialog:<id>` so concurrent dialogs stay isolated. */
  dialogId?: string;
  onSubmit: (value: unknown) => Promise<string | undefined>;
  onCancel: () => void;
}) {
  const Component = getDialog(kind);
  if (!Component) return <div class="empty-text">{t('Unknown dialog: {0}', kind)}</div>;
  // A front-end mounted dialog has no host instance; its interactive `dialog_*` commands would
  // have no backend to reach, so it gets the empty id and works through `submit` / `cancel`.
  return <Component props={props} submit={onSubmit} cancel={onCancel} dialogId={dialogId ?? ''} />;
}
