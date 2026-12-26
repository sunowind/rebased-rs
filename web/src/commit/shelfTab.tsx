// The Shelf tab: shelved changelists, their files, and "Recently Deleted".
// Migrated from vendor vs-idea-gittool src/webview/commit/shelfTab.tsx (P2-C); its actions use the
// typed `commands.commit*` contract.

import { useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { commands, fire, persist, persisted } from '../lib/rpc';
import { ActionButton, Toolbar, Tree, type TreeNode } from '../lib/components';
import { shortcutKey, isMac } from '../lib/keys';
import { anchorAt, type MenuEntry, showMenu } from '../lib/menu';
import { t } from '../lib/l10n';
import type { CommitViewState, ShelfInfo } from '../types/bindings';
import { allGroupKeys, countText, groupFiles, type NodeData } from './changesTree';
import { formatDate } from './format';

export interface ShelfTabProps {
  state: CommitViewState;
  activeRoot?: string;
}

/** The Shelf tab: shelved changelists, their files, and "Recently Deleted". */
export function ShelfTab({ state, activeRoot }: ShelfTabProps) {
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(persisted<string[]>('shelfExpanded', ['recycled'], 'commit')),
  );
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const { settings } = state;

  const nodes = useMemo(() => {
    const make = (s: ShelfInfo): TreeNode<NodeData> => ({
      key: `shelf:${s.id}`,
      label: s.name,
      text: s.name,
      icon: 'vcs/changelist',
      hint: formatDate(s.date),
      tip: `${countText(s.files.length)}`,
      data: { kind: 'shelf', id: s.id },
      children: groupFiles(s.files, `shelf:${s.id}/`, {
        groupByDirectory: settings.groupByDirectory,
        groupByRepository: false,
        repos: state.repos,
        checkable: false,
        fileKey: (c) => `shelf:${s.id}\u0000${c.path}`,
      }),
    });
    const active = state.shelves.filter((s) => !s.deleted).map(make);
    const deleted = state.shelves.filter((s) => s.deleted);
    if (deleted.length && settings.showRecycledShelves) {
      active.push({
        key: 'recycled',
        label: t('Recently Deleted'),
        text: t('Recently Deleted'),
        hint: deleted.length === 1 ? t('1 changelist') : t('{0} changelists', deleted.length),
        data: { kind: 'recycled' },
        children: deleted.map(make),
      });
    }
    return active;
  }, [state.shelves, settings.groupByDirectory, settings.showRecycledShelves]);

  const byKey = useMemo(() => {
    const m = new Map<string, TreeNode<NodeData>>();
    const visit = (l: TreeNode<NodeData>[], shelfId?: string) =>
      l.forEach((n) => {
        const id = n.data?.kind === 'shelf' ? (n.data as { id: string }).id : shelfId;
        (n as TreeNode<NodeData> & { shelfId?: string }).shelfId = id;
        m.set(n.key, n);
        if (n.children) visit(n.children, id);
      });
    visit(nodes);
    return m;
  }, [nodes]);

  const visibleSelection = useMemo(() => {
    const selected: TreeNode<NodeData>[] = [];
    const visit = (rows: TreeNode<NodeData>[]) => {
      for (const row of rows) {
        if (selection.has(row.key)) selected.push(row);
        if (row.children && expanded.has(row.key)) visit(row.children);
      }
    };
    visit(nodes);
    return selected;
  }, [expanded, nodes, selection]);

  const previousGrouping = useRef({ grouped: settings.groupByDirectory, visibleFiles: new Set<string>() });
  useLayoutEffect(() => {
    const previous = previousGrouping.current;
    previousGrouping.current = {
      grouped: settings.groupByDirectory,
      visibleFiles: new Set(visibleSelection.filter((n) => n.data?.kind === 'file').map((n) => n.key)),
    };
    if (previous.grouped === settings.groupByDirectory || !previous.visibleFiles.size) return;
    const next = new Set(expanded);
    // A selected leaf keeps its shelfId + path through regrouping. Open only
    // the newly introduced ancestors of already-visible selected leaves.
    const reveal = (rows: TreeNode<NodeData>[]): boolean => {
      let hit = false;
      for (const row of rows) {
        const child = row.children && reveal(row.children);
        if (child) next.add(row.key);
        if (child || (selection.has(row.key) && previous.visibleFiles.has(row.key))) hit = true;
      }
      return hit;
    };
    reveal(nodes);
    if (next.size !== expanded.size) setExpanded(next);
  }, [expanded, nodes, selection, settings.groupByDirectory, visibleSelection]);

  /** Selected shelves and files grouped by shelf. */
  const selected = (sel?: TreeNode<NodeData>[]) => {
    const list = sel ?? [...selection].map((k) => byKey.get(k)).filter((n): n is TreeNode<NodeData> => !!n);
    const shelves = new Set<string>();
    const files = new Map<string, string[]>();
    const collect = (n: TreeNode<NodeData>) => {
      const id = (n as TreeNode<NodeData> & { shelfId?: string }).shelfId;
      if (n.data?.kind === 'shelf') shelves.add(id!);
      else if (n.data?.kind === 'file' && id) files.set(id, [...(files.get(id) ?? []), n.data.change.path]);
      else if (n.data?.kind === 'recycled') n.children?.forEach(collect);
      else n.children?.forEach(collect);
    };
    list.forEach(collect);
    return { shelves: [...shelves], files };
  };

  const firstFile = (sel?: TreeNode<NodeData>[], storedDiff = false) => {
    const { files, shelves } = selected(sel);
    for (const [id, paths] of files) return { id, path: paths[0] };
    const s = state.shelves.find((x) => x.id === shelves[0]);
    const file = storedDiff ? s?.files.find((f) => !!f.oldBlob && !!f.newBlob) : s?.files[0];
    return s && file ? { id: s.id, path: file.path } : undefined;
  };

  const showDiff = (sel: TreeNode<NodeData>[]) => {
    const f = firstFile(sel, true);
    if (f) fire(commands.commitShelfDiff(f));
  };

  const unshelveSilently = (sel?: TreeNode<NodeData>[]) => {
    const { shelves, files } = selected(sel);
    if (shelves.length) fire(commands.commitUnshelveSilently({ ids: shelves }));
    for (const [id, paths] of files)
      if (!shelves.includes(id)) fire(commands.commitUnshelveSilently({ ids: [id], paths }));
  };

  const del = (sel?: TreeNode<NodeData>[]) => {
    const { shelves, files } = selected(sel);
    if (shelves.length) fire(commands.commitDeleteShelves({ ids: shelves }));
    for (const [id, paths] of files) if (!shelves.includes(id)) fire(commands.commitDeleteShelfFiles({ id, paths }));
  };

  const renameTarget = (sel: TreeNode<NodeData>[]) =>
    sel.length === 1 && sel[0].data?.kind === 'shelf' ? sel[0].data.id : undefined;

  // The menu lives outside the sidebar. A previously opened repository
  // must not remain an actionable import destination after switching tabs.
  const menu = useRef<() => void>();
  useLayoutEffect(() => () => menu.current?.(), [activeRoot]);

  const contextMenu = (e: MouseEvent, sel: TreeNode<NodeData>[]) => {
    const { shelves, files } = selected(sel);
    const ids = [...new Set([...shelves, ...files.keys()])];
    const one = ids.length === 1 ? ids[0] : undefined;
    // Restore operates on whole shelves. A recycled file alone cannot authorize its siblings.
    const restoreIds = shelves.filter((id) => state.shelves.some((s) => s.id === id && s.deleted));
    const paths = one && !shelves.length ? files.get(one) : undefined;
    const f = firstFile(sel);
    const renameId = renameTarget(sel);
    const entries: MenuEntry[] = [
      {
        label: t('Unshelve…'),
        icon: 'vcs/unshelve',
        shortcut: 'Ctrl+Shift+U',
        disabled: !one,
        action: () => fire(commands.commitUnshelve({ id: one!, paths })),
      },
      {
        label: t('Unshelve Silently'),
        icon: 'vcs/unshelve',
        shortcut: 'Ctrl+Alt+U',
        disabled: !ids.length,
        action: () => unshelveSilently(sel),
      },
      ...(restoreIds.length
        ? [{ label: t('Restore'), action: () => fire(commands.commitRestoreShelves({ ids: restoreIds })) }]
        : []),
      {
        label: t('Show Diff'),
        icon: 'vcs/diff',
        shortcut: 'Ctrl+D',
        disabled: !firstFile(sel, true),
        action: () => showDiff(sel),
      },
      {
        label: t('Compare with Local'),
        disabled: !f,
        action: () => f && fire(commands.commitShelfCompareWithLocal(f)),
      },
      {
        label: t('Create Patch…'),
        icon: 'vcs/patch',
        disabled: !one,
        action: () => fire(commands.commitShelfCreatePatch({ id: one!, paths })),
      },
      {
        label: t('Copy as Patch to Clipboard'),
        disabled: !one,
        action: () => fire(commands.commitShelfCopyPatch({ id: one!, paths })),
      },
      {
        label: t('Import Patches…'),
        disabled: !activeRoot,
        action: () => activeRoot && fire(commands.commitImportPatches({ root: activeRoot })),
      },
      { separator: true },
      {
        label: t('Rename…'),
        shortcut: 'F2',
        disabled: !renameId,
        action: () => renameId && fire(commands.commitRenameShelf({ id: renameId })),
      },
      { label: t('Delete'), shortcut: 'Delete', disabled: !ids.length, action: () => del(sel) },
      { separator: true },
      {
        label: t('Clean Already Unshelved…'),
        disabled: !activeRoot || !state.shelves.some((s) => s.root === activeRoot && s.deleted),
        action: () => activeRoot && fire(commands.commitCleanShelves({ root: activeRoot })),
      },
    ];
    menu.current = showMenu(entries, anchorAt(e));
  };

  const onKeyDown = (e: KeyboardEvent, sel: TreeNode<NodeData>[]) => {
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && e.key.toLowerCase() === 'd') return (void showDiff(sel), true);
    if (e.key === 'Delete' || (isMac && e.key === 'Backspace' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey))
      return (void del(sel), true);
    if (ctrl && e.altKey && shortcutKey(e) === 'u') return (void unshelveSilently(sel), true);
    if (ctrl && e.shiftKey && e.key.toLowerCase() === 'u') {
      const { shelves, files } = selected(sel);
      const ids = [...new Set([...shelves, ...files.keys()])];
      if (ids.length === 1) {
        const id = ids[0];
        fire(commands.commitUnshelve({ id, paths: shelves.includes(id) ? undefined : files.get(id) }));
      }
      return true;
    }
    if (e.key === 'F2') {
      const id = renameTarget(sel);
      if (id) fire(commands.commitRenameShelf({ id }));
      return true;
    }
    return false;
  };

  const viewOptions = (): MenuEntry[] => [
    { separator: true, label: t('Group By') },
    {
      label: t('Directory'),
      checked: settings.groupByDirectory,
      action: () => fire(commands.commitSetSettings({ groupByDirectory: !settings.groupByDirectory })),
    },
    { separator: true, label: t('Show') },
    {
      label: t('Already Unshelved'),
      checked: settings.showRecycledShelves,
      action: () => fire(commands.commitSetSettings({ showRecycledShelves: !settings.showRecycledShelves })),
    },
  ];

  return (
    <>
      <Toolbar class="changes-toolbar">
        <ActionButton
          icon="vcs/unshelve"
          tip={t('Unshelve Silently')}
          shortcut="Ctrl+Alt+U"
          disabled={!selection.size}
          onClick={() => unshelveSilently()}
        />
        <ActionButton
          icon="vcs/diff"
          tip={t('Show Diff')}
          shortcut="Ctrl+D"
          disabled={!firstFile(visibleSelection, true)}
          onClick={() => showDiff(visibleSelection)}
        />
        <ActionButton icon="general/show" tip={t('View Options')} menu={viewOptions} />
        <ActionButton
          icon="general/expandAll"
          tip={t('Expand All')}
          onClick={() => {
            const next = new Set([...expanded, ...allGroupKeys(nodes)]);
            setExpanded(next);
            persist('shelfExpanded', [...next], 'commit');
          }}
        />
        <ActionButton
          icon="general/collapseAll"
          tip={t('Collapse All')}
          onClick={() => {
            setExpanded(new Set());
            persist('shelfExpanded', [], 'commit');
          }}
        />
      </Toolbar>
      <Tree<NodeData>
        class="changes-tree"
        nodes={nodes}
        expanded={expanded}
        onExpandedChange={(e) => {
          setExpanded(e);
          persist('shelfExpanded', [...e], 'commit');
        }}
        selection={selection}
        onSelectionChange={setSelection}
        onOpen={(n) => n.data?.kind === 'file' && showDiff([n])}
        onContextMenu={contextMenu}
        onKeyDown={onKeyDown}
        emptyText={
          <>
            <div>{t('No shelved changes')}</div>
            <div class="ui-secondary" style={{ marginTop: '4px' }}>
              {t('Use Shelve Changes in the Commit tab to put changes aside')}
            </div>
          </>
        }
      />
    </>
  );
}
