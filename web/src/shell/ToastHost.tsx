// Bottom-right balloon notifications (IntelliJ style): transient toasts and background
// operation progress (docs/CONTRACTS.md §3 `toast` / `progress` events). Purely presentational;
// lifetimes are managed by App.tsx.

import { Icon } from '../lib/icons';
import type { ProgressEvent } from '../types/generated';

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

export function ToastHost({ toasts, progress }: { toasts: ShellToast[]; progress: ProgressEvent[] }) {
  return (
    <div class="toast-host">
      {progress.map(p => (
        <div class="toast progress" key={p.id}>
          {p.done ? <Icon name="general/greenCheckmark" /> : <span class="spinner" />}
          <div class="toast-body">
            <div class="toast-title">{p.title}</div>
            {p.message && <div class="toast-message">{p.message}</div>}
            <div class={`toast-bar ${p.fraction === undefined ? 'indeterminate' : ''}`}>
              {p.fraction !== undefined && <div class="fill" style={{ width: `${Math.round(p.fraction * 100)}%` }} />}
            </div>
          </div>
        </div>
      ))}
      {toasts.map(x => (
        <div class={`toast ${x.level}`} key={x.id}>
          <Icon name={TOAST_ICONS[x.level]} />
          <div class="toast-body">
            <div class="toast-title">{x.title}</div>
            {x.message && <div class="toast-message">{x.message}</div>}
          </div>
        </div>
      ))}
    </div>
  );
}
