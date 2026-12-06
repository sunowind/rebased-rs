// Diff preview of the Commit sidebar (IntelliJ's "Show Diff Preview" in the Local Changes view): the shell's
// <DiffViewer /> follows the selected file, so a single click or arrow key shows its changes without a double click.
// Migrated from vendor vs-idea-gittool src/webview/commit/diffPreview.ts; changeKey now comes from the local
// changesTree copy (web/src/commit/changesTree.tsx).
import type { Change } from '../types/generated';
import { changeKey } from './changesTree';

type SelectedNode = { data?: { kind: string; change?: Change } };

/** Key of the file the preview shows for a selection: exactly one selected file row that has a diff, else undefined. */
export function diffPreviewKey(selected: SelectedNode[]): string | undefined {
  if (selected.length !== 1) return undefined;
  const d = selected[0].data;
  if (d?.kind !== 'file' || !d.change || d.change.status === '!') return undefined;
  return changeKey(d.change);
}
