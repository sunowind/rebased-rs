import { open as openNativeFolder } from '@tauri-apps/plugin-dialog';
import { useRef, useState } from 'preact/hooks';
import { Button, Checkbox } from '../../../lib/components';
import { Icon } from '../../../lib/icons';
import { t } from '../../../lib/l10n';
import { DialogFrame, Row, useEscClaim } from '../../frame';
import { commands } from '../../../lib/rpc';
import { registerDialog } from '../../registry';

interface RemoteRow {
  root: string;
  repo: string;
  name: string;
  url: string;
  multipleUrls?: boolean;
}

// ------------------------------------------------------------------ Git Remotes (GitConfigureRemotesDialog)

/**
 * The Git Remotes dialog: add / remove / edit remotes of all open repositories. Mutations run
 * through the dialog's scoped RPC (`addRemote` / `editRemote` / `removeRemote`) and return the
 * updated remote rows.
 */
interface RemoteProps {
  remotes: RemoteRow[];
  repos: { root: string; name: string }[];
  initialRoot: string;
  initialRemote?: string | null;
  edit?: boolean;
}

type Draft = { mode: 'add' | 'edit'; root: string; oldName?: string; name: string; url: string; error?: string };
const editDraft = (r: RemoteRow): Draft | null =>
  r.multipleUrls ? null : { mode: 'edit', root: r.root, oldName: r.name, name: r.name, url: r.url };

