// Worktrees tool window of the desktop shell (Wave 3 P3-C): the Git worktrees of the active
// repository, loaded over the routed `ops` scope (`ops.worktrees { root, op: 'list' }`). Until the
// host answers, the panel shows the host's error (or the browser-preview hint) instead of pretending
// to be empty, so the shell never looks broken.

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { ActionButton, Toolbar } from '../lib/components';
import { externalToolEntries, openInEditor, openInTerminal, revealInFinder } from '../lib/externalTools';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { anchorAt, showMenu } from '../lib/menu';
import { call } from '../lib/rpc';
import type { WorktreeInfo } from '../types/generated';

export interface WorktreesViewProps {
  /** Root of the active repository; undefined while none is open. */
  root: string | undefined;
}

export function WorktreesView({ root }: WorktreesViewProps) {
  const [list, setList] = useState<WorktreeInfo[] | undefined>();
  const [error, setError] = useState<string | undefined>();
  // Guard for rapid clicks and stale responses across repo switches.
  const reqSeqRef = useRef(0);
  const loadingRef = useRef(false);
  const [loading, setLoading] = useState(false);
  const launchingRef = useRef<string | null>(null);
  const [launching, setLaunching] = useState<string | null>(null);

  const load = useCallback(
    (force = false) => {
      if (!force && loadingRef.current) return;
      const seq = ++reqSeqRef.current;
      loadingRef.current = true;
      setLoading(true);
      setError(undefined);
      setList(undefined);
      if (!root) {
        setList([]);
        loadingRef.current = false;
        setLoading(false);
        return;
      }
      call<WorktreeInfo[]>('worktrees', { root, op: 'list' }, 'ops')
        .then(
          rows => {
            if (seq === reqSeqRef.current) setList(rows);
          },
          e => {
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

  useEffect(() => {
    load(true);
    return () => {
      reqSeqRef.current++;
    };
  }, [load]);

  /** One-shot external tool launch keyed by row path + action, so rapid clicks do nothing extra. */
  const launch = (key: string, run: () => void) => {
    if (launchingRef.current) return;
    launchingRef.current = key;
    setLaunching(key);
    run();
    // The RPC is fire-and-forget: hold the lock briefly so a double click cannot spawn twice.
    window.setTimeout(() => {
      launchingRef.current = null;
      setLaunching(null);
    }, 350);
  };

  let body;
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
        {list.map(wt => (
          <div
            class="worktrees-row"
            key={wt.path}
            onContextMenu={e => {
              e.preventDefault();
              // A worktree is an opened-repository root of its own (the host accepts it).
              showMenu(externalToolEntries({ root: wt.path, hash: wt.head ?? undefined }), anchorAt(e));
            }}
          >
            <Icon name="nodes/folder" size={14} />
            <div class="worktrees-text">
              <div class="worktrees-branch">
                {wt.branch ?? (wt.detached ? t('Detached HEAD') : (wt.head ?? '').slice(0, 8) || t('Branch'))}
              </div>
              <div class="worktrees-path mono">{wt.path}</div>
            </div>
            {wt.locked && <span class="worktrees-badge">{wt.locked}</span>}
            {wt.prunable && <span class="worktrees-badge">{wt.prunable}</span>}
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
            </span>
          </div>
        ))}
      </div>
    );

  return (
    <div class="worktrees">
      <Toolbar class="worktrees-toolbar">
        <span class="title">{t('Worktrees')}</span>
        <span class="spacer" />
        <ActionButton icon="general/refresh" tip={t('Refresh')} busy={loading} disabled={!root} onClick={() => load(false)} />
      </Toolbar>
      {body}
    </div>
  );
}
