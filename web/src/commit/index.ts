// Public surface of the Commit feature (P2-C): the sidebar the desktop shell mounts on the left
// and the branches popup body reused by the shell's floating <BranchesPopup /> (P3-C).
// RPC scopes: `commit` (docs/CONTRACTS.md §2.3) for <CommitSidebar /> and `branches` for
// <BranchesPopupContent />; the full method / event list is in the Wave 3 delivery summary.

export { CommitSidebar, type CommitSidebarProps, type TabId } from './commitSidebar';
export { BranchesPopupContent, type BranchesPopupContentProps } from './branchesPopupContent';
export { buildBranchRows, compareRefNames, matchText, type BranchRow, type TreeOptions } from './branchesTree';
export { changeKey } from './changesTree';
export { formatDate } from './format';
export { diffPreviewKey } from './diffPreview';
export { operationText } from './commitTab';
export type { StashFile } from './stashTab';
