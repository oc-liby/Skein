//! Complete node runtime used by both the standalone `skein-agent` process and
//! the local daemon's embedded node. It owns the node identity, QUIC data
//! endpoint, optional TUN interface, signaling loop, peer path tasks, and the
//! authoritative `NetworkStatus` snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use fs2::FileExt;
use rand::Rng;
use serde_json::json;
use sha2::{Digest, Sha256};
use skein_network::crypto::{NodeIdentity, parse_certificates_pem};
use skein_network::protocol::{
    AddressUpdateRequest, CertRenewRequest, CertRenewResponse, ClientRuntimeConfig, GoodbyeRequest,
    HeartbeatRequest, HeartbeatResponse, HelloRequest, KNOWN_CAPABILITIES, NatObservation,
    PeerSyncRequest, PeerSyncResponse, RelayServerInfo, WelcomeResponse, events as event_kinds,
    intersect_capabilities, parse_endpoint_url, requests,
};
use skein_network::tun::{self, DEFAULT_INTERFACE_NAME, VirtualInterface, VirtualInterfaceOptions};
use skein_types::{
    AgentConfig, CandidateAddr, DirectMode, ErrorCode, LoopbackProxyEvent, LoopbackProxyStatus,
    NetworkConfig, NetworkId, NetworkRuntimeState, NetworkStatus, NetworkSummary, NodeId,
    NodeState, NodeStateChange, NodeStateEvent, PathChangeEvent, PathKind, PeerPathState,
    RelayAllocation, ServerEndpoints, ServerRole, SkeinError, SkeinResult,
    version::{AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN, VERSION},
};
use tokio::sync::{RwLock, mpsc, watch};
use tokio::task::JoinHandle;

use crate::identity::{
    EnrolledState, NodeFiles, NodeMaterial, is_certificate_expired, load_enrolled, load_material,
    load_or_generate_identity, save_enrollment, save_renewed_certificate,
};
use crate::net::{NodeNet, merge_srflx_candidates};
use crate::peer::{NodeObserver, PeerTaskRuntimeConfig, run_peer_task};
use crate::service_proxy::RunningServiceProxies;
use crate::signaling::{SignalingClient, enroll_node};

const DEFAULT_CAPABILITIES: &[&str] = &["ipv4", "quic", "udp", "tcp-fallback", "hole-punch"];

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum NodeEvent {
    NodeState(NodeStateEvent),
    PathChanged(PathChangeEvent),
    ServiceProxy(LoopbackProxyEvent),
}

pub struct NodeRuntimeConfig {
    pub agent: AgentConfig,
    pub data_dir: PathBuf,
    pub ca_cert_pem: Option<String>,
    pub enrollment_token: Option<String>,
    pub enable_tun: bool,
    pub runtime: ClientRuntimeConfig,
    pub events: Option<mpsc::UnboundedSender<NodeEvent>>,
    pub received_packets: Option<mpsc::UnboundedSender<(NodeId, Vec<u8>)>>,
}

pub struct RunningNode {
    shared: Arc<NodeShared>,
    registry: Arc<PeerRegistry>,
    net: Arc<NodeNet>,
    ctx: Arc<NodeRuntimeContext>,
    stop_tx: watch::Sender<bool>,
    main_task: Mutex<Option<JoinHandle<()>>>,
    tun_task: Mutex<Option<JoinHandle<()>>>,
    service_proxies: Mutex<Option<RunningServiceProxies>>,
    lock_file: File,
    enable_tun: bool,
}

impl RunningNode {
    pub fn status(&self) -> NetworkStatus {
        let mut status = self.shared.status();
        status.service_proxies = self.proxy_status();
        status
    }

    pub fn net_listen_addr(&self) -> std::net::SocketAddr {
        self.net.listen_addr
    }

    pub fn proxy_status(&self) -> Vec<LoopbackProxyStatus> {
        self.service_proxies
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(RunningServiceProxies::statuses))
            .unwrap_or_default()
    }

    pub async fn wait_connected(&self, timeout: Duration) -> SkeinResult<NetworkStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.shared.status();
            let tun_ready = !self.enable_tun || status.virtual_interface.present;
            if status.runtime == NetworkRuntimeState::Connected && tun_ready {
                return Ok(status);
            }
            if status.runtime == NetworkRuntimeState::Failed
                && let Some(error) = status.last_error
            {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!(
                        "node {} did not connect within {} ms",
                        self.shared.node_id(),
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn wait_peer_path(
        &self,
        peer_id: &NodeId,
        expected: PathKind,
        timeout: Duration,
    ) -> SkeinResult<PeerPathState> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(peer) = self
                .shared
                .status()
                .peers
                .into_iter()
                .find(|peer| &peer.node_id == peer_id)
                && peer.path == expected
            {
                return Ok(peer);
            }
            if Instant::now() >= deadline {
                let current = self
                    .shared
                    .status()
                    .peers
                    .into_iter()
                    .find(|peer| &peer.node_id == peer_id);
                return Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!(
                        "peer {peer_id} did not reach path {} within {} ms",
                        match expected {
                            PathKind::Connecting => "connecting",
                            PathKind::Direct => "direct",
                            PathKind::Relayed => "relayed",
                            PathKind::Unreachable => "unreachable",
                        },
                        timeout.as_millis()
                    ),
                )
                .with_details(json!({ "current": current })));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub fn set_direct_mode(&self, mode: DirectMode) {
        let _ = self.shared.mode_tx.send_replace(mode);
        self.registry.set_mode(mode);
    }

    /// Test hook: overrides the local candidate provider used by the runtime's
    /// periodic host-candidate refresh (`None` restores OS interface
    /// enumeration). The change is picked up on the next refresh tick.
    #[doc(hidden)]
    pub fn set_test_host_candidates(&self, candidates: Option<Vec<CandidateAddr>>) {
        self.net.set_candidate_override(candidates);
    }

    /// Test hook: returns the candidates currently produced by the local
    /// candidate provider (override if set, otherwise OS interface enumeration).
    #[doc(hidden)]
    pub fn test_host_candidates(&self) -> Vec<CandidateAddr> {
        self.net.host_candidates()
    }

    pub fn inject_packet(&self, destination: Ipv4Addr, packet: Vec<u8>) -> SkeinResult<()> {
        let Some((_, sender)) = self.shared.route_for(destination) else {
            return Err(SkeinError::not_found(format!(
                "no virtual-LAN route for {destination}"
            )));
        };
        sender.try_send(packet).map_err(|_| {
            SkeinError::unavailable(format!("peer outbound queue is full for {destination}"))
        })
    }

    pub async fn renew_certificate(&self) -> SkeinResult<DateTime<Utc>> {
        let client = self
            .ctx
            .signaling
            .read()
            .await
            .as_ref()
            .cloned()
            .ok_or_else(|| {
                SkeinError::unavailable("node is not connected to coordination server")
            })?;
        renew_certificate_with(&self.ctx, &client).await
    }

    pub async fn shutdown(self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self
            .main_task
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        }
        self.registry.shutdown_all().await;
        let proxies = self
            .service_proxies
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(proxies) = proxies {
            proxies.shutdown().await;
        }
        if let Some(task) = self.tun_task.lock().ok().and_then(|mut guard| guard.take()) {
            task.abort();
            let _ = task.await;
        }
        let interface = self
            .shared
            .interface
            .read()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(interface) = interface {
            let _ = interface.close().await;
        }
        self.net.shutdown().await;
        self.shared
            .set_runtime(NetworkRuntimeState::Disconnected, None);
        drop(self.lock_file);
    }
}

struct NodeRuntimeContext {
    shared: Arc<NodeShared>,
    net: Arc<NodeNet>,
    signaling: Arc<RwLock<Option<Arc<SignalingClient>>>>,
    agent: AgentConfig,
    runtime: ClientRuntimeConfig,
    files: NodeFiles,
    relay_preference: Option<String>,
    coordination_candidates: StdRwLock<Vec<String>>,
    relay_candidates: Arc<StdRwLock<Vec<String>>>,
    local_change_tx: watch::Sender<u64>,
    capabilities: Vec<String>,
}

