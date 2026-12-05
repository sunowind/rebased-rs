// Diff viewer of the standalone diff window and (later) the log / commit diff preview,
// migrated from vendor `src/webview/log/diffView.tsx` (Apache-2.0). Side-by-side rows come
// from diffAlign.ts; modified lines get the word-level `inner` highlight; syntax colors come
// from cmTheme.ts through the lezer parsers of @codemirror/language-data (loaded lazily by
// file extension, skipped for huge diffs to keep the preview fast).

import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import type { DiffHunk, FileDiffResult } from '../types/generated';
import { ActionButton, Separator, Spacer, Toolbar } from '../lib/components';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { persist, persisted } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { alignHunks, hunkSideLines, innerRange, isGap, type Item, type SideRow } from './diffAlign';
import { highlightLines, loadLanguageParser, type CmParser, type SyntaxSegment } from './cmTheme';
import './diff.css';

/** Context lines requested around hunks: 3 when collapsed, effectively unlimited when expanded. */
const COLLAPSED_CONTEXT = 3;
const FULL_CONTEXT = 1_000_000;
/** Diff lines above which the lezer syntax pass is skipped (performance guard). */
const MAX_HIGHLIGHT_LINES = 30_000;

export interface DiffViewerProps {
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
}

/** Per-line syntax segments of both sides, by absolute line number. */
interface SyntaxMaps {
  old: Map<number, SyntaxSegment[]>;
  new: Map<number, SyntaxSegment[]>;
}

function computeSyntax(hunks: DiffHunk[], dark: boolean, parser: CmParser): SyntaxMaps {
  const maps: SyntaxMaps = { old: new Map(), new: new Map() };
  for (const h of hunks) {
    const sides = hunkSideLines(h);
    const oldSegs = highlightLines(parser, sides.old.map(l => l.s), dark);
    sides.old.forEach((l, i) => maps.old.set(l.n, oldSegs[i]));
    const newSegs = highlightLines(parser, sides.new.map(l => l.s), dark);
    sides.new.forEach((l, i) => maps.new.set(l.n, newSegs[i]));
  }
  return maps;
}

/** One code cell: syntax-colored spans with the word-level `inner` range on top. */
function CodeText({ s, segs, innerFrom, innerTo }: { s: string; segs?: SyntaxSegment[]; innerFrom?: number; innerTo?: number }) {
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
  const styleAt = (p: number): string | null => {
    for (const g of segs ?? []) if (p >= g.start && p < g.end) return g.style;
    return null;
  };
  const out: ComponentChildren[] = [];
  for (let i = 0; i < points.length; i++) {
    if (i + 1 >= points.length) break;
    const a = points[i];
    const b = points[i + 1];
    if (b <= a) continue;
    const style = styleAt(a);
    const inner = hasInner && a >= innerFrom! && b <= innerTo!;
    const text = s.slice(a, b);
    out.push(inner ? <span class="inner" style={style ?? undefined}>{text}</span> : style ? <span style={style}>{text}</span> : text);
  }
  return <>{out}</>;
}

function SideBySide({ items, syntax, onExpand }: { items: Item[]; syntax: SyntaxMaps | null; onExpand: () => void }) {
  return (
    <>
      {items.map((it, i) => {
        if (isGap(it)) {
          return (
            <div key={i} class="diff-gap" onClick={onExpand} data-tip={t('Expand')}>
              <span>{it.gap === 1 ? t('{0} unchanged line', 1) : t('{0} unchanged lines', it.gap)}</span>
            </div>
          );
        }
        const [la, lb, ra, rb] = it.kind === 'modified' && it.left && it.right ? innerRange(it.left.s, it.right.s) : [];
        return (
          <div key={i} class={`diff-row ${it.kind}`} data-block={it.block}>
            <span class="ln">{it.left?.n ?? ''}</span>
            <span class={`code left ${it.left ? '' : 'filler'}`}>
              {it.left && <CodeText s={it.left.s} segs={syntax?.old.get(it.left.n)} innerFrom={la} innerTo={lb} />}
            </span>
            <span class="ln">{it.right?.n ?? ''}</span>
            <span class={`code right ${it.right ? '' : 'filler'}`}>
              {it.right && <CodeText s={it.right.s} segs={syntax?.new.get(it.right.n)} innerFrom={ra} innerTo={rb} />}
            </span>
          </div>
        );
      })}
    </>
  );
}

function Unified({ items, syntax, onExpand }: { items: Item[]; syntax: SyntaxMaps | null; onExpand: () => void }) {
  const out: ComponentChildren[] = [];
  let k = 0;
  // Changed blocks: all removed lines first, then all added lines (IntelliJ UnifiedDiffViewer).
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (isGap(it)) {
      out.push(
        <div key={k++} class="diff-gap" onClick={onExpand} data-tip={t('Expand')}>
          <span>{it.gap === 1 ? t('{0} unchanged line', 1) : t('{0} unchanged lines', it.gap)}</span>
        </div>,
      );
      continue;
    }
    if (it.kind === 'equal') {
      out.push(
        <div key={k++} class="diff-row unified equal">
          <span class="ln">{it.left!.n}</span>
          <span class="ln">{it.right!.n}</span>
          <span class="code"><CodeText s={it.left!.s} segs={syntax?.old.get(it.left!.n)} /></span>
        </div>,
      );
      continue;
    }
    const block: SideRow[] = [];
    while (i < items.length && !isGap(items[i]) && (items[i] as SideRow).block === it.block) block.push(items[i++] as SideRow);
    i--;
    for (const r of block)
      if (r.left)
        out.push(
          <div key={k++} class="diff-row unified deleted" data-block={it.block}>
            <span class="ln">{r.left.n}</span>
            <span class="ln" />
            <span class="code"><CodeText s={r.left.s} segs={syntax?.old.get(r.left.n)} /></span>
          </div>,
        );
    for (const r of block)
      if (r.right)
        out.push(
          <div key={k++} class="diff-row unified inserted" data-block={it.block}>
            <span class="ln" />
            <span class="ln">{r.right.n}</span>
            <span class="code"><CodeText s={r.right.s} segs={syntax?.new.get(r.right.n)} /></span>
          </div>,
        );
  }
  return <>{out}</>;
}

