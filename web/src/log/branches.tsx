// Left Branches panel of the log tab (BranchesDashboardTreeComponent): HEAD / Local / Remote /
// Tags, Favorites stars, Group by Directory / Repository, Show My Branches, single-click filter
// or navigate, with the full ref context menu. One instance per <LogTabView>.

import { useEffect, useMemo, useState } from 'preact/hooks';
import type { Ref } from '../types/bindings';
import { ActionButton, Toolbar, Tree, type TreeNode } from '../lib/components';
import { Icon } from '../lib/icons';
import { isMac } from '../lib/keys';
import { t } from '../lib/l10n';
import { anchorAt, type MenuEntry, showMenu } from '../lib/menu';
import {
  compareRef,
  type MergedRef,
  refActions,
  newBranchFrom,
  selectedDelete,
  selectedUpdate,
  sendBranchAction,
} from './menus';
import { compareRefNames, RefIcon } from './refs';
import { useLogStoreSlice } from './store';
import './logInspector.css';

type Node = TreeNode<{ ref?: MergedRef; group?: string; remote?: string; root?: string }>;

function groupByDirectory(
  refs: Ref[],
  prefix: string,
  nameOf: (r: Ref) => string,
  makeLeaf: (r: Ref, label: string) => Node,
  enabled: boolean,
): Node[] {
  if (!enabled) return refs.map((r) => makeLeaf(r, nameOf(r)));
  interface Dir {
    dirs: Map<string, Dir>;
    leaves: { r: Ref; label: string }[];
  }
  const root: Dir = { dirs: new Map(), leaves: [] };
  for (const r of refs) {
    const parts = nameOf(r).split('/');
    let d = root;
    for (const p of parts.slice(0, -1)) {
      let n = d.dirs.get(p);
      if (!n) d.dirs.set(p, (n = { dirs: new Map(), leaves: [] }));
      d = n;
    }
    d.leaves.push({ r, label: parts[parts.length - 1] });
  }
  const toNodes = (d: Dir, path: string): Node[] => [
    ...[...d.dirs.entries()]
      .sort((a, b) => compareRefNames(a[0], b[0]))
      .map(([name, sub]) => ({
        key: `${prefix}/${path}${name}`,
        label: name,
        text: name,
        icon: 'nodes/folder',
        children: toNodes(sub, `${path}${name}/`),
        data: { group: `${path}${name}` },
      })),
    ...d.leaves.map((l) => makeLeaf(l.r, l.label)),
  ];
  return toNodes(root, '');
}

function branchSort(a: Ref, b: Ref) {
  if (!!a.current !== !!b.current) return a.current ? -1 : 1;
  if (!!a.favorite !== !!b.favorite) return a.favorite ? -1 : 1;
  return compareRefNames(a.name, b.name);
}

/**
 * Without Group by Repository, refs with the same name in several repositories become one row whose actions run in
 * all of them (IntelliJ's multi-root branches tree). It is current / a favorite only when it is so everywhere.
 */
export function mergeByName(refs: Ref[]): MergedRef[] {
  const byName = new Map<string, Ref[]>();
  for (const r of refs) byName.set(r.fullName, [...(byName.get(r.fullName) ?? []), r]);
  return [...byName.values()].map((all) => {
    const sum = (k: 'ahead' | 'behind') => all.reduce((n, r) => n + (r[k] ?? 0), 0) || undefined;
    const upstreams = new Set(all.map((r) => r.upstream));
    return {
      ...all[0],
      current: all.every((r) => r.current),
      favorite: all.every((r) => r.favorite),
      ahead: sum('ahead'),
      behind: sum('behind'),
      upstream: upstreams.size === 1 ? all[0].upstream : undefined,
      all,
    };
  });
}

/** Refs as one list per row: a merged ref expands to the refs of its repositories. */
function expand(refs: MergedRef[]): Ref[] {
  return refs.flatMap((r) => r.all ?? [r]);
}

