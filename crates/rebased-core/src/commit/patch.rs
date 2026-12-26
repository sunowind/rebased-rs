//! Patch engine — ports of `createPatch` (gitOps.ts), `reversePatch` /
//! `rebasePatchPaths` (patchDialog.ts) and `createPatchFromCommits`
//! (patchCommits.ts).
//!
//! `create_patch_from_changes` builds a binary patch of the given changes
//! against HEAD, **including unversioned files**, without touching the
//! real index (a temporary `GIT_INDEX_FILE` is used) and reports the
//! per-file blob ids.

use std::collections::HashMap;
use std::path::Path;

use rebased_types::{Change, ChangeStatus};
use serde::{Deserialize, Serialize};

use crate::commit::{arg_refs, change_paths, nul_list, TempPath};
use crate::error::CoreError;
use crate::exec::{split_nul, ExecOptions, GitExecutor};
use crate::git_args;
use crate::repo::path_relative;
use crate::repo::Repository;

/// The hash of git's empty tree (a repository without commits).
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// One file of a patch, with the blob hashes of both sides. Also the
/// per-file record persisted in `shelf.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    /// Blob hash of the base version, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_blob: Option<String>,
    /// Blob hash of the changed version, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<bool>,
}

/// Options of [`create_patch_from_changes`].
#[derive(Debug, Clone, Copy)]
pub struct CreatePatchOptions {
    /// Reverse the patch (`git diff -R`).
    pub reverse: bool,
    /// Embed binary files (`--binary`) instead of describing them
    /// ("Binary files … differ") — for contexts that only read the patch.
    pub binary: bool,
}

impl Default for CreatePatchOptions {
    fn default() -> Self {
        CreatePatchOptions {
            reverse: false,
            binary: true,
        }
    }
}

/// Output of [`create_patch_from_changes`].
#[derive(Debug, Clone, Default)]
pub struct PatchResult {
    pub patch: String,
    pub files: Vec<PatchFile>,
}

/// Output of [`create_patch_from_commits`].
#[derive(Debug, Clone)]
pub struct CommitsPatch {
    /// Base revision the diff is taken against (the parent of the oldest
    /// commit, or the empty tree for a root commit).
    pub base: String,
    /// Newest commit of the (topologically ordered) selection.
    pub newest: String,
    /// All files changed by the commit range.
    pub files: Vec<Change>,
    pub patch: String,
}

fn quiet_env(env: HashMap<String, String>) -> ExecOptions {
    ExecOptions {
        quiet: true,
        env,
        ..ExecOptions::default()
    }
}

fn quiet_allow_failure() -> ExecOptions {
    ExecOptions {
        quiet: true,
        allow_failure: true,
        ..ExecOptions::default()
    }
}

async fn has_head(exec: &GitExecutor, repo: &Repository) -> Result<bool, CoreError> {
    let out = exec
        .run_with(
            Some(repo.root()),
            &["rev-parse", "-q", "--verify", "HEAD"],
            quiet_allow_failure(),
        )
        .await?;
    Ok(out.exit_code == 0)
}

// Git binary patch data is ASCII-armored. Literal NULs in a forced-text
// diff and non-UTF-8 hunk bytes are not valid for our import/export format.
fn decode_patch_text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
}

fn decode_generated_patch(bytes: Vec<u8>) -> Result<String, CoreError> {
    decode_patch_text(bytes).ok_or_else(|| CoreError::Invalid(
        "Git produced a patch that is not UTF-8 text without NUL bytes. Convert the affected text to UTF-8 or export these changes with Git directly to preserve their original bytes.".into()
    ))
}

/// Builds a patch of the given changes against HEAD (or the empty tree in
/// a fresh repository), including unversioned files, without touching the
/// real index.
pub async fn create_patch_from_changes(
    exec: &GitExecutor,
    repo: &Repository,
    changes: &[Change],
    opts: &CreatePatchOptions,
) -> Result<PatchResult, CoreError> {
    build_patch(exec, repo, changes, PatchPurpose::Export(*opts)).await
}

