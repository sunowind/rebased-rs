// Standalone file blame view ("Annotate with Git Blame"), following IntelliJ's Annotate gutter:
// author / date / short hash per line, colored by commit age (order) or by author, hover shows
// the full commit summary, clicking a line's annotation reports the commit through
// onSelectCommit (the embedding log tab links it to the selected commit).

import { useEffect, useMemo, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import type { BlameLine } from '../types/generated';
import { ActionButton, Spacer, Toolbar } from '../lib/components';
import { FileIcon } from '../lib/icons';
import { t } from '../lib/l10n';
import { persist, persisted } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { highlightLines, loadLanguageParser, type SyntaxSegment } from './cmTheme';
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
    out.push(<span style={segs[i].style}>{s.slice(segs[i].start, segs[i].end)}</span>);
    out.push(s.slice(segs[i].end, segs[i + 1]?.start ?? s.length));
  }
  return <>{out}</>;
}

export function BlameView({ path, lines, content, onSelectCommit }: BlameViewProps) {
  const dark = useDark();
  const [colors, setColors] = useState<ColorMode>(() => persisted<ColorMode>('diff.blameColors', 'order'));
  const [segs, setSegs] = useState<SyntaxSegment[][] | null>(null);

  const contentLines = useMemo(() => (typeof content === 'string' ? content.split('\n') : null), [content]);

  // Syntax highlight of the whole file, by extension (lazy, dark-following, size-capped).
  useEffect(() => {
    if (!contentLines || contentLines.length > MAX_HIGHLIGHT_LINES) {
      setSegs(null);
      return;
    }
    let live = true;
    void loadLanguageParser(path).then(parser => {
      if (!live) return;
      setSegs(parser ? highlightLines(parser, contentLines, dark) : null);
    });
    return () => {
      live = false;
    };
  }, [path, contentLines, dark]);

  // Bucket 0 = newest: the annotation background blends from strong to transparent.
  const buckets = useMemo(() => {
    const rankOf = new Map<number, number>();
    const authors: string[] = [];
    if (colors === 'order') {
      const times = [...new Set(lines.map(l => l.authorTime))].sort((a, b) => b - a);
      for (let i = 0; i < times.length; i++) rankOf.set(times[i], times.length <= 1 ? 0 : Math.floor((i * BUCKETS) / times.length));
    } else if (colors === 'author') {
      for (const l of lines) if (!authors.includes(l.author)) authors.push(l.author);
    }
    return (l: BlameLine): number => {
      if (colors === 'author') return (Math.max(0, authors.indexOf(l.author)) * 3) % BUCKETS;
      return rankOf.get(l.authorTime) ?? BUCKETS - 1;
    };
  }, [lines, colors]);

  const bgOf = (l: BlameLine): string => {
    if (colors === 'hide' || ZERO_HASH.test(l.hash)) return 'transparent';
    const b = buckets(l);
    const alpha = 0.32 - (b * 0.3) / (BUCKETS - 1);
    return dark ? `rgba(87, 150, 92, ${alpha.toFixed(2)})` : `rgba(32, 138, 60, ${(alpha * 0.7).toFixed(2)})`;
  };

  let body: ComponentChildren;
  if (!contentLines) body = <div class="diff-empty">{t('File content is unavailable.')}</div>;
  else
    body = lines.map((l, i) => {
      const first = i === 0 || lines[i - 1].hash !== l.hash;
      const text = first && !ZERO_HASH.test(l.hash) ? `${shortDate(l.authorTime)}  ${firstName(l.author)}  ${l.hash.slice(0, 8)}` : '';
      const tip = ZERO_HASH.test(l.hash) ? undefined : `${l.summary} (${l.author}, ${l.hash.slice(0, 8)})`;
      return (
        <div
          key={i}
          class={`blame-row ${onSelectCommit && !ZERO_HASH.test(l.hash) ? 'linked' : ''}`}
          onClick={() => onSelectCommit && !ZERO_HASH.test(l.hash) && onSelectCommit(l.hash)}
        >
          <span class="annotate" style={{ backgroundColor: bgOf(l) }} data-tip={tip}>
            {text || '\u00a0'}
          </span>
          <span class="ln">{l.line + 1}</span>
          <span class="code"><CodeText s={contentLines[l.line] ?? ''} segs={segs?.[l.line]} /></span>
        </div>
      );
    });

  return (
    <div class="diff-viewer blame-viewer">
      <Toolbar class="diff-toolbar">
        <span class="diff-title">
          <FileIcon path={path} />
          <span>{path}</span>
        </span>
        <Spacer />
        <ActionButton
          icon="general/settings"
          tip={t('View Options…')}
          menu={() => [
            { separator: true, label: t('Colors') },
            { label: t('Order'), checked: colors === 'order', action: () => { setColors('order'); persist('diff.blameColors', 'order'); } },
            { label: t('Author'), checked: colors === 'author', action: () => { setColors('author'); persist('diff.blameColors', 'author'); } },
            { label: t('Hide'), checked: colors === 'hide', action: () => { setColors('hide'); persist('diff.blameColors', 'hide'); } },
          ]}
        />
      </Toolbar>
      <div class="diff-body mono blame-body">{body}</div>
    </div>
  );
}
