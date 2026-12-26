//! Daemon-owned local virtual-LAN node runtime, status snapshots, event
//! forwarding, and deployment/admin entrypoints.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use vela_agent::identity::{NodeFiles, load_enrolled};
use vela_agent::{
    NodeEvent, NodeRuntimeConfig, RunningNode, enroll_agent, render_install_command, start_node,
    validate_agent_config,
};
use vela_core::{HealthRepository, OperationRepository};
use vela_network::crypto::parse_certificates_pem;
use vela_network::protocol::ClientRuntimeConfig;
use vela_server::AdminClient;
use vela_store::{SqliteStore, StoredNetworkConfig};
use vela_types::{
    AgentConfig, DirectMode, ErrorCode, EventEnvelope, NetworkConfig, NetworkConnectParams,
    NetworkNodeList, NetworkRuntimeState, NetworkStatus, NetworkSummary, NetworkTokenCreateParams,
    NetworkTokenCreateResult, NodeEnrollParams, NodeEnrollResult, NodeId, NodeInstallCommandParams,
    NodeInstallCommandResult, NodeRevokeParams, NodeRevokeResult, NodeState, PathKind,
    PeerPathState, ServerEndpoints, VelaError, VelaResult, VirtualIpAllocation, VirtualIpList,
    VirtualIpView, events::topics,
};

use crate::events::EventBus;

#[derive(Default)]
struct NetworkManagerState {
    running: Option<RunningNode>,
    event_task: Option<JoinHandle<()>>,
    starting: bool,
    last_error: Option<VelaError>,
}

pub struct NetworkManager {
    store: Arc<SqliteStore>,
    events: EventBus,
    node_dir: PathBuf,
    state: Mutex<NetworkManagerState>,
}

impl NetworkManager {
    pub fn new(store: Arc<SqliteStore>, events: EventBus, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            store,
            events,
            node_dir: data_dir.join("network"),
            state: Mutex::new(NetworkManagerState::default()),
        })
    }

    pub fn node_dir(&self) -> &PathBuf {
        &self.node_dir
    }

    pub fn stored_config(&self) -> VelaResult<Option<StoredNetworkConfig>> {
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

    pub fn validate_connect(
        &self,
        params: &NetworkConnectParams,
    ) -> VelaResult<StoredNetworkConfig> {
        if self.is_busy() {
            return Err(VelaError::conflict(
                "virtual-LAN node is already connected or connecting",
            ));
        }
        let config = connect_params_to_agent(params, &self.node_dir);
        validate_agent_config(&config)?;
        if let Some(pem) = &params.ca_cert_pem {
            parse_certificates_pem(pem)?;
        }
        if params.enrollment_token.is_none() && !NodeFiles::new(&self.node_dir).is_enrolled() {
            return Err(VelaError::new(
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
    ) -> VelaResult<StoredNetworkConfig> {
        let stored = self.validate_connect(params)?;
        self.store.save_network_config(&stored)?;
        Ok(stored)
    }

    pub async fn connect_runtime(
        &self,
        params: NetworkConnectParams,
        mut cancel_rx: oneshot::Receiver<()>,
    ) -> VelaResult<NetworkStatus> {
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
                return Err(VelaError::conflict(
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
                return Err(VelaError::new(ErrorCode::Cancelled, "network connect cancelled"));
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
                return Err(VelaError::new(ErrorCode::Cancelled, "network connect cancelled"));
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

    fn clear_starting(&self, error: Option<VelaError>) {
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

    pub async fn disconnect(&self) -> VelaResult<NetworkStatus> {
        self.stop_runtime().await;
        self.store.set_network_auto_connect(false)?;
        Ok(self.status())
    }

    pub fn set_direct_mode(&self, mode: DirectMode) -> VelaResult<NetworkStatus> {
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
    ) -> VelaResult<NetworkTokenCreateResult> {
        if params.ttl_seconds == 0 || params.ttl_seconds > 3600 {
            return Err(VelaError::validation(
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

    pub async fn node_revoke(&self, params: NodeRevokeParams) -> VelaResult<NodeRevokeResult> {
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

    pub fn install_command(
        &self,
        params: &NodeInstallCommandParams,
    ) -> VelaResult<NodeInstallCommandResult> {
        let ca_pem = if let Some(ca_file) = &params.ca_file {
            std::fs::read_to_string(ca_file).map_err(|error| {
                VelaError::validation(format!("cannot read CA file {ca_file}: {error}"))
            })?
        } else if let Some(stored) = self.store.load_network_config()? {
            if let Some(pem) = stored.ca_cert_pem {
                pem
            } else if let Some(ca_file) = stored.ca_file {
                std::fs::read_to_string(&ca_file).map_err(|error| {
                    VelaError::validation(format!("cannot read CA file {ca_file}: {error}"))
                })?
            } else {
                let path = self.node_dir.join("ca.crt");
                std::fs::read_to_string(&path).map_err(|error| {
                    VelaError::validation(format!(
                        "cannot read CA file {}: {error}",
                        path.display()
                    ))
                })?
            }
        } else {
            let path = self.node_dir.join("ca.crt");
            std::fs::read_to_string(&path).map_err(|error| {
                VelaError::validation(format!(
                    "no CA certificate available; pass --ca-file or connect the local node first ({error})"
                ))
            })?
        };
        render_install_command(params, &ca_pem, "system")
    }

    pub async fn enroll_local(&self, params: NodeEnrollParams) -> VelaResult<NodeEnrollResult> {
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

impl vela_core::ssh::NetworkNodeResolver for NetworkManager {
    fn resolve_node_ip(&self, node_id: &NodeId) -> VelaResult<String> {
        let status = self.status();
        if status.runtime != NetworkRuntimeState::Connected {
            return Err(VelaError::unavailable("local virtual LAN is not connected"));
        }
        let node = status
            .nodes
            .iter()
            .find(|node| &node.node_id == node_id)
            .ok_or_else(|| VelaError::not_found(format!("network node {node_id} is not known")))?;
        if !node.online {
            return Err(VelaError::unavailable(format!(
                "network node {node_id} is offline"
            )));
        }
        node.virtual_ip.clone().ok_or_else(|| {
            VelaError::not_found(format!("network node {node_id} has no virtual IP"))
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
        service_proxies: Vec::new(),
    }
}

fn resolve_ca_pem(
    node_dir: &std::path::Path,
    ca_cert_pem: Option<&str>,
    ca_file: Option<&str>,
) -> VelaResult<String> {
    if let Some(pem) = ca_cert_pem {
        parse_certificates_pem(pem)?;
        return Ok(pem.to_owned());
    }
    if let Some(path) = ca_file {
        return std::fs::read_to_string(path).map_err(|error| {
            VelaError::validation(format!("cannot read CA file {path}: {error}"))
        });
    }
    let path = node_dir.join("ca.crt");
    std::fs::read_to_string(&path).map_err(|error| {
        VelaError::validation(format!(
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
            agent_version: Some(vela_types::version::VERSION.to_owned()),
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
