// The Stash tab (SavedPatchesUi with the git stash provider): the list of stashes on top, the
// changes of the selected stash below, and Apply / Pop buttons.
// Migrated from vendor vs-idea-gittool src/webview/commit/stashTab.tsx (P2-C): its actions use the
// typed `commands.commit*` contract, and "Edit Source" opens the file through `commands.commitOpenSource`
// instead of the removed VS Code `gitCommand` bridge.

import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { commands, fire } from '../lib/rpc';
import { Button, Split, Tree, type TreeNode } from '../lib/components';
import { externalToolEntries } from '../lib/externalTools';
import { isMac } from '../lib/keys';
import { anchorAt, type MenuEntry, showMenu } from '../lib/menu';
import { t } from '../lib/l10n';
import type { Change, CommitViewState, StashInfo } from '../types/bindings';
import { allGroupKeys, changeKey, groupFiles, type NodeData } from './changesTree';
import { formatDate } from './format';

/** One file of a stash: the change plus the revisions to diff (`git stash show` left/right). */
export interface StashFile extends Change {
  left: string;
  right: string;
}

const stashKey = (s: StashInfo) => `stash:${s.root}\u0000${s.hash}`;

export interface StashTabProps {
  state: CommitViewState;
  activeRoot?: string;
  /**
   * Opens a file in the built-in viewer (`file` tab). `Edit Source (F4)` uses it, so the viewer
   * shows the working-tree version of the file; `openSource` stays the fallback.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
}

/**
 * The Stash tab (SavedPatchesUi with the git stash provider): the list of stashes on top,
 * the changes of the selected stash below, and Apply / Pop buttons.
 */
export function StashTab({ state, activeRoot, onOpenFile }: StashTabProps) {
  const createRoot = activeRoot ?? (state.repos.length === 1 ? state.repos[0].root : undefined);
  const createStash = () => {
    if (createRoot) fire(commands.commitStashChanges({ root: createRoot }));
  };
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(state.repos.map((r) => `repo:${r.root}`)));
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const [fileExpanded, setFileExpanded] = useState<Set<string>>(new Set());
  const [fileSelection, setFileSelection] = useState<Set<string>>(new Set());
  const [loaded, setLoaded] = useState<{ key: string; list: StashFile[] }>();
  const inFlight = useRef(new Map<string, Promise<StashFile[]>>());
  const openDiffRequest = useRef(0);
  const [readError, setReadError] = useState<string>();
  const currentStashes = useRef(state.stashes);
  currentStashes.current = state.stashes;
  const multi = state.repos.length > 1;

  const stashOf = (k: string) => state.stashes.find((s) => stashKey(s) === k);
  const selectedStash =
    [...selection].map(stashOf).find(Boolean) ?? (selection.size === 0 ? state.stashes[0] : undefined);

  const selectedKey = selectedStash && stashKey(selectedStash);
  const files = selectedKey === loaded?.key ? loaded?.list : undefined;
  const loadFiles = useCallback((stash: StashInfo) => {
    const key = stashKey(stash);
    const running = inFlight.current.get(key);
    if (running) return running;
    const promise = commands
      .commitStashFiles({ root: stash.root, ref: stash.hash })
      .then((list) => list.filter((file) => file.root === stash.root));
    inFlight.current.set(key, promise);
    const clear = () => {
      if (inFlight.current.get(key) === promise) inFlight.current.delete(key);
    };
    void promise.then(clear, clear);
    return promise;
  }, []);

  useEffect(() => {
    setFileSelection(new Set());
    setReadError(undefined);
    if (!selectedStash || !selectedKey) return;
    let cancelled = false;
    void loadFiles(selectedStash).then(
      (list) => {
        if (!cancelled) setLoaded({ key: selectedKey, list });
      },
      () => {
        if (cancelled) return;
        setLoaded(undefined);
        setReadError(selectedKey);
      },
    );
    return () => {
      cancelled = true;
    };
  }, [selectedKey, loadFiles]);
  useEffect(
    () => () => {
      currentStashes.current = [];
      openDiffRequest.current++;
    },
    [],
  );

  const canOpen = (stash: StashInfo) => currentStashes.current.some((item) => stashKey(item) === stashKey(stash));
  const openFileDiff = (stash: StashInfo | undefined, file: StashFile | undefined, withLocal?: 'after' | 'before') => {
    if (!stash || !file || file.root !== stash.root || !canOpen(stash)) return;
    openDiffRequest.current++;
    fire(commands.commitStashDiff({ file, ...(withLocal ? { withLocal } : {}) }));
  };
  const openFirstDiff = (stash: StashInfo | undefined, withLocal?: 'after') => {
    if (!stash || !canOpen(stash)) return;
    const request = ++openDiffRequest.current;
    const open = (list: StashFile[]) => {
      if (request === openDiffRequest.current) openFileDiff(stash, list[0], withLocal);
    };
    if (loaded?.key === stashKey(stash)) open(loaded.list);
    else void loadFiles(stash).then(open, () => undefined);
  };
  const canOpenFirst = (stash: StashInfo | undefined) =>
    !!stash && (loaded?.key !== stashKey(stash) || loaded.list.length > 0);