impl NodeRuntimeContext {
    fn notify_local_candidates_changed(&self) {
        let next = self.local_change_tx.borrow().wrapping_add(1);
        let _ = self.local_change_tx.send(next);
    }

    fn coordination_candidates(&self) -> Vec<String> {
        self.coordination_candidates
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn relay_candidates(&self) -> Vec<String> {
        self.relay_candidates
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn merge_coordination_urls(&self, urls: &[String]) {
        let mut changed = false;
        if let Ok(mut guard) = self.coordination_candidates.write() {
            for url in urls {
                let trimmed = url.trim();
                if !trimmed.is_empty() && !guard.iter().any(|existing| existing == trimmed) {
                    guard.push(trimmed.to_owned());
                    changed = true;
                }
            }
        }
        if changed {
            self.sync_shared_endpoints();
        }
    }

    fn merge_relay_urls(&self, urls: &[String]) {
        let mut changed = false;
        if let Ok(mut guard) = self.relay_candidates.write() {
            for url in urls {
                let trimmed = url.trim();
                if !trimmed.is_empty() && !guard.iter().any(|existing| existing == trimmed) {
                    guard.push(trimmed.to_owned());
                    changed = true;
                }
            }
        }
        if changed {
            self.sync_shared_endpoints();
        }
    }

    fn merge_relay_directory(&self, directory: &[RelayServerInfo]) {
        let urls: Vec<String> = directory.iter().map(|relay| relay.url.clone()).collect();
        self.merge_relay_urls(&urls);
    }

    fn merge_from_allocation(&self, allocation: &RelayAllocation) {
        let mut urls = Vec::with_capacity(1 + allocation.fallback_relay_urls.len());
        urls.push(allocation.relay_url.clone());
        urls.extend(allocation.fallback_relay_urls.iter().cloned());
        self.merge_relay_urls(&urls);
    }

    fn merge_from_error(&self, error: &SkeinError) {
        let Some(details) = &error.details else {
            return;
        };
        if let Some(urls) = details
            .get("coordination_urls")
            .and_then(serde_json::Value::as_array)
        {
            let urls: Vec<String> = urls
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect();
            self.merge_coordination_urls(&urls);
        }
        if let Some(directory) = details.get("relay_directory").cloned()
            && let Ok(directory) = serde_json::from_value::<Vec<RelayServerInfo>>(directory)
        {
            self.merge_relay_directory(&directory);
        }
        if let Some(urls) = details
            .get("relay_urls")
            .and_then(serde_json::Value::as_array)
        {
            let urls: Vec<String> = urls
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect();
            self.merge_relay_urls(&urls);
        }
    }

    fn activate_coordination_url(&self, url: &str) {
        let mut changed = false;
        if let Ok(mut guard) = self.coordination_candidates.write()
            && guard.first().map(String::as_str) != Some(url)
        {
            if let Some(position) = guard.iter().position(|existing| existing == url) {
                let value = guard.remove(position);
                guard.insert(0, value);
            } else {
                guard.insert(0, url.to_owned());
            }
            changed = true;
        }
        if changed {
            self.sync_shared_endpoints();
        }
    }

    fn demote_coordination_url(&self, url: &str) {
        let mut changed = false;
        if let Ok(mut guard) = self.coordination_candidates.write()
            && let Some(position) = guard.iter().position(|existing| existing == url)
            && guard.len() > 1
        {
            let value = guard.remove(position);
            guard.push(value);
            changed = true;
        }
        if changed {
            self.sync_shared_endpoints();
        }
    }

    fn sync_shared_endpoints(&self) {
        let coordination = self.coordination_candidates();
        let active = coordination
            .first()
            .cloned()
            .unwrap_or_else(|| self.agent.server.coordination_url.clone());
        let failover_coordination_urls: Vec<String> = coordination
            .into_iter()
            .filter(|url| url != &active)
            .collect();
        let relays = self.relay_candidates();
        let relay_url = self
            .agent
            .server
            .relay_url
            .clone()
            .or_else(|| relays.first().cloned());
        let failover_relay_urls: Vec<String> = relays
            .into_iter()
            .filter(|url| Some(url) != relay_url.as_ref())
            .collect();
        let endpoints = ServerEndpoints {
            coordination_url: active,
            relay_url,
            failover_coordination_urls,
            failover_relay_urls,
        };
        if let Ok(mut guard) = self.shared.server.write() {
            *guard = endpoints;
        }
        self.shared.bump();
    }
}

/// Probes every known coordination endpoint over the shared data UDP socket
/// and returns one labelled observation per reachable observer.
async fn probe_nat_observations(ctx: &Arc<NodeRuntimeContext>) -> Vec<NatObservation> {
    let mut targets: Vec<(String, SocketAddr)> = Vec::new();
    for url in ctx.coordination_candidates() {
        let Ok((_scheme, host, port)) = parse_endpoint_url("coordination_url", &url) else {
            continue;
        };
        let Ok(addresses) = crate::signaling::resolve_host_addresses(&host, port) else {
            continue;
        };
        let Some(address) = addresses
            .iter()
            .copied()
            .find(SocketAddr::is_ipv4)
            .or_else(|| addresses.first().copied())
        else {
            continue;
        };
        if !targets.iter().any(|(_, existing)| *existing == address) {
            targets.push((url, address));
        }
    }
    let mut set = tokio::task::JoinSet::new();
    for (observer, target) in targets.into_iter().take(8) {
        let net = Arc::clone(&ctx.net);
        set.spawn(async move {
            let observed = net.probe_binding(target, Duration::from_millis(700)).await;
            (observer, observed)
        });
    }
    let mut observations = Vec::new();
    while let Some(result) = set.join_next().await {
        if let Ok((observer, Some(observed))) = result {
            observations.push(NatObservation {
                observer,
                observed_addr: observed.to_string(),
            });
        }
    }
    observations.sort_by(|left, right| left.observer.cmp(&right.observer));
    observations
}

fn candidate_snapshot(
    base: Vec<CandidateAddr>,
    observations: &[NatObservation],
) -> (Vec<CandidateAddr>, Vec<String>) {
    let observed: Vec<String> = observations
        .iter()
        .map(|observation| observation.observed_addr.clone())
        .collect();
    let mut candidates = base;
    merge_srflx_candidates(&mut candidates, &observed);
    (candidates, observed)
}

async fn push_address_update(
    ctx: &Arc<NodeRuntimeContext>,
    client: &SignalingClient,
    observations: &[NatObservation],
) -> Option<PeerSyncResponse> {
    let (candidates, _) = candidate_snapshot(ctx.net.host_candidates(), observations);
    let request = AddressUpdateRequest {
        network_id: ctx.agent.network_id.clone(),
        node_id: ctx.shared.node_id(),
        candidates,
        nat_observations: observations.to_vec(),
        listen_port: Some(ctx.net.listen_addr.port()),
    };
    let value = client
        .call(
            requests::ADDRESS_UPDATE,
            serde_json::to_value(&request).ok()?,
            None,
        )
        .await
        .ok()?;
    serde_json::from_value::<PeerSyncResponse>(value).ok()
}

type PeerRoute = (u64, mpsc::Sender<Vec<u8>>);

struct NodeShared {
    identity: Arc<NodeIdentity>,
    enrolled: RwLock<EnrolledState>,
    network_id: NetworkId,
    server: StdRwLock<ServerEndpoints>,
    network: StdRwLock<Option<NetworkConfig>>,
    server_role: StdRwLock<Option<ServerRole>>,
    runtime: StdRwLock<NetworkRuntimeState>,
    local_node: StdRwLock<Option<NodeState>>,
    nodes: StdRwLock<BTreeMap<NodeId, NodeState>>,
    peers: StdRwLock<BTreeMap<NodeId, PeerPathState>>,
    allowed_peers: StdRwLock<HashSet<NodeId>>,
    routes: StdRwLock<HashMap<Ipv4Addr, PeerRoute>>,
    interface: StdRwLock<Option<Arc<dyn VirtualInterface>>>,
    last_error: StdRwLock<Option<SkeinError>>,
    connected_at: StdRwLock<Option<DateTime<Utc>>>,
    mode_tx: watch::Sender<DirectMode>,
    events: Option<mpsc::UnboundedSender<NodeEvent>>,
    received_packets: Option<mpsc::UnboundedSender<(NodeId, Vec<u8>)>>,
    seq: AtomicU64,
    updated_at: StdRwLock<DateTime<Utc>>,
}

impl NodeShared {
    fn node_id(&self) -> NodeId {
        self.identity.node_id().clone()
    }

    fn bump(&self) -> u64 {
        if let Ok(mut guard) = self.updated_at.write() {
            *guard = Utc::now();
        }
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn status(&self) -> NetworkStatus {
        let network = self.network.read().ok().and_then(|guard| guard.clone());
        let server_role = self.server_role.read().ok().and_then(|guard| *guard);
        let runtime = self
            .runtime
            .read()
            .map(|guard| *guard)
            .unwrap_or(NetworkRuntimeState::Disconnected);
        let local_node = self.local_node.read().ok().and_then(|guard| guard.clone());
        let virtual_interface = self
            .interface
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().map(|iface| iface.state()))
            .unwrap_or_default();
        let peers: Vec<PeerPathState> = self
            .peers
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        let local_snapshot = local_node.clone();
        let mut nodes: Vec<NodeState> = self
            .nodes
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();
        if let Some(local) = &local_snapshot {
            nodes.retain(|node| node.node_id != local.node_id);
            nodes.insert(0, local.clone());
        }
        let mut status = NetworkStatus {
            network_id: Some(self.network_id.clone()),
            network_name: network.as_ref().map(|value| value.name.clone()),
            virtual_cidr: network.as_ref().map(|value| value.cidr.clone()),
            mtu: network.as_ref().map(|value| value.mtu),
            interface_metric: network.as_ref().map(|value| value.interface_metric),
            server: self.server.read().ok().map(|guard| guard.clone()),
            server_role,
            direct_mode: Some(*self.mode_tx.borrow()),
            runtime,
            local_node,
            virtual_interface,
            peers,
            nodes,
            mesh_group: None,
            service_proxies: Vec::new(),
            summary: NetworkSummary::default(),
            last_error: self.last_error.read().ok().and_then(|guard| guard.clone()),
            connected_at: self.connected_at.read().ok().and_then(|guard| *guard),
            updated_at: self
                .updated_at
                .read()
                .map(|guard| *guard)
                .unwrap_or_else(|_| Utc::now()),
            seq: self.seq.load(Ordering::Relaxed),
        };
        status.recompute_summary();
        status
    }

    fn set_runtime(&self, state: NetworkRuntimeState, error: Option<SkeinError>) {
        if let Ok(mut guard) = self.runtime.write() {
            *guard = state;
        }
        if let Ok(mut guard) = self.last_error.write() {
            *guard = error;
        }
        if state == NetworkRuntimeState::Connected
            && let Ok(mut guard) = self.connected_at.write()
            && guard.is_none()
        {
            *guard = Some(Utc::now());
        }
        let node_snapshot = {
            let mut guard = match self.local_node.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(node) = guard.as_mut() {
                node.online = state == NetworkRuntimeState::Connected;
                node.updated_at = Utc::now();
                Some(node.clone())
            } else {
                None
            }
        };
        self.bump();
        if let Some(node) = node_snapshot {
            self.emit_node_event(node, NodeStateChange::Updated);
        }
    }

    fn set_network(&self, network: NetworkConfig, role: ServerRole) {
        if let Ok(mut guard) = self.network.write() {
            *guard = Some(network);
        }
        if let Ok(mut guard) = self.server_role.write() {
            *guard = Some(role);
        }
    }

    fn set_local_node(&self, node: NodeState) {
        let (changed, snapshot) = {
            let mut guard = match self.local_node.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let changed = match guard.as_ref() {
                None => true,
                Some(old) => {
                    old.online != node.online
                        || old.virtual_ip != node.virtual_ip
                        || old.candidates != node.candidates
                        || old.nat_type != node.nat_type
                        || old.cert_not_after != node.cert_not_after
                        || old.node_name != node.node_name
                }
            };
            *guard = Some(node.clone());
            (changed, node)
        };
        self.bump();
        if changed {
            self.emit_node_event(snapshot, NodeStateChange::Updated);
        }
    }

    fn mark_peer_offline(&self, peer: &NodeState) {
        if let Ok(mut guard) = self.peers.write() {
            let existing = guard.get(&peer.node_id);
            let state = PeerPathState {
                network_id: peer.network_id.clone(),
                node_id: peer.node_id.clone(),
                virtual_ip: peer.virtual_ip.clone(),
                online: false,
                path: PathKind::Unreachable,
                transport: None,
                direct_addr: None,
                candidate_addrs: Vec::new(),
                nat_type: None,
                metrics: existing
                    .map(|value| value.metrics.clone())
                    .unwrap_or_default(),
                relay: None,
                updated_at: Utc::now(),
            };
            guard.insert(peer.node_id.clone(), state);
        }
        self.bump();
    }

    fn apply_peer_nodes(&self, peers: &[NodeState]) {
        let allowed: HashSet<NodeId> = peers.iter().map(|peer| peer.node_id.clone()).collect();
        if let Ok(mut guard) = self.allowed_peers.write() {
            *guard = allowed.clone();
        }
        let mut events = Vec::new();
        {
            let mut known = match self.nodes.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            for peer in peers {
                let old = known.get(&peer.node_id).cloned();
                let change = match &old {
                    None if peer.online => Some(NodeStateChange::Online),
                    Some(old) if !old.online && peer.online => Some(NodeStateChange::Online),
                    Some(old) if old.online && !peer.online => Some(NodeStateChange::Offline),
                    Some(old)
                        if old.online
                            && peer.online
                            && (old.virtual_ip != peer.virtual_ip
                                || old.candidates != peer.candidates
                                || old.nat_type != peer.nat_type
                                || old.node_name != peer.node_name) =>
                    {
                        Some(NodeStateChange::Updated)
                    }
                    _ => None,
                };
                if let Some(change) = change {
                    events.push((peer.clone(), change));
                }
                known.insert(peer.node_id.clone(), peer.clone());
            }
            let keep: HashSet<NodeId> = peers.iter().map(|peer| peer.node_id.clone()).collect();
            let removed: Vec<NodeId> = known
                .keys()
                .filter(|node_id| !keep.contains(*node_id))
                .cloned()
                .collect();
            for node_id in removed {
                if let Some(old) = known.remove(&node_id) {
                    events.push((old, NodeStateChange::Offline));
                }
            }
        }
        for (node, change) in events {
            self.emit_node_event(node, change);
        }
        if let Ok(mut paths) = self.peers.write() {
            paths.retain(|node_id, _| allowed.contains(node_id));
        }
    }

    fn emit_node_event(&self, node: NodeState, change: NodeStateChange) {
        if let Some(events) = &self.events {
            let _ = events.send(NodeEvent::NodeState(NodeStateEvent {
                network_id: node.network_id.clone(),
                node,
                change,
                occurred_at: Utc::now(),
            }));
        }
    }

    fn set_interface(&self, interface: Arc<dyn VirtualInterface>) {
        if let Ok(mut guard) = self.interface.write() {
            *guard = Some(interface);
        }
        self.bump();
    }

    fn set_route(&self, vip: Ipv4Addr, generation: u64, sender: mpsc::Sender<Vec<u8>>) {
        if let Ok(mut guard) = self.routes.write() {
            guard.insert(vip, (generation, sender));
        }
    }

    fn remove_route(&self, vip: Ipv4Addr, generation: u64) {
        if let Ok(mut guard) = self.routes.write()
            && guard
                .get(&vip)
                .is_some_and(|(current, _)| *current == generation)
        {
            guard.remove(&vip);
        }
    }

    fn route_for(&self, vip: Ipv4Addr) -> Option<(u64, mpsc::Sender<Vec<u8>>)> {
        self.routes
            .read()
            .ok()
            .and_then(|guard| guard.get(&vip).cloned())
    }
}

#[async_trait]
impl NodeObserver for NodeShared {
    fn update_peer(&self, state: PeerPathState) {
        let allowed = self
            .allowed_peers
            .read()
            .map(|guard| guard.contains(&state.node_id))
            .unwrap_or(false);
        if !allowed {
            return;
        }
        if let Ok(mut guard) = self.peers.write() {
            guard.insert(state.node_id.clone(), state);
        }
        self.bump();
    }

    fn emit_path_change(&self, event: PathChangeEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(NodeEvent::PathChanged(event));
        }
    }

    fn emit_node_state(&self, node: NodeState, change: NodeStateChange) {
        self.emit_node_event(node, change);
    }

    async fn deliver_packet(&self, from: NodeId, packet: Vec<u8>) {
        if let Some(packets) = &self.received_packets {
            let _ = packets.send((from, packet.clone()));
        }
        let interface = self.interface.read().ok().and_then(|guard| guard.clone());
        if let Some(interface) = interface
            && let Err(error) = interface.write_packet(&packet).await
        {
            tracing::debug!(code = %error.code, message = %error.message, "failed to write packet to virtual interface");
        }
    }
}

struct PeerRegistry {
    peers: Mutex<HashMap<NodeId, PeerControl>>,
    generation: AtomicU64,
}

struct PeerControl {
    generation: u64,
    virtual_ip: Option<Ipv4Addr>,
    candidates_tx: watch::Sender<Vec<CandidateAddr>>,
    mode_tx: watch::Sender<DirectMode>,
    relay_tx: mpsc::Sender<RelayAllocation>,
    outbound_tx: mpsc::Sender<Vec<u8>>,
    stop_tx: watch::Sender<bool>,
    join: JoinHandle<()>,
}

impl PeerRegistry {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            peers: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
        })
    }

    fn ensure_peer(&self, ctx: &NodeRuntimeContext, peer: &NodeState) {
        let mut guard = self
            .peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next_vip = peer
            .virtual_ip
            .as_deref()
            .and_then(|vip| vip.parse::<Ipv4Addr>().ok());
        if let Some(control) = guard.get_mut(&peer.node_id) {
            if *control.candidates_tx.borrow() != peer.candidates {
                let _ = control.candidates_tx.send(peer.candidates.clone());
            }
            if control.virtual_ip != next_vip {
                if let Some(old_vip) = control.virtual_ip {
                    ctx.shared.remove_route(old_vip, control.generation);
                }
                if let Some(ip) = next_vip {
                    ctx.shared
                        .set_route(ip, control.generation, control.outbound_tx.clone());
                }
                control.virtual_ip = next_vip;
            } else if let Some(ip) = next_vip {
                ctx.shared
                    .set_route(ip, control.generation, control.outbound_tx.clone());
            }
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let (candidates_tx, candidates_rx) = watch::channel(peer.candidates.clone());
        let mode = *ctx.shared.mode_tx.borrow();
        let (mode_tx, mode_rx) = watch::channel(mode);
        let (relay_tx, relay_rx) = mpsc::channel(16);
        let (outbound_tx, outbound_rx) = mpsc::channel(256);
        let (stop_tx, stop_rx) = watch::channel(false);
        let peer_id = peer.node_id.clone();
        let observer: Arc<dyn NodeObserver> = ctx.shared.clone();
        let task_config = PeerTaskRuntimeConfig {
            network_id: ctx.agent.network_id.clone(),
            own_node_id: ctx.shared.node_id(),
            peer: peer.clone(),
            net: Arc::clone(&ctx.net),
            signaling: Arc::clone(&ctx.signaling),
            observer,
            runtime: ctx.runtime.clone(),
            relay_url_preference: ctx.relay_preference.clone(),
            relay_candidates: Arc::clone(&ctx.relay_candidates),
            candidates_rx,
            local_change_rx: ctx.local_change_tx.subscribe(),
            mode_rx,
            relay_rx,
            outbound_rx,
            stop_rx,
        };
        let join = tokio::spawn(run_peer_task(task_config));
        if let Some(ip) = next_vip {
            ctx.shared.set_route(ip, generation, outbound_tx.clone());
        }
        guard.insert(
            peer_id,
            PeerControl {
                generation,
                virtual_ip: next_vip,
                candidates_tx,
                mode_tx,
                relay_tx,
                outbound_tx,
                stop_tx,
                join,
            },
        );
    }

    fn remove_peer(&self, node_id: &NodeId, shared: &NodeShared) {
        let control = self
            .peers
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(node_id));
        if let Some(control) = control {
            let _ = control.stop_tx.send(true);
            if let Some(vip) = control.virtual_ip {
                shared.remove_route(vip, control.generation);
            }
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), control.join).await;
            });
        }
    }

    fn retain_peers(&self, keep: &HashSet<NodeId>, shared: &NodeShared) {
        let stale: Vec<NodeId> = self
            .peers
            .lock()
            .map(|guard| {
                guard
                    .keys()
                    .filter(|node_id| !keep.contains(*node_id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for node_id in stale {
            self.remove_peer(&node_id, shared);
        }
    }

    fn deliver_relay(&self, allocation: RelayAllocation) {
        if let Ok(guard) = self.peers.lock()
            && let Some(control) = guard.get(&allocation.peer_node_id)
        {
            let _ = control.relay_tx.try_send(allocation);
        }
    }

    fn set_mode(&self, mode: DirectMode) {
        if let Ok(guard) = self.peers.lock() {
            for control in guard.values() {
                let _ = control.mode_tx.send(mode);
            }
        }
    }

    async fn shutdown_all(&self) {
        let controls: Vec<PeerControl> = self
            .peers
            .lock()
            .ok()
            .map(|mut guard| guard.drain().map(|(_, control)| control).collect())
            .unwrap_or_default();
        for control in &controls {
            let _ = control.stop_tx.send(true);
        }
        for control in controls {
            let _ = tokio::time::timeout(Duration::from_secs(2), control.join).await;
        }
    }
}

fn choose_capabilities(agent: &AgentConfig, enable_tun: bool) -> Vec<String> {
    let requested = if agent.capabilities.is_empty() {
        DEFAULT_CAPABILITIES
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
    } else {
        agent.capabilities.clone()
    };
    let mut capabilities: Vec<String> = intersect_capabilities(&requested, KNOWN_CAPABILITIES);
    if enable_tun && !capabilities.iter().any(|capability| capability == "tun") {
        capabilities.push("tun".to_owned());
    }
    let has_enabled_proxies = agent.service_proxies.iter().any(|proxy| proxy.enabled);
    if enable_tun
        && has_enabled_proxies
        && !capabilities
            .iter()
            .any(|capability| capability == "service-proxy")
    {
        capabilities.push("service-proxy".to_owned());
    }
    if !(enable_tun && has_enabled_proxies) {
        capabilities.retain(|capability| capability != "service-proxy");
    }
    capabilities
}

pub async fn start_node(config: NodeRuntimeConfig) -> SkeinResult<RunningNode> {
    let files = NodeFiles::new(&config.data_dir);
    std::fs::create_dir_all(&files.data_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create node data directory {}: {error}",
            files.data_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&files.data_dir, std::fs::Permissions::from_mode(0o700));
    }
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&files.lock)
        .map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot open node lock {}: {error}",
                files.lock.display()
            ))
        })?;
    lock_file.try_lock_exclusive().map_err(|error| {
        SkeinError::conflict(format!(
            "another node runtime is already using {}: {error}",
            files.data_dir.display()
        ))
    })?;

    let identity = Arc::new(load_or_generate_identity(&files)?);
    let configured_ca = resolve_configured_ca(&files, &config)?;
    if !files.is_enrolled() {
        let Some(token) = config.enrollment_token.as_deref() else {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node is not enrolled; provide an enrollment token",
            ));
        };
        let ca_pem = configured_ca.ok_or_else(|| {
            SkeinError::validation("server CA is required for enrollment (ca_file or ca_cert_pem)")
        })?;
        enroll_and_save(&files, &identity, &config, &ca_pem, token, &config.runtime).await?;
    } else if is_certificate_expired(&load_enrolled(&files)?, Utc::now()) {
        let Some(token) = config.enrollment_token.as_deref() else {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node certificate has expired; re-enroll with a fresh token",
            ));
        };
        let ca_pem =
            configured_ca.unwrap_or_else(|| std::fs::read_to_string(&files.ca).unwrap_or_default());
        if ca_pem.trim().is_empty() {
            return Err(SkeinError::validation(
                "server CA is required to re-enroll an expired node",
            ));
        }
        enroll_and_save(&files, &identity, &config, &ca_pem, token, &config.runtime).await?;
    }
    let material: NodeMaterial = load_material(&files)?;
    let capabilities = choose_capabilities(&config.agent, config.enable_tun);
    let (mode_tx, _) = watch::channel(config.agent.direct_mode);
    let network = material.enrolled.network.clone();
    let local_node = NodeState {
        network_id: material.enrolled.network_id.clone(),
        node_id: material.enrolled.node_id.clone(),
        node_name: material.enrolled.node_name.clone(),
        tenant_id: material.enrolled.tenant_id.clone(),
        virtual_ip: Some(material.enrolled.virtual_ip.clone()),
        online: false,
        capabilities: capabilities.clone(),
        candidates: Vec::new(),
        observed_addr: None,
        nat_type: None,
        agent_version: Some(VERSION.to_owned()),
        cert_not_after: Some(material.enrolled.cert_not_after),
        updated_at: Utc::now(),
    };
    let shared = Arc::new(NodeShared {
        identity: Arc::clone(&identity),
        enrolled: RwLock::new(material.enrolled.clone()),
        network_id: material.enrolled.network_id.clone(),
        server: StdRwLock::new(config.agent.server.clone()),
        network: StdRwLock::new(Some(network)),
        server_role: StdRwLock::new(None),
        runtime: StdRwLock::new(NetworkRuntimeState::Connecting),
        local_node: StdRwLock::new(Some(local_node)),
        nodes: StdRwLock::new(BTreeMap::new()),
        peers: StdRwLock::new(BTreeMap::new()),
        allowed_peers: StdRwLock::new(HashSet::new()),
        routes: StdRwLock::new(HashMap::new()),
        interface: StdRwLock::new(None),
        last_error: StdRwLock::new(None),
        connected_at: StdRwLock::new(None),
        mode_tx,
        events: config.events.clone(),
        received_packets: config.received_packets.clone(),
        seq: AtomicU64::new(0),
        updated_at: StdRwLock::new(Utc::now()),
    });

    let virtual_cidr = material
        .enrolled
        .network
        .cidr
        .parse::<ipnet::IpNet>()
        .map_err(|error| {
            SkeinError::validation(format!("invalid virtual CIDR in enrollment state: {error}"))
        })?;
    let local_ip: Ipv4Addr = material.enrolled.virtual_ip.parse().map_err(|error| {
        SkeinError::validation(format!("invalid virtual IP in enrollment state: {error}"))
    })?;
    let has_enabled_proxies = config
        .agent
        .service_proxies
        .iter()
        .any(|proxy| proxy.enabled);
    if has_enabled_proxies && !config.enable_tun {
        return Err(SkeinError::validation(
            "service_proxies require the virtual network interface; remove --no-tun or disable the proxies",
        ));
    }
    let net = NodeNet::start(
        material.enrolled.node_id.clone(),
        material.node_cert_pem.clone(),
        identity.key_pem().to_owned(),
        material.ca_cert_pem.clone(),
        config.agent.listen_port,
        Some(virtual_cidr),
    )
    .await?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tun_task = None;
    let mut service_proxies = None;
    if config.enable_tun {
        let cidr = material.enrolled.network.cidr.parse().map_err(|error| {
            SkeinError::validation(format!("invalid virtual CIDR in enrollment state: {error}"))
        })?;
        let interface = tun::create(VirtualInterfaceOptions {
            interface_name: config
                .agent
                .interface_name
                .clone()
                .unwrap_or_else(|| DEFAULT_INTERFACE_NAME.to_owned()),
            local_virtual_ip: local_ip,
            cidr,
            mtu: material.enrolled.network.mtu,
            metric: material.enrolled.network.interface_metric,
            runtime_dir: config.data_dir.clone(),
        })
        .await?;
        if has_enabled_proxies {
            match RunningServiceProxies::start(
                material.enrolled.network_id.clone(),
                material.enrolled.node_id.clone(),
                local_ip,
                &config.agent.service_proxies,
                config.events.clone(),
            )
            .await
            {
                Ok(running) => service_proxies = Some(running),
                Err(error) => {
                    let _ = interface.close().await;
                    net.shutdown().await;
                    return Err(error);
                }
            }
        }
        shared.set_interface(Arc::clone(&interface));
        let read_shared = Arc::clone(&shared);
        let mut read_stop = stop_rx.clone();
        tun_task = Some(tokio::spawn(async move {
            let mut buffer = vec![0_u8; 65_535];
            loop {
                let packet = tokio::select! {
                    _ = read_stop.changed() => break,
                    packet = interface.read_packet(&mut buffer) => packet,
                };
                let count = match packet {
                    Ok(count) if count > 0 => count,
                    Ok(_) => continue,
                    Err(_) => {
                        if *read_stop.borrow() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        continue;
                    }
                };
                let bytes = &buffer[..count];
                let Some(destination) = ipv4_destination(bytes) else {
                    continue;
                };
                let routed = read_shared.route_for(destination);
                if let Some((_generation, sender)) = routed {
                    let _ = sender.try_send(bytes.to_vec());
                }
            }
        }));
    }

    let signaling = Arc::new(RwLock::new(None));
    let relay_candidates = Arc::new(StdRwLock::new(config.agent.server.relay_urls()));
    let (local_change_tx, _local_change_rx) = watch::channel(0_u64);
    let ctx = Arc::new(NodeRuntimeContext {
        shared: Arc::clone(&shared),
        net: Arc::clone(&net),
        signaling: Arc::clone(&signaling),
        relay_preference: config.agent.server.relay_url.clone(),
        coordination_candidates: StdRwLock::new(config.agent.server.coordination_urls()),
        relay_candidates,
        local_change_tx,
        agent: config.agent.clone(),
        runtime: config.runtime.clone(),
        files: files.clone(),
        capabilities,
    });
    let registry = PeerRegistry::new();
    let main_ctx = Arc::clone(&ctx);
    let main_registry = Arc::clone(&registry);
    let main_stop = stop_rx.clone();
    let main_task = tokio::spawn(async move {
        run_node_main(main_ctx, main_registry, main_stop).await;
    });
    Ok(RunningNode {
        shared,
        registry,
        net,
        ctx,
        stop_tx,
        main_task: Mutex::new(Some(main_task)),
        tun_task: Mutex::new(tun_task),
        service_proxies: Mutex::new(service_proxies),
        lock_file,
        enable_tun: config.enable_tun,
    })
}

