// Worktrees tool window of the desktop shell (Wave 3 P3-C): the Git worktrees of the active
// repository, loaded over the routed `ops` scope (`ops.worktrees { root, op: 'list' }`). Until the
// host answers, the panel shows the host's error (or the browser-preview hint) instead of pretending
// to be empty, so the shell never looks broken.
//
// Besides the read-only list, the panel mutates worktrees through the same `ops.worktrees` route:
// `remove` (never the main worktree, always behind an inline confirmation) and `prune` (drops the
// records of worktrees whose directory is gone). Successful mutations refresh the list; a failed
// removal keeps the target row and its recovery action visible.

import type { JSX } from 'preact';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { ActionButton, Toolbar } from '../lib/components';
import { externalToolEntries, openInEditor, openInTerminal, revealInFinder } from '../lib/externalTools';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { anchorAt, showMenu } from '../lib/menu';
import { commands, RpcCallError } from '../lib/rpc';
import type { OpsWorktreesParams, WorktreeInfo } from '../types/bindings';

export interface WorktreesViewProps {
  /** Root of the active repository; undefined while none is open. */
  root: string | undefined;
  onOpenWorktree?: (path: string) => void;
}

/** `{ status, message }` of an `ops.*` OperationOutcome (`status: 'success'` on success). */
interface OpOutcome {
  status?: string;
  message?: string;
  output?: string;
}

/** Path identity for the "is this the repository's own worktree?" test (macOS is case-insensitive). */
function sameWorktreePath(a: string, b: string): boolean {
  const norm = (p: string) => p.replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
  return norm(a) === norm(b);
}

/** `ops.worktrees` keeps its polymorphic outcome (`Value`); callers narrow it. */
const worktrees = (params: OpsWorktreesParams): Promise<unknown> => commands.opsWorktrees(params);

function worktreeName(wt: WorktreeInfo): string {
  return wt.branch ?? (wt.detached ? t('Detached HEAD') : (wt.head ?? '').slice(0, 8) || t('Branch'));
}

