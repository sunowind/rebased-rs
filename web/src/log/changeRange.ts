import type { Change, DetailsResult } from '../types/bindings';

/** A parent-group leaf belongs to that range, even if other groups list the same file. */
export function changedFileRange(details: DetailsResult, change: Change) {
  if (details.toParents) {
    const group = details.toParents.find(parent => parent.changes.includes(change));
    return group ? { left: group.parent, right: details.right, files: group.changes } : undefined;
  }
  const sides = details.revs?.[change.root] ?? details;
  return { left: sides.left, right: sides.right, files: details.changes.filter(c => c.root === change.root) };
}
