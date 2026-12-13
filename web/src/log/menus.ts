// Context menus and action groups of the log tab (Vcs.Log.ContextMenu, Vcs.FileHistory.ContextMenu,
// the branches pane ref actions and Vcs.Log.ChangesBrowser.Popup), plus the View Options /
// Graph Options / Configure Layout groups. Every action is dispatched to the host over the
// instance scope as `action { command, args }` (docs/CONTRACTS.md §7, P1-D summary RPC list).

import type { ContextInfo, Change, Ref, RowData } from '../types/bindings';
import { type Anchor, type MenuEntry, showMenu } from '../lib/menu';
import { externalToolEntries } from '../lib/externalTools';
import { t } from '../lib/l10n';
import { changedFileRange } from './changeRange';
import type { LogStore } from './store';
import { goToRelative } from './table';

// A multi-root diff must never inherit the active repository. Row indices refer to the
// current generation's repositories, which may differ from the initial tab payload.
function comparisonRoot(store: LogStore, rows: RowData[]) {
  const roots = new Set(
    rows.map((r) => (r.r != null ? store.repos[r.r]?.root : store.init.multi ? undefined : store.root)),
  );
  return roots.size === 1 ? [...roots][0] : undefined;
}

function replayTarget(store: LogStore, rows: RowData[]) {
  const root = comparisonRoot(store, rows);
  const repo = store.repos.find((r) => r.root === root);
  const path = store.init.mode === 'history' && store.filters?.paths.length === 1 ? store.filters.paths[0] : undefined;
  if (!repo?.head.hash || (!repo.head.detached && !repo.head.branch) || (store.init.mode === 'history' && !path))
    return;
  return {
    root: repo.root,
    hashes: rows.map((r) => r.h),
    expectedHead: repo.head.hash,
    expectedBranch: repo.head.detached ? null : repo.head.branch,
    path,
  };
}

function showInLog(store: LogStore, hash: string) {
  if (store.cb.onShowInLog) store.cb.onShowInLog(hash);
  else store.sendAction('commit', { id: 'showInLog', root: store.root, hashes: [hash] });
}

export function historyPreviewTarget(store: LogStore, rows = store.selectedRows()) {
  const initial = store.init.filters?.paths;
  const path = initial?.length === 1 ? initial[0] : undefined;
  return store.init.mode === 'history' &&
    !store.init.multi &&
    path &&
    store.filters.paths.length === 1 &&
    store.filters.paths[0] === path &&
    comparisonRoot(store, rows) === store.root &&
    rows.length >= 1 &&
    rows.length <= 2
    ? { root: store.root, path, hashes: rows.map((r) => r.h) }
    : undefined;
}

export function runCommitAction(store: LogStore, id: string, arg?: string) {
  const rows = store.selectedRows();
  const hashes = rows.map((r) => r.h);
  if (!hashes.length) return;
  if (id === 'cherryPick' || id === 'revert') {
    const target = replayTarget(store, rows);
    if (!target) return store.cb.onError?.(new Error(t('Select commits from one repository')));
    return store.sendAction('commit', { ...target, id });
  }
  if (id === 'showInLog' && hashes.length === 1) return showInLog(store, hashes[0]);
  if (id === 'historyDiff') {
    const target = historyPreviewTarget(store, rows);
    if (target) return store.sendAction('commit', { id, ...target });
    return;
  }
  if (id === 'showDiff') {
    const root = comparisonRoot(store, rows);
    if (!root) return store.cb.onError?.(new Error(t('Select commits from one repository')));
    // Show Diff opens the first selected commit, not the range of all selected commits.
    return store.sendAction('commit', { id, root, hashes: [hashes[0]] });
  }
  store.sendAction('commit', { id, hashes, arg });
}

const short = (h: string) => h.slice(0, 8);

/** Root of the repository a log row belongs to (multi-root logs index `init.repos`). */
function repoRootOf(store: LogStore, row: RowData | undefined): string {
  const repo = row?.r != null ? store.init.repos[row.r] : undefined;
  return repo?.root ?? store.root;
}

/** Hosting provider of a commit URL, when it can be recognized; the menu text stays provider-neutral otherwise. */
function webHostName(url: string): string | undefined {
  if (/github/.test(url)) return 'GitHub';
  if (/gitlab/.test(url)) return 'GitLab';
  if (/bitbucket/.test(url)) return 'Bitbucket';
  return undefined;
}

/** "Open on GitHub" for a recognized provider, "Open in Browser" for any other hosting. */
function webEntry(url: string, store: LogStore): MenuEntry {
  const host = webHostName(url);
  return {
    label: host ? t('Open on {0}', host) : t('Open in Browser'),
    icon: host === 'GitHub' ? 'vcs/github' : 'toolwindows/web',
    action: () => store.openUrl(url),
  };
}

