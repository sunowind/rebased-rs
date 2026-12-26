// <BranchesPopup /> — the floating Git branches popup of the workbench (Wave 3 P3-C): anchored right
// under the branch pill of the <TopToolbar /> (or wherever the shell puts it, e.g. the `Ctrl+V` /
// `Cmd+Shift+\`` shortcut), with a shadow, click-outside-to-close and Escape handled by its body
// (which clears the search first and only then asks the host to close). The popup body is the
// reusable <BranchesPopupContent /> of the Commit feature (routed `branches` scope).

import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { BranchesPopupContent } from '../commit';
import { t } from '../lib/l10n';
import type { BranchesPopupContentProps } from '../commit/branchesPopupContent';

const GAP = 6;
/** Minimum distance the popup keeps to the window edges, px. */
const INSET = 8;
const DEFAULT_WIDTH = 420;
const MIN_WIDTH = 320;
const WIDTH_KEY = 'rebased:app:shell.branchesPopupWidth';

function storedWidth(): number {
  try {
    const width = Number(localStorage.getItem(WIDTH_KEY));
    if (Number.isFinite(width) && width >= MIN_WIDTH) return width;
  } catch {
    // The popup works without local storage.
  }
  return DEFAULT_WIDTH;
}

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
  const [width, setWidth] = useState(storedWidth);
  const drag = useRef<{
    id: number;
    startX: number;
    startWidth: number;
    initialWidth: number;
    width: number;
    direction: number;
  } | null>(null);

  useEffect(() => {
    const move = (e: PointerEvent) => {
      const current = drag.current;
      if (!current || current.id !== e.pointerId) return;
      const max = Math.max(0, window.innerWidth - 2 * INSET);
      current.width =
        max < MIN_WIDTH || e.clientX === current.startX
          ? current.initialWidth
          : Math.min(max, Math.max(MIN_WIDTH, current.startWidth + current.direction * (e.clientX - current.startX)));
      setWidth(current.width);
    };
    const finish = (e: PointerEvent) => {
      const current = drag.current;
      if (!current || current.id !== e.pointerId) return;
      drag.current = null;
      if (e.type === 'pointercancel') {
        setWidth(current.initialWidth);
        return;
      }
      try {
        localStorage.setItem(WIDTH_KEY, String(current.width));
      } catch {
        // Storage is optional.
      }
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', finish);
    window.addEventListener('pointercancel', finish);
    return () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', finish);
      window.removeEventListener('pointercancel', finish);
    };
  }, []);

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
  }, [anchor, width]);

  useEffect(() => {
    const el = ref.current;
    const outside = (e: MouseEvent) => {
      const target = e.target instanceof Element ? e.target : null;
      if (!target || el?.contains(target)) return;
      // Clicks inside the popup host, a nested menu / popup or on the branch pill itself must not
      // close the branches popup (the pill toggles through its own click handler).
      if (target.closest('.ui-popup') || target.closest('.branch-pill')) return;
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
      class="ui-popup branches-popup"
      role="dialog"
      aria-label={t('Branches')}
      style={{ left: `${anchor.left}px`, top: `${anchor.bottom + GAP}px`, width: `${width}px` }}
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
      {(['right', 'left'] as const).map((edge) => (
        <span
          key={edge}
          class={`branches-popup-resizer branches-popup-resizer-${edge}`}
          aria-hidden="true"
          onPointerDown={(e) => {
            if (e.button !== 0 || drag.current || !ref.current) return;
            e.preventDefault();
            drag.current = {
              id: e.pointerId,
              startX: e.clientX,
              startWidth: ref.current.offsetWidth,
              initialWidth: width,
              width,
              direction: edge === 'right' ? 1 : -1,
            };
          }}
        />
      ))}
    </div>
  );
}
