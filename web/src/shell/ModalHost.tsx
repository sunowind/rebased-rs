// Floating modal host (Wave 1 P0-D, dialog stack in P3-C): a stack of centered dialogs with a shared
// dim backdrop, Esc-to-close for the topmost dialog and a Tab focus trap inside it. The host renders
// only the top entry by default. A dialog awaiting a nested prompt can opt into staying mounted
// but hidden and inert while that specific prompt is on top. This handles both backend dialogs
// opened over `dialog:open` and the shell’s own settings window.

import type { ComponentChildren } from 'preact';
import { useEffect, useLayoutEffect, useRef } from 'preact/hooks';

export interface ModalEntry {
  key: string;
  kind?: string;
  /** Keep the parent component and its pending command alive under this kind of prompt. */
  keepMountedUnder?: string;
  /** Renders the dialog content; `close` removes this entry from the stack. */
  render: (close: () => void) => ComponentChildren;
}

function trapTab(e: KeyboardEvent, frame: HTMLElement): void {
  const items = Array.from(
    frame.querySelectorAll<HTMLElement>('input, select, textarea, button, a[href], [tabindex]:not([tabindex="-1"])'),
  ).filter(
    (el) =>
      !el.hasAttribute('disabled') &&
      // Hidden / inert / zero-sized widgets must not become the wrap point of the trap.
      !el.closest('[hidden], [inert], [aria-hidden="true"]') &&
      el.getClientRects().length > 0 &&
      getComputedStyle(el).visibility !== 'hidden',
  );
  const first = items[0];
  const last = items[items.length - 1];
  const active = document.activeElement;
  // Button-only prompts initially focus the frame itself. Reverse Tab
  // from there must enter the prompt, not the underlying editor. A busy
  // prompt with every control disabled keeps both directions on the frame.
  const inside = active !== frame && frame.contains(active);
  if (items.length && inside && active !== (e.shiftKey ? first : last)) return;
  e.preventDefault();
  e.stopPropagation();
  ((e.shiftKey ? last : first) ?? frame).focus();
}

export function ModalHost({
  modals,
  close,
  closeTop,
}: {
  modals: ModalEntry[];
  close: (key: string) => void;
  closeTop: () => void;
}) {
  const topRef = useRef<HTMLDivElement>(null);
  const top = modals[modals.length - 1];
  const open = modals.length > 0;

  // Focus management across the whole stack: the element focused before the first modal opened gets
  // focus back when the last one closes (a dialog below the top one takes over the keyboard again).
  // Capture before the child DialogFrame's effects focus a field inside the new modal.
  useLayoutEffect(() => {
    if (!open) return;
    const previous = document.activeElement;
    if (!(previous instanceof HTMLElement) || previous === document.body) return;
    const shell = topRef.current?.closest('.shell-root');
    const activeTab = () => shell?.querySelector<HTMLElement>('.repo-tab[aria-selected="true"]');
    const owner = activeTab();
    return () => {
      const current = activeTab();
      // A host-side repository switch can remove the opener while its dialog is open.
      // Return to the active repository, not a same-named action in a different clone.
      if (
        current === owner &&
        previous.isConnected &&
        !previous.closest('[hidden], [inert], [aria-hidden="true"], :disabled')
      ) {
        previous.focus({ preventScroll: true });
        if (document.activeElement === previous) return;
      }
      current?.focus({ preventScroll: true });
    };
  }, [open]);

  useEffect(() => {
    if (!top) return;
    // Focus the first field of the dialog on open (the dialog frame focuses its own first widget
    // later, which wins for the IntelliJ dialogs).
    const frame = topRef.current;
    if (frame) {
      (
        frame.querySelector<HTMLElement>('[data-dialog-initial-focus]') ??
        frame.querySelector<HTMLElement>('input, select, textarea') ??
        frame
      ).focus();
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeTop();
      } else if (e.key === 'Tab' && topRef.current) {
        trapTab(e, topRef.current);
      }
    };
    document.addEventListener('keydown', onKey, true);
    return () => document.removeEventListener('keydown', onKey, true);
  }, [top, closeTop]);

  if (!top) return null;
  return (
    <div class="modal-backdrop">
      {modals.map((entry) => {
        const active = entry === top;
        if (!active && (!top.kind || entry.keepMountedUnder !== top.kind)) return null;
        return (
          <div
            key={entry.key}
            class={active ? 'modal-frame' : undefined}
            ref={active ? topRef : undefined}
            tabIndex={-1}
            role="dialog"
            aria-modal={active}
            hidden={!active}
            inert={!active}
          >
            {entry.render(() => close(entry.key))}
          </div>
        );
      })}
    </div>
  );
}
