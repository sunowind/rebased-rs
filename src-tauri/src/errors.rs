//! Structured RPC error constructors shared by the handlers and the window /
//! dialog plumbing (wire shape: docs/CONTRACTS.md §2.2).

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::rpc::RpcError;

/// `invalid` — malformed params or a rejected user input.
pub fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new("invalid", message)
}

/// `notFound` — missing repository / session / tab / window.
pub fn not_found(message: impl Into<String>) -> RpcError {
    RpcError::new("notFound", message)
}

/// `unknownMethod` — the namespace does not know `method`.
pub fn unknown_method(scope: &str, method: &str) -> RpcError {
    RpcError::new(
        "unknownMethod",
        format!("unknown method {scope}.{method}"),
    )
}

/// `unknownScope` — the scope is not part of the frozen routing table.
pub fn unknown_scope(scope: &str) -> RpcError {
    RpcError::new("unknownScope", format!("unknown RPC scope {scope:?}"))
}

/// `unsupported` — a host-side capability that does not exist on this
/// platform (reported honestly instead of pretending to work).
pub fn unsupported(message: impl Into<String>) -> RpcError {
    RpcError::new("unsupported", message)
}

/// Deserializes typed params; missing or malformed payloads reject with the
/// stable `invalid` code.
pub fn parse_params<T: DeserializeOwned>(
    params: Option<Value>,
    context: &str,
) -> Result<T, RpcError> {
    match params {
        Some(value) => parse_value(value, context),
        None => Err(invalid(format!("{context} requires params"))),
    }
}

/// Deserializes params that are already present (`null` counts as missing).
pub fn parse_value<T: DeserializeOwned>(value: Value, context: &str) -> Result<T, RpcError> {
    if value.is_null() {
        return Err(invalid(format!("{context} requires params")));
    }
    serde_json::from_value(value)
        .map_err(|e| invalid(format!("invalid params for {context}: {e}")))
}

/// Serializes a DTO result.
pub fn to_json<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|e| RpcError::new("unknown", format!("result serialization failed: {e}")))
}

/// Reads an optional boolean field.
pub fn bool_field(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Reads an optional string field (empty strings are treated as absent).
pub fn str_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Reads a string array field (missing → empty).
pub fn str_list_field(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}
