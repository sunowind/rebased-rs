import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { persisted } from '../../lib/rpc';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { BranchesState, CommitViewState, LogFilters, RepoSummary } from '../../types/bindings';
import { App } from '../App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('../../lib/keys', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../lib/keys')>()),
  isMac: true,
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
  vi.restoreAllMocks();
});

const a = '/fixture/a/project';
const b = '/fixture/b/project';
const repos: RepoSummary[] = [a, b].map((root) => ({
  root,
  name: 'project',
  activeBranch: root === a ? 'main' : 'dev',
  headShort: null,
  ahead: 1,
  behind: 1,
  hasTrackedChanges: true,
}));
const branches: BranchesState = {
  mac: true,
  sync: false,
  common: [],
  fetching: false,
  top: [],
  settings: {
    groupByDirectory: false,
    groupByRepository: true,
    showRecent: true,
    showTags: true,
    searchActions: true,
    syncControl: false,
  },
  repos: repos.map(({ root, name, activeBranch }) => ({
    root,
    name,
    branch: activeBranch,
    operation: 'none',
    recent: [],
    refs: [{ name: activeBranch!, type: 'local', fullName: 'refs/heads/' + activeBranch, current: true }],
  })),
};
const commit: CommitViewState = {
  repos: branches.repos,
  included: [a + '\0draft.ts', b + '\0draft.ts'],
  changelists: [
    {
      id: 'default',
      name: 'Default',
      isDefault: true,
      files: [a + '\0draft.ts', b + '\0draft.ts'],
      changes: [a, b].map((root) => ({ root, path: 'draft.ts', status: 'M' })),
    },
  ],
  conflicts: [],
  ignored: [],
  shelves: [],
  stashes: [],
  unversioned: [],
  messageHistory: [],
  options: { author: '', signOff: false, extraMoveCommit: false },
  loading: false,
  settings: {
    doubleClick: 'diff',
    groupByDirectory: false,
    groupByRepository: false,
    showDiffPreview: false,
    showIgnored: false,
    showRecycledShelves: true,
  },
};

const cmd = (key: string, shiftKey = false) => ({ key, metaKey: true, shiftKey });
const keys = {
  quick: cmd('p'),
  palette: cmd('P', true),
  branches: { ctrlKey: true, key: 'v' },
  backquote: { ...cmd('~', true), code: 'Backquote' },
  log: { altKey: true, key: '©', code: 'KeyG' },
  open: cmd('o'),
  settings: cmd(','),
  console: cmd('C', true),
  update: cmd('t'),
  commit: cmd('k'),
  push: cmd('K', true),
  main: cmd('9'),
};
const press = (chord: KeyboardEventInit, flags: KeyboardEventInit = {}) =>
  fireEvent.keyDown(document.activeElement!, { ...chord, ...flags, cancelable: true });
const calls = (method: string) => rpcTransport.callsOf(method).map((call) => call.params);
const menu = (name: string) => act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:' + name }));
const focus = (el: HTMLElement) => {
  el.focus();
  expect(document.activeElement).toBe(el);
};
const selection = () =>
  within(screen.getByRole('tablist', { name: 'Open repositories' })).getByRole('tab', { selected: true });
const panel = (name: string) => within(screen.getByRole('dialog', { name }));
const close = () => press({ key: 'Escape' });

