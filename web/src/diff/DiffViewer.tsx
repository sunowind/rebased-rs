// Diff viewer of the standalone diff window and the embedded log / commit diff preview, migrated
// from vendor `src/webview/log/diffView.tsx` (Apache-2.0). Side-by-side rows come from
// diffAlign.ts; modified lines get the word-level `inner` highlight; syntax colors come from
// cmTheme.ts through the lezer parsers of @codemirror/language-data (loaded lazily by file
// extension, skipped for huge diffs to keep the preview fast). Rows are windowed (virtual.ts), so
// multi-thousand-line diffs mount only the visible slice.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import type { DiffHunk, FileDiffResult } from '../types/bindings';
import { ActionButton, basename, Segmented, Separator, Toolbar } from '../lib/components';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { revealInFinder } from '../lib/externalTools';
import { persist, persisted } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { FileViewer } from '../file/FileViewer';
import { FilePreview } from '../preview/FilePreview';
import { getPreviewKind, isBinaryImage } from '../preview/mediaKind';
import {
  alignHunks,
  hunkSideLines,
  innerRangeCached,
  isGap,
  type Gap,
  type Item,
  type Kind,
  type SideRow,
} from './diffAlign';
import { highlightLines, loadLanguageParser, syncSyntaxVars, type CmParser, type SyntaxSegment } from './cmTheme';
import { GAP_H, ROW_H, cssVars, rowOffsets, rowTop, useScrollMetrics, visibleRange, widestColumns } from './virtual';
import './diff.css';

/** Context lines requested around hunks: 3 when collapsed, effectively unlimited when expanded. */
const COLLAPSED_CONTEXT = 3;
const FULL_CONTEXT = 1_000_000;
/** Diff lines above which the lezer syntax pass is skipped (performance guard). */
const MAX_HIGHLIGHT_LINES = 30_000;

/** Window-level hunk navigation of the standalone diff window (`F7` / `Shift+F7`, see main.tsx). */
export const HUNK_NAV_EVENT = 'rebased:diff-hunk';
export type HunkNav = 'next' | 'previous';

export interface DiffViewerProps {
  onDirtyChange?: (dirty: boolean) => void;
  onRegisterSave?: (save: (() => Promise<boolean>) | null) => void;
  onError?: (err: unknown) => void;
  /** Repository-relative path of the new side (also selects the syntax language). */
  path: string;
  /** Old path for renames / copies. */
  oldPath?: string;
  /**
   * Fetches the diff with the given amount of unchanged context lines. Called again with a
   * huge context when the user expands a collapsed fragment.
   */
  fetchDiff: (context: number) => Promise<FileDiffResult>;
  /** Optional toolbar action: opens this diff in the standalone diff window. */
  onOpenWindow?: () => void;
  /**
   * Absolute root of the opened repository. When set, the toolbar offers "Reveal in Finder" (and
   * "Edit Source" when `onOpenFile` is provided); the host validates the path against the opened
   * repos.
   */
  repoRoot?: string;
  /**
   * Opens this file in the shell's built-in viewer (`file` tab). External editors remain available
   * from context menus and binary / oversized fallbacks.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
  /**
   * Historical revision of the previewed snapshot (`Diff | Preview`): the rich media preview reads
   * the blob of this revision. Leave empty / undefined for the working tree.
   */
  rev?: string;
  /**
   * `true` for a working-tree diff, which can additionally switch to the embedded editor
   * (`Diff | Preview | Edit`). Commit snapshots are read-only and stay at `Diff | Preview`.
   */
  editable?: boolean;
  /** Optional file-level navigation across sibling changed files (Previous / Next File). */
  onPrevFile?: () => void;
  onNextFile?: () => void;
  canPrevFile?: boolean;
  canNextFile?: boolean;
}

/** Toolbar surfaces of the viewer: the diff itself, the rich media preview, the embedded editor. */
type ViewerMode = 'diff' | 'preview' | 'edit';

/** Per-line syntax segments of both sides, by absolute line number. */
interface SyntaxMaps {
  old: Map<number, SyntaxSegment[]>;
  new: Map<number, SyntaxSegment[]>;
}