registerDialog<RemoteProps>('ops.remotes', ({ props, submit, cancel, dialogId }) => {
  const [rows, setRows] = useState<RemoteRow[]>(props.remotes);
  const [sel, setSel] = useState(() =>
    rows.findIndex((r) => r.root === props.initialRoot && (!props.initialRemote || r.name === props.initialRemote)),
  );
  const [editing, setEditing] = useState<Draft | null>(() =>
    props.edit && props.initialRemote && rows[sel] ? editDraft(rows[sel]) : null,
  );
  const [error, setError] = useState<string>();
  // A sent config write cannot be cancelled. Lock synchronously (even before the
  // next render) so Enter, double clicks or Escape cannot race a pending reply.
  const writing = useRef(false);
  const [busy, setBusy] = useState(false);
  const setWriting = (value: boolean) => {
    writing.current = value;
    setBusy(value);
  };
  const leaveEditor = () => {
    if (!writing.current) setEditing(null);
  };
  const finish = () => {
    if (!writing.current) void submit({});
  };
  const multi = props.repos.length > 1;
  const current = rows[sel];
  const repoLabel = (r: { name: string; root: string }) =>
    props.repos.some((other) => other.name === r.name && other.root !== r.root) ? r.root : r.name;
  const add = () => {
    if (writing.current) return;
    const root = current?.root ?? props.initialRoot;
    setEditing({
      mode: 'add',
      root,
      name: rows.some((r) => r.root === root && r.name === 'origin') ? '' : 'origin',
      url: '',
    });
  };

  // Escape is intercepted by <DialogFrame> in the capture phase; claim it to leave the inline editor.
  useEscClaim(editing !== null, () => {
    leaveEditor();
    return true;
  });

  const save = async () => {
    if (!editing || writing.current) return;
    const name = editing.name.trim();
    const url = editing.url.trim();
    if (!name) return setEditing({ ...editing, error: t('Remote name cannot be empty') });
    if (!url) return setEditing({ ...editing, error: t('Remote URL cannot be empty') });
    if (/[\s~^:?*[\\]/.test(name))
      return setEditing({ ...editing, error: t('Remote name contains illegal characters') });
    if (rows.some((r) => r.root === editing.root && r.name === name && r.name !== editing.oldName))
      return setEditing({ ...editing, error: t("Remote name '{0}' is already used", name) });
    setWriting(true);
    try {
      const updated = (await commands.dialogMethod(dialogId, editing.mode === 'add' ? 'addRemote' : 'editRemote', {
        root: editing.root,
        oldName: editing.oldName ?? null,
        name,
        url,
      })) as unknown as RemoteRow[];
      setRows(updated);
      setSel(updated.findIndex((r) => r.root === editing.root && r.name === name));
      setEditing(null);
      setError(undefined);
    } catch (e) {
      setEditing({ ...editing, error: e instanceof Error ? e.message : String(e) });
    } finally {
      setWriting(false);
    }
  };

  const remove = async () => {
    if (!current || writing.current) return;
    setWriting(true);
    try {
      const updated = (await commands.dialogMethod(dialogId, 'removeRemote', {
        root: current.root,
        name: current.name,
      })) as unknown as RemoteRow[];
      setRows(updated);
      setSel(updated.findIndex((r) => r.root === current.root));
      setError(undefined);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setWriting(false);
    }
  };

  if (editing) {
    return (
      <DialogFrame
        title={editing.mode === 'add' ? t('Define Remote') : t('Edit Remote')}
        width={520}
        onCancel={leaveEditor}
        okDisabled={busy}
        onOk={save}
        error={editing.error}
        buttons={
          <>
            <Button disabled={busy} onClick={leaveEditor}>
              {t('Cancel')}
            </Button>
            <Button primary disabled={busy} onClick={save}>
              {busy ? t('Saving…') : t('OK')}
            </Button>
          </>
        }
      >
        {multi && editing.mode === 'add' && (
          <Row label={t('Repository:')}>
            <select
              class="combo"
              disabled={busy}
              value={editing.root}
              onChange={(e) =>
                !writing.current &&
                setEditing({ ...editing, root: (e.currentTarget as HTMLSelectElement).value, error: undefined })
              }
            >
              {props.repos.map((r) => (
                <option value={r.root}>{repoLabel(r)}</option>
              ))}
            </select>
          </Row>
        )}
        {multi && editing.mode === 'edit' && (
          <Row label={t('Repository:')}>
            <span title={editing.root} style={{ overflowWrap: 'anywhere' }}>
              {editing.root}
            </span>
          </Row>
        )}
        <Row label={t('Name:')}>
          <input
            class="text-field"
            disabled={busy}
            value={editing.name}
            autofocus
            spellcheck={false}
            onInput={(e) =>
              !writing.current &&
              setEditing({ ...editing, name: (e.currentTarget as HTMLInputElement).value, error: undefined })
            }
          />
        </Row>
        <Row label={editing.mode === 'edit' ? t('Fetch URL:') : 'URL:'}>
          <input
            class="text-field"
            disabled={busy}
            value={editing.url}
            spellcheck={false}
            onInput={(e) =>
              !writing.current &&
              setEditing({ ...editing, url: (e.currentTarget as HTMLInputElement).value, error: undefined })
            }
          />
        </Row>
      </DialogFrame>
    );
  }

  return (
    <DialogFrame
      title={t('Git Remotes')}
      width={640}
      onCancel={() => {
        if (!writing.current) cancel();
      }}
      onOk={finish}
      okDisabled={busy}
      error={error ?? (current?.multipleUrls ? t('Cannot edit a remote with multiple fetch URLs.') : undefined)}
      buttons={
        <>
          <Button primary disabled={busy} onClick={finish}>
            {t('OK')}
          </Button>
        </>
      }
    >
      <div class="panel-box" style={{ minHeight: '240px' }}>
        <div class="ui-toolbar" style={{ minHeight: '30px', borderBottom: '1px solid var(--border-subtle)' }}>
          <button
            type="button"
            class="action-button"
            data-tip={t('Add')}
            aria-label={t('Add')}
            disabled={busy}
            onClick={add}
          >
            <Icon name="general/add" />
          </button>
          <button
            type="button"
            class="action-button"
            data-tip={t('Remove')}
            aria-label={t('Remove')}
            disabled={busy || !current}
            onClick={remove}
          >
            <Icon name="general/remove" />
          </button>
          <button
            type="button"
            class="action-button"
            data-tip={t('Edit')}
            aria-label={t('Edit')}
            disabled={busy || !current || current.multipleUrls}
            onClick={() => !writing.current && current && setEditing(editDraft(current))}
          >
            <Icon name="general/edit" />
          </button>
        </div>
        <div class="remote-table">
          <table class="ui-table">
            <thead>
              <tr>
                {multi && <th>{t('Repository')}</th>}
                <th>{t('Name')}</th>
                <th style={{ width: '100%' }}>{t('Fetch URL')}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r, i) => (
                <tr
                  key={`${r.root}:${r.name}`}
                  class={i === sel ? 'selected' : ''}
                  onMouseDown={() => {
                    if (!writing.current) {
                      setSel(i);
                      setError(undefined);
                    }
                  }}
                  onDblClick={() => !writing.current && setEditing(editDraft(r))}
                >
                  {multi && (
                    <td class="ui-secondary" title={r.root}>
                      {repoLabel({ name: r.repo, root: r.root })}
                    </td>
                  )}
                  <td>{r.name}</td>
                  <td class="ui-mono" style={{ maxWidth: '380px' }}>
                    {r.url}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {rows.length === 0 && <div class="empty-text">{t('No remotes defined')}</div>}
        </div>
      </div>
    </DialogFrame>
  );
});

// ------------------------------------------------------------------ Clone (GitCloneDialogComponent)

registerDialog<{ parent: string }>('ops.clone', ({ props, submit, cancel }) => {
  const [url, setUrl] = useState('');
  const [dir, setDir] = useState(props.parent);
  const [dirTouched, setDirTouched] = useState(false);
  const [shallow, setShallow] = useState(false);
  const [depth, setDepth] = useState(1);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const repoName = (u: string) =>
    u
      .trim()
      .replace(/\/+$/, '')
      .replace(/\.git$/, '')
      .split(/[/:\\]/)
      .pop() ?? '';
  const onUrl = (u: string) => {
    setUrl(u);
    if (!dirTouched) setDir(joinPath(props.parent, repoName(u)));
  };
  /** `Browse…`: the native folder picker. The shell mounts this dialog itself (no `dialog:<id>`
   *  instance on the host), so it opens the Tauri dialog plugin directly instead of an RPC that the
   *  host would reject as an unknown scope; a browser preview simply leaves the typed path alone. */
  const browse = async () => {
    try {
      const picked = await openNativeFolder({
        directory: true,
        multiple: false,
        title: t('Select a folder for the cloned repository'),
        defaultPath: dir || undefined,
      });
      if (typeof picked === 'string' && picked) {
        setDir(joinPath(picked, repoName(url)));
        setDirTouched(true);
      }
    } catch {
      // No native picker (browser preview / dialog plugin unavailable): keep the typed directory.
    }
  };
  const ok = async () => {
    if (!url.trim() || !dir.trim()) return;
    setBusy(true);
    setError(await submit({ url: url.trim(), dir: dir.trim(), depth: shallow ? depth : undefined }));
    setBusy(false);
  };
  return (
    <DialogFrame
      title={t('Clone Repository')}
      width={640}
      onCancel={cancel}
      onOk={ok}
      error={error}
      buttons={
        <>
          <Button onClick={cancel}>{t('Cancel')}</Button>
          <Button primary onClick={ok} disabled={!url.trim() || !dir.trim() || busy}>
            {busy ? t('Cloning…') : t('Clone')}
          </Button>
        </>
      }
    >
      <Row label="URL:">
        <input
          class="text-field"
          value={url}
          autofocus
          spellcheck={false}
          placeholder="https://github.com/user/repo.git"
          onInput={(e) => onUrl((e.currentTarget as HTMLInputElement).value)}
        />
      </Row>
      <Row label={t('Directory:')}>
        <input
          class="text-field"
          value={dir}
          spellcheck={false}
          onInput={(e) => {
            setDir((e.currentTarget as HTMLInputElement).value);
            setDirTouched(true);
          }}
        />
        <button class="action-button" data-tip={t('Browse…')} aria-label={t('Browse…')} onClick={() => void browse()}>
          <Icon name="inline/browse" />
        </button>
      </Row>
      <div style={{ marginLeft: '98px', display: 'flex', alignItems: 'center', gap: '6px' }}>
        <Checkbox checked={shallow} onChange={setShallow} label={t('Shallow clone with a history truncated to')} />
        <input
          class="text-field"
          type="number"
          min={1}
          style={{ width: '70px' }}
          disabled={!shallow}
          value={depth}
          onInput={(e) => setDepth(Math.max(1, +(e.currentTarget as HTMLInputElement).value || 1))}
        />
        <span>{t('commits')}</span>
      </div>
    </DialogFrame>
  );
});

function joinPath(parent: string, name: string) {
  if (!name) return parent;
  const sep = parent.includes('\\') && !parent.includes('/') ? '\\' : '/';
  return parent.replace(/[\\/]+$/, '') + sep + name;
}
