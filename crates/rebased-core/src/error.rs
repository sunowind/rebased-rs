//! `CoreError` / `GitError` — Wave 1, P0-B.
//!
//! Contract: serializes to the RPC structured error `{ code, message,
//! cancelled? }` (camelCase), aligned with docs/CONTRACTS.md §2.2: stable
//! lowercase dot-separated machine codes, and `cancelled: true` only for
//! user-initiated cancellations.

use rebased_types::RpcError;
use serde::{Serialize, Serializer};
use std::fmt;

/// Machine codes of the structured RPC error (docs/CONTRACTS.md §2.2).
pub mod codes {
    /// A git invocation failed (non-zero exit, spawn failure).
    pub const GIT_FAILED: &str = "git.failed";
    /// The operation was cancelled by the user.
    pub const CANCELLED: &str = "cancelled";
    /// Underlying filesystem / process IO error.
    pub const IO_FAILED: &str = "io.failed";
    /// SQLite persistence error.
    pub const STORE_FAILED: &str = "store.failed";
    /// Invalid argument / malformed input.
    pub const INVALID: &str = "invalid";
    /// Requested entity not found.
    pub const NOT_FOUND: &str = "notFound";
    /// Unclassified internal error.
    pub const UNKNOWN: &str = "unknown";
}

/// Failure of one git invocation (port of `GitError` in the reference
/// `src/git/exec.ts`): the original args, captured output and a
/// human-readable message.
#[derive(Debug, Clone)]
pub struct GitError {
    /// Repository root the command ran in, `None` for global commands.
    pub repo_root: Option<String>,
    /// Original git args (without the injected global `-c` parameters).
    pub args: Vec<String>,
    /// Process exit code; `None` when git could not be spawned at all.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub message: String,
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitError {}

/// Top-level error of the business core.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Keep the large payload out of otherwise successful results.
    #[error("{}", .0.message)]
    Git(#[source] Box<GitError>),
    #[error("Move commit {oid} was created, but the remaining changes were not committed. Review them before retrying: {source}")]
    MovementCommitted { oid: String, source: Box<CoreError> },
    #[error("{0}")]
    Cancelled(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Store(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("This worktree contains ignored files. It was not removed.")]
    WorktreeIgnoredFiles,
    #[error("{0}")]
    Other(String),
}

impl From<GitError> for CoreError {
    fn from(error: GitError) -> Self {
        Self::Git(Box::new(error))
    }
}

impl CoreError {
    /// Maps this error onto the frozen wire error `{ code, message,
    /// cancelled? }` (docs/CONTRACTS.md §2.2). `cancelled` is present
    /// (and `true`) only for [`CoreError::Cancelled`].
    pub fn to_rpc_error(&self) -> RpcError {
        let (code, message, cancelled) = match self {
            CoreError::Git(e) => (codes::GIT_FAILED, e.message.clone(), None),
            CoreError::MovementCommitted { .. } => (codes::GIT_FAILED, self.to_string(), None),
            CoreError::Cancelled(msg) => (codes::CANCELLED, msg.clone(), Some(true)),
            CoreError::Io(e) => (codes::IO_FAILED, e.to_string(), None),
            CoreError::Store(e) => (codes::STORE_FAILED, e.to_string(), None),
            CoreError::Invalid(msg) => (codes::INVALID, msg.clone(), None),
            CoreError::NotFound(msg) => (codes::NOT_FOUND, msg.clone(), None),
            CoreError::WorktreeIgnoredFiles => ("worktree.ignoredFiles", self.to_string(), None),
            CoreError::Other(msg) => (codes::UNKNOWN, msg.clone(), None),
        };
        RpcError {
            code: code.to_string(),
            message,
            cancelled,
        }
    }
}

impl Serialize for CoreError {
    /// Serializes exactly as [`CoreError::to_rpc_error`] — so a `CoreError`
    /// can be returned straight through a Tauri invoke as the structured
    /// rejection value.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_rpc_error().serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_error() -> GitError {
        GitError {
            repo_root: Some("/tmp/repo".into()),
            args: vec!["rev-parse".into(), "HEAD".into()],
            exit_code: Some(128),
            stdout: String::new(),
            stderr: "fatal: bad revision 'HEAD'".into(),
            message: "git rev-parse failed with exit code 128".into(),
        }
    }

    #[test]
    fn core_error_is_smaller_than_inline_git_error() {
        let git = std::mem::size_of::<GitError>();
        let core = std::mem::size_of::<CoreError>();
        let result = std::mem::size_of::<Result<(), CoreError>>();
        eprintln!(
            "GitError: {git} bytes; CoreError: {core} bytes; Result<(), CoreError>: {result} bytes"
        );
        assert!(
            core < git,
            "CoreError must not store its largest payload inline"
        );
    }

    #[test]
    fn rpc_error_git() {
        let err = CoreError::from(git_error());
        let rpc = err.to_rpc_error();
        assert_eq!(rpc.code, "git.failed");
        assert_eq!(rpc.message, "git rev-parse failed with exit code 128");
        assert_eq!(rpc.cancelled, None);
        assert_eq!(
            std::error::Error::source(&err).unwrap().to_string(),
            "git rev-parse failed with exit code 128"
        );
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({
                "code": "git.failed",
                "message": "git rev-parse failed with exit code 128",
            })
        );
    }

    #[test]
    fn movement_committed_preserves_nested_git_message_on_wire() {
        let err = CoreError::MovementCommitted {
            oid: "abc123".into(),
            source: Box::new(git_error().into()),
        };
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({
                "code": "git.failed",
                "message": "Move commit abc123 was created, but the remaining changes were not committed. Review them before retrying: git rev-parse failed with exit code 128",
            })
        );
    }

    #[test]
    fn rpc_error_cancelled() {
        let err = CoreError::Cancelled("fetch cancelled by user".into());
        let rpc = err.to_rpc_error();
        assert_eq!(rpc.code, "cancelled");
        assert_eq!(rpc.cancelled, Some(true));
    }

    #[test]
    fn rpc_error_other_variants() {
        assert_eq!(
            CoreError::Invalid("bad".into()).to_rpc_error().code,
            "invalid"
        );
        assert_eq!(
            CoreError::NotFound("no repo".into()).to_rpc_error().code,
            "notFound"
        );
        assert_eq!(
            CoreError::Other("boom".into()).to_rpc_error().code,
            "unknown"
        );
        let io = CoreError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "x"));
        assert_eq!(io.to_rpc_error().code, "io.failed");
        assert!(
            CoreError::Store(rusqlite::Error::QueryReturnedNoRows)
                .to_rpc_error()
                .code
                == "store.failed"
        );
    }

    #[test]
    fn serializes_to_wire_shape() {
        let err = CoreError::Cancelled("stop".into());
        let v = serde_json::to_value(&err).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "code": "cancelled", "message": "stop", "cancelled": true })
        );

        let err = CoreError::Invalid("nope".into());
        let v = serde_json::to_value(&err).unwrap();
        // `cancelled` must be omitted, not `null` (serde skip_serializing_if).
        assert_eq!(
            v,
            serde_json::json!({ "code": "invalid", "message": "nope" })
        );
    }
}
