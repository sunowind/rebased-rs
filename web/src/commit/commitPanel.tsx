// The commit message panel of the Commit sidebar: Amend checkbox with the commit to amend, commit
// message history, the message editor and the Commit / Commit and Push… buttons with options.
// Migrated from vendor vs-idea-gittool src/webview/commit/commitPanel.tsx (P2-C): the AI commit
// message generator (sparkle button, aiGenerate call, aiStart/aiProgress/aiEnd events) is removed
// per docs/PLAN.md §1.2, and the state comes from the typed `commands.*` contract.

import { useEffect, useRef, useState } from 'preact/hooks';
import { ActionButton, Button, Checkbox } from '../lib/components';
import { Icon } from '../lib/icons';
import { formatHint, shortcutKey } from '../lib/keys';
import { t } from '../lib/l10n';
import { anchorBelow, MenuEntry, showMenu, showPopup } from '../lib/menu';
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
  if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat ||
      (e.ctrlKey && e.metaKey) || (e.shiftKey && e.altKey) ||
      document.querySelector('.modal-backdrop, .palette-backdrop, .popup')) return 'blocked';
  if (enter) return e.altKey || e.shiftKey ? 'blocked' : 'commit';
  // In the tree Shift+K with Ctrl/Cmd still belongs to the shell's Push shortcut.
  if (source === 'tree') return e.shiftKey || e.altKey ? undefined : 'focus';
  return e.shiftKey || e.altKey ? 'push' : 'commit';
}

/**
 * The commit message panel of the Commit tool window: Amend checkbox with the commit to amend,
 * commit message history, the message editor and the Commit / Commit and Push… buttons with options.
 */
