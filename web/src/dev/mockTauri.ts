// Built-in full-workbench UI sandbox: `?mock=1` on the three entry documents gets a complete,
// realistic `window.__TAURI_INTERNALS__` stub, so every window renders with live-looking data in a
// plain browser (headless audits, screenshots, design reviews) without a Rust host.
//
//   /?mock=1                    main workbench (repos, commit sidebar, log tab, branches, worktrees)
//   /?mock=1&stress=1           same, with very long branch names / deep paths / long subjects
//   /?mock=1&theme=dark|light   force the theme instead of following the system appearance
//   /diff.html?mock=1           standalone diff window (defaults to a 3-hunk TypeScript file diff)
//   /diff.html?mock=1&mode=blame
//   /merge.html?mock=1          3-way merge window (both auto-resolvable and conflicting chunks)
//
// Nothing here runs inside the real app: `installMockTauriIfRequested()` bails out as soon as
// `__TAURI_INTERNALS__` exists or `?mock=1` is absent, and the whole stub is data + dispatch only
// (no markup injection, no dynamic code evaluation, no storage writes).
//
// The module installs itself on import: `web/src/lib/rpc.ts` captures
// `export const inTauriShell = '__TAURI_INTERNALS__' in window` at module-evaluation time, so the
// stub must be in place *before* that module is evaluated. ESM evaluates the imports of an entry
// module in source order, therefore every entry imports this module first (see shell/diff/merge
// main.tsx). The explicit `installMockTauriIfRequested()` call in the entries is idempotent.

import type {
  ActionItem,
  AppSettings,
  AppState,
  BlameLine,
  BranchRef,
  BranchesRepo,
  BranchesSettings,
  BranchesState,
  Change,
  ChangelistEntry,
  CommitDetails,
  CommitIdentity,
  CommitOptionsState,
  CommitRepoInfo,
  CommitViewSettings,
  CommitViewState,
  ConsoleLineEvent,
  ContextInfo,
  DetailsResult,
  DiffHunk,
  DiffLine,
  FileDiffResult,
  GraphEdge,
  GraphRow,
  LogFilters,
  LogInit,
  LogOptions,
  LogRepo,
  LogUiSettings,
  MergeInit,
  MergeSettings,
  RecentRepo,
  Ref,
  RepoHead,
  RepoListFilesResult,
  RepoReadFileBytesResult,
  RepoReadFileResult,
  RepoSummary,
  RepoWriteFileResult,
  RowData,
  RowsResult,
  ShelfFileInfo,
  ShelfInfo,
  SignatureInfo,
  StashInfo,
  ThemeData,
  TitlePart,
  WorktreeInfo,
} from '../types/bindings';

// ---------------------------------------------------------------- public sandbox entry points

/** Repository root every fixture is anchored at (the host never touches the real file system). */
const MOCK_ROOT = '/Users/dev/Projects/rebased-rs';

/** File the standalone diff window opens when `?mock=1` carries no URL parameters. */
const MOCK_DIFF_PATH = 'web/src/log/store.ts';

/** Session id the standalone merge window boots when `?mock=1` has no `session`. */
const MOCK_MERGE_SESSION = 'mock';

/** URL parameter defaults of the standalone diff window when `?mock=1` is set without them. */
export interface MockDiffDefaults {
  repoRoot: string;
  path: string;
  before: string;
  after: string;
  revision: string;
}

export const MOCK_DIFF_DEFAULTS: MockDiffDefaults = {
  repoRoot: MOCK_ROOT,
  path: MOCK_DIFF_PATH,
  before: 'HEAD~4',
  after: 'HEAD',
  revision: 'HEAD',
};

export const MOCK_MERGE_SESSION_ID = MOCK_MERGE_SESSION;

/** True while the sandbox is installed (the entries use it to keep `?mock=1`-only code inert). */
let installed = false;

/**
 * Installs the sandbox when `?mock=1` is present and the real Tauri runtime is not.
 * Returns true when the mock is active (idempotent: a second call returns the same answer).
 */
export function installMockTauriIfRequested(): boolean {
  if (installed) return true;
  if (typeof window === 'undefined') return false;
  if ('__TAURI_INTERNALS__' in window) return false;
  const query = new URLSearchParams(window.location.search);
  if (query.get('mock') !== '1') return false;
  const theme = query.get('theme');
  const dark =
    theme === 'dark'
      ? true
      : theme === 'light'
        ? false
        : (window.matchMedia?.('(prefers-color-scheme: dark)')?.matches ?? false);
  window.__TAURI_INTERNALS__ = new MockHost({ stress: query.get('stress') === '1', dark }).internals();
  installed = true;
  return true;
}

// The auto-install runs at the end of this module (the stub class above is a class declaration, so
// calling it earlier would hit its temporal dead zone). It is still evaluated before the entry
// module's next import, which is what the `inTauriShell` capture in lib/rpc.ts needs.

// ---------------------------------------------------------------- fixture helpers

interface MockOptions {
  /** Very long branch names, deep paths and long commit subjects. */
  stress: boolean;
  dark: boolean;
}

interface Author {
  name: string;
  email: string;
}

const AUTHORS: Author[] = [
  { name: 'Ada Lovelace', email: 'ada@rebased.dev' },
  { name: 'Grace Hopper', email: 'grace@rebased.dev' },
  { name: 'Margaret Hamilton', email: 'margaret@rebased.dev' },
  { name: 'Ken Thompson', email: 'ken@example.org' },
];

const ME: Author = AUTHORS[0];

const SUBJECTS: string[] = [
  'Polish the keyboard shortcut overlay',
  "Merge branch 'release/2.x' into main",
  'Fix splitter drag flicker in the Git Console',
  'Add syntax highlighting to the diff viewer',
  'Cache commit rows per log tab generation',
  'Show ref pills for tags in compact mode',
  'Keep the trailing EOL of the merge result',
  'Extract the RPC router into rebased-core',
  'Release 2.1: titlebar overlay polish',
  'Bump Tauri to 2.13 and re-run the capability audit',
  'Draw long edges with dashed stubs',
  'Filter the log by author through the user menu',
  'Render ref labels on the left in the log table',
  'Group changed files by directory by default',
  'Resolve simple conflicts from the toolbar',
  'Drop the AI commit message generator',
  'Add the worktrees tool window',
  'Round the branches pill like IntelliJ 2024.3',
  'Follow the system theme until the host answers',
  'Debounce the details pane of the log',
  'Persist sidebar widths per repository',
  'Show the GPG signature column',
  'Route dialog submits through the dialog scope',
  'Left-align the graph lane labels',
  'Avoid a second commit while the first is running',
  'Keep the selection on refresh',
  'Highlight my commits in the graph',
  'Fold unchanged fragments in the merge editor',
  'Scroll all three merge panes in sync',
  'Compare branches from the tab strip',
];

const FILE_POOL: string[] = [
  'web/src/log/store.ts',
  'web/src/log/table.tsx',
  'web/src/log/graph.tsx',
  'web/src/log/filterBar.tsx',
  'web/src/diff/DiffViewer.tsx',
  'web/src/diff/BlameView.tsx',
  'web/src/merge/controller.ts',
  'web/src/merge/engine.ts',
  'web/src/shell/App.tsx',
  'web/src/shell/TopToolbar.tsx',
  'web/src/commit/commitPanel.tsx',
  'web/src/lib/base.css',
  'web/src/lib/components.tsx',
  'web/src/types/bindings.ts',
  'src-tauri/src/windows.rs',
  'crates/rebased-core/src/lib.rs',
  'crates/rebased-merge/src/model.rs',
  'docs/CONTRACTS.md',
];

/** Deep, long paths of `?stress=1` (worst case for the changes tree and the diff header). */
const STRESS_FILES: string[] = [
  'web/src/features/experimental/pre-m3/sandbox/internal/very-deeply-nested/directory/structure/with-many-segments/store.ts',
  'web/src/features/experimental/pre-m3/sandbox/internal/very-deeply-nested/directory/structure/with-many-segments/table.tsx',
];

/** Deterministic 40-char hash per index, so screenshots of two runs are identical. */
function shortHash(index: number): string {
  let x = (index + 1) * 0x9e3779b1;
  let out = '';
  while (out.length < 40) {
    x = (x * 1103515245 + 12345) % 2147483648;
    out += x.toString(16).padStart(8, '0');
  }
  return out.slice(0, 40);
}

/** Unix seconds of commit `index`, newest first. */
function commitTime(index: number, now: number): number {
  return now - index * 5_400 - (index % 7) * 900;
}

interface MockCommit {
  hash: string;
  parents: string[];
  subject: string;
  body: string;
  author: Author;
  committer: Author;
  date: number;
  refs: string[];
  inHead: boolean;
  signed: boolean;
  files: Change[];
}

