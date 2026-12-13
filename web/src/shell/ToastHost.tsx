// Bottom-right balloon notifications (IntelliJ style): transient toasts and background
// operation progress (docs/CONTRACTS.md §3 `toast` / `progress` events). Purely presentational;
// lifetimes are managed by App.tsx (which also owns the auto-dismiss timers that hovering pauses).

import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { ProgressEvent } from '../types/bindings';

/** Toast level of the shell; the backend's `warn` maps to `warning`, `success` is shell-internal. */
export type ShellToastLevel = 'info' | 'success' | 'warning' | 'error';

export interface ShellToast {
  id: string;
  level: ShellToastLevel;
  title: string;
  message?: string;
  /** Auto dismiss delay; omitted = shell default (App.tsx). */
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

export function ToastHost({ toasts, progress, onDismiss, onPause, onResume }: ToastHostProps) {
  return (
    // `aria-live="polite"` announces balloons without interrupting the workbench (screen readers).
    <div class="toast-host" aria-live="polite" aria-relevant="additions text">
      {progress.map((p) => (
        <div class="toast progress" key={p.id}>
          {p.done ? <Icon name="general/greenCheckmark" /> : <span class="spinner" />}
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
          class={`toast ${x.level}`}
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
}
