//! Durable coordination server state: enrollment tokens, registered nodes,
//! virtual IP allocations, server audit entries, idempotency, and usage.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use skein_network::crypto::constant_time_eq;
use skein_network::vip::VirtualIpPool;
use skein_types::{
    ErrorCode, NetworkId, NodeId, SkeinError, SkeinResult, VirtualIpAllocation, VirtualIpId,
};

const TOKEN_ERROR: &str = "invalid or expired enrollment token";

type EnrollmentTokenRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    i64,
    String,
    i64,
    String,
);

#[derive(Debug, Clone)]
pub struct EnrollmentTokenRecord {
    pub token_id: String,
    pub token_hash: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub node_name: Option<String>,
    pub max_uses: u32,
    pub uses: u32,
    pub expires_at: DateTime<Utc>,
    pub revoked: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub node_id: NodeId,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub node_name: String,
    pub public_key: String,
    pub node_cert_pem: String,
    pub cert_serial: String,
    pub cert_not_after: DateTime<Utc>,
    pub virtual_ip: String,
    pub capabilities: Vec<String>,
    pub revoked: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NodeRegistration {
    pub node_id: NodeId,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub node_name: String,
    pub public_key: String,
    pub node_cert_pem: String,
    pub cert_serial: String,
    pub cert_not_after: DateTime<Utc>,
    pub capabilities: Vec<String>,
    pub preferred_virtual_ip: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RelayUsage {
    pub node_id: NodeId,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub updated_at: DateTime<Utc>,
}

pub struct ServerStore {
    connection: Mutex<Connection>,
}

impl ServerStore {
    pub fn open(path: &Path) -> SkeinResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::internal(format!("cannot create server data directory: {error}"))
            })?;
        }
        let connection =
            Connection::open(path).map_err(|error| db_error("open server database", error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let store = Self {
            connection: Mutex::new(connection),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> SkeinResult<Self> {
        let connection = Connection::open_in_memory()
            .map_err(|error| db_error("open in-memory server database", error))?;
        let store = Self {
            connection: Mutex::new(connection),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    fn configure_and_migrate(&self) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| db_error("set busy timeout", error))?;
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS server_meta (
                     key TEXT PRIMARY KEY NOT NULL,
                     value TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS enrollment_tokens (
                     token_id TEXT PRIMARY KEY NOT NULL,
                     token_hash TEXT NOT NULL UNIQUE,
                     network_id TEXT NOT NULL,
                     tenant_id TEXT NOT NULL,
                     node_name TEXT,
                     max_uses INTEGER NOT NULL,
                     uses INTEGER NOT NULL DEFAULT 0,
                     expires_at TEXT NOT NULL,
                     revoked INTEGER NOT NULL DEFAULT 0,
                     created_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS nodes (
                     node_id TEXT PRIMARY KEY NOT NULL,
                     network_id TEXT NOT NULL,
                     tenant_id TEXT NOT NULL,
                     node_name TEXT NOT NULL,
                     public_key TEXT NOT NULL,
                     node_cert_pem TEXT NOT NULL,
                     cert_serial TEXT NOT NULL,
                     cert_not_after TEXT NOT NULL,
                     virtual_ip TEXT NOT NULL,
                     capabilities_json TEXT NOT NULL,
                     revoked INTEGER NOT NULL DEFAULT 0,
                     created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS vip_allocations (
                     id TEXT PRIMARY KEY NOT NULL,
                     network_id TEXT NOT NULL,
                     node_id TEXT NOT NULL,
                     address TEXT NOT NULL,
                     created_at TEXT NOT NULL,
                     UNIQUE(network_id, address),
                     UNIQUE(network_id, node_id)
                 );
                 CREATE TABLE IF NOT EXISTS server_audit (
                     id TEXT PRIMARY KEY NOT NULL,
                     ts TEXT NOT NULL,
                     actor TEXT NOT NULL,
                     action TEXT NOT NULL,
                     target TEXT,
                     outcome TEXT NOT NULL,
                     detail_json TEXT
                 );
                 CREATE TABLE IF NOT EXISTS server_idempotency (
                     key TEXT PRIMARY KEY NOT NULL,
                     operation TEXT NOT NULL,
                     request_hash TEXT NOT NULL,
                     result_json TEXT NOT NULL,
                     expires_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS node_usage (
                     node_id TEXT PRIMARY KEY NOT NULL,
                     bytes_in INTEGER NOT NULL DEFAULT 0,
                     bytes_out INTEGER NOT NULL DEFAULT 0,
                     updated_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS node_usage_periods (
                     node_id TEXT NOT NULL,
                     period TEXT NOT NULL,
                     bytes_in INTEGER NOT NULL DEFAULT 0,
                     bytes_out INTEGER NOT NULL DEFAULT 0,
                     updated_at TEXT NOT NULL,
                     PRIMARY KEY (node_id, period)
                 );
                 CREATE TABLE IF NOT EXISTS server_instances (
                     instance_id TEXT PRIMARY KEY NOT NULL,
                     region TEXT NOT NULL,
                     role TEXT NOT NULL,
                     version TEXT NOT NULL,
                     coordination_url TEXT,
                     relay_url TEXT,
                     canary INTEGER NOT NULL DEFAULT 0,
                     canary_traffic_percent INTEGER NOT NULL DEFAULT 0,
                     status TEXT NOT NULL,
                     max_sessions INTEGER,
                     active_sessions INTEGER NOT NULL DEFAULT 0,
                     started_at TEXT NOT NULL,
                     last_heartbeat TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS node_presence (
                     node_id TEXT PRIMARY KEY NOT NULL,
                     network_id TEXT NOT NULL,
                     instance_id TEXT NOT NULL,
                     state_json TEXT NOT NULL,
                     last_seen TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS pending_relays (
                     relay_session_id TEXT PRIMARY KEY NOT NULL,
                     network_id TEXT NOT NULL,
                     node_a TEXT NOT NULL,
                     node_b TEXT NOT NULL,
                     relay_id TEXT NOT NULL,
                     ticket TEXT NOT NULL,
                     claims_json TEXT NOT NULL,
                     fallback_json TEXT NOT NULL DEFAULT '[]',
                     expires_at TEXT NOT NULL,
                     created_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS relay_load (
                     relay_id TEXT PRIMARY KEY NOT NULL,
                     region TEXT NOT NULL,
                     url TEXT NOT NULL,
                     max_sessions INTEGER NOT NULL,
                     weight INTEGER NOT NULL DEFAULT 100,
                     priority INTEGER NOT NULL DEFAULT 100,
                     active_sessions INTEGER NOT NULL DEFAULT 0,
                     status TEXT NOT NULL,
                     last_heartbeat TEXT NOT NULL
                 );",
            )
            .map_err(|error| db_error("create server schema", error))?;
        Ok(())
    }

    pub(crate) fn lock(&self) -> SkeinResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| SkeinError::internal("server database mutex was poisoned"))
    }

    pub fn get_meta(&self, key: &str) -> SkeinResult<Option<String>> {
        let connection = self.lock()?;
        connection
            .query_row(
                "SELECT value FROM server_meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| db_error("read server metadata", error))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO server_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|error| db_error("write server metadata", error))?;
        Ok(())
    }

    pub fn create_enrollment_token(&self, record: &EnrollmentTokenRecord) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO enrollment_tokens
                    (token_id, token_hash, network_id, tenant_id, node_name, max_uses, uses, expires_at, revoked, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    record.token_id,
                    record.token_hash,
                    record.network_id.as_str(),
                    record.tenant_id,
                    record.node_name,
                    i64::from(record.max_uses),
                    i64::from(record.uses),
                    format_ts(record.expires_at),
                    i64::from(record.revoked),
                    format_ts(record.created_at),
                ],
            )
            .map_err(|error| db_error("store enrollment token", error))?;
        Ok(())
    }

    /// Atomically validates and consumes one use of a short-lived token.
    /// All failure modes return the same error so callers cannot probe token
    /// state through differing messages.
    pub fn consume_enrollment_token(
        &self,
        token_hash: &str,
        network_id: &NetworkId,
        now: DateTime<Utc>,
    ) -> SkeinResult<EnrollmentTokenRecord> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin token consume", error))?;
        let row: Option<EnrollmentTokenRow> = transaction
            .query_row(
                "SELECT token_id, token_hash, network_id, tenant_id, node_name,
                        max_uses, uses, expires_at, revoked, created_at
                 FROM enrollment_tokens WHERE token_hash = ?1",
                params![token_hash],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, String>(9)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| db_error("lookup enrollment token", error))?;
        let Some((
            token_id,
            stored_hash,
            stored_network,
            tenant_id,
            node_name,
            max_uses,
            uses,
            expires_at,
            revoked,
            created_at,
        )) = row
        else {
            return Err(token_error());
        };
        if !constant_time_eq(stored_hash.as_bytes(), token_hash.as_bytes())
            || revoked != 0
            || uses >= max_uses
            || parse_ts(&expires_at)? <= now
            || stored_network != network_id.as_str()
        {
            return Err(token_error());
        }
        let updated = transaction
            .execute(
                "UPDATE enrollment_tokens SET uses = uses + 1
                 WHERE token_id = ?1 AND uses < max_uses AND revoked = 0",
                params![token_id],
            )
            .map_err(|error| db_error("consume enrollment token", error))?;
        if updated != 1 {
            return Err(token_error());
        }
        transaction
            .commit()
            .map_err(|error| db_error("commit token consume", error))?;
        Ok(EnrollmentTokenRecord {
            token_id,
            token_hash: stored_hash,
            network_id: network_id.clone(),
            tenant_id,
            node_name,
            max_uses: max_uses.max(0) as u32,
            uses: (uses + 1).max(0) as u32,
            expires_at: parse_ts(&expires_at)?,
            revoked: false,
            created_at: parse_ts(&created_at)?,
        })
    }

    pub fn list_enrollment_tokens(&self) -> SkeinResult<Vec<EnrollmentTokenRecord>> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT token_id, token_hash, network_id, tenant_id, node_name,
                        max_uses, uses, expires_at, revoked, created_at
                 FROM enrollment_tokens ORDER BY created_at DESC",
            )
            .map_err(|error| db_error("prepare token list", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                ))
            })
            .map_err(|error| db_error("list tokens", error))?;
        let mut result = Vec::new();
        for row in rows {
            let (
                token_id,
                token_hash,
                network_id,
                tenant_id,
                node_name,
                max_uses,
                uses,
                expires_at,
                revoked,
                created_at,
            ) = row.map_err(|error| db_error("read token row", error))?;
            result.push(EnrollmentTokenRecord {
                token_id,
                token_hash,
                network_id: NetworkId::parse(&network_id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                tenant_id,
                node_name,
                max_uses: max_uses.max(0) as u32,
                uses: uses.max(0) as u32,
                expires_at: parse_ts(&expires_at)?,
                revoked: revoked != 0,
                created_at: parse_ts(&created_at)?,
            });
        }
        Ok(result)
    }

    pub fn revoke_enrollment_token(&self, token_id: &str) -> SkeinResult<bool> {
        let connection = self.lock()?;
        let affected = connection
            .execute(
                "UPDATE enrollment_tokens SET revoked = 1 WHERE token_id = ?1",
                params![token_id],
            )
            .map_err(|error| db_error("revoke enrollment token", error))?;
        Ok(affected == 1)
    }

    pub fn register_node(
        &self,
        registration: NodeRegistration,
        pool: &VirtualIpPool,
    ) -> SkeinResult<NodeRecord> {
        pool.validate_assignment(
            registration
                .preferred_virtual_ip
                .unwrap_or_else(|| Ipv4Addr::new(10, 88, 0, 1)),
        )
        .ok();
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin node registration", error))?;
        let now = Utc::now();
        let existing = read_node_by_id(&transaction, &registration.node_id)?;
        let virtual_ip = if let Some(existing) = existing {
            if existing.revoked {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    "node has been revoked",
                ));
            }
            if existing.network_id != registration.network_id {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    "node is registered to a different network",
                ));
            }
            existing.virtual_ip
        } else {
            let reserved = transaction
                .query_row(
                    "SELECT address FROM vip_allocations
                     WHERE network_id = ?1 AND node_id = ?2",
                    params![
                        registration.network_id.as_str(),
                        registration.node_id.as_str()
                    ],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(|error| db_error("lookup reserved VIP", error))?;
            if let Some(reserved) = reserved {
                reserved
            } else {
                let used = load_used_vips(&transaction, &registration.network_id)?;
                let address = pool.allocate(&used, registration.preferred_virtual_ip)?;
                transaction
                    .execute(
                        "INSERT INTO vip_allocations (id, network_id, node_id, address, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            VirtualIpId::new().as_str(),
                            registration.network_id.as_str(),
                            registration.node_id.as_str(),
                            address.to_string(),
                            format_ts(now),
                        ],
                    )
                    .map_err(|error| db_error("insert VIP allocation", error))?;
                address.to_string()
            }
        };
        let capabilities_json = serde_json::to_string(&registration.capabilities)
            .map_err(|error| SkeinError::internal(format!("serialize capabilities: {error}")))?;
        transaction
            .execute(
                "INSERT INTO nodes
                    (node_id, network_id, tenant_id, node_name, public_key, node_cert_pem,
                     cert_serial, cert_not_after, virtual_ip, capabilities_json, revoked,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?11)
                 ON CONFLICT(node_id) DO UPDATE SET
                    tenant_id = excluded.tenant_id,
                    node_name = excluded.node_name,
                    public_key = excluded.public_key,
                    node_cert_pem = excluded.node_cert_pem,
                    cert_serial = excluded.cert_serial,
                    cert_not_after = excluded.cert_not_after,
                    capabilities_json = excluded.capabilities_json,
                    updated_at = excluded.updated_at",
                params![
                    registration.node_id.as_str(),
                    registration.network_id.as_str(),
                    registration.tenant_id,
                    registration.node_name,
                    registration.public_key,
                    registration.node_cert_pem,
                    registration.cert_serial,
                    format_ts(registration.cert_not_after),
                    virtual_ip,
                    capabilities_json,
                    format_ts(now),
                ],
            )
            .map_err(|error| db_error("upsert node", error))?;
        let record = read_node_by_id(&transaction, &registration.node_id)?
            .ok_or_else(|| SkeinError::internal("node disappeared during registration"))?;
        transaction
            .commit()
            .map_err(|error| db_error("commit node registration", error))?;
        Ok(record)
    }

    pub fn update_node_certificate(
        &self,
        node_id: &NodeId,
        public_key: &str,
        cert_pem: &str,
        cert_serial: &str,
        cert_not_after: DateTime<Utc>,
    ) -> SkeinResult<NodeRecord> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin cert renewal", error))?;
        let existing = read_node_by_id(&transaction, node_id)?
            .ok_or_else(|| SkeinError::new(ErrorCode::NotFound, "node is not registered"))?;
        if existing.revoked {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node has been revoked",
            ));
        }
        let now = format_ts(Utc::now());
        transaction
            .execute(
                "UPDATE nodes SET public_key = ?1, node_cert_pem = ?2, cert_serial = ?3,
                    cert_not_after = ?4, updated_at = ?5 WHERE node_id = ?6",
                params![
                    public_key,
                    cert_pem,
                    cert_serial,
                    format_ts(cert_not_after),
                    now,
                    node_id.as_str(),
                ],
            )
            .map_err(|error| db_error("update node certificate", error))?;
        let record = read_node_by_id(&transaction, node_id)?
            .ok_or_else(|| SkeinError::internal("node disappeared during renewal"))?;
        transaction
            .commit()
            .map_err(|error| db_error("commit cert renewal", error))?;
        Ok(record)
    }

    pub fn get_node(&self, node_id: &NodeId) -> SkeinResult<NodeRecord> {
        let connection = self.lock()?;
        read_node_by_id(&connection, node_id)?
            .ok_or_else(|| SkeinError::new(ErrorCode::NotFound, "node is not registered"))
    }

    pub fn list_nodes(&self, network_id: Option<&NetworkId>) -> SkeinResult<Vec<NodeRecord>> {
        let connection = self.lock()?;
        let mut result = Vec::new();
        match network_id {
            Some(network_id) => {
                let mut statement = connection
                    .prepare(
                        "SELECT node_id, network_id, tenant_id, node_name, public_key, node_cert_pem,
                                cert_serial, cert_not_after, virtual_ip, capabilities_json, revoked,
                                created_at, updated_at
                         FROM nodes WHERE network_id = ?1 ORDER BY node_name ASC",
                    )
                    .map_err(|error| db_error("prepare node list", error))?;
                let rows = statement
                    .query_map(params![network_id.as_str()], read_node_row)
                    .map_err(|error| db_error("query node list", error))?;
                for row in rows {
                    result.push(convert_node_row(
                        row.map_err(|error| db_error("read node row", error))?,
                    )?);
                }
            }
            None => {
                let mut statement = connection
                    .prepare(
                        "SELECT node_id, network_id, tenant_id, node_name, public_key, node_cert_pem,
                                cert_serial, cert_not_after, virtual_ip, capabilities_json, revoked,
                                created_at, updated_at
                         FROM nodes ORDER BY node_name ASC",
                    )
                    .map_err(|error| db_error("prepare node list", error))?;
                let rows = statement
                    .query_map([], read_node_row)
                    .map_err(|error| db_error("query node list", error))?;
                for row in rows {
                    result.push(convert_node_row(
                        row.map_err(|error| db_error("read node row", error))?,
                    )?);
                }
            }
        }
        Ok(result)
    }

    pub fn revoke_node(&self, node_id: &NodeId) -> SkeinResult<NodeRecord> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin node revoke", error))?;
        let existing = read_node_by_id(&transaction, node_id)?
            .ok_or_else(|| SkeinError::new(ErrorCode::NotFound, "node is not registered"))?;
        let now = format_ts(Utc::now());
        transaction
            .execute(
                "UPDATE nodes SET revoked = 1, updated_at = ?1 WHERE node_id = ?2",
                params![now, node_id.as_str()],
            )
            .map_err(|error| db_error("revoke node", error))?;
        let record = read_node_by_id(&transaction, node_id)?.unwrap_or(existing);
        transaction
            .commit()
            .map_err(|error| db_error("commit node revoke", error))?;
        Ok(record)
    }

    pub fn list_vip_allocations(
        &self,
        network_id: &NetworkId,
    ) -> SkeinResult<Vec<VirtualIpAllocation>> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT id, network_id, node_id, address FROM vip_allocations
                 WHERE network_id = ?1 ORDER BY address ASC",
            )
            .map_err(|error| db_error("prepare VIP list", error))?;
        let rows = statement
            .query_map(params![network_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|error| db_error("query VIP list", error))?;
        let mut result = Vec::new();
        for row in rows {
            let (id, net, node, address) = row.map_err(|error| db_error("read VIP row", error))?;
            result.push(VirtualIpAllocation {
                id: VirtualIpId::parse(&id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                network_id: NetworkId::parse(&net)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                node_id: NodeId::parse(&node)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                address,
            });
        }
        Ok(result)
    }

    pub fn allocate_vip(
        &self,
        network_id: &NetworkId,
        node_id: &NodeId,
        preferred: Option<Ipv4Addr>,
        pool: &VirtualIpPool,
    ) -> SkeinResult<VirtualIpAllocation> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin VIP allocation", error))?;
        let existing = transaction
            .query_row(
                "SELECT id, address FROM vip_allocations WHERE network_id = ?1 AND node_id = ?2",
                params![network_id.as_str(), node_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| db_error("lookup VIP", error))?;
        if let Some((id, address)) = existing {
            return Ok(VirtualIpAllocation {
                id: VirtualIpId::parse(&id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                network_id: network_id.clone(),
                node_id: node_id.clone(),
                address,
            });
        }
        let used = load_used_vips(&transaction, network_id)?;
        let address = pool.allocate(&used, preferred)?;
        let id = VirtualIpId::new();
        transaction
            .execute(
                "INSERT INTO vip_allocations (id, network_id, node_id, address, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id.as_str(),
                    network_id.as_str(),
                    node_id.as_str(),
                    address.to_string(),
                    format_ts(Utc::now()),
                ],
            )
            .map_err(|error| db_error("insert VIP allocation", error))?;
        transaction
            .execute(
                "UPDATE nodes SET virtual_ip = ?1, updated_at = ?2 WHERE node_id = ?3",
                params![address.to_string(), format_ts(Utc::now()), node_id.as_str()],
            )
            .map_err(|error| db_error("update node VIP", error))?;
        transaction
            .commit()
            .map_err(|error| db_error("commit VIP allocation", error))?;
        Ok(VirtualIpAllocation {
            id,
            network_id: network_id.clone(),
            node_id: node_id.clone(),
            address: address.to_string(),
        })
    }

    pub fn release_vip(&self, network_id: &NetworkId, node_id: &NodeId) -> SkeinResult<bool> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error("begin VIP release", error))?;
        if read_node_by_id(&transaction, node_id)?.is_some() {
            return Err(SkeinError::conflict(
                "cannot release a VIP allocated to a registered node; revoke the node first",
            ));
        }
        let deleted = transaction
            .execute(
                "DELETE FROM vip_allocations WHERE network_id = ?1 AND node_id = ?2",
                params![network_id.as_str(), node_id.as_str()],
            )
            .map_err(|error| db_error("delete VIP allocation", error))?;
        transaction
            .commit()
            .map_err(|error| db_error("commit VIP release", error))?;
        Ok(deleted > 0)
    }

    pub fn record_audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        outcome: &str,
        details: Option<Value>,
    ) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO server_audit (id, ts, actor, action, target, outcome, detail_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    format!("saud_{}", skein_network::crypto::random_hex(16)),
                    format_ts(Utc::now()),
                    actor,
                    action,
                    target,
                    outcome,
                    details.map(|value| value.to_string()),
                ],
            )
            .map_err(|error| db_error("record server audit", error))?;
        Ok(())
    }

    pub fn lookup_idempotency(
        &self,
        key: &str,
        operation: &str,
        request_hash: &str,
        now: DateTime<Utc>,
    ) -> SkeinResult<Option<Value>> {
        let connection = self.lock()?;
        let row: Option<(String, String, String, String)> = connection
            .query_row(
                "SELECT operation, request_hash, result_json, expires_at
                 FROM server_idempotency WHERE key = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|error| db_error("lookup idempotency", error))?;
        let Some((stored_operation, stored_hash, result_json, expires_at)) = row else {
            return Ok(None);
        };
        if stored_operation != operation || stored_hash != request_hash {
            return Err(SkeinError::new(
                ErrorCode::IdempotencyConflict,
                "idempotency key was already used with different parameters",
            ));
        }
        if parse_ts(&expires_at)? <= now {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(&result_json).map_err(|error| {
            SkeinError::internal(format!("corrupt idempotency result: {error}"))
        })?;
        Ok(Some(value))
    }

    pub fn save_idempotency(
        &self,
        key: &str,
        operation: &str,
        request_hash: &str,
        result: &Value,
        expires_at: DateTime<Utc>,
    ) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO server_idempotency (key, operation, request_hash, result_json, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(key) DO UPDATE SET
                    operation = excluded.operation,
                    request_hash = excluded.request_hash,
                    result_json = excluded.result_json,
                    expires_at = excluded.expires_at",
                params![
                    key,
                    operation,
                    request_hash,
                    result.to_string(),
                    format_ts(expires_at),
                ],
            )
            .map_err(|error| db_error("save idempotency", error))?;
        Ok(())
    }

    pub fn add_usage(&self, node_id: &NodeId, bytes_in: u64, bytes_out: u64) -> SkeinResult<()> {
        let period = usage_period(Utc::now());
        self.add_period_usage(node_id, &period, bytes_in, bytes_out)?;
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO node_usage (node_id, bytes_in, bytes_out, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(node_id) DO UPDATE SET
                    bytes_in = bytes_in + excluded.bytes_in,
                    bytes_out = bytes_out + excluded.bytes_out,
                    updated_at = excluded.updated_at",
                params![
                    node_id.as_str(),
                    i64::try_from(bytes_in).unwrap_or(i64::MAX),
                    i64::try_from(bytes_out).unwrap_or(i64::MAX),
                    format_ts(Utc::now()),
                ],
            )
            .map_err(|error| db_error("add node usage", error))?;
        Ok(())
    }

    /// Adds usage to the explicit UTC calendar-month bucket. Relays call this
    /// periodically and on session end so multiple instances sharing one
    /// database enforce a consistent monthly quota.
    pub fn add_period_usage(
        &self,
        node_id: &NodeId,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO node_usage_periods (node_id, period, bytes_in, bytes_out, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(node_id, period) DO UPDATE SET
                    bytes_in = bytes_in + excluded.bytes_in,
                    bytes_out = bytes_out + excluded.bytes_out,
                    updated_at = excluded.updated_at",
                params![
                    node_id.as_str(),
                    period,
                    i64::try_from(bytes_in).unwrap_or(i64::MAX),
                    i64::try_from(bytes_out).unwrap_or(i64::MAX),
                    format_ts(Utc::now()),
                ],
            )
            .map_err(|error| db_error("add period node usage", error))?;
        Ok(())
    }

    pub fn get_period_usage(&self, node_id: &NodeId, period: &str) -> SkeinResult<RelayUsage> {
        let connection = self.lock()?;
        let row = connection
            .query_row(
                "SELECT bytes_in, bytes_out, updated_at FROM node_usage_periods
                 WHERE node_id = ?1 AND period = ?2",
                params![node_id.as_str(), period],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| db_error("get period node usage", error))?;
        match row {
            Some((bytes_in, bytes_out, updated_at)) => Ok(RelayUsage {
                node_id: node_id.clone(),
                bytes_in: bytes_in.max(0) as u64,
                bytes_out: bytes_out.max(0) as u64,
                updated_at: parse_ts(&updated_at)?,
            }),
            None => Ok(RelayUsage {
                node_id: node_id.clone(),
                bytes_in: 0,
                bytes_out: 0,
                updated_at: Utc::now(),
            }),
        }
    }

    pub fn get_usage(&self, node_id: &NodeId) -> SkeinResult<RelayUsage> {
        let period = usage_period(Utc::now());
        let current = self.get_period_usage(node_id, &period)?;
        if current.bytes_in > 0 || current.bytes_out > 0 {
            return Ok(current);
        }
        let connection = self.lock()?;
        let row = connection
            .query_row(
                "SELECT bytes_in, bytes_out, updated_at FROM node_usage WHERE node_id = ?1",
                params![node_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| db_error("get node usage", error))?;
        match row {
            Some((bytes_in, bytes_out, updated_at)) => Ok(RelayUsage {
                node_id: node_id.clone(),
                bytes_in: bytes_in.max(0) as u64,
                bytes_out: bytes_out.max(0) as u64,
                updated_at: parse_ts(&updated_at)?,
            }),
            None => Ok(RelayUsage {
                node_id: node_id.clone(),
                bytes_in: 0,
                bytes_out: 0,
                updated_at: Utc::now(),
            }),
        }
    }
}

