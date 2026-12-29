//! Daemon-owned local virtual-LAN node runtime, status snapshots, event
//! forwarding, and deployment/admin entrypoints.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha256};
use skein_agent::background::display_data_dir as agent_default_data_dir;
use skein_agent::identity::{NodeFiles, load_enrolled};
use skein_agent::install::{AgentRunCommand, render_agent_run_command};
use skein_agent::signaling::fetch_server_info;
use skein_agent::{
    NodeEvent, NodeRuntimeConfig, RunningNode, enroll_agent, render_install_command, start_node,
    validate_agent_config,
};
use skein_core::ssh::SshEngine;
use skein_core::{HealthRepository, HostRepository, OperationRepository};
use skein_network::crypto::parse_certificates_pem;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::AdminClient;
use skein_store::{SqliteStore, StoredMeshGroup, StoredNetworkConfig, StoredNetworkServerTunnel};
use skein_types::{
    AgentConfig, DirectMode, ErrorCode, EventEnvelope, HostId, NetworkConfig, NetworkConnectParams,
    NetworkGroup, NetworkGroupCreateParams, NetworkGroupDeleteParams, NetworkGroupDeleteResult,
    NetworkGroupList, NetworkGroupListParams, NetworkGroupUpdateParams, NetworkMeshGroup,
    NetworkNodeList, NetworkRuntimeState, NetworkServer, NetworkServerCreateParams,
    NetworkServerDeleteResult, NetworkServerDeployParams, NetworkServerId, NetworkServerList,
    NetworkServerNode, NetworkServerNodeList, NetworkServerNodesParams, NetworkServerUpdateParams,
    NetworkStatus, NetworkSummary, NetworkTestParams, NetworkTestResult, NetworkTokenCreateParams,
    NetworkTokenCreateResult, NodeAgentExportParams, NodeAgentExportResult, NodeEnrollParams,
    NodeEnrollResult, NodeId, NodeInstallCommandParams, NodeInstallCommandResult, NodeRevokeParams,
    NodeRevokeResult, NodeState, PathKind, PeerPathState, ServerEndpoints, SkeinError, SkeinResult,
    VirtualIpAllocation, VirtualIpList, VirtualIpView,
    events::topics,
    network::{MAX_NETWORK_GROUP_NAME_CHARS, MAX_NETWORK_GROUP_NODES},
    version::{AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN},
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::events::EventBus;

#[derive(Default)]
struct NetworkManagerState {
    running: Option<RunningNode>,
    event_task: Option<JoinHandle<()>>,
    starting: bool,
    last_error: Option<SkeinError>,
}

struct ServerTunnelEntry {
    task: JoinHandle<()>,
}

pub struct NetworkManager {
    store: Arc<SqliteStore>,
    events: EventBus,
    node_dir: PathBuf,
    state: Mutex<NetworkManagerState>,
    ssh_engine: Mutex<Option<Weak<SshEngine>>>,
    server_tunnels: Mutex<HashMap<NetworkServerId, ServerTunnelEntry>>,
}

#[derive(Debug)]
pub struct AgentExportPlan {
    pub platform: String,
    pub source_binary_path: PathBuf,
    pub target_path: PathBuf,
    pub directory: PathBuf,
    pub file_name: String,
    pub binary_bytes: u64,
    pub binary_sha256: String,
    pub ca_pem: String,
    pub default_data_dir: String,
    pub log_file_hint: String,
    pub stop_command_hint: String,
    pub network_id: skein_types::NetworkId,
    pub node_name: String,
    pub ca_file: Option<String>,
}

impl NetworkManager {
    pub fn new(store: Arc<SqliteStore>, events: EventBus, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            store,
            events,
            node_dir: data_dir.join("network"),
            state: Mutex::new(NetworkManagerState::default()),
            ssh_engine: Mutex::new(None),
            server_tunnels: Mutex::new(HashMap::new()),
        })
    }

    pub fn node_dir(&self) -> &PathBuf {
        &self.node_dir
    }

    fn data_dir(&self) -> &Path {
        self.node_dir.parent().unwrap_or(&self.node_dir)
    }

    pub(crate) fn server_data_dir(&self, server_id: &NetworkServerId) -> PathBuf {
        self.data_dir().join("servers").join(server_id.as_str())
    }

    pub fn attach_ssh_engine(&self, engine: Arc<SshEngine>) {
        if let Ok(mut state) = self.ssh_engine.lock() {
            *state = Some(Arc::downgrade(&engine));
        }
    }

    pub fn restore_server_tunnels(self: &Arc<Self>) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let tunnels = match manager.store.list_network_server_tunnels() {
                Ok(tunnels) => tunnels,
                Err(error) => {
                    tracing::warn!(
                        code = %error.code,
                        "failed to list saved server admin tunnels"
                    );
                    return;
                }
            };
            for tunnel in tunnels {
                let already_open = manager
                    .server_tunnels
                    .lock()
                    .map(|entries| entries.contains_key(&tunnel.server_id))
                    .unwrap_or(false);
                if already_open {
                    continue;
                }
                match manager
                    .open_server_tunnel(
                        &tunnel.ssh_host_id,
                        &tunnel.admin_remote_host,
                        tunnel.admin_remote_port,
                        Some(tunnel.tunnel_local_port),
                    )
                    .await
                {
                    Ok((local_port, task)) => {
                        let admin_url = format!("https://127.0.0.1:{local_port}");
                        if local_port != tunnel.tunnel_local_port
                            && let Err(error) =
                                manager.store.update_network_server_tunnel_local_port(
                                    &tunnel.server_id,
                                    local_port,
                                    &admin_url,
                                )
                        {
                            tracing::warn!(
                                code = %error.code,
                                server_id = %tunnel.server_id,
                                "failed to persist restored server tunnel port"
                            );
                        }
                        manager.keep_server_tunnel(tunnel.server_id, task);
                    }
                    Err(error) => {
                        tracing::warn!(
                            code = %error.code,
                            server_id = %tunnel.server_id,
                            "failed to restore server admin tunnel"
                        );
                    }
                }
            }
        });
    }

    pub(crate) async fn open_server_tunnel(
        &self,
        host_id: &HostId,
        remote_host: &str,
        remote_port: u16,
        preferred_local_port: Option<u16>,
    ) -> SkeinResult<(u16, JoinHandle<()>)> {
        let engine = self
            .ssh_engine
            .lock()
            .ok()
            .and_then(|state| state.as_ref().and_then(Weak::upgrade))
            .ok_or_else(|| SkeinError::internal("SSH engine is not attached for server tunnel"))?;
        let host = self.store.get_host(host_id)?;
        let connection = Arc::new(engine.connect(&host).await?);
        crate::server_deploy::start_local_admin_tunnel(
            connection,
            remote_host,
            remote_port,
            preferred_local_port,
        )
        .await
    }

    pub(crate) fn keep_server_tunnel(&self, server_id: NetworkServerId, task: JoinHandle<()>) {
        if let Ok(mut tunnels) = self.server_tunnels.lock()
            && let Some(previous) = tunnels.insert(server_id, ServerTunnelEntry { task })
        {
            previous.task.abort();
        }
    }

    pub fn close_server_tunnel(&self, server_id: &NetworkServerId) {
        if let Ok(mut tunnels) = self.server_tunnels.lock()
            && let Some(entry) = tunnels.remove(server_id)
        {
            entry.task.abort();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_deployed_server(
        &self,
        server_id: NetworkServerId,
        host_id: HostId,
        params: &NetworkServerDeployParams,
        files: &crate::server_deploy::DeployedServerFiles,
        admin_url: String,
        admin_remote_host: String,
        admin_remote_port: u16,
        tunnel_local_port: u16,
    ) -> SkeinResult<NetworkServer> {
        let input = NetworkServerCreateParams {
            name: params.name.clone(),
            coordination_url: files.report.coordination_url.clone(),
            relay_url: files.report.relay_url.clone(),
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            ca_file: Some(files.local_ca_file.clone()),
            network_id: Some(files.network_id.clone()),
            network_name: Some(files.network_name.clone()),
            admin_url: Some(admin_url),
            admin_cert_file: Some(files.local_admin_cert_file.clone()),
            admin_key_file: Some(files.local_admin_key_file.clone()),
            admin_ca_file: Some(files.local_admin_ca_file.clone()),
        };
        let normalized = normalize_network_server_config(&input)?;
        let now = Utc::now();
        let server = normalized.into_server(server_id.clone(), now, now);
        let tunnel = StoredNetworkServerTunnel {
            server_id,
            ssh_host_id: host_id,
            admin_remote_host,
            admin_remote_port,
            tunnel_local_port,
        };
        self.store
            .insert_network_server_with_tunnel(&server, &tunnel)?;
        Ok(server)
    }

    pub fn stored_config(&self) -> SkeinResult<Option<StoredNetworkConfig>> {
        self.store.load_network_config()
    }

    pub fn status(&self) -> NetworkStatus {
        let (mut status, last_error, starting) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(running) = &state.running {
                (running.status(), state.last_error.clone(), false)
            } else {
                (
                    offline_status(&self.store, &self.node_dir),
                    state.last_error.clone(),
                    state.starting,
                )
            }
        };
        if let Some(stored) = self.store.load_network_config().ok().flatten() {
            status.network_id = Some(stored.network_id);
            status.server = Some(ServerEndpoints {
                coordination_url: stored.coordination_url,
                relay_url: stored.relay_url,
                failover_coordination_urls: stored.failover_coordination_urls,
                failover_relay_urls: stored.failover_relay_urls,
            });
        }
        if let Ok(Some(group)) = self.store.load_mesh_group()
            && status
                .network_id
                .as_ref()
                .is_none_or(|network_id| network_id == &group.network_id)
        {
            status.mesh_group = Some(NetworkMeshGroup {
                group_id: group.group_id,
                name: group.group_name,
                node_ids: group.node_ids,
                all_nodes: group.all_nodes,
                updated_at: group.updated_at,
            });
        }
        if status.runtime == NetworkRuntimeState::Disconnected && starting {
            status.runtime = NetworkRuntimeState::Connecting;
        }
        if status.last_error.is_none() {
            status.last_error = last_error;
        }
        if let Ok(seq) = HealthRepository::event_seq(self.store.as_ref()) {
            status.seq = seq;
        }
        status.updated_at = Utc::now();
        status
    }

    pub fn list_nodes(&self) -> NetworkNodeList {
        NetworkNodeList {
            items: self.status().nodes,
        }
    }

    pub fn list_vips(&self) -> VirtualIpList {
        let status = self.status();
        let items = status
            .nodes
            .into_iter()
            .filter_map(|node| {
                node.virtual_ip.map(|address| VirtualIpView {
                    network_id: node.network_id,
                    node_id: node.node_id,
                    node_name: node.node_name,
                    address,
                    online: node.online,
                })
            })
            .collect();
        VirtualIpList { items }
    }

    pub fn list_network_servers(&self) -> SkeinResult<NetworkServerList> {
        Ok(NetworkServerList {
            items: self.store.list_network_servers()?,
        })
    }

    pub fn get_network_server(&self, id: &NetworkServerId) -> SkeinResult<Option<NetworkServer>> {
        self.store.get_network_server(id)
    }

    pub fn validate_network_server_create(
        &self,
        params: &NetworkServerCreateParams,
    ) -> SkeinResult<()> {
        normalize_network_server_config(params).map(|_| ())
    }

    pub fn validate_network_server_update(
        &self,
        params: &NetworkServerUpdateParams,
    ) -> SkeinResult<()> {
        self.store.get_network_server(&params.id)?.ok_or_else(|| {
            SkeinError::not_found(format!("network server {} not found", params.id))
        })?;
        normalize_network_server_config(&network_server_input_from_update(params)).map(|_| ())
    }

    pub fn create_network_server(
        &self,
        params: NetworkServerCreateParams,
    ) -> SkeinResult<NetworkServer> {
        let normalized = normalize_network_server_config(&params)?;
        let now = Utc::now();
        let server = normalized.into_server(NetworkServerId::new(), now, now);
        self.store.insert_network_server(&server)?;
        Ok(server)
    }

    pub fn update_network_server(
        &self,
        params: NetworkServerUpdateParams,
    ) -> SkeinResult<NetworkServer> {
        let normalized =
            normalize_network_server_config(&network_server_input_from_update(&params))?;
        let existing = self.store.get_network_server(&params.id)?.ok_or_else(|| {
            SkeinError::not_found(format!("network server {} not found", params.id))
        })?;
        let server = normalized.into_server(existing.id, existing.created_at, Utc::now());
        if !self.store.update_network_server(&server)? {
            return Err(SkeinError::not_found(format!(
                "network server {} not found",
                server.id
            )));
        }
        Ok(server)
    }

    pub fn delete_network_server(
        &self,
        id: &NetworkServerId,
    ) -> SkeinResult<NetworkServerDeleteResult> {
        self.close_server_tunnel(id);
        if self.store.get_network_server(id)?.is_none() {
            return Err(SkeinError::not_found(format!(
                "network server {id} not found"
            )));
        }
        remove_server_credentials_dir(&self.server_data_dir(id))?;
        if !self.store.delete_network_server(id)? {
            return Err(SkeinError::not_found(format!(
                "network server {id} not found"
            )));
        }
        Ok(NetworkServerDeleteResult {
            id: id.clone(),
            deleted: true,
        })
    }

    pub fn validate_connect(
        &self,
        params: &NetworkConnectParams,
    ) -> SkeinResult<StoredNetworkConfig> {
        if self.is_busy() {
            return Err(SkeinError::conflict(
                "virtual-LAN node is already connected or connecting",
            ));
        }
        validate_mesh_selection(params)?;
        let config = connect_params_to_agent(params, &self.node_dir);
        validate_agent_config(&config)?;
        if params.service_proxies.iter().any(|proxy| proxy.enabled) && !params.enable_tun {
            return Err(SkeinError::validation(
                "service_proxies require the virtual network interface; enable TUN or remove them",
            ));
        }
        if let Some(pem) = &params.ca_cert_pem {
            parse_certificates_pem(pem)?;
        }
        if params.enrollment_token.is_none() && !NodeFiles::new(&self.node_dir).is_enrolled() {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node is not enrolled; provide an enrollment_token for the first connection",
            ));
        }
        if params.enrollment_token.is_some() || !NodeFiles::new(&self.node_dir).is_enrolled() {
            resolve_ca_pem(
                &self.node_dir,
                params.ca_cert_pem.as_deref(),
                params.ca_file.as_deref(),
            )?;
        }
        let stored = StoredNetworkConfig {
            network_id: params.network_id.clone(),
            node_name: params.node_name.clone(),
            coordination_url: params.coordination_url.clone(),
            relay_url: params.relay_url.clone(),
            failover_coordination_urls: params.failover_coordination_urls.clone(),
            failover_relay_urls: params.failover_relay_urls.clone(),
            service_proxies: params.service_proxies.clone(),
            ca_file: params.ca_file.clone(),
            ca_cert_pem: params.ca_cert_pem.clone(),
            interface_name: params.interface_name.clone(),
            listen_port: params.listen_port,
            direct_mode: params.direct_mode,
            enable_tun: params.enable_tun,
            auto_connect: params.auto_connect,
            updated_at: Utc::now(),
        };
        Ok(stored)
    }

    pub fn prepare_connect(
        &self,
        params: &NetworkConnectParams,
    ) -> SkeinResult<StoredNetworkConfig> {
        let stored = self.validate_connect(params)?;
        self.store.save_network_config(&stored)?;
        Ok(stored)
    }

    /// Enrolls the local node when necessary and upserts the selected small
    /// mesh group through the admin mTLS plane. Admin credentials are used
    /// only for this call and are never persisted or logged.
    pub async fn ensure_mesh_group(
        &self,
        params: &NetworkConnectParams,
    ) -> SkeinResult<Option<NetworkGroup>> {
        let (selected, requested_name) = validate_mesh_selection(params)?;
        if selected.is_empty() {
            return Ok(None);
        }
        let server_url = params
            .server_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                SkeinError::validation(
                    "selecting nodes requires server_url for admin-authenticated group management",
                )
            })?;
        let admin_cert = params
            .admin_cert_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SkeinError::validation("admin_cert_file is required"))?;
        let admin_key = params
            .admin_key_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SkeinError::validation("admin_key_file is required"))?;
        let admin_ca = params
            .admin_ca_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SkeinError::validation("admin_ca_file is required"))?;

        let files = NodeFiles::new(&self.node_dir);
        let local_node_id = if files.is_enrolled() {
            load_enrolled(&files)?.node_id
        } else {
            let token = params.enrollment_token.as_deref().ok_or_else(|| {
                SkeinError::new(
                    ErrorCode::AuthFailed,
                    "node is not enrolled; provide an enrollment_token for the first connection",
                )
            })?;
            let ca_pem = resolve_ca_pem(
                &self.node_dir,
                params.ca_cert_pem.as_deref(),
                params.ca_file.as_deref(),
            )?;
            let agent = connect_params_to_agent(params, &self.node_dir);
            let enrolled = enroll_agent(
                agent,
                self.node_dir.clone(),
                ca_pem,
                token,
                params.enable_tun,
                &ClientRuntimeConfig::default(),
            )
            .await?;
            enrolled.node_id
        };

        let nodes = AdminClient::list_nodes_for_network(
            server_url,
            admin_cert,
            admin_key,
            admin_ca,
            &params.network_id,
        )
        .await?;
        let known: BTreeSet<NodeId> = nodes.into_iter().map(|node| node.node_id).collect();
        if !known.contains(&local_node_id) {
            return Err(SkeinError::not_found(
                "local node is not registered on the server; check network_id or re-enroll",
            ));
        }
        for node_id in &selected {
            if !known.contains(node_id) {
                return Err(SkeinError::validation(format!(
                    "selected node {node_id} is not registered in network {}",
                    params.network_id
                )));
            }
        }
        let mut members = BTreeSet::new();
        members.insert(local_node_id);
        members.extend(selected);
        if members.len() > MAX_NETWORK_GROUP_NODES {
            return Err(SkeinError::validation(format!(
                "a mesh group supports at most {MAX_NETWORK_GROUP_NODES} nodes including the local node"
            )));
        }
        let members: Vec<NodeId> = members.into_iter().collect();
        let name = match requested_name {
            Some(name) => name,
            None => derived_mesh_group_name(&params.network_id, &members),
        };
        let groups = AdminClient::list_groups(
            server_url,
            admin_cert,
            admin_key,
            admin_ca,
            &params.network_id,
        )
        .await?;
        let existing = groups
            .into_iter()
            .find(|group| group.name.eq_ignore_ascii_case(&name));
        let group = match existing {
            Some(existing) if existing.all_nodes => {
                return Err(SkeinError::conflict(
                    "cannot replace an explicit all-nodes group from network.connect",
                ));
            }
            Some(existing) if existing.node_ids == members => existing,
            Some(existing) => {
                AdminClient::update_group(
                    server_url,
                    admin_cert,
                    admin_key,
                    admin_ca,
                    &params.network_id,
                    &existing.id,
                    None,
                    Some(&members),
                    Some(false),
                    Some(existing.revision),
                )
                .await?
            }
            None => {
                AdminClient::create_group(
                    server_url,
                    admin_cert,
                    admin_key,
                    admin_ca,
                    &params.network_id,
                    &name,
                    &members,
                    false,
                )
                .await?
            }
        };
        let stored = StoredMeshGroup {
            network_id: params.network_id.clone(),
            group_id: group.id.clone(),
            group_name: group.name.clone(),
            node_ids: group.node_ids.clone(),
            all_nodes: group.all_nodes,
            updated_at: group.updated_at,
        };
        self.store.save_mesh_group(&stored)?;
        Ok(Some(group))
    }

    pub async fn server_nodes(
        &self,
        params: NetworkServerNodesParams,
    ) -> SkeinResult<NetworkServerNodeList> {
        let nodes = AdminClient::list_nodes_for_network(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.network_id,
        )
        .await?;
        let mut items: Vec<NetworkServerNode> = nodes
            .into_iter()
            .filter(|node| node.network_id == params.network_id)
            .map(|node| NetworkServerNode {
                node_id: node.node_id,
                node_name: node.node_name,
                online: node.online,
                virtual_ip: node.virtual_ip,
            })
            .collect();
        items.sort_by(|left, right| {
            right
                .online
                .cmp(&left.online)
                .then_with(|| {
                    left.node_name
                        .to_lowercase()
                        .cmp(&right.node_name.to_lowercase())
                })
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        Ok(NetworkServerNodeList {
            network_id: params.network_id,
            items,
        })
    }

    pub async fn group_list(
        &self,
        params: NetworkGroupListParams,
    ) -> SkeinResult<NetworkGroupList> {
        let items = AdminClient::list_groups(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.network_id,
        )
        .await?;
        Ok(NetworkGroupList { items })
    }

    pub async fn group_create(
        &self,
        params: NetworkGroupCreateParams,
    ) -> SkeinResult<NetworkGroup> {
        AdminClient::create_group(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.network_id,
            &params.name,
            &params.node_ids,
            params.all_nodes,
        )
        .await
    }

    pub async fn group_update(
        &self,
        params: NetworkGroupUpdateParams,
    ) -> SkeinResult<NetworkGroup> {
        AdminClient::update_group(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.network_id,
            &params.group_id,
            params.name.as_deref(),
            params.node_ids.as_deref(),
            params.all_nodes,
            params.expected_revision,
        )
        .await
    }

    pub async fn group_delete(
        &self,
        params: NetworkGroupDeleteParams,
    ) -> SkeinResult<NetworkGroupDeleteResult> {
        let response = AdminClient::delete_group(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.network_id,
            &params.group_id,
            params.expected_revision,
        )
        .await?;
        Ok(NetworkGroupDeleteResult {
            group_id: response.group_id,
            deleted: response.deleted,
        })
    }

    pub async fn connect_runtime(
        &self,
        params: NetworkConnectParams,
        mut cancel_rx: oneshot::Receiver<()>,
    ) -> SkeinResult<NetworkStatus> {
        let agent = connect_params_to_agent(&params, &self.node_dir);
        let ca_pem = resolve_ca_pem(
            &self.node_dir,
            params.ca_cert_pem.as_deref(),
            params.ca_file.as_deref(),
        )
        .ok();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.running.is_some() || state.starting {
                return Err(SkeinError::conflict(
                    "virtual-LAN node is already connected or connecting",
                ));
            }
            state.starting = true;
            state.last_error = None;
        }
        let (event_tx, event_rx) = mpsc::unbounded_channel::<NodeEvent>();
        let node_result = tokio::select! {
            _ = &mut cancel_rx => {
                self.clear_starting(None);
                return Err(SkeinError::new(ErrorCode::Cancelled, "network connect cancelled"));
            }
            result = start_node(NodeRuntimeConfig {
                agent,
                data_dir: self.node_dir.clone(),
                ca_cert_pem: ca_pem,
                enrollment_token: params.enrollment_token.clone(),
                enable_tun: params.enable_tun,
                runtime: ClientRuntimeConfig::default(),
                events: Some(event_tx),
                received_packets: None,
            }) => result,
        };
        let node = match node_result {
            Ok(node) => node,
            Err(error) => {
                self.clear_starting(Some(error.clone()));
                return Err(error);
            }
        };
        let connected = tokio::select! {
            _ = &mut cancel_rx => {
                node.shutdown().await;
                self.clear_starting(None);
                return Err(SkeinError::new(ErrorCode::Cancelled, "network connect cancelled"));
            }
            result = node.wait_connected(Duration::from_secs(30)) => result,
        };
        let status = match connected {
            Ok(status) => status,
            Err(error) => {
                node.shutdown().await;
                self.clear_starting(Some(error.clone()));
                return Err(error);
            }
        };
        let forwarder =
            spawn_event_forwarder(Arc::clone(&self.store), self.events.clone(), event_rx);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.running = Some(node);
            state.event_task = Some(forwarder);
            state.starting = false;
            state.last_error = None;
        }
        let _ = status;
        Ok(self.status())
    }

    fn clear_starting(&self, error: Option<SkeinError>) {
        if let Ok(mut state) = self.state.lock() {
            state.starting = false;
            state.last_error = error;
        }
    }

    /// Stops the running node and event forwarder without changing the
    /// persisted auto-connect preference. Used by graceful daemon shutdown so
    /// a later restart can restore an opted-in network.
    pub async fn stop_runtime(&self) {
        let (running, event_task) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.starting = false;
            state.last_error = None;
            (state.running.take(), state.event_task.take())
        };
        if let Some(node) = running {
            node.shutdown().await;
        }
        if let Some(mut task) = event_task
            && tokio::time::timeout(Duration::from_millis(500), &mut task)
                .await
                .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }

    pub async fn disconnect(&self) -> SkeinResult<NetworkStatus> {
        self.stop_runtime().await;
        self.store.set_network_auto_connect(false)?;
        Ok(self.status())
    }

    pub fn set_direct_mode(&self, mode: DirectMode) -> SkeinResult<NetworkStatus> {
        {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(running) = &state.running {
                running.set_direct_mode(mode);
            }
        }
        if let Some(mut stored) = self.store.load_network_config()? {
            stored.direct_mode = mode;
            stored.updated_at = Utc::now();
            self.store.save_network_config(&stored)?;
        }
        Ok(self.status())
    }

    pub fn is_busy(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.running.is_some() || state.starting)
            .unwrap_or(false)
    }

    pub async fn auto_connect(self: &Arc<Self>) {
        let Some(stored) = self.store.load_network_config().ok().flatten() else {
            return;
        };
        if !stored.auto_connect || !NodeFiles::new(&self.node_dir).is_enrolled() {
            return;
        }
        let stored_group = self
            .store
            .load_mesh_group()
            .ok()
            .flatten()
            .filter(|group| group.network_id == stored.network_id);
        let params = NetworkConnectParams {
            network_id: stored.network_id,
            node_name: stored.node_name,
            coordination_url: stored.coordination_url,
            relay_url: stored.relay_url,
            failover_coordination_urls: stored.failover_coordination_urls,
            failover_relay_urls: stored.failover_relay_urls,
            ca_file: stored.ca_file,
            ca_cert_pem: stored.ca_cert_pem,
            enrollment_token: None,
            interface_name: stored.interface_name,
            listen_port: stored.listen_port,
            direct_mode: stored.direct_mode,
            enable_tun: stored.enable_tun,
            auto_connect: true,
            service_proxies: stored.service_proxies,
            selected_node_ids: stored_group
                .as_ref()
                .map(|group| group.node_ids.clone())
                .unwrap_or_default(),
            network_group: stored_group.map(|group| group.group_name),
            server_url: None,
            admin_cert_file: None,
            admin_key_file: None,
            admin_ca_file: None,
        };
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let (_never_tx, never_rx) = oneshot::channel();
            if let Err(error) = manager.connect_runtime(params, never_rx).await {
                tracing::warn!(code = %error.code, "automatic network reconnect failed");
            }
        });
    }

    pub async fn token_create(
        &self,
        params: NetworkTokenCreateParams,
    ) -> SkeinResult<NetworkTokenCreateResult> {
        if params.ttl_seconds == 0 || params.ttl_seconds > 3600 {
            return Err(SkeinError::validation(
                "ttl_seconds must be between 1 and 3600",
            ));
        }
        let token = AdminClient::create_token(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            params.network_id,
            &params.tenant_id,
            params.node_name,
            params.ttl_seconds,
        )
        .await?;
        Ok(NetworkTokenCreateResult {
            token_id: token.token_id,
            token: token.token,
            network_id: token.network_id,
            tenant_id: token.tenant_id,
            expires_at: token.expires_at,
            max_uses: token.max_uses,
        })
    }

    pub async fn node_revoke(&self, params: NodeRevokeParams) -> SkeinResult<NodeRevokeResult> {
        let response = AdminClient::revoke_node(
            &params.server_url,
            &params.admin_cert_file,
            &params.admin_key_file,
            &params.admin_ca_file,
            &params.node_id,
        )
        .await?;
        Ok(NodeRevokeResult {
            node_id: response.node_id,
            revoked: response.revoked,
            revoked_at: response.revoked_at,
        })
    }

    pub fn validate_test(&self, params: &NetworkTestParams) -> SkeinResult<()> {
        skein_agent::validate_endpoint_url("coordination_url", &params.coordination_url)?;
        if let Some(relay) = params.relay_url.as_deref() {
            let trimmed = relay.trim();
            if !trimmed.is_empty() {
                skein_agent::validate_endpoint_url("relay_url", trimmed)?;
            }
        }
        for (index, url) in params.failover_coordination_urls.iter().enumerate() {
            skein_agent::validate_endpoint_url(
                &format!("failover_coordination_urls[{index}]"),
                url,
            )?;
        }
        for (index, url) in params.failover_relay_urls.iter().enumerate() {
            skein_agent::validate_endpoint_url(&format!("failover_relay_urls[{index}]"), url)?;
        }
        if let Some(timeout) = params.timeout_ms
            && !(1_000..=30_000).contains(&timeout)
        {
            return Err(SkeinError::validation(
                "timeout_ms must be between 1000 and 30000",
            ));
        }
        Ok(())
    }

    pub fn validate_test_ca(&self, params: &NetworkTestParams) -> SkeinResult<()> {
        let ca_pem = resolve_ca_pem(
            &self.node_dir,
            params.ca_cert_pem.as_deref(),
            params.ca_file.as_deref(),
        )?;
        parse_certificates_pem(&ca_pem)?;
        Ok(())
    }

    pub async fn test_server(&self, params: &NetworkTestParams) -> SkeinResult<NetworkTestResult> {
        self.validate_test(params)?;
        let ca_pem = resolve_ca_pem(
            &self.node_dir,
            params.ca_cert_pem.as_deref(),
            params.ca_file.as_deref(),
        )?;
        parse_certificates_pem(&ca_pem)?;
        let timeout = Duration::from_millis(params.timeout_ms.unwrap_or(10_000));
        let mut candidates = vec![params.coordination_url.trim().to_owned()];
        for url in &params.failover_coordination_urls {
            let trimmed = url.trim();
            if !trimmed.is_empty() && !candidates.iter().any(|existing| existing == trimmed) {
                candidates.push(trimmed.to_owned());
            }
        }
        let mut failures = Vec::new();
        for url in candidates {
            let started = Instant::now();
            match fetch_server_info(&url, &ca_pem, timeout).await {
                Ok(info) => {
                    if let Some(expected) = &params.network_id
                        && expected != &info.network_id
                    {
                        return Err(SkeinError::validation(format!(
                            "coordination server hosts network {}, not the configured {expected}",
                            info.network_id
                        )));
                    }
                    if info.protocol_max < AGENT_PROTOCOL_MIN
                        || info.protocol_min > AGENT_PROTOCOL_MAX
                    {
                        failures.push(format!(
                            "{url}: unsupported agent protocol range {}..={}",
                            info.protocol_min, info.protocol_max
                        ));
                        continue;
                    }
                    let latency_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    return Ok(NetworkTestResult {
                        ok: true,
                        coordination_url: url,
                        relay_url: params
                            .relay_url
                            .as_ref()
                            .map(|value| value.trim().to_owned())
                            .filter(|value| !value.is_empty()),
                        network_id: info.network_id,
                        network_name: info.network_name,
                        server_role: info.server_role,
                        server_version: info.server_version,
                        protocol_min: info.protocol_min,
                        protocol_max: info.protocol_max,
                        latency_ms,
                        checked_at: Utc::now(),
                        note: "Relay URL syntax was validated; relay reachability is verified when the node connects."
                            .to_owned(),
                    });
                }
                Err(error) => failures.push(format!("{url}: {}", error.message)),
            }
        }
        Err(SkeinError::unavailable(format!(
            "cannot reach coordination server: {}",
            failures.join("; ")
        )))
    }

    pub fn plan_agent_export(
        &self,
        params: &NodeAgentExportParams,
    ) -> SkeinResult<AgentExportPlan> {
        crate::deploy::validate_node_name(&params.node_name)?;
        crate::deploy::validate_enrollment_token(params.enrollment_token.trim())?;
        let ca_pem = resolve_ca_pem(
            &self.node_dir,
            params.ca_cert_pem.as_deref(),
            params.ca_file.as_deref(),
        )?;
        parse_certificates_pem(&ca_pem)?;
        let source_binary_path = crate::deploy::locate_agent_binary(
            params.agent_binary_path.as_deref(),
            params.platform.as_deref(),
        )?;
        let platform = crate::deploy::detect_agent_binary_platform(&source_binary_path)?.to_owned();
        let default_data_dir = agent_default_data_dir(&platform).to_owned();
        let relay_url = params
            .relay_url
            .as_ref()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let normalize_urls = |urls: &[String]| -> Vec<String> {
            let mut output = Vec::new();
            for url in urls {
                let trimmed = url.trim();
                if !trimmed.is_empty() && !output.iter().any(|existing| existing == trimmed) {
                    output.push(trimmed.to_owned());
                }
            }
            output
        };
        let config = AgentConfig {
            server: ServerEndpoints {
                coordination_url: params.coordination_url.trim().to_owned(),
                relay_url,
                failover_coordination_urls: normalize_urls(&params.failover_coordination_urls),
                failover_relay_urls: normalize_urls(&params.failover_relay_urls),
            },
            network_id: params.network_id.clone(),
            node_name: params.node_name.trim().to_owned(),
            data_dir: Some(default_data_dir.clone()),
            capabilities: Vec::new(),
            ca_file: None,
            interface_name: None,
            listen_port: None,
            direct_mode: params.direct_mode,
            service_proxies: params.service_proxies.clone(),
        };
        validate_agent_config(&config)?;
        if params.service_proxies.iter().any(|proxy| proxy.enabled) && !params.enable_tun {
            return Err(SkeinError::validation(
                "service_proxies require the virtual network interface; enable TUN or remove them",
            ));
        }
        if platform == "windows" && !crate::deploy::binary_embeds_wintun(&source_binary_path)? {
            return Err(SkeinError::validation(format!(
                "skein-agent binary {} does not embed wintun.dll; Windows single-file export requires a self-contained build (run scripts/fetch-wintun.ps1 or set SKEIN_WINTUN_DLL before building skein-agent)",
                source_binary_path.display()
            )));
        }
        let resolved_ca_file = params
            .ca_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let has_inline_ca = params
                    .ca_cert_pem
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|value| !value.is_empty());
                if has_inline_ca {
                    return None;
                }
                let path = self.node_dir.join("ca.crt");
                path.is_file().then(|| path.display().to_string())
            });
        let binary_bytes = std::fs::metadata(&source_binary_path)
            .map_err(|error| {
                SkeinError::validation(format!(
                    "cannot read agent binary {}: {error}",
                    source_binary_path.display()
                ))
            })?
            .len();
        let binary_sha256 = crate::deploy::sha256_file(&source_binary_path)?;
        let output_dir = resolve_export_dir(params.output_dir.as_deref(), self.data_dir())?;
        let default_file_name = if platform == "windows" {
            "skein-agent.exe"
        } else {
            "skein-agent"
        };
        let (target_path, file_name) = resolve_export_target(
            &output_dir,
            default_file_name,
            &binary_sha256,
            &source_binary_path,
        )?;
        let log_file_hint = if platform == "windows" {
            format!("{}\\logs\\agent.log", default_data_dir)
        } else {
            format!("{}/logs/agent.log", default_data_dir)
        };
        let stop_command_hint = if platform == "windows" {
            "skein-agent.exe stop".to_owned()
        } else {
            "./skein-agent stop".to_owned()
        };
        Ok(AgentExportPlan {
            platform,
            source_binary_path,
            target_path,
            directory: output_dir,
            file_name,
            binary_bytes,
            binary_sha256,
            ca_pem,
            default_data_dir,
            log_file_hint,
            stop_command_hint,
            network_id: params.network_id.clone(),
            node_name: params.node_name.trim().to_owned(),
            ca_file: resolved_ca_file,
        })
    }

    pub fn export_agent(
        &self,
        params: &NodeAgentExportParams,
    ) -> SkeinResult<NodeAgentExportResult> {
        let plan = self.plan_agent_export(params)?;
        std::fs::create_dir_all(&plan.directory).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create Agent output directory {}: {error}",
                plan.directory.display()
            ))
        })?;
        if !same_canonical_file(&plan.source_binary_path, &plan.target_path) {
            if plan.target_path.exists() {
                let existing = crate::deploy::sha256_file(&plan.target_path)?;
                if existing != plan.binary_sha256 {
                    return Err(SkeinError::conflict(format!(
                        "export target {} changed concurrently; retry",
                        plan.target_path.display()
                    )));
                }
            } else {
                let partial = partial_export_path(&plan.target_path);
                let _ = std::fs::remove_file(&partial);
                std::fs::copy(&plan.source_binary_path, &partial).map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot copy Agent binary to {}: {error}",
                        partial.display()
                    ))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755));
                }
                std::fs::rename(&partial, &plan.target_path).map_err(|error| {
                    let _ = std::fs::remove_file(&partial);
                    SkeinError::unavailable(format!(
                        "cannot finalize exported Agent {}: {error}",
                        plan.target_path.display()
                    ))
                })?;
            }
        }
        let verified = crate::deploy::sha256_file(&plan.target_path)?;
        if verified != plan.binary_sha256 {
            return Err(SkeinError::new(
                ErrorCode::IntegrityMismatch,
                format!(
                    "exported Agent checksum mismatch: expected {}, got {}",
                    plan.binary_sha256, verified
                ),
            ));
        }
        let executable = plan.target_path.display().to_string();
        let start_command = render_agent_run_command(&AgentRunCommand {
            platform: &plan.platform,
            executable: &executable,
            server: params.coordination_url.trim(),
            relay: params
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
            failover_coordination_urls: &params.failover_coordination_urls,
            failover_relay_urls: &params.failover_relay_urls,
            network_id: params.network_id.as_str(),
            node_name: plan.node_name.as_str(),
            token: Some(params.enrollment_token.trim()),
            token_stdin: false,
            ca_pem: &plan.ca_pem,
            direct_mode: params.direct_mode,
            enable_tun: params.enable_tun,
            service_proxies: &params.service_proxies,
            data_dir: None,
            background: true,
        })?;
        let notes = vec![
            format!(
                "Single-file Agent for {}; no ZIP, config file, or install script is required.",
                plan.platform
            ),
            "The start command contains the one-time enrollment token and is returned only once; never store it in logs, audit records, or chat.".to_owned(),
            format!(
                "Background mode logs to {} and opens no console window on Windows.",
                plan.log_file_hint
            ),
            format!(
                "Stop the background Agent with `{}` (or `skein-agent stop` with the default data directory).",
                plan.stop_command_hint
            ),
            "Remote SSH one-click deployment supports only a Linux Agent from a Linux host onto a Linux target; Windows/macOS targets should copy this single executable and run the start command."
                .to_owned(),
        ];
        Ok(NodeAgentExportResult {
            platform: plan.platform,
            binary_path: plan.target_path.display().to_string(),
            source_binary_path: plan.source_binary_path.display().to_string(),
            directory: plan.directory.display().to_string(),
            file_name: plan.file_name,
            binary_bytes: plan.binary_bytes,
            binary_sha256: plan.binary_sha256,
            network_id: plan.network_id,
            node_name: plan.node_name,
            ca_file: plan.ca_file,
            start_command,
            default_data_dir: plan.default_data_dir,
            log_file_hint: plan.log_file_hint,
            stop_command_hint: plan.stop_command_hint,
            notes,
        })
    }

    pub fn install_command(
        &self,
        params: &NodeInstallCommandParams,
    ) -> SkeinResult<NodeInstallCommandResult> {
        let ca_pem = if let Some(ca_file) = &params.ca_file {
            std::fs::read_to_string(ca_file).map_err(|error| {
                SkeinError::validation(format!("cannot read CA file {ca_file}: {error}"))
            })?
        } else if let Some(stored) = self.store.load_network_config()? {
            if let Some(pem) = stored.ca_cert_pem {
                pem
            } else if let Some(ca_file) = stored.ca_file {
                std::fs::read_to_string(&ca_file).map_err(|error| {
                    SkeinError::validation(format!("cannot read CA file {ca_file}: {error}"))
                })?
            } else {
                let path = self.node_dir.join("ca.crt");
                std::fs::read_to_string(&path).map_err(|error| {
                    SkeinError::validation(format!(
                        "cannot read CA file {}: {error}",
                        path.display()
                    ))
                })?
            }
        } else {
            let path = self.node_dir.join("ca.crt");
            std::fs::read_to_string(&path).map_err(|error| {
                SkeinError::validation(format!(
                    "no CA certificate available; pass --ca-file or connect the local node first ({error})"
                ))
            })?
        };
        render_install_command(params, &ca_pem, "system")
    }

    pub async fn enroll_local(&self, params: NodeEnrollParams) -> SkeinResult<NodeEnrollResult> {
        let ca_pem = resolve_ca_pem(
            &self.node_dir,
            params.ca_cert_pem.as_deref(),
            params.ca_file.as_deref(),
        )?;
        let config = AgentConfig {
            server: ServerEndpoints {
                coordination_url: params.coordination_url.clone(),
                relay_url: None,
                failover_coordination_urls: params.failover_coordination_urls.clone(),
                failover_relay_urls: Vec::new(),
            },
            network_id: params.network_id,
            node_name: params.node_name.clone(),
            data_dir: Some(self.node_dir.display().to_string()),
            capabilities: vec![
                "ipv4".to_owned(),
                "quic".to_owned(),
                "udp".to_owned(),
                "tcp-fallback".to_owned(),
                "hole-punch".to_owned(),
            ],
            ca_file: params.ca_file.clone(),
            interface_name: None,
            listen_port: None,
            direct_mode: DirectMode::Auto,
            service_proxies: Vec::new(),
        };
        validate_agent_config(&config)?;
        let enrolled = enroll_agent(
            config.clone(),
            self.node_dir.clone(),
            ca_pem,
            &params.enrollment_token,
            true,
            &ClientRuntimeConfig::default(),
        )
        .await?;
        let stored = StoredNetworkConfig {
            network_id: enrolled.network_id,
            node_name: enrolled.node_name.clone(),
            coordination_url: params.coordination_url,
            relay_url: None,
            failover_coordination_urls: params.failover_coordination_urls,
            failover_relay_urls: Vec::new(),
            service_proxies: Vec::new(),
            ca_file: params.ca_file,
            ca_cert_pem: None,
            interface_name: None,
            listen_port: None,
            direct_mode: DirectMode::Auto,
            enable_tun: true,
            auto_connect: false,
            updated_at: Utc::now(),
        };
        self.store.save_network_config(&stored)?;
        Ok(NodeEnrollResult {
            node_id: enrolled.node_id,
            virtual_ip: enrolled.virtual_ip,
            network: enrolled.network,
            cert_not_after: enrolled.cert_not_after,
            server_role: enrolled.server_role,
        })
    }
}