export function WorktreesView({ root, onOpenWorktree }: WorktreesViewProps) {
  const [list, setList] = useState<WorktreeInfo[] | undefined>();
  const [error, setError] = useState<string | undefined>();
  // Guard for rapid clicks and stale responses across repo switches.
  const activeRoot = useRef(root);
  const reqSeqRef = useRef(0);
  const visitRef = useRef(0);
  const [removeError, setRemoveError] = useState<{ path: string; message: string }>();
  const closeRowMenu = useRef<(() => void) | undefined>(undefined);
  const remoteRequest = useRef(0);
  const [remoteError, setRemoteError] = useState<string>();
  const loadingRef = useRef(false);
  const [loading, setLoading] = useState(false);
  const launchingRef = useRef<string | null>(null);
  const launchTimerRef = useRef<number | undefined>(undefined);
  const [launching, setLaunching] = useState<string | null>(null);
  /** Worktree awaiting the remove confirmation; undefined when the inline prompt is closed. */
  const [confirm, setConfirm] = useState<WorktreeInfo | undefined>();
  /** Path of the worktree a `remove` is running for (row spinner), and the toolbar `prune` spinner. */
  const [removing, setRemoving] = useState<string | null>(null);
  const [pruning, setPruning] = useState(false);
  const confirmCancelRef = useRef<HTMLButtonElement>(null);

  const load = useCallback(
    (force = false) => {
      if (!force && loadingRef.current) return;
      const seq = ++reqSeqRef.current;
      closeRowMenu.current?.();
      closeRowMenu.current = undefined;
      setRemoteError(undefined);
      setRemoveError(undefined);
      loadingRef.current = true;
      setLoading(true);
      setList(undefined);
      if (!root) {
        setList([]);
        loadingRef.current = false;
        setLoading(false);
        return;
      }
      worktrees({ root, op: 'list' })
        .then(
          (rows) => {
            if (seq !== reqSeqRef.current) return;
            // Keep the previous failure readable during a retry, until this root has a result.
            setError(undefined);
            setList(rows as WorktreeInfo[]);
          },
          (e) => {
            if (seq === reqSeqRef.current) setError(e instanceof Error ? e.message : String(e));
          },
        )
        .finally(() => {
          if (seq === reqSeqRef.current) {
            loadingRef.current = false;
            setLoading(false);
          }
        });
    },
    [root],
  );

  // Invalidate the previous repository's rows and confirmation before the next paint.
  useLayoutEffect(() => {
    activeRoot.current = root;
    setError(undefined);
    setConfirm(undefined);
    setRemoving(null);
    load(true);
    return () => {
      activeRoot.current = undefined;
      visitRef.current++;
      reqSeqRef.current++;
      closeRowMenu.current?.();
      closeRowMenu.current = undefined;
    };
  }, [load]);

  // The launch lock timer must not outlive the panel (repo switch / window close).
  useEffect(() => () => window.clearTimeout(launchTimerRef.current), []);

  // The inline remove confirmation owns Escape (and only while it is open).
  useEffect(() => {
    if (!confirm) return;
    confirmCancelRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      setConfirm(undefined);
    };
    document.addEventListener('keydown', onKey, true);
    return () => document.removeEventListener('keydown', onKey, true);
  }, [confirm]);

  /** One-shot external tool launch keyed by row path + action, so rapid clicks do nothing extra. */
  const launch = (key: string, run: () => void) => {
    if (launchingRef.current) return;
    launchingRef.current = key;
    setLaunching(key);
    run();
    // The RPC is fire-and-forget: hold the lock briefly so a double click cannot spawn twice.
    launchTimerRef.current = window.setTimeout(() => {
      launchingRef.current = null;
      setLaunching(null);
    }, 350);
  };

  /** A refusal leaves the row available; only a successful operation reloads the list. */
  const mutate = useCallback(
    async (params: Omit<OpsWorktreesParams, 'root'>) => {
      if (!root || activeRoot.current !== root) return;
      const visit = visitRef.current;
      const isCurrent = () => activeRoot.current === root && visit === visitRef.current;
      const showFailure = (message: string, output = '', code?: string) => {
        if (!isCurrent()) return;
        if (params.op === 'remove' && params.path) {
          // Git executes with LC_ALL=C. Keep other failures (for example locked worktrees) distinct.
          const dirty = [message, output].some((text) => text.includes('contains modified or untracked files'));
          setRemoveError({
            path: params.path,
            message:
              code === 'worktree.ignoredFiles'
                ? t('This worktree contains ignored files. It was not removed.')
                : dirty
                  ? t('This worktree has modified or untracked files. It was not removed.')
                  : message,
          });
        } else setError(message);
      };
      try {
        const outcome = (await worktrees({ root, ...params })) as OpOutcome | null;
        if (!isCurrent()) return;
        if (outcome && outcome.status && outcome.status !== 'success') {
          showFailure(
            outcome.message ?? outcome.output ?? t('The operation failed: {0}', outcome.status),
            outcome.output,
          );
          return;
        }
        setError(undefined);
        load(true);
      } catch (e) {
        showFailure(e instanceof Error ? e.message : String(e), '', e instanceof RpcCallError ? e.code : undefined);
      }
    },
    [root, load],
  );

  const removeWorktree = async (wt: WorktreeInfo) => {
    const visit = visitRef.current;
    setConfirm(undefined);
    setRemoveError(undefined);
    setRemoving(wt.path);
    await mutate({ op: 'remove', path: wt.path });
    if (visit === visitRef.current) setRemoving(null);
  };

  const pruneWorktrees = async () => {
    if (pruning) return;
    setPruning(true);
    await mutate({ op: 'prune' });
    setPruning(false);
  };

  /** The repository's own worktree (`git worktree list` also lists it) and bare worktrees cannot be removed. */
  const isMainWorktree = (wt: WorktreeInfo) => wt.bare || (!!root && sameWorktreePath(wt.path, root));

  // Keep the list usable on failure; raw host errors may include a private remote URL.
  const openRemote = (wt: WorktreeInfo, seq: number) => {
    if (seq !== reqSeqRef.current) return;
    const request = ++remoteRequest.current;
    setRemoteError(undefined);
    void commands.appOpenRemoteInBrowser({ root: wt.path, ...(wt.head ? { hash: wt.head } : {}) }).catch(() => {
      if (seq === reqSeqRef.current && request === remoteRequest.current) setRemoteError(wt.path);
    });
  };

  let body: JSX.Element;
  if (error)
    body = (
      <div class="worktrees-empty worktrees-error">
        <div class="worktrees-error-title">{t('Error')}</div>
        <div class="worktrees-error-message">{error}</div>
        <ActionButton icon="general/refresh" tip={t('Refresh')} busy={loading} onClick={() => load(false)} />
      </div>
    );
  else if (!list) body = <div class="worktrees-empty">{t('Loading…')}</div>;
  else if (list.length === 0) body = <div class="worktrees-empty">{t('Nothing found')}</div>;
  else
    body = (
      <div class="worktrees-list">
        {list.map((wt) => (
          <div
            class="worktrees-row"
            key={wt.path}
            onContextMenu={(e) => {
              e.preventDefault();
              // A worktree is an opened-repository root of its own (the host accepts it).
              const seq = reqSeqRef.current;
              const entries = externalToolEntries({ root: wt.path }, { remote: false });
              if (onOpenWorktree && !wt.bare && !wt.prunable) {
                entries.unshift({
                  label: t('Open Worktree'),
                  icon: 'nodes/folder',
                  action: () => {
                    if (seq === reqSeqRef.current) onOpenWorktree(wt.path);
                  },
                });
              }
              entries.push({
                label: t('Open Remote in Browser'),
                icon: 'toolwindows/web',
                action: () => openRemote(wt, seq),
              });
              closeRowMenu.current = showMenu(entries, anchorAt(e));
            }}
          >
            <Icon name="nodes/folder" size={14} />
            <div class="worktrees-text">
              <div class="worktrees-branch">{worktreeName(wt)}</div>
              <div class="worktrees-path ui-mono" data-tip={wt.path} title={wt.path}>
                <bdi dir="ltr">{wt.path}</bdi>
              </div>
              {(wt.locked || wt.prunable) && (
                <div class="worktrees-statuses">
                  {wt.locked && <span class="worktrees-badge">{wt.locked}</span>}
                  {wt.prunable && <span class="worktrees-badge">{wt.prunable}</span>}
                </div>
              )}
              {removeError?.path === wt.path && (
                <div class="worktrees-remove-error">
                  <div class="worktrees-error-message" role="alert">
                    {removeError.message}
                  </div>
                  {onOpenWorktree && !wt.bare && !wt.prunable && (
                    <button type="button" class="worktrees-confirm-button" onClick={() => onOpenWorktree(wt.path)}>
                      {t('Open Worktree')}
                    </button>
                  )}
                </div>
              )}
              {remoteError === wt.path && (
                <div class="worktrees-error-message" role="alert">
                  {t('Could not open the browser. Check that this repository has a web remote.')}
                </div>
              )}
            </div>
            <span class="worktrees-actions">
              <ActionButton
                icon="general/edit"
                tip={t('Open in Editor')}
                busy={launching === `${wt.path}|editor`}
                onClick={() => launch(`${wt.path}|editor`, () => openInEditor({ root: wt.path }))}
              />
              <ActionButton
                icon="nodes/folder"
                tip={t('Reveal in Finder')}
                busy={launching === `${wt.path}|finder`}
                onClick={() => launch(`${wt.path}|finder`, () => revealInFinder({ root: wt.path }))}
              />
              <ActionButton
                icon="toolwindows/run"
                tip={t('Open in Terminal')}
                busy={launching === `${wt.path}|terminal`}
                onClick={() => launch(`${wt.path}|terminal`, () => openInTerminal({ root: wt.path }))}
              />
              <ActionButton
                icon="general/delete"
                tip={isMainWorktree(wt) ? t('The main worktree cannot be removed') : t('Remove…')}
                disabled={isMainWorktree(wt) || removing !== null}
                busy={removing === wt.path}
                onClick={() => setConfirm(wt)}
              />
            </span>
          </div>
        ))}
      </div>
    );

  return (
    <div class="shell-worktrees">
      <Toolbar class="worktrees-toolbar">
        <span class="title">{t('Worktrees')}</span>
        <span class="spacer" />
        <ActionButton
          icon="actions/clearCash"
          tip={t('Prune Stale Worktrees')}
          busy={pruning}
          disabled={!root || loading}
          onClick={() => void pruneWorktrees()}
        />
        <ActionButton
          icon="general/refresh"
          tip={t('Refresh')}
          busy={loading}
          disabled={!root}
          onClick={() => load(false)}
        />
      </Toolbar>
      {confirm && (
        <div class="worktrees-confirm" role="alertdialog" aria-label={t('Remove Worktree')}>
          <div class="worktrees-confirm-title">{t('Remove worktree “{0}”?', worktreeName(confirm))}</div>
          <div class="worktrees-path ui-mono">{confirm.path}</div>
          <div class="worktrees-confirm-hint">
            {t('The directory is deleted from disk. The branch itself is kept.')}
          </div>
          <div class="worktrees-confirm-actions">
            <button
              ref={confirmCancelRef}
              type="button"
              class="worktrees-confirm-button"
              onClick={() => setConfirm(undefined)}
            >
              {t('Cancel')}
            </button>
            <button type="button" class="worktrees-confirm-button danger" onClick={() => void removeWorktree(confirm)}>
              {t('Remove')}
            </button>
          </div>
        </div>
      )}
      {body}
    </div>
  );
}