/// Enrolls a node and persists its certificate/CA without starting the data
/// plane. Used by `skein-agent enroll` and remote installation scripts.
pub async fn enroll_agent(
    agent: AgentConfig,
    data_dir: PathBuf,
    ca_cert_pem: String,
    token: &str,
    enable_tun: bool,
    runtime: &ClientRuntimeConfig,
) -> SkeinResult<EnrolledState> {
    let files = NodeFiles::new(&data_dir);
    std::fs::create_dir_all(&files.data_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create node data directory {}: {error}",
            files.data_dir.display()
        ))
    })?;
    let identity = load_or_generate_identity(&files)?;
    let config = NodeRuntimeConfig {
        agent,
        data_dir,
        ca_cert_pem: Some(ca_cert_pem.clone()),
        enrollment_token: Some(token.to_owned()),
        enable_tun,
        runtime: runtime.clone(),
        events: None,
        received_packets: None,
    };
    enroll_and_save(&files, &identity, &config, &ca_cert_pem, token, runtime).await?;
    load_enrolled(&files)
}

fn resolve_configured_ca(
    files: &NodeFiles,
    config: &NodeRuntimeConfig,
) -> SkeinResult<Option<String>> {
    if let Some(pem) = &config.ca_cert_pem
        && !pem.trim().is_empty()
    {
        return Ok(Some(pem.clone()));
    }
    if let Some(path) = &config.agent.ca_file {
        let pem = std::fs::read_to_string(path).map_err(|error| {
            SkeinError::unavailable(format!("cannot read CA file {path}: {error}"))
        })?;
        return Ok(Some(pem));
    }
    if files.ca.is_file() {
        return Ok(Some(std::fs::read_to_string(&files.ca).map_err(
            |error| SkeinError::unavailable(format!("cannot read {}: {error}", files.ca.display())),
        )?));
    }
    Ok(None)
}

