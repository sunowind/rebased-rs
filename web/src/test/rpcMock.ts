// Shared RPC transport double for the web tests (Wave 4): one place that fakes
// `web/src/lib/rpc.ts`, so no test file has to repeat the `call` / `send` / `on` /
// `createScopedRpc` / `persisted` boilerplate.
//
// Usage (the `vi.mock` factory is lazy, so the dynamic import resolves to this same instance):
//
//   import { rpcTransport } from '../../test/rpcMock';
//   vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
//
//   beforeEach(() => {
//     rpcTransport.reset();
//     rpcTransport.reply('rows', { start: 0, rows: [], total: 0, done: true, gen: 1 });
//   });
//
// Every call is recorded (`calls`, `callsOf`, `last`) with its scope, so the routed scopes
// (`log:<tabId>`, `commit`, `dialog:<id>`, ...) are assertable without extra plumbing. Replies may
// be plain values or functions of the call params; a method without a reply rejects with a readable
// error, so a test never passes on an accidental `undefined`.

import { vi } from 'vitest';
import type { ScopedRpc } from '../lib/rpc';

/** One recorded RPC call of any scope. */
export interface RecordedCall {
  scope: string;
  method: string;
  params: Record<string, unknown>;
  args?: unknown[];
}

/** Reply of one method: a value, or a function of the params (may throw / reject). */
export type RpcReply = unknown | ((params: Record<string, unknown>, call: RecordedCall) => unknown);

type Handler = (params: Record<string, unknown>, call: RecordedCall) => unknown;
type Listener = (data: unknown) => void;

/** A promise the test settles by hand (`resolve` / `reject`), for in-flight assertions. */
export interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (error: unknown) => void;
}

export function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const asHandler = (reply: RpcReply): Handler => (typeof reply === 'function' ? (reply as Handler) : () => reply);

/** Fake of the `web/src/lib/rpc.ts` surface, shared by the component tests of this suite. */
export class RpcTransport {
  /** Every call, in order. */
  readonly calls: RecordedCall[] = [];
  /** `call` mock: `(method, params, scope)`. */
  readonly call = vi.fn((method: string, params?: unknown, scope = 'app') => this.invoke(scope, method, params));
  /** `send` mock: records the call and swallows the result, like the real fire-and-forget send. */
  readonly send = vi.fn((method: string, params?: unknown, scope = 'app') => {
    void this.invoke(scope, method, params).catch(() => undefined);
  });
  /** `on` mock: records the subscription and returns the unsubscribe function. */
  readonly on = vi.fn((name: string, cb: (data: never) => void, scope = 'app') => this.subscribe(scope, name, cb as Listener));

  private readonly handlers = new Map<string, Handler>();
  private readonly listeners = new Map<string, Set<Listener>>();
  private readonly storage = new Map<string, unknown>();

  /** Answers `method` with `reply` (value or function of the params). Chainable. */
  reply(method: string, reply: RpcReply): this {
    this.handlers.set(method, asHandler(reply));
    return this;
  }

  /** Answers several methods at once. */
  replies(replies: Record<string, RpcReply>): this {
    for (const [method, reply] of Object.entries(replies)) this.reply(method, reply);
    return this;
  }

  /** Removes the reply of `method`, so it rejects again. */
  drop(method: string): this {
    this.handlers.delete(method);
    return this;
  }

  /** Initial persisted (localStorage-like) value of `scope:key`. */
  persistedValue(scope: string, key: string, value: unknown): this {
    this.storage.set(`${scope}\u0000${key}`, value);
    return this;
  }

  /** The recorded calls of `method` (any scope). */
  callsOf(method: string): RecordedCall[] {
    return this.calls.filter(c => c.method === method);
  }

  /** The last recorded call of `method`, if any. */
  last(method: string): RecordedCall | undefined {
    const list = this.callsOf(method);
    return list[list.length - 1];
  }

  /** Params of the last recorded call of `method` (throws when it was never called). */
  paramsOf(method: string): Record<string, unknown> {
    const call = this.last(method);
    if (!call) throw new Error(`no RPC call recorded for "${method}"`);
    return call.params;
  }

  /** Methods in call order (handy for "nothing else happened" assertions). */
  methods(): string[] {
    return this.calls.map(c => c.method);
  }

  /** Emits a host event to the subscribers of `scope:name` (`log:<tabId>` / `refresh`, ...). */
  emit(scope: string, name: string, data?: unknown): void {
    this.listeners.get(`${scope}\u0000${name}`)?.forEach(l => l(data));
  }

  /** Subscribers currently registered for `scope:name`. */
  listenerCount(scope: string, name: string): number {
    return this.listeners.get(`${scope}\u0000${name}`)?.size ?? 0;
  }

  /** Resets the recorded calls, the replies, the subscriptions and the persisted state. */
  reset(): void {
    this.calls.length = 0;
    this.handlers.clear();
    this.listeners.clear();
    this.storage.clear();
    this.call.mockClear();
    this.send.mockClear();
    this.on.mockClear();
  }

  /** Emits a `tauri-specta` typed event payload to listeners registered on `events[eventName]`. */
  emitEvent(eventName: string, payload?: unknown): void {
    this.emit('events', eventName, payload);
  }