function computeSyntax(hunks: DiffHunk[], parser: CmParser): SyntaxMaps {
  const maps: SyntaxMaps = { old: new Map(), new: new Map() };
  for (const h of hunks) {
    const sides = hunkSideLines(h);
    const oldSegs = highlightLines(
      parser,
      sides.old.map((l) => l.s),
    );
    sides.old.forEach((l, i) => maps.old.set(l.n, oldSegs[i]));
    const newSegs = highlightLines(
      parser,
      sides.new.map((l) => l.s),
    );
    sides.new.forEach((l, i) => maps.new.set(l.n, newSegs[i]));
  }
  return maps;
}

/** One visual row of either layout; `sign` is the unified `+` / `-` / ` ` marker column. */
interface ViewRow {
  kind: Kind;
  block?: number;
  left?: { n: number; s: string };
  right?: { n: number; s: string };
  sign?: string;
}

type ViewItem = ViewRow | Gap;

interface View {
  /** Rows in paint order (the unified layout moves removed lines before the added ones). */
  rows: ViewItem[];
  /** First painted row of every change block, for Next / Previous Difference. */
  blockRow: Map<number, number>;
  blocks: number;
}

/**
 * Flattens the aligned items into the rows of the active layout. Building this list once makes
 * the windowed rendering trivial: every layout row is one row on screen, gaps included.
 */
function buildView(items: Item[], blocks: number, unified: boolean): View {
  const rows: ViewItem[] = [];
  const blockRow = new Map<number, number>();
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (isGap(it)) {
      rows.push(it);
      continue;
    }
    if (it.block !== undefined && !blockRow.has(it.block)) blockRow.set(it.block, rows.length);
    if (!unified) {
      rows.push(it);
      continue;
    }
    if (it.kind === 'equal') {
      rows.push({ kind: 'equal', left: it.left, right: it.right, sign: ' ' });
      continue;
    }
    // Changed block: all removed lines first, then all added lines (IntelliJ UnifiedDiffViewer).
    const block_: SideRow[] = [];
    while (i < items.length && !isGap(items[i]) && (items[i] as SideRow).block === it.block)
      block_.push(items[i++] as SideRow);
    i--;
    for (const r of block_) if (r.left) rows.push({ kind: 'deleted', block: it.block, left: r.left, sign: '-' });
    for (const r of block_) if (r.right) rows.push({ kind: 'inserted', block: it.block, right: r.right, sign: '+' });
  }
  return { rows, blockRow, blocks };
}

/** Every code line of a view, for the widest-line measurement (generator: no intermediate array). */
function* codeLines(rows: ViewItem[]): Generator<string> {
  for (const it of rows) {
    if (isGap(it)) continue;
    yield it.left?.s ?? '';
    yield it.right?.s ?? '';
  }
}

/** One code cell: syntax-colored spans with the word-level `inner` range on top. */
function CodeText({
  s,
  segs,
  innerFrom,
  innerTo,
}: {
  s: string;
  segs?: SyntaxSegment[];
  innerFrom?: number;
  innerTo?: number;
}) {
  if (!s) return <>{'\u00a0'}</>;
  const hasInner = innerFrom !== undefined && innerTo !== undefined && innerTo > innerFrom;
  if (!segs?.length && !hasInner) return <>{s}</>;
  const cuts = new Set<number>([0, s.length]);
  for (const g of segs ?? []) {
    cuts.add(g.start);
    cuts.add(g.end);
  }
  if (hasInner) {
    cuts.add(innerFrom!);
    cuts.add(innerTo!);
  }
  const points = [...cuts].sort((a, b) => a - b);
  // Cut points are ascending, so one cursor over the sorted segments replaces a per-point scan.
  let si = 0;
  const classAt = (p: number): string | undefined => {
    while (segs && si < segs.length && segs[si].end <= p) si++;
    const g = segs?.[si];
    return g && p >= g.start && p < g.end ? g.cls : undefined;
  };
  const out: ComponentChildren[] = [];
  for (let i = 0; i + 1 < points.length; i++) {
    const a = points[i];
    const b = points[i + 1];
    if (b <= a) continue;
    const cls = classAt(a);
    const inner = hasInner && a >= innerFrom! && b <= innerTo!;
    const text = s.slice(a, b);
    if (!cls && !inner) out.push(text);
    else out.push(<span class={cls ? (inner ? `${cls} inner` : cls) : 'inner'}>{text}</span>);
  }
  return <>{out}</>;
}

interface RowsProps {
  rows: ViewItem[];
  /** Half-open row range of the windowed rendering. */
  from: number;
  to: number;
  syntax: SyntaxMaps | null;
  /** Change block selected by F7, highlighted as a whole. */
  current: number;
  onExpand: () => void;
}

