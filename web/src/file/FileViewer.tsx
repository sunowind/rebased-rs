// <FileViewer /> — the main-area `file` tab (Phase 2B): a CodeMirror 6 view of one repository file
// with a light edit / save loop, fed by the `repo.readFile` / `repo.writeFile` RPCs.
//
// Behaviour that the rest of the workbench relies on:
//  - read-only by default (`EditorState.readOnly` + `EditorView.editable` behind a Compartment); the
//    toolbar switches to editing, and host side read-only files (revision snapshots, binaries,
//    obeying the file permissions) can never be edited;
//  - `⌘S` saves with the documented optimistic lock (`expectedMtimeMs`); `file.conflict` opens the
//    inline "changed on disk" banner with Overwrite / Reload / Close instead of dropping the edits;
//  - an un-dirty view silently reloads when the window regains the focus or the tab becomes active
//    again, so an external `git checkout` shows up without a manual refresh;
//  - binary / oversized files degrade to a clear notice with the external-editor fallbacks;
//  - the syntax theme is reconfigured (never re-created) on a light / dark switch.

import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { Compartment, EditorState } from '@codemirror/state';
import { EditorView, highlightActiveLine, highlightActiveLineGutter, keymap, lineNumbers } from '@codemirror/view';
import type { RepoReadFileResult, RepoWriteFileResult } from '../types/generated';
import { ActionButton, Button, Spacer, Toolbar, basename, dirname } from '../lib/components';
import { openInEditor, revealInFinder } from '../lib/externalTools';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { call } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { editorTheme, syntaxTheme } from '../diff/cmTheme';
import './fileViewer.css';

export interface FileViewerProps {
  root: string;
  path: string;
  /** Optional 1-based target line number. */
  line?: number;
  /** Increments on every jump request, re-triggering the scroll to `line`. */
  lineToken?: number;
  /** Whether the owning tab is the active one (used for the silent refresh on re-activation). */
  active?: boolean;
  /** Notifies the shell so the tab strip can show the unsaved-changes marker. */
  onDirtyChange?: (dirty: boolean) => void;
  /** Reports a failed save / read to the shell toast channel. */
  onError?: (err: unknown) => void;
  /** Called after a successful write (`⌘S`). */
  onSaved?: (path: string) => void;
}

type ViewerState = { status: 'loading' } | { status: 'error'; message: string } | { status: 'ready'; file: RepoReadFileResult };

/** Silent refresh throttle: a focus storm must not flood the bridge. */
const RELOAD_THROTTLE_MS = 600;