async function mount(mode: 'editor' | 'welcome' | 'rail' | 'log' = 'editor') {
  const empty = mode === 'welcome';
  let n = 0;
  rpcTransport
    .persistedValue('app', 'shell.sidebarVisible', mode === 'editor')
    .persistedValue('commit', 'message:' + a, 'A draft')
    .persistedValue('commit', 'message:' + b, 'B draft');
  rpcTransport.replies({
    appGetState: {
      repos: empty ? [] : repos,
      activeRepo: empty ? null : repos[0],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: { consoleLineLimit: 1000 },
    },
    appGetConsoleHistory: [],
    appSetActiveRepo: deferred().promise,
    commitReady: { state: commit, draft: '' },
    commitIdentity: { name: 'Fixture', email: 'test@example.invalid', signingEnabled: false },
    branchesReady: branches,
    repoListFiles: { root: b, files: ['B-target.ts'] },
    logOpenTab:
      mode !== 'log'
        ? deferred().promise
        : ({ repoRoots: [root], filters, options }: { repoRoots: string[]; filters: LogFilters; options: unknown }) => {
            const tabId = root === a ? 'A' : 'B' + ++n;
            const head = { hash: 'a'.repeat(40), branch: 'main', detached: false, operation: 'none' };
            return {
              root,
              options,
              filters: { ...filters, text: tabId + ' filter' },
              head,
              refs: [],
              mode: 'log',
              title: tabId,
              tabId,
              multi: false,
              repos: [{ root, name: 'project', head, color: 1 }],
              me: { name: 'Fixture', email: '' },
              settings: { columns: { hash: true }, columnWidths: { hash: 90 }, rightWidth: 400, showDetails: false },
            };
          },
    logTabCall: { start: 0, rows: [], total: 0, done: true, gen: 1 },
  });
  await act(async () => {
    render(<App />);
  });
  if (empty) {
    expect(document.querySelector('.shell-welcome')).toBeTruthy();
    focus(screen.getByRole('button', { name: 'Git Console' }));
    return;
  }
  const roots = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  const second = await roots.findByRole('tab', { selected: false });
  await act(async () => {
    fireEvent.click(second);
  });
  expect(selection().getAttribute('data-tip')).toBe(b);
  if (mode === 'editor') {
    const field = await screen.findByRole('textbox', { name: 'Commit Message' });
    expect(field).toHaveProperty('value', 'B draft');
    focus(field);
  } else focus(selection());
}

it('A75/A76: Quick Open and Command Palette from an editor own focus, switch modes and restore the draft', async () => {
  await mount();
  const editor = document.activeElement;
  expect(press(cmd('p'), { ctrlKey: true, metaKey: false })).toBe(true);
  expect(press(keys.quick)).toBe(false);
  const quick = panel('Quick Open File');
  expect(await quick.findByRole('option', { name: /B-target/ })).toBeTruthy();
  expect(document.activeElement).toBe(quick.getByRole('combobox'));
  press(keys.quick, { repeat: true });
  expect(calls('repoListFiles')).toEqual([{ root: b }]);
  close();
  expect(document.activeElement).toBe(editor);
  expect(press(keys.palette)).toBe(false);
  const query = panel('Command Palette').getByRole('combobox');
  await waitFor(() => expect(document.activeElement).toBe(query));
  press(keys.palette, { repeat: true });
  expect(document.activeElement).toBe(query);
  expect(calls('branchesReady')).toHaveLength(1);
  const count = rpcTransport.calls.length;
  for (const key of [keys.push, keys.main, keys.open, keys.log, keys.update, keys.settings, keys.backquote]) press(key);
  menu('openSettings');
  expect(rpcTransport.calls).toHaveLength(count);
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(document.activeElement).toBe(query);
  press(keys.quick);
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(panel('Quick Open File').getByRole('combobox')).toBe(document.activeElement);
  close();
  expect(editor).toHaveProperty('value', 'B draft');
});

it('A77: editable Ctrl+V and Cmd+V never open Branches, including window-targeted menu forwarding', async () => {
  await mount();
  const editor = document.activeElement;
  expect(press(cmd('v'))).toBe(true);
  expect(press(keys.branches)).toBe(true);
  expect(fireEvent.keyDown(window, keys.branches)).toBe(true);
  expect(calls('branchesReady')).toEqual([]);
  expect(document.activeElement).toBe(editor);
  expect(editor).toHaveProperty('value', 'B draft');
  focus(selection());
  expect(press(keys.branches)).toBe(false);
  const input = await panel('Branches').findByRole('textbox');
  await waitFor(() => expect(document.activeElement).toBe(input));
  expect(calls('branchesReady')).toHaveLength(1);
  expect(press(keys.branches)).toBe(true);
  close();
  expect(screen.queryByRole('dialog')).toBeNull();
  focus(selection());
  fireEvent.keyDown(window, keys.branches);
  expect(await panel('Branches').findByRole('textbox')).toBeTruthy();
  expect(calls('branchesReady')).toHaveLength(2);
});