interface World {
  commits: MockCommit[];
  rows: RowData[];
  refs: Ref[];
  head: RepoHead;
  repo: RepoSummary;
  featureBranch: string;
}

/** Commit DAG of the fixture: two merges, a release branch merged back, then a linear history. */
const PARENTS: number[][] = [
  [1],
  [2, 8],
  [3],
  [4],
  [5],
  [6],
  [7],
  [9],
  [9],
  [10],
  [11],
  [12, 16],
  [13],
  [14],
  [15],
  [17],
  [17],
  [18],
  [19],
  [20],
  [21],
];

/** Commits carrying a ref decoration (index -> full ref names). */
function refNamesOf(index: number, featureBranch: string): string[] {
  switch (index) {
    case 0:
      return ['HEAD', 'refs/heads/main'];
    case 1:
      return ['refs/remotes/origin/main'];
    case 2:
      return ['refs/tags/v0.1.1'];
    case 3:
      return [`refs/heads/${featureBranch}`];
    case 8:
      return ['refs/heads/release/2.x', 'refs/remotes/origin/release/2.x'];
    case 9:
      return ['refs/tags/v0.1.0'];
    case 12:
      return ['refs/heads/fix/splitter-flicker'];
    default:
      return [];
  }
}

/** Changed files of one commit (deterministic, 2-4 files, no duplicates within the commit). */
function changesOf(index: number, pool: string[]): Change[] {
  const count = 2 + (index % 3);
  const start = (index * 3) % pool.length;
  const statuses: Change['status'][] = ['M', 'M', 'A', 'M', 'D', 'R'];
  const out: Change[] = [];
  for (let k = 0; k < count; k++) {
    const path = pool[(start + k) % pool.length];
    if (out.some((c) => c.path === path)) continue;
    const status = statuses[(index + k) % statuses.length];
    out.push({
      root: MOCK_ROOT,
      path,
      status,
      oldPath: status === 'R' ? path.replace(/([^/]+)$/, 'old-$1') : undefined,
      additions: 4 + ((index * 7 + k * 13) % 42),
      deletions: status === 'A' ? 0 : (index + k * 3) % 17,
      binary: false,
    });
  }
  return out;
}

/** Lays the commit DAG out on lanes (`GraphRow` per row, newest first). */
function layoutGraph(commits: MockCommit[]): GraphRow[] {
  const lanes: (string | null)[] = [];
  const rows: GraphRow[] = [];
  for (const commit of commits) {
    let lane = lanes.indexOf(commit.hash);
    if (lane < 0) {
      const free = lanes.indexOf(null);
      if (free >= 0) {
        lane = free;
      } else {
        lane = lanes.length;
        lanes.push(null);
      }
      lanes[lane] = commit.hash;
    }
    const edges: GraphEdge[] = [];
    // Branches merged back into this commit: a diagonal from the freed lane into the circle.
    for (let l = 0; l < lanes.length; l++) {
      if (l !== lane && lanes[l] === commit.hash) {
        edges.push({ fromLane: l, fromY: 0, toLane: lane, toY: 1, color: l });
        lanes[l] = null;
      }
    }
    // Lanes that keep running through this row.
    for (let l = 0; l < lanes.length; l++) {
      if (l !== lane && lanes[l]) edges.push({ fromLane: l, fromY: 0, toLane: l, toY: 2, color: l });
    }
    // Into the circle.
    edges.push({ fromLane: lane, fromY: 0, toLane: lane, toY: 1, color: lane });
    // Down to the parents.
    lanes[lane] = commit.parents[0] ?? null;
    if (commit.parents[0]) edges.push({ fromLane: lane, fromY: 1, toLane: lane, toY: 2, color: lane });
    for (let k = 1; k < commit.parents.length; k++) {
      const parent = commit.parents[k];
      let target = lanes.findIndex((h, i) => i !== lane && h === parent);
      if (target < 0) {
        const free = lanes.findIndex((h, i) => i !== lane && h === null);
        if (free >= 0) {
          target = free;
        } else {
          target = lanes.length;
          lanes.push(null);
        }
        lanes[target] = parent;
      }
      edges.push({ fromLane: lane, fromY: 1, toLane: target, toY: 2, color: target });
    }
    while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
    rows.push({ lane, color: lane, edges, width: Math.max(1, lanes.length) });
  }
  return rows;
}

function buildWorld(options: MockOptions): World {
  const featureBranch = options.stress
    ? 'feature/rebased-rs/pre-m3/very-long-team-ticket-name-with-many-segments-and-a-suffix'
    : 'feature/m3-ui-sandbox';
  const pool = options.stress ? [...STRESS_FILES, ...FILE_POOL] : FILE_POOL;
  const parents = [...PARENTS];
  const total = 64;
  for (let i = parents.length; i < total - 1; i++) parents.push([i + 1]);
  parents.push([]);

  const now = Math.floor(Date.now() / 1000);
  const commits: MockCommit[] = parents.map((parentIndexes, index) => {
    const author = AUTHORS[index % AUTHORS.length];
    const committer = AUTHORS[(index + 1) % AUTHORS.length];
    let subject = SUBJECTS[index % SUBJECTS.length];
    if (options.stress && index % 4 === 0) {
      subject += ' — and keep the whole workbench usable on a 1024x680 window without clipping any control';
    }
    return {
      hash: shortHash(index),
      parents: parentIndexes.map((p) => shortHash(p)),
      subject,
      body:
        index < 4
          ? `${subject}\n\nRefs: docs/CONTRACTS.md §7. The host answers over the routed instance scope and the\nshell keeps the last state of the window in localStorage.`
          : `${subject}\n\nSigned-off-by: ${author.name} <${author.email}>`,
      author,
      committer,
      date: commitTime(index, now),
      refs: refNamesOf(index, featureBranch),
      inHead: index !== 8 && index !== 16,
      signed: index % 9 === 0,
      files: changesOf(index, pool),
    };
  });

  const graph = layoutGraph(commits);
  const rows: RowData[] = commits.map((commit, index) => ({
    h: commit.hash,
    p: commit.parents,
    s: commit.subject,
    an: commit.author.name,
    ae: commit.author.email,
    at: commit.date,
    cn: commit.committer.name,
    ct: commit.date - 60,
    refs: commit.refs,
    g: graph[index],
    b: commit.inHead,
  }));

  const head: RepoHead = { branch: 'main', hash: commits[0].hash, detached: false, operation: 'none' };
  const refs: Ref[] = [
    {
      fullName: 'refs/heads/main',
      name: 'main',
      type: 'local',
      hash: commits[0].hash,
      current: true,
      upstream: 'origin/main',
      ahead: 2,
      behind: 1,
      date: commits[0].date,
    },
    {
      fullName: `refs/heads/${featureBranch}`,
      name: featureBranch,
      type: 'local',
      hash: commits[3].hash,
      upstream: `origin/${featureBranch}`,
      ahead: 3,
      behind: 0,
      date: commits[3].date,
    },
    {
      fullName: 'refs/heads/release/2.x',
      name: 'release/2.x',
      type: 'local',
      hash: commits[8].hash,
      ahead: 0,
      behind: 4,
      date: commits[8].date,
    },
    {
      fullName: 'refs/heads/fix/splitter-flicker',
      name: 'fix/splitter-flicker',
      type: 'local',
      hash: commits[12].hash,
      favorite: true,
      date: commits[12].date,
    },
    {
      fullName: 'refs/remotes/origin/main',
      name: 'origin/main',
      type: 'remote',
      remote: 'origin',
      hash: commits[1].hash,
      date: commits[1].date,
    },
    {
      fullName: `refs/remotes/origin/${featureBranch}`,
      name: `origin/${featureBranch}`,
      type: 'remote',
      remote: 'origin',
      hash: commits[3].hash,
      date: commits[3].date,
    },
    {
      fullName: 'refs/remotes/origin/release/2.x',
      name: 'origin/release/2.x',
      type: 'remote',
      remote: 'origin',
      hash: commits[8].hash,
      date: commits[8].date,
    },
    {
      fullName: 'refs/tags/v0.1.1',
      name: 'v0.1.1',
      type: 'tag',
      hash: commits[2].hash,
      favorite: true,
      date: commits[2].date,
    },
    { fullName: 'refs/tags/v0.1.0', name: 'v0.1.0', type: 'tag', hash: commits[9].hash, date: commits[9].date },
  ];

  const repo: RepoSummary = {
    root: MOCK_ROOT,
    name: 'rebased-rs',
    activeBranch: 'main',
    headShort: commits[0].hash.slice(0, 8),
    ahead: 2,
    behind: 1,
    hasTrackedChanges: true,
  };

  return { commits, rows, refs, head, repo, featureBranch };
}

