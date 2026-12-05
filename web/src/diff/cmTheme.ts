// CodeMirror 6 IntelliJ New UI look for the diff / blame views and the later Merge window,
// migrated from vendor `src/webview/merge/theme.ts` (Apache-2.0) onto the shared palette of
// web/src/lib/base.css (body.ij-dark / body.ij-light). The DOM-rendered diff rows reuse the
// same syntax colors through `domHighlighter` + `highlightLines`, so the lezer parsers of
// `@codemirror/language-data` highlight without mounting full EditorView instances.

import { HighlightStyle, Language, LanguageDescription, syntaxHighlighting } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import type { Extension } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { highlightTree, tags as t, type Highlighter, type Tag } from '@lezer/highlight';

/** A CodeMirror parser (lezer LR or stream); `@lezer/common` stays a transitive dependency. */
export type CmParser = InstanceType<typeof Language>['parser'];

/** Editor look of IntelliJ New UI: JetBrains Mono 13px over the base.css palette. */
export const editorTheme: Extension = EditorView.theme({
  '&': {
    height: '100%',
    fontSize: '13px',
    backgroundColor: 'var(--bg-editor)',
    color: 'var(--fg)',
  },
  '.cm-scroller': {
    fontFamily: "'JetBrains Mono', 'SF Mono', Menlo, monospace",
    lineHeight: '20px',
  },
  '.cm-content': { padding: '0', caretColor: 'var(--accent)' },
  '.cm-line': { padding: '0 8px 0 6px' },
  '.cm-gutters': {
    backgroundColor: 'var(--bg-editor)',
    color: 'var(--fg-secondary)',
    border: 'none',
  },
  '.cm-lineNumbers .cm-gutterElement': { padding: '0 8px 0 12px', minWidth: '36px' },
  '.cm-activeLine': { backgroundColor: 'var(--diff-active-line)' },
  '.cm-activeLineGutter': { backgroundColor: 'transparent', color: 'var(--fg)' },
  '&.cm-focused': { outline: 'none' },
  '.cm-cursor': { borderLeftColor: 'var(--accent)', borderLeftWidth: '2px' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': { backgroundColor: 'var(--bg-selection) !important' },
});

/** One syntax color rule; the single source of both the CodeMirror and the DOM rendering. */
interface SyntaxEntry {
  tag: Tag | readonly Tag[];
  color: string;
  fontStyle?: string;
  fontWeight?: string;
  textDecoration?: string;
}

/** IntelliJ Dark / Light scheme syntax colors (vendor merge/theme.ts). */
function syntaxEntries(dark: boolean): SyntaxEntry[] {
  const c = dark
    ? { kw: '#CF8E6D', str: '#6AAB73', num: '#2AACB8', com: '#7A7E85', fn: '#56A8F5', type: '#BCBEC4', prop: '#C77DBB', meta: '#B3AE60', tag: '#D5B778', attr: '#BABABA', const: '#C77DBB' }
    : { kw: '#0033B3', str: '#067D17', num: '#1750EB', com: '#8C8C8C', fn: '#00627A', type: '#000000', prop: '#871094', meta: '#9E880D', tag: '#0033B3', attr: '#174AD4', const: '#871094' };
  return [
    { tag: [t.keyword, t.modifier, t.controlKeyword, t.operatorKeyword, t.definitionKeyword, t.moduleKeyword, t.bool, t.null], color: c.kw },
    { tag: [t.string, t.special(t.string), t.regexp, t.character], color: c.str },
    { tag: [t.number, t.integer, t.float], color: c.num },
    { tag: [t.comment, t.lineComment, t.blockComment], color: c.com, fontStyle: 'italic' },
    { tag: t.docComment, color: dark ? '#5F826B' : '#8C8C8C', fontStyle: 'italic' },
    { tag: [t.function(t.variableName), t.function(t.propertyName)], color: c.fn },
    { tag: [t.typeName, t.className, t.namespace], color: c.type },
    { tag: [t.propertyName], color: c.prop },
    { tag: [t.constant(t.variableName), t.standard(t.variableName)], color: c.const },
    { tag: [t.meta, t.annotation, t.processingInstruction], color: c.meta },
    { tag: [t.tagName], color: c.tag },
    { tag: [t.attributeName], color: c.attr },
    { tag: t.heading, color: c.kw, fontWeight: 'bold' },
    { tag: t.link, color: c.str, textDecoration: 'underline' },
    { tag: t.invalid, color: '#F75464' },
  ];
}

/** CodeMirror syntax highlighting extension for the given appearance (editors, Merge, ...). */
export function syntaxTheme(dark: boolean): Extension {
  return syntaxHighlighting(HighlightStyle.define(syntaxEntries(dark)));
}

const styleText = (e: SyntaxEntry): string => {
  let s = `color:${e.color}`;
  if (e.fontStyle) s += `;font-style:${e.fontStyle}`;
  if (e.fontWeight) s += `;font-weight:${e.fontWeight}`;
  if (e.textDecoration) s += `;text-decoration:${e.textDecoration}`;
  return s;
};

/**
 * Tag -> inline CSS highlighter for the DOM-rendered diff / blame rows. The returned strings are
 * CSS declarations (no quotes), safe to interpolate into a `style="..."` attribute.
 */
export function domHighlighter(dark: boolean): Highlighter {
  const entries = syntaxEntries(dark).map(e => ({ tags: (Array.isArray(e.tag) ? e.tag : [e.tag]) as readonly Tag[], style: styleText(e) }));
  return {
    style: tags => {
      for (const tag of tags) for (const e of entries) if (e.tags.includes(tag)) return e.style;
      return null;
    },
  };
}

/** One syntax-colored span of a line; offsets are UTF-16 code units within that line. */
export interface SyntaxSegment {
  start: number;
  end: number;
  style: string;
}

/**
 * Parses the given lines as one fragment and returns the styled segments of each line. The
 * fragment boundaries are less accurate than a whole-file parse (collapsed context is unknown
 * to the frontend), which is the documented Phase 1 trade-off for a preview diff.
 */
export function highlightLines(parser: CmParser | null, lines: readonly string[], dark: boolean): SyntaxSegment[][] {
  const perLine: SyntaxSegment[][] = lines.map(() => []);
  if (!parser || !lines.length) return perLine;
  const starts: number[] = [];
  let offset = 0;
  for (const l of lines) {
    starts.push(offset);
    offset += l.length + 1;
  }
  highlightTree(parser.parse(lines.join('\n')), domHighlighter(dark), (from, to, style) => {
    for (let i = 0; i < lines.length; i++) {
      const ls = starts[i];
      const le = ls + lines[i].length;
      if (to <= ls) break;
      if (from >= le) continue;
      const start = Math.max(from, ls) - ls;
      const end = Math.min(to, le) - ls;
      if (end > start) perLine[i].push({ start, end, style });
    }
  });
  for (const segs of perLine) segs.sort((a, b) => a.start - b.start);
  return perLine;
}

/** Finds the CodeMirror language of a file name and lazily loads its parser (null if none / failed). */
export async function loadLanguageParser(path: string): Promise<CmParser | null> {
  const desc = LanguageDescription.matchFilename(languages, path);
  if (!desc) return null;
  try {
    const support = await desc.load();
    return support.language.parser ?? null;
  } catch {
    // A broken / missing language package must not break the diff view.
    return null;
  }
}