async fn enroll_and_save(
    files: &NodeFiles,
    identity: &NodeIdentity,
    config: &NodeRuntimeConfig,
    ca_pem: &str,
    token: &str,
    runtime: &ClientRuntimeConfig,
) -> SkeinResult<()> {
    let capabilities = choose_capabilities(&config.agent, config.enable_tun);
    let endpoints = config.agent.server.coordination_urls();
    let mut last_error: Option<SkeinError> = None;
    let mut enrolled_response = None;
    for endpoint in &endpoints {
        match enroll_node(
            endpoint,
            ca_pem,
            identity,
            &config.agent.network_id,
            &config.agent.node_name,
            &capabilities,
            token,
            runtime.connect_timeout,
        )
        .await
        {
            Ok(response) => {
                enrolled_response = Some((endpoint.clone(), response));
                break;
            }
            Err(error) if error.code == ErrorCode::AuthFailed => return Err(error),
            Err(error) => {
                tracing::warn!(
                    endpoint = %endpoint,
                    code = %error.code,
                    "enrollment endpoint failed; trying next coordination endpoint"
                );
                last_error = Some(error);
            }
        }
    }
    let Some((active_endpoint, response)) = enrolled_response else {
        return Err(last_error.unwrap_or_else(|| {
            SkeinError::unavailable("no coordination endpoint available for enrollment")
        }));
    };
    if response.network.network_id != config.agent.network_id {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "coordination server returned a different network_id",
        ));
    }
    let enrolled = EnrolledState {
        node_id: response.node_id,
        network_id: response.network.network_id.clone(),
        tenant_id: response.tenant_id,
        node_name: config.agent.node_name.clone(),
        virtual_ip: response.virtual_ip,
        network: response.network,
        server_role: response.server_role,
        cert_not_after: response.cert_not_after,
        coordination_url: active_endpoint,
        relay_url: config.agent.server.relay_url.clone(),
    };
    save_enrollment(
        files,
        identity,
        &response.node_cert_pem,
        &response.ca_cert_pem,
        &enrolled,
    )
}