// ---------------------------------------------------------------- log view settings / app state

// Mirrors the host defaults (`default_log_settings`, rebased-core) with the panes an audit wants to
// see turned on: the branches pane starts collapsed like in the real app (its left stripe re-opens
// it), and the embedded diff preview / details panel are shown.
const LOG_SETTINGS: LogUiSettings = {
  showBranches: false,
  columns: { author: true, date: true, hash: true, signature: true },
  columnWidths: { author: 120, date: 130, hash: 84, signature: 64 },
  compactRefs: true,
  showTagNames: false,
  showLongEdges: false,
  preferCommitDate: false,
  refsOnLeft: false,
  showDetails: true,
  showRootNames: false,
  highlightMyCommits: true,
  highlightMergeCommits: true,
  highlightCurrentBranch: true,
  changesGroupByDirectory: true,
  changesGroupByRepository: true,
  showOnlyAffectedChanges: false,
  showDiffPreview: true,
  diffPreviewLocation: 'bottom',
  diffUnified: false,
  diffCollapseUnchanged: true,
  diffPreviewSize: 220,
  branchesGroupByDirectory: true,
  branchesGroupByRepository: true,
  branchesShowTags: true,
  branchesSingleClickFilter: false,
  branchesSingleClickNavigate: true,
  showMyBranches: false,
  rightWidth: 320,
  branchesWidth: 200,
};

const APP_SETTINGS: AppSettings = {
  gitPath: null,
  themeMode: 'auto',
  consoleLineLimit: 5000,
  externalEditor: 'auto',
  customEditorCommand: null,
  externalTerminal: 'auto',
  customTerminalCommand: null,
};

// ---------------------------------------------------------------- file diff fixture

type DiffOp = { t: DiffLine['t']; s: string };

/** Unified-diff script of a realistic TypeScript edit (three change clusters). */
const TS_DIFF_OPS: DiffOp[] = [
  { t: ' ', s: '// Per-tab store of a Git log tab (docs/CONTRACTS.md §2.3 / §7).' },
  { t: ' ', s: "import { createContext } from 'preact';" },
  { t: ' ', s: "import { commands } from '../lib/rpc';" },
  { t: ' ', s: "import type { DetailsResult, RowData, RowsResult } from '../types/bindings';" },
  { t: ' ', s: '' },
  { t: '-', s: 'const CHUNK = 200;' },
  { t: '+', s: 'const CHUNK = 200;' },
  { t: '+', s: '/** Chunk RPCs in flight at once: Cmd+A must not flood the bridge. */' },
  { t: '+', s: 'const CHUNK_BATCH = 4;' },
  { t: ' ', s: '' },
  { t: ' ', s: '/** State of one log tab; components subscribe to the slices they render. */' },
  { t: ' ', s: 'export class LogStore {' },
  { t: ' ', s: '  readonly tabId: string;' },
  { t: ' ', s: '  total = 0;' },
  { t: ' ', s: '  done = false;' },
  { t: ' ', s: '  loading = true;' },
  { t: ' ', s: '  rows = new Map<number, RowData>();' },
  { t: ' ', s: '' },
  { t: ' ', s: '  constructor(tabId: string) {' },
  { t: ' ', s: '    this.tabId = tabId;' },
  { t: ' ', s: '  }' },
  { t: ' ', s: '' },
  { t: ' ', s: '  async ensureRows(start: number, end: number) {' },
  { t: ' ', s: '    const gen = this.generation;' },
  { t: ' ', s: '    const last = Math.floor(Math.max(0, end - 1) / CHUNK);' },
  { t: '-', s: '    for (let c = 0; c <= last; c++) {' },
  { t: '-', s: '      await this.fetchChunk(c, gen);' },
  { t: '-', s: '    }' },
  { t: '+', s: '    const chunks = Array.from({ length: last + 1 }, (_, c) => c);' },
  { t: '+', s: '    for (let k = 0; k < chunks.length; k += CHUNK_BATCH) {' },
  { t: '+', s: '      const batch = chunks.slice(k, k + CHUNK_BATCH);' },
  { t: '+', s: '      await Promise.all(batch.map(c => this.fetchChunk(c, gen)));' },
  { t: '+', s: '    }' },
  { t: ' ', s: '  }' },
  { t: ' ', s: '' },
  { t: ' ', s: '  private fetchChunk(chunk: number, gen: number) {' },
  { t: ' ', s: '    return commands' },
  { t: ' ', s: "      .logTabCall(this.tabId, { method: 'rows', params: { start: chunk * CHUNK, count: CHUNK } })" },
  { t: ' ', s: '      .then(res => {' },
  { t: ' ', s: '        if (gen !== this.generation) return;' },
  { t: '-', s: '        this.total = res.total;' },
  { t: '-', s: '        this.done = res.done;' },
  { t: '+', s: '        this.total = res.total;' },
  { t: '+', s: '        this.done = res.done;' },
  { t: '+', s: '        this.error = res.error;' },
  { t: ' ', s: '      });' },
  { t: ' ', s: '  }' },
  { t: ' ', s: '' },
  { t: ' ', s: '  async loadDetails() {' },
  { t: ' ', s: '    const hashes = [...this.selection];' },
  {
    t: ' ',
    s: "    const d = await commands.logTabCall(this.tabId, { method: 'details', params: { hashes } }) as DetailsResult;",
  },
  { t: ' ', s: '    this.details = d;' },
  { t: ' ', s: "    this.emit(['details']);" },
  { t: ' ', s: '  }' },
  { t: ' ', s: '}' },
];

/** Unified-diff script of a CSS edit (two change clusters). */
const CSS_DIFF_OPS: DiffOp[] = [
  { t: ' ', s: '.merge-toolbar {' },
  { t: ' ', s: '  display: flex;' },
  { t: ' ', s: '  align-items: center;' },
  { t: ' ', s: '  gap: var(--space-1);' },
  { t: '-', s: '  padding: 0 var(--space-2);' },
  { t: '+', s: '  padding: 0 var(--space-2);' },
  { t: '+', s: '  min-height: var(--toolbar-height);' },
  { t: ' ', s: '  height: var(--toolbar-height);' },
  { t: ' ', s: '  background: var(--bg-chrome);' },
  { t: '-', s: '  border-bottom: 1px solid var(--border);' },
  { t: '+', s: '  border-bottom: var(--hairline) solid var(--border);' },
  { t: ' ', s: '}' },
  { t: ' ', s: '' },
  { t: ' ', s: '.mg-title {' },
  { t: ' ', s: '  overflow: hidden;' },
  { t: ' ', s: '  text-overflow: ellipsis;' },
  { t: ' ', s: '  white-space: nowrap;' },
  { t: '-', s: '  font-size: 12px;' },
  { t: ' ', s: '}' },
  { t: '+', s: '' },
  { t: '+', s: '.mg-title b {' },
  { t: '+', s: '  font-weight: 600;' },
  { t: '+', s: '  color: var(--text-primary);' },
  { t: '+', s: '}' },
];

/** One hunk slice [start, end) of the script, with IntelliJ-style 1-based line numbers. */
function hunkOf(ops: DiffOp[], start: number, end: number): DiffHunk {
  let oldBefore = 0;
  let newBefore = 0;
  for (let i = 0; i < start; i++) {
    if (ops[i].t !== '+') oldBefore++;
    if (ops[i].t !== '-') newBefore++;
  }
  const lines: DiffLine[] = ops.slice(start, end).map((op) => ({ t: op.t, s: op.s }));
  const oldLines = lines.filter((l) => l.t !== '+').length;
  const newLines = lines.filter((l) => l.t !== '-').length;
  return {
    oldStart: oldLines ? oldBefore + 1 : oldBefore,
    oldLines,
    newStart: newLines ? newBefore + 1 : newBefore,
    newLines,
    lines,
  };
}

/** Splits a unified-diff script into hunks with `context` unchanged lines around each cluster. */
function makeHunks(ops: DiffOp[], context: number): { hunks: DiffHunk[]; oldTotal: number; newTotal: number } {
  const oldTotal = ops.filter((op) => op.t !== '+').length;
  const newTotal = ops.filter((op) => op.t !== '-').length;
  const ctx = Math.max(0, Math.min(context, ops.length));
  const hunks: DiffHunk[] = [];
  let i = 0;
  while (i < ops.length) {
    if (ops[i].t === ' ') {
      i++;
      continue;
    }
    const start = Math.max(0, i - ctx);
    let end = i;
    let trailing = 0;
    while (end < ops.length && (ops[end].t !== ' ' || trailing < ctx)) {
      if (ops[end].t === ' ') trailing++;
      else trailing = 0;
      end++;
    }
    hunks.push(hunkOf(ops, start, end));
    i = end;
  }
  if (!hunks.length) hunks.push(hunkOf(ops, 0, ops.length));
  return { hunks, oldTotal, newTotal };
}

