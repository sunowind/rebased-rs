// Entry point of the standalone diff / blame window (diff.html, Wave 2 P1-E). The host opens
// this window with URL parameters (`mode=diff|blame`, `repoRoot`, `path`, `oldPath` for renames,
// and either `before`+`after` for diffs or `revision` for blame) and the view talks to the host
// over the RPC bridge (`diff.getDiff` / `blame.blameFile`, docs/CONTRACTS.md §7).
//
// Window-level shortcuts: `F7` / `Shift+F7` navigate the diff hunks (forwarded to the viewer as
// a `HUNK_NAV_EVENT`) and `Escape` closes the window while no popup owns the key.
//
// `/diff.html?mock=1` boots the built-in UI sandbox (web/src/dev/mockTauri.ts): the sandbox module
// is imported first because it installs on import and `lib/rpc.ts` captures `inTauriShell` when it
// is evaluated, and `readParams` falls back to the mock file when the URL carries no parameters.
import { installMockTauriIfRequested, MOCK_DIFF_DEFAULTS } from '../dev/mockTauri';
import { useCallback, useEffect, useState } from 'preact/hooks';
import { render } from 'preact';
import { getCurrentWindow } from '@tauri-apps/api/window';
import '../lib/base.css';
import './diff.css';
import type { AppState, BlameLine, FileDiffResult } from '../types/generated';
import { call, inTauriShell, on } from '../lib/rpc';
import { applyTheme } from '../lib/theme';
import { t } from '../lib/l10n';
import { DiffViewer, HUNK_NAV_EVENT, type HunkNav } from './DiffViewer';
import { BlameView } from './BlameView';

void installMockTauriIfRequested();

interface WindowParams {
  mode: 'diff' | 'blame';
  repoRoot: string;
  path: string;
  /** Source path of renames / copies; the viewer shows `old → new`. */
  oldPath?: string;
  before?: string;
  after?: string;
  revision?: string;
}

function readParams(): { params?: WindowParams; missing: string[] } {
  const q = new URLSearchParams(window.location.search);
  // `?mock=1` without host parameters (browser sandbox) opens the mock file instead of the hint.
  const mock = installMockTauriIfRequested();
  const missing: string[] = [];
  const mode = q.get('mode') === 'blame' ? 'blame' : 'diff';
  const repoRoot = q.get('repoRoot') ?? (mock ? MOCK_DIFF_DEFAULTS.repoRoot : null);
  const path = q.get('path') ?? (mock ? MOCK_DIFF_DEFAULTS.path : null);
  if (!repoRoot) missing.push('repoRoot');
  if (!path) missing.push('path');
  const before = q.get('before') ?? (mock ? MOCK_DIFF_DEFAULTS.before : undefined);
  const after = q.get('after') ?? (mock ? MOCK_DIFF_DEFAULTS.after : undefined);
  const revision = q.get('revision') ?? (mock ? MOCK_DIFF_DEFAULTS.revision : undefined);
  const oldPath = q.get('oldPath') ?? undefined;
  if (mode === 'diff' && missing.length === 0 && (!before || !after)) {
    // A diff needs both sides; degrade to a hint instead of a broken viewer.
    if (!before) missing.push('before');
    if (!after) missing.push('after');
  }
  if (missing.length) return { missing };
  return { params: { mode, repoRoot: repoRoot!, path: path!, oldPath, before, after, revision }, missing: [] };
}

/** Diff window: `diff.getDiff` with the context the viewer asks for (3 collapsed / huge expanded). */
function DiffWindow({ repoRoot, path, oldPath, before, after }: { repoRoot: string; path: string; oldPath?: string; before: string; after: string }) {
  const fetchDiff = useCallback(
    (context: number) => call<FileDiffResult>('getDiff', { repoRoot, path, before, after, context }, 'diff'),
    [repoRoot, path, before, after],
  );
  // `after` empty = working-tree diff (editable); otherwise a read-only commit snapshot.
  return <DiffViewer path={path} oldPath={oldPath} fetchDiff={fetchDiff} repoRoot={repoRoot} rev={after || undefined} editable={!after} />;
}

/** Blame window: `blame.blameFile` for the annotation, `blame.fileContent` for the code lines. */
function BlameWindow({ repoRoot, path, revision }: { repoRoot: string; path: string; revision?: string }) {
  const [lines, setLines] = useState<BlameLine[] | null>(null);
  const [content, setContent] = useState<string | null>(null);
  const [error, setError] = useState<string | undefined>();

  useEffect(() => {
    let live = true;
    void call<BlameLine[]>('blameFile', { repoRoot, path, revision }, 'blame')
      .then(r => live && setLines(r))
      .catch(e => live && setError(e instanceof Error ? e.message : String(e)));
    // The code column is optional: an older host without `fileContent` degrades to the hint.
    void call<string>('fileContent', { repoRoot, path, revision }, 'blame')
      .then(c => live && setContent(c))
      .catch(() => live && setContent(null));
    return () => {
      live = false;
    };
  }, [repoRoot, path, revision]);

  if (error) return <div class="diff-empty">{t('Cannot annotate {0}: {1}', path, error)}</div>;
  if (!lines) return <div class="diff-empty">{t('Loading…')}</div>;
  return <BlameView path={path} lines={lines} content={content} repoRoot={repoRoot} />;
}

function App() {
  const { params, missing } = readParams();

  // Theme: start from the persisted system appearance, then follow the host's theme state
  // (boot snapshot + live `theme` events; the rpc dispatcher applies them to <body>).
  useEffect(() => {
    if (!inTauriShell) return;
    void call<Pick<AppState, 'theme'>>('getState')
      .then(s => applyTheme(s.theme))
      .catch(() => undefined);
    return on('theme', () => undefined);
  }, []);

  useEffect(() => {
    if (params) document.title = `${params.path} — Rebased`;
  }, [params?.path]);

  // Window-level keys of the standalone window (the embedded previews keep their own shortcuts).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'F7' && !e.altKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent<HunkNav>(HUNK_NAV_EVENT, { detail: e.shiftKey ? 'previous' : 'next' }));
        return;
      }
      if (e.key !== 'Escape') return;
      // An open popup (toolbar menu, completion) consumes Escape itself.
      if (document.querySelector('.popup')) return;
      if (!inTauriShell) return;
      e.preventDefault();
      void getCurrentWindow().close().catch(() => undefined);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  if (!inTauriShell) return <div class="diff-empty">{t('Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.')}</div>;
  if (!params) return <div class="diff-empty">{t('Missing URL parameters: {0}', missing.join(', '))}</div>;

  return (
    <div class="diff-window">
      {params.mode === 'blame' ? (
        <BlameWindow repoRoot={params.repoRoot} path={params.path} revision={params.revision} />
      ) : (
        <DiffWindow repoRoot={params.repoRoot} path={params.path} oldPath={params.oldPath} before={params.before!} after={params.after!} />
      )}
    </div>
  );
}

render(<App />, document.getElementById('app')!);
