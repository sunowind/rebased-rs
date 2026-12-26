// Checks the UI text translations: every string passed to t() (web/src/lib/l10n.ts) must be a plain string
// literal with a translation in web/l10n/bundle.l10n.<language>.json, with the same {n} placeholders.
// English is the source text itself (the literal), so only zh-cn has a bundle.
// Usage: node scripts/l10n-check.mjs   (exits with 1 when a translation is missing, unused, or a call does not use a literal)
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { join } from 'node:path';

const LANGS = ['zh-cn'];
const SRC_DIR = 'web/src';
const BUNDLE_DIR = 'web/l10n';

function files(dir) {
  return readdirSync(dir).flatMap(f => {
    const p = join(dir, f);
    return statSync(p).isDirectory() ? files(p) : /\.tsx?$/.test(f) ? [p] : [];
  });
}

// t('...') in files importing it from a */l10n module (web/src/lib/l10n.ts).
const T_CALL = /(?<![\w$.])t\(\s*(?:'((?:\\.|[^'\\])*)'|"((?:\\.|[^"\\])*)"|(`))/g;
const IMPORTS_T = /import\s*(?:type\s*)?\{[^}]*\bt\b[^}]*\}\s*from\s*'[^']*\/l10n'/;
// Value of a string literal of our own sources.
const literal = (raw, quote) => new Function(`return ${quote}${raw}${quote}`)();

const keys = new Map(); // message -> first location
const problems = [];
for (const f of files(SRC_DIR)) {
  const text = readFileSync(f, 'utf8');
  if (!IMPORTS_T.test(text)) continue;
  for (const m of text.matchAll(T_CALL)) {
    const line = text.slice(0, m.index).split('\n').length;
    if (m[3]) {
      problems.push(`${f}:${line}: template literal in t(); use t('... {0} ...', value)`);
      continue;
    }
    const msg = m[1] !== undefined ? literal(m[1], "'") : literal(m[2], '"');
    if (!keys.has(msg)) keys.set(msg, `${f}:${line}`);
  }
}

const placeholders = (s) => [...s.matchAll(/\{(\d+)\}/g)].map(m => m[1]).sort().join(',');
for (const lang of LANGS) {
  const bundlePath = join(BUNDLE_DIR, `bundle.l10n.${lang}.json`);
  if (!existsSync(bundlePath)) {
    problems.push(`${bundlePath}: translation bundle not found`);
    continue;
  }
  const bundle = JSON.parse(readFileSync(bundlePath, 'utf8'));
  const unused = Object.keys(bundle).filter(k => !keys.has(k));
  const missing = [...keys.keys()].filter(k => !(k in bundle));
  for (const k of missing) problems.push(`${keys.get(k)}: no ${lang} translation for "${k}"`);
  for (const k of unused) problems.push(`${bundlePath}: unused ${lang} translation for "${k}"`);
  for (const [k, v] of Object.entries(bundle)) if (keys.has(k) && placeholders(k) !== placeholders(v)) problems.push(`${keys.get(k)}: ${lang} placeholders differ: "${k}" -> "${v}"`);
  console.log(`${lang}: ${keys.size} strings, ${missing.length} missing, ${unused.length} unused`);
}
problems.forEach(p => console.log(p));
if (problems.length) process.exit(1);