/** Vcs.Log.ContextMenu + Git.Log.ContextMenu. */
export async function commitMenu(store: LogStore, anchor: Anchor) {
  const rows = store.selectedRows();
  if (!rows.length) return;
  const hashes = rows.map((r) => r.h);
  const row = rows[0];
  // Capture before the context request: a popup may outlive the original selection.
  const rowRepo =
    rows.length !== 1
      ? undefined
      : row.r != null
        ? store.repos[row.r]
        : store.init.multi
          ? undefined
          : store.repos.find((repo) => repo.root === store.root);
  const target =
    rowRepo?.head.hash && (rowRepo.head.detached || rowRepo.head.branch)
      ? {
          root: rowRepo.root,
          hashes: [row.h],
          expectedHead: rowRepo.head.hash,
          expectedBranch: rowRepo.head.detached ? null : rowRepo.head.branch,
        }
      : undefined;
  const rebase =
    rowRepo && !rowRepo.head.detached && rowRepo.head.branch && rowRepo.head.hash
      ? {
          id: 'interactiveRebase',
          root: rowRepo.root,
          hashes: [row.h],
          expectedBranch: rowRepo.head.branch,
          expectedHead: rowRepo.head.hash,
        }
      : undefined;
  const pushRoot = rows.length === 1 ? repoRootOf(store, rows[0]) : undefined;
  const pushBranch = store.repos.find((repo) => repo.root === pushRoot && !repo.head.detached)?.head.branch;
  const diffRoot = comparisonRoot(store, rows);
  // Read-only File History actions use this snapshot, not the selection after the menu opens.
  const historyTarget = historyPreviewTarget(store, rows);
  const annotateTarget = historyTarget?.hashes.length === 1 ? historyTarget : undefined;
  const capturedReplay = replayTarget(store, rows);
  const info = await store.contextInfo(hashes);
  const compareRoot = info.mixedRoots ? undefined : diffRoot;
  const one = rows.length === 1;
  const current = store.currentBranch;
  const editable = info.inHead && info.operation === 'none';
  const noMergesEditable = editable && !info.hasMerges;
  const a = (id: string, arg?: string) => () => runCommitAction(store, id, arg);
  const stagedRewrite = (id: 'fixup' | 'squashInto'): MenuEntry => ({
    label: id === 'fixup' ? t('Fixup…') : t('Squash Into…'),
    disabled: !rebase || !noMergesEditable,
    action: () => {
      if (rebase && noMergesEditable) store.sendAction('commit', { ...rebase, id });
    },
  });

  const tagTarget =
    one &&
    capturedReplay &&
    !info.mixedRoots &&
    info.operation === 'none' &&
    (store.init.mode !== 'history' || annotateTarget)
      ? capturedReplay
      : undefined;
  const newTag: MenuEntry = {
    label: t('New Tag…'),
    disabled: !tagTarget,
    action: () => {
      if (tagTarget) store.sendAction('commit', { id: 'newTag', ...tagTarget });
    },
  };
  const replay = info.mixedRoots || info.operation !== 'none' || info.hasMerges ? undefined : capturedReplay;
  const applyCommit = (id: 'cherryPick' | 'revert'): MenuEntry => ({
    label: id === 'cherryPick' ? t('Cherry-Pick') : rows.length > 1 ? t('Revert Commits') : t('Revert Commit'),
    icon: id === 'cherryPick' ? 'dvcs/cherryPick' : undefined,
    disabled: !replay,
    action: () => {
      if (replay) store.sendAction('commit', { ...replay, id });
    },
  });

  const rewrite = replay && replay.expectedBranch && noMergesEditable ? replay : undefined;
  const undo = rewrite && one && hashes[0] === rewrite.expectedHead ? rewrite : undefined;
  const selectedHashes = new Set(hashes);
  const consecutive =
    rows.length >= 2 &&
    rows.filter((row) => row.p?.length === 1 && selectedHashes.has(row.p[0])).length === rows.length - 1;
  const squash = rewrite && consecutive ? rewrite : undefined;
  const historyEdit = (id: 'undo' | 'drop' | 'squash', reviewed: typeof rewrite) => () => {
    if (reviewed) store.sendAction('commit', { ...reviewed, id });
  };

  const canCheckout = !!target && !info.mixedRoots && info.operation === 'none';
  const rowDialog = (id: 'reset' | 'newBranch') => () => {
    if (canCheckout) store.sendAction('commit', { ...target, id });
  };
  const checkoutAction = (arg?: string) => () => {
    if (canCheckout) store.sendAction('commit', { ...target, id: arg ? 'checkoutBranch' : 'checkoutRevision', arg });
  };
  const checkout: MenuEntry[] = [];
  if (one && target) {
    const branchRefs = info.refs.filter(
      (r) => (r.type === 'local' || r.type === 'remote') && r.root === target.root && r.hash === row.h,
    );
    const names = new Set(branchRefs.map((r) => r.name));
    for (const r of branchRefs)
      checkout.push({
        label: names.size === branchRefs.length ? r.name : r.fullName,
        icon: r.type === 'local' ? 'general/vcs' : undefined,
        disabled: r.current ?? undefined,
        action: checkoutAction(r.fullName),
      });
    if (branchRefs.length) checkout.push({ separator: true });
    checkout.push({ label: t("Revision '{0}'", short(hashes[0])), action: checkoutAction() });
  }
  const checkoutEntry: MenuEntry =
    checkout.length === 1
      ? { label: t("Checkout Revision '{0}'", short(hashes[0])), disabled: !canCheckout, action: checkoutAction() }
      : { label: t('Checkout'), disabled: !canCheckout, children: checkout };

  const branchGroups: MenuEntry[] = info.refs
    .filter((r) => r.type !== 'stash')
    .map((r) => ({
      label: r.type === 'tag' ? t("Tag '{0}'", r.name) : t("Branch '{0}'", r.name),
      children: refActions(store, r, current),
    }));

  const entries: MenuEntry[] = [
    { label: t('Copy Revision Number'), icon: 'general/copy', shortcut: 'Ctrl+C', action: a('copy') },
    {
      label: t('Create Patch…'),
      icon: 'vcs/patch',
      disabled: !compareRoot,
      hint: !compareRoot ? t('Select commits from one repository') : undefined,
      action: () => {
        if (compareRoot) store.sendAction('commit', { id: 'createPatch', root: compareRoot, hashes });
      },
    },
    applyCommit('cherryPick'),
    { separator: true },
    one ? checkoutEntry : { label: t('Checkout'), disabled: true },
    {
      label: t('Preview First Changed File at Revision…'),
      disabled: !one || !compareRoot,
      action: () => {
        if (one && compareRoot)
          store.sendAction('commit', { id: 'showRepositoryAtRevision', root: compareRoot, hashes });
      },
    },
    {
      label: t('Compare Versions'),
      icon: 'vcs/diff',
      disabled: rows.length !== 2 || !compareRoot,
      hint: rows.length === 2 && !compareRoot ? t('Select commits from one repository') : undefined,
      action: () => store.sendAction('commit', { id: 'compareVersions', root: compareRoot, hashes }),
    },
    {
      label: t('Compare with Local'),
      disabled: !one || !compareRoot,
      action: () => store.sendAction('commit', { id: 'compareWithLocal', root: compareRoot, hashes }),
    },
    { separator: true },
    {
      label: t('Reset Current Branch to Here…'),
      icon: 'vcs/revert',
      disabled: !canCheckout,
      action: rowDialog('reset'),
    },
    applyCommit('revert'),
    { label: t('Undo Commit…'), disabled: !undo, action: historyEdit('undo', undo) },
    { separator: true },
    {
      label: t('Edit Commit Message…'),
      shortcut: 'F2',
      disabled: !one || !editable || !compareRoot,
      action: () => {
        if (one && editable && compareRoot) store.sendAction('commit', { id: 'reword', root: compareRoot, hashes });
      },
    },
    stagedRewrite('fixup'),
    stagedRewrite('squashInto'),
    {
      label: rows.length > 1 ? t('Drop Commits') : t('Drop Commit'),
      disabled: !rewrite,
      action: historyEdit('drop', rewrite),
    },
    {
      label: t('Squash Commits…'),
      disabled: !squash,
      hint: rewrite && rows.length >= 2 && !consecutive ? t('Select consecutive commits to squash') : undefined,
      action: historyEdit('squash', squash),
    },
    {
      label: t('Interactively Rebase from Here…'),
      disabled: !rebase || !noMergesEditable,
      action: () => {
        if (rebase && noMergesEditable) store.sendAction('commit', rebase);
      },
    },
    {
      label: t('Push All up to Here…'),
      disabled: !pushRoot || !pushBranch || !info.inHead || info.operation !== 'none',
      action: () => {
        if (pushRoot && pushBranch && info.inHead && info.operation === 'none') {
          store.sendAction('commit', { id: 'pushUpTo', root: pushRoot, branch: pushBranch, hashes });
        }
      },
    },
    { label: t('Add Commits to Remote Branch…'), disabled: true },
    { separator: true },
    ...branchGroups,
    { label: t('New Branch…'), disabled: !canCheckout, action: rowDialog('newBranch') },
    newTag,
    { separator: true },
    {
      label: t('Go to Child Commit'),
      shortcut: '←',
      disabled: !one,
      action: () => void goToRelative(store, 'child', row),
    },
    {
      label: t('Go to Parent Commit'),
      shortcut: '→',
      disabled: !one,
      action: () => void goToRelative(store, 'parent', row),
    },
  ];
  if (info.webUrl) {
    entries.push({ separator: true }, webEntry(info.webUrl, store));
  }
  // Commit-level external tools: the repository root / the selected commit on its remote.
  entries.push(
    { separator: true },
    ...externalToolEntries({ root: repoRootOf(store, rows[0]), hash: one ? hashes[0] : undefined }),
  );
  showMenu(
    store.init.mode === 'history'
      ? historyMenu(store, info, hashes, a, stagedRewrite, applyCommit, newTag, historyTarget, annotateTarget)
      : entries,
    anchor,
  );
}

