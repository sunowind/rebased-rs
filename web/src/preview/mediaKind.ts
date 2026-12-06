// Classification and URI helpers of the rich media preview (Phase 3B).
//
// Every decision here is a pure path / URI question, kept out of the components so the preview
// dispatcher, the toolbar mode switches and the tests share one source of truth instead of each
// re-deriving file extensions and re-inventing the link safety rules.

/** Preview surface that can be rendered for one repository path. */
export type PreviewKind = 'markdown' | 'mermaid' | 'image' | 'csv' | 'none';

const MARKDOWN_EXT = new Set(['md', 'mdx', 'markdown']);
const MERMAID_EXT = new Set(['mmd', 'mermaid']);
const CSV_EXT = new Set(['csv', 'tsv']);
/** Raster images: served as raw bytes only, never decoded as text. */
const RASTER_EXT = new Set(['png', 'jpg', 'jpeg', 'webp', 'gif', 'ico', 'bmp', 'avif']);
/** Every image the preview can show; SVG is here on purpose (see `isBinaryImage`). */
const IMAGE_EXT = new Set([...RASTER_EXT, 'svg']);

/** Lower-case extension of a repository path, without the dot (`''` when there is none). */
export function extensionOf(path: string): string {
  const base = path.slice(path.lastIndexOf('/') + 1).toLowerCase();
  const dot = base.lastIndexOf('.');
  return dot > 0 ? base.slice(dot + 1) : '';
}

/** The preview surface of a path; `'none'` means the plain code view stays the only mode. */
export function getPreviewKind(path: string): PreviewKind {
  const ext = extensionOf(path);
  if (MARKDOWN_EXT.has(ext)) return 'markdown';
  if (MERMAID_EXT.has(ext)) return 'mermaid';
  if (IMAGE_EXT.has(ext)) return 'image';
  if (CSV_EXT.has(ext)) return 'csv';
  return 'none';
}

/**
 * True for raster images, which have no text form at all. `.svg` is deliberately `false`: an SVG
 * is editable source text that *also* renders as an image, so the viewer keeps its code mode.
 */
export function isBinaryImage(path: string): boolean {
  return RASTER_EXT.has(extensionOf(path));
}

/** True when the path is served as a tab separated table instead of comma separated. */
export function isTabSeparated(path: string): boolean {
  return extensionOf(path) === 'tsv';
}

/** Scheme prefix of an absolute URI (`http:`, `data:`, `javascript:`, `c:` for Windows drives). */
const SCHEME = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;

/** A `.git` directory segment anywhere in the resolved path (case-insensitive: macOS volumes are). */
const GIT_SEGMENT = /(^|\/)\.git(\/|$)/i;

/**
 * Resolves an image / link target of a Markdown document to a repository-relative path.
 *
 * `null` is returned for everything that is not a file inside the repository: scheme URLs
 * (`http:`, `https:`, `data:`, `mailto:`, `javascript:`, `c:`), protocol-relative `//host/x`,
 * fragment-only `#anchor`, paths that climb above the repository root and anything under `.git/`.
 * Query strings and fragments are dropped and percent escapes are decoded.
 */
export function resolveRelativeRepoPath(docPath: string, href: string): string | null {
  const raw = href.trim();
  if (!raw || raw.startsWith('#') || raw.startsWith('//')) return null;
  if (SCHEME.test(raw)) return null;
  const cut = raw.search(/[?#]/);
  const withoutSuffix = cut >= 0 ? raw.slice(0, cut) : raw;
  if (!withoutSuffix) return null;
  let decoded: string;
  try {
    decoded = decodeURIComponent(withoutSuffix);
  } catch {
    // Malformed escapes: refuse to guess a path.
    return null;
  }
  if (decoded.includes('\0') || decoded.includes('\\')) return null;
  // A leading slash is repository-relative (git paths never start at the filesystem root).
  const parts = decoded.startsWith('/') ? [] : docPath.split('/').filter(Boolean).slice(0, -1);
  for (const segment of decoded.replace(/^\/+/, '').split('/')) {
    if (!segment || segment === '.') continue;
    if (segment === '..') {
      if (!parts.length) return null;
      parts.pop();
      continue;
    }
    if (segment.toLowerCase() === '.git') return null;
    parts.push(segment);
  }
  if (!parts.length) return null;
  const resolved = parts.join('/');
  return GIT_SEGMENT.test(resolved) ? null : resolved;
}

/**
 * Whether a Markdown link may become a real `<a href>`: web / mail links and in-page fragments
 * only. Anything else (notably `javascript:` and `data:`) is rendered as plain text.
 */
export function isSafeLinkHref(href: string): boolean {
  const value = href.trim();
  if (!value) return false;
  if (value.startsWith('#')) return true;
  return /^https?:\/\//i.test(value) || /^mailto:/i.test(value);
}

/**
 * Decodes standard (RFC 4648) base64 into a Blob URL. The caller owns the URL and must hand it to
 * `URL.revokeObjectURL` when the consumer unmounts or the payload changes.
 */
export function base64ToBlobUrl(base64: string, mime: string): string {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return URL.createObjectURL(new Blob([bytes], { type: mime }));
}
