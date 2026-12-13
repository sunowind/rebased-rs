/** Old names are sent to the host only for explicit immutable historical Diff targets.
 * Working-tree, raw object and merge-pane requests retain their existing semantics. */
export function historicalRenameOldPath(path: string, oldPath: string | undefined, before: string, after: string) {
  const commit = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i;
  return oldPath && oldPath !== path && commit.test(before) && commit.test(after) ? oldPath : undefined;
}