it('A78: physical Shift+Cmd+Backquote owns Branches, not Console, from the editable surface', async () => {
  await mount();
  expect(press(keys.backquote)).toBe(false);
  const input = await panel('Branches').findByRole('textbox');
  press(keys.backquote, { repeat: true });
  expect(panel('Branches').getByRole('textbox')).toBe(input);
  expect(calls('branchesReady')).toHaveLength(1);
  expect(document.querySelector('.shell-console')).toBeNull();
  close();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('A79/A86: a visible Log owns Option+G once inside and outside it, then Cmd+9 restores B’s main tab', async () => {
  await mount('log');
  const log = (id: string) => document.getElementById('log-tab-' + id)!;
  const active = () => document.querySelector('.tab-view.active .log-tab')?.id;
  const ready = async (id: string) => {
    await waitFor(() => expect(active()).toBe('log-tab-' + id));
    await waitFor(() =>
      expect(
        rpcTransport.callsOf('logTabCall').some((call) => call.scope === id && call.params.method === 'rows'),
      ).toBe(true),
    );
  };
  await ready('B1');
  // jsdom has no layout. Supply the visible view’s real-world nonempty rect list.
  vi.spyOn(log('B1'), 'getClientRects').mockReturnValue([new DOMRect()] as unknown as DOMRectList);
  focus(selection());
  const count = calls('logOpenTab').length;
  expect(press(keys.log)).toBe(false);
  expect(calls('logOpenTab').slice(count)).toEqual([
    expect.objectContaining({ mode: 'log', repoRoots: [b], filters: expect.objectContaining({ text: 'B1 filter' }) }),
  ]);
  await ready('B2');
  vi.restoreAllMocks();
  focus(log('B2').querySelector<HTMLElement>('.log-table')!);
  for (const flags of [{ repeat: true }, { isComposing: true }, { keyCode: 229 }]) press(keys.log, flags);
  expect(calls('logOpenTab')).toHaveLength(count + 1);
  press(keys.log);
  expect(calls('logOpenTab').slice(count + 1)).toEqual([
    expect.objectContaining({ repoRoots: [b], filters: expect.objectContaining({ text: 'B2 filter' }) }),
  ]);
  await ready('B3');
  expect(press(keys.main)).toBe(false);
  await waitFor(() => expect(document.activeElement).toBe(log('B1').querySelector('.log-table')));
  expect(active()).toBe('log-tab-B1');
  expect(calls('logOpenTab')).toHaveLength(count + 2);
  expect(calls('logCloseTab')).toEqual([]);
});

it('A79: shell fallback without an initialized log targets the displayed clone only', async () => {
  await mount('rail');
  const count = calls('logOpenTab').length;
  press(keys.log);
  press(keys.log, { repeat: true });
  expect(calls('logOpenTab').slice(count)).toEqual([expect.objectContaining({ mode: 'log', repoRoots: [b] })]);
});

it('A80: DOM picker request has a single in-flight owner; simulated cancellation leaves selection intact', async () => {
  await mount('rail');
  const pending = deferred<null>();
  rpcTransport.reply('appPickAndOpenRepo', pending.promise);
  press(keys.open);
  press(keys.open, { repeat: true });
  press(keys.open);
  expect(calls('appPickAndOpenRepo')).toHaveLength(1);
  await act(async () => pending.resolve(null));
  expect(selection().getAttribute('data-tip')).toBe(b);
  expect(calls('appOpenRepo')).toEqual([]);
  expect(calls('appSetActiveRepo')).toEqual([{ root: b }]);
  press(keys.open);
  expect(calls('appPickAndOpenRepo')).toHaveLength(2);
});

it('A81: Settings is a single focus owner over all shell keys and host palette events', async () => {
  await mount();
  const editor = document.activeElement;
  expect(press(keys.settings)).toBe(false);
  const field = screen.getByLabelText('Git executable path');
  await waitFor(() => expect(document.activeElement).toBe(field));
  const count = rpcTransport.calls.length;
  for (const key of Object.values(keys)) press(key);
  menu('openSettings');
  menu('openCommandPalette');
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(document.activeElement).toBe(field);
  expect(document.querySelector('.shell-console')).toBeNull();
  expect(rpcTransport.calls).toHaveLength(count);
  close();
  expect(document.activeElement).toBe(editor);
  expect(calls('appUpdateSettings')).toEqual([]);
});

it('A82: Shift+Cmd+C toggles the global Git Console once, never a terminal or clipboard operation', async () => {
  await mount();
  const count = rpcTransport.calls.length;
  press(keys.console);
  press(keys.console, { repeat: true });
  expect(document.querySelectorAll('.shell-console')).toHaveLength(1);
  expect(persisted('shell.consoleVisible', false)).toBe(true);
  press(keys.console);
  expect(document.querySelector('.shell-console')).toBeNull();
  expect(rpcTransport.calls).toHaveLength(count);
});

it.each([
  {
    chord: keys.update,
    action: 'updateProject',
    kind: 'ops.update',
    title: 'Update Project',
    props: { method: 'merge', saveChanges: 'stash', repos: [b], canReset: true },
  },
  {
    chord: keys.push,
    action: 'push',
    kind: 'ops.push',
    title: 'Push — project',
    props: {
      title: 'Push — project',
      tagsMode: 'none',
      runHooks: true,
      forceAllowed: true,
      repos: [
        {
          root: b,
          name: 'project',
          source: 'dev',
          remote: 'origin',
          target: 'dev',
          remotes: ['origin'],
          remoteBranches: { origin: ['dev'] },
          checked: true,
          isNew: false,
          hasUpstream: true,
          commits: [{ hash: 'b'.repeat(40), subject: 'B only', author: 'Fixture', date: 1 }],
        },
      ],
    },
  },
])(
  'A83/A85: $action opens once for B and can be cancelled without submission',
  async ({ chord, action, kind, title, props }) => {
    await mount('rail');
    const wait = deferred<void>();
    rpcTransport.replies({
      branchesRunTop: wait.promise,
      dialogCancel: () => wait.resolve(),
      dialogRebaseCommitChanges: [],
    });
    expect(press(chord)).toBe(false);
    press(chord, { repeat: true });
    press(chord);
    expect(calls('branchesRunTop')).toEqual([{ action, root: b }]);
    act(() => rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: action, kind, props }));
    const dialog = panel(title);
    expect(dialog.getByText(b)).toBeTruthy();
    expect(dialog.queryByText(a)).toBeNull();
    if (action === 'push') expect(dialog.getByText('B only', { selector: '.subject' })).toBeTruthy();
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    });
    expect(rpcTransport.last('dialogCancel')?.args).toEqual([action]);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(calls('dialogSubmit')).toEqual([]);
    expect(calls('branchesRunTop')).toHaveLength(1);
  },
);