function buildFileDiff(path: string, context: number): FileDiffResult {
  if (/\.(png|jpg|jpeg|gif|webp|ico|pdf)$/i.test(path)) {
    return { path, binary: true, hunks: [], oldTotal: 0, newTotal: 0 };
  }
  const ops = path.endsWith('.css') ? CSS_DIFF_OPS : TS_DIFF_OPS;
  const { hunks, oldTotal, newTotal } = makeHunks(ops, context);
  return { path, binary: false, hunks, oldTotal, newTotal, tooLarge: false };
}

// ---------------------------------------------------------------- blame fixture

const BLAME_LINES: string[] = [
  "import { useEffect, useState } from 'preact/hooks';",
  "import { commands } from '../lib/rpc';",
  '',
  'export interface RepoState {',
  '  root: string;',
  '  branch: string;',
  '}',
  '',
  '/** Current repository root of the workbench shell. */',
  'export function useRepoRoot(): string {',
  "  const [root, setRoot] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setRoot(s.activeRepo?.root ?? ''));",
  '  }, []);',
  '  return root;',
  '}',
  '',
  'export function useBranch(): string {',
  "  const [branch, setBranch] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setBranch(s.activeRepo?.activeBranch ?? ''));",
  '  }, []);',
  '  return branch;',
  '}',
];

// ---------------------------------------------------------------- three-way merge fixture

const MERGE_BASE: string[] = [
  "import { useEffect, useState } from 'preact/hooks';",
  "import { commands } from '../lib/rpc';",
  '',
  'export interface RepoState {',
  '  root: string;',
  '  branch: string;',
  '}',
  '',
  '/** Current repository root of the workbench shell. */',
  'export function useRepoRoot(): string {',
  "  const [root, setRoot] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setRoot(s.activeRepo?.root ?? ''));",
  '  }, []);',
  '  return root;',
  '}',
  '',
  'export function useBranch(): string {',
  "  const [branch, setBranch] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setBranch(s.activeRepo?.activeBranch ?? ''));",
  '  }, []);',
  '  return branch;',
  '}',
];

const MERGE_LEFT: string[] = [
  "import { useEffect, useState } from 'preact/hooks';",
  "import { commands } from '../lib/rpc';",
  '',
  'export interface RepoState {',
  '  root: string;',
  '  branch: string;',
  '}',
  '',
  '/**',
  ' * Current repository root of the workbench shell.',
  ' * The host answers `repoRoot` once per window.',
  ' */',
  'export function useRepoRoot(): string {',
  "  const [root, setRoot] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setRoot(s.activeRepo?.root ?? '')).catch(() => undefined);",
  '  }, []);',
  '  return root.trim();',
  '}',
  '',
  'export function useBranch(): string {',
  "  const [branch, setBranch] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setBranch(s.activeRepo?.activeBranch ?? ''));",
  '  }, []);',
  '  return branch;',
  '}',
];

const MERGE_RIGHT: string[] = [
  "import { useEffect, useState } from 'preact/hooks';",
  "import { commands } from '../lib/rpc';",
  '',
  'export interface RepoState {',
  '  root: string;',
  '  branch: string;',
  '}',
  '',
  '/** Current repository root of the workbench shell. */',
  'export function useRepoRoot(): string {',
  "  const [root, setRoot] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setRoot(s.activeRepo?.root ?? '')).catch(() => undefined);",
  '  }, []);',
  "  return root || 'unknown';",
  '}',
  '',
  'export function useBranch(): string {',
  "  const [branch, setBranch] = useState('');",
  '  useEffect(() => {',
  "    void commands.appGetState().then(s => setBranch(s.activeRepo?.activeBranch ?? ''));",
  '  }, []);',
  '  return branch;',
  '}',
  '',
  'export function useRepos(): string[] {',
  '  const [repos, setRepos] = useState<string[]>([]);',
  '  useEffect(() => {',
  '    void commands.appGetState().then(s => setRepos(s.repos.map(r => r.root)));',
  '  }, []);',
  '  return repos;',
  '}',
];

const MERGE_SETTINGS: MergeSettings = {
  highlight: 'words',
  ignore: 'none',
  syncScroll: true,
  autoApply: false,
  collapseUnchanged: true,
};

function titleParts(text: string, bold?: string): TitlePart[] {
  return bold ? [{ text }, { text: bold, bold: true }] : [{ text }];
}

// ---------------------------------------------------------------- the mock host

type Params = Record<string, unknown>;

const str = (value: unknown): string | undefined => (typeof value === 'string' ? value : undefined);
const num = (value: unknown): number | undefined => (typeof value === 'number' ? value : undefined);
const arr = <T>(value: unknown): T[] => (Array.isArray(value) ? (value as T[]) : []);

const fileKey = (root: string, path: string) => `${root}\u0000${path}`;

/** Repository-relative paths the sandbox `repo.listFiles` serves (on top of the changed files). */
const MOCK_REPO_PATHS: string[] = [
  'README.md',
  'docs/CONTRACTS.md',
  'package.json',
  'src-tauri/src/handlers/repo.rs',
  'web/public/icons/general/edit.svg',
  'web/src/diff/cmTheme.ts',
  'web/src/file/FileViewer.tsx',
  'web/src/lib/base.css',
  'web/src/lib/quickOpen.ts',
  'web/src/shell/App.tsx',
  'web/src/shell/QuickOpenModal.tsx',
  'web/src/types/bindings.ts',
];

/** Sandbox document of the rich media preview: headings, tasks, a table, a fence and a diagram. */
const MOCK_MARKDOWN = [
  '# Sandbox preview',
  '',
  'Rendered by the **rich media preview** of `web/src/preview`: tokens become VNodes, so a document',
  'never injects markup of its own.',
  '',
  '## Lists and tables',
  '',
  '- [x] headings, quotes and tables',
  '- [ ] record the diagram theme',
  '',
  '| File | Kind |',
  '|:-----|-----:|',
  '| README.md | markdown |',
  '| flow.mmd | mermaid |',
  '',
  '> A blockquote keeps the reading rhythm of the IntelliJ docs.',
  '',
  '```ts',
  "export const preview = 'ok';",
  '```',
  '',
  '```mermaid',
  'graph TD; A[Markdown] --> B[Preview]; B --> C{Theme}; C -->|dark| D[Dark]; C -->|light| E[Light];',
  '```',
  '',
].join('\n');

/** Sandbox CSV of the preview table (quoted field included, so the parser is exercised). */
const MOCK_CSV = [
  'name,kind,size',
  'README.md,markdown,412',
  'flow.mmd,mermaid,64',
  '"logo, large.svg",image,1024',
  'notes.txt,text,0',
  '',
].join('\n');

/** Sandbox SVG: valid markup, rendered as an image by the preview (never injected as DOM). */
const MOCK_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="48" viewBox="0 0 160 48">' +
  '<rect width="160" height="48" rx="6" fill="#3574f0"/>' +
  '<text x="80" y="30" font-family="Inter, sans-serif" font-size="14" fill="#ffffff" text-anchor="middle">rebased</text></svg>';

/** Deterministic sandbox text of `repo.readFile` (long enough to scroll, stable across reloads). */
function mockFileText(path: string): string {
  const lower = path.toLowerCase();
  // The rich media preview paths answer content that actually exercises their surface.
  if (lower.endsWith('.md') || lower.endsWith('.mdx') || lower.endsWith('.markdown')) return MOCK_MARKDOWN;
  if (lower.endsWith('.csv')) return MOCK_CSV;
  if (lower.endsWith('.tsv')) return MOCK_CSV.replace(/,/g, '\t');
  if (lower.endsWith('.svg')) return MOCK_SVG;
  if (lower.endsWith('.mmd') || lower.endsWith('.mermaid')) return 'graph LR; A[Markdown] --> B[Preview];';
  const name = path.slice(path.lastIndexOf('/') + 1);
  const crates = ['rebased-core', 'rebased-types', 'rebased-git', 'rebased-web'];
  const out: string[] = [
    '// ' + path,
    '// Sandbox content served by web/src/dev/mockTauri.ts (repo.readFile).',
    '',
    "import { useMemo } from 'preact/hooks';",
    '',
    "export const FILE = '" + name + "';",
    '',
    'export interface SandboxOptions {',
    '  root: string;',
    '  paths: string[];',
    '}',
    '',
    'export function sandboxLabel(options: SandboxOptions): string {',
    '  return options.root + ": " + options.paths.length + " files";',
    '}',
    '',
  ];
  for (let i = 0; i < 30; i++) out.push('// line ' + (i + 1) + ' of ' + name + ' — ' + crates[i % crates.length]);
  return out.join('\n');
}

