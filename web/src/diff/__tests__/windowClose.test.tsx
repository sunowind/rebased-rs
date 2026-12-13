import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { useEffect } from 'preact/hooks';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { useDiffWindowClose } from '../windowClose';

const desktop = vi.hoisted(() => ({
  destroy: vi.fn(async () => undefined),
  subscribe: vi.fn(),
  unlisten: vi.fn(),
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ destroy: desktop.destroy, onCloseRequested: desktop.subscribe }),
}));

let requestNative: ((event: { preventDefault: () => void }) => void) | undefined;

function Harness({ save }: { save?: () => Promise<boolean> }) {
  const { onDirtyChange, onRegisterSave, onError, confirmation, notice } = useDiffWindowClose(true, 'a.txt');
  useEffect(() => {
    if (!save) return;
    onRegisterSave(async () => {
      try {
        const saved = await save();
        if (saved) onDirtyChange(false);
        return saved;
      } catch (error) {
        onError(error);
        return false;
      }
    });
    return () => onRegisterSave(null);
  }, [onDirtyChange, onError, onRegisterSave, save]);
  return (
    <>
      <textarea aria-label="Working copy" onInput={() => onDirtyChange(true)} />
      {notice}
      {confirmation}
    </>
  );
}

const editor = () => screen.getByRole('textbox') as HTMLTextAreaElement;
const edit = () => fireEvent.input(editor(), { target: { value: 'unsaved work' } });
const pressEscape = () => fireEvent.keyDown(editor(), { key: 'Escape' });
const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
const dialog = () => screen.queryByRole('dialog');

function nativeClose() {
  const preventDefault = vi.fn();
  act(() => requestNative!({ preventDefault }));
  return preventDefault;
}

// jsdom models the dialog's open state, but has no native modal methods.
const dialogPrototype = HTMLDialogElement.prototype;
const nativeModalMethods = Object.getOwnPropertyDescriptors(dialogPrototype);
beforeAll(() => {
  Object.defineProperties(dialogPrototype, {
    showModal: {
      configurable: true,
      value(this: HTMLDialogElement) {
        this.open = true;
      },
    },
    close: {
      configurable: true,
      value(this: HTMLDialogElement) {
        this.open = false;
      },
    },
  });
});
afterAll(() => {
  for (const name of ['showModal', 'close'] as const) {
    const original = nativeModalMethods[name];
    if (original) Object.defineProperty(dialogPrototype, name, original);
    else Reflect.deleteProperty(dialogPrototype, name);
  }
});

beforeEach(() => {
  requestNative = undefined;
  desktop.destroy.mockReset().mockResolvedValue(undefined);
  desktop.unlisten.mockClear();
  desktop.subscribe.mockReset().mockImplementation(async (callback) => {
    requestNative = callback;
    return desktop.unlisten;
  });
});
afterEach(cleanup);

describe('standalone Diff window close', () => {
  it('leaves clean native close uninterrupted and closes a clean buffer with Escape', () => {
    render(<Harness />);
    expect(nativeClose()).not.toHaveBeenCalled();
    expect(dialog()).toBeNull();
    pressEscape();
    expect(desktop.destroy).toHaveBeenCalledTimes(1);
  });

  it('guards native close and Escape; Cancel keeps the buffer and Discard closes', () => {
    render(<Harness />);
    edit();
    expect(nativeClose()).toHaveBeenCalledTimes(1);
    expect(desktop.destroy).not.toHaveBeenCalled();
    click('Cancel');
    expect(editor().value).toBe('unsaved work');
    pressEscape();
    expect(screen.getByRole('dialog', { name: 'Unsaved changes in a.txt' })).not.toBeNull();
    click('Discard & Close');
    expect(desktop.destroy).toHaveBeenCalledTimes(1);
    expect(nativeClose()).not.toHaveBeenCalled();
  });

  it('leaves the draft open when saving fails, then only closes after a verified save', async () => {
    const save = vi
      .fn<() => Promise<boolean>>()
      .mockRejectedValueOnce(new Error('Permission denied'))
      .mockResolvedValueOnce(true);
    render(<Harness save={save} />);
    edit();
    pressEscape();
    click('Save and Close');
    await waitFor(() => expect(dialog()).toBeNull());
    expect(screen.getByRole('alert').textContent).toContain('Permission denied');
    expect(desktop.destroy).not.toHaveBeenCalled();
    expect(editor().value).toBe('unsaved work');
    pressEscape();
    click('Save and Close');
    await waitFor(() => expect(desktop.destroy).toHaveBeenCalledTimes(1));
    expect(save).toHaveBeenCalledTimes(2);
  });

  it('does not close when the editor cannot confirm that its latest buffer was saved', async () => {
    const save = vi.fn(async () => false);
    render(<Harness save={save} />);
    edit();
    pressEscape();
    click('Save and Close');
    await waitFor(() => expect(dialog()).toBeNull());
    expect(desktop.destroy).not.toHaveBeenCalled();
    expect(nativeClose()).toHaveBeenCalledTimes(1);
  });

  it('keeps guarding the unsaved buffer if the approved native destroy is rejected', async () => {
    desktop.destroy.mockRejectedValueOnce(new Error('Window could not close'));
    render(<Harness />);
    edit();
    expect(nativeClose()).toHaveBeenCalledTimes(1);
    click('Discard & Close');
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('Window could not close'));
    expect(editor().value).toBe('unsaved work');
    expect(nativeClose()).toHaveBeenCalledTimes(1);
    click('Cancel');
    expect(desktop.destroy).toHaveBeenCalledTimes(1);
    expect(editor().value).toBe('unsaved work');
  });

  it('unsubscribes from native close even if registration finishes after unmount', async () => {
    const { unmount } = render(<Harness />);
    unmount();
    await waitFor(() => expect(desktop.unlisten).toHaveBeenCalledTimes(1));
  });
});