fn resolve_export_dir(raw: Option<&str>, data_dir: &Path) -> SkeinResult<PathBuf> {
    if let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(raw);
        if !path.is_absolute() {
            return Err(SkeinError::validation(
                "output_dir must be an absolute path",
            ));
        }
        if path.exists() && !path.is_dir() {
            return Err(SkeinError::validation(format!(
                "output_dir {} is not a directory",
                path.display()
            )));
        }
        return Ok(path);
    }
    if let Some(user_dirs) = directories::UserDirs::new()
        && let Some(downloads) = user_dirs.download_dir()
    {
        return Ok(downloads.to_path_buf());
    }
    Ok(data_dir.join("exports"))
}

fn same_canonical_file(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn partial_export_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".partial");
    PathBuf::from(name)
}

fn resolve_export_target(
    output_dir: &Path,
    base_name: &str,
    sha256: &str,
    source: &Path,
) -> SkeinResult<(PathBuf, String)> {
    let base = output_dir.join(base_name);
    if !base.exists() {
        return Ok((base, base_name.to_owned()));
    }
    if same_canonical_file(source, &base)
        || crate::deploy::sha256_file(&base).ok().as_deref() == Some(sha256)
    {
        return Ok((base, base_name.to_owned()));
    }
    let base_path = Path::new(base_name);
    let stem = base_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("skein-agent");
    let extension = base_path.extension().and_then(|value| value.to_str());
    for index in 2..=999 {
        let candidate_name = match extension {
            Some(extension) => format!("{stem}-{index}.{extension}"),
            None => format!("{stem}-{index}"),
        };
        let candidate = output_dir.join(&candidate_name);
        if !candidate.exists() {
            return Ok((candidate, candidate_name));
        }
        if crate::deploy::sha256_file(&candidate).ok().as_deref() == Some(sha256) {
            return Ok((candidate, candidate_name));
        }
    }
    Err(SkeinError::conflict(format!(
        "too many exported Agent files in {}",
        output_dir.display()
    )))
}

