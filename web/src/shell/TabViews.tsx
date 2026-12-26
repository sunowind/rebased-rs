// Self-contained tab sub-components extracted from App.tsx:
// TabNotice, DiffTabView, UnsavedChangesDialog, TabStrip, and TabViews.

import { useCallback, useRef, useState } from 'preact/hooks';
import { BlameView } from '../diff/BlameView';
import { DiffViewer } from '../diff/DiffViewer';
import { historicalRenameOldPath } from '../diff/historicalRename';
import { FileViewer } from '../file/FileViewer';
import { ActionButton } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { MenuEntry } from '../lib/menu';
import { commands } from '../lib/rpc';
import { LogTabView } from '../log/LogTabView';
import type { Change, LogFilters, RepoSummary } from '../types/bindings';
import {
  type DiffShellTab,
  EMPTY_FILTERS,
  nextToastId,
  type OpenLogRequest,
  type ShellTab,
  TAB_ICON,
} from './shellTypes';
import type { ShellToast } from './ToastHost';

export interface TabStripProps {
  visibleTabs: ShellTab[];
  activeTabId: string | null;
  activeRepo: RepoSummary | null;
  repoCount: number;
  activeLogReady: boolean;
  onActivateTab: (root: string, id: string) => void;
  onReorderTab: (root: string, fromId: string, toId: string, after: boolean) => void;
  onCloseTab: (id: string) => void;
  plusMenu: () => MenuEntry[];
  onRefresh: () => void;
}

export function TabStrip({
  visibleTabs,
  activeTabId,
  activeRepo,
  repoCount,
  activeLogReady,
  onActivateTab,
  onReorderTab,
  onCloseTab,
  plusMenu,
  onRefresh,
}: TabStripProps) {
  const [draggingTabId, setDraggingTabId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<{ id: string; after: boolean } | null>(null);
  const dragTabRef = useRef<{ root: string; id: string } | null>(null);
  const dragFromCloseRef = useRef(false);

  const clearTabDrag = useCallback(() => {
    dragTabRef.current = null;
    dragFromCloseRef.current = false;
    setDraggingTabId(null);
    setDropTarget(null);
  }, []);

  return (
    <div class="tab-strip">
      <div class="tabs" role="tablist" aria-label={t('Open tabs')}>
        {visibleTabs.map((tab) => {
          const dropClass = dropTarget?.id === tab.id ? (dropTarget.after ? 'tab-drop-after' : 'tab-drop-before') : '';
          return (
            <div
              key={tab.id}
              role="tab"
              tabIndex={0}
              draggable
              aria-selected={tab.id === activeTabId}
              class={`shell-tab ${tab.id === activeTabId ? 'active' : ''} ${draggingTabId === tab.id ? 'tab-dragging' : ''} ${dropClass}`}
              data-tip={repoCount > 1 && activeRepo ? `${activeRepo.name}: ${tab.title}` : tab.title}
              onMouseDown={() => {
                dragFromCloseRef.current = false;
                onActivateTab(tab.root, tab.id);
              }}
              onDragStart={(e) => {
                if (dragFromCloseRef.current) {
                  e.preventDefault();
                  dragFromCloseRef.current = false;
                  return;
                }
                dragTabRef.current = { root: tab.root, id: tab.id };
                setDraggingTabId(tab.id);
                setDropTarget(null);
                if (e.dataTransfer) {
                  e.dataTransfer.effectAllowed = 'move';
                  e.dataTransfer.setData('text/plain', tab.id);
                }
              }}
              onDragOver={(e) => {
                const dragging = dragTabRef.current;
                if (!dragging || dragging.root !== tab.root || dragging.id === tab.id) return;
                e.preventDefault();
                if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                const rect = e.currentTarget.getBoundingClientRect();
                const after = e.clientX >= rect.left + rect.width / 2;
                setDropTarget((prev) => (prev?.id === tab.id && prev.after === after ? prev : { id: tab.id, after }));
              }}
              onDragLeave={(e) => {
                if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                  setDropTarget((prev) => (prev?.id === tab.id ? null : prev));
                }
              }}
              onDrop={(e) => {
                const dragging = dragTabRef.current;
                if (!dragging || dragging.root !== tab.root || dragging.id === tab.id) return;
                e.preventDefault();
                const rect = e.currentTarget.getBoundingClientRect();
                const after = e.clientX >= rect.left + rect.width / 2;
                onReorderTab(tab.root, dragging.id, tab.id, after);
                clearTabDrag();
              }}
              onDragEnd={clearTabDrag}
              onKeyDown={(e) => {
                if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                  e.preventDefault();
                  onActivateTab(tab.root, tab.id);
                }
              }}
            >
              <Icon name={TAB_ICON[tab.kind]} size={14} />
              <span class="tab-title">{tab.title}</span>
              {(tab.kind === 'file' || tab.kind === 'diff') && tab.dirty && (
                <span class="tab-dirty-dot" aria-label={t('Unsaved changes')} data-tip={t('Unsaved changes')} />
              )}
              {tab.closable && (
                <button
                  type="button"
                  class="tab-close"
                  draggable={false}
                  aria-label={t('Close {0}', tab.title)}
                  data-tip={t('Close {0}', tab.title)}
                  onMouseDown={(e) => {
                    dragFromCloseRef.current = true;
                    e.stopPropagation();
                  }}
                  onDragStart={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                  }}
                  onClick={(e) => {
                    dragFromCloseRef.current = false;
                    e.stopPropagation();
                    onCloseTab(tab.id);
                  }}
                >
                  <Icon name="general/closeSmall" size={12} />
                </button>
              )}
            </div>
          );
        })}
      </div>
      <ActionButton icon="general/add" tip={t('Open New Git Log Tab')} menu={plusMenu} />
      <span class="tab-strip-spacer" />
      {activeLogReady && <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={onRefresh} />}
    </div>
  );
}

