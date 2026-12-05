// Floating modal host (Wave 1 P0-D): a stack of centered dialogs with a shared dim backdrop,
// Esc-to-close for the topmost dialog and a Tab focus trap inside it. Every later dialog
// (Wave 2+) renders through this host.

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
  ).filter(el => !el.hasAttribute('disabled'));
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

  useEffect(() => {
    if (!modals.length) return;
    // Focus management: focus the first field of the dialog on open.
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
  }, [modals.length, closeTop]);

  if (!modals.length) return null;
  return (
    <div class="modal-backdrop">
      {modals.map((m, i) => (
        <div key={m.key} class="modal-frame" ref={i === modals.length - 1 ? topRef : undefined} tabIndex={-1}>
          {m.render(() => close(m.key))}
        </div>
      ))}
    </div>
  );
}
