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
//  - previewable files (Markdown, Mermaid, CSV / TSV, SVG, raster images) open in the rich media
//    preview of web/src/preview and switch to the code / editor surface from the toolbar; the
//    editor keeps running while hidden, so an `Edit → Preview` switch shows the current buffer;
//  - the syntax theme is reconfigured (never re-created) on a light / dark switch.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { Compartment, EditorState } from '@codemirror/state';
import { EditorView, highlightActiveLine, highlightActiveLineGutter, keymap, lineNumbers } from '@codemirror/view';
import type { RepoReadFileResult } from '../types/bindings';
import { ActionButton, Button, Segmented, Spacer, Toolbar, basename, dirname } from '../lib/components';
import { openInEditor, revealInFinder } from '../lib/externalTools';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { commands } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { editorTheme, syntaxTheme } from '../diff/cmTheme';
import { FilePreview } from '../preview/FilePreview';
import { formatBytes } from '../preview/format';
import { ImagePreview } from '../preview/ImagePreview';
import { getPreviewKind, isBinaryImage } from '../preview/mediaKind';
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
  /** Starts with the editor surface instead of the preview (the log tab's inline edit). */
  initialEdit?: boolean;
  /** Renders without the path block of the toolbar, when the embedding view already shows it. */
  embedded?: boolean;
  /** Notifies the shell so the tab strip can show the unsaved-changes marker. */
  onDirtyChange?: (dirty: boolean) => void;
  /** Reports a failed save / read to the shell toast channel. */
  onError?: (err: unknown) => void;
  /** Called after a successful write (`⌘S`). */
  onSaved?: (path: string) => void;
  onRegisterSave?: (save: (() => Promise<boolean>) | null) => void;
}

type ViewerState =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; file: RepoReadFileResult };

