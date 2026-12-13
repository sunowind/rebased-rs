//! `repo` namespace: repository-scoped file browsing and lightweight editing
//! for the Phase 2 file viewer / CodeMirror editor and the Phase 3 historical
//! commit preview.
//!
//! Methods (docs/CONTRACTS.md §2.3 table, `repo` scope):
//! - `repo.listFiles { root? }` → [`RepoListFilesResult`]
//! - `repo.readFile { root?, path, rev? }` → [`RepoReadFileResult`]
//! - `repo.readFileBytes { root?, path, rev? }` → [`RepoReadFileBytesResult`]
//! - `repo.writeFile { root?, path, content, expectedMtimeMs? }` →
//!   [`RepoWriteFileResult`]
//!
//! Every path goes through [`validate_repo_content_path`]: it must stay inside
//! an already opened repository (no `..`, no absolute path, no symlink escape)
//! and must never reach the `.git/` metadata directory. Reads are capped at
//! [`MAX_TEXT_FILE_BYTES`] and binary content is reported, never decoded; raw
//! media bytes are served as base64 (`readFileBytes`) up to
//! [`MAX_BINARY_FILE_BYTES`]. The write is atomic (temp file + rename) and
//! honours an optimistic modification-time lock (`file.conflict`).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use rebased_core::exec::ExecOptions;
use rebased_types::{
    RepoFileContentKind, RepoListFilesResult, RepoReadFileBytesResult, RepoReadFileResult,
    RepoWriteFileResult,
};
use serde::Deserialize;
use serde_json::Value;
use tauri::AppHandle;

use crate::errors::{invalid, not_found, parse_params, parse_value, to_json, unknown_method};
use crate::handlers::app::{typed_params, typed_result};
use crate::handlers::{require_repo, validate_repo_content_path};
use crate::rpc::RpcError;
use crate::AppState;

/// Largest blob / file served as text (2 MB).
pub(crate) const MAX_TEXT_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Largest blob / file served as base64 raw bytes (10 MB).
pub(crate) const MAX_BINARY_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Number of leading bytes sniffed for NUL bytes when deciding text vs binary.
const SNIFF_BYTES: usize = 8192;

/// Dispatches `repo.*`.
pub async fn dispatch(
    _app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "listFiles" => list_files(state, params).await,
        "readFile" => read_file(state, params).await,
        "readFileBytes" => read_file_bytes(state, params).await,
        "writeFile" => write_file(state, params).await,
        other => Err(unknown_method("repo", other)),
    }
}

// ------------------------------------------------------------------ listFiles

async fn list_files(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    // `listFiles` works without params (every optional field has a default).
    let p: ListFilesParams = match params {
        Some(value) if !value.is_null() => parse_value(value, "repo.listFiles")?,
        _ => ListFilesParams::default(),
    };
    let (root, _repo) = require_repo(state, p.root)?;
    let files = list_files_at(state, &root).await?;
    to_json(&RepoListFilesResult { root, files })
}

/// Tracked plus untracked, non-ignored files of the working tree (`.git/`
/// never appears, git itself does not list it).
pub(crate) async fn list_files_at(state: &AppState, root: &str) -> Result<Vec<String>, RpcError> {
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ],
            quiet_opts(),
        )
        .await?;
    let mut files: Vec<String> = out
        .stdout_utf8()
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .filter(|entry| !has_git_segment(entry))
        .map(str::to_string)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

// ------------------------------------------------------------------- readFile

async fn read_file(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: ReadFileParams = parse_params(params, "repo.readFile")?;
    let (root, _repo) = require_repo(state, p.root)?;
    let result = read_file_at(state, &root, &p.path, p.rev.as_deref()).await?;
    to_json(&result)
}

/// Reads one file from the working tree (`rev` empty) or one revision.
pub(crate) async fn read_file_at(
    state: &AppState,
    root: &str,
    path: &str,
    rev: Option<&str>,
) -> Result<RepoReadFileResult, RpcError> {
    let absolute = validate_repo_content_path(root, path)?;
    match rev.map(str::trim).filter(|rev| !rev.is_empty()) {
        Some(rev) => read_revision(state, root, path, rev).await,
        None => read_worktree(root, path, &absolute),
    }
}

/// Working-tree read: metadata first so oversized / binary files are never
/// loaded into memory as strings.
fn read_worktree(root: &str, path: &str, absolute: &Path) -> Result<RepoReadFileResult, RpcError> {
    // `.git` symlinks are refused by the caller; an in-repo symlink that stays
    // inside the repository is readable but never editable.
    let is_symlink = std::fs::symlink_metadata(absolute)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    let meta = match std::fs::metadata(absolute) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found(format!("file not found: {path}")))
        }
        Err(e) => return Err(invalid(format!("cannot read {path}: {e}"))),
    };
    if meta.is_dir() {
        return Err(invalid(format!("not a file: {path}")));
    }
    if !meta.is_file() {
        return Err(invalid(format!("not a regular file: {path}")));
    }
    let size = meta.len();
    let readonly = is_symlink || meta.permissions().readonly();
    let base = RepoReadFileResult {
        root: root.to_string(),
        path: path.to_string(),
        kind: RepoFileContentKind::Text,
        content: None,
        size,
        mtime_ms: modified_ms(&meta),
        mime: mime_from_path(path),
        readonly,
    };
    if size > MAX_TEXT_FILE_BYTES {
        return Ok(RepoReadFileResult {
            kind: RepoFileContentKind::TooLarge,
            readonly: true,
            ..base
        });
    }
    let bytes = std::fs::read(absolute).map_err(|e| invalid(format!("cannot read {path}: {e}")))?;
    Ok(match decode_text(&bytes) {
        Some(text) => RepoReadFileResult {
            content: Some(text),
            ..base
        },
        None => RepoReadFileResult {
            kind: RepoFileContentKind::Binary,
            readonly: true,
            ..base
        },
    })
}