/** Vcs.FileHistory.ContextMenu */
function historyMenu(
  store: LogStore,
  info: ContextInfo,
  hashes: string[],
  a: (id: string) => () => void,
  stagedRewrite: (id: 'fixup' | 'squashInto') => MenuEntry,
  applyCommit: (id: 'cherryPick' | 'revert') => MenuEntry,
  newTag: MenuEntry,
  historyTarget?: ReturnType<typeof historyPreviewTarget>,
  annotateTarget?: ReturnType<typeof historyPreviewTarget>,
): MenuEntry[] {
  const count = hashes.length;
  const one = count === 1;
  const getHash = one ? hashes[0] : undefined;
  const preview = (id: 'historyShowFile' | 'historyCompareWithLocal' | 'historyDiff') => ({
    disabled: !historyTarget || (id !== 'historyDiff' && !one),
    action: () => {
      if (historyTarget && (id === 'historyDiff' || one)) store.sendAction('commit', { id, ...historyTarget });
    },
  });
  const entries: MenuEntry[] = [
    { label: t('Copy Revision Number'), icon: 'general/copy', shortcut: 'Ctrl+C', action: a('copy') },
    {
      label: t('Create Patch…'),
      icon: 'vcs/patch',
      disabled: !one,
      action: () => {
        if (one) store.sendAction('commit', { id: 'createPatch', hashes: [hashes[0]] });
      },
    },
    applyCommit('cherryPick'),
    { separator: true },
    {
      label: t('Get'),
      icon: 'general/download',
      disabled: !getHash,
      // Get writes a file, so keep the revision that this menu was opened for.
      action: () => {
        if (getHash) store.sendAction('commit', { id: 'historyGet', hashes: [getHash] });
      },
    },
    { label: t('Show File at Revision'), ...preview('historyShowFile') },
    { label: t('Compare with Local'), ...preview('historyCompareWithLocal') },
    { label: t('Show Diff'), icon: 'vcs/diff', shortcut: 'Ctrl+D', ...preview('historyDiff') },
    {
      label: t('Show All Affected Files'),
      icon: 'vcs/changes',
      disabled: !one,
      action: () => {
        if (one) void store.showAllAffectedFiles(hashes[0]);
      },
    },
    {
      label: t('Annotate'),
      icon: 'general/listFiles',
      disabled: !annotateTarget,
      action: () => {
        if (annotateTarget) store.sendAction('commit', { id: 'historyAnnotate', ...annotateTarget });
      },
    },
    {
      label: t('Show in VCS Log'),
      icon: 'toolwindows/vcs',
      disabled: !one,
      action: () => {
        if (one) showInLog(store, hashes[0]);
      },
    },
    applyCommit('revert'),
    stagedRewrite('fixup'),
    stagedRewrite('squashInto'),
    { separator: true },
    newTag,
  ];
  if (info.webUrl) entries.push({ separator: true }, webEntry(info.webUrl, store));
  return entries;
}

