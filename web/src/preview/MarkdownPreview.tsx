// Markdown preview of one repository document.
//
// `marked.lexer` produces the AST, and the whole render below maps tokens to Preact VNodes: raw
// HTML never becomes markup (it is shown as escaped literal text / a code line), link targets go
// through `isSafeLinkHref`, and images resolve to repository files that the host serves as bytes.
// A ```mermaid fence is handed to <MermaidBlock />, so mermaid stays in its lazy chunk.

import type { ComponentChildren } from 'preact';
import { useEffect, useLayoutEffect, useMemo, useState } from 'preact/hooks';
import { marked } from 'marked';
import { highlightLines, loadLanguageParser, syncSyntaxVars, type SyntaxSegment } from '../diff/cmTheme';
import { t } from '../lib/l10n';
import { commands } from '../lib/rpc';
import { useDark } from '../lib/theme';
import { MermaidBlock } from './MermaidBlock';
import { base64ToBlobUrl, isSafeLinkHref, resolveRelativeRepoPath } from './mediaKind';

/** The subset of the marked token shape this preview consumes (lexer output, not the public API). */
interface MdToken {
  type: string;
  raw?: string;
  text?: string;
  depth?: number;
  href?: string;
  title?: string | null;
  lang?: string;
  ordered?: boolean;
  start?: number;
  checked?: boolean;
  task?: boolean;
  tokens?: MdToken[];
  items?: MdToken[];
  header?: MdCell[];
  rows?: MdCell[][];
}

/** One table cell: an inline token list plus the column alignment of the table. */
interface MdCell extends MdToken {
  align?: string | null;
}

/** Fenced code blocks above this line count skip the syntax pass (a preview stays responsive). */
const MAX_FENCE_LINES = 500;

export interface MarkdownPreviewProps {
  /** Raw Markdown source. */
  content: string;
  /** Repository root of `path`, for the relative images. */
  root: string;
  /** Repository-relative path of the document (resolves and labels relative images). */
  path: string;
  /** Historical revision of a read-only snapshot; empty / undefined for the working tree. */
  rev?: string;
}

interface Ctx {
  root: string;
  path: string;
  rev?: string;
}

/** `syn-*` segments of one line, as plain text and colored spans. */
function renderSegments(text: string, segs?: SyntaxSegment[]): ComponentChildren {
  if (!segs?.length) return text;
  const out: ComponentChildren[] = [];
  let pos = 0;
  for (const seg of segs) {
    if (seg.start > pos) out.push(text.slice(pos, seg.start));
    out.push(<span class={seg.cls}>{text.slice(seg.start, seg.end)}</span>);
    pos = seg.end;
  }
  if (pos < text.length) out.push(text.slice(pos));
  return out;
}

/** Language alias -> file extension, so `loadLanguageParser` can find a lezer parser. */
const LANG_ALIAS: Record<string, string> = {
  js: 'js',
  javascript: 'js',
  jsx: 'jsx',
  ts: 'ts',
  typescript: 'ts',
  tsx: 'tsx',
  sh: 'sh',
  shell: 'sh',
  bash: 'sh',
  zsh: 'zsh',
  yml: 'yml',
  yaml: 'yaml',
  py: 'py',
  python: 'py',
  rs: 'rs',
  rust: 'rs',
  rb: 'rb',
  ruby: 'rb',
  kt: 'kt',
  kotlin: 'kt',
  'c++': 'cpp',
  cpp: 'cpp',
  'c#': 'cs',
  cs: 'cs',
  csharp: 'cs',
  go: 'go',
  golang: 'go',
  json: 'json',
  jsonc: 'json',
  html: 'html',
  css: 'css',
  scss: 'scss',
  less: 'less',
  xml: 'xml',
  sql: 'sql',
  toml: 'toml',
  ini: 'ini',
  md: 'md',
  markdown: 'md',
  diff: 'diff',
  patch: 'diff',
};

/** One fenced code block: language badge plus the lazily highlighted body. */
function CodeBlock({ code, lang }: { code: string; lang?: string }) {
  const dark = useDark();
  const lines = useMemo(() => code.replace(/\n$/, '').split('\n'), [code]);
  const [segs, setSegs] = useState<SyntaxSegment[][] | null>(null);

  useEffect(() => {
    setSegs(null);
    const ext = lang ? LANG_ALIAS[lang.toLowerCase()] : undefined;
    if (!ext || lines.length > MAX_FENCE_LINES) return;
    let live = true;
    void loadLanguageParser(`snippet.${ext}`).then((parser) => {
      if (live && parser) setSegs(highlightLines(parser, lines));
    });
    return () => {
      live = false;
    };
  }, [lang, lines]);

  // The `--syn-*` custom properties the `syn-*` classes resolve (cheap, idempotent).
  useLayoutEffect(() => syncSyntaxVars(dark), [dark]);

  return (
    <div class="preview-code">
      {lang && <span class="preview-code-lang">{lang}</span>}
      <pre class="ui-mono">
        <code>
          {lines.map((line, i) => (
            <>
              {i > 0 && '\n'}
              {renderSegments(line, segs?.[i])}
            </>
          ))}
        </code>
      </pre>
    </div>
  );
}