  const nodes = useMemo(() => {
    const make = (s: StashInfo): TreeNode<NodeData> => ({
      key: stashKey(s),
      label: s.message,
      text: s.message,
      prefix: <span class="ui-secondary stash-ref">{s.ref.replace(/^stash@\{(\d+)\}$/, '$1')}</span>,
      hint: `${s.branch ?? ''}`,
      tip: s.branch
        ? t('{0} created on {1} at {2}', s.ref, s.branch, formatDate(s.date))
        : t('{0} created on detached HEAD at {1}', s.ref, formatDate(s.date)),
      data: { kind: 'stash', id: s.ref, root: s.root },
    });
    if (!multi) return state.stashes.map(make);
    return state.repos
      .filter((r) => state.stashes.some((s) => s.root === r.root))
      .map((r) => ({
        key: `repo:${r.root}`,
        label: r.name,
        text: r.name,
        icon: 'nodes/folder',
        data: { kind: 'repo', root: r.root } as NodeData,
        children: state.stashes.filter((s) => s.root === r.root).map(make),
      }));
  }, [state.stashes, state.repos, multi]);

  const fileNodes = useMemo(
    () =>
      files && selectedStash
        ? groupFiles(files, 'f/', {
            groupByDirectory: state.settings.groupByDirectory,
            groupByRepository: false,
            repos: state.repos,
            checkable: false,
            fileKey: (c) => `f/${c.path}`,
          })
        : [],
    [files, state.settings.groupByDirectory, state.repos],
  );
  useEffect(() => setFileExpanded(new Set(allGroupKeys(fileNodes))), [fileNodes]);

  const stashMenu = (s: StashInfo | undefined, single: boolean): MenuEntry[] => [
    {
      label: t('Pop'),
      disabled: !s,
      action: () => s && fire(commands.commitStashApply({ root: s.root, ref: s.hash, pop: true })),
    },
    {
      label: t('Apply'),
      disabled: !s,
      action: () => s && fire(commands.commitStashApply({ root: s.root, ref: s.hash, pop: false })),
    },
    {
      label: t('Unstash…'),
      disabled: !s,
      action: () => s && fire(commands.commitUnstashAs({ root: s.root, ref: s.hash })),
    },
    {
      label: t('Drop'),
      disabled: !s,
      action: () => s && fire(commands.commitStashDrop({ root: s.root, ref: s.hash })),
    },
    {
      label:
        multi && s ? t('Clear Stashes in {0}', String(state.repos.find((r) => r.root === s.root)?.name)) : t('Clear'),
      disabled: !s,
      action: () => s && fire(commands.commitStashClear({ root: s.root })),
    },
    { separator: true },
    {
      label: t('Show Diff'),
      icon: 'vcs/diff',
      shortcut: 'Ctrl+D',
      disabled: !canOpenFirst(s),
      action: () => openFirstDiff(s),
    },
    { label: t('Compare with Local'), disabled: !single || !canOpenFirst(s), action: () => openFirstDiff(s, 'after') },
  ];

  /** Edit Source (F4): the built-in viewer first, the host's `openSource` as the fallback. */
  const editSource = (f: StashFile | undefined) => {
    if (!f || f.status === 'D' || !selectedStash || f.root !== selectedStash.root || !canOpen(selectedStash)) return;
    // The menu can stay open across an external stash drop. Recheck the
    // immutable row and path, never a reflog ordinal or a replacement row.
    const request = ++openDiffRequest.current;
    const current = () => request === openDiffRequest.current && canOpen(selectedStash);
    const stale = () => {
      if (current()) setReadError(stashKey(selectedStash));
    };
    void commands.commitStashFiles({ root: selectedStash.root, ref: selectedStash.hash }).then((list) => {
      if (!current()) return;
      if (
        !list.some(
          (item) =>
            item.root === f.root &&
            item.path === f.path &&
            item.status === f.status &&
            item.oldPath === f.oldPath &&
            item.left === f.left &&
            item.right === f.right,
        )
      )
        return stale();
      setReadError(undefined);
      if (onOpenFile) onOpenFile(selectedStash.root, f.path);
      else fire(commands.commitOpenSource({ keys: [changeKey(f)] }));
    }, stale);
  };