/** A ref of the branches pane; `all` holds the same-named refs of several repositories merged into one row. */
export type MergedRef = Ref & { all?: Ref[] };

/** Repository roots a ref belongs to (several for a merged ref). */
export function refRoots(store: LogStore, r: MergedRef): string[] {
  return r.all ? r.all.map((x) => x.root ?? store.root) : [r.root ?? store.root];
}

function oneRef(store: LogStore, r: MergedRef) {
  const roots = refRoots(store, r);
  const root = roots[0];
  // Capture one row now. A shared display name is not authority to
  // check out the first repository (or all of them).
  const head =
    roots.length === 1 && (!store.init.multi || r.root)
      ? store.repos.find((repo) => repo.root === root)?.head
      : undefined;
  return head?.hash && head.operation === 'none' && (head.detached || head.branch) && r.hash
    ? {
        root,
        type: r.type,
        name: r.name,
        expectedHash: r.hash,
        expectedHead: head.hash,
        currentBranch: head.detached ? null : head.branch,
      }
    : undefined;
}

// The singleton HEAD row names the primary repository, even in a filtered multi-root tab.
export function newBranchFrom(store: LogStore, ref?: MergedRef) {
  const head = store.head;
  const source = ref
    ? oneRef(store, ref)
    : head.hash && head.operation === 'none' && (head.detached || head.branch)
      ? {
          type: 'head',
          name: 'HEAD',
          root: store.root,
          expectedHash: head.hash,
          expectedHead: head.hash,
          currentBranch: head.detached ? null : head.branch,
        }
      : undefined;
  return {
    disabled: !source,
    action: () => {
      if (source) store.sendAction('branch', { id: 'newBranchFrom', ...source });
    },
  };
}

export function compareRef(store: LogStore, ref: MergedRef | undefined) {
  const targets = (ref?.all ?? (ref ? [ref] : [])).map((row) => {
    const root = row.root ?? (store.init.multi ? undefined : store.root);
    const head = store.repos.find((repo) => repo.root === root)?.head;
    return root && row.hash && head?.hash && (head.detached || head.branch)
      ? {
          root,
          type: row.type,
          name: row.name,
          currentBranch: head.detached ? null : head.branch,
          expectedHead: head.hash,
          expectedHash: row.hash,
        }
      : undefined;
  });
  const disabled = targets.length === 0 || targets.some((target) => !target);
  const heads = new Set(targets.map((target) => target?.currentBranch));
  const label = t("Compare with '{0}'", (heads.size === 1 ? [...heads][0] : undefined) ?? 'HEAD');
  return {
    label,
    disabled,
    action: () => {
      if (!disabled) for (const target of targets) store.sendAction('branch', { id: 'compare', ...target });
    },
  };
}

/** Runs a branch action (`action branch`); a merged ref runs it in each of its repositories. */
export function sendBranchAction(store: LogStore, id: string, r: MergedRef) {
  if ((r.type === 'local' && (id === 'rename' || id === 'delete')) || (r.type === 'tag' && id === 'delete')) {
    if (id === 'delete' && r.current) return;
    const target = oneRef(store, r);
    if (!target) return store.cb.onError?.(new Error(t('Select branches from one repository')));
    return store.sendAction('branch', { id, ...target });
  }
  if (id === 'toggleFavorite') {
    if (r.type !== 'local' && r.type !== 'remote') return;
    const roots = (r.all ?? [r])
      .filter((x) => !!x.favorite === !!r.favorite)
      .map((x) => x.root ?? (store.init.multi ? undefined : store.root));
    if (roots.some((root) => !root)) return store.cb.onError?.(new Error(t('Select branches from one repository')));
    for (const root of roots)
      store.sendAction('branch', { id, name: r.name, type: r.type, root, arg: r.favorite ? 'remove' : 'add' });
    return;
  }
  const roots = refRoots(store, r);
  store.sendAction('branch', {
    id,
    name: r.name,
    type: r.type,
    root: roots[0],
    roots: roots.length > 1 ? roots : undefined,
  });
}

/** Delete selected rows as one reviewed request, never one call per clone of a merged row. */
export function selectedDelete(store: LogStore, refs: (MergedRef | undefined)[], toolbar = false) {
  const single = refs.length === 1 && refs[0];
  if (single && single.type !== 'local') {
    const disabled = !!single.current || refRoots(store, single).length !== 1 || (store.init.multi && !single.root);
    return {
      disabled,
      action: () => {
        if (!disabled) sendBranchAction(store, 'delete', single);
      },
    };
  }
  const targets = refs.filter((r) => !r?.current).map((r) => (r?.type === 'local' ? oneRef(store, r) : undefined));
  const disabled = !targets.length || targets.some((t) => !t) || (toolbar && refs.some((r) => r?.current));
  return {
    disabled,
    action: () => {
      if (disabled) return;
      if (single) return store.sendAction('branch', { id: 'delete', ...targets[0] });
      return store.sendAction('branch', { id: 'deleteLocals', targets });
    },
  };
}

/** Snapshot the exact local rows (including each clone of a merged row)
 * before a menu opens. Update each root separately, never a roots × refs product. */
