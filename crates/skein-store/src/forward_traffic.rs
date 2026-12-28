//! Durable forward traffic history samples and their retention policy.

use chrono::{Duration as ChronoDuration, Utc};
use rusqlite::{TransactionBehavior, params, params_from_iter, types::Value as SqlValue};
use skein_core::settings::{definition, keys as setting_keys};
use skein_types::{
    ForwardId, ForwardStats, ForwardTrafficHistory, ForwardTrafficHistoryParams,
    ForwardTrafficRetention, ForwardTrafficSample, NodeId, PathKind, ServiceId, SkeinError,
    SkeinResult,
    version::{
        DEFAULT_FORWARD_TRAFFIC_QUERY_LIMIT, DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS,
        DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_ROWS, DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
        MAX_FORWARD_TRAFFIC_QUERY_LIMIT,
    },
};

use crate::sqlite::{SqliteStore, format_timestamp, parse_timestamp};

impl SqliteStore {
    pub fn insert_forward_traffic_sample(&self, sample: &ForwardTrafficSample) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute(
                "INSERT INTO forward_traffic_samples
                    (forward_id, service_id, node_id, sampled_at, path, connections_active,
                     connections_total, connections_rejected, bytes_sent, bytes_received,
                     datagrams_sent, datagrams_received, last_connect_latency_ms, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    sample.forward_id.as_str(),
                    sample.service_id.as_str(),
                    sample.node_id.as_str(),
                    format_timestamp(sample.sampled_at),
                    sample.path.map(PathKind::as_str),
                    i64::from(sample.stats.connections_active),
                    sample.stats.connections_total.min(i64::MAX as u64) as i64,
                    sample.stats.connections_rejected.min(i64::MAX as u64) as i64,
                    sample.stats.bytes_sent.min(i64::MAX as u64) as i64,
                    sample.stats.bytes_received.min(i64::MAX as u64) as i64,
                    sample.stats.datagrams_sent.min(i64::MAX as u64) as i64,
                    sample.stats.datagrams_received.min(i64::MAX as u64) as i64,
                    sample.stats.last_connect_latency_ms,
                    sample.stats.last_error.as_deref(),
                ],
            )
            .map_err(|error| {
                SkeinError::internal(format!("insert forward traffic sample: {error}"))
            })?;
        Ok(())
    }

    pub fn list_forward_traffic_samples(
        &self,
        params: &ForwardTrafficHistoryParams,
    ) -> SkeinResult<ForwardTrafficHistory> {
        let limit = params.limit.unwrap_or(DEFAULT_FORWARD_TRAFFIC_QUERY_LIMIT);
        if limit == 0 || limit > MAX_FORWARD_TRAFFIC_QUERY_LIMIT {
            return Err(SkeinError::validation(format!(
                "forward traffic history limit must be between 1 and {MAX_FORWARD_TRAFFIC_QUERY_LIMIT}"
            )));
        }
        if let (Some(since), Some(until)) = (params.since, params.until)
            && since > until
        {
            return Err(SkeinError::validation(
                "forward traffic history `since` must not be after `until`",
            ));
        }
        let retention = self.forward_traffic_retention()?;
        let mut sql = String::from(
            "SELECT forward_id, service_id, node_id, sampled_at, path, connections_active,
                    connections_total, connections_rejected, bytes_sent, bytes_received,
                    datagrams_sent, datagrams_received, last_connect_latency_ms, last_error
             FROM forward_traffic_samples WHERE 1 = 1",
        );
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(forward_id) = &params.forward_id {
            values.push(SqlValue::Text(forward_id.as_str().to_owned()));
            sql.push_str(&format!(" AND forward_id = ?{}", values.len()));
        }
        if let Some(since) = params.since {
            values.push(SqlValue::Text(format_timestamp(since)));
            sql.push_str(&format!(" AND sampled_at >= ?{}", values.len()));
        }
        if let Some(until) = params.until {
            values.push(SqlValue::Text(format_timestamp(until)));
            sql.push_str(&format!(" AND sampled_at <= ?{}", values.len()));
        }
        values.push(SqlValue::Integer(i64::from(limit) + 1));
        sql.push_str(&format!(
            " ORDER BY sampled_at DESC, id DESC LIMIT ?{}",
            values.len()
        ));
        let connection = self.lock_connection()?;
        let mut statement = connection.prepare(&sql).map_err(|error| {
            SkeinError::internal(format!("prepare forward traffic query: {error}"))
        })?;
        let rows = statement
            .query_map(params_from_iter(values.iter()), decode_row)
            .map_err(|error| SkeinError::internal(format!("query forward traffic: {error}")))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|error| {
                SkeinError::internal(format!("read forward traffic sample: {error}"))
            })?);
        }
        let truncated = items.len() > limit as usize;
        items.truncate(limit as usize);
        items.reverse();
        Ok(ForwardTrafficHistory {
            forward_id: params.forward_id.clone(),
            items,
            retention,
            truncated,
        })
    }

    pub fn prune_forward_traffic(&self) -> SkeinResult<u64> {
        let retention = self.forward_traffic_retention()?;
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| {
                SkeinError::internal(format!("begin forward traffic prune: {error}"))
            })?;
        let mut deleted = 0_u64;
        if retention.max_age_hours > 0 {
            let cutoff = format_timestamp(
                Utc::now() - ChronoDuration::hours(i64::from(retention.max_age_hours)),
            );
            deleted += transaction
                .execute(
                    "DELETE FROM forward_traffic_samples WHERE sampled_at < ?1",
                    params![cutoff],
                )
                .map_err(|error| {
                    SkeinError::internal(format!("prune old forward traffic samples: {error}"))
                })? as u64;
        }
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM forward_traffic_samples", [], |row| {
                row.get(0)
            })
            .map_err(|error| {
                SkeinError::internal(format!("count forward traffic samples for prune: {error}"))
            })?;
        let excess = count.saturating_sub(i64::from(retention.max_rows));
        if excess > 0 {
            deleted += transaction
                .execute(
                    "DELETE FROM forward_traffic_samples WHERE id IN (
                        SELECT id FROM forward_traffic_samples
                        ORDER BY sampled_at ASC, id ASC LIMIT ?1
                     )",
                    params![excess],
                )
                .map_err(|error| {
                    SkeinError::internal(format!("prune excess forward traffic samples: {error}"))
                })? as u64;
        }
        transaction.commit().map_err(|error| {
            SkeinError::internal(format!("commit forward traffic prune: {error}"))
        })?;
        Ok(deleted)
    }

    pub fn forward_traffic_sample_count(&self) -> SkeinResult<u64> {
        let connection = self.lock_connection()?;
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM forward_traffic_samples", [], |row| {
                row.get(0)
            })
            .map_err(|error| {
                SkeinError::internal(format!("count forward traffic samples: {error}"))
            })?;
        Ok(count.max(0) as u64)
    }

    fn forward_traffic_retention(&self) -> SkeinResult<ForwardTrafficRetention> {
        let max_rows = self.setting_u32(
            setting_keys::FORWARD_TRAFFIC_RETENTION_MAX_ROWS,
            DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_ROWS,
        )?;
        let max_age_hours = self.setting_u32(
            setting_keys::FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS,
            DEFAULT_FORWARD_TRAFFIC_RETENTION_MAX_AGE_HOURS,
        )?;
        let sample_interval_s = self.setting_u32(
            setting_keys::FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
            DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
        )?;
        Ok(ForwardTrafficRetention {
            max_rows,
            max_age_hours,
            sample_interval_s,
        })
    }

    fn setting_u32(&self, key: &str, default: u32) -> SkeinResult<u32> {
        let fallback = definition(key)
            .and_then(|definition| definition.default_value.as_u64())
            .map(|value| value.min(u64::from(u32::MAX)) as u32)
            .unwrap_or(default);
        Ok(self
            .read_setting(key)?
            .and_then(|value| value.as_u64())
            .map(|value| value.min(u64::from(u32::MAX)) as u32)
            .unwrap_or(fallback))
    }
}