async fn connect_coordination_any(
    ctx: &NodeRuntimeContext,
    material: &NodeMaterial,
    endpoint_index: &mut usize,
) -> SkeinResult<(Arc<SignalingClient>, String)> {
    let candidates = ctx.coordination_candidates();
    if candidates.is_empty() {
        return Err(SkeinError::validation(
            "no coordination endpoint configured",
        ));
    }
    let mut last_error: Option<SkeinError> = None;
    for offset in 0..candidates.len() {
        let index = (*endpoint_index + offset) % candidates.len();
        let url = &candidates[index];
        match SignalingClient::connect(
            Arc::clone(&ctx.net.endpoint),
            url,
            &material.ca_cert_pem,
            Some((
                material.node_cert_pem.clone(),
                material.identity.key_pem().to_owned(),
            )),
            ctx.runtime.connect_timeout,
        )
        .await
        {
            Ok(client) => {
                *endpoint_index = index;
                return Ok((Arc::new(client), url.clone()));
            }
            Err(error) if error.code == ErrorCode::AuthFailed => return Err(error),
            Err(error) => {
                tracing::debug!(
                    endpoint = %url,
                    code = %error.code,
                    "coordination endpoint unavailable; trying next endpoint"
                );
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| SkeinError::unavailable("no coordination endpoint reachable")))
}

async fn run_node_main(
    ctx: Arc<NodeRuntimeContext>,
    registry: Arc<PeerRegistry>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut reconnect_attempt: u32 = 0;
    let mut endpoint_index: usize = 0;
    loop {
        if *stop_rx.borrow() {
            ctx.shared
                .set_runtime(NetworkRuntimeState::Disconnected, None);
            return;
        }
        ctx.shared
            .set_runtime(NetworkRuntimeState::Connecting, None);
        let material = match load_material(&ctx.files) {
            Ok(material) => material,
            Err(error) => {
                ctx.shared
                    .set_runtime(NetworkRuntimeState::Failed, Some(error));
                return;
            }
        };
        let (client, active_url) =
            match connect_coordination_any(&ctx, &material, &mut endpoint_index).await {
                Ok(value) => value,
                Err(error) => {
                    if error.code == ErrorCode::AuthFailed {
                        ctx.shared
                            .set_runtime(NetworkRuntimeState::Failed, Some(error));
                        return;
                    }
                    ctx.shared
                        .set_runtime(NetworkRuntimeState::Reconnecting, Some(error));
                    if !sleep_backoff(&mut stop_rx, &ctx.runtime, reconnect_attempt).await {
                        ctx.shared
                            .set_runtime(NetworkRuntimeState::Disconnected, None);
                        return;
                    }
                    reconnect_attempt = reconnect_attempt.saturating_add(1);
                    continue;
                }
            };
        ctx.activate_coordination_url(&active_url);

        let observations = probe_nat_observations(&ctx).await;
        let mut last_observations = observations.clone();
        let (host_candidates, _) = candidate_snapshot(ctx.net.host_candidates(), &observations);
        let hello = HelloRequest {
            network_id: ctx.agent.network_id.clone(),
            node_id: ctx.shared.node_id(),
            protocol_min: AGENT_PROTOCOL_MIN,
            protocol_max: AGENT_PROTOCOL_MAX,
            capabilities: ctx.capabilities.clone(),
            candidates: host_candidates,
            nat_observations: observations,
            listen_port: Some(ctx.net.listen_addr.port()),
            agent_version: Some(VERSION.to_owned()),
            preferred_relay_url: ctx.relay_preference.clone(),
        };
        let welcome_value = match client
            .call(
                requests::HELLO,
                serde_json::to_value(&hello).unwrap_or_default(),
                None,
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                ctx.merge_from_error(&error);
                if error.code == ErrorCode::AuthFailed {
                    ctx.shared
                        .set_runtime(NetworkRuntimeState::Failed, Some(error));
                    return;
                }
                let quick_switch = matches!(
                    error.code,
                    ErrorCode::Unavailable | ErrorCode::ProtocolUnsupported
                );
                ctx.shared
                    .set_runtime(NetworkRuntimeState::Reconnecting, Some(error));
                if quick_switch {
                    ctx.demote_coordination_url(&active_url);
                    endpoint_index = 0;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                } else if !sleep_backoff(&mut stop_rx, &ctx.runtime, reconnect_attempt).await {
                    ctx.shared
                        .set_runtime(NetworkRuntimeState::Disconnected, None);
                    return;
                }
                reconnect_attempt = reconnect_attempt.saturating_add(1);
                continue;
            }
        };
        let welcome: WelcomeResponse = match serde_json::from_value(welcome_value) {
            Ok(welcome) => welcome,
            Err(error) => {
                ctx.shared.set_runtime(
                    NetworkRuntimeState::Failed,
                    Some(SkeinError::internal(format!(
                        "invalid hello response: {error}"
                    ))),
                );
                return;
            }
        };
        ctx.merge_coordination_urls(&welcome.coordination_urls);
        ctx.merge_relay_directory(&welcome.relay_directory);
        ctx.activate_coordination_url(&active_url);
        let mut local_node = welcome.self_node.clone();
        local_node.online = true;
        local_node.agent_version = Some(VERSION.to_owned());
        ctx.shared
            .set_network(welcome.network.clone(), welcome.server_role);
        ctx.shared.set_local_node(local_node);
        {
            let mut enrolled = ctx.shared.enrolled.write().await;
            enrolled.network = welcome.network.clone();
            enrolled.server_role = welcome.server_role;
            enrolled.virtual_ip = welcome
                .self_node
                .virtual_ip
                .clone()
                .unwrap_or_else(|| enrolled.virtual_ip.clone());
        }
        *ctx.signaling.write().await = Some(Arc::clone(&client));
        let allowed: HashSet<NodeId> = welcome
            .peers
            .iter()
            .filter(|peer| peer.online)
            .map(|peer| peer.node_id.clone())
            .collect();
        registry.retain_peers(&allowed, &ctx.shared);
        ctx.shared.apply_peer_nodes(&welcome.peers);
        for peer in &welcome.peers {
            if peer.online {
                registry.ensure_peer(&ctx, peer);
            } else {
                registry.remove_peer(&peer.node_id, &ctx.shared);
                ctx.shared.mark_peer_offline(peer);
            }
        }
        for allocation in &welcome.pending_relays {
            ctx.merge_from_allocation(allocation);
            registry.deliver_relay(allocation.clone());
        }
        reconnect_attempt = 0;
        ctx.shared.set_runtime(NetworkRuntimeState::Connected, None);

        let mut events = match client
            .subscribe_events(
                &ctx.shared.node_id(),
                &ctx.agent.network_id,
                Some(welcome.state_seq),
            )
            .await
        {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(code = %error.code, "event subscription failed; reconnecting");
                ctx.merge_from_error(&error);
                *ctx.signaling.write().await = None;
                let quick_switch = matches!(
                    error.code,
                    ErrorCode::Unavailable | ErrorCode::ProtocolUnsupported
                );
                ctx.shared
                    .set_runtime(NetworkRuntimeState::Reconnecting, Some(error));
                if quick_switch {
                    ctx.demote_coordination_url(&active_url);
                    endpoint_index = 0;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                } else if !sleep_backoff(&mut stop_rx, &ctx.runtime, reconnect_attempt).await {
                    ctx.shared
                        .set_runtime(NetworkRuntimeState::Disconnected, None);
                    return;
                }
                reconnect_attempt = reconnect_attempt.saturating_add(1);
                continue;
            }
        };

        let mut last_seq = welcome.state_seq;
        let mut connected_at = Instant::now();
        let tick = ctx
            .runtime
            .heartbeat_interval
            .max(Duration::from_millis(100));
        let mut heartbeat = tokio::time::interval(tick);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut candidate_check = tokio::time::interval(Duration::from_secs(1));
        candidate_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut nat_check = tokio::time::interval(Duration::from_secs(30));
        nat_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut cert_check = tokio::time::interval(Duration::from_secs(30));
        cert_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut fatal = false;
        let mut immediate_reconnect = false;

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    let goodbye = GoodbyeRequest {
                        network_id: ctx.agent.network_id.clone(),
                        node_id: ctx.shared.node_id(),
                        reason: Some("shutdown".to_owned()),
                    };
                    let _ = tokio::time::timeout(
                        Duration::from_millis(500),
                        client.call(requests::GOODBYE, serde_json::to_value(&goodbye).unwrap_or_default(), None),
                    ).await;
                    *ctx.signaling.write().await = None;
                    ctx.shared.set_runtime(NetworkRuntimeState::Disconnected, None);
                    return;
                }
                event = events.recv() => {
                    let Some(event) = event else {
                        break;
                    };
                    match event.kind.as_str() {
                        event_kinds::PEER_UPDATE => {
                            if let Ok(sync) = serde_json::from_value::<PeerSyncResponse>(event.body) {
                                last_seq = sync.state_seq;
                                apply_peer_sync(&ctx, &registry, &sync);
                                if sync.resync_required
                                    && let Ok(value) = client.call(
                                        requests::PEER_SYNC,
                                        json!({
                                            "network_id": ctx.agent.network_id,
                                            "node_id": ctx.shared.node_id(),
                                            "last_seq": last_seq,
                                        }),
                                        None,
                                    ).await
                                    && let Ok(sync) = serde_json::from_value::<PeerSyncResponse>(value)
                                {
                                    last_seq = sync.state_seq;
                                    apply_peer_sync(&ctx, &registry, &sync);
                                }
                            }
                        }
                        event_kinds::RELAY_ALLOCATED => {
                            if let Ok(allocation) = serde_json::from_value::<RelayAllocation>(event.body) {
                                ctx.merge_from_allocation(&allocation);
                                registry.deliver_relay(allocation);
                            }
                        }
                        event_kinds::SERVER_DRAINING => {
                            if let Some(urls) = event
                                .body
                                .get("coordination_urls")
                                .and_then(serde_json::Value::as_array)
                            {
                                let urls: Vec<String> = urls
                                    .iter()
                                    .filter_map(|value| value.as_str().map(str::to_owned))
                                    .collect();
                                ctx.merge_coordination_urls(&urls);
                            }
                            if let Some(directory) = event.body.get("relay_directory").cloned()
                                && let Ok(directory) =
                                    serde_json::from_value::<Vec<RelayServerInfo>>(directory)
                            {
                                ctx.merge_relay_directory(&directory);
                            }
                            ctx.demote_coordination_url(&active_url);
                            endpoint_index = 0;
                            immediate_reconnect = true;
                            tracing::info!(
                                endpoint = %active_url,
                                "coordination instance draining; reconnecting"
                            );
                            break;
                        }
                        event_kinds::REVOKED => {
                            ctx.shared.set_runtime(
                                NetworkRuntimeState::Failed,
                                Some(SkeinError::new(
                                    ErrorCode::AuthFailed,
                                    "node was revoked by the coordination server",
                                )),
                            );
                            fatal = true;
                            break;
                        }
                        _ => {}
                    }
                }
                _ = heartbeat.tick() => {
                    let request = HeartbeatRequest {
                        network_id: ctx.agent.network_id.clone(),
                        node_id: ctx.shared.node_id(),
                        trust_anchor_sha256: local_trust_anchor_sha256(&ctx.files),
                        client_cert_sha256: local_client_cert_sha256(&ctx.files),
                    };
                    let response = match client.call(
                        requests::HEARTBEAT,
                        serde_json::to_value(&request).unwrap_or_default(),
                        None,
                    ).await {
                        Ok(value) => serde_json::from_value::<HeartbeatResponse>(value).ok(),
                        Err(error) => {
                            ctx.shared.set_runtime(
                                NetworkRuntimeState::Reconnecting,
                                Some(error),
                            );
                            break;
                        }
                    };
                    if let Some(response) = response {
                        ctx.merge_coordination_urls(&response.coordination_urls);
                        ctx.merge_relay_directory(&response.relay_directory);
                        for allocation in response.pending_relays {
                            ctx.merge_from_allocation(&allocation);
                            registry.deliver_relay(allocation);
                        }
                        if response.state_seq != last_seq {
                            let sync_request = PeerSyncRequest {
                                network_id: ctx.agent.network_id.clone(),
                                node_id: ctx.shared.node_id(),
                                last_seq: Some(last_seq),
                            };
                            if let Ok(value) = client.call(
                                requests::PEER_SYNC,
                                serde_json::to_value(&sync_request).unwrap_or_default(),
                                None,
                            ).await
                                && let Ok(sync) = serde_json::from_value::<PeerSyncResponse>(value)
                            {
                                last_seq = sync.state_seq;
                                apply_peer_sync(&ctx, &registry, &sync);
                            }
                        }
                        if response.ca_rotation_required
                            && let Err(error) = renew_certificate_with(&ctx, &client).await
                        {
                            tracing::warn!(
                                code = %error.code,
                                "automatic CA dual-trust certificate renewal failed; will retry"
                            );
                        }
                    }
                }
                _ = candidate_check.tick() => {
                    if ctx.net.refresh_host_candidates() {
                        ctx.notify_local_candidates_changed();
                        let observations = probe_nat_observations(&ctx).await;
                        last_observations = observations.clone();
                        if let Some(sync) =
                            push_address_update(&ctx, &client, &observations).await
                        {
                            last_seq = sync.state_seq;
                            apply_peer_sync(&ctx, &registry, &sync);
                        }
                    }
                }
                _ = nat_check.tick() => {
                    let observations = probe_nat_observations(&ctx).await;
                    if observations != last_observations {
                        last_observations = observations.clone();
                        if let Some(sync) =
                            push_address_update(&ctx, &client, &observations).await
                        {
                            last_seq = sync.state_seq;
                            apply_peer_sync(&ctx, &registry, &sync);
                        }
                    }
                }
                _ = cert_check.tick() => {
                    let (not_after, network_id, tenant_id) = {
                        let enrolled = ctx.shared.enrolled.read().await;
                        (enrolled.cert_not_after, enrolled.network_id.clone(), enrolled.tenant_id.clone())
                    };
                    let renew_before = chrono::Duration::seconds(
                        ctx.runtime.cert_renew_before_s as i64
                    );
                    if Utc::now() + renew_before >= not_after {
                        match renew_certificate_with(&ctx, &client).await {
                            Ok(_) => {}
                            Err(error) if error.code == ErrorCode::AuthFailed => {
                                ctx.shared.set_runtime(
                                    NetworkRuntimeState::Failed,
                                    Some(error),
                                );
                                fatal = true;
                                break;
                            }
                            Err(error) => {
                                tracing::warn!(
                                    code = %error.code,
                                    network = %network_id,
                                    tenant = %tenant_id,
                                    "certificate renewal failed; will retry"
                                );
                            }
                        }
                    }
                }
            }
        }
        *ctx.signaling.write().await = None;
        if fatal {
            registry.shutdown_all().await;
            return;
        }
        if immediate_reconnect {
            reconnect_attempt = 0;
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        if connected_at.elapsed() > Duration::from_secs(10) {
            reconnect_attempt = 0;
        }
        connected_at = Instant::now();
        let _ = connected_at;
        if !sleep_backoff(&mut stop_rx, &ctx.runtime, reconnect_attempt).await {
            ctx.shared
                .set_runtime(NetworkRuntimeState::Disconnected, None);
            return;
        }
        reconnect_attempt = reconnect_attempt.saturating_add(1);
    }
}

