// Bottom-right balloon notifications (IntelliJ style): transient toasts and background
// operation progress (docs/CONTRACTS.md §3 `toast` / `progress` events).
// `ShellToastHost` isolates toast state, auto-dismiss timers, and `appToastEvent` updates from App().

import { memo } from 'preact/compat';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { BrowserPreviewError, CancelledError, events, listenEvent } from '../lib/rpc';
import type { ProgressEvent } from '../types/bindings';
import { errorText, nextToastId, TOAST_LIMIT, type ToastTimer } from './shellTypes';

/** Toast level of the shell; the backend's `warn` maps to `warning`, `success` is shell-internal. */
export type ShellToastLevel = 'info' | 'success' | 'warning' | 'error';

export interface ShellToast {
  id: string;
  level: ShellToastLevel;
  title: string;
  message?: string;
  /** Auto dismiss delay; omitted = shell default (5000ms). */
  durationMs?: number;
}

const TOAST_ICONS: Record<ShellToastLevel, string> = {
  info: 'general/informationDialog',
  success: 'general/successDialog',
  warning: 'general/warningDialog',
  error: 'general/errorDialog',
};

export interface ToastHostProps {
  toasts: ShellToast[];
  progress: ProgressEvent[];
  /** Dismisses one balloon (its timer is cleared by the shell). */
  onDismiss?: (id: string) => void;
  /** Hovering a balloon pauses its auto-dismiss timer. */
  onPause?: (id: string) => void;
  onResume?: (id: string) => void;
}

export const ToastHost = memo(function ToastHost({ toasts, progress, onDismiss, onPause, onResume }: ToastHostProps) {
  return (
    // `aria-live="polite"` announces balloons without interrupting the workbench (screen readers).
    <div class="toast-host" aria-live="polite" aria-relevant="additions text">
      {progress.map((p) => (
        <div class="shell-toast progress" key={p.id}>
          {p.done ? <Icon name="general/greenCheckmark" /> : <span class="ui-spinner" />}
          <div class="toast-body">
            <div class="toast-title">{p.title}</div>
            {p.message && <div class="toast-message">{p.message}</div>}
            <div class={`toast-bar ${p.fraction == null && !p.done ? 'indeterminate' : ''}`}>
              {p.fraction != null && <div class="fill" style={{ width: `${Math.round(p.fraction * 100)}%` }} />}
            </div>
          </div>
        </div>
      ))}
      {toasts.map((x) => (
        <div
          class={`shell-toast ${x.level}`}
          key={x.id}
          onMouseEnter={() => onPause?.(x.id)}
          onMouseLeave={() => onResume?.(x.id)}
          onFocusIn={() => onPause?.(x.id)}
          onFocusOut={() => onResume?.(x.id)}
        >
          <Icon name={TOAST_ICONS[x.level]} />
          <div class="toast-body">
            <div class="toast-title">{x.title}</div>
            {x.message && <div class="toast-message">{x.message}</div>}
          </div>
          {onDismiss && (
            <button
              type="button"
              class="toast-close"
              aria-label={t('Dismiss')}
              data-tip={t('Dismiss')}
              onClick={() => onDismiss(x.id)}
            >
              <Icon name="general/closeSmall" size={12} />
            </button>
          )}
        </div>
      ))}
    </div>
  );
});

export interface ShellToastController {
  push: (toast: ShellToast) => void;
  reportError: (e: unknown) => void;
  subscribe: (handler: (toast: ShellToast) => void) => () => void;
}