/** Relative image of the document, fetched from the repository as raw bytes. */
function RepoImage({ ctx, src, alt }: { ctx: Ctx; src: string; alt: string }) {
  const [state, setState] = useState<{ status: 'loading' | 'ready' | 'missing' | 'tooLarge'; url?: string }>({
    status: 'loading',
  });

  useEffect(() => {
    let live = true;
    let created: string | undefined;
    setState({ status: 'loading' });
    void commands
      .repoReadFileBytes({ root: ctx.root, path: src, rev: ctx.rev || undefined })
      .then((res) => {
        if (!live) return;
        // An oversized blob has no payload: the placeholder explains it instead of a broken image.
        if (res.tooLarge) {
          setState({ status: 'tooLarge' });
          return;
        }
        if (!res.base64) {
          setState({ status: 'missing' });
          return;
        }
        created = base64ToBlobUrl(res.base64, res.mime ?? 'application/octet-stream');
        setState({ status: 'ready', url: created });
      })
      .catch(() => {
        if (live) setState({ status: 'missing' });
      });
    return () => {
      live = false;
      if (created) URL.revokeObjectURL(created);
    };
  }, [ctx.root, ctx.rev, src]);

  if (state.status === 'ready' && state.url) {
    return <img class="preview-image-inline" src={state.url} alt={alt} data-tip={src} />;
  }
  const label =
    state.status === 'loading'
      ? t('Loading image…')
      : state.status === 'tooLarge'
        ? t('This image is too large to preview.')
        : t('Image not found: {0}', src);
  const cls = state.status === 'loading' ? 'loading' : state.status === 'tooLarge' ? 'too-large' : 'missing';
  return (
    <span class={`preview-image-placeholder ${cls}`} role="img" aria-label={label} data-tip={src}>
      {label}
    </span>
  );
}

function renderInlines(tokens: MdToken[] | undefined, ctx: Ctx, keyPrefix: string): ComponentChildren[] {
  const out: ComponentChildren[] = [];
  (tokens ?? []).forEach((token, i) => {
    const key = `${keyPrefix}.${i}`;
    out.push(renderInline(token, ctx, key));
  });
  return out;
}

function renderInline(token: MdToken, ctx: Ctx, key: string): ComponentChildren {
  switch (token.type) {
    case 'text':
      return token.tokens?.length ? <>{renderInlines(token.tokens, ctx, key)}</> : (token.text ?? '');
    case 'escape':
      return token.text ?? '';
    case 'strong':
      return <strong key={key}>{renderInlines(token.tokens, ctx, key)}</strong>;
    case 'em':
      return <em key={key}>{renderInlines(token.tokens, ctx, key)}</em>;
    case 'del':
      return <del key={key}>{renderInlines(token.tokens, ctx, key)}</del>;
    case 'codespan':
      return (
        <code class="preview-codespan" key={key}>
          {token.text ?? ''}
        </code>
      );
    case 'br':
      return <br key={key} />;
    case 'link': {
      const label = renderInlines(token.tokens, ctx, key);
      const href = token.href ?? '';
      if (!isSafeLinkHref(href)) return <span key={key}>{token.tokens?.length ? label : (token.text ?? '')}</span>;
      const fragment = href.startsWith('#');
      return (
        <a
          key={key}
          class="preview-link"
          href={href}
          title={token.title ?? undefined}
          {...(fragment ? {} : { target: '_blank', rel: 'noopener noreferrer' })}
        >
          {label}
        </a>
      );
    }
    case 'image': {
      const alt = token.text ?? '';
      const resolved = resolveRelativeRepoPath(ctx.path, token.href ?? '');
      if (resolved) return <RepoImage key={key} ctx={ctx} src={resolved} alt={alt} />;
      // Remote / unsafe targets never reach the network from a preview.
      return (
        <span class="preview-image-external" key={key} data-tip={token.href}>
          {alt || t('External image')}
        </span>
      );
    }
    case 'html':
      return (
        <code class="preview-raw-html" key={key}>
          {token.text ?? token.raw ?? ''}
        </code>
      );
    case 'checkbox':
      // Rendered by the list item itself (read-only GFM task box).
      return null;
    default:
      return token.text ?? '';
  }
}

function alignStyle(align: string | null | undefined) {
  return align ? { textAlign: align as 'left' | 'center' | 'right' } : undefined;
}

function tokenPlainText(tokens: MdToken[] | undefined, fallback = ''): string {
  if (!tokens?.length) return fallback;
  return tokens
    .map((tok) => (tok.tokens?.length ? tokenPlainText(tok.tokens, tok.text ?? '') : (tok.text ?? '')))
    .join('');
}

