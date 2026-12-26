import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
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

function RootRows({
  repos,
  root,
  setRoot,
  disabled,
}: {
  repos: RepoChoice[];
  root: string;
  setRoot: (r: string) => void;
  disabled?: boolean;
}) {
  const repo = repos.find((r) => r.root === root);
  return (
    <>
      <Row label={t('Git root:')}>
        <select
          class="combo"
          aria-label={t('Git root:')}
          title={root}
          value={root}
          onChange={(e) => setRoot((e.currentTarget as HTMLSelectElement).value)}
          disabled={disabled || repos.length < 2}
        >
          {repos.map((r) => (
            <option value={r.root} key={r.root}>
              {r.root}
            </option>
          ))}
        </select>
      </Row>
      <Row label={t('Current branch:')}>
        <span class="ui-mono dialog-scope-value">{repo?.branch ?? ''}</span>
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
          <input
            class="text-field"
            autofocus
            placeholder={t('Enter stash message here')}
            value={message}
            onInput={(e) => setMessage((e.currentTarget as HTMLInputElement).value)}
          />
        </Row>
        <Checkbox
          checked={keepIndex}
          onChange={setKeepIndex}
          label={t('Keep index')}
          tip={t('If this checkbox is selected, all changes already added to the index are left intact')}
        />
        <Checkbox
          checked={includeUntracked}
          onChange={setIncludeUntracked}
          label={t('Include untracked')}
          tip={t('If this checkbox is selected, all untracked files are also stashed')}
        />
      </div>
    </DialogFrame>
  );
});

/**
 * Unstash Changes (GitUnstashDialog): stash list with View / Drop / Clear, "As new branch", Pop stash, Reinstate index.
 * The OK button text is Apply Stash / Pop Stash / Branch. Reloads the stash list through the dialog's
 * typed `dialogStash*` commands and the `appDialogOpenEvent` refresh channel.
 */