export interface TabViewsProps {
  tabs: ShellTab[];
  activeTabId: string | null;
  activeRoot: string | null;
  onSetFileTabDirty: (id: string, dirty: boolean) => void;
  onRegisterFileSave: (id: string, save: (() => Promise<boolean>) | null) => void;
  onOpenFile: (root: string, path: string, line?: number) => void;
  onSwitchDiffTabFile: (tabId: string, next: Change) => void;
  onSelectCommit: (root: string, hash: string, sourceTabId?: string) => void;
  onOpenBlameTab: (root: string, path: string, revision: string, replaceId?: string) => Promise<void>;
  onOpenLogTab: (req: OpenLogRequest) => Promise<void>;
  onOpenDiffTab: (change: Change, before: string, after: string, files?: Change[]) => void;
  registerLogRefresh: (tabId: string, refresh: () => void) => () => void;
  onError: (e: unknown) => void;
  onPushToast: (toast: ShellToast) => void;
}

export function TabViews({
  tabs,
  activeTabId,
  activeRoot,
  onSetFileTabDirty,
  onRegisterFileSave,
  onOpenFile,
  onSwitchDiffTabFile,
  onSelectCommit,
  onOpenBlameTab,
  onOpenLogTab,
  onOpenDiffTab,
  registerLogRefresh,
  onError,
  onPushToast,
}: TabViewsProps) {
  return (
    <div class="tab-views">
      {tabs.map((tab) => {
        const isActive = tab.id === activeTabId && tab.root === activeRoot;
        return (
          <div key={tab.id} class={`tab-view ${isActive ? 'active' : ''}`}>
            {tab.kind === 'file' ? (
              <FileViewer
                root={tab.root}
                path={tab.path}
                line={tab.line}
                lineToken={tab.lineToken}
                active={isActive}
                onDirtyChange={(dirty) => onSetFileTabDirty(tab.id, dirty)}
                onRegisterSave={(save) => onRegisterFileSave(tab.id, save)}
                onError={onError}
                onSaved={(path) =>
                  onPushToast({
                    id: nextToastId(),
                    level: 'success',
                    title: t('Saved'),
                    message: path,
                    durationMs: 2000,
                  })
                }
              />
            ) : tab.kind === 'diff' ? (
              <DiffTabView
                tab={tab}
                onOpenFile={onOpenFile}
                onSelectFile={(next) => onSwitchDiffTabFile(tab.id, next)}
                onDirtyChange={(dirty) => onSetFileTabDirty(tab.id, dirty)}
                onRegisterSave={(save) => onRegisterFileSave(tab.id, save)}
                onError={onError}
              />
            ) : tab.kind === 'blame' ? (
              tab.lines ? (
                <BlameView
                  path={tab.path}
                  lines={tab.lines}
                  content={tab.content ?? undefined}
                  repoRoot={tab.root}
                  onSelectCommit={(hash) => onSelectCommit(tab.root, hash, tab.id)}
                  onOpenFile={onOpenFile}
                />
              ) : (
                <TabNotice
                  icon={TAB_ICON.blame}
                  title={tab.title}
                  message={tab.status === 'loading' ? t('Loading…') : tab.error}
                  onRetry={tab.error ? () => void onOpenBlameTab(tab.root, tab.path, tab.revision, tab.id) : undefined}
                />
              )
            ) : tab.init && tab.status === 'ready' ? (
              <LogTabView
                key={tab.init.tabId}
                tabId={tab.init.tabId}
                active={isActive}
                initial={tab.init}
                registerRefresh={registerLogRefresh}
                onShowInLog={(hash) => onSelectCommit(tab.root, hash, tab.id)}
                onFileHistory={(root, path, hash) =>
                  void onOpenLogTab({
                    kind: 'history',
                    root,
                    filters: { ...EMPTY_FILTERS, paths: [path], branches: [hash] },
                  })
                }
                onNewTab={(filters: LogFilters) => void onOpenLogTab({ kind: 'log', root: tab.root, filters })}
                onOpenBlame={(root, path, revision) => void onOpenBlameTab(root, path, revision)}
                onOpenFile={onOpenFile}
                onOpenDiff={(change, left, right, files) =>
                  onOpenDiffTab(
                    { ...change, root: change.root ?? tab.root },
                    left,
                    right,
                    files?.map((c) => ({ ...c, root: c.root ?? tab.root })),
                  )
                }
                onError={onError}
              />
            ) : (
              <TabNotice
                icon={TAB_ICON[tab.kind]}
                title={tab.title}
                message={tab.status === 'loading' ? t('Loading…') : tab.error}
                onRetry={
                  tab.error
                    ? () =>
                        void onOpenLogTab({
                          id: tab.id,
                          kind: tab.kind,
                          root: tab.root,
                          title: tab.title,
                          closable: tab.closable,
                          // A retried history / compare tab must keep its filters and refs.
                          filters: tab.filters,
                          compare: tab.compare,
                          select: tab.select,
                        })
                    : undefined
                }
              />
            )}
          </div>
        );
      })}
    </div>
  );
}

