import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { App } from '../../shell/App';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { LogFilters } from '../../types/bindings';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

const dir = mkdtempSync(join(tmpdir(), 'rebased-log-keys-'));
const [a, b] = ['A', 'B'].map((side) => join(dir, side, 'project'));
function git(root: string, ...args: string[]) {
  if (root !== a && root !== b) throw new Error('Unexpected Git target');
  return execFileSync('git', ['-c', 'core.hooksPath=/dev/null', ...args], {
    cwd: root,
    encoding: 'utf8',
    env: {
      PATH: '/usr/bin:/bin',
      HOME: dir,
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_AUTHOR_NAME: 'Fixture',
      GIT_COMMITTER_NAME: 'Fixture',
      GIT_AUTHOR_EMAIL: 'test@example.invalid',
      GIT_COMMITTER_EMAIL: 'test@example.invalid',
      GIT_AUTHOR_DATE: '2024-01-01T00:00:00Z',
      GIT_COMMITTER_DATE: '2024-01-01T00:00:00Z',
    },
  }).trimEnd();
}
const snapshot = () =>
  [a, b].map((root) => [
    git(root, 'show-ref', '--head'),
    git(root, 'ls-files', '--stage', '-z'),
    readFileSync(join(root, '.git/index')),
    readFileSync(join(root, 'file.txt')),
    readFileSync(join(root, 'other.txt')),
  ]);
let before: ReturnType<typeof snapshot>;
let target: string;
let nextTip: string;
beforeAll(() => {
  for (const root of [a, b]) {
    mkdirSync(root, { recursive: true });
    git(root, 'init', '--template=', '-q', '-b', 'main');
    for (const label of ['base', 'picked ancestor', 'picked tip ' + (root === a ? 'A' : 'B')]) {
      writeFileSync(join(root, 'file.txt'), label);
      writeFileSync(join(root, 'other.txt'), 'second ' + label);
      git(root, 'add', '--', 'file.txt', 'other.txt');
      git(root, 'commit', '-qm', label, '-m', 'Body: ' + label);
    }
    git(root, 'branch', 'topic', 'HEAD~1');
    writeFileSync(join(root, 'other.txt'), 'staged ' + root);
    git(root, 'add', '--', 'other.txt');
    writeFileSync(join(root, 'file.txt'), 'working ' + root);
  }
  target = git(b, 'rev-parse', 'HEAD~1');
  expect(git(a, 'rev-parse', 'HEAD~1')).toBe(target);
  // Synthetic fetched tip: create an object only, without advancing any ref or touching the index.
  nextTip = git(b, 'commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'incoming B');
  before = snapshot();
});
afterAll(() => rmSync(dir, { recursive: true, force: true }));
afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
  expect(snapshot()).toEqual(before);
});

const view = (id = 'B') => document.getElementById('log-tab-' + id)!;
const table = (id = 'B') => view(id).querySelector<HTMLElement>('.log-table')!;
const selection = (id = 'B') => view(id)?.querySelector('.log-row.selected .subject-text')?.textContent;
const calls = (method: string) => rpcTransport.callsOf('logTabCall').filter((c) => c.params.method === method);
const key = (key: string, extra: KeyboardEventInit = {}) =>
  fireEvent.keyDown(document.activeElement!, { key, cancelable: true, ...extra });
const readRows = (root: string, ...range: string[]) =>
  git(root, '--literal-pathspecs', 'log', '--format=%H|%P|%s', ...range)
    .split('\n')
    .map((line) => {
      const [h, parent, s] = line.split('|');
      return {
        h,
        p: parent ? [parent] : [],
        s,
        b: true,
        refs: [],
        an: 'Fixture',
        cn: 'Fixture',
        ae: 'test@example.invalid',
        at: 1700000000,
        ct: 1700000000,
        g: { lane: 0, color: 0, edges: [], width: 1 },
      };
    });
