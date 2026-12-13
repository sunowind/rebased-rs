// Independent desktop theme state: the app always uses the IntelliJ New UI palette, either
// body.ij-dark or body.ij-light (base.css); there is no VS Code appearance anymore.
import { useEffect, useState } from 'preact/hooks';

export type ThemeClass = 'ij-dark' | 'ij-light';
export type ThemeListener = (dark: boolean) => void;

const listeners = new Set<ThemeListener>();

function initialDark(): boolean {
  if (document.documentElement.classList.contains('ij-light') || document.body.classList.contains('ij-light'))
    return false;
  if (document.documentElement.classList.contains('ij-dark') || document.body.classList.contains('ij-dark'))
    return true;
  // Until the shell applies an explicit theme, follow the system appearance.
  return window.matchMedia?.('(prefers-color-scheme: dark)')?.matches ?? false;
}

/** Current theme state; `dark` mirrors the applied theme class. */
export const theme = { dark: initialDark() };

function updateThemeColorMeta(dark: boolean) {
  // Matches the M2 surface-1 tokens (--surface-sidebar) of base.css for both themes.
  const color = dark ? '#232528' : '#f3f4f6';
  let meta = document.querySelector('meta[name="theme-color"][data-rebased-active]') as HTMLMetaElement | null;
  if (!meta) {
    // Remove media-scoped initial tags once JS takes over so the active color always wins.
    document.querySelectorAll('meta[name="theme-color"]').forEach((el) => el.remove());
    meta = document.createElement('meta');
    meta.name = 'theme-color';
    meta.setAttribute('data-rebased-active', '1');
    document.head.appendChild(meta);
  }
  meta.content = color;
}

/** Switches the root and body between .ij-dark / .ij-light and notifies listeners. */
export function applyTheme({ themeClass, dark }: { themeClass: ThemeClass; dark: boolean }) {
  document.documentElement.classList.remove('ij-dark', 'ij-light');
  document.documentElement.classList.add(themeClass);
  document.documentElement.style.colorScheme = dark ? 'dark' : 'light';
  document.body.classList.remove('ij-dark', 'ij-light');
  document.body.classList.add(themeClass);
  updateThemeColorMeta(dark);
  theme.dark = dark;
  listeners.forEach((l) => l(dark));
}

/** Subscribes to theme changes. Returns an unsubscribe function. */
export function onThemeChange(cb: ThemeListener): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

/** Preact hook: true while the dark theme is active, re-renders on change. */
export function useDark(): boolean {
  const [dark, setDark] = useState(theme.dark);
  useEffect(() => onThemeChange(setDark), []);
  return dark;
}

// Apply the initial theme class so the base.css variables take effect before the shell takes over.
applyTheme({ themeClass: theme.dark ? 'ij-dark' : 'ij-light', dark: theme.dark });

// In browser preview (or before a Tauri host pushes app/theme), follow system color-scheme changes.
const colorSchemeQuery = window.matchMedia?.('(prefers-color-scheme: dark)');
if (colorSchemeQuery && !('__TAURI_INTERNALS__' in window)) {
  const onMediaChange = (e: MediaQueryListEvent) => {
    applyTheme({ themeClass: e.matches ? 'ij-dark' : 'ij-light', dark: e.matches });
  };
  colorSchemeQuery.addEventListener?.('change', onMediaChange);
}