  const selectedFile = (sel?: TreeNode<NodeData>[]) => {
    const list = sel ?? fileNodes;
    for (const n of list)
      if (n.data?.kind === 'file' && (sel || fileSelection.has(n.key))) return n.data.change as StashFile;
    return undefined;
  };

  const fileMenu = (e: MouseEvent, sel: TreeNode<NodeData>[]) => {
    const f = selectedFile(sel);
    showMenu(
      [
        {
          label: t('Show Diff'),
          icon: 'vcs/diff',
          shortcut: 'Ctrl+D',
          disabled: !f,
          action: () => openFileDiff(selectedStash, f),
        },
        { label: t('Compare with Local'), disabled: !f, action: () => openFileDiff(selectedStash, f, 'after') },
        { label: t('Compare Before with Local'), disabled: !f, action: () => openFileDiff(selectedStash, f, 'before') },
        {
          label: t('Edit Source'),
          icon: 'general/edit',
          shortcut: 'F4',
          disabled: sel.length !== 1 || !f || f.status === 'D',
          action: () => editSource(f),
        },
        // The external-editor entries stay the second option next to the built-in viewer.
        ...(f
          ? [
              { separator: true } as MenuEntry,
              ...externalToolEntries({ root: f.root ?? state.repos[0]?.root ?? '', path: f.path }),
            ]
          : []),
      ],
      anchorAt(e),
    );
  };

  if (!state.stashes.length) {
    return (
      <div class="empty-text">
        {t('No stashes or shelves added.')}
        <br />
        <button type="button" class="ui-link" disabled={!createRoot} onClick={createStash}>
          {t('Stash Changes…')}
        </button>
      </div>
    );
  }

  return (
    <Split vertical persistKey="stash-split" initial={180} min={60}>
      <Tree<NodeData>
        class="changes-tree"
        nodes={nodes}
        expanded={expanded}
        onExpandedChange={setExpanded}
        selection={selectedStash && selection.size === 0 ? new Set([stashKey(selectedStash)]) : selection}
        onSelectionChange={setSelection}
        onOpen={(n) => openFirstDiff(stashOf(n.key))}
        onContextMenu={(e, sel) =>
          showMenu(stashMenu(sel.map((n) => stashOf(n.key)).find(Boolean), sel.length === 1), anchorAt(e))
        }
        onKeyDown={(e, sel) => {
          const s = sel.map((n) => stashOf(n.key)).find(Boolean);
          if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'd' && s) return (void openFirstDiff(s), true);
          if (
            (e.key === 'Delete' ||
              (isMac && e.key === 'Backspace' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey)) &&
            s
          )
            return (void fire(commands.commitStashDrop({ root: s.root, ref: s.hash })), true);
          if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && s)
            return (void fire(commands.commitStashApply({ root: s.root, ref: s.hash, pop: false })), true);
          return false;
        }}
      />
      <div class="stash-changes">
        <Tree<NodeData>
          class="changes-tree"
          nodes={fileNodes}
          expanded={fileExpanded}
          onExpandedChange={setFileExpanded}
          selection={fileSelection}
          onSelectionChange={setFileSelection}
          onOpen={(n) => n.data?.kind === 'file' && openFileDiff(selectedStash, n.data.change as StashFile)}
          onContextMenu={fileMenu}
          onKeyDown={(e, sel) => {
            const f = selectedFile(sel);
            if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'd' && f)
              return (void openFileDiff(selectedStash, f), true);
            if (e.key === 'F4' && f) return (void editSource(f), true);
            return false;
          }}
          emptyText={
            readError && readError === selectedKey ? (
              ''
            ) : files ? (
              t('No changes')
            ) : (
              <span class="ui-spinner" style={{ display: 'inline-block' }} />
            )
          }
        />
        {readError && readError === selectedKey && (
          <div role="alert">{t('Could not verify the selected stash. Refresh and try again.')}</div>
        )}
        <div class="stash-buttons">
          <Button disabled={!createRoot} onClick={createStash}>
            {t('Stash Changes…')}
          </Button>
          <div class="stash-restore-actions">
            <Button
              disabled={!selectedStash}
              tip={t('Apply — apply and keep the stash in the list.')}
              onClick={() =>
                selectedStash &&
                fire(commands.commitStashApply({ root: selectedStash.root, ref: selectedStash.hash, pop: false }))
              }
            >
              {t('Apply')}
            </Button>
            <Button
              disabled={!selectedStash}
              tip={t('Pop — apply and remove the stash from the list.')}
              onClick={() =>
                selectedStash &&
                fire(commands.commitStashApply({ root: selectedStash.root, ref: selectedStash.hash, pop: true }))
              }
            >
              {t('Pop')}
            </Button>
          </div>
        </div>
      </div>
    </Split>
  );
}
