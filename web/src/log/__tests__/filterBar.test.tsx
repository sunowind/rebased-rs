// Filter bar of a log tab (web/src/log/filterBar.tsx): the debounced text filter with Regex / Match
// Case toggles, the Branch / User / Date / Paths filter chips with their popover pickers (Plan 01
// replaced the host prompts with anchored popovers), the active-chip text and its clear button, and
// the history-mode toolbar.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LogFilters, LogInit, LogUiSettings, RowsResult } from '../../types/bindings';
import { deferred, rpcTransport } from '../../test/rpcMock';
import { installDomShims } from '../../test/dom';
import { closePopup } from '../../lib/menu';
import { FilterBar } from '../filterBar';
import { BranchesPanel } from '../branches';
import { DialogView } from '../../dialog/frame';
import '../../dialog/dialogs/ops/remotes';
import { LogTable, rootColor } from '../table';
import { createLogStore, LogStoreContext, type LogStore, type LogStoreCallbacks } from '../store';

// Exercise the macOS Backspace alias in the rendered component, not physical keyboard input.
vi.mock('../../lib/keys', async () => ({
  ...(await vi.importActual<typeof import('../../lib/keys')>('../../lib/keys')),
  isMac: true,
}));
vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

// `commands.logTabCall` is the single typed bridge for the dynamic LogService methods; keep the
// original method names in the tests by dispatching on `params.method`. Dedicated commands are
// asserted under their camelCase command names.
const dedicated: Record<string, string> = {
  action: 'logAction',
  openDiff: 'logOpenDiff',
  openBlame: 'logOpenBlame',
  pickPaths: 'logPickPaths',
};
const methodReplies = new Map<string, (p: Record<string, unknown>) => unknown>();
const reply = (method: string, value: unknown | ((p: Record<string, unknown>) => unknown)) => {
  const handler = typeof value === 'function' ? (value as (p: Record<string, unknown>) => unknown) : () => value;
  if (dedicated[method]) rpcTransport.reply(dedicated[method], handler);
  else methodReplies.set(method, handler);
};
const callsOf = (method: string) =>
  dedicated[method]
    ? rpcTransport.callsOf(dedicated[method])
    : rpcTransport.callsOf('logTabCall').filter((c) => c.params.method === method);
const last = (method: string) => callsOf(method).pop();
const paramsOf = (method: string) => {
  const c = last(method);
  if (!c) throw new Error(`no call for "${method}"`);
  return (dedicated[method] ? c.params : (c.params.params ?? {})) as Record<string, unknown>;
};
const installTabCall = () => {
  methodReplies.clear();
  rpcTransport.reply('logTabCall', (p: Record<string, unknown>) => {
    const h = methodReplies.get(String(p.method));
    if (!h) return Promise.reject(new Error(`unexpected logTabCall ${String(p.method)}`));
    return h((p.params ?? {}) as Record<string, unknown>);
  });
};

installDomShims();

const hash = (i: number) => `${i.toString(16).padStart(4, '0')}${'f'.repeat(36)}`;

const settings: LogUiSettings = {
  showBranches: true,
  columns: { author: true, date: true, hash: true, signature: false },
  columnWidths: { author: 120, date: 120, hash: 90, signature: 40 },
  compactRefs: true,
  showTagNames: true,
  showLongEdges: true,
  preferCommitDate: false,
  refsOnLeft: false,
  showDetails: false,
  showRootNames: false,
  highlightMyCommits: true,
  highlightMergeCommits: true,
  highlightCurrentBranch: true,
  changesGroupByDirectory: true,
  changesGroupByRepository: true,
  showOnlyAffectedChanges: false,
  showDiffPreview: false,
  diffPreviewLocation: 'bottom',
  diffUnified: false,
  diffCollapseUnchanged: true,
  diffPreviewSize: 200,
  branchesGroupByDirectory: true,
  branchesGroupByRepository: true,
  branchesShowTags: true,
  branchesSingleClickFilter: false,
  branchesSingleClickNavigate: false,
  showMyBranches: false,
  rightWidth: 400,
  branchesWidth: 260,
};

const filters = (patch: Partial<LogFilters> = {}): LogFilters => ({
  branches: [],
  users: [],
  paths: [],
  text: '',
  regex: false,
  matchCase: false,
  ...patch,
});

// Matching author, path and branch from the real Git date/text query fixture.
const filtered = { branches: ['main'], users: ['Test'], paths: ['a.txt'] };

const init = (patch: Partial<LogInit> = {}): LogInit => ({
  tabId: 't1',
  mode: 'log',
  title: 'Log',
  repos: [{ root: '/repo', name: 'rebased', head: { branch: 'main', detached: false, operation: 'none' }, color: 1 }],
  multi: false,
  root: '/repo',
  refs: [
    { fullName: 'refs/heads/main', name: 'main', type: 'local', hash: hash(0), current: true },
    { fullName: 'refs/heads/feature/x', name: 'feature/x', type: 'local', hash: hash(1) },
    { fullName: 'refs/remotes/origin/main', name: 'origin/main', type: 'remote', hash: hash(0), remote: 'origin' },
  ],
  head: { branch: 'main', hash: hash(0), detached: false, operation: 'none' },
  filters: filters(),
  options: { sort: 'date', firstParent: false },
  settings,
  me: { name: 'Jane Doe', email: 'jane@example.com' },
  ...patch,
});

let store: LogStore | undefined;

const create = (patch: Partial<LogInit> = {}, cb: LogStoreCallbacks = {}) => {
  store = createLogStore('t1', init(patch), cb);
  return store;
};

const renderBar = (s: LogStore, onGoTo = vi.fn()) =>
  render(
    <LogStoreContext.Provider value={s}>
      <FilterBar onGoTo={onGoTo} />
    </LogStoreContext.Provider>,
  );

const searchInput = () => screen.getByPlaceholderText('Text or hash') as HTMLInputElement;
/** The active (value) state of a filter chip row. */
const activeChip = (el: Element | null) => el?.closest('.filter-chip')?.classList.contains('active');
const chip = (name: string) => screen.getByRole('button', { name });

/** The applied filters of the last `setFilters` call. */
const applied = () => paramsOf('setFilters').filters as LogFilters;

beforeEach(() => {
  rpcTransport.reset();
  installTabCall();
  reply('rows', () => ({ start: 0, rows: [], total: 0, done: true, gen: 1 }) satisfies RowsResult);
  reply('setFilters', { total: 0, done: true, title: 'Filtered', gen: 2 });
  reply('authors', ['Jane Doe <jane@example.com>', 'John Roe <john@example.com>']);
  reply('pickPaths', ['src/log']);
});

afterEach(() => {
  closePopup();
  cleanup();
  store?.stop();
  store = undefined;
});

describe('FilterBar: text filter', () => {
  it('applies the text filter on Enter', async () => {
    const s = create();
    renderBar(s);
    fireEvent.input(searchInput(), { target: { value: 'login' } });
    fireEvent.keyDown(searchInput(), { key: 'Enter' });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual(filters({ text: 'login' }));
    expect(s.filters.text).toBe('login');
  });

  it('clears the text filter with the inline clear button', async () => {
    const s = create({ filters: filters({ text: 'login' }) });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual(filters({ text: '' }));
  });

  it('toggles Regex and Match Case through the inline buttons', async () => {
    const before = filters({ ...filtered, text: '^Fix [0-9]+$', since: 1_704_067_200, until: 1_704_585_599 });
    const s = create({ filters: before });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Regex' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied()).toEqual({ ...before, regex: true });
    expect(screen.getByRole('button', { name: 'Regex' }).getAttribute('aria-pressed')).toBe('true');

    fireEvent.click(screen.getByRole('button', { name: 'Match Case' }));
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(2));
    expect(applied()).toEqual({ ...before, regex: true, matchCase: true });
    expect(screen.getByRole('button', { name: 'Match Case' }).getAttribute('aria-pressed')).toBe('true');
    expect(searchInput().value).toBe('^Fix [0-9]+$');
  });

  it('Escape clears an applied query and moves the focus to the table otherwise', async () => {
    const s = create({ filters: filters({ text: 'login' }) });
    renderBar(s);
    // The table lives under the tab container that focusLogTable() looks up.
    const tab = document.createElement('div');
    tab.id = 'log-tab-t1';
    const table = document.createElement('div');
    table.className = 'log-table';
    tab.appendChild(table);
    document.body.appendChild(tab);
    const focus = vi.spyOn(table, 'focus');

    fireEvent.keyDown(searchInput(), { key: 'Escape' });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied().text).toBe('');
    expect(focus).not.toHaveBeenCalled();

    fireEvent.keyDown(searchInput(), { key: 'Escape' });
    expect(focus).toHaveBeenCalled();
    tab.remove();
  });
});

describe('FilterBar: branch chip', () => {
  it('lists the local / remote refs and applies the picked branch from the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('Branch'));
    });

    const menu = screen.getByRole('menu');
    expect(within(menu).getByRole('menuitem', { name: 'HEAD' })).toBeTruthy();
    expect(within(menu).getByRole('menuitem', { name: 'Local' })).toBeTruthy();

    await act(async () => {
      fireEvent.click(within(menu).getByRole('menuitem', { name: 'Select…' }));
    });
    const list = screen.getByRole('listbox', { name: 'Filter by Branch' });
    const option = within(list).getByRole('option', { name: /feature\/x/ });
    await act(async () => {
      fireEvent.click(option);
    });
    expect(option.getAttribute('aria-selected')).toBe('true');

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'OK' }));
    });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    expect(applied().branches).toEqual(['refs/heads/feature/x']);
    // The menu is closed and the chip shows the active value with a clear button.
    expect(screen.queryByRole('menu')).toBeNull();
    await waitFor(() => expect(activeChip(screen.getByText('feature/x', { exact: false })), 'chip value').toBeTruthy());
    expect(document.querySelector('.filter-chip.active')?.textContent).toContain('feature/x');
  });

  it('allows a legacy short-name selection to be removed and re-added with an exact ref', async () => {
    const s = create({ filters: filters({ branches: ['main'] }) });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: /^Branch:/ }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    const local = screen.getByRole('option', { name: /^main.*local/ });
    expect(local.getAttribute('aria-selected')).toBe('true');
    fireEvent.click(local);
    expect(local.getAttribute('aria-selected')).toBe('false');
    fireEvent.click(local);
    fireEvent.click(chip('OK'));
    expect(applied().branches).toEqual(['refs/heads/main']);
  });

  it('filters the branch list by the search box of the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('Branch'));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    });

    fireEvent.input(
      within(
        screen.getByRole('listbox', { name: 'Filter by Branch' }).parentElement as HTMLElement,
      ).getByPlaceholderText('Text or hash'),
      {
        target: { value: 'origin' },
      },
    );
    const list = screen.getByRole('listbox', { name: 'Filter by Branch' });
    expect(within(list).getAllByRole('option')).toHaveLength(1);
    expect(within(list).getByRole('option', { name: /origin\/main/ })).toBeTruthy();
  });

  it('picks HEAD straight from the menu', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('Branch'));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'HEAD' }));
    });
    await waitFor(() => expect(applied().branches).toEqual(['HEAD']));
  });

  it.each(['Enter', ' '])(
    'preserves keyboard activation on Clear (%s) without opening the branch menu',
    async (key) => {
      const refs = ['refs/heads/main', 'refs/remotes/origin/main'];
      const s = create({ filters: filters({ branches: refs, users: ['Test'] }) });
      renderBar(s);
      const trigger = chip('Branch: main, origin/main');
      const clear = chip('Clear Branch filter');
      expect(trigger.getAttribute('title')).toBe(`Branch: ${refs.join(', ')}`);
      expect(trigger.parentElement).toBe(clear.parentElement);
      expect(clear.tagName).toBe('BUTTON');
      clear.focus();
      expect(fireEvent.keyDown(clear, { key })).toBe(true);
      expect(screen.queryByRole('menu')).toBeNull();
      expect(callsOf('setFilters')).toHaveLength(0);
      // jsdom does not supply the native click synthesized by activating a button.
      fireEvent.keyUp(clear, { key });
      fireEvent.click(clear, { detail: 0 });
      await waitFor(() => expect(applied()).toEqual(filters({ users: ['Test'] })));
      expect(screen.queryByRole('menu')).toBeNull();
      expect(document.activeElement).toBe(chip('Branch'));
    },
  );

  it('clears the branch filter from the chip', async () => {
    const s = create({ filters: filters({ branches: ['main'] }) });
    const { container } = renderBar(s);
    const active = container.querySelector('.filter-chip.active')!;
    await act(async () => {
      fireEvent.click(within(active as HTMLElement).getByRole('button', { name: 'Clear Branch filter' }));
    });
    await waitFor(() => expect(applied().branches).toEqual([]));
  });
});