function rowClass(kind: string, block: number | undefined, current: number): string {
  return `diff-row ${kind} ${block !== undefined && block === current ? 'current' : ''}`;
}

function GapRow({ gap, onExpand }: { gap: number; onExpand: () => void }) {
  return (
    <button type="button" class="diff-gap" onClick={onExpand} data-tip={t('Expand')} aria-label={t('Expand')}>
      <span>{gap === 1 ? t('{0} unchanged line', 1) : t('{0} unchanged lines', gap)}</span>
    </button>
  );
}

function SideBySide({ rows, from, to, syntax, current, onExpand }: RowsProps) {
  const out: ComponentChildren[] = [];
  for (let i = from; i < to; i++) {
    const it = rows[i];
    if (isGap(it)) {
      out.push(<GapRow key={i} gap={it.gap} onExpand={onExpand} />);
      continue;
    }
    const [la, lb, ra, rb] =
      it.kind === 'modified' && it.left && it.right ? innerRangeCached(it.left.s, it.right.s) : [];
    out.push(
      <div key={i} class={rowClass(it.kind, it.block, current)} data-block={it.block}>
        <span class="ln">{it.left?.n ?? ''}</span>
        <span class={`code left ${it.left ? '' : 'filler'}`}>
          {it.left && <CodeText s={it.left.s} segs={syntax?.old.get(it.left.n)} innerFrom={la} innerTo={lb} />}
        </span>
        <span class="ln">{it.right?.n ?? ''}</span>
        <span class={`code right ${it.right ? '' : 'filler'}`}>
          {it.right && <CodeText s={it.right.s} segs={syntax?.new.get(it.right.n)} innerFrom={ra} innerTo={rb} />}
        </span>
      </div>,
    );
  }
  return <>{out}</>;
}

function Unified({ rows, from, to, syntax, current, onExpand }: RowsProps) {
  const out: ComponentChildren[] = [];
  for (let i = from; i < to; i++) {
    const it = rows[i];
    if (isGap(it)) {
      out.push(<GapRow key={i} gap={it.gap} onExpand={onExpand} />);
      continue;
    }
    // The unified layout only fills the side of the row that exists on the new / old revision.
    const line = it.sign === '+' ? it.right : it.left;
    const segs = it.sign === '+' ? syntax?.new.get(it.right!.n) : syntax?.old.get(it.left!.n);
    out.push(
      <div key={i} class={`${rowClass(it.kind, it.block, current)} unified`} data-block={it.block}>
        <span class="ln">{it.left?.n ?? ''}</span>
        <span class="ln">{it.right?.n ?? ''}</span>
        <span class="sign">{it.sign ?? ' '}</span>
        <span class="code">{line && <CodeText s={line.s} segs={segs} />}</span>
      </div>,
    );
  }
  return <>{out}</>;
}

