// CodeMirror 6 IntelliJ New UI look for the diff / blame views and the Merge window, migrated
// from vendor `src/webview/merge/theme.ts` (Apache-2.0) onto the shared palette of
// web/src/lib/base.css (body.ij-dark / body.ij-light).
//
// Two consumers share the one syntax table below:
//   - `syntaxTheme()` colors the real CodeMirror editors (Merge window);
//   - `domHighlighter()` colors the DOM-rendered diff / blame rows through `syn-*` classes, whose
//     `--syn-*` custom properties come from `syncSyntaxVars()`. Classes instead of inline
//     `style="color:#..."` keep the theme switch instant: switching appearance only rewrites the
//     custom properties, without re-parsing / re-highlighting a single line.

import { HighlightStyle, type Language, LanguageDescription, syntaxHighlighting } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import type { Extension } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { highlightTree, tags as t, type Highlighter, type Tag } from '@lezer/highlight';

/** A CodeMirror parser (lezer LR or stream); `@lezer/common` stays a transitive dependency. */
export type CmParser = InstanceType<typeof Language>['parser'];

/** Shared code font of the diff / blame rows and the Merge editors (`diff.css` sets the tokens). */
const CODE_FONT_SIZE = 'var(--code-size, 12px)';
const CODE_LINE_HEIGHT = 'var(--code-line-height, 18px)';

/** Editor look of IntelliJ New UI: JetBrains Mono over the base.css palette. */
export const editorTheme: Extension = EditorView.theme({
  '&': {
    height: '100%',
    fontSize: CODE_FONT_SIZE,
    backgroundColor: 'var(--bg-editor)',
    color: 'var(--fg)',
  },
  '.cm-scroller': {
    fontFamily: "'JetBrains Mono', 'SF Mono', Menlo, monospace",
    lineHeight: CODE_LINE_HEIGHT,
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
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': {
    backgroundColor: 'var(--bg-selection) !important',
  },
  // Unfocused editors keep the IntelliJ "inactive selection" gray instead of dropping the selection.
  '&:not(.cm-focused) .cm-selectionBackground': { backgroundColor: 'var(--bg-selection-inactive) !important' },
});

/** One syntax rule of the IntelliJ Dark / Light scheme (vendor merge/theme.ts colors). */
interface SyntaxRule {
  /** Token id: the DOM class `syn-<id>` and the custom property `--syn-<id>` of `diff.css`. */
  id: string;
  tag: Tag | readonly Tag[];
  dark: string;
  light: string;
  fontStyle?: string;
  fontWeight?: string;
  textDecoration?: string;
}

/**
 * IntelliJ Dark / Light syntax colors, the single source of both the CodeMirror and the DOM
 * rendering (`diff.css` only declares the `syn-*` classes / layout, never the colors).
 */
const RULES: readonly SyntaxRule[] = [
  {
    id: 'kw',
    tag: [
      t.keyword,
      t.modifier,
      t.controlKeyword,
      t.operatorKeyword,
      t.definitionKeyword,
      t.moduleKeyword,
      t.bool,
      t.null,
    ],
    dark: '#CF8E6D',
    light: '#0033B3',
  },
  { id: 'str', tag: [t.string, t.special(t.string), t.regexp, t.character], dark: '#6AAB73', light: '#067D17' },
  { id: 'num', tag: [t.number, t.integer, t.float], dark: '#2AACB8', light: '#1750EB' },
  {
    id: 'com',
    tag: [t.comment, t.lineComment, t.blockComment],
    dark: '#7A7E85',
    light: '#8C8C8C',
    fontStyle: 'italic',
  },
  { id: 'doc', tag: t.docComment, dark: '#5F826B', light: '#8C8C8C', fontStyle: 'italic' },
  { id: 'fn', tag: [t.function(t.variableName), t.function(t.propertyName)], dark: '#56A8F5', light: '#00627A' },
  { id: 'type', tag: [t.typeName, t.className, t.namespace], dark: '#BCBEC4', light: '#000000' },
  { id: 'prop', tag: t.propertyName, dark: '#C77DBB', light: '#871094' },
  { id: 'const', tag: [t.constant(t.variableName), t.standard(t.variableName)], dark: '#C77DBB', light: '#871094' },
  { id: 'meta', tag: [t.meta, t.annotation, t.processingInstruction], dark: '#B3AE60', light: '#9E880D' },
  { id: 'tag', tag: t.tagName, dark: '#D5B778', light: '#0033B3' },
  { id: 'attr', tag: t.attributeName, dark: '#BABABA', light: '#174AD4' },
  { id: 'heading', tag: t.heading, dark: '#CF8E6D', light: '#0033B3', fontWeight: 'bold' },
  { id: 'link', tag: t.link, dark: '#6AAB73', light: '#067D17', textDecoration: 'underline' },
  // Light mode needed a darker red than the IntelliJ default to stay readable on white (WCAG AA).
  { id: 'invalid', tag: t.invalid, dark: '#F75464', light: '#C5221F' },
];

