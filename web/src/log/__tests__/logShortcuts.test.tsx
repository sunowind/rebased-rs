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
const [a, b] = ['A', 'B'].map(side => join(dir, side, 'project'));
function git(root: string, ...args: string[]) {
  if (root !== a && root !== b) throw new Error('Unexpected Git target');
  return execFileSync('git', ['-c', 'core.hooksPath=/dev/null', ...args], {
    cwd: root, encoding: 'utf8',
    env: {
      PATH: '/usr/bin:/bin', HOME: dir, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_AUTHOR_NAME: 'Fixture', GIT_COMMITTER_NAME: 'Fixture', GIT_AUTHOR_EMAIL: 'test@example.invalid',
      GIT_COMMITTER_EMAIL: 'test@example.invalid', GIT_AUTHOR_DATE: '2024-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2024-01-01T00:00:00Z',
    },
  }).trimEnd();
}
const snapshot = () => [a, b].map(root => [
  git(root, 'show-ref', '--head'), git(root, 'ls-files', '--stage', '-z'),
  readFileSync(join(root, '.git/index')), readFileSync(join(root, 'file.txt')), readFileSync(join(root, 'other.txt')),
]);
let before: ReturnType<typeof snapshot>;
let target: string;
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
const calls = (method: string) => rpcTransport.callsOf('logTabCall').filter(c => c.params.method === method);
const key = (key: string, extra: KeyboardEventInit = {}) => fireEvent.keyDown(document.activeElement!, { key, cancelable: true, ...extra });
const readRows = (root: string, ...range: string[]) => git(root, '--literal-pathspecs', 'log', '--format=%H|%P|%s', ...range).split('\n').map(line => {
  const [h, parent, s] = line.split('|');
  return { h, p: parent ? [parent] : [], s, b: true, refs: [], an: 'Fixture', cn: 'Fixture',
    ae: 'test@example.invalid', at: 1700000000, ct: 1700000000, g: { lane: 0, color: 0, edges: [], width: 1 } };
});
const context = { refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' };

async function mount(info: unknown = context, showFiles = false) {
  const repos = [a, b].map(root => ({
    root, name: 'project', activeBranch: 'main', headShort: null, ahead: 0, behind: 0, hasTrackedChanges: true,
  }));
  const models = new Map<string, { rows: ReturnType<typeof readRows>; gen: number; filter: string }>();
  rpcTransport.persistedValue('app', 'shell.sidebarVisible', false);
  rpcTransport.replies({
    appGetState: { repos, activeRepo: repos[0], recentRepos: [], theme: { themeClass: 'ij-light', dark: false }, settings: {} },
    appGetConsoleHistory: [], appSetActiveRepo: deferred().promise,
    logOpenTab: ({ mode, repoRoots: [root], filters, options }: { mode: string; repoRoots: string[]; filters: LogFilters; options: unknown }) => {
      const tabId = root === a ? 'A' : models.has('B') ? 'B2' : 'B';
      if (mode === 'history') {
        expect(filters.branches).toEqual([target]);
        expect(filters.paths).toEqual(['other.txt']);
      }
      const rows = mode === 'history' ? readRows(root, target, '--', 'other.txt') : readRows(root);
      models.set(tabId, { rows, gen: 1, filter: filters.text });
      const head = { hash: rows[0].h, branch: 'main', detached: false, operation: 'none' };
      return {
        root, options, filters, head, refs: [], mode, title: tabId, tabId, multi: false,
        repos: [{ root, name: 'project', head, color: 1 }], me: { name: 'Fixture', email: '' },
        settings: { columns: { hash: true }, columnWidths: { hash: 90 }, rightWidth: 400, showDetails: false },
      };
    },
    logTabCall: ({ method, params }: { method: string; params: { start: number; count: number; filters: LogFilters; hashes: string[] } }, { scope }: { scope: string }) => {
      const model = models.get(scope)!;
      if (method === 'setFilters') model.filter = params.filters.text;
      const rows = model.rows.filter(row => row.s.includes(model.filter));
      if (method === 'rows') {
        const { start, count } = params;
        return { start, rows: rows.slice(start, start + count), total: rows.length, done: true, gen: model.gen };
      }
      if (method === 'setFilters') return { title: scope, gen: ++model.gen, total: rows.length, done: true };
      if (showFiles && method === 'details' && scope === 'B' && params.hashes[0] === target) {
        return { left: rows[2].h, right: target, details: [], changes: ['file.txt', 'other.txt'].map(path => ({ root: b, path, status: 'M' })) };
      }
      if (method === 'details') return { details: [], changes: [] };
      if (method === 'context') return info;
      if (method === 'findCommit') return null;
      if (method === 'refresh') {
        const head = { hash: rows[0].h, branch: 'main', detached: false, operation: 'none' };
        rpcTransport.emitEvent('logRefreshEvent', { tabId: scope, event: {
          refs: [], repos: [{ root: scope === 'A' ? a : b, name: 'project', head, color: 1 }],
          head, gen: ++model.gen, total: rows.length, done: true,
        } });
        return;
      }
      throw new Error('Unexpected call: ' + method);
    },
  });
  await act(async () => { render(<App />); });
  await waitFor(() => expect(selection('A')).toBe('picked tip A'));
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(tabs.getByRole('tab', { selected: false }));
  await waitFor(() => expect(selection()).toBe('picked tip B'));
  fireEvent.mouseDown(within(table()).getByText('picked ancestor'));
  table().focus();
  expect(document.activeElement).toBe(table());
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
}

it.each(['C01.08 F2', 'C04.13 menu'])('%s opens one reword editor for the displayed non-HEAD revision; Cancel never submits', async entry => {
  await mount();
  const pending = deferred<void>();
  rpcTransport.replies({
    logAction: ({ args }: { args: { root: string; hashes: string[] } }) => {
      const hash = args.hashes[0];
      // The host falls back to A while appSetActiveRepo is pending. Both clones contain this exact SHA.
      const message = git(args.root ?? a, 'show', '-s', '--format=%B', hash);
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'edit', kind: 'log.newCommitMessage',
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
  expect(rpcTransport.callsOf('logAction').map(c => [c.scope, c.params])).toEqual([
    ['B', { command: 'commit', args: { id: 'reword', hashes: [target], root: b } }],
  ]);
  expect(dialog.getByText('Edit commit message of ' + target.slice(0, 8))).toBeTruthy();
  expect(dialog.getByRole('textbox')).toHaveProperty('value', 'picked ancestor\n\nBody: picked ancestor');
  fireEvent.input(dialog.getByRole('textbox'), { target: { value: 'cancel this edit' } });
  await act(async () => { fireEvent.click(dialog.getByRole('button', { name: 'Cancel' })); });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(rpcTransport.callsOf('dialogCancel').map(c => c.args)).toEqual([['edit']]);
  expect(rpcTransport.callsOf('dialogSubmit')).toEqual([]);
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
});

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

it.each(['switch', 'selection', 'outside HEAD', 'merge'])('a pending F2 does not open a stale or unavailable editor: %s', async change => {
  const pending = deferred<typeof context>();
  await mount(pending.promise);
  key('F2');
  key('F2');
  expect(calls('context').map(c => [c.scope, c.params.params])).toEqual([['B', { hashes: [target] }]]);
  if (change === 'switch') act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
  if (change === 'selection') fireEvent.mouseDown(within(table()).getByText('base'));
  await act(async () => {
    pending.resolve({ ...context, operation: change === 'merge' ? 'merge' : 'none', inHead: change !== 'outside HEAD' });
  });
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it('the Edit Commit Message menu keeps the exact row on which it was requested', async () => {
  const pending = deferred<typeof context>();
  await mount(pending.promise);
  fireEvent.contextMenu(within(table()).getByText('picked ancestor'));
  fireEvent.mouseDown(within(table()).getByText('base'));
  await act(async () => { pending.resolve(context); });
  rpcTransport.reply('logAction', null);
  fireEvent.click(await screen.findByRole('menuitem', { name: /^Edit Commit Message/ }));
  expect(rpcTransport.callsOf('logAction').map(c => [c.scope, c.params])).toEqual([
    ['B', { command: 'commit', args: { id: 'reword', hashes: [target], root: b } }],
  ]);
});

it.each([['C01.14', 'F5'], ['C01.15', 'r']])('%s: %s refreshes only the focused Log instance', async (_, k) => {
  await mount();
  const prior = calls('rows').length;
  expect(key(k, { metaKey: k === 'r' })).toBe(false);
  await waitFor(() => expect(calls('rows')).toHaveLength(prior + 1));
  expect(calls('refresh').map(c => c.scope)).toEqual(['B']);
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
  await act(async () => { key('Enter'); });
  expect(within(table()).queryByText('base')).toBeNull();
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  table().focus();
  expect(key('©', { altKey: true, code: 'KeyG' })).toBe(false);
  await waitFor(() => expect(selection('B2')).toBe('picked tip B'));
  expect(rpcTransport.callsOf('logOpenTab')).toHaveLength(3);
  expect(rpcTransport.paramsOf('logOpenTab')).toMatchObject({ mode: 'log', repoRoots: [b], filters: { text: 'picked' } });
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
  await act(async () => { key('Enter'); });
  expect(calls('findCommit').map(c => [c.scope, c.params.params])).toEqual([['B', { query }]]);
  expect(input.classList.contains('error')).toBe(true);
  expect(document.activeElement).toBe(input);
  await waitFor(() => expect(selection()).toBe('picked ancestor'));
  expect(selection('A')).toBe('picked tip A');
  key('Escape');
  expect(document.activeElement).toBe(table());
  expect(rpcTransport.callsOf('logAction')).toEqual([]);
});

it.each(['menu', 'toolbar'])('History Up to Here: %s opens an inclusive, single-path history in the chosen clone', async entry => {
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
  expect(rpcTransport.callsOf('logOpenTab').filter(c => c.params.mode === 'history').map(c => c.params)).toEqual([
    expect.objectContaining({ repoRoots: [b], multi: false,
      filters: { paths: ['other.txt'], branches: [target], users: [], text: '', regex: false, matchCase: false } }),
  ]);
  expect(within(table('B2')).queryByText('picked tip B')).toBeNull();
  for (const call of rpcTransport.callsOf('logAction')) expect(call.params).toMatchObject({ args: { id: 'followDiff' } });
});
