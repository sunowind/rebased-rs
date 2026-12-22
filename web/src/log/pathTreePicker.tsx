// Repository file/directory tree selector for the Git Log "Paths" filter (`Select in Tree…`).
// Reuses `repo.listFiles`, scopes multi-root selections by absolute path, and preserves cancel safety.

import { useEffect, useMemo, useState } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import { commands } from '../lib/rpc';
import { useDark } from '../lib/theme';
import type { LogRepo } from '../types/bindings';
import type { LogStore } from './store';
import { rootColor } from './table';

interface TreeNode {
  /** Unique tree key (also the value written to `filters.paths`). */
  value: string;
  /** Display segment name. */
  name: string;
  /** Repository-relative path (forward slashes). */
  rel: string;
  /** Absolute repository root that owns this node. */
  root: string;
  isDir: boolean;
  children: TreeNode[];
}

interface RepoTree {
  repo: LogRepo;
  nodes: TreeNode[];
  fileCount: number;
}

function normPath(path: string): string {
  return path.replace(/\\/g, '/').replace(/\/+$/, '');
}

function isAbsPath(path: string): boolean {
  return /^(?:[A-Za-z]:)?\//.test(path);
}

function isSafeRelativePath(path: string): boolean {
  const norm = path.replace(/\\/g, '/');
  if (!norm || isAbsPath(norm)) return false;
  const parts = norm.split('/');
  return parts.every((seg) => seg !== '' && seg !== '.' && seg !== '..' && seg.toLowerCase() !== '.git');
}

function pathValue(root: string, rel: string, multi: boolean): string {
  return multi ? `${normPath(root)}/${rel}` : rel;
}

function normalizeSelectedPaths(store: LogStore, multi: boolean): Set<string> {
  const primary = normPath(store.root);
  const next = new Set<string>();
  for (const raw of store.filters.paths) {
    const p = normPath(raw);
    if (!p) continue;
    if (multi) {
      next.add(isAbsPath(p) ? p : `${primary}/${p}`);
    } else if (isAbsPath(p) && p.startsWith(`${primary}/`)) {
      next.add(p.slice(primary.length + 1));
    } else {
      next.add(p);
    }
  }
  return next;
}

function buildTree(root: string, files: string[], multi: boolean): TreeNode[] {
  const dirMap = new Map<string, TreeNode>();
  const top: TreeNode[] = [];

  const ensureDir = (rel: string): TreeNode => {
    const existing = dirMap.get(rel);
    if (existing) return existing;
    const slash = rel.lastIndexOf('/');
    const name = slash >= 0 ? rel.slice(slash + 1) : rel;
    const node: TreeNode = {
      value: pathValue(root, rel, multi),
      name,
      rel,
      root,
      isDir: true,
      children: [],
    };
    dirMap.set(rel, node);
    if (slash >= 0) {
      ensureDir(rel.slice(0, slash)).children.push(node);
    } else {
      top.push(node);
    }
    return node;
  };

  for (const raw of files) {
    const rel = raw.replace(/\\/g, '/');
    if (!isSafeRelativePath(rel)) continue;
    const slash = rel.lastIndexOf('/');
    const name = slash >= 0 ? rel.slice(slash + 1) : rel;
    const fileNode: TreeNode = {
      value: pathValue(root, rel, multi),
      name,
      rel,
      root,
      isDir: false,
      children: [],
    };
    if (slash >= 0) {
      ensureDir(rel.slice(0, slash)).children.push(fileNode);
    } else {
      top.push(fileNode);
    }
  }

  const sortNodes = (list: TreeNode[]) => {
    list.sort((a, b) => {
      if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
      return a.name.localeCompare(b.name);
    });
    for (const node of list) {
      if (node.isDir) sortNodes(node.children);
    }
  };
  sortNodes(top);
  return top;
}

function filterNodes(nodes: TreeNode[], query: string): { nodes: TreeNode[]; matchedDirs: Set<string> } {
  if (!query) return { nodes, matchedDirs: new Set() };
  const matchedDirs = new Set<string>();
  const visit = (list: TreeNode[]): TreeNode[] => {
    const out: TreeNode[] = [];
    for (const node of list) {
      const selfMatch = node.rel.toLowerCase().includes(query) || node.name.toLowerCase().includes(query);
      if (!node.isDir) {
        if (selfMatch) out.push(node);
        continue;
      }
      const children = visit(node.children);
      if (selfMatch || children.length > 0) {
        if (children.length > 0) matchedDirs.add(node.value);
        out.push({ ...node, children: children.length > 0 ? children : node.children });
      }
    }
    return out;
  };
  return { nodes: visit(nodes), matchedDirs };
}

