import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest';
import type { CommitSidebarProps } from '../../commit/commitSidebar';
import { closePopup } from '../../lib/menu';
import { App } from '../../shell/App';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
// Stub only the entry into history. App and all three mounted log tabs are real.
vi.mock('../../commit', () => ({
  CommitSidebar: ({ activeRoot, onShowFileHistory }: CommitSidebarProps) => (
    <button onClick={() => onShowFileHistory!(activeRoot!, path)}>Open history</button>
  ),
}));
installDomShims();

const path = 'target.txt';
const adjacent = 'sibling.txt';
const dir = mkdtempSync(join(tmpdir(), 'rebased-file-history-'));
const roots = ['A', 'B'].map((side) => join(dir, side, 'project'));
const git = (cwd: string, ...args: string[]) =>
  execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    env: {
      PATH: process.env.PATH,
      SystemRoot: process.env.SystemRoot,
      HOME: dir,
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_AUTHOR_NAME: 'Fixture',
      GIT_COMMITTER_NAME: 'Fixture',
      GIT_AUTHOR_EMAIL: 'fixture@example.com',
      GIT_COMMITTER_EMAIL: 'fixture@example.com',
      GIT_AUTHOR_DATE: '2024-01-01T01:00:00Z',
      GIT_COMMITTER_DATE: '2024-01-01T01:00:00Z',
    },
  }).trim();
const snapshot = () =>
  roots.map((root) => [
    git(root, 'show-ref', '--head'),
    git(root, 'ls-files', '-s'),
    ...[path, adjacent].map((file) => readFileSync(join(root, file), 'utf8')),
  ]);
let initial: string[][];
beforeAll(() => {
  for (const root of roots) {
    mkdirSync(root, { recursive: true });
    git(root, 'init', '-q', '-b', 'main', '--template=');
    for (const [message, files] of [
      ['base', [path]],
      ['both paths', [path, adjacent]],
      ['only sibling', [adjacent]],
      [root === roots[0] ? 'tip A' : 'tip B', [path]],
    ] as const) {
      for (const file of files) writeFileSync(join(root, file), message);
      git(root, 'add', '--', ...files);
      git(root, 'commit', '-qm', message);
    }
    writeFileSync(join(root, path), 'dirty ' + root);
  }
  initial = snapshot();
});
afterAll(() => rmSync(dir, { recursive: true, force: true }));
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
  localStorage.clear();
  expect(snapshot()).toEqual(initial);
});

const log = (id: string) => document.getElementById('log-tab-' + id)!;
const history = () => log('history-B');
const selected = (id: string) => log(id).querySelector('.log-row.selected .subject-text')?.textContent;
const toolbar = (name: string) =>
  within(history().querySelector<HTMLElement>('.filter-bar')!).getByRole('button', { name });
const item = (name: string) => screen.findByRole('menuitem', { name });
const calls = (method: string) => rpcTransport.callsOf('logTabCall').filter((c) => c.params.method === method);