// With --no-renames, every raw record is exactly one metadata/path pair.
// Full object IDs and modes matter: identical text alone isn't sufficient.
fn raw_entries(raw: &[u8]) -> Result<HashMap<&str, &str>, CoreError> {
    let invalid = || CoreError::Invalid("Cannot verify staged changes before shelving.".into());
    let fields = split_nul(std::str::from_utf8(raw).map_err(|_| invalid())?);
    let mut records = HashMap::new();
    for pair in fields.chunks(2) {
        let [metadata, path] = pair else {
            return Err(invalid());
        };
        if !metadata.starts_with(':')
            || path.is_empty()
            || records.insert(*path, *metadata).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(records)
}

// A shelf stores one HEAD -> worktree patch, not a second index patch.
// Every selected real-index delta must also be in the temporary patch index.
// Look at Git's actual entries, not cached status flags, which can be stale.
async fn require_staged_deltas(
    exec: &GitExecutor,
    repo: &Repository,
    paths: &[String],
    head: &str,
    patch_env: &HashMap<String, String>,
) -> Result<(), CoreError> {
    let mut args = vec![
        "--no-optional-locks",
        "--literal-pathspecs",
        "diff-index",
        "--cached",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "-z",
        head,
        "--",
    ];
    args.extend(arg_refs(paths));
    let staged = exec
        .run_with(Some(repo.root()), &args, quiet_env(HashMap::new()))
        .await?;
    if staged.stdout.is_empty() {
        return Ok(());
    }
    let worktree = exec
        .run_with(Some(repo.root()), &args, quiet_env(patch_env.clone()))
        .await?;
    let captured = raw_entries(&worktree.stdout)?;
    for (path, entry) in raw_entries(&staged.stdout)? {
        if captured.get(path) != Some(&entry) {
            return Err(CoreError::Invalid(format!(
                "Cannot shelve {path}: its staged version differs from the working file. Commit or separate the staged changes first."
            )));
        }
    }
    Ok(())
}

pub(super) enum PatchPurpose {
    Export(CreatePatchOptions),
    Shelf { rollback: bool },
}

pub(super) async fn build_patch(
    exec: &GitExecutor,
    repo: &Repository,
    changes: &[Change],
    purpose: PatchPurpose,
) -> Result<PatchResult, CoreError> {
    let opts = match purpose {
        PatchPurpose::Export(opts) => opts,
        PatchPurpose::Shelf { .. } => CreatePatchOptions::default(),
    };
    let index = TempPath::file("rebased-patch-index")?;
    let env = HashMap::from([("GIT_INDEX_FILE".to_string(), index.to_string())]);
    let head = if has_head(exec, repo).await? {
        "HEAD"
    } else {
        EMPTY_TREE
    };
    let paths = change_paths(changes);
    if head == "HEAD" {
        exec.run_with(
            Some(repo.root()),
            &["read-tree", "HEAD"],
            quiet_env(env.clone()),
        )
        .await?;
    } else {
        exec.run_with(
            Some(repo.root()),
            &["read-tree", "--empty"],
            quiet_env(env.clone()),
        )
        .await?;
    }
    exec.run_with(
        Some(repo.root()),
        &[
            "--literal-pathspecs",
            "add",
            "-A",
            "-f",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        ExecOptions {
            quiet: true,
            env: env.clone(),
            input: Some(nul_list(&paths)),
            ..ExecOptions::default()
        },
    )
    .await?;

    if matches!(purpose, PatchPurpose::Shelf { rollback: true }) {
        require_staged_deltas(exec, repo, &paths, head, &env).await?;
    }

    let mut diff_args: Vec<String> = vec![
        "--literal-pathspecs".into(),
        "diff".into(),
        "--cached".into(),
    ];
    // Shelves must be replayable, not rendered through a user’s display
    // converter. The section reader also requires the canonical b/ prefix.
    if matches!(purpose, PatchPurpose::Shelf { .. }) {
        diff_args.extend(
            [
                "--no-textconv",
                "--no-ext-diff",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ]
            .map(String::from),
        );
    }
    if opts.binary {
        diff_args.push("--binary".into());
    }
    diff_args.push("-M".into());
    diff_args.push("--full-index".into());
    if opts.reverse {
        diff_args.push("-R".into());
    }
    diff_args.push(head.into());
    diff_args.push("--".into());
    diff_args.extend(paths.iter().cloned());
    let patch = decode_generated_patch(
        exec.run_with(
            Some(repo.root()),
            &arg_refs(&diff_args),
            quiet_env(env.clone()),
        )
        .await?
        .stdout,
    )?;

    let mut raw_args: Vec<String> = vec![
        "--literal-pathspecs".into(),
        "diff".into(),
        "--cached".into(),
        "-M".into(),
        "--full-index".into(),
        "--raw".into(),
        "-z".into(),
    ];
    if matches!(purpose, PatchPurpose::Shelf { .. }) {
        raw_args.extend(
            [
                "--no-textconv",
                "--no-ext-diff",
                "--no-color",
                "--no-abbrev",
            ]
            .map(String::from),
        );
    }
    raw_args.extend([head.into(), "--".into()]);
    raw_args.extend(paths.iter().cloned());
    let raw = exec
        .run_with(
            Some(repo.root()),
            &arg_refs(&raw_args),
            quiet_env(env.clone()),
        )
        .await?
        .stdout_utf8();
    Ok(PatchResult {
        patch,
        files: parse_raw_files(&raw),
    })
}

/// Parses `git diff --raw -z` output into per-file blob records.
fn parse_raw_files(raw: &str) -> Vec<PatchFile> {
    let parts = split_nul(raw);
    let is_zero = |s: &str| !s.is_empty() && s.bytes().all(|b| b == b'0');
    let mut files: Vec<PatchFile> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let meta = parts[i];
        i += 1;
        let Some(rest) = meta.strip_prefix(':') else {
            continue;
        };
        let fields: Vec<&str> = rest.split(' ').collect();
        if fields.len() < 5 {
            continue;
        }
        let old_sha = fields[2];
        let new_sha = fields[3];
        let letter = fields[4].as_bytes()[0];
        match letter {
            b'R' | b'C' => {
                let old_path = parts.get(i).map(|s| s.to_string());
                i += 1;
                let path = parts.get(i).map(|s| s.to_string());
                i += 1;
                if let (Some(old_path), Some(path)) = (old_path, path) {
                    files.push(PatchFile {
                        path,
                        old_path: Some(old_path),
                        status: if letter == b'R' {
                            ChangeStatus::Renamed
                        } else {
                            ChangeStatus::Copied
                        },
                        old_blob: Some(old_sha.to_string()),
                        new_blob: Some(new_sha.to_string()),
                        binary: None,
                    });
                }
            }
            _ => {
                let Some(path) = parts.get(i) else {
                    continue;
                };
                i += 1;
                let status = match letter {
                    b'A' => ChangeStatus::Added,
                    b'D' => ChangeStatus::Deleted,
                    b'T' => ChangeStatus::TypeChanged,
                    _ => ChangeStatus::Modified,
                };
                files.push(PatchFile {
                    path: path.to_string(),
                    old_path: None,
                    status,
                    old_blob: (!is_zero(old_sha)).then(|| old_sha.to_string()),
                    new_blob: (!is_zero(new_sha)).then(|| new_sha.to_string()),
                    binary: None,
                });
            }
        }
    }
    files
}

/// Splits a multi-file patch into per-file sections keyed by the new path
/// ("b/" side). Sections are returned in patch order.
pub fn split_patch(patch: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let flush = |current: &Vec<&str>, out: &mut Vec<(String, String)>| {
        let mut section = current.join("\n");
        // The reference splits with a `^(?=diff --git )` lookahead, so every
        // section keeps the newline that preceded the next header — keep it
        // too, or joined selections merge their lines.
        if !section.ends_with('\n') {
            section.push('\n');
        }
        if let Some(key) = section.lines().next().map(parse_diff_header_path) {
            out.push((key, section));
        }
    };
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            flush(&current, &mut out);
            current.clear();
        }
        if line.starts_with("diff --git ") || !current.is_empty() {
            current.push(line);
        }
    }
    if !current.is_empty() {
        flush(&current, &mut out);
    }
    out
}

/// The new-path ("b/" side) of a `diff --git` header line, unquoting
/// quoted paths (port of `parseDiffHeaderPath`).
fn parse_diff_header_path(header: &str) -> String {
    let rest = header.strip_prefix("diff --git ").unwrap_or(header);
    if rest.ends_with('"') {
        if let Some(start) = rest.rfind(" \"b/") {
            let decoded = unquote(&rest[start + 1..]);
            return decoded.strip_prefix("b/").unwrap_or(&decoded).to_string();
        }
    }
    match rest.rfind(" b/") {
        Some(i) => rest[i + 3..].to_string(),
        None => rest.to_string(),
    }
}

/// Decodes a git-quoted path (`"…"` with C-style and octal escapes).
pub(crate) fn unquote(s: &str) -> String {
    String::from_utf8_lossy(&unquote_bytes(s)).into_owned()
}

/// [`unquote`] into raw bytes: git's `\NNN` escapes are **bytes** of the
/// path (typically a whole UTF-8 sequence), so they must be collected before
/// the string is decoded. Pushing them as `u8 as char` would turn every
/// non-ASCII name into mojibake (`\303\244` → `Ã¤` instead of `ä`).
fn unquote_bytes(s: &str) -> Vec<u8> {
    let Some(body) = s.strip_prefix('"').and_then(|b| b.strip_suffix('"')) else {
        return s.as_bytes().to_vec();
    };
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('"') => out.push(b'"'),
            Some('\\') => out.push(b'\\'),
            Some(o @ '0'..='7') => {
                let mut oct = String::from(o);
                while oct.len() < 3 {
                    match chars.next() {
                        Some(d @ '0'..='7') => oct.push(d),
                        _ => break,
                    }
                }
                match u8::from_str_radix(&oct, 8) {
                    Ok(byte) => out.push(byte),
                    // Wider than a byte: not a git escape, keep it literal.
                    Err(_) => {
                        out.push(b'\\');
                        out.extend_from_slice(oct.as_bytes());
                    }
                }
            }
            Some(other) => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => out.push(b'\\'),
        }
    }
    out
}

/// `diff --git a/<old> b/<new>` header → both paths (greedy split at the
/// last " b/", like the reference regex).
fn match_diff_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git a/")?;
    let idx = rest.rfind(" b/")?;
    let a = &rest[..idx];
    let b = &rest[idx + 3..];
    if a.is_empty() || b.is_empty() {
        return None;
    }
    Some((a.to_string(), b.to_string()))
}