export function selectedUpdate(store: LogStore, refs: MergedRef[]) {
  const targets = refs
    .flatMap((r) => r.all ?? [r])
    .filter((r) => r.type === 'local')
    // Advance the checked-out branch last so earlier selections retain their reviewed HEAD.
    .sort((a, b) => Number(!!a.current) - Number(!!b.current))
    .map((r) => {
      const root = store.init.multi ? r.root : store.root;
      const head = store.repos.find((repo) => repo.root === root)?.head;
      return {
        root,
        type: r.type,
        name: r.name,
        expectedHash: r.hash,
        arg: r.upstream,
        currentBranch: head?.detached ? null : head?.branch,
        expectedHead: head?.hash,
      };
    });
  return {
    disabled: !targets.length || targets.some((t) => !t.root || !t.expectedHash || !t.expectedHead),
    action: () => store.sendAction('branch', { id: 'update', targets }),
  };
}

/** Actions of a branch / tag node (Git.Branch.Backend + branches popup), with IntelliJ texts. */
export function refActions(store: LogStore, r: MergedRef, current: string | undefined): MenuEntry[] {
  const roots = refRoots(store, r);
  if (r.all) {
    // The current branch of a merged ref: the one shared by all its repositories, if any.
    const heads = new Set(roots.map((x) => store.repos.find((repo) => repo.root === x)?.head.branch));
    current = heads.size === 1 ? ([...heads][0] ?? undefined) : undefined;
  } else if (r.root) current = store.repos.find((x) => x.root === r.root)?.head.branch ?? current;
  const cur = current ?? 'HEAD';
  const target = oneRef(store, r);
  const integrate = (
    id: 'mergeIntoCurrent' | 'rebaseCurrentOnto' | 'checkoutAndRebase' | 'pullMerge' | 'pullRebase',
  ) => ({
    disabled: !target?.currentBranch,
    action: () => {
      if (target?.currentBranch) store.sendAction('branch', { id, ...target });
    },
  });
  const edit = (id: 'rename' | 'delete') => ({
    disabled: !target || (id === 'delete' && !!r.current),
    action: () => {
      if (target) store.sendAction('branch', { id, ...target });
    },
  });
  const checkout = {
    label: t('Checkout'),
    disabled: !target,
    action: () => {
      if (target) store.sendAction('branch', { id: 'checkout', ...target });
    },
  };
  const create = { label: t("New Branch from '{0}'…", r.name), ...newBranchFrom(store, r) };
  const upstream = r.upstream;
  const track = {
    disabled: !target,
    action: () => {
      if (target) store.sendAction('branch', { id: 'trackRemote', ...target, arg: upstream });
    },
  };
  const update = selectedUpdate(store, [r]);
  const comparison = compareRef(store, r);
  const act = (id: string) => () => sendBranchAction(store, id, r);
  const each = (id: string, args: (root: string) => object) => () =>
    roots.forEach((x) => store.sendCommand(id, args(x)));
  if (r.type === 'tag') {
    return [
      checkout,
      create,
      { separator: true },
      comparison,
      {
        label: t('Show Diff with Working Tree'),
        action: each('ideagittool.branch.showDiffWithWorkingTree', (x) => ({ root: x, name: r.name, type: 'tag' })),
      },
      { separator: true },
      { label: t("Merge '{0}' into '{1}'", r.name, cur), ...integrate('mergeIntoCurrent') },
      { separator: true },
      {
        label: t('Push Tag…'),
        disabled: !target,
        action: () => {
          if (target) store.sendAction('branch', { id: 'push', ...target });
        },
      },
      { separator: true },
      { label: t('Delete'), icon: 'general/delete', ...edit('delete') },
    ];
  }
  const isCurrent = r.type === 'local' && r.name === current;
  if (isCurrent) {
    return [
      create,
      { separator: true },
      { label: t('Update'), icon: 'vcs/update', ...update },
      { label: t('Push…'), icon: 'vcs/push', shortcut: 'Ctrl+Shift+K', action: act('push') },
      { label: t('Tracked Branch…'), ...track },
      { separator: true },
      { label: t('Rename…'), shortcut: 'F2', ...edit('rename') },
      { separator: true },
      {
        label: r.favorite ? t('Remove from Favorites') : t('Add to Favorites'),
        icon: r.favorite ? 'nodes/star' : 'nodes/starEmpty',
        action: act('toggleFavorite'),
      },
    ];
  }
  const entries: MenuEntry[] = [
    checkout,
    create,
    { label: t("Checkout and Rebase onto '{0}'", cur), ...integrate('checkoutAndRebase') },
    { separator: true },
    comparison,
    { label: t('Show Diff with Working Tree'), action: act('showDiffWithWorkingTree') },
    { separator: true },
    { label: t("Rebase '{0}' onto '{1}'", cur, r.name), ...integrate('rebaseCurrentOnto') },
    { label: t("Merge '{0}' into '{1}'", r.name, cur), ...integrate('mergeIntoCurrent') },
    { separator: true },
  ];
  if (r.type === 'local') {
    entries.push(
      {
        label: t('Update'),
        icon: 'vcs/update',
        disabled: update.disabled || !(r.all ?? [r]).some((row) => row.upstream),
        action: update.action,
      },
      { label: t('Push…'), icon: 'vcs/push', action: act('push') },
      { label: t('Tracked Branch…'), ...track },
      { separator: true },
      { label: t('Rename…'), ...edit('rename') },
      { label: t('Delete'), icon: 'general/delete', ...edit('delete') },
    );
  } else {
    entries.push(
      { label: t("Pull into '{0}' Using Rebase", cur), ...integrate('pullRebase') },
      { label: t("Pull into '{0}' Using Merge", cur), ...integrate('pullMerge') },
      { separator: true },
      { label: t('Delete'), icon: 'general/delete', action: act('delete') },
    );
  }
  entries.push(
    { separator: true },
    {
      label: r.favorite ? t('Remove from Favorites') : t('Add to Favorites'),
      icon: r.favorite ? 'nodes/star' : 'nodes/starEmpty',
      action: act('toggleFavorite'),
    },
  );
  return entries;
}