async function mount(pageReady?: Promise<void>) {
  let gen = 1;
  const repos = roots.map((root) => ({
    root,
    name: 'project',
    activeBranch: 'main',
    headShort: null,
    ahead: 0,
    behind: 0,
    hasTrackedChanges: true,
  }));
  const models = new Map<string, ReturnType<typeof model>>();
  function model(root: string, paths: string[]) {
    return git(root, 'log', '--format=%H|%P|%s', '--', ...paths)
      .split('\n')
      .map((line) => {
        const [h, parents, s] = line.split('|');
        return {
          h,
          p: parents ? [parents] : [],
          s,
          b: true,
          refs: [],
          an: 'Fixture',
          cn: 'Fixture',
          ae: 'fixture@example.com',
          at: 1700000000,
          ct: 1700000000,
          g: { lane: 0, color: 0, edges: [], width: 1 },
        };
      });
  }
  const context = { refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' };
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: repos[0],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: undefined,
    logOpenTab: ({
      repoRoots: [root],
      mode,
      filters,
      options,
    }: {
      repoRoots: string[];
      mode: string;
      filters: { paths: string[] };
      options: unknown;
    }) => {
      const tabId = mode + '-' + (root === roots[0] ? 'A' : 'B');
      const rows = model(root, filters.paths);
      if (pageReady && tabId === 'log-B') {
        // Emulate a full first RPC page; keep the requested SHA and both repositories' tips real.
        rows.splice(
          2,
          0,
          ...Array.from({ length: 198 }, (_, i) => ({
            ...rows[1],
            h: i.toString(16).padStart(40, '0'),
            s: 'padding ' + i,
          })),
        );
      }
      models.set(tabId, rows);
      const head = { hash: rows[0].h, branch: 'main', detached: false, operation: 'none' };
      return {
        root,
        options,
        filters,
        head,
        refs: [],
        mode,
        title: mode,
        tabId,
        multi: false,
        repos: [{ root, name: 'project', head, color: 1 }],
        me: { name: 'Fixture', email: '' },
        settings: { columns: { hash: true }, columnWidths: { hash: 90 }, rightWidth: 400, showDetails: false },
      };
    },
    logTabCall: (
      { method, params }: { method: string; params: { start: number; count: number } },
      { scope }: { scope: string },
    ) => {
      const all = models.get(scope)!;
      const rows = scope === 'history-B' && gen === 1 ? all.slice(0, -1) : all;
      if (method === 'rows') {
        const { start, count } = params;
        const page = { start, rows: rows.slice(start, start + count), total: rows.length, done: true, gen };
        return start && pageReady ? pageReady.then(() => page) : page;
      }
      if (method === 'details') return { details: [], changes: [] };
      if (method === 'context') return context;
      if (method === 'setSettings') return;
      if (method === 'refresh') {
        if (calls('refresh').length === 1) throw new Error('History temporarily unavailable');
        gen++;
        rpcTransport.emitEvent('logRefreshEvent', {
          tabId: scope,
          event: {
            refs: [],
            repos: [],
            head: { hash: rows[0].h, detached: false },
            gen,
            total: all.length,
            done: true,
          },
        });
        return;
      }
      throw new Error(String(method));
    },
    logSelectRow: ({ hash }: Record<string, unknown>, { scope }: { scope: string }) => {
      const rows = models.get(scope)!;
      const index = rows.findIndex((row) => row.h === hash);
      if (index >= 0) rpcTransport.emitEvent('logSelectCommitEvent', { tabId: scope, hash, index, total: rows.length });
      return { selected: index >= 0 };
    },
    logAction: { tabId: 'history-B', selected: true },
  });
  await act(async () => {
    render(<App />);
  });
  await waitFor(() => expect(selected('log-A')).toBe('tip A'));
  fireEvent.click(document.querySelector('.repo-tab[data-tip="' + roots[1] + '"]')!);
  await waitFor(() => expect(selected('log-B')).toBe('tip B'));
  fireEvent.click(screen.getByText('Open history'));
  await waitFor(() => expect(selected('history-B')).toBe('tip B'));
  expect(rpcTransport.paramsOf('logOpenTab')).toMatchObject({
    mode: 'history',
    repoRoots: [roots[1]],
    filters: { paths: [path] },
  });
  expect(within(history()).queryByText('only sibling')).toBeNull();
  const row = within(history()).getByText('both paths');
  fireEvent.mouseDown(row);
  expect(selected('history-B')).toBe('both paths');
  const hash = models.get('history-B')![1].h;
  expect(models.get('log-A')![2].h).toBe(hash);
  return { row, hash };
}

it.each(['menu', 'toolbar'])('shows the exact revision in its own main log via %s', async (entry) => {
  const { row, hash } = await mount();
  if (entry === 'menu') {
    fireEvent.contextMenu(row);
    const show = await item('Show in VCS Log');
    expect(calls('context').at(-1)).toMatchObject({ scope: 'history-B', params: { params: { hashes: [hash] } } });
    rpcTransport.emitEvent('logSelectCommitEvent', {
      tabId: 'history-B',
      hash: git(roots[1], 'rev-parse', 'HEAD'),
      index: 0,
      total: 3,
    });
    await waitFor(() => expect(selected('history-B')).toBe('tip B'));
    fireEvent.click(show);
  } else fireEvent.click(toolbar('Show in VCS Log'));
  expect(rpcTransport.callsOf('logSelectRow').map((c) => [c.scope, c.params])).toEqual([['log-B', { hash }]]);
  await waitFor(() => expect(selected('log-B')).toBe('both paths'));
  expect(selected('log-A')).toBe('tip A');
  expect(log('log-B').closest('.tab-view.active')).not.toBeNull();
  await waitFor(() => expect(document.activeElement).toBe(log('log-B').querySelector('.log-table')));
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(3);
  expect(rpcTransport.callsOf('logAction')).toHaveLength(0);
});