fn decode_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ForwardTrafficSample> {
    let forward_raw: String = row.get(0)?;
    let service_raw: String = row.get(1)?;
    let node_raw: String = row.get(2)?;
    let sampled_raw: String = row.get(3)?;
    let path_raw: Option<String> = row.get(4)?;
    let decode_error = |context: &str, error: String| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{context}: {error}"),
            )),
        )
    };
    let forward_id = ForwardId::parse(&forward_raw)
        .map_err(|error| decode_error("corrupt forward traffic forward_id", error.to_string()))?;
    let service_id = ServiceId::parse(&service_raw)
        .map_err(|error| decode_error("corrupt forward traffic service_id", error.to_string()))?;
    let node_id = NodeId::parse(&node_raw)
        .map_err(|error| decode_error("corrupt forward traffic node_id", error.to_string()))?;
    let sampled_at = parse_timestamp("forward traffic sampled_at", &sampled_raw)
        .map_err(|error| decode_error("corrupt forward traffic sampled_at", error.message))?;
    let path = match path_raw {
        Some(raw) => Some(
            PathKind::parse(&raw)
                .ok_or_else(|| decode_error("corrupt forward traffic path", raw))?,
        ),
        None => None,
    };
    let stats = ForwardStats {
        connections_active: row.get::<_, i64>(5)?.max(0) as u32,
        connections_total: row.get::<_, i64>(6)?.max(0) as u64,
        connections_rejected: row.get::<_, i64>(7)?.max(0) as u64,
        bytes_sent: row.get::<_, i64>(8)?.max(0) as u64,
        bytes_received: row.get::<_, i64>(9)?.max(0) as u64,
        datagrams_sent: row.get::<_, i64>(10)?.max(0) as u64,
        datagrams_received: row.get::<_, i64>(11)?.max(0) as u64,
        last_connect_latency_ms: row.get(12)?,
        last_error: row.get(13)?,
        updated_at: sampled_at,
    };
    Ok(ForwardTrafficSample {
        forward_id,
        service_id,
        node_id,
        path,
        stats,
        sampled_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_core::MutationMeta;
    use skein_types::{RequestId, settings::SettingsSetParams};

    fn sample(
        forward: &ForwardId,
        service: &ServiceId,
        node: &NodeId,
        at: chrono::DateTime<Utc>,
        bytes_sent: u64,
        path: PathKind,
    ) -> ForwardTrafficSample {
        ForwardTrafficSample {
            forward_id: forward.clone(),
            service_id: service.clone(),
            node_id: node.clone(),
            path: Some(path),
            stats: ForwardStats {
                connections_active: 1,
                connections_total: 3,
                connections_rejected: 0,
                bytes_sent,
                bytes_received: bytes_sent / 2,
                datagrams_sent: 0,
                datagrams_received: 0,
                last_connect_latency_ms: Some(1.5),
                last_error: None,
                updated_at: at,
            },
            sampled_at: at,
        }
    }

    #[test]
    fn stores_filters_and_orders_forward_traffic_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&dir.path().join("hist.sqlite")).unwrap();
        let forward_a = ForwardId::new();
        let forward_b = ForwardId::new();
        let service = ServiceId::new();
        let node = NodeId::new();
        let base = Utc::now() - ChronoDuration::minutes(10);
        for index in 0..5 {
            store
                .insert_forward_traffic_sample(&sample(
                    &forward_a,
                    &service,
                    &node,
                    base + ChronoDuration::seconds(index * 10),
                    index as u64 * 100,
                    PathKind::Direct,
                ))
                .unwrap();
        }
        store
            .insert_forward_traffic_sample(&sample(
                &forward_b,
                &service,
                &node,
                base + ChronoDuration::seconds(100),
                999,
                PathKind::Relayed,
            ))
            .unwrap();

        let history = store
            .list_forward_traffic_samples(&ForwardTrafficHistoryParams {
                forward_id: Some(forward_a.clone()),
                limit: Some(3),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(history.items.len(), 3);
        assert!(history.truncated);
        assert_eq!(history.items[0].stats.bytes_sent, 200);
        assert_eq!(history.items[2].stats.bytes_sent, 400);
        assert_eq!(history.items[0].path, Some(PathKind::Direct));
        assert_eq!(
            history.retention.sample_interval_s,
            DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S
        );

        let windowed = store
            .list_forward_traffic_samples(&ForwardTrafficHistoryParams {
                forward_id: None,
                since: Some(base + ChronoDuration::seconds(20)),
                until: Some(base + ChronoDuration::seconds(100)),
                limit: None,
            })
            .unwrap();
        assert_eq!(windowed.items.len(), 4);
        assert_eq!(windowed.items.last().unwrap().forward_id, forward_b);
        assert!(
            store
                .list_forward_traffic_samples(&ForwardTrafficHistoryParams {
                    since: Some(base + ChronoDuration::seconds(50)),
                    until: Some(base),
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            store
                .list_forward_traffic_samples(&ForwardTrafficHistoryParams {
                    limit: Some(0),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(store.forward_traffic_sample_count().unwrap(), 6);
    }

    #[test]
    fn prunes_forward_traffic_by_age_and_row_limit() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&dir.path().join("prune.sqlite")).unwrap();
        let forward = ForwardId::new();
        let service = ServiceId::new();
        let node = NodeId::new();
        store
            .set_setting(
                "settings.set",
                &SettingsSetParams {
                    key: setting_keys::FORWARD_TRAFFIC_RETENTION_MAX_ROWS.to_owned(),
                    value: serde_json::json!(100),
                },
                &MutationMeta {
                    method: "settings.set".to_owned(),
                    request_id: RequestId::new(),
                    actor: "test".to_owned(),
                    idempotency_key: None,
                    request_hash: "hash".to_owned(),
                    at: Utc::now(),
                },
            )
            .unwrap();
        store
            .insert_forward_traffic_sample(&sample(
                &forward,
                &service,
                &node,
                Utc::now() - ChronoDuration::days(30),
                1,
                PathKind::Direct,
            ))
            .unwrap();
        let now = Utc::now();
        for index in 0..105 {
            store
                .insert_forward_traffic_sample(&sample(
                    &forward,
                    &service,
                    &node,
                    now - ChronoDuration::seconds(105 - index),
                    index as u64,
                    PathKind::Direct,
                ))
                .unwrap();
        }
        let deleted = store.prune_forward_traffic().unwrap();
        assert_eq!(deleted, 6);
        assert_eq!(store.forward_traffic_sample_count().unwrap(), 100);
    }
}
