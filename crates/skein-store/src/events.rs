//! Durable event replay, retention pruning, and cursor-gap detection.

use chrono::{Duration, Utc};
use rusqlite::{TransactionBehavior, params, params_from_iter, types::Value as SqlValue};
use serde_json::Value;
use skein_core::settings::{definition, keys as setting_keys};
use skein_types::{
    ErrorCode, EventEnvelope, EventId, EventReplayResult, RequestId, SkeinError, SkeinResult,
    version::{DEFAULT_EVENT_REPLAY_LIMIT, MAX_EVENT_REPLAY_LIMIT},
};

use crate::sqlite::{SqliteStore, format_timestamp, parse_timestamp};

impl SqliteStore {
    pub fn replay_events(
        &self,
        after_seq: u64,
        topics: &[String],
        limit: Option<u32>,
    ) -> SkeinResult<EventReplayResult> {
        let limit = limit.unwrap_or(DEFAULT_EVENT_REPLAY_LIMIT);
        if limit == 0 || limit > MAX_EVENT_REPLAY_LIMIT {
            return Err(SkeinError::validation(format!(
                "limit must be between 1 and {MAX_EVENT_REPLAY_LIMIT}"
            )));
        }
        validate_topic_patterns(topics)?;

        let connection = self.lock_connection()?;
        let (latest_seq, oldest_seq): (i64, Option<i64>) = connection
            .query_row(
                "SELECT COALESCE(MAX(seq), 0), MIN(seq) FROM event_log",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|error| SkeinError::internal(format!("read event bounds: {error}")))?;
        let latest_seq = latest_seq.max(0) as u64;
        let oldest_available_seq = oldest_seq
            .filter(|value| *value > 0)
            .map(|value| value as u64);

        let mut conditions = vec!["seq > ?".to_owned()];
        let mut sql_params = vec![SqlValue::Integer(
            i64::try_from(after_seq).unwrap_or(i64::MAX),
        )];
        if !topics.is_empty() {
            let mut topic_clauses = Vec::with_capacity(topics.len());
            for pattern in topics {
                if let Some(prefix) = pattern.strip_suffix('*') {
                    topic_clauses.push("topic LIKE ? ESCAPE '\\'".to_owned());
                    sql_params.push(SqlValue::Text(format!("{}%", escape_like(prefix))));
                } else {
                    topic_clauses.push("topic = ?".to_owned());
                    sql_params.push(SqlValue::Text(pattern.clone()));
                }
            }
            conditions.push(format!("({})", topic_clauses.join(" OR ")));
        }
        sql_params.push(SqlValue::Integer(i64::from(limit) + 1));
        let sql = format!(
            "SELECT seq, event_id, ts, topic, resource_id, request_id, payload_json
             FROM event_log
             WHERE {}
             ORDER BY seq ASC
             LIMIT ?",
            conditions.join(" AND ")
        );
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| SkeinError::internal(format!("prepare event replay: {error}")))?;
        let rows = statement
            .query_map(params_from_iter(sql_params.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query event replay: {error}")))?;

        let mut events = Vec::new();
        for row in rows {
            let (seq, event_id, ts, topic, resource_id, request_id, payload_json) =
                row.map_err(|error| SkeinError::internal(format!("read replay row: {error}")))?;
            let event_id = EventId::parse(&event_id)
                .map_err(|error| SkeinError::internal(format!("corrupt event id: {error}")))?;
            let request_id = request_id
                .map(|raw| {
                    RequestId::parse(&raw).map_err(|error| {
                        SkeinError::internal(format!("corrupt event request id: {error}"))
                    })
                })
                .transpose()?;
            let payload: Value = serde_json::from_str(&payload_json)
                .map_err(|error| SkeinError::internal(format!("corrupt event payload: {error}")))?;
            events.push(EventEnvelope {
                seq: seq.max(0) as u64,
                id: event_id,
                ts: parse_timestamp("event ts", &ts)?,
                topic,
                resource_id,
                request_id,
                payload,
                ephemeral: false,
            });
        }
        let has_more = events.len() > limit as usize;
        if has_more {
            events.truncate(limit as usize);
        }
        let next_after_seq = events
            .last()
            .map(|event| event.seq)
            .unwrap_or_else(|| after_seq.min(latest_seq));
        let resync_required = if latest_seq == 0 {
            after_seq > 0
        } else if after_seq > latest_seq {
            true
        } else if let Some(oldest) = oldest_available_seq {
            after_seq.saturating_add(1) < oldest
        } else {
            false
        };

        Ok(EventReplayResult {
            events,
            requested_after_seq: after_seq,
            latest_seq,
            oldest_available_seq,
            next_after_seq,
            has_more,
            resync_required,
        })
    }

    pub fn prune_events(&self) -> SkeinResult<u64> {
        let max_rows = self.setting_u64(
            setting_keys::EVENTS_RETENTION_MAX_ROWS,
            definition(setting_keys::EVENTS_RETENTION_MAX_ROWS)
                .and_then(|def| def.default_value.as_u64())
                .unwrap_or(10_000),
        )?;
        let max_age_hours = self.setting_u64(
            setting_keys::EVENTS_RETENTION_MAX_AGE_HOURS,
            definition(setting_keys::EVENTS_RETENTION_MAX_AGE_HOURS)
                .and_then(|def| def.default_value.as_u64())
                .unwrap_or(168),
        )?;
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin event prune: {error}")))?;
        let mut deleted = 0_u64;
        if max_age_hours > 0 {
            let cutoff = format_timestamp(
                Utc::now() - Duration::hours(i64::try_from(max_age_hours).unwrap_or(i64::MAX)),
            );
            deleted += transaction
                .execute("DELETE FROM event_log WHERE ts < ?1", params![cutoff])
                .map_err(|error| SkeinError::internal(format!("prune old events: {error}")))?
                as u64;
        }
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM event_log", [], |row| row.get(0))
            .map_err(|error| SkeinError::internal(format!("count events for prune: {error}")))?;
        let excess = count.saturating_sub(max_rows as i64);
        if excess > 0 {
            deleted += transaction
                .execute(
                    "DELETE FROM event_log WHERE seq IN (
                        SELECT seq FROM event_log ORDER BY seq ASC LIMIT ?1
                     )",
                    params![excess],
                )
                .map_err(|error| SkeinError::internal(format!("prune excess events: {error}")))?
                as u64;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit event prune: {error}")))?;
        Ok(deleted)
    }

    pub fn prune_audit(&self) -> SkeinResult<u64> {
        let max_rows = self.setting_u64(
            setting_keys::AUDIT_RETENTION_MAX_ROWS,
            definition(setting_keys::AUDIT_RETENTION_MAX_ROWS)
                .and_then(|def| def.default_value.as_u64())
                .unwrap_or(50_000),
        )?;
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin audit prune: {error}")))?;
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM audit_log", [], |row| row.get(0))
            .map_err(|error| SkeinError::internal(format!("count audit for prune: {error}")))?;
        let excess = count.saturating_sub(max_rows as i64);
        let deleted = if excess > 0 {
            transaction
                .execute(
                    "DELETE FROM audit_log WHERE id IN (
                        SELECT id FROM audit_log ORDER BY ts ASC, id ASC LIMIT ?1
                     )",
                    params![excess],
                )
                .map_err(|error| SkeinError::internal(format!("prune excess audit: {error}")))?
                as u64
        } else {
            0
        };
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit audit prune: {error}")))?;
        Ok(deleted)
    }

