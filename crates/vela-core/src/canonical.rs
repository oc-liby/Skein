//! Deterministic request fingerprints for idempotency checks.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Recursively sorts object keys; array order remains significant.
pub fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut sorted = BTreeMap::new();
            for (key, child) in object {
                sorted.insert(key.clone(), canonical_json(child));
            }
            let mut ordered = Map::new();
            for (key, child) in sorted {
                ordered.insert(key, child);
            }
            Value::Object(ordered)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
        other => other.clone(),
    }
}

/// Hashes the RPC method and canonicalized params. The hash deliberately
/// excludes `idempotency_key` itself, request IDs, and transport metadata.
pub fn request_hash(method: &str, params: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(method.as_bytes());
    hasher.update([0]);
    let canonical =
        serde_json::to_vec(&canonical_json(params)).expect("JSON value serialization cannot fail");
    hasher.update(canonical);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn object_key_order_does_not_change_the_hash() {
        let first = json!({"b": 2, "a": {"y": 1, "x": 2}});
        let second = json!({"a": {"x": 2, "y": 1}, "b": 2});
        assert_eq!(
            request_hash("host.create", &first),
            request_hash("host.create", &second)
        );
    }

    #[test]
    fn array_order_and_method_are_significant() {
        let left = json!({"tags": ["a", "b"]});
        let right = json!({"tags": ["b", "a"]});
        assert_ne!(
            request_hash("host.create", &left),
            request_hash("host.create", &right)
        );
        assert_ne!(
            request_hash("host.create", &left),
            request_hash("host.update", &left)
        );
    }
}