// Ask Git's own parser what it would touch, without applying anything. The
// reverse view reports the source of a move; the forward view its destination.
pub(super) async fn verify_apply_paths(
    exec: &GitExecutor,
    repo: &Repository,
    patch: &str,
    files: &[PatchFile],
) -> Result<(), CoreError> {
    let invalid = || {
        CoreError::Invalid(
            "Patch paths do not match the selected files. No changes applied.".into(),
        )
    };
    for reverse in [false, true] {
        let mut args = vec!["apply", "--numstat", "-z"];
        if reverse {
            args.push("--reverse");
        }
        let output = exec
            .run_with(
                Some(repo.root()),
                &args,
                ExecOptions {
                    input: Some(patch.as_bytes().to_vec()),
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?;
        let mut actual = output
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(invalid)?
            .split(|&c| c == 0)
            .map(|line| {
                line.splitn(3, |&c| c == b'\t')
                    .nth(2)
                    .filter(|p| !p.is_empty())
                    .ok_or_else(invalid)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut expected: Vec<_> = files
            .iter()
            .map(|f| {
                if reverse {
                    f.old_path.as_deref().unwrap_or(&f.path).as_bytes()
                } else {
                    f.path.as_bytes()
                }
            })
            .collect();
        actual.sort_unstable();
        expected.sort_unstable();
        if actual != expected {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Applies a patch to the work tree only, falling back to a 3-way merge
/// (which leaves conflicts in the index). New files are added to git, like
/// IntelliJ's unshelve. Returns whether applying ended with conflicts.
pub async fn apply_patch(
    exec: &GitExecutor,
    repo: &Repository,
    patch: &str,
    files: &[PatchFile],
) -> Result<bool, CoreError> {
    if patch.trim().is_empty() {
        return Ok(false);
    }
    verify_apply_paths(exec, repo, patch, files).await?;
    let input = Some(patch.as_bytes().to_vec());
    let plain = ExecOptions {
        input: input.clone(),
        allow_failure: true,
        ..ExecOptions::default()
    };
    let r = exec
        .run_with(
            Some(repo.root()),
            &["apply", "--binary", "--whitespace=nowarn"],
            plain,
        )
        .await?;
    let mut conflicts = false;
    if r.exit_code != 0 {
        let staged_before = exec
            .run(
                Some(repo.root()),
                &["diff", "--cached", "--name-only", "--no-renames", "-z"],
            )
            .await?
            .stdout;
        let three_way = ExecOptions {
            input,
            allow_failure: true,
            ..ExecOptions::default()
        };
        let r3 = exec
            .run_with(
                Some(repo.root()),
                &["apply", "--binary", "--3way", "--whitespace=nowarn"],
                three_way,
            )
            .await?;
        if r3.exit_code != 0 && !r3.stderr.to_lowercase().contains("conflicts") {
            let msg = if r3.stderr.trim().is_empty() {
                r.stderr.trim()
            } else {
                r3.stderr.trim()
            };
            return Err(CoreError::Other(msg.to_string()));
        }
        conflicts = r3.stderr.to_lowercase().contains("conflict") || r3.exit_code != 0;
        // 3-way apply stages clean results: unstage them again, keep new
        // files added.
        if !conflicts {
            let clean: Vec<String> = files
                .iter()
                .filter(|f| f.status != ChangeStatus::Added)
                .filter(|f| {
                    !staged_before
                        .split(|&b| b == 0)
                        .any(|p| p == f.path.as_bytes())
                })
                .map(|f| f.path.clone())
                .collect();
            if !clean.is_empty() {
                exec.run_with(
                    Some(repo.root()),
                    &[
                        "--literal-pathspecs",
                        "reset",
                        "-q",
                        "--pathspec-from-file=-",
                        "--pathspec-file-nul",
                    ],
                    ExecOptions {
                        input: Some(nul_list(&clean)),
                        allow_failure: true,
                        ..ExecOptions::default()
                    },
                )
                .await?;
            }
        }
    }
    // Three-way apply already updates the index. In particular, do not
    // stage conflict-marker files and accidentally resolve their index stages.
    if conflicts {
        return Ok(true);
    }
    let added: Vec<String> = files
        .iter()
        .filter(|f| matches!(f.status, ChangeStatus::Added | ChangeStatus::Copied))
        .map(|f| f.path.clone())
        .collect();
    if !added.is_empty() {
        // Reference swallows failures here (a partial apply is not fatal).
        let _ = stage_patch_paths(exec, repo, "-f", &added).await;
    }
    let moved: Vec<String> = files
        .iter()
        .filter(|f| f.status == ChangeStatus::Renamed)
        .flat_map(|f| [Some(f.path.clone()), f.old_path.clone()])
        .flatten()
        .collect();
    if !moved.is_empty() {
        stage_patch_paths(exec, repo, "-A", &moved).await?;
    }
    Ok(conflicts)
}

async fn stage_patch_paths(
    exec: &GitExecutor,
    repo: &Repository,
    mode: &str,
    paths: &[String],
) -> Result<(), CoreError> {
    exec.run_with(
        Some(repo.root()),
        &[
            "--literal-pathspecs",
            "add",
            mode,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        ExecOptions {
            input: Some(nul_list(paths)),
            allow_failure: true,
            ..ExecOptions::default()
        },
    )
    .await?;
    Ok(())
}

/// Decodes a text Git patch as strict UTF-8 (ASCII is a subset). A UTF-8 BOM
/// is safe to strip; guessing a legacy encoding can corrupt hunk text.
/// Git binary patch data is ASCII-armored, so NULs are not valid here.
pub(crate) fn read_patch_utf8(path: &Path) -> Result<String, CoreError> {
    if let Some(mut text) = decode_patch_text(std::fs::read(path)?) {
        if text.starts_with('\u{feff}') {
            text.drain(..'\u{feff}'.len_utf8());
        }
        return Ok(text);
    }
    Err(CoreError::Invalid(format!(
        "Unsupported patch encoding for {}. Save the Git patch as UTF-8 and try again.",
        path.display()
    )))
}

/// Applies a patch read from a file (Import / Apply Patch from disk).
pub async fn apply_patch_file(
    exec: &GitExecutor,
    repo: &Repository,
    path: &Path,
    files: &[PatchFile],
) -> Result<bool, CoreError> {
    let patch = read_patch_utf8(path)?;
    apply_patch(exec, repo, &patch, files).await
}

/// Creates a patch from commits (log / file history): the diff from the
/// parent of the oldest commit to the newest one, optionally limited to
/// the given paths. `only` lists selected new-side paths (`None` = all).
pub async fn create_patch_from_commits(
    exec: &GitExecutor,
    repo: &Repository,
    hashes: &[String],
    only: Option<&[String]>,
    reverse: bool,
) -> Result<CommitsPatch, CoreError> {
    if hashes.is_empty() {
        return Err(CoreError::Invalid("no commits selected".into()));
    }
    let mut rev_args: Vec<String> = vec![
        "rev-list".into(),
        "--no-walk=sorted".into(),
        "--topo-order".into(),
        "--reverse".into(),
    ];
    git_args::revisions(hashes)?;
    rev_args.push("--end-of-options".into());
    rev_args.extend(hashes.iter().cloned());
    let order_out = exec
        .run_with(
            Some(repo.root()),
            &arg_refs(&rev_args),
            quiet_env(HashMap::new()),
        )
        .await?;
    let order: Vec<String> = order_out
        .stdout_utf8()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    let oldest = order.first().cloned().unwrap_or_else(|| hashes[0].clone());
    let newest = order
        .last()
        .cloned()
        .unwrap_or_else(|| hashes[hashes.len() - 1].clone());

    let parent_arg = format!("{oldest}^");
    let parent = exec
        .run_with(
            Some(repo.root()),
            &["rev-parse", "-q", "--verify", &parent_arg],
            quiet_allow_failure(),
        )
        .await?;
    let base = if parent.exit_code == 0 {
        parent.stdout_utf8().trim().to_string()
    } else {
        EMPTY_TREE.to_string()
    };

    let root = repo.root().to_string_lossy().into_owned();
    let mut name_status_args = vec!["diff", "--name-status", "-z", "-M"];
    if only.is_some() {
        name_status_args.extend(["--no-ext-diff", "--no-textconv"]);
    }
    name_status_args.extend([base.as_str(), newest.as_str()]);
    let names = exec
        .run_with(
            Some(repo.root()),
            &name_status_args,
            quiet_env(HashMap::new()),
        )
        .await?;
    let name_status = if only.is_some() {
        String::from_utf8(names.stdout).map_err(|_| {
            CoreError::Invalid(
                "Cannot verify exact paths in a patch with non-UTF-8 filenames".into(),
            )
        })?
    } else {
        names.stdout_utf8()
    };
    let parts = split_nul(&name_status);
    let mut files: Vec<Change> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let st = parts[i];
        i += 1;
        if st.is_empty() {
            continue;
        }
        let letter = st.as_bytes()[0];
        let status = match letter {
            b'A' => ChangeStatus::Added,
            b'D' => ChangeStatus::Deleted,
            b'R' => ChangeStatus::Renamed,
            b'C' => ChangeStatus::Copied,
            b'T' => ChangeStatus::TypeChanged,
            _ => ChangeStatus::Modified,
        };
        if matches!(letter, b'R' | b'C') {
            let old_path = parts.get(i).map(|s| s.to_string());
            i += 1;
            let path = parts.get(i).map(|s| s.to_string());
            i += 1;
            if let Some(path) = path {
                files.push(Change {
                    root: root.clone(),
                    path,
                    old_path,
                    status,
                    index: None,
                    work_tree: None,
                    additions: None,
                    deletions: None,
                    binary: None,
                });
            }
        } else if let Some(path) = parts.get(i) {
            i += 1;
            files.push(Change {
                root: root.clone(),
                path: path.to_string(),
                old_path: None,
                status,
                index: None,
                work_tree: None,
                additions: None,
                deletions: None,
                binary: None,
            });
        }
    }

    // A missing scoped path must not leave a trailing bare `--`: Git treats
    // that invocation as an unscoped diff. Match all requested paths exactly.
    if let Some(selected) = only {
        if selected.is_empty()
            || selected
                .iter()
                .any(|path| !files.iter().any(|file| file.path == *path))
        {
            return Err(CoreError::Invalid(
                "A selected file has no change in this commit".into(),
            ));
        }
        fn file_paths(file: &Change) -> [Option<&str>; 2] {
            [Some(file.path.as_str()), file.old_path.as_deref()]
        }
        for file in files.iter().filter(|file| selected.contains(&file.path)) {
            if file.status == ChangeStatus::Copied {
                return Err(CoreError::Invalid(
                    "Cannot safely scope copied files in this patch".into(),
                ));
            }
            // Even literal Git pathspecs also match descendants if one side of
            // the change turns a file into a directory (or vice versa).
            for path in file_paths(file).into_iter().flatten() {
                if files
                    .iter()
                    .filter(|other| !selected.contains(&other.path))
                    .flat_map(|other| file_paths(other).into_iter().flatten())
                    .any(|other| {
                        other == path
                            || other
                                .strip_prefix(path)
                                .is_some_and(|suffix| suffix.starts_with('/'))
                    })
                {
                    return Err(CoreError::Invalid(
                        "Cannot isolate the selected patch paths".into(),
                    ));
                }
            }
        }
        files.retain(|file| selected.contains(&file.path));
    }
    let paths: Vec<_> = files
        .iter()
        .flat_map(|file| file.old_path.iter().chain(std::iter::once(&file.path)))
        .cloned()
        .collect();
    let mut diff_args: Vec<String> = vec![];
    if only.is_some() {
        diff_args.push("--literal-pathspecs".into());
    }
    diff_args.extend(["diff".into(), "--binary".into(), "-M".into()]);
    if only.is_some() {
        diff_args.extend(["--no-ext-diff".into(), "--no-textconv".into()]);
    }
    if reverse {
        diff_args.push("-R".into());
    }
    diff_args.push(base.clone());
    diff_args.push(newest.clone());
    diff_args.push("--".into());
    diff_args.extend(paths);
    let patch = decode_generated_patch(
        exec.run_with(
            Some(repo.root()),
            &arg_refs(&diff_args),
            quiet_env(HashMap::new()),
        )
        .await?
        .stdout,
    )?;
    Ok(CommitsPatch {
        base,
        newest,
        files,
        patch,
    })
}

/// Reverses a text patch (swaps old and new). Binary sections are kept as
/// they are (port of `reversePatch`).
pub fn reverse_patch(patch: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in patch.split('\n') {
        if let Some((a, b)) = match_diff_header(line) {
            out.push(format!("diff --git a/{b} b/{a}"));
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            let swapped = rest
                .strip_prefix("a/")
                .map(|p| format!("b/{p}"))
                .unwrap_or_else(|| rest.to_string());
            out.push(format!("+++ {swapped}"));
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            // Keep "--- " before "+++ ": swap with the previous line.
            let prev = out.pop().unwrap_or_default();
            let swapped = rest
                .strip_prefix("b/")
                .map(|p| format!("a/{p}"))
                .unwrap_or_else(|| rest.to_string());
            out.push(format!("--- {swapped}"));
            out.push(prev);
            continue;
        }
        if let Some(rest) = line.strip_prefix("new file mode") {
            out.push(format!("deleted file mode{rest}"));
            continue;
        }
        if let Some(rest) = line.strip_prefix("deleted file mode") {
            out.push(format!("new file mode{rest}"));
            continue;
        }
        let mut matched = false;
        for kind in ["rename", "copy"] {
            if let Some(rest) = line.strip_prefix(&format!("{kind} from ")) {
                out.push(format!("{kind} to {rest}"));
                matched = true;
                break;
            }
            if let Some(rest) = line.strip_prefix(&format!("{kind} to ")) {
                // "<kind> from" must come first.
                let prev = out.pop().unwrap_or_default();
                out.push(format!("{kind} from {rest}"));
                out.push(prev);
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if let Some((old, new, tail)) = parse_index_line(line) {
            out.push(format!("index {new}..{old}{tail}"));
            continue;
        }
        if let Some((old_range, new_range, tail)) = parse_hunk_header(line) {
            out.push(format!("@@ -{new_range} +{old_range} @@{tail}"));
            continue;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            out.push(format!("-{}", &line[1..]));
        } else if line.starts_with('-') && !line.starts_with("---") {
            out.push(format!("+{}", &line[1..]));
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

/// `index <hex>..<hex><tail>` line.
fn parse_index_line(line: &str) -> Option<(String, String, String)> {
    let rest = line.strip_prefix("index ")?;
    let dotdot = rest.find("..")?;
    let old = &rest[..dotdot];
    let after = &rest[dotdot + 2..];
    let hex_len = after
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(after.len());
    let new = &after[..hex_len];
    let tail = &after[hex_len..];
    if old.is_empty() || new.is_empty() || !old.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((old.to_string(), new.to_string(), tail.to_string()))
}

/// `@@ -<range> +<range> @@<tail>` line.
fn parse_hunk_header(line: &str) -> Option<(String, String, String)> {
    let rest = line.strip_prefix("@@ -")?;
    let sep = rest.find(" +")?;
    let old_range = &rest[..sep];
    let after = &rest[sep + 2..];
    let end = after.find(" @@")?;
    let new_range = &after[..end];
    let tail = &after[end + 3..];
    Some((
        old_range.to_string(),
        new_range.to_string(),
        tail.to_string(),
    ))
}

/// The ordinary dialog must not emit a rebased patch when Git's header
/// syntax cannot be rewritten unambiguously. With no prefix, keep the
/// original Git-generated bytes (including quoted names) unchanged.
pub(super) fn rebase_confirmed_patch_paths(
    patch: &str,
    repo_root: &Path,
    base_path: &Path,
) -> Result<String, CoreError> {
    let relative = repo_root.strip_prefix(base_path).map_err(|_| {
        CoreError::Invalid("The base directory must contain every selected repository.".into())
    })?;
    if relative.as_os_str().is_empty() {
        return Ok(patch.to_owned());
    }
    let unsupported = || {
        CoreError::Invalid(
        "Cannot safely rebase this patch's quoted or ambiguous file paths. Use the repository root as the base, or export each repository separately.".into(),
    )
    };
    let relative = relative.to_str().ok_or_else(unsupported)?;
    if relative
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\\'))
        || relative.contains(" a/")
        || relative.contains(" b/")
    {
        return Err(unsupported());
    }
    for header in patch
        .lines()
        .filter_map(|line| line.strip_prefix("diff --git "))
    {
        let (paths, divider) = header
            .strip_prefix("a/")
            .map(|p| (p, " b/"))
            .or_else(|| header.strip_prefix("b/").map(|p| (p, " a/")))
            .ok_or_else(unsupported)?;
        let mut fields = paths.split(divider);
        let old = fields.next().unwrap_or_default();
        let new = fields.next().unwrap_or_default();
        if old.is_empty()
            || new.is_empty()
            || fields.next().is_some()
            || old.contains('"')
            || new.contains('"')
        {
            return Err(unsupported());
        }
    }
    Ok(rebase_patch_paths(patch, repo_root, base_path))
}

/// Rewrites the paths of a git patch produced in `repo_root` so that they
/// are relative to `base_path`. Files outside of the base path keep a
/// `../`-style relative path (port of `rebasePatchPaths`).
pub fn rebase_patch_paths(patch: &str, repo_root: &Path, base_path: &Path) -> String {
    let rel = path_relative(base_path, repo_root);
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() {
        return patch.to_string();
    }
    let fix = |p: &str| format!("{rel}/{p}");
    let mut out: Vec<String> = Vec::new();
    let mut in_headers = false;
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            in_headers = true;
            if let Some((a, b)) = match_diff_header(line) {
                out.push(format!("diff --git a/{} b/{}", fix(&a), fix(&b)));
            } else if let Some((old, new)) = line
                .strip_prefix("diff --git b/")
                .and_then(|line| line.rsplit_once(" a/"))
            {
                out.push(format!("diff --git b/{} a/{}", fix(old), fix(new)));
            } else {
                out.push(line.to_owned());
            }
            continue;
        }
        if line.starts_with("@@ ") || line == "GIT binary patch" {
            in_headers = false;
        }
        if !in_headers {
            out.push(line.to_owned());
            continue;
        }
        if let Some((marker, side, rest)) = parse_minus_plus_line(line) {
            out.push(format!("{marker} {side}/{}", fix(rest)));
            continue;
        }
        let mut matched = false;
        for kind in ["rename", "copy"] {
            for dir in ["from", "to"] {
                let prefix = format!("{kind} {dir} ");
                if let Some(rest) = line.strip_prefix(&prefix) {
                    out.push(format!("{kind} {dir} {}", fix(rest)));
                    matched = true;
                    break;
                }
            }
            if matched {
                break;
            }
        }
        if matched {
            continue;
        }
        out.push(line.to_string());
    }
    out.join("\n")
}

/// `---|+++ a|b/<path>` line.
fn parse_minus_plus_line(line: &str) -> Option<(&'static str, &'static str, &str)> {
    let (marker, rest) = line
        .strip_prefix("--- ")
        .map(|rest| ("---", rest))
        .or_else(|| line.strip_prefix("+++ ").map(|rest| ("+++", rest)))?;
    let side: &'static str = match rest.as_bytes().first()? {
        b'a' => "a",
        b'b' => "b",
        _ => return None,
    };
    let path = rest.get(1..)?;
    if !path.starts_with('/') {
        return None;
    }
    Some((marker, side, &path[1..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::git_ops::delete_paths;
    use crate::commit::git_ops::rollback_changes;
    use crate::commit::testutil::{
        commit_all, find, init_repo, open_repo, out, test_executor, TempDir,
    };
    use std::fs;

    #[test]
    fn split_patch_and_header_paths() {
        let patch = "\
diff --git a/x.txt b/x.txt\nindex 111..222 100644\n--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-a\n+b\n\
diff --git a/dir/with space.txt b/dir/with space.txt\nnew file mode 100644\n";
        let sections = split_patch(patch);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].0, "x.txt");
        assert_eq!(sections[1].0, "dir/with space.txt");
        // Quoted path with octal-escaped UTF-8 bytes (Latin-1 `ä`).
        let quoted = "diff --git \"a/\\303\\244.txt\" \"b/\\303\\244.txt\"\n";
        let header = quoted.lines().next().unwrap();
        assert_eq!(parse_diff_header_path(header), "ä.txt");
        // Multi-byte UTF-8 names (3- and 4-byte sequences) round-trip too.
        let cjk = "diff --git \"a/\\344\\270\\255.txt\" \"b/\\344\\270\\255.txt\"\n";
        assert_eq!(
            parse_diff_header_path(cjk.lines().next().unwrap()),
            "中.txt"
        );
        let emoji = "diff --git \"a/\\360\\237\\230\\200.png\" \"b/\\360\\237\\230\\200.png\"\n";
        assert_eq!(
            parse_diff_header_path(emoji.lines().next().unwrap()),
            "😀.png"
        );
        // No " b/" at all: kept as-is (tolerated).
        assert_eq!(parse_diff_header_path("diff --git a/single"), "a/single");
    }

    #[test]
    fn unquote_decodes_utf8_octal_escapes_and_c_escapes() {
        // Plain text (no quotes) is returned unchanged.
        assert_eq!(unquote("plain/path.txt"), "plain/path.txt");
        assert_eq!(unquote("\"a/\\303\\244.txt\""), "a/ä.txt");
        assert_eq!(unquote("\"a/\\344\\270\\255.txt\""), "a/中.txt");
        assert_eq!(unquote("\"a/\\360\\237\\230\\200.png\""), "a/😀.png");
        // C escapes keep their ASCII meaning.
        assert_eq!(unquote("\"a\\tb\\nc\\\"d\\\\e.txt\""), "a\tb\nc\"d\\e.txt");
        // Invalid UTF-8 survives lossily instead of panicking.
        assert_eq!(unquote("\"a/\\377.txt\""), "a/\u{fffd}.txt");
        // An out-of-range octal is not a valid byte: kept literally.
        assert_eq!(unquote("\"a\\777.txt\""), "a\\777.txt");
    }

    #[test]
    fn split_patch_keys_quoted_utf8_paths() {
        let patch = "\
diff --git \"a/\\344\\270\\255.txt\" \"b/\\344\\270\\255.txt\"\nnew file mode 100644\n--- /dev/null\n+++ \"b/\\344\\270\\255.txt\"\n@@ -0,0 +1 @@\n+x\n\
diff --git \"a/emoji \\360\\237\\230\\200.txt\" \"b/emoji \\360\\237\\230\\200.txt\"\n";
        let sections = split_patch(patch);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].0, "中.txt");
        assert_eq!(sections[1].0, "emoji 😀.txt");
    }

    #[test]
    fn reverse_patch_swaps_sides() {
        let patch = "\
diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n\
diff --git a/old.txt b/new.txt\nsimilarity index 90%\nrename from old.txt\nrename to new.txt\n";
        let reversed = reverse_patch(patch);
        let lines: Vec<&str> = reversed.split('\n').collect();
        assert_eq!(lines[0], "diff --git a/a.txt b/a.txt");
        assert_eq!(lines[1], "index 2222222..1111111 100644");
        assert_eq!(lines[2], "--- a/a.txt");
        assert_eq!(lines[3], "+++ b/a.txt");
        assert_eq!(lines[4], "@@ -1 +1 @@");
        assert_eq!(lines[5], "+one");
        assert_eq!(lines[6], "-two");
        // After the swap "rename from" comes first, "rename to" second.
        assert!(lines.contains(&"rename from new.txt"));
        assert!(lines.contains(&"rename to old.txt"));
        let from_idx = lines
            .iter()
            .position(|l| *l == "rename from new.txt")
            .unwrap();
        let to_idx = lines
            .iter()
            .position(|l| *l == "rename to old.txt")
            .unwrap();
        assert_eq!(from_idx + 1, to_idx);
        // New/deleted file modes swap.
        let modes = reverse_patch("new file mode 100644\ndeleted file mode 100755\n");
        assert_eq!(
            modes.split('\n').take(2).collect::<Vec<_>>(),
            vec!["deleted file mode 100644", "new file mode 100755"]
        );
    }

    #[tokio::test]
    async fn patch_exports_reject_invalid_utf8_in_tracked_untracked_and_committed_text() {
        let temp = TempDir::new("patch-legacy-source");
        let exec = test_executor();
        let dir = temp.path();
        init_repo(&exec, dir).await;
        fs::write(dir.join("tracked.txt"), b"original\n").unwrap();
        commit_all(&exec, dir, "initial").await;
        let repo = open_repo(&exec, dir);
        fs::write(dir.join("tracked.txt"), b"caf\xe9\n").unwrap();
        fs::write(dir.join("untracked.txt"), b"na\xefve\n").unwrap();
        repo.refresh().await.unwrap();
        let original_index = out(&exec, dir, &["ls-files", "--stage"]).await;
        let status = repo.status();
        assert_eq!(status.changes.len(), 1);
        assert_eq!(status.unversioned.len(), 1);
        for change in status.changes.iter().chain(status.unversioned.iter()) {
            let err = create_patch_from_changes(
                &exec,
                &repo,
                std::slice::from_ref(change),
                &CreatePatchOptions::default(),
            )
            .await
            .expect_err("non-UTF-8 Git text output must never be exported with substitutions");
            assert!(err.to_string().contains("UTF-8"), "{err}");
        }
        assert_eq!(
            out(&exec, dir, &["ls-files", "--stage"]).await,
            original_index
        );
        assert_eq!(fs::read(dir.join("tracked.txt")).unwrap(), b"caf\xe9\n");
        assert_eq!(fs::read(dir.join("untracked.txt")).unwrap(), b"na\xefve\n");

        commit_all(&exec, dir, "legacy source").await;
        let sha = out(&exec, dir, &["rev-parse", "HEAD"]).await;
        let err = create_patch_from_commits(&exec, &repo, &[sha], None, false)
            .await
            .expect_err("non-UTF-8 commit patch must not be rewritten");
        assert!(err.to_string().contains("UTF-8"), "{err}");
    }

    #[tokio::test]
    async fn patch_export_rejects_nul_when_attributes_force_a_text_diff() {
        let temp = TempDir::new("patch-forced-text-nul");
        let exec = test_executor();
        let dir = temp.path();
        init_repo(&exec, dir).await;
        fs::write(dir.join(".gitattributes"), "data.bin diff\n").unwrap();
        fs::write(dir.join("data.bin"), b"old\0value\n").unwrap();
        commit_all(&exec, dir, "initial").await;
        fs::write(dir.join("data.bin"), b"new\0value\n").unwrap();
        let repo = open_repo(&exec, dir);
        repo.refresh().await.unwrap();
        let changes = repo.status().changes;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "data.bin");
        let index = out(&exec, dir, &["ls-files", "--stage"]).await;

        let err = create_patch_from_changes(&exec, &repo, &changes, &CreatePatchOptions::default())
            .await
            .expect_err("a forced-text NUL diff is not a portable patch");
        assert!(err.to_string().contains("NUL"), "{err}");
        assert_eq!(fs::read(dir.join("data.bin")).unwrap(), b"new\0value\n");
        assert_eq!(out(&exec, dir, &["ls-files", "--stage"]).await, index);
    }

    #[tokio::test]
    async fn create_patch_includes_untracked_and_binary_and_applies_back() {
        // Port of the shelve-patch test of `commit.test.ts`.
        let dir = TempDir::new("patch-create");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;

        fs::write(dir.path().join("a.txt"), "shelved\n").unwrap();
        fs::write(dir.path().join("u.bin"), [0u8, 1, 2, 3]).unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let sel = vec![
            find(&snap.changes, "a.txt").clone(),
            find(&snap.unversioned, "u.bin").clone(),
        ];
        let result = create_patch_from_changes(&exec, &repo, &sel, &CreatePatchOptions::default())
            .await
            .unwrap();

        assert_eq!(result.files.len(), 2);
        let u = result.files.iter().find(|f| f.path == "u.bin").unwrap();
        assert_eq!(u.status, ChangeStatus::Added);
        assert!(u.new_blob.is_some());
        assert!(u.old_blob.is_none());
        // The real index was untouched.
        assert_eq!(
            out(&exec, dir.path(), &["status", "--porcelain"])
                .await
                .lines()
                .count(),
            2,
            "real index untouched"
        );
        let sections = split_patch(&result.patch);
        let keys: Vec<&String> = sections.iter().map(|(k, _)| k).collect();
        let mut sorted: Vec<String> = keys.into_iter().cloned().collect();
        sorted.sort();
        assert_eq!(sorted, vec!["a.txt".to_string(), "u.bin".to_string()]);

        // Revert the work tree, then apply the sections back one by one.
        rollback_changes(&exec, &repo, &sel, true).await.unwrap();
        delete_paths(&repo, &["u.bin".to_string()]).unwrap();
        assert_eq!(out(&exec, dir.path(), &["status", "--porcelain"]).await, "");

        let a_section = sections
            .iter()
            .find(|(k, _)| k == "a.txt")
            .map(|(_, s)| s.clone())
            .unwrap();
        let a_files: Vec<PatchFile> = result
            .files
            .iter()
            .filter(|f| f.path == "a.txt")
            .cloned()
            .collect();
        apply_patch(&exec, &repo, &a_section, &a_files)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "shelved\n"
        );
        assert!(!dir.path().join("u.bin").exists());

        let u_section = sections
            .iter()
            .find(|(k, _)| k == "u.bin")
            .map(|(_, s)| s.clone())
            .unwrap();
        let u_files: Vec<PatchFile> = result
            .files
            .iter()
            .filter(|f| f.path == "u.bin")
            .cloned()
            .collect();
        apply_patch(&exec, &repo, &u_section, &u_files)
            .await
            .unwrap();
        assert_eq!(
            fs::read(dir.path().join("u.bin")).unwrap(),
            vec![0u8, 1, 2, 3]
        );
        // Unshelve adds new files to git.
        assert_eq!(
            out(&exec, dir.path(), &["status", "--porcelain", "--", "u.bin"]).await,
            "A  u.bin"
        );
    }

    #[tokio::test]
    async fn patch_staging_treats_added_and_renamed_paths_literally() {
        let dir = TempDir::new("patch-stage-literal");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("old"), "rename me\n").unwrap();
        fs::write(dir.path().join("a1.txt"), "base a\n").unwrap();
        fs::write(dir.path().join("b1.txt"), "base b\n").unwrap();
        commit_all(&exec, dir.path(), "init").await;
        exec.run(Some(dir.path()), &["mv", "old", "a[1].txt"])
            .await
            .unwrap();
        fs::write(dir.path().join("b[1].txt"), "new file\n").unwrap();
        exec.run(
            Some(dir.path()),
            &["--literal-pathspecs", "add", "--", "b[1].txt"],
        )
        .await
        .unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let change_set = repo.status().changes;
        let patch =
            create_patch_from_changes(&exec, &repo, &change_set, &CreatePatchOptions::default())
                .await
                .unwrap();
        assert!(patch
            .files
            .iter()
            .any(|file| file.status == ChangeStatus::Renamed && file.path == "a[1].txt"));
        assert!(patch
            .files
            .iter()
            .any(|file| file.status == ChangeStatus::Added && file.path == "b[1].txt"));
        exec.run(Some(dir.path()), &["reset", "--hard", "HEAD"])
            .await
            .unwrap();
        fs::write(dir.path().join("a1.txt"), "unrelated a\n").unwrap();
        fs::write(dir.path().join("b1.txt"), "unrelated b\n").unwrap();
        assert!(!apply_patch(&exec, &repo, &patch.patch, &patch.files)
            .await
            .unwrap());
        let status = exec
            .run(
                Some(dir.path()),
                &["status", "--porcelain", "--", "a1.txt", "b1.txt"],
            )
            .await
            .unwrap();
        assert_eq!(status.stdout_utf8(), " M a1.txt\n M b1.txt\n");
        assert_eq!(
            out(&exec, dir.path(), &["show", ":a[1].txt"]).await,
            "rename me"
        );
        assert_eq!(
            out(&exec, dir.path(), &["show", ":b[1].txt"]).await,
            "new file"
        );
    }

    #[tokio::test]
    async fn reverse_text_patch_undoes_changes_and_rebased_paths_apply() {
        // Port of `commitGaps.test.ts` "reverse patch undoes the change…".
        let parent = TempDir::new("patch-gaps-parent");
        let dir = parent.path().join("repo");
        fs::create_dir_all(dir.join("src")).unwrap();
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        fs::write(dir.join("src").join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(dir.join("old.txt"), "old\n").unwrap();
        commit_all(&exec, &dir, "init").await;

        fs::write(dir.join("src").join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
        fs::write(dir.join("new.txt"), "new\n").unwrap();
        fs::remove_file(dir.join("old.txt")).unwrap();

        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        let mut changes = repo.status().changes.clone();
        changes.extend(repo.status().unversioned.clone());
        let result =
            create_patch_from_changes(&exec, &repo, &changes, &CreatePatchOptions::default())
                .await
                .unwrap();
        // git diff -R produces a reversed patch too.
        let git_reverse = create_patch_from_changes(
            &exec,
            &repo,
            &changes,
            &CreatePatchOptions {
                reverse: true,
                ..CreatePatchOptions::default()
            },
        )
        .await
        .unwrap()
        .patch;
        assert!(git_reverse.lines().any(|l| l == "-TWO"));

        // The reversed text patch brings the work tree back to HEAD.
        let reversed = reverse_patch(&result.patch);
        let rev_path = parent.path().join("rev.patch");
        fs::write(&rev_path, &reversed).unwrap();
        exec.run(Some(&dir), &["apply", "../rev.patch"])
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("src").join("a.txt")).unwrap(),
            "one\ntwo\nthree\n"
        );
        assert!(!dir.join("new.txt").exists());
        assert_eq!(fs::read_to_string(dir.join("old.txt")).unwrap(), "old\n");

        // Paths relative to the parent directory apply from there.
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let rebased = rebase_patch_paths(&result.patch, &dir, parent.path());
        assert!(rebased
            .lines()
            .any(|l| l == format!("diff --git a/{name}/src/a.txt b/{name}/src/a.txt")));
        assert!(rebased
            .lines()
            .any(|l| l == format!("+++ b/{name}/new.txt")));
        let rebased_path = parent.path().join(format!("{name}.patch"));
        fs::write(&rebased_path, &rebased).unwrap();
        exec.run(Some(parent.path()), &["apply", &format!("{name}.patch")])
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("src").join("a.txt")).unwrap(),
            "one\nTWO\nthree\nfour\n"
        );
    }

    #[tokio::test]
    async fn create_patch_from_commits_ranges_and_selection() {
        let dir = TempDir::new("patch-commits");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(
            dir.path().join("a.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\n",
        )
        .unwrap();
        fs::write(dir.path().join("drop.txt"), "drop\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        exec.run(Some(dir.path()), &["rm", "drop.txt"])
            .await
            .unwrap();
        exec.run(Some(dir.path()), &["mv", "a.txt", "renamed.txt"])
            .await
            .unwrap();
        // Keep the edit small: git rename detection needs >= 50% similarity.
        fs::write(
            dir.path().join("renamed.txt"),
            "one\ntwo\nthree\nfour\nfive\nseven\n",
        )
        .unwrap();
        commit_all(&exec, dir.path(), "second").await;

        let repo = open_repo(&exec, dir.path());
        let second = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let result =
            create_patch_from_commits(&exec, &repo, std::slice::from_ref(&second), None, false)
                .await
                .unwrap();
        assert_eq!(
            result.base,
            out(&exec, dir.path(), &["rev-parse", "HEAD~1"]).await
        );
        assert_eq!(result.newest, second);
        let paths: Vec<&String> = result.files.iter().map(|c| &c.path).collect();
        assert!(paths.contains(&&"renamed.txt".to_string()));
        assert!(paths.contains(&&"drop.txt".to_string()));
        assert!(result.patch.contains("+seven"));
        // Renames keep their old path.
        let renamed = result
            .files
            .iter()
            .find(|c| c.path == "renamed.txt")
            .unwrap();
        assert_eq!(renamed.old_path.as_deref(), Some("a.txt"));
        assert_eq!(renamed.status, ChangeStatus::Renamed);

        // Limited to one path: the patch mentions only that file.
        let limited = create_patch_from_commits(
            &exec,
            &repo,
            std::slice::from_ref(&second),
            Some(&["drop.txt".to_string()]),
            false,
        )
        .await
        .unwrap();
        assert!(!limited.patch.contains("+three"));
        assert!(limited.patch.contains("drop.txt"));

        let rename_only = create_patch_from_commits(
            &exec,
            &repo,
            std::slice::from_ref(&second),
            Some(&["renamed.txt".into()]),
            false,
        )
        .await
        .unwrap();
        assert!(rename_only.patch.contains("rename from a.txt\n"));
        assert!(rename_only.patch.contains("rename to renamed.txt\n"));
        assert!(!rename_only.patch.contains("drop.txt"));

        // Reverse flag produces the undo patch.
        let reversed = create_patch_from_commits(&exec, &repo, &[second], None, true)
            .await
            .unwrap();
        assert!(reversed.patch.lines().any(|l| l == "-seven"));
    }

    #[tokio::test]
    async fn historical_patch_refuses_lossy_name_matching() {
        let dir = TempDir::new("patch-non-utf8");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("base.txt"), "original\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        let blob = out(&exec, dir.path(), &["rev-parse", "HEAD:base.txt"]).await;
        let parent = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        // Construct a historical tree directly: macOS may refuse to create
        // a byte-invalid name in the working tree, but Git tree names are bytes.
        let mut input = format!("100644 blob {blob}\talias-�.txt").into_bytes();
        input.push(0);
        input.extend_from_slice(format!("100644 blob {blob}\talias-").as_bytes());
        input.push(255);
        input.extend_from_slice(b".txt\0");
        let tree = exec
            .run_with(
                Some(dir.path()),
                &["mktree", "-z"],
                ExecOptions {
                    input: Some(input),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .stdout_utf8();
        let tip = out(
            &exec,
            dir.path(),
            &["commit-tree", tree.trim(), "-p", &parent, "-m", "bytes"],
        )
        .await;
        let repo = open_repo(&exec, dir.path());
        let error =
            create_patch_from_commits(&exec, &repo, &[tip], Some(&["alias-�.txt".into()]), false)
                .await
                .unwrap_err();
        assert!(error.to_string().contains("non-UTF-8 filenames"));
    }

    #[tokio::test]
    async fn historical_patch_refuses_file_directory_pathspec_overlap() {
        let dir = TempDir::new("patch-directory-overlap");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("switch"), "old file\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::remove_file(dir.path().join("switch")).unwrap();
        fs::create_dir(dir.path().join("switch")).unwrap();
        fs::write(dir.path().join("switch/other.txt"), "separate child\n").unwrap();
        commit_all(&exec, dir.path(), "tree shape").await;
        let repo = open_repo(&exec, dir.path());
        let tip = out(&exec, dir.path(), &["rev-parse", "HEAD"]).await;
        let error =
            create_patch_from_commits(&exec, &repo, &[tip], Some(&["switch".into()]), false)
                .await
                .unwrap_err();
        assert!(error.to_string().contains("Cannot isolate"));
    }

    #[tokio::test]
    async fn apply_patch_file_reads_from_disk() {
        let dir = TempDir::new("patch-file");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();

        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let result = create_patch_from_changes(
            &exec,
            &repo,
            &repo.status().changes,
            &CreatePatchOptions::default(),
        )
        .await
        .unwrap();
        let patch_path = dir.path().join("change.patch");
        fs::write(&patch_path, &result.patch).unwrap();
        exec.run(Some(dir.path()), &["checkout", "--", "."])
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\n"
        );

        let conflicts = apply_patch_file(&exec, &repo, &patch_path, &result.files)
            .await
            .unwrap();
        assert!(!conflicts);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\ntwo\n"
        );
    }

    #[tokio::test]
    async fn apply_patch_conflict_falls_back_to_3way() {
        let dir = TempDir::new("patch-conflict");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("a.txt"), "one\nX\nthree\n").unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let result = create_patch_from_changes(
            &exec,
            &repo,
            &repo.status().changes,
            &CreatePatchOptions::default(),
        )
        .await
        .unwrap();
        // Reset, then make a conflicting local edit that plain `git apply`
        // rejects and the 3-way fallback conflicts on.
        exec.run(Some(dir.path()), &["checkout", "--", "."])
            .await
            .unwrap();
        fs::write(dir.path().join("a.txt"), "one\nY\nthree\n").unwrap();
        // `--3way` implies `--index`: the local edit must match the index,
        // so stage it — then the 3-way fallback leaves a conflict.
        exec.run(Some(dir.path()), &["add", "a.txt"]).await.unwrap();
        let conflicts = apply_patch(&exec, &repo, &result.patch, &result.files)
            .await
            .unwrap();
        assert!(conflicts, "expected a 3-way conflict");
        repo.refresh().await.unwrap();
        assert_eq!(repo.status().conflicts.len(), 1);
        // A garbage patch is a hard error, not a conflict.
        let err = apply_patch(&exec, &repo, "not a patch at all\n", &result.files).await;
        assert!(err.is_err());
    }
    // Creating a binary patch must neither rewrite the real index nor lose
    // tracked binary modifications and deletions on restoration.
    #[tokio::test]
    async fn binary_patch_preserves_nonempty_index_and_restores_tracked_bytes() {
        let dir = TempDir::new("patch-index-binary");
        let exec = test_executor();
        init_repo(&exec, dir.path()).await;
        for (name, bytes) in [
            ("keep", &b"base\n"[..]),
            ("改 file.bin", &b"\0old\xff"[..]),
            ("deleted.bin", &b"\0delete\xfe"[..]),
        ] {
            fs::write(dir.path().join(name), bytes).unwrap();
        }
        commit_all(&exec, dir.path(), "base").await;
        fs::write(dir.path().join("keep"), b"staged\0content").unwrap();
        exec.run(Some(dir.path()), &["add", "keep"]).await.unwrap();
        exec.run(Some(dir.path()), &["update-index", "--chmod=+x", "keep"])
            .await
            .unwrap();
        let before = out(&exec, dir.path(), &["ls-files", "--stage", "--", "keep"]).await;
        fs::write(dir.path().join("keep"), b"unstaged\0content").unwrap();
        fs::write(dir.path().join("改 file.bin"), b"\0new\xfe").unwrap();
        fs::remove_file(dir.path().join("deleted.bin")).unwrap();
        let repo = open_repo(&exec, dir.path());
        repo.refresh().await.unwrap();
        let snap = repo.status();
        let selected = vec![
            find(&snap.changes, "改 file.bin").clone(),
            find(&snap.changes, "deleted.bin").clone(),
        ];
        let patch =
            create_patch_from_changes(&exec, &repo, &selected, &CreatePatchOptions::default())
                .await
                .unwrap();
        assert_eq!(
            out(&exec, dir.path(), &["ls-files", "--stage", "--", "keep"]).await,
            before
        );
        assert!(before.starts_with("100755 "));
        let index = std::process::Command::new("git")
            .current_dir(dir.path())
            .args(["show", ":keep"])
            .output()
            .unwrap();
        assert_eq!(index.stdout, b"staged\0content");
        rollback_changes(&exec, &repo, &selected, true)
            .await
            .unwrap();
        assert!(!apply_patch(&exec, &repo, &patch.patch, &patch.files)
            .await
            .unwrap());
        assert_eq!(
            fs::read(dir.path().join("改 file.bin")).unwrap(),
            b"\0new\xfe"
        );
        assert!(!dir.path().join("deleted.bin").exists());
        assert_eq!(
            out(&exec, dir.path(), &["ls-files", "--stage", "--", "keep"]).await,
            before
        );
        assert_eq!(
            fs::read(dir.path().join("keep")).unwrap(),
            b"unstaged\0content"
        );
    }

    // Space and UTF-8 names must survive reverse and parent-directory
    // rebasing with literal expected worktree bytes in each direction.
    #[tokio::test]
    async fn reverse_and_rebase_utf8_space_path_preserves_bytes() {
        let parent = TempDir::new("patch-utf8-path");
        let dir = parent.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        let exec = test_executor();
        init_repo(&exec, &dir).await;
        exec.run(Some(&dir), &["config", "core.quotePath", "false"])
            .await
            .unwrap();
        fs::write(dir.join("名 space.txt"), b"before\n").unwrap();
        commit_all(&exec, &dir, "base").await;
        fs::write(dir.join("名 space.txt"), b"after\n").unwrap();
        let repo = open_repo(&exec, &dir);
        repo.refresh().await.unwrap();
        let patch = create_patch_from_changes(
            &exec,
            &repo,
            &repo.status().changes,
            &CreatePatchOptions::default(),
        )
        .await
        .unwrap();
        let reverse = parent.path().join("reverse.patch");
        fs::write(&reverse, reverse_patch(&patch.patch)).unwrap();
        exec.run(Some(&dir), &["apply", "../reverse.patch"])
            .await
            .unwrap();
        assert_eq!(fs::read(dir.join("名 space.txt")).unwrap(), b"before\n");
        let rebased = parent.path().join("rebased.patch");
        fs::write(
            &rebased,
            rebase_patch_paths(&patch.patch, &dir, parent.path()),
        )
        .unwrap();
        exec.run(Some(parent.path()), &["apply", "rebased.patch"])
            .await
            .unwrap();
        assert_eq!(fs::read(dir.join("名 space.txt")).unwrap(), b"after\n");
    }
}
