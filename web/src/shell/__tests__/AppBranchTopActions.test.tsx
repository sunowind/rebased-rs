import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { BranchesState, CommitViewState, RepoSummary } from '../../types/bindings';
import { App } from '../App';

// Exercise the macOS Backspace alias in the rendered component, not physical keyboard input.
vi.mock('../../lib/keys', async () => ({
  ...(await vi.importActual<typeof import('../../lib/keys')>('../../lib/keys')),
  isMac: true,
}));
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

afterEach(() => {
  closePopup();
  cleanup();
  rpcTransport.reset();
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
    headHash: (root === a ? '1' : '2').repeat(40),
    operation: 'none',
    recent: [],
    refs: [
      {
        name: activeBranch!,
        type: 'local',
        fullName: 'refs/heads/' + activeBranch,
        current: true,
        upstream: 'origin/' + activeBranch,
      },
      {
        name: 'topic',
        type: 'local',
        fullName: 'refs/heads/topic',
        upstream: 'origin/topic',
        hash: (root === a ? 'a' : 'b').repeat(40),
      },
      { name: 'origin/remote-topic', type: 'remote', fullName: 'refs/remotes/origin/remote-topic', remote: 'origin' },
      {
        name: root === a ? 'tag-a' : 'tag-b',
        type: 'tag',
        hash: (root === a ? '9' : '8').repeat(40),
        fullName: root === a ? 'refs/tags/tag-a' : 'refs/tags/tag-b',
      },
      ...Array.from({ length: root === a ? 0 : 45 }, (_, i) => ({
        name: 'extra' + i,
        type: 'local' as const,
        fullName: 'refs/heads/extra' + i,
      })),
    ],
  })),
  top: [
    { label: 'Update Project…', action: 'ideagittool.updateProject', shortcut: '⌘T' },
    { label: 'Commit…', action: 'ideagittool.commit', shortcut: '⌘K' },
    { label: 'Push…', action: 'ideagittool.push', shortcut: '⇧⌘K' },
    { label: '', separator: true },
    { label: 'New Branch…', action: 'ideagittool.createBranch', shortcut: '⌥⌘N' },
    { label: 'Checkout Tag or Revision…', action: 'ideagittool.checkoutTagOrRevision' },
  ],
};
const commit: CommitViewState = {
  repos: branches.repos,
  changelists: [],
  included: [],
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

const calls = (method: string) => rpcTransport.callsOf(method).map((c) => c.params);
const pill = () => document.querySelector<HTMLButtonElement>('.branch-pill')!;
const popup = () => screen.queryByRole('dialog', { name: 'Branches' });

async function start() {
  rpcTransport
    .persistedValue('app', 'shell.sidebarVisible', false)
    .persistedValue('commit', 'tab', 'shelf')
    .persistedValue('commit', 'message:' + a, 'A draft')
    .persistedValue('commit', 'message:' + b, 'B draft');
  rpcTransport.replies({
    appGetState: {
      repos,
      activeRepo: repos[0],
      recentRepos: [],
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    commitReady: { state: commit, draft: '' },
    commitIdentity: { name: 'Fixture', email: 'test@example.com', signingEnabled: false },
    // The user selected B; do not let an implicit host fallback stand in for the displayed target.
    appSetActiveRepo: deferred().promise,
    branchesReady: branches,
    logOpenTab: deferred().promise,
  });
  await act(async () => {
    render(<App />);
  });
  const tabs = within(screen.getByRole('tablist', { name: 'Open repositories' }));
  fireEvent.click(await tabs.findByRole('tab', { selected: false }));
  expect(tabs.getByRole('tab', { selected: true }).getAttribute('data-tip')).toBe(b);
  expect(pill().textContent).toContain('dev');
}

async function top(label: string) {
  fireEvent.click(pill());
  const panel = within(popup()!);
  const search = await panel.findByRole('textbox');
  await waitFor(() => expect(document.activeElement).toBe(search));
  expect(panel.getAllByText('project')).toHaveLength(2);
  expect(panel.getByText('topic').closest('[role=option]')?.getAttribute('data-id')).toContain(a);
  const action = panel.getByText(label).closest<HTMLElement>('[role=option]')!;
  await act(async () => {
    fireEvent.click(action);
  });
  expect(popup()).toBeNull();
  expect(pill().getAttribute('aria-expanded')).toBe('false');
  expect(calls('branchesReady')).toHaveLength(1);
  expect(calls('branchesRunRef')).toEqual([]);
}

it.each([
  {
    id: 'C09.16',
    label: 'Update Project…',
    action: 'updateProject',
    kind: 'ops.update',
    title: 'Update Project',
    props: { method: 'merge', saveChanges: 'stash', repos: [b], canReset: true },
  },
  {
    id: 'C09.18',
    label: 'Push…',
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
  {
    id: 'C09.19',
    label: 'New Branch…',
    action: 'createBranch',
    kind: 'ops.newBranch',
    title: "New Branch from 'dev'",
    props: {
      title: "New Branch from 'dev'",
      okLabel: 'Create',
      initial: '',
      mode: 'create',
      checkout: true,
      showCheckout: true,
      showOverwrite: true,
      locals: ['dev', 'topic'],
      remotes: ['origin/dev'],
    },
  },
  {
    id: 'C09.20',
    label: 'Checkout Tag or Revision…',
    action: 'checkoutTagOrRevision',
    kind: 'ops.checkoutRevision',
    title: 'Checkout Tag or Revision',
    props: {
      root: b,
      refs: [
        { value: 'refs/heads/dev', label: 'dev' },
        { value: 'refs/tags/tag-b', label: 'tag-b', icon: 'nodes/tag' },
        { value: 'refs/heads/topic', label: 'topic' },
      ],
    },
  },
])(
  '$id: $label targets the displayed clone once and cancels without submission',
  async ({ id, label, action, kind, title, props }) => {
    await start();
    const pending = deferred<void>();
    rpcTransport.replies({
      branchesRunTop: () => {
        rpcTransport.emitEvent('appDialogOpenEvent', { dialogId: id, kind, props });
        return pending.promise;
      },
      dialogRebaseCommitChanges: [],
      dialogCancel: () => pending.resolve(),
    });
    await top(label);
    expect(calls('branchesRunTop')).toEqual([{ action: 'ideagittool.' + action, root: b }]);
    const dialog = within(await screen.findByRole('dialog', { name: title }));
    if (action === 'updateProject' || action === 'push') {
      expect(dialog.getByText(b)).toBeTruthy();
      expect(dialog.queryByText(a)).toBeNull();
      if (action === 'push') {
        expect(dialog.getByText('origin')).toBeTruthy();
        expect(dialog.getAllByText('dev')).toHaveLength(2);
        expect(dialog.getByText('B only', { selector: '.subject' })).toBeTruthy();
        expect(rpcTransport.last('dialogRebaseCommitChanges')?.args).toEqual([
          id,
          {
            root: b,
            hashes: ['b'.repeat(40)],
            pushPreview: { target: 0, selection: 1 },
          },
        ]);
      } else expect(dialog.getByRole('radio', { name: /Merge incoming/ })).toHaveProperty('checked', true);
    } else {
      const field = dialog.getByRole('textbox');
      await waitFor(() => expect(document.activeElement).toBe(field));
      expect(field).toHaveProperty('value', '');
      if (action === 'createBranch') {
        expect(dialog.getByRole('checkbox', { name: 'Checkout branch' })).toHaveProperty('checked', true);
        fireEvent.input(field, { target: { value: 'new-topic' } });
        expect(dialog.getByRole('button', { name: 'Create' })).toHaveProperty('disabled', false);
      } else {
        expect(dialog.getByRole('button', { name: 'Checkout' })).toHaveProperty('disabled', true);
        fireEvent.keyDown(field, { key: 'ArrowDown' });
        const choices = within(document.querySelector<HTMLElement>('.combo-popup')!);
        expect(choices.queryByText('tag-a')).toBeNull();
        fireEvent.click(choices.getByText('tag-b'));
        expect(dialog.getByText(b)).toBeTruthy();
        expect(dialog.queryByText(a)).toBeNull();
        expect(field).toHaveProperty('value', 'refs/tags/tag-b');
        expect(dialog.getByRole('button', { name: 'Checkout' })).toHaveProperty('disabled', false);
      }
    }
    await act(async () => {
      fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
    });
    expect(rpcTransport.callsOf('dialogCancel').map((c) => c.args)).toEqual([[id]]);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(calls('branchesRunTop')).toHaveLength(1);
    expect(
      rpcTransport.methods().filter((m) => /^(dialogSubmit|branchesRunRef|ops|commitCommit|branchesFetch)/.test(m)),
    ).toEqual([]);
  },
);

it('C09.17: Commit focuses the displayed draft without delegating to a delayed global shortcut', async () => {
  await start();
  await top('Commit…');
  expect(calls('branchesRunTop')).toEqual([]);
  const editor = await screen.findByRole('textbox', { name: 'Commit Message' });
  expect(editor).toHaveProperty('value', 'B draft');
  await waitFor(() => expect(document.activeElement).toBe(editor));
  expect(calls('commitCommit')).toEqual([]);
});

it.each(['switch', 'dismiss'])(
  '%s: late ready cannot restore the original popup or dispatch an action',
  async (mode) => {
    await start();
    const ready = deferred<BranchesState>();
    rpcTransport.reply('branchesReady', ready.promise);
    fireEvent.click(pill());
    expect(popup()).toBeTruthy();
    if (mode === 'dismiss') fireEvent.click(pill());
    else act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: a }));
    expect(popup()).toBeNull();
    act(() => rpcTransport.emitEvent('appActiveRepoEvent', { root: b }));
    await act(async () => {
      ready.resolve(branches);
    });
    expect(popup()).toBeNull();
    expect(calls('branchesRunTop')).toEqual([]);
    expect(calls('branchesReady')).toHaveLength(1);
  },
);

