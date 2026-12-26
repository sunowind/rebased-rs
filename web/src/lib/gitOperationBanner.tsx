import { useId, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { commands, fire } from './rpc';
import { t } from './l10n';
import type { CommitRepoInfo } from '../types/bindings';

/** "Continue …" / "Abort …" links of the operation banner. */
const OPERATION_ACTIONS: Record<string, { continue: string; abort: string }> = {
  rebase: { continue: t('Continue Rebase'), abort: t('Abort Rebase') },
  merge: { continue: t('Continue Merge'), abort: t('Abort Merge') },
  'cherry-pick': { continue: t('Continue Cherry-Pick'), abort: t('Abort Cherry-Pick') },
  revert: { continue: t('Continue Revert'), abort: t('Abort Revert') },
  am: { continue: t('Continue Apply'), abort: t('Abort Apply') },
  bisect: { continue: t('Continue Bisect'), abort: t('Abort Bisect') },
};

type Action = 'abort' | 'continue' | 'skip';
type BannerTarget = Pick<CommitRepoInfo, 'root' | 'operation' | 'rebaseAbortToken'>;
interface Props {
  repo: BannerTarget;
  text: string;
  conflicts?: boolean;
  logCommand?: (id: string, params: object) => Promise<unknown>;
}

// Both banner surfaces bind the action to the displayed operation. The parent keys this
// component by step so an in-flight confirmation never migrates to a refreshed target.
export function GitOperationBanner({ repo, text, conflicts, logCommand }: Props) {
  const [confirming, setConfirming] = useState<'skip' | 'abort'>();
  const [pending, setPending] = useState(false);
  const submitting = useRef(false);
  const warningId = useId();
  const cancel = useRef<HTMLButtonElement>(null);
  const abort = useRef<HTMLButtonElement>(null);
  const skip = useRef<HTMLButtonElement>(null);
  const rebase = repo.operation === 'rebase';
  const unverifiable = rebase && !repo.rebaseAbortToken;
  const labels = OPERATION_ACTIONS[repo.operation];
  useLayoutEffect(() => {
    if (!confirming) return;
    const trigger = confirming === 'skip' ? skip : abort;
    cancel.current?.focus();
    return () => trigger.current?.focus();
  }, [confirming]);

  const submit = (action: Action) => {
    if (unverifiable || submitting.current) return;
    submitting.current = true;
    setPending(true);
    setConfirming(undefined);
    const target = { root: repo.root, expectedOperation: repo.operation, rebaseAbortToken: repo.rebaseAbortToken };
    const id = { continue: 'continueOperation', skip: 'skipCommit', abort: 'abortOperation' }[action];
    const request = logCommand
      ? logCommand('ideagittool.' + id, target)
      : commands.commitOperation({ action, ...target });
    fire(
      request.finally(() => {
        submitting.current = false;
        setPending(false);
      }),
    );
  };
  const blocked = pending || unverifiable;
  if (!confirming) {
    return (
      <div class={logCommand ? 'ui-banner warning' : 'ui-banner operation-banner'}>
        <span>{text}</span>
        <span class="spacer" />
        {conflicts ? (
          <button
            type="button"
            class="ui-link"
            disabled={pending}
            onClick={() => fire(commands.commitResolveConflicts({ root: repo.root }))}
          >
            {t('Resolve…')}
          </button>
        ) : (
          repo.operation !== 'bisect' && (
            <button type="button" class="ui-link" disabled={blocked} onClick={() => submit('continue')}>
              {logCommand ? t('Continue') : labels.continue}
            </button>
          )
        )}
        {(rebase || (!logCommand && (repo.operation === 'cherry-pick' || repo.operation === 'revert'))) && (
          <button
            ref={skip}
            type="button"
            class="ui-link"
            disabled={blocked}
            onClick={rebase ? () => setConfirming('skip') : () => submit('skip')}
          >
            {logCommand ? t('Skip') : t('Skip Commit')}
          </button>
        )}
        {(!logCommand || repo.operation !== 'bisect') && (
          <button
            ref={abort}
            type="button"
            class="ui-link"
            disabled={blocked}
            onClick={rebase ? () => setConfirming('abort') : () => submit('abort')}
          >
            {logCommand ? t('Abort') : labels.abort}
          </button>
        )}
        {unverifiable && <span role="status">{t('Cannot verify this rebase. Refresh before proceeding.')}</span>}
      </div>
    );
  }
  const skipping = confirming === 'skip';
  return (
    <div
      class="ui-banner warning operation-banner"
      role="alertdialog"
      aria-label={skipping ? t('Skip Commit') : labels.abort}
      aria-describedby={warningId}
      onKeyDown={(e) => {
        if (e.key !== 'Escape') return;
        e.preventDefault();
        e.stopPropagation();
        setConfirming(undefined);
      }}
    >
      <span id={warningId} class="commit-abort-warning">
        {skipping
          ? t('Drop the current commit from the rebase in {0}? Local changes may be lost.', repo.root)
          : t('{0} in {1}? Local changes may be lost.', labels.abort, repo.root)}
      </span>
      <button ref={cancel} type="button" class="ui-link" onClick={() => setConfirming(undefined)}>
        {t('Cancel')}
      </button>
      <button type="button" class="ui-link" onClick={() => submit(confirming)}>
        {skipping ? t('Skip') : t('Abort')}
      </button>
    </div>
  );
}
