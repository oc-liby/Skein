//! Persisted local network node configuration (never enrollment tokens or
//! node private keys).

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use skein_types::{
    DirectMode, HostId, LoopbackServiceProxy, NetworkGroupId, NetworkId, NetworkServer,
    NetworkServerId, NodeId, SkeinError, SkeinResult,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredNetworkServerTunnel {
    pub server_id: NetworkServerId,
    pub ssh_host_id: HostId,
    pub admin_remote_host: String,
    pub admin_remote_port: u16,
    pub tunnel_local_port: u16,
}

impl SqliteStore {
    pub fn list_network_servers(&self) -> SkeinResult<Vec<NetworkServer>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, name, coordination_url, relay_url,
                        failover_coordination_urls_json, failover_relay_urls_json, ca_file,
                        network_id, network_name, admin_url, admin_cert_file, admin_key_file,
                        admin_ca_file, created_at, updated_at
                 FROM network_servers
                 ORDER BY name COLLATE NOCASE, id",
            )
            .map_err(|error| {
                SkeinError::internal(format!("prepare network servers list: {error}"))
            })?;
        let rows = statement
            .query_map([], NetworkServerRow::from_row)
            .map_err(|error| SkeinError::internal(format!("query network servers: {error}")))?;
        let mut servers = Vec::new();
        for row in rows {
            let row = row.map_err(|error| {
                SkeinError::internal(format!("read network server row: {error}"))
            })?;
            servers.push(NetworkServerRow::into_server(row)?);
        }
        Ok(servers)
    }

    pub fn get_network_server(&self, id: &NetworkServerId) -> SkeinResult<Option<NetworkServer>> {
        let connection = self.lock_connection()?;
        let row = connection
            .query_row(
                "SELECT id, name, coordination_url, relay_url,
                        failover_coordination_urls_json, failover_relay_urls_json, ca_file,
                        network_id, network_name, admin_url, admin_cert_file, admin_key_file,
                        admin_ca_file, created_at, updated_at
                 FROM network_servers WHERE id = ?1",
                params![id.as_str()],
                NetworkServerRow::from_row,
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("load network server: {error}")))?;
        row.map(NetworkServerRow::into_server).transpose()
    }

    pub fn insert_network_server(&self, server: &NetworkServer) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        insert_network_server_row(&connection, server, None)
    }

    pub fn insert_network_server_with_tunnel(
        &self,
        server: &NetworkServer,
        tunnel: &StoredNetworkServerTunnel,
    ) -> SkeinResult<()> {
        if tunnel.server_id != server.id {
            return Err(SkeinError::internal(
                "network server tunnel metadata does not match server id",
            ));
        }
        let connection = self.lock_connection()?;
        insert_network_server_row(&connection, server, Some(tunnel))
    }

    pub fn list_network_server_tunnels(&self) -> SkeinResult<Vec<StoredNetworkServerTunnel>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, ssh_host_id, admin_remote_host, admin_remote_port,
                        tunnel_local_port
                 FROM network_servers
                 WHERE ssh_host_id IS NOT NULL
                   AND admin_remote_host IS NOT NULL
                   AND admin_remote_port IS NOT NULL
                   AND tunnel_local_port IS NOT NULL
                 ORDER BY id",
            )
            .map_err(|error| {
                SkeinError::internal(format!("prepare server tunnels list: {error}"))
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query server tunnels: {error}")))?;
        let mut tunnels = Vec::new();
        for row in rows {
            let (server_id, host_id, remote_host, remote_port, local_port) =
                row.map_err(|error| {
                    SkeinError::internal(format!("read server tunnel row: {error}"))
                })?;
            tunnels.push(StoredNetworkServerTunnel {
                server_id: NetworkServerId::parse(&server_id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                ssh_host_id: HostId::parse(&host_id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                admin_remote_host: remote_host,
                admin_remote_port: u16::try_from(remote_port).map_err(|_| {
                    SkeinError::internal(format!(
                        "stored server admin_remote_port is out of range: {remote_port}"
                    ))
                })?,
                tunnel_local_port: u16::try_from(local_port).map_err(|_| {
                    SkeinError::internal(format!(
                        "stored server tunnel_local_port is out of range: {local_port}"
                    ))
                })?,
            });
        }
        Ok(tunnels)
    }

    pub fn update_network_server_tunnel_local_port(
        &self,
        id: &NetworkServerId,
        local_port: u16,
        admin_url: &str,
    ) -> SkeinResult<bool> {
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "UPDATE network_servers
                 SET tunnel_local_port = ?2, admin_url = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![
                    id.as_str(),
                    i64::from(local_port),
                    admin_url,
                    format_timestamp(Utc::now()),
                ],
            )
            .map_err(|error| {
                SkeinError::internal(format!("update network server tunnel port: {error}"))
            })?;
        Ok(changed > 0)
    }

    pub fn update_network_server(&self, server: &NetworkServer) -> SkeinResult<bool> {
        let encoded = encode_network_server(server)?;
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "UPDATE network_servers SET
                    name = ?2,
                    coordination_url = ?3,
                    relay_url = ?4,
                    failover_coordination_urls_json = ?5,
                    failover_relay_urls_json = ?6,
                    ca_file = ?7,
                    network_id = ?8,
                    network_name = ?9,
                    admin_url = ?10,
                    admin_cert_file = ?11,
                    admin_key_file = ?12,
                    admin_ca_file = ?13,
                    updated_at = ?14
                 WHERE id = ?1",
                params![
                    server.id.as_str(),
                    encoded.name,
                    encoded.coordination_url,
                    encoded.relay_url,
                    encoded.failover_coordination_urls_json,
                    encoded.failover_relay_urls_json,
                    encoded.ca_file,
                    encoded.network_id,
                    encoded.network_name,
                    encoded.admin_url,
                    encoded.admin_cert_file,
                    encoded.admin_key_file,
                    encoded.admin_ca_file,
                    encoded.updated_at,
                ],
            )
            .map_err(|error| SkeinError::internal(format!("update network server: {error}")))?;
        Ok(changed > 0)
    }

    pub fn delete_network_server(&self, id: &NetworkServerId) -> SkeinResult<bool> {
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "DELETE FROM network_servers WHERE id = ?1",
                params![id.as_str()],
            )
            .map_err(|error| SkeinError::internal(format!("delete network server: {error}")))?;
        Ok(changed > 0)
    }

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

