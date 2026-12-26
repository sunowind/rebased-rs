// Change-tree helpers of the Commit tool window: wraps shared tree builders from
// web/src/lib/changesTree.tsx with status-prefixed row tooltips.

import {
  allGroupKeys,
  changeKey,
  countText,
  type FileNodeData,
  type FileNodeOptions,
  fileNode as sharedFileNode,
  filesOf,
  filesOfNodes,
  type GroupNodeData,
  groupFiles as sharedGroupFiles,
  makeCheckState,
  type NodeData,
} from '../lib/changesTree';
import type { TreeNode } from '../lib/components';
import { t } from '../lib/l10n';
import type { Change } from '../types/bindings';

export {
  allGroupKeys,
  changeKey,
  countText,
  type FileNodeData,
  type FileNodeOptions,
  filesOf,
  filesOfNodes,
  type GroupNodeData,
  makeCheckState,
  type NodeData,
};

/** Human name of a change status, so visually similar status colors differ in the row tooltip. */
function statusName(status: Change['status']): string {
  switch (status) {
    case 'A':
      return t('Added');
    case 'D':
      return t('Deleted');
    case 'R':
      return t('Renamed');
    case 'C':
      return t('Copied');
    case 'U':
      return t('Conflict');
    case '?':
      return t('Unversioned');
    case '!':
      return t('Ignored');
    default:
      return t('Modified');
  }
}

function statusTip(c: Change): string {
  return `${statusName(c.status)} · ${c.path}`;
}

export function fileNode(c: Change, o: FileNodeOptions): TreeNode<NodeData> {
  return sharedFileNode(c, { tip: statusTip, ...o });
}

export function groupFiles(
  files: Change[],
  keyPrefix: string,
  opts: {
    groupByDirectory: boolean;
    groupByRepository: boolean;
    repos: { root: string; name: string; branch?: string | null }[];
    checkable: boolean;
    fileKey?: (c: Change) => string;
  },
): TreeNode<NodeData>[] {
  return sharedGroupFiles(files, keyPrefix, { fileTip: statusTip, ...opts });
}
