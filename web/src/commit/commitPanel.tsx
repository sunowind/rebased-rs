// The commit message panel of the Commit sidebar: Amend checkbox with the commit to amend, commit
// message history, the message editor and the Commit / Commit and Push… buttons with options.
// Migrated from vendor vs-idea-gittool src/webview/commit/commitPanel.tsx (P2-C): the AI commit
// message generator (sparkle button, aiGenerate call, aiStart/aiProgress/aiEnd events) is removed
// per docs/PLAN.md §1.2, and the state comes from the typed `commands.*` contract.

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { ActionButton, Button, Checkbox } from '../lib/components';
import { Icon } from '../lib/icons';
import { formatHint, shortcutKey } from '../lib/keys';
import { t } from '../lib/l10n';
import { anchorBelow, type MenuEntry, showMenu, showPopup } from '../lib/menu';
import { commands, fire, persist, persisted } from '../lib/rpc';
import type { CommitIdentity, CommitOptionsState, CommitViewState } from '../types/bindings';
import { changeKey } from './changesTree';

interface AmendCandidate {
  hash: string;
  subject: string;
  author: string;
  date: number | null;
  root: string;
}

export interface CommitPanelProps {
  state: CommitViewState;
  activeRoot?: string;
  included: Set<string>;
  savingSelection?: boolean;
  /** Increments (from a "Commit File…" action) check exactly the given files and focus the editor. */
  commitTrigger: number;
  /** Increments focus the message editor (shell "Commit" action / Ctrl+K in the changes tree). */
  focusToken?: number;
  /** Draft message restored by <CommitSidebar> from the `ready` result (persisted in the backend store). */
  draft?: string;
  /** Notified when the user picks a commit to amend; lets the shell select it in the Log. */
  onSelectCommit?: (root: string, hash: string) => void;
  /** Hands the Commit / Commit and Push action to the parent, so ⌘⏎ also works from the changes tree. */
  onCommitApi?: (api: CommitPanelApi) => void;
}

/** Imperative surface of <CommitPanel /> for the surrounding tab. */
export interface CommitPanelApi {
  /** Runs Commit, or Commit and Push… when `push` is set (same guards as the buttons). */
  commit: (push: boolean) => void;
  focusMessage: () => void;
}

/** A held K can move focus from the tree to the editor. Never turn the repeat into a commit. */
export function commitShortcut(e: KeyboardEvent, source: 'tree' | 'editor') {
  if (!e.ctrlKey && !e.metaKey) return;
  const enter = e.key === 'Enter';
  if (!enter && shortcutKey(e) !== 'k') return;
  if (
    e.defaultPrevented ||
    e.isComposing ||
    e.keyCode === 229 ||
    e.repeat ||
    (e.ctrlKey && e.metaKey) ||
    (e.shiftKey && e.altKey) ||
    document.querySelector('.modal-backdrop, .palette-backdrop, .ui-popup')
  )
    return 'blocked';
  if (enter) return e.altKey || e.shiftKey ? 'blocked' : 'commit';
  // In the tree Shift+K with Ctrl/Cmd still belongs to the shell's Push shortcut.
  if (source === 'tree') return e.shiftKey || e.altKey ? undefined : 'focus';
  return e.shiftKey || e.altKey ? 'push' : 'commit';
}

// Commit options are shared by every repository. Keep only in-flight work at
// WebView scope: both switching roots and hiding the sidebar unmount the panel.
let optionWrite: Promise<void> | undefined;
type OptionListener = (failed: boolean) => void;
const optionListeners = new Set<OptionListener>();

function enqueueOptions(patch: Partial<CommitOptionsState>, owner: OptionListener) {
  const pending = (optionWrite ?? Promise.resolve())
    .then(() => commands.commitSetOptions(patch))
    .then(
      () => undefined,
      () => {
        // Busy is shared; an old popup's failed edit does not belong to its successor.
        if (optionListeners.has(owner)) owner(true);
      },
    );
  optionWrite = pending;
  for (const listener of optionListeners) listener(false);
  void pending.then(() => {
    if (optionWrite !== pending) return;
    optionWrite = undefined;
    for (const listener of optionListeners) listener(false);
  });
}

/**
 * The commit message panel of the Commit tool window: Amend checkbox with the commit to amend,
 * commit message history, the message editor and the Commit / Commit and Push… buttons with options.
 */
