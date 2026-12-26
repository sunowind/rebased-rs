// Right panel of the log tab: the commit details (CommitDetailsPanel: subject / body, author /
// committer, GPG signature, "In N branches … Show all") and the Changed Files tree
// (ChangesBrowser: Group by Directory / Repository, Show Changes to Parents, double click opens
// the diff, single click drives the embedded <DiffViewer /> preview). One instance per tab.

import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import type { Change, CommitDetails } from '../types/bindings';
import {
  ActionButton,
  buildDirectoryTree,
  Split,
  Spacer,
  Toolbar,
  Tree,
  type TreeNode,
  walkTree,
} from '../lib/components';
import { DiffViewer } from '../diff/DiffViewer';
import { fileIconName } from '../lib/icons';
import { t } from '../lib/l10n';
import { anchorAt, type MenuEntry } from '../lib/menu';
import { canRestoreHistoricalFiles, changeAction, changesMenu, layoutMenu, restoreSelectedFiles } from './menus';
import { changedFileRange, changedFilesDiffTarget } from './changeRange';
import { refLabels, RefLabels } from './refs';
import { useLogStoreSlice } from './store';
import { formatDate } from './table';
import './logInspector.css';

const onDate = (ts: number) => formatDate(ts);

/** Opens a file of the log tab in the shell's built-in viewer (`file` tab). */
type OpenFile = (root: string, path: string, line?: number) => void;

type CNode = TreeNode<{ change?: Change }>;

function statusTip(c: Change) {
  const names: Record<string, string> = {
    M: t('Modified'),
    A: t('Added'),
    D: t('Deleted'),
    R: t('Moved'),
    C: t('Copied'),
    T: t('Type changed'),
  };
  return names[c.status] ?? c.status;
}

function fileNode(c: Change, flat: boolean, parent?: string): CNode {
  const name = c.path.slice(c.path.lastIndexOf('/') + 1);
  const dir = c.path.includes('/') ? c.path.slice(0, c.path.lastIndexOf('/')) : '';
  let hint: string | undefined = flat && dir ? dir : undefined;
  if (c.oldPath)
    hint = `${hint ? hint + '  ' : ''}${c.status === 'C' ? t('copied from {0}', c.oldPath) : t('moved from {0}', c.oldPath)}`;
  return {
    key: `f:${JSON.stringify([c.root, parent, c.oldPath ?? null, c.path])}`,
    label: name,
    text: name,
    icon: fileIconName(c.path),
    labelClass: `st-${c.status}`,
    hint,
    data: { change: c },
    tip: `${c.path}\n${statusTip(c)}`,
  };
}

function visibleChanges(changes: Change[], paths: string[], onlyAffected: boolean) {
  return onlyAffected && paths.length
    ? changes.filter((c) => paths.some((p) => c.path === p || c.path.startsWith(p + '/') || c.oldPath === p))
    : changes;
}

