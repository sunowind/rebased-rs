// Synchronous bridge to the `rebased-merge-wasm` module (crates/rebased-merge-wasm/src/lib.rs).
//
// The Rust crate is the single source of truth of the whole merge algorithm: every entry point is a
// pure function over JSON strings with the frozen camelCase wire contract (docs/CONTRACTS.md §1.4)
// — line numbers are 0-based, intra-line offsets are UTF-16 code units (docs/CONTRACTS.md §5) and
// invalid input throws a readable error instead of panicking. This module only defines the matching
// TypeScript surface (MergeWasmApi, 100% identical to the wasm-bindgen exports) and typed wrappers;
// the algorithm is never re-implemented here.
//
// The wasm-pack output is NOT part of the vite build: `initMergeWasm()` loads it with a runtime-only
// dynamic import (neither tsc nor rollup resolves the path), so `pnpm --dir web build` /
// `pnpm --dir web typecheck` pass without a built `web/src/wasm/pkg`. At runtime a missing module
// produces the clear "build it first" error below instead of a silent fallback.

import type { ChangeState, IgnorePolicy, LineEdit, MergeChange, Side, ThreeSide } from '../types/generated';

// ---------------------------------------------------------------- wire DTOs (lib.rs)

/** The three revisions, as split by the WASM `createMergeModel` (SidesDto). */
export interface MergeSides {
  base: string[];
  left: string[];
  right: string[];
}

/** Result of `createMergeModel` (CreateModelDto): everything the editor needs to boot. */
export interface CreateModelResult {
  crlf: boolean;
  sides: MergeSides;
  changes: MergeChange[];
  lines: string[];
  states: ChangeState[];
  contentModified: boolean;
}

/** A snapshot of the result editor: the input of `runMergeCommand` (SnapshotDto). */
export interface MergeSnapshot {
  changes: MergeChange[];
  sides: MergeSides;
  lines: string[];
  states: ChangeState[];
  contentModified: boolean;
}

/**
 * One user edit of the result document (CodeMirror `iterChanges`): old lines `[line1, line2)`
 * shifted by `shift`, given against the document **before** the whole batch. The WASM side applies
 * the batch bottom-up so multi-cursor input keeps the line numbers valid.
 */
export interface UserEdit {
  line1: number;
  line2: number;
  shift: number;
}

/** Result of `runMergeCommand` (CommandResultDto): line edits to replay plus the new model state. */
export interface CommandResult {
  edits: LineEdit[];
  lines: string[];
  states: ChangeState[];
  contentModified: boolean;
  resolvedCount: number;
}

/** Word-level inner differences: UTF-16 code unit ranges per side. */
export interface InnerDifferences {
  left: [number, number][];
  base: [number, number][];
  right: [number, number][];
}

/** A changed region of a two-way line diff: old `[a0, a1)` -> new `[b0, b1)`, 0-based. */
export interface DiffBlock {
  a0: number;
  a1: number;
  b0: number;
  b1: number;
}

/**
 * The merge commands of `MergeController` (lib.rs `MergeCommand`, a `kind`-tagged camelCase enum).
 * `append` on `replaceChange` is the Ctrl+click "resolve the whole conflict" flag of the TS
 * reference; the model itself decides replace vs append from the oneside state.
 */
export type MergeCommand =
  | { kind: 'ignoreChange'; index: number; side: Side; resolve?: boolean }
  | { kind: 'replaceChange'; index: number; side: Side; append?: boolean }
  | { kind: 'resolveChangeAuto'; index: number }
  | { kind: 'applyNonConflicted'; side?: ThreeSide }
  | { kind: 'resolveAllAuto' }
  | { kind: 'acceptSide'; side: Side }
  | { kind: 'resetAll' }
  | { kind: 'resetChange'; index: number; force?: boolean }
  | { kind: 'markResolved'; index: number }
  | { kind: 'markAllResolved' };

/** The comparison policy of `computeInnerDifferences` ('none'/'whitespace' are accepted as aliases). */
export type ComparisonPolicy = 'default' | 'ignoreWhitespaces';

/**
 * The wasm-bindgen exports of `rebased_merge_wasm.js`, exactly as generated: every function is
 * synchronous and takes/returns JSON strings; a JS exception carries the readable Rust error.
 */
export interface MergeWasmApi {
  /** `{ crlf, sides, changes, lines, states, contentModified }` from the three texts + ignore policy. */
  create_merge_model(baseText: string, leftText: string, rightText: string, ignorePolicy: string): string;
  /** The updated `ChangeState[]` from a batch of user edits. */
  apply_user_edits(changesJson: string, sidesJson: string, statesJson: string, editsJson: string): string;
  /** `{ edits, lines, states, contentModified, resolvedCount }` of one command on a snapshot. */
  run_merge_command(snapshotJson: string, cmdJson: string): string;
  /** `{ left, base, right }` word ranges (UTF-16 code units) of one change. */
  compute_inner_differences(base: string, left: string, right: string, ignorePolicy: string): string;
  /** `[{ a0, a1, b0, b1 }]` line-diff blocks in order. */
  compute_line_diff(leftText: string, rightText: string): string;
  /** The joined document, restoring CRLF when `crlf` is set. */
  join_text_with_eol(linesJson: string, crlf: boolean): string;
}

