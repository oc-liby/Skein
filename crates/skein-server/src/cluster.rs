//! Weak-state sharing across coordination/relay instances and region-aware
//! relay selection.
//!
//! Strong consistency is deliberately not required for presence, relay
//! directory load, or pending relay pairs:
//!
//! * relay tickets are self-verifying Ed25519 tokens;
//! * nodes reconnect to any healthy coordination endpoint and resynchronize
//!   state with `peer.sync`;
//! * VIP allocations, enrollment tokens, node records, and monthly usage live
//!   in durable SQLite tables shared by every instance using the same data dir.
//!
//! The backend is abstracted behind [`WeakState`] so deployments can replace
//! the shared SQLite implementation with an external store without touching
//! the coordination protocol.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skein_network::rate_limit::rate_limited;
use skein_types::{
    ErrorCode, NetworkId, NodeId, NodeState, RelayTicketClaims, ServerRole, SkeinError, SkeinResult,
};

use crate::config::{RemoteRelayConfig, ServerConfig};
use crate::metrics::ServerMetrics;
use crate::store::{RelayUsage, ServerStore};

const STALE_INSTANCE_LIMIT: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub region: String,
    pub role: ServerRole,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordination_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub canary: bool,
    pub canary_traffic_percent: u8,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
    pub active_sessions: u32,
    pub started_at: DateTime<Utc>,
    pub last_heartbeat: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceRecord {
    pub node_id: NodeId,
    pub network_id: NetworkId,
    pub instance_id: String,
    pub node: NodeState,
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRelayRecord {
    pub claims: RelayTicketClaims,
    pub ticket: String,
    pub fallback_relay_urls: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayLoadRecord {
    pub relay_id: String,
    pub region: String,
    pub url: String,
    pub max_sessions: u32,
    pub weight: u32,
    pub priority: u32,
    pub active_sessions: u32,
    pub status: String,
    pub last_heartbeat: DateTime<Utc>,
}

/// Runtime status reported by a weak-state backend for health and metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeakStateStatus {
    pub backend: String,
    /// One of `external`, `memory_fallback`, `sqlite`, or `memory`.
    pub mode: String,
    pub healthy: bool,
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Pluggable weak-state contract shared by coordination and relay runtimes.
pub trait WeakState: Send + Sync {
    fn upsert_instance(&self, record: &InstanceRecord) -> SkeinResult<()>;
    fn remove_instance(&self, instance_id: &str) -> SkeinResult<()>;
    fn list_instances(&self, now: DateTime<Utc>, ttl: Duration)
    -> SkeinResult<Vec<InstanceRecord>>;

    fn set_node_presence(&self, record: &PresenceRecord) -> SkeinResult<()>;
    fn remove_node_presence(&self, node_id: &NodeId) -> SkeinResult<()>;
    fn get_node_presence(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Option<PresenceRecord>>;
    fn list_node_presence(
        &self,
        network_id: &NetworkId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<PresenceRecord>>;

    fn save_pending_relay(&self, record: &PendingRelayRecord) -> SkeinResult<()>;
    fn list_pending_relays(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
    ) -> SkeinResult<Vec<PendingRelayRecord>>;
    fn remove_pending_relay(&self, relay_session_id: &str) -> SkeinResult<()>;

    fn upsert_relay_load(&self, record: &RelayLoadRecord) -> SkeinResult<()>;
    fn remove_relay_load(&self, relay_id: &str) -> SkeinResult<()>;
    fn list_relay_loads(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<RelayLoadRecord>>;

    /// Adds bytes to a node's UTC calendar-month relay usage bucket.
    fn add_node_usage(
        &self,
        node_id: &NodeId,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()>;

    /// Reads a node's UTC calendar-month relay usage bucket.
    fn get_node_usage(&self, node_id: &NodeId, period: &str) -> SkeinResult<RelayUsage>;

    fn prune(&self, now: DateTime<Utc>, presence_ttl: Duration) -> SkeinResult<()>;

    fn status(&self) -> WeakStateStatus {
        WeakStateStatus {
            backend: "unknown".to_owned(),
            mode: "unknown".to_owned(),
            healthy: true,
            degraded: false,
            last_error: None,
        }
    }
}

pub fn open_weak_state(
    config: &ServerConfig,
    store: Arc<ServerStore>,
    metrics: Arc<ServerMetrics>,
) -> SkeinResult<Arc<dyn WeakState>> {
    match config.shared_state.backend.as_str() {
        "memory" => Ok(Arc::new(MemoryWeakState::default())),
        "redis" | "etcd" => crate::shared_state::open_external_weak_state(config, store, metrics),
        _ => Ok(Arc::new(SqliteWeakState { store })),
    }
}

pub struct SqliteWeakState {
    store: Arc<ServerStore>,
}

impl WeakState for SqliteWeakState {
    fn status(&self) -> WeakStateStatus {
        WeakStateStatus {
            backend: "sqlite".to_owned(),
            mode: "sqlite".to_owned(),
            healthy: true,
            degraded: false,
            last_error: None,
        }
    }

    fn upsert_instance(&self, record: &InstanceRecord) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "INSERT INTO server_instances
                    (instance_id, region, role, version, coordination_url, relay_url, canary,
                     canary_traffic_percent, status, max_sessions, active_sessions, started_at,
                     last_heartbeat)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(instance_id) DO UPDATE SET
                    region = excluded.region,
                    role = excluded.role,
                    version = excluded.version,
                    coordination_url = excluded.coordination_url,
                    relay_url = excluded.relay_url,
                    canary = excluded.canary,
                    canary_traffic_percent = excluded.canary_traffic_percent,
                    status = excluded.status,
                    max_sessions = excluded.max_sessions,
                    active_sessions = excluded.active_sessions,
                    started_at = excluded.started_at,
                    last_heartbeat = excluded.last_heartbeat",
                params![
                    record.instance_id,
                    record.region,
                    role_to_str(record.role),
                    record.version,
                    record.coordination_url,
                    record.relay_url,
                    i64::from(record.canary),
                    i64::from(record.canary_traffic_percent),
                    record.status,
                    record.max_sessions.map(i64::from),
                    i64::from(record.active_sessions),
                    record.started_at.to_rfc3339(),
                    record.last_heartbeat.to_rfc3339(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("upsert server instance: {error}")))?;
        Ok(())
    }

    fn remove_instance(&self, instance_id: &str) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "DELETE FROM server_instances WHERE instance_id = ?1",
                params![instance_id],
            )
            .map_err(|error| SkeinError::internal(format!("remove server instance: {error}")))?;
        Ok(())
    }

    fn list_instances(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<InstanceRecord>> {
        let connection = self.store.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT instance_id, region, role, version, coordination_url, relay_url, canary,
                        canary_traffic_percent, status, max_sessions, active_sessions, started_at,
                        last_heartbeat
                 FROM server_instances ORDER BY instance_id ASC",
            )
            .map_err(|error| SkeinError::internal(format!("prepare instance list: {error}")))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query instance list: {error}")))?;
        let mut instances = Vec::new();
        for row in rows {
            let row =
                row.map_err(|error| SkeinError::internal(format!("read instance: {error}")))?;
            let last_heartbeat = parse_timestamp(&row.12)?;
            if now.signed_duration_since(last_heartbeat)
                > chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15))
            {
                continue;
            }
            instances.push(InstanceRecord {
                instance_id: row.0,
                region: row.1,
                role: parse_role(&row.2)?,
                version: row.3,
                coordination_url: row.4,
                relay_url: row.5,
                canary: row.6 != 0,
                canary_traffic_percent: row.7.clamp(0, 100) as u8,
                status: row.8,
                max_sessions: row.9.and_then(|value| u32::try_from(value).ok()),
                active_sessions: row.10.max(0) as u32,
                started_at: parse_timestamp(&row.11)?,
                last_heartbeat,
            });
            if instances.len() >= STALE_INSTANCE_LIMIT {
                break;
            }
        }
        Ok(instances)
    }

    fn set_node_presence(&self, record: &PresenceRecord) -> SkeinResult<()> {
        let state_json = serde_json::to_string(&record.node)
            .map_err(|error| SkeinError::internal(format!("serialize node presence: {error}")))?;
        let connection = self.store.lock()?;
        connection
            .execute(
                "INSERT INTO node_presence (node_id, network_id, instance_id, state_json, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                    network_id = excluded.network_id,
                    instance_id = excluded.instance_id,
                    state_json = excluded.state_json,
                    last_seen = excluded.last_seen",
                params![
                    record.node_id.as_str(),
                    record.network_id.as_str(),
                    record.instance_id,
                    state_json,
                    record.last_seen.to_rfc3339(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("store node presence: {error}")))?;
        Ok(())
    }

    fn remove_node_presence(&self, node_id: &NodeId) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "DELETE FROM node_presence WHERE node_id = ?1",
                params![node_id.as_str()],
            )
            .map_err(|error| SkeinError::internal(format!("remove node presence: {error}")))?;
        Ok(())
    }

    fn get_node_presence(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Option<PresenceRecord>> {
        let connection = self.store.lock()?;
        let row: Option<(String, String, String, String, String)> = connection
            .query_row(
                "SELECT node_id, network_id, instance_id, state_json, last_seen
                 FROM node_presence WHERE node_id = ?1",
                params![node_id.as_str()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("lookup node presence: {error}")))?;
        let Some((node_id_raw, network_id, instance_id, state_json, last_seen)) = row else {
            return Ok(None);
        };
        let last_seen = parse_timestamp(&last_seen)?;
        if now.signed_duration_since(last_seen)
            > chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15))
        {
            return Ok(None);
        }
        let node: NodeState = serde_json::from_str(&state_json)
            .map_err(|error| SkeinError::internal(format!("corrupt node presence: {error}")))?;
        Ok(Some(PresenceRecord {
            node_id: NodeId::parse(&node_id_raw)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            network_id: NetworkId::parse(&network_id)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            instance_id,
            node,
            last_seen,
        }))
    }

    fn list_node_presence(
        &self,
        network_id: &NetworkId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<PresenceRecord>> {
        let connection = self.store.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT node_id, network_id, instance_id, state_json, last_seen
                 FROM node_presence WHERE network_id = ?1 ORDER BY node_id ASC",
            )
            .map_err(|error| SkeinError::internal(format!("prepare presence list: {error}")))?;
        let rows = statement
            .query_map(params![network_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query presence list: {error}")))?;
        let mut records = Vec::new();
        for row in rows {
            let row =
                row.map_err(|error| SkeinError::internal(format!("read presence: {error}")))?;
            let last_seen = parse_timestamp(&row.4)?;
            if now.signed_duration_since(last_seen)
                > chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15))
            {
                continue;
            }
            let node: NodeState = serde_json::from_str(&row.3)
                .map_err(|error| SkeinError::internal(format!("corrupt node presence: {error}")))?;
            records.push(PresenceRecord {
                node_id: NodeId::parse(&row.0)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                network_id: NetworkId::parse(&row.1)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                instance_id: row.2,
                node,
                last_seen,
            });
        }
        Ok(records)
    }

    fn save_pending_relay(&self, record: &PendingRelayRecord) -> SkeinResult<()> {
        let claims_json = serde_json::to_string(&record.claims)
            .map_err(|error| SkeinError::internal(format!("serialize pending relay: {error}")))?;
        let fallback_json = serde_json::to_string(&record.fallback_relay_urls)
            .map_err(|error| SkeinError::internal(format!("serialize relay fallbacks: {error}")))?;
        let connection = self.store.lock()?;
        connection
            .execute(
                "INSERT INTO pending_relays
                    (relay_session_id, network_id, node_a, node_b, relay_id, ticket, claims_json,
                     fallback_json, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(relay_session_id) DO UPDATE SET
                    network_id = excluded.network_id,
                    node_a = excluded.node_a,
                    node_b = excluded.node_b,
                    relay_id = excluded.relay_id,
                    ticket = excluded.ticket,
                    claims_json = excluded.claims_json,
                    fallback_json = excluded.fallback_json,
                    expires_at = excluded.expires_at,
                    created_at = excluded.created_at",
                params![
                    record.claims.relay_session_id,
                    record.claims.network_id.as_str(),
                    record.claims.node_a.as_str(),
                    record.claims.node_b.as_str(),
                    record.claims.relay_id,
                    record.ticket,
                    claims_json,
                    fallback_json,
                    record.expires_at.to_rfc3339(),
                    record.created_at.to_rfc3339(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("store pending relay: {error}")))?;
        Ok(())
    }

    fn list_pending_relays(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
    ) -> SkeinResult<Vec<PendingRelayRecord>> {
        let connection = self.store.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT ticket, claims_json, fallback_json, expires_at, created_at
                 FROM pending_relays
                 WHERE node_a = ?1 OR node_b = ?1 ORDER BY created_at ASC",
            )
            .map_err(|error| {
                SkeinError::internal(format!("prepare pending relay list: {error}"))
            })?;
        let rows = statement
            .query_map(params![node_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query pending relays: {error}")))?;
        let mut records = Vec::new();
        for row in rows {
            let row =
                row.map_err(|error| SkeinError::internal(format!("read pending relay: {error}")))?;
            let expires_at = parse_timestamp(&row.3)?;
            if expires_at <= now {
                continue;
            }
            let claims: RelayTicketClaims = serde_json::from_str(&row.1)
                .map_err(|error| SkeinError::internal(format!("corrupt pending relay: {error}")))?;
            let fallback_relay_urls: Vec<String> = serde_json::from_str(&row.2).unwrap_or_default();
            records.push(PendingRelayRecord {
                claims,
                ticket: row.0,
                fallback_relay_urls,
                created_at: parse_timestamp(&row.4)?,
                expires_at,
            });
        }
        Ok(records)
    }

    fn remove_pending_relay(&self, relay_session_id: &str) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "DELETE FROM pending_relays WHERE relay_session_id = ?1",
                params![relay_session_id],
            )
            .map_err(|error| SkeinError::internal(format!("remove pending relay: {error}")))?;
        Ok(())
    }

    fn upsert_relay_load(&self, record: &RelayLoadRecord) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "INSERT INTO relay_load
                    (relay_id, region, url, max_sessions, weight, priority, active_sessions,
                     status, last_heartbeat)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(relay_id) DO UPDATE SET
                    region = excluded.region,
                    url = excluded.url,
                    max_sessions = excluded.max_sessions,
                    weight = excluded.weight,
                    priority = excluded.priority,
                    active_sessions = excluded.active_sessions,
                    status = excluded.status,
                    last_heartbeat = excluded.last_heartbeat",
                params![
                    record.relay_id,
                    record.region,
                    record.url,
                    i64::from(record.max_sessions),
                    i64::from(record.weight),
                    i64::from(record.priority),
                    i64::from(record.active_sessions),
                    record.status,
                    record.last_heartbeat.to_rfc3339(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("store relay load: {error}")))?;
        Ok(())
    }

    fn remove_relay_load(&self, relay_id: &str) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "DELETE FROM relay_load WHERE relay_id = ?1",
                params![relay_id],
            )
            .map_err(|error| SkeinError::internal(format!("remove relay load: {error}")))?;
        Ok(())
    }

    fn list_relay_loads(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<RelayLoadRecord>> {
        let connection = self.store.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT relay_id, region, url, max_sessions, weight, priority, active_sessions,
                        status, last_heartbeat
                 FROM relay_load ORDER BY relay_id ASC",
            )
            .map_err(|error| SkeinError::internal(format!("prepare relay load list: {error}")))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query relay loads: {error}")))?;
        let mut records = Vec::new();
        for row in rows {
            let row =
                row.map_err(|error| SkeinError::internal(format!("read relay load: {error}")))?;
            let last_heartbeat = parse_timestamp(&row.8)?;
            if now.signed_duration_since(last_heartbeat)
                > chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15))
            {
                continue;
            }
            records.push(RelayLoadRecord {
                relay_id: row.0,
                region: row.1,
                url: row.2,
                max_sessions: row.3.max(0) as u32,
                weight: row.4.max(0) as u32,
                priority: row.5.max(0) as u32,
                active_sessions: row.6.max(0) as u32,
                status: row.7,
                last_heartbeat,
            });
        }
        Ok(records)
    }

    fn add_node_usage(
        &self,
        node_id: &NodeId,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()> {
        self.store
            .add_period_usage(node_id, period, bytes_in, bytes_out)
    }

    fn get_node_usage(&self, node_id: &NodeId, period: &str) -> SkeinResult<RelayUsage> {
        self.store.get_period_usage(node_id, period)
    }

    fn prune(&self, now: DateTime<Utc>, presence_ttl: Duration) -> SkeinResult<()> {
        let connection = self.store.lock()?;
        connection
            .execute(
                "DELETE FROM pending_relays WHERE expires_at <= ?1",
                params![now.to_rfc3339()],
            )
            .map_err(|error| SkeinError::internal(format!("prune pending relays: {error}")))?;
        let cutoff =
            now - chrono::Duration::from_std(presence_ttl).unwrap_or(chrono::Duration::seconds(15));
        connection
            .execute(
                "DELETE FROM node_presence WHERE last_seen <= ?1",
                params![cutoff.to_rfc3339()],
            )
            .map_err(|error| SkeinError::internal(format!("prune node presence: {error}")))?;
        Ok(())
    }
}