describe('FilterBar: branch identities in a filtered multi-root log', () => {
  const local = 'refs/heads/feature/x';
  const tag = 'refs/tags/feature/x';
  const remote = 'refs/remotes/origin/feature/x';
  const shadow = 'refs/heads/origin/feature/x';
  const scope = { roots: ['/other'], users: ['Test'], text: '[b]' };
  const open = (branches: string[] = [], roots = scope.roots) => {
    const refs = ['/repo', '/other'].flatMap((root, i) => [
      { root, name: 'feature/x', fullName: local, type: 'local' as const, hash: hash(i * 4), favorite: true },
      { root, name: 'feature/x', fullName: tag, type: 'tag' as const, hash: hash(i * 4 + 1) },
      {
        root,
        name: 'origin/feature/x',
        fullName: remote,
        remote: 'origin',
        type: 'remote' as const,
        hash: hash(i * 4 + 2),
        favorite: i === 1,
      },
      {
        root,
        name: 'origin/feature/x',
        fullName: shadow,
        type: 'local' as const,
        hash: hash(i * 4 + 3),
        favorite: i === 0,
      },
    ]);
    const s = create({
      refs,
      multi: true,
      filters: filters({ ...scope, roots, branches }),
      repos: ['/repo', '/other'].map((root, i) => ({ ...init().repos[0], root, name: i ? 'beta' : 'alpha' })),
    });
    renderBar(s);
    return s;
  };
  const menu = () => fireEvent.click(screen.getByRole('button', { name: /^Branch/ }));
  const choose = (name: string | RegExp) => fireEvent.click(screen.getByRole('menuitem', { name }));
  const clear = () => fireEvent.click(screen.getByRole('button', { name: 'Clear Branch filter' }));
  it('keeps the namespaces visible when local and remote refs share a short label', () => {
    open([remote, shadow]);
    const trigger = chip(`Branch: ${remote}, ${shadow}`);
    expect(trigger.getAttribute('title')).toBe(`Branch: ${remote}, ${shadow}`);
    expect(callsOf('setFilters')).toHaveLength(0);
  });

  const custom = () => {
    menu();
    choose('Select…');
    return within(screen.getByRole('listbox', { name: 'Filter by Branch' }));
  };

  it.each([
    ['Local', 'feature/x', local],
    ['Local', 'origin/feature/x', shadow],
    ['origin', 'origin/feature/x', remote],
    ['Tags', 'feature/x', tag],
  ])('keeps the exact %s identity of %s and all unrelated predicates', async (group, name, full) => {
    const s = open();
    menu();
    choose(group);
    await act(async () => {
      choose(name);
    });
    expect(callsOf('setFilters')).toHaveLength(1);
    expect(applied()).toEqual(filters({ ...scope, branches: [full] }));
    expect(s.persisted('recent:branch', [])).toEqual([[full]]);
  });

  it('filters only favorites of the selected roots, without duplicate refs', async () => {
    const s = open();
    menu();
    await act(async () => {
      choose(/^Favorites/);
    });
    expect(applied()).toEqual(filters({ ...scope, branches: [local, remote] }));
    expect(s.persisted('recent:branch', [])).toEqual([[local, remote]]);
  });

  it('does not extend a clone-specific star to its non-favorite namesake', async () => {
    open([], []);
    menu();
    await act(async () => {
      choose(/^Favorites in all matching repositories/);
    });
    expect(applied()).toEqual(filters({ ...scope, roots: [], branches: [local] }));
  });

  it('keeps old Recent labels readable but never replays an ambiguous short name', async () => {
    const s = open();
    s.persist('recent:branch', [['feature/x'], ['origin/feature/x']]);
    menu();
    for (const name of ['feature/x', 'origin/feature/x']) {
      expect(screen.getByRole('menuitem', { name }).getAttribute('aria-disabled')).toBe('true');
      choose(name);
    }
    expect(callsOf('setFilters')).toHaveLength(0);
  });

  it('upgrades a unique legacy Recent value to a full ref when reused', async () => {
    const s = create();
    renderBar(s);
    s.persist('recent:branch', [['main']]);
    menu();
    await act(async () => {
      choose('main');
    });
    expect(applied().branches).toEqual(['refs/heads/main']);
    expect(s.persisted('recent:branch', [])[0]).toEqual(['refs/heads/main']);
  });

  it('preselects a unique old short value once without rewriting the filter until OK', () => {
    const s = create({ filters: filters({ branches: ['main', 'refs/heads/main'] }) });
    renderBar(s);
    const list = custom();
    expect(list.getByRole('option', { name: /^main.*local/ }).getAttribute('aria-selected')).toBe('true');
    expect(s.filters.branches).toEqual(['main', 'refs/heads/main']);
    fireEvent.click(chip('OK'));
    expect(applied().branches).toEqual(['refs/heads/main']);
    expect(s.persisted('recent:branch', [])).toEqual([['refs/heads/main']]);
  });

  it('keeps a preselected HEAD visible and removable when it is not in the ref list', () => {
    open(['HEAD', local]);
    const list = custom();
    const head = list.getByRole('option', { name: 'HEAD' });
    expect(head.getAttribute('aria-selected')).toBe('true');
    fireEvent.click(head);
    fireEvent.click(chip('OK'));
    expect(applied()).toEqual(filters({ ...scope, branches: [local] }));
  });

  it('blocks ambiguous or missing saved values until explicitly cleared, and Cancel does not migrate them', () => {
    const saved = ['feature/x', 'gone', 'refs/heads/deleted', remote];
    const s = open(saved, []);
    const list = custom();
    expect(list.getByRole('option', { name: /^feature\/x.*local/ }).getAttribute('aria-selected')).toBe('false');
    expect(list.getByRole('option', { name: /^feature\/x.*tag/ }).getAttribute('aria-selected')).toBe('false');
    expect(list.getByRole('option', { name: /^origin\/feature\/x.*remote/ }).getAttribute('aria-selected')).toBe(
      'true',
    );
    expect(screen.getByRole('alert').textContent).toContain('feature/x, gone, refs/heads/deleted');
    fireEvent.click(list.getByRole('option', { name: /^feature\/x.*local/ }));
    expect(chip('OK').hasAttribute('disabled')).toBe(true);
    fireEvent.keyDown(document.querySelector('.filter-popup-search')!, { key: 'Enter' });
    fireEvent.click(chip('Cancel'));
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(s.filters.branches).toEqual(saved);
    expect(s.persisted('recent:branch', [])).toEqual([]);

    const reopened = custom();
    fireEvent.click(within(screen.getByRole('alert')).getByRole('button', { name: 'Clear' }));
    expect(screen.queryByRole('alert')).toBeNull();
    fireEvent.click(reopened.getByRole('option', { name: /^feature\/x.*tag/ }));
    fireEvent.click(chip('OK'));
    expect(applied()).toEqual(filters({ ...scope, roots: [], branches: [remote, tag] }));
    expect(s.persisted('recent:branch', [])).toEqual([[remote, tag]]);
  });

  it('keeps checkbox edits pending, removes just one candidate, and cancels without saving', () => {
    const s = open([local, remote]);
    const picker = custom();
    const selected = picker.getByRole('option', { name: /^feature\/x.*local/ });
    const sibling = picker.getByRole('option', { name: /^origin\/feature\/x.*remote/ });
    const other = picker.getByRole('option', { name: /^feature\/x.*tag/ });
    fireEvent.click(selected);
    fireEvent.click(other);
    expect(selected.getAttribute('aria-selected')).toBe('false');
    expect(sibling.getAttribute('aria-selected')).toBe('true');
    expect(other.getAttribute('aria-selected')).toBe('true');
    const input = document.querySelector('.filter-popup-search')!;
    fireEvent.input(input, { target: { value: 'feature' } });
    expect(fireEvent.keyDown(input, { key: 'Enter', isComposing: true })).toBe(true);
    expect(fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 })).toBe(true);
    fireEvent.click(chip('Cancel'));
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(s.filters).toEqual(filters({ ...scope, branches: [local, remote] }));
    expect(s.persisted('recent:branch', [])).toEqual([]);
    expect(screen.getByRole('button', { name: /^Branch:/ }).getAttribute('title')).toBe(
      `Branch: ${[local, remote].join(', ')}`,
    );
  });

  it('clears only the branch chip and restores the exact multi-selection from Recent', async () => {
    const s = open();
    const picker = custom();
    fireEvent.click(picker.getByRole('option', { name: /^feature\/x.*local/ }));
    fireEvent.click(picker.getByRole('option', { name: /^feature\/x.*tag/ }));
    await act(async () => {
      fireEvent.keyDown(document.querySelector('.filter-popup-search')!, { key: 'Enter' });
    });
    expect(applied()).toEqual(filters({ ...scope, branches: [local, tag] }));
    await act(async () => {
      clear();
    });
    expect(applied()).toEqual(filters(scope));
    expect(s.persisted('recent:branch', [])).toEqual([[local, tag]]);
    menu();
    await act(async () => {
      choose([local, tag].join(', '));
    });
    expect(callsOf('setFilters')).toHaveLength(3);
    expect(applied()).toEqual(filters({ ...scope, branches: [local, tag] }));
    expect(s.persisted('recent:branch', [])).toEqual([[local, tag]]);
  });
});

describe('FilterBar: user chip', () => {
  it('lists the authors of the log and applies the picked user', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('User'));
    });
    await waitFor(() => expect(screen.getByRole('menuitem', { name: /John Roe/ })).toBeTruthy());
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /John Roe/ }));
    });
    await waitFor(() => expect(applied().users).toEqual(['<john@example.com>']));
  });

  it('C02.14 selects the displayed email when two authors have the same name', async () => {
    const older = filters({ ...filtered, text: 'audit', since: 1_700_000_000, roots: ['/repo'] });
    const s = create({ filters: older });
    reply('authors', ['Jane Doe <jane+dev@example.invalid>', 'Jane Doe <jane+dev@exampleXinvalid>']);
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: /^User:/ }));
    const chosen = await screen.findByRole('menuitem', { name: /Jane Doe.*jane\+dev@example\.invalid/ });
    await act(async () => {
      fireEvent.click(chosen);
    });
    expect(applied()).toEqual({ ...older, users: ['<jane+dev@example.invalid>'] });
    expect(s.persisted('recent:user', [])).toEqual([['<jane+dev@example.invalid>']]);
  });

  it('C02.17 applies explicit author identities only on OK and keeps every other predicate', async () => {
    const before = filters({
      ...filtered,
      since: 1_690_000_000,
      until: 1_700_000_011,
      roots: ['/repo'],
      text: 'audit',
    });
    const s = create({ filters: before });
    renderBar(s);
    const open = async () => {
      fireEvent.click(screen.getByRole('button', { name: /^User:/ }));
      fireEvent.click(await screen.findByRole('menuitem', { name: 'Select…' }));
      return screen.getByPlaceholderText('me, Jane Doe');
    };
    const expected = ['<jane+dev@example.invalid>', '<john@example.invalid>'];
    fireEvent.input(await open(), { target: { value: '<other@example.invalid>' } });
    // C02.16: the actual custom selector is a draft text field, not a checkbox checklist.
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect((screen.getByPlaceholderText('me, Jane Doe') as HTMLInputElement).value).toBe('<other@example.invalid>');
    expect(s.filters).toEqual(before);
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(screen.getByRole('button', { name: /^User:/ }).textContent).not.toContain('other@example.invalid');
    fireEvent.click(chip('Cancel'));
    expect(s.filters).toEqual(before);
    expect(callsOf('setFilters')).toHaveLength(0);
    fireEvent.input(await open(), { target: { value: `  ${expected.join(',  ')}, ` } });
    await act(async () => {
      fireEvent.click(chip('OK'));
    });
    expect(applied()).toEqual({ ...before, users: expected });
    expect(s.persisted('recent:user', [])).toEqual([expected]);
  });

  it('accepts a comma separated list in the popover', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('User'));
    });
    await waitFor(() => expect(screen.getByRole('menuitem', { name: 'Select…' })).toBeTruthy());
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    });

    const input = screen.getByPlaceholderText('me, Jane Doe');
    fireEvent.input(input, { target: { value: ' Jane , John,  ' } });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'OK' }));
    });
    await waitFor(() => expect(applied().users).toEqual(['Jane', 'John']));
  });
});

describe('FilterBar: date chip', () => {
  it.each([
    ['Last 24 hours', 1_704_585_600],
    ['Last 7 days', 1_704_067_200],
  ] as const)('applies the exact %s boundary and drops an old end date', async (label, since) => {
    const clock = vi.spyOn(Date, 'now').mockReturnValue(1_704_672_000_999);
    try {
      renderBar(create({ filters: filters({ ...filtered, until: 1_700_000_000 }) }));
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: /^Date:/ }));
      });
      await act(async () => {
        fireEvent.click(screen.getByRole('menuitem', { name: label }));
      });
      expect(callsOf('setFilters')).toHaveLength(1);
      expect(applied()).toEqual(filters({ ...filtered, since }));
      expect(screen.getByText(label)).toBeTruthy();
    } finally {
      clock.mockRestore();
    }
  });

  it('applies a since / until range and rejects an inverted one', async () => {
    const s = create({ filters: filters(filtered) });
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('Date'));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    });

    const [since, until] = screen.getAllByDisplayValue('') as HTMLInputElement[];
    fireEvent.input(since, { target: { value: '2024-01-01' } });
    fireEvent.input(until, { target: { value: '2023-12-31' } });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'OK' }));
    });
    expect(screen.getByText('The start date is after the end date')).toBeTruthy();
    expect(callsOf('setFilters')).toHaveLength(0);

    fireEvent.input(until, { target: { value: '2024-01-06' } });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'OK' }));
    });
    await waitFor(() => expect(callsOf('setFilters')).toHaveLength(1));
    const expectedSince = Math.floor(new Date(2024, 0, 1).getTime() / 1000);
    const expectedUntil = Math.floor(new Date(2024, 0, 6, 23, 59, 59).getTime() / 1000);
    expect(applied()).toEqual(filters({ ...filtered, since: expectedSince, until: expectedUntil }));
  });

  it('discards both custom date edits on Cancel without reloading or changing the chip', async () => {
    const before = filters({
      ...filtered,
      since: new Date(2024, 0, 1).getTime() / 1000,
      until: new Date(2024, 0, 6, 23, 59, 59).getTime() / 1000,
    });
    const s = create({ filters: before });
    renderBar(s);
    const dateChip = () => screen.getByRole('button', { name: /^Date:/ });
    const label = dateChip().textContent;
    fireEvent.click(dateChip());
    fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    fireEvent.input(screen.getByDisplayValue('2024-01-01'), { target: { value: '2024-05-02' } });
    fireEvent.input(screen.getByDisplayValue('2024-01-06'), { target: { value: '2024-05-03' } });
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByDisplayValue('2024-05-02')).toBeNull();
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(callsOf('rows')).toHaveLength(0);
    expect(s.filters).toEqual(before);
    expect(dateChip().textContent).toBe(label);
  });

  it('clears only the date range, leaving all other active chips in place', async () => {
    const s = create({ filters: filters({ ...filtered, since: 1_704_067_200, until: 1_704_585_599 }) });
    renderBar(s);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Clear Date filter' }));
    });
    expect(applied()).toEqual(filters(filtered));
    expect(activeChip(chip('Date'))).toBe(false);
    for (const value of ['main', 'Test', 'a.txt']) expect(activeChip(screen.getByText(value))).toBe(true);
  });
});

describe('FilterBar: paths chip', () => {
  it('applies the paths picked on the host and shows them on the chip', async () => {
    const s = create();
    renderBar(s);
    await act(async () => {
      fireEvent.click(chip('Paths'));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    });
    await waitFor(() => expect(applied().paths).toEqual(['src/log']));
    await waitFor(() => expect(document.querySelector('.filter-chip.active')?.textContent).toContain('src/log'));
  });

  it('shows a path as its short name and the roots of a multi-root log by repository name', () => {
    const s = create({
      multi: true,
      repos: [
        { root: '/repo', name: 'rebased', head: { branch: 'main', detached: false, operation: 'none' }, color: 1 },
        { root: '/other', name: 'other', head: { branch: 'main', detached: false, operation: 'none' }, color: 2 },
      ],
      filters: filters({ paths: ['/repo/src/log/filterBar.tsx'], roots: ['/other'] }),
    });
    renderBar(s);
    const active = document.querySelector('.filter-chip.active');
    expect(active?.textContent).toContain('other');
    expect(active?.textContent).toContain('filterBar.tsx');
  });
});

