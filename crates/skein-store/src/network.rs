//! Persisted local network node configuration (never enrollment tokens or
//! node private keys).

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use skein_types::{
    DirectMode, LoopbackServiceProxy, NetworkGroupId, NetworkId, NodeId, SkeinError, SkeinResult,
};

use crate::sqlite::{SqliteStore, format_timestamp, parse_timestamp};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredNetworkConfig {
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    pub relay_url: Option<String>,
    #[serde(default)]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default)]
    pub failover_relay_urls: Vec<String>,
    #[serde(default)]
    pub service_proxies: Vec<LoopbackServiceProxy>,
    pub ca_file: Option<String>,
    pub ca_cert_pem: Option<String>,
    pub interface_name: Option<String>,
    pub listen_port: Option<u16>,
    pub direct_mode: DirectMode,
    pub enable_tun: bool,
    pub auto_connect: bool,
    pub updated_at: DateTime<Utc>,
}

/// Last small-mesh group selected for this local node. This table never holds
/// admin certificates, private keys, passwords, or enrollment tokens.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMeshGroup {
    pub network_id: NetworkId,
    pub group_id: NetworkGroupId,
    pub group_name: String,
    #[serde(default)]
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub all_nodes: bool,
    pub updated_at: DateTime<Utc>,
}

impl SqliteStore {
    pub fn save_network_config(&self, config: &StoredNetworkConfig) -> SkeinResult<()> {
        let failover_coordination_json = serde_json::to_string(&config.failover_coordination_urls)
            .map_err(|error| {
                SkeinError::internal(format!("serialize failover coordination URLs: {error}"))
            })?;
        let failover_relay_json =
            serde_json::to_string(&config.failover_relay_urls).map_err(|error| {
                SkeinError::internal(format!("serialize failover relay URLs: {error}"))
            })?;
        let service_proxies_json = serde_json::to_string(&config.service_proxies)
            .map_err(|error| SkeinError::internal(format!("serialize service proxies: {error}")))?;
        let connection = self.lock_connection()?;
        connection
            .execute(
                "INSERT INTO network_configs
                    (id, network_id, node_name, coordination_url, relay_url,
                     failover_coordination_urls_json, failover_relay_urls_json, ca_file,
                     ca_cert_pem, interface_name, listen_port, direct_mode, enable_tun,
                     auto_connect, updated_at, service_proxies_json)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(id) DO UPDATE SET
                    network_id = excluded.network_id,
                    node_name = excluded.node_name,
                    coordination_url = excluded.coordination_url,
                    relay_url = excluded.relay_url,
                    failover_coordination_urls_json = excluded.failover_coordination_urls_json,
                    failover_relay_urls_json = excluded.failover_relay_urls_json,
                    ca_file = excluded.ca_file,
                    ca_cert_pem = excluded.ca_cert_pem,
                    interface_name = excluded.interface_name,
                    listen_port = excluded.listen_port,
                    direct_mode = excluded.direct_mode,
                    enable_tun = excluded.enable_tun,
                    auto_connect = excluded.auto_connect,
                    updated_at = excluded.updated_at,
                    service_proxies_json = excluded.service_proxies_json",
                params![
                    config.network_id.as_str(),
                    config.node_name,
                    config.coordination_url,
                    config.relay_url,
                    failover_coordination_json,
                    failover_relay_json,
                    config.ca_file,
                    config.ca_cert_pem,
                    config.interface_name,
                    config.listen_port.map(i64::from),
                    config.direct_mode.as_str(),
                    i64::from(config.enable_tun),
                    i64::from(config.auto_connect),
                    format_timestamp(config.updated_at),
                    service_proxies_json,
                ],
            )
            .map_err(|error| SkeinError::internal(format!("save network config: {error}")))?;
        Ok(())
    }

