//! Settings schema, defaults, and validation shared by CLI/IPC and storage.

use serde_json::{Value, json};
use skein_types::{
    CredentialRef, ErrorCode, SkeinError, SkeinResult,
    settings::SettingItem,
    version::{
        DEFAULT_AUDIT_RETENTION_MAX_ROWS, DEFAULT_DIAGNOSTICS_LOG_TAIL_LINES,
        DEFAULT_EVENT_RETENTION_MAX_AGE_HOURS, DEFAULT_EVENT_RETENTION_MAX_ROWS,
        DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS,
        DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_ROWS, DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
        DEFAULT_TRANSFER_CHUNK_BYTES, DEFAULT_TRANSFER_MAX_BYTES,
        DEFAULT_VAULT_DEK_ROTATE_INTERVAL_DAYS, DEFAULT_VAULT_KEK_ROTATE_INTERVAL_DAYS,
        MAX_AUDIT_RETENTION_MAX_ROWS, MAX_DIAGNOSTICS_LOG_TAIL_LINES,
        MAX_EVENT_RETENTION_MAX_AGE_HOURS, MAX_EVENT_RETENTION_MAX_ROWS,
        MAX_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS, MAX_FORWARD_TRAFFIC_RETENTION_MAX_ROWS,
        MAX_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S, MAX_TRANSFER_CHUNK_BYTES, MAX_TRANSFER_MAX_BYTES,
        MAX_VAULT_ROTATE_INTERVAL_DAYS, MIN_AUDIT_RETENTION_MAX_ROWS,
        MIN_DIAGNOSTICS_LOG_TAIL_LINES, MIN_EVENT_RETENTION_MAX_ROWS,
        MIN_FORWARD_TRAFFIC_RETENTION_MAX_ROWS, MIN_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
        MIN_TRANSFER_CHUNK_BYTES,
    },
};

pub mod keys {
    pub const TRANSFER_MAX_FILE_BYTES: &str = "transfer.max_file_bytes";
    pub const TRANSFER_CHUNK_SIZE_BYTES: &str = "transfer.chunk_size_bytes";
    pub const TRANSFER_VERIFY_MODE: &str = "transfer.verify_mode";
    pub const EVENTS_RETENTION_MAX_ROWS: &str = "events.retention_max_rows";
    pub const EVENTS_RETENTION_MAX_AGE_HOURS: &str = "events.retention_max_age_hours";
    pub const AUDIT_RETENTION_MAX_ROWS: &str = "audit.retention_max_rows";
    pub const FORWARD_TRAFFIC_RETENTION_MAX_ROWS: &str = "forward.traffic_retention_max_rows";
    pub const FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS: &str =
        "forward.traffic_retention_max_age_hours";
    pub const FORWARD_TRAFFIC_SAMPLE_INTERVAL_S: &str = "forward.traffic_sample_interval_s";
    pub const DIAGNOSTICS_LOG_TAIL_LINES: &str = "diagnostics.log_tail_lines";
    pub const PROXY_DEFAULT_CREDENTIAL_REF: &str = "proxy.default_credential_ref";
    pub const VAULT_DEK_ROTATE_INTERVAL_DAYS: &str = "vault.dek_rotate_interval_days";
    pub const VAULT_KEK_ROTATE_INTERVAL_DAYS: &str = "vault.kek_rotate_interval_days";
}

#[derive(Debug, Clone)]
pub struct SettingDefinition {
    pub key: &'static str,
    pub description: &'static str,
    pub sensitive: bool,
    pub default_value: Value,
}