#[derive(Default)]
struct MemoryState {
    instances: HashMap<String, InstanceRecord>,
    presence: HashMap<NodeId, PresenceRecord>,
    pending_relays: HashMap<String, PendingRelayRecord>,
    relay_loads: HashMap<String, RelayLoadRecord>,
    usage: HashMap<(NodeId, String), RelayUsage>,
}

#[derive(Default)]
pub struct MemoryWeakState {
    inner: Mutex<MemoryState>,
}

impl MemoryWeakState {
    fn lock(&self) -> SkeinResult<std::sync::MutexGuard<'_, MemoryState>> {
        self.inner
            .lock()
            .map_err(|_| SkeinError::internal("memory weak-state lock poisoned"))
    }
}

impl WeakState for MemoryWeakState {
    fn status(&self) -> WeakStateStatus {
        WeakStateStatus {
            backend: "memory".to_owned(),
            mode: "memory".to_owned(),
            healthy: true,
            degraded: false,
            last_error: None,
        }
    }

    fn upsert_instance(&self, record: &InstanceRecord) -> SkeinResult<()> {
        self.lock()?
            .instances
            .insert(record.instance_id.clone(), record.clone());
        Ok(())
    }

    fn remove_instance(&self, instance_id: &str) -> SkeinResult<()> {
        self.lock()?.instances.remove(instance_id);
        Ok(())
    }