    pub fn load_network_config(&self) -> SkeinResult<Option<StoredNetworkConfig>> {
        let connection = self.lock_connection()?;
        let row = connection
            .query_row(
                "SELECT network_id, node_name, coordination_url, relay_url,
                        failover_coordination_urls_json, failover_relay_urls_json, ca_file,
                        ca_cert_pem, interface_name, listen_port, direct_mode, enable_tun,
                        auto_connect, updated_at, service_proxies_json
                 FROM network_configs WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<i64>>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, i64>(11)?,
                        row.get::<_, i64>(12)?,
                        row.get::<_, String>(13)?,
                        row.get::<_, String>(14)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("load network config: {error}")))?;
        let Some((
            network_id,
            node_name,
            coordination_url,
            relay_url,
            failover_coordination_json,
            failover_relay_json,
            ca_file,
            ca_cert_pem,
            interface_name,
            listen_port,
            direct_mode,
            enable_tun,
            auto_connect,
            updated_at,
            service_proxies_json,
        )) = row
        else {
            return Ok(None);
        };
        let failover_coordination_urls: Vec<String> =
            serde_json::from_str(&failover_coordination_json).unwrap_or_default();
        let failover_relay_urls: Vec<String> =
            serde_json::from_str(&failover_relay_json).unwrap_or_default();
        let service_proxies: Vec<LoopbackServiceProxy> =
            serde_json::from_str(&service_proxies_json).unwrap_or_default();
        Ok(Some(StoredNetworkConfig {
            network_id: NetworkId::parse(&network_id)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            node_name,
            coordination_url,
            relay_url,
            failover_coordination_urls,
            failover_relay_urls,
            service_proxies,
            ca_file,
            ca_cert_pem,
            interface_name,
            listen_port: listen_port.and_then(|value| u16::try_from(value).ok()),
            direct_mode: DirectMode::parse(&direct_mode).ok_or_else(|| {
                SkeinError::internal(format!("invalid stored direct_mode `{direct_mode}`"))
            })?,
            enable_tun: enable_tun != 0,
            auto_connect: auto_connect != 0,
            updated_at: parse_timestamp("network config updated_at", &updated_at)?,
        }))
    }

    pub fn set_network_auto_connect(&self, auto_connect: bool) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute(
                "UPDATE network_configs SET auto_connect = ?1, updated_at = ?2 WHERE id = 1",
                params![i64::from(auto_connect), format_timestamp(Utc::now())],
            )
            .map_err(|error| {
                SkeinError::internal(format!("update network auto_connect: {error}"))
            })?;
        Ok(())
    }

    pub fn save_mesh_group(&self, group: &StoredMeshGroup) -> SkeinResult<()> {
        let node_ids_json = serde_json::to_string(&group.node_ids)
            .map_err(|error| SkeinError::internal(format!("serialize mesh node ids: {error}")))?;
        let connection = self.lock_connection()?;
        connection
            .execute(
                "INSERT INTO network_mesh_groups
                    (id, network_id, group_id, group_name, node_ids_json, all_nodes, updated_at)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    network_id = excluded.network_id,
                    group_id = excluded.group_id,
                    group_name = excluded.group_name,
                    node_ids_json = excluded.node_ids_json,
                    all_nodes = excluded.all_nodes,
                    updated_at = excluded.updated_at",
                params![
                    group.network_id.as_str(),
                    group.group_id.as_str(),
                    group.group_name,
                    node_ids_json,
                    i64::from(group.all_nodes),
                    format_timestamp(group.updated_at),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("save mesh group: {error}")))?;
        Ok(())
    }

    pub fn load_mesh_group(&self) -> SkeinResult<Option<StoredMeshGroup>> {
        let connection = self.lock_connection()?;
        let row = connection
            .query_row(
                "SELECT network_id, group_id, group_name, node_ids_json, all_nodes, updated_at
                 FROM network_mesh_groups WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("load mesh group: {error}")))?;
        let Some((network_id, group_id, group_name, node_ids_json, all_nodes, updated_at)) = row
        else {
            return Ok(None);
        };
        let node_ids: Vec<NodeId> = serde_json::from_str(&node_ids_json).map_err(|error| {
            SkeinError::internal(format!("invalid stored mesh node ids: {error}"))
        })?;
        Ok(Some(StoredMeshGroup {
            network_id: NetworkId::parse(&network_id)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            group_id: NetworkGroupId::parse(&group_id)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            group_name,
            node_ids,
            all_nodes: all_nodes != 0,
            updated_at: parse_timestamp("mesh group updated_at", &updated_at)?,
        }))
    }

    pub fn clear_mesh_group(&self) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute("DELETE FROM network_mesh_groups WHERE id = 1", [])
            .map_err(|error| SkeinError::internal(format!("clear mesh group: {error}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_group_round_trips_without_secret_columns() {
        let store = SqliteStore::open_in_memory().unwrap();
        assert!(store.load_mesh_group().unwrap().is_none());
        let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
        let group_id = NetworkGroupId::parse("ngrp_00000000000000000000000000000001").unwrap();
        let group = StoredMeshGroup {
            network_id: network_id.clone(),
            group_id: group_id.clone(),
            group_name: "mesh-office".to_owned(),
            node_ids: vec![
                NodeId::parse("node_00000000000000000000000000000001").unwrap(),
                NodeId::parse("node_00000000000000000000000000000002").unwrap(),
            ],
            all_nodes: false,
            updated_at: Utc::now(),
        };
        store.save_mesh_group(&group).unwrap();
        let loaded = store.load_mesh_group().unwrap().unwrap();
        assert_eq!(loaded.network_id, network_id);
        assert_eq!(loaded.group_id, group_id);
        assert_eq!(loaded.group_name, "mesh-office");
        assert_eq!(loaded.node_ids, group.node_ids);
        assert!(!loaded.all_nodes);

        let schema: String = store
            .lock_connection()
            .unwrap()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'network_mesh_groups'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        for forbidden in [
            "admin_key",
            "admin_cert",
            "private_key",
            "token",
            "password",
        ] {
            assert!(
                !schema.contains(forbidden),
                "local mesh group table must not contain secret column `{forbidden}`"
            );
        }

        store.clear_mesh_group().unwrap();
        assert!(store.load_mesh_group().unwrap().is_none());
    }
}