/**
 * Standard RFC 4648 base64 of the UTF-8 bytes of `text` — the counterpart of
 * the backend `repo.readFileBytes` payload (no `btoa`: the mock also runs in
 * Node / jsdom).
 */
function base64Of(text: string): string {
  const table = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const bytes = new TextEncoder().encode(text);
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
    const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
    const triple = (b0 << 16) | (b1 << 8) | b2;
    out += table[(triple >> 18) & 63] + table[(triple >> 12) & 63];
    out += i + 1 < bytes.length ? table[(triple >> 6) & 63] : '=';
    out += i + 2 < bytes.length ? table[triple & 63] : '=';
  }
  return out;
}

/** Decoded byte length of a standard base64 payload (padding aware). */
function base64ByteLength(payload: string): number {
  const padding = payload.endsWith('==') ? 2 : payload.endsWith('=') ? 1 : 0;
  return (payload.length * 3) / 4 - padding;
}

/** 1×1 transparent PNG served by `repo.readFileBytes` for the binary sandbox files. */
const MOCK_BINARY_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';

/** Detected MIME of the sandbox `repo.readFileBytes` payload (extension driven, like the backend). */
function mockMimeFromPath(path: string): string | null {
  const match = /\.([A-Za-z0-9]+)$/.exec(path);
  switch (match?.[1].toLowerCase()) {
    case 'svg':
      return 'image/svg+xml';
    case 'png':
      return 'image/png';
    case 'jpg':
    case 'jpeg':
      return 'image/jpeg';
    case 'gif':
      return 'image/gif';
    case 'webp':
      return 'image/webp';
    case 'ico':
      return 'image/x-icon';
    case 'bmp':
      return 'image/bmp';
    case 'avif':
      return 'image/avif';
    case 'md':
    case 'mdx':
      return 'text/markdown';
    default:
      return null;
  }
}

/** A realistic `__TAURI_INTERNALS__`: typed `bindings.ts` commands + kebab-case event channels + window metadata. */
class MockHost {
  private readonly world: World;
  private readonly options: MockOptions;
  private readonly callbacks = new Map<number, (data: unknown) => void>();
  private readonly listeners = new Map<string, number[]>();
  private readonly consoleHistory: ConsoleLineEvent[];
  private readonly uiState = new Map<string, unknown>();
  private nextCallback = 1;
  private tabSeq = 0;
  private readonly tabs = new Map<string, { mode: 'log' | 'history' | 'compare'; title: string }>();
  private theme: ThemeData;
  private appSettings: AppSettings = { ...APP_SETTINGS };
  private logSettings: LogUiSettings = { ...LOG_SETTINGS };
  private readonly files: Change[];
  /** Working-tree content of the sandbox `repo.*` scope; `writeFile` updates it for this session. */
  private readonly repoContent = new Map<string, { content: string; mtimeMs: number }>();

  constructor(options: MockOptions) {
    this.options = options;
    this.world = buildWorld(options);
    this.theme = { themeClass: options.dark ? 'ij-dark' : 'ij-light', dark: options.dark };
    const root = MOCK_ROOT;
    const now = Date.now();
    this.consoleHistory = [
      { kind: 'cmd', text: 'git status --porcelain=v2 --branch', repoRoot: root, ts: now - 42_000 },
      { kind: 'out', text: '## branch.oid 9f2a1c93e1a0b7d4c8f5e6a2b3c4d5e6f7a8b9c0', repoRoot: root, ts: now - 41_900 },
      { kind: 'out', text: '## branch.head main', repoRoot: root, ts: now - 41_880 },
      {
        kind: 'out',
        text: '1 .M N... 100644 100644 100644 3f2a1c9 8b7d2e1 web/src/log/store.ts',
        repoRoot: root,
        ts: now - 41_860,
      },
      { kind: 'out', text: '? design/mockups/sandbox-notes.md', repoRoot: root, ts: now - 41_840 },
      { kind: 'done', text: 'exit 0', repoRoot: root, exitCode: 0, ts: now - 41_800 },
    ];
    this.files = [
      { root, path: 'web/src/log/store.ts', status: 'M', index: ' ', workTree: 'M', additions: 24, deletions: 6 },
      {
        root,
        path: 'web/src/shell/TopToolbar.tsx',
        status: 'M',
        index: ' ',
        workTree: 'M',
        additions: 9,
        deletions: 3,
      },
      {
        root,
        path: options.stress ? STRESS_FILES[0] : 'web/src/diff/DiffViewer.tsx',
        status: 'M',
        index: ' ',
        workTree: 'M',
        additions: 41,
        deletions: 12,
      },
      { root, path: 'web/src/merge/controller.ts', status: 'M', index: ' ', workTree: 'M', additions: 7, deletions: 7 },
      { root, path: 'docs/CONTRACTS.md', status: 'A', index: 'A', workTree: ' ', additions: 62, deletions: 0 },
      { root, path: 'web/src/lib/base.css', status: 'M', index: ' ', workTree: 'M', additions: 12, deletions: 4 },
    ];
  }

  // ------------------------------------------------------------ internals

  internals() {
    return {
      invoke: (cmd: string, args?: unknown) => this.invoke(cmd, args),
      transformCallback: (callback: (data: unknown) => void, once = false) => this.transformCallback(callback, once),
      unregisterCallback: (id: number) => this.callbacks.delete(id),
      runCallback: (id: number, data?: unknown) => this.callbacks.get(id)?.(data),
      callbacks: this.callbacks,
      metadata: {
        currentWindow: { label: 'main' },
        currentWebview: { label: 'main', windowLabel: 'main' },
      },
      convertFileSrc: (path: string) => path,
      plugins: { path: { sep: '/', delimiter: ':' } },
    };
  }

  private transformCallback(callback: (data: unknown) => void, once: boolean): number {
    const id = this.nextCallback++;
    this.callbacks.set(id, (data) => {
      if (once) this.callbacks.delete(id);
      callback(data);
    });
    return id;
  }

  private async invoke(cmd: string, args?: unknown): Promise<unknown> {
    const a = (args ?? {}) as Params;
    if (cmd === 'plugin:event|listen') {
      const event = str((args as Params | undefined)?.event) ?? '';
      const handler = num((args as Params | undefined)?.handler) ?? 0;
      const ids = this.listeners.get(event) ?? [];
      this.listeners.set(event, [...ids, handler]);
      return handler;
    }
    if (cmd === 'plugin:event|unlisten') {
      const event = str((args as Params | undefined)?.event) ?? '';
      const eventId = num((args as Params | undefined)?.eventId);
      this.listeners.set(
        event,
        (this.listeners.get(event) ?? []).filter((id) => id !== eventId),
      );
      return null;
    }
    if (cmd === 'plugin:event|emit' || cmd === 'plugin:event|emit_to') return null;
    if (cmd === 'plugin:clipboard-manager|read_text') return '';
    // Every typed `#[tauri::command]` generated in web/src/types/bindings.ts. The arguments arrive
    // under the exact generated keys (`params`, `tabId`, `dialogId`, `winId`, `payload`, ...), and a
    // `Result<T, RpcError>` failure rejects with the same `{ code, message, cancelled? }` object the
    // legacy dispatcher threw (lib/rpc.ts `toRpcError` normalizes it).
    return this.typedCommand(cmd, a);
  }