it('does not replace filtered main logs when the revision is absent', async () => {
  const { row, hash } = await mount();
  rpcTransport.reply('logSelectRow', { selected: false });
  fireEvent.contextMenu(row);
  fireEvent.click(await item('Show in VCS Log'));
  await screen.findByText('Commit ' + hash.slice(0, 8) + ' is not visible in the main log.');
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(3);
  expect(rpcTransport.callsOf('logCloseTab')).toHaveLength(0);
  expect(selected('log-A')).toBe('tip A');
  expect(selected('log-B')).toBe('tip B');
  expect(history().closest('.tab-view.active')).not.toBeNull();
  expect(calls('setFilters')).toHaveLength(0);
});

it('recovers after a rejected refresh without losing the file filter, revision or uncommitted text', async () => {
  await mount();
  const search = history().querySelector<HTMLInputElement>('.text-filter-input')!;
  expect(within(history()).queryByText('base')).toBeNull();
  fireEvent.input(search, { target: { value: 'draft search' } });
  try {
    await act(async () => {
      fireEvent.click(toolbar('Refresh'));
    });
    expect(history().querySelector('.loading-bar')).toBeNull();
    expect(screen.getByText('History temporarily unavailable')).toBeTruthy();
    expect(selected('history-B')).toBe('both paths');
    expect(search.value).toBe('draft search');
    await act(async () => {
      fireEvent.click(toolbar('Refresh'));
    });
    expect(calls('refresh').map((c) => c.scope)).toEqual(['history-B', 'history-B']);
    expect(calls('rows').at(-1)?.scope).toBe('history-B');
    expect(within(history()).getByText('base')).toBeTruthy();
    expect(within(history()).queryByText('only sibling')).toBeNull();
    expect(selected('history-B')).toBe('both paths');
    expect(selected('log-B')).toBe('tip B');
    expect(selected('log-A')).toBe('tip A');
    expect(search.value).toBe('draft search');
    await waitFor(() => expect(history().querySelector('.loading-bar')).toBeNull());
    expect(calls('setFilters')).toHaveLength(0);
  } finally {
    fireEvent.keyDown(search, { key: 'Escape' });
  }
});

it('updates the file-history-only layout menu and reflects the setting on reopen', async () => {
  await mount();
  const showDetails = async () => {
    fireEvent.click(toolbar('View Options'));
    fireEvent.click(await item('Configure Layout'));
    return item('Show Details');
  };
  const toggle = await showDetails();
  expect(toggle.querySelector('.menu-icon > *')).toBeNull();
  fireEvent.click(toggle);
  expect(calls('setSettings')).toMatchObject([
    { scope: 'history-B', params: { params: { patch: { showDetails: true } } } },
  ]);
  expect(history().querySelector('.log-details')).not.toBeNull();
  expect((await showDetails()).querySelector('.menu-icon > *')).not.toBeNull();
  expect(log('log-A').querySelector('.log-details')).toBeNull();
  expect(log('log-B').querySelector('.log-details')).toBeNull();
  expect(selected('history-B')).toBe('both paths');
});

it('does not reactivate a history destination after the user switches repositories', async () => {
  await mount();
  const pending = deferred<{ selected: boolean }>();
  rpcTransport.reply('logSelectRow', pending.promise);
  fireEvent.click(toolbar('Show in VCS Log'));
  expect(rpcTransport.last('logSelectRow')?.scope).toBe('log-B');
  fireEvent.click(document.querySelector('.repo-tab[data-tip="' + roots[0] + '"]')!);
  await waitFor(() => expect(log('log-A').closest('.tab-view.active')).not.toBeNull());
  await act(async () => {
    pending.resolve({ selected: true });
  });
  expect(log('log-A').closest('.tab-view.active')).not.toBeNull();
  expect(selected('log-A')).toBe('tip A');
  fireEvent.click(document.querySelector('.repo-tab[data-tip="' + roots[1] + '"]')!);
  await waitFor(() => expect(history().closest('.tab-view.active')).not.toBeNull());
});

it('finishes navigation when the select event reaches the hidden log before its next page', async () => {
  const page = deferred<void>();
  await mount(page.promise);
  fireEvent.click(toolbar('Show in VCS Log'));
  const main = log('log-B');
  await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
  expect(calls('rows').at(-1)).toMatchObject({ scope: 'log-B', params: { params: { start: 200 } } });
  await act(async () => {
    page.resolve();
  });
  const table = main.querySelector<HTMLElement>('.log-table')!;
  await waitFor(() => expect(table.scrollTop).toBeGreaterThan(0));
  fireEvent.scroll(table);
  await waitFor(() => expect(selected('log-B')).toBe('both paths'));
});