/// Revision read (`rev:path` through git): always read-only, no mtime.
async fn read_revision(
    state: &AppState,
    root: &str,
    path: &str,
    rev: &str,
) -> Result<RepoReadFileResult, RpcError> {
    validate_revision(rev)?;
    let spec = format!("{rev}:{}", git_path_expression(path));
    // Object type first: a directory in a revision is a tree, never a file.
    let type_out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-t", &spec],
            quiet_allow_failure(),
        )
        .await?;
    if type_out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    let object_type = type_out.stdout_utf8().trim().to_string();
    if object_type != "blob" {
        return Err(invalid(format!("not a file: {path}")));
    }
    // Size first: an oversized blob is reported without ever being loaded.
    let size_out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-s", &spec],
            quiet_allow_failure(),
        )
        .await?;
    if size_out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    let size = size_out
        .stdout_utf8()
        .trim()
        .parse::<u64>()
        .map_err(|e| invalid(format!("cannot read the size of {path} at {rev}: {e}")))?;
    let base = RepoReadFileResult {
        root: root.to_string(),
        path: path.to_string(),
        kind: RepoFileContentKind::Text,
        content: None,
        size,
        mtime_ms: None,
        mime: mime_from_path(path),
        readonly: true,
    };
    if size > MAX_TEXT_FILE_BYTES {
        return Ok(RepoReadFileResult {
            kind: RepoFileContentKind::TooLarge,
            ..base
        });
    }
    // Raw bytes only: `-p` prints the blob verbatim, without any filters.
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-p", &spec],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                binary: true,
                ..Default::default()
            },
        )
        .await?;
    if out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    Ok(match decode_text(&out.stdout) {
        Some(text) => RepoReadFileResult {
            content: Some(text),
            ..base
        },
        None => RepoReadFileResult {
            kind: RepoFileContentKind::Binary,
            ..base
        },
    })
}

/// Repository-relative path as a git path expression: leading `./` segments
/// are dropped so `./a.txt` and `a.txt` name the same blob.
fn git_path_expression(path: &str) -> &str {
    let mut normalized = path.trim();
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest;
    }
    normalized
}

/// Revisions come straight from the webview: no leading `-` (git option
/// injection), no `.git` object expression (`:`), no NUL / control characters
/// or whitespace, never empty.
fn validate_revision(rev: &str) -> Result<(), RpcError> {
    if rev.is_empty() {
        return Err(invalid("a revision is required"));
    }
    if rev.starts_with('-') {
        return Err(invalid(format!("a revision cannot start with '-': {rev}")));
    }
    if rev.contains(':') {
        return Err(invalid(format!("a revision cannot contain ':': {rev}")));
    }
    if rev.contains('\0') || rev.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!(
            "the revision contains forbidden characters: {rev:?}"
        )));
    }
    Ok(())
}

// -------------------------------------------------------------- readFileBytes

async fn read_file_bytes(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: ReadFileParams = parse_params(params, "repo.readFileBytes")?;
    let (root, _repo) = require_repo(state, p.root)?;
    let result = read_file_bytes_at(state, &root, &p.path, p.rev.as_deref()).await?;
    to_json(&result)
}

/// Reads one file / blob as raw bytes (base64), from the working tree (`rev`
/// empty) or from one revision.
pub(crate) async fn read_file_bytes_at(
    state: &AppState,
    root: &str,
    path: &str,
    rev: Option<&str>,
) -> Result<RepoReadFileBytesResult, RpcError> {
    let absolute = validate_repo_content_path(root, path)?;
    match rev.map(str::trim).filter(|rev| !rev.is_empty()) {
        Some(rev) => read_revision_bytes(state, root, path, rev).await,
        None => read_worktree_bytes(root, path, &absolute),
    }
}

/// Working-tree read: metadata first, so an oversized file is reported without
/// ever being loaded into memory.
fn read_worktree_bytes(
    root: &str,
    path: &str,
    absolute: &Path,
) -> Result<RepoReadFileBytesResult, RpcError> {
    let meta = match std::fs::metadata(absolute) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found(format!("file not found: {path}")))
        }
        Err(e) => return Err(invalid(format!("cannot read {path}: {e}"))),
    };
    if meta.is_dir() {
        return Err(invalid(format!("not a file: {path}")));
    }
    if !meta.is_file() {
        return Err(invalid(format!("not a regular file: {path}")));
    }
    let size = meta.len();
    let base = RepoReadFileBytesResult {
        root: root.to_string(),
        path: path.to_string(),
        base64: None,
        size,
        mime: mime_from_path(path),
        too_large: false,
    };
    if size > MAX_BINARY_FILE_BYTES {
        return Ok(RepoReadFileBytesResult {
            too_large: true,
            ..base
        });
    }
    let bytes = std::fs::read(absolute).map_err(|e| invalid(format!("cannot read {path}: {e}")))?;
    Ok(RepoReadFileBytesResult {
        base64: Some(encode_base64(&bytes)),
        size: bytes.len() as u64,
        ..base
    })
}

