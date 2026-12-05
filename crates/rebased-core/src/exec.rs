//! Async `GitExecutor` + cancellation token + Git Console broadcast.
//! Injects `-c core.quotepath=false -c color.ui=false -c
//! log.showSignature=false` and `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C`, `LANG=C`.
//! Public surface: `new`, `run`, `subscribe_console`, `console_history`.
//! Wave 1, P0-B.
