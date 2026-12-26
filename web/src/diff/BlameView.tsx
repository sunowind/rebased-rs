// Standalone file blame view ("Annotate with Git Blame"), following IntelliJ's Annotate gutter:
// author / date / short hash per line, colored by commit age (order) or by author, hover shows
// the full commit summary, clicking a line's annotation reports the commit through
// onSelectCommit (the embedding log tab links it to the selected commit).
//
// Only the `.annotate` gutter cell is clickable, so the code stays freely selectable for copying,
// and the rows are windowed (virtual.ts) like the diff view.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import type { BlameLine } from '../types/bindings';
import { ActionButton, Spacer, Toolbar } from '../lib/components';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { externalToolEntries } from '../lib/externalTools';
import { anchorAt, showMenu } from '../lib/menu';
import { persist, persisted } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { highlightLines, loadLanguageParser, syncSyntaxVars, type SyntaxSegment } from './cmTheme';
import { ROW_H, cssVars, uniformRange, useScrollMetrics, widestColumns } from './virtual';
import './diff.css';

const BUCKETS = 8;
/** Blame lines above which the lezer syntax pass is skipped (performance guard). */
const MAX_HIGHLIGHT_LINES = 30_000;

export interface BlameViewProps {
  /** Repository-relative path of the blamed file (title, icon, syntax language). */
  path: string;
  /** Blame of the revision, one entry per line, ordered by `line`. */
  lines: BlameLine[];
  /** Full text of the blamed revision; `lines[i]` annotates its line `lines[i].line`. */
  content?: string | null;
  /** Click on one line's annotation (the outer view links this hash to the log). */
  onSelectCommit?: (hash: string) => void;
  /**
   * Absolute root of the opened repository. When set, right-clicking a line offers
   * "Open in Editor at Line N", "Reveal in Finder" and "Open Remote in Browser".
   */
  repoRoot?: string;
  /**
   * Opens the file in the shell's built-in viewer at the clicked line. The external editor entries
   * of the row menu stay available as the second option.
   */
  onOpenFile?: (root: string, path: string, line?: number) => void;
}

type ColorMode = 'order' | 'author' | 'hide';

const ZERO_HASH = /^0+$/;

/** IntelliJ's annotation date format: short date, e.g. 16/06/2026. */
function shortDate(unixSeconds: number): string {
  const d = new Date(unixSeconds * 1000);
  return `${String(d.getDate()).padStart(2, '0')}/${String(d.getMonth() + 1).padStart(2, '0')}/${d.getFullYear()}`;
}

function firstName(author: string): string {
  const n = author.trim().split(/\s+/)[0] ?? '';
  return n.length > 16 ? n.slice(0, 15) + '…' : n;
}

/** One code line with optional syntax segments (same rendering as the diff rows). */
function CodeText({ s, segs }: { s: string; segs?: SyntaxSegment[] }) {
  if (!s) return <>{'\u00a0'}</>;
  if (!segs?.length) return <>{s}</>;
  const out: ComponentChildren[] = [s.slice(0, segs[0].start)];
  for (let i = 0; i < segs.length; i++) {
    out.push(<span class={segs[i].cls}>{s.slice(segs[i].start, segs[i].end)}</span>);
    out.push(s.slice(segs[i].end, segs[i + 1]?.start ?? s.length));
  }
  return <>{out}</>;
}