function ChangesTree({ onOpenFile }: { onOpenFile?: OpenFile }) {
  const s = useLogStoreSlice(['details', 'settings', 'filters', 'selection', 'rows']);
  const d = s.detailsMatchSelection ? s.details : null;
  const grouped = s.settings.changesGroupByDirectory;
  const selection = s.changedFilesSelection?.details === d ? s.changedFilesSelection.keys : new Set<string>();
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());

  const changes = useMemo(
    () => visibleChanges(d?.changes ?? [], s.filters.paths, s.settings.showOnlyAffectedChanges),
    [d, s.settings.showOnlyAffectedChanges, s.filters.paths],
  );

  const nodes = useMemo((): CNode[] => {
    if (!d) return [];
    if (d.toParents) {
      return d.toParents.map((tp) => ({
        key: `parent:${tp.parent}`,
        label: t('Changes to {0}', tp.parent.slice(0, 8)),
        icon: 'vcs/changelist',
        hint: tp.changes.length === 1 ? t('{0} file', 1) : t('{0} files', tp.changes.length),
        children: buildDirectoryTree(tp.changes, (c) => fileNode(c, !grouped, tp.parent), `${tp.parent}:`, {
          flat: !grouped,
        }) as CNode[],
      }));
    }
    const n = changes.length;
    const roots = [...new Set(changes.map((c) => c.root))];
    const byRepo = s.init.multi && s.settings.changesGroupByRepository && roots.length > 0;
    const children: CNode[] = byRepo
      ? roots.map((root) => {
          const repo = s.repos.find((r) => r.root === root);
          const list = changes.filter((c) => c.root === root);
          return {
            key: `repo:${root}`,
            label: repo?.name ?? root,
            text: repo?.name ?? root,
            icon: 'nodes/folder',
            hint: list.length === 1 ? t('{0} file', 1) : t('{0} files', list.length),
            tip: root,
            children: buildDirectoryTree(list, (c) => fileNode(c, !grouped), `${root}:`, { flat: !grouped }) as CNode[],
          };
        })
      : (buildDirectoryTree(changes, (c) => fileNode(c, !grouped), '', { flat: !grouped }) as CNode[]);
    return [
      {
        key: 'root',
        label: n === 1 ? t('{0} file', 1) : t('{0} files', n),
        text: '',
        icon: 'nodes/folder',
        labelClass: 'secondary',
        children,
      },
    ];
  }, [changes, grouped, d, s.settings.changesGroupByRepository, s.repos]);

  const expanded = useMemo(() => {
    const all = new Set<string>();
    walkTree(nodes, (n) => n.children && !collapsed.has(n.key) && all.add(n.key));
    return all;
  }, [nodes, collapsed]);

  useEffect(() => {
    const l = (cmd: 'expand' | 'collapse') => {
      const c = new Set<string>();
      if (cmd === 'collapse') walkTree(nodes, (n) => n.children && n.key !== 'root' && c.add(n.key));
      setCollapsed(c);
    };
    s.treeListeners.add(l);
    return () => void s.treeListeners.delete(l);
  }, [nodes]);

  const selectedFiles = (sel: Set<string>) => {
    const files: Change[] = [];
    walkTree(nodes, (node) => {
      if (sel.has(node.key) && node.data?.change) files.push(node.data.change);
    });
    return files;
  };

  const selectedChanges = (sel = selection): Change[] => {
    const out: Change[] = [];
    walkTree(nodes, (n) => {
      if (sel.has(n.key)) {
        if (n.data?.change) out.push(n.data.change);
        else if (n.children)
          walkTree(n.children, (c) => c.data?.change && !out.includes(c.data.change) && out.push(c.data.change));
      }
    });
    return out;
  };

  if (!d) {
    return (
      <div class="changes-empty" role="status">
        {!s.selection.size
          ? t('No commits selected')
          : s.detailsLoading || !s.detailsMatchSelection
            ? t('Loading commit details…')
            : t('Commit details unavailable')}
      </div>
    );
  }
  if (changes.length === 0 && !d.toParents) {
    const merge = s.selection.size === 1 && (s.selectedRows()[0]?.p.length ?? 0) > 1;
    return (
      <div class="changes-empty">
        {merge ? (
          <>
            {t('No merged conflicts.')}
            <br />
            <button
              type="button"
              class="ui-link"
              onClick={() => ((s.showChangesToParents = true), void s.loadDetails())}
            >
              {t('Show changes to parents')}
            </button>
          </>
        ) : s.settings.showOnlyAffectedChanges && s.filters.paths.length ? (
          <>
            {t('No changes that affect selected paths.')}
            <br />
            <button type="button" class="ui-link" onClick={() => s.updateSettings({ showOnlyAffectedChanges: false })}>
              {t('Show changes for all paths')}
            </button>
          </>
        ) : (
          t('No changes')
        )}
      </div>
    );
  }

  return (
    <Tree<{ change?: Change }>
      nodes={nodes}
      expanded={expanded}
      onExpandedChange={(e) => {
        const c = new Set<string>();
        walkTree(nodes, (n) => n.children && !e.has(n.key) && c.add(n.key));
        setCollapsed(c);
      }}
      selection={selection}
      onSelectionChange={(sel, lead) => {
        s.changedFilesSelection = { details: d, keys: sel, files: selectedFiles(sel) };
        // The diff preview follows the selected file.
        const change = lead?.data?.change;
        const follows = change && s.previewChange !== change;
        if (follows) s.previewChange = change;
        s.emit(['details']);
        if (follows && sel.size === 1 && !d.toParents) changeAction(s, 'followDiff', [change]);
      }}
      onOpen={(n) => {
        const c = n.data?.change;
        if (!c) return;
        // Double click opens the diff in a shell tab (falling back to a standalone window).
        const target = changedFilesDiffTarget(d, [c], changes);
        if (target) s.openDiff(target.change, target.left, target.right, target.files);
      }}
      onKeyDown={(e, sel) => {
        const ch = selectedChanges(new Set(sel.map((n) => n.key)));
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'd') {
          if (!d.toParents || sel.every((node) => node.data?.change)) {
            const target = changedFilesDiffTarget(d, ch, changes);
            if (target) s.openDiff(target.change, target.left, target.right, target.files);
          }
          return true;
        }
        if (e.key === 'F4') {
          // Edit Source (F4) opens the built-in viewer; the host's action stays the fallback.
          const target = ch.find((c) => c.status !== 'D');
          if (onOpenFile && target) onOpenFile(target.root ?? s.root, target.path);
          else changeAction(s, 'editSource', ch);
          return true;
        }
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c') {
          changeAction(s, 'copyPath', ch);
          return true;
        }
      }}
      onContextMenu={(e, sel) => {
        const keys = new Set(sel.map((n) => n.key));
        void changesMenu(s, anchorAt(e), selectedChanges(keys), onOpenFile, selectedFiles(keys));
      }}
      emptyText={t('No changes')}
    />
  );
}

