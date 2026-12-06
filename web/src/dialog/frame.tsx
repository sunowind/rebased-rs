// IntelliJ DialogWrapper look for the floating modal dialogs: a window with a title bar, content
// with 16px insets and a south panel with buttons on the right (OK is the default button;
// Escape cancels, Enter / Cmd+Enter inside text areas confirms). Adapted from the VS Code extension
// dialog webview (vendor `webview/dialog/frame.tsx`) for the desktop shell:
//   - no backdrop: the shell's <ModalHost> centers the dialog and dims the workbench;
//   - Escape is intercepted in the capture phase so the host's global Esc-close does not fire twice,
//     and popups (menus, combo completions) close alone, IntelliJ-style;
//   - `dialogRpc` (registry.ts) is handed to the registered component by <DialogView> below.

import { ComponentChildren, JSX } from 'preact';
import { useEffect, useMemo, useRef } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { closePopup } from '../lib/menu';
import { createScopedRpc, ScopedRpc } from '../lib/rpc';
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

/**
 * RPC surface of a dialog the shell mounts on its own (`<DialogView>` without a host instance).
 * The host only routes `dialog:<id>` scopes, so a bare `dialog` scope would be rejected as an
 * unknown scope; every call therefore fails with an explicit message instead of sending an
 * unroutable scope. Such dialogs do their work through `submit` / `cancel` and plugin APIs.
 */
function detachedDialogRpc(): ScopedRpc {
  const fail = () =>
    Promise.reject(new Error(t('This dialog is not connected to the host: close it and reopen it from the workbench.')));
  return {
    scope: 'detached',
    call: fail,
    send: () => {
      void fail().catch(e => console.error(e));
    },
    on: () => () => undefined,
    persisted: <T,>(_key: string, def: T) => def,
    persist: () => undefined,
  };
}

/**
 * The dialog's scoped RPC: the instance scope injected by <DialogView> when the dialog has an id
 * (concurrent dialogs stay isolated). A dialog mounted without a host instance gets a detached
 * surface that rejects with a clear message (see [detachedDialogRpc]).
 */
export function useDialogRpc(dialogRpc?: ScopedRpc): ScopedRpc {
  const fallback = useMemo(() => detachedDialogRpc(), []);
  return dialogRpc ?? fallback;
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
      if (document.querySelector('.popup')) {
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
      if (document.querySelector('.popup')) return;
      if (e.defaultPrevented) return; // an inline editor applied the Enter itself
      const el = e.target as HTMLElement;
      if (el.tagName === 'BUTTON' && !el.classList.contains('primary')) return; // native activation
      const inTextArea = el.tagName === 'TEXTAREA';
      if (!inTextArea || e.ctrlKey || e.metaKey) {
        e.preventDefault();
        onOk();
      }
    };
  });

  useEffect(() => {
    const first = ref.current?.querySelector<HTMLElement>('[autofocus], input:not([type=checkbox]):not([type=radio]), textarea, select, .tree');
    first?.focus();
  }, []);

  const style: JSX.CSSProperties = { width: typeof width === 'number' ? `${width}px` : width };
  if (height) style.height = typeof height === 'number' ? `${height}px` : height;
  return (
    <div class={`dialog ${resizable ? 'resizable' : ''}`} style={style} ref={ref} role="dialog" aria-label={title}>
      <div class="dialog-title">
        <span>{title}</span>
        <span class="spacer" />
        <button type="button" class="action-button" data-tip={t('Close')} aria-label={t('Close')} onClick={onCancel}>
          <Icon name="general/close" />
        </button>
      </div>
      <div class="dialog-content">{children}</div>
      {error && <div class="dialog-error">{error}</div>}
      <div class="dialog-south">
        <div class="dialog-south-left">{left}</div>
        <div class="dialog-buttons">{buttons}</div>
      </div>
    </div>
  );
}

/** Form row with a right-aligned label column, like IntelliJ's Kotlin UI DSL `row("Label:") { }`. */
export function Row({ label, children, top, labelFor }: { label?: ComponentChildren; children: ComponentChildren; top?: boolean; labelFor?: string }) {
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
  // Only a host dialog instance gets a scoped surface; a front-end mounted dialog has no backend
  // instance to talk to, so it must not send the unroutable bare `dialog` scope.
  const dialogRpc = useMemo(() => (dialogId ? createScopedRpc(`dialog:${dialogId}`) : detachedDialogRpc()), [dialogId]);
  if (!Component) return <div class="empty-text">{t('Unknown dialog: {0}', kind)}</div>;
  return <Component props={props} submit={onSubmit} cancel={onCancel} dialogRpc={dialogRpc} />;
}