pub fn usage_period(now: DateTime<Utc>) -> String {
    now.format("%Y-%m").to_string()
}

fn token_error() -> SkeinError {
    SkeinError::new(ErrorCode::AuthFailed, TOKEN_ERROR)
}

fn read_node_by_id(connection: &Connection, node_id: &NodeId) -> SkeinResult<Option<NodeRecord>> {
    let row = connection
        .query_row(
            "SELECT node_id, network_id, tenant_id, node_name, public_key, node_cert_pem,
                    cert_serial, cert_not_after, virtual_ip, capabilities_json, revoked,
                    created_at, updated_at
             FROM nodes WHERE node_id = ?1",
            params![node_id.as_str()],
            read_node_row,
        )
        .optional()
        .map_err(|error| db_error("lookup node", error))?;
    row.map(convert_node_row).transpose()
}

type RawNodeRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    String,
);

fn read_node_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawNodeRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
    ))
}

fn convert_node_row(row: RawNodeRow) -> SkeinResult<NodeRecord> {
    let (
        node_id,
        network_id,
        tenant_id,
        node_name,
        public_key,
        node_cert_pem,
        cert_serial,
        cert_not_after,
        virtual_ip,
        capabilities_json,
        revoked,
        created_at,
        updated_at,
    ) = row;
    let capabilities: Vec<String> = serde_json::from_str(&capabilities_json)
        .map_err(|error| SkeinError::internal(format!("corrupt node capabilities: {error}")))?;
    Ok(NodeRecord {
        node_id: NodeId::parse(&node_id)
            .map_err(|error| SkeinError::internal(error.to_string()))?,
        network_id: NetworkId::parse(&network_id)
            .map_err(|error| SkeinError::internal(error.to_string()))?,
        tenant_id,
        node_name,
        public_key,
        node_cert_pem,
        cert_serial,
        cert_not_after: parse_ts(&cert_not_after)?,
        virtual_ip,
        capabilities,
        revoked: revoked != 0,
        created_at: parse_ts(&created_at)?,
        updated_at: parse_ts(&updated_at)?,
    })
}