it.each(['Popup', 'Palette'])('%s: a rejected ref checkout produces one visible error', async (source) => {
  await start();
  const failure = deferred<void>();
  rpcTransport.reply('branchesRunRef', () => failure.promise);
  if (source === 'Popup') {
    fireEvent.click(pill());
    const row = (await within(popup()!).findByText('topic')).closest<HTMLElement>('[role=option]')!;
    fireEvent.dblClick(row);
    expect(popup()).toBeNull();
  } else {
    act(() => rpcTransport.emitEvent('appMenuEvent', { name: 'menu:openCommandPalette' }));
    const palette = within(screen.getByRole('dialog', { name: 'Command Palette' }));
    fireEvent.input(palette.getByRole('combobox'), { target: { value: 'topic' } });
    fireEvent.click((await palette.findAllByRole('option', { name: /topic/ }))[0]);
  }
  expect(calls('branchesRunRef')).toHaveLength(1);
  const message = 'Checkout blocked. Commit or stash your changes first.';
  await act(async () => {
    failure.reject(new Error(message));
  });
  expect(await screen.findAllByText(message)).toHaveLength(1);
  expect(screen.queryByRole('dialog', { name: 'Command Palette' })).toBeNull();
});

it('C09.11: a double click checks out only the clicked noncurrent row, closes and drops a pending submenu', async () => {
  await start();
  const late = deferred<{ label: string; action: string }[]>();
  rpcTransport.replies({ branchesRefActions: () => late.promise, branchesRunRef: undefined });
  fireEvent.click(pill());
  const panel = within(popup()!);
  const search = await panel.findByRole('textbox');
  await waitFor(() => expect(document.activeElement).toBe(search));
  fireEvent.input(search, { target: { value: 'topic' } });
  const row = (root: string) =>
    panel.getAllByRole('option').find((el) => el.getAttribute('data-id') === root + '|local|refs/heads/topic')!;
  fireEvent.contextMenu(row(b));
  const target = row(a);
  fireEvent.click(target, { detail: 1 });
  expect(target.getAttribute('aria-selected')).toBe('true');
  fireEvent.click(target, { detail: 2 });
  fireEvent.dblClick(target, { detail: 2 });
  expect(popup()).toBeNull();
  await act(async () => {
    late.resolve([{ label: 'Checkout', action: 'checkout' }]);
  });
  expect(screen.queryByRole('menuitem', { name: 'Checkout' })).toBeNull();
  expect(calls('branchesRunRef')).toEqual([
    {
      action: 'checkout',
      root: a,
      type: 'local',
      name: 'topic',
      currentBranch: 'main',
      expectedHead: '1'.repeat(40),
      expectedHash: 'a'.repeat(40),
    },
  ]);
  expect(calls('branchesRefActions')).toHaveLength(1);
});