function headingSlug(text: string): string {
  const slug = text
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase()
    .trim()
    .replace(/[^\p{L}\p{N}\s-]/gu, '')
    .replace(/[\s_-]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return slug || 'section';
}

function createSlugger(): (text: string) => string {
  const counts = new Map<string, number>();
  return (rawText: string) => {
    const base = headingSlug(rawText);
    const count = counts.get(base) ?? 0;
    counts.set(base, count + 1);
    return count === 0 ? base : `${base}-${count}`;
  };
}

function renderList(token: MdToken, ctx: Ctx, key: string, slug: (text: string) => string): ComponentChildren {
  const items = token.items ?? [];
  const children = items.map((item, i) => {
    const itemKey = `${key}.${i}`;
    const tokens = item.tokens ?? [];
    const task = item.task === true || tokens.some((tok) => tok.type === 'checkbox');
    const checked = item.checked === true;
    const body = tokens.filter((tok) => tok.type !== 'checkbox');
    return (
      <li key={itemKey} class={task ? 'preview-task-item' : undefined}>
        {task && (
          <input
            type="checkbox"
            class="preview-task-box"
            checked={checked}
            disabled
            readOnly
            aria-label={checked ? t('Completed task') : t('Open task')}
          />
        )}
        {body.map((tok, j) =>
          tok.type === 'text' || tok.type === 'paragraph' ? (
            <span key={`${itemKey}.${j}`}>{renderInlines(tok.tokens, ctx, `${itemKey}.${j}`)}</span>
          ) : (
            renderBlocks([tok], ctx, `${itemKey}.${j}`, slug)
          ),
        )}
      </li>
    );
  });
  if (token.ordered) {
    const start = typeof token.start === 'number' && token.start !== 1 ? token.start : undefined;
    return (
      <ol key={key} start={start}>
        {children}
      </ol>
    );
  }
  return <ul key={key}>{children}</ul>;
}

function renderTable(token: MdToken, ctx: Ctx, key: string): ComponentChildren {
  const header = token.header ?? [];
  const rows = token.rows ?? [];
  return (
    <div class="preview-table-wrap" key={key}>
      <table class="preview-table">
        <thead>
          <tr>
            {header.map((cell, i) => (
              <th key={i} style={alignStyle(cell.align)}>
                {renderInlines(cell.tokens, ctx, `${key}.h.${i}`)}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, r) => (
            <tr key={r}>
              {row.map((cell, c) => (
                <td key={c} style={alignStyle(cell.align)}>
                  {renderInlines(cell.tokens, ctx, `${key}.${r}.${c}`)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function renderBlocks(
  tokens: MdToken[],
  ctx: Ctx,
  keyPrefix: string,
  slug: (text: string) => string,
): ComponentChildren[] {
  const out: ComponentChildren[] = [];
  tokens.forEach((token, i) => {
    const key = `${keyPrefix}.${i}`;
    switch (token.type) {
      case 'heading': {
        const depth = Math.min(6, Math.max(1, token.depth ?? 1));
        const Heading = `h${depth}` as 'h1';
        const id = slug(tokenPlainText(token.tokens, token.text ?? ''));
        out.push(
          <Heading key={key} id={id}>
            {renderInlines(token.tokens, ctx, key)}
          </Heading>,
        );
        break;
      }
      case 'paragraph':
        out.push(<p key={key}>{renderInlines(token.tokens, ctx, key)}</p>);
        break;
      case 'blockquote':
        out.push(<blockquote key={key}>{renderBlocks(token.tokens ?? [], ctx, key, slug)}</blockquote>);
        break;
      case 'list':
        out.push(renderList(token, ctx, key, slug));
        break;
      case 'table':
        out.push(renderTable(token, ctx, key));
        break;
      case 'hr':
        out.push(<hr key={key} />);
        break;
      case 'code': {
        const code = token.text ?? '';
        if ((token.lang ?? '').toLowerCase() === 'mermaid')
          out.push(<MermaidBlock key={key} code={code} class="preview-mermaid-block" />);
        else out.push(<CodeBlock key={key} code={code} lang={token.lang || undefined} />);
        break;
      }
      case 'html':
        // Raw HTML never becomes markup: it is shown as literal text of a code block.
        out.push(
          <pre class="preview-raw-html-block ui-mono" key={key}>
            <code>{token.text ?? token.raw ?? ''}</code>
          </pre>,
        );
        break;
      case 'space':
        break;
      default:
        if (token.text) out.push(<p key={key}>{token.text}</p>);
        break;
    }
  });
  return out;
}

export function MarkdownPreview({ content, root, path, rev }: MarkdownPreviewProps) {
  const tokens = useMemo(() => marked.lexer(content) as unknown as MdToken[], [content]);
  const ctx = useMemo<Ctx>(() => ({ root, path, rev }), [root, path, rev]);
  if (!tokens.length) return <div class="preview-notice">{t('The document is empty.')}</div>;
  return <div class="preview-markdown">{renderBlocks(tokens, ctx, 'md', createSlugger())}</div>;
}
