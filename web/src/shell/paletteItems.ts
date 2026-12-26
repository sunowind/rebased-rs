// Command palette catalogue builder extracted from App.tsx.

import type { PaletteItem } from '../lib/commandPalette';
import type { Locale } from '../lib/l10n';
import { t } from '../lib/l10n';
import { commands } from '../lib/rpc';
import type { AppSettings, BranchesState, BranchRef, RecentRepo, RepoSummary } from '../types/bindings';

export type ShellTopAction =
  | 'updateProject'
  | 'push'
  | 'pull'
  | 'merge'
  | 'rebase'
  | 'reset'
  | 'manageRemotes'
  | 'checkoutTagOrRevision';

export interface PaletteActions {
  runTopAction: (action: ShellTopAction) => void;
  runScopedAction: (action: 'fetch' | 'push', root: string | null) => void;
  focusCommit: () => void;
  toggleBranches: () => void;
  toggleConsole: () => void;
  toggleSidebar: () => void;
  openWorktrees: () => void;
  openNewLogTab: () => void;
  openSettings: () => void;
  saveSettings: (partial: Partial<AppSettings>) => Promise<boolean>;
  pickAndOpenRepo: () => Promise<void>;
  openRepo: (path: string, showCommit?: boolean) => Promise<void>;
  closeRepo: (root: string) => void;
  selectRepo: (root: string) => void;
  closeActiveTab: () => void;
  openQuickOpen: () => void;
  setLocale: (locale: Locale) => void;
}

export interface BuildPaletteItemsInput {
  root: string | null;
  repos: RepoSummary[];
  recentRepos: RecentRepo[];
  paletteBranches: BranchesState | null;
  actions: PaletteActions;
}

/**
 * Palette entry of one branch / remote branch / tag: the checkout is exactly the `branches.runRef`
 * call of <BranchesPopupContent/>, and its rejection reaches the palette's onError (shell toast).
 */
export function branchItem(repo: BranchesState['repos'][number], ref: BranchRef): PaletteItem {
  const { root, name: repoName } = repo;
  const badge = ref.current
    ? t('Current')
    : ref.type === 'remote'
      ? t('Remote')
      : ref.type === 'tag'
        ? t('Tag')
        : undefined;
  return {
    id: `branch:${root}:${ref.type}:${ref.name}`,
    category: 'Branch',
    title: ref.name,
    subtitle: ref.upstream ?? (ref.type === 'local' ? repoName : root),
    badge,
    keywords: ['branch', 'checkout', 'switch', ref.type],
    run: () => {
      if (ref.current) return undefined;
      return commands
        .branchesRunRef({
          root,
          name: ref.name,
          type: ref.type,
          action: 'checkout',
          currentBranch: repo.branch,
          expectedHead: repo.headHash,
          expectedHash: ref.hash,
        })
        .then(() => undefined);
    },
  };
}