it.each(['Delete', 'Backspace'])(
  'C09.12: %s requires list focus and the exact local branch, not a stale row or toolbar focus',
  async (key) => {
    await start();
    const pending = deferred<{ label: string; action: string }[]>();
    rpcTransport.replies({ branchesRunRef: undefined, branchesRefActions: () => pending.promise });
    fireEvent.click(pill());
    const panel = within(popup()!);
    const search = await panel.findByRole('textbox');
    const list = panel.getByRole('listbox');
    const row = (root: string, name: string) =>
      panel.getAllByRole('option').find((el) => el.getAttribute('data-id') === root + '|local|refs/heads/' + name)!;
    fireEvent.input(search, { target: { value: 'main' } });
    expect(row(a, 'main').getAttribute('aria-selected')).toBe('true');
    list.focus();
    fireEvent.keyDown(list, { key });
    fireEvent.input(search, { target: { value: 'topic' } });
    search.focus();
    expect(fireEvent.keyDown(search, { key })).toBe(true);
    expect(document.activeElement).toBe(search);
    const fav = row(a, 'topic').querySelector('button')!;
    fav.focus();
    fireEvent.keyDown(fav, { key });
    list.focus();
    for (const guard of [
      { metaKey: true },
      { shiftKey: true },
      { repeat: true },
      { isComposing: true },
      { keyCode: 229 },
    ]) {
      fireEvent.keyDown(list, { key, ...guard });
    }
    fireEvent.contextMenu(row(b, 'topic'));
    expect(row(b, 'topic').getAttribute('aria-selected')).toBe('true');
    // If B disappears during search, a refresh must not select and delete the first clone A.
    act(() => rpcTransport.emitEvent('branchesStateEvent', { state: { ...branches, repos: [branches.repos[0]] } }));
    fireEvent.keyDown(list, { key });
    expect(calls('branchesRunRef')).toEqual([]);
    act(() => rpcTransport.emitEvent('branchesStateEvent', { state: branches }));
    fireEvent.contextMenu(row(b, 'topic'));
    expect(document.activeElement).toBe(list);
    expect(fireEvent.keyDown(list, { key })).toBe(false);
    await act(async () => {
      pending.resolve([{ label: 'Delete', action: 'delete' }]);
    });
    expect(screen.queryByRole('menuitem', { name: 'Delete' })).toBeNull();
    expect(calls('branchesRunRef')).toEqual([
      {
        action: 'delete',
        root: b,
        type: 'local',
        name: 'topic',
        currentBranch: 'dev',
        expectedHead: '2'.repeat(40),
        expectedHash: 'b'.repeat(40),
      },
    ]);
  },
);