const context = { refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' };

type MountedLog = {
  rows: ReturnType<typeof readRows>;
  gen: number;
  filter: string;
  holdRows?: Promise<void>;
  refreshError?: Error;
};

function mount(info?: unknown, showFiles?: boolean): Promise<MountedLog>;
function mount(info: unknown, showFiles: boolean, beforeOpenB: () => Promise<void>): Promise<void>;
async function mount(
  info: unknown = context,
  showFiles = false,
  beforeOpenB?: () => Promise<void>,
): Promise<MountedLog | void> {
  const repos = [a, b].map((root) => ({
    root,
    name: 'project',
    activeBranch: 'main',
    headShort: null,
    ahead: 0,
    behind: 0,
    hasTrackedChanges: true,
  }));
  const models = new Map<string, MountedLog>();
  rpcTransport.persistedValue('app', 'shell.sidebarVisible', false);
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: repos[0],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: deferred().promise,
    logOpenTab: ({
      mode,
      repoRoots: [root],
      filters,
      options,
    }: {
      mode: string;
      repoRoots: string[];
      filters: LogFilters;
      options: unknown;
    }) => {
      const ready = () => {
        const tabId = root === a ? 'A' : models.has('B') ? 'B2' : 'B';
        if (mode === 'history') {
          expect(filters.branches).toEqual([target]);
          expect(filters.paths).toEqual(['other.txt']);
        }
        const rows = mode === 'history' ? readRows(root, target, '--', 'other.txt') : readRows(root);
        models.set(tabId, { rows, gen: 1, filter: filters.text });
        const head = { hash: rows[0].h, branch: 'main', detached: false, operation: 'none' };
        return {
          root,
          options,
          filters,
          head,
          refs: [],
          mode,
          title: tabId,
          tabId,
          multi: false,
          repos: [{ root, name: 'project', head, color: 1 }],
          me: { name: 'Fixture', email: '' },
          settings: { columns: { hash: true }, columnWidths: { hash: 90 }, rightWidth: 400, showDetails: false },
        };
      };
      return root === b && beforeOpenB ? beforeOpenB().then(ready) : ready();
    },
    logTabCall: (
      {
        method,
        params,
      }: {
        method: string;
        params: { start: number; count: number; query: string; filters: LogFilters; hashes: string[] };
      },
      { scope }: { scope: string },
    ) => {
      const model = models.get(scope)!;
      if (method === 'setFilters') model.filter = params.filters.text;
      const rows = model.rows.filter((row) => row.s.includes(model.filter));
      if (method === 'rows') {
        const { start, count } = params;
        const page = { start, rows: rows.slice(start, start + count), total: rows.length, done: true, gen: model.gen };
        return model.holdRows ? model.holdRows.then(() => page) : page;
      }
      if (method === 'setFilters') return { title: scope, gen: ++model.gen, total: rows.length, done: true };
      if (showFiles && method === 'details' && scope === 'B' && params.hashes[0] === target) {
        return {
          left: rows[2].h,
          right: target,
          details: [],
          changes: ['file.txt', 'other.txt'].map((path) => ({ root: b, path, status: 'M' })),
        };
      }
      if (method === 'details') return { details: [], changes: [] };
      if (method === 'context') return info;
      if (method === 'findCommit') {
        const index = rows.findIndex((row) => row.h === params.query);
        return index < 0 ? null : { index, hash: rows[index].h };
      }
      if (method === 'refresh') {
        if (model.refreshError) return Promise.reject(model.refreshError);
        const head = { hash: rows[0].h, branch: 'main', detached: false, operation: 'none' };
        rpcTransport.emitEvent('logRefreshEvent', {
          tabId: scope,
          event: {
            refs: [],
            repos: [{ root: scope === 'A' ? a : b, name: 'project', head, color: 1 }],
            head,
            gen: ++model.gen,
            total: rows.length,
            done: true,
          },
        });
        return;
      }
      throw new Error('Unexpected call: ' + method);
    },
  });
  await act(async () => {
    render(<App />);
  });
  await waitFor(() => expect(selection('A')).toBe('picked tip A'));
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(tabs.getByRole('tab', { selected: false }));
  if (beforeOpenB) return;
  await waitFor(() => expect(selection()).toBe('picked tip B'));
  fireEvent.mouseDown(within(table()).getByText('picked ancestor'));
  table().focus();
  expect(document.activeElement).toBe(table());
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  return models.get('B')!;
}