    pub fn event_bounds(&self) -> SkeinResult<(u64, Option<u64>, u64)> {
        let connection = self.lock_connection()?;
        let (latest, oldest, count): (i64, Option<i64>, i64) = connection
            .query_row(
                "SELECT COALESCE(MAX(seq), 0), MIN(seq), COUNT(*) FROM event_log",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|error| SkeinError::internal(format!("read event bounds: {error}")))?;
        let latest = latest.max(0) as u64;
        let oldest = oldest.filter(|value| *value > 0).map(|value| value as u64);
        Ok((latest, oldest, count.max(0) as u64))
    }

    fn setting_u64(&self, key: &str, default: u64) -> SkeinResult<u64> {
        Ok(self
            .read_setting(key)?
            .and_then(|value| value.as_u64())
            .unwrap_or(default))
    }
}

fn validate_topic_patterns(topics: &[String]) -> SkeinResult<()> {
    if topics.len() > 64 {
        return Err(SkeinError::validation(
            "topics supports at most 64 patterns",
        ));
    }
    for pattern in topics {
        let stars = pattern.chars().filter(|ch| *ch == '*').count();
        if pattern.is_empty()
            || pattern.len() > 128
            || pattern.chars().any(char::is_control)
            || stars > 1
            || (stars == 1 && !pattern.ends_with('*'))
        {
            return Err(SkeinError::validation(format!(
                "invalid topic pattern `{pattern}`; only a single trailing `*` is supported"
            ))
            .with_details(serde_json::json!({ "code": ErrorCode::ValidationFailed.as_str() })));
        }
    }
    Ok(())
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