impl skein_core::ssh::NetworkNodeResolver for NetworkManager {
    fn resolve_node_ip(&self, node_id: &NodeId) -> SkeinResult<String> {
        let status = self.status();
        if status.runtime != NetworkRuntimeState::Connected {
            return Err(SkeinError::unavailable(
                "local virtual LAN is not connected",
            ));
        }
        let node = status
            .nodes
            .iter()
            .find(|node| &node.node_id == node_id)
            .ok_or_else(|| SkeinError::not_found(format!("network node {node_id} is not known")))?;
        if !node.online {
            return Err(SkeinError::unavailable(format!(
                "network node {node_id} is offline"
            )));
        }
        node.virtual_ip.clone().ok_or_else(|| {
            SkeinError::not_found(format!("network node {node_id} has no virtual IP"))
        })
    }
}

fn connect_params_to_agent(
    params: &NetworkConnectParams,
    node_dir: &std::path::Path,
) -> AgentConfig {
    let mut capabilities = vec![
        "ipv4".to_owned(),
        "quic".to_owned(),
        "udp".to_owned(),
        "tcp-fallback".to_owned(),
        "hole-punch".to_owned(),
    ];
    if params.enable_tun {
        capabilities.push("tun".to_owned());
    }
    if params.enable_tun && params.service_proxies.iter().any(|proxy| proxy.enabled) {
        capabilities.push("service-proxy".to_owned());
    }
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: params.coordination_url.clone(),
            relay_url: params.relay_url.clone(),
            failover_coordination_urls: params.failover_coordination_urls.clone(),
            failover_relay_urls: params.failover_relay_urls.clone(),
        },
        network_id: params.network_id.clone(),
        node_name: params.node_name.clone(),
        data_dir: Some(node_dir.display().to_string()),
        capabilities,
        ca_file: params.ca_file.clone(),
        interface_name: params.interface_name.clone(),
        listen_port: params.listen_port,
        direct_mode: params.direct_mode,
        service_proxies: params.service_proxies.clone(),
    }
}