/** Commit details (CommitDetailsPanel): message, hash/author/date, references, containing branches. */
function Details() {
  const s = useLogStoreSlice(['details', 'selection']);
  const d = s.detailsMatchSelection ? s.details : null;
  const shown = d?.details ?? [];
  return (
    <section class="log-inspector-details" aria-label={t('Commit Details')}>
      <h2 class="log-inspector-heading">{t('Commit Details')}</h2>
      <div class="log-details">
        {!shown.length && (
          <div class="log-inspector-details-state" role="status">
            {!s.selection.size
              ? t('No commits selected')
              : s.detailsLoading || !s.detailsMatchSelection
                ? t('Loading commit details…')
                : d
                  ? t('No commit details returned')
                  : t('Commit details unavailable')}
          </div>
        )}
        {shown.length > 0 && s.selection.size > shown.length && (
          <div class="ui-secondary">{t('(showing {0} of {1} selected commits)', shown.length, s.selection.size)}</div>
        )}
        {shown.map((c, i) => (
          <div key={c.hash}>
            {i > 0 && <div class="commit-sep" />}
            <CommitInfo c={c} single={shown.length === 1} />
          </div>
        ))}
      </div>
    </section>
  );
}

function linkify(store: { openUrl: (url: string) => void }, text: string) {
  const parts = text.split(/(https?:\/\/[^\s)]+)/g);
  return parts.map((p, i) =>
    i % 2 ? (
      <a key={i} onClick={() => store.openUrl(p)}>
        {p}
      </a>
    ) : (
      p
    ),
  );
}