it.each([
  ['history-B', 'Fixup…', 'fixup'],
  ['history-B', 'Squash Into…', 'squashInto'],
  ['log-B', 'Fixup…', 'fixup'],
  ['log-B', 'Squash Into…', 'squashInto'],
])('pins the selected staged rewrite before a late selection change: %s %s', async (scope, label, id) => {
  const { hash } = await mount();
  if (scope === 'log-B') fireEvent.mouseDown(within(document.querySelector<HTMLElement>('.tabs')!).getByText('log'));
  const tab = log(scope);
  expect(tab.closest('.tab-view.active')).not.toBeNull();
  const row = within(tab).getByText('both paths');
  fireEvent.mouseDown(row);
  fireEvent.contextMenu(row);
  const command = await item(label);
  expect(command.getAttribute('aria-disabled')).not.toBe('true');
  const head = git(roots[1], 'rev-parse', 'HEAD');
  act(() => rpcTransport.emitEvent('logSelectCommitEvent', { tabId: scope, hash: head, index: 0, total: 3 }));
  await waitFor(() => expect(selected(scope)).toBe('tip B'));
  fireEvent.click(command);
  expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
    [
      scope,
      { command: 'commit', args: { id, root: roots[1], expectedBranch: 'main', expectedHead: head, hashes: [hash] } },
    ],
  ]);

  // The host tests construct this confirmation and validate the exact button response.
  // Only the Tauri event boundary is simulated here; App mounts the real dialog.
  const title = label.slice(0, -1);
  rpcTransport.replies({ dialogSubmit: { ok: true }, dialogCancel: undefined });
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'rewrite',
      kind: 'confirm',
      props: {
        title,
        message: 'Commit ALL staged changes into the selected revision and rewrite this branch?',
        details: [roots[1], 'refs/heads/main', head, hash, path, adjacent].join('\n'),
        buttons: [
          { id: 'Cancel', label: 'Cancel', primary: true },
          { id: title, label: title, primary: false },
        ],
      },
    }),
  );
  const prompt = screen.getByRole('dialog', { name: title });
  expect(prompt.querySelector('pre')?.textContent).toContain(hash);
  if (scope === 'history-B' && id === 'fixup') {
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(rpcTransport.last('dialogCancel')?.args).toEqual(['rewrite']);
    expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  } else {
    const answer = scope === 'history-B' || id === 'fixup' ? 'Cancel' : title;
    await act(async () => {
      if (id === 'fixup') fireEvent.keyDown(document.body, { key: 'Enter' });
      else fireEvent.click(within(prompt).getByRole('button', { name: answer }));
    });
    expect(rpcTransport.last('dialogSubmit')?.args).toEqual(['rewrite', { button: answer, checked: false }]);
  }
});

it.each(['history-B', 'log-B'])(
  'C05.14/C10.07: %s tags the clicked revision even after selection changes, and Cancel writes nothing',
  async (scope) => {
    const { hash } = await mount();
    if (scope === 'log-B') fireEvent.mouseDown(within(document.querySelector<HTMLElement>('.tabs')!).getByText('log'));
    const original = within(log(scope)).getByText('both paths');
    fireEvent.mouseDown(original);
    fireEvent.contextMenu(original);
    const create = await item('New Tag…');
    const head = git(roots[1], 'rev-parse', 'HEAD');
    act(() => rpcTransport.emitEvent('logSelectCommitEvent', { tabId: scope, hash: head, index: 0, total: 3 }));
    await waitFor(() => expect(selected(scope)).toBe('tip B'));
    fireEvent.click(create);
    const target = { id: 'newTag', root: roots[1], expectedBranch: 'main', expectedHead: head, hashes: [hash] };
    expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
      [scope, { command: 'commit', args: scope === 'history-B' ? { ...target, path } : target }],
    ]);
    rpcTransport.reply('dialogCancel', undefined);
    act(() =>
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'tag',
        kind: 'ops.tag',
        props: {
          root: roots[1],
          repoName: 'project',
          currentBranch: 'main',
          commit: hash,
          tags: [],
        },
      }),
    );
    const dialog = screen.getByRole('dialog', { name: 'Tag' });
    expect(within(dialog).getByText(roots[1])).toBeTruthy();
    expect(within(dialog).getByDisplayValue(hash)).toBeTruthy();
    fireEvent.input(dialog.querySelector('input.text-field')!, { target: { value: 'candidate' } });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(rpcTransport.last('dialogCancel')?.args).toEqual(['tag']);
    expect(rpcTransport.callsOf('dialogSubmit')).toEqual([]);
  },
);