fn load_used_vips(
    connection: &Connection,
    network_id: &NetworkId,
) -> SkeinResult<HashSet<Ipv4Addr>> {
    let mut statement = connection
        .prepare("SELECT address FROM vip_allocations WHERE network_id = ?1")
        .map_err(|error| db_error("prepare used VIP query", error))?;
    let rows = statement
        .query_map(params![network_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(|error| db_error("query used VIPs", error))?;
    let mut used = HashSet::new();
    for row in rows {
        let address = row.map_err(|error| db_error("read VIP address", error))?;
        if let Ok(ip) = address.parse::<Ipv4Addr>() {
            used.insert(ip);
        }
    }
    Ok(used)
}

fn format_ts(value: DateTime<Utc>) -> String {
    value.to_rfc3339()
}

fn parse_ts(value: &str) -> SkeinResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|error| {
            SkeinError::internal(format!("invalid stored timestamp `{value}`: {error}"))
        })
}

fn db_error(context: &str, error: rusqlite::Error) -> SkeinError {
    SkeinError::internal(format!("server database error while {context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_network::crypto::generate_enrollment_token;

    fn token_record(network_id: &NetworkId, now: DateTime<Utc>) -> (EnrollmentTokenRecord, String) {
        let (token_id, token, hash) = generate_enrollment_token();
        (
            EnrollmentTokenRecord {
                token_id,
                token_hash: hash,
                network_id: network_id.clone(),
                tenant_id: "tenant-a".to_owned(),
                node_name: Some("node-a".to_owned()),
                max_uses: 1,
                uses: 0,
                expires_at: now + chrono::Duration::minutes(5),
                revoked: false,
                created_at: now,
            },
            token,
        )
    }

    #[test]
    fn token_is_one_time_and_expiry_is_enforced() {
        let store = ServerStore::open_in_memory().unwrap();
        let network = NetworkId::new();
        let now = Utc::now();
        let (record, token) = token_record(&network, now);
        store.create_enrollment_token(&record).unwrap();
        let consumed = store
            .consume_enrollment_token(&skein_network::crypto::hash_token(&token), &network, now)
            .unwrap();
        assert_eq!(consumed.uses, 1);
        assert_eq!(consumed.node_name.as_deref(), Some("node-a"));
        let second = store
            .consume_enrollment_token(&skein_network::crypto::hash_token(&token), &network, now)
            .unwrap_err();
        assert_eq!(second.code, ErrorCode::AuthFailed);

        let (expired_record, expired_token) = token_record(&network, now);
        let mut expired_record = expired_record;
        expired_record.expires_at = now - chrono::Duration::seconds(1);
        store.create_enrollment_token(&expired_record).unwrap();
        let error = store
            .consume_enrollment_token(
                &skein_network::crypto::hash_token(&expired_token),
                &network,
                now,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::AuthFailed);
        assert_eq!(error.message, TOKEN_ERROR);
    }

    #[test]
    fn registration_allocates_stable_vip_and_revocation_is_enforced() {
        let store = ServerStore::open_in_memory().unwrap();
        let pool = VirtualIpPool::parse("10.88.0.0/29").unwrap();
        let network = NetworkId::new();
        let node_id = NodeId::new();
        let registration = NodeRegistration {
            node_id: node_id.clone(),
            network_id: network.clone(),
            tenant_id: "tenant-a".to_owned(),
            node_name: "node-a".to_owned(),
            public_key: "AAAA".to_owned(),
            node_cert_pem: "CERT".to_owned(),
            cert_serial: "1".to_owned(),
            cert_not_after: Utc::now() + chrono::Duration::hours(1),
            capabilities: vec!["quic".to_owned()],
            preferred_virtual_ip: None,
        };
        let record = store.register_node(registration.clone(), &pool).unwrap();
        assert_eq!(record.virtual_ip, "10.88.0.1");
        let again = store.register_node(registration, &pool).unwrap();
        assert_eq!(again.virtual_ip, "10.88.0.1");
        let revoked = store.revoke_node(&node_id).unwrap();
        assert!(revoked.revoked);
        let vip = store.list_vip_allocations(&network).unwrap();
        assert_eq!(vip.len(), 1);
    }
}
