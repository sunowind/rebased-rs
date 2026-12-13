// The Commit tab of the Commit sidebar: the changes tree (changelists / unversioned / ignored /
// conflicts) with checkboxes, the ongoing-operation banner and the commit panel below.
// Migrated from vendor vs-idea-gittool src/webview/commit/commitTab.tsx (P2-C): the state comes
// from the typed `commands.commitReady` / `events.commitStateEvent` contract, Local History and the
// VS Code `gitCommand` / `activeFileKey` bridges are removed (docs/PLAN.md §1.2) and Blame / File
// History jump to the embedding shell through the optional callbacks instead.

import type { ComponentChildren } from 'preact';
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { commands, fire, persist, persisted } from '../lib/rpc';
import { ActionButton, Separator, Split, Toolbar, Tree, TreeNode } from '../lib/components';
import { externalToolEntries } from '../lib/externalTools';
import { shortcutKey, isMac } from '../lib/keys';
import { anchorAt, anchorBelow, MenuEntry, showMenu } from '../lib/menu';
import { t } from '../lib/l10n';
import type { Change, CommitRepoInfo, CommitViewState } from '../types/bindings';
import { allGroupKeys, countText, changeKey, filesOfNodes, groupFiles, makeCheckState, NodeData } from './changesTree';
import { CommitPanel, CommitPanelApi, commitShortcut } from './commitPanel';
import { diffPreviewKey } from './diffPreview';

const keysOf = (changes: Change[]) => changes.map(changeKey);
const movableKeys = (files: Change[]) => keysOf(files.filter(f => !['?', '!', 'U'].includes(f.status)));

export function operationText(r: CommitRepoInfo, multi: boolean): string {
  const where = (text: string) => (multi ? t('{0} in {1}', text, r.name) : text);
  const head = r.rebaseHeadName;
  const target = r.operationTarget;
  switch (r.operation) {
    case 'rebase':
      return where(
        head && target ? t('Rebasing {0} onto {1}', head, target) : head ? t('Rebasing {0}', head) : target ? t('Rebasing onto {0}', target) : t('Rebasing'),
      );
    case 'merge':
      return where(target ? t('Merging {0} into {1}', target, r.branch ?? 'HEAD') : t('Merging into {0}', r.branch ?? 'HEAD'));
    case 'cherry-pick':
      return where(target ? t('Cherry-picking {0}', target) : t('Cherry-picking'));
    case 'revert':
      return where(target ? t('Reverting {0}', target) : t('Reverting'));
    case 'am':
      return where(t('Applying patches'));
    case 'bisect':
      return where(t('Bisecting'));
    default:
      return '';
  }
}

/** "Continue …" / "Abort …" links of the operation banner. */
const OPERATION_ACTIONS: Record<string, { continue: string; abort: string }> = {
  rebase: { continue: t('Continue Rebase'), abort: t('Abort Rebase') },
  merge: { continue: t('Continue Merge'), abort: t('Abort Merge') },
  'cherry-pick': { continue: t('Continue Cherry-Pick'), abort: t('Abort Cherry-Pick') },
  revert: { continue: t('Continue Revert'), abort: t('Abort Revert') },
  am: { continue: t('Continue Apply'), abort: t('Abort Apply') },
  bisect: { continue: t('Continue Bisect'), abort: t('Abort Bisect') },
};