it.each(['C01.08 F2', 'C04.13 menu'])(
  '%s opens one reword editor for the displayed non-HEAD revision; Cancel never submits',
  async (entry) => {
    await mount();
    const pending = deferred<void>();
    rpcTransport.replies({
      logAction: ({ args }: { args: { root: string; hashes: string[] } }) => {
        const hash = args.hashes[0];
        // The host falls back to A while appSetActiveRepo is pending. Both clones contain this exact SHA.
        const message = git(args.root ?? a, 'show', '-s', '--format=%B', hash);
        rpcTransport.emitEvent('appDialogOpenEvent', {
          dialogId: 'edit',
          kind: 'log.newCommitMessage',
          props: { label: 'Edit commit message of ' + hash.slice(0, 8), message, okText: 'Reword' },
        });
        return pending.promise;
      },
      dialogCancel: () => pending.resolve(),
    });
    if (entry === 'C01.08 F2') expect(key('F2')).toBe(false);
    else {
      fireEvent.contextMenu(within(table()).getByText('picked ancestor'));
      fireEvent.click(await screen.findByRole('menuitem', { name: /^Edit Commit Message/ }));
    }
    const dialog = within(await screen.findByRole('dialog', { name: 'New Commit Message' }));
    expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
      ['B', { command: 'commit', args: { id: 'reword', hashes: [target], root: b } }],
    ]);
    expect(dialog.getByText('Edit commit message of ' + target.slice(0, 8))).toBeTruthy();
    expect(dialog.getByRole('textbox')).toHaveProperty('value', 'picked ancestor\n\nBody: picked ancestor');
    fireEvent.input(dialog.getByRole('textbox'), { target: { value: 'cancel this edit' } });
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(rpcTransport.callsOf('dialogCancel').map((c) => c.args)).toEqual([['edit']]);
    expect(rpcTransport.callsOf('dialogSubmit')).toEqual([]);
    await waitFor(() => expect(selection()).toBe('picked ancestor'));
  },
);

