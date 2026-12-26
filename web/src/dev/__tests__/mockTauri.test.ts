import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ActionItem, AppState, BranchesState, CommitReadyResult } from '../../types/bindings';

const here = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(here, '../../..');
const bindingsPath = resolve(webDir, 'src/types/bindings.ts');
const mockPath = resolve(webDir, 'src/dev/mockTauri.ts');
const iconsDir = resolve(webDir, 'public/icons');

interface MockInternals {
  invoke: (cmd: string, args?: unknown) => Promise<unknown>;
}

const DOMAIN_PREFIXES: { method: string; prefixes: string[] }[] = [
  { method: 'app', prefixes: ['app_'] },
  { method: 'logBase', prefixes: ['log_'] },
  { method: 'repo', prefixes: ['repo_'] },
  { method: 'commit', prefixes: ['commit_'] },
  { method: 'branches', prefixes: ['branches_'] },
  { method: 'diff', prefixes: ['diff_', 'blame_'] },
  { method: 'merge', prefixes: ['merge_'] },
];

function camelToSnake(value: string): string {
  return value.replace(/([A-Z])/g, '_$1').toLowerCase();
}

function readBindingCommands(): Set<string> {
  const source = readFileSync(bindingsPath, 'utf8');
  const commands = new Set<string>();
  for (const match of source.matchAll(/__TAURI_INVOKE<[^>]*>\("([^"]+)"/g)) {
    commands.add(match[1]);
  }
  return commands;
}

function extractMethodBody(source: string, name: string): string {
  const start = source.indexOf(`\n  private ${name}(`);
  expect(start, `method "${name}" not found in mockTauri.ts`).toBeGreaterThanOrEqual(0);
  const afterStart = start + 1;
  const nextMethod = source.indexOf('\n  private ', afterStart + 1);
  const classEnd = source.indexOf('\n}\n', afterStart + 1);
  const candidates = [nextMethod, classEnd].filter((index) => index >= 0);
  expect(candidates.length).toBeGreaterThan(0);
  return source.slice(afterStart, Math.min(...candidates));
}

function extractCaseLabels(body: string): string[] {
  const labels: string[] = [];
  for (const match of body.matchAll(/^\s*case\s+'([^']+)'\s*:/gm)) {
    labels.push(match[1]);
  }
  return labels;
}

function iconExists(name: string): boolean {
  return existsSync(resolve(iconsDir, `${name}.svg`));
}

describe('mockTauri contract', () => {
  const originalUrl = window.location.href;

  afterEach(() => {
    delete window.__TAURI_INTERNALS__;
    window.history.replaceState(null, '', originalUrl);
    vi.resetModules();
  });

  it('keeps every mocked command case aligned with bindings.ts', () => {
    const bindingCommands = readBindingCommands();
    const mockSource = readFileSync(mockPath, 'utf8');

    expect(bindingCommands.size).toBeGreaterThan(50);
    expect(bindingCommands.has('log_tab_call')).toBe(true);
    expect(bindingCommands.has('ops_worktrees')).toBe(true);

    // Ensure every domain routed by typedCommand is checked below.
    const typedBody = extractMethodBody(mockSource, 'typedCommand');
    const routedPrefixes = [...typedBody.matchAll(/cmd\.startsWith\('([^']+)'\)/g)].map((m) => m[1]);
    const coveredPrefixes = new Set(['dialog_', 'ops_', ...DOMAIN_PREFIXES.flatMap((d) => d.prefixes)]);
    for (const prefix of routedPrefixes) {
      expect(coveredPrefixes.has(prefix), `untracked routed prefix "${prefix}" in typedCommand`).toBe(true);
    }

    const ghosts: string[] = [];
    let checked = 0;
    for (const { method, prefixes } of DOMAIN_PREFIXES) {
      const cases = extractCaseLabels(extractMethodBody(mockSource, method));
      expect(cases.length, `expected switch cases in ${method}()`).toBeGreaterThan(0);
      for (const label of cases) {
        checked += 1;
        const snake = camelToSnake(label);
        const candidates = prefixes.map((prefix) => `${prefix}${snake}`);
        if (!candidates.some((cmd) => bindingCommands.has(cmd))) {
          ghosts.push(`${method}.${label} -> ${candidates.join(' | ')}`);
        }
      }
    }

    expect(checked).toBeGreaterThan(20);
    expect(ghosts).toEqual([]);
  });

  it('references only existing SVG icons in web/public/icons', () => {
    const mockSource = readFileSync(mockPath, 'utf8');
    const icons = [...mockSource.matchAll(/\bicon:\s*['"]([^'"]+)['"]/g)].map((m) => m[1]);
    expect(icons.length).toBeGreaterThan(0);

    const missing = icons.filter((icon) => !iconExists(icon));
    expect(missing).toEqual([]);
  });

  it('installs under ?mock=1 and answers core commands cleanly', async () => {
    delete window.__TAURI_INTERNALS__;
    window.history.replaceState(null, '', '/?mock=1');

    await import('../mockTauri');
    const internals = window.__TAURI_INTERNALS__ as MockInternals | undefined;
    expect(internals).toBeDefined();
    if (!internals) return;

    const appState = (await internals.invoke('app_get_state')) as AppState;
    expect(appState.repos).toHaveLength(1);
    expect(appState.activeRepo?.root).toBe(appState.repos[0].root);
    expect(appState.theme.themeClass).toMatch(/^ij-(dark|light)$/);

    const branches = (await internals.invoke('branches_ready')) as BranchesState;
    expect(branches.repos).toHaveLength(1);
    expect(branches.top.length).toBeGreaterThan(0);

    const refActions = (await internals.invoke('branches_ref_actions', {
      params: { name: 'feature/mock', type: 'local' },
    })) as ActionItem[];
    expect(refActions.length).toBeGreaterThan(0);

    for (const item of [...branches.top, ...refActions]) {
      if (item.icon) {
        expect(iconExists(item.icon), `missing icon "${item.icon}"`).toBe(true);
      }
    }

    const commit = (await internals.invoke('commit_ready')) as CommitReadyResult;
    expect(commit.state.repos).toHaveLength(1);
  });
});
