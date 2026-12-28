//! Persistent settings, defaults, change events, and audit records.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use skein_core::settings::{
    build_item, definition, definitions, unknown_key_error, validate_setting_value,
};
use skein_core::{
    AuditOutcome, MutationMeta, MutationOutcome, SettingsRepository, settings as settings_schema,
};
use skein_types::{
    SettingItem, SettingsList, SkeinError, SkeinResult, events::topics, settings::SettingsSetParams,
};

use crate::sqlite::{
    SqliteStore, insert_audit_in_tx, insert_event_in_tx, lookup_idempotency_connection,
    parse_timestamp, save_idempotency_connection, success_audit,
};

impl SqliteStore {
    pub fn read_setting(&self, key: &str) -> SkeinResult<Option<Value>> {
        let connection = self.lock_connection()?;
        let raw: Option<String> = connection
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read setting {key}: {error}")))?;
        raw.map(|value| {
            serde_json::from_str(&value).map_err(|error| {
                SkeinError::internal(format!("stored setting {key} is corrupt: {error}"))
            })
        })
        .transpose()
    }

    pub fn get_setting_item(&self, key: &str) -> SkeinResult<SettingItem> {
        let def = definition(key).ok_or_else(|| unknown_key_error(key))?;
        let connection = self.lock_connection()?;
        let row: Option<(String, String)> = connection
            .query_row(
                "SELECT value_json, updated_at FROM settings WHERE key = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read setting {key}: {error}")))?;
        let stored = match row {
            Some((value_json, updated_at)) => {
                let value: Value = serde_json::from_str(&value_json).map_err(|error| {
                    SkeinError::internal(format!("stored setting {key} is corrupt: {error}"))
                })?;
                Some((value, parse_timestamp("setting updated_at", &updated_at)?))
            }
            None => None,
        };
        Ok(build_item(&def, stored))
    }

    pub fn list_setting_items(&self) -> SkeinResult<SettingsList> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare("SELECT key, value_json, updated_at FROM settings")
            .map_err(|error| SkeinError::internal(format!("prepare settings list: {error}")))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query settings: {error}")))?;
        let mut stored: HashMap<String, (Value, DateTime<Utc>)> = HashMap::new();
        for row in rows {
            let (key, value_json, updated_at) =
                row.map_err(|error| SkeinError::internal(format!("read setting row: {error}")))?;
            let value: Value = serde_json::from_str(&value_json).map_err(|error| {
                SkeinError::internal(format!("stored setting {key} is corrupt: {error}"))
            })?;
            stored.insert(
                key,
                (value, parse_timestamp("setting updated_at", &updated_at)?),
            );
        }
        let items = definitions()
            .iter()
            .map(|def| build_item(def, stored.remove(def.key)))
            .collect();
        Ok(SettingsList { items })
    }

    pub fn set_setting(
        &self,
        idempotency_method: &str,
        params: &SettingsSetParams,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<SettingItem>> {
        let normalized = validate_setting_value(&params.key, &params.value)?;
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin settings set: {error}")))?;
        let now = meta.at;

        if let Some(key) = &meta.idempotency_key
            && let Some(cached) = lookup_idempotency_connection(
                &transaction,
                key,
                idempotency_method,
                &meta.request_hash,
                now,
            )?
        {
            let item: SettingItem = serde_json::from_value(cached).map_err(|error| {
                SkeinError::internal(format!("decode cached setting result: {error}"))
            })?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: item,
                replayed: true,
                event: None,
            });
        }

        let previous_value: Option<Value> = transaction
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![params.key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read previous setting: {error}")))?
            .map(|raw| {
                serde_json::from_str(&raw).map_err(|error| {
                    SkeinError::internal(format!("stored setting is corrupt: {error}"))
                })
            })
            .transpose()?;

        let updated_at = crate::sqlite::format_timestamp(now);
        let value_json = serde_json::to_string(&normalized)
            .map_err(|error| SkeinError::internal(format!("serialize setting value: {error}")))?;
        transaction
            .execute(
                "INSERT INTO settings (key, value_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET
                    value_json = excluded.value_json,
                    updated_at = excluded.updated_at",
                params![params.key, value_json, updated_at],
            )
            .map_err(|error| SkeinError::internal(format!("write setting: {error}")))?;

        let def = definition(&params.key).ok_or_else(|| unknown_key_error(&params.key))?;
        let item = build_item(&def, Some((normalized.clone(), now)));
        let item_json = serde_json::to_value(&item)
            .map_err(|error| SkeinError::internal(format!("serialize setting item: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(meta, "setting", &params.key, AuditOutcome::Success),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::SETTINGS_UPDATED,
            Some(&params.key),
            Some(&meta.request_id),
            serde_json::json!({
                "key": params.key,
                "value": normalized,
                "previous_value": previous_value,
                "item": item_json,
            }),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                idempotency_method,
                &meta.request_hash,
                &item_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit settings set: {error}")))?;
        drop(connection);

        if matches!(
            params.key.as_str(),
            settings_schema::keys::EVENTS_RETENTION_MAX_ROWS
                | settings_schema::keys::EVENTS_RETENTION_MAX_AGE_HOURS
        ) {
            self.prune_events()?;
        }
        if params.key == settings_schema::keys::AUDIT_RETENTION_MAX_ROWS {
            self.prune_audit()?;
        }
        if matches!(
            params.key.as_str(),
            settings_schema::keys::FORWARD_TRAFFIC_RETENTION_MAX_ROWS
                | settings_schema::keys::FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS
        ) {
            self.prune_forward_traffic()?;
        }

        Ok(MutationOutcome::fresh(item, Some(event)))
    }
}

impl SettingsRepository for SqliteStore {
    fn get_setting(&self, key: &str) -> SkeinResult<Option<Value>> {
        self.read_setting(key)
    }
}