function targetReposFor(store: LogStore): LogRepo[] {
  if (store.init.multi) {
    const activeRoots = store.filters.roots?.length ? store.filters.roots : store.repos.map((r) => r.root);
    return store.repos.filter((r) => activeRoots.includes(r.root));
  }
  const primary = store.repos.find((r) => r.root === store.root);
  if (primary) return [primary];
  const fallbackName = store.root.replace(/\\/g, '/').split('/').filter(Boolean).pop() ?? store.root;
  return [{ root: store.root, name: fallbackName, color: 0, head: store.head }];
}

export function PathTreePicker({
  store,
  onApply,
  close,
}: {
  store: LogStore;
  onApply: (paths: string[]) => void;
  close: () => void;
}) {
  const dark = useDark();
  const multi = store.init.multi;
  const repos = useMemo(() => targetReposFor(store), [store]);
  const [trees, setTrees] = useState<RepoTree[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState<Set<string>>(() => normalizeSelectedPaths(store, multi));
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(repos.map((r) => `root:${r.root}`)));

  useEffect(() => {
    let live = true;
    setTrees(null);
    setError(null);
    void Promise.all(
      repos.map(async (repo): Promise<RepoTree> => {
        const res = await commands.repoListFiles({ root: repo.root });
        const files = (res?.files ?? []).filter((f) => isSafeRelativePath(f));
        return {
          repo,
          nodes: buildTree(repo.root, files, multi),
          fileCount: files.length,
        };
      }),
    ).then(
      (loaded) => {
        if (!live) return;
        setTrees(loaded);
        if (!multi && loaded[0]) {
          // Open first-level directories by default for quick scanning in single-root logs.
          setExpanded((prev) => {
            const next = new Set(prev);
            for (const node of loaded[0].nodes) {
              if (node.isDir) next.add(node.value);
            }
            return next;
          });
        }
      },
      (err) => {
        if (!live) return;
        const msg = err instanceof Error ? err.message : String(err);
        setError(msg || t('Failed to load repository files'));
      },
    );
    return () => {
      live = false;
    };
  }, [repos, multi]);

  const q = query.trim().toLowerCase();
  const filtered = useMemo(() => {
    if (!trees) return null;
    const autoExpand = new Set<string>();
    const entries = trees.map((entry) => {
      const res = filterNodes(entry.nodes, q);
      for (const dir of res.matchedDirs) autoExpand.add(dir);
      if (q && res.nodes.length > 0) autoExpand.add(`root:${entry.repo.root}`);
      return { ...entry, nodes: res.nodes };
    });
    return {
      entries,
      autoExpand,
      totalSourceFiles: trees.reduce((sum, entry) => sum + entry.fileCount, 0),
      totalVisibleRoots: entries.reduce((sum, entry) => sum + entry.nodes.length, 0),
    };
  }, [trees, q]);

  const toggleExpanded = (key: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const toggleSelected = (value: string) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(value)) next.delete(value);
      else next.add(value);
      return next;
    });
  };

  const renderNodes = (nodes: TreeNode[], level: number) =>
    nodes.map((node) => {
      const isExpanded = node.isDir && (expanded.has(node.value) || !!filtered?.autoExpand.has(node.value));
      const isSelected = selected.has(node.value);
      return (
        <div key={node.value} role="none">
          <div
            role="treeitem"
            tabIndex={0}
            aria-level={level}
            aria-expanded={node.isDir ? isExpanded : undefined}
            aria-selected={isSelected}
            class={`path-tree-row ${isSelected ? 'selected' : ''}`}
            style={{ paddingLeft: `${(level - 1) * 14 + 4}px` }}
            onClick={() => toggleSelected(node.value)}
            onKeyDown={(e) => {
              if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                e.preventDefault();
                toggleSelected(node.value);
              } else if (node.isDir && e.key === 'ArrowRight' && !isExpanded) {
                e.preventDefault();
                toggleExpanded(node.value);
              } else if (node.isDir && e.key === 'ArrowLeft' && isExpanded) {
                e.preventDefault();
                toggleExpanded(node.value);
              }
            }}
          >
            {node.isDir ? (
              <button
                type="button"
                class="path-tree-twistie"
                aria-label={isExpanded ? t('Collapse {0}', node.name) : t('Expand {0}', node.name)}
                onClick={(e) => {
                  e.stopPropagation();
                  toggleExpanded(node.value);
                }}
              >
                <Icon name={isExpanded ? 'general/chevronDown' : 'general/chevronRight'} size={12} />
              </button>
            ) : (
              <span class="path-tree-twistie-spacer" aria-hidden="true" />
            )}
            <input
              type="checkbox"
              class="path-tree-checkbox"
              checked={isSelected}
              aria-label={multi ? `${node.root}: ${node.rel}` : node.rel}
              onClick={(e) => e.stopPropagation()}
              onChange={() => toggleSelected(node.value)}
            />
            <Icon name={node.isDir ? 'nodes/folder' : 'fileTypes/text'} size={14} />
            <span class="path-tree-name">{node.name}</span>
          </div>
          {node.isDir && isExpanded && renderNodes(node.children, level + 1)}
        </div>
      );
    });

  const apply = () => {
    if (error || !trees) return;
    onApply([...selected]);
    close();
  };

  return (
    <div class="filter-popup path-tree-popup">
      <div class="filter-popup-title">{t('Filter by Paths')}</div>
      <input
        class="text-field filter-popup-search"
        placeholder={t('Filter paths')}
        value={query}
        autofocus
        spellcheck={false}
        onInput={(e) => setQuery((e.currentTarget as HTMLInputElement).value)}
        onKeyDown={(e) => {
          if (e.isComposing || e.keyCode === 229 || e.key !== 'Enter') return;
          e.preventDefault();
          apply();
        }}
      />
      <div
        class="filter-popup-list path-tree-list"
        role="tree"
        aria-multiselectable="true"
        aria-label={t('Filter by Paths')}
      >
        {error ? (
          <div class="filter-popup-error path-tree-state" role="alert">
            {error}
          </div>
        ) : !filtered ? (
          <div class="empty-text path-tree-state">{t('Loading files…')}</div>
        ) : filtered.totalSourceFiles === 0 ? (
          <div class="empty-text path-tree-state">{t('No files found')}</div>
        ) : filtered.totalVisibleRoots === 0 ? (
          <div class="empty-text path-tree-state">{t('Nothing found')}</div>
        ) : multi ? (
          filtered.entries.map((entry) => {
            if (!entry.nodes.length) return null;
            const rootKey = `root:${entry.repo.root}`;
            const isExpanded = expanded.has(rootKey) || filtered.autoExpand.has(rootKey);
            return (
              <div key={rootKey} role="none">
                <div
                  role="treeitem"
                  aria-level={1}
                  aria-expanded={isExpanded}
                  class="path-tree-row path-tree-root"
                  onClick={() => toggleExpanded(rootKey)}
                >
                  <button
                    type="button"
                    class="path-tree-twistie"
                    aria-label={isExpanded ? t('Collapse {0}', entry.repo.name) : t('Expand {0}', entry.repo.name)}
                    onClick={(e) => {
                      e.stopPropagation();
                      toggleExpanded(rootKey);
                    }}
                  >
                    <Icon name={isExpanded ? 'general/chevronDown' : 'general/chevronRight'} size={12} />
                  </button>
                  <span
                    class="path-tree-color-dot"
                    style={{ background: rootColor(entry.repo.color, dark) }}
                    aria-hidden="true"
                  />
                  <span class="path-tree-name">{entry.repo.name}</span>
                  <span class="filter-popup-hint">{entry.repo.root}</span>
                </div>
                {isExpanded && renderNodes(entry.nodes, 2)}
              </div>
            );
          })
        ) : (
          renderNodes(filtered.entries[0]?.nodes ?? [], 1)
        )}
      </div>
      <div class="filter-popup-actions path-tree-actions">
        <button
          type="button"
          class="filter-popup-button"
          disabled={!selected.size}
          onClick={() => setSelected(new Set())}
        >
          {t('Clear')}
        </button>
        <span class="path-tree-actions-spacer" />
        <button type="button" class="filter-popup-button" onClick={close}>
          {t('Cancel')}
        </button>
        <button type="button" class="filter-popup-button primary" disabled={!!error || !trees} onClick={apply}>
          {t('OK')}
        </button>
      </div>
    </div>
  );
}