    fn list_instances(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<InstanceRecord>> {
        let guard = self.lock()?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut items: Vec<InstanceRecord> = guard
            .instances
            .values()
            .filter(|instance| now.signed_duration_since(instance.last_heartbeat) <= ttl)
            .cloned()
            .collect();
        items.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
        Ok(items)
    }

    fn set_node_presence(&self, record: &PresenceRecord) -> SkeinResult<()> {
        self.lock()?
            .presence
            .insert(record.node_id.clone(), record.clone());
        Ok(())
    }

    fn remove_node_presence(&self, node_id: &NodeId) -> SkeinResult<()> {
        self.lock()?.presence.remove(node_id);
        Ok(())
    }

    fn get_node_presence(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Option<PresenceRecord>> {
        let guard = self.lock()?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        Ok(guard
            .presence
            .get(node_id)
            .filter(|record| now.signed_duration_since(record.last_seen) <= ttl)
            .cloned())
    }

    fn list_node_presence(
        &self,
        network_id: &NetworkId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<PresenceRecord>> {
        let guard = self.lock()?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut items: Vec<PresenceRecord> = guard
            .presence
            .values()
            .filter(|record| {
                &record.network_id == network_id
                    && now.signed_duration_since(record.last_seen) <= ttl
            })
            .cloned()
            .collect();
        items.sort_by(|left, right| left.node_id.cmp(&right.node_id));
        Ok(items)
    }

    fn save_pending_relay(&self, record: &PendingRelayRecord) -> SkeinResult<()> {
        self.lock()?
            .pending_relays
            .insert(record.claims.relay_session_id.clone(), record.clone());
        Ok(())
    }

    fn list_pending_relays(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
    ) -> SkeinResult<Vec<PendingRelayRecord>> {
        let guard = self.lock()?;
        let mut items: Vec<PendingRelayRecord> = guard
            .pending_relays
            .values()
            .filter(|record| {
                record.expires_at > now
                    && (record.claims.node_a == *node_id || record.claims.node_b == *node_id)
            })
            .cloned()
            .collect();
        items.sort_by_key(|left| left.created_at);
        Ok(items)
    }

    fn remove_pending_relay(&self, relay_session_id: &str) -> SkeinResult<()> {
        self.lock()?.pending_relays.remove(relay_session_id);
        Ok(())
    }

    fn upsert_relay_load(&self, record: &RelayLoadRecord) -> SkeinResult<()> {
        self.lock()?
            .relay_loads
            .insert(record.relay_id.clone(), record.clone());
        Ok(())
    }

    fn remove_relay_load(&self, relay_id: &str) -> SkeinResult<()> {
        self.lock()?.relay_loads.remove(relay_id);
        Ok(())
    }

    fn list_relay_loads(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<RelayLoadRecord>> {
        let guard = self.lock()?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut items: Vec<RelayLoadRecord> = guard
            .relay_loads
            .values()
            .filter(|record| now.signed_duration_since(record.last_heartbeat) <= ttl)
            .cloned()
            .collect();
        items.sort_by(|left, right| left.relay_id.cmp(&right.relay_id));
        Ok(items)
    }

    fn add_node_usage(
        &self,
        node_id: &NodeId,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()> {
        let mut guard = self.lock()?;
        let entry = guard
            .usage
            .entry((node_id.clone(), period.to_owned()))
            .or_insert_with(|| RelayUsage {
                node_id: node_id.clone(),
                bytes_in: 0,
                bytes_out: 0,
                updated_at: Utc::now(),
            });
        entry.bytes_in = entry.bytes_in.saturating_add(bytes_in);
        entry.bytes_out = entry.bytes_out.saturating_add(bytes_out);
        entry.updated_at = Utc::now();
        Ok(())
    }

    fn get_node_usage(&self, node_id: &NodeId, period: &str) -> SkeinResult<RelayUsage> {
        let guard = self.lock()?;
        Ok(guard
            .usage
            .get(&(node_id.clone(), period.to_owned()))
            .cloned()
            .unwrap_or(RelayUsage {
                node_id: node_id.clone(),
                bytes_in: 0,
                bytes_out: 0,
                updated_at: Utc::now(),
            }))
    }

    fn prune(&self, now: DateTime<Utc>, presence_ttl: Duration) -> SkeinResult<()> {
        let mut guard = self.lock()?;
        guard
            .pending_relays
            .retain(|_, record| record.expires_at > now);
        let ttl = chrono::Duration::from_std(presence_ttl).unwrap_or(chrono::Duration::seconds(15));
        guard
            .presence
            .retain(|_, record| now.signed_duration_since(record.last_seen) <= ttl);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayCandidate {
    pub relay_id: String,
    pub region: String,
    pub url: String,
    pub max_sessions: u32,
    pub active_sessions: u32,
    pub weight: u32,
    pub priority: u32,
}

#[derive(Debug, Clone)]
pub struct RelaySelection {
    pub primary: RelayCandidate,
    pub fallbacks: Vec<String>,
    pub candidates: Vec<RelayCandidate>,
}

/// Combines statically configured relays with dynamic relay heartbeats, then
/// selects the best healthy relay for a node pair.
///
/// Ordering rules:
/// 1. an explicitly preferred URL (if still healthy and not full);
/// 2. same region as the coordination server;
/// 3. lower numeric priority;
/// 4. lower utilization `(active + 1) / max_sessions`;
/// 5. higher weight;
/// 6. stable relay id ordering.
pub fn select_relay(
    config: &ServerConfig,
    dynamic: &[RelayLoadRecord],
    preferred_url: Option<&str>,
) -> SkeinResult<RelaySelection> {
    let mut candidates = build_relay_candidates(config, dynamic);
    if candidates.is_empty() {
        let configured = config.relay.is_some() || !config.relays.is_empty();
        return Err(SkeinError::unavailable(
            "coordination server is signaling_only and does not provide a relay",
        )
        .with_details(serde_json::json!({
            "reason": if configured { "no_healthy_relay" } else { "signaling_only" }
        })));
    }
    let total_capacity: u32 = candidates.iter().map(|item| item.max_sessions).sum();
    candidates.retain(|item| item.active_sessions < item.max_sessions);
    if candidates.is_empty() {
        return Err(
            rate_limited("all relay instances are at session capacity", 5_000).with_details(
                serde_json::json!({
                    "retry_after_ms": 5_000,
                    "total_capacity": total_capacity,
                }),
            ),
        );
    }
    let preferred_url = preferred_url
        .map(str::trim)
        .filter(|value| !value.is_empty());
    candidates.sort_by(|left, right| {
        let left_preferred = u8::from(preferred_url != Some(left.url.as_str()));
        let right_preferred = u8::from(preferred_url != Some(right.url.as_str()));
        left_preferred
            .cmp(&right_preferred)
            .then_with(|| {
                let left_same_region = u8::from(left.region != config.region);
                let right_same_region = u8::from(right.region != config.region);
                left_same_region.cmp(&right_same_region)
            })
            .then_with(|| left.priority.cmp(&right.priority))
            .then_with(|| load_ratio(left).cmp(&load_ratio(right)))
            .then_with(|| right.weight.cmp(&left.weight))
            .then_with(|| left.relay_id.cmp(&right.relay_id))
    });
    let primary = candidates[0].clone();
    let mut fallbacks = Vec::new();
    for candidate in candidates.iter().skip(1) {
        if candidate.url != primary.url && !fallbacks.contains(&candidate.url) {
            fallbacks.push(candidate.url.clone());
            if fallbacks.len() >= 4 {
                break;
            }
        }
    }
    Ok(RelaySelection {
        primary,
        fallbacks,
        candidates,
    })
}

fn load_ratio(candidate: &RelayCandidate) -> (u128, u128) {
    (
        u128::from(candidate.active_sessions) + 1,
        u128::from(candidate.max_sessions.max(1)),
    )
}

pub fn build_relay_candidates(
    config: &ServerConfig,
    dynamic: &[RelayLoadRecord],
) -> Vec<RelayCandidate> {
    let mut candidates: Vec<RelayCandidate> = Vec::new();
    let dynamic_for = |relay_id: &str| dynamic.iter().find(|item| item.relay_id == relay_id);
    if let Some(relay) = &config.relay {
        let load = dynamic_for(&relay.relay_id);
        push_candidate(
            &mut candidates,
            RelayCandidate {
                relay_id: relay.relay_id.clone(),
                region: relay
                    .region
                    .clone()
                    .unwrap_or_else(|| config.region.clone()),
                url: relay.advertise_url.clone(),
                max_sessions: relay.max_sessions,
                active_sessions: load.map(|item| item.active_sessions).unwrap_or(0),
                weight: relay.weight,
                priority: relay.priority,
            },
        );
    }
    for relay in &config.relays {
        if !relay.enabled {
            continue;
        }
        push_candidate(
            &mut candidates,
            candidate_from_remote(config, relay, dynamic_for(&relay.relay_id)),
        );
    }
    for load in dynamic {
        if is_unhealthy_status(&load.status) {
            continue;
        }
        if candidates.iter().any(|item| item.relay_id == load.relay_id) {
            if let Some(existing) = candidates
                .iter_mut()
                .find(|item| item.relay_id == load.relay_id)
            {
                existing.active_sessions = load.active_sessions;
                if load.max_sessions > 0 {
                    existing.max_sessions = load.max_sessions;
                }
            }
            continue;
        }
        push_candidate(
            &mut candidates,
            RelayCandidate {
                relay_id: load.relay_id.clone(),
                region: load.region.clone(),
                url: load.url.clone(),
                max_sessions: load.max_sessions.max(1),
                active_sessions: load.active_sessions,
                weight: load.weight.max(1),
                priority: load.priority.max(1),
            },
        );
    }
    candidates.retain(|item| !item.url.trim().is_empty());
    candidates
}

fn push_candidate(candidates: &mut Vec<RelayCandidate>, candidate: RelayCandidate) {
    if let Some(existing) = candidates
        .iter_mut()
        .find(|item| item.relay_id == candidate.relay_id)
    {
        *existing = candidate;
    } else {
        candidates.push(candidate);
    }
}

fn candidate_from_remote(
    config: &ServerConfig,
    relay: &RemoteRelayConfig,
    load: Option<&RelayLoadRecord>,
) -> RelayCandidate {
    RelayCandidate {
        relay_id: relay.relay_id.clone(),
        region: relay
            .region
            .clone()
            .unwrap_or_else(|| config.region.clone()),
        url: relay.url.clone(),
        max_sessions: relay.max_sessions.max(1),
        active_sessions: load.map(|item| item.active_sessions).unwrap_or(0),
        weight: relay.weight.max(1),
        priority: relay.priority.max(1),
    }
}

fn is_unhealthy_status(status: &str) -> bool {
    matches!(status, "draining" | "down" | "offline" | "stopped")
}

/// Deterministic canary admission: a node is admitted to a canary instance
/// when its hashed bucket falls below the configured percentage.
pub fn canary_admits(node_id: &NodeId, instance_id: &str, percent: u8) -> bool {
    if percent >= 100 {
        return true;
    }
    if percent == 0 {
        return false;
    }
    let mut hasher = Sha256::new();
    hasher.update(instance_id.as_bytes());
    hasher.update(b":");
    hasher.update(node_id.as_str().as_bytes());
    let digest = hasher.finalize();
    let bucket = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]) % 100;
    bucket < u64::from(percent)
}

/// Collects healthy peer coordination URLs for client failover. Excludes the
/// current instance unless `include_advertise` is set.
pub fn coordination_urls(
    config: &ServerConfig,
    current_instance: &str,
    instances: &[InstanceRecord],
    include_advertise: bool,
) -> Vec<String> {
    let mut urls = Vec::new();
    for instance in instances {
        if instance.instance_id == current_instance || is_unhealthy_status(&instance.status) {
            continue;
        }
        if let Some(url) = &instance.coordination_url {
            push_unique(&mut urls, url);
        }
    }
    if include_advertise && let Some(url) = &config.rollout.advertise_coordination_url {
        push_unique(&mut urls, url);
    }
    urls
}

pub fn push_unique(urls: &mut Vec<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() || urls.iter().any(|existing| existing == trimmed) {
        return;
    }
    urls.push(trimmed.to_owned());
}

fn role_to_str(role: ServerRole) -> &'static str {
    match role {
        ServerRole::SignalingOnly => "signaling_only",
        ServerRole::SignalingAndRelay => "signaling_and_relay",
    }
}

fn parse_role(value: &str) -> SkeinResult<ServerRole> {
    match value {
        "signaling_only" => Ok(ServerRole::SignalingOnly),
        "signaling_and_relay" => Ok(ServerRole::SignalingAndRelay),
        other => Err(SkeinError::new(
            ErrorCode::Internal,
            format!("invalid stored server role `{other}`"),
        )),
    }
}

fn parse_timestamp(value: &str) -> SkeinResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|error| {
            SkeinError::internal(format!(
                "invalid stored cluster timestamp `{value}`: {error}"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RelayConfig, TlsConfig};
    use skein_types::NetworkConfig;

    fn test_config() -> ServerConfig {
        let mut config = crate::config::example_config();
        config.region = "cn-east".to_owned();
        config.relays = vec![
            RemoteRelayConfig {
                relay_id: "relay-same".to_owned(),
                region: Some("cn-east".to_owned()),
                url: "quic://relay-same.example.com:7444".to_owned(),
                max_sessions: 2,
                weight: 100,
                priority: 100,
                enabled: true,
            },
            RemoteRelayConfig {
                relay_id: "relay-far".to_owned(),
                region: Some("eu-west".to_owned()),
                url: "quic://relay-far.example.com:7444".to_owned(),
                max_sessions: 100,
                weight: 100,
                priority: 1,
                enabled: true,
            },
        ];
        config.relay = Some(RelayConfig {
            listen: "127.0.0.1:7444".to_owned(),
            advertise_url: "quic://relay-local.example.com:7444".to_owned(),
            relay_id: "relay-local".to_owned(),
            max_sessions: 10,
            tls: TlsConfig {
                cert_file: "cert".to_owned(),
                key_file: "key".to_owned(),
                client_ca_file: Some("ca".to_owned()),
                client_ca_previous_file: None,
            },
            ticket_public_key_file: None,
            ticket_public_key_previous_file: None,
            region: Some("cn-east".to_owned()),
            weight: 100,
            priority: 100,
        });
        config.network = NetworkConfig::default();
        config
    }

    #[test]
    fn relay_selection_prefers_same_region_then_lowest_load() {
        let config = test_config();
        let dynamic = vec![
            RelayLoadRecord {
                relay_id: "relay-local".to_owned(),
                region: "cn-east".to_owned(),
                url: "quic://relay-local.example.com:7444".to_owned(),
                max_sessions: 10,
                weight: 100,
                priority: 100,
                active_sessions: 8,
                status: "active".to_owned(),
                last_heartbeat: Utc::now(),
            },
            RelayLoadRecord {
                relay_id: "relay-same".to_owned(),
                region: "cn-east".to_owned(),
                url: "quic://relay-same.example.com:7444".to_owned(),
                max_sessions: 2,
                weight: 100,
                priority: 100,
                active_sessions: 1,
                status: "active".to_owned(),
                last_heartbeat: Utc::now(),
            },
        ];
        let selection = select_relay(&config, &dynamic, None).unwrap();
        assert_eq!(selection.primary.relay_id, "relay-same");
        assert!(!selection.fallbacks.is_empty());

        // Without dynamic load, local relay has priority 100 vs remote
        // priority 1, but same-region and load ordering still prefer one of
        // the healthy local-region relays.
        let selection = select_relay(&config, &[], None).unwrap();
        assert_eq!(selection.primary.region, "cn-east");
    }

    #[test]
    fn relay_selection_rejects_capacity_and_preserves_signal_only_error() {
        let mut config = test_config();
        config.relays.clear();
        config.relay = None;
        let error = select_relay(&config, &[], None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.details.unwrap()["reason"], "signaling_only");

        let config = test_config();
        let dynamic = vec![
            RelayLoadRecord {
                relay_id: "relay-local".to_owned(),
                region: "cn-east".to_owned(),
                url: "quic://relay-local.example.com:7444".to_owned(),
                max_sessions: 10,
                weight: 100,
                priority: 100,
                active_sessions: 10,
                status: "active".to_owned(),
                last_heartbeat: Utc::now(),
            },
            RelayLoadRecord {
                relay_id: "relay-same".to_owned(),
                region: "cn-east".to_owned(),
                url: "quic://relay-same.example.com:7444".to_owned(),
                max_sessions: 2,
                weight: 100,
                priority: 100,
                active_sessions: 2,
                status: "active".to_owned(),
                last_heartbeat: Utc::now(),
            },
            RelayLoadRecord {
                relay_id: "relay-far".to_owned(),
                region: "eu-west".to_owned(),
                url: "quic://relay-far.example.com:7444".to_owned(),
                max_sessions: 100,
                weight: 100,
                priority: 1,
                active_sessions: 100,
                status: "active".to_owned(),
                last_heartbeat: Utc::now(),
            },
        ];
        let error = select_relay(&config, &dynamic, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert!(error.details.unwrap()["retry_after_ms"].as_u64().unwrap() > 0);
    }

    #[test]
    fn sqlite_weak_state_shares_presence_and_pending_relays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.sqlite");
        let store_a = Arc::new(ServerStore::open(&path).unwrap());
        let store_b = Arc::new(ServerStore::open(&path).unwrap());
        let state_a: Arc<dyn WeakState> = Arc::new(SqliteWeakState {
            store: Arc::clone(&store_a),
        });
        let state_b: Arc<dyn WeakState> = Arc::new(SqliteWeakState {
            store: Arc::clone(&store_b),
        });
        let now = Utc::now();
        let node_id = NodeId::new();
        let network_id = NetworkId::new();
        let node = NodeState {
            network_id: network_id.clone(),
            node_id: node_id.clone(),
            node_name: "node-a".to_owned(),
            tenant_id: "tenant".to_owned(),
            virtual_ip: Some("10.88.0.1".to_owned()),
            online: true,
            capabilities: Vec::new(),
            candidates: Vec::new(),
            observed_addr: None,
            nat_type: None,
            agent_version: None,
            cert_not_after: None,
            updated_at: now,
        };
        state_a
            .set_node_presence(&PresenceRecord {
                node_id: node_id.clone(),
                network_id: network_id.clone(),
                instance_id: "inst-a".to_owned(),
                node,
                last_seen: now,
            })
            .unwrap();
        let seen = state_b
            .get_node_presence(&node_id, now, Duration::from_secs(30))
            .unwrap()
            .unwrap();
        assert_eq!(seen.instance_id, "inst-a");

        let claims = RelayTicketClaims {
            ticket_id: "tkt_test".to_owned(),
            network_id,
            tenant_id: "tenant".to_owned(),
            relay_id: "relay-a".to_owned(),
            relay_url: "quic://relay.example.com:7444".to_owned(),
            relay_session_id: "rs_test".to_owned(),
            node_a: node_id.clone(),
            node_b: NodeId::new(),
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(60),
            max_bytes: 1024,
            max_duration_s: 60,
            bandwidth_bps: 1024,
            nonce: "nonce".to_owned(),
        };
        state_a
            .save_pending_relay(&PendingRelayRecord {
                expires_at: claims.expires_at,
                created_at: now,
                claims,
                ticket: "ticket".to_owned(),
                fallback_relay_urls: Vec::new(),
            })
            .unwrap();
        let pending = state_b.list_pending_relays(&node_id, now).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].claims.relay_session_id, "rs_test");
    }

    #[test]
    fn canary_admission_is_deterministic_and_respects_bounds() {
        let node = NodeId::new();
        assert!(!canary_admits(&node, "inst", 0));
        assert!(canary_admits(&node, "inst", 100));
        let first = canary_admits(&node, "inst", 50);
        assert_eq!(first, canary_admits(&node, "inst", 50));
    }
}