function OperationBanner({ repo, children }: { repo: CommitRepoInfo; children: ComponentChildren }) {
  const [confirming, setConfirming] = useState(false);
  const [pending, setPending] = useState(false);
  const submitting = useRef(false);
  const warningId = useId();
  const cancel = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const label = OPERATION_ACTIONS[repo.operation].abort;
  const rebase = repo.operation === 'rebase';
  const unverifiable = rebase && !repo.rebaseAbortToken;
  useLayoutEffect(() => {
    if (!confirming) return;
    cancel.current?.focus();
    return () => trigger.current?.focus();
  }, [confirming]);

  const abort = () => {
    if (unverifiable || submitting.current) return;
    submitting.current = true;
    setPending(true);
    setConfirming(false);
    fire(commands.commitOperation({
      action: 'abort', root: repo.root, expectedOperation: repo.operation,
      rebaseAbortToken: repo.rebaseAbortToken,
    }).finally(() => {
      submitting.current = false;
      setPending(false);
    }));
  };

  if (!confirming) {
    return (
      <div class="banner operation-banner">
        {children}
        <button ref={trigger} type="button" class="link" disabled={pending || unverifiable}
          onClick={rebase ? () => setConfirming(true) : abort}>{label}</button>
        {unverifiable && <span role="status">{t('Cannot verify this rebase. Refresh before aborting.')}</span>}
      </div>
    );
  }
  return (
    <div class="banner warning operation-banner" role="alertdialog" aria-label={label} aria-describedby={warningId} onKeyDown={e => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      setConfirming(false);
    }}>
      <span id={warningId} class="commit-abort-warning">{t('{0} in {1}? Local changes may be lost.', label, repo.root)}</span>
      <button ref={cancel} type="button" class="link" onClick={() => setConfirming(false)}>{t('Cancel')}</button>
      <button type="button" class="link" onClick={abort}>{t('Abort')}</button>
    </div>
  );
}

export interface CommitTabProps {
  activeRoot?: string;
  state: CommitViewState;
  /** Shows a single file diff in the shell <DiffViewer />; falls back to the `showDiff` RPC when omitted. */
  onPreviewDiff?: (change: Change, files?: Change[]) => void;
  /** Opens the blame view of a file; hides the "Annotate with Git Blame" action when omitted. */
  onOpenBlame?: (root: string, path: string) => void;
  /** Opens the file history of a file; hides the "Show History" action when omitted. */
  onShowFileHistory?: (root: string, path: string) => void;
  /**
   * Opens a file in the built-in viewer (`file` tab). `Jump to Source (F4)` / `Edit Source` and the
   * "Show Source on Double-Click" setting use it; the external editor stays on the context menu.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
  /** Draft commit message restored by <CommitSidebar> from the `ready` result. */
  draft?: string;
  /** Increments focus the commit message editor (shell "Commit" action). */
  focusMessageToken?: number;
  /** Notified when the user picks a commit (amend target); lets the shell select it in the Log. */
  onSelectCommit?: (root: string, hash: string) => void;
}