fn apply_peer_sync(ctx: &NodeRuntimeContext, registry: &PeerRegistry, sync: &PeerSyncResponse) {
    ctx.merge_coordination_urls(&sync.coordination_urls);
    ctx.merge_relay_directory(&sync.relay_directory);
    ctx.shared
        .set_network(sync.network.clone(), sync.server_role);
    ctx.shared.set_local_node(sync.self_node.clone());
    let allowed: HashSet<NodeId> = sync
        .peers
        .iter()
        .filter(|peer| peer.online)
        .map(|peer| peer.node_id.clone())
        .collect();
    registry.retain_peers(&allowed, &ctx.shared);
    ctx.shared.apply_peer_nodes(&sync.peers);
    for peer in &sync.peers {
        if peer.online {
            registry.ensure_peer(ctx, peer);
        } else {
            registry.remove_peer(&peer.node_id, &ctx.shared);
            ctx.shared.mark_peer_offline(peer);
        }
    }
    for allocation in &sync.pending_relays {
        ctx.merge_from_allocation(allocation);
        registry.deliver_relay(allocation.clone());
    }
}

async fn renew_certificate_with(
    ctx: &NodeRuntimeContext,
    client: &SignalingClient,
) -> SkeinResult<DateTime<Utc>> {
    let (network_id, tenant_id) = {
        let enrolled = ctx.shared.enrolled.read().await;
        (enrolled.network_id.clone(), enrolled.tenant_id.clone())
    };
    let identity = Arc::clone(&ctx.shared.identity);
    let csr_pem = identity.build_csr(&network_id, &tenant_id)?;
    let public_key = identity.public_key_base64();
    let pop_signature = identity.sign_renew_pop(&public_key)?;
    let request = CertRenewRequest {
        network_id,
        node_id: identity.node_id().clone(),
        public_key,
        csr_pem,
        pop_signature,
    };
    let value = client
        .call(
            requests::CERT_RENEW,
            serde_json::to_value(&request)
                .map_err(|error| SkeinError::internal(format!("serialize renewal: {error}")))?,
            None,
        )
        .await?;
    let response: CertRenewResponse = serde_json::from_value(value)
        .map_err(|error| SkeinError::internal(format!("invalid renewal response: {error}")))?;
    save_renewed_certificate(
        &ctx.files,
        &response.node_cert_pem,
        &response.ca_cert_pem,
        response.cert_not_after,
    )?;
    {
        let mut enrolled = ctx.shared.enrolled.write().await;
        enrolled.cert_not_after = response.cert_not_after;
    }
    if let Ok(mut local) = ctx.shared.local_node.write()
        && let Some(local) = local.as_mut()
    {
        local.cert_not_after = Some(response.cert_not_after);
        local.updated_at = Utc::now();
    }
    ctx.shared.bump();
    Ok(response.cert_not_after)
}