it.each([
  ['rename', 'Rename…'],
  ['delete', 'Delete'],
  ['newBranchFrom', "New Branch from 'topic'…"],
])('popup %s keeps the exact selected clone and local tip', async (id, label) => {
  await start();
  const action = 'ideagittool.branch.' + id;
  rpcTransport.replies({ branchesRefActions: [{ label, action }], branchesRunRef: undefined });
  fireEvent.click(pill());
  const panel = within(popup()!);
  fireEvent.contextMenu(await panel.findByText('topic'));
  fireEvent.click(await screen.findByRole('menuitem', { name: label }));
  expect(calls('branchesRunRef')).toEqual([
    {
      action,
      root: a,
      type: 'local',
      name: 'topic',
      currentBranch: 'main',
      expectedHead: '1'.repeat(40),
      expectedHash: 'a'.repeat(40),
    },
  ]);
});

it('sends the exact branch snapshot to Update from the popup as well', async () => {
  await start();
  rpcTransport.replies({
    branchesRefActions: [{ label: 'Update', action: 'ideagittool.branch.update' }],
    branchesRunRef: undefined,
  });
  fireEvent.click(pill());
  const panel = within(popup()!);
  const topic = await panel.findByText('topic');
  fireEvent.contextMenu(topic);
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Update' }));
  expect(calls('branchesRunRef')).toEqual([
    {
      action: 'ideagittool.branch.update',
      root: a,
      type: 'local',
      name: 'topic',
      arg: 'origin/topic',
      currentBranch: 'main',
      expectedHead: '1'.repeat(40),
      expectedHash: 'a'.repeat(40),
    },
  ]);
});

