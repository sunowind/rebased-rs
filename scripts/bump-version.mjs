#!/usr/bin/env node
/**
 * Sync version across Cargo.toml, Cargo.lock, package.json, web/package.json,
 * src-tauri/tauri.conf.json, and scripts/rebased.
 *
 * Usage:
 *   node scripts/bump-version.mjs 0.2.1
 *   node scripts/bump-version.mjs v0.2.1
 *   node scripts/bump-version.mjs patch | minor | major
 */

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const rawArg = process.argv[2]?.trim();

if (!rawArg) {
  console.error('Usage: node scripts/bump-version.mjs <version | patch | minor | major>');
  process.exit(1);
}

const rootPkgPath = path.join(root, 'package.json');
const rootPkg = JSON.parse(fs.readFileSync(rootPkgPath, 'utf8'));
const currentVersion = rootPkg.version;

function resolveNextVersion(arg, current) {
  if (arg === 'patch' || arg === 'minor' || arg === 'major') {
    const match = /^(\d+)\.(\d+)\.(\d+)/.exec(current);
    if (!match) {
      throw new Error(`Current version "${current}" is not valid semver`);
    }
    let [, maj, min, pat] = match.map(Number);
    if (arg === 'major') {
      maj += 1;
      min = 0;
      pat = 0;
    } else if (arg === 'minor') {
      min += 1;
      pat = 0;
    } else {
      pat += 1;
    }
    return `${maj}.${min}.${pat}`;
  }
  const normalized = arg.replace(/^v/, '');
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(normalized)) {
    throw new Error(`Invalid semver version: "${arg}"`);
  }
  return normalized;
}

const nextVersion = resolveNextVersion(rawArg, currentVersion);

function updateJsonVersion(relPath) {
  const fullPath = path.join(root, relPath);
  const content = fs.readFileSync(fullPath, 'utf8');
  const updated = content.replace(
    /("version"\s*:\s*")([^"]+)(")/,
    `$1${nextVersion}$3`,
  );
  if (updated === content && currentVersion !== nextVersion) {
    throw new Error(`Failed to update version in ${relPath}`);
  }
  fs.writeFileSync(fullPath, updated, 'utf8');
}

function updateWorkspaceCargoToml(relPath) {
  const fullPath = path.join(root, relPath);
  const content = fs.readFileSync(fullPath, 'utf8');
  const updated = content.replace(
    /(\[workspace\.package\][\s\S]*?^version\s*=\s*")([^"]+)(")/m,
    `$1${nextVersion}$3`,
  );
  if (updated === content && currentVersion !== nextVersion) {
    throw new Error(`Failed to update [workspace.package] version in ${relPath}`);
  }
  fs.writeFileSync(fullPath, updated, 'utf8');
}

function updateCliScript(relPath) {
  const fullPath = path.join(root, relPath);
  const content = fs.readFileSync(fullPath, 'utf8');
  const updated = content.replace(
    /(echo\s+"rebased\s+)([^"]+)(")/,
    `$1${nextVersion}$3`,
  );
  if (updated === content && !content.includes(`echo "rebased ${nextVersion}"`)) {
    throw new Error(`Failed to update version in ${relPath}`);
  }
  fs.writeFileSync(fullPath, updated, 'utf8');
}

updateWorkspaceCargoToml('Cargo.toml');
updateJsonVersion('package.json');
updateJsonVersion('web/package.json');
updateJsonVersion('src-tauri/tauri.conf.json');
updateCliScript('scripts/rebased');

execFileSync('cargo', ['update', '-w', '--offline'], {
  cwd: root,
  stdio: 'inherit',
});

console.log(`Synced version: ${currentVersion} -> ${nextVersion}`);
console.log(
  'Updated: Cargo.toml, Cargo.lock, package.json, web/package.json, src-tauri/tauri.conf.json, scripts/rebased',
);