fn local_trust_anchor_sha256(files: &NodeFiles) -> Option<String> {
    std::fs::read(&files.ca)
        .ok()
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
}

fn local_client_cert_sha256(files: &NodeFiles) -> Option<String> {
    let pem = std::fs::read_to_string(&files.cert).ok()?;
    let certs = parse_certificates_pem(&pem).ok()?;
    let first = certs.first()?;
    Some(hex::encode(Sha256::digest(first)))
}

async fn sleep_backoff(
    stop_rx: &mut watch::Receiver<bool>,
    runtime: &ClientRuntimeConfig,
    attempt: u32,
) -> bool {
    let exponent = attempt.min(6);
    let base_ms = runtime.reconnect_initial.as_millis() as u64;
    let max_ms = runtime.reconnect_max.as_millis().max(1) as u64;
    let capped = base_ms.saturating_mul(1_u64 << exponent).min(max_ms);
    let jitter_range = (capped / 4).max(1);
    let jitter = rand::thread_rng().gen_range(0..=jitter_range);
    let delay = Duration::from_millis((capped + jitter).max(1));
    tokio::select! {
        _ = stop_rx.changed() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

pub fn ipv4_destination(packet: &[u8]) -> Option<Ipv4Addr> {
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return None;
    }
    Some(Ipv4Addr::new(
        packet[16], packet[17], packet[18], packet[19],
    ))
}
