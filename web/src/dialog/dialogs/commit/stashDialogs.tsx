import { useCallback, useEffect, useState } from 'preact/hooks';
import { Button, Checkbox } from '../../../lib/components';
import { t } from '../../../lib/l10n';
import type { Stash } from '../../../types/bindings';
import { DialogFrame, Row } from '../../frame';
import { commands, events, listenEvent } from '../../../lib/rpc';
import { registerDialog } from '../../registry';

interface RepoChoice {
  root: string;
  name: string;
  branch?: string;
}

function RootRows({ repos, root, setRoot }: { repos: RepoChoice[]; root: string; setRoot: (r: string) => void }) {
  const repo = repos.find(r => r.root === root);
  return (
    <>
      <Row label={t('Git root:')}>
        <select class="combo" value={root} onChange={e => setRoot((e.currentTarget as HTMLSelectElement).value)} disabled={repos.length < 2}>
          {repos.map(r => (
            <option value={r.root} key={r.root}>
              {r.root}
            </option>
          ))}
        </select>
      </Row>
      <Row label={t('Current branch:')}>
        <span>{repo?.branch ?? ''}</span>
      </Row>
    </>
  );
}

/** Stash (GitStashDialog): Git root, current branch, message, Keep index, Include untracked; button Create Stash. */
registerDialog<{ repos: RepoChoice[]; root: string }>('commit.stash', ({ props, submit, cancel }) => {
  const [root, setRoot] = useState(props.root);
  const [message, setMessage] = useState('');
  const [keepIndex, setKeepIndex] = useState(false);
  const [includeUntracked, setIncludeUntracked] = useState(false);
  const ok = () => submit({ root, message, keepIndex, includeUntracked });
  return (
    <DialogFrame
      title={t('Stash')}
      width={520}
      onCancel={cancel}
      onOk={ok}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={ok}>
            {t('Create Stash')}
          </Button>
        </>
      }
    >
      <div class="wide-labels" style={{ display: 'contents' }}>
        <RootRows repos={props.repos} root={root} setRoot={setRoot} />
        <Row label={t('Message:')}>
          <input class="text-field" autofocus placeholder={t('Enter stash message here')} value={message} onInput={e => setMessage((e.currentTarget as HTMLInputElement).value)} />
        </Row>
        <Checkbox checked={keepIndex} onChange={setKeepIndex} label={t('Keep index')} tip={t('If this checkbox is selected, all changes already added to the index are left intact')} />
        <Checkbox checked={includeUntracked} onChange={setIncludeUntracked} label={t('Include untracked')} tip={t('If this checkbox is selected, all untracked files are also stashed')} />
      </div>
    </DialogFrame>
  );
});

/**
 * Unstash Changes (GitUnstashDialog): stash list with View / Drop / Clear, "As new branch", Pop stash, Reinstate index.
 * The OK button text is Apply Stash / Pop Stash / Branch. Reloads the stash list through the dialog's
 * typed `dialogStash*` commands and the `appDialogOpenEvent` refresh channel.
 */
registerDialog<{ repos: RepoChoice[]; root: string; ref?: string; stashes: Stash[] }>('commit.unstash', ({ props, submit, cancel, dialogId }) => {
  const [root, setRoot] = useState(props.root);
  const [stashes, setStashes] = useState<Stash[]>(props.stashes);
  const [selected, setSelected] = useState<string | undefined>(props.ref ?? props.stashes[0]?.ref);
  const [branch, setBranch] = useState('');
  const [pop, setPop] = useState(false);
  const [reinstate, setReinstate] = useState(false);
  const [error, setError] = useState<string>();

  const reload = useCallback(
    async (r = root) => {
      const list = (await commands.dialogStashList(dialogId, { root: r })) as unknown as Stash[];
      setStashes(list);
      if (!list.some(s => s.ref === selected)) setSelected(list[0]?.ref);
    },
    [dialogId, root, selected],
  );
  useEffect(() => listenEvent(events.appDialogOpenEvent, p => { if (p.dialogId === dialogId) void reload(); }), [dialogId, reload]);

  const stash = stashes.find(s => s.ref === selected);
  const buttonText = branch.trim() ? t('Branch') : pop ? t('Pop Stash') : t('Apply Stash');
  const ok = async () => {
    if (!stash) return;
    setError(await submit({ root, ref: stash.ref, pop, reinstateIndex: reinstate, branch }));
  };
  return (
    <DialogFrame
      title={t('Unstash Changes')}
      width={620}
      onCancel={cancel}
      onOk={ok}
      okDisabled={!stash}
      error={error}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary disabled={!stash} onClick={ok}>
            {buttonText}
          </Button>
        </>
      }
    >
      <div class="wide-labels" style={{ display: 'contents' }}>
        <RootRows
          repos={props.repos}
          root={root}
          setRoot={r => {
            setRoot(r);
            void reload(r);
          }}
        />
        <Row label={t('Stashes:')} top>
          <div class="panel-box" style={{ flex: 1, height: '220px', overflow: 'auto' }} tabIndex={0}>
            <table class="table">
              <tbody>
                {stashes.map(s => (
                  <tr key={s.ref} class={s.ref === selected ? 'selected' : ''} onMouseDown={() => setSelected(s.ref)} onDblClick={() => void commands.dialogStashView(dialogId, { root, hash: s.hash })}>
                    <td class="mono" style={{ width: '1%' }}>
                      {s.ref}
                    </td>
                    <td>
                      {s.branch ? `${t('On {0}:', s.branch)} ` : ''}
                      {s.message}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {!stashes.length && <div class="empty-text">{t('No stashes')}</div>}
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: '6px', alignSelf: 'flex-start' }}>
            <Button disabled={!stash} tip={t('View selected stash')} onClick={() => stash && void commands.dialogStashView(dialogId, { root, hash: stash.hash })}>
              {t('View')}
            </Button>
            <Button
              disabled={!stash}
              tip={t('Delete selected stash')}
              onClick={async () => stash && setStashes((await commands.dialogStashDrop(dialogId, { root, ref: stash.ref })) as unknown as Stash[])}
            >
              {t('Drop')}
            </Button>
            <Button disabled={!stashes.length} tip={t('Delete all stashes in the repository')} onClick={async () => setStashes((await commands.dialogStashClear(dialogId, { root })) as unknown as Stash[])}>
              {t('Clear')}
            </Button>
          </div>
        </Row>
        <Row label={t('As new branch:')}>
          <input class="text-field" placeholder="" value={branch} onInput={e => setBranch((e.currentTarget as HTMLInputElement).value)} />
        </Row>
        <Checkbox checked={pop} onChange={setPop} label={t('Pop stash')} tip={t('If selected the stash is dropped after it is applied')} disabled={!!branch.trim()} />
        <Checkbox checked={reinstate} onChange={setReinstate} label={t('Reinstate index')} tip={t('Attempt to reinstate index as well as working tree changes')} disabled={!!branch.trim()} />
      </div>
    </DialogFrame>
  );
});
