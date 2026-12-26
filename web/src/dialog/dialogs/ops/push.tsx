import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { Change, PushPreviewGeneration } from '../../../types/bindings';
import {
  buildDirectoryTree,
  Button,
  Checkbox,
  SplitButton,
  Tree,
  type TreeNode,
  walkTree,
} from '../../../lib/components';
import { fileIconName, Icon } from '../../../lib/icons';
import { t } from '../../../lib/l10n';
import { anchorBelow, showMenu } from '../../../lib/menu';
import { DialogFrame, useEscClaim } from '../../frame';
import { commands } from '../../../lib/rpc';
import { registerDialog } from '../../registry';
import { formatDate } from './widgets';

export interface PushCommit {
  hash: string;
  subject: string;
  body?: string;
  author: string;
  authorEmail?: string;
  date: number;
}

export interface PushRepo {
  root: string;
  name: string;
  source: string;
  remote: string;
  target: string;
  remotes: string[];
  /** remote -> branch names on that remote. */
  remoteBranches: Record<string, string[]>;
  commits: PushCommit[];
  /** Target does not exist on the remote yet. */
  isNew: boolean;
  hasUpstream: boolean;
  checked: boolean;
  /** Reason the repository cannot be pushed (empty repository, detached HEAD without target). */
  problem?: string;
}

export interface PushProps {
  title: string;
  repos: PushRepo[];
  tagsMode: 'none' | 'all' | 'current';
  runHooks: boolean;
  forceAllowed: boolean;
}

/**
 * The Push dialog (GitPushDialog): per-repository targets (editable remote / branch), the list of
 * commits to push, and the changed files of the selection. Talks to the host through the dialog's
 * scoped RPC: `commits` (after a target change), `commitChanges` (files of the selected commits),
 * `showDiff` (double clicked file).
 */
type PreviewRepo = PushRepo & { targetGeneration?: number; previewPending?: boolean; previewError?: string };

function firstPreviewKey(repos: PushRepo[]): string {
  const repo = repos.find((r) => r.commits.length) ?? repos[0];
  return repo?.commits[0] ? `${repo.root}|${repo.commits[0].hash}` : (repo?.root ?? '');
}

