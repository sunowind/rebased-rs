// <BranchesPopupContent /> — IntelliJ's Git branches popup (GitBranchesTreePopup) as an embeddable
// component: it is the body of the shell's floating <BranchesPopup /> (P3-C) and can also be mounted
// in any other container. Search field with Fetch and settings, top actions (Update Project / Commit /
// Push / Ongoing Operation / New Branch / Checkout Tag or Revision), then Recent / Local / Remote /
// Tags sections with favorites, ahead/behind, `›` action submenus, double-click checkout and the
// multi-repository synchronous branch control.
// Migrated from vendor vs-idea-gittool src/webview/commit/branchesTab.tsx (P2-C): the state comes
// from the routed `branches` scope (`ready` / `state` event) instead of the old `branches.*`
// methods inside the commit webview scope, and the focus handling is a plain mount-time focus
// (no VS Code webview frame workaround). Ref action ids are plain (`checkout` / `delete`), resolved
// by the backend from the RefAddress (type: local / remote / tag).

import type { ComponentChildren } from 'preact';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { ActionButton } from '../lib/components';
import { Icon } from '../lib/icons';
import { isMac, formatShortcut } from '../lib/keys';
import { t } from '../lib/l10n';
import { type Anchor, type MenuEntry, showMenu } from '../lib/menu';
import { commands, events, fire, listenEvent, persist, persisted } from '../lib/rpc';
import type { ActionItem, BranchRef, BranchesRepo, BranchesState, RefAddress } from '../types/bindings';
import { type BranchRow, buildBranchRows } from './branchesTree';
import './commit.css';

const ROW = 24;
const SEP = 9;
const INDENT = 18;
/** `.branches-list` padding-top; scroll offsets of the rows are shifted by it. */
const PAD_TOP = 6;

function rowHeight(r: BranchRow) {
  return r.kind === 'separator' ? SEP : ROW;
}

function Highlighted({ text, match }: { text: string; match?: number[] }) {
  if (!match || match.length === 0) return <>{text}</>;
  const set = new Set(match);
  const out: ComponentChildren[] = [];
  let run = '';
  let inMatch = false;
  const flush = () => {
    if (!run) return;
    out.push(inMatch ? <span class="match">{run}</span> : run);
    run = '';
  };
  for (let i = 0; i < text.length; i++) {
    const m = set.has(i);
    if (m !== inMatch) {
      flush();
      inMatch = m;
    }
    run += text[i];
  }
  flush();
  return <>{out}</>;
}

/** Section titles and empty-list texts of buildBranchRows, translated for display. */
const ROW_LABELS: Record<string, string> = {
  Recent: t('Recent'),
  Local: t('Local'),
  Remote: t('Remote'),
  Tags: t('Tags'),
  'Nothing found': t('Nothing found'),
  'Branch not found': t('Branch not found'),
};

function refIcon(ref: BranchRef) {
  if (ref.type === 'tag') return 'nodes/tag';
  if (ref.current) return ref.favorite ? 'dvcs/currentBranchFavoriteLabel' : 'dvcs/currentBranchLabel';
  if (ref.favorite) return 'nodes/star';
  return 'general/vcs';
}

function address(r: Extract<BranchRow, { kind: 'branch' }>): RefAddress {
  return { root: r.root, name: r.ref.name, type: r.ref.type };
}

export interface BranchesPopupContentProps {
  /** Focus the search field once mounted (popup behavior; the default). */
  autoFocus?: boolean;
  /** Called when Escape is pressed with an empty query — the popup host closes itself. */
  onCloseRequest?: () => void;
  /** The shell can bind actions to the repository that opened the popup. */
  onRunTop?: (action: string) => void;
  root?: string;
  onOperation?: (repo: BranchesRepo, item: ActionItem) => void;
  onError?: (error: unknown) => void;
  /** Mounts a fixed-height popup body instead of a stretchable tab. Default: true. */
  popup?: boolean;
}

