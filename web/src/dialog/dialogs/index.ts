// Each dialog module registers itself with registerDialog() (registry.ts); this index pulls in
// every feature's dialogs so that a single import (web/src/dialog/index.ts) registers them all.
import './confirm';
import './commit';
import './log';
import './ops';