it('A80/A84/A85: the Commit editor owns options and local commit chords instead of shell commands', async () => {
  await mount();
  const editor = document.activeElement as HTMLElement;
  rpcTransport.reply('commitCommit', { ok: false });
  press(keys.open);
  expect(document.activeElement).toBe(screen.getByLabelText('Author:'));
  close();
  focus(editor);
  for (const chord of [keys.commit, keys.push]) {
    await act(async () => {
      press(chord);
      press(chord, { repeat: true });
    });
  }
  expect(calls('commitCommit')).toEqual(
    [false, true].map((push) =>
      expect.objectContaining({ push, message: 'B draft', keys: [b + '\0draft.ts'], noVerify: false }),
    ),
  );
  expect(calls('branchesRunTop')).toEqual([]);
  expect(calls('appPickAndOpenRepo')).toEqual([]);
});

it('A84: Cmd+K opens the displayed commit editor, never commits', async () => {
  await mount('rail');
  expect(press(keys.commit)).toBe(false);
  press(keys.commit, { repeat: true });
  const editor = await screen.findByRole('textbox', { name: 'Commit Message' });
  await waitFor(() => expect(document.activeElement).toBe(editor));
  expect(editor).toHaveProperty('value', 'B draft');
  expect(calls('commitReady')).toHaveLength(1);
  expect(calls('commitCommit')).toEqual([]);
});