it('Annotate pins the real File History path, root and selected commit before the popup can go stale', async () => {
  const { row, hash } = await mount();
  fireEvent.contextMenu(row);
  const annotate = await item('Annotate');
  rpcTransport.emitEvent('logSelectCommitEvent', {
    tabId: 'history-B',
    hash: git(roots[1], 'rev-parse', 'HEAD'),
    index: 0,
    total: 3,
  });
  await waitFor(() => expect(selected('history-B')).toBe('tip B'));
  fireEvent.click(annotate);
  expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
    ['history-B', { command: 'commit', args: { id: 'historyAnnotate', root: roots[1], path, hashes: [hash] } }],
  ]);
});

it.each([
  ['C04.03', 'log-B', 'Cherry-Pick', 'cherryPick'],
  ['C04.11', 'log-B', 'Revert Commit', 'revert'],
  ['C05.03', 'history-B', 'Cherry-Pick', 'cherryPick'],
  ['C05.11', 'history-B', 'Revert Commit', 'revert'],
])('%s: %s %s keeps the original row and scoped history path', async (_case, scope, label, id) => {
  const { hash } = await mount();
  if (scope === 'log-B') fireEvent.mouseDown(within(document.querySelector<HTMLElement>('.tabs')!).getByText('log'));
  const original = within(log(scope)).getByText('both paths');
  fireEvent.mouseDown(original);
  fireEvent.contextMenu(original);
  const command = await item(label);
  expect(command.getAttribute('aria-disabled')).not.toBe('true');
  const head = git(roots[1], 'rev-parse', 'HEAD');
  act(() => rpcTransport.emitEvent('logSelectCommitEvent', { tabId: scope, hash: head, index: 0, total: 3 }));
  await waitFor(() => expect(selected(scope)).toBe('tip B'));
  rpcTransport.reply('logAction', () => {
    throw new Error('Local changes prevent the operation');
  });
  fireEvent.click(command);
  expect(await screen.findByText('Local changes prevent the operation')).toBeTruthy();
  const expected = { id, root: roots[1], expectedBranch: 'main', expectedHead: head, hashes: [hash] };
  expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
    [scope, { command: 'commit', args: scope === 'history-B' ? { ...expected, path } : expected }],
  ]);
});

it.each([
  ['Undo Commit…', 'undo', 'tip B'],
  ['Drop Commit', 'drop', 'both paths'],
])(
  'sends the original Log repository and revision for %s after the selected row changes',
  async (label, id, subject) => {
    await mount();
    fireEvent.click(toolbar('Show in VCS Log'));
    const main = log('log-B');
    await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
    const [head, , target] = git(roots[1], 'rev-list', 'HEAD').split('\n');
    const original = within(main).getByText(subject);
    fireEvent.mouseDown(original);
    fireEvent.contextMenu(original);
    const entry = await item(label);
    fireEvent.mouseDown(within(main).getByText(id === 'undo' ? 'both paths' : 'tip B'));
    fireEvent.click(entry);
    expect(rpcTransport.last('logAction')).toMatchObject({
      scope: 'log-B',
      params: {
        command: 'commit',
        args: {
          id,
          root: roots[1],
          expectedHead: head,
          expectedBranch: 'main',
          hashes: [id === 'undo' ? head : target],
        },
      },
    });
  },
);

