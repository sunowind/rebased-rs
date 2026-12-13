// UI text translation for the web views. The English text is the source (the string literal passed to t());
// translations live in web/l10n/bundle.l10n.<language>.json (currently zh-cn only) and are checked against the
// sources by scripts/l10n-check.mjs. The locale is selected at runtime with setLocale(), not by the boot data.
//
// t() keeps the pure-literal convention of scripts/l10n-check.mjs: t('Pushed {0} commits to {1}', n, branch).

export type Locale = 'system' | 'en' | 'zh-cn';
export type Language = 'en' | 'zh-cn';

type LocaleListener = (lang: Language) => void;

const listeners = new Set<LocaleListener>();
const loadedBundles = new Map<Language, Record<string, string>>();

let language: Language = 'en';
let bundle: Record<string, string> = {};
let localeRequest = 0;

function systemLanguage(): Language {
  const langs = [navigator.language, ...(navigator.languages ?? [])];
  return langs.some((l) => l.toLowerCase().startsWith('zh')) ? 'zh-cn' : 'en';
}

async function bundleFor(lang: Language): Promise<Record<string, string>> {
  let b = loadedBundles.get(lang);
  if (!b) {
    b = {};
    if (lang === 'zh-cn') {
      try {
        const url = new URL('../../l10n/bundle.l10n.zh-cn.json', import.meta.url);
        const res = await fetch(url);
        if (res.ok) b = (await res.json()) as Record<string, string>;
      } catch {
        // Untranslated UI falls back to the English literals.
      }
    }
    loadedBundles.set(lang, b);
  }
  return b;
}

/** Translates an English UI string and fills its {n} placeholders, like vscode.l10n.t. */
export function t(message: string, ...args: (string | number | boolean)[]): string {
  const s = bundle[message] ?? message;
  return args.length ? s.replace(/\{(\d+)\}/g, (m, i) => (i < args.length ? String(args[i]) : m)) : s;
}

/**
 * Loads the selected language's bundle and switches t() to it. 'system' follows the OS language.
 * Resolves to the applied language; call again to switch at runtime.
 */
export async function setLocale(lang: Locale): Promise<Language> {
  const request = ++localeRequest;
  const next = lang === 'system' ? systemLanguage() : lang;
  const nextBundle = await bundleFor(next);
  // A slow older lookup may still populate the cache, but must not
  // publish a bundle that disagrees with the latest palette choice.
  if (request !== localeRequest) return language;
  language = next;
  bundle = nextBundle;
  listeners.forEach((l) => l(language));
  return language;
}

export function getLanguage(): Language {
  return language;
}

/** Subscribes to language changes. Returns an unsubscribe function. */
export function onLocaleChange(cb: LocaleListener): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

// Follow the system language from the start; the shell may override this with the saved setting.
void setLocale('system');