describe('FilterBar: User and Paths history in a multi-root log', () => {
  const base = { branches: ['refs/heads/main'], since: 1_690_000_000, text: 'audit' };
  const paths = ['/other/shared.txt'];
  const users = ['Jane Doe', 'John Roe'];
  const roots = ['/other'];
  const setup = (patch: Partial<LogFilters>) => {
    const s = create({
      multi: true,
      filters: filters({ ...base, ...patch }),
      repos: ['/repo', '/other'].map((root, i) => ({ ...init().repos[0], root, name: i ? 'beta' : 'alpha' })),
    });
    renderBar(s);
    return s;
  };
  const select = async (chipName: RegExp, item: string) => {
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: chipName }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: item }));
    });
  };
  const clear = async (name: string) => {
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: `Clear ${name} filter` }));
    });
  };

  it('restores only Recent users after clearing, with no IME or canceled changes to the query or history', async () => {
    const s = setup({ roots, paths });
    s.persist('recent:branch', [['refs/heads/different']]);
    await select(/^User/, 'Select…');
    fireEvent.input(screen.getByPlaceholderText('me, Jane Doe'), { target: { value: users.join(', ') } });
    await act(async () => {
      fireEvent.click(chip('OK'));
    });
    const original = filters({ ...base, users, roots, paths });
    expect(applied()).toEqual(original);
    await select(/^User:/, 'Select…');
    const input = screen.getByPlaceholderText('me, Jane Doe');
    fireEvent.input(input, { target: { value: 'Alice' } });
    expect(fireEvent.keyDown(input, { key: 'Enter', isComposing: true })).toBe(true);
    expect(fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 })).toBe(true);
    fireEvent.click(chip('Cancel'));
    expect(callsOf('setFilters')).toHaveLength(1);
    expect(s.filters).toEqual(original);
    expect(s.persisted('recent:user', [])).toEqual([users]);
    await clear('User');
    expect(applied()).toEqual(filters({ ...base, roots, paths }));
    await select(/^User/, users.join(', '));
    expect(applied()).toEqual(original);
    expect(callsOf('setFilters')).toHaveLength(3);
    expect(s.persisted('recent:branch', [])).toEqual([['refs/heads/different']]);
    expect(s.persisted('recent:user', [])).toEqual([users]);
  });

  it('does not persist invalid or late file picks, or partially apply a stale recent group', async () => {
    const s = setup({ users });
    s.cb.onError = vi.fn();
    const outside = ['/other/shared.txt', '/other-old/shared.txt'];
    s.persist('recent:paths', [outside]);
    await select(/^Paths/, outside.join(', '));
    reply('pickPaths', ['../other/shared.txt']);
    await select(/^Paths/, 'Select…');
    expect(s.cb.onError).toHaveBeenCalledTimes(2);

    const pending = deferred<string[]>();
    reply('pickPaths', () => pending.promise);
    await select(/^Paths/, 'Select…');
    s.setActive(false);
    s.setActive(true);
    await act(async () => {
      pending.resolve(paths);
    });
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(s.persisted('recent:paths', [])).toEqual([outside]);
    expect(s.filters).toEqual(filters({ ...base, users }));
  });

  it('C02.26/.28 selects the literal B path, toggles exact roots, and ignores chooser Cancel', async () => {
    const s = setup({ users });
    const literal = '/other/dir/[x].txt';
    reply('pickPaths', [literal]);
    await select(/^Paths/, 'Select…');
    expect(last('pickPaths')?.args).toEqual(['t1', { root: '/repo' }]);
    expect(applied()).toEqual(filters({ ...base, users, paths: [literal] }));

    // The menu uses hints with full roots; label spelling alone does not scope a repository.
    const openRoots = () => fireEvent.click(screen.getByRole('button', { name: /^Paths:/ }));
    openRoots();
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: /alpha\/repo/ }));
    });
    expect(applied()).toEqual(filters({ ...base, users, paths: [literal], roots: ['/other'] }));

    reply('pickPaths', null);
    await select(/^Paths:/, 'Select…');
    expect(callsOf('setFilters')).toHaveLength(2);
    expect(s.filters).toEqual(filters({ ...base, users, paths: [literal], roots: ['/other'] }));
    expect(s.persisted('recent:paths', [])).toEqual([[literal]]);
  });

  it('applies and clears Paths on only the active comparison store', async () => {
    const first = create({ mode: 'compare', compare: { ref: 'main', with: 'origin/main' } });
    const second = createLogStore(
      't2',
      init({
        tabId: 't2',
        mode: 'compare',
        compare: { ref: 'origin/main', with: 'main' },
        filters: filters({ paths: ['docs'], text: 'remote' }),
      }),
      {},
    );
    try {
      const view = renderBar(first);
      expect(screen.queryByRole('button', { name: /^Branch/ })).toBeNull();
      reply('pickPaths', ['src']);
      await select(/^Paths/, 'Select Folders…');
      expect(last('pickPaths')?.args).toEqual(['t1', { root: '/repo', directories: true }]);
      expect(last('setFilters')?.args?.[0]).toBe('t1');
      expect(applied()).toEqual(filters({ paths: ['src'] }));
      await clear('Paths');
      expect(last('setFilters')?.args?.[0]).toBe('t1');
      expect(applied()).toEqual(filters({ roots: [] }));
      expect(first.init.compare).toEqual({ ref: 'main', with: 'origin/main' });

      view.unmount();
      renderBar(second);
      expect(screen.getByRole('button', { name: /^Paths:.*docs/ })).toBeTruthy();
      expect(second.filters).toEqual(filters({ paths: ['docs'], text: 'remote' }));
      expect(second.init.compare).toEqual({ ref: 'origin/main', with: 'main' });
      expect(callsOf('setFilters')).toHaveLength(2);
    } finally {
      second.stop();
    }
  });

  it('uses the folder picker and keeps a sibling directory scoped to its own root', async () => {
    const s = setup({ users });
    s.cb.onError = vi.fn();
    const directory = '/other/src/shared';
    reply('pickPaths', [directory]);
    await select(/^Paths/, 'Select Folders…');
    expect(last('pickPaths')?.args).toEqual(['t1', { root: '/repo', directories: true }]);
    expect(applied()).toEqual(filters({ ...base, users, paths: [directory] }));

    reply('pickPaths', null);
    await select(/^Paths:/, 'Select Folders…');
    expect(s.cb.onError).not.toHaveBeenCalled();

    // Picking the repository root itself must not silently clear the filter.
    reply('pickPaths', ['']);
    await select(/^Paths:/, 'Select Folders…');
    expect(s.cb.onError).toHaveBeenCalledTimes(1);
    expect(callsOf('setFilters')).toHaveLength(1);
    expect(s.filters).toEqual(filters({ ...base, users, paths: [directory] }));
    expect(s.persisted('recent:paths', [])).toEqual([[directory]]);
  });

  it('uses tab primary to normalize paths, replays the first same-named file and clears both path predicates', async () => {
    const s = setup({ users });
    // The application is active in B. The host relativizes against params.root
    // (or that active repo), while the log interprets relative paths against A.
    const selected = ['/other/shared.txt', '/repo/shared.txt', null];
    reply('pickPaths', (params: { root?: string }) => {
      const name = selected.shift();
      const root = params.root ?? '/other';
      return name && [name.startsWith(root + '/') ? name.slice(root.length + 1) : name];
    });
    await select(/^Paths/, 'Select…');
    expect(applied()).toEqual(filters({ ...base, users, paths }));
    expect(last('pickPaths')?.args).toEqual(['t1', { root: '/repo' }]);
    await select(/^Paths:/, 'Select…');
    expect(applied()).toEqual(filters({ ...base, users, paths: ['shared.txt'] }));
    await select(/^Paths:/, 'Select…'); // native cancel
    expect(callsOf('setFilters')).toHaveLength(2);
    expect(s.persisted('recent:paths', [])).toEqual([['shared.txt'], paths]);
    await select(/^Paths:/, paths[0]);
    expect(applied()).toEqual(filters({ ...base, users, paths }));
    await select(/^Paths:/, 'alpha/repo');
    expect(applied()).toEqual(filters({ ...base, users, paths, roots }));
    await clear('Paths');
    expect(applied()).toEqual(filters({ ...base, users, paths: [], roots: [] }));
    expect(callsOf('pickPaths')).toHaveLength(3);
    expect(callsOf('setFilters')).toHaveLength(5);
  });

  it('shows color swatches on Roots entries matching the log root palette', async () => {
    const s = create({
      multi: true,
      filters: filters({ ...base }),
      repos: ['/repo', '/other'].map((root, i) => ({ ...init().repos[0], root, name: i ? 'beta' : 'alpha', color: i })),
    });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: /^Paths/ }));
    const alpha = screen.getByRole('menuitem', { name: /alpha\/repo/ });
    const other = screen.getByRole('menuitem', { name: /beta\/other/ });
    const alphaDot = alpha.querySelector<HTMLElement>('.menu-color-dot')!;
    const otherDot = other.querySelector<HTMLElement>('.menu-color-dot')!;
    expect(alphaDot).toBeTruthy();
    expect(otherDot).toBeTruthy();
    expect(alphaDot.style.background).not.toBe('');
    expect(otherDot.style.background).not.toBe('');
    expect(alphaDot.style.background).not.toBe(otherDot.style.background);
    // Match the light theme colors used by table.tsx for color indices 0 and 1.
    const probe = document.createElement('span');
    probe.style.background = rootColor(0, false);
    expect(alphaDot.style.background).toBe(probe.style.background);
    probe.style.background = rootColor(1, false);
    expect(otherDot.style.background).toBe(probe.style.background);
  });

  it('scopes identical relative paths per root in Select in Tree… and respects active roots filter', async () => {
    const s = setup({ users: ['alice'], roots: [] });
    rpcTransport.reply('repoListFiles', (params: { root: string }) => ({
      root: params.root,
      files: ['src/app.ts', 'docs/readme.md', '.GIT/config'],
    }));
    await select(/^Paths/, 'Select in Tree…');
    const tree = await screen.findByRole('tree', { name: 'Filter by Paths' });
    await within(tree).findAllByText('src');
    // `.GIT` segments must never appear in the selector.
    expect(within(tree).queryByText('.GIT')).toBeNull();
    expect(document.querySelectorAll('.path-tree-color-dot')).toHaveLength(2);

    // Expand `src` under both repositories and pick both identical relative paths independently.
    const srcExpanders = within(tree).getAllByRole('button', { name: 'Expand src' });
    expect(srcExpanders).toHaveLength(2);
    for (const btn of srcExpanders) fireEvent.click(btn);
    fireEvent.click(within(tree).getByRole('checkbox', { name: '/repo: src/app.ts' }));
    fireEvent.click(within(tree).getByRole('checkbox', { name: '/other: src/app.ts' }));
    fireEvent.click(screen.getByRole('button', { name: 'OK' }));

    await waitFor(() =>
      expect(applied()).toEqual(
        filters({
          ...base,
          users: ['alice'],
          roots: [],
          paths: ['/repo/src/app.ts', '/other/src/app.ts'],
        }),
      ),
    );
    expect(s.filters.paths).toEqual(['/repo/src/app.ts', '/other/src/app.ts']);

    // Narrowing to one root scopes Select in Tree… to that root only.
    act(() => {
      s.filters = filters({ roots: ['/other'] });
      s.emit(['filters']);
    });
    const beforeNarrow = rpcTransport.callsOf('repoListFiles').length;
    await select(/^Paths/, 'Select in Tree…');
    await waitFor(() => expect(rpcTransport.callsOf('repoListFiles')).toHaveLength(beforeNarrow + 1));
    expect(rpcTransport.callsOf('repoListFiles')[beforeNarrow]?.params).toEqual({ root: '/other' });
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  });
});

