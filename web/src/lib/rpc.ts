// Tauri 2 transport adapter for typed `tauri-specta` commands & events (`web/src/types/bindings.ts`).
//
// Outside the Tauri webview (browser preview via `pnpm --dir web dev` without `?mock=1`) every
// command rejects with BrowserPreviewError instead of crashing, so the shell can show a hint page.

import { commands as rawCommands, events as rawEvents } from '../types/bindings';
import type { RpcError as RpcErrorDto } from '../types/bindings';

declare global {
  interface Window {
    /** Injected by the Tauri runtime before any webview code runs. */
    __TAURI_INTERNALS__?: unknown;
  }
}

/** True inside the Tauri webview; false in a plain browser (vite dev preview). */
export const inTauriShell: boolean = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** User cancelled an operation (Esc in a dialog, cancelled progress). Silently ignorable by callers. */
export class CancelledError extends Error {
  constructor(message = 'Cancelled') {
    super(message);
    this.name = 'CancelledError';
  }
}

/** A structured RPC failure ({ code, message, cancelled? }, docs/CONTRACTS.md §2.2). */
export class RpcCallError extends Error {
  readonly code: string;
  readonly cancelled: boolean;
  constructor(code: string, message: string, cancelled: boolean) {
    super(message);
    this.name = 'RpcCallError';
    this.code = code;
    this.cancelled = cancelled;
  }
}

/** Thrown by every call outside the Tauri webview (browser preview), instead of a transport crash. */
export class BrowserPreviewError extends Error {
  constructor() {
    super('RPC is unavailable in the browser preview: run the Rebased desktop app (Tauri shell)');
    this.name = 'BrowserPreviewError';
  }
}

/** Normalizes a Tauri invoke rejection into a CancelledError / RpcCallError. */
export function toRpcError(e: unknown): Error {
  if (e instanceof Error) return e;
  if (typeof e === 'object' && e !== null && 'code' in e && 'message' in e) {
    const err = e as RpcErrorDto;
    if (err.cancelled === true) return new CancelledError(err.message);
    return new RpcCallError(String(err.code), String(err.message), false);
  }
  return new RpcCallError('rpc.unknown', String(e), false);
}

/**
 * Strongly typed Tauri Specta commands wrapped with `inTauriShell` guards and
 * `CancelledError` / `RpcCallError` error normalization.
 */
export const commands: typeof rawCommands = new Proxy(rawCommands, {
  get(target, prop) {
    const fn = Reflect.get(target, prop);
    if (typeof fn !== 'function') return fn;
    return async (...args: unknown[]) => {
      if (!inTauriShell) throw new BrowserPreviewError();
      try {
        return await (fn as (...a: unknown[]) => Promise<unknown>)(...args);
      } catch (e) {
        throw toRpcError(e);
      }
    };
  },
}) as typeof rawCommands;

export { rawEvents as events };

export interface ListenableEvent<T> {
  listen: (cb: (event: { payload: T }) => void) => Promise<() => void>;
}

/**
 * Subscribes to a `tauri-specta` typed event with a synchronous cleanup handle
 * (handles React unmount before async `listen()` resolves and no-ops outside Tauri).
 */
export function listenEvent<T>(ev: ListenableEvent<T>, cb: (payload: T) => void): () => void {
  if (!inTauriShell) return () => undefined;
  let unlisten: (() => void) | undefined;
  let cancelled = false;
  void ev
    .listen((e) => {
      if (!cancelled) cb(e.payload);
    })
    .then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    })
    .catch(() => undefined);
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

/** Fire-and-forget command invocation: errors surface via backend toast events. */
export function fire(promise: Promise<unknown>): void {
  void promise.catch(() => undefined);
}

// ---------------------------------------------------------------- Small UI-state persistence

const storageKey = (scope: string, key: string) => `rebased:${scope}:${key}`;

/** Persists small UI state (panel sizes, toggles) across webview reloads, in localStorage. */
export function persisted<T>(key: string, def: T, scope = 'app'): T {
  try {
    const raw = localStorage.getItem(storageKey(scope, key));
    return raw === null ? def : (JSON.parse(raw) as T);
  } catch {
    return def;
  }
}

export function persist(key: string, value: unknown, scope = 'app'): void {
  try {
    localStorage.setItem(storageKey(scope, key), JSON.stringify(value));
  } catch {
    // Storage unavailable (private mode): the state just does not survive a reload.
  }
}
