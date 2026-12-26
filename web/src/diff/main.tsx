// Entry point of the standalone diff / blame window (diff.html, Wave 2 P1-E). The host opens
// this window with URL parameters (`mode=diff|blame`, `repoRoot`, `path`, `oldPath` for renames,
// and either `before`+`after` for diffs or `revision` for blame) and the view talks to the host
// over the RPC bridge (`diff.getDiff` / `blame.blameFile`, docs/CONTRACTS.md §7).
//
// Window-level shortcuts: `F7` / `Shift+F7` navigate the diff hunks (forwarded to the viewer as
// a `HUNK_NAV_EVENT`) and `Escape` closes the window while no popup owns the key.
//
// `/diff.html?mock=1` boots the built-in UI sandbox (web/src/dev/mockTauri.ts) and `readParams`
// falls back to the mock file when the URL carries no parameters. The sandbox must install *before*
// `lib/rpc.ts` is evaluated (it captures `inTauriShell` at module-evaluation time), so it and every
// module below it are loaded dynamically after the optional install. `import.meta.env.DEV` folds to
// `false` in the production build, which drops the sandbox (and its fixtures) from web/dist.
import { useCallback, useEffect, useState } from 'preact/hooks';
import { render } from 'preact';
import { useDiffWindowClose } from './windowClose';
import '../lib/base.css';
import './diff.css';
import type { BlameLine } from '../types/bindings';
import { applyTheme } from '../lib/theme';
import { type Language, type Locale, getLanguage, onLocaleChange, setLocale, t } from '../lib/l10n';
import type { HunkNav } from './DiffViewer';
import { historicalRenameOldPath } from './historicalRename';

/** Window parameters of the dev sandbox (`?mock=1`); undefined in the production build. */
interface MockDiffDefaults {
  repoRoot: string;
  path: string;
  before: string;
  after: string;
  revision?: string;
}

let mockDefaults: MockDiffDefaults | undefined;

if (import.meta.env.DEV) {
  const mock = await import('../dev/mockTauri');
  if (mock.installMockTauriIfRequested()) mockDefaults = mock.MOCK_DIFF_DEFAULTS;
}

const { commands, events, listenEvent, inTauriShell, persisted } = await import('../lib/rpc');
const { DiffViewer, HUNK_NAV_EVENT } = await import('./DiffViewer');
const { BlameView } = await import('./BlameView');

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
  const mock = mockDefaults;
  const missing: string[] = [];
  const mode = q.get('mode') === 'blame' ? 'blame' : 'diff';
  const repoRoot = q.get('repoRoot') ?? (mock ? mock.repoRoot : null);
  const path = q.get('path') ?? (mock ? mock.path : null);
  if (!repoRoot) missing.push('repoRoot');
  if (!path) missing.push('path');
  const before = q.get('before') ?? (mock ? mock.before : undefined);
  const after = q.get('after') ?? (mock ? mock.after : undefined);
  const revision = q.get('revision') ?? (mock ? mock.revision : undefined);
  const oldPath = q.get('oldPath') ?? undefined;
  if (mode === 'diff' && missing.length === 0 && (before === undefined || after === undefined)) {
    // A diff needs both sides; degrade to a hint instead of a broken viewer.
    if (before === undefined) missing.push('before');
    if (after === undefined) missing.push('after');
  }
  if (missing.length) return { missing };
  return { params: { mode, repoRoot: repoRoot!, path: path!, oldPath, before, after, revision }, missing: [] };
}

// Keep this explicit raw tree-pair marker in sync with core file_diff.rs.
function isRawTreeRevision(revision: string) {
  return /^(?:[A-Fa-f0-9]{40}|[A-Fa-f0-9]{64})\^\{tree\}$/.test(revision);
}