it.each([true, false])(
  'a clicked checkout submenu is valid only for the original row snapshot (refresh: %s)',
  async (refresh) => {
    await start();
    rpcTransport.replies({
      branchesRefActions: [{ label: 'Checkout', action: 'ideagittool.branch.checkout' }],
      branchesRunRef: undefined,
    });
    fireEvent.click(pill());
    const panel = within(popup()!);
    await panel.findByRole('textbox');
    await act(async () => {
      fireEvent.contextMenu(panel.getByText('topic').closest('[role=option]')!);
      await Promise.resolve();
    });
    const entry = await screen.findByRole('menuitem', { name: 'Checkout' });
    if (refresh)
      act(() =>
        rpcTransport.emitEvent('branchesStateEvent', {
          state: {
            ...branches,
            repos: branches.repos.map((repo) => ({ ...repo, headHash: '9'.repeat(40) })),
          },
        }),
      );
    fireEvent.click(entry);
    expect(calls('branchesRunRef')).toEqual(
      refresh
        ? []
        : [
            {
              action: 'checkout',
              root: a,
              type: 'local',
              name: 'topic',
              currentBranch: 'main',
              expectedHead: '1'.repeat(40),
              expectedHash: 'a'.repeat(40),
            },
          ],
    );
    if (!refresh) expect(popup()).toBeNull();
  },
);

it('dismissing a ref menu or double-clicking the current branch does not checkout', async () => {
  await start();
  rpcTransport.reply('branchesRefActions', [{ label: 'Checkout', action: 'ideagittool.branch.checkout' }]);
  fireEvent.click(pill());
  const panel = within(popup()!);
  await panel.findByRole('textbox');
  fireEvent.dblClick(
    panel.getAllByRole('option').find((el) => el.getAttribute('data-id') === a + '|local|refs/heads/main')!,
  );
  expect(popup()).toBeTruthy();
  await act(async () => {
    fireEvent.contextMenu(panel.getByText('topic').closest('[role=option]')!);
    await Promise.resolve();
  });
  await screen.findByRole('menuitem', { name: 'Checkout' });
  fireEvent.keyDown(document.activeElement!, { key: 'ArrowDown' });
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  await waitFor(() => expect(screen.queryByRole('menuitem')).toBeNull());
  expect(calls('branchesRunRef')).toEqual([]);
});

