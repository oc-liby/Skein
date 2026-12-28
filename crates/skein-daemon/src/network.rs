//! Daemon-owned local virtual-LAN node runtime, status snapshots, event
//! forwarding, and deployment/admin entrypoints.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::Value;
use skein_agent::background::display_data_dir as agent_default_data_dir;
use skein_agent::identity::{NodeFiles, load_enrolled};
use skein_agent::install::{AgentRunCommand, render_agent_run_command};
use skein_agent::signaling::fetch_server_info;
use skein_agent::{
    NodeEvent, NodeRuntimeConfig, RunningNode, enroll_agent, render_install_command, start_node,
    validate_agent_config,
};
use skein_core::{HealthRepository, OperationRepository};
use skein_network::crypto::parse_certificates_pem;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::AdminClient;
use skein_store::{SqliteStore, StoredNetworkConfig};
use skein_types::{
    AgentConfig, DirectMode, ErrorCode, EventEnvelope, NetworkConfig, NetworkConnectParams,
    NetworkNodeList, NetworkRuntimeState, NetworkStatus, NetworkSummary, NetworkTestParams,
    NetworkTestResult, NetworkTokenCreateParams, NetworkTokenCreateResult, NodeAgentExportParams,
    NodeAgentExportResult, NodeEnrollParams, NodeEnrollResult, NodeId, NodeInstallCommandParams,
    NodeInstallCommandResult, NodeRevokeParams, NodeRevokeResult, NodeState, PathKind,
    PeerPathState, ServerEndpoints, SkeinError, SkeinResult, VirtualIpAllocation, VirtualIpList,
    VirtualIpView,
    events::topics,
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

pub struct NetworkManager {
    store: Arc<SqliteStore>,
    events: EventBus,
    node_dir: PathBuf,
    state: Mutex<NetworkManagerState>,
}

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
        })
    }

    pub fn node_dir(&self) -> &PathBuf {
        &self.node_dir
    }

    fn data_dir(&self) -> &Path {
        self.node_dir.parent().unwrap_or(&self.node_dir)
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
    ) -> SkeinResult<StoredNetworkConfig> {
        if self.is_busy() {
            return Err(SkeinError::conflict(
                "virtual-LAN node is already connected or connecting",
            ));
        }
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
        let platform = std::env::consts::OS.to_owned();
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
        let source_binary_path =
            crate::deploy::locate_agent_binary(params.agent_binary_path.as_deref())?;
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
        let default_file_name = if cfg!(windows) {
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
}