describe('FilterBar: Select in Tree… states and comparison parity', () => {
  beforeEach(() => {
    installTabCall();
    reply('setFilters', () => ({ total: 0, done: true, title: 'Log', gen: 2 }));
  });

  const makeStore = (overrides: Partial<LogInit> = {}) =>
    createLogStore(
      't1',
      init({
        tabId: 't1',
        mode: 'log',
        root: '/repo',
        multi: false,
        title: 'Log',
        head: { detached: false, branch: 'main', hash: hash(1), operation: 'none' },
        repos: [
          {
            root: '/repo',
            name: 'repo',
            color: 0,
            head: { detached: false, branch: 'main', hash: hash(1), operation: 'none' },
          },
        ],
        refs: [],
        filters: { branches: [], users: [], paths: [], text: '', regex: false, matchCase: false },
        options: { sort: 'date', firstParent: false },
        settings,
        ...overrides,
      }),
      {},
    );

  const renderFor = (s: LogStore) =>
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={() => {}} />
      </LogStoreContext.Provider>,
    );

  const openTree = async (chipPattern = /^Paths/) => {
    fireEvent.click(screen.getByRole('button', { name: chipPattern }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Select in Tree…' }));
  };

  it('supports search, folder/file multi-select, pre-selection, Clear+Cancel, and Clear+OK in a compare tab', async () => {
    const compareStore = makeStore({
      mode: 'compare',
      compare: { ref: 'main', with: 'origin/main' },
      filters: { branches: [], users: [], paths: ['src/keep.ts'], text: 'feat', regex: false, matchCase: false },
    });
    const otherStore = makeStore({
      tabId: 't2',
      mode: 'compare',
      compare: { ref: 'origin/main', with: 'main' },
      filters: { branches: [], users: [], paths: ['docs'], text: 'other', regex: false, matchCase: false },
    });
    rpcTransport.reply('repoListFiles', { root: '/repo', files: ['src/keep.ts', 'src/new.ts', 'README.md'] });
    renderFor(compareStore);
    try {
      await openTree(/^Paths:/);
      const tree = await screen.findByRole('tree', { name: 'Filter by Paths' });
      const keep = (await within(tree).findByRole('checkbox', { name: 'src/keep.ts' })) as HTMLInputElement;
      expect(keep.checked).toBe(true);

      const popup = () => within(document.querySelector<HTMLElement>('.path-tree-popup')!);

      // Clear + Cancel leaves the existing filter untouched.
      fireEvent.click(popup().getByRole('button', { name: 'Clear' }));
      expect(keep.checked).toBe(false);
      fireEvent.click(popup().getByRole('button', { name: 'Cancel' }));
      expect(callsOf('setFilters')).toHaveLength(0);
      expect(compareStore.filters.paths).toEqual(['src/keep.ts']);

      // Search + select directory & file + OK narrows the comparison tab while preserving compare range and other tabs.
      await openTree(/^Paths:/);
      await screen.findByRole('checkbox', { name: 'src/keep.ts' });
      fireEvent.click(popup().getByRole('checkbox', { name: 'src' }));
      fireEvent.input(popup().getByPlaceholderText('Filter paths'), { target: { value: 'readme' } });
      expect(popup().queryByRole('checkbox', { name: 'src/new.ts' })).toBeNull();
      fireEvent.click(popup().getByRole('checkbox', { name: 'README.md' }));
      fireEvent.click(popup().getByRole('button', { name: 'OK' }));
      await waitFor(() => expect(compareStore.filters.paths).toEqual(['src/keep.ts', 'src', 'README.md']));
      expect(compareStore.init.compare).toEqual({ ref: 'main', with: 'origin/main' });
      expect(compareStore.filters.text).toBe('feat');
      expect(otherStore.filters.paths).toEqual(['docs']);

      // Clear + OK clears paths cleanly while keeping comparison metadata.
      await openTree(/^Paths:/);
      await screen.findByRole('checkbox', { name: 'README.md' });
      fireEvent.click(popup().getByRole('button', { name: 'Clear' }));
      fireEvent.click(popup().getByRole('button', { name: 'OK' }));
      await waitFor(() => expect(compareStore.filters.paths).toEqual([]));
      expect(compareStore.init.compare).toEqual({ ref: 'main', with: 'origin/main' });
    } finally {
      compareStore.stop();
      otherStore.stop();
    }
  });

  it('distinguishes loading, error, and empty states and ignores stale loads after close', async () => {
    const s = makeStore();
    const pending = deferred<{ root: string; files: string[] }>();
    rpcTransport.reply('repoListFiles', () => pending.promise);
    renderFor(s);
    try {
      await openTree();
      expect(screen.getByText('Loading files…')).toBeTruthy();
      expect((screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement).disabled).toBe(true);

      // Closing while pending drops the late resolution.
      fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
      await act(async () => {
        pending.resolve({ root: '/repo', files: ['late.ts'] });
        await pending.promise;
      });
      expect(screen.queryByRole('tree')).toBeNull();
      expect(callsOf('setFilters')).toHaveLength(0);

      // Error state disables OK and renders alert text.
      rpcTransport.reply('repoListFiles', () => Promise.reject(new Error('git ls-files failed')));
      await openTree();
      expect((await screen.findByRole('alert')).textContent).toContain('git ls-files failed');
      expect((screen.getByRole('button', { name: 'OK' }) as HTMLButtonElement).disabled).toBe(true);
      fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

      // Empty repository renders empty state distinct from errors.
      rpcTransport.reply('repoListFiles', { root: '/repo', files: [] });
      await openTree();
      expect(await screen.findByText('No files found')).toBeTruthy();
      expect(screen.queryByRole('alert')).toBeNull();
      fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    } finally {
      s.stop();
    }
  });
});

describe('empty log: Reset filters', () => {
  it.each<[string, Partial<LogFilters>]>([
    ['roots only', {}],
    [
      'roots and other predicates',
      { branches: ['main'], users: ['John'], paths: ['a.txt'], text: 'missing', since: 1, until: 2 },
    ],
  ])('restores commits outside the selected roots (%s)', async (_, patch) => {
    const s = create({
      multi: true,
      repos: [
        ...init().repos,
        { root: '/other', name: 'other', head: { branch: 'main', detached: false, operation: 'none' }, color: 2 },
      ],
      filters: filters({ ...patch, roots: ['/other'], regex: true, matchCase: true }),
    });
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    expect(activeChip(screen.getByText(/other/))).toBe(true);
    expect(screen.queryByRole('button', { name: 'Commit local changes' })).toBeNull();
    // Only the previously hidden repository has a commit.
    reply('setFilters', { total: 1, done: true, title: 'Log', gen: 2 });
    reply('rows', {
      start: 0,
      total: 1,
      done: true,
      gen: 2,
      rows: [
        {
          h: hash(0),
          p: [],
          s: 'Previously hidden commit',
          r: 0,
          b: true,
          refs: [],
          an: 'Jane',
          ae: 'jane@example.com',
          cn: 'Jane',
          at: 1700000000,
          ct: 1700000000,
          g: { lane: 0, color: 0, edges: [], width: 1 },
        },
      ],
    } satisfies RowsResult);

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Reset filters' }));
    });
    expect(applied()).toEqual(filters({ roots: [], regex: true, matchCase: true }));
    expect(document.querySelector('.filter-chip.active')).toBeNull();
    expect(searchInput().value).toBe('');
    expect(await within(screen.getByRole('grid')).findByText('Previously hidden commit')).toBeTruthy();
    expect(within(screen.getByRole('grid')).getByText(hash(0).slice(0, 8))).toBeTruthy();
    expect(s.repos.map((r) => r.root)).toEqual(['/repo', '/other']);
  });
});

describe('FilterBar: history mode', () => {
  it.each(['toolbar', 'context menu'])('opens all affected files for the captured revision via %s', async (entry) => {
    const onOpenDiff = vi.fn();
    const s = create(
      {
        mode: 'history',
        filters: filters({ paths: ['a.txt'] }),
        settings: { ...settings, showOnlyAffectedChanges: true },
      },
      { onOpenDiff },
    );
    const files = [
      { root: '/repo', path: '0-sibling.txt', status: 'A' },
      { root: '/repo', path: 'a.txt', status: 'M' },
    ];
    reply('rows', {
      start: 0,
      total: 2,
      done: true,
      gen: 1,
      rows: ['later', 'two paths'].map((subject, i) => ({
        h: hash(i),
        p: [hash(i + 1)],
        s: subject,
        b: true,
        refs: [],
        an: 'Jane',
        ae: 'jane@example.com',
        cn: 'Jane',
        at: 1700000000,
        ct: 1700000000,
        g: { lane: 0, color: 0, edges: [], width: 1 },
      })),
    } satisfies RowsResult);
    reply('context', { refs: [], inHead: true, pushed: false, hasMerges: false, isHead: false, operation: 'none' });
    reply('details', ({ hashes }: { hashes: string[] }) => ({
      details: [{ hash: hashes[0], parents: [hash(2)], root: '/repo' }],
      changes: files,
      left: hash(2),
      right: hashes[0],
    }));
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    const button = screen.getByRole('button', { name: 'Show All Affected Files' }) as HTMLButtonElement;
    const selected = screen.getByText('two paths');
    fireEvent.mouseDown(screen.getByText('later'), { ctrlKey: true });
    expect(button.disabled).toBe(true); // Empty.
    fireEvent.mouseDown(screen.getByText('later'));
    fireEvent.mouseDown(selected, { ctrlKey: true });
    expect(button.disabled).toBe(true); // Multiple.
    if (entry === 'context menu') {
      fireEvent.contextMenu(selected);
      const disabled = await screen.findByRole('menuitem', { name: 'Show All Affected Files' });
      expect(disabled.getAttribute('aria-disabled')).toBe('true');
      closePopup();
    }
    fireEvent.mouseDown(selected);
    expect(button.disabled).toBe(false);
    if (entry === 'toolbar') {
      fireEvent.click(button);
    } else {
      fireEvent.contextMenu(selected);
      const item = await screen.findByRole('menuitem', { name: 'Show All Affected Files' });
      await act(async () => {
        await s.selectIndex(0);
      }); // Selection changed while the menu was open.
      fireEvent.click(item);
    }
    await waitFor(() => expect(onOpenDiff).toHaveBeenCalledExactlyOnceWith(files[1], hash(2), hash(1), files));
    expect(
      callsOf('details').some(
        (c) => c.scope === 't1' && (c.params.params as { hashes: string[] }).hashes[0] === hash(1),
      ),
    ).toBe(true);
    expect(callsOf('action')).toHaveLength(0);
    expect(s.settings.showOnlyAffectedChanges).toBe(true);
  });

  it.each(['closed', 'refreshed', 'reselected', 'hidden and reactivated'])(
    'ignores a late affected files result after the tab is %s',
    async (reason) => {
      const onOpenDiff = vi.fn();
      const onError = vi.fn();
      const s = create({ mode: 'history', filters: filters({ paths: ['a.txt'] }) }, { onOpenDiff, onError });
      const request = deferred<unknown>();
      reply('details', () => request.promise);
      s.selection = new Set([hash(1)]);
      const opening = s.showAllAffectedFiles(hash(1));
      expect(paramsOf('details')).toEqual({ hashes: [hash(1)], toParents: false });
      if (reason === 'closed') s.stop();
      if (reason === 'hidden and reactivated') {
        s.setActive(false);
        s.setActive(true);
      }
      if (reason === 'refreshed') s.resetRows(0, false);
      if (reason === 'reselected') s.selection = new Set([hash(0)]);
      request.resolve({
        details: [{ hash: hash(1), parents: [hash(2)], root: '/repo' }],
        changes: [{ root: '/repo', path: 'a.txt', status: 'M' }],
        left: hash(2),
        right: hash(1),
      });
      await opening;
      expect(onOpenDiff).not.toHaveBeenCalled();
      expect(onError).not.toHaveBeenCalled();
    },
  );

  it('does not mix affected files from another repository into the history tab', async () => {
    const onOpenDiff = vi.fn();
    const s = create({ mode: 'history', filters: filters({ paths: ['a.txt'] }) }, { onOpenDiff });
    reply('details', {
      details: [{ hash: hash(1), parents: [hash(2)], root: '/repo' }],
      changes: [
        { root: '/repo', path: 'a.txt', status: 'M' },
        { root: '/other', path: 'b.txt', status: 'A' },
      ],
      left: hash(2),
      right: hash(1),
    });
    await s.showAllAffectedFiles(hash(1));
    expect(onOpenDiff).not.toHaveBeenCalled();
    expect(callsOf('openDiff')).toHaveLength(0);
  });

  it('hides the commit filters and shows the history actions', () => {
    const s = create({ mode: 'history' });
    renderBar(s);
    expect(screen.queryByRole('button', { name: 'User' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Date' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Paths' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Branch' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Show in VCS Log' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Cherry-Pick' })).toBeNull();
  });
});

describe('FilterBar: toolbar actions', () => {
  it('opens a new log tab through the shell callback', async () => {
    const onNewTab = vi.fn();
    const s = create({}, { onNewTab });
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Open New Git Log Tab' }));
    expect(onNewTab).toHaveBeenCalledWith(s.filters);
  });

  it('falls back to the host `newTab` action and forwards Go To', async () => {
    const onGoTo = vi.fn();
    const s = create();
    renderBar(s, onGoTo);
    fireEvent.click(screen.getByRole('button', { name: 'Open New Git Log Tab' }));
    expect(paramsOf('action')).toMatchObject({ command: 'newTab' });
    fireEvent.click(screen.getByRole('button', { name: 'Go To Hash/Branch/Tag' }));
    expect(onGoTo).toHaveBeenCalled();
  });

  it('refreshes the log from the toolbar', () => {
    const s = create();
    renderBar(s);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(callsOf('refresh')).toHaveLength(1);
  });
});

describe('View Options: log table', () => {
  // The alias and the namesake mirror log_me_prefers_the_configured_email_over_a_shared_name.
  const rows = [
    ['merge', 'Dev', 'dev@example.com'],
    ['namesake', 'Test', 'another@example.com'],
    ['alias', 'Alias', 'test@example.com'],
    ['side', 'Test', 'Test@example.com'],
  ].map(([s, an, ae], i) => ({
    h: hash(i),
    p: i === 0 ? [hash(1), hash(2)] : [],
    s,
    b: i !== 3,
    refs: i === 0 ? ['refs/tags/v1'] : [],
    an,
    ae,
    cn: i === 2 ? 'Dev' : an,
    at: 1700000000 + i * 3600,
    ct: 1700100000 - i * 3600,
    g: { lane: 0, color: 0, edges: [], width: 1 },
  }));

  const show = async ({ multi = false, me = { name: 'Test', email: 'test@example.com' }, headOnly = false } = {}) => {
    const repos = init().repos;
    if (multi) repos.push({ ...repos[0], root: '/second', name: 'second', color: 2 });
    const s = create({
      multi,
      repos,
      me,
      filters: filters({ branches: headOnly ? ['HEAD'] : [] }),
      settings: { ...settings, highlightMyCommits: false, highlightMergeCommits: false, highlightCurrentBranch: false },
    });
    const page = multi ? rows.map((r, i) => ({ ...r, r: i === 3 ? 1 : 0 })) : headOnly ? rows.filter((r) => r.b) : rows;
    reply('rows', { start: 0, total: page.length, done: true, gen: 1, rows: page } satisfies RowsResult);
    reply('setSettings', undefined);
    reply('details', { details: [], changes: [] });
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
  };

  const open = () => fireEvent.click(chip('View Options'));
  const toggle = async (name: string, patch: Partial<LogUiSettings>, column = false) => {
    const before = callsOf('setSettings').length;
    open();
    if (column) fireEvent.click(screen.getByRole('menuitem', { name: 'Columns' }));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name }));
    });
    expect(callsOf('setSettings')).toHaveLength(before + 1);
    expect(paramsOf('setSettings')).toEqual({ patch });
  };
  const values = (selector: string) =>
    Array.from(screen.getByRole('grid').querySelectorAll(selector), (e) => e.textContent);
  const highlighted = (cls: string) => values(`.log-row.${cls} .subject-text`);

  it('omits root names in a single-root log', async () => {
    await show();
    open();
    expect(screen.queryByRole('menuitem', { name: 'Root Names' })).toBeNull();
    expect(values('.log-row .root')).toEqual([]);
  });

  it('shows the matching root name on each row of a multi-root log', async () => {
    await show({ multi: true });
    await toggle('Root Names', { showRootNames: true });
    expect(values('.log-row .root')).toEqual(['rebased', 'rebased', 'rebased', 'second']);
    await toggle('Root Names', { showRootNames: false });
    expect(values('.log-row .root')).toEqual(['', '', '', '']);
  });

  const date = (sec: number) =>
    new Date(sec * 1000).toLocaleString(undefined, {
      year: 'numeric',
      month: 'numeric',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    });
  const cells = {
    author: ['Dev', 'Test', 'Alias*', 'Test'],
    date: rows.map((r) => date(r.at)),
    hash: rows.map((r) => r.h.slice(0, 8)),
  };
  it.each(['author', 'date', 'hash'] as const)('hides and restores only the %s header and cells', async (key) => {
    await show();
    const name = key[0].toUpperCase() + key.slice(1);
    for (const visible of [false, true]) {
      await toggle(name, { columns: { ...settings.columns, [key]: visible } }, true);
      expect(Boolean(screen.queryByRole('columnheader', { name }))).toBe(visible);
      for (const [col, expected] of Object.entries(cells)) {
        expect(values(`.log-row .${col}`)).toEqual(col === key && !visible ? [] : expected);
      }
    }
  });

  it('switches between author and committer timestamps without reordering rows', async () => {
    await show();
    expect(values('.log-row .date')).toEqual(cells.date);
    await toggle('Commit Timestamp', { preferCommitDate: true });
    expect(values('.log-row .date')).toEqual(rows.map((r) => date(r.ct)));
    expect(values('.log-row .hash')).toEqual(cells.hash);
    await toggle('Commit Timestamp', { preferCommitDate: false });
    expect(values('.log-row .date')).toEqual(cells.date);
  });

  it('shows verified, unsigned and bad signatures on the right rows and hides the whole column', async () => {
    await show();
    reply('signatures', {
      [hash(0)]: { status: 'G', signer: 'Dev' },
      [hash(1)]: { status: 'N' },
      [hash(2)]: { status: 'B' },
      [hash(3)]: { status: 'U' },
    });
    await toggle('GPG Signature', { columns: { ...settings.columns, signature: true } }, true);
    expect(paramsOf('signatures')).toEqual({ hashes: rows.map((r) => r.h) });
    expect(screen.getByRole('columnheader', { name: 'Signature' })).toBeTruthy();
    const signatures = Array.from(document.querySelectorAll('.log-row .signature'));
    expect(signatures.map((e) => e.querySelector('img')?.getAttribute('src'))).toEqual([
      '/icons/git/verified.svg',
      undefined,
      '/icons/git/signed.svg',
      '/icons/git/signed.svg',
    ]);
    expect(signatures.map((e) => e.getAttribute('data-tip'))).toEqual([
      'Verified signature\nDev',
      null,
      'Bad signature',
      'Signature with unknown validity',
    ]);
    await toggle('GPG Signature', { columns: settings.columns }, true);
    expect(values('.signature')).toEqual([]);
  });

  it.each([
    { name: 'Test', email: 'test@example.com', expected: ['alias'] },
    { name: 'Test', email: '', expected: ['namesake', 'side'] },
    { name: '', email: '', expected: [] },
  ])(
    'prefers the configured email to a shared name for My Commits ($name <$email>)',
    async ({ name, email, expected }) => {
      await show({ me: { name, email } });
      await toggle('My Commits', { highlightMyCommits: true });
      expect(highlighted('bold')).toEqual(expected);
      await toggle('My Commits', { highlightMyCommits: false });
      expect(highlighted('bold')).toEqual([]);
    },
  );

  it('makes only the merge bold instead of dim, then restores dimming', async () => {
    await show();
    expect(highlighted('dim')).toEqual(['merge']);
    await toggle('Merge Commits', { highlightMergeCommits: true });
    expect(highlighted('bold')).toEqual(['merge']);
    expect(highlighted('dim')).toEqual([]);
    await toggle('Merge Commits', { highlightMergeCommits: false });
    expect(highlighted('bold')).toEqual([]);
    expect(highlighted('dim')).toEqual(['merge']);
  });

  it.each([true, false])(
    'highlights only reachable rows when other branches are shown (HEAD only: %s)',
    async (headOnly) => {
      await show({ headOnly });
      await toggle('Current Branch', { highlightCurrentBranch: true });
      expect(highlighted('current-branch')).toEqual(headOnly ? [] : ['merge', 'namesake', 'alias']);
      await toggle('Current Branch', { highlightCurrentBranch: false });
      expect(highlighted('current-branch')).toEqual([]);
    },
  );
});