struct NetworkServerRow {
    id: String,
    name: String,
    coordination_url: String,
    relay_url: Option<String>,
    failover_coordination_urls_json: String,
    failover_relay_urls_json: String,
    ca_file: Option<String>,
    network_id: Option<String>,
    network_name: Option<String>,
    admin_url: Option<String>,
    admin_cert_file: Option<String>,
    admin_key_file: Option<String>,
    admin_ca_file: Option<String>,
    created_at: String,
    updated_at: String,
}

impl NetworkServerRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            coordination_url: row.get(2)?,
            relay_url: row.get(3)?,
            failover_coordination_urls_json: row.get(4)?,
            failover_relay_urls_json: row.get(5)?,
            ca_file: row.get(6)?,
            network_id: row.get(7)?,
            network_name: row.get(8)?,
            admin_url: row.get(9)?,
            admin_cert_file: row.get(10)?,
            admin_key_file: row.get(11)?,
            admin_ca_file: row.get(12)?,
            created_at: row.get(13)?,
            updated_at: row.get(14)?,
        })
    }

    fn into_server(self) -> SkeinResult<NetworkServer> {
        let failover_coordination_urls =
            serde_json::from_str(&self.failover_coordination_urls_json).map_err(|error| {
                SkeinError::internal(format!("invalid stored server failover URLs: {error}"))
            })?;
        let failover_relay_urls =
            serde_json::from_str(&self.failover_relay_urls_json).map_err(|error| {
                SkeinError::internal(format!(
                    "invalid stored server failover relay URLs: {error}"
                ))
            })?;
        let network_id = self
            .network_id
            .as_deref()
            .map(NetworkId::parse)
            .transpose()
            .map_err(|error| SkeinError::internal(error.to_string()))?;
        Ok(NetworkServer {
            id: NetworkServerId::parse(&self.id)
                .map_err(|error| SkeinError::internal(error.to_string()))?,
            name: self.name,
            coordination_url: self.coordination_url,
            relay_url: self.relay_url,
            failover_coordination_urls,
            failover_relay_urls,
            ca_file: self.ca_file,
            network_id,
            network_name: self.network_name,
            admin_url: self.admin_url,
            admin_cert_file: self.admin_cert_file,
            admin_key_file: self.admin_key_file,
            admin_ca_file: self.admin_ca_file,
            created_at: parse_timestamp("network server created_at", &self.created_at)?,
            updated_at: parse_timestamp("network server updated_at", &self.updated_at)?,
        })
    }
}

