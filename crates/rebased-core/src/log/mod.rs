//! Git log engine — Wave 2, P1-B/P1-C.
//!
//! Submodules: `filters` (LogFilters -> git log args), `stream` (streaming
//! parser), `model` (multi-repo merged paging + gen), `details`
//! (CommitDetails/Changes/toParents/containingBranches/GPG/webUrl),
//! `file_diff`, `blame` (--porcelain), `in_memory` (Git 2.38+ merge-tree),
//! `service` (multi-tab LogService).

pub mod filters;
pub mod stream;

// P1-C: 在此声明其余子模块（model / details / file_diff / blame /
// in_memory / service），并接入 GitExecutor console 注入点，把
// `stream::ConsoleSink` 上报的启动命令转发进 Git Console。
