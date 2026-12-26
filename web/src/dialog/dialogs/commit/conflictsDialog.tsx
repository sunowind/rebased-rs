import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { ActionButton, Button } from '../../../lib/components';
import { FileIcon, Icon } from '../../../lib/icons';
import { t } from '../../../lib/l10n';
import { anchorAt, showMenu } from '../../../lib/menu';
import { DialogFrame } from '../../frame';
import { commands, events, listenEvent } from '../../../lib/rpc';
import { registerDialog } from '../../registry';

interface ConflictRow {
  key: string;
  root: string;
  repoName: string;
  path: string;
  kind: string;
  yours: string;
  theirs: string;
  badge?: { resolved: number; total: number };
  resolved: boolean;
  mergeable: boolean;
  reviewed: boolean;
}

interface Payload {
  rows: ConflictRow[];
  text: string;
  yours: string;
  theirs: string;
  showResolvedGroup: boolean;
  status: string;
  allResolvedAndReviewed: boolean;
  canFinish: boolean;
  canResolveAutomatically: boolean;
  busy: boolean;
}

type Line =
  | { type: 'group'; resolved: boolean; files: number; key: string }
  | { type: 'dir'; label: string; key: string; depth: number }
  | { type: 'file'; row: ConflictRow; depth: number };

const plural = (n: number, one: string, many: string) => (n === 1 ? one : many);
// Binary conflicts can be marked mergeable by the Git layer, but have no three-way text editor.
const canOpenManually = (row: ConflictRow) => row.kind === 'text' && row.mergeable;

/** multiple.file.iterative.merge.tooltip */
function badgeTip(b: { resolved: number; total: number }) {
  if (b.resolved === 0) return plural(b.total, t('1 change'), t('{0} changes', b.total));
  return plural(b.resolved, t('1 change has been merged'), t('{0} changes have been merged', b.resolved));
}

/** The column names, `Yours` and `Theirs` as a fallback (MergeUIUtil.getYoursAndTheirsLabes). */
function sideLabel(column: string, fallback: string) {
  return column || fallback;
}

/**
 * The Conflicts dialog in the iterative flow (MultipleFileMergeDialog + IterativeMergeFlowDelegate): the description,
 * "Resolve All Simple Conflicts" with its status and the view options, the Unresolved / Resolved groups with the
 * "resolved/total" badges and the inline Accept buttons, and Close / Accept and Finish / Resolve Manually.
 *
 * Talks to the host through the typed `dialogConflicts*` commands and the `events.dialogRowsEvent` /
 * `events.appDialogCloseEvent` / `events.appDialogOpenEvent` channels (filtered by `dialogId`).
 */