it('does not offer Undo Commit for an older commit in the current branch', async () => {
  await mount();
  fireEvent.click(toolbar('Show in VCS Log'));
  const main = log('log-B');
  await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
  fireEvent.contextMenu(within(main).getByText('both paths'));
  const entry = await item('Undo Commit…');
  expect(entry.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(entry);
  expect(rpcTransport.callsOf('logAction')).toHaveLength(0);
});

it('Drop Commits reviews both selected revisions, not the new row or the row between them', async () => {
  await mount();
  fireEvent.click(toolbar('Show in VCS Log'));
  const main = log('log-B');
  await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
  const [head, , older] = git(roots[1], 'rev-list', 'HEAD').split('\n');
  const tip = within(main).getByText('tip B');
  const otherSelected = within(main).getByText('both paths');
  fireEvent.mouseDown(tip);
  fireEvent.mouseDown(otherSelected, { metaKey: true });
  fireEvent.contextMenu(otherSelected);
  const drop = await item('Drop Commits');
  fireEvent.mouseDown(within(main).getByText('only sibling'));
  fireEvent.click(drop);
  expect(rpcTransport.last('logAction')).toMatchObject({
    scope: 'log-B',
    params: {
      command: 'commit',
      args: {
        id: 'drop',
        root: roots[1],
        expectedHead: head,
        expectedBranch: 'main',
        hashes: [head, older],
      },
    },
  });
});

it('C04.17 binds adjacent Squash Commits rows even after a later selection', async () => {
  await mount();
  fireEvent.click(toolbar('Show in VCS Log'));
  const main = log('log-B');
  await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
  const [head, second] = git(roots[1], 'rev-list', 'HEAD').split('\n');
  const tip = within(main).getByText('tip B');
  const adjacent = within(main).getByText('only sibling');
  fireEvent.mouseDown(tip);
  fireEvent.mouseDown(adjacent, { metaKey: true });
  fireEvent.contextMenu(adjacent);
  const squash = await item('Squash Commits…');
  expect(squash.getAttribute('aria-disabled')).not.toBe('true');
  fireEvent.mouseDown(within(main).getByText('both paths'));
  fireEvent.click(squash);
  expect(rpcTransport.last('logAction')).toMatchObject({
    scope: 'log-B',
    params: {
      command: 'commit',
      args: {
        id: 'squash',
        root: roots[1],
        expectedBranch: 'main',
        expectedHead: head,
        hashes: [head, second],
      },
    },
  });
});

it('C04.17 refuses a selection that skips an intervening revision', async () => {
  await mount();
  fireEvent.click(toolbar('Show in VCS Log'));
  const main = log('log-B');
  await waitFor(() => expect(main.closest('.tab-view.active')).not.toBeNull());
  const tip = within(main).getByText('tip B');
  const separated = within(main).getByText('both paths');
  fireEvent.mouseDown(tip);
  fireEvent.mouseDown(separated, { metaKey: true });
  fireEvent.contextMenu(separated);
  const squash = await screen.findByRole('menuitem', { name: /Squash Commits…/ });
  expect(within(squash).getByText('Select consecutive commits to squash')).toBeTruthy();
  expect(squash.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(squash);
  expect(rpcTransport.callsOf('logAction')).toHaveLength(0);
});

it.each([
  ['C05.05', 'Show File at Revision', 'historyShowFile'],
  ['C05.06', 'Compare with Local', 'historyCompareWithLocal'],
  ['C05.07', 'Show Diff', 'historyDiff'],
])('%s: %s keeps the original file, root and revision after selection changes', async (_, label, id) => {
  const { row, hash } = await mount();
  fireEvent.contextMenu(row);
  const original = await screen.findByRole('menuitem', { name: new RegExp('^' + label) });
  fireEvent.mouseDown(within(history()).getByText('tip B'));
  expect(selected('history-B')).toBe('tip B');
  fireEvent.click(original);
  expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
    ['history-B', { command: 'commit', args: { id, root: roots[1], path, hashes: [hash] } }],
  ]);
});

it.each(['menu', 'toolbar'])(
  'C05.07/.16: %s compares both selected revisions and not the active repository',
  async (entry) => {
    const { row, hash } = await mount();
    const tip = within(history()).getByText('tip B');
    const head = git(roots[1], 'rev-parse', 'HEAD');
    fireEvent.mouseDown(tip, { metaKey: true, ctrlKey: true });
    expect(toolbar('Show in VCS Log').hasAttribute('disabled')).toBe(true);
    if (entry === 'menu') {
      fireEvent.contextMenu(row);
      fireEvent.click(await screen.findByRole('menuitem', { name: /^Show Diff/ }));
    } else fireEvent.click(toolbar('Show Diff'));
    expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
      ['history-B', { command: 'commit', args: { id: 'historyDiff', root: roots[1], path, hashes: [head, hash] } }],
    ]);
  },
);

it('C05.16/.19: empty history selection disables both toolbar routes', async () => {
  const { row } = await mount();
  fireEvent.mouseDown(row, { metaKey: true, ctrlKey: true });
  expect(selected('history-B')).toBeUndefined();
  for (const label of ['Show Diff', 'Show in VCS Log']) {
    expect(toolbar(label).hasAttribute('disabled')).toBe(true);
    fireEvent.click(toolbar(label));
  }
  expect(rpcTransport.callsOf('logAction')).toHaveLength(0);
  expect(rpcTransport.callsOf('logSelectRow')).toHaveLength(0);
});