/**
 * IntelliJ's Git branches popup (GitBranchesTreePopup) as an embeddable component.
 */
export function BranchesPopupContent({
  autoFocus = true,
  onCloseRequest,
  onRunTop,
  root,
  onOperation,
  onError,
  popup = true,
}: BranchesPopupContentProps) {
  const [state, setState] = useState<BranchesState | undefined>();
  const [fetching, setFetching] = useState(false);
  const [query, setQuery] = useState('');
  const [expanded, setExpanded] = useState<Record<string, boolean>>(() => persisted('expanded', {}, 'branches'));
  const [selected, setSelected] = useState<BranchRow>();
  const [hover, setHover] = useState<string | undefined>();
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(400);
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const clickTimer = useRef<number | undefined>();
  const menuRequest = useRef(0);
  const cancelPendingMenu = () => {
    window.clearTimeout(clickTimer.current);
    menuRequest.current++;
  };
  const choose = (row: BranchRow | undefined) => {
    cancelPendingMenu();
    setSelected(row);
  };

  useEffect(() => {
    let refreshed = false;
    const offState = listenEvent(events.branchesStateEvent, (p) => {
      refreshed = true;
      setState(p.state);
    });
    commands.branchesReady().then(
      (initial) => {
        if (!refreshed) setState(initial);
      },
      () => undefined,
    );
    const offFetching = listenEvent(events.branchesFetchingEvent, (p) => setFetching(p.fetching));
    return () => {
      offState();
      offFetching();
    };
  }, []);
  // Focus the search field once when the popup opens and its content is mounted.
  const didAutoFocusRef = useRef(false);
  useEffect(() => {
    if (!autoFocus || state === undefined || didAutoFocusRef.current) return;
    if (searchRef.current) {
      didAutoFocusRef.current = true;
      searchRef.current.focus();
    }
  }, [autoFocus, state === undefined]);
  useLayoutEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setHeight(el.clientHeight));
    ro.observe(el);
    setHeight(el.clientHeight);
    return () => ro.disconnect();
  }, [state === undefined]);

  // Synchronous ref control doesn't turn operation actions into a workspace-wide command.
  const target = onOperation && state?.repos.find((repo) => repo.root === root);
  const rows = useMemo(() => {
    if (!state) return [];
    const top = [...state.top];
    top.splice(top.findIndex((item) => item.separator) + 1, 0, ...(target?.operationActions ?? []));
    return buildBranchRows({ ...state, top }, { query, expanded });
  }, [state, target, query, expanded]);
  // An in-flight action list belongs to this row snapshot and this popup only.
  useLayoutEffect(() => cancelPendingMenu, [rows]);
  const offsets = useMemo(() => {
    const out: number[] = [];
    let y = 0;
    for (const r of rows) {
      out.push(y);
      y += rowHeight(r);
    }
    out.push(y);
    return out;
  }, [rows]);
  const selectable = (r: BranchRow) => r.kind !== 'separator' && r.kind !== 'empty';
  const firstSelectable = (fromEnd = false) => {
    for (let i = 0; i < rows.length; i++) {
      const j = fromEnd ? rows.length - 1 - i : i;
      if (selectable(rows[j])) return j;
    }
    return -1;
  };

  // Searching selects the first branch (or action) that matches, like the popup; the "nothing found"
  // placeholder row is never selected.
  useEffect(() => {
    if (!query) return;
    const first = rows.find((r) => r.kind === 'branch') ?? rows.find((r) => selectable(r));
    choose(first && selectable(first) ? first : undefined);
    // A refresh is not a new search: never move selection to a namesake in another clone.
  }, [query]);

  // A refreshed operation with the same label may refer to a different rebase step.
  const index = rows.findIndex(
    (r) =>
      r.id === selected?.id &&
      (r.kind !== 'action' ||
        !target?.operationActions?.includes(r.item) ||
        (selected.kind === 'action' && r.item === selected.item)) &&
      (selected.kind !== 'branch' ||
        (r.kind === 'branch' && r.root === selected.root && r.ref.hash === selected.ref.hash)),
  );
  useLayoutEffect(() => {
    if (selected && index < 0) choose(undefined);
  }, [rows]);

  const scrollTo = (i: number) => {
    const el = listRef.current;
    if (!el || i < 0) return;
    // Offsets are content-relative; the list has a padding-top, so compare in scroll coordinates.
    const top = offsets[i] + PAD_TOP;
    const bottom = offsets[i + 1] + PAD_TOP;
    if (top < el.scrollTop) el.scrollTop = Math.max(0, top - PAD_TOP);
    else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
  };

  const select = (i: number) => {
    const r = rows[i];
    if (!r || !selectable(r)) return;
    choose(r);
    scrollTo(i);
  };

  const move = (dir: 1 | -1) => {
    if (!rows.length) return;
    let i = index < 0 ? (dir === 1 ? -1 : 0) : index;
    for (let n = 0; n < rows.length; n++) {
      i = (i + dir + rows.length) % rows.length;
      if (selectable(rows[i])) return select(i);
    }
  };

  const setOpen = (id: string, open: boolean) => {
    const next = { ...expanded, [id]: open };
    setExpanded(next);
    persist('expanded', next, 'branches');
  };

  const runAction = (item: ActionItem) => {
    if (!item.action) return;
    if (target?.operationActions?.includes(item)) onOperation?.(target, item);
    else if (onRunTop) onRunTop(item.action);
    else fire(commands.branchesRunTop({ action: item.action }));
    // Top-level actions (Update Project, Commit, Push, …) leave the popup, like in IntelliJ.
    onCloseRequest?.();
  };

  // A common row is starred iff each repository has the exact same favorite.
  // Never send an omitted root and rely on whichever repository happens to be active.
  const favorite = async (r: Extract<BranchRow, { kind: 'branch' }>) => {
    if (!state || r.ref.type === 'tag') return;
    const repos = r.root ? state.repos.filter((repo) => repo.root === r.root) : state.sync ? state.repos : [];
    const targets = repos.map((repo) => ({
      root: repo.root,
      ref: repo.refs.find((x) => x.type === r.ref.type && x.fullName === r.ref.fullName),
    }));
    if (!targets.length || targets.some((t) => !t.ref)) throw new Error(t('Select branches from one repository'));
    for (const { root, ref } of targets) {
      if (!!ref?.favorite !== !!r.ref.favorite) continue;
      await commands.branchesRunRef({
        ...address(r),
        root,
        action: 'toggleFavorite',
        arg: r.ref.favorite ? 'remove' : 'add',
      });
    }
  };

  const editRef = (r: Extract<BranchRow, { kind: 'branch' }>, action: string) => {
    const repo = state?.repos.find((repo) => repo.root === r.root);
    void commands
      .branchesRunRef({
        ...address(r),
        action,
        currentBranch: repo?.branch,
        expectedHead: repo?.headHash,
        expectedHash: r.ref.hash,
      })
      .catch((error) => onError?.(error));
  };

  const openRefMenu = async (r: Extract<BranchRow, { kind: 'branch' }>, anchor: Anchor) => {
    choose(r);
    const request = menuRequest.current;
    const addr = address(r);
    if (!addr.root) return onError?.(new Error(t('Select branches from one repository')));
    const repo = state?.repos.find((repo) => repo.root === addr.root);
    const snapshot = { currentBranch: repo?.branch, expectedHead: repo?.headHash, expectedHash: r.ref.hash };
    const upstream = r.ref.upstream;
    const items = await commands.branchesRefActions(addr).catch(() => [] as ActionItem[]);
    if (request !== menuRequest.current || !listRef.current) return;
    const entries: MenuEntry[] = items.map((it) =>
      it.separator
        ? { separator: true }
        : {
            label: it.label,
            icon: it.icon ?? undefined,
            shortcut: it.shortcut ?? undefined,
            action: () => {
              if (it.action?.split('.').pop() === 'checkout') {
                if (request === menuRequest.current && listRef.current) checkout(r);
              } else if (it.action && r.ref.type === 'local' && /(^|\.)trackRemote$/.test(it.action)) {
                // runRef already reports picker errors. Don't retarget a stale menu.
                if (request === menuRequest.current && listRef.current) {
                  fire(commands.branchesRunRef({ ...addr, action: it.action, ...snapshot, arg: upstream }));
                }
              } else if (
                it.action &&
                ((r.ref.type === 'local' && /(^|\.)(rename|delete)$/.test(it.action)) ||
                  (r.ref.type === 'tag' && /(^|\.)delete$/.test(it.action)))
              ) {
                if (request === menuRequest.current && listRef.current) editRef(r, it.action);
              } else if (
                (it.action && /(^|\.)(update|checkoutAndUpdate)$/.test(it.action)) ||
                (it.action === 'ideagittool.tag.push' && r.ref.type === 'tag')
              ) {
                if (request !== menuRequest.current || !listRef.current) return;
                void commands
                  .branchesRunRef({ ...addr, action: it.action, ...snapshot, arg: upstream })
                  .catch((error) => onError?.(error));
              } else if (
                it.action &&
                /(^|\.)(compare|mergeIntoCurrent|rebaseCurrentOnto|checkoutAndRebase|newBranchFrom|pullMerge|pullRebase)$/.test(
                  it.action,
                )
              ) {
                if (request !== menuRequest.current || !listRef.current) return;
                void commands
                  .branchesRunRef({ ...addr, action: it.action, ...snapshot })
                  .catch((error) => onError?.(error));
              } else if (it.action) fire(commands.branchesRunRef({ ...addr, action: it.action }));
            },
          },
    );
    showMenu(entries, anchor, { onClose: () => listRef.current?.focus() });
  };

  const rowAnchor = (id: string): Anchor => {
    const el = listRef.current?.querySelector(`[data-id="${CSS.escape(id)}"]`);
    const rect = el?.getBoundingClientRect();
    if (!rect) return { x: 40, y: 40 };
    const y = rect.top - 6;
    const flipHeight = -rect.height;
    // Near the right window edge (where the popup lives) the submenu is flipped to the left of the popup body,
    // so it does not cover the list it was opened from.
    const host = listRef.current?.closest('.branches-tab')?.getBoundingClientRect();
    if (host && window.innerWidth - rect.right < 240) return { x: host.left - 4, y, flipHeight, alignRight: true };
    return { x: rect.right - 4, y, flipHeight };
  };

  const activate = (r: BranchRow) => {
    switch (r.kind) {
      case 'action':
        return runAction(r.item);
      case 'section':
      case 'folder':
      case 'repo':
        return setOpen(r.id, !r.expanded);
      case 'branch':
        return void openRefMenu(r, rowAnchor(r.id));
    }
  };

  const checkout = (r: Extract<BranchRow, { kind: 'branch' }>) => {
    if (r.ref.current) return;
    cancelPendingMenu();
    const repo = state?.repos.find((repo) => repo.root === r.root);
    void commands
      .branchesRunRef({
        ...address(r),
        action: 'checkout',
        currentBranch: repo?.branch,
        expectedHead: repo?.headHash,
        expectedHash: r.ref.hash,
      })
      .catch((error) => onError?.(error));
    onCloseRequest?.();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
    const r = rows[index];
    // Delete / ⌫ runs the Delete action of the selected ref, like the context menu (hidden for the
    // current branch); while the search field has the key, it edits the query.
    if (
      e.target === listRef.current &&
      r?.kind === 'branch' &&
      !r.ref.current &&
      (e.key === 'Delete' || (isMac && e.key === 'Backspace')) &&
      !e.ctrlKey &&
      !e.metaKey &&
      !e.altKey &&
      !e.shiftKey
    ) {
      cancelPendingMenu();
      if (r.ref.type === 'local' || r.ref.type === 'tag') {
        if (!e.repeat) editRef(r, 'delete');
      } else fire(commands.branchesRunRef({ ...address(r), action: 'delete' }));
      e.preventDefault();
      return;
    }
    switch (e.key) {
      case 'ArrowDown':
        e.preventDefault();
        move(1);
        return;
      case 'ArrowUp':
        e.preventDefault();
        move(-1);
        return;
      case 'PageDown':
      case 'PageUp': {
        e.preventDefault();
        if (!rows.length) return;
        const dir = e.key === 'PageDown' ? 1 : -1;
        const page = Math.max(1, Math.floor(height / ROW) - 1);
        const from = index < 0 ? 0 : index;
        let i = Math.max(0, Math.min(rows.length - 1, from + dir * page));
        while (i >= 0 && i < rows.length && !selectable(rows[i])) i += dir;
        if (i >= 0 && i < rows.length) select(i);
        return;
      }
      case 'Home':
      case 'End': {
        e.preventDefault();
        const i = firstSelectable(e.key === 'End');
        if (i >= 0) select(i);
        return;
      }
      case 'Enter':
        if (r) {
          e.preventDefault();
          if (!e.repeat || r.kind !== 'action') activate(r);
        }
        return;
      case 'ArrowRight':
        if (
          !r ||
          (e.target === searchRef.current && searchRef.current!.selectionStart !== searchRef.current!.value.length)
        )
          return;
        if (r.kind === 'branch') {
          e.preventDefault();
          void openRefMenu(r, rowAnchor(r.id));
        } else if ((r.kind === 'section' || r.kind === 'folder' || r.kind === 'repo') && !r.expanded) {
          e.preventDefault();
          setOpen(r.id, true);
        }
        return;
      case 'ArrowLeft': {
        if (!r || (e.target === searchRef.current && searchRef.current!.selectionStart !== 0)) return;
        if ((r.kind === 'section' || r.kind === 'folder' || r.kind === 'repo') && r.expanded && !query) {
          e.preventDefault();
          setOpen(r.id, false);
          return;
        }
        const depth = 'depth' in r ? r.depth : 0;
        for (let j = index - 1; j >= 0; j--) {
          const p = rows[j];
          if ((p.kind === 'section' || p.kind === 'folder' || p.kind === 'repo') && p.depth < depth) {
            e.preventDefault();
            select(j);
            return;
          }
        }
        return;
      }
      case 'Escape':
        // The popup host closes on Escape; clearing the search first must not bubble to it.
        e.preventDefault();
        e.stopPropagation();
        if (query) setQuery('');
        else onCloseRequest?.();
        return;
      default:
        // Typing in the list goes to the search field (speed search). The first character is added by hand:
        // focus() alone would swallow it, because the key press happened before the field was focused.
        if (e.target !== searchRef.current && e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
          e.preventDefault();
          searchRef.current?.focus();
          setQuery(query + e.key);
        }
    }
  };

  const first = Math.max(0, offsets.findIndex((y) => y >= scrollTop) - 4);
  let last = first;
  while (last < rows.length && offsets[last] < scrollTop + height + ROW * 4) last++;

  if (!state) {
    return (
      <div class={`branches-tab${popup ? ' is-popup' : ''}`}>
        <div class="empty-text">{t('Loading…')}</div>
      </div>
    );
  }
  const s = state.settings;
  const multi = state.repos.length > 1;
  const placeholder = s.searchActions
    ? multi
      ? t('Search for branches, actions and repositories')
      : t('Search for branches and actions')
    : multi
      ? t('Search for branches and repositories')
      : t('Search for branches');

  return (
    <div class={`branches-tab${popup ? ' is-popup' : ''}`} onKeyDown={onKeyDown}>
      <div class="branches-search">
        <Icon name="general/search" />
        <input
          ref={searchRef}
          class="branches-search-input"
          placeholder={placeholder}
          value={query}
          spellcheck={false}
          onInput={(e) => setQuery((e.currentTarget as HTMLInputElement).value)}
        />
        {fetching || state.fetching ? (
          <span class="branches-fetching" data-tip={t('Fetching…')}>
            <span class="ui-spinner" />
          </span>
        ) : (
          <ActionButton icon="vcs/fetch" tip={t('Fetch')} onClick={() => fire(commands.branchesFetch())} />
        )}
        <ActionButton
          icon="general/settings"
          tip={t('Settings')}
          menu={() => [
            { separator: true, label: t('Add in Search Results') },
            {
              label: t('Actions'),
              checked: s.searchActions,
              action: () => fire(commands.branchesSetSetting({ key: 'searchActions', value: !s.searchActions })),
            },
            { separator: true },
            {
              label: t('Group by Directory'),
              icon: 'actions/groupByPackage',
              checked: s.groupByDirectory,
              action: () => fire(commands.branchesSetSetting({ key: 'groupByDirectory', value: !s.groupByDirectory })),
            },
            ...(multi
              ? [
                  {
                    label: t('Group by Repository'),
                    checked: s.groupByRepository,
                    action: () =>
                      fire(commands.branchesSetSetting({ key: 'groupByRepository', value: !s.groupByRepository })),
                  },
                  {
                    label: t('Execute Branch Operations on All Roots'),
                    checked: s.syncControl,
                    action: () => fire(commands.branchesSetSetting({ key: 'syncControl', value: !s.syncControl })),
                  },
                ]
              : []),
            {
              label: t('Show Recent Branches'),
              checked: s.showRecent,
              action: () => fire(commands.branchesSetSetting({ key: 'showRecent', value: !s.showRecent })),
            },
            {
              label: t('Show Tags'),
              checked: s.showTags,
              action: () => fire(commands.branchesSetSetting({ key: 'showTags', value: !s.showTags })),
            },
          ]}
        />
      </div>
      <div class="branches-header-sep" />
      <div
        class="branches-list"
        role="listbox"
        aria-label={t('Branches')}
        ref={listRef}
        tabIndex={0}
        onScroll={(e) => setScrollTop((e.currentTarget as HTMLElement).scrollTop)}
      >
        <div style={{ height: `${offsets[rows.length]}px`, position: 'relative' }}>
          {rows.slice(first, last).map((r, k) => {
            const i = first + k;
            const style = { top: `${offsets[i]}px` };
            if (r.kind === 'separator')
              return <div key={r.id} class="branches-sep" style={style} role="presentation" />;
            if (r.kind === 'empty')
              return (
                <div key={r.id} class="branches-row empty" style={style} role="presentation">
                  {ROW_LABELS[r.label] ?? r.label}
                </div>
              );
            const sel = i === index;
            const cls = `branches-row ${sel ? 'selected' : ''}`;
            const common = {
              key: r.id,
              'data-id': r.id,
              class: cls,
              style,
              role: 'option' as const,
              'aria-selected': sel,
              onMouseEnter: () => setHover(r.id),
              onMouseLeave: () => setHover((h) => (h === r.id ? undefined : h)),
            };
            if (r.kind === 'action') {
              return (
                <div
                  {...common}
                  key={target?.operationActions?.includes(r.item) ? r.id + ':' + target.rebaseAbortToken : r.id}
                  class={`${cls} action`}
                  onClick={() => (choose(r), runAction(r.item))}
                >
                  <span class="branches-icon">{r.item.icon && <Icon name={r.item.icon} />}</span>
                  <span class="branches-label">
                    <Highlighted text={r.item.label} match={r.match} />
                  </span>
                  {r.item.shortcut && <span class="branches-shortcut">{formatShortcut(r.item.shortcut)}</span>}
                </div>
              );
            }
            const pad = { paddingLeft: `${12 + r.depth * INDENT}px` };
            if (r.kind === 'section' || r.kind === 'folder' || r.kind === 'repo') {
              return (
                <div {...common} style={{ ...style, ...pad }} onClick={() => (choose(r), setOpen(r.id, !r.expanded))}>
                  <span class="branches-chevron">
                    <Icon name={r.expanded ? 'general/chevronDown' : 'general/chevronRight'} />
                  </span>
                  {r.kind !== 'section' && <Icon name="nodes/folder" />}
                  <span class="branches-label">
                    {r.kind === 'section' ? (ROW_LABELS[r.label] ?? r.label) : r.label}
                  </span>
                  {r.kind === 'repo' && r.hint && <span class="branches-hint">{r.hint}</span>}
                </div>
              );
            }
            const ref = r.ref;
            const canStar = ref.type !== 'tag';
            const showEmptyStar = canStar && !ref.favorite && !ref.current && hover === r.id;
            return (
              <div
                {...common}
                style={{ ...style, ...pad }}
                class={`${cls} branch ${ref.current ? 'current' : ''}`}
                onClick={(e) => {
                  choose(r);
                  const anchor = rowAnchor(r.id);
                  if (e.detail > 1) return;
                  clickTimer.current = window.setTimeout(() => void openRefMenu(r, anchor), 220);
                }}
                onDblClick={() => {
                  window.clearTimeout(clickTimer.current);
                  checkout(r);
                }}
                onContextMenu={(e) => {
                  e.preventDefault();
                  void openRefMenu(r, { x: e.clientX, y: e.clientY });
                }}
              >
                <span class="branches-chevron" />
                {canStar ? (
                  <button
                    type="button"
                    class="branches-icon star-toggle"
                    aria-label={ref.favorite ? t('Remove from Favorites') : t('Add to Favorites')}
                    data-tip={ref.favorite ? t('Remove from Favorites') : t('Add to Favorites')}
                    onClick={(e) => {
                      e.stopPropagation();
                      cancelPendingMenu();
                      void favorite(r).catch((error) => onError?.(error));
                    }}
                    onDblClick={(e) => e.stopPropagation()}
                  >
                    <Icon name={showEmptyStar ? 'nodes/starEmpty' : refIcon(ref)} />
                  </button>
                ) : (
                  <span class="branches-icon">
                    <Icon name={refIcon(ref)} />
                  </span>
                )}
                <span class="branches-label" data-tip={ref.upstream ? `${ref.name} → ${ref.upstream}` : ref.name}>
                  <Highlighted text={r.label} match={r.match} />
                </span>
                {ref.behind || ref.ahead ? (
                  <span
                    class="branches-inout"
                    data-tip={[
                      ref.behind ? t('{0} incoming', ref.behind) : '',
                      ref.ahead ? t('{0} outgoing', ref.ahead) : '',
                    ]
                      .filter(Boolean)
                      .join(', ')}
                  >
                    {ref.behind ? (
                      <>
                        <Icon name="dvcs/changesUpdate@12x12" size={12} />
                        {ref.behind}
                      </>
                    ) : null}
                    {ref.ahead ? (
                      <>
                        <Icon name="dvcs/changesPush@12x12" size={12} />
                        {ref.ahead}
                      </>
                    ) : null}
                  </span>
                ) : null}
                <span class="branches-spacer" />
                <button
                  type="button"
                  class="branches-more"
                  aria-label={t('Actions')}
                  onClick={(e) => {
                    e.stopPropagation();
                    void openRefMenu(r, rowAnchor(r.id));
                  }}
                  onDblClick={(e) => e.stopPropagation()}
                >
                  <Icon name="general/chevronRight" />
                </button>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
