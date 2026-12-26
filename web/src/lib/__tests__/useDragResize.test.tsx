import { cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useDragResize } from '../useDragResize';

afterEach(() => {
  cleanup();
  document.body.style.cursor = '';
  document.body.style.userSelect = '';
});

function Harness({
  cursor = 'col-resize',
  onMove,
  onEnd,
  onReady,
}: {
  cursor?: 'col-resize' | 'row-resize';
  onMove: (ev: MouseEvent) => void;
  onEnd?: () => void;
  onReady?: (cancel: () => void) => void;
}) {
  const { start, cancel } = useDragResize();
  onReady?.(cancel);
  return (
    <button type="button" onMouseDown={(e) => start(e, { cursor, onMove, onEnd })}>
      drag
    </button>
  );
}

describe('useDragResize', () => {
  it('tracks mousemove, restores styles on mouseup, and ignores moves after mouseup', () => {
    document.body.style.cursor = 'pointer';
    document.body.style.userSelect = 'text';
    const onMove = vi.fn();
    const onEnd = vi.fn();
    const { getByRole } = render(<Harness cursor="col-resize" onMove={onMove} onEnd={onEnd} />);

    const downAllowed = fireEvent.mouseDown(getByRole('button'), { clientX: 10, cancelable: true });
    expect(downAllowed).toBe(false);
    expect(document.body.style.cursor).toBe('col-resize');
    expect(document.body.style.userSelect).toBe('none');

    fireEvent.mouseMove(document, { clientX: 120 });
    expect(onMove).toHaveBeenCalledTimes(1);
    expect(onMove.mock.calls[0][0].clientX).toBe(120);

    fireEvent.mouseUp(document);
    expect(onEnd).toHaveBeenCalledTimes(1);
    expect(document.body.style.cursor).toBe('pointer');
    expect(document.body.style.userSelect).toBe('text');

    fireEvent.mouseMove(document, { clientX: 250 });
    fireEvent.mouseUp(document);
    expect(onMove).toHaveBeenCalledTimes(1);
    expect(onEnd).toHaveBeenCalledTimes(1);
  });

  it('ends the drag cleanly on window blur', () => {
    document.body.style.cursor = 'default';
    document.body.style.userSelect = 'auto';
    const onMove = vi.fn();
    const onEnd = vi.fn();
    const { getByRole } = render(<Harness cursor="row-resize" onMove={onMove} onEnd={onEnd} />);

    fireEvent.mouseDown(getByRole('button'), { clientY: 50 });
    expect(document.body.style.cursor).toBe('row-resize');
    expect(document.body.style.userSelect).toBe('none');

    fireEvent(window, new Event('blur'));
    expect(onEnd).toHaveBeenCalledTimes(1);
    expect(document.body.style.cursor).toBe('default');
    expect(document.body.style.userSelect).toBe('auto');

    fireEvent.mouseMove(document, { clientY: 200 });
    expect(onMove).not.toHaveBeenCalled();
  });

  it('cleans up an active drag when re-dragging, cancelling, or unmounting', () => {
    document.body.style.cursor = 'crosshair';
    document.body.style.userSelect = 'text';
    const onMove = vi.fn();
    const onEnd = vi.fn();
    let cancelFn: () => void = () => {};
    const { getByRole, unmount } = render(
      <Harness
        cursor="col-resize"
        onMove={onMove}
        onEnd={onEnd}
        onReady={(cancel) => {
          cancelFn = cancel;
        }}
      />,
    );

    const handle = getByRole('button');
    fireEvent.mouseDown(handle, { clientX: 10 });
    fireEvent.mouseDown(handle, { clientX: 20 });
    expect(onEnd).toHaveBeenCalledTimes(1);
    expect(document.body.style.cursor).toBe('col-resize');
    expect(document.body.style.userSelect).toBe('none');

    fireEvent.mouseMove(document, { clientX: 90 });
    expect(onMove).toHaveBeenCalledTimes(1);

    cancelFn();
    expect(onEnd).toHaveBeenCalledTimes(2);
    expect(document.body.style.cursor).toBe('crosshair');
    expect(document.body.style.userSelect).toBe('text');

    fireEvent.mouseDown(handle, { clientX: 30 });
    expect(document.body.style.cursor).toBe('col-resize');
    unmount();
    expect(onEnd).toHaveBeenCalledTimes(3);
    expect(document.body.style.cursor).toBe('crosshair');
    expect(document.body.style.userSelect).toBe('text');

    fireEvent.mouseMove(document, { clientX: 300 });
    expect(onMove).toHaveBeenCalledTimes(1);
  });
});