export function CommitTab({ state, activeRoot, onPreviewDiff, onOpenBlame, onShowFileHistory, onOpenFile, focusMessageToken, draft, onSelectCommit }: CommitTabProps) {
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(persisted<string[]>('expanded', [], 'commit')));
  const [known, setKnown] = useState<Set<string>>(() => new Set(persisted<string[]>('knownGroups', [], 'commit')));
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const [savingSelection, setSavingSelection] = useState(false);
  const [included, setIncluded] = useState<Set<string>>(new Set(state.included));
  useEffect(() => setIncluded(new Set(state.included)), [state.included]);

  const { settings, repos } = state;
  const multiRepo = repos.length > 1;
  const groupOpts = { groupByDirectory: settings.groupByDirectory, groupByRepository: settings.groupByRepository, repos };

  const nodes = useMemo(() => {
    const out: TreeNode<NodeData>[] = [];
    if (state.conflicts.length) {
      out.push({
        key: 'conflicts',
        label: t('Merge Conflicts'),
        text: t('Merge Conflicts'),
        // Narrow sidebars truncate the label; the tooltip keeps the full name reachable.
        tip: t('Merge Conflicts'),
        hint: (
          <>
            {countText(state.conflicts.length)}
            <button type="button" class="conflict-link" onClick={e => (e.stopPropagation(), fire(commands.commitResolveConflicts({ root: activeRoot })))}>
              {t('Resolve')}
            </button>
          </>
        ),
        labelClass: 'st-U',
        children: groupFiles(state.conflicts, 'conflicts/', { ...groupOpts, checkable: false }),
        data: { kind: 'conflicts' },
      });
    }
    for (const l of state.changelists) {
      out.push({
        key: `cl:${l.id}`,
        label: l.name,
        text: l.name,
        bold: l.isDefault && state.changelists.length > 1,
        hint: countText(l.changes.length),
        checkable: true,
        tip: l.comment || undefined,
        children: groupFiles(l.changes, `cl:${l.id}/`, { ...groupOpts, checkable: true }),
        data: { kind: 'changelist', id: l.id },
      });
    }
    if (state.unversioned.length) {
      out.push({
        key: 'unversioned',
        label: t('Unversioned Files'),
        text: t('Unversioned Files'),
        hint: countText(state.unversioned.length),
        checkable: true,
        children: groupFiles(state.unversioned, 'unversioned/', { ...groupOpts, checkable: true }),
        data: { kind: 'unversioned' },
      });
    }
    if (state.ignored.length) {
      out.push({
        key: 'ignored',
        label: t('Ignored Files'),
        text: t('Ignored Files'),
        hint: countText(state.ignored.length),
        children: groupFiles(state.ignored, 'ignored/', { ...groupOpts, checkable: false }),
        data: { kind: 'ignored' },
      });
    }
    return out;
  }, [state, activeRoot, settings.groupByDirectory, settings.groupByRepository]);

  // Changelists and conflict nodes start expanded; directory nodes too.
  useEffect(() => {
    const next = new Set(expanded);
    const nextKnown = new Set(known);
    let changed = false;
    const visit = (list: TreeNode<NodeData>[]) => {
      for (const n of list) {
        if (!n.children) continue;
        if (!nextKnown.has(n.key)) {
          nextKnown.add(n.key);
          if (n.key !== 'unversioned' && n.key !== 'ignored') next.add(n.key);
          changed = true;
        }
        visit(n.children);
      }
    };
    visit(nodes);
    if (changed) {
      setExpanded(next);
      setKnown(nextKnown);
      persist('expanded', [...next], 'commit');
      persist('knownGroups', [...nextKnown].slice(-2000), 'commit');
    }
  }, [nodes]);

  const checkState = useMemo(() => makeCheckState(included), [included, nodes]);

  const allNodes = useMemo(() => {
    const m = new Map<string, TreeNode<NodeData>>();
    const visit = (list: TreeNode<NodeData>[]) => list.forEach(n => (m.set(n.key, n), n.children && visit(n.children)));
    visit(nodes);
    return m;
  }, [nodes]);

  const selectedNodes = () => [...selection].map(k => allNodes.get(k)).filter((n): n is TreeNode<NodeData> => !!n);
  const selectedFiles = () => filesOfNodes(selectedNodes());
  const selectedChangelist = (sel: TreeNode<NodeData>[]) => {
    const row = sel.length === 1 ? sel[0]?.data : undefined;
    if (row?.kind === 'changelist') return state.changelists.find(l => l.id === row.id);
    if (row?.kind === 'file') return state.changelists.find(l => l.files.includes(changeKey(row.change)));
    return undefined;
  };

  const onCheck = (n: TreeNode<NodeData>, value: boolean) => {
    if (savingSelection) return;
    const keys = keysOf(filesOfNodes([n]));
    const next = new Set(included);
    keys.forEach(k => (value ? next.add(k) : next.delete(k)));
    setIncluded(next);
    fire(commands.commitSetIncluded({ keys, value }));
  };

  const showDiff = (files = selectedFiles()) => {
    if (!files.length) return;
    if (files.length === 1 && onPreviewDiff) return onPreviewDiff(files[0], filesOfNodes(nodes));
    fire(commands.commitShowDiff({ keys: keysOf(files) }));
  };
  // Jump to Source (F4) / Edit Source prefer the built-in viewer; the host's openSource stays the
  // fallback for shells that do not embed <FileViewer/>. Deleted files have nothing to show.
  const openSource = (files = selectedFiles()) => {
    if (!files.length) return;
    const target = files.find(f => f.status !== 'D');
    if (onOpenFile) {
      if (target) onOpenFile(target.root, target.path);
      return;
    }
    fire(commands.commitOpenSource({ keys: keysOf(files) }));
  };
  // Show Diff Preview: the shell's <DiffViewer /> follows the selected file. Waits briefly so that holding an arrow
  // key does not open every file on the way; a refresh that keeps the same file selected does not reopen it.
  const previewKey = settings.showDiffPreview ? diffPreviewKey(selectedNodes()) : undefined;
  const previewed = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!previewKey) return void (previewed.current = undefined);
    if (previewKey === previewed.current) return;
    const timer = setTimeout(() => {
      previewed.current = previewKey;
      if (onPreviewDiff) {
        const n = selectedNodes()[0];
        if (n?.data?.kind === 'file') onPreviewDiff(n.data.change, filesOfNodes(nodes));
      } else fire(commands.commitPreviewDiff({ key: previewKey }));
    }, 120);
    return () => clearTimeout(timer);
  }, [previewKey]);

  const rollback = () => {
    const keys = keysOf(selectedFiles().filter(f => f.status !== '?' && f.status !== '!'));
    if (keys.length) fire(commands.commitRollback({ keys }));
  };

  // Popup menus live outside the tab. Invalidate captured choices on a repo switch or unmount.
  const moveScope = useMemo<{ current: boolean; close?: () => void }>(() => ({ current: true }), [activeRoot]);
  useLayoutEffect(() => {
    moveScope.current = true;
    return () => {
      moveScope.current = false;
      moveScope.close?.();
    };
  }, [moveScope]);

  const moveTargets = (files: Change[]): MenuEntry[] => {
    const keys = movableKeys(files);
    return state.changelists
      .filter(list => keys.some(key => !list.files.includes(key)))
      .map(list => ({
        label: list.name,
        action: () => {
          if (moveScope.current) fire(commands.commitMoveToChangelist({ keys, listId: list.id }));
        },
      }));
  };
  const moveEntry = (files: Change[]): MenuEntry => {
    const children = moveTargets(files);
    return { label: t('Move to Another Changelist…'), shortcut: 'Alt+Shift+M', disabled: !children.length, children };
  };

  // A keyboard context menu may target a different row before selection state updates.
  const listActions = (sel: TreeNode<NodeData>[], context = false) => {
    const list = selectedChangelist(sel);
    const target = list && activeRoot ? { id: list.id, root: activeRoot, keys: list.files } : undefined;
    const editable = target && (!context || sel[0]?.data?.kind === 'changelist');
    const canActivate = target && !list?.isDefault;
    const edit = () => {
      if (moveScope.current && target && editable) fire(commands.commitEditChangelist(target));
    };
    const activate = () => {
      if (moveScope.current && target && canActivate) fire(commands.commitSetActiveChangelist(target));
    };
    return {
      edit: { label: t('Edit Changelist…'), icon: 'general/edit', shortcut: 'F2', disabled: !editable, action: edit },
      activate: { label: t('Set Active Changelist'), icon: 'actions/selectAll', shortcut: 'Ctrl+Space', disabled: !canActivate, action: activate },
    };
  };

  const deleteChangelistEntry = (sel: TreeNode<NodeData>[]): MenuEntry => {
    const row = sel.length === 1 ? sel[0]?.data : undefined;
    const list = row?.kind === 'changelist' ? state.changelists.find(l => l.id === row.id) : undefined;
    const hint = list?.id === 'default' ? t('The default changelist cannot be deleted.')
      : list?.isDefault ? t('Set another changelist active first.') : undefined;
    const disabled = !list || !activeRoot || state.changelists.length <= 1 || !!hint;
    return {
      label: t('Delete Changelist'), icon: 'general/remove', disabled, hint,
      action: () => {
        if (moveScope.current && !disabled && list && activeRoot) {
          fire(commands.commitRemoveChangelist({ id: list.id, root: activeRoot, keys: list.files }));
        }
      },
    };
  };

  const contextMenu = (e: MouseEvent, sel: TreeNode<NodeData>[]) => {
    const files = filesOfNodes(sel);
    const keys = keysOf(files);
    const conflicts = files.filter(f => f.status === 'U');
    const unversioned = files.filter(f => f.status === '?');
    const tracked = files.filter(f => f.status !== '?' && f.status !== '!');
    const eligible = files.filter(f => f.status !== 'U' && f.status !== '!');
    const commitEntry = {
      label: eligible.length > 1 ? t('Commit Files…') : t('Commit File…'),
      disabled: savingSelection || !eligible.length,
      action: () => void commitSelected(keysOf(eligible)),
    };
    const lists = listActions(sel, true);
    const single = files.length === 1 ? files[0] : undefined;
    const entries: MenuEntry[] = [];
    const canRevert = tracked.length > 0 && tracked.every(f =>
      f.status !== 'U' && f.workTree === '.' && state.repos.some(r => r.root === f.root && r.operation !== 'none'),
    );
    const revertResolved: MenuEntry = { label: t('Revert Resolved'), icon: 'vcs/revert', disabled: !canRevert, action: () => fire(commands.commitRevertResolved({ keys: keysOf(tracked) })) };
    const rollbackFile: MenuEntry = { label: t('Rollback File…'), disabled: !tracked.length, action: () => fire(commands.commitRollback({ keys: keysOf(tracked) })) };
    if (conflicts.length) {
      entries.push(
        { label: t('Merge…'), icon: 'vcs/merge', disabled: conflicts.length !== 1, action: () => fire(commands.commitMergeConflict({ key: changeKey(conflicts[0]) })) },
        { label: t('Accept Theirs'), action: () => fire(commands.commitAcceptTheirs({ keys: keysOf(conflicts) })) },
        { label: t('Accept Yours'), action: () => fire(commands.commitAcceptYours({ keys: keysOf(conflicts) })) },
        { separator: true },
      );
    }
    entries.push(
      revertResolved,
      commitEntry,
      { label: t('Rollback…'), icon: 'vcs/revert', shortcut: 'Ctrl+Alt+Z', disabled: !tracked.length, action: () => fire(commands.commitRollback({ keys: keysOf(tracked) })) },
      rollbackFile,
      moveEntry(tracked),
      { label: t('Show Diff'), icon: 'vcs/diff', shortcut: 'Ctrl+D', disabled: !files.length, action: () => showDiff(files) },
      { label: t('Jump to Source'), shortcut: 'F4', disabled: !files.some(f => f.status !== 'D'), action: () => openSource(files) },
      // External tools of the selected change(s): the host validates the path against the open repos.
      ...(files.length
        ? [
            { separator: true } as MenuEntry,
            ...externalToolEntries({ root: files[0].root, path: single?.path }),
          ]
        : []),
      {
        label: t('Copy Path/Reference…'),
        disabled: !files.length,
        children: [
          { label: t('Absolute Path'), action: () => fire(commands.commitCopyPath({ keys, kind: 'absolute' })) },
          { label: t('File Name'), action: () => fire(commands.commitCopyPath({ keys, kind: 'name' })) },
          { separator: true },
          { label: t('Path with Line Number'), action: () => fire(commands.commitCopyPath({ keys, kind: 'lineNumber' })) },
          { label: t('Path from Content Root'), action: () => fire(commands.commitCopyPath({ keys, kind: 'contentRoot' })) },
          { label: t('Path From Repository Root'), action: () => fire(commands.commitCopyPath({ keys, kind: 'repo' })) },
          { separator: true },
          { label: t('Copy Reference'), action: () => fire(commands.commitCopyPath({ keys, kind: 'reference' })) },
        ],
      },
      { separator: true },
      { label: t('Delete'), shortcut: 'Delete', disabled: !files.some(f => f.status !== 'D'), action: () => fire(commands.commitDeleteFiles({ keys })) },
      { label: t('Add to VCS'), shortcut: 'Ctrl+Alt+A', disabled: !unversioned.length, action: () => fire(commands.commitAddToVcs({ keys: keysOf(unversioned) })) },
      { label: t('Add to .gitignore'), disabled: !unversioned.length, action: () => fire(commands.commitIgnore({ keys: keysOf(unversioned) })) },
      { label: t('Remove from VCS'), icon: 'general/remove', disabled: !tracked.length, action: () => fire(commands.commitRemoveFromVcs({ keys: keysOf(tracked) })) },
      { separator: true },
      { label: t('New Changelist…'), icon: 'general/add', action: () => {
        if (moveScope.current) fire(commands.commitNewChangelist({ keys: movableKeys(files) }));
      } },
      deleteChangelistEntry(sel),
      lists.activate,
      lists.edit,
      { label: t('Create Patch from Local Changes…'), icon: 'vcs/patch', disabled: !files.length, action: () => fire(commands.commitCreatePatch({ keys })) },
      { label: t('Copy as Patch to Clipboard'), disabled: !files.length, action: () => fire(commands.commitCopyPatch({ keys })) },
      { label: t('Shelve Changes…'), icon: 'vcsimpl/stash', disabled: !files.length, action: () => fire(commands.commitShelve({ keys })) },
      { separator: true },
      { label: t('Refresh'), icon: 'general/refresh', action: () => fire(commands.commitRefresh()) },
    );
    const gitEntries: MenuEntry[] = [
      commitEntry,
      { label: t('Add'), icon: 'general/add', shortcut: 'Ctrl+Alt+A', disabled: !unversioned.length, action: () => fire(commands.commitAddToVcs({ keys: keysOf(unversioned) })) },
      { label: t('Add to .gitignore'), disabled: !unversioned.length, action: () => fire(commands.commitIgnore({ keys: keysOf(unversioned) })) },
    ];
    if (onOpenBlame && single && single.status !== '?' && single.status !== 'A') {
      gitEntries.push({ label: t('Annotate with Git Blame'), action: () => onOpenBlame(single.root, single.path) });
    }
    if (onShowFileHistory && single && single.status !== '?') {
      gitEntries.push({ label: t('Show History'), icon: 'general/history', action: () => onShowFileHistory(single.root, single.path) });
    }
    gitEntries.push(
      { separator: true },
      { label: t('Compare with Same Repository Version'), icon: 'vcs/diff', shortcut: 'Ctrl+D', disabled: !single, action: () => showDiff([single!]) },
      { label: t('Rollback…'), icon: 'vcs/revert', shortcut: 'Ctrl+Alt+Z', disabled: !tracked.length, action: () => fire(commands.commitRollback({ keys: keysOf(tracked) })) },
      rollbackFile,
      { separator: true },
      { label: t('Resolve Conflicts…'), disabled: !state.conflicts.length, action: () => fire(commands.commitResolveConflicts({ root: activeRoot })) },
      revertResolved,
    );
    entries.push({ label: 'Git', children: gitEntries });
    // Like IntelliJ popups, actions that are not applicable are hidden.
    moveScope.close = showMenu(hideDisabled(entries), anchorAt(e), {
      onClose: () => { moveScope.close = undefined; },
    });
  };

  const [commitTrigger, setCommitTrigger] = useState(0);
  // Set by <CommitPanel />: ⌘⏎ also commits while the changes tree has the focus, like in IntelliJ.
  const commitApi = useRef<CommitPanelApi | undefined>(undefined);
  const registerCommitApi = useCallback((api: CommitPanelApi) => {
    commitApi.current = api;
  }, []);
  const commitSelected = async (keys: string[]) => {
    if (!moveScope.current || savingSelection || !keys.length) return;
    setSavingSelection(true);
    try {
      // The host publishes the exact checks. Do not focus a commit on a rejected or stale selection.
      await commands.commitSetIncludedExactly({ keys });
      if (moveScope.current) {
        setIncluded(new Set(keys));
        setCommitTrigger(x => x + 1);
      }
    } catch {
      // The host displays the error and preserves the previous checked set.
    } finally {
      if (moveScope.current) setSavingSelection(false);
    }
  };

  const onKeyDown = (e: KeyboardEvent, sel: TreeNode<NodeData>[]) => {
    const files = filesOfNodes(sel);
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && e.key.toLowerCase() === 'd') return void showDiff(files), true;
    if (e.key === 'F4') return void openSource(files), true;
    const action = commitShortcut(e, 'tree');
    if (action) {
      e.stopPropagation();
      if (action === 'commit') commitApi.current?.commit(false);
      if (action === 'focus') commitApi.current?.focusMessage();
      return true;
    }
    if (e.key === 'Enter') {
      if (sel.length === 1 && sel[0].children) return false;
      if (settings.doubleClick === 'source') openSource(files);
      else showDiff(files);
      return true;
    }
    if (e.key === 'Delete' || (isMac && e.key === 'Backspace' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey)) return void fire(commands.commitDeleteFiles({ keys: keysOf(files) })), true;
    if (e.ctrlKey !== e.metaKey && e.altKey && !e.shiftKey) {
      const letter = shortcutKey(e);
      if (letter === 'a' || letter === 'z') {
        if (e.defaultPrevented || e.repeat || document.querySelector('.modal-backdrop, .palette-backdrop, .popup')) return true;
        if (letter === 'z') rollback();
        else {
          const keys = keysOf(files.filter(f => f.status === '?'));
          if (keys.length) fire(commands.commitAddToVcs({ keys }));
        }
        return true;
      }
    }
    if (!ctrl && e.altKey && e.shiftKey && shortcutKey(e) === 'm') {
      const targets = moveTargets(files);
      if (targets.length) {
        const tree = e.currentTarget as HTMLElement;
        const anchor = anchorBelow(tree.querySelector('[aria-selected="true"]') ?? tree);
        moveScope.close = showMenu(targets, anchor, {
          title: t('Move to Another Changelist…'),
          class: 'commit-move-picker',
          onClose: () => {
            moveScope.close = undefined;
            if (moveScope.current && tree.isConnected) tree.focus({ preventScroll: true });
          },
        });
        // Arrow/Enter must not also navigate or open files in the underlying tree.
        document.querySelector<HTMLElement>('.commit-move-picker')?.focus();
      }
      return true;
    }
    if (e.key === 'F2') {
      listActions(sel).edit.action();
      return true;
    }
    if (ctrl && e.key === ' ') {
      listActions(sel).activate.action();
      return true;
    }
    if (ctrl && e.shiftKey && e.key.toLowerCase() === 'h') {
      if (files.length) fire(commands.commitShelveSilently({ keys: keysOf(files) }));
      return true;
    }
    return false;
  };

  const viewOptions = (): MenuEntry[] => [
    { separator: true, label: t('Group By') },
    { label: t('Directory'), checked: settings.groupByDirectory, action: () => fire(commands.commitSetSettings({ groupByDirectory: !settings.groupByDirectory })) },
    ...(multiRepo ? [{ label: t('Repository'), checked: settings.groupByRepository, action: () => fire(commands.commitSetSettings({ groupByRepository: !settings.groupByRepository })) }] : []),
    { separator: true, label: t('Show') },
    { label: t('Ignored Files'), icon: settings.showIgnored ? undefined : 'actions/toggleVisibility', checked: settings.showIgnored, action: () => fire(commands.commitSetSettings({ showIgnored: !settings.showIgnored })) },
  ];

  const changelistMenu = (): MenuEntry[] => {
    const lists = listActions(selectedNodes());
    const tracked = selectedFiles().filter(f => f.status !== '?' && f.status !== '!' && f.status !== 'U');
    return [
      { label: t('New Changelist…'), icon: 'general/add', action: () => fire(commands.commitNewChangelist({ keys: keysOf(tracked) })) },
      lists.edit,
      deleteChangelistEntry(selectedNodes()),
      lists.activate,
      moveEntry(tracked),
    ];
  };

  const ops = repos.filter(r => r.operation !== 'none');
  // Nothing selected: the toolbar entries that need a change (rollback / shelve / diff) are disabled, like IntelliJ.
  const selectedChanges = selectedFiles();
  const selectedTracked = selectedChanges.filter(f => f.status !== '?' && f.status !== '!');

  return (
    <>
      <Toolbar class="changes-toolbar">
        <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={() => fire(commands.commitRefresh())} />
        <ActionButton icon="vcs/revert" tip={t('Rollback…')} shortcut="Ctrl+Alt+Z" disabled={!selectedTracked.length} onClick={rollback} />
        <ActionButton icon="vcs/diff" tip={t('Show Diff')} shortcut="Ctrl+D" disabled={!selectedChanges.length} onClick={() => showDiff()} />
        <ActionButton icon="vcs/changelist" tip={t('Changelists')} menu={changelistMenu} />
        <ActionButton icon="vcs/shelve" tip={t('Shelve Silently')} shortcut="Ctrl+Shift+H" disabled={!selectedChanges.length} onClick={() => fire(commands.commitShelveSilently({ keys: keysOf(selectedChanges) }))} />
        <ActionButton icon="general/show" tip={t('View Options')} menu={viewOptions} />
        <Separator />
        <ActionButton
          icon="general/expandAll"
          tip={t('Expand All')}
          onClick={() => {
            const next = new Set([...expanded, ...allGroupKeys(nodes)]);
            setExpanded(next);
            persist('expanded', [...next], 'commit');
          }}
        />
        <ActionButton
          icon="general/collapseAll"
          tip={t('Collapse All')}
          onClick={() => {
            setExpanded(new Set());
            persist('expanded', [], 'commit');
          }}
        />
      </Toolbar>
      {ops.map(r => (
        // A confirmation belongs to this exact displayed operation, not to the next one after a refresh.
        <OperationBanner repo={r} key={JSON.stringify([activeRoot, r.root, r.operation, r.headHash, r.branch, r.rebaseHeadName, r.operationTarget, r.rebaseAbortToken])}>
          <span>{operationText(r, multiRepo)}</span>
          <span class="spacer" />
          {state.conflicts.some(c => c.root === r.root) ? (
            <button type="button" class="link" onClick={() => fire(commands.commitResolveConflicts({ root: r.root }))}>
              {t('Resolve…')}
            </button>
          ) : (
            r.operation !== 'bisect' && (
              <button type="button" class="link" onClick={() => fire(commands.commitOperation({ action: 'continue', root: r.root }))}>
                {OPERATION_ACTIONS[r.operation]?.continue}
              </button>
            )
          )}
          {(r.operation === 'rebase' || r.operation === 'cherry-pick' || r.operation === 'revert') && (
            <button type="button" class="link" onClick={() => fire(commands.commitOperation({ action: 'skip', root: r.root }))}>
              {t('Skip Commit')}
            </button>
          )}
        </OperationBanner>
      ))}
      {state.conflicts.length > 0 && ops.length === 0 && (
        <div class="banner warning">
          <span>{t('Cannot proceed due to merge conflicts')}</span>
          <span class="spacer" />
          <button type="button" class="link" onClick={() => fire(commands.commitResolveConflicts({ root: activeRoot }))}>
            {t('Resolve…')}
          </button>
        </div>
      )}
      <Split vertical persistKey="commit-panel" initial={200} second min={120}>
        <Tree<NodeData>
          class="changes-tree"
          nodes={nodes}
          expanded={expanded}
          onExpandedChange={e => {
            setExpanded(e);
            persist('expanded', [...e], 'commit');
          }}
          selection={selection}
          onSelectionChange={setSelection}
          checkState={checkState}
          onCheck={onCheck}
          onOpen={n => {
            if (n.data?.kind !== 'file') return;
            if (settings.doubleClick === 'source') openSource([n.data.change]);
            else showDiff([n.data.change]);
          }}
          onContextMenu={contextMenu}
          onKeyDown={onKeyDown}
          draggable
          onDrop={(target, keys) => {
            const listNode = target.data?.kind === 'changelist' ? target : undefined;
            const id = listNode ? (listNode.data as { id: string }).id : state.changelists.find(l => target.data?.kind === 'file' && l.files.includes(changeKey(target.data.change)))?.id;
            if (!id) return;
            const selected = filesOfNodes(keys.map(k => allNodes.get(k)).filter((n): n is TreeNode<NodeData> => !!n));
            const tracked = movableKeys(selected);
            if (tracked.length) fire(commands.commitMoveToChangelist({ keys: tracked, listId: id }));
          }}
          emptyText={
            <>
              <div>{t('No changes')}</div>
              <div class="secondary" style={{ marginTop: '4px' }}>
                {t('Modified files will appear here')}
              </div>
            </>
          }
        />
        <CommitPanel state={state} activeRoot={activeRoot} included={included} savingSelection={savingSelection} commitTrigger={commitTrigger} focusToken={focusMessageToken} draft={draft} onSelectCommit={onSelectCommit} onCommitApi={registerCommitApi} />
      </Split>
    </>
  );
}

function hideDisabled(entries: MenuEntry[]): MenuEntry[] {
  return entries.filter(e => e.separator || !e.disabled).map(e => (!e.separator && e.children ? { ...e, children: hideDisabled(e.children) } : e));
}