registerDialog<Payload>('commit.conflicts', ({ props, cancel, dialogId }) => {
  const [data, setData] = useState<Payload>(props);
  /** The first file row of the tree: unresolved files come first. */
  const firstFile = (p: Payload) =>
    [...p.rows].sort((a, b) => Number(a.resolved) - Number(b.resolved) || order(a, b))[0]?.key;
  const [selected, setSelected] = useState<Set<string>>(new Set(firstFile(props) ? [firstFile(props)!] : []));
  const rangeAnchor = useRef<string | undefined>(selected.values().next().value);
  const [groupByDir, setGroupByDir] = useState(false);
  const [hovered, setHovered] = useState<string | undefined>();
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const [opening, setOpening] = useState(false);
  const [openError, setOpenError] = useState<string>();
  const actionPending = useRef(false);
  useEffect(
    () =>
      listenEvent(events.dialogRowsEvent, (p) => {
        if (p.dialogId !== dialogId) return;
        const snapshot = p.rows as unknown as Payload;
        setData(snapshot);
        setSelected((sel) => {
          const keep = new Set([...sel].filter((k) => snapshot.rows.some((r) => r.key === k)));
          if (!keep.size && firstFile(snapshot)) keep.add(firstFile(snapshot)!);
          return keep;
        });
      }),
    [dialogId],
  );
  useEffect(
    () =>
      listenEvent(events.appDialogCloseEvent, (p) => {
        if (p.dialogId === dialogId) cancel();
      }),
    [dialogId, cancel],
  );
  useEffect(
    () =>
      listenEvent(events.appDialogOpenEvent, (p) => {
        if (p.dialogId === dialogId) window.focus();
      }),
    [dialogId],
  );

  const lines = useMemo(() => {
    const out: Line[] = [];
    const add = (rows: ConflictRow[], group: string) => {
      const sorted = [...rows].sort(order);
      if (!groupByDir) {
        sorted.forEach((row) => out.push({ type: 'file', row, depth: 1 }));
        return;
      }
      let lastDir: string | undefined;
      for (const row of sorted) {
        const dir = row.path.includes('/') ? row.path.slice(0, row.path.lastIndexOf('/')) : '';
        if (dir !== lastDir) {
          if (dir) out.push({ type: 'dir', label: dir, key: `${group}:${dir}`, depth: 1 });
          lastDir = dir;
        }
        out.push({ type: 'file', row, depth: dir ? 2 : 1 });
      }
    };
    const unresolved = data.rows.filter((r) => !r.resolved);
    const resolved = data.rows.filter((r) => r.resolved);
    if (unresolved.length) {
      out.push({ type: 'group', resolved: false, files: unresolved.length, key: 'g:unresolved' });
      if (!collapsed.has('g:unresolved')) add(unresolved, 'u');
    }
    if (resolved.length || data.showResolvedGroup) {
      out.push({ type: 'group', resolved: true, files: resolved.length, key: 'g:resolved' });
      if (!collapsed.has('g:resolved')) add(resolved, 'r');
    }
    return out;
  }, [data, groupByDir, collapsed]);

  // Hidden selections survive re-expansion but cannot authorize an action.
  const sel = data.rows.filter(
    (r) => selected.has(r.key) && !collapsed.has(r.resolved ? 'g:resolved' : 'g:unresolved'),
  );
  const completeSelection = sel.length > 0 && sel.length === selected.size;
  const disabled = data.busy || opening;
  const resolvedSelected = sel.some((r) => r.resolved);
  const allSelectedResolved = sel.length > 0 && sel.every((r) => r.resolved);
  const canResolveManually = completeSelection && sel.every(canOpenManually);
  const onlyRevertable = completeSelection && sel.every((r) => (r.badge?.resolved ?? 0) > 0);
  const yoursLabel = sideLabel(data.yours, t('Yours'));
  const theirsLabel = sideLabel(data.theirs, t('Theirs'));

  const runProtected = async (action: () => Promise<unknown>) => {
    if (disabled || actionPending.current) return;
    actionPending.current = true;
    setOpenError(undefined);
    setOpening(true);
    try {
      await action();
    } catch (error) {
      setOpenError(typeof error === 'object' && error && 'message' in error ? String(error.message) : String(error));
    } finally {
      actionPending.current = false;
      setOpening(false);
    }
  };
  const resolveManually = (rows: ConflictRow[]) => {
    if (!rows.length || !rows.every(canOpenManually)) return;
    return runProtected(() => commands.dialogConflictsOpen(dialogId, { keys: rows.map((row) => row.key) }));
  };
  const accept = (keys: string[], yours: boolean) =>
    void runProtected(() => commands.dialogConflictsAccept(dialogId, { keys, yours }));
  const close = () => {
    if (!disabled && !actionPending.current) void commands.dialogClose(dialogId, null);
  };
  const finish = () => {
    if (data.canFinish) void runProtected(() => commands.dialogConflictsAcceptAndFinish(dialogId));
  };

  const click = (e: MouseEvent, key: string) => {
    if (e.button === 2 && selected.has(key)) return;
    if (e.ctrlKey || e.metaKey) {
      const next = new Set(selected);
      next.has(key) ? next.delete(key) : next.add(key);
      rangeAnchor.current = next.has(key) ? key : next.values().next().value;
      setSelected(next);
    } else if (e.shiftKey && selected.size) {
      const files = lines.filter((l): l is Extract<Line, { type: 'file' }> => l.type === 'file').map((l) => l.row.key);
      // Keep the origin while extending back and forth. A collapsed origin starts a new range.
      const anchor = rangeAnchor.current;
      const origin = anchor && selected.has(anchor) ? anchor : selected.values().next().value;
      const a = files.findIndex((k) => k === origin);
      const b = files.indexOf(key);
      rangeAnchor.current = a < 0 ? key : origin;
      setSelected(new Set(a < 0 ? [key] : files.slice(Math.min(a, b), Math.max(a, b) + 1)));
    } else {
      rangeAnchor.current = key;
      setSelected(new Set([key]));
    }
  };

  const contextMenu = (e: MouseEvent) => {
    e.preventDefault();
    showMenu(
      [
        {
          label: t('Accept ‘{0}’', yoursLabel),
          disabled: disabled || resolvedSelected || !completeSelection,
          action: () => accept([...selected], true),
        },
        {
          label: t('Accept ‘{0}’', theirsLabel),
          disabled: disabled || resolvedSelected || !completeSelection,
          action: () => accept([...selected], false),
        },
        { separator: true },
        {
          label: t('Revert Conflict Resolution'),
          icon: 'vcs/revert',
          disabled: disabled || !onlyRevertable,
          action: () => void runProtected(() => commands.dialogConflictsRevert(dialogId, { keys: [...selected] })),
        },
      ],
      anchorAt(e),
    );
  };

  /** InlineButtonRenderer: the column label with an "Accept" button on the hovered row (or the only selected one). */
  const sideCell = (row: ConflictRow, yours: boolean) => {
    const show =
      !row.resolved && (hovered !== undefined ? hovered === row.key : sel.length === 1 && sel[0].key === row.key);
    return (
      <td class="conflicts-side">
        <span class="conflicts-side-label">{yours ? row.yours : row.theirs}</span>
        {show && (
          <button
            class="ui-btn conflicts-accept"
            disabled={disabled}
            onClick={(e) => {
              e.stopPropagation();
              accept([row.key], yours);
            }}
          >
            {t('Accept')}
          </button>
        )}
      </td>
    );
  };

  return (
    <DialogFrame
      title={t('Conflicts')}
      width={850}
      height={data.rows.length <= 6 ? 470 : 570}
      resizable
      onCancel={close}
      onOk={data.allResolvedAndReviewed ? finish : () => void resolveManually(sel)}
      okDisabled={disabled || (data.allResolvedAndReviewed ? !data.canFinish : !canResolveManually)}
      error={openError}
      buttons={
        <>
          <Button onClick={close} disabled={disabled}>
            {t('Close')}
          </Button>
          <Button primary={data.allResolvedAndReviewed} disabled={disabled || !data.canFinish} onClick={finish}>
            {t('Accept and Finish')}
          </Button>
          {!data.allResolvedAndReviewed && (
            <Button primary disabled={disabled || !canResolveManually} onClick={() => void resolveManually(sel)}>
              {allSelectedResolved ? t('Review Changes') : t('Resolve Manually')}
            </Button>
          )}
        </>
      }
    >
      <div class="conflicts-description" style={{ userSelect: 'text' }}>
        {data.allResolvedAndReviewed && !openError ? (
          <>
            <Icon name="status/success" /> {t('All conflicts have been resolved')}
          </>
        ) : (
          data.text
        )}
      </div>
      {sel.some((row) => !canOpenManually(row)) && (
        <div class="conflicts-description ui-secondary">
          {t('Accept a side to resolve binary or deleted/modified files.')}
        </div>
      )}
      <div class="conflicts-actions">
        <Button
          disabled={disabled || !data.canResolveAutomatically}
          tip={
            data.busy
              ? undefined
              : data.canResolveAutomatically
                ? t(
                    'Apply all non-conflicting changes and resolve simple conflicts (ones that can be resolved through static analysis) across all files',
                  )
                : t('There are no simple conflicts to resolve')
          }
          onClick={() => void runProtected(() => commands.dialogConflictsResolveAutomatically(dialogId))}
        >
          <span class="conflicts-magic">
            {data.busy ? <span class="ui-spinner" /> : <Icon name="diff/magicResolve@14x14" />}
            {data.busy ? t('Resolving Conflicts…') : t('Resolve All Simple Conflicts')}
          </span>
        </Button>
        <span class="conflicts-status">{openError ? null : data.status}</span>
        <ActionButton
          icon="general/show"
          tip={t('View Options')}
          menu={() => [
            {
              label: t('Group by directory'),
              icon: 'actions/toggleVisibility',
              checked: groupByDir,
              action: () => setGroupByDir(!groupByDir),
            },
          ]}
        />
      </div>
      <div
        class={`panel-box conflicts-box ${disabled ? 'disabled' : ''}`}
        tabIndex={0}
        onMouseLeave={() => setHovered(undefined)}
      >
        <table class="ui-table conflicts-table">
          <thead>
            <tr>
              <th></th>
              <th style={{ width: '22%' }}>{data.yours}</th>
              <th style={{ width: '22%' }}>{data.theirs}</th>
            </tr>
          </thead>
          <tbody onContextMenu={contextMenu}>
            {lines.map((l) =>
              l.type === 'group' ? (
                <tr key={l.key} class="conflicts-group" onMouseEnter={() => setHovered(undefined)}>
                  <td colSpan={3}>
                    <span
                      class="conflicts-node"
                      onClick={() => {
                        const next = new Set(collapsed);
                        next.has(l.key) ? next.delete(l.key) : next.add(l.key);
                        setCollapsed(next);
                      }}
                    >
                      <Icon name={collapsed.has(l.key) ? 'general/chevronRight' : 'general/chevronDown'} />
                      <Icon name={l.resolved ? 'general/greenCheckmark' : 'vcs/remove'} />
                      <b>{l.resolved ? t('Resolved') : t('Unresolved')}</b>
                      <span class="ui-secondary">{plural(l.files, t('1 file'), t('{0} files', l.files))}</span>
                    </span>
                  </td>
                </tr>
              ) : l.type === 'dir' ? (
                <tr key={l.key} onMouseEnter={() => setHovered(undefined)}>
                  <td colSpan={3} style={{ paddingLeft: `${8 + l.depth * 20}px` }}>
                    <span class="conflicts-node">
                      <Icon name="nodes/folder" /> {l.label}
                    </span>
                  </td>
                </tr>
              ) : (
                <tr
                  key={l.row.key}
                  data-key={l.row.key}
                  class={`conflicts-file ${selected.has(l.row.key) ? 'selected' : ''}`}
                  onMouseDown={(e) => !disabled && click(e, l.row.key)}
                  onMouseEnter={() => setHovered(l.row.key)}
                  onDblClick={canOpenManually(l.row) ? () => void resolveManually([l.row]) : undefined}
                  title={l.row.badge ? badgeTip(l.row.badge) : undefined}
                >
                  <td style={{ paddingLeft: `${8 + l.depth * 20}px` }}>
                    <span class="conflicts-node">
                      <FileIcon path={l.row.path} />
                      <span>{groupByDir ? l.row.path.slice(l.row.path.lastIndexOf('/') + 1) : l.row.path}</span>
                      {l.row.badge && (
                        <span class={`conflicts-badge ${l.row.badge.resolved > 0 ? 'modified' : ''}`}>
                          {l.row.badge.resolved}/{l.row.badge.total}
                        </span>
                      )}
                    </span>
                  </td>
                  {sideCell(l.row, true)}
                  {sideCell(l.row, false)}
                </tr>
              ),
            )}
          </tbody>
        </table>
      </div>
    </DialogFrame>
  );
});

function order(a: ConflictRow, b: ConflictRow) {
  return a.path.localeCompare(b.path);
}
