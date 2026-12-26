// Markdown preview: the token -> VNode rendering (zero raw markup), the link scheme gate, the
// repository image fetch with its Blob URL lifetime, and the lazy Mermaid block.

import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FilePreview } from '../FilePreview';
import { MarkdownPreview } from '../MarkdownPreview';

const transport = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('../../lib/rpc', async () => {
  const base = (await import('../../test/rpcMock')).rpcModule();
  const commands = new Proxy({}, { get: (_t, prop) => (params?: unknown) => transport.invoke(prop, params) });
  return { ...base, commands, persisted: (_k: string, def: unknown) => def, persist: () => undefined };
});

const mermaidApi = vi.hoisted(() => ({
  initialize: vi.fn(),
  render: vi.fn(async (id: string, code: string) => ({ svg: `<svg data-id="${id}" data-code="${code}"></svg>` })),
}));
vi.mock('mermaid', () => ({ default: mermaidApi }));

const invokeMock = transport.invoke;

const urlApi = { create: vi.fn(), revoke: vi.fn() };

beforeEach(() => {
  invokeMock.mockReset();
  mermaidApi.initialize.mockReset();
  mermaidApi.render.mockReset();
  mermaidApi.render.mockImplementation(async (id: string, code: string) => ({
    svg: `<svg data-id="${id}" data-code="${code}"></svg>`,
  }));
  let n = 0;
  urlApi.create.mockReset();
  urlApi.revoke.mockReset();
  urlApi.create.mockImplementation(() => `blob:mock-${++n}`);
  URL.createObjectURL = urlApi.create as unknown as typeof URL.createObjectURL;
  URL.revokeObjectURL = urlApi.revoke as unknown as typeof URL.revokeObjectURL;
});

afterEach(cleanup);

const md = (content: string) => render(<MarkdownPreview content={content} root="/repo" path="docs/readme.md" />);

describe('MarkdownPreview blocks', () => {
  it('renders headings, paragraphs, lists, quotes, rules and GFM task lists', () => {
    md(
      [
        '# Title',
        '',
        '## Sub',
        '',
        'Some **bold** and *em* and `code`.',
        '',
        '> quoted',
        '',
        '- [x] done',
        '- [ ] todo',
        '',
        '1. one',
        '2. two',
        '',
        '---',
        '',
      ].join('\n'),
    );

    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Title');
    expect(screen.getByRole('heading', { level: 2 }).textContent).toBe('Sub');
    expect(document.querySelector('strong')?.textContent).toBe('bold');
    expect(document.querySelector('em')?.textContent).toBe('em');
    expect(document.querySelector('.preview-codespan')?.textContent).toBe('code');
    expect(document.querySelector('blockquote')?.textContent).toContain('quoted');
    expect(document.querySelectorAll('ul').length).toBe(1);
    expect(document.querySelectorAll('ol').length).toBe(1);
    expect(document.querySelectorAll('li').length).toBe(4);
    expect(document.querySelectorAll('hr').length).toBe(1);

    const boxes = document.querySelectorAll<HTMLInputElement>('input.preview-task-box');
    expect(boxes).toHaveLength(2);
    expect(boxes[0].checked).toBe(true);
    expect(boxes[0].disabled).toBe(true);
    expect(boxes[1].checked).toBe(false);
  });

  it('renders tables with their alignment and cells', () => {
    md(['| left | right |', '|:-----|------:|', '| a | b |', ''].join('\n'));
    const table = screen.getByRole('table');
    const headers = table.querySelectorAll('th');
    expect(headers).toHaveLength(2);
    expect(headers[0].textContent).toBe('left');
    expect(headers[1].style.textAlign).toBe('right');
    expect(table.querySelectorAll('tbody td')).toHaveLength(2);
  });

  it('renders a fenced code block with its language badge', () => {
    md(['```custom', 'const a = 1;', '```', ''].join('\n'));
    expect(document.querySelector('.preview-code-lang')?.textContent).toBe('custom');
    expect(document.querySelector('.preview-code code')?.textContent).toBe('const a = 1;');
  });

  it('explains an empty document', () => {
    md('');
    expect(screen.getByText('The document is empty.')).toBeTruthy();
  });
});