/** The wasm-pack `--target web` module: the exports plus the `default()` init function. */
type MergeWasmModule = MergeWasmApi & { default(): Promise<unknown> };

let api: MergeWasmApi | undefined;
let pending: Promise<MergeWasmApi> | undefined;

/**
 * Loads (once) the compiled WASM module from `../wasm/pkg/rebased_merge_wasm.js`. The path is
 * assembled at runtime so neither tsc nor vite tries to resolve it at build time.
 */
export function initMergeWasm(): Promise<MergeWasmApi> {
  if (api) return Promise.resolve(api);
  if (pending) return pending;
  const path = ['..', 'wasm', 'pkg', 'rebased_merge_wasm.js'].join('/');
  pending = (async () => {
    try {
      const mod = (await import(/* @vite-ignore */ path)) as unknown as MergeWasmModule;
      await mod.default();
      api = mod;
      return mod;
    } catch (e) {
      pending = undefined;
      throw new Error(
        `rebased-merge WASM module not found at ${path}. ` +
          `Build it first, e.g. ` +
          `wasm-pack build crates/rebased-merge-wasm --target web --out-dir ../../web/src/wasm/pkg ` +
          `(${e instanceof Error ? e.message : String(e)})`,
      );
    }
  })();
  return pending;
}

function requireApi(): MergeWasmApi {
  if (!api) throw new Error('rebased-merge WASM is not initialized: await initMergeWasm() before using the merge bridge');
  return api;
}

/** JSON of the large immutable inputs (changes / sides), cached per array identity. */
const jsonCache = new WeakMap<object, string>();
function cachedJson(value: object): string {
  let s = jsonCache.get(value);
  if (s === undefined) jsonCache.set(value, (s = JSON.stringify(value)));
  return s;
}

// ---------------------------------------------------------------- typed wrappers

/** Splits the three revisions (CRLF preserved) and builds the merge model. */
export function createMergeModel(base: string, left: string, right: string, ignorePolicy: IgnorePolicy): CreateModelResult {
  try {
    return JSON.parse(requireApi().create_merge_model(base, left, right, ignorePolicy)) as CreateModelResult;
  } catch (e) {
    throw new Error(`createMergeModel failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** Applies a batch of user edits (ascending CodeMirror `iterChanges`) and returns the new states. */
export function applyUserEdits(changes: MergeChange[], sides: MergeSides, states: ChangeState[], edits: UserEdit[]): ChangeState[] {
  try {
    const out = requireApi().apply_user_edits(cachedJson(changes), cachedJson(sides), JSON.stringify(states), JSON.stringify(edits));
    return JSON.parse(out) as ChangeState[];
  } catch (e) {
    throw new Error(`applyUserEdits failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** Runs one merge command on a snapshot; the returned `edits` are applied in order. */
export function runMergeCommand(snapshot: MergeSnapshot, cmd: MergeCommand): CommandResult {
  try {
    const json = requireApi().run_merge_command(
      JSON.stringify({ changes: snapshot.changes, sides: snapshot.sides, lines: snapshot.lines, states: snapshot.states, contentModified: snapshot.contentModified }),
      JSON.stringify(cmd),
    );
    return JSON.parse(json) as CommandResult;
  } catch (e) {
    throw new Error(`runMergeCommand failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** Word-level inner differences of one change (UTF-16 offsets, docs/CONTRACTS.md §5). */
export function computeInnerDifferences(base: string, left: string, right: string, policy: ComparisonPolicy): InnerDifferences {
  try {
    return JSON.parse(requireApi().compute_inner_differences(base, left, right, policy)) as InnerDifferences;
  } catch (e) {
    throw new Error(`computeInnerDifferences failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** Line diff for the Compare Contents views: changed blocks in order. */
export function computeLineDiff(left: string, right: string): DiffBlock[] {
  try {
    return JSON.parse(requireApi().compute_line_diff(left, right)) as DiffBlock[];
  } catch (e) {
    throw new Error(`computeLineDiff failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}

/** Joins result lines back into a document, restoring CRLF when `crlf` is set. */
export function joinTextWithEol(lines: string[], crlf: boolean): string {
  try {
    return requireApi().join_text_with_eol(JSON.stringify(lines), crlf);
  } catch (e) {
    throw new Error(`joinTextWithEol failed: ${e instanceof Error ? e.message : String(e)}`);
  }
}