export function BlameView({ path, lines, content, onSelectCommit, repoRoot, onOpenFile }: BlameViewProps) {
  const dark = useDark();
  const [colors, setColors] = useState<ColorMode>(() => persisted<ColorMode>('diff.blameColors', 'order'));
  const [segs, setSegs] = useState<SyntaxSegment[][] | null>(null);
  const body = useRef<HTMLDivElement>(null);

  // Theme switch only repaints the `--syn-*` custom properties (cmTheme.ts), no re-highlight.
  useLayoutEffect(() => syncSyntaxVars(dark), [dark]);

  const contentLines = useMemo(() => (typeof content === 'string' ? content.split('\n') : null), [content]);

  // Syntax highlight of the whole file, by extension (lazy, size-capped, theme independent).
  useEffect(() => {
    if (!contentLines || contentLines.length > MAX_HIGHLIGHT_LINES) {
      setSegs(null);
      return;
    }
    let live = true;
    void loadLanguageParser(path).then((parser) => {
      if (!live) return;
      setSegs(parser ? highlightLines(parser, contentLines) : null);
    });
    return () => {
      live = false;
    };
  }, [path, contentLines]);

  // Bucket 0 = newest: the annotation background blends from strong to transparent. Both lookups
  // are Maps built in O(lines) instead of a linear scan per line.
  const authorIndex = useMemo(() => {
    const m = new Map<string, number>();
    if (colors === 'author') for (const l of lines) if (!m.has(l.author)) m.set(l.author, m.size);
    return m;
  }, [lines, colors]);
  const ageRank = useMemo(() => {
    const m = new Map<number, number>();
    if (colors !== 'order') return m;
    const times = [...new Set(lines.map((l) => l.authorTime))].sort((a, b) => b - a);
    for (let i = 0; i < times.length; i++)
      m.set(times[i], times.length <= 1 ? 0 : Math.floor((i * BUCKETS) / times.length));
    return m;
  }, [lines, colors]);

  const bucketOf = (l: BlameLine): number =>
    colors === 'author' ? ((authorIndex.get(l.author) ?? 0) * 3) % BUCKETS : (ageRank.get(l.authorTime) ?? BUCKETS - 1);

  // A popup lives outside this subtree. Retire only our row menu when its source changes.
  const closeRowMenu = useRef<() => void>();
  useLayoutEffect(() => () => closeRowMenu.current?.(), [repoRoot, path, lines]);

  // Right-clicking a line opens the external tool entries with its 1-based line number; an
  // uncommitted (all-zero hash) line has no remote counterpart.
  const rowMenu = (e: MouseEvent, l: BlameLine) => {
    if (!repoRoot) return;
    e.preventDefault();
    const zero = ZERO_HASH.test(l.hash);
    const line = l.line + 1;
    closeRowMenu.current = showMenu(
      [
        // Annotate → the built-in viewer, positioned on the clicked line.
        ...(onOpenFile
          ? [{ label: t('Edit Source'), icon: 'general/edit', action: () => onOpenFile(repoRoot, path, line) }]
          : []),
        { separator: true },
        ...externalToolEntries(
          { root: repoRoot, path, line, hash: zero ? undefined : l.hash },
          {
            remote: !zero,
            remoteLocation: { path: l.filename || path, line: (l.originalLine ?? l.line) + 1 },
          },
        ),
      ],
      anchorAt(e),
      {
        onClose: () => {
          closeRowMenu.current = undefined;
        },
      },
    );
  };

  const { scrollTop, height } = useScrollMetrics(body);
  const [first, last] = uniformRange(lines.length, scrollTop, height);
  const padTop = first * ROW_H;
  const padBottom = (lines.length - last) * ROW_H;
  const codeColumns = useMemo(() => (contentLines ? widestColumns(contentLines) : 0), [contentLines]);
  // Line-number column width follows the largest line number (5+ digits never clip).
  const lineDigits = String(Math.max(9, lines.length)).length;

  let contentView: ComponentChildren;
  if (!contentLines) contentView = <div class="diff-empty">{t('File content is unavailable.')}</div>;
  else {
    const rows: ComponentChildren[] = [];
    for (let i = first; i < last; i++) {
      const l = lines[i];
      const zero = ZERO_HASH.test(l.hash);
      const linked = !!onSelectCommit && !zero;
      const startOfCommit = i === 0 || lines[i - 1].hash !== l.hash;
      const text =
        startOfCommit && !zero ? `${shortDate(l.authorTime)}  ${firstName(l.author)}  ${l.hash.slice(0, 8)}` : '';
      const tip = zero ? undefined : `${l.summary} (${l.author}, ${l.hash.slice(0, 8)})`;
      const annotate = `annotate ${linked ? 'linked' : ''} ${colors !== 'hide' && !zero ? `age-${bucketOf(l)}` : ''}`;
      rows.push(
        <div key={i} class={`blame-row ${zero ? 'uncommitted' : ''}`} onContextMenu={(e) => rowMenu(e, l)}>
          {linked ? (
            <button type="button" class={annotate} data-tip={tip} onClick={() => onSelectCommit!(l.hash)}>
              {text || '\u00a0'}
            </button>
          ) : (
            <span class={annotate} data-tip={tip}>
              {text || '\u00a0'}
            </span>
          )}
          <span class="ln">{l.line + 1}</span>
          <span class="code">
            <CodeText s={contentLines[l.line] ?? ''} segs={segs?.[l.line]} />
          </span>
        </div>,
      );
    }
    contentView = (
      <div
        class="blame-canvas"
        style={cssVars({
          '--diff-code-ch': `${codeColumns + 4}ch`,
          '--diff-ln': `max(60px, calc(${lineDigits}ch + 20px))`,
        })}
      >
        {padTop > 0 && <div style={{ height: `${padTop}px` }} />}
        {rows}
        {padBottom > 0 && <div style={{ height: `${padBottom}px` }} />}
      </div>
    );
  }

  return (
    <div class="diff-viewer blame-viewer">
      <Toolbar class="diff-toolbar">
        <span class="diff-title" data-tip={path}>
          <FileIcon path={path} />
          <span>{path}</span>
        </span>
        <Spacer />
        {repoRoot && onOpenFile && (
          <ActionButton icon="general/edit" tip={t('Edit Source')} onClick={() => onOpenFile(repoRoot, path)} />
        )}
        <ActionButton
          icon="general/settings"
          tip={t('View Options…')}
          menu={() => [
            { separator: true, label: t('Colors') },
            {
              label: t('Order'),
              checked: colors === 'order',
              action: () => {
                setColors('order');
                persist('diff.blameColors', 'order');
              },
            },
            {
              label: t('Author'),
              checked: colors === 'author',
              action: () => {
                setColors('author');
                persist('diff.blameColors', 'author');
              },
            },
            {
              label: t('Hide'),
              checked: colors === 'hide',
              action: () => {
                setColors('hide');
                persist('diff.blameColors', 'hide');
              },
            },
          ]}
        />
      </Toolbar>
      <div class="diff-body ui-mono blame-body" ref={body}>
        {contentView}
      </div>
    </div>
  );
}
