// Independent desktop theme state: the app always uses the IntelliJ New UI palette, either
// body.ij-dark or body.ij-light (base.css); there is no VS Code appearance anymore.
import { useEffect, useState } from 'preact/hooks';

export type ThemeClass = 'ij-dark' | 'ij-light';
export type ThemeListener = (dark: boolean) => void;

const listeners = new Set<ThemeListener>();

function initialDark(): boolean {
  if (document.body.classList.contains('ij-light')) return false;
  if (document.body.classList.contains('ij-dark')) return true;
  // Until the shell applies an explicit theme, follow the system appearance.
  return window.matchMedia?.('(prefers-color-scheme: dark)')?.matches ?? false;
}

/** Current theme state; `dark` mirrors the applied theme class. */
export const theme = { dark: initialDark() };

/** Switches the body between .ij-dark / .ij-light and notifies listeners. */
export function applyTheme({ themeClass, dark }: { themeClass: ThemeClass; dark: boolean }) {
  document.body.classList.remove('ij-dark', 'ij-light');
  document.body.classList.add(themeClass);
  theme.dark = dark;
  listeners.forEach(l => l(dark));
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
