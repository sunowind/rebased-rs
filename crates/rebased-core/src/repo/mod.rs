//! Repository model & FSEvents watching — Wave 2, P1-A.
//! Submodules: `paths` (realpath/symlink), `status` (porcelain v2 -z),
//! `refs` (for-each-ref/remotes/stashes), `watcher` (notify + 300ms debounce +
//! noise filter), `repository` (cache/batch/detect_operation), `manager`
//! (multi-repo management & directory scan).