describe('Log branches pane: two roots sharing branch and tag names', () => {
  const roots = ['/repo', '/other'];
  const branch = 'refs/heads/feature/x';
  const tag = 'refs/tags/feature/x';
  const show = async (sharedHead = false) => {
    const onError = vi.fn();
    const refs = roots.flatMap((root, i) => [
      { ...init().refs[0], root, hash: hash(4 * i), upstream: 'origin/main' },
      { ...init().refs[1], root, hash: hash(4 * i + 1), upstream: 'origin/feature/x' },
      { ...init().refs[2], root, hash: hash(4 * i + 2) },
      { type: 'tag' as const, root, fullName: tag, name: 'feature/x', hash: hash(4 * i + 3) },
    ]);
    const rows = refs.map((ref, i) => ({
      h: ref.hash,
      s: 'subject ' + i,
      p: [],
      r: roots.indexOf(ref.root),
      refs: [],
      an: 'Jane',
      ae: 'jane@example.com',
      cn: 'Jane',
      at: 1700000000,
      ct: 1700000000,
      b: true,
      g: { lane: 0, color: 0, edges: [], width: 1 },
    }));
    // The selected branch can point to a SHA currently visible only in the other clone.
    if (sharedHead) refs[5].hash = refs[1].hash;
    const s = create(
      {
        multi: true,
        refs,
        filters: filters({ users: ['Jane'] }),
        repos: roots.map((root, i) => ({
          ...init().repos[0],
          root,
          head: { ...init().head, hash: hash(i * 4) },
          name: i ? 'beta' : 'alpha',
          color: i,
        })),
      },
      { onError },
    );
    reply('rows', { start: 0, total: rows.length, done: true, gen: 1, rows } satisfies RowsResult);
    reply('setFilters', ({ filters }: Record<string, unknown>) => {
      const f = filters as LogFilters;
      const scoped = rows.filter((r, i) => f.roots?.includes(roots[r.r]) && f.branches.includes(refs[i].fullName));
      reply('rows', { start: 0, total: scoped.length, done: true, gen: 2, rows: scoped } satisfies RowsResult);
      return { total: scoped.length, done: true, gen: 2, title: 'Scoped' };
    });
    reply('details', { details: [], changes: [] });
    reply('setSettings', undefined);
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <BranchesPanel onHide={vi.fn()} />
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    fireEvent.click(chip('Expand All'));
    return onError;
  };
  const tree = () => within(screen.getByRole('tree'));
  const labels = () => Array.from(screen.getByRole('tree').querySelectorAll('.label'), (el) => el.textContent);
  const setting = (name: string) => {
    fireEvent.click(chip('Branches Pane Settings'));
    fireEvent.click(screen.getByRole('menuitem', { name }));
  };
  const local = (i: number) => tree().getAllByText('feature/x')[i];
  const menu = (el: Element, name: string) => {
    fireEvent.contextMenu(el);
    fireEvent.click(screen.getByRole('menuitem', { name }));
  };
  it('C07.09: My Branches keeps only B’s exact authored ref and ignores the earlier response', async () => {
    await show();
    const old = deferred<string[]>();
    const latest = deferred<string[]>();
    reply('myBranches', () => old.promise);
    const toggle = () => fireEvent.click(chip('Show My Branches'));
    toggle();
    expect(callsOf('myBranches')).toHaveLength(1);
    expect(labels()).not.toContain('feature/x');
    toggle();
    expect(labels().filter((l) => l === 'feature/x')).toHaveLength(4);
    reply('myBranches', () => latest.promise);
    toggle();
    expect(callsOf('myBranches')).toHaveLength(2);
    await act(async () => {
      latest.resolve([roots[1] + '\0' + branch]);
    });
    expect(chip('Show My Branches').getAttribute('aria-pressed')).toBe('true');
    expect(labels()).toEqual(['HEAD (Current Branch)', 'Local', 'beta', 'feature/x']);
    await act(async () => {
      old.resolve([roots[0] + '\0' + branch]);
    });
    expect(labels()).toEqual(['HEAD (Current Branch)', 'Local', 'beta', 'feature/x']);
    expect(callsOf('setFilters')).toHaveLength(0);
    toggle();
    expect(labels().filter((l) => l === 'feature/x')).toHaveLength(4);
  });

  const star = (label: Element) => label.closest('[role=treeitem]')!.querySelector<HTMLElement>('.log-star')!;
  const favorite = (root: string, type = 'local', arg = 'add') => ({
    command: 'branch',
    args: { id: 'toggleFavorite', type, name: type === 'local' ? 'feature/x' : 'origin/main', root, arg },
  });
  const mark = (...chosen: string[]) =>
    act(() => {
      store!.refs = store!.refs.map((r) => (r.fullName === branch ? { ...r, favorite: chosen.includes(r.root!) } : r));
      store!.emit(['refs']);
    });

  it.each(['local', 'remote'])('C07.10: %s star on clone B never sends its namesake elsewhere', async (type) => {
    await show();
    reply('action', undefined);
    const row = type === 'local' ? local(1) : tree().getAllByText('main')[3];
    fireEvent.click(star(row));
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual(favorite(roots[1], type));
    expect(callsOf('setFilters')).toHaveLength(0);
  });

  it('C07.11: a tag is never a star; a hidden or current stale selection cannot override the selected branch', async () => {
    await show();
    reply('action', undefined);
    const button = () => chip('Mark/Unmark As Favorite') as HTMLButtonElement;
    fireEvent.mouseDown(local(3));
    expect(button().disabled).toBe(true);
    local(3).closest('[role=treeitem]')!.querySelector<HTMLElement>('.log-star')?.click();
    button().click();
    expect(callsOf('action')).toHaveLength(0);
    fireEvent.mouseDown(local(1));
    button().click();
    expect(paramsOf('action')).toEqual(favorite(roots[1]));
    fireEvent.click(chip('Collapse All'));
    expect(button().disabled).toBe(true);
    button().click();
    expect(callsOf('action')).toHaveLength(1);
  });

  it('C08.25: Add / Remove use the right-clicked branch and not the previous selection', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(local(0));
    menu(local(1), 'Add to Favorites');
    expect(paramsOf('action')).toEqual(favorite(roots[1]));
    mark(roots[1]);
    expect(star(local(1)).getAttribute('data-tip')).toBe('Remove from Favorites');
    expect(star(local(0)).getAttribute('data-tip')).toBe('Add to Favorites');
    menu(local(1), 'Remove from Favorites');
    expect(paramsOf('action')).toEqual(favorite(roots[1], 'local', 'remove'));
    expect(callsOf('action')).toHaveLength(2);
  });

  it('C07.10/11: grouped favorite sets only the differing roots, then removes from both explicitly', async () => {
    await show();
    reply('action', undefined);
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    mark(roots[0]);
    fireEvent.click(star(tree().getByText('x')));
    expect(paramsOf('action')).toEqual(favorite(roots[1]));
    mark(...roots);
    fireEvent.mouseDown(tree().getByText('x'));
    fireEvent.click(chip('Mark/Unmark As Favorite'));
    expect(callsOf('action').map((c) => c.params)).toEqual([
      favorite(roots[1]),
      ...roots.map((root) => favorite(root, 'local', 'remove')),
    ]);
  });

  it.each([
    { type: 'local', name: 'feature/x', index: 1, revision: 5 },
    { type: 'remote', name: 'origin/main', index: 3, revision: 6 },
    { type: 'tag', name: 'feature/x', index: 3, revision: 7 },
  ])(
    'right-click Checkout captures the selected $type row rather than the primary repository',
    async ({ type, name, index, revision }) => {
      await show();
      reply('action', undefined);
      const row = type === 'remote' ? tree().getAllByText('main')[index] : local(index);
      fireEvent.contextMenu(row);
      const checkout = screen.getByRole('menuitem', { name: 'Checkout' });
      // Do not re-read a changed HEAD or the selection when the menu item finally runs.
      store!.repos[1].head.hash = hash(90);
      fireEvent.click(checkout);
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: {
          id: 'checkout',
          type,
          name,
          root: '/other',
          currentBranch: 'main',
          expectedHead: hash(4),
          expectedHash: hash(revision),
        },
      });
    },
  );

  it.each([
    ['C07.16', 'toolbar', 'local', 1, 5],
    ['C08.09', 'context', 'local', 1, 5],
    ['C08.10', 'context', 'tag', 3, 7],
  ])('%s: compare from %s binds the B %s and its current checkout', async (_, entry, type, index, revision) => {
    await show();
    reply('action', undefined);
    const row = local(index);
    if (entry === 'toolbar') {
      fireEvent.mouseDown(row);
      fireEvent.click(chip('Compare with Current'));
    } else {
      fireEvent.contextMenu(row);
      const item = screen.getByRole('menuitem', { name: "Compare with 'main'" });
      store!.repos[1].head.hash = hash(90);
      fireEvent.click(item);
    }
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({
      command: 'branch',
      args: {
        id: 'compare',
        root: '/other',
        type,
        name: 'feature/x',
        expectedHead: hash(4),
        expectedHash: hash(revision),
        currentBranch: 'main',
      },
    });
  });

  it('compares a detached secondary root to its own HEAD, not the primary branch label', async () => {
    await show();
    reply('action', undefined);
    store!.repos[1].head.detached = true;
    store!.repos[1].head.branch = null;
    menu(local(1), "Compare with 'HEAD'");
    expect(paramsOf('action')).toMatchObject({
      command: 'branch',
      args: {
        id: 'compare',
        root: '/other',
        currentBranch: null,
        expectedHead: hash(4),
        expectedHash: hash(5),
      },
    });
  });

  it.each([
    ['C07.32', 'head', 'HEAD', 0],
    ['C08.04', 'local', 'main', 4],
    ['C08.05', 'local', 'feature/x', 5],
    ['C08.06', 'tag', 'feature/x', 7],
  ] as const)(
    '%s: New Branch freezes the chosen %s menu source before the ref changes',
    async (_, type, name, revision) => {
      await show();
      reply('action', undefined);
      const head = type === 'head';
      const row = head
        ? tree().getByText('HEAD (Current Branch)')
        : name === 'main'
          ? tree().getAllByText('main')[1]
          : local(type === 'tag' ? 3 : 1);
      fireEvent.contextMenu(row);
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(callsOf('action')).toEqual([]);
      fireEvent.contextMenu(row);
      const item = screen.getByRole('menuitem', { name: head ? 'New Branch…' : `New Branch from '${name}'…` });
      if (head) store!.head.hash = hash(91);
      else {
        store!.repos[1].head.hash = hash(91);
        store!.refs.find((r) => r.root === roots[1] && r.type === type && r.name === name)!.hash = hash(92);
      }
      fireEvent.click(item);
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: {
          id: 'newBranchFrom',
          root: roots[head ? 0 : 1],
          name,
          type,
          expectedHash: hash(revision),
          currentBranch: 'main',
          expectedHead: hash(head ? 0 : 4),
        },
      });
    },
  );

  it('New Branch toolbar follows the selected tag in B, and a merged row cannot pick either repo', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(local(3));
    fireEvent.click(chip('New Branch'));
    expect(paramsOf('action')).toEqual({
      command: 'branch',
      args: {
        id: 'newBranchFrom',
        root: roots[1],
        name: 'feature/x',
        type: 'tag',
        expectedHash: hash(7),
        currentBranch: 'main',
        expectedHead: hash(4),
      },
    });
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    fireEvent.mouseDown(tree().getByText('x'));
    fireEvent.click(chip('New Branch'));
    fireEvent.contextMenu(tree().getByText('x'));
    const item = screen.getByRole('menuitem', { name: "New Branch from 'feature/x'…" });
    expect(item.getAttribute('aria-disabled')).toBe('true');
    fireEvent.click(item);
    expect(callsOf('action')).toHaveLength(1);
  });

  it.each([
    ['Push Tag…', 'push'],
    ['Delete', 'delete'],
  ])(
    'C08.23/24: %s captures the exact tag and repository instead of the same-named branch or current root',
    async (label, id) => {
      await show();
      reply('action', undefined);
      fireEvent.contextMenu(local(3));
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(callsOf('action')).toEqual([]);
      fireEvent.contextMenu(local(3));
      const item = screen.getByRole('menuitem', { name: label });
      store!.repos[1].head.hash = hash(91);
      store!.refs.find((r) => r.root === roots[1] && r.fullName === tag)!.hash = hash(92);
      fireEvent.click(item);
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: {
          id,
          root: '/other',
          name: 'feature/x',
          type: 'tag',
          currentBranch: 'main',
          expectedHead: hash(4),
          expectedHash: hash(7),
        },
      });
    },
  );

  it.each(['Push Tag…', 'Delete'])(
    'C08.23/24: %s on a merged tag cannot silently choose a repository',
    async (label) => {
      await show();
      setting('Group by Directory');
      fireEvent.click(chip('Expand All'));
      fireEvent.contextMenu(tree().getByText('feature/x'));
      const item = screen.getByRole('menuitem', { name: label });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
      expect(callsOf('action')).toEqual([]);
    },
  );

  const update = (repo: number, current = false) => ({
    root: roots[repo],
    type: 'local',
    name: current ? 'main' : 'feature/x',
    currentBranch: 'main',
    expectedHead: hash(repo * 4),
    expectedHash: hash(repo * 4 + (current ? 0 : 1)),
    arg: current ? 'origin/main' : 'origin/feature/x',
  });

  it('C09.22: the Log and popup use the same pinned local branch and upstream', async () => {
    await show();
    reply('action', undefined);
    fireEvent.contextMenu(local(1));
    const item = screen.getByRole('menuitem', { name: 'Tracked Branch…' });
    store!.repos[1].head.hash = hash(90);
    store!.refs.find((r) => r.root === roots[1] && r.name === 'feature/x' && r.type === 'local')!.upstream =
      'origin/other';
    fireEvent.click(item);
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({ command: 'branch', args: { id: 'trackRemote', ...update(1) } });
  });

  it('C07.14: Update Selected captures the tracked local in B, never its namesake in A', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(local(1));
    fireEvent.click(chip('Update Selected'));
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({ command: 'branch', args: { id: 'update', targets: [update(1)] } });
  });

  it.each(['menu', 'toolbar'])(
    'C07.27: mixed %s selection retains each selected local once and no remote or tag',
    async (via) => {
      await show();
      reply('action', undefined);
      fireEvent.mouseDown(local(0));
      for (const el of [local(1), local(3), tree().getAllByText('main')[3]]) fireEvent.mouseDown(el, { metaKey: true });
      if (via === 'menu') menu(local(1), 'Update Selected');
      else fireEvent.click(chip('Update Selected'));
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: { id: 'update', targets: [update(0), update(1)] },
      });
    },
  );

  it('C07.27: merged branch context keeps both clones and defers updates to their current branches', async () => {
    await show();
    reply('action', undefined);
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    fireEvent.mouseDown(tree().getAllByText('main')[0]);
    fireEvent.mouseDown(tree().getByText('x'), { metaKey: true });
    menu(tree().getByText('x'), 'Update Selected');
    expect(paramsOf('action')).toEqual({
      command: 'branch',
      args: {
        id: 'update',
        targets: [update(0), update(1), update(0, true), update(1, true)],
      },
    });
  });

  it.each([false, true])(
    'C08.15: cancellation sends nothing and an open context cannot retarget (current=%s)',
    async (current) => {
      await show();
      reply('action', undefined);
      const el = current ? tree().getAllByText('main')[1] : local(1);
      fireEvent.contextMenu(el);
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(callsOf('action')).toEqual([]);
      fireEvent.contextMenu(el);
      const item = screen.getByRole('menuitem', { name: 'Update' });
      store!.repos[1].head.hash = hash(90);
      store!.refs.find((r) => r.root === roots[1] && r.name === (current ? 'main' : 'feature/x'))!.upstream = 'changed';
      fireEvent.click(item);
      expect(paramsOf('action')).toEqual({ command: 'branch', args: { id: 'update', targets: [update(1, current)] } });
    },
  );

  const edit = (id: string, repo = 1) => ({
    command: 'branch',
    args: {
      id,
      type: 'local',
      root: roots[repo],
      name: 'feature/x',
      currentBranch: 'main',
      expectedHead: hash(4 * repo),
      expectedHash: hash(4 * repo + 1),
    },
  });

  it.each([
    ['rebaseCurrentOnto', 'local', 'feature/x', 1, 5],
    ['rebaseCurrentOnto', 'remote', 'origin/main', 3, 6],
    ['mergeIntoCurrent', 'local', 'feature/x', 1, 5],
    ['mergeIntoCurrent', 'remote', 'origin/main', 3, 6],
    ['mergeIntoCurrent', 'tag', 'feature/x', 3, 7],
  ] as const)(
    'C08.13/14: %s freezes the clicked %s row and the destination branch in clone B',
    async (id, type, name, index, revision) => {
      await show();
      reply('action', undefined);
      fireEvent.contextMenu(type === 'remote' ? tree().getAllByText('main')[index] : local(index));
      const label = id === 'rebaseCurrentOnto' ? `Rebase 'main' onto '${name}'` : `Merge '${name}' into 'main'`;
      const item = screen.getByRole('menuitem', { name: label });
      store!.repos[1].head.hash = hash(91);
      store!.refs.find((r) => r.root === roots[1] && r.type === type && r.name === name)!.hash = hash(92);
      fireEvent.click(item);
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: {
          id,
          type,
          name,
          root: roots[1],
          currentBranch: 'main',
          expectedHead: hash(4),
          expectedHash: hash(revision),
        },
      });
    },
  );

  it.each([
    ['local', 'feature/x', 1, 5],
    ['remote', 'origin/main', 3, 6],
  ] as const)(
    'C08.07: Checkout and Rebase onto main from %s snapshots both sides in clone B',
    async (type, name, index, revision) => {
      await show();
      reply('action', undefined);
      fireEvent.contextMenu(type === 'remote' ? tree().getAllByText('main')[index] : local(index));
      const item = screen.getByRole('menuitem', { name: "Checkout and Rebase onto 'main'" });
      store!.repos[1].head.hash = hash(91);
      store!.refs.find((r) => r.root === roots[1] && r.type === type && r.name === name)!.hash = hash(92);
      fireEvent.click(item);
      expect(callsOf('action')).toHaveLength(1);
      expect(paramsOf('action')).toEqual({
        command: 'branch',
        args: {
          id: 'checkoutAndRebase',
          type,
          name,
          root: roots[1],
          currentBranch: 'main',
          expectedHead: hash(4),
          expectedHash: hash(revision),
        },
      });
    },
  );

  it.each([
    ['Merge', 'pullMerge'],
    ['Rebase', 'pullRebase'],
  ])('C08.20/21: Pull using %s pins clone B’s remote row and checkout', async (mode, id) => {
    await show();
    reply('action', undefined);
    fireEvent.contextMenu(tree().getAllByText('main')[3]);
    const item = screen.getByRole('menuitem', { name: "Pull into 'main' Using " + mode });
    store!.repos[1].head.hash = hash(91);
    store!.refs.find((r) => r.root === roots[1] && r.type === 'remote')!.hash = hash(92);
    fireEvent.click(item);
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({
      command: 'branch',
      args: {
        id,
        type: 'remote',
        name: 'origin/main',
        root: roots[1],
        currentBranch: 'main',
        expectedHead: hash(4),
        expectedHash: hash(6),
      },
    });
  });

  it('C08.13/14: a shared name cannot pick a destination repository', async () => {
    await show();
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    fireEvent.contextMenu(tree().getByText('x'));
    for (const name of [
      "Checkout and Rebase onto 'main'",
      "Rebase 'main' onto 'feature/x'",
      "Merge 'feature/x' into 'main'",
    ]) {
      const item = screen.getByRole('menuitem', { name });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
    }
    expect(callsOf('action')).toHaveLength(0);
  });

  it.each([
    ['Rename…', 'rename'],
    ['Delete', 'delete'],
  ])('C08.18/19: %s freezes clone B and its local ref before the menu opens', async (label, id) => {
    await show();
    reply('action', undefined);
    fireEvent.contextMenu(local(1));
    const item = screen.getByRole('menuitem', { name: label });
    store!.repos[1].head.hash = hash(91);
    store!.refs.find((r) => r.root === roots[1] && r.fullName === branch)!.hash = hash(92);
    fireEvent.click(item);
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual(edit(id));
  });

  it.each([
    ['F2', 'rename'],
    ['Delete', 'delete'],
    ['Backspace', 'delete'],
  ])('C07.20/21: plain tree %s only targets the highlighted local branch', async (key, id) => {
    await show();
    reply('action', undefined);
    const list = screen.getByRole('tree');
    const search = screen.getByPlaceholderText('Search');
    fireEvent.mouseDown(tree().getAllByText('main')[1]);
    if (id === 'delete') fireEvent.keyDown(list, { key });
    fireEvent.mouseDown(local(1));
    search.focus();
    expect(fireEvent.keyDown(search, { key })).toBe(true);
    list.focus();
    expect(document.activeElement).toBe(list);
    for (const guard of [
      { metaKey: true },
      { shiftKey: true },
      { repeat: true },
      { isComposing: true },
      { keyCode: 229 },
    ]) {
      fireEvent.keyDown(list, { key, ...guard });
    }
    if (key === 'Backspace') {
      // Tree speed-search consumes the first Backspace; it is not a delete.
      fireEvent.keyDown(list, { key: 'f' });
      expect(fireEvent.keyDown(list, { key })).toBe(false);
    }
    expect(callsOf('action')).toEqual([]);
    expect(fireEvent.keyDown(list, { key })).toBe(false);
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual(edit(id));
  });

  it.each(['x', 'feature/x'])(
    'C07.15/28: toolbar cannot silently delete either clone of a merged row (%s)',
    async (label) => {
      await show();
      reply('action', undefined);
      setting('Group by Directory');
      fireEvent.click(chip('Expand All'));
      fireEvent.mouseDown(tree().getByText(label));
      const list = screen.getByRole('tree');
      list.focus();
      fireEvent.keyDown(list, { key: 'Backspace' });
      const button = document.querySelector<HTMLButtonElement>('.branches-toolbar [data-tip^="Delete Branch"]')!;
      button.click();
      expect(callsOf('action')).toEqual([]);
      expect(button.disabled).toBe(true);
    },
  );

  it('C07.15/20/21: a replacement tip requires reselection before editing or deleting', async () => {
    const onError = await show();
    const error = new Error('The selected local branch changed.');
    reply('action', () => Promise.reject(error));
    fireEvent.mouseDown(local(1));
    act(() => {
      store!.refs = store!.refs.map((r) =>
        r.root === roots[1] && r.fullName === branch ? { ...r, hash: hash(88) } : r,
      );
      store!.emit(['refs']);
    });
    const list = screen.getByRole('tree');
    list.focus();
    for (const key of ['F2', 'Delete', 'Backspace']) fireEvent.keyDown(list, { key });
    chip('Delete Branch').click();
    expect(callsOf('action')).toEqual([]);
    fireEvent.mouseDown(local(1));
    fireEvent.click(chip('Delete Branch'));
    await waitFor(() => expect(onError).toHaveBeenCalledWith(error));
    expect(onError).toHaveBeenCalledOnce();
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({ command: 'branch', args: { ...edit('delete').args, expectedHash: hash(88) } });
  });

  it.each(['toolbar', 'context'])(
    'C07.28: %s asks once for exact visible local rows and excludes the current branch',
    async (source) => {
      await show();
      reply('action', undefined);
      fireEvent.mouseDown(local(0));
      fireEvent.mouseDown(local(1), { metaKey: true });
      if (source === 'context') {
        fireEvent.mouseDown(tree().getAllByText('main')[1], { metaKey: true });
        expect(chip('Delete Branches').hasAttribute('disabled')).toBe(true);
        fireEvent.contextMenu(local(0));
        const item = screen.getByRole('menuitem', { name: 'Delete Branches' });
        store!.refs.find((r) => r.root === roots[0] && r.fullName === branch)!.hash = hash(96);
        store!.repos[1].head.hash = hash(97);
        fireEvent.click(item);
      } else fireEvent.click(chip('Delete Branches'));
      expect(callsOf('action')).toHaveLength(1);
      const targets = [0, 1].map((i) => ({
        root: roots[i],
        type: 'local',
        name: 'feature/x',
        currentBranch: 'main',
        expectedHead: hash(4 * i),
        expectedHash: hash(4 * i + 1),
      }));
      expect(paramsOf('action')).toEqual({ command: 'branch', args: { id: 'deleteLocals', targets } });
    },
  );

  it('C07.28: never silently includes a namesake tag or ignores a group in a mixed batch', async () => {
    await show();
    reply('action', undefined);
    for (const extra of [local(3), tree().getByText('Local')]) {
      fireEvent.mouseDown(local(0));
      fireEvent.mouseDown(extra, { metaKey: true });
      fireEvent.contextMenu(local(0));
      const item = screen.getByRole('menuitem', { name: 'Delete Branches' });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
      closePopup();
      document.querySelector<HTMLButtonElement>('.branches-toolbar [data-tip^="Delete Branch"]')!.click();
      expect(callsOf('action')).toEqual([]);
    }
  });

  it('never edits the first copy of a merged local row', async () => {
    await show();
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    fireEvent.contextMenu(tree().getByText('x'));
    for (const name of ['Rename…', 'Delete']) {
      const item = screen.getByRole('menuitem', { name });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
    }
    expect(callsOf('action')).toEqual([]);
  });

  it('reports a rejected ref checkout exactly once', async () => {
    const onError = await show();
    const error = new Error('Checkout blocked. Commit or stash your changes first.');
    reply('action', () => Promise.reject(error));
    menu(local(1), 'Checkout');
    await waitFor(() => expect(onError).toHaveBeenCalledExactlyOnceWith(error));
  });

  it('does not choose the first clone for a merged Checkout row', async () => {
    await show();
    setting('Group by Repository');
    fireEvent.click(chip('Expand All'));
    fireEvent.contextMenu(tree().getAllByText('feature/x')[0]);
    const checkout = screen.getByRole('menuitem', { name: 'Checkout' });
    expect(checkout.getAttribute('aria-disabled')).toBe('true');
    fireEvent.click(checkout);
    expect(callsOf('action')).toHaveLength(0);
  });

  const expectFilter = (branches: string[]) => {
    expect(callsOf('setFilters')).toHaveLength(1);
    expect(applied()).toEqual(filters({ users: ['Jane'], roots: ['/other'], branches }));
    expect(callsOf('action')).toHaveLength(0);
  };

  it.each([
    { level: 'all', args: { root: '/repo' } },
    { level: 'repository', args: { root: '/other' } },
    { level: 'manage', args: { root: '/other', remote: 'origin' } },
    { level: 'origin', args: { root: '/other', remote: 'origin', edit: true } },
  ])('routes $level to the requested remote without mutating configuration', async ({ level, args }) => {
    await show();
    reply('action', undefined);
    if (level === 'all') menu(tree().getByText('Remote'), 'Manage Remotes…');
    else if (level === 'repository') menu(tree().getAllByText('beta')[1], 'Manage Remotes…');
    else menu(tree().getAllByText('origin')[1], level === 'origin' ? 'Edit Remote…' : 'Manage Remotes…');
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({ command: 'command', args: { id: 'ideagittool.remotes', args } });
  });

  it.each(['Close', 'Refused', 'Remove'])(
    'C07.31: Remove Remote only reveals B/origin until an explicit second action: %s',
    async (choice) => {
      await show();
      const cancel = vi.fn();
      const submit = vi.fn(async () => undefined);
      const repos = roots.map((root) => ({ root, name: 'project' }));
      const remotes = roots.map((root) => ({ root, name: 'origin', repo: 'project', url: root + '/bare.git' }));
      reply('action', ({ args }: Record<string, unknown>) => {
        // Model the host's read-only remotes_dialog_props routing, not a native window.
        const target = (args as { args: { root: string; remote: string; edit?: boolean } }).args;
        render(
          <DialogView
            kind="ops.remotes"
            dialogId="targeted"
            onCancel={cancel}
            onSubmit={submit}
            props={{ repos, remotes, initialRoot: target.root, initialRemote: target.remote, edit: target.edit }}
          />,
        );
      });
      menu(tree().getAllByText('origin')[1], 'Remove Remote');
      const dialog = within(await screen.findByRole('dialog', { name: 'Git Remotes' }));
      expect(callsOf('action').map((c) => c.params)).toEqual([
        {
          command: 'command',
          args: { id: 'ideagittool.remotes', args: { root: roots[1], remote: 'origin' } },
        },
      ]);
      const selected = () => [...document.querySelectorAll('.remote-table tr.selected td')].map((td) => td.textContent);
      expect(selected()).toEqual([roots[1], 'origin', remotes[1].url]);
      expect(rpcTransport.callsOf('dialogMethod')).toHaveLength(0);
      if (choice === 'Close') {
        fireEvent.click(dialog.getByRole('button', { name: 'Close' }));
        expect(cancel).toHaveBeenCalledOnce();
        expect(rpcTransport.callsOf('dialogMethod')).toHaveLength(0);
      } else {
        const reason = 'Remote tracking names overlap. Review remote configuration before continuing.';
        rpcTransport.reply('dialogMethod', () => {
          if (choice === 'Refused') throw new Error(reason);
          return [remotes[0]];
        });
        await act(async () => {
          fireEvent.click(dialog.getByRole('button', { name: 'Remove' }));
        });
        expect(rpcTransport.callsOf('dialogMethod').map((c) => c.args)).toEqual([
          ['targeted', 'removeRemote', { root: roots[1], name: 'origin' }],
        ]);
        if (choice === 'Refused') {
          expect(await dialog.findByText(reason, { selector: '.dialog-error' })).toBeTruthy();
          expect(selected()).toEqual([roots[1], 'origin', remotes[1].url]);
        } else {
          await waitFor(() => expect(dialog.queryByText(remotes[1].url)).toBeNull());
          expect(dialog.getByRole('button', { name: 'Remove' })).toHaveProperty('disabled', true);
        }
        expect(dialog.getByText(remotes[0].url)).toBeTruthy();
      }
      expect(submit).not.toHaveBeenCalled();
    },
  );

  it('never borrows the first root for an origin merged across repositories', async () => {
    await show();
    setting('Group by Repository');
    fireEvent.click(chip('Expand All'));
    fireEvent.contextMenu(tree().getByText('origin'));
    for (const name of ['Edit Remote…', 'Remove Remote']) {
      const item = screen.getByRole('menuitem', { name });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
    }
    expect(callsOf('action')).toHaveLength(0);
  });

  it('searches nested refs across repository groups and restores the tree on Escape', async () => {
    await show();
    const original = labels();
    const search = screen.getByPlaceholderText('Search');
    fireEvent.input(search, { target: { value: 'FeATure/X' } });
    expect(labels()).toEqual([
      'Local',
      'alpha',
      'feature/x',
      'beta',
      'feature/x',
      'Tags',
      'alpha',
      'feature/x',
      'beta',
      'feature/x',
    ]);
    fireEvent.keyDown(search, { key: 'Escape' });
    expect(labels()).toEqual(original);
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(callsOf('action')).toHaveLength(0);
  });

  const fullTree = [
    'HEAD (Current Branch)',
    'Local',
    'alpha',
    'main',
    'feature/x',
    'beta',
    'main',
    'feature/x',
    'Remote',
    'alpha',
    'origin',
    'main',
    'beta',
    'origin',
    'main',
    'Tags',
    'alpha',
    'feature/x',
    'beta',
    'feature/x',
  ];

  it('collapses to selectable parents and restores both complete ref trees without changing the log', async () => {
    await show();
    expect(labels()).toEqual(fullTree);
    fireEvent.click(chip('Collapse All'));
    expect(labels()).toEqual(['HEAD (Current Branch)', 'Local', 'Remote', 'Tags']);
    fireEvent.mouseDown(tree().getByText('Remote'));
    fireEvent.keyDown(screen.getByRole('tree'), { key: 'ArrowRight' });
    fireEvent.mouseDown(tree().getByText('beta'));
    expect(tree().getByText('beta').closest('[role=treeitem]')?.getAttribute('aria-selected')).toBe('true');
    expect(labels()).toEqual(['HEAD (Current Branch)', 'Local', 'Remote', 'alpha', 'beta', 'Tags']);
    fireEvent.click(chip('Expand All'));
    expect(labels()).toEqual(fullTree);
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(callsOf('action')).toHaveLength(0);
    expect(store!.selectedRows().map((r) => r.h)).toEqual([hash(0)]);
    menu(local(1), 'Update Branch Filter');
    expectFilter([branch]);
    await waitFor(() => expect(store!.selectedRows().map((r) => r.h)).toEqual([hash(5)]));
  });

  it('never acts on a hidden selection after Collapse All or collapsing one repository', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(tree().getAllByText('main')[1]);
    expect(chip('Delete Branch').hasAttribute('disabled')).toBe(true);
    fireEvent.mouseDown(local(1));
    expect(chip('Delete Branch').hasAttribute('disabled')).toBe(false);
    fireEvent.click(chip('Collapse All'));
    chip('Delete Branch').click();
    chip('Update Selected').click();
    expect(callsOf('action')).toHaveLength(0);
    expect(chip('Delete Branch').hasAttribute('disabled')).toBe(true);
    expect(chip('Update Selected').hasAttribute('disabled')).toBe(true);
    fireEvent.click(chip('Expand All'));
    fireEvent.mouseDown(local(1));
    fireEvent.mouseDown(local(0), { metaKey: true });
    expect(chip('Delete Branches').hasAttribute('disabled')).toBe(false);
    const beta = tree().getAllByText('beta')[0].closest('[role=treeitem]')!;
    fireEvent.click(beta.querySelector('.chevron')!);
    fireEvent.click(chip('Navigate Log to Selected Branch Head'));
    await waitFor(() => expect(store!.selectedRows().map((r) => r.h)).toEqual([hash(1)]));
    fireEvent.click(chip('Delete Branch'));
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual(edit('delete', 0));
  });

  it('switches between merged directories and separate repository rows, with independent tags', async () => {
    await show();
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    expect(labels()).toEqual([
      'HEAD (Current Branch)',
      'Local',
      'feature',
      'x',
      'main',
      'Remote',
      'origin',
      'main',
      'Tags',
      'feature/x',
    ]);
    expect(tree().getByText('x').closest('[role=treeitem]')?.textContent).toContain('(alpha, beta)');
    setting('Group by Repository');
    fireEvent.click(chip('Expand All'));
    const grouped = labels();
    expect(grouped).toEqual(fullTree);
    setting('Show Tags');
    expect(labels()).toEqual(grouped.slice(0, -5));
    setting('Show Tags');
    expect(labels()).toEqual(grouped);
    expect(callsOf('action')).toHaveLength(0);
  });

  it.each(['click', 'context', 'multi'])('filters only the chosen root and exact refs via %s', async (source) => {
    await show();
    if (source === 'click') {
      setting('Update Branch Filter');
      fireEvent.mouseDown(local(1));
    } else {
      fireEvent.mouseDown(local(1));
      if (source === 'multi') fireEvent.mouseDown(tree().getAllByText('feature/x')[3], { metaKey: true });
      menu(local(1), 'Update Branch Filter');
    }
    expectFilter(source === 'multi' ? [branch, tag] : [branch]);
  });

  it('shows the exact branch rather than the same-named tag when reopening the picker', async () => {
    await show();
    menu(local(1), 'Update Branch Filter');
    await waitFor(() =>
      expect(screen.getByText('subject 5').closest('[role=row]')?.getAttribute('aria-selected')).toBe('true'),
    );
    expect(screen.queryByText('subject 1')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: /^Branch:/ }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Select…' }));
    const picker = within(screen.getByRole('listbox', { name: 'Filter by Branch' }));
    const selected = picker.getByRole('option', { name: /feature\/x.*local/ });
    const other = picker.getByRole('option', { name: /feature\/x.*tag/ });
    expect(selected.getAttribute('aria-selected')).toBe('true');
    expect(other.getAttribute('aria-selected')).toBe('false');
    fireEvent.click(selected);
    fireEvent.click(other);
    fireEvent.click(chip('OK'));
    expect(applied()).toEqual(filters({ users: ['Jane'], roots: ['/other'], branches: [tag] }));
  });

  it('does not navigate to a matching SHA visible only in a sibling root', async () => {
    const error = await show(true);
    menu(local(1), 'Navigate Log to Branch Head');
    expect(error).toHaveBeenCalledExactlyOnceWith(new Error('Branch head is not visible in this repository.'));
    expect(store!.selectedRows().map((r) => r.h)).toEqual([hash(0)]);
  });

  it.each(['alone', 'primary', 'other'])(
    'keeps the pane HEAD scoped correctly when filtered with %s',
    async (target) => {
      const error = await show();
      const head = tree().getByText('HEAD (Current Branch)');
      fireEvent.mouseDown(head);
      if (target !== 'alone') fireEvent.mouseDown(local(target === 'primary' ? 0 : 1), { metaKey: true });
      menu(head, 'Update Branch Filter');
      if (target === 'other') {
        expect(error).toHaveBeenCalledExactlyOnceWith(new Error('Select branches from one repository'));
        expect(callsOf('setFilters')).toHaveLength(0);
      } else {
        expect(callsOf('setFilters')).toHaveLength(1);
        expect(applied()).toEqual(
          filters(
            target === 'alone'
              ? { users: ['Jane'], branches: ['HEAD'] }
              : { users: ['Jane'], branches: [branch, 'HEAD'], roots: ['/repo'] },
          ),
        );
      }
      expect(callsOf('action')).toHaveLength(0);
    },
  );

  it.each(['Compare Branches', /^Show Files Diff/])(
    'disables %s for primary HEAD and a branch in another repository',
    async (name) => {
      await show();
      fireEvent.mouseDown(tree().getByText('HEAD (Current Branch)'));
      fireEvent.mouseDown(local(1), { metaKey: true });
      fireEvent.contextMenu(local(1));
      const item = screen.getByRole('menuitem', { name });
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
      expect(callsOf('action')).toHaveLength(0);
    },
  );

  it('C07.26: marks Show Files Diff unsupported but preserves the two exact Compare Branches endpoints', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(local(1));
    fireEvent.mouseDown(tree().getAllByText('feature/x')[3], { metaKey: true });
    fireEvent.contextMenu(local(1));
    const unsupported = screen.getByRole('menuitem', { name: /^Show Files Diff/ });
    expect(unsupported.getAttribute('aria-disabled')).toBe('true');
    expect(unsupported.textContent).toContain('Not supported');
    fireEvent.click(unsupported);
    expect(callsOf('action')).toEqual([]);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Compare Branches' }));
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({
      command: 'command',
      args: {
        id: 'ideagittool.compareRefs',
        args: { root: '/other', ref: hash(5), with: hash(7) },
      },
    });
  });

  it('keeps branch-to-HEAD order for a primary pair and refuses a third row', async () => {
    await show();
    reply('action', undefined);
    fireEvent.mouseDown(tree().getByText('HEAD (Current Branch)'));
    fireEvent.mouseDown(local(0), { metaKey: true });
    menu(local(0), 'Compare Branches');
    expect(paramsOf('action')).toEqual({
      command: 'command',
      args: {
        id: 'ideagittool.compareRefs',
        args: { root: '/repo', ref: hash(1), with: hash(0) },
      },
    });
    fireEvent.mouseDown(tree().getAllByText('feature/x')[2], { metaKey: true });
    fireEvent.contextMenu(local(0));
    for (const name of ['Compare Branches', /^Show Files Diff/]) {
      expect(screen.getByRole('menuitem', { name }).getAttribute('aria-disabled')).toBe('true');
    }
    expect(callsOf('action')).toHaveLength(1);
  });

  it('does not broaden a cross-root pair into four branches', async () => {
    const error = await show();
    fireEvent.mouseDown(local(0));
    fireEvent.mouseDown(tree().getAllByText('main')[1], { metaKey: true });
    menu(local(0), 'Update Branch Filter');
    expect(callsOf('setFilters')).toHaveLength(0);
    expect(error).toHaveBeenCalledOnce();
  });

  it.each(['click', 'context', 'toolbar'])(
    'navigates to the second repository’s precise branch head via %s',
    async (source) => {
      await show();
      if (source === 'click') setting('Navigate Log to Branch Head');
      fireEvent.mouseDown(local(1));
      if (source === 'context') menu(local(1), 'Navigate Log to Branch Head');
      if (source === 'toolbar') fireEvent.click(chip('Navigate Log to Selected Branch Head'));
      expect(store!.selectedRows().map((r) => [r.r, r.h])).toEqual([[1, hash(5)]]);
      expect(screen.getByText('subject 5').closest('[role=row]')?.getAttribute('aria-selected')).toBe('true');
      expect(callsOf('setFilters')).toHaveLength(0);
      expect(callsOf('action')).toHaveLength(0);
    },
  );

  it('does not navigate an ambiguous merged ref to the first repository', async () => {
    const error = await show();
    setting('Group by Directory');
    fireEvent.click(chip('Expand All'));
    menu(tree().getByText('x'), 'Navigate Log to Branch Head');
    expect(store!.selectedRows().map((r) => r.h)).toEqual([hash(0)]);
    expect(error).toHaveBeenCalledOnce();
  });
});

