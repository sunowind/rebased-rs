// <BranchesPopup /> — the floating Git branches popup of the workbench (Wave 3 P3-C): anchored right
// under the branch pill of the <TopToolbar /> (or wherever the shell puts it, e.g. the `Ctrl+V` /
// `Cmd+Shift+\`` shortcut), with a shadow, click-outside-to-close and Escape handled by its body
// (which clears the search first and only then asks the host to close). The popup body is the
// reusable <BranchesPopupContent /> of the Commit feature (routed `branches` scope).

import { useEffect, useLayoutEffect, useRef } from 'preact/hooks';
import { BranchesPopupContent } from '../commit';

const GAP = 6;
/** Minimum distance the popup keeps to the window edges, px. */
const INSET = 8;

export interface BranchesPopupProps {
  /** Rect of the anchor (the branch pill) in viewport coordinates. */
  anchor: DOMRect;
  onClose: () => void;
}

export function BranchesPopup({ anchor, onClose }: BranchesPopupProps) {
  const ref = useRef<HTMLDivElement>(null);

  // Anchored below the pill; flips above it (or clamps) when the window is too short.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    let x = Math.min(anchor.left, window.innerWidth - w - INSET);
    x = Math.max(INSET, x);
    let y = anchor.bottom + GAP;
    if (y + h > window.innerHeight - INSET) {
      const above = anchor.top - h - GAP;
      y = above >= INSET ? above : Math.max(INSET, window.innerHeight - h - INSET);
    }
    el.style.left = `${x}px`;
    el.style.top = `${y}px`;
  });

  useEffect(() => {
    const el = ref.current;
    const outside = (e: MouseEvent) => {
      if (!el?.contains(e.target as Node)) onClose();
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
      style={{ left: `${anchor.left}px`, top: `${anchor.bottom + GAP}px` }}
    >
      <BranchesPopupContent autoFocus popup onCloseRequest={onClose} />
    </div>
  );
}
