// Tauri 2 transport adapter for the host <-> webview protocol (docs/CONTRACTS.md §2).
//
// The frontend calls `invoke('rpc', { scope, method, params })` and receives backend events over a single
// `listen('rpc:evt')` subscription, dispatched by (scope, name). The call surface keeps the shape the
// Wave 1A component library was written against (call / send / on / persisted / persist), plus a
// `createScopedRpc(scope)` factory for routed scopes like `log:<tabId>` / `merge:<sessionId>`.
//
// Outside the Tauri webview (browser preview via `pnpm --dir web dev`) every call rejects with
// BrowserPreviewError instead of crashing, so the shell can show a hint page.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { commands as rawCommands, events as rawEvents } from '../types/bindings';
import type { RpcEvent, RpcError as RpcErrorDto, ThemeClass } from '../types/bindings';
import { applyTheme } from './theme';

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
    .listen(e => {
      if (!cancelled) cb(e.payload);
    })
    .then(fn => {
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

/** Calls a host handler of `scope` and waits for its result. Cancelled rejections throw CancelledError. */
export async function call<T = unknown>(method: string, params?: unknown, scope = 'app'): Promise<T> {
  if (!inTauriShell) throw new BrowserPreviewError();
  try {
    return await invoke<T>('rpc', { scope, method, params });
  } catch (e) {
    throw toRpcError(e);
  }
}

/** Calls a host handler, ignoring the result and all errors (host-side errors surface as toast events). */
export function send(method: string, params?: unknown, scope = 'app'): void {
  void call(method, params, scope).catch(() => undefined);
}

type Listener = (data: unknown) => void;

const listeners = new Map<string, Set<Listener>>();
const listenerKey = (scope: string, name: string) => `${scope}\u0000${name}`;

let listenStarted = false;

/** Starts the single `rpc:evt` subscription on the first `on()` call. */
async function ensureListener(): Promise<void> {
  if (!inTauriShell || listenStarted) return;
  listenStarted = true;
  try {
    await listen<RpcEvent>('rpc:evt', ev => dispatch(ev.payload));
  } catch (e) {
    listenStarted = false;
    console.error('rpc: rpc:evt subscription failed', e);
  }
}

function dispatch(evt: RpcEvent): void {
  if (evt.scope === 'app' && evt.name === 'theme') {
    const d = evt.data as { themeClass: ThemeClass; dark: boolean };
    applyTheme({ themeClass: d.themeClass, dark: d.dark });
  }
  listeners.get(listenerKey(evt.scope, evt.name))?.forEach(l => l(evt.data));
}

/** Subscribes to a host event of `scope`. Returns an unsubscribe function. */
export function on<T = unknown>(name: string, cb: (data: T) => void, scope = 'app'): () => void {
  const key = listenerKey(scope, name);
  let set = listeners.get(key);
  if (!set) listeners.set(key, (set = new Set()));
  set.add(cb as Listener);
  void ensureListener();
  return () => {
    set!.delete(cb as Listener);
  };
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

// ---------------------------------------------------------------- Scoped RPC factory

export interface ScopedRpc {
  /** The scope every call of this instance is routed to (`app`, `log:<tabId>`, `merge:<sessionId>`, ...). */
  readonly scope: string;
  call<T = unknown>(method: string, params?: unknown): Promise<T>;
  send(method: string, params?: unknown): void;
  on<T = unknown>(name: string, cb: (data: T) => void): () => void;
  persisted<T>(key: string, def: T): T;
  persist(key: string, value: unknown): void;
}

/** Creates a call surface bound to one routed scope, for `<LogTabView>` / `<MergeWindow>` and later waves. */
export function createScopedRpc(scope: string): ScopedRpc {
  return {
    scope,
    call: <T = unknown>(method: string, params?: unknown) => call<T>(method, params, scope),
    send: (method: string, params?: unknown) => send(method, params, scope),
    on: <T = unknown>(name: string, cb: (data: T) => void) => on<T>(name, cb, scope),
    persisted: <T>(key: string, def: T) => persisted<T>(key, def, scope),
    persist: (key: string, value: unknown) => persist(key, value, scope),
  };
}
