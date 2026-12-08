//! Shared structured RPC error type (`RpcError`, docs/CONTRACTS.md §2.2).

use rebased_core::error::CoreError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Structured RPC error — serializes to the frozen wire shape
/// `{ code, message, cancelled? }` (docs/CONTRACTS.md §2.2).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
// The command's error type is structurally identical to `rebased_types::RpcError`
// (the one exported via `.typ`). Inline it so tauri-specta does not see two
// named `RpcError` types. With `ErrorHandlingMode::Throw` it never appears in
// the frontend signature anyway.
#[specta(inline)]
pub struct RpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
}

impl RpcError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            cancelled: None,
        }
    }

    /// Cancellation constructor — `cancelled: true` marks every
    /// user-initiated cancellation (docs/CONTRACTS.md §2.2).
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self {
            code: "cancelled".to_string(),
            message: message.into(),
            cancelled: Some(true),
        }
    }
}

impl From<CoreError> for RpcError {
    /// `CoreError` serializes to the identical wire shape
    /// (rebased-core `error.rs`, docs/CONTRACTS.md §2.2).
    fn from(e: CoreError) -> Self {
        serde_json::from_value(serde_json::to_value(&e).unwrap_or(Value::Null))
            .unwrap_or_else(|_| RpcError::new("unknown", e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_error_maps_onto_the_wire_shape() {
        let err = RpcError::from(CoreError::Cancelled("fetch cancelled by user".into()));
        assert_eq!(err.code, "cancelled");
        assert_eq!(err.cancelled, Some(true));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "code": "cancelled", "message": "fetch cancelled by user", "cancelled": true })
        );

        let err = RpcError::from(CoreError::Invalid("bad".into()));
        assert_eq!(err.code, "invalid");
        // `cancelled` is omitted, not null.
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "code": "invalid", "message": "bad" })
        );
    }

    #[test]
    fn unknown_method_errors_have_the_stable_shape() {
        let err = crate::errors::unknown_method("log", "nope");
        assert_eq!(err.code, "unknownMethod");
        assert_eq!(err.message, "unknown method log.nope");
    }
}
