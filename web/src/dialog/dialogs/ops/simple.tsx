import type { ComponentChildren } from 'preact';
import { useMemo, useRef, useState } from 'preact/hooks';
import { Button, Checkbox, Radio } from '../../../lib/components';
import { FileIcon, Icon } from '../../../lib/icons';
import { t } from '../../../lib/l10n';
import { DialogFrame, Group, Row } from '../../frame';
import { registerDialog } from '../../registry';
import { ComboField, type ComboItem, formatDate } from './widgets';

function cap(s: string) {
  return s.charAt(0).toUpperCase() + s.slice(1);
}

/** A translated message with elements in its {0}, {1}, … placeholders. */
function rich(message: string, ...parts: ComponentChildren[]) {
  return message.split(/\{(\d+)\}/).map((s, i) => (i % 2 ? parts[+s] : s));
}

/** Display names of the operations of the Git Checkout Problem dialog: [title case, in a sentence]. */
const OPERATION_NAMES: Record<string, [string, string]> = {
  checkout: [t('Checkout'), t('checkout')],
  merge: [t('Merge'), t('merge')],
  rebase: [t('Rebase'), t('rebase')],
  'cherry-pick': [t('Cherry-pick'), t('cherry-pick')],
  revert: [t('Revert'), t('revert')],
};

// ------------------------------------------------------------------ Git Checkout Problem (GitSmartOperationDialog)

registerDialog<{ operation: string; files: string[]; untracked: boolean; root?: string; revision?: string }>(
  'ops.smartOperation',
  ({ props, submit, cancel }) => {
    const [Op, op] = OPERATION_NAMES[props.operation] ?? [cap(props.operation), props.operation];
    const [busy, setBusy] = useState(false);
    // `submit` starts the git operation on the host: guard it so a double click / repeated Enter cannot start it twice.
    const submitChoice = async (button: 'smart' | 'dont' | 'force') => {
      if (busy) return;
      setBusy(true);
      try {
        await submit({ button });
      } finally {
        setBusy(false);
      }
    };
    return (
      <DialogFrame
        title={t('Git {0} Problem', Op)}
        width={560}
        onCancel={cancel}
        onOk={() => void submitChoice('smart')}
        okDisabled={busy}
        buttons={
          <>
            <Button onClick={() => void submitChoice('dont')} disabled={busy}>
              {t("Don't {0}", Op)}
            </Button>
            {props.operation !== 'checkout' && props.operation !== 'merge' && props.operation !== 'rebase' && (
              <Button
                onClick={() => void submitChoice('force')}
                disabled={busy}
                tip={t('{0} and overwrite local changes', Op)}
              >
                {t('Force {0}', Op)}
              </Button>
            )}
            <Button
              primary
              onClick={() => void submitChoice('smart')}
              disabled={busy}
              tip={t('Stash local changes, {0}, unstash', op)}
            >
              {t('Smart {0}', Op)}
            </Button>
          </>
        }
      >
        {props.root && (
          <Row label={t('Repository:')}>
            <span class="ui-mono">{props.root}</span>
          </Row>
        )}
        {props.revision && (
          <Row label={t('Revision:')}>
            <span class="ui-mono" style={{ overflowWrap: 'anywhere' }}>
              {props.revision}
            </span>
          </Row>
        )}
        <div style={{ lineHeight: '20px', padding: '2px 0 6px' }}>
          {props.untracked
            ? t('The following untracked working tree files would be overwritten by {0}.', op)
            : t('Your local changes to the following files would be overwritten by {0}.', op)}
          <br />
          {props.operation === 'checkout' && (
            <>
              {t('Force checkout is unavailable because it can discard changes outside this list.')}
              <br />
            </>
          )}
          {t('Rebased can stash the changes, {0} and unstash them after that.', op)}
        </div>
        <div class="panel-box file-list">
          {props.files.map((f) => (
            <div class="tree-row" key={f}>
              <span class="chevron" />
              <FileIcon path={f} />
              <span class="label st-M">{f.slice(f.lastIndexOf('/') + 1)}</span>
              <span class="hint">{f.includes('/') ? f.slice(0, f.lastIndexOf('/')) : ''}</span>
            </div>
          ))}
        </div>
      </DialogFrame>
    );
  },
);

// ------------------------------------------------------------------ New branch / rename (GitNewBranchDialog)

export interface NewBranchProps {
  title: string;
  root?: string;
  okLabel: string;
  initial: string;
  mode: 'create' | 'rename';
  checkout?: boolean;
  showCheckout?: boolean;
  showOverwrite?: boolean;
  startHash?: string;
  overwriteTips?: Record<string, string>;
  /** Existing local branches, remote branches. */
  locals: string[];
  remotes: string[];
  /** Branch being renamed. */
  renaming?: string;
}

