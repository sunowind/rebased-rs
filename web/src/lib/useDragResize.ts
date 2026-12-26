// Shared pointer-drag resize hook: manages mousemove / mouseup / window blur listeners,
// body cursor + userSelect restoration, re-drag cancellation, and unmount cleanup.

import { useCallback, useEffect, useRef } from 'preact/hooks';

export interface DragResizeOptions {
  cursor: 'col-resize' | 'row-resize';
  onMove: (ev: MouseEvent) => void;
  onEnd?: () => void;
}

export function useDragResize() {
  const cleanupRef = useRef<(() => void) | null>(null);

  const cancel = useCallback(() => {
    cleanupRef.current?.();
  }, []);

  useEffect(() => () => cleanupRef.current?.(), []);

  const start = useCallback((e: MouseEvent, options: DragResizeOptions) => {
    e.preventDefault();
    cleanupRef.current?.();
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;
    document.body.style.cursor = options.cursor;
    document.body.style.userSelect = 'none';
    let finished = false;
    const move = (ev: MouseEvent) => {
      options.onMove(ev);
    };
    const finish = () => {
      if (finished) return;
      finished = true;
      document.removeEventListener('mousemove', move);
      document.removeEventListener('mouseup', finish);
      window.removeEventListener('blur', finish);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      if (cleanupRef.current === finish) cleanupRef.current = null;
      options.onEnd?.();
    };
    cleanupRef.current = finish;
    document.addEventListener('mousemove', move);
    document.addEventListener('mouseup', finish);
    window.addEventListener('blur', finish);
  }, []);

  return { start, cancel };
}