it('C08.22: Branches Delete confirms the clicked remote row and can cancel without submission', async () => {
  await start();
  rpcTransport.replies({
    branchesRefActions: [{ label: 'Delete', action: 'delete' }],
    branchesRunRef: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'remote-delete',
        kind: 'confirm',
        props: {
          title: 'Delete Remote Branch',
          message: 'Permanently delete this branch from the remote repository?',
          details: 'Repository: ' + a + '\nRemote: origin\nRemote branch: refs/heads/remote-topic',
          buttons: [
            { id: 'Cancel', label: 'Cancel', primary: true },
            { id: 'Delete', label: 'Delete', primary: false },
          ],
        },
      });
      return undefined;
    },
    dialogSubmit: { ok: true },
  });
  fireEvent.click(pill());
  const panel = within(popup()!);
  await panel.findByRole('textbox');
  const list = panel.getByRole('listbox');
  // Search the remote ref without treating the currently active B as its owner.
  fireEvent.input(panel.getByRole('textbox'), { target: { value: 'remote-topic' } });
  const row = await waitFor(() => {
    const item = within(list)
      .getAllByRole('option')
      .find((el) => el.getAttribute('data-id')?.includes(a) && el.textContent?.includes('remote-topic'));
    expect(item).toBeTruthy();
    return item!;
  });
  fireEvent.contextMenu(row);
  await act(async () => {
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Delete' }));
  });
  expect(calls('branchesRunRef')).toEqual([{ action: 'delete', root: a, name: 'origin/remote-topic', type: 'remote' }]);
  const dialog = within(await screen.findByRole('dialog', { name: 'Delete Remote Branch' }));
  expect(dialog.getByText(new RegExp(a))).toBeTruthy();
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([
    ['remote-delete', { button: 'Cancel', checked: false }],
  ]);
});

it.each([
  ['Push', 'Cancel'],
  ['Push', 'Push'],
  ['Delete', 'Cancel'],
  ['Delete', 'Delete'],
])('C08.23/24: popup %s Tag shows the reviewed repository and tag before %s', async (verb, button) => {
  await start();
  const action = 'ideagittool.tag.' + verb.toLowerCase();
  const title = verb + ' Tag';
  const label = verb === 'Push' ? title : verb;
  const message = verb === 'Push' ? 'Push only this tag to the configured remote?' : 'Delete this local tag?';
  const destination = verb === 'Push' ? 'Destination: team → ' : 'Local tag: ';
  const details =
    'Repository: ' +
    a +
    '\n' +
    destination +
    'refs/tags/tag-a\nTag object: ' +
    'd'.repeat(40) +
    '\nCommit: ' +
    '9'.repeat(40);
  rpcTransport.replies({
    branchesRefActions: [{ label, action }],
    branchesRunRef: () => {
      rpcTransport.emitEvent('appDialogOpenEvent', {
        dialogId: 'tag-review',
        kind: 'confirm',
        props: {
          title,
          message,
          details,
          buttons: [
            { id: 'Cancel', label: 'Cancel', primary: true },
            { id: verb, label: verb },
          ],
        },
      });
    },
    dialogSubmit: { ok: true },
  });
  fireEvent.click(pill());
  const panel = within(popup()!);
  fireEvent.contextMenu(await panel.findByText('tag-a'));
  await act(async () => {
    fireEvent.click(await screen.findByRole('menuitem', { name: label }));
  });
  expect(calls('branchesRunRef')).toEqual([
    {
      action,
      root: a,
      name: 'tag-a',
      type: 'tag',
      currentBranch: 'main',
      expectedHead: '1'.repeat(40),
      expectedHash: '9'.repeat(40),
    },
  ]);
  const dialog = within(await screen.findByRole('dialog', { name: title }));
  expect(dialog.getByText(/Repository:/).textContent).toBe(details);
  expect(calls('dialogSubmit')).toEqual([]);
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: button }));
  });
  expect(rpcTransport.callsOf('dialogSubmit').map((c) => c.args)).toEqual([['tag-review', { button, checked: false }]]);
});

function operationPopup(step: string, conflicts = false): BranchesState {
  return {
    ...branches,
    sync: true,
    repos: [
      {
        ...branches.repos[0],
        operation: 'merge',
        operationActions: [{ label: 'Abort Merge', action: 'ideagittool.abortOperation' }],
      },
      {
        ...branches.repos[1],
        operation: 'rebase',
        rebaseAbortToken: step,
        operationActions: [
          { label: 'Abort Rebase', action: 'ideagittool.abortOperation' },
          conflicts
            ? { label: 'Resolve Conflicts…', action: 'ideagittool.resolveConflicts' }
            : { label: 'Continue Rebase', action: 'ideagittool.continueOperation' },
          { label: 'Skip Commit', action: 'ideagittool.skipCommit' },
        ],
      },
    ],
  };
}