function validateBranchName(name: string, p: NewBranchProps, overwrite: boolean): string | undefined {
  if (!name.trim()) return t('Specify name for the new branch');
  if (name === 'HEAD') return t('HEAD is a reserved keyword');
  if (
    /(^|\/)\./.test(name) ||
    name.includes('..') ||
    /[\x00-\x20~^:?*[\\\x7f]/.test(name) ||
    name.endsWith('/') ||
    name.endsWith('.lock') ||
    name.endsWith('.') ||
    name.includes('@{') ||
    name.includes('//') ||
    name.startsWith('/') ||
    name.startsWith('-')
  )
    return t('Branch name {0} is not valid', name);
  if (name === p.renaming) return undefined;
  if (!overwrite && p.locals.includes(name)) return t('Branch name {0} already exists', name);
  if (p.remotes.includes(name)) return t('Branch name {0} conflicts with remote branch with the same name', name);
  if (p.locals.some((l) => l.startsWith(name + '/')))
    return t('Branch name {0} conflicts with local branch directory with the same name', name);
  return undefined;
}

registerDialog<NewBranchProps>('ops.newBranch', ({ props, submit, cancel }) => {
  const [name, setName] = useState(props.initial);
  const [checkout, setCheckout] = useState(props.checkout ?? true);
  const [overwrite, setOverwrite] = useState(false);
  const [touched, setTouched] = useState(false);
  const [hostError, setHostError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const exists = props.locals.includes(name) && name !== props.renaming;
  const error = validateBranchName(name, props, overwrite);
  const ok = async () => {
    if (busy) return;
    setTouched(true);
    if (error) return;
    setBusy(true);
    try {
      setHostError(await submit({ name, checkout, overwrite }));
    } finally {
      setBusy(false);
    }
  };
  return (
    <DialogFrame
      title={props.title}
      width={480}
      onCancel={cancel}
      onOk={ok}
      okDisabled={busy || (!!error && touched)}
      error={hostError}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={() => void ok()} disabled={busy || (!!error && (touched || !name))}>
            {props.okLabel}
          </Button>
        </>
      }
    >
      {props.root && (
        <Row label={t('Repository:')}>
          <span class="ui-mono">{props.root}</span>
        </Row>
      )}
      {props.startHash && (
        <span class="ui-mono" style={{ marginLeft: '124px' }}>
          {props.startHash}
        </span>
      )}
      <Row label={t('New branch name:')}>
        <input
          class={`text-field ${error && (touched || name !== props.initial) ? 'error' : ''}`}
          value={name}
          autofocus
          spellcheck={false}
          onFocus={(e) => (e.currentTarget as HTMLInputElement).select()}
          onInput={(e) => {
            setOverwrite(false);
            setName((e.currentTarget as HTMLInputElement).value.replace(/\s/g, '-'));
            setTouched(true);
          }}
        />
      </Row>
      {error && (touched || name !== props.initial) && (
        <div class="error-text" style={{ marginLeft: '124px', marginTop: '-2px' }}>
          {exists && props.showOverwrite ? t('Change the name or overwrite existing branch') : error}
        </div>
      )}
      {exists && props.showOverwrite && props.overwriteTips?.[name] && (
        <div class="ui-mono" style={{ marginLeft: '124px' }}>
          {props.overwriteTips[name]}
        </div>
      )}
      {(props.showCheckout || props.showOverwrite) && (
        <div style={{ display: 'flex', gap: '16px', marginLeft: '124px' }}>
          {props.showCheckout && <Checkbox checked={checkout} onChange={setCheckout} label={t('Checkout branch')} />}
          {props.showOverwrite && (
            <Checkbox
              checked={overwrite}
              onChange={setOverwrite}
              label={t('Overwrite existing branch')}
              disabled={!exists && !overwrite}
            />
          )}
        </div>
      )}
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Tag (GitTagDialog)

registerDialog<{
  root: string;
  repoName: string;
  currentBranch: string;
  commit?: string;
  tags: string[];
  tagObjects?: Record<string, string>;
}>('ops.tag', ({ props, submit, cancel }) => {
  const [name, setName] = useState('');
  const [force, setForce] = useState(false);
  const [commit, setCommit] = useState(props.commit ?? '');
  const [message, setMessage] = useState('');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string>();
  const exists = props.tags.includes(name);
  const ok = async () => {
    if (busy || !name || (exists && !force)) return;
    setBusy(true);
    try {
      setErr(await submit({ name, force, commit, message }));
    } finally {
      setBusy(false);
    }
  };
  return (
    <DialogFrame
      title={t('Tag')}
      width={520}
      onCancel={cancel}
      onOk={ok}
      okDisabled={busy}
      error={err}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={() => void ok()} disabled={busy || !name || (exists && !force)}>
            {t('Create Tag')}
          </Button>
        </>
      }
    >
      <Row label={t('Git root:')}>
        <span>{props.repoName}</span>
        <span class="ui-mono">{props.root}</span>
      </Row>
      <Row label={t('Current branch:')}>
        <span>{props.currentBranch}</span>
      </Row>
      <Row label={t('Tag name:')}>
        <input
          class={`text-field ${exists && !force ? 'error' : ''}`}
          value={name}
          autofocus
          spellcheck={false}
          onInput={(e) => {
            setForce(false);
            setName((e.currentTarget as HTMLInputElement).value.trim());
          }}
          data-tip={t('Enter the new tag name here.')}
        />
        <Checkbox
          disabled={!exists}
          checked={force}
          onChange={setForce}
          label={t('Force')}
          tip={t('Force creation of the tag even if another tag with such name already exists.')}
        />
      </Row>
      {exists && props.tagObjects?.[name] && (
        <div class="ui-mono" style={{ marginLeft: '98px' }}>
          {props.tagObjects[name]}
        </div>
      )}
      {exists && !force && (
        <div class="error-text" style={{ marginLeft: '98px' }}>
          {t('The tag with the same name exists.')}
        </div>
      )}
      <Row label={t('Commit:')}>
        <input
          class="text-field ui-mono"
          value={commit}
          placeholder="HEAD"
          spellcheck={false}
          onInput={(e) => {
            setForce(false);
            setCommit((e.currentTarget as HTMLInputElement).value);
          }}
          data-tip={t('Enter name of commit or object to tag or leave blank to use HEAD.')}
        />
      </Row>
      <Row label={t('Message:')} top>
        <textarea
          class="text-area ui-mono"
          rows={5}
          value={message}
          onInput={(e) => setMessage((e.currentTarget as HTMLTextAreaElement).value)}
          data-tip={t('If the message is not empty, an annotated tag is created.')}
        />
      </Row>
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Git Reset (GitNewResetDialog)

const RESET_MODES = [
  { id: 'soft', label: t('Soft'), desc: t("Files won't change, differences will be staged for commit.") },
  { id: 'mixed', label: t('Mixed'), desc: t("Files won't change, differences won't be staged.") },
  {
    id: 'hard',
    label: t('Hard'),
    desc: t('Files will be reverted to the state of the selected commit.\nWarning: any local changes will be lost.'),
  },
  {
    id: 'keep',
    label: t('Keep'),
    desc: t('Files will be reverted to the state of the selected commit,\nbut local changes will be kept intact.'),
  },
];

registerDialog<{
  commits: { hash: string; subject: string; author: string; repo: string }[];
  branch: string;
  mode?: string;
  editable?: boolean;
  root?: string;
}>('ops.reset', ({ props, submit, cancel }) => {
  const [mode, setMode] = useState(props.mode ?? 'mixed');
  const [target, setTarget] = useState(props.commits[0]?.hash ?? 'HEAD');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const ok = async () => {
    if (busy || !target.trim()) return;
    setBusy(true);
    try {
      setError(await submit({ mode, target: target.trim() }));
    } finally {
      setBusy(false);
    }
  };
  return (
    <DialogFrame
      title={t('Git Reset')}
      width={540}
      onCancel={cancel}
      onOk={ok}
      okDisabled={busy || !target.trim()}
      error={error}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={() => void ok()} disabled={busy || !target.trim()}>
            {mode === 'hard' ? t('Hard Reset') : t('Reset')}
          </Button>
        </>
      }
    >
      <div style={{ lineHeight: '20px', whiteSpace: 'pre-line' }}>
        {t(
          'This will reset the current branch head to the selected commit,\nand update the working tree and the index according to the selected mode:',
        )}
      </div>
      <dl class="ops-target-summary ops-target-fields">
        {props.root && (
          <>
            <dt>{t('Repository:')}</dt>
            <dd class="ui-mono">{props.root}</dd>
          </>
        )}
        <dt>{t('Current branch:')}</dt>
        <dd class="ui-mono">{props.branch}</dd>
        {!props.editable && (
          <>
            <dt>{t('To commit:')}</dt>
            <dd class="ui-mono">{target}</dd>
          </>
        )}
      </dl>
      {props.editable ? (
        <Row label={t('To commit:')}>
          <input
            class="text-field ui-mono"
            value={target}
            autofocus
            spellcheck={false}
            onInput={(e) => setTarget((e.currentTarget as HTMLInputElement).value)}
            onKeyDown={(e) => {
              // Editing a ref must not confirm a destructive reset with Enter.
              if (mode === 'hard' && e.key === 'Enter') e.stopPropagation();
            }}
          />
        </Row>
      ) : (
        props.commits.map((c) => (
          <div class="ui-secondary" key={c.hash} style={{ padding: '4px 0 2px', lineHeight: '18px' }}>
            <span class="ui-mono">{c.hash.slice(0, 8)}</span>{' '}
            {c.repo ? t('"{0}" by {1} in {2}', c.subject, c.author, c.repo) : t('"{0}" by {1}', c.subject, c.author)}
          </div>
        ))
      )}
      <div class="reset-modes">
        {RESET_MODES.map((m) => (
          <>
            <Radio name="mode" checked={mode === m.id} onChange={() => setMode(m.id)} label={m.label} />
            <div class="desc" style={{ whiteSpace: 'pre-line' }}>
              {m.desc}
            </div>
          </>
        ))}
      </div>
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Push Rejected (GitRejectedPushUpdateDialog)

registerDialog<{ root: string; branch: string; remote: string; target: string; hasMerges?: boolean }>(
  'ops.pushRejected',
  ({ props, submit, cancel }) => {
    const [remember, setRemember] = useState(false);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string>();
    const submitChoice = async (button: 'merge' | 'rebase') => {
      if (busy) return;
      setBusy(true);
      try {
        setError(await submit({ button, remember }));
      } finally {
        setBusy(false);
      }
    };
    return (
      <DialogFrame
        title={t('Push Rejected')}
        width={520}
        onCancel={cancel}
        onOk={() => void submitChoice(props.hasMerges ? 'merge' : 'rebase')}
        okDisabled={busy}
        error={error}
        buttons={
          <>
            <Button onClick={cancel}>{t('Cancel')}</Button>
            <Button primary={!!props.hasMerges} onClick={() => void submitChoice('merge')} disabled={busy}>
              {t('Merge')}
            </Button>
            <Button primary={!props.hasMerges} onClick={() => void submitChoice('rebase')} disabled={busy}>
              {props.hasMerges ? t('Rebase Anyway') : t('Rebase')}
            </Button>
          </>
        }
      >
        <div
          style={{ display: 'flex', gap: '12px', alignItems: 'flex-start', padding: '4px 0 8px', lineHeight: '20px' }}
        >
          <Icon name="general/questionDialog" size={20} />
          <div>
            {t('Push of the current branch "{0}" was rejected.', props.branch)}
            <br />
            <div style={{ overflowWrap: 'anywhere' }}>{props.root}</div>
            <div style={{ overflowWrap: 'anywhere' }}>
              {props.branch} → {props.remote}/{props.target}
            </div>
            {t('Remote changes need to be merged before pushing.')}
            {props.hasMerges && (
              <>
                <br />
                <br />
                {rich(
                  t(
                    'In this case {0}, because there are non-pushed merge commits. Rebasing them can lead to problems.',
                  ),
                  <b>{t('merge is highly recommended')}</b>,
                )}
              </>
            )}
          </div>
        </div>
        <Checkbox
          checked={remember}
          onChange={setRemember}
          label={t('Remember the update method and update silently in the future')}
        />
      </DialogFrame>
    );
  },
);

// ------------------------------------------------------------------ Update Project (VcsUpdateDialog / GitUpdateOptionsPanel)

registerDialog<{
  method: string;
  saveChanges: string;
  repos: string[];
  canReset?: boolean;
  branch?: string;
  upstream?: string;
}>('ops.update', ({ props, submit, cancel }) => {
  const [method, setMethod] = useState(props.method === 'rebase' ? 'rebase' : 'merge');
  const [save] = useState(props.saveChanges === 'shelve' ? 'shelve' : 'stash');
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const submitChoice = async (value: { method: string; saveChanges: string; button?: 'reset' }) => {
    if (busy) return;
    setBusy(true);
    try {
      setError(await submit(value));
    } finally {
      setBusy(false);
    }
  };
  const ok = () => void submitChoice({ method, saveChanges: save });
  return (
    <DialogFrame
      title={t('Update Project')}
      width={props.canReset ? 600 : 520}
      onCancel={() => {
        if (!busy) cancel();
      }}
      error={error}
      onOk={ok}
      okDisabled={busy}
      left={
        props.canReset && (
          <Button
            tip={t('Checks out the corresponding remote branch')}
            disabled={busy}
            onClick={() => void submitChoice({ method, saveChanges: save, button: 'reset' })}
          >
            {t('Reset to the Remote Branch')}
          </Button>
        )
      }
      buttons={
        <>
          <Button disabled={busy} onClick={cancel}>
            {t('Cancel')}
          </Button>
          <Button primary onClick={ok} disabled={busy}>
            {t('OK')}
          </Button>
        </>
      }
    >
      {props.repos.length > 0 && (
        <dl class="ops-target-summary ops-target-fields">
          <dt>{t('Repository:')}</dt>
          <dd>
            <ul class="ops-target-list ops-target-list-scroll">
              {props.repos.map((repo) => (
                <li class="ui-mono" key={repo}>
                  {repo}
                </li>
              ))}
            </ul>
          </dd>
          {props.repos.length === 1 && props.branch && (
            <>
              <dt>{t('Current branch:')}</dt>
              <dd class="ui-mono">{props.branch}</dd>
            </>
          )}
          {props.repos.length === 1 && props.upstream && (
            <>
              <dt>{t('Upstream branch:')}</dt>
              <dd class="ui-mono">{props.upstream}</dd>
            </>
          )}
        </dl>
      )}
      <Group title={t('Update Type')}>
        <Radio
          name="method"
          checked={method === 'merge'}
          onChange={() => setMethod('merge')}
          label={t('Merge incoming changes into the current branch')}
        />
        <Radio
          name="method"
          checked={method === 'rebase'}
          onChange={() => setMethod('rebase')}
          label={t('Rebase the current branch on top of incoming changes')}
        />
      </Group>
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Branch Was Not Fully Merged

registerDialog<{
  root: string;
  branch: string;
  base: string;
  commits: { hash: string; subject: string; author: string; date: number }[];
}>('ops.notFullyMerged', ({ props, submit, cancel }) => {
  const [busy, setBusy] = useState(false);
  const ok = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await submit({ button: 'delete' });
    } finally {
      setBusy(false);
    }
  };
  return (
    <DialogFrame
      title={t('Branch Was Not Fully Merged')}
      width={620}
      onCancel={cancel}
      onOk={cancel}
      okDisabled={busy}
      buttons={
        <>
          <Button primary onClick={cancel} disabled={busy}>
            {t('Cancel')}
          </Button>
          <Button onClick={() => void ok()} disabled={busy}>
            {t('Delete')}
          </Button>
        </>
      }
    >
      <div style={{ lineHeight: '20px' }}>
        <div class="ui-mono" style={{ overflowWrap: 'anywhere' }}>
          {props.root}
        </div>
        <div class="ui-mono">{props.commits[0]?.hash}</div>
        {rich(t('The branch {0} was not fully merged to {1}.'), <b>{props.branch}</b>, <b>{props.base}</b>)}
        <br />
        {t('Below is the list of unmerged commits.')}
      </div>
      <div class="panel-box file-list" style={{ maxHeight: '260px' }}>
        {props.commits.map((c) => (
          <div class="tree-row" key={c.hash}>
            <span class="subject" style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis' }}>
              {c.subject}
            </span>
            <span class="ui-secondary">{c.author}</span>
            <span class="ui-secondary" style={{ width: '120px', textAlign: 'right' }}>
              {formatDate(c.date)}
            </span>
          </div>
        ))}
      </div>
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Checkout Tag or Revision

registerDialog<{ root: string; refs: ComboItem[] }>('ops.checkoutRevision', ({ props, submit, cancel }) => {
  const [ref, setRef] = useState('');
  const [err, setErr] = useState<string>();
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);
  const items = useMemo(() => props.refs, [props.refs]);
  const ok = async () => {
    if (submitting.current || !ref.trim()) return;
    submitting.current = true;
    setBusy(true);
    try {
      setErr(await submit({ ref: ref.trim() }));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  };
  return (
    <DialogFrame
      title={t('Checkout Tag or Revision')}
      width={480}
      onCancel={cancel}
      onOk={ok}
      okDisabled={busy}
      error={err}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={() => void ok()} disabled={busy || !ref.trim()}>
            {t('Checkout')}
          </Button>
        </>
      }
    >
      <Row label={t('Repository:')}>
        <span class="ui-mono">{props.root}</span>
      </Row>
      <div>{t('Enter reference (branch, tag) name or commit hash:')}</div>
      <ComboField
        value={ref}
        onChange={(value) => {
          setRef(value);
          setErr(undefined);
        }}
        items={items}
        autofocus
        placeholder={t('Reference or hash')}
      />
    </DialogFrame>
  );
});
