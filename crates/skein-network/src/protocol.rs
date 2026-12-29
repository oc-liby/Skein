//! Versioned wire protocol shared by nodes, the coordination server, the
//! relay server, and the local admin client.
//!
//! Every control message is wrapped in a `ProtocolEnvelope` and framed with a
//! 4-byte big-endian length prefix. The relay data path only reads the initial
//! registration frame and then forwards opaque bytes without parsing payloads.

use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use skein_types::{
    CandidateAddr, DirectMode, ErrorCode, NetworkConfig, NetworkGroup, NetworkGroupId, NetworkId,
    NodeId, NodeState, RelayAllocation, RelayTicketClaims, ServerRole, SkeinError, SkeinResult,
    version::AGENT_PROTOCOL_MAX,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

// Wire protocol identifiers are kept stable across the product rename.
pub const ALPN_AGENT: &[u8] = b"vela-agent/1";
pub const ALPN_RELAY: &[u8] = b"vela-relay/1";
pub const ALPN_DATA: &[u8] = b"vela-data/1";
pub const ALPN_E2E: &[u8] = b"vela-node-e2e/1";
pub const ALPN_ADMIN: &[u8] = b"vela-admin/1";

pub const MAX_CONTROL_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_RELAY_REGISTER_BYTES: usize = 64 * 1024;
pub const MAX_IP_PACKET_BYTES: usize = 65_535;

/// Reliable data-plane framing: `[u8 kind][u16 length][payload]`.
pub const IP_FRAME_KIND_DATA: u8 = 0;
pub const IP_FRAME_KIND_PING: u8 = 1;
pub const IP_FRAME_KIND_PONG: u8 = 2;
pub const MAX_DATA_FRAME_BYTES: usize = 1 + 2 + MAX_IP_PACKET_BYTES;

pub mod requests {
    pub const SERVER_INFO: &str = "server.info";
    pub const REGISTER: &str = "node.register";
    pub const HELLO: &str = "node.hello";
    pub const PEER_SYNC: &str = "peer.sync";
    pub const ADDRESS_UPDATE: &str = "peer.address_update";
    pub const RELAY_ALLOCATE: &str = "relay.allocate";
    pub const RELAY_RELEASE: &str = "relay.release";
    pub const CERT_RENEW: &str = "cert.renew";
    pub const HEARTBEAT: &str = "node.heartbeat";
    pub const GOODBYE: &str = "node.goodbye";
    pub const RELAY_REGISTER: &str = "relay.register";
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
}

pub mod events {
    pub const PEER_UPDATE: &str = "peer.update";
    pub const RELAY_ALLOCATED: &str = "relay.allocated";
    pub const NETWORK_UPDATED: &str = "network.updated";
    pub const REVOKED: &str = "node.revoked";
    /// Server-initiated graceful drain notification. Nodes use the embedded
    /// replacement coordination/relay endpoints to migrate without waiting
    /// for heartbeat timeouts.
    pub const SERVER_DRAINING: &str = "server.draining";
}

pub mod admin {
    pub const TOKEN_CREATE: &str = "admin.token.create";
    pub const TOKEN_LIST: &str = "admin.token.list";
    pub const TOKEN_REVOKE: &str = "admin.token.revoke";
    pub const NODE_LIST: &str = "admin.node.list";
    pub const NODE_REVOKE: &str = "admin.node.revoke";
    pub const GROUP_CREATE: &str = "admin.group.create";
    pub const GROUP_LIST: &str = "admin.group.list";
    pub const GROUP_UPDATE: &str = "admin.group.update";
    pub const GROUP_DELETE: &str = "admin.group.delete";
    pub const VIP_LIST: &str = "admin.vip.list";
    pub const VIP_ALLOCATE: &str = "admin.vip.allocate";
    pub const VIP_RELEASE: &str = "admin.vip.release";
    pub const STATUS: &str = "admin.status";
    pub const CONFIG_RELOAD: &str = "admin.config.reload";
    pub const ROLLOUT_STATUS: &str = "admin.rollout.status";
    pub const ROLLOUT_DRAIN: &str = "admin.rollout.drain";
    pub const ROLLOUT_SET: &str = "admin.rollout.set";
    pub const INSTANCES_LIST: &str = "admin.instances.list";
    pub const RELAYS_LIST: &str = "admin.relays.list";
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolEnvelope {
    pub protocol_version: u16,
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub sent_at: DateTime<Utc>,
    #[serde(default)]
    pub body: Value,
}

impl ProtocolEnvelope {
    pub fn new(kind: impl Into<String>, body: impl Serialize) -> SkeinResult<Self> {
        let mut nonce = [0_u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        Ok(Self {
            protocol_version: AGENT_PROTOCOL_MAX,
            message_id: format!("msg_{}", hex::encode(nonce)),
            idempotency_key: None,
            kind: kind.into(),
            sent_at: Utc::now(),
            body: serde_json::to_value(body).map_err(|error| {
                SkeinError::internal(format!("serialize protocol body: {error}"))
            })?,
        })
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    pub fn parse_body<T: DeserializeOwned>(&self) -> SkeinResult<T> {
        serde_json::from_value(self.body.clone()).map_err(|error| {
            SkeinError::invalid_request(format!(
                "invalid body for protocol message `{}`: {error}",
                self.kind
            ))
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolResponse {
    pub protocol_version: u16,
    pub message_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SkeinError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl ProtocolResponse {
    pub fn success(message_id: impl Into<String>, result: impl Serialize) -> SkeinResult<Self> {
        Ok(Self {
            protocol_version: AGENT_PROTOCOL_MAX,
            message_id: message_id.into(),
            ok: true,
            result: Some(serde_json::to_value(result).map_err(|error| {
                SkeinError::internal(format!("serialize protocol result: {error}"))
            })?),
            error: None,
            operation_id: None,
        })
    }

    pub fn success_empty(message_id: impl Into<String>) -> Self {
        Self {
            protocol_version: AGENT_PROTOCOL_MAX,
            message_id: message_id.into(),
            ok: true,
            result: Some(Value::Null),
            error: None,
            operation_id: None,
        }
    }

    pub fn success_or_failure<T: Serialize>(message_id: impl Into<String>, result: T) -> Self {
        let message_id = message_id.into();
        match Self::success(message_id.clone(), result) {
            Ok(response) => response,
            Err(error) => Self::failure(message_id, error),
        }
    }

    pub fn failure(message_id: impl Into<String>, error: SkeinError) -> Self {
        Self {
            protocol_version: AGENT_PROTOCOL_MAX,
            message_id: message_id.into(),
            ok: false,
            result: None,
            error: Some(error),
            operation_id: None,
        }
    }

    pub fn parse_result<T: DeserializeOwned>(&self) -> SkeinResult<T> {
        if !self.ok {
            return Err(self.error.clone().unwrap_or_else(|| {
                SkeinError::new(
                    ErrorCode::Internal,
                    "remote endpoint returned an error without details",
                )
            }));
        }
        let value = self.result.clone().unwrap_or(Value::Null);
        serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!(
                "invalid response body for {}: {error}",
                self.message_id
            ))
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEvent {
    pub seq: u64,
    pub kind: String,
    #[serde(default)]
    pub body: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerInfoRequest {}

/// Public, unauthenticated coordination-server metadata used by onboarding
/// clients to verify server reachability and discover the single configured
/// network before enrollment. It never contains node, peer, or credential data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfoResponse {
    pub network_id: NetworkId,
    pub network_name: String,
    pub server_role: ServerRole,
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub server_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub enrollment_token: String,
    pub network_id: NetworkId,
    pub node_name: String,
    pub node_id: NodeId,
    /// Raw 32-byte Ed25519 public key, base64url encoded.
    pub public_key: String,
    pub csr_pem: String,
    /// Signature over `POP_CONTEXT || token_hash || network_id || node_name`.
    pub pop_signature: String,
    pub capabilities: Vec<String>,
    pub protocol_min: u16,
    pub protocol_max: u16,
    #[serde(default)]
    pub candidates: Vec<CandidateAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub node_id: NodeId,
    pub tenant_id: String,
    pub virtual_ip: String,
    pub network: NetworkConfig,
    pub node_cert_pem: String,
    pub ca_cert_pem: String,
    pub cert_not_after: DateTime<Utc>,
    pub server_role: ServerRole,
    pub protocol_version: u16,
    pub capabilities: Vec<String>,
    pub refresh_after_s: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_directory: Vec<RelayServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<CandidateAddr>,
    /// STUN-like binding observations collected from multiple coordination
    /// endpoints. Each entry names the observer so the server can distinguish
    /// independent observation points.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nat_observations: Vec<NatObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayServerInfo {
    pub relay_id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sessions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WelcomeResponse {
    pub protocol_version: u16,
    pub capabilities: Vec<String>,
    pub network: NetworkConfig,
    pub self_node: NodeState,
    pub peers: Vec<NodeState>,
    pub server_role: ServerRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayServerInfo>,
    pub state_seq: u64,
    pub refresh_after_s: u64,
    #[serde(default)]
    pub pending_relays: Vec<RelayAllocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_directory: Vec<RelayServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSyncRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSubscribeRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSyncResponse {
    pub state_seq: u64,
    pub network: NetworkConfig,
    pub self_node: NodeState,
    pub peers: Vec<NodeState>,
    pub server_role: ServerRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayServerInfo>,
    #[serde(default)]
    pub pending_relays: Vec<RelayAllocation>,
    #[serde(default)]
    pub resync_required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_directory: Vec<RelayServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddressUpdateRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub candidates: Vec<CandidateAddr>,
    /// STUN-like binding observations from multiple coordination endpoints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nat_observations: Vec<NatObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
}

/// One NAT mapping observation returned by a STUN-like binding endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatObservation {
    /// Stable label of the observation point (for example the coordination
    /// endpoint URL that answered the binding probe).
    pub observer: String,
    /// Reflexive `ip:port` observed by that endpoint.
    pub observed_addr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayAllocateRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub peer_node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayReleaseRequest {
    pub network_id: NetworkId,
    pub relay_session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CertRenewRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    pub public_key: String,
    pub csr_pem: String,
    pub pop_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CertRenewResponse {
    pub node_id: NodeId,
    pub node_cert_pem: String,
    pub ca_cert_pem: String,
    pub cert_not_after: DateTime<Utc>,
    pub virtual_ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_anchor_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub server_time: DateTime<Utc>,
    pub state_seq: u64,
    #[serde(default)]
    pub pending_relays: Vec<RelayAllocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordination_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_directory: Vec<RelayServerInfo>,
    #[serde(default)]
    pub ca_rotation_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_anchor_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoodbyeRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayRegisterRequest {
    pub ticket: String,
    pub node_id: NodeId,
    pub network_id: NetworkId,
    pub relay_session_id: String,
    pub peer_node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayRegisterResponse {
    pub accepted: bool,
    pub relay_session_id: String,
    pub quota_limit_bytes: u64,
    pub expires_at: DateTime<Utc>,
    pub peer_node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminTokenCreateRequest {
    pub network_id: NetworkId,
    pub tenant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    pub ttl_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminTokenCreateResponse {
    pub token_id: String,
    pub token: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub expires_at: DateTime<Utc>,
    pub max_uses: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminTokenSummary {
    pub token_id: String,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub node_name: Option<String>,
    pub max_uses: u32,
    pub uses: u32,
    pub expires_at: DateTime<Utc>,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminTokenListResponse {
    pub items: Vec<AdminTokenSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminTokenRevokeRequest {
    pub token_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminNodeRevokeRequest {
    pub node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminNodeRevokeResponse {
    pub node_id: NodeId,
    pub revoked: bool,
    pub revoked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminNodeListRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminNodeListResponse {
    pub items: Vec<NodeState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminGroupCreateRequest {
    pub network_id: NetworkId,
    pub name: String,
    #[serde(default)]
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub all_nodes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminGroupListRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_id: Option<NetworkId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminGroupListResponse {
    pub items: Vec<NetworkGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminGroupUpdateRequest {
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
pub struct AdminGroupDeleteRequest {
    pub network_id: NetworkId,
    pub group_id: NetworkGroupId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminGroupDeleteResponse {
    pub group_id: NetworkGroupId,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminVipAllocateRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminVipReleaseRequest {
    pub network_id: NetworkId,
    pub node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminStatusResponse {
    pub role: ServerRole,
    pub network: NetworkConfig,
    pub online_nodes: u32,
    pub total_nodes: u32,
    pub active_relay_sessions: u32,
    pub draining: bool,
    pub protocol_version: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub canary: bool,
    #[serde(default)]
    pub canary_traffic_percent: u8,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub config_generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_directory: Vec<RelayServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminConfigReloadResponse {
    pub generation: u64,
    pub reloaded: bool,
    pub changed_fields: Vec<String>,
    pub restart_required: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRolloutState {
    pub instance_id: String,
    pub region: String,
    pub version: String,
    pub role: ServerRole,
    pub canary: bool,
    pub canary_traffic_percent: u8,
    pub draining: bool,
    pub ready: bool,
    pub config_generation: u64,
    pub online_nodes: u32,
    pub active_relay_sessions: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRolloutSetRequest {
    pub instance_id: String,
    pub canary_traffic_percent: u8,
    #[serde(default)]
    pub canary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRolloutSetResponse {
    pub instance_id: String,
    pub canary: bool,
    pub canary_traffic_percent: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminDrainRequest {
    #[serde(default)]
    pub resume: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminInstanceSummary {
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
    pub last_heartbeat: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminInstancesResponse {
    pub items: Vec<AdminInstanceSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRelaySummary {
    pub relay_id: String,
    pub region: String,
    pub url: String,
    pub weight: u32,
    pub priority: u32,
    pub max_sessions: u32,
    pub active_sessions: u32,
    pub status: String,
    pub last_heartbeat: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRelaysResponse {
    pub items: Vec<AdminRelaySummary>,
}

/// The E2E relay quorum rule: both tickets in a pair must be identical except
/// for the holder identity. This helper centralizes the check so server and
/// relay cannot drift.
pub fn ticket_allows_pair(claims: &RelayTicketClaims, node_id: &NodeId, peer: &NodeId) -> bool {
    (claims.node_a == *node_id && claims.node_b == *peer)
        || (claims.node_a == *peer && claims.node_b == *node_id)
}

pub fn negotiate_protocol(
    remote_min: u16,
    remote_max: u16,
    local_min: u16,
    local_max: u16,
) -> SkeinResult<u16> {
    let min = remote_min.max(local_min);
    let max = remote_max.min(local_max);
    if min > max || min == 0 {
        return Err(SkeinError::new(
            ErrorCode::ProtocolUnsupported,
            format!(
                "no common protocol version (remote [{remote_min}..={remote_max}], local [{local_min}..={local_max}])"
            ),
        )
        .with_retryable(false));
    }
    Ok(max)
}

pub const KNOWN_CAPABILITIES: &[&str] = &[
    "ipv4",
    "ipv6",
    "quic",
    "udp",
    "tcp-fallback",
    "tun",
    "port-forward",
    "service-proxy",
    "hole-punch",
];

pub fn intersect_capabilities(client: &[String], server_supported: &[&str]) -> Vec<String> {
    let mut result = Vec::new();
    for supported in server_supported {
        if client
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(supported))
        {
            result.push((*supported).to_owned());
        }
    }
    result
}

pub async fn write_json_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> SkeinResult<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| SkeinError::internal(format!("encode protocol frame: {error}")))?;
    write_raw_frame(writer, &bytes, MAX_CONTROL_FRAME_BYTES).await
}

pub async fn write_raw_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    max_bytes: usize,
) -> SkeinResult<()> {
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(SkeinError::validation(format!(
            "protocol frame size {} is outside 1..={max_bytes}",
            bytes.len()
        )));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| SkeinError::validation("protocol frame exceeds 32-bit length prefix"))?;
    writer
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|error| SkeinError::unavailable(format!("write frame header: {error}")))?;
    writer
        .write_all(bytes)
        .await
        .map_err(|error| SkeinError::unavailable(format!("write frame body: {error}")))?;
    writer
        .flush()
        .await
        .map_err(|error| SkeinError::unavailable(format!("flush frame: {error}")))?;
    Ok(())
}

pub async fn read_json_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> SkeinResult<Option<T>> {
    let Some(bytes) = read_raw_frame(reader, max_bytes).await? else {
        return Ok(None);
    };
    let value = serde_json::from_slice(&bytes)
        .map_err(|error| SkeinError::invalid_request(format!("decode protocol frame: {error}")))?;
    Ok(Some(value))
}

pub async fn read_raw_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> SkeinResult<Option<Vec<u8>>> {
    let mut header = [0_u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => {
            return Err(
                SkeinError::unavailable(format!("read frame header: {error}")).with_retryable(true),
            );
        }
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > max_bytes {
        return Err(SkeinError::invalid_request(format!(
            "incoming frame length {len} is outside 1..={max_bytes}"
        )));
    }
    let mut body = vec![0_u8; len];
    reader.read_exact(&mut body).await.map_err(|error| {
        SkeinError::unavailable(format!("read frame body: {error}")).with_retryable(true)
    })?;
    Ok(Some(body))
}

/// Encodes one reliable data-plane frame (`kind + u16 length + payload`).
pub fn encode_data_frame(kind: u8, payload: &[u8]) -> SkeinResult<Vec<u8>> {
    if payload.len() > MAX_IP_PACKET_BYTES {
        return Err(SkeinError::validation(format!(
            "IP packet length {} exceeds {MAX_IP_PACKET_BYTES}",
            payload.len()
        )));
    }
    let mut frame = Vec::with_capacity(3 + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

pub fn decode_data_frame(frame: &[u8]) -> SkeinResult<(u8, &[u8])> {
    if frame.len() < 3 {
        return Err(SkeinError::invalid_request("truncated data frame"));
    }
    let kind = frame[0];
    let len = usize::from(u16::from_be_bytes([frame[1], frame[2]]));
    if frame.len() != 3 + len {
        return Err(SkeinError::invalid_request(format!(
            "data frame length mismatch: header {len}, body {}",
            frame.len().saturating_sub(3)
        )));
    }
    Ok((kind, &frame[3..]))
}

pub async fn write_data_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
) -> SkeinResult<()> {
    let frame = encode_data_frame(kind, payload)?;
    writer
        .write_all(&frame)
        .await
        .map_err(|error| SkeinError::unavailable(format!("write data frame: {error}")))?;
    Ok(())
}

pub async fn read_data_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> SkeinResult<Option<(u8, Vec<u8>)>> {
    let mut header = [0_u8; 3];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => {
            return Err(
                SkeinError::unavailable(format!("read data frame header: {error}"))
                    .with_retryable(true),
            );
        }
    }
    let len = usize::from(u16::from_be_bytes([header[1], header[2]]));
    let mut payload = vec![0_u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await.map_err(|error| {
            SkeinError::unavailable(format!("read data frame body: {error}")).with_retryable(true)
        })?;
    }
    Ok(Some((header[0], payload)))
}

pub fn parse_endpoint_url(field: &str, value: &str) -> SkeinResult<(String, String, u16)> {
    let trimmed = value.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(SkeinError::validation(format!(
            "{field} must include an explicit scheme"
        )));
    };
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "quic" | "https" | "http" | "tcp") {
        return Err(SkeinError::validation(format!(
            "{field} uses unsupported scheme `{scheme}`"
        )));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(SkeinError::validation(format!(
            "{field} must contain a host and must not embed credentials"
        )));
    }
    let (host, port_text) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some((host, remainder)) = stripped.split_once(']') else {
            return Err(SkeinError::validation(format!(
                "{field} has an unterminated IPv6 host"
            )));
        };
        let port = remainder.strip_prefix(':');
        (host.to_owned(), port)
    } else if authority.matches(':').count() > 1 {
        (authority.to_owned(), None)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host.to_owned(), Some(port))
    } else {
        (authority.to_owned(), None)
    };
    if host.is_empty() {
        return Err(SkeinError::validation(format!(
            "{field} is missing a valid host"
        )));
    }
    let default_port = match scheme.as_str() {
        "quic" => 7443,
        _ => 7443,
    };
    let port = match port_text {
        Some(raw) => raw
            .parse::<u16>()
            .map_err(|_| SkeinError::validation(format!("{field} has an invalid port `{raw}`")))?,
        None => default_port,
    };
    if port == 0 {
        return Err(SkeinError::validation(format!(
            "{field} port must be greater than zero"
        )));
    }
    Ok((scheme, host, port))
}

pub fn socket_addr_from_endpoint(field: &str, value: &str) -> SkeinResult<std::net::SocketAddr> {
    let (_, host, port) = parse_endpoint_url(field, value)?;
    let ip: std::net::IpAddr = host.parse().map_err(|_| {
        SkeinError::validation(format!(
            "{field} must use a literal IP address for transport dialing (got `{host}`)"
        ))
    })?;
    Ok(std::net::SocketAddr::new(ip, port))
}

pub fn url_with_port(scheme: &str, host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("{scheme}://[{host}]:{port}")
    } else {
        format!("{scheme}://{host}:{port}")
    }
}

pub fn duration_ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// Default runtime limits mirror server defaults but allow tests and embedded
/// deployments to tune them without changing the protocol.
#[derive(Debug, Clone)]
pub struct ClientRuntimeConfig {
    pub connect_timeout: Duration,
    pub direct_timeout: Duration,
    pub direct_retry_interval: Duration,
    pub direct_upgrade_threshold: u32,
    pub direct_downgrade_misses: u32,
    pub relay_connect_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
    pub cert_renew_before_s: u64,
    pub direct_mode: DirectMode,
}

impl Default for ClientRuntimeConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            direct_timeout: Duration::from_millis(1500),
            direct_retry_interval: Duration::from_secs(8),
            direct_upgrade_threshold: 2,
            direct_downgrade_misses: 3,
            relay_connect_timeout: Duration::from_secs(5),
            heartbeat_interval: Duration::from_secs(5),
            reconnect_initial: Duration::from_millis(300),
            reconnect_max: Duration::from_secs(8),
            cert_renew_before_s: 3600,
            direct_mode: DirectMode::Auto,
        }
    }
}

impl ClientRuntimeConfig {
    pub fn fast_for_tests() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            direct_timeout: Duration::from_millis(500),
            direct_retry_interval: Duration::from_millis(300),
            direct_upgrade_threshold: 1,
            direct_downgrade_misses: 2,
            relay_connect_timeout: Duration::from_secs(3),
            heartbeat_interval: Duration::from_millis(500),
            reconnect_initial: Duration::from_millis(80),
            reconnect_max: Duration::from_millis(500),
            cert_renew_before_s: 3600,
            direct_mode: DirectMode::Auto,
        }
    }
}
