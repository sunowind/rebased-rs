import { useState } from 'preact/hooks';
import { Button } from '../../../lib/components';
import { t } from '../../../lib/l10n';
import { DialogFrame, Row } from '../../frame';
import { registerDialog } from '../../registry';

interface TrackedBranchProps {
  root: string;
  branch: string;
  current?: string | null;
  initial?: string | null;
  choices: { value: string; label: string }[];
}

registerDialog<TrackedBranchProps>('ops.trackedBranch', ({ props, submit, cancel }) => {
  const [upstream, setUpstream] = useState(props.initial ?? '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const canSubmit = !busy && upstream !== props.initial && props.choices.some((choice) => choice.value === upstream);
  const ok = async () => {
    if (!canSubmit) return;
    setBusy(true);
    try {
      setError(await submit({ upstream }));
    } finally {
      setBusy(false);
    }
  };

  return (
    <DialogFrame
      title={t('Tracked Branch…')}
      width={540}
      onCancel={cancel}
      onOk={ok}
      okDisabled={!canSubmit}
      error={error}
      buttons={
        <>
          <Button onClick={cancel} disabled={busy}>
            {t('Cancel')}
          </Button>
          <Button primary onClick={() => void ok()} disabled={!canSubmit}>
            {t('OK')}
          </Button>
        </>
      }
    >
      <Row label={t('Git root:')}>
        <span style={{ overflowWrap: 'anywhere' }}>{props.root}</span>
      </Row>
      <Row label={t('Branch')}>
        <span>{props.branch}</span>
      </Row>
      {props.current && (
        <Row label={t('Tracked Branch…')}>
          <span>{props.current}</span>
        </Row>
      )}
      <Row label={t('Remote')}>
        <select
          class="combo"
          aria-label={t('Select an upstream')}
          value={upstream}
          disabled={busy}
          onChange={(event) => setUpstream(event.currentTarget.value)}
        >
          <option value="" disabled>
            {t('Select an upstream')}
          </option>
          {props.choices.map((choice) => (
            <option value={choice.value} key={choice.value}>
              {choice.label}
            </option>
          ))}
        </select>
      </Row>
    </DialogFrame>
  );
});
