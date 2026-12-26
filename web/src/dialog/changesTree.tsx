// Change-tree helpers for the commit-like dialogs (Rollback / Shelve / Unshelve / Create Patch),
// re-exported from the shared helper in web/src/lib/changesTree.tsx.

export {
  allGroupKeys,
  changeKey,
  countText,
  type FileNodeData,
  type FileNodeOptions,
  fileNode,
  filesOf,
  filesOfNodes,
  type GroupNodeData,
  groupFiles,
  makeCheckState,
  type NodeData,
} from '../lib/changesTree';