struct EncodedNetworkServer {
    name: String,
    coordination_url: String,
    relay_url: Option<String>,
    failover_coordination_urls_json: String,
    failover_relay_urls_json: String,
    ca_file: Option<String>,
    network_id: Option<String>,
    network_name: Option<String>,
    admin_url: Option<String>,
    admin_cert_file: Option<String>,
    admin_key_file: Option<String>,
    admin_ca_file: Option<String>,
    created_at: String,
    updated_at: String,
}

fn encode_network_server(server: &NetworkServer) -> SkeinResult<EncodedNetworkServer> {
    let failover_coordination_urls_json = serde_json::to_string(&server.failover_coordination_urls)
        .map_err(|error| {
            SkeinError::internal(format!("serialize server failover URLs: {error}"))
        })?;
    let failover_relay_urls_json =
        serde_json::to_string(&server.failover_relay_urls).map_err(|error| {
            SkeinError::internal(format!("serialize server failover relay URLs: {error}"))
        })?;
    Ok(EncodedNetworkServer {
        name: server.name.clone(),
        coordination_url: server.coordination_url.clone(),
        relay_url: server.relay_url.clone(),
        failover_coordination_urls_json,
        failover_relay_urls_json,
        ca_file: server.ca_file.clone(),
        network_id: server.network_id.as_ref().map(|id| id.as_str().to_owned()),
        network_name: server.network_name.clone(),
        admin_url: server.admin_url.clone(),
        admin_cert_file: server.admin_cert_file.clone(),
        admin_key_file: server.admin_key_file.clone(),
        admin_ca_file: server.admin_ca_file.clone(),
        created_at: format_timestamp(server.created_at),
        updated_at: format_timestamp(server.updated_at),
    })
}

