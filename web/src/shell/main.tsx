// Entry point of the desktop workbench shell (Wave 1 P0-D).
//
// `/?mock=1` installs the built-in UI sandbox (web/src/dev/mockTauri.ts) before `./App` loads, so
// the whole workbench renders with realistic data in a plain browser (see the module header). The
// sandbox module is imported first on purpose: it installs on import, because `lib/rpc.ts` captures
// `inTauriShell` at module-evaluation time and the entry body runs after every import. Without
// `?mock=1` (and always inside the real Tauri app) it is a no-op.
import { installMockTauriIfRequested } from '../dev/mockTauri';
import { render } from 'preact';
import '../lib/base.css';
import './shell.css';
import { App } from './App';

void installMockTauriIfRequested();

render(<App />, document.getElementById('app')!);
