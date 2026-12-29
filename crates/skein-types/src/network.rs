//! Virtual-LAN, node-path, and service-forward contracts.
//!
//! Resource namespaces are intentionally separate:
//! `network` / `node` / `virtual_ip` describe machine-to-machine connectivity;
//! `forward` / `service` / `local_port` describe service-level forwarding that
//! must reuse the existing virtual-LAN data path rather than create another
//! overlay or default route.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::SkeinError;
use crate::ids::{
    ForwardId, HostId, NetworkGroupId, NetworkId, NetworkServerId, NodeId, ServiceId, VirtualIpId,
};
use crate::version::{
    DEFAULT_FORWARD_BIND_ADDRESS, DEFAULT_FORWARD_IDLE_TIMEOUT_MS, DEFAULT_FORWARD_MAX_CONNECTIONS,
    MAX_LOOPBACK_SERVICE_PROXIES,
};

pub mod namespaces {
    pub const NETWORK: &str = "network";
    pub const NODE: &str = "node";
    pub const VIRTUAL_IP: &str = "virtual_ip";
    pub const FORWARD: &str = "forward";
    pub const SERVICE: &str = "service";
    pub const LOCAL_PORT: &str = "local_port";
}

/// Maximum number of explicitly selected peers plus the local node in one
/// mesh group. The bound keeps admin RPC payloads and SQLite membership
/// updates small and deterministic.
pub const MAX_NETWORK_GROUP_NODES: usize = 256;
/// Maximum printable length of a network mesh group name.
pub const MAX_NETWORK_GROUP_NAME_CHARS: usize = 64;

/// Server endpoints are always explicitly supplied by the user. Skein ships
/// with no built-in coordination or relay endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerEndpoints {
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Additional coordination endpoints tried in order when the primary
    /// endpoint is unreachable, draining, or rejecting canary traffic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    /// Additional relay endpoints used when the allocated relay is unavailable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
}

impl ServerEndpoints {
    pub fn with_relay(coordination_url: impl Into<String>, relay_url: Option<String>) -> Self {
        Self {
            coordination_url: coordination_url.into(),
            relay_url,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
        }
    }

    /// Returns the primary coordination URL followed by unique failover URLs.
    pub fn coordination_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        push_unique_url(&mut urls, &self.coordination_url);
        for url in &self.failover_coordination_urls {
            push_unique_url(&mut urls, url);
        }
        urls
    }

    /// Returns the primary relay URL (if configured) followed by unique
    /// failover relay URLs.
    pub fn relay_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        if let Some(url) = &self.relay_url {
            push_unique_url(&mut urls, url);
        }
        for url in &self.failover_relay_urls {
            push_unique_url(&mut urls, url);
        }
        urls
    }
}