function CommitInfo({ c, single }: { c: CommitDetails; single: boolean }) {
  const s = useLogStoreSlice(['settings', 'refs']);
  const [branches, setBranches] = useState<string[] | undefined>();
  const [showAll, setShowAll] = useState(false);
  useEffect(() => {
    setBranches(undefined);
    setShowAll(false);
    if (!single) return;
    let live = true;
    void s.containingBranches(c.hash).then((b) => live && setBranches(b));
    return () => {
      live = false;
    };
  }, [c.hash, single]);
  const [subject, ...rest] = c.body.split('\n');
  const body = rest.join('\n').replace(/^\n+/, '');
  const labels = refLabels(c.refs, {
    compact: s.settings.compactRefs,
    showTagNames: true,
    currentBranch: s.currentBranch,
  });
  const committedDiffers = c.committerName !== c.authorName || Math.abs(c.commitDate - c.authorDate) > 1;
  const sig = c.signature && c.signature !== 'N' ? c.signature : undefined;
  return (
    <>
      <div class="subject-line">{linkify(s, subject || c.subject)}</div>
      {body && <div class="body">{linkify(s, body)}</div>}
      <div class="meta">
        <span class="ui-link hash" data-tip={t('Copy Revision Number')} onClick={() => s.copyText(c.hash)}>
          {c.hash.slice(0, 8)}
        </span>{' '}
        {c.authorName} <a href={`mailto:${c.authorEmail}`}>&lt;{c.authorEmail}&gt;</a>{' '}
        {t('on {0}', onDate(c.authorDate))}
        {committedDiffers && (
          <div class="committer">
            {c.committerName !== c.authorName
              ? t('committed by {0} on {1}', c.committerName, onDate(c.commitDate))
              : t('committed on {0}', onDate(c.commitDate))}
          </div>
        )}
      </div>
      {sig && (
        <div class="section">
          <span class="sig" style={sig === 'G' ? undefined : { color: 'var(--fg-warning)' }}>
            {sig === 'G'
              ? '✔ ' + (c.signer ? t('Signed by {0}', c.signer) : t('Signed'))
              : sig === 'B'
                ? '✘ ' + (c.signer ? t('Bad signature by {0}', c.signer) : t('Bad signature'))
                : '? ' +
                  (c.signer ? t('Signature cannot be verified by {0}', c.signer) : t('Signature cannot be verified'))}
          </span>
        </div>
      )}
      {labels.length > 0 && (
        <div class="section">
          <RefLabels labels={labels} left />
        </div>
      )}
      {single && (
        <div class="section branch-list">
          {branches === undefined ? (
            <span class="ui-secondary">{t('In branches: loading…')}</span>
          ) : branches.length === 0 ? (
            <span>{t('Not in any branch')}</span>
          ) : (
            <>
              {branches.length === 1 ? t('In {0} branch:', 1) : t('In {0} branches:', branches.length)}{' '}
              {showAll || branches.length <= 3
                ? branches.join(', ')
                : `${branches.slice(0, 3).join(', ').slice(0, 30)}…`}{' '}
              {branches.length > 3 && (
                <button type="button" class="ui-link" onClick={() => setShowAll(!showAll)}>
                  {showAll ? t('Hide') : t('Show all')}
                </button>
              )}
            </>
          )}
        </div>
      )}
    </>
  );
}

/**
 * Embedded diff preview: the file selected in the changes tree, rendered by the shared
 * <DiffViewer /> (web/src/diff). The diff itself comes from `log:<tabId>` / `fileDiff`.
 */
export function DiffPreview({ onOpenFile }: { onOpenFile?: OpenFile } = {}) {
  const s = useLogStoreSlice(['details', 'selection']);
  const d = s.detailsMatchSelection ? s.details : null;
  const change =
    d &&
    (s.previewChange ?? (d.toParents ? d.toParents.find((group) => group.changes.length)?.changes[0] : d.changes[0]));
  const revs = change && d ? changedFileRange(d, change) : undefined;
  const root = change?.root;
  const path = change?.path;
  const oldPath = change?.oldPath;
  const left = revs?.left;
  const right = revs?.right;
  const fetchDiff = useCallback(
    (context: number) => s.fileDiff(change!, left!, right!, context),
    [root, path, oldPath, left, right],
  );
  if (!change || !revs) return <div class="changes-empty">{t('No file selected')}</div>;
  const files = d?.toParents ? revs.files : (d?.changes ?? []);
  const fileIndex = files.findIndex(
    (c) => c === change || (c.path === change.path && (c.root ?? s.root) === (change.root ?? s.root)),
  );
  const selectFile = (index: number) => {
    const next = files[index];
    if (!next) return;
    s.previewChange = next;
    s.emit(['details']);
  };
  return (
    <DiffViewer
      path={change.path}
      oldPath={change.oldPath ?? undefined}
      fetchDiff={fetchDiff}
      repoRoot={change.root ?? s.root}
      onOpenWindow={() => s.openDiffWindow(change, revs.left, revs.right)}
      onOpenFile={onOpenFile}
      // Commit snapshot: the rich media preview reads the blob of the side that still exists, and
      // there is no embedded editor for a historical revision.
      rev={change.status === 'D' ? revs.left : revs.right}
      editable={false}
      canPrevFile={fileIndex > 0}
      canNextFile={fileIndex >= 0 && fileIndex < files.length - 1}
      onPrevFile={() => selectFile(fileIndex - 1)}
      onNextFile={() => selectFile(fileIndex + 1)}
    />
  );
}