/** Builds the global command palette catalogue for the current shell state. */
export function buildPaletteItems({
  root,
  repos,
  recentRepos,
  paletteBranches,
  actions: h,
}: BuildPaletteItemsInput): PaletteItem[] {
  const items: PaletteItem[] = [];

  // ---- Git ----
  items.push(
    {
      id: 'git.fetch',
      category: 'Git',
      title: t('Fetch'),
      enTitle: 'Fetch',
      subtitle: root ?? undefined,
      keywords: ['fetch', 'pull', 'download', 'origin'],
      run: () => h.runScopedAction('fetch', root),
    },
    {
      id: 'git.updateProject',
      category: 'Git',
      title: t('Update Project'),
      enTitle: 'Update Project',
      subtitle: root ?? undefined,
      keywords: ['pull', 'update', 'merge', 'rebase', 'up'],
      shortcut: 'Cmd+T',
      run: () => h.runTopAction('updateProject'),
    },
    {
      id: 'git.commit',
      category: 'Git',
      title: t('Commit…'),
      enTitle: 'Commit…',
      subtitle: root ?? undefined,
      keywords: ['commit', 'changelist', 'message'],
      shortcut: 'Cmd+K',
      run: h.focusCommit,
    },
    {
      id: 'git.push',
      category: 'Git',
      title: t('Push…'),
      enTitle: 'Push…',
      subtitle: root ?? undefined,
      keywords: ['push', 'upload', 'remote'],
      shortcut: 'Cmd+Shift+K',
      run: () => h.runScopedAction('push', root),
    },
    {
      id: 'git.pull',
      category: 'Git',
      title: t('Pull…'),
      enTitle: 'Pull…',
      subtitle: root ?? undefined,
      keywords: ['pull', 'download', 'fetch', 'remote', 'incoming'],
      run: () => h.runTopAction('pull'),
    },
    {
      id: 'git.merge',
      category: 'Git',
      title: t('Merge…'),
      enTitle: 'Merge…',
      subtitle: root ?? undefined,
      keywords: ['merge', 'branch', 'combine'],
      run: () => h.runTopAction('merge'),
    },
    {
      id: 'git.rebase',
      category: 'Git',
      title: t('Rebase…'),
      enTitle: 'Rebase…',
      subtitle: root ?? undefined,
      keywords: ['rebase', 'onto', 'upstream'],
      run: () => h.runTopAction('rebase'),
    },
    {
      id: 'git.checkoutRevision',
      category: 'Git',
      title: t('Checkout Tag or Revision…'),
      enTitle: 'Checkout Tag or Revision…',
      subtitle: root ?? undefined,
      keywords: ['checkout', 'tag', 'revision', 'hash', 'detached'],
      run: () => h.runTopAction('checkoutTagOrRevision'),
    },
    {
      id: 'git.resetHead',
      category: 'Git',
      title: t('Reset HEAD…'),
      enTitle: 'Reset HEAD…',
      subtitle: root ?? undefined,
      keywords: ['reset', 'head', 'soft', 'mixed', 'hard'],
      run: () => h.runTopAction('reset'),
    },
    {
      id: 'git.manageRemotes',
      category: 'Git',
      title: t('Manage Remotes…'),
      enTitle: 'Manage Remotes…',
      subtitle: root ?? undefined,
      keywords: ['remote', 'remotes', 'origin', 'url', 'add'],
      run: () => h.runTopAction('manageRemotes'),
    },
    {
      id: 'git.interactiveRebase',
      category: 'Git',
      title: t('Interactive Rebase…'),
      enTitle: 'Interactive Rebase…',
      subtitle: root ?? undefined,
      keywords: ['rebase', 'squash', 'edit', 'todo', 'rewrite'],
      run: async () => {
        if (root) await commands.opsRebase({ root, interactive: true });
      },
    },
    {
      id: 'git.resolveConflicts',
      category: 'Git',
      title: t('Resolve Conflicts…'),
      enTitle: 'Resolve Conflicts…',
      subtitle: root ?? undefined,
      keywords: ['conflict', 'merge', 'resolve', 'ours', 'theirs'],
      run: async () => {
        await commands.commitResolveConflicts(root ? { root } : {});
      },
    },
    {
      id: 'git.branches',
      category: 'Git',
      title: t('Branches…'),
      enTitle: 'Branches…',
      subtitle: root ?? undefined,
      keywords: ['branch', 'checkout', 'switch', 'popup'],
      shortcut: 'Ctrl+V',
      run: h.toggleBranches,
    },
  );

  // ---- Repositories ----
  items.push({
    id: 'repo.open',
    category: 'Repo',
    title: t('Open Repository…'),
    enTitle: 'Open Repository…',
    keywords: ['open', 'add', 'folder', 'clone'],
    shortcut: 'Cmd+O',
    run: () => void h.pickAndOpenRepo(),
  });
  if (root) {
    items.push({
      id: 'repo.closeCurrent',
      category: 'Repo',
      title: t('Close Current Repository'),
      enTitle: 'Close Current Repository',
      subtitle: root,
      keywords: ['close', 'remove', 'eject'],
      run: () => h.closeRepo(root),
    });
  }
  for (const repo of repos) {
    items.push({
      id: `repo:open:${repo.root}`,
      category: 'Repo',
      title: repo.name,
      subtitle: repo.root,
      badge: repo.root === root ? t('Current') : t('Open'),
      keywords: ['repo', 'repository', 'switch', repo.name],
      run: () => h.selectRepo(repo.root),
    });
  }
  const openRoots = new Set(repos.map((r) => r.root));
  for (const recent of recentRepos) {
    if (openRoots.has(recent.root)) continue;
    items.push({
      id: `repo:recent:${recent.root}`,
      category: 'Repo',
      title: recent.name,
      subtitle: recent.root,
      keywords: ['recent', 'repo', 'repository', recent.name],
      run: () => void h.openRepo(recent.root),
    });
  }

  // ---- Branches / tags of the open repositories (branches.ready model) ----
  for (const repoState of paletteBranches?.repos ?? []) {
    for (const ref of repoState.refs) {
      items.push(branchItem(repoState, ref));
    }
  }

  // ---- View ----
  items.push(
    {
      id: 'view.sidebar',
      category: 'View',
      title: t('Toggle Commit Sidebar'),
      enTitle: 'Toggle Commit Sidebar',
      keywords: ['panel', 'sidebar', 'hide', 'show', 'toolwindow'],
      run: h.toggleSidebar,
    },
    {
      id: 'view.worktrees',
      category: 'View',
      title: t('Open Worktrees'),
      enTitle: 'Open Worktrees',
      keywords: ['wt', 'worktree', 'sidebar', 'folders'],
      run: h.openWorktrees,
    },
    {
      id: 'view.console',
      category: 'View',
      title: t('Toggle Git Console'),
      enTitle: 'Toggle Git Console',
      keywords: ['console', 'terminal', 'output', 'log'],
      shortcut: 'Cmd+Shift+C',
      run: h.toggleConsole,
    },
    {
      id: 'view.newLogTab',
      category: 'View',
      title: t('Open New Git Log Tab'),
      enTitle: 'Open New Git Log Tab',
      keywords: ['log', 'tab', 'new', 'graph'],
      shortcut: 'Alt+G',
      run: h.openNewLogTab,
    },
    {
      id: 'view.quickOpen',
      category: 'View',
      title: t('Quick Open File'),
      enTitle: 'Quick Open File',
      subtitle: root ?? undefined,
      keywords: ['file', 'open', 'find', 'go to', 'quick', 'source'],
      shortcut: 'Cmd+P',
      run: h.openQuickOpen,
    },
    {
      id: 'view.closeTab',
      category: 'View',
      title: t('Close Current Tab'),
      enTitle: 'Close Current Tab',
      keywords: ['tab', 'close'],
      shortcut: 'Cmd+W',
      run: h.closeActiveTab,
    },
  );

  // ---- Settings ----
  items.push(
    {
      id: 'settings.open',
      category: 'Settings',
      title: t('Open Settings…'),
      enTitle: 'Open Settings…',
      keywords: ['preferences', 'settings', 'options'],
      shortcut: 'Cmd+,',
      run: h.openSettings,
    },
    {
      id: 'settings.theme.auto',
      category: 'Settings',
      title: t('Theme: Auto'),
      enTitle: 'Theme: Auto',
      keywords: ['theme', 'appearance', 'system'],
      run: () => void h.saveSettings({ themeMode: 'auto' }),
    },
    {
      id: 'settings.theme.light',
      category: 'Settings',
      title: t('Theme: Light'),
      enTitle: 'Theme: Light',
      keywords: ['theme', 'appearance', 'day'],
      run: () => void h.saveSettings({ themeMode: 'light' }),
    },
    {
      id: 'settings.theme.dark',
      category: 'Settings',
      title: t('Theme: Dark'),
      enTitle: 'Theme: Dark',
      keywords: ['theme', 'appearance', 'night'],
      run: () => void h.saveSettings({ themeMode: 'dark' }),
    },
    {
      id: 'settings.language.system',
      category: 'Settings',
      title: t('Language: System'),
      enTitle: 'Language: System',
      keywords: ['language', 'locale', 'english', 'chinese', '中文'],
      run: () => h.setLocale('system'),
    },
    {
      id: 'settings.language.en',
      category: 'Settings',
      title: t('Language: English'),
      enTitle: 'Language: English',
      keywords: ['language', 'locale', 'english'],
      run: () => h.setLocale('en'),
    },
    {
      id: 'settings.language.zh',
      category: 'Settings',
      title: t('Language: Chinese'),
      enTitle: 'Language: Chinese',
      keywords: ['language', 'locale', 'chinese', '中文'],
      run: () => h.setLocale('zh-cn'),
    },
  );

  return items;
}