const MAX_NETWORK_SERVER_NAME_CHARS: usize = 128;
const MAX_NETWORK_SERVER_NETWORK_NAME_CHARS: usize = 200;

fn remove_server_credentials_dir(path: &Path) -> SkeinResult<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SkeinError::internal(format!(
            "cannot remove server credential directory {}: {error}",
            path.display()
        ))),
    }
}

#[derive(Debug)]
struct NormalizedNetworkServer {
    name: String,
    coordination_url: String,
    relay_url: Option<String>,
    failover_coordination_urls: Vec<String>,
    failover_relay_urls: Vec<String>,
    ca_file: Option<String>,
    network_id: Option<skein_types::NetworkId>,
    network_name: Option<String>,
    admin_url: Option<String>,
    admin_cert_file: Option<String>,
    admin_key_file: Option<String>,
    admin_ca_file: Option<String>,
}

impl NormalizedNetworkServer {
    fn into_server(
        self,
        id: NetworkServerId,
        created_at: chrono::DateTime<Utc>,
        updated_at: chrono::DateTime<Utc>,
    ) -> NetworkServer {
        NetworkServer {
            id,
            name: self.name,
            coordination_url: self.coordination_url,
            relay_url: self.relay_url,
            failover_coordination_urls: self.failover_coordination_urls,
            failover_relay_urls: self.failover_relay_urls,
            ca_file: self.ca_file,
            network_id: self.network_id,
            network_name: self.network_name,
            admin_url: self.admin_url,
            admin_cert_file: self.admin_cert_file,
            admin_key_file: self.admin_key_file,
            admin_ca_file: self.admin_ca_file,
            created_at,
            updated_at,
        }
    }
}