export function createToastController(): ShellToastController {
  let listener: ((toast: ShellToast) => void) | null = null;
  let pending: ShellToast[] = [];
  const push = (toast: ShellToast) => {
    if (listener) {
      listener(toast);
    } else {
      pending = [...pending.slice(-(TOAST_LIMIT - 1)), toast];
    }
  };
  return {
    push,
    /** Toasts a failure unless it is a cancellation (silent) or the browser-preview state (bannered). */
    reportError: (e: unknown) => {
      if (e instanceof CancelledError || e instanceof BrowserPreviewError) return;
      push({ id: nextToastId(), level: 'error', title: t('Error'), message: errorText(e) });
    },
    subscribe: (handler) => {
      listener = handler;
      if (pending.length) {
        const queued = pending;
        pending = [];
        for (const toast of queued) handler(toast);
      }
      return () => {
        if (listener === handler) listener = null;
      };
    },
  };
}

export const ShellToastHost = memo(function ShellToastHost({
  controller,
  progress,
}: {
  controller: ShellToastController;
  progress: ProgressEvent[];
}) {
  const [toasts, setToasts] = useState<ShellToast[]>([]);
  const toastTimers = useRef(new Map<string, ToastTimer>());
  const toastsRef = useRef<ShellToast[]>([]);

  const dismissToast = useCallback((id: string) => {
    const timer = toastTimers.current.get(id);
    if (timer) {
      clearTimeout(timer.handle);
      toastTimers.current.delete(id);
    }
    const next = toastsRef.current.filter((x) => x.id !== id);
    toastsRef.current = next;
    setToasts(next);
  }, []);

  const pushToast = useCallback(
    (toast: ShellToast) => {
      // Dropped toasts must not leave their timers behind.
      const overflow = toastsRef.current.length + 1 - TOAST_LIMIT;
      if (overflow > 0) {
        for (const dropped of toastsRef.current.slice(0, overflow)) {
          const timer = toastTimers.current.get(dropped.id);
          if (timer) {
            clearTimeout(timer.handle);
            toastTimers.current.delete(dropped.id);
          }
        }
      }
      const next = [...toastsRef.current.slice(-(TOAST_LIMIT - 1)), toast];
      toastsRef.current = next;
      setToasts(next);
      const ms = toast.durationMs ?? 5000;
      const previous = toastTimers.current.get(toast.id);
      if (previous) clearTimeout(previous.handle);
      const handle = window.setTimeout(() => dismissToast(toast.id), ms);
      toastTimers.current.set(toast.id, { handle, deadline: performance.now() + ms, remaining: ms, paused: false });
    },
    [dismissToast],
  );

  /** Hovering a balloon pauses its auto-dismiss, so it can be read and dismissed by hand. */
  const pauseToast = useCallback((id: string) => {
    const timer = toastTimers.current.get(id);
    if (!timer || timer.paused) return;
    clearTimeout(timer.handle);
    timer.paused = true;
    timer.remaining = Math.max(300, timer.deadline - performance.now());
  }, []);

  const resumeToast = useCallback(
    (id: string) => {
      const timer = toastTimers.current.get(id);
      if (!timer || !timer.paused) return;
      timer.paused = false;
      timer.handle = window.setTimeout(() => dismissToast(id), timer.remaining);
      timer.deadline = performance.now() + timer.remaining;
    },
    [dismissToast],
  );

  useEffect(() => {
    const offController = controller.subscribe(pushToast);
    const offEvent = listenEvent(events.appToastEvent, (p) => {
      const toast = p.toast;
      // The backend severity (ToastLevel) maps onto the shell's balloon levels.
      const level: ShellToastLevel = toast.level === 'error' ? 'error' : toast.level === 'warn' ? 'warning' : 'info';
      pushToast({
        id: toast.id || nextToastId(),
        level,
        title: toast.title,
        message: toast.message ?? undefined,
        durationMs: toast.durationMs ?? undefined,
      });
    });
    return () => {
      offController();
      offEvent();
      for (const timer of toastTimers.current.values()) clearTimeout(timer.handle);
      toastTimers.current.clear();
    };
  }, [controller, pushToast]);

  return (
    <ToastHost
      toasts={toasts}
      progress={progress}
      onDismiss={dismissToast}
      onPause={pauseToast}
      onResume={resumeToast}
    />
  );
});
