// Dialog registry of the floating modal dialog system (docs/PLAN.md §3.2): every IntelliJ-style
// dialog registers itself under a stable `kind` string; the shell's <ModalHost> renders any of
// them through <DialogView> (frame.tsx) instead of wiring each dialog by hand.
//
// Kinds are frozen names ("confirm", "commit.rollback", "ops.push", ...); the host opens one by
// `dialog.open`-style payloads (backend wave) or directly from the frontend shell.

import { FunctionComponent } from 'preact';
import type { ScopedRpc } from '../lib/rpc';

export interface DialogProps<P = unknown> {
  props: P;
  /** Validates on the host and closes the dialog; resolves with an error message when the host refused. */
  submit: (value: unknown) => Promise<string | undefined>;
  cancel: () => void;
  /**
   * Scoped RPC of this dialog instance (`dialog`, or `dialog:<id>` for concurrently open dialogs),
   * used by interactive dialogs (Unstash / Conflicts / Push / Remotes) to call the host while open.
   */
  dialogRpc?: ScopedRpc;
}

const registry = new Map<string, FunctionComponent<DialogProps>>();

/** Registers the component for `kind`. Importing a dialog module twice is a wiring error, not a silent overwrite. */
export function registerDialog<P>(kind: string, component: FunctionComponent<DialogProps<P>>): void {
  if (registry.has(kind)) throw new Error(`Dialog "${kind}" is already registered`);
  registry.set(kind, component as FunctionComponent<DialogProps>);
}

/** The component registered for `kind`, rendered by <DialogView> (frame.tsx). */
export function getDialog(kind: string): FunctionComponent<DialogProps> | undefined {
  return registry.get(kind);
}

/** All registered dialog kinds (smoke checks, tests, future shell wiring). */
export function dialogKinds(): string[] {
  return [...registry.keys()];
}