/** Human readable byte size of the binary / oversized notice ("1.4 MB"). */
function formatBytes(size: number): string {
  if (!Number.isFinite(size) || size < 0) return '';
  if (size < 1024) return `${size} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = size / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 10 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function FileViewer({ root, path, line, lineToken = 0, active = true, onDirtyChange, onError, onSaved }: FileViewerProps) {
  const dark = useDark();
  const [state, setState] = useState<ViewerState>({ status: 'loading' });
  const [editing, setEditing] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [reloadToken, setReloadToken] = useState(0);
  /** Bumped when the CodeMirror view is (re)created, so the extension effects re-run against it. */
  const [cmToken, setCmToken] = useState(0);

  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const savedContent = useRef('');
  const mtime = useRef<number | null>(null);
  const dirtyRef = useRef(false);
  const savingRef = useRef(false);
  const activeRef = useRef(active);
  const lastReload = useRef(0);
  /**
   * Bumped whenever the loaded document changes or the view unmounts. An async silent reload that
   * started under an older generation must never write into the current buffer.
   */
  const generation = useRef(0);
  const callbacks = useRef({ onDirtyChange, onError, onSaved });
  callbacks.current = { onDirtyChange, onError, onSaved };
  activeRef.current = active;
  /** Latest loaded payload, for the effects that must not re-run on every silent refresh. */
  const stateRef = useRef(state);
  stateRef.current = state;

  // One Compartment per independently reconfigured facet.
  const readOnlyCompartment = useMemo(() => new Compartment(), []);
  const themeCompartment = useMemo(() => new Compartment(), []);
  const languageCompartment = useMemo(() => new Compartment(), []);

  const editable = state.status === 'ready' && state.file.kind === 'text' && !state.file.readonly;
  // Stable identity of "which document is loaded": a silent refresh updates `state` without
  // re-creating the editor, a new file / payload kind does.
  const status = state.status;
  const kind = state.status === 'ready' ? state.file.kind : undefined;

  // ---------------------------------------------------------------- save

  const save = useCallback(
    async (force = false) => {
      const v = view.current;
      if (!v || savingRef.current) return;
      if (!force && !dirtyRef.current) return;
      savingRef.current = true;
      setSaving(true);
      try {
        const content = v.state.doc.toString();
        const res = await call<RepoWriteFileResult>(
          'writeFile',
          // `expectedMtimeMs` is the optimistic lock; "Overwrite Disk" deliberately drops it.
          { root, path, content, expectedMtimeMs: force ? undefined : (mtime.current ?? undefined) },
          'repo',
        );
        savedContent.current = content;
        mtime.current = res?.mtimeMs ?? null;
        dirtyRef.current = false;
        setDirty(false);
        setConflict(false);
        callbacks.current.onDirtyChange?.(false);
        callbacks.current.onSaved?.(path);
      } catch (e) {
        if ((e as { code?: string } | null)?.code === 'file.conflict') setConflict(true);
        else callbacks.current.onError?.(e);
      } finally {
        savingRef.current = false;
        setSaving(false);
      }
    },
    [root, path],
  );

  const saveRef = useRef(save);
  saveRef.current = save;

  // ---------------------------------------------------------------- read

  /** One `repo.readFile`, the single source of the loading / error / ready state. */
  const load = useCallback(async () => {
    try {
      const file = await call<RepoReadFileResult>('readFile', { root, path }, 'repo');
      setState({ status: 'ready', file });
      return file;
    } catch (e) {
      setState({ status: 'error', message: errorText(e) });
      callbacks.current.onError?.(e);
      return undefined;
    }
  }, [root, path]);

  // A new file (or an explicit refresh) always starts from the disk content.
  useEffect(() => {
    generation.current++;
    let live = true;
    setState({ status: 'loading' });
    setConflict(false);
    setEditing(false);
    dirtyRef.current = false;
    setDirty(false);
    callbacks.current.onDirtyChange?.(false);
    void call<RepoReadFileResult>('readFile', { root, path }, 'repo').then(
      file => {
        if (live) setState({ status: 'ready', file });
      },
      (e: unknown) => {
        if (!live) return;
        setState({ status: 'error', message: errorText(e) });
        callbacks.current.onError?.(e);
      },
    );
    return () => {
      live = false;
      // Invalidate a silent reload still in flight for the old path / tab.
      generation.current++;
    };
  }, [root, path, reloadToken]);

  // ---------------------------------------------------------------- CodeMirror lifecycle

  useEffect(() => {
    if (status !== 'ready' || kind !== 'text' || !host.current) return;
    if (view.current) return;
    const file = stateRef.current.status === 'ready' ? stateRef.current.file : undefined;
    if (!file) return;
    const content = file.content ?? '';
    savedContent.current = content;
    mtime.current = file.mtimeMs;
    const v = new EditorView({
      parent: host.current,
      doc: content,
      extensions: [
        lineNumbers(),
        highlightActiveLine(),
        highlightActiveLineGutter(),
        history(),
        keymap.of([
          {
            key: 'Mod-s',
            preventDefault: true,
            run: () => {
              void saveRef.current(false);
              return true;
            },
          },
          ...defaultKeymap,
          ...historyKeymap,
        ]),
        editorTheme,
        themeCompartment.of(syntaxTheme(dark)),
        languageCompartment.of([]),
        readOnlyCompartment.of([EditorState.readOnly.of(true), EditorView.editable.of(false)]),
        EditorView.updateListener.of(update => {
          if (!update.docChanged) return;
          const next = update.state.doc.toString() !== savedContent.current;
          if (next === dirtyRef.current) return;
          dirtyRef.current = next;
          setDirty(next);
          callbacks.current.onDirtyChange?.(next);
        }),
      ],
    });
    view.current = v;
    setCmToken(n => n + 1);
    return () => {
      v.destroy();
      view.current = null;
    };
    // `dark` / `editing` are applied through their compartments below; the view is created once per file.
  }, [root, path, status, kind, themeCompartment, languageCompartment, readOnlyCompartment]);

  // Light / dark switch: only the syntax colors are reconfigured, the document is untouched.
  useEffect(() => {
    view.current?.dispatch({ effects: themeCompartment.reconfigure(syntaxTheme(dark)) });
  }, [dark, cmToken, themeCompartment]);

  // Edit mode: the whole read-only facet pair flips at once.
  useEffect(() => {
    view.current?.dispatch({
      effects: readOnlyCompartment.reconfigure(editing ? [] : [EditorState.readOnly.of(true), EditorView.editable.of(false)]),
    });
  }, [editing, cmToken, readOnlyCompartment]);

  // Lazily loaded lezer language of the file name (no language support for unknown extensions).
  useEffect(() => {
    if (status !== 'ready' || kind !== 'text') return;
    const desc = LanguageDescription.matchFilename(languages, path);
    if (!desc) return;
    let live = true;
    void desc
      .load()
      .then(support => {
        if (live) view.current?.dispatch({ effects: languageCompartment.reconfigure(support) });
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [path, status, kind, languageCompartment, cmToken]);

  // ---------------------------------------------------------------- line jump

  useEffect(() => {
    const v = view.current;
    if (!v || !line || line < 1) return;
    const target = Math.min(line, v.state.doc.lines);
    const info = v.state.doc.line(target);
    v.dispatch({ selection: { anchor: info.from }, effects: EditorView.scrollIntoView(info.from, { y: 'center' }) });
    if (activeRef.current) v.focus();
  }, [line, lineToken, cmToken, status, kind]);

  // ---------------------------------------------------------------- silent reload

  /** Re-reads an un-dirty view (no-op while editing with unsaved changes). */
  const silentReload = useCallback(async () => {
    if (!activeRef.current || dirtyRef.current) return;
    const now = Date.now();
    if (now - lastReload.current < RELOAD_THROTTLE_MS) return;
    lastReload.current = now;
    const gen = generation.current;
    try {
      const file = await call<RepoReadFileResult>('readFile', { root, path }, 'repo');
      // A stale answer (tab closed, file switched or refreshed meanwhile) must not touch this view.
      if (gen !== generation.current || !activeRef.current) return;
      if (dirtyRef.current) return;
      if (file.kind !== 'text') {
        setState({ status: 'ready', file });
        return;
      }
      const content = file.content ?? '';
      // Baseline first: the synchronous `updateListener` of the dispatch below compares the new
      // document against `savedContent`, so a reload of an un-dirty file must never look dirty.
      savedContent.current = content;
      mtime.current = file.mtimeMs;
      const v = view.current;
      if (v && content !== v.state.doc.toString()) {
        // Replace the whole document: the user pivoted to another window, nothing is selected yet.
        v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: content } });
      }
      setState(prev => (prev.status === 'ready' && prev.file.size === file.size && prev.file.mtimeMs === file.mtimeMs ? prev : { status: 'ready', file }));
    } catch {
      // A silent reload must never replace the visible content with an error page.
    }
  }, [root, path]);

  // Window focus (the common case: an external tool rewrote the file).
  useEffect(() => {
    if (!active) return;
    const onFocus = () => void silentReload();
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [active, silentReload]);

  // Tab activation (false → true) is the other refresh trigger of the shell.
  const wasActive = useRef(active);
  useEffect(() => {
    const became = active && !wasActive.current;
    wasActive.current = active;
    if (became) void silentReload();
  }, [active, silentReload]);

  /** "Reload from Disk" of the conflict banner: drops the local edits on purpose. */
  const reloadFromDisk = useCallback(async () => {
    const file = await load();
    if (!file || file.kind !== 'text') return;
    const content = file.content ?? '';
    // Baseline first (same reason as silentReload): replacing the document is not a user edit.
    savedContent.current = content;
    mtime.current = file.mtimeMs;
    dirtyRef.current = false;
    setDirty(false);
    setConflict(false);
    callbacks.current.onDirtyChange?.(false);
    const v = view.current;
    if (v) v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: content } });
  }, [load]);

  // ---------------------------------------------------------------- render

  const title = basename(path);
  const dir = dirname(path);

  let body: ComponentChildren;
  if (state.status === 'loading') {
    body = (
      <div class="file-viewer-notice" role="status">
        <span class="spinner" />
        <div class="file-viewer-notice-title">{t('Loading…')}</div>
        <div class="file-viewer-notice-text">{path}</div>
      </div>
    );
  } else if (state.status === 'error') {
    body = (
      <div class="file-viewer-notice" role="alert">
        <FileIcon path={path} />
        <div class="file-viewer-notice-title">{title}</div>
        <div class="file-viewer-notice-text">{path}</div>
        <div class="file-viewer-notice-text file-viewer-error">{state.message}</div>
        <div class="file-viewer-notice-actions">
          <Button onClick={() => setReloadToken(n => n + 1)}>{t('Refresh')}</Button>
        </div>
      </div>
    );
  } else if (state.file.kind !== 'text') {
    const binary = state.file.kind === 'binary';
    body = (
      <div class="file-viewer-notice">
        <FileIcon path={path} />
        <div class="file-viewer-notice-title">{title}</div>
        <div class="file-viewer-notice-text">{path}</div>
        <div class="file-viewer-notice-text">
          {formatBytes(state.file.size)}
          {state.file.mime ? ` · ${state.file.mime}` : ''}
        </div>
        <div class="file-viewer-notice-text">{binary ? t('Binary file. No text preview is available.') : t('File is too large to show the contents.')}</div>
        <div class="file-viewer-notice-actions">
          <Button onClick={() => openInEditor({ root, path })}>{t('Open in Editor')}</Button>
          <Button onClick={() => revealInFinder({ root, path })}>{t('Reveal in Finder')}</Button>
        </div>
      </div>
    );
  } else {
    body = (
      <>
        {conflict && (
          <div class="file-conflict-banner" role="alert">
            <span class="file-conflict-text">{t('This file has changed on disk since you opened it.')}</span>
            <span class="spacer" />
            <button type="button" class="link" onClick={() => void save(true)}>
              {t('Overwrite Disk')}
            </button>
            <button type="button" class="link" onClick={() => void reloadFromDisk()}>
              {t('Reload from Disk')}
            </button>
            <button type="button" class="link" onClick={() => setConflict(false)}>
              {t('Close')}
            </button>
          </div>
        )}
        <div class="file-viewer-cm" ref={host} />
      </>
    );
  }

  return (
    <div class="file-viewer">
      <Toolbar class="file-viewer-toolbar">
        <span class="file-viewer-title" data-tip={path}>
          <FileIcon path={path} />
          <span class="file-viewer-name">{title}</span>
          {dirty && <span class="file-dirty-dot" aria-label={t('Unsaved changes')} data-tip={t('Unsaved changes')} />}
        </span>
        {dir && (
          <span class="file-viewer-dir" data-tip={path}>
            {dir}
          </span>
        )}
        <Spacer />
        {state.status === 'ready' && state.file.kind === 'text' && state.file.readonly && <span class="file-readonly-badge">{t('Read-only')}</span>}
        {editable && !editing && <ActionButton icon="general/edit" tip={t('Edit')} onClick={() => setEditing(true)} />}
        {editable && editing && <ActionButton icon="general/edit" tip={t('Read-only')} toggled disabled={dirty} onClick={() => setEditing(false)} />}
        {editable && (
          <span class={dirty ? 'file-save dirty' : 'file-save'}>
            <ActionButton icon="general/save" tip={t('Save')} shortcut="Cmd+S" busy={saving} disabled={!dirty} onClick={() => void save(false)} />
          </span>
        )}
        {/* A refresh replaces the buffer: never offer it while there are unsaved edits. */}
        <ActionButton icon="general/refresh" tip={t('Refresh')} disabled={dirty} onClick={() => setReloadToken(n => n + 1)} />
      </Toolbar>
      {body}
    </div>
  );
}
