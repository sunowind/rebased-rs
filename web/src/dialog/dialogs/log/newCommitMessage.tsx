import { useState } from 'preact/hooks';
import { Button } from '../../../lib/components';
import { t } from '../../../lib/l10n';
import { DialogFrame } from '../../frame';
import { registerDialog } from '../../registry';

export interface NewCommitMessageProps {
  /** Text above the editor, e.g. "Changes extracted from commit abc12345 by author". */
  label: string;
  message: string;
  okText?: string;
  shelfRename?: boolean;
  squash?: boolean;
  extract?: boolean;
  details?: string;
}

/** GitNewCommitMessageActionDialog: commit message editor used by "Extract Selected Changes to Separate Commit…". */
registerDialog<NewCommitMessageProps>('log.newCommitMessage', ({ props, submit, cancel }) => {
  const [message, setMessage] = useState(props.message);
  const [error, setError] = useState<string>();
  const review = props.squash ? 'Squash Commits' : props.extract ? 'Extract Selected Changes' : undefined;
  const ok = async () => {
    if (!message.trim()) return;
    const e = await submit(review ? { button: review, message } : { message });
    if (e !== undefined) setError(e || undefined);
  };
  return (
    <DialogFrame
      title={
        props.squash
          ? t('Squash Commits…')
          : props.shelfRename
            ? t('Rename Shelved Changelist')
            : t('New Commit Message')
      }
      width={600}
      onCancel={cancel}
      onOk={review ? cancel : ok}
      error={error}
      buttons={
        <>
          <Button primary={!!review} onClick={cancel}>
            {t('Cancel')}
          </Button>
          <Button primary={!review} onClick={ok} disabled={!message.trim()}>
            {props.squash ? t('Squash Commits…') : props.shelfRename ? t('Rename') : (props.okText ?? t('OK'))}
          </Button>
        </>
      }
    >
      {props.label && <div style={{ padding: '2px 0 4px' }}>{props.label}</div>}
      {review && props.details && (
        <pre
          class="ui-mono ui-secondary"
          style={{ whiteSpace: 'pre-wrap', maxHeight: '150px', overflow: 'auto', userSelect: 'text' }}
        >
          {props.details}
        </pre>
      )}
      <textarea
        class="text-area ui-mono"
        rows={12}
        autofocus
        spellcheck={false}
        value={message}
        onInput={(e) => {
          setMessage((e.currentTarget as HTMLTextAreaElement).value);
          setError(undefined);
        }}
        style={{ width: '100%', minHeight: '220px' }}
      />
    </DialogFrame>
  );
});