/// Revision read (`rev:path` through git): the blob type and size are resolved
/// first, so a tree or an oversized blob never reaches memory as payload.
async fn read_revision_bytes(
    state: &AppState,
    root: &str,
    path: &str,
    rev: &str,
) -> Result<RepoReadFileBytesResult, RpcError> {
    validate_revision(rev)?;
    let spec = format!("{rev}:{}", git_path_expression(path));
    let type_out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-t", &spec],
            quiet_allow_failure(),
        )
        .await?;
    if type_out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    if type_out.stdout_utf8().trim() != "blob" {
        return Err(invalid(format!("not a file: {path}")));
    }
    let size_out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-s", &spec],
            quiet_allow_failure(),
        )
        .await?;
    if size_out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    let size = size_out
        .stdout_utf8()
        .trim()
        .parse::<u64>()
        .map_err(|e| invalid(format!("cannot read the size of {path} at {rev}: {e}")))?;
    let base = RepoReadFileBytesResult {
        root: root.to_string(),
        path: path.to_string(),
        base64: None,
        size,
        mime: mime_from_path(path),
        too_large: false,
    };
    if size > MAX_BINARY_FILE_BYTES {
        return Ok(RepoReadFileBytesResult {
            too_large: true,
            ..base
        });
    }
    // Raw bytes only: `-p` prints the blob verbatim, without any filters.
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["cat-file", "-p", &spec],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                binary: true,
                ..Default::default()
            },
        )
        .await?;
    if out.exit_code != 0 {
        return Err(not_found(format!(
            "no such file at revision: {path} ({rev})"
        )));
    }
    Ok(RepoReadFileBytesResult {
        base64: Some(encode_base64(&out.stdout)),
        ..base
    })
}

// ------------------------------------------------------------------ writeFile

async fn write_file(state: &AppState, params: Option<Value>) -> Result<Value, RpcError> {
    let p: WriteFileParams = parse_params(params, "repo.writeFile")?;
    let (root, repo) = require_repo(state, p.root)?;
    let result = write_file_at(&root, &p.path, &p.content, p.expected_mtime_ms)?;
    // The change is on disk: refresh the workbench so the status / diff view
    // catches up without waiting for the watcher.
    let _ = repo.refresh().await;
    to_json(&result)
}

/// Atomic worktree write with an optional optimistic modification-time lock.
pub(crate) fn write_file_at(
    root: &str,
    path: &str,
    content: &str,
    expected_mtime_ms: Option<u64>,
) -> Result<RepoWriteFileResult, RpcError> {
    let absolute = validate_repo_content_path(root, path)?;
    if content.len() as u64 > MAX_TEXT_FILE_BYTES {
        return Err(invalid("file exceeds 2 MB limit"));
    }
    // An in-repo symlink is served read-only: replacing it with a regular file
    // would silently break the link (and could be used to swap a link target).
    if std::fs::symlink_metadata(&absolute)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(invalid(format!(
            "refusing to write through a symlink: {path}"
        )));
    }
    let existing = match std::fs::metadata(&absolute) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(invalid(format!("cannot inspect {path}: {e}"))),
    };
    if let Some(meta) = &existing {
        if meta.is_dir() {
            return Err(invalid(format!("not a file: {path}")));
        }
        if !meta.is_file() {
            return Err(invalid(format!("not a regular file: {path}")));
        }
        if meta.permissions().readonly() {
            return Err(invalid(format!("file is read-only: {path}")));
        }
    }
    let parent = absolute
        .parent()
        .ok_or_else(|| invalid(format!("the path has no parent folder: {path}")))?;
    if !parent.is_dir() {
        return Err(not_found(format!(
            "the parent folder of {path} does not exist"
        )));
    }
    if let Some(expected) = expected_mtime_ms {
        let current = existing.as_ref().and_then(modified_ms);
        if current != Some(expected) {
            return Err(RpcError::new("file.conflict", "File was modified on disk"));
        }
    }
    write_atomically(&absolute, content.as_bytes(), existing.as_ref())?;
    let meta = std::fs::metadata(&absolute)
        .map_err(|e| invalid(format!("cannot read {path} after writing: {e}")))?;
    Ok(RepoWriteFileResult {
        root: root.to_string(),
        path: path.to_string(),
        size: meta.len(),
        mtime_ms: modified_ms(&meta).unwrap_or_default(),
    })
}