/** Empty / failed tab body: what the tab waits for, plus its host message and a retry action. */
export function TabNotice({
  icon,
  title,
  message,
  onRetry,
}: {
  icon: string;
  title: string;
  message?: string;
  onRetry?: () => void;
}) {
  return (
    <div class="tab-notice">
      <Icon name={icon} size={20} />
      <div class="tab-notice-title">{title}</div>
      {message && <div class="tab-notice-message">{message}</div>}
      {onRetry && <ActionButton icon="general/refresh" tip={t('Refresh')} onClick={onRetry} />}
    </div>
  );
}

/** Diff tab: working-tree (`after === ''`) or historical commit diff in the shell's <DiffViewer/>. */
export function DiffTabView({
  tab,
  onOpenFile,
  onSelectFile,
  onDirtyChange,
  onRegisterSave,
  onError,
}: {
  tab: DiffShellTab;
  onOpenFile?: (root: string, path: string, line?: number) => void;
  onSelectFile?: (change: Change) => void;
  onDirtyChange?: (dirty: boolean) => void;
  onRegisterSave?: (save: (() => Promise<boolean>) | null) => void;
  onError?: (err: unknown) => void;
}) {
  const { change, before, after, files } = tab;
  const sourcePath = historicalRenameOldPath(change.path, change.oldPath ?? undefined, before, after);
  const fetchDiff = useCallback(
    (context: number) =>
      commands.diffGetDiff({
        repoRoot: change.root,
        path: change.path,
        before,
        after,
        context,
        ...(sourcePath ? { oldPath: sourcePath } : {}),
      }),
    [change.root, change.path, sourcePath, before, after],
  );
  const editable = after === '';
  const rev = editable ? undefined : change.status === 'D' ? before : after;
  const fileIndex = files?.findIndex((c) => c.path === change.path && c.root === change.root) ?? -1;
  const hasFileNav = !!files && files.length > 0 && !!onSelectFile;
  return (
    <DiffViewer
      onDirtyChange={onDirtyChange}
      onRegisterSave={onRegisterSave}
      onError={onError}
      path={change.path}
      oldPath={change.oldPath ?? undefined}
      fetchDiff={fetchDiff}
      repoRoot={sourcePath ? undefined : change.root}
      onOpenFile={sourcePath ? undefined : onOpenFile}
      rev={rev}
      editable={editable}
      canPrevFile={hasFileNav && fileIndex > 0}
      canNextFile={hasFileNav && fileIndex >= 0 && fileIndex < files.length - 1}
      onPrevFile={hasFileNav ? () => files[fileIndex - 1] && onSelectFile(files[fileIndex - 1]) : undefined}
      onNextFile={hasFileNav ? () => files[fileIndex + 1] && onSelectFile(files[fileIndex + 1]) : undefined}
    />
  );
}

/** "Unsaved changes in <file>" of a dirty `file` tab: Discard & Close, or keep editing. */
export function UnsavedChangesDialog({
  title,
  path,
  discardLabel,
  onDiscard,
  onCancel,
  onSave,
}: {
  title: string;
  path: string;
  discardLabel?: string;
  onDiscard: () => void;
  onCancel: () => void;
  onSave: () => Promise<boolean>;
}) {
  const [saving, setSaving] = useState(false);
  return (
    <div class="shell-confirm">
      <div class="shell-confirm-title">{t('Unsaved changes in {0}', title)}</div>
      <div class="shell-confirm-message" data-tip={path}>
        {path}
      </div>
      <div class="shell-confirm-hint">{t('The editor has changes that are not saved to disk yet.')}</div>
      <div class="shell-confirm-actions">
        <button type="button" class="ui-btn" disabled={saving} onClick={onCancel}>
          {t('Cancel')}
        </button>
        <button
          type="button"
          class="ui-btn"
          disabled={saving}
          onClick={() => {
            setSaving(true);
            void onSave().finally(() => setSaving(false));
          }}
        >
          {t('Save')}
        </button>
        <button type="button" class="ui-btn primary" disabled={saving} onClick={onDiscard}>
          {discardLabel ?? t('Discard & Close')}
        </button>
      </div>
    </div>
  );
}