export function CommitPanel({ state, activeRoot, included, commitTrigger, focusToken, draft, onSelectCommit, onCommitApi }: CommitPanelProps) {
  const messageKey = activeRoot ? `message:${activeRoot}` : 'message';
  const [message, setMessage] = useState<string>(() => {
    const saved = persisted<string | undefined>(messageKey, undefined, 'commit');
    if (saved !== undefined) return saved;
    // Only one repository can inherit the old workspace-wide draft.
    if (activeRoot && persisted('draftMigrated', false, 'commit')) return '';
    return persisted<string | undefined>('message', undefined, 'commit') ?? draft ?? '';
  });
  useEffect(() => {
    if (!activeRoot) return;
    persist(messageKey, message, 'commit');
    persist('draftMigrated', true, 'commit');
  }, [messageKey]);
  const messageRef = useRef(message);
  const [amend, setAmend] = useState(false);
  const [amendTarget, setAmendTarget] = useState<AmendCandidate | undefined>();
  const [error, setError] = useState<string | undefined>();
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState<{ snapshot: string; push: boolean; token: string }>();
  // Identity / signing configuration of the open repositories (shown above the editor).
  const [identity, setIdentity] = useState<CommitIdentity>();
  const repoKey = state.repos.map(r => r.root).join('\n');
  const changes = [...state.changelists.flatMap(list => list.changes), ...state.unversioned, ...state.conflicts];
  const selectedRoots = [...new Set(changes.filter(change => included.has(changeKey(change))).map(change => change.root))];
  const identityRoot = amendTarget?.root ?? (selectedRoots.length === 1 ? selectedRoots[0] : selectedRoots.length > 1 ? undefined : activeRoot ?? state.repos[0]?.root);
  // Guards against a second commit before `busy` re-renders (e.g. a shell shortcut handled here too).
  const committing = useRef(false);
  const draftBeforeAmend = useRef('');
  const amendRequestGen = useRef(0);
  const textRef = useRef<HTMLTextAreaElement>(null);
  const saveTimer = useRef<number>();

  const updateMessage = (m: string) => {
    messageRef.current = m;
    setMessage(m);
    setError(undefined);
    setRetry(undefined);
    persist(messageKey, m, 'commit');
    clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => fire(commands.commitSaveDraft({ message: m })), 500);
  };

  // The effective `user.name <email>` / signing configuration comes from the backend (first repository) and is
  // refreshed whenever the set of open repositories changes.
  useEffect(() => {
    let cancelled = false;
    if (!identityRoot) {
      setIdentity(undefined);
      return;
    }
    commands.commitIdentity({ root: identityRoot })
      .then(i => { if (!cancelled) setIdentity(i); })
      .catch(() => undefined);
    return () => { cancelled = true; };
  }, [repoKey, identityRoot]);

  useEffect(() => {
    if (commitTrigger) textRef.current?.focus();
  }, [commitTrigger]);
  // The editor is deliberately not focused on mount: the sidebar opens on the changes tree, and stealing the
  // focus there makes the tree shortcuts (⌘⏎, ⌘D, …) look broken until the user clicks.
  useEffect(() => {
    if (focusToken) textRef.current?.focus();
  }, [focusToken]);
  useEffect(() => () => {
    ++amendRequestGen.current;
    clearTimeout(saveTimer.current);
  }, []);

  const toggleAmend = async (value: boolean, target?: AmendCandidate) => {
    const gen = ++amendRequestGen.current;
    if (value) {
      if (!target) {
        const root = selectedRoots.length === 1 ? selectedRoots[0] : selectedRoots.length === 0 ? (activeRoot ?? (state.repos.length === 1 ? state.repos[0].root : undefined)) : undefined;
        const repo = state.repos.find(r => r.root === root);
        if (!repo?.headHash) {
          setError('Select one repository to amend');
          return;
        }
        target = { root: repo.root, hash: repo.headHash, subject: '', author: '', date: null };
      }
      if (!amend) draftBeforeAmend.current = message;
      setAmend(true);
      setAmendTarget(target);
      const currentMessage = messageRef.current;
      const msg = await commands.commitAmendMessage({ root: target?.root, hash: target?.hash }).catch(() => '');
      if (gen === amendRequestGen.current && messageRef.current === currentMessage) updateMessage(msg);
    } else {
      setAmend(false);
      setAmendTarget(undefined);
      updateMessage(draftBeforeAmend.current);
    }
  };

  // The skip-hooks offer belongs to the rejected request, not a later selection, draft or HEAD.
  const snapshot = () => JSON.stringify([
    activeRoot, state.repos.map(r => [r.root, r.branch, r.headHash, r.operation]),
    [...included], message, amend, amendTarget?.root, amendTarget?.hash, state.options,
  ]);
  const canRetry = retry && retry.snapshot === snapshot();
  useEffect(() => {
    if (retry && !canRetry) {
      setRetry(undefined);
      setError(t('Commit details changed. Review and commit again with hooks enabled.'));
    }
  }, [retry, canRetry]);

  const doCommit = async (push: boolean, noVerify = false) => {
    if (committing.current || (noVerify && (!canRetry || retry?.push !== push))) return;
    committing.current = true;
    setRetry(undefined);
    setBusy(true);
    const submittedMessage = message;
    const submittedSnapshot = snapshot();
    try {
      const r = await commands.commitCommit({
        message,
        amend,
        amendHash: amendTarget?.hash,
        amendRoot: amendTarget?.root,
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
        if (r.hookFailed && !noVerify && r.retryToken) setRetry({ snapshot: submittedSnapshot, push, token: r.retryToken });
        if (r.error) setError(t(r.error));
      }
    } catch {
      // Error notification is shown by the host.
    } finally {
      committing.current = false;
      setBusy(false);
    }
  };

  // Keep the latest handler in a ref: the parent gets a stable api and never calls a stale closure.
  const commitRef = useRef<(push: boolean) => void>(() => undefined);
  commitRef.current = push => void doCommit(push);
  useEffect(() => {
    onCommitApi?.({ commit: push => commitRef.current(push), focusMessage: () => textRef.current?.focus() });
  }, [onCommitApi]);

  const showHistory = (anchor: Element) => {
    const history = state.messageHistory;
    const entries: MenuEntry[] = history.length
      ? history.map(m => ({ label: m.split('\n')[0], hint: m.includes('\n') ? '…' : undefined, action: () => updateMessage(m) }))
      : [{ label: t('No messages'), disabled: true }];
    showMenu(entries, anchorBelow(anchor), { title: t('Commit Message History'), class: 'history-popup' });
  };

  const chooseAmendTarget = async (anchor: Element) => {
    const list = await commands.commitAmendCandidates().catch(() => [] as AmendCandidate[]);
    const entries: MenuEntry[] = list.filter(c => !activeRoot || c.root === activeRoot).map((c, i) => ({
      label: c.subject,
      hint: `${c.root} · ${c.hash.slice(0, 8)} ${c.author}`,
      checked: amend && (amendTarget ? amendTarget.hash === c.hash && amendTarget.root === c.root : i === 0),
      action: () => {
        if (i !== 0) onSelectCommit?.(c.root, c.hash);
        void toggleAmend(true, c);
      },
    }));
    showMenu(entries.length ? entries : [{ label: t('No commits'), disabled: true }], anchorBelow(anchor), { title: t('Commit to Amend') });
  };

  const showOptions = (anchor: Element) => {
    // IntelliJ opens the options above the gear. The gear sits in the last row of the panel and, with the Git
    // Console open, a popup hanging below would cover the button bar and the message editor.
    const r = anchor.getBoundingClientRect();
    showPopup(close => <OptionsPopup options={state.options} close={close} />, { x: r.right, y: r.bottom, alignRight: true, flipHeight: r.height }, { class: 'options-container' });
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
      e.preventDefault();
      e.stopPropagation();
      const gear = document.querySelector('.commit-buttons .action-button');
      if (gear) showOptions(gear);
    } else if (e.altKey && key === 'm') {
      e.preventDefault();
      void toggleAmend(!amend);
    } else if (e.altKey && key === 'h') {
      // History is on ⌥H: ⌘M is Minimize on macOS and must not be swallowed by the editor.
      e.preventDefault();
      if (textRef.current) showHistory(textRef.current);
    }
  };

  const merging = state.repos.some(r => r.operation === 'merge');
  const commitLabel = amend ? t('Amend Commit') : t('Commit');
  const commitAndPushLabel = amend ? t('Amend Commit and Push…') : t('Commit and Push…');
  const amendRepo = state.repos.find(repo => repo.root === amendTarget?.root);
  const amendLabel = amendTarget ? `${amendRepo?.name ?? amendTarget.root} · ${amendRepo?.branch ?? 'HEAD'} · ${amendTarget.hash.slice(0, 8)}${amendTarget.subject ? ` · ${amendTarget.subject}` : ''}` : t('last commit');
  const emptyRepo = state.repos.length > 0 && state.repos.every(r => !r.headHash);
  const amendDisabled = emptyRepo || merging;

  // Effective identity of the next commit: the Author option wins over the configured `user.name`. A missing
  // `user.name` / `user.email` is warned about here instead of failing the commit.
  const authorOverride = state.options.author.trim();
  const configuredName = [identity?.name, identity?.email ? `<${identity.email}>` : ''].filter(Boolean).join(' ').trim();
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
        <Checkbox checked={amend} disabled={amendDisabled} onChange={v => void toggleAmend(v)} label={t('Amend')} tip={formatHint(t('Merge this commit with the previous one (Alt+M)'))} />
        <button
          type="button"
          class={`amend-target ${amendDisabled ? 'disabled' : ''}`}
          data-tip={t('Choose the commit to amend')}
          aria-label={t('Choose the commit to amend')}
          disabled={amendDisabled}
          onClick={e => void chooseAmendTarget(e.currentTarget as Element)}
        >
          <span class="amend-target-label">{amendLabel}</span>
          <Icon name="general/chevronDown" size={14} />
        </button>
        <ActionButton icon="general/history" tip={t('Commit Message History')} shortcut="Alt+H" onClick={e => showHistory(e.currentTarget as Element)} />
      </div>
      {state.repos.length > 0 && (
        <div class="identity-row">
          <span
            class={`identity-author ${authorConfigured ? '' : 'identity-unknown'}`}
            data-tip={authorOverride ? t('The Author option overrides the configured Git identity ({0} <{1}>)', identity?.name ?? '', identity?.email ?? '') : t('Author of the next commit (user.name / user.email)')}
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
          onInput={e => updateMessage((e.currentTarget as HTMLTextAreaElement).value)}
        />
      </div>
      {error && (
        <div class="message-error" role="alert">
          <div class="message-error-text">{error}</div>
          {retry && canRetry && (
            <Button
              onClick={() => void doCommit(retry.push, true)}
              disabled={busy}
              tip={t('Retry the commit without running Git hooks (--no-verify)')}
            >
              <span class="btn-label">{t('Skip Hooks & Retry (--no-verify)')}</span>
            </Button>
          )}
        </div>
      )}
      <div class="commit-buttons">
        <Button primary onClick={() => doCommit(false)} disabled={busy} tip={commitLabel} shortcut="Ctrl+Enter">
          <span class="btn-label">{commitLabel}</span>
        </Button>
        <Button onClick={() => doCommit(true)} disabled={busy} tip={commitAndPushLabel} shortcut="Ctrl+Shift+K">
          <span class="btn-label">{commitAndPushLabel}</span>
        </Button>
        {/* The gear doubles as the busy indicator: a separate spinner slot would squeeze the labels of a 260px panel. */}
        <ActionButton icon="general/settings" tip={t('Show Commit Options')} shortcut="Ctrl+O" busy={busy} onClick={e => showOptions(e.currentTarget as Element)} />
      </div>
    </div>
  );
}