/** A changes action of the selected commit's file list (`action change`). */
export function changeAction(store: LogStore, id: string, changes: Change[]) {
  const d = store.details;
  if (!d || !changes.length) return;
  store.sendAction('change', {
    id,
    changes,
    left: d.left,
    right: d.right,
    hashes: store.selectedRows().map((r) => r.h),
  });
}

/** Destructive snapshot restore only runs for one current commit and explicit file selections. */
export function canRestoreSelectedFiles(store: LogStore, files: Change[]): boolean {
  const details = store.details;
  const commit = details?.details[0];
  const root = files[0]?.root;
  return (
    !!details &&
    !!commit &&
    !!root &&
    details.details.length === 1 &&
    commit.parents.length <= 1 &&
    !details.toParents &&
    !store.detailsLoading &&
    store.selection.size === 1 &&
    store.selection.has(commit.hash) &&
    commit.root === root &&
    files.every((file) => file.root === root)
  );
}

export function canRestoreHistoricalFiles(store: LogStore, files: Change[]): boolean {
  return (
    canRestoreSelectedFiles(store, files) &&
    files.every((file) => !file.oldPath && ['M', 'A', 'D'].includes(file.status))
  );
}

export function restoreSelectedFiles(store: LogStore, id: 'revertSelected' | 'applySelected', files: Change[]) {
  if (!canRestoreHistoricalFiles(store, files)) return;
  const details = store.details!;
  store.sendAction('change', {
    id,
    root: files[0].root,
    changes: files,
    left: details.left,
    right: details.right,
    hashes: [...store.selection],
  });
}

