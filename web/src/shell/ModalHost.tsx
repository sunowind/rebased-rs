// Floating modal host (Wave 1 P0-D, dialog stack in P3-C): a stack of centered dialogs with a shared
// dim backdrop, Esc-to-close for the topmost dialog and a Tab focus trap inside it. The host renders
// the topmost entry only — a modal is modal, like IntelliJ's DialogWrapper stack: the dialogs below
// it keep their place in the stack (and are revealed again when the top one closes) but do not
// receive keys or focus. Every dialog of the app (Dialogs opened by the host over `dialog:open` and
// the shell's own settings window) renders through this host.

import { ComponentChildren } from 'preact';
import { useEffect, useRef } from 'preact/hooks';

export interface ModalEntry {
  key: string;
  /** Renders the dialog content; `close` removes this entry from the stack. */
  render: (close: () => void) => ComponentChildren;
}

function trapTab(e: KeyboardEvent, frame: HTMLElement): void {
  const items = Array.from(
    frame.querySelectorAll<HTMLElement>('input, select, textarea, button, a[href], [tabindex]:not([tabindex="-1"])'),
  ).filter(
    el =>
      !el.hasAttribute('disabled') &&
      // Hidden / inert / zero-sized widgets must not become the wrap point of the trap.
      !el.closest('[hidden], [inert], [aria-hidden="true"]') &&
      el.getClientRects().length > 0 &&
      getComputedStyle(el).visibility !== 'hidden',
  );
  if (!items.length) return;
  const first = items[0];
  const last = items[items.length - 1];
  const active = document.activeElement as HTMLElement | null;
  const inside = !!active && frame.contains(active);
  if (e.shiftKey && (!inside || active === first)) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && (!inside || active === last)) {
    e.preventDefault();
    first.focus();
  }
}

export function ModalHost({ modals, close, closeTop }: { modals: ModalEntry[]; close: (key: string) => void; closeTop: () => void }) {
  const topRef = useRef<HTMLDivElement>(null);
  const top = modals[modals.length - 1];
  const open = modals.length > 0;

  // Focus management across the whole stack: the element focused before the first modal opened gets
  // focus back when the last one closes (a dialog below the top one takes over the keyboard again).
  useEffect(() => {
    if (!open) return;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    return () => {
      if (previous?.isConnected) previous.focus({ preventScroll: true });
    };
  }, [open]);

  useEffect(() => {
    if (!top) return;
    // Focus the first field of the dialog on open (the dialog frame focuses its own first widget
    // later, which wins for the IntelliJ dialogs).
    const frame = topRef.current;
    if (frame) {
      (frame.querySelector<HTMLElement>('input, select, textarea') ?? frame).focus();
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
      <div key={top.key} class="modal-frame" ref={topRef} tabIndex={-1} role="dialog" aria-modal="true">
        {top.render(() => close(top.key))}
      </div>
    </div>
  );
}