/** Branches pane of the Git log (BranchesDashboardTreeComponent). */
export function BranchesPanel({ onHide }: { onHide: () => void }) {
  const s = useLogStoreSlice(['refs', 'settings', 'filters']);
  const [search, setSearch] = useState('');
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(s.persisted<string[]>('branchesExpanded', ['local', 'remote', 'head'])),
  );
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const settings = s.settings;
  const current = s.currentBranch;

  const nodes = useMemo(() => {
    const q = search.toLowerCase();
    const match = (r: Ref) => !q || r.name.toLowerCase().includes(q);
    const byRepo = s.init.multi && settings.branchesGroupByRepository;
    const merged = s.init.multi && !settings.branchesGroupByRepository;
    const byDirectory = settings.branchesGroupByDirectory && !byRepo;
    const repoName = (root?: string) => s.repos.find((x) => x.root === root)?.name ?? root ?? '';
    const leaf = (r: MergedRef, label: string): Node => {
      const kinds = r.current
        ? (['head'] as const)
        : r.type === 'remote'
          ? (['remote'] as const)
          : r.type === 'tag'
            ? (['tag'] as const)
            : (['local'] as const);
      const repoNames = merged ? (r.all ?? [r]).map((x) => repoName(x.root ?? undefined)).join(', ') : undefined;
      return {
        // A branch recreated or advanced while selected must be explicitly reselected.
        key: JSON.stringify(['ref', merged ? '*' : r.root, r.fullName, r.type === 'local' ? r.hash : null]),
        label,
        text: r.name,
        prefix:
          r.type === 'tag' ? (
            <Icon name="nodes/tag" />
          ) : (
            <span
              class="log-star"
              data-tip={r.favorite ? t('Remove from Favorites') : t('Add to Favorites')}
              onClick={(e) => {
                e.stopPropagation();
                sendBranchAction(s, 'toggleFavorite', r);
              }}
            >
              {r.favorite ? <Icon name="nodes/star" /> : <RefIcon kinds={[...kinds]} />}
            </span>
          ),
        hint: (
          <>
            {r.current && <span class="log-inspector-current-branch">{t('Current Branch')}</span>}
            {r.ahead || r.behind ? (
              <span class="ab-counts">
                {r.behind ? <span data-tip={t('{0} incoming commits', r.behind)}>↓{r.behind}</span> : null}
                {r.ahead ? <span data-tip={t('{0} outgoing commits', r.ahead)}>↑{r.ahead}</span> : null}
              </span>
            ) : null}
            {repoNames ? (
              <span class="ui-secondary" style={{ marginLeft: '6px' }}>
                ({repoNames})
              </span>
            ) : (
              r.upstream && (
                <span class="ui-secondary" style={{ marginLeft: '6px' }}>
                  {r.upstream}
                </span>
              )
            )}
          </>
        ),
        bold: r.current ?? undefined,
        data: { ref: r },
        tip: [r.upstream ? `${r.name} → ${r.upstream}` : r.name, repoNames].filter(Boolean).join('\n'),
      };
    };
    // Show My Branches: only local branches whose exclusive commits are all mine.
    const mine = (r: Ref) =>
      !settings.showMyBranches || s.myBranches?.has(s.init.multi ? `${r.root}\0${r.fullName}` : r.fullName);
    const list = (refs: Ref[]): MergedRef[] => (merged ? mergeByName(refs) : refs);
    const locals = list(s.refs.filter((r) => r.type === 'local' && match(r) && mine(r))).sort(branchSort);
    const remotes = settings.showMyBranches
      ? []
      : list(s.refs.filter((r) => r.type === 'remote' && match(r))).sort(branchSort);
    const tags = settings.showMyBranches
      ? []
      : list(s.refs.filter((r) => r.type === 'tag' && match(r))).sort((a, b) => compareRefNames(a.name, b.name));
    // Group by Repository: an extra level with one node per repository under Local / Remote / Tags.
    const perRepo = (refs: Ref[], prefix: string, build: (list: Ref[], key: string) => Node[]): Node[] =>
      byRepo
        ? s.repos
            .filter((repo) => refs.some((r) => r.root === repo.root))
            .map((repo) => ({
              key: `${prefix}@${repo.root}`,
              label: repo.name,
              text: repo.name,
              icon: 'nodes/folder',
              tip: repo.root,
              data: { group: `${prefix}@${repo.root}`, root: repo.root },
              children: build(
                refs.filter((r) => r.root === repo.root),
                `${prefix}@${repo.root}`,
              ),
            }))
        : build(refs, prefix);
    const out: Node[] = [];
    const headLabel = current
      ? t('HEAD (Current Branch)')
      : t('HEAD (detached at {0})', s.head.hash?.slice(0, 8) ?? '');
    if (!q || 'head'.includes(q))
      out.push({ key: 'head', label: headLabel, text: 'HEAD', prefix: <RefIcon kinds={['head']} />, data: {} });
    out.push({
      key: 'local',
      label: t('Local'),
      text: t('Local'),
      icon: 'nodes/folder',
      children: perRepo(locals, 'local', (list, key) => groupByDirectory(list, key, (r) => r.name, leaf, byDirectory)),
      data: { group: 'local' },
    });
    const remoteNodes = (list: Ref[], key: string): Node[] => {
      const byRemote = new Map<string, MergedRef[]>();
      for (const r of list) byRemote.set(r.remote ?? '', [...(byRemote.get(r.remote ?? '') ?? []), r]);
      return [...byRemote.entries()].map(([remote, refs]) => {
        // A merged group may span repositories even when each branch is unique.
        const roots = new Set(refs.flatMap((r) => (r.all ?? [r]).map((x) => (s.init.multi ? x.root : s.root))));
        const root = roots.size === 1 ? ([...roots][0] ?? undefined) : undefined;
        return {
          key: `${key}/${remote}`,
          label: remote,
          text: remote,
          icon: 'nodes/folder',
          data: { group: remote, remote, root },
          children: groupByDirectory(
            refs,
            `${key}/${remote}`,
            (r) => r.name.slice(remote.length + 1),
            leaf,
            byDirectory,
          ),
        };
      });
    };
    if (remotes.length || (!q && !settings.showMyBranches && s.refs.some((r) => r.type === 'remote')))
      out.push({
        key: 'remote',
        label: t('Remote'),
        text: t('Remote'),
        icon: 'nodes/folder',
        data: { group: 'remote' },
        children: perRepo(remotes, 'remote', remoteNodes),
      });
    if (settings.branchesShowTags && !settings.showMyBranches)
      out.push({
        key: 'tags',
        label: t('Tags'),
        text: t('Tags'),
        icon: 'nodes/folder',
        data: { group: 'tags' },
        children: perRepo(tags, 'tags', (list) => list.map((x) => leaf(x, x.name))),
      });
    return out;
  }, [
    s.refs,
    search,
    settings.branchesGroupByDirectory,
    settings.branchesGroupByRepository,
    settings.branchesShowTags,
    settings.showMyBranches,
    s.myBranches,
    current,
    s.head.hash,
    s.repos,
  ]);

  useEffect(() => {
    if (settings.showMyBranches) void s.loadMyBranches();
  }, [settings.showMyBranches]);

  const effectiveExpanded = useMemo(() => {
    if (!search) return expanded;
    const all = new Set<string>();
    const walk = (ns: Node[]) => ns.forEach((n) => n.children && (all.add(n.key), walk(n.children)));
    walk(nodes);
    return all;
  }, [search, expanded, nodes]);

  // Match Tree's keyboard and context actions: a collapsed ref can keep its
  // selection for re-expansion, but it must not be a toolbar target while hidden.
  const selectedRows: Node[] = [];
  const collectSelection = (ns: Node[]) => {
    for (const n of ns) {
      if (selection.has(n.key)) selectedRows.push(n);
      if (n.children && effectiveExpanded.has(n.key)) collectSelection(n.children);
    }
  };
  if (selection.size) collectSelection(nodes);

  const filterBy = (...targets: Node[]) => {
    const refs: Ref[] = [];
    const collect = (node: Node) => {
      const ref = node.data?.ref;
      if (ref) refs.push(...(ref.all ?? [ref]));
      else node.children?.forEach(collect);
    };
    targets.forEach(collect);
    const branches = [...new Set(refs.map((r) => r.fullName))];
    const withHead = targets.some((n) => n.key === 'head');
    if (withHead) branches.push('HEAD');
    if (!branches.length) return;
    if (!s.init.multi || !refs.length) return void s.setFilters({ ...s.filters, branches });

    // The filter DTO is roots × branches. Never add a same-named ref from an
    // unselected repository when that product cannot express the chosen rows.
    const roots = new Set<string>();
    const chosen = new Set<string>();
    for (const r of refs) {
      if (!r.root || !s.repos.some((repo) => repo.root === r.root))
        return s.cb.onError?.(new Error(t('Select branches from one repository')));
      roots.add(r.root);
      chosen.add(r.root + '\0' + r.fullName);
    }
    // HEAD alone is the existing per-root filter. In a mixed selection the
    // pane's singleton names the primary head, never the other branch's HEAD.
    if (withHead) {
      roots.add(s.root);
      chosen.add(s.root + '\0HEAD');
    }
    if (chosen.size !== roots.size * branches.length) {
      return s.cb.onError?.(new Error(t('Select branches from one repository')));
    }
    void s.setFilters({ ...s.filters, branches, roots: [...roots] });
  };

  const navigate = async (n: Node) => {
    const ref = n.data?.ref;
    if (ref?.all && ref.all.length > 1)
      return s.cb.onError?.(new Error(t('Group by repository to navigate to a single branch head.')));
    const head = n.key === 'head';
    const hash = head ? s.head.hash : ref?.hash;
    if (!hash) return;
    const root = head || !s.init.multi ? s.root : ref?.root;
    const stale = s.selectionGuard();
    let index = s.indexOfHash(hash);
    if (index < 0) {
      const hit = await s.findCommit(hash, head ? 'HEAD' : ref?.name).catch(() => undefined);
      if (stale()) return;
      if (hit?.hash === hash) {
        index = hit.index;
        await s.ensureRows(index, index + 1);
        if (stale()) return;
      }
    }
    const row = s.rows.get(index);
    if (!row || row.h !== hash || !root || (s.init.multi && s.repoOf(row)?.root !== root)) {
      return s.cb.onError?.(new Error(t('Branch head is not visible in this repository.')));
    }
    await s.selectIndex(index, { hash });
  };

  const byRepository = s.init.multi && settings.branchesGroupByRepository;
  const settingsMenu = (): MenuEntry[] => [
    { separator: true, label: t('On Single Click') },
    {
      label: t('Update Branch Filter'),
      checked: settings.branchesSingleClickFilter,
      action: () => s.updateSettings({ branchesSingleClickFilter: true, branchesSingleClickNavigate: false }),
    },
    {
      label: t('Navigate Log to Branch Head'),
      checked: settings.branchesSingleClickNavigate,
      action: () => s.updateSettings({ branchesSingleClickNavigate: true, branchesSingleClickFilter: false }),
    },
    { separator: true },
    // Group by Directory and Group by Repository exclude each other: turning one on turns the other off.
    {
      label: t('Group by Directory'),
      icon: 'actions/groupByPackage',
      checked: settings.branchesGroupByDirectory && !byRepository,
      action: () =>
        s.updateSettings(
          byRepository
            ? { branchesGroupByDirectory: true, branchesGroupByRepository: false }
            : { branchesGroupByDirectory: !settings.branchesGroupByDirectory },
        ),
    },
    {
      label: t('Group by Repository'),
      checked: byRepository,
      disabled: !s.init.multi,
      action: () =>
        s.updateSettings(
          byRepository
            ? { branchesGroupByRepository: false }
            : { branchesGroupByRepository: true, branchesGroupByDirectory: false },
        ),
    },
    {
      label: t('Show Tags'),
      checked: settings.branchesShowTags,
      action: () => s.updateSettings({ branchesShowTags: !settings.branchesShowTags }),
    },
  ];

  const rowRefs = selectedRows.flatMap((n) => n.data?.ref ?? []);
  const navTarget =
    selectedRows.length === 1 && (selectedRows[0].data?.ref || selectedRows[0].key === 'head')
      ? selectedRows[0]
      : undefined;
  const sel = expand(rowRefs);
  const update = selectedUpdate(s, sel);
  const remove = selectedDelete(
    s,
    selectedRows.map((n) => n.data?.ref),
    true,
  );
  const one = rowRefs.length === 1 ? rowRefs[0] : undefined;
  const comparison = compareRef(s, one);
  const create = newBranchFrom(s, one);
  return (
    <div class="branches-panel">
      <Toolbar vertical class="branches-toolbar">
        <ActionButton icon="general/chevronLeft" tip={t('Hide Git Branches')} onClick={onHide} />
        <span class="toolbar-separator" style={{ width: '18px', height: '1px', margin: '4px 0' }} />
        <ActionButton
          icon="general/add"
          tip={t('New Branch')}
          shortcut="Ctrl+Alt+N"
          disabled={create.disabled || (selection.size > 0 && !navTarget)}
          onClick={create.action}
        />
        <ActionButton icon="vcs/update" tip={t('Update Selected')} disabled={update.disabled} onClick={update.action} />
        <ActionButton
          icon="general/delete"
          tip={selectedRows.length > 1 ? t('Delete Branches') : t('Delete Branch')}
          disabled={remove.disabled}
          onClick={remove.action}
        />
        <ActionButton
          icon="vcs/diff"
          tip={t('Compare with Current')}
          shortcut="Ctrl+D"
          disabled={comparison.disabled || !!one?.current}
          onClick={comparison.action}
        />
        <ActionButton
          icon="general/search"
          tip={t('Show My Branches')}
          toggled={settings.showMyBranches}
          onClick={() => {
            s.updateSettings({ showMyBranches: !settings.showMyBranches });
          }}
        />
        <ActionButton
          icon="vcs/fetch"
          tip={t('Fetch')}
          onClick={() =>
            (s.init.multi ? s.repos : [{ root: s.root }]).forEach((r) =>
              s.sendCommand('ideagittool.fetch', { root: r.root }),
            )
          }
        />
        <ActionButton
          icon="nodes/star"
          tip={t('Mark/Unmark As Favorite')}
          disabled={!sel.length || sel.some((r) => r.type === 'tag')}
          onClick={() => rowRefs.forEach((r) => sendBranchAction(s, 'toggleFavorite', r))}
        />
        <ActionButton
          icon="general/locate"
          tip={t('Navigate Log to Selected Branch Head')}
          disabled={!navTarget}
          onClick={() => navTarget && navigate(navTarget)}
        />
        <span class="toolbar-separator" style={{ width: '18px', height: '1px', margin: '4px 0' }} />
        <ActionButton icon="general/settings" tip={t('Branches Pane Settings')} menu={settingsMenu} />
        <ActionButton
          icon="general/expandAll"
          tip={t('Expand All')}
          onClick={() => {
            const all = new Set<string>();
            const walk = (ns: Node[]) => ns.forEach((n) => n.children && (all.add(n.key), walk(n.children)));
            walk(nodes);
            setExpanded(all);
          }}
        />
        <ActionButton icon="general/collapseAll" tip={t('Collapse All')} onClick={() => setExpanded(new Set())} />
      </Toolbar>
      <div class="branches-body">
        <div class="branches-search">
          <div class="search-field">
            <Icon name="general/search" />
            <input
              placeholder={t('Search')}
              value={search}
              onInput={(e) => setSearch((e.currentTarget as HTMLInputElement).value)}
              onKeyDown={(e) => e.key === 'Escape' && setSearch('')}
            />
          </div>
        </div>
        <Tree<{ ref?: MergedRef; group?: string; remote?: string; root?: string }>
          nodes={nodes}
          expanded={effectiveExpanded}
          onExpandedChange={(e) => {
            setExpanded(e);
            s.persist('branchesExpanded', [...e]);
          }}
          selection={selection}
          onSelectionChange={(sel2, lead) => {
            setSelection(sel2);
            if (lead && sel2.size === 1 && sel2.has(lead.key)) {
              if (settings.branchesSingleClickFilter) filterBy(lead);
              else if (settings.branchesSingleClickNavigate) navigate(lead);
            }
          }}
          onOpen={(n) => filterBy(n)}
          onKeyDown={(e, selected) => {
            if (
              selected.length !== 1 ||
              e.defaultPrevented ||
              e.isComposing ||
              e.keyCode === 229 ||
              e.repeat ||
              e.ctrlKey ||
              e.metaKey ||
              e.altKey ||
              e.shiftKey
            )
              return;
            const r = selected[0]?.data?.ref;
            if ((e.key === 'Delete' || (isMac && e.key === 'Backspace')) && r) {
              remove.action();
              return true;
            }
            if (e.key === 'F2' && r?.type === 'local') {
              sendBranchAction(s, 'rename', r);
              return true;
            }
          }}
          onContextMenu={(e, selected) => {
            const r = selected[0]?.data?.ref;
            if (r && selected.length === 1) {
              showMenu(
                [
                  { label: t('Update Branch Filter'), action: () => filterBy(selected[0]) },
                  {
                    label: t('Navigate Log to Branch Head'),
                    icon: 'general/locate',
                    action: () => navigate(selected[0]),
                  },
                  { separator: true },
                  ...refActions(s, r, current),
                ],
                anchorAt(e),
              );
            } else if (selected.length > 1) {
              const refs = expand(selected.map((n) => n.data?.ref).filter((x): x is MergedRef => !!x));
              // Do not flatten a merged row, drop a group or borrow a sibling's HEAD.
              // Capture the exact revisions; a tag and branch may share their short name.
              const endpoints = selected.map((node) => {
                if (node.key === 'head') return { root: s.root, hash: s.head.hash };
                const ref = node.data?.ref;
                if (!ref || (ref.all && ref.all.length !== 1)) return;
                return { root: s.init.multi ? ref.root : s.root, hash: ref.hash };
              });
              if (selected[0].key === 'head') endpoints.reverse();
              const [left, right] = endpoints;
              const pair =
                endpoints.length === 2 && left?.root && left.hash && right?.hash && left.root === right.root
                  ? { root: left.root, ref: left.hash, with: right.hash }
                  : undefined;
              showMenu(
                [
                  { label: t('Update Branch Filter'), action: () => filterBy(...selected) },
                  { separator: true },
                  {
                    label: t('Compare Branches'),
                    disabled: !pair,
                    action: () => pair && s.sendCommand('ideagittool.compareRefs', pair),
                  },
                  { label: t('Show Files Diff'), disabled: true, hint: t('Not supported') },
                  { label: t('Update Selected'), icon: 'vcs/update', ...selectedUpdate(s, refs) },
                  {
                    label: t('Delete Branches'),
                    icon: 'general/delete',
                    ...selectedDelete(
                      s,
                      selected.map((n) => n.data?.ref),
                    ),
                  },
                ],
                anchorAt(e),
              );
            } else if (selected[0]?.data?.remote) {
              const { root, remote } = selected[0].data;
              const manage = () => root && s.sendCommand('ideagittool.remotes', { root, remote });
              showMenu(
                [
                  { label: t('Update Branch Filter'), action: () => filterBy(selected[0]) },
                  { separator: true },
                  { label: t('Manage Remotes…'), disabled: !root, action: manage },
                  {
                    label: t('Edit Remote…'),
                    disabled: !root,
                    action: () => root && s.sendCommand('ideagittool.remotes', { root, remote, edit: true }),
                  },
                  // Only reveal the target; removal still requires using the manager.
                  { label: t('Remove Remote'), disabled: !root, action: manage },
                ],
                anchorAt(e),
              );
            } else if (
              selected[0]?.key === 'remote' ||
              (selected[0]?.data?.root && selected[0].key === `remote@${selected[0].data.root}`)
            ) {
              const root = selected[0].data?.root ?? s.root;
              showMenu(
                [{ label: t('Manage Remotes…'), action: () => s.sendCommand('ideagittool.remotes', { root }) }],
                anchorAt(e),
              );
            } else if (selected[0]?.key === 'head') {
              showMenu(
                [
                  { label: t('Update Branch Filter'), action: () => filterBy(selected[0]) },
                  { label: t('New Branch…'), ...newBranchFrom(s) },
                ],
                anchorAt(e),
              );
            }
          }}
        />
      </div>
    </div>
  );
}