/** Right panel of the log tab: the changed files tree above, optional details below. */
export function RightPanel({ onOpenFile, compact = false }: { onOpenFile?: OpenFile; compact?: boolean } = {}) {
  const s = useLogStoreSlice(['details', 'settings', 'filters', 'selection']);
  const stored = s.changedFilesSelection;
  const selectedForRestore = s.detailsMatchSelection && stored?.details === s.details ? (stored?.files ?? []) : [];
  const history = stored?.keys.size === 1 ? s.fileHistoryAction(selectedForRestore) : undefined;
  const groupMenu = (): MenuEntry[] => [
    {
      label: t('Group By'),
      icon: 'general/show',
      children: [
        { separator: true, label: t('Group By') },
        {
          label: t('Directory'),
          checked: s.settings.changesGroupByDirectory,
          action: () => s.updateSettings({ changesGroupByDirectory: !s.settings.changesGroupByDirectory }),
        },
        {
          label: t('Repository'),
          checked: s.init.multi && s.settings.changesGroupByRepository,
          disabled: !s.init.multi,
          action: () => s.updateSettings({ changesGroupByRepository: !s.settings.changesGroupByRepository }),
        },
      ],
    },
    layoutMenu(s),
  ];
  const currentDetails = s.detailsMatchSelection ? s.details : null;
  const allChanges = visibleChanges(currentDetails?.changes ?? [], s.filters.paths, s.settings.showOnlyAffectedChanges);
  const hasSelection = stored?.details === currentDetails && !!stored.keys.size;
  const targets = hasSelection ? selectedForRestore : currentDetails?.toParents ? [] : allChanges.slice(0, 1);
  const target = currentDetails && changedFilesDiffTarget(currentDetails, targets, allChanges);
  const showDiff = () => {
    if (target) s.openDiff(target.change, target.left, target.right, target.files);
  };
  const tree = (
    <section class="log-right" style={{ height: '100%' }} aria-label={t('Changed Files')}>
      <h2 class="log-inspector-heading">{t('Changed Files')}</h2>
      <Toolbar>
        <ActionButton icon="vcs/diff" tip={t('Show Diff')} shortcut="Ctrl+D" disabled={!target} onClick={showDiff} />
        <ActionButton
          icon="vcs/revert"
          tip={t('Restore Selected Files from Parent')}
          disabled={!canRestoreHistoricalFiles(s, selectedForRestore)}
          onClick={() => restoreSelectedFiles(s, 'revertSelected', selectedForRestore)}
        />
        <ActionButton icon="general/history" tip={t('History Up to Here')} disabled={!history} onClick={history} />
        {s.filters.paths.length > 0 && (
          <ActionButton
            icon="nodes/folder"
            tip={t('Show Only Affected Changes')}
            toggled={s.settings.showOnlyAffectedChanges}
            onClick={() => s.updateSettings({ showOnlyAffectedChanges: !s.settings.showOnlyAffectedChanges })}
          />
        )}
        <ActionButton icon="general/show" tip={t('View Options')} menu={groupMenu} />
        <Spacer />
        <ActionButton icon="general/expandAll" tip={t('Expand All')} onClick={() => s.treeCommand('expand')} />
        <ActionButton icon="general/collapseAll" tip={t('Collapse All')} onClick={() => s.treeCommand('collapse')} />
      </Toolbar>
      <ChangesTree onOpenFile={onOpenFile} />
    </section>
  );
  if (!s.settings.showDetails) return tree;
  return (
    <Split
      vertical={!compact}
      persistKey={compact ? 'logCompactDetailsWidth' : 'detailsHeight'}
      initial={compact ? 220 : s.persisted('detailsHeight', 240)}
      second
      min={compact ? 100 : 60}
    >
      {tree}
      <Details />
    </Split>
  );
}
