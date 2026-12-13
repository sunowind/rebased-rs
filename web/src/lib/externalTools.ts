// External tools bridge (Phase 2 M1-B): "Open in Editor", "Reveal in Finder", "Open in Terminal" and
// "Open Remote in Browser" call the safe `app.*` RPCs. The host validates every path against the
// opened repositories / worktrees and spawns the tool without a shell (Command + argv), so the
// webview only ever passes a root, a repository-relative path and an optional 1-based line.
//
// Errors are not re-thrown: the host reports failures through its toast channel, and a workbench
// action must never break the view it was started from.

import { t } from './l10n';
import type { MenuEntry } from './menu';
import { commands, fire } from './rpc';
import type { AppOpenRemoteParams, AppOpenTargetParams } from '../types/bindings';

/** Where a workbench action should open something. */
export interface ExternalTarget {
  /** Absolute root of an opened repository or of one of its worktrees. */
  root: string;
  /** Repository-relative path; omitted opens the root itself. */
  path?: string;
  /** 1-based line of "Open in Editor at Line N". */
  line?: number;
  /** Commit hash for the remote web URL. */
  hash?: string;
  /** Remote name; omitted prefers `origin`. */
  remote?: string;
}

function targetParams(target: ExternalTarget): AppOpenTargetParams {
  const out: AppOpenTargetParams = { root: target.root };
  if (target.path) out.path = target.path;
  if (target.line !== undefined) out.line = target.line;
  return out;
}

function remoteParams(target: ExternalTarget): AppOpenRemoteParams {
  const out: AppOpenRemoteParams = targetParams(target);
  if (target.hash) out.hash = target.hash;
  if (target.remote) out.remote = target.remote;
  return out;
}

export function openInEditor(target: ExternalTarget): void {
  fire(commands.appOpenInEditor(targetParams(target)));
}

export function revealInFinder(target: ExternalTarget): void {
  fire(commands.appRevealInFinder(targetParams(target)));
}

export function openInTerminal(target: ExternalTarget): void {
  fire(commands.appOpenInTerminal(targetParams(target)));
}

export function openRemoteInBrowser(target: ExternalTarget): void {
  fire(commands.appOpenRemoteInBrowser(remoteParams(target)));
}

export interface ExternalToolMenuOptions {
  /** Hide "Open Remote in Browser" (no commit / remote context). */
  remote?: boolean;
  /** Blame may point to a different file and line in the owning commit. */
  remoteLocation?: { path: string; line: number };
  /** Line number to name in the editor entry. */
  line?: number;
}

/**
 * The four workbench entries as menu items (callers add their own separators):
 * `[Open in Editor, Reveal in Finder, Open in Terminal, Open Remote in Browser]`.
 */
export function externalToolEntries(target: ExternalTarget, opts: ExternalToolMenuOptions = {}): MenuEntry[] {
  const line = opts.line ?? target.line;
  const entries: MenuEntry[] = [
    {
      label: line ? t('Open in Editor at Line {0}', line) : t('Open in Editor'),
      icon: 'general/edit',
      action: () => openInEditor({ ...target, line }),
    },
    { label: t('Reveal in Finder'), icon: 'nodes/folder', action: () => revealInFinder(target) },
    { label: t('Open in Terminal'), icon: 'toolwindows/run', action: () => openInTerminal(target) },
  ];
  if (opts.remote !== false) {
    entries.push({
      label: t('Open Remote in Browser'),
      icon: 'toolwindows/web',
      action: () => openRemoteInBrowser({ ...target, ...opts.remoteLocation }),
    });
  }
  return entries;
}
