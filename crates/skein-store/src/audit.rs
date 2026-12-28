//! Redacted audit query API with deterministic filtering and pagination.

use rusqlite::{Row, params_from_iter, types::Value as SqlValue};
use serde_json::Value;
use skein_core::redaction::redact_json;
use skein_types::{
    AuditId, AuditList, AuditOutcome, AuditQuery, AuditRecord, ErrorCode, RequestId, SkeinError,
    SkeinResult, version::MAX_AUDIT_QUERY_LIMIT,
};

use crate::sqlite::{SqliteStore, parse_timestamp};

impl SqliteStore {
    pub fn list_audit(&self, query: &AuditQuery) -> SkeinResult<AuditList> {
        validate_audit_query(query)?;
        let connection = self.lock_connection()?;
        let mut conditions: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();

        if let Some(method) = &query.method {
            conditions.push("method = ?".to_owned());
            sql_params.push(SqlValue::Text(method.clone()));
        }
        if let Some(resource_type) = &query.resource_type {
            conditions.push("resource_type = ?".to_owned());
            sql_params.push(SqlValue::Text(resource_type.clone()));
        }
        if let Some(resource_id) = &query.resource_id {
            conditions.push("resource_id = ?".to_owned());
            sql_params.push(SqlValue::Text(resource_id.clone()));
        }
        if let Some(outcome) = query.outcome {
            conditions.push("outcome = ?".to_owned());
            sql_params.push(SqlValue::Text(outcome.as_str().to_owned()));
        }
        if let Some(actor) = &query.actor {
            conditions.push("actor = ?".to_owned());
            sql_params.push(SqlValue::Text(actor.clone()));
        }
        if let Some(request_id) = &query.request_id {
            conditions.push("request_id = ?".to_owned());
            sql_params.push(SqlValue::Text(request_id.to_string()));
        }
        if let Some(since) = query.since {
            conditions.push("ts >= ?".to_owned());
            sql_params.push(SqlValue::Text(crate::sqlite::format_timestamp(since)));
        }
        if let Some(until) = query.until {
            conditions.push("ts <= ?".to_owned());
            sql_params.push(SqlValue::Text(crate::sqlite::format_timestamp(until)));
        }
        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let total: i64 = connection
            .query_row(
                &format!("SELECT COUNT(*) FROM audit_log{where_clause}"),
                params_from_iter(sql_params.iter()),
                |row| row.get(0),
            )
            .map_err(|error| SkeinError::internal(format!("count audit entries: {error}")))?;
        let sql = format!(
            "SELECT id, ts, request_id, actor, method, resource_type, resource_id,
                    outcome, error_code, idempotency_key, details_json
             FROM audit_log{where_clause}
             ORDER BY ts DESC, id DESC
             LIMIT ? OFFSET ?"
        );
        sql_params.push(SqlValue::Integer(i64::from(query.limit)));
        sql_params.push(SqlValue::Integer(i64::from(query.offset)));
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| SkeinError::internal(format!("prepare audit list: {error}")))?;
        let rows = statement
            .query_map(params_from_iter(sql_params.iter()), decode_audit_row)
            .map_err(|error| SkeinError::internal(format!("query audit list: {error}")))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(
                row.map_err(|error| SkeinError::internal(format!("read audit row: {error}")))?,
            );
        }
        Ok(AuditList {
            items,
            total: total.max(0) as u32,
            limit: query.limit,
            offset: query.offset,
        })
    }
}

fn validate_audit_query(query: &AuditQuery) -> SkeinResult<()> {
    if query.limit == 0 || query.limit > MAX_AUDIT_QUERY_LIMIT {
        return Err(SkeinError::validation(format!(
            "limit must be between 1 and {MAX_AUDIT_QUERY_LIMIT}"
        )));
    }
    if query.offset > 1_000_000 {
        return Err(SkeinError::validation("offset must not exceed 1000000"));
    }
    if let (Some(since), Some(until)) = (query.since, query.until)
        && since > until
    {
        return Err(SkeinError::validation(
            "since must be earlier than or equal to until",
        ));
    }
    Ok(())
}

fn decode_audit_row(row: &Row<'_>) -> rusqlite::Result<AuditRecord> {
    let id_raw: String = row.get(0)?;
    let ts_raw: String = row.get(1)?;
    let request_id_raw: Option<String> = row.get(2)?;
    let outcome_raw: String = row.get(7)?;
    let error_code_raw: Option<String> = row.get(8)?;
    let details_raw: Option<String> = row.get(10)?;

    let id = AuditId::parse(&id_raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let ts = parse_timestamp("audit ts", &ts_raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(error.message)),
        )
    })?;
    let request_id = request_id_raw
        .map(|raw| {
            RequestId::parse(&raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()?;
    let outcome = AuditOutcome::parse(&outcome_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(format!(
                "unknown audit outcome {outcome_raw}"
            ))),
        )
    })?;
    let error_code = error_code_raw
        .map(|raw| {
            ErrorCode::parse(&raw).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    8,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::other(format!(
                        "unknown audit error code {raw}"
                    ))),
                )
            })
        })
        .transpose()?;
    let details = details_raw
        .map(|raw| {
            serde_json::from_str::<Value>(&raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    10,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()?
        .map(|value| redact_json(&value));
    Ok(AuditRecord {
        id,
        ts,
        request_id,
        actor: row.get(3)?,
        method: row.get(4)?,
        resource_type: row.get(5)?,
        resource_id: row.get(6)?,
        outcome,
        error_code,
        idempotency_key: row.get(9)?,
        details,
    })
}