const tagsOf = (r: SyntaxRule): readonly Tag[] => (Array.isArray(r.tag) ? r.tag : [r.tag as Tag]);

/** CodeMirror syntax highlighting extension for the given appearance (Merge editors). */
export function syntaxTheme(dark: boolean): Extension {
  return syntaxHighlighting(
    HighlightStyle.define(
      RULES.map((r) => ({
        tag: r.tag,
        color: dark ? r.dark : r.light,
        fontStyle: r.fontStyle,
        fontWeight: r.fontWeight,
        textDecoration: r.textDecoration,
      })),
    ),
  );
}

/**
 * Publishes the syntax colors of the appearance as `--syn-*` custom properties on <html>, which
 * the `syn-*` classes of diff.css resolve. Cheap and idempotent: a theme switch rewrites ~15
 * properties instead of re-highlighting the visible rows. Returns early when nothing changed.
 */
let syncedDark: boolean | undefined;
export function syncSyntaxVars(dark: boolean): void {
  if (syncedDark === dark) return;
  syncedDark = dark;
  const style = document.documentElement.style;
  for (const r of RULES) style.setProperty(`--syn-${r.id}`, dark ? r.dark : r.light);
}

/**
 * Tag -> `syn-*` class highlighter for the DOM-rendered diff / blame rows. The class names never
 * depend on the appearance, so a single instance is cached and reused by every highlight pass.
 */
let classHighlighter: Highlighter | undefined;
function domHighlighter(): Highlighter {
  if (!classHighlighter) {
    classHighlighter = {
      style: (tags) => {
        for (const tag of tags) for (const r of RULES) if (tagsOf(r).includes(tag)) return `syn-${r.id}`;
        return null;
      },
    };
  }
  return classHighlighter;
}

/** One syntax-colored span of a line; offsets are UTF-16 code units within that line. */
export interface SyntaxSegment {
  start: number;
  end: number;
  /** `syn-*` class of the rule; the color comes from the `--syn-*` custom property (diff.css). */
  cls: string;
}

/**
 * Parses the given lines as one fragment and returns the styled segments of each line. The
 * fragment boundaries are less accurate than a whole-file parse (collapsed context is unknown
 * to the frontend), which is the documented Phase 1 trade-off for a preview diff.
 *
 * `highlightTree` emits its tokens in document order, so a monotonic cursor over the line starts
 * clips each token in O(1) amortized instead of the former O(tokens × lines) scan.
 */
export function highlightLines(parser: CmParser | null, lines: readonly string[]): SyntaxSegment[][] {
  const perLine: SyntaxSegment[][] = lines.map(() => []);
  if (!parser || !lines.length) return perLine;
  const starts = new Array<number>(lines.length);
  let offset = 0;
  for (let i = 0; i < lines.length; i++) {
    starts[i] = offset;
    offset += lines[i].length + 1;
  }
  let line = 0;
  highlightTree(parser.parse(lines.join('\n')), domHighlighter(), (from, to, cls) => {
    while (line + 1 < lines.length && starts[line + 1] <= from) line++;
    for (let i = line; i < lines.length; i++) {
      const ls = starts[i];
      if (ls >= to) break;
      const le = ls + lines[i].length;
      if (le <= from) continue;
      const start = Math.max(from, ls) - ls;
      const end = Math.min(to, le) - ls;
      if (end > start) perLine[i].push({ start, end, cls });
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