/** Vcs.Log.ChangesBrowser.Popup; `onOpenFile` routes Edit Source into the built-in viewer. */
export async function changesMenu(
  store: LogStore,
  anchor: Anchor,
  changes: Change[],
  onOpenFile?: (root: string, path: string, line?: number) => void,
  selectedFiles: Change[] = changes,
) {
  const snapshot = store.detailsMatchSelection ? store.details : null;
  const file = selectedFiles.length === 1 && changes.length === 1 ? selectedFiles[0] : undefined;
  const range =
    file && snapshot && (snapshot.toParents || !snapshot.revs || snapshot.revs[file.root])
      ? changedFileRange(snapshot, file)
      : undefined;
  // Capture the target before loading context and before the popup can outlive the selection.
  const fileDiff = file && range ? { file, ...range } : undefined;
  const history = file ? store.fileHistoryAction([file]) : undefined;
  const previewable = !!fileDiff && !snapshot?.toParents && fileDiff.file.status !== 'D';
  const source =
    file &&
    snapshot &&
    onOpenFile &&
    !store.detailsLoading &&
    file.status !== 'D' &&
    file.path &&
    store.repos.some((repo) => repo.root === file.root) &&
    (snapshot.toParents
      ? snapshot.toParents.some((group) => group.changes.includes(file))
      : snapshot.changes.includes(file))
      ? { root: file.root, path: file.path }
      : undefined;
  const sourceSelectionStale = source ? store.selectionGuard() : undefined;
  const editSource =
    source && onOpenFile && sourceSelectionStale
      ? () => {
          if (
            !sourceSelectionStale() &&
            snapshot === store.details &&
            store.detailsMatchSelection &&
            !store.detailsLoading &&
            store.repos.some((repo) => repo.root === source.root)
          ) {
            onOpenFile(source.root, source.path);
          }
        }
      : undefined;
  const openFileDiff = (id: 'compareWithLocal' | 'openRepositoryVersion' | 'get') => () => {
    if (!fileDiff || snapshot?.toParents) return;
    store.sendAction('change', { id, root: fileDiff.file.root, changes: [fileDiff.file], right: fileDiff.right });
  };
  const restoreDetails = store.details;
  const patchCommit = restoreDetails?.details[0];
  const patch =
    patchCommit && restoreDetails && canRestoreSelectedFiles(store, selectedFiles)
      ? {
          id: 'createPatch',
          root: patchCommit.root,
          changes: selectedFiles,
          left: restoreDetails.left,
          right: restoreDetails.right,
          hashes: [patchCommit.hash],
        }
      : undefined;
  const beforeFile = selectedFiles.length === 1 ? selectedFiles[0] : undefined;
  const beforeRange =
    beforeFile && restoreDetails ? (restoreDetails.revs?.[beforeFile.root] ?? restoreDetails) : undefined;
  const compareBefore =
    beforeFile &&
    beforeRange &&
    patchCommit &&
    !beforeFile.oldPath &&
    beforeFile.status !== 'R' &&
    beforeFile.status !== 'C' &&
    canRestoreSelectedFiles(store, selectedFiles)
      ? {
          id: 'compareBeforeWithLocal',
          root: beforeFile.root,
          changes: [beforeFile],
          left: beforeRange.left,
          right: beforeRange.right,
          hashes: [patchCommit.hash],
        }
      : undefined;
  const restore = (id: 'revertSelected' | 'applySelected') => () => {
    if (restoreDetails === store.details) restoreSelectedFiles(store, id, selectedFiles);
  };
  const none = changes.length === 0;
  const c = (id: string) => () => changeAction(store, id, changes);
  const single = store.selection.size === 1;
  const merge = single && (store.selectedRows()[0]?.p.length ?? 0) > 1;
  // In-memory editing (GitSingleCommitEditingAction): one commit of the current branch, no merges, no operation in progress.
  const rows = store.selectedRows();
  const listed =
    snapshot &&
    patch &&
    rows.length === 1 &&
    rows[0].h === patchCommit?.hash &&
    store.init.mode === 'log' &&
    changes.length === selectedFiles.length &&
    selectedFiles.every((f) => snapshot.changes.includes(f) && !f.oldPath && ['A', 'M', 'D'].includes(f.status))
      ? replayTarget(store, rows)
      : undefined;
  const reviewed = listed?.expectedBranch && listed.root === patch?.root ? listed : undefined;
  const info = single ? await store.contextInfo(rows.map((r) => r.h)) : undefined;
  const editable =
    !!reviewed && !!info && info.inHead && !info.hasMerges && !info.mixedRoots && info.operation === 'none';
  const all = selectedFiles.length >= (snapshot?.changes.length ?? 0);
  const edit = (id: 'dropSelected' | 'extractSelected') => () => {
    if (
      !editable ||
      !reviewed ||
      !snapshot ||
      store.details !== snapshot ||
      !store.detailsMatchSelection ||
      !canRestoreSelectedFiles(store, selectedFiles) ||
      (id === 'extractSelected' && all)
    )
      return;
    store.sendAction('change', { ...reviewed, id, changes: selectedFiles, left: snapshot.left, right: snapshot.right });
  };
  const first = changes[0];
  const hash = store.selectedRows()[0]?.h;
  showMenu(
    [
      {
        label: t('Show Diff'),
        icon: 'vcs/diff',
        shortcut: 'Ctrl+D',
        disabled: file ? !fileDiff : none || !!snapshot?.toParents,
        action: fileDiff
          ? () => store.openDiff(fileDiff.file, fileDiff.left, fileDiff.right, fileDiff.files)
          : file || snapshot?.toParents
            ? undefined
            : c('diff'),
      },
      {
        label: t('Compare with Local'),
        disabled: !fileDiff || !!snapshot?.toParents,
        action: openFileDiff('compareWithLocal'),
      },
      {
        label: t('Compare Before with Local'),
        disabled: !compareBefore,
        action: () => {
          if (compareBefore) store.sendAction('change', compareBefore);
        },
      },
      {
        label: t('Edit Source'),
        icon: 'general/edit',
        shortcut: 'F4',
        disabled: !editSource,
        action: editSource,
      },
      { label: t('Open Repository Version'), disabled: !previewable, action: openFileDiff('openRepositoryVersion') },
      { separator: true },
      {
        label: t('Restore Selected Files from Parent'),
        icon: 'vcs/revert',
        disabled: !canRestoreHistoricalFiles(store, selectedFiles),
        action: restore('revertSelected'),
      },
      {
        label: t('Restore Selected Files from Commit'),
        disabled: !canRestoreHistoricalFiles(store, selectedFiles),
        action: restore('applySelected'),
      },
      { label: t('Drop Selected Changes'), disabled: !editable, action: edit('dropSelected') },
      {
        label: t('Extract Selected Changes to Separate Commit…'),
        disabled: !editable || all,
        action: edit('extractSelected'),
      },
      {
        label: t('Create Patch…'),
        icon: 'vcs/patch',
        disabled: !patch,
        action: () => {
          if (patch) store.sendAction('change', patch);
        },
      },
      { label: t('Get (Preview Only)'), icon: 'general/download', disabled: !previewable, action: openFileDiff('get') },
      { label: t('History Up to Here'), icon: 'general/history', disabled: !history, action: history },
      { separator: true },
      { label: t('Copy Path'), icon: 'general/copy', disabled: none, action: c('copyPath') },
      { label: t('Copy Absolute Path'), disabled: none, action: c('copyAbsolutePath') },
      { separator: true },
      {
        label: t('Show Changes to Parents'),
        checked: store.showChangesToParents,
        disabled: !merge,
        action: () => {
          if (
            !snapshot ||
            store.details !== snapshot ||
            !store.detailsMatchSelection ||
            store.selection.size !== 1 ||
            snapshot.right !== store.selectedRows()[0]?.h
          )
            return;
          store.showChangesToParents = !store.showChangesToParents;
          void store.loadDetails();
        },
      },
      // File-level external tools of the selected commit's file list (hash + path).
      ...(first
        ? [
            { separator: true } as MenuEntry,
            ...externalToolEntries(
              {
                root: first.root ?? repoRootOf(store, store.selectedRows()[0]),
                path: changes.length === 1 ? first.path : undefined,
                hash,
              },
              { remote: !!hash },
            ),
          ]
        : []),
    ],
    anchor,
  );
}