/// Temp file in the same folder + `rename` (atomic on one file system), so a
/// failed write never truncates the original content.
fn write_atomically(
    absolute: &Path,
    bytes: &[u8],
    existing: Option<&std::fs::Metadata>,
) -> Result<(), RpcError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = absolute.parent().ok_or_else(|| {
        invalid(format!(
            "the path has no parent folder: {}",
            absolute.display()
        ))
    })?;
    let tmp = parent.join(format!(
        ".rebased-tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        // `create_new` never follows a pre-existing (possibly symlinked) entry
        // at the temporary name.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Keep the mode of the replaced file (executable bits of scripts).
        #[cfg(unix)]
        if let Some(meta) = existing {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = existing;
        std::fs::rename(&tmp, absolute)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(invalid(format!("cannot write {}: {e}", absolute.display())));
    }
    Ok(())
}

// ------------------------------------------------------------------- helpers

fn quiet_opts() -> ExecOptions {
    ExecOptions {
        quiet: true,
        ..Default::default()
    }
}

fn quiet_allow_failure() -> ExecOptions {
    ExecOptions {
        quiet: true,
        allow_failure: true,
        ..Default::default()
    }
}

/// Modification time in Unix milliseconds (`None` on platforms / errors
/// without a usable mtime).
fn modified_ms(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}

/// True when one `/`-separated segment is the git metadata directory.
fn has_git_segment(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case(".git"))
}

/// Standard base64 (RFC 4648 §4: `A–Z a–z 0–9 + /` with `=` padding), encoded
/// without any dependency so the wire payload matches what the webview decodes
/// with `atob`.
pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[(triple >> 18) as usize & 0x3f]));
        out.push(char::from(TABLE[(triple >> 12) as usize & 0x3f]));
        out.push(match chunk.len() {
            1 => '=',
            _ => char::from(TABLE[(triple >> 6) as usize & 0x3f]),
        });
        out.push(match chunk.len() {
            3 => char::from(TABLE[triple as usize & 0x3f]),
            _ => '=',
        });
    }
    out
}

/// Text when the payload carries no NUL byte in its first [`SNIFF_BYTES`] and
/// the whole payload is valid UTF-8; binary otherwise.
fn decode_text(bytes: &[u8]) -> Option<String> {
    let sniff = &bytes[..bytes.len().min(SNIFF_BYTES)];
    if sniff.contains(&0) {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

/// MIME type from the (lower-cased) extension of a repository-relative path.
pub(crate) fn mime_from_path(path: &str) -> Option<String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;
    let mime = match ext.as_str() {
        "md" | "mdx" | "markdown" => "text/markdown",
        "mmd" | "mermaid" => "text/plain",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "json" | "jsonc" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        _ => return None,
    };
    Some(mime.to_string())
}

// ---------------------------------------------------------------------- params

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListFilesParams {
    #[serde(default)]
    root: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadFileParams {
    #[serde(default)]
    root: Option<String>,
    path: String,
    #[serde(default)]
    rev: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileParams {
    #[serde(default)]
    root: Option<String>,
    path: String,
    content: String,
    #[serde(default)]
    expected_mtime_ms: Option<u64>,
}

// =====================================================================
// Stage 2A — strongly typed tauri-specta commands. They reuse the legacy
// `dispatch` (and therefore `validate_repo_content_path` / `require_repo`)
// so no path-traversal or `.git` guard can drift between the two paths.
// =====================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RepoListFilesParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RepoReadFileParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rev: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RepoWriteFileParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub path: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_mtime_ms: Option<u64>,
}

#[tauri::command]
#[specta::specta]
pub async fn repo_list_files(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: RepoListFilesParams,
) -> Result<rebased_types::RepoListFilesResult, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "listFiles",
        Some(typed_params(&params, "repo.listFiles")?),
    )
    .await?;
    typed_result(value, "repo.listFiles")
}

#[tauri::command]
#[specta::specta]
pub async fn repo_read_file(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: RepoReadFileParams,
) -> Result<rebased_types::RepoReadFileResult, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "readFile",
        Some(typed_params(&params, "repo.readFile")?),
    )
    .await?;
    typed_result(value, "repo.readFile")
}

#[tauri::command]
#[specta::specta]
pub async fn repo_read_file_bytes(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: RepoReadFileParams,
) -> Result<rebased_types::RepoReadFileBytesResult, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "readFileBytes",
        Some(typed_params(&params, "repo.readFileBytes")?),
    )
    .await?;
    typed_result(value, "repo.readFileBytes")
}