it('does not reword multiple rows or process a repeated/composing F2', async () => {
  await mount();
  key('F2', { repeat: true });
  expect(key('F2', { isComposing: true })).toBe(true);
  expect(key('F2', { keyCode: 229 })).toBe(true);
  fireEvent.mouseDown(within(table()).getByText('base'), { shiftKey: true });
  await waitFor(() => expect(table().querySelectorAll('.log-row.selected')).toHaveLength(2));
  key('F2');
  expect(calls('context')).toEqual([]);
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it.each(['switch', 'selection', 'outside HEAD', 'merge'])(
  'a pending F2 does not open a stale or unavailable editor: %s',
  async (change) => {
    const pending = deferred<typeof context>();
    await mount(pending.promise);
    key('F2');
    key('F2');
    expect(calls('context').map((c) => [c.scope, c.params.params])).toEqual([['B', { hashes: [target] }]]);
    if (change === 'switch') act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
    if (change === 'selection') fireEvent.mouseDown(within(table()).getByText('base'));
    await act(async () => {
      pending.resolve({
        ...context,
        operation: change === 'merge' ? 'merge' : 'none',
        inHead: change !== 'outside HEAD',
      });
    });
    expect(rpcTransport.callsOf('logAction')).toEqual([]);
  },
);

it('the Edit Commit Message menu keeps the exact row on which it was requested', async () => {
  const pending = deferred<typeof context>();
  await mount(pending.promise);
  fireEvent.contextMenu(within(table()).getByText('picked ancestor'));
  fireEvent.mouseDown(within(table()).getByText('base'));
  await act(async () => {
    pending.resolve(context);
  });
  rpcTransport.reply('logAction', null);
  fireEvent.click(await screen.findByRole('menuitem', { name: /^Edit Commit Message/ }));
  expect(rpcTransport.callsOf('logAction').map((c) => [c.scope, c.params])).toEqual([
    ['B', { command: 'commit', args: { id: 'reword', hashes: [target], root: b } }],
  ]);
});

it.each([
  ['C01.14', 'F5'],
  ['C01.15', 'r'],
])('%s: %s refreshes only the focused Log instance', async (_, k) => {
  await mount();
  const prior = calls('rows').length;
  expect(key(k, { metaKey: k === 'r' })).toBe(false);
  await waitFor(() => expect(calls('rows')).toHaveLength(prior + 1));
  expect(calls('refresh').map((c) => c.scope)).toEqual(['B']);
  expect(calls('rows').at(-1)?.scope).toBe('B');
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  expect(selection('A')).toBe('picked tip A');
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(2);
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it('C01.17: Option+G opens just one independent tab with B’s live filter, preserving the original selection', async () => {
  await mount();
  const filter = within(view()).getByPlaceholderText('Text or hash');
  filter.focus();
  fireEvent.input(filter, { target: { value: 'picked' } });
  await act(async () => {
    key('Enter');
  });
  expect(within(table()).queryByText('base')).toBeNull();
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  table().focus();
  expect(key('©', { altKey: true, code: 'KeyG' })).toBe(false);
  await waitFor(() => expect(selection('B2')).toBe('picked tip B'));
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(3);
  expect(rpcTransport.paramsOf('logOpenTab')).toMatchObject({
    mode: 'log',
    repoRoots: [b],
    filters: { text: 'picked' },
  });
  expect(view('B2').closest('.tab-view.active')).not.toBeNull();
  expect(within(table('B2')).queryByText('base')).toBeNull();
  expect(within(view('B2')).getByPlaceholderText('Text or hash')).toHaveProperty('value', 'picked');
  expect(selection('A')).toBe('picked tip A');
  const tabs = within(screen.getByRole('tablist', { name: 'Open tabs' }));
  fireEvent.mouseDown(tabs.getByRole('tab', { selected: false }));
  expect(view().closest('.tab-view.active')).not.toBeNull();
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  expect(filter).toHaveProperty('value', 'picked');
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it('C01.21: missing SHA marks the focused Go To field and leaves the selected commit alone', async () => {
  await mount();
  expect(key('f', { metaKey: true })).toBe(false);
  const input = within(view()).getByPlaceholderText('Enter hash or branch/tag name');
  await waitFor(() => expect(document.activeElement).toBe(input));
  const query = 'f'.repeat(40);
  fireEvent.input(input, { target: { value: query } });
  await act(async () => {
    key('Enter');
  });
  expect(calls('findCommit').map((c) => [c.scope, c.params.params])).toEqual([['B', { query }]]);
  expect(input.classList.contains('error')).toBe(true);
  expect(document.activeElement).toBe(input);
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  expect(selection('A')).toBe('picked tip A');
  key('Escape');
  expect(document.activeElement).toBe(table());
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it.each(['menu', 'toolbar'])(
  'History Up to Here: %s opens an inclusive, single-path history in the chosen clone',
  async (entry) => {
    await mount(context, true);
    rpcTransport.reply('logAction', null);
    const panel = within(view());
    const file = await panel.findByText('other.txt');
    const history = panel.getByRole('button', { name: 'History Up to Here' }) as HTMLButtonElement;
    expect(history.disabled).toBe(true);
    fireEvent.mouseDown(file);
    if (entry === 'menu') {
      fireEvent.contextMenu(file);
      const item = await screen.findByRole('menuitem', { name: 'History Up to Here' });
      fireEvent.mouseDown(within(table()).getByText('base'));
      await waitFor(() => expect(panel.queryByText('other.txt')).toBeNull());
      fireEvent.click(item);
    } else {
      expect(history.disabled).toBe(false);
      fireEvent.mouseDown(panel.getByText('file.txt'), { shiftKey: true });
      expect(history.disabled).toBe(true);
      fireEvent.mouseDown(file);
      fireEvent.click(history);
    }
    await waitFor(() => expect(selection('B2')).toBe('picked ancestor'));
    expect(
      rpcTransport
        .callsOf('logOpenTab')
        .filter((c) => c.params.mode === 'history')
        .map((c) => c.params),
    ).toEqual([
      expect.objectContaining({
        repoRoots: [b],
        multi: false,
        filters: { paths: ['other.txt'], branches: [target], users: [], text: '', regex: false, matchCase: false },
      }),
    ]);
    expect(within(table('B2')).queryByText('picked tip B')).toBeNull();
    for (const call of rpcTransport.callsOf('logAction'))
      expect(call.params).toMatchObject({ args: { id: 'followDiff' } });
  },
);

// Exercise the FilterBar itself, not the separate shell tab-strip buttons with the same labels.
const toolbar = (name: string) => fireEvent.click(within(view()).getByRole('button', { name }));
const tabStrip = () => within(screen.getByRole('tablist', { name: 'Open tabs' }));

it.each(['tab strip', 'Log toolbar'])(
  'A20: the %s reports a failed refresh, preserves the selected commit, and retries only B',
  async (entry) => {
    const model = await mount();
    const button = () =>
      within(
        entry === 'tab strip' ? screen.getByRole('tablist', { name: 'Open tabs' }).closest('.tab-strip')! : view(),
      ).getByRole('button', { name: 'Refresh' });
    const rows = () => [...table().querySelectorAll('.subject-text')].map((el) => el.textContent);
    const before = ['picked tip B', 'picked ancestor', 'base'];
    expect(rows()).toEqual(before);
    model.refreshError = new Error('B refresh temporarily unavailable');
    await act(async () => {
      fireEvent.click(button());
    });
    expect(await screen.findByText('B refresh temporarily unavailable')).toBeTruthy();
    expect(rows()).toEqual(before);
    expect(selection()).toBe('picked ancestor');
    expect(selection('A')).toBe('picked tip A');
    expect(calls('refresh').map((c) => c.scope)).toEqual(['B']);

    model.refreshError = undefined;
    model.rows = readRows(b, nextTip);
    await act(async () => {
      fireEvent.click(button());
    });
    await waitFor(() => expect(rows()).toEqual(['incoming B', ...before]));
    expect(selection()).toBe('picked ancestor');
    expect(selection('A')).toBe('picked tip A');
    expect(within(table('A')).queryByText('incoming B')).toBeNull();
    expect(calls('refresh').map((c) => c.scope)).toEqual(['B', 'B']);
  },
);

it('C01.13: a newly arrived commit shifts the selection by one without changing its identity or A', async () => {
  const model = await mount();
  model.rows = readRows(b, nextTip);
  await act(async () => {
    toolbar('Refresh');
  });
  expect(calls('refresh').map((c) => c.scope)).toEqual(['B']);
  expect([...table().querySelectorAll('.subject-text')].map((e) => e.textContent)).toEqual([
    'incoming B',
    'picked tip B',
    'picked ancestor',
    'base',
  ]);
  expect(selection()).toBe('picked ancestor');
  await waitFor(() =>
    expect(
      calls('details')
        .filter((c) => c.scope === 'B')
        .at(-1)?.params.params,
    ).toMatchObject({ hashes: [target] }),
  );
  expect(selection('A')).toBe('picked tip A');
  expect(within(table('A')).queryByText('incoming B')).toBeNull();
  const after = calls('rows').length;
  await act(async () => {
    rpcTransport.emitEvent('logRefreshEvent', {
      tabId: 'B',
      event: {
        refs: [],
        repos: [],
        head: { hash: target, branch: 'main', detached: false, operation: 'none' },
        gen: 1,
        total: 0,
        done: true,
      },
    });
  });
  expect(calls('rows')).toHaveLength(after);
  expect(within(table()).getByText('incoming B')).toBeTruthy();
  expect(selection()).toBe('picked ancestor');
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(2);
});

it('C01.13: a late page from the first Refresh cannot reselect over a newer user choice', async () => {
  const model = await mount();
  const late = deferred<void>();
  model.holdRows = late.promise;
  const prior = calls('rows').length;
  await act(async () => {
    toolbar('Refresh');
  });
  expect(calls('rows')).toHaveLength(prior + 1);
  model.holdRows = undefined;
  model.rows = readRows(b, nextTip);
  await act(async () => {
    toolbar('Refresh');
  });
  expect(calls('refresh').map((c) => c.scope)).toEqual(['B', 'B']);
  await waitFor(() =>
    expect(
      calls('details')
        .filter((c) => c.scope === 'B')
        .at(-1)?.params.params,
    ).toMatchObject({ hashes: [target] }),
  );
  fireEvent.mouseDown(within(table()).getByText('incoming B'));
  await waitFor(() => expect(selection()).toBe('incoming B'));
  await waitFor(() =>
    expect(
      calls('details')
        .filter((c) => c.scope === 'B')
        .at(-1)?.params.params,
    ).toMatchObject({ hashes: [nextTip] }),
  );
  await act(async () => {
    late.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  expect(selection()).toBe('incoming B');
  expect(selection('A')).toBe('picked tip A');
  expect(
    calls('details')
      .filter((c) => c.scope === 'B')
      .at(-1)?.params.params,
  ).toMatchObject({ hashes: [nextTip] });
});

it('C01.13: a valid selection shifted onto the final page still owns the details pane', async () => {
  const model = await mount();
  // Simulate a fetched stretch of history crossing the 200-row bridge boundary.
  const first = model.rows[0];
  const prefix = Array.from({ length: 199 }, (_, index) => ({
    ...first,
    h: (1000 - index).toString(16).padStart(40, '0'),
    s: 'incoming ' + index,
    p: [index === 198 ? first.h : (999 - index).toString(16).padStart(40, '0')],
  }));
  model.rows = [...prefix, ...model.rows];
  const prior = calls('rows').length;
  await act(async () => {
    toolbar('Refresh');
  });
  expect(calls('refresh').map((c) => c.scope)).toEqual(['B']);
  await waitFor(() =>
    expect(
      calls('rows')
        .slice(prior)
        .map((c) => [c.scope, c.params.params]),
    ).toEqual([
      ['B', { start: 0, count: 200 }],
      ['B', { start: 200, count: 200 }],
    ]),
  );
  await waitFor(() =>
    expect(
      calls('details')
        .filter((c) => c.scope === 'B')
        .at(-1)?.params.params,
    ).toMatchObject({ hashes: [target] }),
  );
  expect(calls('findCommit').map((c) => [c.scope, c.params.params])).toEqual([['B', { query: target }]]);
  await waitFor(() => expect(table().scrollTop).toBeGreaterThan(1000));
  fireEvent.scroll(table());
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  expect(table().querySelector('.log-row.selected')?.getAttribute('data-index')).toBe('200');
  expect(selection('A')).toBe('picked tip A');
});

it('C01.16: Open New Git Log Tab clones the B filter, not selection, and closing it leaves both originals intact', async () => {
  await mount();
  rpcTransport.reply('logCloseTab', null);
  const filter = within(view()).getByPlaceholderText('Text or hash');
  fireEvent.input(filter, { target: { value: 'picked' } });
  await act(async () => {
    fireEvent.keyDown(filter, { key: 'Enter' });
  });
  await act(async () => {
    toolbar('Open New Git Log Tab');
  });
  await waitFor(() => expect(selection('B2')).toBe('picked tip B'));
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(3);
  expect(rpcTransport.paramsOf('logOpenTab')).toMatchObject({
    mode: 'log',
    repoRoots: [b],
    multi: false,
    filters: { text: 'picked' },
  });
  expect(tabStrip().getByRole('tab', { selected: true }).textContent).toContain('B2');
  expect(view('B2').closest('.tab-view.active')).not.toBeNull();
  const clone = within(view('B2')).getByPlaceholderText('Text or hash');
  expect(clone).toHaveProperty('value', 'picked');
  fireEvent.input(clone, { target: { value: 'base' } });
  await act(async () => {
    fireEvent.keyDown(clone, { key: 'Enter' });
  });
  await waitFor(() => expect(selection('B2')).toBe('base'));
  expect(calls('setFilters').map((c) => c.scope)).toEqual(['B', 'B2']);
  expect(selection()).toBe('picked ancestor');
  expect(filter).toHaveProperty('value', 'picked');
  expect(selection('A')).toBe('picked tip A');
  await act(async () => {
    fireEvent.click(tabStrip().getByRole('button', { name: 'Close B2' }));
  });
  expect(rpcTransport.callsOf('logCloseTab').map((c) => c.params)).toEqual([{ tabId: 'B2' }]);
  expect(view('B2')).toBeNull();
  expect(view().closest('.tab-view.active')).not.toBeNull();
  expect(selection()).toBe('picked ancestor');
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it('C01.16: closing a still-opening tab releases its late host model without touching the live Log', async () => {
  await mount();
  const late = deferred<{ tabId: string }>();
  rpcTransport.replies({ logOpenTab: late.promise, logCloseTab: null });
  await act(async () => {
    toolbar('Open New Git Log Tab');
  });
  expect(tabStrip().getAllByRole('tab')).toHaveLength(2);
  await act(async () => {
    fireEvent.click(tabStrip().getByRole('button', { name: 'Close Log' }));
  });
  expect(tabStrip().getAllByRole('tab')).toHaveLength(1);
  expect(rpcTransport.callsOf('logCloseTab')).toEqual([]);
  fireEvent.mouseDown(within(table()).getByText('base'));
  await act(async () => {
    late.resolve({ tabId: 'late-B2' });
  });
  expect(rpcTransport.callsOf('logCloseTab').map((c) => c.params)).toEqual([{ tabId: 'late-B2' }]);
  expect(calls('rows').some((c) => c.scope === 'late-B2')).toBe(false);
  expect(view().closest('.tab-view.active')).not.toBeNull();
  expect(selection()).toBe('base');
  expect(selection('A')).toBe('picked tip A');
});

it('A20: the failed main Log retry stays in B, surfaces another failure, then restores that exact repository', async () => {
  const again = deferred<void>();
  const recovered = deferred<void>();
  let attempts = 0;
  await mount(context, false, () => {
    attempts++;
    if (attempts === 1) return Promise.reject(new Error('B history is temporarily unavailable'));
    return attempts === 2 ? again.promise : recovered.promise;
  });
  const notice = (text: string) =>
    screen.findByText(text).then((message) => message.closest('.tab-notice')! as HTMLElement);
  const retry = async (text: string) => {
    const error = await notice(text);
    expect(error.closest('.tab-view.active')).not.toBeNull();
    fireEvent.click(within(error).getByRole('button', { name: 'Refresh' }));
  };
  await retry('B history is temporarily unavailable');
  await act(async () => {
    again.reject(new Error('B history could not be reopened'));
  });
  await retry('B history could not be reopened');

  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(tabs.getByRole('tab', { selected: false }));
  await waitFor(() => expect(view('A').closest('.tab-view.active')).not.toBeNull());
  await act(async () => {
    recovered.resolve();
  });
  await waitFor(() => expect(selection('B')).toBe('picked tip B'));
  expect(view('A').closest('.tab-view.active')).not.toBeNull();
  expect(selection('A')).toBe('picked tip A');
  fireEvent.click(tabs.getByRole('tab', { selected: false }));
  await waitFor(() => expect(view('B').closest('.tab-view.active')).not.toBeNull());
  const expected = readRows(b).map((row) => row.h.slice(0, 8));
  expect([...table('B').querySelectorAll('.log-row .hash')].map((el) => el.textContent)).toEqual(expected);
  expect(rpcTransport.callsOf('logOpenTab').map((call) => [call.params.mode, call.params.repoRoots])).toEqual([
    ['log', [a]],
    ['log', [b]],
    ['log', [b]],
    ['log', [b]],
  ]);
  expect(calls('refresh')).toHaveLength(0);
  expect(screen.queryByText(/B history (is|could)/)).toBeNull();
});
