// Isolated resizable Git Console drawer: subscribes directly to `appConsoleEvent` and owns
// console line state + drag-resize lifecycle so high-frequency output never re-renders App().

import { memo } from 'preact/compat';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { commands, events, fire, listenEvent, persist } from '../lib/rpc';
import { useDragResize } from '../lib/useDragResize';
import type { ConsoleLineEvent } from '../types/bindings';
import { GitConsole } from './GitConsole';
import { boundedHistory } from './shellTypes';

export interface ConsoleHistorySnapshot {
  lines: ConsoleLineEvent[];
  limit?: number;
}

export interface ConsoleDrawerProps {
  visible: boolean;
  height: number;
  lineLimit: number | undefined;
  lineLimitRef: { readonly current: number | undefined };
  initialHistory: ConsoleHistorySnapshot | null;
  onHeightChange: (height: number) => void;
  onCollapse: () => void;
}

export const ConsoleDrawer = memo(function ConsoleDrawer({
  visible,
  height,
  lineLimit,
  lineLimitRef,
  initialHistory,
  onHeightChange,
  onCollapse,
}: ConsoleDrawerProps) {
  const [lines, setLines] = useState<ConsoleLineEvent[]>([]);
  const clearEpochRef = useRef(0);
  const heightRef = useRef(height);
  heightRef.current = height;
  const { start: startDrag, cancel: cancelDrag } = useDragResize();

  useEffect(() => {
    return listenEvent(events.appConsoleEvent, (p) =>
      setLines((prev) => boundedHistory([...prev, p.line], lineLimitRef.current)),
    );
  }, [lineLimitRef]);

  useEffect(() => {
    if (!initialHistory || clearEpochRef.current !== 0) return;
    setLines(boundedHistory(initialHistory.lines, initialHistory.limit ?? lineLimitRef.current));
  }, [initialHistory, lineLimitRef]);

  useEffect(() => {
    setLines((prev) => boundedHistory(prev, lineLimit));
  }, [lineLimit]);

  useEffect(() => {
    if (!visible) cancelDrag();
  }, [visible, cancelDrag]);

  const clearConsole = useCallback(() => {
    clearEpochRef.current++;
    fire(commands.appClearConsole());
    setLines([]);
  }, []);

  const startConsoleDrag = useCallback(
    (e: MouseEvent) => {
      const startY = e.clientY;
      const startHeight = heightRef.current;
      startDrag(e, {
        cursor: 'row-resize',
        onMove: (ev) => {
          // Height follows the pointer delta (never the absolute window position of the splitter).
          const max = Math.max(120, startHeight + startY - 38);
          const h = Math.max(120, Math.min(max, startHeight + (startY - ev.clientY)));
          heightRef.current = h;
          onHeightChange(h);
        },
        onEnd: () => persist('shell.consoleHeight', heightRef.current),
      });
    },
    [startDrag, onHeightChange],
  );

  if (!visible) return null;

  return (
    <>
      <div class="shell-console-resizer" onMouseDown={startConsoleDrag} />
      <div class="shell-console" style={{ height: `${height}px` }}>
        <GitConsole lines={lines} onClear={clearConsole} onCollapse={onCollapse} />
      </div>
    </>
  );
});