  /**
   * Maps a typed snake_case command back onto the frozen legacy method table so the sandbox keeps
   * answering the same fixture data. Dialog instances are not simulated in `?mock=1`, so every
   * `dialog_*` command is a no-op (the dialogs render from their own props).
   */
  private typedCommand(cmd: string, a: Params): unknown {
    // Generated bindings wrap single-struct args as `{ params }`; accept a flat params object too
    // (the UI scenarios call the raw invoke directly), so both shapes resolve to the same fixture.
    const p = (a.params ?? a) as Params;
    const tabId = str(a.tabId) ?? '';
    const camel = (rest: string) => rest.replace(/_([a-z])/g, (_m, c: string) => c.toUpperCase());
    // Generic bridge of the per-tab method router: `log_tab_call(tabId, { method, params })`.
    if (cmd === 'log_tab_call') {
      const call = (a.params ?? {}) as { method?: unknown; params?: unknown };
      return this.logTab(tabId, str(call.method) ?? '', (call.params ?? {}) as Params);
    }
    if (cmd.startsWith('dialog_')) return null;
    if (cmd.startsWith('app_')) return this.app(camel(cmd.slice(4)), p);
    if (cmd.startsWith('repo_')) return this.repo(camel(cmd.slice(5)), p);
    if (cmd.startsWith('diff_')) return this.diff(camel(cmd.slice(5)), p);
    if (cmd.startsWith('blame_')) return this.diff(camel(cmd.slice(6)), p);
    if (cmd.startsWith('branches_')) {
      if (cmd === 'branches_ready') this.emit('branches', 'state', this.branchesState());
      if (cmd === 'branches_fetch') this.emit('branches', 'fetching', false);
      return this.branches(camel(cmd.slice(9)), p);
    }
    if (cmd.startsWith('ops_')) return this.ops(camel(cmd.slice(4)), p);
    if (cmd.startsWith('commit_')) {
      if (cmd === 'commit_ready') this.emit('commit', 'state', this.commitState());
      return this.commit(camel(cmd.slice(7)), p);
    }
    if (cmd === 'log_open_tab' || cmd === 'log_close_tab') return this.logBase(camel(cmd.slice(4)), p);
    if (cmd.startsWith('log_')) return this.logTab(tabId, camel(cmd.slice(4)), p);
    if (cmd.startsWith('merge_')) return this.merge(camel(cmd.slice(6)), p);
    return null;
  }

  /** Emits the typed `tauri_specta::Event` channel payloads. */
  private emit(scope: string, name: string, data: unknown) {
    const typed = (channel: string, payload: unknown) => {
      for (const id of [...(this.listeners.get(channel) ?? [])]) {
        this.callbacks.get(id)?.({ event: channel, id, payload });
      }
    };
    const d = (data ?? {}) as Params;
    switch (`${scope}\u0000${name}`) {
      case 'app\u0000repos':
        typed('app-repos-event', { repos: data });
        break;
      case 'app\u0000activeRepo':
        typed('app-active-repo-event', { root: data });
        break;
      case 'app\u0000theme':
        typed('app-theme-event', { theme: data });
        break;
      case 'app\u0000toast':
        typed('app-toast-event', { toast: data });
        break;
      case 'app\u0000console':
        typed('app-console-event', { line: data });
        break;
      case 'app\u0000dialog:open':
        typed('app-dialog-open-event', { dialogId: d.dialogId, kind: d.kind, props: d.props ?? null });
        break;
      case 'app\u0000dialog:close':
        typed('app-dialog-close-event', { dialogId: d.dialogId });
        break;
      case 'commit\u0000state':
        typed('commit-state-event', { state: data });
        break;
      case 'branches\u0000state':
        typed('branches-state-event', { state: data });
        break;
      case 'branches\u0000fetching':
        typed('branches-fetching-event', { fetching: data });
        break;
      default:
        break;
    }
    if (scope === 'app' && name.startsWith('menu:')) typed('app-menu-event', { name });
    if (scope.startsWith('log:')) {
      const tabId = scope.slice(4);
      switch (name) {
        case 'refresh':
          typed('log-refresh-event', { tabId, event: data });
          break;
        case 'settings':
          typed('log-settings-event', { tabId, settings: data });
          break;
        case 'loading':
          typed('log-loading-event', { tabId, loading: data });
          break;
        case 'optionsChanged':
          typed('log-options-changed-event', { tabId, options: d.options, total: d.total, done: d.done, gen: d.gen });
          break;
        case 'filtersReset':
          typed('log-filters-reset-event', { tabId, filters: d.filters ?? data });
          break;
        case 'signature':
          typed('log-signature-event', { tabId, signatures: d.signatures ?? data });
          break;
        case 'selectCommit':
          typed('log-select-commit-event', { tabId, hash: d.hash, index: d.index, total: d.total });
          break;
        default:
          break;
      }
    }
    if (scope.startsWith('dialog:') && name === 'rows')
      typed('dialog-rows-event', { dialogId: scope.slice(7), rows: data });
    if (scope.startsWith('merge:') && name === 'merge:closeRequested')
      typed('merge-close-requested-event', { sessionId: scope.slice(6) });
  }

  // ------------------------------------------------------------ domain handlers

  private app(method: string, params: Params): unknown {
    const { repo, refs } = this.world;
    switch (method) {
      case 'getState':
        return this.appState();
      case 'getConsoleHistory':
        return this.consoleHistory;
      case 'updateSettings': {
        const patch = (params.partial ?? params) as Partial<AppSettings>;
        this.appSettings = { ...this.appSettings, ...patch };
        return this.appSettings;
      }
      case 'kvGet': {
        const key = str(params.key) ?? '';
        return this.uiState.get(key) ?? null;
      }
      case 'kvSet':
        this.uiState.set(str(params.key) ?? '', params.value);
        return null;
      case 'setActiveRepo': {
        const root = str(params.root) ?? repo.root;
        this.emit('app', 'activeRepo', root);
        return { root };
      }
      case 'pickAndOpenRepo':
        return repo;
      case 'openRepo':
        return repo;
      case 'closeRepo':
        this.emit('app', 'repos', []);
        return null;
      case 'clearConsole':
        this.consoleHistory.length = 0;
        return null;
      case 'getBranches':
        return refs;
      default:
        return null;
    }
  }

  private appState(): AppState {
    const recent: RecentRepo[] = [{ root: MOCK_ROOT, name: 'rebased-rs', lastOpenedAt: Date.now() - 3_600_000 }];
    return {
      repos: [this.world.repo],
      recentRepos: recent,
      activeRepo: this.world.repo,
      theme: this.theme,
      settings: this.appSettings,
    };
  }

  // ------------------------------------------------------------ log (base + instance scope)

  private logBase(method: string, params: Params): unknown {
    switch (method) {
      case 'openTab': {
        const tabId = `mock-${++this.tabSeq}`;
        const mode = (str(params.mode) as 'log' | 'history' | 'compare' | undefined) ?? 'log';
        this.tabs.set(tabId, { mode, title: mode === 'log' ? 'Log' : mode === 'history' ? 'File History' : 'Compare' });
        return this.logInit(tabId, mode, params);
      }
      case 'closeTab':
        this.tabs.delete(str(params.tabId) ?? '');
        return null;
      default:
        return null;
    }
  }

  private logInit(tabId: string, mode: 'log' | 'history' | 'compare', params: Params): LogInit {
    const { refs, head, repo, featureBranch } = this.world;
    const logRepo: LogRepo = { root: repo.root, name: repo.name, head, color: 0 };
    const filters = (params.filters ?? {}) as Partial<LogFilters>;
    const options = (params.options ?? {}) as Partial<LogOptions>;
    const compare = mode === 'compare' ? { ref: 'main', with: `origin/${featureBranch}` } : undefined;
    return {
      tabId,
      mode,
      title:
        mode === 'log'
          ? `Log: ${repo.name}`
          : mode === 'history'
            ? `File History: ${MOCK_DIFF_PATH}`
            : 'Compare Branches',
      repos: [logRepo],
      multi: false,
      root: repo.root,
      refs,
      head,
      filters: {
        branches: arr<string>(filters.branches),
        users: arr<string>(filters.users),
        paths: arr<string>(filters.paths),
        text: str(filters.text) ?? '',
        regex: filters.regex === true,
        matchCase: filters.matchCase === true,
        since: num(filters.since),
        until: num(filters.until),
        follow: filters.follow === true,
        roots: arr<string>(filters.roots),
      },
      options: {
        sort: options.sort === 'date' ? 'date' : 'topo',
        firstParent: options.firstParent === true,
        noMerges: options.noMerges === true,
        collapseLinear: options.collapseLinear === true,
      },
      settings: this.logSettings,
      me: ME,
      compare,
      select: str(params.select),
    };
  }