  private commandsProxy(): Record<string, (...args: unknown[]) => Promise<unknown>> {
    return new Proxy(
      {},
      {
        get: (_target, prop) => {
          if (typeof prop !== 'string') return undefined;
          return (...args: unknown[]) => {
            let scope = 'commands';
            let params: Record<string, unknown> = {};
            if (args.length === 1) {
              const a0 = args[0];
              if (typeof a0 === 'string') {
                scope = a0;
              } else if (a0 && typeof a0 === 'object' && !Array.isArray(a0)) {
                params = a0 as Record<string, unknown>;
              } else if (a0 !== undefined) {
                params = { value: a0 };
              }
            } else if (args.length >= 2) {
              scope = String(args[0]);
              const a1 = args[1];
              if (a1 && typeof a1 === 'object' && !Array.isArray(a1)) {
                params = a1 as Record<string, unknown>;
              } else if (a1 !== undefined) {
                params = { payload: a1 };
              }
            }
            return this.invoke(scope, prop, params, args);
          };
        },
      },
    );
  }

  private eventsProxy(): Record<string, { listen: (cb: (event: { payload: unknown }) => void) => Promise<() => void> }> {
    return new Proxy(
      {},
      {
        get: (_target, prop) => {
          if (typeof prop !== 'string') return undefined;
          return {
            listen: (cb: (event: { payload: unknown }) => void) => {
              const unsub = this.subscribe('events', prop, data => cb({ payload: data }));
              return Promise.resolve(unsub);
            },
          };
        },
      },
    );
  }

  /** The mocked `web/src/lib/rpc.ts` module exports. */
  module(): Record<string, unknown> {
    const commands = this.commandsProxy();
    const events = this.eventsProxy();
    return {
      commands,
      events,
      listenEvent: <T,>(ev: { listen: (cb: (e: { payload: T }) => void) => Promise<() => void> }, cb: (payload: T) => void) => {
        let unlisten: (() => void) | undefined;
        let cancelled = false;
        void ev.listen(e => {
          if (!cancelled) cb(e.payload);
        }).then(fn => {
          if (cancelled) fn();
          else unlisten = fn;
        });
        return () => {
          cancelled = true;
          unlisten?.();
        };
      },
      fire: (p: Promise<unknown>) => {
        void p.catch(() => undefined);
      },
      toRpcError: (e: unknown) => (e instanceof Error ? e : new Error(String(e))),
      call: this.call,
      send: this.send,
      on: this.on,
      createScopedRpc: (scope: string) => this.scoped(scope),
      persisted: (key: string, def: unknown, scope = 'app') => this.persisted(key, def, scope),
      persist: (key: string, value: unknown, scope = 'app') => this.persist(key, value, scope),
      inTauriShell: true,
      CancelledError: class CancelledError extends Error {},
      RpcCallError: class RpcCallError extends Error {
        readonly code: string;
        readonly cancelled: boolean;
        constructor(code = 'rpc.error', message = '', cancelled = false) {
          super(message);
          this.name = 'RpcCallError';
          this.code = code;
          this.cancelled = cancelled;
        }
      },
      BrowserPreviewError: class BrowserPreviewError extends Error {},
    };
  }

  /** A `ScopedRpc` bound to `scope`, as `createScopedRpc(scope)` returns in the app. */
  scoped(scope: string): ScopedRpc {
    return {
      scope,
      call: <T = unknown,>(method: string, params?: unknown) => this.call(method, params, scope) as Promise<T>,
      send: (method: string, params?: unknown) => this.send(method, params, scope),
      on: <T = unknown,>(name: string, cb: (data: T) => void) => this.on(name, cb as (data: never) => void, scope),
      persisted: <T = unknown,>(key: string, def: T) => this.persisted(key, def, scope) as T,
      persist: (key: string, value: unknown) => this.persist(key, value, scope),
    };
  }

  private invoke(scope: string, method: string, params?: unknown, args?: unknown[]): Promise<unknown> {
    const call: RecordedCall = {
      scope,
      method,
      params: (params ?? {}) as Record<string, unknown>,
      ...(args ? { args } : {}),
    };
    this.calls.push(call);
    const handler = this.handlers.get(method);
    if (!handler) return Promise.reject(new Error(`rpcMock: unexpected RPC ${scope}/${method}`));
    try {
      return Promise.resolve(handler(call.params, call));
    } catch (e) {
      return Promise.reject(e instanceof Error ? e : new Error(String(e)));
    }
  }

  private subscribe(scope: string, name: string, cb: Listener): () => void {
    const key = `${scope}\u0000${name}`;
    let set = this.listeners.get(key);
    if (!set) this.listeners.set(key, (set = new Set()));
    set.add(cb);
    return () => {
      set!.delete(cb);
      if (!set!.size) this.listeners.delete(key);
    };
  }

  private persisted(key: string, def: unknown, scope: string): unknown {
    const k = `${scope}\u0000${key}`;
    return this.storage.has(k) ? this.storage.get(k) : def;
  }

  private persist(key: string, value: unknown, scope: string): void {
    this.storage.set(`${scope}\u0000${key}`, value);
  }
}

/** The single transport instance of a test file (the `vi.mock` factory returns its module). */
export const rpcTransport = new RpcTransport();

/** Module exports of the `vi.mock('../../lib/rpc')` factory. */
export function rpcModule(): Record<string, unknown> {
  return rpcTransport.module();
}
