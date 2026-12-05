//! Git log engine — Wave 2, P1-B/P1-C.
//! Submodules: `filters` (LogFilters -> git log args), `stream` (streaming
//! parser), `model` (multi-repo merged paging + gen), `details`
//! (CommitDetails/Changes/toParents/containingBranches/GPG/webUrl),
//! `file_diff`, `blame` (--porcelain), `in_memory` (Git 2.38+ merge-tree),
//! `service` (multi-tab LogService).