fn network_server_input_from_update(
    params: &NetworkServerUpdateParams,
) -> NetworkServerCreateParams {
    NetworkServerCreateParams {
        name: params.name.clone(),
        coordination_url: params.coordination_url.clone(),
        relay_url: params.relay_url.clone(),
        failover_coordination_urls: params.failover_coordination_urls.clone(),
        failover_relay_urls: params.failover_relay_urls.clone(),
        ca_file: params.ca_file.clone(),
        network_id: params.network_id.clone(),
        network_name: params.network_name.clone(),
        admin_url: params.admin_url.clone(),
        admin_cert_file: params.admin_cert_file.clone(),
        admin_key_file: params.admin_key_file.clone(),
        admin_ca_file: params.admin_ca_file.clone(),
    }
}

fn normalize_network_server_config(
    params: &NetworkServerCreateParams,
) -> SkeinResult<NormalizedNetworkServer> {
    let name = normalize_required_text("name", &params.name, MAX_NETWORK_SERVER_NAME_CHARS)?;
    let coordination_url = normalize_endpoint_url("coordination_url", &params.coordination_url)?
        .ok_or_else(|| SkeinError::validation("coordination_url is required"))?;
    let relay_url = normalize_endpoint_url("relay_url", params.relay_url.as_deref().unwrap_or(""))?;
    let failover_coordination_urls = normalize_endpoint_list(
        "failover_coordination_urls",
        &params.failover_coordination_urls,
    )?;
    let failover_relay_urls =
        normalize_endpoint_list("failover_relay_urls", &params.failover_relay_urls)?;
    let ca_file = normalize_optional_path("ca_file", params.ca_file.as_deref())?;
    let network_name = normalize_optional_text(
        "network_name",
        params.network_name.as_deref(),
        MAX_NETWORK_SERVER_NETWORK_NAME_CHARS,
    )?;
    let admin_url = normalize_optional_admin_url(params.admin_url.as_deref())?;
    let admin_cert_file =
        normalize_optional_path("admin_cert_file", params.admin_cert_file.as_deref())?;
    let admin_key_file =
        normalize_optional_path("admin_key_file", params.admin_key_file.as_deref())?;
    let admin_ca_file = normalize_optional_path("admin_ca_file", params.admin_ca_file.as_deref())?;
    let admin_fields = [
        admin_url.is_some(),
        admin_cert_file.is_some(),
        admin_key_file.is_some(),
        admin_ca_file.is_some(),
    ];
    if admin_fields.iter().any(|present| *present) && !admin_fields.iter().all(|present| *present) {
        return Err(SkeinError::validation(
            "admin_url, admin_cert_file, admin_key_file, and admin_ca_file must be configured together",
        ));
    }
    Ok(NormalizedNetworkServer {
        name,
        coordination_url,
        relay_url,
        failover_coordination_urls,
        failover_relay_urls,
        ca_file,
        network_id: params.network_id.clone(),
        network_name,
        admin_url,
        admin_cert_file,
        admin_key_file,
        admin_ca_file,
    })
}