  private logTab(tabId: string, method: string, params: Params): unknown {
    const { rows, refs, head, repo } = this.world;
    const history = this.tabs.get(tabId)?.mode === 'history';
    const visible = history ? rows.filter((r) => r.h === rows[3].h || r.h === rows[0].h) : rows;
    switch (method) {
      case 'rows': {
        const start = Math.max(0, num(params.start) ?? 0);
        const count = Math.max(0, num(params.count) ?? 200);
        const slice = visible.slice(start, start + count);
        const result: RowsResult = { start, rows: slice, total: visible.length, done: true, gen: 1 };
        return result;
      }
      case 'details': {
        const hashes = arr<string>(params.hashes);
        return this.details(hashes);
      }
      case 'fileDiff':
        return buildFileDiff(str(params.path) ?? MOCK_DIFF_PATH, num(params.context) ?? 3);
      case 'signatures': {
        const map: Record<string, SignatureInfo> = {};
        for (const hash of arr<string>(params.hashes)) {
          const commit = this.world.commits.find((c) => c.hash === hash);
          map[hash] = commit?.signed
            ? {
                status: 'G',
                signer: `${commit.author.name} <${commit.author.email}>`,
                key: hash.slice(0, 8).toUpperCase(),
              }
            : { status: 'N' };
        }
        return map;
      }
      case 'authors':
        return AUTHORS.map((a) => `${a.name} <${a.email}>`);
      case 'myBranches':
        return [repo.activeBranch ?? 'main', 'release/2.x'];
      case 'cherryPicked':
        return { nonPicked: this.world.commits.slice(4, 7).map((c) => c.hash) };
      case 'context':
        return this.contextInfo(arr<string>(params.hashes));
      case 'containingBranches':
        return ['main', this.world.featureBranch, 'origin/main'];
      case 'findCommit': {
        const query = str(params.query) ?? '';
        const index = rows.findIndex((r) => r.h.startsWith(query) || r.s.toLowerCase().includes(query.toLowerCase()));
        return index >= 0 ? { index, hash: rows[index].h } : undefined;
      }
      case 'setFilters':
        return { total: visible.length, done: true, title: `Log: ${repo.name}`, gen: 1 };
      case 'setOptions':
        return { total: visible.length, done: true, gen: 1 };
      case 'setSettings': {
        const patch = (params.patch ?? {}) as Partial<LogUiSettings>;
        this.logSettings = { ...this.logSettings, ...patch };
        this.emit(`log:${tabId}`, 'settings', this.logSettings);
        return null;
      }
      case 'refresh': {
        this.emit(`log:${tabId}`, 'refresh', {
          refs,
          head,
          repos: [{ root: MOCK_ROOT, name: repo.name, head, color: 0 }],
          total: visible.length,
          done: true,
          gen: 2,
        });
        return null;
      }
      case 'selectRow': {
        const hash = str(params.hash);
        const index = hash ? rows.findIndex((r) => r.h === hash) : -1;
        if (index >= 0) this.emit(`log:${tabId}`, 'selectCommit', { hash: rows[index].h, index, total: rows.length });
        return null;
      }
      case 'pickPaths':
        return [MOCK_DIFF_PATH, 'web/src/shell/App.tsx'];
      default:
        return null;
    }
  }

  // ------------------------------------------------- repo (listFiles / readFile / readFileBytes / writeFile)

  private repoEntry(path: string): { content: string; mtimeMs: number } {
    let entry = this.repoContent.get(path);
    if (!entry) {
      entry = { content: mockFileText(path), mtimeMs: Date.now() - 60_000 };
      this.repoContent.set(path, entry);
    }
    return entry;
  }

  private repoPaths(): string[] {
    const paths = new Set<string>(MOCK_REPO_PATHS);
    for (const change of this.files) paths.add(change.path);
    return [...paths].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  }

  private repo(method: string, params: Params): unknown {
    const path = str(params.path) ?? '';
    switch (method) {
      case 'listFiles': {
        const result: RepoListFilesResult = { root: MOCK_ROOT, files: this.repoPaths() };
        return result;
      }
      case 'readFile': {
        if (path.includes('..')) throw { code: 'repo.invalidPath', message: 'invalid path: ' + path, cancelled: false };
        // The raster / archive files are the binaries of the sandbox: the viewer's fallback notice
        // needs one. An SVG stays text there (it is editable source *and* previewable as an image).
        if (/\.(png|jpe?g|gif|ico|zip|woff2?)$/i.test(path)) {
          const result: RepoReadFileResult = {
            root: MOCK_ROOT,
            path,
            kind: 'binary',
            content: null,
            size: 48_213,
            mtimeMs: Date.now() - 120_000,
            mime: path.endsWith('.svg') ? 'image/svg+xml' : 'application/octet-stream',
            readonly: true,
          };
          return result;
        }
        const entry = this.repoEntry(path);
        const result: RepoReadFileResult = {
          root: MOCK_ROOT,
          path,
          kind: 'text',
          content: entry.content,
          size: entry.content.length,
          mtimeMs: entry.mtimeMs,
          mime: 'text/plain',
          readonly: false,
        };
        return result;
      }
      case 'readFileBytes': {
        if (path.includes('..')) throw { code: 'repo.invalidPath', message: 'invalid path: ' + path, cancelled: false };
        // Real binaries answer the 1×1 PNG payload; text (and SVG) answers its own bytes.
        const binary = /\.(png|jpe?g|gif|ico|bmp|avif|webp|zip|woff2?)$/i.test(path);
        const base64 = binary ? MOCK_BINARY_BASE64 : base64Of(this.repoEntry(path).content);
        const result: RepoReadFileBytesResult = {
          root: MOCK_ROOT,
          path,
          base64,
          size: base64ByteLength(base64),
          mime: mockMimeFromPath(path),
          tooLarge: false,
        };
        return result;
      }
      case 'writeFile': {
        const entry = this.repoEntry(path);
        const expected = num(params.expectedMtimeMs);
        // The documented optimistic lock: a stale `expectedMtimeMs` is the `file.conflict` error.
        if (expected !== undefined && expected !== entry.mtimeMs) {
          throw { code: 'file.conflict', message: 'File was modified on disk', cancelled: false };
        }
        const content = str(params.content) ?? '';
        const mtimeMs = Date.now();
        this.repoContent.set(path, { content, mtimeMs });
        const result: RepoWriteFileResult = { root: MOCK_ROOT, path, size: content.length, mtimeMs };
        return result;
      }
      default:
        return null;
    }
  }

  private details(hashes: string[]): DetailsResult {
    const { commits } = this.world;
    const picked = hashes.map((hash) => commits.findIndex((c) => c.hash === hash)).filter((i) => i >= 0);
    const indexes = picked.length ? picked : [0];
    const details: CommitDetails[] = indexes.map((index) => {
      const commit = commits[index];
      return {
        hash: commit.hash,
        parents: commit.parents,
        subject: commit.subject,
        authorName: commit.author.name,
        authorEmail: commit.author.email,
        authorDate: commit.date,
        committerName: commit.committer.name,
        committerEmail: commit.committer.email,
        commitDate: commit.date - 60,
        refs: commit.refs,
        root: MOCK_ROOT,
        body: commit.body,
        signature: commit.signed ? 'G' : 'N',
        signer: commit.signed ? `${commit.author.name} <${commit.author.email}>` : undefined,
      };
    });
    const first = commits[indexes[0]];
    return {
      details,
      changes: first.files,
      left: `${first.hash.slice(0, 8)}^`,
      right: first.hash.slice(0, 8),
    };
  }

  private contextInfo(hashes: string[]): ContextInfo {
    const { rows, head, refs } = this.world;
    const selected = hashes.map((h) => rows.find((r) => r.h === h)).filter((r): r is RowData => !!r);
    const single = selected.length === 1 ? selected[0] : undefined;
    const isHead = !!single && single.h === head.hash;
    return {
      inHead: selected.every((r) => r.b),
      pushed: selected.every((r) => !r.b),
      hasMerges: selected.some((r) => r.p.length > 1),
      isHead,
      refs: single ? refs.filter((r) => r.hash === single.h) : [],
      webUrl: single ? `https://github.com/rebased-rs/rebased-rs/commit/${single.h}` : undefined,
      operation: 'none',
      mixedRoots: false,
      hasRemoteBranches: true,
    };
  }

  // ------------------------------------------------------------ commit tool window