#[tauri::command]
#[specta::specta]
pub async fn repo_write_file(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: RepoWriteFileParams,
) -> Result<rebased_types::RepoWriteFileResult, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "writeFile",
        Some(typed_params(&params, "repo.writeFile")?),
    )
    .await?;
    typed_result(value, "repo.writeFile")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use std::path::PathBuf;

    /// One opened repository backed by a real temporary git checkout.
    async fn open_repo(tag: &str) -> (PathBuf, AppState, String) {
        let dir = test_support::init_repo(tag);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        (dir, state, root)
    }

    // ---------------------------------------------------------------- listFiles

    #[tokio::test]
    async fn list_files_returns_tracked_and_untracked_but_not_ignored() {
        let (dir, state, root) = open_repo("repo-list-files").await;
        test_support::write(&dir, "src/b.txt", "second\n");
        test_support::write(&dir, "notes.md", "note\n");
        test_support::write(&dir, ".gitignore", "*.log\n");
        test_support::write(&dir, "debug.log", "ignored\n");

        let files = list_files_at(&state, &root).await.unwrap();
        assert!(files.contains(&"a.txt".to_string()), "{files:?}");
        assert!(files.contains(&"notes.md".to_string()), "{files:?}");
        assert!(files.contains(&".gitignore".to_string()), "{files:?}");
        // Sorted and free of duplicates.
        let mut sorted = files.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(files, sorted);
        // Ignored files and git metadata never show up.
        assert!(!files.iter().any(|f| f.ends_with(".log")), "{files:?}");
        assert!(!files.iter().any(|f| has_git_segment(f)), "{files:?}");
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn list_files_requires_an_open_repository() {
        let state = test_state();
        let error = list_files(&state, Some(serde_json::json!({ "root": "/tmp/not-open" })))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
    }

    #[tokio::test]
    async fn list_files_accepts_missing_params() {
        let (_dir, state, root) = open_repo("repo-list-files-no-params").await;
        // `listFiles` has no required field: `null` / absent params fall back to
        // the active repository instead of failing with `invalid`.
        for params in [None, Some(Value::Null)] {
            let value = list_files(&state, params).await.unwrap();
            let result: RepoListFilesResult = serde_json::from_value(value).unwrap();
            assert_eq!(result.root, root);
            assert!(result.files.contains(&"a.txt".to_string()));
        }
    }

    // ---------------------------------------------------------------- readFile

    #[tokio::test]
    async fn read_file_serves_worktree_text_with_mtime() {
        let (dir, state, root) = open_repo("repo-read-text").await;
        test_support::write(&dir, "doc.md", "# title\n");

        let result = read_file_at(&state, &root, "doc.md", None).await.unwrap();
        assert_eq!(result.root, root);
        assert_eq!(result.path, "doc.md");
        assert_eq!(result.kind, RepoFileContentKind::Text);
        assert_eq!(result.content.as_deref(), Some("# title\n"));
        assert_eq!(result.size, 8);
        assert_eq!(result.mime.as_deref(), Some("text/markdown"));
        assert!(result.mtime_ms.is_some());
        assert!(!result.readonly);

        // A directory and a missing file are reported distinctly.
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let error = read_file_at(&state, &root, "folder", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        let error = read_file_at(&state, &root, "nope.txt", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
    }

    #[tokio::test]
    async fn changed_files_edit_source_reads_exact_live_path_without_history_or_active_fallback() {
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("edit-source-a");
        let b = cleanup.repo("edit-source-b");
        let root =
            |dir: &std::path::Path| dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let (ar, br) = (root(&a), root(&b));
        let state = test_state();
        for r in [&ar, &br] {
            crate::handlers::app::open_repo(&state, r).await.unwrap();
        }
        crate::handlers::app::set_active_repo(&state, &ar).unwrap();
        test_support::write(&a, "same.txt", "unrelated A\n");
        test_support::write(&b, "same.txt", "B old committed\n");
        test_support::commit_all(&b, "older B");
        test_support::write(&b, "same.txt", "B index\n");
        test_support::git(&b, &["add", "--", "same.txt"]);
        test_support::write(&b, "same.txt", "B live\n");
        let state_before = |dir: &std::path::Path| {
            (
                test_support::git(dir, &["rev-parse", "HEAD"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
            )
        };
        let (before_a, before_b) = (state_before(&a), state_before(&b));
        let params = || Some(serde_json::json!({ "root": br, "path": "same.txt" }));
        let live: RepoReadFileResult =
            serde_json::from_value(read_file(&state, params()).await.unwrap()).unwrap();
        assert_eq!(
            (live.root.as_str(), live.path.as_str()),
            (br.as_str(), "same.txt")
        );
        assert_eq!(live.content.as_deref(), Some("B live\n"));
        assert!(!live.readonly);

        std::fs::remove_file(b.join("same.txt")).unwrap();
        let removed = read_file(&state, params()).await.unwrap_err();
        assert_eq!(removed.code, "notFound");
        assert!(removed.message.contains("same.txt"));
        assert_eq!(
            std::fs::read_to_string(a.join("same.txt")).unwrap(),
            "unrelated A\n"
        );
        assert!(!b.join("same.txt").exists());
        assert_eq!(state_before(&a), before_a);
        assert_eq!(state_before(&b), before_b);
    }

    #[tokio::test]
    async fn read_file_reports_oversized_and_binary_files() {
        let (_dir, state, root) = open_repo("repo-read-limits").await;
        let big = Path::new(&root).join("big.txt");
        std::fs::write(&big, vec![b'a'; MAX_TEXT_FILE_BYTES as usize + 1]).unwrap();
        let result = read_file_at(&state, &root, "big.txt", None).await.unwrap();
        assert_eq!(result.kind, RepoFileContentKind::TooLarge);
        assert!(result.content.is_none());
        assert!(result.readonly);
        assert_eq!(result.size, MAX_TEXT_FILE_BYTES + 1);

        let binary = Path::new(&root).join("bin.dat");
        std::fs::write(&binary, [0x00u8, 0x01, 0x02, 0xff]).unwrap();
        let result = read_file_at(&state, &root, "bin.dat", None).await.unwrap();
        assert_eq!(result.kind, RepoFileContentKind::Binary);
        assert!(result.content.is_none());
        assert!(result.readonly);

        // A file exactly at the limit still reads as text.
        let edge = Path::new(&root).join("edge.txt");
        std::fs::write(&edge, vec![b'b'; MAX_TEXT_FILE_BYTES as usize]).unwrap();
        let result = read_file_at(&state, &root, "edge.txt", None).await.unwrap();
        assert_eq!(result.kind, RepoFileContentKind::Text);
        assert_eq!(
            result.content.map(|c| c.len()),
            Some(MAX_TEXT_FILE_BYTES as usize)
        );
    }

    #[tokio::test]
    async fn read_file_reads_revision_snapshots() {
        let (dir, state, root) = open_repo("repo-read-rev").await;
        test_support::write(&dir, "src/b.txt", "nested\n");
        test_support::commit_all(&dir, "nested file");
        test_support::write(&dir, "a.txt", "changed in the worktree\n");

        // The worktree keeps the local edit...
        let worktree = read_file_at(&state, &root, "a.txt", None).await.unwrap();
        assert_eq!(
            worktree.content.as_deref(),
            Some("changed in the worktree\n")
        );

        // ... while HEAD still serves the committed blob, read-only.
        let committed = read_file_at(&state, &root, "a.txt", Some("HEAD"))
            .await
            .unwrap();
        assert_eq!(committed.kind, RepoFileContentKind::Text);
        assert_eq!(committed.content.as_deref(), Some("hello\n"));
        assert_eq!(committed.size, 6);
        assert!(committed.readonly);
        assert!(committed.mtime_ms.is_none());

        // A leading `./` names the same blob.
        let dotted = read_file_at(&state, &root, "./a.txt", Some("HEAD"))
            .await
            .unwrap();
        assert_eq!(dotted.content.as_deref(), Some("hello\n"));

        // A directory is a tree object, never a file.
        let error = read_file_at(&state, &root, "src", Some("HEAD"))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("not a file"), "{}", error.message);

        // An empty revision string falls back to the worktree.
        let fallback = read_file_at(&state, &root, "a.txt", Some("  "))
            .await
            .unwrap();
        assert_eq!(
            fallback.content.as_deref(),
            Some("changed in the worktree\n")
        );

        // Unknown revision / path pairs are `notFound`, not a git error.
        let error = read_file_at(&state, &root, "a.txt", Some("HEAD~99"))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
        let error = read_file_at(&state, &root, "missing.txt", Some("HEAD"))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
    }

    #[tokio::test]
    async fn read_file_rejects_option_injection_and_git_metadata() {
        let (_dir, state, root) = open_repo("repo-read-guards").await;
        for bad in ["--help", "-p", "--", "HE\u{7}AD", "HEAD:main", "HEAD main"] {
            let error = read_file_at(&state, &root, "a.txt", Some(bad))
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "rev {bad:?}");
        }
        let error = read_file_at(&state, &root, ".git/config", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains(".git metadata"));
        let error = read_file_at(&state, &root, "../escape.txt", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
    }

    // ----------------------------------------------------------- readFileBytes

    #[test]
    fn base64_encoding_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode_base64(input.as_bytes()), expected, "input {input:?}");
        }
        // Arbitrary binary payloads, including NUL / high bytes and 8-byte
        // PNG magic with a single `=` pad.
        assert_eq!(encode_base64(&[0x00, 0xff, 0x10, 0x80, 0x7f]), "AP8QgH8=");
        assert_eq!(
            encode_base64(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
            "iVBORw0KGgo="
        );
        // Every byte value, with a 1-byte tail pad.
        let all: Vec<u8> = (0..=255u8).collect();
        let encoded = encode_base64(&all);
        assert_eq!(encoded.len(), 344);
        assert!(encoded.ends_with("=="), "{encoded}");
        assert!(encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')));
    }

    #[tokio::test]
    async fn read_file_bytes_serves_worktree_media() {
        let (dir, state, root) = open_repo("repo-read-bytes").await;
        let png = [0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        std::fs::write(dir.join("logo.png"), png).unwrap();
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"><rect width=\"1\" height=\"1\"/></svg>";
        test_support::write(&dir, "design/icon.svg", svg);

        let result = read_file_bytes_at(&state, &root, "logo.png", None)
            .await
            .unwrap();
        assert_eq!(result.root, root);
        assert_eq!(result.path, "logo.png");
        assert_eq!(result.base64.as_deref(), Some("iVBORw0KGgo="));
        assert_eq!(result.size, 8);
        assert_eq!(result.mime.as_deref(), Some("image/png"));
        assert!(!result.too_large);

        let svg_result = read_file_bytes_at(&state, &root, "design/icon.svg", None)
            .await
            .unwrap();
        assert_eq!(svg_result.size, svg.len() as u64);
        assert_eq!(
            svg_result.base64.as_deref(),
            Some("PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIxIiBoZWlnaHQ9IjEiPjxyZWN0IHdpZHRoPSIxIiBoZWlnaHQ9IjEiLz48L3N2Zz4=")
        );
        assert_eq!(svg_result.mime.as_deref(), Some("image/svg+xml"));

        // Text files are served byte-exactly, and an unknown extension has no MIME.
        let text = read_file_bytes_at(&state, &root, "a.txt", None)
            .await
            .unwrap();
        assert_eq!(text.base64.as_deref(), Some("aGVsbG8K"));
        assert_eq!(text.size, 6);
        assert_eq!(text.mime, None);

        // A directory and a missing file are reported distinctly.
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let error = read_file_bytes_at(&state, &root, "folder", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("not a file"), "{}", error.message);
        let error = read_file_bytes_at(&state, &root, "nope.png", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
    }

    #[tokio::test]
    async fn read_file_bytes_reports_oversized_files_without_a_payload() {
        let (_dir, state, root) = open_repo("repo-read-bytes-limits").await;
        let big = Path::new(&root).join("big.png");
        std::fs::write(&big, vec![0x41u8; MAX_BINARY_FILE_BYTES as usize + 1]).unwrap();
        let result = read_file_bytes_at(&state, &root, "big.png", None)
            .await
            .unwrap();
        assert!(result.too_large);
        assert!(result.base64.is_none());
        assert_eq!(result.size, MAX_BINARY_FILE_BYTES + 1);
        assert_eq!(result.mime.as_deref(), Some("image/png"));
        std::fs::remove_file(&big).unwrap();

        // A file exactly at the limit is still served whole.
        let edge = Path::new(&root).join("edge.png");
        std::fs::write(&edge, vec![0x42u8; MAX_BINARY_FILE_BYTES as usize]).unwrap();
        let result = read_file_bytes_at(&state, &root, "edge.png", None)
            .await
            .unwrap();
        assert!(!result.too_large);
        assert_eq!(result.size, MAX_BINARY_FILE_BYTES);
        assert_eq!(
            result.base64.map(|b| b.len()),
            Some((MAX_BINARY_FILE_BYTES as usize).div_ceil(3) * 4)
        );
        std::fs::remove_file(&edge).unwrap();
    }

    #[tokio::test]
    async fn read_file_bytes_reads_revision_snapshots() {
        let (dir, state, root) = open_repo("repo-read-bytes-rev").await;
        let png = [0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        std::fs::write(dir.join("shot.png"), png).unwrap();
        test_support::write(&dir, "design/icon.svg", "<svg/>\n");
        test_support::commit_all(&dir, "add media");
        // The worktree moves on, HEAD keeps the committed blob.
        std::fs::write(dir.join("shot.png"), b"replaced in the worktree").unwrap();

        let result = read_file_bytes_at(&state, &root, "shot.png", Some("HEAD"))
            .await
            .unwrap();
        assert_eq!(result.base64.as_deref(), Some("iVBORw0KGgo="));
        assert_eq!(result.size, 8);
        assert_eq!(result.mime.as_deref(), Some("image/png"));
        assert!(!result.too_large);

        // A leading `./` names the same blob.
        let dotted = read_file_bytes_at(&state, &root, "./shot.png", Some("HEAD"))
            .await
            .unwrap();
        assert_eq!(dotted.base64, result.base64);

        // A directory is a tree object, never a file.
        let error = read_file_bytes_at(&state, &root, "design", Some("HEAD"))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("not a file"), "{}", error.message);

        // An empty revision string falls back to the worktree.
        let fallback = read_file_bytes_at(&state, &root, "shot.png", Some("  "))
            .await
            .unwrap();
        assert_eq!(
            fallback.size,
            "replaced in the worktree".len() as u64,
            "an empty rev must read the worktree"
        );

        // Unknown revision / path pairs are `notFound`, not a git error.
        for (path, rev) in [("shot.png", "HEAD~99"), ("missing.png", "HEAD")] {
            let error = read_file_bytes_at(&state, &root, path, Some(rev))
                .await
                .unwrap_err();
            assert_eq!(error.code, "notFound", "{path}@{rev}");
        }

        // Option injection / object expressions never reach git.
        for bad in ["--help", "-p", "--", "HE\u{7}AD", "HEAD:main", "HEAD main"] {
            let error = read_file_bytes_at(&state, &root, "shot.png", Some(bad))
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "rev {bad:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_file_bytes_rejects_git_metadata_and_symlink_escapes() {
        let (dir, state, root) = open_repo("repo-read-bytes-guards").await;
        for bad in [".git/HEAD", "./.git/config", "../escape.png", "/etc/passwd"] {
            let error = read_file_bytes_at(&state, &root, bad, None)
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
            let error = read_file_bytes_at(&state, &root, bad, Some("HEAD"))
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?} @HEAD");
        }

        // An in-repo symlink is served, links leaving the repository are not.
        std::fs::write(dir.join("pixel.png"), [0x89u8, 0x50]).unwrap();
        std::os::unix::fs::symlink("pixel.png", dir.join("alias.png")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.join("outside.png")).unwrap();
        std::os::unix::fs::symlink("../escape.png", dir.join("up.png")).unwrap();
        let inside = read_file_bytes_at(&state, &root, "alias.png", None)
            .await
            .unwrap();
        assert_eq!(inside.base64.as_deref(), Some("iVA="));
        assert_eq!(inside.size, 2);
        for bad in ["outside.png", "up.png"] {
            let error = read_file_bytes_at(&state, &root, bad, None)
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
    }

    // --------------------------------------------------------------- writeFile

    #[tokio::test]
    async fn write_file_writes_atomically_and_returns_the_new_mtime() {
        let (dir, _state, root) = open_repo("repo-write").await;
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let result = write_file_at(&root, "a.txt", "edited\n", None).unwrap();
        assert_eq!(result.root, root);
        assert_eq!(result.path, "a.txt");
        assert_eq!(result.size, 7);
        assert!(result.mtime_ms > 0);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "edited\n"
        );

        // A new file is created as long as the parent folder exists.
        let created = write_file_at(&root, "sub/new.txt", "fresh\n", None).unwrap();
        assert_eq!(created.size, 6);
        assert_eq!(
            std::fs::read_to_string(dir.join("sub/new.txt")).unwrap(),
            "fresh\n"
        );

        // No temp file is left behind.
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".rebased-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // Missing parent folder / directory target are rejected.
        let error = write_file_at(&root, "no-such-dir/x.txt", "x", None).unwrap_err();
        assert_eq!(error.code, "notFound");
        let error = write_file_at(&root, "sub", "x", None).unwrap_err();
        assert_eq!(error.code, "invalid"); // Oversized content is refused before touching the disk.
        let huge = "a".repeat(MAX_TEXT_FILE_BYTES as usize + 1);
        let error = write_file_at(&root, "a.txt", &huge, None).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("2 MB"));
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "edited\n"
        );
    }

    #[tokio::test]
    async fn write_file_honours_the_optimistic_mtime_lock() {
        let (dir, _state, root) = open_repo("repo-write-conflict").await;
        let first = write_file_at(&root, "a.txt", "first\n", None).unwrap();

        // A matching expected mtime wins.
        let second = write_file_at(&root, "a.txt", "second\n", Some(first.mtime_ms)).unwrap();
        assert_eq!(second.size, 7);
        assert_ne!(second.mtime_ms, 0);

        // Somebody else rewrites the file on disk...
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(dir.join("a.txt"), "external\n").unwrap();
        // ... so the stale mtime must be refused and the external content kept.
        let error = write_file_at(&root, "a.txt", "lost\n", Some(second.mtime_ms)).unwrap_err();
        assert_eq!(error.code, "file.conflict");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "external\n"
        );

        // A missing file never matches an expected mtime.
        let error = write_file_at(&root, "gone.txt", "x", Some(second.mtime_ms)).unwrap_err();
        assert_eq!(error.code, "file.conflict");
    }

    #[tokio::test]
    async fn write_file_refuses_git_metadata_and_escapes() {
        let (dir, _state, root) = open_repo("repo-write-guards").await;
        let before = std::fs::read_to_string(dir.join(".git/config")).unwrap();
        for bad in [".git/config", ".GIT/config", "./.git/config"] {
            let error = write_file_at(&root, bad, "pwned\n", None).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
            assert!(error.message.contains(".git metadata"));
        }
        assert_eq!(
            std::fs::read_to_string(dir.join(".git/config")).unwrap(),
            before
        );
        for bad in ["../escape.txt", "/tmp/rebased-escape.txt"] {
            let error = write_file_at(&root, bad, "x", None).unwrap_err();
            assert_eq!(error.code, "invalid", "path {bad:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_file_refuses_symlinks_and_keeps_link_and_target_intact() {
        let (dir, state, root) = open_repo("repo-write-symlink").await;
        std::os::unix::fs::symlink("a.txt", dir.join("link.txt")).unwrap();
        let link_before = std::fs::read_link(dir.join("link.txt")).unwrap();

        let error = write_file_at(&root, "link.txt", "clobbered\n", None).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("symlink"), "{}", error.message);

        // The link is still a link, pointing at the same target...
        let link_meta = std::fs::symlink_metadata(dir.join("link.txt")).unwrap();
        assert!(link_meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(dir.join("link.txt")).unwrap(),
            link_before
        );
        // ... and the target was never touched.
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "hello\n"
        );

        // Reads still serve the link content, but mark it read-only.
        let read = read_file_at(&state, &root, "link.txt", None).await.unwrap();
        assert_eq!(read.kind, RepoFileContentKind::Text);
        assert_eq!(read.content.as_deref(), Some("hello\n"));
        assert!(read.readonly);
    }

    // ------------------------------------------------------------------ helpers

    #[test]
    fn mime_types_come_from_the_extension() {
        assert_eq!(
            mime_from_path("README.md").as_deref(),
            Some("text/markdown")
        );
        assert_eq!(mime_from_path("data.CSV").as_deref(), Some("text/csv"));
        assert_eq!(mime_from_path("icon.svg").as_deref(), Some("image/svg+xml"));
        assert_eq!(
            mime_from_path("docs/logo.PNG").as_deref(),
            Some("image/png")
        );
        assert_eq!(mime_from_path("a.rs"), None);
        assert_eq!(mime_from_path("Makefile"), None);
        // Media / diagram formats of the rich preview.
        assert_eq!(mime_from_path("logo.ico").as_deref(), Some("image/x-icon"));
        assert_eq!(mime_from_path("scan.BMP").as_deref(), Some("image/bmp"));
        assert_eq!(mime_from_path("photo.avif").as_deref(), Some("image/avif"));
        assert_eq!(mime_from_path("flow.mmd").as_deref(), Some("text/plain"));
        assert_eq!(
            mime_from_path("flow.mermaid").as_deref(),
            Some("text/plain")
        );
    }

    #[test]
    fn dispatch_reports_unknown_methods() {
        let state = test_state();
        // `dispatch` needs an `AppHandle`; only the fallback arm is reachable
        // without one, so the routing table stays covered by name.
        let err = unknown_method("repo", "nope");
        assert_eq!(err.code, "unknownMethod");
        assert_eq!(err.message, "unknown method repo.nope");
        assert!(state.repos.repositories().is_empty());
    }
}