fn normalize_required_text(field: &str, value: &str, max_chars: usize) -> SkeinResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation(format!("{field} is required")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(SkeinError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn normalize_optional_text(
    field: &str,
    value: Option<&str>,
    max_chars: usize,
) -> SkeinResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(SkeinError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_optional_path(field: &str, value: Option<&str>) -> SkeinResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(SkeinError::validation(format!(
            "{field} must be a single-line filesystem path"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_endpoint_url(field: &str, value: &str) -> SkeinResult<Option<String>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    skein_agent::validate_endpoint_url(field, trimmed)?;
    Ok(Some(trimmed.to_owned()))
}

fn normalize_endpoint_list(field: &str, values: &[String]) -> SkeinResult<Vec<String>> {
    let mut output = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() || output.iter().any(|existing| existing == trimmed) {
            continue;
        }
        skein_agent::validate_endpoint_url(field, trimmed)?;
        output.push(trimmed.to_owned());
    }
    Ok(output)
}

fn normalize_optional_admin_url(value: Option<&str>) -> SkeinResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.starts_with("https://") {
        return Err(SkeinError::validation(
            "admin_url must use the https:// scheme",
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SkeinError::validation(
            "admin_url must not contain whitespace or control characters",
        ));
    }
    let authority = trimmed
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or_default();
    if authority.is_empty() {
        return Err(SkeinError::validation("admin_url must include a host"));
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_selected_node_ids(node_ids: &[NodeId]) -> Vec<NodeId> {
    let mut unique = BTreeSet::new();
    for node_id in node_ids {
        unique.insert(node_id.clone());
    }
    unique.into_iter().collect()
}

fn validate_group_name(name: &str) -> SkeinResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_NETWORK_GROUP_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(format!(
            "network_group must be 1-{MAX_NETWORK_GROUP_NAME_CHARS} printable characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_mesh_selection(
    params: &NetworkConnectParams,
) -> SkeinResult<(Vec<NodeId>, Option<String>)> {
    let selected = normalize_selected_node_ids(&params.selected_node_ids);
    if selected.len() > MAX_NETWORK_GROUP_NODES {
        return Err(SkeinError::validation(format!(
            "selected_node_ids supports at most {MAX_NETWORK_GROUP_NODES} entries"
        )));
    }
    let requested_name = params
        .network_group
        .as_deref()
        .map(validate_group_name)
        .transpose()?;
    if selected.is_empty() {
        if requested_name.is_some() {
            return Err(SkeinError::validation(
                "network_group requires at least one selected_node_id",
            ));
        }
        return Ok((selected, None));
    }
    let admin_configured = [
        params.server_url.as_deref(),
        params.admin_cert_file.as_deref(),
        params.admin_key_file.as_deref(),
        params.admin_ca_file.as_deref(),
    ]
    .into_iter()
    .all(|value| value.is_some_and(|text| !text.trim().is_empty()));
    if !admin_configured {
        return Err(SkeinError::validation(
            "selecting nodes requires server_url, admin_cert_file, admin_key_file, and admin_ca_file for admin-authenticated mesh group management",
        ));
    }
    Ok((selected, requested_name))
}

fn derived_mesh_group_name(network_id: &skein_types::NetworkId, members: &[NodeId]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(network_id.as_str().as_bytes());
    hasher.update([0]);
    let mut sorted = members.to_vec();
    sorted.sort();
    for (index, node_id) in sorted.iter().enumerate() {
        if index > 0 {
            hasher.update(*b",");
        }
        hasher.update(node_id.as_str().as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    format!("mesh-{}", &digest[..12])
}

fn resolve_ca_pem(
    node_dir: &std::path::Path,
    ca_cert_pem: Option<&str>,
    ca_file: Option<&str>,
) -> SkeinResult<String> {
    if let Some(pem) = ca_cert_pem {
        parse_certificates_pem(pem)?;
        return Ok(pem.to_owned());
    }
    if let Some(path) = ca_file {
        return std::fs::read_to_string(path).map_err(|error| {
            SkeinError::validation(format!("cannot read CA file {path}: {error}"))
        });
    }
    let path = node_dir.join("ca.crt");
    std::fs::read_to_string(&path).map_err(|error| {
        SkeinError::validation(format!(
            "server CA is required (ca_file, ca_cert_pem, or an existing enrollment): {error}"
        ))
    })
}

fn offline_status(store: &SqliteStore, node_dir: &std::path::Path) -> NetworkStatus {
    let stored = store.load_network_config().ok().flatten();
    let files = NodeFiles::new(node_dir);
    let enrolled = if files.is_enrolled() {
        load_enrolled(&files).ok()
    } else {
        None
    };
    let mut status = NetworkStatus {
        runtime: NetworkRuntimeState::Disconnected,
        ..Default::default()
    };
    if let Some(stored) = &stored {
        status.network_id = Some(stored.network_id.clone());
        status.direct_mode = Some(stored.direct_mode);
        status.server = Some(ServerEndpoints {
            coordination_url: stored.coordination_url.clone(),
            relay_url: stored.relay_url.clone(),
            failover_coordination_urls: stored.failover_coordination_urls.clone(),
            failover_relay_urls: stored.failover_relay_urls.clone(),
        });
    }
    if let Some(enrolled) = &enrolled {
        status.network_id = Some(enrolled.network_id.clone());
        status.network_name = Some(enrolled.network.name.clone());
        status.virtual_cidr = Some(enrolled.network.cidr.clone());
        status.mtu = Some(enrolled.network.mtu);
        status.interface_metric = Some(enrolled.network.interface_metric);
        let local = NodeState {
            network_id: enrolled.network_id.clone(),
            node_id: enrolled.node_id.clone(),
            node_name: enrolled.node_name.clone(),
            tenant_id: enrolled.tenant_id.clone(),
            virtual_ip: Some(enrolled.virtual_ip.clone()),
            online: false,
            capabilities: Vec::new(),
            candidates: Vec::new(),
            observed_addr: None,
            nat_type: None,
            agent_version: Some(skein_types::version::VERSION.to_owned()),
            cert_not_after: Some(enrolled.cert_not_after),
            updated_at: Utc::now(),
        };
        status.nodes = vec![local.clone()];
        status.local_node = Some(local);
    }
    status.peers = Vec::new();
    status.summary = NetworkSummary::default();
    status.recompute_summary();
    status
}

fn spawn_event_forwarder(
    store: Arc<SqliteStore>,
    events: EventBus,
    mut receiver: mpsc::UnboundedReceiver<NodeEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = receiver.recv().await {
            let (topic, resource_id, payload) = match event {
                NodeEvent::NodeState(payload) => (
                    topics::NETWORK_NODE_STATE,
                    Some(payload.node.node_id.to_string()),
                    serde_json::to_value(&payload).unwrap_or(Value::Null),
                ),
                NodeEvent::PathChanged(payload) => (
                    topics::NETWORK_PATH_CHANGED,
                    Some(payload.node_id.to_string()),
                    serde_json::to_value(&payload).unwrap_or(Value::Null),
                ),
                NodeEvent::ServiceProxy(payload) => (
                    topics::SERVICE_PROXY_STATE,
                    Some(payload.node_id.to_string()),
                    serde_json::to_value(&payload).unwrap_or(Value::Null),
                ),
            };
            match OperationRepository::append_event(
                store.as_ref(),
                topic,
                resource_id.as_deref(),
                None,
                payload,
            ) {
                Ok(envelope) => events.publish(envelope),
                Err(error) => tracing::warn!(
                    code = %error.code,
                    topic,
                    "failed to persist network event"
                ),
            }
        }
    })
}

#[allow(dead_code)]
fn _types(
    _: EventEnvelope,
    _: NodeId,
    _: PathKind,
    _: PeerPathState,
    _: NetworkConfig,
    _: VirtualIpAllocation,
) {
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::{ForwardProtocol, LoopbackServiceProxy, NetworkId};

    fn params(enable_tun: bool) -> NetworkConnectParams {
        NetworkConnectParams {
            network_id: NetworkId::parse("net_00000000000000000000000000000001").unwrap(),
            node_name: "daemon-node".to_owned(),
            coordination_url: "quic://127.0.0.1:7443".to_owned(),
            relay_url: None,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            ca_file: None,
            ca_cert_pem: None,
            enrollment_token: Some("one-time-token".to_owned()),
            interface_name: None,
            listen_port: None,
            direct_mode: DirectMode::Auto,
            enable_tun,
            auto_connect: false,
            service_proxies: vec![LoopbackServiceProxy {
                protocol: ForwardProtocol::Tcp,
                virtual_port: 8080,
                loopback_port: 3000,
                enabled: true,
            }],
            selected_node_ids: Vec::new(),
            network_group: None,
            server_url: None,
            admin_cert_file: None,
            admin_key_file: None,
            admin_ca_file: None,
        }
    }

    #[test]
    fn connect_params_pass_service_proxies_and_advertise_capability() {
        let agent = connect_params_to_agent(&params(true), std::path::Path::new("network"));
        assert_eq!(agent.service_proxies.len(), 1);
        assert_eq!(agent.service_proxies[0].virtual_port, 8080);
        assert_eq!(agent.service_proxies[0].loopback_port, 3000);
        assert!(
            agent
                .capabilities
                .iter()
                .any(|capability| capability == "service-proxy")
        );

        let mut disabled = params(true);
        disabled.service_proxies[0].enabled = false;
        let agent = connect_params_to_agent(&disabled, std::path::Path::new("network"));
        assert!(
            !agent
                .capabilities
                .iter()
                .any(|capability| capability == "service-proxy")
        );
    }

    #[test]
    fn validate_connect_rejects_enabled_service_proxy_without_tun() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open(&directory.path().join("skein.db")).unwrap());
        let manager = NetworkManager::new(store, EventBus::new(), directory.path().to_path_buf());
        let error = manager.validate_connect(&params(false)).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(error.message.contains("service_proxies require"));
    }

    #[test]
    fn prepare_connect_persists_service_proxy_allowlist() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("skein.db");
        let ca_file = directory.path().join("ca.crt");
        std::fs::write(
            &ca_file,
            "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let store = Arc::new(SqliteStore::open(&database).unwrap());
        let manager = NetworkManager::new(store, EventBus::new(), directory.path().to_path_buf());
        let mut connect = params(true);
        connect.ca_file = Some(ca_file.display().to_string());
        connect.auto_connect = true;

        let stored = manager.prepare_connect(&connect).unwrap();
        assert_eq!(stored.service_proxies, connect.service_proxies);
        assert!(stored.auto_connect);
        drop(manager);

        let reopened = SqliteStore::open(&database).unwrap();
        let loaded = reopened.load_network_config().unwrap().unwrap();
        assert_eq!(loaded.service_proxies, connect.service_proxies);
        assert!(loaded.auto_connect);
        assert!(loaded.enable_tun);
    }

    #[test]
    fn mesh_selection_requires_nodes_and_admin_credentials() {
        let mut connect = params(true);
        connect.network_group = Some("mesh".to_owned());
        let error = validate_mesh_selection(&connect).unwrap_err();
        assert!(error.message.contains("selected_node_id"));

        connect.selected_node_ids = vec![
            NodeId::parse("node_00000000000000000000000000000002").unwrap(),
            NodeId::parse("node_00000000000000000000000000000001").unwrap(),
            NodeId::parse("node_00000000000000000000000000000002").unwrap(),
        ];
        let error = validate_mesh_selection(&connect).unwrap_err();
        assert!(error.message.contains("server_url"));

        connect.server_url = Some("https://127.0.0.1:7445".to_owned());
        connect.admin_cert_file = Some("admin.crt".to_owned());
        connect.admin_key_file = Some("admin.key".to_owned());
        connect.admin_ca_file = Some("admin-ca.crt".to_owned());
        let (selected, group) = validate_mesh_selection(&connect).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(
            selected[0].as_str(),
            "node_00000000000000000000000000000001"
        );
        assert_eq!(group.as_deref(), Some("mesh"));

        connect.network_group = Some("bad\nname".to_owned());
        let error = validate_mesh_selection(&connect).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn derived_mesh_group_name_is_stable_across_member_order() {
        let network_a = NetworkId::new();
        let network_b = NetworkId::new();
        let node_a = NodeId::parse("node_00000000000000000000000000000001").unwrap();
        let node_b = NodeId::parse("node_00000000000000000000000000000002").unwrap();
        let name = derived_mesh_group_name(&network_a, &[node_a.clone(), node_b.clone()]);
        assert!(name.starts_with("mesh-"));
        assert_eq!(name.len(), "mesh-".len() + 12);
        assert_eq!(
            name,
            derived_mesh_group_name(&network_a, &[node_b.clone(), node_a.clone()])
        );
        assert_ne!(name, derived_mesh_group_name(&network_b, &[node_a, node_b]));
    }

    #[test]
    fn export_dir_requires_absolute_path_and_export_target_avoids_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let error = resolve_export_dir(Some("relative/out"), directory.path()).unwrap_err();
        assert!(error.message.contains("absolute"));
        let absolute = directory.path().join("exports");
        assert_eq!(
            resolve_export_dir(Some(absolute.to_str().unwrap()), directory.path()).unwrap(),
            absolute
        );

        std::fs::create_dir_all(&absolute).unwrap();
        std::fs::write(absolute.join("skein-agent"), b"other-content").unwrap();
        let source = directory.path().join("source-agent");
        std::fs::write(&source, b"new-content").unwrap();
        let sha = crate::deploy::sha256_file(&source).unwrap();
        let (target, name) =
            resolve_export_target(&absolute, "skein-agent", &sha, &source).unwrap();
        assert_eq!(name, "skein-agent-2");
        assert_eq!(target, absolute.join("skein-agent-2"));

        std::fs::write(absolute.join("skein-agent-2"), b"new-content").unwrap();
        let (reused, name) =
            resolve_export_target(&absolute, "skein-agent", &sha, &source).unwrap();
        assert_eq!(name, "skein-agent-2");
        assert_eq!(reused, absolute.join("skein-agent-2"));
    }

    fn export_params(
        binary: &Path,
        platform: Option<&str>,
        ca_pem: &str,
        output_dir: &Path,
    ) -> NodeAgentExportParams {
        NodeAgentExportParams {
            network_id: NetworkId::parse("net_00000000000000000000000000000001").unwrap(),
            node_name: "office-node".to_owned(),
            coordination_url: "quic://coord.example:7443".to_owned(),
            relay_url: Some("quic://relay.example:7444".to_owned()),
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            enrollment_token: "skein_enroll_export_secret".to_owned(),
            ca_file: None,
            ca_cert_pem: Some(ca_pem.to_owned()),
            agent_binary_path: Some(binary.display().to_string()),
            platform: platform.map(str::to_owned),
            output_dir: Some(output_dir.display().to_string()),
            direct_mode: DirectMode::Auto,
            enable_tun: true,
            service_proxies: Vec::new(),
        }
    }

    #[test]
    fn export_platform_follows_binary_header_instead_of_host_os() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open(&directory.path().join("skein.db")).unwrap());
        let manager = NetworkManager::new(store, EventBus::new(), directory.path().to_path_buf());
        let ca = skein_network::crypto::CertificateAuthority::generate("export-test-ca").unwrap();
        let ca_pem = ca.cert_pem().to_owned();
        let output_dir = directory.path().join("exports");
        std::fs::create_dir_all(&output_dir).unwrap();

        let linux_binary = directory.path().join("skein-agent-linux");
        let mut elf = vec![0_u8; 64];
        elf[..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[6] = 1;
        elf[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
        std::fs::write(&linux_binary, elf).unwrap();
        let plan = manager
            .plan_agent_export(&export_params(&linux_binary, None, &ca_pem, &output_dir))
            .unwrap();
        assert_eq!(plan.platform, "linux");
        assert_eq!(plan.default_data_dir, "~/.local/share/skein-agent");
        assert_eq!(
            plan.log_file_hint,
            "~/.local/share/skein-agent/logs/agent.log"
        );
        assert_eq!(plan.stop_command_hint, "./skein-agent stop");
        assert_eq!(plan.file_name, "skein-agent");

        let mismatch = manager
            .plan_agent_export(&export_params(
                &linux_binary,
                Some("windows"),
                &ca_pem,
                &output_dir,
            ))
            .unwrap_err();
        assert!(
            mismatch.message.contains("target platform is windows"),
            "{}",
            mismatch.message
        );

        let windows_binary = directory.path().join("skein-agent-windows.exe");
        let mut pe = b"MZ".to_vec();
        pe.extend_from_slice(b"SKEIN-WINTUN-EMBEDDED-V1\nMZfake-payload");
        std::fs::write(&windows_binary, pe).unwrap();
        let plan = manager
            .plan_agent_export(&export_params(
                &windows_binary,
                Some("windows"),
                &ca_pem,
                &output_dir,
            ))
            .unwrap();
        assert_eq!(plan.platform, "windows");
        assert_eq!(plan.default_data_dir, r"C:\ProgramData\Skein\Agent");
        assert_eq!(
            plan.log_file_hint,
            r"C:\ProgramData\Skein\Agent\logs\agent.log"
        );
        assert_eq!(plan.stop_command_hint, "skein-agent.exe stop");
        assert_eq!(plan.file_name, "skein-agent.exe");

        let macho_binary = directory.path().join("skein-agent-macos");
        std::fs::write(&macho_binary, [0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0]).unwrap();
        let plan = manager
            .plan_agent_export(&export_params(
                &macho_binary,
                Some("macos"),
                &ca_pem,
                &output_dir,
            ))
            .unwrap();
        assert_eq!(plan.platform, "macos");
        assert_eq!(
            plan.default_data_dir,
            "~/Library/Application Support/Skein/Agent"
        );
        assert_eq!(
            plan.log_file_hint,
            "~/Library/Application Support/Skein/Agent/logs/agent.log"
        );
        assert_eq!(plan.stop_command_hint, "./skein-agent stop");
        assert_eq!(plan.file_name, "skein-agent");
    }

    fn server_params() -> NetworkServerCreateParams {
        NetworkServerCreateParams {
            name: "  office  ".to_owned(),
            coordination_url: " quic://coord.example:7443 ".to_owned(),
            relay_url: Some("quic://relay.example:7444".to_owned()),
            failover_coordination_urls: vec![
                "quic://coord-b.example:7443".to_owned(),
                "quic://coord-b.example:7443".to_owned(),
            ],
            failover_relay_urls: vec!["quic://relay-b.example:7444".to_owned()],
            ca_file: Some("  /keys/ca.crt  ".to_owned()),
            network_id: Some(NetworkId::parse("net_00000000000000000000000000000001").unwrap()),
            network_name: Some("Office".to_owned()),
            admin_url: Some("https://127.0.0.1:7445".to_owned()),
            admin_cert_file: Some("/keys/admin.crt".to_owned()),
            admin_key_file: Some("/keys/admin.key".to_owned()),
            admin_ca_file: Some("/keys/admin-ca.crt".to_owned()),
        }
    }

    #[test]
    fn saved_network_servers_crud_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open(&directory.path().join("skein.db")).unwrap());
        let manager = NetworkManager::new(store, EventBus::new(), directory.path().to_path_buf());

        let created = manager.create_network_server(server_params()).unwrap();
        assert_eq!(created.name, "office");
        assert_eq!(created.coordination_url, "quic://coord.example:7443");
        assert_eq!(created.ca_file.as_deref(), Some("/keys/ca.crt"));
        assert_eq!(created.failover_coordination_urls.len(), 1);
        assert_eq!(created.admin_key_file.as_deref(), Some("/keys/admin.key"));

        let listed = manager.list_network_servers().unwrap().items;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
        assert_eq!(listed[0].name, created.name);
        assert_eq!(listed[0].admin_key_file, created.admin_key_file);

        let updated = manager
            .update_network_server(NetworkServerUpdateParams {
                id: created.id.clone(),
                name: "office-renamed".to_owned(),
                coordination_url: "quic://coord-2.example:7443".to_owned(),
                relay_url: None,
                failover_coordination_urls: Vec::new(),
                failover_relay_urls: Vec::new(),
                ca_file: None,
                network_id: None,
                network_name: None,
                admin_url: None,
                admin_cert_file: None,
                admin_key_file: None,
                admin_ca_file: None,
            })
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(
            updated.created_at.timestamp_millis(),
            created.created_at.timestamp_millis()
        );
        assert_eq!(updated.name, "office-renamed");
        assert_eq!(updated.coordination_url, "quic://coord-2.example:7443");
        assert!(updated.admin_key_file.is_none());
        assert!(updated.updated_at >= created.updated_at);

        let deleted = manager.delete_network_server(&created.id).unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.id, created.id);
        assert!(manager.list_network_servers().unwrap().items.is_empty());
        let error = manager.delete_network_server(&created.id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn saved_network_server_validation_rejects_partial_admin_and_non_https_url() {
        let mut params = server_params();
        params.admin_ca_file = None;
        let error = normalize_network_server_config(&params).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(error.message.contains("configured together"));

        let mut params = server_params();
        params.admin_url = Some("http://127.0.0.1:7445".to_owned());
        let error = normalize_network_server_config(&params).unwrap_err();
        assert!(error.message.contains("https://"));

        let mut params = server_params();
        params.coordination_url = "not-a-url".to_owned();
        assert_eq!(
            normalize_network_server_config(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn delete_network_server_removes_only_its_credential_directory() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open(&directory.path().join("skein.db")).unwrap());
        let manager = NetworkManager::new(store, EventBus::new(), directory.path().to_path_buf());
        let first = manager.create_network_server(server_params()).unwrap();
        let mut second_params = server_params();
        second_params.name = "branch".to_owned();
        let second = manager.create_network_server(second_params).unwrap();
        for (id, marker) in [(&first.id, "first"), (&second.id, "second")] {
            let server_dir = manager.server_data_dir(id);
            std::fs::create_dir_all(&server_dir).unwrap();
            std::fs::write(server_dir.join("admin.key"), marker).unwrap();
        }
        let servers_root = directory.path().join("servers");
        let sibling = servers_root.join("keep-me");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("marker"), b"keep").unwrap();

        assert!(manager.delete_network_server(&first.id).unwrap().deleted);
        assert!(!manager.server_data_dir(&first.id).exists());
        assert!(manager.server_data_dir(&second.id).exists());
        assert!(sibling.exists());
        let remaining = manager.list_network_servers().unwrap().items;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);

        let third = manager.create_network_server(server_params()).unwrap();
        assert!(manager.delete_network_server(&third.id).unwrap().deleted);
        assert!(!manager.server_data_dir(&third.id).exists());
    }
}