describe('Log table: selection, navigation and comparisons', () => {
  const root = '/selected';
  // A merge with its second parent ahead of its first, interleaved with a different root.
  // The other clone shares an ancestor, but that row is only visible in /selected.
  const row = (id: number, s: string, parents: number[], r = 1) => ({
    h: hash(id),
    p: parents.map(hash),
    s,
    r,
    an: 'Jane',
    ae: 'jane@example.com',
    cn: 'Jane',
    at: 1700000000,
    ct: 1700000000,
    b: true,
    refs: [],
    g: { lane: 0, color: 0, edges: [], width: 1 },
  });
  const rows = [
    row(0, 'active', [], 0),
    row(1, 'tip', [2, 4]),
    row(5, 'other', [2], 0),
    row(4, 'side', [3]),
    row(2, 'newer', [3]),
    row(3, 'older', []),
  ];
  const show = async (page = rows, next?: Promise<RowsResult>) => {
    const onError = vi.fn();
    const s = create(
      {
        multi: true,
        repos: [
          ...init().repos,
          { ...init().repos[0], root, name: 'selected', color: 2, head: { ...init().repos[0].head, hash: hash(1) } },
        ],
      },
      { onError },
    );
    const first = {
      start: 0,
      total: page.length + (next ? 1 : 0),
      done: !next,
      gen: 1,
      rows: page,
    } satisfies RowsResult;
    reply('rows', ({ start }: Record<string, unknown>) => (start === 0 ? first : next));
    reply('action', undefined);
    reply('details', { details: [], changes: [] });
    reply('context', { refs: [], inHead: true, operation: 'none' });
    await s.start();
    render(
      <LogStoreContext.Provider value={s}>
        <FilterBar onGoTo={vi.fn()} />
        <LogTable />
      </LogStoreContext.Provider>,
    );
    return onError;
  };
  const select = (subject: string, metaKey = false) => fireEvent.mouseDown(screen.getByText(subject), { metaKey });
  const menuItem = async (subject: string, name: string | RegExp) => {
    fireEvent.contextMenu(screen.getByText(subject));
    return screen.findByRole('menuitem', { name });
  };
  const expectDiff = (id: string, hashes: string[]) => {
    expect(callsOf('action')).toHaveLength(1);
    expect(paramsOf('action')).toEqual({ command: 'commit', args: { id, root, hashes } });
  };

  const key = (key: string) => {
    screen.getByRole('grid').focus();
    fireEvent.keyDown(document.activeElement!, { key });
  };
  const selected = (...ids: number[]) => {
    const selectedRows = screen.getByRole('grid').querySelectorAll('[role=row][aria-selected=true]');
    expect(Array.from(selectedRows, (r) => r.querySelector('.hash')?.textContent)).toEqual(
      ids.map((i) => hash(i).slice(0, 8)),
    );
    expect(store!.selectedRows().map((r) => r.h)).toEqual(ids.map(hash));
    expect(callsOf('action')).toHaveLength(0);
  };

  it('retains the anchor commit across sorting, then Shift-selects visible rows 2–4', async () => {
    await show();
    select('side');
    const sorted = [1, 3, 4, 5, 0, 2].map((i) => rows[i]);
    reply('setOptions', { total: sorted.length, done: true, gen: 2 });
    reply('rows', { start: 0, total: sorted.length, done: true, gen: 2, rows: sorted } satisfies RowsResult);
    fireEvent.click(chip('Graph Options'));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Topologically' }));
    });
    expect(paramsOf('setOptions')).toMatchObject({ options: { sort: 'topo' } });
    await waitFor(() => selected(4));
    await act(async () => {
      fireEvent.mouseDown(screen.getByText('older'), { shiftKey: true });
    });
    await waitFor(() => selected(4, 2, 3));
  });

  it('limits Cmd+A to the focused table, including both roots in display order', async () => {
    await show();
    select('newer');
    const cmdA = () => {
      fireEvent.keyDown(document.activeElement!, { key: 'a', metaKey: true });
    };
    searchInput().focus();
    cmdA();
    selected(2);
    screen.getByRole('grid').focus();
    await act(async () => {
      cmdA();
    });
    selected(0, 1, 5, 4, 2, 3);
  });

  it.each(['Cmd+A', 'Shift+End'])('joins an in-flight page to select the complete range via %s', async (shortcut) => {
    const next = deferred<RowsResult>();
    const page = Array.from({ length: 200 }, (_, i) => row(i, 'row-' + i, []));
    await show(page, next.promise);
    const loading = store!.ensureRows(200, 201);
    const keys = shortcut === 'Cmd+A' ? { key: 'a', metaKey: true } : { key: 'End', shiftKey: true };
    fireEvent.keyDown(screen.getByRole('grid'), keys);
    const end = row(200, 'last', []);
    await act(async () => {
      next.resolve({ start: 200, total: 201, done: true, gen: 1, rows: [end] });
      await loading;
    });
    expect(callsOf('rows')).toHaveLength(2);
    await waitFor(() => expect(store!.selectedRows().map((r) => r.h)).toEqual([...page, end].map((r) => r.h)));
    expect(callsOf('action')).toHaveLength(0);
  });

  it.each(['complete', 'more pages', 'hidden'])(
    'does not publish a stale Cmd+A result when the pending page returns: %s',
    async (scenario) => {
      const next = deferred<RowsResult>();
      const page = Array.from({ length: 200 }, (_, i) => row(i, 'row-' + i, []));
      const onError = await show(page, next.promise);
      const load = vi.spyOn(store!, 'ensureRows');
      fireEvent.keyDown(screen.getByRole('grid'), { key: 'a', metaKey: true });
      expect(paramsOf('rows')).toMatchObject({ start: 200 });
      if (scenario === 'hidden') {
        store!.setActive(false);
        store!.setActive(true);
      }
      const total = scenario === 'complete' ? 202 : scenario === 'hidden' ? 201 : 401;
      const extra = Array.from({ length: Math.min(200, total - 200) }, (_, i) => row(i + 200, 'later', []));
      await act(async () => {
        next.resolve({ start: 200, total, done: true, gen: 1, rows: extra });
        await load.mock.results[0].value;
      });
      expect(store!.total).toBe(total);
      if (scenario === 'complete')
        expect(store!.selectedRows().map((r) => r.h)).toEqual([...page, ...extra].map((r) => r.h));
      else selected(0);
      if (scenario === 'more pages')
        expect(onError).toHaveBeenCalledExactlyOnceWith(new Error('Log changed. Select all again.'));
      else expect(onError).not.toHaveBeenCalled();
      expect(callsOf('rows')).toHaveLength(2);
      expect(callsOf('action')).toHaveLength(0);
    },
  );

  it.each(['ArrowRight', 'Cmd+A'])('ignores a late page for %s after a new selection', async (shortcut) => {
    const next = deferred<RowsResult>();
    const page = [rows[1], rows[0], ...Array.from({ length: 198 }, (_, i) => row(i + 6, 'filler', []))];
    await show(page, next.promise);
    select('tip');
    const load = vi.spyOn(store!, 'ensureRows');
    if (shortcut === 'ArrowRight') key('ArrowRight');
    else fireEvent.keyDown(screen.getByRole('grid'), { key: 'a', metaKey: true });
    expect(paramsOf('rows')).toMatchObject({ start: 200 });
    select('active');
    await act(async () => {
      next.resolve({ start: 200, total: 201, done: true, gen: 1, rows: [rows[4]] });
      await load.mock.results[0].value;
    });
    expect(store!.indexOfHash(hash(2))).toBe(200);
    selected(0);
  });

  it('follows visible neighbours up/down, clamping at both ends', async () => {
    await show();
    select('active');
    key('ArrowUp');
    selected(0);
    key('ArrowDown');
    selected(1);
    key('ArrowDown');
    selected(5);
    key('ArrowUp');
    selected(1);
    select('older');
    key('ArrowDown');
    selected(3);
  });

  it('uses the first parent and actual child, not an adjacent row or another clone', async () => {
    await show();
    select('tip');
    key('ArrowLeft');
    selected(1);
    key('ArrowRight');
    selected(2);
    key('ArrowLeft');
    selected(1);
    select('side');
    key('ArrowLeft');
    selected(1);
    select('older');
    key('ArrowRight');
    selected(3);
    select('other');
    key('ArrowRight');
    selected(5);
  });

  it.each([
    { direction: 'Child', source: 'newer', from: 2, to: 1 },
    { direction: 'Parent', source: 'tip', from: 1, to: 2 },
  ])(
    'navigates to the $direction of the menu row even if the keyboard lead moves',
    async ({ direction, source, from, to }) => {
      await show();
      select(source);
      const item = await menuItem(source, new RegExp('^Go to ' + direction + ' Commit'));
      expect(paramsOf('context')).toEqual({ hashes: [hash(from)] });
      key('Home');
      selected(0);
      fireEvent.click(item);
      selected(to);
    },
  );

  it.each(['Enter', 'F4', 'Cmd+D'])(
    'opens exactly the selected revision via %s only when the table has focus',
    async (shortcut) => {
      await show();
      select('newer');
      const key = shortcut === 'Cmd+D' ? { key: 'd', metaKey: true } : { key: shortcut };
      searchInput().focus();
      fireEvent.keyDown(document.activeElement!, key);
      expect(callsOf('action')).toHaveLength(0);
      screen.getByRole('grid').focus();
      fireEvent.keyDown(document.activeElement!, key);
      expectDiff('showDiff', [hash(2)]);
    },
  );

  it.each(['refs/heads/origin/topic', 'refs/remotes/origin/topic', 'revision'])(
    'pins checkout %s to the exact menu row and branch state',
    async (choice) => {
      await show();
      select('newer');
      const name = 'origin/topic';
      const refs = [
        { root, type: 'local', hash: hash(2), name, fullName: 'refs/heads/origin/topic' },
        { root, type: 'remote', hash: hash(2), name, fullName: 'refs/remotes/origin/topic', remote: 'origin' },
        { root: '/repo', type: 'local', hash: hash(2), name: 'foreign', fullName: 'refs/heads/foreign' },
        { root, type: 'local', hash: hash(1), name: 'moved', fullName: 'refs/heads/moved' },
      ];
      reply('context', { refs, inHead: true, operation: 'none' });
      fireEvent.click(await menuItem('newer', 'Checkout'));
      expect(screen.queryByRole('menuitem', { name: 'foreign' })).toBeNull();
      expect(screen.queryByRole('menuitem', { name: 'moved' })).toBeNull();
      const revision = choice === 'revision';
      const item = screen.getByRole('menuitem', { name: revision ? /^Revision '/ : choice });
      key('Home');
      selected(0);
      fireEvent.click(item);
      expect(paramsOf('action')).toEqual({
        command: 'commit',
        args: {
          id: revision ? 'checkoutRevision' : 'checkoutBranch',
          root,
          hashes: [hash(2)],
          expectedHead: hash(1),
          expectedBranch: 'main',
          ...(revision ? {} : { arg: choice }),
        },
      });
    },
  );

  it('reports a stale direct checkout instead of silently falling back to the active repo', async () => {
    const onError = await show();
    select('older');
    const error = new Error('The checked-out branch changed.');
    reply('action', () => Promise.reject(error));
    const item = await menuItem('older', /^Checkout Revision '/);
    key('Home');
    fireEvent.click(item);
    expect(paramsOf('action')).toEqual({
      command: 'commit',
      args: {
        id: 'checkoutRevision',
        root,
        hashes: [hash(3)],
        expectedHead: hash(1),
        expectedBranch: 'main',
      },
    });
    await waitFor(() => expect(onError).toHaveBeenCalledExactlyOnceWith(error));
  });

  it.each([
    ['Reset Current Branch to Here…', 'reset'],
    ['New Branch…', 'newBranch'],
  ])('pins %s to the non-HEAD row that opened the dialog', async (name, id) => {
    await show();
    select('older');
    const item = await menuItem('older', name);
    key('Home');
    selected(0);
    fireEvent.click(item);
    expect(paramsOf('action')).toEqual({
      command: 'commit',
      args: {
        id,
        root,
        hashes: [hash(3)],
        expectedHead: hash(1),
        expectedBranch: 'main',
      },
    });
    expect(callsOf('action')).toHaveLength(1);
  });

  it.each(['Compare Versions', 'Compare with Local'])(
    'pins %s to the original menu selection and root',
    async (name) => {
      await show();
      const pair = name === 'Compare Versions';
      select('older');
      if (pair) select('newer', true);
      const item = await menuItem('older', name);
      const hashes = pair ? [hash(2), hash(3)] : [hash(3)];
      expect(paramsOf('context')).toEqual({ hashes });
      // Keyboard navigation while the popup is open must not retarget the command.
      fireEvent.keyDown(screen.getByRole('grid'), { key: 'Home' });
      expect(screen.getByText('active').closest('[role=row]')?.getAttribute('aria-selected')).toBe('true');
      fireEvent.click(item);
      expectDiff(pair ? 'compareVersions' : 'compareWithLocal', hashes);
    },
  );

  it('surfaces an unchanged comparison rather than opening an arbitrary file', async () => {
    const onError = await show();
    const error = new Error('No changes to compare');
    reply('action', () => Promise.reject(error));
    select('newer');
    fireEvent.click(await menuItem('newer', 'Compare with Local'));
    await waitFor(() => expect(onError).toHaveBeenCalledExactlyOnceWith(error));
    expectDiff('compareWithLocal', [hash(2)]);
  });

  it.each([{ subjects: ['older'] }, { subjects: ['older', 'newer', 'tip'] }, { subjects: ['older', 'active'] }])(
    'refuses Compare Versions outside a same-repository pair ($subjects)',
    async ({ subjects }) => {
      const onError = await show();
      subjects.forEach((subject, i) => select(subject, i > 0));
      const item = await menuItem('older', /^Compare Versions/);
      expect(item.getAttribute('aria-disabled')).toBe('true');
      fireEvent.click(item);
      if (subjects.length === 2) {
        expect(item.textContent).toContain('Select commits from one repository');
        closePopup();
        fireEvent.keyDown(screen.getByRole('grid'), { key: 'Enter' });
        expect(onError).toHaveBeenCalledWith(new Error('Select commits from one repository'));
      }
      expect(callsOf('action')).toHaveLength(0);
    },
  );
});
