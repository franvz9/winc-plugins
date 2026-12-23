//! Parameter checks shared by the protocol helpers.

use crate::error::{Fault, RpcError};
use crate::host::MAX_SAFE_INTEGER;
use serde_json::Value;

/// A non-negative integer a JSON number carries exactly.
pub fn number(value: &Value) -> Result<u64, RpcError> {
    value
        .as_u64()
        .filter(|n| *n <= MAX_SAFE_INTEGER)
        .ok_or_else(|| Fault::Invalid.into())
}

/// Whether the JSON array `list` contains the string `name`.
pub fn has(list: &Value, name: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|v| v == name))
}