  private commitState(): CommitViewState {
    const { repo, head } = this.world;
    const defaultList: ChangelistEntry = {
      id: 'default',
      name: 'Changes',
      comment: 'Work in progress of the pre-M3 sandbox',
      isDefault: true,
      files: this.files.map((f) => fileKey(f.root, f.path)),
      changes: this.files,
    };
    const unversioned: Change[] = [
      { root: MOCK_ROOT, path: 'design/mockups/sandbox-notes.md', status: '?', additions: 18, deletions: 0 },
    ];
    const ignored: Change[] = [{ root: MOCK_ROOT, path: 'dist/bundle.js', status: '!', binary: true }];
    const conflicts: Change[] = [];
    const shelfFiles: ShelfFileInfo[] = [
      {
        root: MOCK_ROOT,
        path: 'web/src/merge/controller.ts',
        status: 'M',
        additions: 31,
        deletions: 8,
        oldBlob: '3f2a1c9',
        newBlob: '8b7d2e1',
      },
      {
        root: MOCK_ROOT,
        path: 'web/src/log/graph.tsx',
        status: 'M',
        additions: 6,
        deletions: 2,
        oldBlob: '4a5b6c7',
        newBlob: '9d8e7f6',
      },
    ];
    const shelves: ShelfInfo[] = [
      {
        id: 'shelf-1',
        root: MOCK_ROOT,
        name: 'pre-m3-sandbox',
        date: Math.floor(Date.now() / 1000) - 5 * 86_400,
        files: shelfFiles,
      },
    ];
    const stashes: StashInfo[] = [
      {
        index: 0,
        ref: 'stash@{0}',
        hash: this.world.commits[5].hash,
        message: 'WIP on main: 9f2a1c9 Polish the keyboard shortcut overlay',
        branch: head.branch,
        date: this.world.commits[5].date,
        root: MOCK_ROOT,
        repoName: repo.name,
      },
    ];
    const repos: CommitRepoInfo[] = [
      { root: repo.root, name: repo.name, branch: head.branch, headHash: head.hash, operation: 'none' },
    ];
    const settings: CommitViewSettings = {
      groupByDirectory: true,
      groupByRepository: false,
      showIgnored: false,
      doubleClick: 'diff',
      showDiffPreview: true,
      showRecycledShelves: false,
    };
    const options: CommitOptionsState = { author: '', signOff: false, extraMoveCommit: false };
    return {
      repos,
      changelists: [defaultList],
      unversioned,
      ignored,
      conflicts,
      included: [],
      settings,
      options,
      shelves,
      stashes,
      messageHistory: [
        'Polish the keyboard shortcut overlay',
        'Fix splitter drag flicker in the Git Console',
        'Add syntax highlighting to the diff viewer',
      ],
      loading: false,
    };
  }

  private commit(method: string, params: Params): unknown {
    const { commits, repo, head } = this.world;
    switch (method) {
      case 'ready':
        return { state: this.commitState(), draft: '' };
      case 'identity':
        return this.identity();
      case 'defaultAuthor':
        return `${ME.name} <${ME.email}>`;
      case 'amendMessage':
        return this.world.rows[0].s;
      case 'amendCandidates': {
        const author = (index: number) => {
          const commit = commits[index];
          return {
            hash: commit.hash,
            subject: commit.subject,
            author: commit.author.name,
            date: commit.date,
            root: MOCK_ROOT,
          };
        };
        return [author(0), author(1), author(2)];
      }
      case 'stashFiles':
        return this.files
          .slice(0, 3)
          .map((f) => ({ ...f, left: `${head.hash?.slice(0, 8)}^`, right: head.hash?.slice(0, 8) ?? '' }));
      case 'shelfDiff':
      case 'stashDiff':
      case 'shelfCompareWithLocal':
        return buildFileDiff(str(params.path) ?? MOCK_DIFF_PATH, 3);
      case 'showDiff':
      case 'previewDiff':
        return buildFileDiff(MOCK_DIFF_PATH, 3);
      case 'commit':
        return { ok: true, error: undefined, hookFailed: false };
      case 'saveDraft':
      case 'setOptions':
      case 'setSetting':
      case 'setSettings':
      case 'setIncluded':
      case 'setIncludedExactly':
      case 'setActiveChangelist':
        return null;
      case 'repos':
        return [{ root: repo.root, name: repo.name, branch: head.branch }];
      default:
        return null;
    }
  }

  private identity(): CommitIdentity {
    return {
      name: ME.name,
      email: ME.email,
      signingEnabled: true,
      signingKey: 'A1B2C3D4E5F60718',
      gpgFormat: 'openpgp',
    };
  }

  // ------------------------------------------------------------ branches popup

  private branchesState(): BranchesState {
    const { refs, head, repo, featureBranch } = this.world;
    const branchRefs: BranchRef[] = refs.map((r) => ({
      name: r.name,
      fullName: r.fullName,
      type: r.type === 'tag' ? 'tag' : r.type === 'remote' ? 'remote' : 'local',
      current: r.current,
      favorite: r.favorite,
      ahead: r.ahead,
      behind: r.behind,
      upstream: r.upstream,
      remote: r.remote,
    }));
    const repoState: BranchesRepo = {
      root: repo.root,
      name: repo.name,
      branch: head.branch,
      operation: 'none',
      recent: [featureBranch, 'release/2.x', 'fix/splitter-flicker'],
      refs: branchRefs,
    };
    const top: ActionItem[] = [
      { label: 'Update Project', icon: 'vcs/updateProject', shortcut: '⌘T', action: 'updateProject' },
      { label: 'Commit…', icon: 'vcs/commit', shortcut: '⌘K', action: 'commit' },
      { label: 'Push…', icon: 'vcs/push', shortcut: '⇧⌘K', action: 'push' },
      { separator: true, label: 'Git' },
      { label: 'New Branch…', icon: 'vcs/branch', action: 'newBranch' },
      { label: 'Checkout Tag or Revision…', icon: 'vcs/checkout', action: 'checkoutRevision' },
    ];
    const settings: BranchesSettings = {
      groupByDirectory: false,
      groupByRepository: false,
      showRecent: true,
      showTags: true,
      searchActions: true,
      syncControl: false,
    };
    return { mac: true, repos: [repoState], sync: false, common: [], top, settings, fetching: false };
  }

  private branches(method: string, params: Params): unknown {
    switch (method) {
      case 'ready':
        return this.branchesState();
      case 'refActions': {
        const name = str(params.name) ?? 'main';
        return [
          { label: `Checkout '${name}'`, icon: 'vcs/checkout', action: 'checkout' },
          { label: `Merge '${name}' into 'main'`, icon: 'vcs/merge', action: 'mergeIntoCurrent' },
          { label: `New Branch from '${name}'…`, icon: 'vcs/branch', action: 'newBranch' },
          { label: `Delete '${name}'`, icon: 'general/delete', action: 'delete' },
        ] satisfies ActionItem[];
      }
      case 'fetch':
        return null;
      case 'runTop':
      case 'runRef':
      case 'toggleFavorite':
        return null;
      default:
        return null;
    }
  }

  // ------------------------------------------------------------ worktrees (ops scope)

  private ops(method: string, params: Params): unknown {
    if (method !== 'worktrees') return null;
    const { repo, featureBranch } = this.world;
    const worktrees: WorktreeInfo[] = [
      { path: repo.root, head: this.world.head.hash ?? null, branch: 'main', bare: false, detached: false },
      {
        path: `${MOCK_ROOT}/.worktrees/m3-sandbox`,
        head: this.world.commits[3].hash,
        branch: featureBranch,
        bare: false,
        detached: false,
      },
      {
        path: `${MOCK_ROOT}/.worktrees/release-2.x`,
        head: this.world.commits[8].hash,
        branch: 'release/2.x',
        bare: false,
        detached: false,
        locked: 'release build in progress',
      },
      {
        path: `${MOCK_ROOT}/.worktrees/detached-qa`,
        head: this.world.commits[11].hash,
        branch: null,
        bare: false,
        detached: true,
        prunable: 'stale: the directory is gone',
      },
    ];
    const op = str(params.op);
    return op === 'list' ? worktrees : null;
  }

  // ------------------------------------------------------------ standalone diff / blame windows

  private diff(method: string, params: Params): unknown {
    switch (method) {
      case 'getDiff':
        return buildFileDiff(str(params.path) ?? MOCK_DIFF_PATH, num(params.context) ?? 3);
      case 'blameFile':
        return this.blame();
      case 'fileContent':
        return BLAME_LINES.join('\n');
      default:
        return null;
    }
  }

  private blame(): BlameLine[] {
    const { commits } = this.world;
    return BLAME_LINES.map((_, index) => {
      const commit = commits[1 + (index % 6)];
      return {
        line: index,
        hash: commit.hash,
        author: commit.author.name,
        authorTime: commit.date,
        summary: commit.subject,
        filename: MOCK_DIFF_PATH,
      };
    });
  }

  // ------------------------------------------------------------ standalone merge window

  private merge(method: string, _params: Params): unknown {
    switch (method) {
      case 'getInit':
        return { ...this.mergeInit(), editorVersion: 1 };
      case 'saveSettings':
        return 1;
      case 'progress':
      case 'compare':
      case 'flushAndClose':
        return null;
      default:
        return null;
    }
  }

  private mergeInit(): MergeInit {
    return {
      path: 'web/src/lib/useRepo.ts',
      fileName: 'useRepo.ts',
      titles: {
        left: titleParts('Yours (', 'main)'),
        result: titleParts('Result'),
        right: titleParts('Theirs (', `${this.world.featureBranch})`),
      },
      base: MERGE_BASE.join('\n'),
      left: MERGE_LEFT.join('\n'),
      right: MERGE_RIGHT.join('\n'),
      settings: MERGE_SETTINGS,
      contextLines: this.options.stress ? -1 : 2,
      iterative: false,
    };
  }
}

installMockTauriIfRequested();