/** Silent refresh throttle: a focus storm must not flood the bridge. */
const RELOAD_THROTTLE_MS = 600;

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function FileViewer({
  root,
  path,
  line,
  lineToken = 0,
  active = true,
  initialEdit = false,
  embedded = false,
  onDirtyChange,
  onError,
  onSaved,
  onRegisterSave,
}: FileViewerProps) {
  const dark = useDark();
  const previewKind = getPreviewKind(path);
  /** Files with a rich media surface get the `Preview | Edit` switch. */
  const previewable = previewKind !== 'none';
  /** Raster images have no text form: the body is the image preview and nothing is read as text. */
  const raster = isBinaryImage(path);
  const [state, setState] = useState<ViewerState>({ status: 'loading' });
  const [editing, setEditing] = useState(initialEdit);
  /** `preview` shows the rich media surface, `edit` the CodeMirror document. */
  const [mode, setMode] = useState<'preview' | 'edit'>(() => (previewable && !initialEdit ? 'preview' : 'edit'));
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [reloadError, setReloadError] = useState<string>();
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
  const reloadGeneration = useRef(0);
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
  /** Whether the CodeMirror document accepts input right now (edit surface of a writable file). */
  const codeEditing = editable && (previewable ? mode === 'edit' : editing);
  // Stable identity of "which document is loaded": a silent refresh updates `state` without
  // re-creating the editor, a new file / payload kind does.
  const status = state.status;
  const kind = state.status === 'ready' ? state.file.kind : undefined;

  // ---------------------------------------------------------------- save

  const save = useCallback(
    async (force = false) => {
      const v = view.current;
      if (!v || savingRef.current) return false;
      if (!force && !dirtyRef.current) return true;
      savingRef.current = true;
      reloadGeneration.current++;
      setSaving(true);
      const gen = generation.current;
      try {
        const content = v.state.doc.toString();
        // `expectedMtimeMs` is the optimistic lock; "Overwrite Disk" deliberately drops it.
        const res = await commands.repoWriteFile({
          root,
          path,
          content,
          expectedMtimeMs: force ? undefined : (mtime.current ?? undefined),
        });
        if (gen !== generation.current || view.current !== v) return false;
        savedContent.current = content;
        mtime.current = res?.mtimeMs ?? null;
        const stillDirty = v.state.doc.toString() !== content;
        dirtyRef.current = stillDirty;
        setDirty(stillDirty);
        setConflict(false);
        setReloadError(undefined);
        callbacks.current.onDirtyChange?.(stillDirty);
        callbacks.current.onSaved?.(path);
        return !stillDirty;
      } catch (e) {
        if (gen !== generation.current || view.current !== v) return false;
        if ((e as { code?: string } | null)?.code === 'file.conflict') setConflict(true);
        else callbacks.current.onError?.(e);
        return false;
      } finally {
        if (gen === generation.current && view.current === v) {
          savingRef.current = false;
          setSaving(false);
        }
      }
    },
    [root, path],
  );

  const saveRef = useRef(save);
  saveRef.current = save;
  useEffect(() => {
    if (!onRegisterSave) return;
    onRegisterSave(() => saveRef.current(false));
    return () => onRegisterSave(null);
  }, [onRegisterSave]);

  // ---------------------------------------------------------------- read

  // A new file (or an explicit refresh) always starts from the disk content.
  useLayoutEffect(() => {
    const gen = ++generation.current;
    savingRef.current = false;
    setSaving(false);
    setState({ status: 'loading' });
    setConflict(false);
    setReloadError(undefined);
    setEditing(initialEdit);
    setMode(previewable && !initialEdit ? 'preview' : 'edit');
    dirtyRef.current = false;
    setDirty(false);
    callbacks.current.onDirtyChange?.(false);
    // A raster image has no text form: <ImagePreview /> reads its own bytes, so the text RPC (and
    // its binary error dead end) is skipped entirely.
    if (!raster) {
      void commands.repoReadFile({ root, path }).then(
        (file) => {
          if (gen === generation.current) setState({ status: 'ready', file });
        },
        (e: unknown) => {
          if (gen !== generation.current) return;
          setState({ status: 'error', message: errorText(e) });
          callbacks.current.onError?.(e);
        },
      );
    }
    return () => {
      // Invalidate all reads still in flight for the old path / tab.
      generation.current++;
    };
  }, [root, path, reloadToken, raster, previewable, initialEdit]);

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
        EditorView.updateListener.of((update) => {
          if (!update.docChanged) return;
          reloadGeneration.current++;
          const next = savingRef.current || update.state.doc.toString() !== savedContent.current;
          if (next === dirtyRef.current) return;
          dirtyRef.current = next;
          setDirty(next);
          callbacks.current.onDirtyChange?.(next);
        }),
      ],
    });
    view.current = v;
    setCmToken((n) => n + 1);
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
      effects: readOnlyCompartment.reconfigure(
        codeEditing ? [] : [EditorState.readOnly.of(true), EditorView.editable.of(false)],
      ),
    });
  }, [codeEditing, cmToken, readOnlyCompartment]);

  // A preview → edit switch has to re-measure the (up to now hidden) editor.
  useEffect(() => {
    if (mode === 'edit') view.current?.requestMeasure();
  }, [mode, cmToken]);

  // Lazily loaded lezer language of the file name (no language support for unknown extensions).
  useEffect(() => {
    if (status !== 'ready' || kind !== 'text') return;
    const desc = LanguageDescription.matchFilename(languages, path);
    if (!desc) return;
    let live = true;
    void desc
      .load()
      .then((support) => {
        if (live) view.current?.dispatch({ effects: languageCompartment.reconfigure(support) });
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [path, status, kind, languageCompartment, cmToken]);

  // ---------------------------------------------------------------- line jump

  /** A requested line always lands on the code surface of a previewable document. */
  useEffect(() => {
    if (line && line > 0 && previewable) setMode('edit');
  }, [line, lineToken, previewable]);

  useEffect(() => {
    const v = view.current;
    if (!v || !line || line < 1) return;
    const target = Math.min(line, v.state.doc.lines);
    const info = v.state.doc.line(target);
    v.dispatch({ selection: { anchor: info.from }, effects: EditorView.scrollIntoView(info.from, { y: 'center' }) });
    if (activeRef.current) v.focus();
  }, [line, lineToken, cmToken, status, kind]);

  // ---------------------------------------------------------------- silent reload

  /** Re-reads an un-dirty view (no-op for raster images and while editing with unsaved changes). */
  const silentReload = useCallback(
    async (trigger: 'focus' | 'activation') => {
      // A raster image has no text document: its bytes belong to <ImagePreview />, which reads them
      // on mount, so a focus / activation must not fire a `repo.readFile` here.
      if (raster || !activeRef.current || dirtyRef.current || savingRef.current) return;
      const now = Date.now();
      // A real tab switch may follow a focus event immediately after another program wrote the file.
      if (trigger === 'focus' && now - lastReload.current < RELOAD_THROTTLE_MS) return;
      lastReload.current = now;
      const gen = generation.current;
      // Supersede older reads even when this response leaves the document byte-for-byte unchanged.
      const reloadGen = ++reloadGeneration.current;
      try {
        const file = await commands.repoReadFile({ root, path });
        // A stale answer (tab closed, file switched or refreshed meanwhile) must not touch this view.
        if (gen !== generation.current || reloadGen !== reloadGeneration.current || !activeRef.current) return;
        if (dirtyRef.current || savingRef.current) return;
        // Only a refresh that actually publishes may supersede the initial read.
        // A failed or abandoned refresh must not strand the tab in Loading.
        generation.current++;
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
        setState((prev) =>
          prev.status === 'ready' && prev.file.size === file.size && prev.file.mtimeMs === file.mtimeMs
            ? prev
            : { status: 'ready', file },
        );
      } catch {
        // A silent reload must never replace the visible content with an error page.
      }
    },
    [root, path, raster],
  );

  // Window focus (the common case: an external tool rewrote the file).
  useEffect(() => {
    if (!active) return;
    const onFocus = () => void silentReload('focus');
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [active, silentReload]);

  // Tab activation (false → true) is the other refresh trigger of the shell.
  const wasActive = useRef(active);
  useEffect(() => {
    const became = active && !wasActive.current;
    wasActive.current = active;
    if (became) void silentReload('activation');
  }, [active, silentReload]);

  /** "Reload from Disk" of the conflict banner: drops the local edits on purpose. */
  const reloadFromDisk = useCallback(async () => {
    const v = view.current;
    if (!v || savingRef.current) return;
    const gen = generation.current;
    const reloadGen = ++reloadGeneration.current;
    const current = () => gen === generation.current && reloadGen === reloadGeneration.current && view.current === v;
    setReloadError(undefined);
    try {
      const file = await commands.repoReadFile({ root, path });
      if (!current()) return;
      if (file.kind !== 'text') {
        setReloadError(
          file.kind === 'binary'
            ? t('Binary file. No text preview is available.')
            : t('File is too large to show the contents.'),
        );
        return;
      }
      const content = file.content ?? '';
      // Replace the draft only after a successful read; set the baseline before dispatch.
      savedContent.current = content;
      mtime.current = file.mtimeMs;
      dirtyRef.current = false;
      setDirty(false);
      setConflict(false);
      setState({ status: 'ready', file });
      callbacks.current.onDirtyChange?.(false);
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: content } });
    } catch (error) {
      if (current()) setReloadError(errorText(error));
    }
  }, [root, path]);

  // ---------------------------------------------------------------- render

  const title = basename(path);
  const dir = dirname(path);

  let body: ComponentChildren;
  if (raster) {
    // Raster images: the bytes are read by <ImagePreview /> itself, the toolbar keeps Refresh
    // (remount) plus the external-editor fallbacks.
    body = <ImagePreview key={`${root}:${path}:${reloadToken}`} root={root} path={path} />;
  } else if (state.status === 'loading') {
    body = (
      <div class="file-viewer-notice" role="status">
        <span class="ui-spinner" />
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
          <Button onClick={() => setReloadToken((n) => n + 1)}>{t('Refresh')}</Button>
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
        <div class="file-viewer-notice-text">
          {binary ? t('Binary file. No text preview is available.') : t('File is too large to show the contents.')}
        </div>
        <div class="file-viewer-notice-actions">
          <Button onClick={() => openInEditor({ root, path })}>{t('Open in Editor')}</Button>
          <Button onClick={() => revealInFinder({ root, path })}>{t('Reveal in Finder')}</Button>
        </div>
      </div>
    );
  } else {
    // Text: the editor stays mounted while the preview is shown, so switching back is instant and
    // the preview always renders the current buffer (including after a `⌘S` save).
    const buffer = view.current ? view.current.state.doc.toString() : (state.file.content ?? '');
    body = (
      <>
        {conflict && (
          <div class="file-conflict-banner" role="alert">
            <span class="file-conflict-text">
              {t('This file has changed on disk since you opened it.')}
              {reloadError && (
                <>
                  {' '}
                  {t('Error')}: {reloadError}
                </>
              )}
            </span>
            <span class="spacer" />
            <button type="button" class="ui-link" onClick={() => void save(true)}>
              {t('Overwrite Disk')}
            </button>
            <button type="button" class="ui-link" onClick={() => void reloadFromDisk()}>
              {t('Reload from Disk')}
            </button>
            <button
              type="button"
              class="ui-link"
              onClick={() => {
                reloadGeneration.current++;
                setReloadError(undefined);
                setConflict(false);
              }}
            >
              {t('Close')}
            </button>
          </div>
        )}
        <div class={`file-viewer-cm ${mode === 'edit' ? '' : 'hidden'}`} ref={host} />
        {previewable && mode === 'preview' && (
          <FilePreview root={root} path={path} content={buffer} onError={onError} />
        )}
      </>
    );
  }

  return (
    <div class="file-viewer">
      <Toolbar class="file-viewer-toolbar">
        {!embedded && (
          <>
            <span class="file-viewer-title" data-tip={path}>
              <FileIcon path={path} />
              <span class="file-viewer-name">{title}</span>
              {dirty && (
                <span class="file-dirty-dot" aria-label={t('Unsaved changes')} data-tip={t('Unsaved changes')} />
              )}
            </span>
            {dir && (
              <span class="file-viewer-dir" data-tip={path}>
                {dir}
              </span>
            )}
          </>
        )}
        {/* Embedded: the path block is gone, the unsaved marker is not. */}
        {embedded && dirty && (
          <span class="file-dirty-dot" aria-label={t('Unsaved changes')} data-tip={t('Unsaved changes')} />
        )}
        <Spacer />
        {state.status === 'ready' && state.file.kind === 'text' && state.file.readonly && (
          <span class="file-readonly-badge">{t('Read-only')}</span>
        )}
        {previewable && !raster && !embedded && state.status === 'ready' && state.file.kind === 'text' && (
          <Segmented
            value={mode}
            ariaLabel={t('View Mode')}
            onChange={setMode}
            options={[
              { value: 'preview' as const, label: t('Preview'), icon: 'general/editorPreview' },
              { value: 'edit' as const, label: editable ? t('Edit') : t('Code'), icon: 'general/edit' },
            ]}
          />
        )}
        {!previewable && editable && !editing && (
          <ActionButton icon="general/edit" tip={t('Edit')} onClick={() => setEditing(true)} />
        )}
        {!previewable && editable && editing && (
          <ActionButton
            icon="general/edit"
            tip={t('Read-only')}
            toggled
            disabled={dirty}
            onClick={() => setEditing(false)}
          />
        )}
        {editable && (
          <span class={dirty ? 'file-save dirty' : 'file-save'}>
            <ActionButton
              icon="general/save"
              tip={t('Save')}
              shortcut="Cmd+S"
              busy={saving}
              disabled={!dirty}
              onClick={() => void save(false)}
            />
          </span>
        )}
        {raster && (
          <>
            <ActionButton icon="general/edit" tip={t('Open in Editor')} onClick={() => openInEditor({ root, path })} />
            <ActionButton
              icon="nodes/folder"
              tip={t('Reveal in Finder')}
              onClick={() => revealInFinder({ root, path })}
            />
          </>
        )}
        {/* A refresh replaces the buffer: never offer it while there are unsaved edits. */}
        <ActionButton
          icon="general/refresh"
          tip={t('Refresh')}
          disabled={dirty}
          onClick={() => setReloadToken((n) => n + 1)}
        />
      </Toolbar>
      {body}
    </div>
  );
}