registerDialog<PushProps>('ops.push', ({ props, submit, cancel, dialogId }) => {
  const [repos, setRepos] = useState<PreviewRepo[]>(props.repos);
  const previews = useRef(new Map<string, number>());
  const selectionGeneration = useRef(0);
  useLayoutEffect(() => () => previews.current.clear(), [dialogId]);
  const [selected, setSelected] = useState(() =>
    firstPreviewKey(props.repos.filter((r) => (r.checked || props.repos.length === 1) && !r.problem)),
  );
  const [multiSel, setMultiSel] = useState(() => new Set(selected ? [selected] : []));
  const [editing, setEditing] = useState<{ root: string; what: 'remote' | 'target' } | null>(null);
  const [pushTags, setPushTags] = useState(props.tagsMode !== 'none');
  const [tagsMode, setTagsMode] = useState<'all' | 'current'>(props.tagsMode === 'current' ? 'current' : 'all');
  const [runHooks, setRunHooks] = useState(props.runHooks);
  const [changes, setChanges] = useState<Change[]>([]);
  const [loadingChanges, setLoadingChanges] = useState(false);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [fileSel, setFileSel] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const leftRef = useRef<HTMLDivElement>(null);
  const multi = repos.length > 1;

  // Rows of the left tree: repo nodes and their commits.
  const rows = useMemo(() => {
    const out: { key: string; repo: PreviewRepo; commit?: PushCommit }[] = [];
    for (const r of repos) {
      out.push({ key: r.root, repo: r });
      for (const c of r.commits) out.push({ key: `${r.root}|${c.hash}`, repo: r, commit: c });
    }
    return out;
  }, [repos]);

  const selectedCommits = rows.filter((r) => r.commit && multiSel.has(r.key));
  const selectedRepoRows = rows.filter((r) => !r.commit && multiSel.has(r.key));

  useLayoutEffect(() => {
    setChanges([]);
    setFileSel(new Set());
    const byRoot = new Map<string, { hashes: string[]; pushPreview: PushPreviewGeneration }>();
    const selection = ++selectionGeneration.current;
    for (const repo of repos) {
      const hashes = repo.commits
        .filter((c) => multiSel.has(repo.root) || multiSel.has(`${repo.root}|${c.hash}`))
        .map((c) => c.hash);
      if (hashes.length)
        byRoot.set(repo.root, { hashes, pushPreview: { target: repo.targetGeneration ?? 0, selection } });
    }
    if (!byRoot.size) {
      setLoadingChanges(false);
      return;
    }
    let stale = false;
    setLoadingChanges(true);
    Promise.all(
      [...byRoot].map(async ([root, { hashes, pushPreview }]) => {
        const files = await commands.dialogRebaseCommitChanges(dialogId, { root, hashes, pushPreview });
        // Keep the generation on each returned row, not the current render: a
        // superseded row can have the same path and right SHA but another base.
        return (files as unknown as (Change & { hash: string })[]).map((file) => ({ ...file, pushPreview }));
      }),
    )
      .then((res) => {
        if (stale) return;
        const all = res.flat();
        setChanges(all);
        const exp = new Set<string>();
        const nodes = buildTree(all);
        walkTree(nodes, (n) => n.children && exp.add(n.key));
        setExpanded(exp);
      })
      .catch((e) => {
        if (!stale) setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => !stale && setLoadingChanges(false));
    return () => {
      stale = true;
    };
  }, [dialogId, multiSel, repos]);

  const fileNodes = useMemo(() => buildTree(changes), [changes]);

  const update = (root: string, patch: Partial<PreviewRepo>) =>
    setRepos((rs) => rs.map((r) => (r.root === root ? { ...r, ...patch } : r)));

  const changeTarget = async (r: PushRepo, remote: string, target: string) => {
    setEditing(null);
    setSelected(r.root);
    setMultiSel(new Set([r.root]));
    const request = (previews.current.get(r.root) ?? 0) + 1;
    previews.current.set(r.root, request);
    update(r.root, {
      remote,
      target,
      targetGeneration: request,
      commits: [],
      isNew: false,
      previewPending: true,
      previewError: undefined,
    });
    try {
      const res = (await commands.dialogMethod(dialogId, 'commits', {
        root: r.root,
        remote,
        target,
        source: r.source,
        targetGeneration: request,
      })) as unknown as { commits: PushCommit[]; isNew: boolean };
      if (previews.current.get(r.root) !== request) return;
      update(r.root, { commits: res.commits, isNew: res.isNew, previewPending: false });
    } catch (e) {
      if (previews.current.get(r.root) !== request) return;
      update(r.root, { previewPending: false, previewError: e instanceof Error ? e.message : String(e) });
    }
  };

  const checked = repos.filter((r) => (r.checked || !multi) && !r.problem);
  const checkedRoots = new Set(checked.map((r) => r.root));
  const previewRoots = new Set(rows.filter((r) => multiSel.has(r.key)).map((r) => r.repo.root));
  const previewRepos = repos.filter((r) => previewRoots.has(r.root));
  const repoLabel = (repo: PushRepo) =>
    repos.some((other) => other.name === repo.name && other.root !== repo.root) ? repo.root : repo.name;

  const toggleRepo = (repo: PreviewRepo) => {
    const included = !repo.checked;
    update(repo.root, { checked: included });
    if (included ? multiSel.size > 0 : !previewRoots.has(repo.root) && checked.length > 1) return;
    const next = new Set(
      rows
        .filter((row) => row.repo.root !== repo.root && checkedRoots.has(row.repo.root) && multiSel.has(row.key))
        .map((row) => row.key),
    );
    const nextIncluded = included
      ? repos.filter((r) => (r.checked || r.root === repo.root) && !r.problem)
      : checked.filter((r) => r.root !== repo.root);
    const anchor = next.has(selected) ? selected : (next.values().next().value ?? firstPreviewKey(nextIncluded));
    if (anchor) next.add(anchor);
    setSelected(anchor);
    setMultiSel(next);
  };
  const blocked = checked.some((r) => r.previewPending || r.previewError !== undefined);
  const totalCommits = checked.reduce((s, r) => s + r.commits.length, 0);
  const canPush = !editing && !blocked && checked.some((r) => r.commits.length > 0 || r.isNew || pushTags);

  const doPush = async (force?: 'lease' | 'force') => {
    if (busy || !canPush) return;
    setBusy(true);
    const err = await submit({
      repos: checked.map((r) => ({
        root: r.root,
        remote: r.remote,
        target: r.target,
        source: r.source,
        setUpstream: !r.hasUpstream,
        isNew: r.isNew,
        count: r.commits.length,
      })),
      force,
      tags: pushTags ? tagsMode : 'none',
      runHooks,
    });
    setBusy(false);
    setError(err);
  };

  const onKey = (e: KeyboardEvent) => {
    const i = rows.findIndex((r) => r.key === selected);
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const n = rows[Math.max(0, Math.min(rows.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
      if (n) {
        setSelected(n.key);
        setMultiSel(new Set([n.key]));
      }
    } else if (e.key === ' ' && multi && rows[i] && !rows[i].commit) {
      e.preventDefault();
      toggleRepo(rows[i].repo);
    }
  };

  const detailsCommit =
    !selectedRepoRows.length && selectedCommits.length === 1 ? selectedCommits[0].commit : undefined;

  return (
    <DialogFrame
      title={props.title}
      width="min(1000px, calc(100vw - 60px))"
      height="min(640px, calc(100vh - 60px))"
      resizable
      onCancel={cancel}
      onOk={() => canPush && void doPush()}
      okDisabled={!canPush || busy}
      error={error}
      left={
        <>
          <Checkbox checked={pushTags} onChange={setPushTags} label={t('Push tags:')} />
          <select
            class="combo"
            style={{ height: '24px' }}
            disabled={!pushTags}
            value={tagsMode}
            onChange={(e) => setTagsMode((e.currentTarget as HTMLSelectElement).value as 'all' | 'current')}
          >
            <option value="all">{t('All')}</option>
            <option value="current">{t('Current Branch')}</option>
          </select>
          <span style={{ width: '12px' }} />
          <Checkbox checked={runHooks} onChange={setRunHooks} label={t('Run Git hooks')} />
        </>
      }
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          {props.forceAllowed ? (
            <SplitButton
              primary
              onClick={() => void doPush()}
              disabled={!canPush || busy}
              menu={() => [
                { label: t('Push'), action: () => void doPush() },
                { label: t('Force Push'), action: () => void doPush('lease') },
              ]}
            >
              {busy ? t('Pushing…') : t('Push')}
            </SplitButton>
          ) : (
            <Button primary onClick={() => void doPush()} disabled={!canPush || busy}>
              {t('Push')}
            </Button>
          )}
        </>
      }
    >
      <section class="ops-target-summary" aria-label={t('Push targets')}>
        <div class="ops-target-heading">{t('Push targets')}</div>
        {checked.length === 0 ? (
          <>
            <div class="ui-secondary">{t('No push targets selected.')}</div>
            {repos.length === 1 && <div class="ui-mono">{repos[0].root}</div>}
          </>
        ) : (
          <ul class="ops-target-list ops-target-list-scroll">
            {checked.map((repo) => (
              <li class="ops-push-destination" key={repo.root}>
                <span class="ui-mono">{repo.root}</span>
                <span class="ui-mono ops-push-ref">
                  {repo.source} → {repo.remote}/{repo.target}
                </span>
              </li>
            ))}
          </ul>
        )}
      </section>
      <div class="push-body">
        <div class="push-left" tabIndex={0} ref={leftRef} onKeyDown={onKey}>
          {rows.map((row) => {
            const sel = multiSel.has(row.key);
            if (!row.commit) {
              const r = row.repo;
              return (
                <div
                  key={row.key}
                  class={`push-row ${sel ? 'selected' : ''}`}
                  style={{ fontWeight: 600 }}
                  onMouseDown={(e) => select(row.key, e)}
                >
                  {multi && (
                    <input
                      type="checkbox"
                      class="tree-check"
                      checked={r.checked}
                      aria-label={t('Include {0} in push', repoLabel(r))}
                      onMouseDown={(e) => e.stopPropagation()}
                      onKeyDown={(e) => {
                        if (e.key === ' ') e.stopPropagation();
                      }}
                      onChange={() => toggleRepo(r)}
                    />
                  )}
                  {multi && (
                    <span title={r.root} style={{ fontWeight: 600 }}>
                      {repoLabel(r)}:
                    </span>
                  )}
                  <span class="push-target" style={{ fontWeight: 'normal' }}>
                    <span>{r.source}</span>
                    <span class="ui-secondary">&nbsp;→&nbsp;</span>
                    {r.problem ? (
                      <span class="error-text">{r.problem}</span>
                    ) : editing?.root === r.root && editing.what === 'target' ? (
                      <TargetEditor
                        initial={r.target}
                        options={r.remoteBranches[r.remote] ?? []}
                        onDone={(v) => (v && v !== r.target ? void changeTarget(r, r.remote, v) : setEditing(null))}
                      />
                    ) : (
                      <>
                        <span
                          class="editable"
                          onMouseDown={(e) => e.stopPropagation()}
                          onClick={(e) => {
                            if (r.remotes.length < 2) return;
                            showMenu(
                              r.remotes.map((rem) => ({
                                label: rem,
                                checked: rem === r.remote,
                                action: () => void changeTarget(r, rem, r.target),
                              })),
                              anchorBelow(e.currentTarget as Element),
                            );
                          }}
                        >
                          {r.remote}
                        </span>
                        <span>&nbsp;:&nbsp;</span>
                        <span
                          class="editable"
                          onMouseDown={(e) => e.stopPropagation()}
                          onClick={() => setEditing({ root: r.root, what: 'target' })}
                        >
                          {r.target}
                        </span>
                        {r.previewPending && <span class="ui-secondary">{t('Loading…')}</span>}
                        {r.previewError && <span class="error-text">{r.previewError}</span>}
                        {r.isNew && (
                          <span class="push-tag" style={{ marginLeft: '6px' }}>
                            {r.hasUpstream ? t('New') : t('New & Upstream')}
                          </span>
                        )}
                      </>
                    )}
                  </span>
                </div>
              );
            }
            const c = row.commit;
            return (
              <div
                key={row.key}
                class={`push-row ${sel ? 'selected' : ''}`}
                style={{ paddingLeft: '22px' }}
                onMouseDown={(e) => select(row.key, e)}
                data-tip={`${c.hash.slice(0, 8)} ${c.author} ${formatDate(c.date)}\n\n${c.body ?? c.subject}`}
              >
                <Icon name="vcs/commit" />
                <span class="subject">{c.subject}</span>
                <span class="meta">{c.author}</span>
                <span class="meta" style={{ width: '110px', textAlign: 'right' }}>
                  {formatDate(c.date)}
                </span>
              </div>
            );
          })}
          {!blocked && totalCommits === 0 && repos.every((r) => !r.isNew) && (
            <div class="empty-text">{t('No commits to push. Everything is up to date.')}</div>
          )}
        </div>
        <div class="push-right">
          {multi && previewRepos.length > 0 && (
            <section class="push-preview-scope" aria-label={t('Preview')}>
              <div class="ops-target-heading">{t('Preview')}</div>
              <ul class="ops-target-list">
                {previewRepos.map((r) => (
                  <li key={r.root} title={r.root}>
                    <span class="ui-mono">{repoLabel(r)}</span>
                    {!checkedRoots.has(r.root) && <span class="ui-secondary">{t('Not selected for push')}</span>}
                  </li>
                ))}
              </ul>
            </section>
          )}
          <div class="ui-toolbar" style={{ minHeight: '30px', borderBottom: '1px solid var(--border-subtle)' }}>
            <span class="ui-secondary">
              {changes.length ? (changes.length === 1 ? t('1 file') : t('{0} files', changes.length)) : ''}
            </span>
            <span class="spacer" />
            <button
              class="action-button"
              data-tip={t('Show Diff')}
              data-shortcut="Ctrl+D"
              disabled={fileSel.size === 0}
              onClick={() => openDiff()}
            >
              <Icon name="vcs/diff" />
            </button>
          </div>
          {loadingChanges && changes.length === 0 ? (
            <div class="empty-text">{t('Loading…')}</div>
          ) : (
            <Tree
              nodes={fileNodes}
              expanded={expanded}
              onExpandedChange={setExpanded}
              selection={fileSel}
              onSelectionChange={(s) => setFileSel(s)}
              onOpen={(n) => {
                const ch = n.data as PushChange | undefined;
                if (ch) showDiff(ch);
              }}
              emptyText={multiSel.size ? t('No differences') : t('No commits selected')}
            />
          )}
          {detailsCommit && (
            <div class="details-pane">
              <div style={{ fontWeight: 600, marginBottom: '6px' }}>{detailsCommit.subject}</div>
              {detailsCommit.body && detailsCommit.body !== detailsCommit.subject && (
                <div style={{ marginBottom: '6px' }}>{detailsCommit.body.split('\n').slice(1).join('\n').trim()}</div>
              )}
              <div class="ui-secondary">
                <span class="ui-mono">{detailsCommit.hash.slice(0, 8)}</span>{' '}
                {t(
                  '{0} on {1}',
                  detailsCommit.authorEmail
                    ? `${detailsCommit.author} <${detailsCommit.authorEmail}>`
                    : detailsCommit.author,
                  formatDate(detailsCommit.date),
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </DialogFrame>
  );

  function select(key: string, e: MouseEvent) {
    if (e.ctrlKey || e.metaKey) {
      const next = new Set(multiSel);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      setMultiSel(next);
    } else if (e.shiftKey) {
      const a = rows.findIndex((r) => r.key === selected);
      const b = rows.findIndex((r) => r.key === key);
      setMultiSel(new Set(rows.slice(Math.min(a, b), Math.max(a, b) + 1).map((r) => r.key)));
    } else {
      setMultiSel(new Set([key]));
      setSelected(key);
    }
  }

  function showDiff(ch: PushChange) {
    const { pushPreview, ...change } = ch;
    void commands
      .dialogRebaseShowDiff(dialogId, { change, hash: ch.hash, pushPreview })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }

  function openDiff() {
    for (const k of fileSel) {
      let found: TreeNode | undefined;
      walkTree(fileNodes, (n) => n.key === k && (found = n));
      const ch = found?.data as PushChange | undefined;
      if (ch) showDiff(ch);
    }
  }
});

function TargetEditor({
  initial,
  options,
  onDone,
}: {
  initial: string;
  options: string[];
  onDone: (v: string | undefined) => void;
}) {
  const [v, setV] = useState(initial);
  const ref = useRef<HTMLInputElement>(null);
  // Escape is intercepted by <DialogFrame> in the capture phase; claim it here to cancel the inline editor only.
  useEscClaim(true, () => {
    onDone(undefined);
    return true;
  });
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  return (
    <>
      <input
        ref={ref}
        value={v}
        list="push-target-options"
        spellcheck={false}
        onInput={(e) => setV((e.currentTarget as HTMLInputElement).value)}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            e.stopPropagation();
            onDone(v.trim());
          } else if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            onDone(undefined);
          }
        }}
        onBlur={() => onDone(v.trim())}
      />
      <datalist id="push-target-options">
        {options.map((o) => (
          <option value={o} key={o} />
        ))}
      </datalist>
    </>
  );
}

type PushChange = Change & { hash: string; pushPreview: PushPreviewGeneration };

function buildTree(changes: Change[]): TreeNode[] {
  return buildDirectoryTree(
    changes as PushChange[],
    (c) => ({
      key: `file:${c.root}:${c.pushPreview.target}:${c.pushPreview.selection}:${c.hash}:${c.path}`,
      label: c.path.slice(c.path.lastIndexOf('/') + 1),
      text: c.path,
      icon: fileIconName(c.path),
      labelClass: `st-${c.status === '?' ? 'A' : c.status}`,
      hint: c.oldPath ? t('renamed from {0}', c.oldPath) : undefined,
      data: c,
    }),
    'push:',
  );
}