/** Side-by-side / unified diff viewer (SimpleDiffViewer / UnifiedDiffViewer). */
export function DiffViewer({
  path,
  oldPath,
  fetchDiff,
  onOpenWindow,
  repoRoot,
  onOpenFile,
  rev,
  editable = false,
  onPrevFile,
  onNextFile,
  canPrevFile,
  canNextFile,
  onDirtyChange,
  onRegisterSave,
  onError,
}: DiffViewerProps) {
  const dark = useDark();
  const previewKind = getPreviewKind(path);
  /** Rich media preview is offered for a previewable file of a known repository. */
  // Shelf Show Diff supplies a raw blob. It has no revision:path for FilePreview,
  // and the working tree must not be offered as an editor for that snapshot.
  const shelfBlob = rev?.endsWith('^{blob}');
  const canPreview = !!repoRoot && !shelfBlob && previewKind !== 'none';
  /** The embedded editor in the segmented switch is for writable working-tree previewable diffs. */
  const canEdit = canPreview && editable && !isBinaryImage(path);
  /**
   * Standalone diff windows have no shell tab strip (`onOpenFile` is omitted): offer an inline
   * toggle into the embedded `<FileViewer />` for the working-tree file on disk instead of jumping
   * out to an external editor.
   */
  const canInlineEdit = !!repoRoot && !shelfBlob && !onOpenFile && !isBinaryImage(path);
  const [mode, setMode] = useState<ViewerMode>('diff');
  /** The embedded editor mounts on its first use and then stays alive (see the render below). */
  const [editMounted, setEditMounted] = useState(false);
  /** Bumped by a successful save of the embedded editor, so the diff is recomputed. */
  const [diffToken, setDiffToken] = useState(0);
  // A new request can reuse the same visible path in a different repository/revision.
  // Never present the previous request's bytes or error under the new target.
  const request = useMemo(() => ({ fetchDiff }), [fetchDiff, repoRoot, path, oldPath, rev]);
  const [loaded, setLoaded] = useState<{ request: typeof request; diff: FileDiffResult }>();
  const [failure, setFailure] = useState<{ request: typeof request; message: string }>();
  const [fetching, setFetching] = useState(true);
  const diff = loaded?.request === request ? loaded.diff : undefined;
  const error = failure?.request === request ? failure.message : undefined;
  const loading = fetching || (!diff && error === undefined);
  const [full, setFull] = useState(false);
  const [unified, setUnified] = useState<boolean>(() => persisted('diff.unified', false));
  const [collapseSetting, setCollapseSetting] = useState<boolean>(() => persisted('diff.collapse', true));
  const [wrap, setWrap] = useState<boolean>(() => persisted('diff.wrap', false));
  const [current, setCurrent] = useState(-1);
  const [syntax, setSyntax] = useState<SyntaxMaps | null>(null);
  const body = useRef<HTMLDivElement>(null);

  const collapse = collapseSetting && !full;

  // Syntax colors as `--syn-*` custom properties: a theme switch repaints the existing rows, it
  // never re-parses / re-highlights them (cmTheme.ts).
  useLayoutEffect(() => syncSyntaxVars(dark), [dark]);

  // A new file / revision pair starts collapsed again (embedded preview switches in place).
  useEffect(() => setFull(false), [fetchDiff, path, oldPath]);

  // oldPath belongs to the comparison, not the writable document. A rename becoming
  // untracked must refresh the hunks above without discarding edits to the same file.
  useEffect(() => {
    setMode('diff');
    setEditMounted(false);
  }, [repoRoot, path, rev]);

  // The editor stays mounted once it was shown, so an unsaved buffer survives a mode switch.
  useEffect(() => {
    if (mode === 'edit') setEditMounted(true);
  }, [mode]);

  useEffect(() => {
    let live = true;
    setFetching(true);
    setFailure(undefined);
    request
      .fetchDiff(collapse ? COLLAPSED_CONTEXT : FULL_CONTEXT)
      .then((diff) => live && setLoaded({ request, diff }))
      .catch((e) => {
        if (!live) return;
        setLoaded(undefined);
        setFailure({ request, message: e instanceof Error ? e.message : String(e) });
      })
      .finally(() => live && setFetching(false));
    return () => {
      live = false;
    };
  }, [request, collapse, diffToken]);

  const aligned = useMemo(
    () => (diff && !diff.binary && !diff.tooLarge ? alignHunks(diff.hunks, diff.oldTotal, diff.newTotal) : undefined),
    [diff],
  );
  const view = useMemo(
    () => (aligned ? buildView(aligned.items, aligned.blocks, unified) : undefined),
    [aligned, unified],
  );
  useEffect(() => setCurrent(-1), [view]);

  // Syntax highlight of the changed hunks, by file extension (lazy, size-capped, theme independent).
  useEffect(() => {
    if (!diff || diff.binary || diff.tooLarge || !diff.hunks.length) {
      setSyntax(null);
      return;
    }
    let count = 0;
    for (const h of diff.hunks) count += h.lines.length;
    if (count > MAX_HIGHLIGHT_LINES) {
      setSyntax(null);
      return;
    }
    let live = true;
    void loadLanguageParser(diff.path).then((parser) => {
      if (!live) return;
      setSyntax(parser ? computeSyntax(diff.hunks, parser) : null);
    });
    return () => {
      live = false;
    };
  }, [diff]);

  // Row geometry (gaps are taller than code rows) and the widest line of the diff, which sizes
  // the horizontally scrolled canvas.
  const offsets = useMemo(
    () => (view ? rowOffsets(view.rows.map((it) => (isGap(it) ? GAP_H : ROW_H))) : undefined),
    [view],
  );
  const codeColumns = useMemo(() => (view ? widestColumns(codeLines(view.rows)) : 0), [view]);
  // The line-number column grows with the largest line number of the diff (5+ digits never clip).
  const lineDigits = useMemo(() => String(Math.max(9, diff?.oldTotal ?? 0, diff?.newTotal ?? 0)).length, [diff]);

  const { scrollTop, height } = useScrollMetrics(body);
  // Soft-wrapped rows have intrinsic heights, so the windowed rendering only runs in nowrap mode.
  const [first, last] = wrap || !offsets ? [0, view?.rows.length ?? 0] : visibleRange(offsets, scrollTop, height);
  const padTop = offsets?.[first] ?? 0;
  const padBottom = offsets ? (offsets[offsets.length - 1] ?? 0) - (offsets[last] ?? 0) : 0;

  const go = useCallback(
    (dir: 1 | -1) => {
      const blocks = view?.blocks ?? 0;
      if (!blocks || !offsets) return;
      const next = Math.max(0, Math.min(blocks - 1, current + dir));
      setCurrent(next);
      const el = body.current;
      const index = view?.blockRow.get(next);
      if (el && index !== undefined) el.scrollTop = Math.max(0, rowTop(offsets, index) - el.clientHeight / 3);
    },
    [view, offsets, current],
  );

  // F7 / Shift+F7 arrive as window events from the standalone window (main.tsx); the embedded
  // preview stays free of global shortcuts.
  useEffect(() => {
    const onNav = (e: Event) => go((e as CustomEvent<HunkNav>).detail === 'previous' ? -1 : 1);
    window.addEventListener(HUNK_NAV_EVENT, onNav);
    return () => window.removeEventListener(HUNK_NAV_EVENT, onNav);
  }, [go]);

  const title = oldPath && oldPath !== path ? `${oldPath} → ${path}` : path;

  let content: ComponentChildren;
  if (!diff)
    content = loading ? (
      t('Loading…')
    ) : (
      <>
        {t('Cannot show diff')}
        {error && <span class="ui-secondary diff-error">{error}</span>}
      </>
    );
  else if (diff.binary) content = t('Binary files differ');
  else if (diff.tooLarge) content = t('File is too large to show the difference.');
  else if (!view?.rows.length) content = t('Contents are identical');
  else {
    const rows = { rows: view.rows, from: first, to: last, syntax, current, onExpand: () => setFull(true) };
    content = (
      <div
        class="diff-canvas"
        style={cssVars({
          '--diff-code-ch': `${codeColumns + 4}ch`,
          '--diff-ln': `max(60px, calc(${lineDigits}ch + 20px))`,
        })}
      >
        {padTop > 0 && <div style={{ height: `${padTop}px` }} />}
        {unified ? <Unified {...rows} /> : <SideBySide {...rows} />}
        {padBottom > 0 && <div style={{ height: `${padBottom}px` }} />}
      </div>
    );
  }

  return (
    <div class="diff-viewer">
      <Toolbar class="diff-toolbar diff-compare-toolbar">
        <div class="diff-heading">
          <span class="diff-title" data-tip={title} title={title}>
            <FileIcon path={path} />
            <span>{basename(path)}</span>
          </span>
          {mode === 'diff' && view && (
            <span class="ui-secondary diff-count">
              {view.blocks === 0
                ? t('No differences')
                : current >= 0 && current < view.blocks
                  ? t('Difference {0} of {1}', current + 1, view.blocks)
                  : view.blocks === 1
                    ? t('{0} difference', 1)
                    : t('{0} differences', view.blocks)}
            </span>
          )}
        </div>
        {canPreview && (
          <Segmented
            value={mode}
            ariaLabel={t('View Mode')}
            onChange={setMode}
            options={[
              { value: 'diff' as const, label: t('Diff'), icon: 'diff/sideBySide' },
              { value: 'preview' as const, label: t('Preview'), icon: 'general/editorPreview' },
              ...(canEdit ? [{ value: 'edit' as const, label: t('Edit'), icon: 'general/edit' }] : []),
            ]}
          />
        )}
        {mode === 'diff' && (
          <>
            <div class="diff-nav" role="group" aria-label={t('Difference navigation')}>
              <ActionButton
                icon="general/up"
                tip={t('Previous Difference')}
                shortcut="Shift+F7"
                disabled={!view?.blocks || current <= 0}
                onClick={() => go(-1)}
              />
              <ActionButton
                icon="general/down"
                tip={t('Next Difference')}
                shortcut="F7"
                disabled={!view?.blocks || current >= (view?.blocks ?? 0) - 1}
                onClick={() => go(1)}
              />
            </div>
            {(onPrevFile || onNextFile) && (
              <div class="diff-nav diff-nav-files" role="group" aria-label={t('File navigation')}>
                <ActionButton
                  icon="general/left"
                  tip={t('Previous File')}
                  disabled={!onPrevFile || !canPrevFile}
                  onClick={onPrevFile}
                />
                <ActionButton
                  icon="general/right"
                  tip={t('Next File')}
                  disabled={!onNextFile || !canNextFile}
                  onClick={onNextFile}
                />
              </div>
            )}
            {onOpenWindow && (
              <ActionButton icon="general/openNewTab" tip={t('Open in New Window')} onClick={onOpenWindow} />
            )}
            <Separator />
            <ActionButton
              icon={unified ? 'diff/unified' : 'diff/sideBySide'}
              tip={t('Viewer')}
              menu={() => [
                {
                  label: t('Side-by-side viewer'),
                  icon: 'diff/sideBySide',
                  checked: !unified,
                  action: () => {
                    setUnified(false);
                    persist('diff.unified', false);
                  },
                },
                {
                  label: t('Unified viewer'),
                  icon: 'diff/unified',
                  checked: unified,
                  action: () => {
                    setUnified(true);
                    persist('diff.unified', true);
                  },
                },
              ]}
            />
            <ActionButton
              icon="actions/unselectAll"
              tip={t('Collapse Unchanged Fragments')}
              toggled={collapse}
              onClick={() => {
                // A gap click only expanded this view. Toggle what is visible now.
                setFull(false);
                setCollapseSetting(!collapse);
                persist('diff.collapse', !collapse);
              }}
            />
            <ActionButton
              icon="general/softWrap"
              tip={t('Soft Wrap')}
              toggled={wrap}
              onClick={() => {
                setWrap(!wrap);
                persist('diff.wrap', !wrap);
              }}
            />
          </>
        )}
        {repoRoot && (
          <>
            {onOpenFile && (
              <ActionButton
                icon="general/edit"
                tip={t('Edit Source')}
                shortcut="F4"
                onClick={() => onOpenFile(repoRoot, path)}
              />
            )}
            {!onOpenFile && canInlineEdit && !canEdit && (
              <ActionButton
                icon="general/edit"
                tip={t('Edit Source')}
                toggled={mode === 'edit'}
                onClick={() => setMode((m) => (m === 'edit' ? 'diff' : 'edit'))}
              />
            )}
            <ActionButton
              icon="nodes/folder"
              tip={t('Reveal in Finder')}
              onClick={() => revealInFinder({ root: repoRoot, path })}
            />
          </>
        )}
      </Toolbar>
      <div
        class={`diff-body ui-mono ${unified ? 'unified' : 'side'} ${wrap ? 'wrap' : ''} ${mode === 'diff' ? '' : 'hidden'}`}
        ref={body}
        tabIndex={0}
        onKeyDown={(e) => {
          // F4 belongs to this focused preview only, never a log tree or hidden tab.
          if (
            !onOpenFile ||
            !repoRoot ||
            mode !== 'diff' ||
            e.key !== 'F4' ||
            e.defaultPrevented ||
            e.ctrlKey ||
            e.metaKey ||
            e.altKey ||
            e.shiftKey ||
            e.repeat ||
            e.isComposing ||
            e.keyCode === 229 ||
            !e.currentTarget.contains(document.activeElement) ||
            e.currentTarget.closest('.tab-view:not(.active), [inert]') ||
            document.querySelector('.ui-popup, [role="dialog"], dialog[open]')
          )
            return;
          e.preventDefault();
          e.stopPropagation();
          onOpenFile(repoRoot, path);
        }}
      >
        {typeof content === 'string' ? <div class="diff-empty">{content}</div> : content}
      </div>
      {canPreview && mode === 'preview' && (
        <div class="diff-embedded">
          <FilePreview root={repoRoot!} path={path} rev={rev} />
        </div>
      )}
      {/* Mounted from the first `Edit` on and kept alive afterwards: an unsaved editor buffer must
          never be lost by switching back to the diff or the preview. */}
      {(canEdit || canInlineEdit) && editMounted && (
        <div class={`diff-embedded ${mode === 'edit' ? '' : 'hidden'}`}>
          <FileViewer
            root={repoRoot!}
            path={path}
            initialEdit
            embedded
            active={mode === 'edit'}
            onSaved={() => setDiffToken((n) => n + 1)}
            onDirtyChange={onDirtyChange}
            onRegisterSave={onRegisterSave}
            onError={onError}
          />
        </div>
      )}
    </div>
  );
}