/** Diff window: `diff.getDiff` with the context the viewer asks for (3 collapsed / huge expanded). */
function DiffWindow({
  repoRoot,
  path,
  oldPath,
  before,
  after,
  onDirtyChange,
  onRegisterSave,
  onError,
}: {
  repoRoot: string;
  path: string;
  oldPath?: string;
  before: string;
  after: string;
  onDirtyChange: (dirty: boolean) => void;
  onRegisterSave: (save: (() => Promise<boolean>) | null) => void;
  onError: (error: unknown) => void;
}) {
  const sourcePath = historicalRenameOldPath(path, oldPath, before, after);
  const fetchDiff = useCallback(
    (context: number) =>
      commands.diffGetDiff({ repoRoot, path, before, after, context, ...(sourcePath ? { oldPath: sourcePath } : {}) }),
    [repoRoot, path, sourcePath, before, after],
  );
  // Immutable snapshots must not expose the local file in an editor or Finder.
  // Keep the root for the diff request but omit it from the viewer's source controls.
  const comparison =
    !!sourcePath ||
    before.startsWith('MERGE:') ||
    after.startsWith('MERGE:') ||
    (isRawTreeRevision(before) && isRawTreeRevision(after));
  // Mirror the host's working-tree sentinels; historical previews keep their own revision.
  const editable = ['', 'LOCAL', 'local', 'WORKTREE', 'worktree'].includes(after.trim());
  return (
    <DiffViewer
      path={path}
      oldPath={oldPath}
      fetchDiff={fetchDiff}
      repoRoot={comparison ? undefined : repoRoot}
      rev={editable ? undefined : after}
      editable={editable}
      onDirtyChange={onDirtyChange}
      onRegisterSave={onRegisterSave}
      onError={onError}
    />
  );
}

/** Blame window: `blame.blameFile` for the annotation, `blame.fileContent` for the code lines. */
function BlameWindow({ repoRoot, path, revision }: { repoRoot: string; path: string; revision?: string }) {
  const [lines, setLines] = useState<BlameLine[] | null>(null);
  const [content, setContent] = useState<string | null>(null);
  const [error, setError] = useState<string | undefined>();

  useEffect(() => {
    let live = true;
    void commands
      .blameBlameFile({ repoRoot, path, revision })
      .then((r) => live && setLines(r))
      .catch((e) => live && setError(e instanceof Error ? e.message : String(e)));
    // The code column is optional: an older host without `fileContent` degrades to the hint.
    void commands
      .blameFileContent({ repoRoot, path, revision })
      .then((c) => live && setContent(c))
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
  const { onDirtyChange, onRegisterSave, onError, notice, confirmation } = useDiffWindowClose(
    inTauriShell,
    params?.path,
  );
  const [appliedLang, setAppliedLang] = useState<Language>(() => getLanguage());

  useEffect(() => onLocaleChange(setAppliedLang), []);
  useEffect(() => {
    const saved = persisted<Locale>('shell.locale', 'system');
    const next: Locale = saved === 'en' || saved === 'zh-cn' ? saved : 'system';
    void setLocale(next);
  }, []);
  useEffect(() => {
    document.documentElement.lang = appliedLang === 'zh-cn' ? 'zh-CN' : 'en';
  }, [appliedLang]);

  // Theme: start from the persisted system appearance, then follow the host's theme state
  // (boot snapshot + live `theme` events; the rpc dispatcher applies them to <body>).
  useEffect(() => {
    if (!inTauriShell) return;
    void commands
      .appGetState()
      .then((s) => applyTheme(s.theme))
      .catch(() => undefined);
    return listenEvent(events.appThemeEvent, (p) => applyTheme(p.theme));
  }, []);

  useEffect(() => {
    if (params) document.title = `${params.path} — Rebased`;
  }, [params?.path]);

  // Window-level keys of the standalone window (the embedded previews keep their own shortcuts).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || document.querySelector('.diff-close-confirm[open], .ui-popup')) return;
      if (e.key === 'F7' && !e.altKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent<HunkNav>(HUNK_NAV_EVENT, { detail: e.shiftKey ? 'previous' : 'next' }));
        return;
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  if (!inTauriShell)
    return (
      <div class="diff-empty">
        {t(
          'Browser preview: the desktop backend is not connected. Run the Rebased desktop app for full functionality.',
        )}
      </div>
    );
  if (!params) return <div class="diff-empty">{t('Missing URL parameters: {0}', missing.join(', '))}</div>;

  return (
    <div class="diff-window">
      {notice}
      {confirmation}
      {params.mode === 'blame' ? (
        <BlameWindow repoRoot={params.repoRoot} path={params.path} revision={params.revision} />
      ) : (
        <DiffWindow
          repoRoot={params.repoRoot}
          path={params.path}
          oldPath={params.oldPath}
          before={params.before!}
          after={params.after!}
          onDirtyChange={onDirtyChange}
          onRegisterSave={onRegisterSave}
          onError={onError}
        />
      )}
    </div>
  );
}

render(<App />, document.getElementById('app')!);