function OptionsPopup({ options, close }: { options: CommitOptionsState; close: () => void }) {
  const [o, setO] = useState(options);
  const [defaultAuthor, setDefaultAuthor] = useState('');
  useEffect(() => {
    commands.commitDefaultAuthor()
      .then(setDefaultAuthor)
      .catch(() => undefined);
  }, []);
  const update = (p: Partial<CommitOptionsState>) => {
    const next = { ...o, ...p };
    setO(next);
    fire(commands.commitSetOptions(p));
  };
  return (
    <div class="options-popup" onKeyDown={e => e.key === 'Enter' && close()}>
      <div class="section">Git</div>
      <div class="row">
        <label for="commit-author">{t('Author:')}</label>
        <input
          id="commit-author"
          name="commit-author"
          class="text-field"
          placeholder={defaultAuthor}
          autocomplete="off"
          spellcheck={false}
          value={o.author}
          onInput={e => update({ author: (e.currentTarget as HTMLInputElement).value })}
        />
      </div>
      <Checkbox checked={o.signOff} onChange={v => update({ signOff: v })} label={t('Sign-off commit')} tip={t('Adds the following line at the end of the commit message:\nSigned-off by: {0}', defaultAuthor)} />
      <Checkbox checked={o.extraMoveCommit} onChange={v => update({ extraMoveCommit: v })} label={t('Create extra commit with file movements')} />
    </div>
  );
}
