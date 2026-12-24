//! Central redaction rules for audit exports, diagnostics, and log capture.

use serde_json::{Map, Value};

const REDACTED: &str = "[REDACTED]";

pub fn redact_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut output = Map::with_capacity(map.len());
            for (key, item) in map {
                if is_sensitive_key(key) {
                    output.insert(
                        key.clone(),
                        if item.is_null() {
                            Value::Null
                        } else {
                            Value::String(REDACTED.to_owned())
                        },
                    );
                } else {
                    output.insert(key.clone(), redact_json(item));
                }
            }
            Value::Object(output)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}

pub fn redact_text(input: &str) -> String {
    let mut output = redact_pem_blocks(input);
    output = redact_uri_userinfo(&output);
    redact_key_value_tokens(&output)
}

pub fn is_sensitive_key(key: &str) -> bool {
    let normalized = key.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    matches!(
        normalized.as_str(),
        "password"
            | "passwd"
            | "pwd"
            | "secret"
            | "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "private_key"
            | "passphrase"
            | "authorization"
            | "proxy_authorization"
            | "cookie"
            | "set_cookie"
            | "api_key"
            | "apikey"
            | "client_secret"
            | "session_key"
    ) || normalized.ends_with("_password")
        || normalized.ends_with("_secret")
        || normalized.ends_with("_token")
        || normalized.ends_with("_private_key")
        || normalized.ends_with("_passphrase")
        || normalized.ends_with("_api_key")
}

fn redact_pem_blocks(input: &str) -> String {
    if !input.contains("PRIVATE KEY-----") {
        return input.to_owned();
    }
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while let Some(start_rel) = input[cursor..].find("-----BEGIN ") {
        let start = cursor + start_rel;
        let Some(line_end_rel) = input[start..]
            .find("-----\n")
            .or_else(|| input[start..].find("-----\r\n"))
        else {
            break;
        };
        let header_end = start + line_end_rel + 5;
        let header = &input[start..header_end];
        if !header.contains("PRIVATE KEY") {
            result.push_str(&input[cursor..header_end]);
            cursor = header_end;
            continue;
        }
        result.push_str(&input[cursor..start]);
        let Some(end_rel) = input[header_end..].find("-----END ") else {
            result.push_str(REDACTED);
            cursor = input.len();
            break;
        };
        let end_start = header_end + end_rel;
        let end = input[end_start..]
            .find("-----")
            .map(|value| end_start + value + 5)
            .unwrap_or(input.len());
        result.push_str(REDACTED);
        cursor = end;
    }
    result.push_str(&input[cursor..]);
    result
}

fn redact_uri_userinfo(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while let Some(scheme_rel) = input[cursor..].find("://") {
        let scheme_start = cursor + scheme_rel;
        output.push_str(&input[cursor..scheme_start + 3]);
        let authority_start = scheme_start + 3;
        let authority_end = input[authority_start..]
            .find(['/', '?', '#', ' ', '\n', '\r', '\t', '"', '\''])
            .map(|value| authority_start + value)
            .unwrap_or(input.len());
        let authority = &input[authority_start..authority_end];
        let is_proxy_scheme = matches!(
            input[cursor..scheme_start].to_ascii_lowercase().as_str(),
            "socks5" | "socks5h" | "http" | "https"
        );
        if let Some(at_rel) = authority.rfind('@') {
            let userinfo = &authority[..at_rel];
            let host = &authority[at_rel + 1..];
            if let Some(colon) = userinfo.find(':') {
                output.push_str(&userinfo[..colon]);
                output.push(':');
                output.push_str(REDACTED);
            } else if is_proxy_scheme {
                output.push_str(userinfo);
            } else {
                output.push_str(REDACTED);
            }
            output.push('@');
            output.push_str(host);
        } else {
            output.push_str(authority);
        }
        cursor = authority_end;
    }
    output.push_str(&input[cursor..]);
    output
}

fn redact_key_value_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        let Some(eq_rel) = input[cursor..].find('=') else {
            output.push_str(&input[cursor..]);
            break;
        };
        let eq = cursor + eq_rel;
        let mut key_start = eq;
        while key_start > cursor
            && (bytes[key_start - 1].is_ascii_alphanumeric()
                || matches!(bytes[key_start - 1], b'_' | b'-'))
        {
            key_start -= 1;
        }
        let key = &input[key_start..eq];
        if key.is_empty() || !is_sensitive_key(key) {
            output.push_str(&input[cursor..=eq]);
            cursor = eq + 1;
            continue;
        }

        output.push_str(&input[cursor..key_start]);
        output.push_str(key);
        output.push('=');
        output.push_str(REDACTED);
        let mut value_start = eq + 1;
        if value_start < input.len() && matches!(bytes[value_start], b'"' | b'\'') {
            let quote = bytes[value_start];
            value_start += 1;
            while value_start < input.len() {
                if bytes[value_start] == b'\\' {
                    value_start = value_start.saturating_add(2);
                    continue;
                }
                if bytes[value_start] == quote {
                    value_start += 1;
                    break;
                }
                value_start += 1;
            }
        } else {
            while value_start < input.len()
                && !bytes[value_start].is_ascii_whitespace()
                && !matches!(bytes[value_start], b',' | b';' | b'&')
            {
                value_start += 1;
            }
        }
        cursor = value_start.min(input.len());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_secret_fields_but_preserves_references() {
        let value = json!({
            "password": "hunter2",
            "nested": { "api_token": "tok", "credential_ref": "cred_abc" },
            "items": [{ "private_key": "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----" }],
        });
        let redacted = redact_json(&value);
        assert_eq!(redacted["password"], "[REDACTED]");
        assert_eq!(redacted["nested"]["api_token"], "[REDACTED]");
        assert_eq!(redacted["nested"]["credential_ref"], "cred_abc");
        assert!(!redacted.to_string().contains("hunter2"));
        assert!(!redacted.to_string().contains("PRIVATE KEY"));
    }

    #[test]
    fn redacts_uri_passwords_and_inline_tokens() {
        let text = "proxy=socks5://alice:supersecret@127.0.0.1:1080 password=abc token=xyz authorization=\"Bearer top secret\"";
        let redacted = redact_text(text);
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("abc"));
        assert!(!redacted.contains("xyz"));
        assert!(!redacted.contains("top secret"));
        assert!(redacted.contains("socks5://alice:[REDACTED]@127.0.0.1:1080"));
    }
}
