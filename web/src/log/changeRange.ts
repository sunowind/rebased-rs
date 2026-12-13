import type { Change, DetailsResult } from '../types/bindings';

/** A parent-group leaf belongs to that range, even if other groups list the same file. */
export function changedFileRange(details: DetailsResult, change: Change) {
  if (details.toParents) {
    const group = details.toParents.find((parent) => parent.changes.includes(change));
    return group ? { left: group.parent, right: details.right, files: group.changes } : undefined;
  }
  const sides = details.revs?.[change.root] ?? details;
  return { left: sides.left, right: sides.right, files: details.changes.filter((c) => c.root === change.root) };
}

/** Selected leaves may share a historical range but never borrow another root's revisions. */
export function changedFilesDiffTarget(details: DetailsResult, selected: Change[], visible = details.changes) {
  const change = selected[0];
  if (!change || selected.some((file) => file.root !== change.root)) return;
  if (details.toParents ? selected.length !== 1 : selected.some((file) => !visible.includes(file))) return;
  if (
    !details.toParents &&
    (details.revs || details.changes.some((file) => file.root !== change.root)) &&
    !details.revs?.[change.root]
  )
    return;
  const range = changedFileRange(details, change);
  if (!range) return;
  const files = details.toParents
    ? range.files
    : range.files.filter((file) => visible.includes(file) && (selected.length === 1 || selected.includes(file)));
  return { change, left: range.left, right: range.right, files };
}