it('A75–86: shell ignores composition, extra modifiers and previously consumed keys', async () => {
  await mount('rail');
  const count = rpcTransport.calls.length;
  for (const flags of [{ isComposing: true }, { keyCode: 229 }, { metaKey: true, ctrlKey: true }]) {
    for (const key of Object.values(keys)) expect(press(key, flags)).toBe(true);
  }
  selection().addEventListener('keydown', (e) => e.preventDefault(), { once: true });
  press(keys.push);
  expect(rpcTransport.calls).toHaveLength(count);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.querySelector('.shell-console')).toBeNull();
  expect(persisted('shell.sidebarVisible', false)).toBe(false);
});

it('A75–86: welcome protects repository-only actions but still offers palette, settings, console and open', async () => {
  await mount('welcome');
  const count = rpcTransport.calls.length;
  for (const chord of [
    keys.quick,
    keys.branches,
    keys.backquote,
    keys.log,
    keys.update,
    keys.commit,
    keys.push,
    keys.main,
  ])
    press(chord);
  expect(persisted('shell.sidebarVisible', false)).toBe(false);
  expect(rpcTransport.calls).toHaveLength(count);
  expect(screen.queryByRole('dialog')).toBeNull();
  press(keys.palette);
  expect(panel('Command Palette').getByRole('combobox')).toBeTruthy();
  close();
  press(keys.settings);
  expect(screen.getByLabelText('Git executable path')).toBeTruthy();
  close();
  press(keys.console);
  expect(document.querySelector('.shell-console')).toBeTruthy();
  rpcTransport.reply('appPickAndOpenRepo', null);
  await act(async () => {
    press(keys.open);
  });
  expect(calls('appPickAndOpenRepo')).toHaveLength(1);
  expect(document.querySelector('.shell-welcome')).toBeTruthy();
});

it('AC-4B.1: menu:gitCommit / menu:gitPush / menu:gitBranches route to shell handlers without JS eval', async () => {
  await mount('rail');
  menu('gitPush');
  expect(calls('branchesRunTop')).toEqual([{ action: 'push', root: b }]);

  menu('gitBranches');
  const branchesInput = await panel('Branches').findByRole('textbox');
  await waitFor(() => expect(document.activeElement).toBe(branchesInput));
  expect(calls('branchesReady')).toHaveLength(1);
  close();
  expect(screen.queryByRole('dialog')).toBeNull();

  focus(selection());
  menu('gitCommit');
  const editor = await screen.findByRole('textbox', { name: 'Commit Message' });
  await waitFor(() => expect(document.activeElement).toBe(editor));
  expect(editor).toHaveProperty('value', 'B draft');
  expect(calls('commitCommit')).toEqual([]);

  // Editable focus must keep blocking menu:gitBranches (A77 invariant).
  menu('gitBranches');
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(calls('branchesReady')).toHaveLength(1);
});

it('AC-4B.1: menu:git* events respect modal, palette, and welcome guards', async () => {
  await mount('rail');
  press(keys.settings);
  const field = screen.getByLabelText('Git executable path');
  await waitFor(() => expect(document.activeElement).toBe(field));
  const count = rpcTransport.calls.length;
  menu('gitCommit');
  menu('gitPush');
  menu('gitBranches');
  expect(rpcTransport.calls).toHaveLength(count);
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(persisted('shell.sidebarVisible', false)).toBe(false);
  close();

  press(keys.palette);
  const query = panel('Command Palette').getByRole('combobox');
  await waitFor(() => expect(document.activeElement).toBe(query));
  const paletteCount = rpcTransport.calls.length;
  menu('gitCommit');
  menu('gitPush');
  menu('gitBranches');
  expect(rpcTransport.calls).toHaveLength(paletteCount);
  expect(screen.getAllByRole('dialog')).toHaveLength(1);
  expect(persisted('shell.sidebarVisible', false)).toBe(false);
  close();

  cleanup();
  rpcTransport.reset();
  await mount('welcome');
  const welcomeCount = rpcTransport.calls.length;
  menu('gitCommit');
  menu('gitPush');
  menu('gitBranches');
  expect(rpcTransport.calls).toHaveLength(welcomeCount);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(persisted('shell.sidebarVisible', false)).toBe(false);
});
