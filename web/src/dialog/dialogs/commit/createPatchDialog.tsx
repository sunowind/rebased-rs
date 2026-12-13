import { useRef, useState } from 'preact/hooks';
import { Button, Checkbox, Radio } from '../../../lib/components';
import { Icon } from '../../../lib/icons';
import { t } from '../../../lib/l10n';
import type { Change } from '../../../types/bindings';
import { DialogFrame, Group, Row } from '../../frame';
import { commands } from '../../../lib/rpc';
import { registerDialog } from '../../registry';
import { ChangesSelector } from './changesSelector';

export interface CreatePatchProps {
  files: (Change & { key: string })[];
  selected: string[];
  path: string;
  basePath: string;
  toClipboard: boolean;
  reverse: boolean;
  encoding: string;
  groupByDirectory: boolean;
  /** Title of the file tree root ("Changes", the shelf or commit name). */
  rootLabel?: string;
  /** Shelf exports use stored sections; paths and direction cannot be changed. */
  shelfScope?: boolean;
}

const ENCODINGS: [string, string][] = [
  ['utf8', 'UTF-8'],
  ['ascii', 'US-ASCII'],
];

/**
 * Create Patch (IntelliJ CreatePatchCommitExecutor): the changes to include, then "Patch File Settings":
 * To file / To clipboard, Base path, Reverse patch, Encoding.
 */
registerDialog<CreatePatchProps>('commit.createPatch', ({ props, submit, cancel, dialogId }) => {
  const [included, setIncluded] = useState(new Set(props.selected));
  const [toClipboard, setToClipboard] = useState(props.toClipboard);
  const [file, setFile] = useState(props.path);
  const [basePath, setBasePath] = useState(props.basePath);
  const [reverse, setReverse] = useState(props.reverse);
  const [encoding, setEncoding] = useState(props.encoding === 'ascii' ? 'ascii' : 'utf8');
  const [error, setError] = useState<string>();
  const shelfSubmitting = useRef(false);
  const [busy, setBusy] = useState(false);
  const canOk = !busy && included.size > 0 && (props.shelfScope || toClipboard || !!file.trim());
  const cancelPatch = () => {
    if (!shelfSubmitting.current) cancel();
  };
  const ok = async () => {
    if (!canOk || shelfSubmitting.current) return;
    const keys = [...included];
    if (props.shelfScope) {
      shelfSubmitting.current = true;
      setBusy(true);
      try {
        setError(await submit({ keys, toClipboard, encoding }));
      } finally {
        shelfSubmitting.current = false;
        setBusy(false);
      }
      return;
    }
    setError(await submit({ keys, toClipboard, path: file.trim(), basePath: basePath.trim(), reverse, encoding }));
  };
  const keyOf = (c: Change) => (c as Change & { key: string }).key;
  return (
    <DialogFrame
      title={t('Create Patch')}
      width={680}
      height={640}
      resizable
      onCancel={cancelPatch}
      onOk={ok}
      okDisabled={!canOk}
      error={error}
      buttons={
        <>
          <Button disabled={busy} onClick={cancelPatch}>
            {t('Cancel')}
          </Button>
          <Button primary disabled={!canOk} onClick={ok}>
            {t('Create Patch')}
          </Button>
        </>
      }
    >
      <ChangesSelector
        files={props.files}
        included={included}
        onIncludedChange={setIncluded}
        groupByDirectory={props.groupByDirectory}
        keyOf={keyOf}
        rootLabel={props.rootLabel}
      />
      <Group title={t('Patch File Settings')}>
        <div class="wide-labels" style={{ display: 'flex', flexDirection: 'column', gap: '2px' }}>
          <Row
            label={
              <Radio
                name="target"
                checked={!toClipboard}
                onChange={() => setToClipboard(false)}
                label={t('To file:')}
              />
            }
          >
            {!props.shelfScope && (
              <>
                <input
                  class="text-field"
                  value={file}
                  disabled={toClipboard}
                  spellcheck={false}
                  onInput={(e) => setFile((e.currentTarget as HTMLInputElement).value)}
                />
                <button
                  class="action-button"
                  data-tip={t('Save Patch to')}
                  disabled={toClipboard}
                  onClick={async () => {
                    const p = (await commands.dialogCreatePatchBrowseFile(dialogId, { path: file })) as unknown as
                      | string
                      | null;
                    if (p) setFile(p);
                  }}
                >
                  <Icon name="inline/browse" />
                </button>
              </>
            )}
          </Row>
          <Row
            label={
              <Radio
                name="target"
                checked={toClipboard}
                onChange={() => setToClipboard(true)}
                label={t('To clipboard')}
              />
            }
          >
            <span />
          </Row>
          {!props.shelfScope && (
            <>
              <Row label={t('Base path:')}>
                <input
                  class="text-field"
                  value={basePath}
                  spellcheck={false}
                  onInput={(e) => setBasePath((e.currentTarget as HTMLInputElement).value)}
                />
                <button
                  class="action-button"
                  data-tip={t('Select Base Directory for Patch')}
                  onClick={async () => {
                    const p = (await commands.dialogCreatePatchBrowseDir(dialogId)) as unknown as string | null;
                    if (p) setBasePath(p);
                  }}
                >
                  <Icon name="inline/browse" />
                </button>
              </Row>
              <Row label="">
                <Checkbox checked={reverse} onChange={setReverse} label={t('Reverse patch')} />
              </Row>
            </>
          )}
          <Row label={t('Encoding:')}>
            <select
              class="combo"
              style={{ flex: 'none', minWidth: '160px' }}
              value={encoding}
              onChange={(e) => setEncoding((e.currentTarget as HTMLSelectElement).value)}
            >
              {ENCODINGS.map(([v, l]) => (
                <option value={v} key={v}>
                  {l}
                </option>
              ))}
            </select>
          </Row>
        </div>
      </Group>
    </DialogFrame>
  );
});
