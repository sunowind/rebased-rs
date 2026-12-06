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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Params {
        name: String,
        #[serde(default)]
        count: u32,
    }

    /// The constructors are the single source of the frozen wire codes
    /// (docs/CONTRACTS.md §2.2).
    #[test]
    fn error_constructors_use_the_frozen_codes() {
        assert_eq!(invalid("boom").code, "invalid");
        assert_eq!(not_found("gone").code, "notFound");
        assert_eq!(unsupported("nope").code, "unsupported");
        let method = unknown_method("blame", "nope");
        assert_eq!(method.code, "unknownMethod");
        assert_eq!(method.message, "unknown method blame.nope");
        let scope = unknown_scope("nope:1");
        assert_eq!(scope.code, "unknownScope");
        assert_eq!(scope.message, "unknown RPC scope \"nope:1\"");
    }

    /// `cancelled` is omitted from the wire shape unless set.
    #[test]
    fn errors_serialize_without_a_null_cancelled_field() {
        assert_eq!(
            serde_json::to_value(invalid("boom")).unwrap(),
            json!({ "code": "invalid", "message": "boom" })
        );
        assert_eq!(
            serde_json::to_value(RpcError::cancelled("user closed")).unwrap(),
            json!({ "code": "cancelled", "message": "user closed", "cancelled": true })
        );
    }

    #[test]
    fn parse_params_requires_a_payload() {
        let error = parse_params::<Params>(None, "ops.clone").unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "ops.clone requires params");
        // `null` counts as missing as well.
        let error = parse_params::<Params>(Some(Value::Null), "ops.clone").unwrap_err();
        assert_eq!(error.message, "ops.clone requires params");
    }

    #[test]
    fn parse_params_deserializes_and_defaults_optional_fields() {
        let p: Params = parse_params(Some(json!({ "name": "origin" })), "ops.remote").unwrap();
        assert_eq!(p.name, "origin");
        assert_eq!(p.count, 0);
        let p: Params =
            parse_params(Some(json!({ "name": "origin", "count": 3 })), "ops.remote").unwrap();
        assert_eq!(p.count, 3);
    }

    /// A malformed payload never leaks serde's type errors as a code: it stays
    /// `invalid` and names the context.
    #[test]
    fn malformed_payloads_reject_with_invalid() {
        let error = parse_params::<Params>(Some(json!({ "name": 42 })), "ops.remote").unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.starts_with("invalid params for ops.remote: "));
        let error = parse_value::<Params>(json!({}), "branches.runRef").unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.starts_with("invalid params for branches.runRef: "));
    }

    #[test]
    fn to_json_reports_serialization_failures() {
        assert_eq!(
            to_json(&json!({ "a": 1 })).unwrap(),
            json!({ "a": 1 })
        );
        // A map with a non-string key cannot be serialized.
        let mut map: BTreeMap<(u8, u8), u8> = BTreeMap::new();
        map.insert((1, 2), 3);
        let error = to_json(&map).unwrap_err();
        assert_eq!(error.code, "unknown");
        assert!(error.message.starts_with("result serialization failed: "));
    }

    #[test]
    fn optional_fields_are_trimmed_and_blank_counts_as_absent() {
        let value = json!({ "on": true, "text": "  a.txt ", "blank": "   ", "n": 1 });
        assert!(bool_field(&value, "on"));
        // Missing or non-boolean fields are `false` (never an error).
        assert!(!bool_field(&value, "missing"));
        assert!(!bool_field(&value, "text"));
        assert_eq!(str_field(&value, "text").as_deref(), Some("a.txt"));
        assert_eq!(str_field(&value, "blank"), None);
        assert_eq!(str_field(&value, "n"), None);
        assert_eq!(str_field(&value, "missing"), None);
    }

    #[test]
    fn string_list_fields_ignore_non_string_items() {
        let value = json!({ "hashes": ["a", 1, null, "b"] });
        assert_eq!(str_list_field(&value, "hashes"), vec!["a", "b"]);
        assert!(str_list_field(&value, "missing").is_empty());
        assert!(str_list_field(&json!({ "hashes": "a" }), "hashes").is_empty());
    }
}