fn push_unique_url(urls: &mut Vec<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() || urls.iter().any(|existing| existing == trimmed) {
        return;
    }
    urls.push(trimmed.to_owned());
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub server: ServerEndpoints,
    pub network_id: NetworkId,
    pub node_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// User-supplied trust anchor for the coordination/relay server CA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub direct_mode: DirectMode,
    /// Explicit target-side allowlist of 127.0.0.1 services exposed on the
    /// node's virtual IP. Empty by default; entries are never inferred.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_proxies: Vec<LoopbackServiceProxy>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerRole {
    SignalingOnly,
    SignalingAndRelay,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectMode {
    /// Establish peer-to-peer QUIC first and fall back to relay on failure.
    #[default]
    Auto,
    /// Operate through the relay path only; useful for restrictive networks
    /// or privacy policy. Direct peer connections are not accepted.
    RelayOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    Host,
    Srflx,
    Relay,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CandidateAddr {
    pub kind: CandidateKind,
    pub addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConfig {
    pub network_id: NetworkId,
    pub name: String,
    pub cidr: String,
    pub mtu: u16,
    pub interface_metric: u32,
}

/// Network-scoped mesh group managed only through the admin mTLS plane.
///
/// A normal group lists its explicit `node_ids`. A group with `all_nodes =
/// true` is the explicit full-mesh group: every node in the network (including
/// nodes that register later) may see every other node, preserving the legacy
/// full-mesh mode for operators who opt in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkGroup {
    pub id: NetworkGroupId,
    pub network_id: NetworkId,
    pub name: String,
    #[serde(default)]
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub all_nodes: bool,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Local view of the mesh group currently selected for this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkMeshGroup {
    pub group_id: NetworkGroupId,
    pub name: String,
    #[serde(default)]
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub all_nodes: bool,
    pub updated_at: DateTime<Utc>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            network_id: NetworkId::parse("net_00000000000000000000000000000001")
                .expect("static default network id is valid"),
            name: "default".to_owned(),
            cidr: "10.88.0.0/24".to_owned(),
            mtu: 1380,
            interface_metric: 5300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualLanNetwork {
    pub id: NetworkId,
    pub name: String,
    pub cidr: String,
    pub mtu: u16,
    pub interface_metric: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualInterfaceState {
    pub present: bool,
    pub interface_name: Option<String>,
    pub up: bool,
    pub local_virtual_ip: Option<String>,
    pub virtual_cidr: Option<String>,
    pub mtu: Option<u16>,
    pub metric: Option<u32>,
    pub routes_installed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    Connecting,
    Direct,
    Relayed,
    Unreachable,
}

impl PathKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Direct => "direct",
            Self::Relayed => "relayed",
            Self::Unreachable => "unreachable",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "connecting" => Some(Self::Connecting),
            "direct" => Some(Self::Direct),
            "relayed" => Some(Self::Relayed),
            "unreachable" => Some(Self::Unreachable),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportProtocol {
    Quic,
    Udp,
    Tcp,
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PathMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packet_loss_pct: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_tx_bps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_rx_bps: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayInfo {
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_limit_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerPathState {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    pub online: bool,
    pub path: PathKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<TransportProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_addr: Option<String>,
    #[serde(default)]
    pub candidate_addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_type: Option<String>,
    #[serde(default)]
    pub metrics: PathMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayInfo>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathChangeKind {
    DirectEstablished,
    DirectFailedFallbackRelay,
    RelayUpgradedToDirect,
    AddressUpdated,
    Disconnected,
    Reconnecting,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathChangeEvent {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub change: PathChangeKind,
    pub previous: PathKind,
    pub current: PathKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkRuntimeState {
    Disconnected,
    Enrolling,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

impl NetworkRuntimeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Enrolling => "enrolling",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Failed => "failed",
        }
    }
}

impl DirectMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::RelayOnly => "relay_only",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "relay_only" => Some(Self::RelayOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeState {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub node_name: String,
    pub tenant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    pub online: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<CandidateAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_not_after: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStateChange {
    Online,
    Offline,
    Updated,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStateEvent {
    pub network_id: NetworkId,
    pub node: NodeState,
    pub change: NodeStateChange,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    pub total_nodes: u32,
    pub online_nodes: u32,
    pub direct_peers: u32,
    pub relayed_peers: u32,
    pub unreachable_peers: u32,
    pub connecting_peers: u32,
}

/// Complete authoritative network snapshot shared by GUI, CLI, and AI tools.
/// Unavailable values stay `null`/absent rather than being replaced by
/// misleading placeholders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_cidr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_metric: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerEndpoints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_role: Option<ServerRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_mode: Option<DirectMode>,
    pub runtime: NetworkRuntimeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_node: Option<NodeState>,
    pub virtual_interface: VirtualInterfaceState,
    #[serde(default)]
    pub peers: Vec<PeerPathState>,
    /// Full node records known to this node (including offline peers and the
    /// local node) for `node list` / GUI node tables.
    #[serde(default)]
    pub nodes: Vec<NodeState>,
    /// Last mesh group selected through `network.connect` for this local node.
    /// This is a local hint; the coordination server remains authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_group: Option<NetworkMeshGroup>,
    /// Runtime snapshots of target-side loopback proxies owned by the embedded
    /// node runtime. Standalone Agent events are not forwarded through this
    /// snapshot until a control channel is added.
    #[serde(default)]
    pub service_proxies: Vec<LoopbackProxyStatus>,
    pub summary: NetworkSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SkeinError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub seq: u64,
}

impl Default for NetworkStatus {
    fn default() -> Self {
        Self {
            network_id: None,
            network_name: None,
            virtual_cidr: None,
            mtu: None,
            interface_metric: None,
            server: None,
            server_role: None,
            direct_mode: None,
            runtime: NetworkRuntimeState::Disconnected,
            local_node: None,
            virtual_interface: VirtualInterfaceState::default(),
            peers: Vec::new(),
            nodes: Vec::new(),
            mesh_group: None,
            service_proxies: Vec::new(),
            summary: NetworkSummary::default(),
            last_error: None,
            connected_at: None,
            updated_at: Utc::now(),
            seq: 0,
        }
    }
}

impl NetworkStatus {
    pub fn recompute_summary(&mut self) {
        let mut summary = NetworkSummary {
            total_nodes: u32::from(self.local_node.is_some()) + self.peers.len() as u32,
            online_nodes: u32::from(self.local_node.as_ref().is_some_and(|node| node.online)),
            ..NetworkSummary::default()
        };
        for peer in &self.peers {
            if peer.online {
                summary.online_nodes = summary.online_nodes.saturating_add(1);
            }
            match peer.path {
                PathKind::Direct => summary.direct_peers += 1,
                PathKind::Relayed => summary.relayed_peers += 1,
                PathKind::Unreachable => summary.unreachable_peers += 1,
                PathKind::Connecting => summary.connecting_peers += 1,
            }
        }
        self.summary = summary;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTicketClaims {
    pub ticket_id: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub relay_id: String,
    pub relay_url: String,
    pub relay_session_id: String,
    pub node_a: NodeId,
    pub node_b: NodeId,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub max_bytes: u64,
    pub max_duration_s: u64,
    pub bandwidth_bps: u64,
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAllocation {
    pub network_id: NetworkId,
    pub relay_id: String,
    pub relay_url: String,
    pub relay_session_id: String,
    pub ticket: String,
    pub peer_node_id: NodeId,
    pub expires_at: DateTime<Utc>,
    pub max_bytes: u64,
    pub max_duration_s: u64,
    pub bandwidth_bps: u64,
    /// Region selected for this allocation (used for observability and
    /// region-aware scheduling diagnostics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Additional healthy relay URLs the node may try if the primary relay is
    /// draining or unreachable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_relay_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkNodeList {
    pub items: Vec<NodeState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualIpView {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub node_name: String,
    pub address: String,
    pub online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualIpList {
    pub items: Vec<VirtualIpView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualIpAllocation {
    pub id: VirtualIpId,
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub address: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardProtocol {
    Tcp,
    Udp,
}

impl ForwardProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tcp" => Some(Self::Tcp),
            "udp" => Some(Self::Udp),
            _ => None,
        }
    }
}

/// Explicit target-node allowlist entry mapping a virtual-IP port to a
/// target-local `127.0.0.1` port. Only loopback targets are representable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopbackServiceProxy {
    pub protocol: ForwardProtocol,
    /// Port exposed on the target node's virtual IP.
    pub virtual_port: u16,
    /// Port on `127.0.0.1` on the target node.
    pub loopback_port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl LoopbackServiceProxy {
    pub fn validate(&self) -> crate::SkeinResult<()> {
        if self.virtual_port == 0 {
            return Err(SkeinError::validation(
                "service proxy virtual_port must be between 1 and 65535",
            ));
        }
        if self.loopback_port == 0 {
            return Err(SkeinError::validation(
                "service proxy loopback_port must be between 1 and 65535",
            ));
        }
        Ok(())
    }

    /// Parses `tcp:8080=8080` / `udp:5353=127.0.0.1:5353`.
    pub fn parse(raw: &str) -> crate::SkeinResult<Self> {
        let trimmed = raw.trim();
        let (endpoint, target) = trimmed.split_once('=').ok_or_else(|| {
            SkeinError::validation(format!(
                "invalid service proxy `{raw}`; expected tcp:<virtual_port>=<loopback_port>"
            ))
        })?;
        let (protocol_raw, virtual_port_raw) =
            endpoint.trim().split_once(':').ok_or_else(|| {
                SkeinError::validation(format!(
                    "invalid service proxy `{raw}`; expected tcp:<virtual_port>=<loopback_port>"
                ))
            })?;
        let protocol = ForwardProtocol::parse(&protocol_raw.trim().to_ascii_lowercase())
            .ok_or_else(|| {
                SkeinError::validation(format!(
                    "invalid service proxy protocol `{}`; expected tcp or udp",
                    protocol_raw.trim()
                ))
            })?;
        let virtual_port = virtual_port_raw.trim().parse::<u16>().map_err(|_| {
            SkeinError::validation(format!(
                "invalid service proxy virtual port `{}`",
                virtual_port_raw.trim()
            ))
        })?;
        let target = target.trim();
        let loopback_port_raw = if let Some(port) = target.strip_prefix("127.0.0.1:") {
            port
        } else if target.contains(':') {
            return Err(SkeinError::validation(
                "service proxy target must be 127.0.0.1:<port>",
            ));
        } else {
            target
        };
        let loopback_port = loopback_port_raw.trim().parse::<u16>().map_err(|_| {
            SkeinError::validation(format!(
                "invalid service proxy loopback port `{loopback_port_raw}`"
            ))
        })?;
        let proxy = Self {
            protocol,
            virtual_port,
            loopback_port,
            enabled: true,
        };
        proxy.validate()?;
        Ok(proxy)
    }
}

impl fmt::Display for LoopbackServiceProxy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}={}",
            self.protocol.as_str(),
            self.virtual_port,
            self.loopback_port
        )
    }
}

pub fn validate_service_proxies(proxies: &[LoopbackServiceProxy]) -> crate::SkeinResult<()> {
    if proxies.len() > MAX_LOOPBACK_SERVICE_PROXIES {
        return Err(SkeinError::validation(format!(
            "service_proxies must contain at most {MAX_LOOPBACK_SERVICE_PROXIES} entries"
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for proxy in proxies {
        proxy.validate()?;
        if !seen.insert((proxy.protocol.as_str(), proxy.virtual_port)) {
            return Err(SkeinError::validation(format!(
                "duplicate service proxy for {} virtual port {}",
                proxy.protocol.as_str(),
                proxy.virtual_port
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardStatus {
    Stopped,
    Starting,
    Active,
    Degraded,
    Failed,
}

impl ForwardStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Active => "active",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stopped" => Some(Self::Stopped),
            "starting" => Some(Self::Starting),
            "active" => Some(Self::Active),
            "degraded" => Some(Self::Degraded),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetPolicy {
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
    #[serde(default)]
    pub denied_cidrs: Vec<String>,
    #[serde(default)]
    pub allowed_ports: Vec<u16>,
    #[serde(default)]
    pub denied_ports: Vec<u16>,
}

/// How a client service reaches the target process. `VirtualIp` preserves the
/// legacy behavior (target listens on the virtual IP or a controlled wildcard);
/// `LoopbackProxy` relies on the target Agent's explicit allowlist to expose a
/// `127.0.0.1` listener on the node's virtual IP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceTargetBinding {
    #[default]
    VirtualIp,
    LoopbackProxy {
        loopback_port: u16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopbackProxyState {
    Starting,
    Listening,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopbackProxyStatus {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub protocol: ForwardProtocol,
    pub bind_address: String,
    pub virtual_port: u16,
    pub loopback_port: u16,
    pub state: LoopbackProxyState,
    #[serde(default)]
    pub connections_active: u32,
    #[serde(default)]
    pub connections_total: u64,
    #[serde(default)]
    pub connections_rejected: u64,
    #[serde(default)]
    pub bytes_sent: u64,
    #[serde(default)]
    pub bytes_received: u64,
    #[serde(default)]
    pub datagrams_sent: u64,
    #[serde(default)]
    pub datagrams_received: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SkeinError>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopbackProxyEvent {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub status: LoopbackProxyStatus,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub id: ServiceId,
    pub network_id: NetworkId,
    pub name: String,
    pub node_id: NodeId,
    pub protocol: ForwardProtocol,
    pub remote_virtual_ip: String,
    pub remote_port: u16,
    #[serde(default)]
    pub policy: TargetPolicy,
    #[serde(default)]
    pub target_binding: ServiceTargetBinding,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceCreate {
    pub network_id: NetworkId,
    pub name: String,
    pub node_id: NodeId,
    pub protocol: ForwardProtocol,
    pub remote_virtual_ip: String,
    pub remote_port: u16,
    #[serde(default)]
    pub policy: TargetPolicy,
    #[serde(default)]
    pub target_binding: ServiceTargetBinding,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ForwardProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_virtual_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<TargetPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_binding: Option<ServiceTargetBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceUpdate {
    pub id: ServiceId,
    pub expected_revision: u64,
    pub patch: ServicePatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceIdParams {
    pub id: ServiceId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDeleteParams {
    pub id: ServiceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceList {
    pub items: Vec<ServiceSpec>,
}

/// Service-level forward: maps a local loopback port to a service on a remote
/// node reachable through the virtual LAN. It owns no TUN device and no
/// overlay route; it only opens sockets against the virtual IP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardSpec {
    pub id: ForwardId,
    pub name: String,
    pub network_id: NetworkId,
    pub service_id: ServiceId,
    pub node_id: NodeId,
    pub protocol: ForwardProtocol,
    pub bind_address: String,
    pub local_port: u16,
    pub remote_virtual_ip: String,
    pub remote_port: u16,
    #[serde(default)]
    pub target_binding: ServiceTargetBinding,
    pub enabled: bool,
    pub status: ForwardStatus,
    pub max_connections: u32,
    pub idle_timeout_ms: u64,
    pub allow_non_loopback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SkeinError>,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ForwardStats {
    pub connections_active: u32,
    pub connections_total: u64,
    pub connections_rejected: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub datagrams_sent: u64,
    pub datagrams_received: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connect_latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardView {
    #[serde(flatten)]
    pub spec: ForwardSpec,
    pub stats: ForwardStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_path: Option<PathKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardCreate {
    pub name: String,
    pub service_id: ServiceId,
    #[serde(default = "default_forward_bind")]
    pub bind_address: String,
    pub local_port: u16,
    #[serde(default = "default_forward_max_connections")]
    pub max_connections: u32,
    #[serde(default = "default_forward_idle_timeout")]
    pub idle_timeout_ms: u64,
    #[serde(default)]
    pub allow_non_loopback: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_id: Option<ServiceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_non_loopback: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardUpdate {
    pub id: ForwardId,
    pub expected_revision: u64,
    pub patch: ForwardPatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardIdParams {
    pub id: ForwardId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardDeleteParams {
    pub id: ForwardId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardList {
    pub items: Vec<ForwardView>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardStatusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ForwardId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardStatusSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ForwardId>,
    pub items: Vec<ForwardView>,
    pub seq: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardStateEvent {
    pub forward_id: ForwardId,
    pub service_id: ServiceId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<ForwardStatus>,
    pub status: ForwardStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SkeinError>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardTrafficEvent {
    pub forward_id: ForwardId,
    pub service_id: ServiceId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathKind>,
    pub stats: ForwardStats,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardTrafficHistoryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_id: Option<ForwardId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardTrafficSample {
    pub forward_id: ForwardId,
    pub service_id: ServiceId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathKind>,
    pub stats: ForwardStats,
    pub sampled_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardTrafficRetention {
    pub max_rows: u32,
    pub max_age_hours: u32,
    pub sample_interval_s: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardTrafficHistory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_id: Option<ForwardId>,
    pub items: Vec<ForwardTrafficSample>,
    pub retention: ForwardTrafficRetention,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkDirectModeParams {
    pub mode: DirectMode,
}

fn default_true() -> bool {
    true
}

fn default_forward_bind() -> String {
    DEFAULT_FORWARD_BIND_ADDRESS.to_owned()
}

fn default_forward_max_connections() -> u32 {
    DEFAULT_FORWARD_MAX_CONNECTIONS
}

fn default_forward_idle_timeout() -> u64 {
    DEFAULT_FORWARD_IDLE_TIMEOUT_MS
}

fn default_token_ttl() -> u64 {
    600
}

fn default_wait_timeout() -> u64 {
    30_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConnectParams {
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Additional coordination endpoints for multi-instance failover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    /// Additional relay endpoints for multi-region failover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    /// Path to the server's CA certificate on the local filesystem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    /// Inline PEM CA certificate (for example supplied during remote setup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_pem: Option<String>,
    /// One-time short-lived enrollment token. Never persisted or logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub direct_mode: DirectMode,
    #[serde(default = "default_true")]
    pub enable_tun: bool,
    /// Whether to restore this connection automatically when the daemon starts.
    #[serde(default)]
    pub auto_connect: bool,
    /// Explicit target-side loopback proxy allowlist for the embedded node.
    /// Enabled entries require `enable_tun=true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_proxies: Vec<LoopbackServiceProxy>,
    /// Peer node IDs selected by the user to form a private mesh group with
    /// this node. Empty keeps the legacy "connect and wait" behavior.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_node_ids: Vec<NodeId>,
    /// Optional name of the mesh group. When selected nodes are present and
    /// this is omitted, the daemon derives a stable group name from the
    /// selected membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_group: Option<String>,
    /// Admin mTLS endpoint used to read the node directory and manage group
    /// membership. Required only when selected nodes are supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_cert_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_ca_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerNodesParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServerNode {
    pub node_id: NodeId,
    pub node_name: String,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServerNodeList {
    pub network_id: NetworkId,
    pub items: Vec<NetworkServerNode>,
}

/// Saved coordination server configuration. Credential fields hold local
/// filesystem paths only; certificate/key contents are never accepted by or
/// serialized in this model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerCreateParams {
    pub name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_cert_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_ca_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerUpdateParams {
    pub id: NetworkServerId,
    pub name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_cert_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_ca_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerIdParams {
    pub id: NetworkServerId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerDeleteResult {
    pub id: NetworkServerId,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServer {
    pub id: NetworkServerId,
    pub name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default)]
    pub failover_relay_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_cert_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_ca_file: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServerList {
    pub items: Vec<NetworkServer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkServerDeployParams {
    pub host_id: HostId,
    pub name: String,
    /// Public hostname/IP written into advertised QUIC URLs and TLS SANs.
    pub public_host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    /// Local path to a Linux `skein-server` binary. When omitted the daemon
    /// searches its bundled directories, PATH and SKEIN_SERVER_BIN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_data_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_port: Option<u16>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub wait: bool,
    #[serde(default = "default_wait_timeout")]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServerDeployResult {
    pub host_id: HostId,
    pub server: NetworkServer,
    pub public_host: String,
    pub network_id: NetworkId,
    pub network_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub admin_url: String,
    pub ca_file: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub remote_binary_path: String,
    pub remote_data_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkGroupListParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkGroupCreateParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
    pub name: String,
    #[serde(default)]
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub all_nodes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkGroupUpdateParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
    pub group_id: NetworkGroupId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_ids: Option<Vec<NodeId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_nodes: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkGroupDeleteParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
    pub group_id: NetworkGroupId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkGroupList {
    pub items: Vec<NetworkGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkGroupDeleteResult {
    pub group_id: NetworkGroupId,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTestParams {
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkTestResult {
    pub ok: bool,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub network_id: NetworkId,
    pub network_name: String,
    pub server_role: ServerRole,
    pub server_version: String,
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub latency_ms: u64,
    pub checked_at: DateTime<Utc>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeEnrollParams {
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_pem: Option<String>,
    pub enrollment_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeEnrollResult {
    pub node_id: NodeId,
    pub virtual_ip: String,
    pub network: NetworkConfig,
    pub cert_not_after: DateTime<Utc>,
    pub server_role: ServerRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTokenCreateParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    #[serde(default = "default_token_ttl")]
    pub ttl_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkTokenCreateResult {
    pub token_id: String,
    /// Returned exactly once; the server stores only a one-way hash.
    pub token: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub expires_at: DateTime<Utc>,
    pub max_uses: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeInstallCommandParams {
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    pub enrollment_token: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_proxies: Vec<LoopbackServiceProxy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInstallCommandResult {
    pub platform: String,
    pub install_command: String,
    pub service_unit: String,
    pub uninstall_command: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeAgentExportParams {
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    /// One-time enrollment token. Returned only inside `start_command`; never
    /// persisted in the daemon database, audit log, or events.
    pub enrollment_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_binary_path: Option<String>,
    /// Optional target platform (`linux`, `windows`, `macos`). It selects the
    /// matching bundled/`PATH` binary during export; the exported platform is
    /// always detected from the binary file header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
    #[serde(default)]
    pub direct_mode: DirectMode,
    #[serde(default = "default_true")]
    pub enable_tun: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_proxies: Vec<LoopbackServiceProxy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeAgentExportResult {
    pub platform: String,
    pub binary_path: String,
    pub source_binary_path: String,
    pub directory: String,
    pub file_name: String,
    pub binary_bytes: u64,
    pub binary_sha256: String,
    pub network_id: NetworkId,
    pub node_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    /// Copyable one-liner containing the one-time enrollment token. Returned
    /// exactly once and never cached, audited, logged, or persisted.
    pub start_command: String,
    pub default_data_dir: String,
    pub log_file_hint: String,
    pub stop_command_hint: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeDeployParams {
    pub host_id: HostId,
    pub network_id: NetworkId,
    pub node_name: String,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failover_relay_urls: Vec<String>,
    /// PEM CA certificate uploaded to the target host; required unless
    /// `ca_file` is provided.
    #[serde(default)]
    pub ca_cert_pem: String,
    /// Local CA certificate path readable by the daemon (alternative to
    /// `ca_cert_pem`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    /// One-time enrollment token. Consumed by the remote agent; never
    /// persisted locally or included in audit details.
    pub enrollment_token: String,
    /// Local path to the skein-agent binary to upload.
    pub agent_binary_path: String,
    #[serde(default)]
    pub service_mode: NodeServiceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_bin_dir: Option<String>,
    #[serde(default)]
    pub direct_mode: DirectMode,
    #[serde(default = "default_true")]
    pub enable_tun: bool,
    #[serde(default)]
    pub force_install: bool,
    #[serde(default)]
    pub wait: bool,
    #[serde(default = "default_wait_timeout")]
    pub wait_timeout_ms: u64,
    /// Upload only the single Agent binary and launch it with `--background`
    /// plus CLI flags (no config/CA/token files on the target host).
    #[serde(default)]
    pub single_binary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_proxies: Vec<LoopbackServiceProxy>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeServiceMode {
    /// Install and enable a systemd user unit.
    #[default]
    SystemdUser,
    /// Install and enable a system-wide systemd unit (requires root).
    SystemdSystem,
    /// Launch the agent as a detached user process (hosts without systemd).
    UserProcess,
    /// Only upload and verify files; operator starts the node manually.
    FilesOnly,
}

impl NodeServiceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SystemdUser => "systemd_user",
            Self::SystemdSystem => "systemd_system",
            Self::UserProcess => "user_process",
            Self::FilesOnly => "files_only",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDeployResult {
    pub host_id: HostId,
    pub node_name: String,
    pub service_mode: NodeServiceMode,
    pub remote_binary_path: String,
    pub remote_config_path: String,
    pub remote_ca_path: String,
    pub binary_sha256: String,
    pub binary_bytes: u64,
    pub installed: bool,
    pub started: bool,
    pub service_unit_path: Option<String>,
    pub single_binary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeRevokeParams {
    pub server_url: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeRevokeResult {
    pub node_id: NodeId,
    pub revoked: bool,
    pub revoked_at: DateTime<Utc>,
}
