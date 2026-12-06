// Entry point of the desktop workbench shell (Wave 1 P0-D).
//
// `/?mock=1` installs the built-in UI sandbox (web/src/dev/mockTauri.ts) in a plain browser, so the
// whole workbench renders with realistic data (see the module header). The sandbox must install
// *before* `lib/rpc.ts` is evaluated, because rpc.ts captures `inTauriShell` at module-evaluation
// time; both the sandbox and <App/> are therefore loaded dynamically, after the optional install.
//
// The install branch is guarded by `import.meta.env.DEV`, which the production build folds to
// `false`: neither the sandbox nor its fixtures are part of web/dist (the bundle gate is
// `rg -l "MockHost|mockTauri" web/dist` → no output).
import { render } from 'preact';
import '../lib/base.css';
import './shell.css';

async function boot(): Promise<void> {
  if (import.meta.env.DEV) {
    const { installMockTauriIfRequested } = await import('../dev/mockTauri');
    installMockTauriIfRequested();
  }
  // rpc.ts (transitively imported by App) now sees the sandbox's `__TAURI_INTERNALS__`, if any.
  const { App } = await import('./App');
  render(<App />, document.getElementById('app')!);
}

void boot();