export function CommitPanel({
  state,
  activeRoot,
  included,
  savingSelection,
  commitTrigger,
  focusToken,
  draft,
  onSelectCommit,
  onCommitApi,
}: CommitPanelProps) {
  const messageKey = activeRoot ? `message:${activeRoot}` : 'message';
  const [message, setMessage] = useState<string>(() => {
    const saved = persisted<string | undefined>(messageKey, undefined, 'commit');
    if (saved !== undefined) return saved;
    // Only one repository can inherit the old workspace-wide draft.
    if (activeRoot && persisted('draftMigrated', false, 'commit')) return '';
    return persisted<string | undefined>('message', undefined, 'commit') ?? draft ?? '';
  });
  useLayoutEffect(() => {
    if (!activeRoot) return;
    persist(messageKey, message, 'commit');
    persist('draftMigrated', true, 'commit');
  }, [messageKey]);
  const messageRef = useRef(message);
  const [amend, setAmend] = useState(false);
  const [amendTarget, setAmendTarget] = useState<AmendCandidate & { expectedHead: string; expectedBranch?: string }>();
  const [loadingAmend, setLoadingAmend] = useState(false);
  const [error, setError] = useState<string | undefined>();
  const [submission, setSubmission] = useState<'commit' | 'push' | null>(null);
  const busy = submission !== null;
  const [savingOptions, setSavingOptions] = useState(Boolean(optionWrite));
  const syncOptions = useCallback((failed: boolean) => {
    setSavingOptions(Boolean(optionWrite));
    if (failed) setError(t('Could not save commit options. Reopen them to review.'));
  }, []);
  useLayoutEffect(() => {
    optionListeners.add(syncOptions);
    return () => {
      optionListeners.delete(syncOptions);
    };
  }, [syncOptions]);
  const [retry, setRetry] = useState<{ snapshot: string; push: boolean; token: string }>();
  // Identity / signing configuration of the open repositories (shown above the editor).
  const [identity, setIdentity] = useState<CommitIdentity>();
  const repoKey = state.repos.map((r) => r.root).join('\n');
  const changes = [...state.changelists.flatMap((list) => list.changes), ...state.unversioned, ...state.conflicts];
  const selectedRoots = [
    ...new Set(changes.filter((change) => included.has(changeKey(change))).map((change) => change.root)),
  ];
  const amendRoot =
    selectedRoots.length > 1
      ? undefined
      : (selectedRoots[0] ?? activeRoot ?? (state.repos.length === 1 ? state.repos[0].root : undefined));
  const amendRepo = state.repos.find((r) => r.root === amendRoot && (!activeRoot || r.root === activeRoot));
  const amendDisabled = busy || !amendRepo?.headHash || amendRepo.operation !== 'none';
  const amendScope = JSON.stringify([
    activeRoot,
    amendRoot,
    amendRepo?.headHash,
    amendRepo?.branch,
    amendRepo?.operation,
  ]);
  const previewScope = useRef<string>();
  const previewVisible = useRef(false);
  const menuRequest = useRef(0);
  const closeMenu = useRef<() => void>();
  const identityRoot =
    amendTarget?.root ??
    (selectedRoots.length === 1
      ? selectedRoots[0]
      : selectedRoots.length > 1
        ? undefined
        : (activeRoot ?? state.repos[0]?.root));
  // Guards against a second commit before `busy` re-renders (e.g. a shell shortcut handled here too).
  const committing = useRef(false);
  const draftBeforeAmend = useRef('');
  const amendRequestGen = useRef(0);
  const textRef = useRef<HTMLTextAreaElement>(null);
  const saveTimer = useRef<number>();

  const updateMessage = (m: string, preview = false) => {
    previewVisible.current = preview;
    messageRef.current = m;
    setMessage(m);
    setError(undefined);
    setRetry(undefined);
    // The asynchronous preview is not a new user draft. Switching tabs or
    // roots must leave the previously typed text available on return.
    if (preview) return;
    persist(messageKey, m, 'commit');
    clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => fire(commands.commitSaveDraft({ message: m })), 500);
  };

  // A previous repository’s identity must not survive a failed lookup.
  useEffect(() => {
    let cancelled = false;
    setIdentity(undefined);
    if (!identityRoot) return;
    commands
      .commitIdentity({ root: identityRoot })
      .then((i) => {
        if (!cancelled) setIdentity(i);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [repoKey, identityRoot]);

  useEffect(() => {
    if (commitTrigger) textRef.current?.focus();
  }, [commitTrigger]);
  // The editor is deliberately not focused on mount: the sidebar opens on the changes tree, and stealing the
  // focus there makes the tree shortcuts (⌘⏎, ⌘D, …) look broken until the user clicks.
  useEffect(() => {
    if (focusToken) textRef.current?.focus();
  }, [focusToken]);
  useLayoutEffect(
    () => () => {
      ++amendRequestGen.current;
      clearTimeout(saveTimer.current);
    },
    [],
  );

  // A menu lives outside the sidebar's DOM; retire only this panel's own popup.
  useLayoutEffect(
    () => () => {
      ++menuRequest.current;
      closeMenu.current?.();
    },
    [amendScope],
  );

  const cancelPreview = (reason: string) => {
    ++amendRequestGen.current;
    setLoadingAmend(false);
    setAmend(false);
    setAmendTarget(undefined);
    if (previewVisible.current) updateMessage(draftBeforeAmend.current);
    setError(reason);
  };

  useLayoutEffect(() => {
    if (amend && !busy && previewScope.current !== amendScope) {
      cancelPreview(t('Repository changed. Choose the commit to amend again.'));
    }
  }, [amend, busy, amendScope]);

  const toggleAmend = async (value: boolean, candidate?: AmendCandidate) => {
    if (busy || (value && amendDisabled)) return;
    ++menuRequest.current;
    const gen = ++amendRequestGen.current;
    if (!value) {
      setLoadingAmend(false);
      setAmend(false);
      setAmendTarget(undefined);
      updateMessage(draftBeforeAmend.current);
      return;
    }
    if (!amendRepo?.headHash || (candidate && candidate.root !== amendRepo.root)) return;
    const target = candidate ?? { root: amendRepo.root, hash: amendRepo.headHash, subject: '', author: '', date: null };
    const currentMessage = messageRef.current;
    if (!previewVisible.current) draftBeforeAmend.current = currentMessage;
    previewScope.current = amendScope;
    setAmend(true);
    setLoadingAmend(true);
    try {
      const msg = await commands.commitAmendMessage({ root: target.root, hash: target.hash });
      if (gen !== amendRequestGen.current) return;
      setAmendTarget({ ...target, expectedHead: amendRepo.headHash, expectedBranch: amendRepo.branch ?? undefined });
      if (messageRef.current === currentMessage) updateMessage(msg, true);
      if (target.hash !== amendRepo.headHash) onSelectCommit?.(target.root, target.hash);
    } catch {
      if (gen !== amendRequestGen.current) return;
      cancelPreview(t('Could not load the commit message. Choose the commit again.'));
    } finally {
      if (gen === amendRequestGen.current) setLoadingAmend(false);
    }
  };

  // The skip-hooks offer belongs to the rejected request, not a later selection, draft or HEAD.
  const snapshot = () =>
    JSON.stringify([
      activeRoot,
      state.repos.map((r) => [r.root, r.branch, r.headHash, r.operation]),
      [...included],
      message,
      amend,
      amendTarget?.root,
      amendTarget?.hash,
      state.options,
    ]);
  const canRetry = retry && retry.snapshot === snapshot();
  useEffect(() => {
    if (retry && !canRetry) {
      setRetry(undefined);
      setError(t('Commit details changed. Review and commit again with hooks enabled.'));
    }
  }, [retry, canRetry]);

  const doCommit = async (push: boolean, noVerify = false) => {
    if (
      committing.current ||
      savingSelection ||
      optionWrite ||
      loadingAmend ||
      (noVerify && (!canRetry || retry?.push !== push))
    )
      return;
    if (
      amend &&
      (!amendTarget ||
        amendDisabled ||
        amendTarget.root !== amendRoot ||
        amendTarget.expectedHead !== amendRepo?.headHash ||
        amendTarget.expectedBranch !== (amendRepo?.branch ?? undefined))
    ) {
      setError(t('Repository changed. Choose the commit to amend again.'));
      return;
    }
    committing.current = true;
    setRetry(undefined);
    setSubmission(push ? 'push' : 'commit');
    const submittedMessage = message;
    const submittedSnapshot = snapshot();
    try {
      const r = await commands.commitCommit({
        message,
        amend,
        amendHash: amendTarget?.hash,
        amendRoot: amendTarget?.root,
        ...(amendTarget && {
          expectedAmendHead: amendTarget.expectedHead,
          expectedAmendBranch: amendTarget.expectedBranch,
        }),
        push,
        noVerify,
        ...(noVerify && retry ? { retryToken: retry.token } : {}),
        keys: [...included],
      });
      if (r.ok) {
        setAmend(false);
        setAmendTarget(undefined);
        draftBeforeAmend.current = '';
        if (messageRef.current === submittedMessage) updateMessage('');
      } else {
        if (r.hookFailed && !noVerify && r.retryToken)
          setRetry({ snapshot: submittedSnapshot, push, token: r.retryToken });
        if (r.error) setError(t(r.error));
      }
    } catch {
      // Error notification is shown by the host.
    } finally {
      committing.current = false;
      setSubmission(null);
    }
  };

  // Keep the latest handler in a ref: the parent gets a stable api and never calls a stale closure.
  const commitRef = useRef<(push: boolean) => void>(() => undefined);
  commitRef.current = (push) => void doCommit(push);
  useEffect(() => {
    onCommitApi?.({ commit: (push) => commitRef.current(push), focusMessage: () => textRef.current?.focus() });
  }, [onCommitApi]);

  const showHistory = (anchor: Element) => {
    ++menuRequest.current;
    const history = state.messageHistory;
    const entries: MenuEntry[] = history.length
      ? history.map((m) => ({
          label: m.split('\n')[0],
          hint: m.includes('\n') ? '…' : undefined,
          action: () => updateMessage(m),
        }))
      : [{ label: t('No messages'), disabled: true }];
    closeMenu.current = showMenu(entries, anchorBelow(anchor), {
      title: t('Commit Message History'),
      class: 'history-popup',
    });
  };

  const chooseAmendTarget = async (anchor: Element) => {
    if (amendDisabled || !amendRepo) return;
    const request = ++menuRequest.current;
    const list = await commands.commitAmendCandidates().catch(() => undefined);
    if (request !== menuRequest.current || !anchor.isConnected) return;
    if (!list) {
      setError(t('Could not load commits. Try again.'));
      return;
    }
    const entries: MenuEntry[] = list
      .filter((c) => c.root === amendRepo.root)
      .map((c) => ({
        label: c.subject,
        hint: `${c.root} · ${c.hash.slice(0, 8)} ${c.author}`,
        checked: amend && amendTarget?.hash === c.hash && amendTarget.root === c.root,
        action: () => {
          if (request === menuRequest.current) void toggleAmend(true, c);
        },
      }));
    closeMenu.current = showMenu(
      entries.length ? entries : [{ label: t('No commits'), disabled: true }],
      anchorBelow(anchor),
      { title: t('Commit to Amend') },
    );
  };

  const saveOptions = (patch: Partial<CommitOptionsState>) => {
    setRetry(undefined);
    enqueueOptions(patch, syncOptions);
  };

  const showOptions = (anchor: Element, opener = anchor as HTMLElement) => {
    const request = ++menuRequest.current;
    // IntelliJ opens the options above the gear. The gear sits in the last row of the panel and, with the Git
    // Console open, a popup hanging below would cover the button bar and the message editor.
    const r = anchor.getBoundingClientRect();
    closeMenu.current = showPopup(
      (close) => <OptionsPopup options={state.options} root={identityRoot} save={saveOptions} close={close} />,
      { x: r.right, y: r.bottom, alignRight: true, flipHeight: r.height },
      {
        class: 'options-container',
        onClose: () => {
          if (request === menuRequest.current && opener.isConnected && document.activeElement === document.body)
            opener.focus();
        },
      },
    );
  };

  const onKeyDown = (e: KeyboardEvent) => {
    const ctrl = e.ctrlKey || e.metaKey;
    const key = shortcutKey(e);
    const action = commitShortcut(e, 'editor');
    if (action) {
      // The shell also listens for K. Preserve IME handling but never bubble a commit chord.
      e.stopPropagation();
      if (!e.isComposing && e.keyCode !== 229) e.preventDefault();
      if (action === 'commit' || action === 'push') void doCommit(action === 'push');
    } else if (ctrl && key === 'o') {
      // ⌘O would otherwise reach the shell and open a repository.
      e.stopPropagation();
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
      e.preventDefault();
      if (
        busy ||
        e.altKey ||
        e.shiftKey ||
        (e.ctrlKey && e.metaKey) ||
        e.repeat ||
        document.querySelector('.modal-backdrop, .palette-backdrop, .ui-popup')
      )
        return;
      const gear = (e.currentTarget as HTMLElement).querySelector<HTMLButtonElement>('.commit-buttons .action-button');
      if (gear && !gear.disabled) showOptions(gear, e.target as HTMLElement);
    } else if (e.altKey && (key === 'm' || key === 'h')) {
      if (
        ctrl ||
        e.shiftKey ||
        e.repeat ||
        e.isComposing ||
        e.keyCode === 229 ||
        e.defaultPrevented ||
        document.querySelector('.modal-backdrop, .palette-backdrop, .ui-popup')
      )
        return;
      e.preventDefault();
      e.stopPropagation();
      if (key === 'm') void toggleAmend(!amend);
      else if (textRef.current) showHistory(textRef.current);
    }
  };

  const commitLabel = amend ? t('Amend Commit') : t('Commit');
  const commitAndPushLabel = amend ? t('Amend Commit and Push…') : t('Commit and Push…');
  const checkedLabel =
    included.size === 0
      ? amend
        ? t('Amend message only')
        : t('No files checked')
      : included.size === 1
        ? t('1 file checked')
        : t('{0} files checked', included.size);
  const scopeRepo = state.repos.find((repo) => repo.root === (selectedRoots[0] ?? activeRoot ?? amendRoot));
  const scopeLabel =
    selectedRoots.length > 1
      ? t('{0} repositories', selectedRoots.length)
      : scopeRepo
        ? [scopeRepo.name, scopeRepo.branch].filter(Boolean).join(' / ')
        : '';
  const commitActionLabel = submission === 'commit' ? t('Committing…') : commitLabel;
  const pushActionLabel = submission === 'push' ? t('Committing and pushing…') : commitAndPushLabel;
  const amendLabel = amendTarget
    ? `${amendRepo?.name ?? amendTarget.root} · ${amendRepo?.branch ?? 'HEAD'} · ${amendTarget.hash.slice(0, 8)}${amendTarget.subject ? ` · ${amendTarget.subject}` : ''}`
    : t('last commit');

  // Effective identity of the next commit: the Author option wins over the configured `user.name`. A missing
  // `user.name` / `user.email` is warned about here instead of failing the commit.
  const authorOverride = state.options.author.trim();
  const configuredName = [identity?.name, identity?.email ? `<${identity.email}>` : '']
    .filter(Boolean)
    .join(' ')
    .trim();
  const authorConfigured = Boolean(authorOverride || configuredName);
  const authorLabel = authorOverride || configuredName || t('Git identity not configured');
  // `gpg.format` (`openpgp` / `ssh` / `x509`) — the tooltip names the format and the tail of the signing key.
  const signingFormat = identity?.gpgFormat === 'ssh' ? 'SSH' : identity?.gpgFormat === 'x509' ? 'X.509' : 'GPG';
  const signingKeyTail = identity?.signingKey ? identity.signingKey.slice(-8) : '';
  const signingTip = !identity?.signingEnabled
    ? t('Commit signing is off (commit.gpgsign) — the commit will be unsigned')
    : signingKeyTail
      ? t('Commits are signed with {0} (key …{1})', signingFormat, signingKeyTail)
      : t('Commits are signed with {0}', signingFormat);

  return (
    <div class="commit-panel" onKeyDown={onKeyDown}>
      <div class="amend-row">
        <Checkbox
          checked={amend}
          disabled={busy || (!amend && amendDisabled)}
          onChange={(v) => void toggleAmend(v)}
          label={t('Amend')}
          tip={formatHint(t('Merge this commit with the previous one (Alt+M)'))}
        />
        <button
          type="button"
          class={`amend-target ${amendDisabled ? 'disabled' : ''}`}
          data-tip={t('Choose the commit to amend')}
          aria-label={t('Choose the commit to amend')}
          disabled={amendDisabled}
          onClick={(e) => void chooseAmendTarget(e.currentTarget as Element)}
        >
          <span class="amend-target-label">{amendLabel}</span>
          <Icon name="general/chevronDown" size={14} />
        </button>
        <ActionButton
          icon="general/history"
          tip={t('Commit Message History')}
          shortcut="Alt+H"
          onClick={(e) => showHistory(e.currentTarget as Element)}
        />
      </div>
      {state.repos.length > 0 && (
        <div class="identity-row">
          <span
            class={`identity-author ${authorConfigured ? '' : 'identity-unknown'}`}
            data-tip={
              authorOverride
                ? t(
                    'The Author option overrides the configured Git identity ({0} <{1}>)',
                    identity?.name ?? '',
                    identity?.email ?? '',
                  )
                : t('Author of the next commit (user.name / user.email)')
            }
          >
            {authorLabel}
          </span>
          {authorOverride && <span class="identity-override">{t('override')}</span>}
          <span class={`identity-sign ${identity?.signingEnabled ? 'on' : 'off'}`} data-tip={signingTip}>
            {identity?.signingEnabled ? t('Signed') : t('Unsigned')}
          </span>
        </div>
      )}
      <div class="message-box">
        <textarea
          ref={textRef}
          class={`text-area ${error ? 'error' : ''}`}
          placeholder={t('Commit Message')}
          aria-label={t('Commit Message')}
          aria-invalid={error ? true : undefined}
          spellcheck={false}
          value={message}
          onInput={(e) => updateMessage((e.currentTarget as HTMLTextAreaElement).value)}
        />
      </div>
      {error && (
        <div class="message-error" role="alert">
          <div class="message-error-text">{error}</div>
          {retry && canRetry && (
            <Button
              onClick={() => void doCommit(retry.push, true)}
              disabled={busy || savingOptions || savingSelection}
              tip={t('Retry the commit without running Git hooks (--no-verify)')}
            >
              <span class="btn-label">{t('Skip Hooks & Retry (--no-verify)')}</span>
            </Button>
          )}
        </div>
      )}
      <div class="commit-scope">
        <span>{checkedLabel}</span>
        {scopeLabel && (
          <span class="commit-scope-target" data-tip={scopeLabel}>
            {scopeLabel}
          </span>
        )}
      </div>
      <div class="commit-buttons" aria-busy={busy}>
        <Button
          primary
          onClick={() => doCommit(false)}
          disabled={busy || loadingAmend || savingOptions || savingSelection}
          tip={commitActionLabel}
          shortcut="Ctrl+Enter"
        >
          <span class="btn-label">{commitActionLabel}</span>
        </Button>
        <Button
          onClick={() => doCommit(true)}
          disabled={busy || loadingAmend || savingOptions || savingSelection}
          tip={pushActionLabel}
          shortcut="Ctrl+Shift+K"
        >
          <span class="btn-label">{pushActionLabel}</span>
        </Button>
        <ActionButton
          icon="general/settings"
          tip={t('Show Commit Options')}
          shortcut="Ctrl+O"
          disabled={busy}
          onClick={(e) => showOptions(e.currentTarget as Element)}
        />
      </div>
    </div>
  );
}

function OptionsPopup({
  options,
  root,
  save,
  close,
}: {
  options: CommitOptionsState;
  root?: string;
  save: (patch: Partial<CommitOptionsState>) => void;
  close: () => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    input.current?.focus();
  }, []);
  const [o, setO] = useState(options);
  const [defaultAuthor, setDefaultAuthor] = useState('');
  useEffect(() => {
    if (!root) return;
    let cancelled = false;
    commands
      .commitIdentity({ root })
      .then(({ name, email }) => {
        if (!cancelled) setDefaultAuthor([name, email ? `<${email}>` : ''].filter(Boolean).join(' '));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [root]);
  const update = (p: Partial<CommitOptionsState>) => {
    const next = { ...o, ...p };
    setO(next);
    save(p);
  };
  return (
    <div
      class="options-popup"
      onKeyDown={(e) => {
        if (e.key !== 'Enter') return;
        e.stopPropagation();
        if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
        e.preventDefault();
        if (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !e.repeat) close();
      }}
    >
      <div class="section">{t('Git options shared across repositories')}</div>
      <div class="row">
        <label for="commit-author">{t('Author:')}</label>
        <input
          ref={input}
          id="commit-author"
          name="commit-author"
          class="text-field"
          placeholder={defaultAuthor}
          autocomplete="off"
          spellcheck={false}
          value={o.author}
          onInput={(e) => update({ author: (e.currentTarget as HTMLInputElement).value })}
        />
      </div>
      <Checkbox
        checked={o.signOff}
        onChange={(v) => update({ signOff: v })}
        label={t('Sign-off commit')}
        tip={t('Adds the following line at the end of the commit message:\nSigned-off-by: {0}', defaultAuthor)}
      />
      <Checkbox
        checked={o.extraMoveCommit}
        onChange={(v) => update({ extraMoveCommit: v })}
        label={t('Create extra commit with file movements')}
      />
    </div>
  );
}
