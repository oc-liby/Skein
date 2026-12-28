//! Shared SQLite store state, connection handling, and cross-cutting helpers.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use skein_core::{AuditEntry, AuditOutcome, AuditRepository, HealthRepository};
use skein_types::{AuditId, ErrorCode, EventEnvelope, EventId, RequestId, SkeinError, SkeinResult};

use crate::migrations::{configure_connection, db_error, migrate};

const IDEMPOTENCY_TTL_HOURS: i64 = 24;

pub struct SqliteStore {
    pub(crate) connection: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> SkeinResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::internal(format!("cannot create database directory: {error}"))
            })?;
        }
        let mut connection =
            Connection::open(path).map_err(|error| db_error("open database", error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        configure_connection(&connection)?;
        migrate(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn open_in_memory() -> SkeinResult<Self> {
        let mut connection = Connection::open_in_memory()
            .map_err(|error| db_error("open in-memory database", error))?;
        configure_connection(&connection)?;
        migrate(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub(crate) fn lock_connection(&self) -> SkeinResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| SkeinError::internal("database mutex was poisoned"))
    }

    /// Read-only observability helper used by health diagnostics and tests.
    pub fn count_audit_entries(&self) -> SkeinResult<u64> {
        let connection = self.lock_connection()?;
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM audit_log", [], |row| row.get(0))
            .map_err(|error| db_error("count audit entries", error))?;
        Ok(count.max(0) as u64)
    }

    /// Generic idempotency lookup for composite commands such as batches.
    pub fn lookup_idempotency_record(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> SkeinResult<Option<Value>> {
        self.lookup_idempotency_shared(key, method, request_hash)
    }

    /// Persists a composite command's final result. Single-resource commands
    /// store their idempotency result in the same transaction as the mutation;
    /// batch records are finalized after all sub-operations complete.
    pub fn save_idempotency_record(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
        value: &Value,
    ) -> SkeinResult<()> {
        let mut connection = self.lock_connection()?;
        let now = Utc::now();
        let transaction = connection
            .transaction()
            .map_err(|error| db_error("begin idempotency record", error))?;
        let _ = lookup_idempotency_connection(&transaction, key, method, request_hash, now)?;
        save_idempotency_connection(&transaction, key, method, request_hash, value, now)?;
        transaction
            .commit()
            .map_err(|error| db_error("commit idempotency record", error))
    }

    /// Returns a stored idempotent response, checking expiry and request
    /// identity. Shared by host and group repositories.
    pub(crate) fn lookup_idempotency_shared(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> SkeinResult<Option<Value>> {
        let connection = self.lock_connection()?;
        lookup_idempotency_connection(&connection, key, method, request_hash, Utc::now())
    }
}

pub(crate) fn lookup_idempotency_connection(
    connection: &Connection,
    key: &str,
    method: &str,
    request_hash: &str,
    now: DateTime<Utc>,
) -> SkeinResult<Option<Value>> {
    let row = connection
        .query_row(
            "SELECT method, request_hash, response_json, expires_at
             FROM idempotency_records WHERE key = ?1",
            params![key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|error| db_error("lookup idempotency record", error))?;

    let Some((stored_method, stored_hash, response_json, expires_at)) = row else {
        return Ok(None);
    };
    if parse_timestamp("idempotency expires_at", &expires_at)? <= now {
        connection
            .execute(
                "DELETE FROM idempotency_records WHERE key = ?1",
                params![key],
            )
            .map_err(|error| db_error("expire idempotency record", error))?;
        return Ok(None);
    }
    if stored_method != method || stored_hash != request_hash {
        return Err(SkeinError::new(
            ErrorCode::IdempotencyConflict,
            "idempotency_key was already used for a different request",
        )
        .with_details(serde_json::json!({
            "existing_method": stored_method,
        })));
    }
    serde_json::from_str(&response_json)
        .map(Some)
        .map_err(|error| {
            SkeinError::internal(format!("stored idempotent response is corrupt: {error}"))
        })
}

pub(crate) fn save_idempotency_connection(
    connection: &Connection,
    key: &str,
    method: &str,
    request_hash: &str,
    value: &Value,
    now: DateTime<Utc>,
) -> SkeinResult<()> {
    let response_json = serde_json::to_string(value)
        .map_err(|error| SkeinError::internal(format!("serialize idempotent response: {error}")))?;
    let expires_at = now + chrono::Duration::hours(IDEMPOTENCY_TTL_HOURS);
    connection
        .execute(
            "INSERT INTO idempotency_records
                (key, method, request_hash, response_json, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(key) DO UPDATE SET
                method = excluded.method,
                request_hash = excluded.request_hash,
                response_json = excluded.response_json,
                created_at = excluded.created_at,
                expires_at = excluded.expires_at",
            params![
                key,
                method,
                request_hash,
                response_json,
                format_timestamp(now),
                format_timestamp(expires_at),
            ],
        )
        .map_err(|error| db_error("save idempotency record", error))?;
    Ok(())
}

pub(crate) fn insert_event_in_tx(
    transaction: &Transaction<'_>,
    topic: &str,
    resource_id: Option<&str>,
    request_id: Option<&RequestId>,
    payload: Value,
    at: DateTime<Utc>,
) -> SkeinResult<EventEnvelope> {
    let event_id = EventId::new();
    let payload_json = serde_json::to_string(&payload)
        .map_err(|error| SkeinError::internal(format!("serialize event payload: {error}")))?;
    let ts = format_timestamp(at);
    transaction
        .execute(
            "INSERT INTO event_log (event_id, ts, topic, resource_id, request_id, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                event_id.as_str(),
                ts,
                topic,
                resource_id,
                request_id.map(RequestId::as_str),
                payload_json,
            ],
        )
        .map_err(|error| db_error("append event", error))?;
    Ok(EventEnvelope {
        seq: transaction.last_insert_rowid() as u64,
        id: event_id,
        ts: at,
        topic: topic.to_owned(),
        resource_id: resource_id.map(str::to_owned),
        request_id: request_id.cloned(),
        payload,
        ephemeral: false,
    })
}

pub(crate) fn insert_audit_in_tx(
    transaction: &Transaction<'_>,
    entry: &AuditEntry,
) -> SkeinResult<()> {
    let details_json = entry
        .details
        .as_ref()
        .map(|value| serde_json::to_string(&skein_core::redaction::redact_json(value)))
        .transpose()
        .map_err(|error| SkeinError::internal(format!("serialize audit details: {error}")))?;
    transaction
        .execute(
            "INSERT INTO audit_log
                (id, ts, request_id, actor, method, resource_type, resource_id,
                 outcome, error_code, idempotency_key, details_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                entry.id.as_str(),
                format_timestamp(entry.ts),
                entry.request_id.as_ref().map(RequestId::as_str),
                entry.actor,
                entry.method,
                entry.resource_type,
                entry.resource_id,
                entry.outcome.as_str(),
                entry.error_code.map(ErrorCode::as_str),
                entry.idempotency_key,
                details_json,
            ],
        )
        .map_err(|error| db_error("record audit entry", error))?;
    Ok(())
}

pub(crate) fn success_audit(
    meta: &skein_core::MutationMeta,
    resource_type: &str,
    resource_id: &str,
    outcome: AuditOutcome,
) -> AuditEntry {
    AuditEntry {
        id: AuditId::new(),
        ts: meta.at,
        request_id: Some(meta.request_id.clone()),
        actor: meta.actor.clone(),
        method: meta.method.clone(),
        resource_type: Some(resource_type.to_owned()),
        resource_id: Some(resource_id.to_owned()),
        outcome,
        error_code: None,
        idempotency_key: meta.idempotency_key.clone(),
        details: None,
    }
}

pub(crate) fn format_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn parse_timestamp(field: &str, value: &str) -> SkeinResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|error| SkeinError::internal(format!("invalid stored {field}: {error}")))
}

pub(crate) fn parse_optional_timestamp(
    field: &str,
    value: Option<String>,
) -> SkeinResult<Option<DateTime<Utc>>> {
    value.map(|raw| parse_timestamp(field, &raw)).transpose()
}

pub(crate) fn parse_json_column<T: serde::de::DeserializeOwned>(
    field: &str,
    value: Option<String>,
) -> SkeinResult<Option<T>> {
    value
        .map(|raw| {
            serde_json::from_str(&raw)
                .map_err(|error| SkeinError::internal(format!("invalid stored {field}: {error}")))
        })
        .transpose()
}

pub(crate) fn serialize_json<T: serde::Serialize>(context: &str, value: &T) -> SkeinResult<String> {
    serde_json::to_string(value)
        .map_err(|error| SkeinError::internal(format!("failed to serialize {context}: {error}")))
}

pub(crate) fn is_constraint_message(error: &rusqlite::Error, needle: &str) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(db_error, Some(message)) => {
            db_error.code == rusqlite::ErrorCode::ConstraintViolation && message.contains(needle)
        }
        _ => false,
    }
}

impl HealthRepository for SqliteStore {
    fn schema_version(&self) -> SkeinResult<u32> {
        let connection = self.lock_connection()?;
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .map_err(|error| db_error("read schema version", error))
    }

    fn event_seq(&self) -> SkeinResult<u64> {
        let connection = self.lock_connection()?;
        connection
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM event_log", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|value| value as u64)
            .map_err(|error| db_error("read latest event sequence", error))
    }

    fn count_running_operations(&self) -> SkeinResult<u32> {
        let connection = self.lock_connection()?;
        connection
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE status IN ('queued', 'running')",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|error| db_error("count running operations", error))
    }
}

impl AuditRepository for SqliteStore {
    fn record_audit(&self, entry: AuditEntry) -> SkeinResult<()> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction()
            .map_err(|error| db_error("begin audit transaction", error))?;
        insert_audit_in_tx(&transaction, &entry)?;
        transaction
            .commit()
            .map_err(|error| db_error("commit audit entry", error))
    }
}