async function openOperations(conflicts = false) {
  rpcTransport.replies({
    branchesReady: operationPopup('step-b', conflicts),
    commitOperation: null,
    commitResolveConflicts: null,
  });
  fireEvent.click(pill());
  const panel = within(popup()!);
  const search = await panel.findByRole('textbox');
  await waitFor(() => expect(document.activeElement).toBe(search));
  expect(panel.queryByText('Abort Merge')).toBeNull();
  return { panel, search };
}

it.each([
  ['Skip Commit', 'Skip', 'skip'],
  ['Abort Rebase', 'Abort', 'abort'],
])(
  'C09.21: %s reviews B only, Cancel/Escape never write, confirmation sends the displayed step once',
  async (label, button, action) => {
    await start();
    for (const decision of ['Cancel', 'Escape', button]) {
      const { panel } = await openOperations(true);
      fireEvent.click(panel.getByText(label));
      expect(popup()).toBeNull();
      const prompt = await screen.findByRole('alertdialog', { name: label });
      expect(prompt.textContent).toContain(b);
      expect(prompt.textContent).not.toContain(a);
      expect(prompt.textContent).toContain('Local changes may be lost');
      expect(calls('commitOperation')).toEqual([]);
      if (decision === 'Escape') fireEvent.keyDown(prompt, { key: 'Escape' });
      else fireEvent.click(within(prompt).getByRole('button', { name: decision }));
      expect(screen.queryByRole('alertdialog')).toBeNull();
    }
    expect(calls('commitOperation')).toEqual([
      { root: b, expectedOperation: 'rebase', rebaseAbortToken: 'step-b', action },
    ]);
    expect(calls('branchesRunTop')).toEqual([]);
    expect(calls('branchesRunRef')).toEqual([]);
  },
);

it('C09.21: conflicts route to B Resolve, never Continue or a bare operation', async () => {
  await start();
  const { panel } = await openOperations(true);
  expect(panel.queryByText('Continue Rebase')).toBeNull();
  fireEvent.click(panel.getByText('Resolve Conflicts…'));
  expect(popup()).toBeNull();
  expect(calls('commitResolveConflicts')).toEqual([{ root: b }]);
  expect(calls('commitOperation')).toEqual([]);
  expect(calls('branchesRunTop')).toEqual([]);
});

it('C09.21: a refreshed step disarms the previous keyboard selection until reselected', async () => {
  await start();
  const { panel, search } = await openOperations();
  fireEvent.input(search, { target: { value: 'Continue Rebase' } });
  const selection = () => panel.getByText('Continue Rebase').closest('[role=option]')?.getAttribute('aria-selected');
  expect(selection()).toBe('true');
  const oldRow = panel.getByText('Continue Rebase').closest('[role=option]')!;
  await act(async () => rpcTransport.emitEvent('branchesStateEvent', { state: operationPopup('new-step-b') }));
  expect(oldRow.isConnected).toBe(false);
  expect(selection()).toBe('false');
  fireEvent.keyDown(search, { key: 'Enter' });
  expect(calls('commitOperation')).toEqual([]);
  fireEvent.keyDown(search, { key: 'ArrowDown' });
  fireEvent.keyDown(search, { key: 'Enter', repeat: true });
  expect(calls('commitOperation')).toEqual([]);
  fireEvent.keyDown(search, { key: 'Enter' });
  expect(popup()).toBeNull();
  expect(calls('commitOperation')).toEqual([
    { root: b, expectedOperation: 'rebase', rebaseAbortToken: 'new-step-b', action: 'continue' },
  ]);
  expect(calls('branchesRunTop')).toEqual([]);
});