fn insert_network_server_row(
    connection: &rusqlite::Connection,
    server: &NetworkServer,
    tunnel: Option<&StoredNetworkServerTunnel>,
) -> SkeinResult<()> {
    let encoded = encode_network_server(server)?;
    connection
        .execute(
            "INSERT INTO network_servers
                (id, name, coordination_url, relay_url, failover_coordination_urls_json,
                 failover_relay_urls_json, ca_file, network_id, network_name, admin_url,
                 admin_cert_file, admin_key_file, admin_ca_file, ssh_host_id,
                 admin_remote_host, admin_remote_port, tunnel_local_port, created_at,
                 updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                     ?16, ?17, ?18, ?19)",
            params![
                server.id.as_str(),
                encoded.name,
                encoded.coordination_url,
                encoded.relay_url,
                encoded.failover_coordination_urls_json,
                encoded.failover_relay_urls_json,
                encoded.ca_file,
                encoded.network_id,
                encoded.network_name,
                encoded.admin_url,
                encoded.admin_cert_file,
                encoded.admin_key_file,
                encoded.admin_ca_file,
                tunnel.map(|value| value.ssh_host_id.as_str()),
                tunnel.map(|value| value.admin_remote_host.as_str()),
                tunnel.map(|value| i64::from(value.admin_remote_port)),
                tunnel.map(|value| i64::from(value.tunnel_local_port)),
                encoded.created_at,
                encoded.updated_at,
            ],
        )
        .map_err(|error| SkeinError::internal(format!("insert network server: {error}")))?;
    Ok(())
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

    #[test]
    fn network_server_profiles_round_trip_paths_without_secret_columns() {
        let store = SqliteStore::open_in_memory().unwrap();
        let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
        let now = Utc::now();
        let server = NetworkServer {
            id: NetworkServerId::new(),
            name: "office".to_owned(),
            coordination_url: "quic://coord.example:7443".to_owned(),
            relay_url: Some("quic://relay.example:7444".to_owned()),
            failover_coordination_urls: vec!["quic://coord-b.example:7443".to_owned()],
            failover_relay_urls: vec!["quic://relay-b.example:7444".to_owned()],
            ca_file: Some("/keys/ca.crt".to_owned()),
            network_id: Some(network_id.clone()),
            network_name: Some("Office".to_owned()),
            admin_url: Some("https://127.0.0.1:7445".to_owned()),
            admin_cert_file: Some("/keys/admin.crt".to_owned()),
            admin_key_file: Some("/keys/admin.key".to_owned()),
            admin_ca_file: Some("/keys/admin-ca.crt".to_owned()),
            created_at: now,
            updated_at: now,
        };
        store.insert_network_server(&server).unwrap();

        let listed = store.list_network_servers().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, server.id);
        assert_eq!(listed[0].name, server.name);
        assert_eq!(
            listed[0].failover_coordination_urls,
            server.failover_coordination_urls
        );
        assert_eq!(listed[0].admin_key_file, server.admin_key_file);
        assert_eq!(
            listed[0].created_at.timestamp_millis(),
            server.created_at.timestamp_millis()
        );
        let loaded = store.get_network_server(&server.id).unwrap().unwrap();
        assert_eq!(loaded.id, server.id);
        assert_eq!(loaded.network_id, server.network_id);

        let mut updated = server.clone();
        updated.name = "office-2".to_owned();
        updated.admin_key_file = Some("/keys/admin-2.key".to_owned());
        updated.updated_at = Utc::now();
        assert!(store.update_network_server(&updated).unwrap());
        assert_eq!(
            store.get_network_server(&server.id).unwrap().unwrap().name,
            "office-2"
        );
        assert_eq!(
            store
                .get_network_server(&server.id)
                .unwrap()
                .unwrap()
                .admin_key_file
                .as_deref(),
            Some("/keys/admin-2.key")
        );

        let schema: String = store
            .lock_connection()
            .unwrap()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'network_servers'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        for forbidden in ["private_key_pem", "password", "token"] {
            assert!(
                !schema.contains(forbidden),
                "network server table must not contain secret column `{forbidden}`"
            );
        }
        assert!(schema.contains("admin_key_file"));

        assert!(store.delete_network_server(&server.id).unwrap());
        assert!(!store.delete_network_server(&server.id).unwrap());
        assert!(store.get_network_server(&server.id).unwrap().is_none());
    }

    #[test]
    fn network_server_tunnel_metadata_round_trips_and_clears_with_server() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let server = NetworkServer {
            id: NetworkServerId::new(),
            name: "managed".to_owned(),
            coordination_url: "quic://public.example:7443".to_owned(),
            relay_url: Some("quic://public.example:7444".to_owned()),
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            ca_file: Some("/data/servers/x/ca.crt".to_owned()),
            network_id: Some(NetworkId::new()),
            network_name: Some("default".to_owned()),
            admin_url: Some("https://127.0.0.1:40000".to_owned()),
            admin_cert_file: Some("/data/servers/x/admin.crt".to_owned()),
            admin_key_file: Some("/data/servers/x/admin.key".to_owned()),
            admin_ca_file: Some("/data/servers/x/admin-ca.crt".to_owned()),
            created_at: now,
            updated_at: now,
        };
        let tunnel = StoredNetworkServerTunnel {
            server_id: server.id.clone(),
            ssh_host_id: HostId::new(),
            admin_remote_host: "127.0.0.1".to_owned(),
            admin_remote_port: 7445,
            tunnel_local_port: 40000,
        };
        store
            .insert_network_server_with_tunnel(&server, &tunnel)
            .unwrap();
        assert_eq!(
            store.list_network_server_tunnels().unwrap(),
            vec![tunnel.clone()]
        );
        assert!(
            store
                .update_network_server_tunnel_local_port(
                    &server.id,
                    40001,
                    "https://127.0.0.1:40001",
                )
                .unwrap()
        );
        let updated = store.get_network_server(&server.id).unwrap().unwrap();
        assert_eq!(
            updated.admin_url.as_deref(),
            Some("https://127.0.0.1:40001")
        );
        assert_eq!(
            store.list_network_server_tunnels().unwrap()[0].tunnel_local_port,
            40001
        );
        assert!(store.delete_network_server(&server.id).unwrap());
        assert!(store.list_network_server_tunnels().unwrap().is_empty());
    }
}