pub fn definitions() -> Vec<SettingDefinition> {
    vec![
        SettingDefinition {
            key: keys::TRANSFER_MAX_FILE_BYTES,
            description: "Default maximum SFTP file size in bytes",
            sensitive: false,
            default_value: json!(DEFAULT_TRANSFER_MAX_BYTES),
        },
        SettingDefinition {
            key: keys::TRANSFER_CHUNK_SIZE_BYTES,
            description: "Default SFTP streaming chunk size in bytes",
            sensitive: false,
            default_value: json!(DEFAULT_TRANSFER_CHUNK_BYTES),
        },
        SettingDefinition {
            key: keys::TRANSFER_VERIFY_MODE,
            description: "Default post-transfer verification mode (size or sha256)",
            sensitive: false,
            default_value: json!("size"),
        },
        SettingDefinition {
            key: keys::EVENTS_RETENTION_MAX_ROWS,
            description: "Maximum persisted durable event rows",
            sensitive: false,
            default_value: json!(DEFAULT_EVENT_RETENTION_MAX_ROWS),
        },
        SettingDefinition {
            key: keys::EVENTS_RETENTION_MAX_AGE_HOURS,
            description: "Maximum durable event age in hours (0 disables age pruning)",
            sensitive: false,
            default_value: json!(DEFAULT_EVENT_RETENTION_MAX_AGE_HOURS),
        },
        SettingDefinition {
            key: keys::AUDIT_RETENTION_MAX_ROWS,
            description: "Maximum persisted audit rows",
            sensitive: false,
            default_value: json!(DEFAULT_AUDIT_RETENTION_MAX_ROWS),
        },
        SettingDefinition {
            key: keys::FORWARD_TRAFFIC_RETENTION_MAX_ROWS,
            description: "Maximum persisted forward traffic history samples",
            sensitive: false,
            default_value: json!(DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_ROWS),
        },
        SettingDefinition {
            key: keys::FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS,
            description: "Maximum forward traffic history age in hours (0 disables age pruning)",
            sensitive: false,
            default_value: json!(DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS),
        },
        SettingDefinition {
            key: keys::FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
            description: "Minimum interval in seconds between persisted forward traffic samples",
            sensitive: false,
            default_value: json!(DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S),
        },
        SettingDefinition {
            key: keys::DIAGNOSTICS_LOG_TAIL_LINES,
            description: "Number of sanitized recent log entries included in diagnose",
            sensitive: false,
            default_value: json!(DEFAULT_DIAGNOSTICS_LOG_TAIL_LINES),
        },
        SettingDefinition {
            key: keys::PROXY_DEFAULT_CREDENTIAL_REF,
            description: "Optional default proxy_password credential reference",
            sensitive: true,
            default_value: Value::Null,
        },
        SettingDefinition {
            key: keys::VAULT_DEK_ROTATE_INTERVAL_DAYS,
            description: "Automatic credential DEK rotation interval in days (0 disables)",
            sensitive: false,
            default_value: json!(DEFAULT_VAULT_DEK_ROTATE_INTERVAL_DAYS),
        },
        SettingDefinition {
            key: keys::VAULT_KEK_ROTATE_INTERVAL_DAYS,
            description: "Automatic vault KEK rotation interval in days (0 disables)",
            sensitive: false,
            default_value: json!(DEFAULT_VAULT_KEK_ROTATE_INTERVAL_DAYS),
        },
    ]
}

pub fn definition(key: &str) -> Option<SettingDefinition> {
    definitions().into_iter().find(|item| item.key == key)
}

pub fn unknown_key_error(key: &str) -> SkeinError {
    SkeinError::new(ErrorCode::NotFound, format!("unknown setting: {key}"))
}

pub fn validate_setting_value(key: &str, value: &Value) -> SkeinResult<Value> {
    let Some(def) = definition(key) else {
        return Err(SkeinError::validation(format!(
            "unknown setting `{key}`; use settings.list to inspect supported keys"
        )));
    };
    reject_plaintext_secret_fields(value)?;
    if def.sensitive {
        return validate_sensitive_reference(key, value);
    }
    let normalized = match key {
        keys::TRANSFER_MAX_FILE_BYTES => integer_in_range(value, key, 1, MAX_TRANSFER_MAX_BYTES)?,
        keys::TRANSFER_CHUNK_SIZE_BYTES => {
            let min = u64::from(MIN_TRANSFER_CHUNK_BYTES);
            let max = u64::from(MAX_TRANSFER_CHUNK_BYTES);
            integer_in_range(value, key, min, max)?
        }
        keys::TRANSFER_VERIFY_MODE => {
            let text = string_value(value, key)?;
            match text {
                "size" | "sha256" => json!(text),
                _ => {
                    return Err(SkeinError::validation(format!(
                        "{key} must be one of: size, sha256"
                    )));
                }
            }
        }
        keys::EVENTS_RETENTION_MAX_ROWS => integer_in_range(
            value,
            key,
            u64::from(MIN_EVENT_RETENTION_MAX_ROWS),
            u64::from(MAX_EVENT_RETENTION_MAX_ROWS),
        )?,
        keys::EVENTS_RETENTION_MAX_AGE_HOURS => {
            integer_in_range(value, key, 0, u64::from(MAX_EVENT_RETENTION_MAX_AGE_HOURS))?
        }
        keys::AUDIT_RETENTION_MAX_ROWS => integer_in_range(
            value,
            key,
            u64::from(MIN_AUDIT_RETENTION_MAX_ROWS),
            u64::from(MAX_AUDIT_RETENTION_MAX_ROWS),
        )?,
        keys::FORWARD_TRAFFIC_RETENTION_MAX_ROWS => integer_in_range(
            value,
            key,
            u64::from(MIN_FORWARD_TRAFFIC_RETENTION_MAX_ROWS),
            u64::from(MAX_FORWARD_TRAFFIC_RETENTION_MAX_ROWS),
        )?,
        keys::FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS => integer_in_range(
            value,
            key,
            0,
            u64::from(MAX_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS),
        )?,
        keys::FORWARD_TRAFFIC_SAMPLE_INTERVAL_S => integer_in_range(
            value,
            key,
            u64::from(MIN_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S),
            u64::from(MAX_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S),
        )?,
        keys::DIAGNOSTICS_LOG_TAIL_LINES => integer_in_range(
            value,
            key,
            u64::from(MIN_DIAGNOSTICS_LOG_TAIL_LINES),
            u64::from(MAX_DIAGNOSTICS_LOG_TAIL_LINES),
        )?,
        keys::VAULT_DEK_ROTATE_INTERVAL_DAYS | keys::VAULT_KEK_ROTATE_INTERVAL_DAYS => {
            integer_in_range(value, key, 0, u64::from(MAX_VAULT_ROTATE_INTERVAL_DAYS))?
        }
        _ => {
            return Err(SkeinError::internal(format!(
                "setting `{key}` has no validator"
            )));
        }
    };
    Ok(normalized)
}