/** Side-by-side / unified diff viewer (SimpleDiffViewer / UnifiedDiffViewer). */
export function DiffViewer({ path, oldPath, fetchDiff, onOpenWindow }: DiffViewerProps) {
  const dark = useDark();
  const [diff, setDiff] = useState<FileDiffResult | undefined>();
  const [error, setError] = useState<string | undefined>();
  const [loading, setLoading] = useState(true);
  const [full, setFull] = useState(false);
  const [unified, setUnified] = useState<boolean>(() => persisted('diff.unified', false));
  const [collapseSetting, setCollapseSetting] = useState<boolean>(() => persisted('diff.collapse', true));
  const [current, setCurrent] = useState(-1);
  const [syntax, setSyntax] = useState<SyntaxMaps | null>(null);
  const body = useRef<HTMLDivElement>(null);

  const collapse = collapseSetting && !full;

  // A new file / revision pair starts collapsed again (embedded preview switches in place).
  useEffect(() => setFull(false), [fetchDiff, path, oldPath]);

  useEffect(() => {
    let live = true;
    setLoading(true);
    setError(undefined);
    fetchDiff(collapse ? COLLAPSED_CONTEXT : FULL_CONTEXT)
      .then(r => live && setDiff(r))
      .catch(e => {
        if (!live) return;
        setDiff(undefined);
        setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [fetchDiff, path, oldPath, collapse]);

  const aligned = useMemo(
    () => (diff && !diff.binary && !diff.tooLarge ? alignHunks(diff.hunks, diff.oldTotal, diff.newTotal) : undefined),
    [diff],
  );
  useEffect(() => setCurrent(-1), [aligned]);

  // Syntax highlight of the changed hunks, by file extension (lazy, dark-following, size-capped).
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
    void loadLanguageParser(diff.path).then(parser => {
      if (!live) return;
      setSyntax(parser ? computeSyntax(diff.hunks, dark, parser) : null);
    });
    return () => {
      live = false;
    };
  }, [diff, dark]);

  const go = (dir: 1 | -1) => {
    if (!aligned?.blocks) return;
    const next = Math.max(0, Math.min(aligned.blocks - 1, current + dir));
    setCurrent(next);
    const el = body.current?.querySelector(`[data-block="${next}"]`) as HTMLElement | null;
    if (el && body.current) body.current.scrollTop = el.offsetTop - body.current.clientHeight / 3;
  };

  const title = oldPath && oldPath !== path ? `${oldPath} → ${path}` : path;

  let content: ComponentChildren;
  if (!diff) content = loading ? t('Loading…') : <>{t('Cannot show diff')}{error && <span class="secondary diff-error">{error}</span>}</>;
  else if (diff.binary) content = t('Binary files differ');
  else if (diff.tooLarge) content = t('File is too large to show the difference.');
  else if (!aligned!.items.length) content = t('Contents are identical');
  else content = unified ? <Unified items={aligned!.items} syntax={syntax} onExpand={() => setFull(true)} /> : <SideBySide items={aligned!.items} syntax={syntax} onExpand={() => setFull(true)} />;

  return (
    <div class="diff-viewer">
      <Toolbar class="diff-toolbar">
        <ActionButton icon="general/up" tip={t('Previous Difference')} shortcut="Shift+F7" disabled={!aligned?.blocks || current <= 0} onClick={() => go(-1)} />
        <ActionButton icon="general/down" tip={t('Next Difference')} shortcut="F7" disabled={!aligned?.blocks || current >= (aligned?.blocks ?? 0) - 1} onClick={() => go(1)} />
        {onOpenWindow && <ActionButton icon="general/openNewTab" tip={t('Open in New Window')} onClick={onOpenWindow} />}
        <Separator />
        <ActionButton
          icon={unified ? 'diff/unified' : 'diff/sideBySide'}
          tip={t('Viewer')}
          menu={() => [
            { label: t('Side-by-side viewer'), icon: 'diff/sideBySide', checked: !unified, action: () => {
              setUnified(false);
              persist('diff.unified', false);
            } },
            { label: t('Unified viewer'), icon: 'diff/unified', checked: unified, action: () => {
              setUnified(true);
              persist('diff.unified', true);
            } },
          ]}
        />
        <ActionButton
          icon="actions/unselectAll"
          tip={t('Collapse Unchanged Fragments')}
          toggled={collapseSetting}
          onClick={() => {
            setCollapseSetting(!collapseSetting);
            persist('diff.collapse', !collapseSetting);
          }}
        />
        <Spacer />
        <span class="diff-title">
          <FileIcon path={path} />
          <span>{title}</span>
        </span>
        {aligned && (
          <span class="secondary diff-count">
            {aligned.blocks === 0 ? t('No differences') : aligned.blocks === 1 ? t('{0} difference', 1) : t('{0} differences', aligned.blocks)}
          </span>
        )}
      </Toolbar>
      <div
        class={`diff-body mono ${unified ? 'unified' : 'side'}`}
        ref={body}
        tabIndex={0}
        onKeyDown={e => {
          if (e.key === 'F7') {
            e.preventDefault();
            go(e.shiftKey ? -1 : 1);
          }
        }}
      >
        {typeof content === 'string' ? <div class="diff-empty">{content}</div> : content}
      </div>
    </div>
  );
}