registerDialog<{ repos: RepoChoice[]; root: string; hash?: string; stashes: Stash[] }>(
  'commit.unstash',
  ({ props, submit, cancel, dialogId }) => {
    const [root, setRoot] = useState(props.root);
    const [stashes, setStashes] = useState<Stash[]>(props.stashes);
    const [selected, setSelected] = useState<Stash | null | undefined>(() => {
      if (props.hash === undefined) return props.stashes[0];
      const matches = props.stashes.filter((s) => s.hash === props.hash);
      return matches.length === 1 ? matches[0] : null;
    });
    const [branch, setBranch] = useState('');
    const [pop, setPop] = useState(false);
    const [reinstate, setReinstate] = useState(false);
    const [error, setError] = useState<string>();

    // Invalidate rows immediately and accept only the latest root request,
    // even after A → B → A. An ordinal is only the row's current label.
    const generation = useRef(0);
    const currentRoot = useRef(props.root);
    const viewGeneration = useRef(0);
    const [loading, setLoading] = useState(false);
    const refresh = useCallback(async (request: Promise<unknown>, afterDelete = false) => {
      const token = ++generation.current;
      setStashes([]);
      setLoading(true);
      setError(undefined);
      try {
        const list = (await request) as Stash[];
        if (token !== generation.current) return;
        setStashes(list);
        setSelected((previous) => {
          if (previous === undefined) return list[0];
          const same =
            previous &&
            (list.find((s) => s.hash === previous.hash && s.ref === previous.ref) ??
              list.find((s) => s.hash === previous.hash));
          return same || (afterDelete ? list[0] : null);
        });
      } catch (err) {
        if (token === generation.current)
          setError(typeof err === 'object' && err && 'message' in err ? String(err.message) : String(err));
      } finally {
        if (token === generation.current) setLoading(false);
      }
    }, []);
    // Drop/Clear may renumber refs. A return to this root needs a fresh list
    // after the mutation settles, not a snapshot taken while it was pending.
    const deleting = useRef(new Map<string, Promise<unknown>>());
    const remove = async (request: Promise<unknown>) => {
      deleting.current.set(root, request);
      try {
        await refresh(request, true);
      } finally {
        deleting.current.delete(root);
      }
    };
    const reload = useCallback(() => {
      const r = currentRoot.current;
      const pending = deleting.current.get(r);
      const read = () => commands.dialogStashList(dialogId, { root: r });
      return refresh(pending ? pending.then(read, read) : read());
    }, [dialogId, refresh]);
    useEffect(
      () =>
        listenEvent(events.appDialogOpenEvent, (p) => {
          if (p.dialogId === dialogId) void reload();
        }),
      [dialogId, reload],
    );

    const submitLock = useRef(false);
    const [submitting, setSubmitting] = useState(false);
    const stash = submitting ? undefined : stashes.find((s) => s.ref === selected?.ref && s.hash === selected.hash);
    const view = async (row: Stash) => {
      if (submitLock.current || currentRoot.current !== root) return;
      const token = ++viewGeneration.current;
      const listToken = generation.current;
      setError(undefined);
      try {
        await commands.dialogStashView(dialogId, { root, hash: row.hash });
      } catch (err) {
        if (token === viewGeneration.current && listToken === generation.current && !submitLock.current) {
          setError(typeof err === 'object' && err && 'message' in err ? String(err.message) : String(err));
        }
      }
    };
    const buttonText = branch.trim() ? t('Branch') : pop ? t('Pop Stash') : t('Apply Stash');
    const ok = async () => {
      if (!stash || submitLock.current) return;
      ++viewGeneration.current;
      submitLock.current = true;
      setSubmitting(true);
      try {
        const name = branch.trim();
        setError(
          await submit({ root, ref: stash.hash, pop: !name && pop, reinstateIndex: !name && reinstate, branch: name }),
        );
      } finally {
        submitLock.current = false;
        setSubmitting(false);
      }
    };
    return (
      <DialogFrame
        title={t('Unstash Changes')}
        width={620}
        onCancel={() => {
          if (!submitLock.current) cancel();
        }}
        onOk={ok}
        okDisabled={!stash}
        error={error}
        buttons={
          <>
            <Button onClick={cancel} disabled={submitting}>
              {t('Cancel')}
            </Button>
            <Button primary disabled={!stash} onClick={ok}>
              {buttonText}
            </Button>
          </>
        }
      >
        <div class="wide-labels" style={{ display: 'contents' }}>
          <RootRows
            repos={props.repos}
            disabled={submitting}
            root={root}
            setRoot={(r) => {
              if (submitLock.current) return;
              currentRoot.current = r;
              setRoot(r);
              setSelected(undefined);
              void reload();
            }}
          />
          <Row label={t('Stashes:')} top>
            <div class="panel-box" style={{ flex: 1, height: '220px', overflow: 'auto' }} tabIndex={0}>
              <table class="ui-table">
                <tbody>
                  {stashes.map((s) => (
                    <tr
                      key={s.ref}
                      class={s.ref === selected?.ref && s.hash === selected.hash ? 'selected' : ''}
                      onMouseDown={() => {
                        if (!submitLock.current && currentRoot.current === root) {
                          ++viewGeneration.current;
                          setSelected(s);
                        }
                      }}
                      onDblClick={() => void view(s)}
                    >
                      <td class="ui-mono" style={{ width: '1%' }}>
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
              {!stashes.length && !error && <div class="empty-text">{loading ? t('Loading…') : t('No stashes')}</div>}
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: '6px', alignSelf: 'flex-start' }}>
              <Button disabled={!stash} tip={t('View selected stash')} onClick={() => stash && void view(stash)}>
                {t('View')}
              </Button>
              <Button
                disabled={!stash}
                tip={t('Delete selected stash')}
                onClick={() => stash && void remove(commands.dialogStashDrop(dialogId, { root, ref: stash.hash }))}
              >
                {t('Drop')}
              </Button>
              <Button
                disabled={submitting || !stashes.length}
                tip={t('Delete all stashes in the repository')}
                onClick={() => void remove(commands.dialogStashClear(dialogId, { root }))}
              >
                {t('Clear')}
              </Button>
            </div>
          </Row>
          <Row label={t('As new branch:')}>
            <input
              class="text-field"
              placeholder=""
              disabled={submitting}
              value={branch}
              onInput={(e) => setBranch((e.currentTarget as HTMLInputElement).value)}
            />
          </Row>
          <Checkbox
            checked={pop}
            onChange={setPop}
            label={t('Pop stash')}
            tip={t('If selected the stash is dropped after it is applied')}
            disabled={submitting || !!branch.trim()}
          />
          <Checkbox
            checked={reinstate}
            onChange={setReinstate}
            label={t('Reinstate index')}
            tip={t('Attempt to reinstate index as well as working tree changes')}
            disabled={submitting || !!branch.trim()}
          />
        </div>
      </DialogFrame>
    );
  },
);
