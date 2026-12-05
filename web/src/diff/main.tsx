// Entry point of the standalone diff / blame window (diff.html, Wave 2 P1-E). The host opens
// this window with URL parameters (`mode=diff|blame`, `repoRoot`, `path`, and either
// `before`+`after` for diffs or `revision` for blame) and the view talks to the host over the
// RPC bridge (`diff.getDiff` / `blame.blameFile`, docs/CONTRACTS.md §7).

import { useCallback, useEffect, useState } from 'preact/hooks';
import { render } from 'preact';
import '../lib/base.css';
import './diff.css';
import type { AppState, BlameLine, FileDiffResult } from '../types/generated';
import { call, inTauriShell, on } from '../lib/rpc';
import { applyTheme } from '../lib/theme';
import { t } from '../lib/l10n';
import { DiffViewer } from './DiffViewer';
import { BlameView } from './BlameView';

interface WindowParams {
  mode: 'diff' | 'blame';
  repoRoot: string;
  path: string;
  before?: string;
  after?: string;
  revision?: string;
}

function readParams(): { params?: WindowParams; missing: string[] } {
  const q = new URLSearchParams(window.location.search);
  const missing: string[] = [];
  const mode = q.get('mode') === 'blame' ? 'blame' : 'diff';
  const repoRoot = q.get('repoRoot');
  const path = q.get('path');
  if (!repoRoot) missing.push('repoRoot');
  if (!path) missing.push('path');
  const before = q.get('before') ?? undefined;
  const after = q.get('after') ?? undefined;
  const revision = q.get('revision') ?? undefined;
  if (mode === 'diff' && missing.length === 0 && (!before || !after)) {
    // A diff needs both sides; degrade to a hint instead of a broken viewer.
    if (!before) missing.push('before');
    if (!after) missing.push('after');
  }
  if (missing.length) return { missing };
  return { params: { mode, repoRoot: repoRoot!, path: path!, before, after, revision }, missing: [] };
}

/** Diff window: `diff.getDiff` with the context the viewer asks for (3 collapsed / huge expanded). */
function DiffWindow({ repoRoot, path, before, after }: { repoRoot: string; path: string; before: string; after: string }) {
  const fetchDiff = useCallback(
    (context: number) => call<FileDiffResult>('getDiff', { repoRoot, path, before, after, context }, 'diff'),
    [repoRoot, path, before, after],
  );
  return <DiffViewer path={path} fetchDiff={fetchDiff} />;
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
  return <BlameView path={path} lines={lines} content={content} />;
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

  if (!inTauriShell) return <div class="diff-empty">{t('Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.')}</div>;
  if (!params) return <div class="diff-empty">{t('Missing URL parameters: {0}', missing.join(', '))}</div>;

  return (
    <div class="diff-window">
      {params.mode === 'blame' ? (
        <BlameWindow repoRoot={params.repoRoot} path={params.path} revision={params.revision} />
      ) : (
        <DiffWindow repoRoot={params.repoRoot} path={params.path} before={params.before!} after={params.after!} />
      )}
    </div>
  );
}

render(<App />, document.getElementById('app')!);
