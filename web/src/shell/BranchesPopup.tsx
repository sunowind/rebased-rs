// <BranchesPopup /> — the floating Git branches popup of the workbench (Wave 3 P3-C): anchored right
// under the branch pill of the <TopToolbar /> (or wherever the shell puts it, e.g. the `Ctrl+V` /
// `Cmd+Shift+\`` shortcut), with a shadow, click-outside-to-close and Escape handled by its body
// (which clears the search first and only then asks the host to close). The popup body is the
// reusable <BranchesPopupContent /> of the Commit feature (routed `branches` scope).

import { useEffect, useLayoutEffect, useRef } from 'preact/hooks';
import { BranchesPopupContent } from '../commit';
import { t } from '../lib/l10n';
import type { BranchesPopupContentProps } from '../commit/branchesPopupContent';

const GAP = 6;
/** Minimum distance the popup keeps to the window edges, px. */
const INSET = 8;

export interface BranchesPopupProps {
  /** Rect of the anchor (the branch pill) in viewport coordinates. */
  anchor: DOMRect;
  onClose: () => void;
  onRunTop?: (action: string) => void;
  root?: string;
  onOperation?: BranchesPopupContentProps['onOperation'];
  onError?: (error: unknown) => void;
}

/** Places the popup under its anchor, flipping above it (or clamping) so async content never clips. */
function place(el: HTMLElement, anchor: DOMRect): void {
  const w = el.offsetWidth;
  const h = el.offsetHeight;
  const x = Math.max(INSET, Math.min(anchor.left, window.innerWidth - w - INSET));
  let y = anchor.bottom + GAP;
  if (y + h > window.innerHeight - INSET) {
    const above = anchor.top - h - GAP;
    y = above >= INSET ? above : Math.max(INSET, window.innerHeight - h - INSET);
  }
  el.style.left = `${x}px`;
  el.style.top = `${y}px`;
}

export function BranchesPopup({ anchor, onClose, onRunTop, root, onOperation, onError }: BranchesPopupProps) {
  const ref = useRef<HTMLDivElement>(null);

  // Anchored below the pill; flips above it (or clamps) when the window is too short. Re-run when
  // the branch list finishes loading (size change) or the window is resized / shrunk to 1024x680.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const reposition = () => place(el, anchor);
    reposition();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(reposition);
    observer?.observe(el);
    window.addEventListener('resize', reposition);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', reposition);
    };
  }, [anchor]);

  useEffect(() => {
    const el = ref.current;
    const outside = (e: MouseEvent) => {
      const target = e.target instanceof Element ? e.target : null;
      if (!target || el?.contains(target)) return;
      // Clicks inside the popup host, a nested menu / popup or on the branch pill itself must not
      // close the branches popup (the pill toggles through its own click handler).
      if (target.closest('.popup') || target.closest('.branch-pill')) return;
      onClose();
    };
    // Escape is consumed by <BranchesPopupContent /> (it clears the search first, then calls
    // onCloseRequest); it only falls back to the host when the focus is outside the panel.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !el?.contains(document.activeElement)) onClose();
    };
    // The click that opened the popup must not close it again: listen from the next task.
    const timer = window.setTimeout(() => {
      document.addEventListener('mousedown', outside, true);
      document.addEventListener('contextmenu', outside, true);
    });
    document.addEventListener('keydown', onKey, true);
    window.addEventListener('blur', onClose);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener('mousedown', outside, true);
      document.removeEventListener('contextmenu', outside, true);
      document.removeEventListener('keydown', onKey, true);
      window.removeEventListener('blur', onClose);
    };
  }, [onClose]);

  return (
    <div
      ref={ref}
      class="popup branches-popup"
      role="dialog"
      aria-label={t('Branches')}
      style={{ left: `${anchor.left}px`, top: `${anchor.bottom + GAP}px` }}
    >
      <BranchesPopupContent
        autoFocus
        popup
        root={root}
        onOperation={onOperation}
        onCloseRequest={onClose}
        onRunTop={onRunTop}
        onError={onError}
      />
    </div>
  );
}