fn validate_sensitive_reference(key: &str, value: &Value) -> SkeinResult<Value> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let Some(raw) = value.as_str() else {
        return Err(SkeinError::validation(format!(
            "{key} is sensitive and accepts only null or a credential_ref string; import secrets with `skein credential import`"
        )));
    };
    let reference = CredentialRef::parse(raw).map_err(|_| {
        SkeinError::validation(format!(
            "{key} must be null or an opaque credential_ref (cred_<32 hex>), never plaintext"
        ))
    })?;
    Ok(json!(reference))
}

fn integer_in_range(value: &Value, key: &str, min: u64, max: u64) -> SkeinResult<Value> {
    let Some(number) = value.as_u64() else {
        return Err(SkeinError::validation(format!(
            "{key} must be an unsigned integer"
        )));
    };
    if !(min..=max).contains(&number) {
        return Err(SkeinError::validation(format!(
            "{key} must be between {min} and {max}"
        )));
    }
    Ok(json!(number))
}

fn string_value<'a>(value: &'a Value, key: &str) -> SkeinResult<&'a str> {
    value
        .as_str()
        .ok_or_else(|| SkeinError::validation(format!("{key} must be a string")))
}

fn reject_plaintext_secret_fields(value: &Value) -> SkeinResult<()> {
    match value {
        Value::Object(map) => {
            for (field, item) in map {
                if crate::redaction::is_sensitive_key(field) && !item.is_null() {
                    return Err(SkeinError::validation(format!(
                        "settings must not contain plaintext secret field `{field}`; use the credential vault and store a credential_ref instead"
                    )));
                }
                reject_plaintext_secret_fields(item)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                reject_plaintext_secret_fields(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn build_item(
    def: &SettingDefinition,
    stored: Option<(Value, chrono::DateTime<chrono::Utc>)>,
) -> SettingItem {
    match stored {
        Some((value, updated_at)) => SettingItem {
            key: def.key.to_owned(),
            value,
            default_value: def.default_value.clone(),
            is_default: false,
            sensitive: def.sensitive,
            description: def.description.to_owned(),
            updated_at: Some(updated_at),
        },
        None => SettingItem {
            key: def.key.to_owned(),
            value: def.default_value.clone(),
            default_value: def.default_value.clone(),
            is_default: true,
            sensitive: def.sensitive,
            description: def.description.to_owned(),
            updated_at: None,
        },
    }
}

pub fn value_as_u64(value: &Value) -> Option<u64> {
    value.as_u64()
}

pub fn value_as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_out_of_range_and_plaintext_secrets() {
        assert_eq!(
            validate_setting_value(keys::TRANSFER_CHUNK_SIZE_BYTES, &json!(16))
                .unwrap_err()
                .code,
            ErrorCode::ValidationFailed
        );
        let error = validate_setting_value(
            keys::PROXY_DEFAULT_CREDENTIAL_REF,
            &json!({"password": "secret"}),
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert_eq!(
            validate_setting_value(keys::TRANSFER_VERIFY_MODE, &json!("sha256")).unwrap(),
            json!("sha256")
        );
    }
}