/** Vcs.Log.PresentationSettings ("View Options", eye icon). */
export function viewOptionsMenu(store: LogStore): MenuEntry[] {
  const s = store.settings;
  const toggle = (key: keyof typeof s) => () => store.updateSettings({ [key]: !s[key] } as any);
  const col = (key: 'author' | 'date' | 'hash' | 'signature') => () =>
    store.updateSettings({ columns: { ...s.columns, [key]: !s.columns[key] } });
  return [
    { separator: true, label: t('Show') },
    ...(store.init.multi
      ? [{ label: t('Root Names'), checked: s.showRootNames, action: toggle('showRootNames') }]
      : []),
    { label: t('Compact References View'), checked: s.compactRefs, action: toggle('compactRefs') },
    { label: t('Tag Names'), checked: s.showTagNames, action: toggle('showTagNames') },
    { label: t('Long Edges'), checked: s.showLongEdges, action: toggle('showLongEdges') },
    { label: t('Commit Timestamp'), checked: s.preferCommitDate, action: toggle('preferCommitDate') },
    { label: t('References on the Left'), checked: s.refsOnLeft, action: toggle('refsOnLeft') },
    {
      label: t('Columns'),
      children: [
        { label: t('Author'), checked: s.columns.author, action: col('author') },
        { label: t('Date'), checked: s.columns.date, action: col('date') },
        { label: t('Hash'), checked: s.columns.hash, action: col('hash') },
        { label: t('GPG Signature'), checked: s.columns.signature, action: col('signature') },
      ],
    },
    { separator: true, label: t('Highlight') },
    { label: t('My Commits'), checked: s.highlightMyCommits, action: toggle('highlightMyCommits') },
    { label: t('Merge Commits'), checked: s.highlightMergeCommits, action: toggle('highlightMergeCommits') },
    { label: t('Current Branch'), checked: s.highlightCurrentBranch, action: toggle('highlightCurrentBranch') },
    ...(store.init.mode === 'log'
      ? [
          {
            label: t('Not Cherry-Picked Commits'),
            checked: !!store.cherryPick,
            disabled: store.head.detached,
            action: () => toggleCherryPicked(store),
          },
        ]
      : []),
    ...(store.init.mode === 'history' ? [{ separator: true } as MenuEntry, layoutMenu(store)] : []),
  ];
}

/** Configure Layout ▸ (file history View Options and the changes browser). */
export function layoutMenu(store: LogStore): MenuEntry {
  const s = store.settings;
  return {
    label: t('Configure Layout'),
    icon: 'general/layout',
    children: [
      { separator: true, label: t('Layout') },
      {
        label: t('Show Details'),
        checked: s.showDetails,
        action: () => store.updateSettings({ showDetails: !s.showDetails }),
      },
      {
        label: t('Show Diff Preview'),
        checked: s.showDiffPreview,
        action: () => store.updateSettings({ showDiffPreview: !s.showDiffPreview }),
      },
      {
        label: t('Diff Preview Location'),
        children: [
          {
            label: t('Bottom'),
            checked: s.diffPreviewLocation === 'bottom',
            action: () => store.updateSettings({ diffPreviewLocation: 'bottom', showDiffPreview: true }),
          },
          {
            label: t('Right'),
            checked: s.diffPreviewLocation === 'right',
            action: () => store.updateSettings({ diffPreviewLocation: 'right', showDiffPreview: true }),
          },
        ],
      },
    ],
  };
}

/**
 * HighlightCherryPickedCommitsAction: dims the commits of the filtered branch that are already
 * cherry-picked to the current branch. Without a single branch filter, asks for the source branch.
 */
function toggleCherryPicked(store: LogStore) {
  if (store.cherryPick) {
    store.cherryPick = undefined;
    store.emit();
    return;
  }
  const seen = new Set<string>();
  const refs = store.refs.filter(
    (r) =>
      (r.type === 'local' || r.type === 'remote') &&
      !(r.type === 'local' && r.name === store.currentBranch) &&
      !seen.has(r.fullName) &&
      seen.add(r.fullName),
  );
  const pick = (fullName: string) => async () => {
    try {
      if (!(store.filters.branches.length === 1 && store.filters.branches[0] === fullName)) {
        await store.setFilters({ ...store.filters, branches: [fullName] });
      }
      // A newer filter or a checkout can win while the source picker is open.
      if (!store.head.detached && store.filters.branches.length === 1 && store.filters.branches[0] === fullName) {
        await store.loadCherryPicked(fullName);
      }
    } catch (error) {
      store.cb.onError?.(error);
    }
  };
  const f = store.filters.branches;
  if (f.length === 1) {
    const matching = refs.filter((r) => r.fullName === f[0] || (!f[0].startsWith('refs/') && r.name === f[0]));
    if (matching.length === 1) {
      void pick(matching[0].fullName)();
      return;
    }
  }
  showMenu(
    [
      { separator: true, label: t('Local') },
      ...refs.filter((r) => r.type === 'local').map((r) => ({ label: r.name, action: pick(r.fullName) })),
      { separator: true, label: t('Remote') },
      ...refs.filter((r) => r.type === 'remote').map((r) => ({ label: r.name, action: pick(r.fullName) })),
    ],
    { x: window.innerWidth / 2 - 100, y: 60 },
    { title: t('Select Source Branch') },
  );
}

/** Vcs.Log.GraphOptionsGroup (IntelliSort icon in the filter bar). */
export function graphOptionsMenu(store: LogStore): MenuEntry[] {
  const o = store.options;
  return [
    { separator: true, label: t('Sort') },
    {
      label: t('By Commit Date'),
      checked: o.sort === 'date',
      action: () => void store.setOptions({ ...o, sort: 'date' }),
    },
    {
      label: t('Topologically'),
      checked: o.sort === 'topo',
      action: () => void store.setOptions({ ...o, sort: 'topo' }),
    },
    { separator: true, label: t('Options') },
    {
      label: t('First Parent'),
      checked: o.firstParent,
      action: () => void store.setOptions({ ...o, firstParent: !o.firstParent }),
    },
    {
      label: t('No Merges'),
      checked: !!o.noMerges,
      action: () => void store.setOptions({ ...o, noMerges: !o.noMerges }),
    },
    { separator: true, label: t('Branch Actions') },
    {
      label: t('Collapse Linear Branches'),
      icon: 'general/collapseAll',
      disabled: !!o.collapseLinear || structureBroken(store),
      action: () => void store.setOptions({ ...o, collapseLinear: true }),
    },
    {
      label: t('Expand Linear Branches'),
      icon: 'general/expandAll',
      disabled: !o.collapseLinear,
      action: () => void store.setOptions({ ...o, collapseLinear: false }),
    },
  ];
}

function structureBroken(store: LogStore) {
  const f = store.filters;
  return !!(f.text || f.users.length || f.since || f.until);
}