describe('MarkdownPreview safety', () => {
  it('never turns raw HTML into markup', () => {
    md(['<script>globalThis.__pwned = 1;</script>', '', 'Inline <b>bold</b> stays literal.', ''].join('\n'));
    expect(document.querySelector('script')).toBeNull();
    expect(document.querySelector('b')).toBeNull();
    expect((globalThis as { __pwned?: number }).__pwned).toBeUndefined();
    // The literal source is still readable.
    expect(document.querySelector('.preview-raw-html-block')?.textContent).toContain('<script>');
    expect(document.querySelector('.preview-raw-html')?.textContent).toBe('<b>');
  });

  it('renders an unsafe link scheme as plain text', () => {
    md('[click me](javascript:alert(1)) and [fine](https://example.com/x)');
    expect(document.querySelector('a[href^="javascript"]')).toBeNull();
    const links = document.querySelectorAll('a.preview-link');
    expect(links).toHaveLength(1);
    expect(links[0].getAttribute('href')).toBe('https://example.com/x');
    expect(links[0].getAttribute('rel')).toBe('noopener noreferrer');
    expect(links[0].getAttribute('target')).toBe('_blank');
    expect(screen.getByText('click me')).toBeTruthy();
  });

  it('D-F20: routes only the permitted destinations without leaving the preview', () => {
    const destinations: string[][] = [];
    const { container } = md(
      '[jump](#chapter) [site](https://docs.invalid/a?x=1#part) [file](notes.md) [unsafe](data:text/plain,test)',
    );
    container.addEventListener('click', (e) => {
      e.preventDefault();
      const anchor = (e.target as Element).closest('a');
      if (anchor) destinations.push([anchor.getAttribute('href')!, anchor.target, anchor.rel]);
    });
    for (const label of ['jump', 'site', 'file', 'unsafe']) fireEvent.click(screen.getByText(label));
    expect(destinations).toEqual([
      ['#chapter', '', ''],
      ['https://docs.invalid/a?x=1#part', '_blank', 'noopener noreferrer'],
    ]);
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it('keeps fragment links in place, without a new window', () => {
    md('[top](#section)');
    const link = document.querySelector('a.preview-link');
    expect(link?.getAttribute('href')).toBe('#section');
    expect(link?.getAttribute('target')).toBeNull();
  });
});

describe('MarkdownPreview images', () => {
  it('loads a relative image through repo.readFileBytes and revokes its URL on unmount', async () => {
    invokeMock.mockResolvedValue({
      root: '/repo',
      path: 'docs/img/pic.png',
      base64: 'aGk=',
      size: 2,
      mime: 'image/png',
      tooLarge: false,
    });
    const { unmount } = md('![a picture](img/pic.png)');

    await waitFor(() => expect(document.querySelector('img.preview-image-inline')).not.toBeNull());
    expect(invokeMock).toHaveBeenCalledWith('repoReadFileBytes', {
      root: '/repo',
      path: 'docs/img/pic.png',
      rev: undefined,
    });
    const img = document.querySelector<HTMLImageElement>('img.preview-image-inline')!;
    expect(img.getAttribute('src')).toBe('blob:mock-1');
    expect(img.getAttribute('alt')).toBe('a picture');

    unmount();
    expect(urlApi.revoke).toHaveBeenCalledWith('blob:mock-1');
  });

  it('shows a placeholder for a missing repository image', async () => {
    invokeMock.mockRejectedValue(
      Object.assign(new Error('file not found: docs/missing.png'), { code: 'file.notFound' }),
    );
    md('![gone](missing.png)');
    await waitFor(() => expect(document.querySelector('.preview-image-placeholder.missing')).not.toBeNull());
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it('explains an oversized repository image instead of rendering it', async () => {
    invokeMock.mockResolvedValue({
      root: '/repo',
      path: 'docs/img/huge.png',
      base64: null,
      size: 12 * 1024 * 1024,
      mime: 'image/png',
      tooLarge: true,
    });
    md('![huge](img/huge.png)');

    await waitFor(() => expect(document.querySelector('.preview-image-placeholder.too-large')).not.toBeNull());
    expect(document.querySelector('.preview-image-placeholder')?.textContent).toBe(
      'This image is too large to preview.',
    );
    // No payload means no Blob URL: nothing to render and nothing to revoke.
    expect(document.querySelector('img')).toBeNull();
    expect(urlApi.create).not.toHaveBeenCalled();
  });

  it('never fetches an external image', () => {
    md('![remote](https://example.com/a.png)');
    expect(invokeMock).not.toHaveBeenCalled();
    expect(document.querySelector('img')).toBeNull();
    expect(document.querySelector('.preview-image-external')?.textContent).toBe('remote');
  });
});

describe('MarkdownPreview mermaid', () => {
  it('renders normalized, deduplicated heading ids for in-page anchors', () => {
    md(['# Title', '', '## Title', '', '## Title', '', '## Café & Code!', '', '## `Code` **Bold**', ''].join('\n'));
    const ids = [...document.querySelectorAll('h1, h2')].map((el) => el.id);
    expect(ids).toEqual(['title', 'title-1', 'title-2', 'cafe-code', 'code-bold']);
  });

  it('hands a mermaid fence to the lazily loaded renderer', async () => {
    md(['```mermaid', 'graph TD; A-->B;', '```', ''].join('\n'));
    await waitFor(() => expect(mermaidApi.render).toHaveBeenCalledTimes(1));
    expect(mermaidApi.initialize).toHaveBeenCalledWith(
      expect.objectContaining({
        suppressErrorRendering: true,
        maxTextSize: 50_000,
        maxEdges: 500,
      }),
    );
    expect(mermaidApi.render.mock.calls[0][1]).toBe('graph TD; A-->B;');
    await waitFor(() => expect(document.querySelector('.preview-mermaid-canvas img')).not.toBeNull());
  });

  it('skips rendering oversized mermaid diagrams with a fallback alert', async () => {
    const oversized = `graph TD;\n${'A-->B;\n'.repeat(15_000)}`;
    expect(oversized.length).toBeGreaterThan(100_000);
    md(['```mermaid', oversized, '```', ''].join('\n'));
    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('The Mermaid diagram could not be rendered.'),
    );
    expect(screen.getByRole('alert').textContent).toContain('100000');
    expect(mermaidApi.render).not.toHaveBeenCalled();
  });

  it('falls back to the source when the diagram cannot be rendered', async () => {
    mermaidApi.render.mockRejectedValue(new Error('Parse error on line 1'));
    md(['```mermaid', 'not a diagram', '```', ''].join('\n'));
    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('The Mermaid diagram could not be rendered.'),
    );
    expect(document.querySelector('.preview-mermaid-source')?.textContent).toContain('not a diagram');
    expect(document.querySelector('.preview-mermaid-canvas')).toBeNull();
  });
});

describe('FilePreview zoom', () => {
  it.each([
    ['diagram.mmd', 'graph TD; A-->B;', 'Mermaid diagram'],
    ['image.svg', '<svg xmlns="http://www.w3.org/2000/svg"/>', 'Zoom'],
  ])('D-F18, D-F19.1/.3: %s returns to the original preview after Close and backdrop', async (path, content, name) => {
    const { unmount } = render(<FilePreview root="/repo" path={path} content={content} />);
    const trigger = await screen.findByRole('button', { name });
    const original = within(trigger).getByRole('img');
    for (const via of ['Close', 'backdrop']) {
      trigger.focus();
      fireEvent.click(trigger);
      const box = screen.getByRole('dialog');
      const image = within(box).getByRole('img');
      expect(image.getAttribute('src')).toBe(original.getAttribute('src'));
      expect(image.classList.contains('vector')).toBe(path.endsWith('.mmd'));
      const close = within(box).getByRole('button', { name: 'Close' });
      expect(document.activeElement === close).toBe(true);
      expect(fireEvent.keyDown(close, { key: 'Tab', shiftKey: via === 'backdrop' })).toBe(false);
      fireEvent.click(image);
      expect(screen.getByRole('dialog')).toBe(box);
      fireEvent.click(via === 'Close' ? close : box);
      expect(screen.queryByRole('dialog')).toBeNull();
      expect(document.activeElement === trigger).toBe(true);
      expect(within(trigger).getByRole('img')).toBe(original);
      expect(urlApi.revoke).not.toHaveBeenCalled();
    }
    unmount();
    expect(urlApi.revoke).toHaveBeenCalledExactlyOnceWith('blob:mock-1');
  });

  it('D-F18: an invalid diagram cannot leave a stale zoom or auto-open the next diagram', async () => {
    const preview = (content: string) => <FilePreview root="/repo" path="diagram.mmd" content={content} />;
    const { rerender } = render(preview('graph TD; A-->B;'));
    fireEvent.click(await screen.findByRole('button', { name: 'Mermaid diagram' }));
    expect(screen.getByRole('dialog')).toBeTruthy();
    mermaidApi.render.mockRejectedValueOnce(new Error('invalid diagram'));
    rerender(preview('bad graph'));
    await screen.findByRole('alert');
    expect(screen.getByText('bad graph')).toBeTruthy();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByRole('button')).toBeNull();
    rerender(preview('graph TD; C-->D;'));
    await screen.findByRole('button', { name: 'Mermaid diagram' });
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});
