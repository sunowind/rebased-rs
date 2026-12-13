// Path / URI rules of the rich media preview: extension detection, the safe repository resolution of
// relative images and the link scheme allow list (the XSS boundary of the Markdown preview).

import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  base64ToBlobUrl,
  extensionOf,
  getPreviewKind,
  isBinaryImage,
  isSafeLinkHref,
  isTabSeparated,
  resolveRelativeRepoPath,
} from '../mediaKind';

const created: string[] = [];

beforeEach(() => {
  created.length = 0;
  let n = 0;
  URL.createObjectURL = vi.fn(() => {
    const url = `blob:mock-${++n}`;
    created.push(url);
    return url;
  }) as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = vi.fn() as unknown as typeof URL.revokeObjectURL;
});

describe('extensionOf', () => {
  it('lower-cases the extension of the last path segment', () => {
    expect(extensionOf('docs/README.MD')).toBe('md');
    expect(extensionOf('a/b/c.tar.gz')).toBe('gz');
    expect(extensionOf('.gitignore')).toBe('');
    expect(extensionOf('Makefile')).toBe('');
    expect(extensionOf('docs.with.dots/file')).toBe('');
  });
});

describe('getPreviewKind', () => {
  it('classifies every previewable extension', () => {
    for (const p of ['a.md', 'a.mdx', 'docs/notes.markdown', 'A.MD']) expect(getPreviewKind(p), p).toBe('markdown');
    for (const p of ['flow.mmd', 'flow.mermaid']) expect(getPreviewKind(p), p).toBe('mermaid');
    for (const p of ['a.png', 'a.jpg', 'a.jpeg', 'a.webp', 'a.gif', 'a.svg', 'a.ico', 'a.bmp', 'a.avif'])
      expect(getPreviewKind(p), p).toBe('image');
    for (const p of ['data.csv', 'data.tsv']) expect(getPreviewKind(p), p).toBe('csv');
  });

  it('leaves code and unknown files at none', () => {
    for (const p of ['src/main.ts', 'README', 'a.json', 'a.html', '']) expect(getPreviewKind(p), p).toBe('none');
  });
});

describe('isBinaryImage', () => {
  it('is true for raster formats only', () => {
    for (const p of ['a.png', 'a.PNG', 'b.jpg', 'c.jpeg', 'd.webp', 'e.gif', 'f.ico', 'g.bmp', 'h.avif'])
      expect(isBinaryImage(p), p).toBe(true);
    // An SVG is text that happens to render as an image: it keeps its code mode.
    expect(isBinaryImage('icon.svg')).toBe(false);
    expect(isBinaryImage('notes.md')).toBe(false);
  });
});

describe('isTabSeparated', () => {
  it('only matches .tsv', () => {
    expect(isTabSeparated('data.tsv')).toBe(true);
    expect(isTabSeparated('data.csv')).toBe(false);
  });
});

describe('resolveRelativeRepoPath', () => {
  it('resolves relative to the directory of the document', () => {
    expect(resolveRelativeRepoPath('docs/readme.md', 'img/pic.png')).toBe('docs/img/pic.png');
    expect(resolveRelativeRepoPath('docs/readme.md', './img/pic.png')).toBe('docs/img/pic.png');
    expect(resolveRelativeRepoPath('docs/readme.md', '../img/pic.png')).toBe('img/pic.png');
    expect(resolveRelativeRepoPath('docs/sub/readme.md', '../../img/pic.png')).toBe('img/pic.png');
    expect(resolveRelativeRepoPath('readme.md', 'img/pic.png')).toBe('img/pic.png');
    // A leading slash is repository-relative, not filesystem-absolute.
    expect(resolveRelativeRepoPath('docs/readme.md', '/img/pic.png')).toBe('img/pic.png');
  });

  it('strips the query string and fragment, and decodes percent escapes', () => {
    expect(resolveRelativeRepoPath('docs/readme.md', 'img/pic.png?raw=1#top')).toBe('docs/img/pic.png');
    expect(resolveRelativeRepoPath('docs/readme.md', 'img/a%20b.png')).toBe('docs/img/a b.png');
  });

  it('rejects paths that climb above the repository root', () => {
    expect(resolveRelativeRepoPath('readme.md', '../secret.png')).toBeNull();
    expect(resolveRelativeRepoPath('docs/readme.md', '../../secret.png')).toBeNull();
    expect(resolveRelativeRepoPath('docs/readme.md', 'sub/../../../etc/passwd')).toBeNull();
  });

  it('rejects the .git metadata directory', () => {
    expect(resolveRelativeRepoPath('readme.md', '.git/config')).toBeNull();
    expect(resolveRelativeRepoPath('docs/readme.md', '../.git/objects/ab/cdef')).toBeNull();
    expect(resolveRelativeRepoPath('readme.md', 'sub/.git/hooks/pre-commit')).toBeNull();
  });

  it('rejects the .git directory regardless of its case (case-insensitive volumes)', () => {
    expect(resolveRelativeRepoPath('readme.md', '.GIT/config')).toBeNull();
    expect(resolveRelativeRepoPath('readme.md', '.Git/objects/ab/cdef')).toBeNull();
    expect(resolveRelativeRepoPath('docs/readme.md', '../.GIT/config')).toBeNull();
    expect(resolveRelativeRepoPath('readme.md', 'sub/.Git/hooks/pre-commit')).toBeNull();
  });

  it('rejects URLs with a scheme, protocol-relative hosts and bare fragments', () => {
    for (const href of [
      'https://example.com/a.png',
      'http://example.com/a.png',
      'data:image/png;base64,AAAA',
      'javascript:alert(1)',
      'mailto:someone@example.com',
      'file:///etc/passwd',
      '//cdn.example.com/a.png',
      '#top',
      '',
      '   ',
    ]) {
      expect(resolveRelativeRepoPath('docs/readme.md', href), href).toBeNull();
    }
  });

  it('rejects malformed percent escapes and backslashes', () => {
    expect(resolveRelativeRepoPath('docs/readme.md', 'img/%E0%A4%A.png')).toBeNull();
    expect(resolveRelativeRepoPath('docs/readme.md', 'img\\pic.png')).toBeNull();
  });
});

describe('isSafeLinkHref', () => {
  it('allows web, mail and fragment links', () => {
    for (const href of [
      'https://example.com',
      'http://example.com/a?b#c',
      'HTTPS://EXAMPLE.COM',
      'mailto:a@b.c',
      '#section',
    ]) {
      expect(isSafeLinkHref(href), href).toBe(true);
    }
  });

  it('blocks script and data schemes', () => {
    for (const href of [
      'javascript:alert(1)',
      'JavaScript:alert(1)',
      'data:text/html,<b>x</b>',
      'vbscript:msgbox',
      'file:///etc/passwd',
      '//evil.example.com',
      'docs/other.md',
      '',
    ]) {
      expect(isSafeLinkHref(href), href).toBe(false);
    }
  });
});

describe('base64ToBlobUrl', () => {
  it('decodes the payload into an object URL', () => {
    const url = base64ToBlobUrl('aGVsbG8=', 'text/plain');
    expect(url).toBe('blob:mock-1');
    const blob = (URL.createObjectURL as unknown as { mock: { calls: [Blob][] } }).mock.calls[0][0];
    expect(blob.type).toBe('text/plain');
    expect(created).toEqual(['blob:mock-1']);
  });
});
