//! Typed configuration for self-hosted Skein coordination and relay servers.

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;
use skein_types::{
    SkeinError, SkeinResult,
    network::{NetworkConfig, ServerRole},
    version::{AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN},
};

fn default_log_format() -> String {
    "json".to_owned()
}

fn default_trace_sample_ratio() -> f32 {
    0.05
}

fn default_drain_timeout_s() -> u64 {
    300
}

fn default_protocol_version() -> u16 {
    1
}

fn default_cert_ttl_s() -> u64 {
    86_400
}

fn default_relay_ticket_ttl_s() -> u64 {
    60
}

fn default_node_offline_timeout_s() -> u64 {
    30
}

fn default_instance_heartbeat_s() -> u64 {
    5
}

fn default_instance_ttl_s() -> u64 {
    15
}

fn default_per_node_bandwidth() -> u64 {
    50_000_000
}

fn default_per_node_sessions() -> u32 {
    256
}

fn default_session_duration() -> u64 {
    86_400
}

fn default_monthly_bytes() -> u64 {
    100 * 1024 * 1024 * 1024
}

fn default_connections_per_minute() -> u32 {
    600
}

fn default_idle_timeout() -> u64 {
    60
}

fn default_per_node_pending_sessions() -> u32 {
    64
}

fn default_weight() -> u32 {
    100
}

fn default_priority() -> u32 {
    100
}

fn default_otlp_timeout_ms() -> u64 {
    3000
}

fn default_shared_state_backend() -> String {
    "sqlite".to_owned()
}

fn default_shared_state_key_prefix() -> String {
    "skein/shared/".to_owned()
}

fn default_shared_state_connect_timeout_ms() -> u64 {
    1500
}

fn default_shared_state_request_timeout_ms() -> u64 {
    2000
}

fn default_shared_state_on_unavailable() -> String {
    "fail".to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub cert_file: String,
    pub key_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ca_file: Option<String>,
    /// Optional previous CA used during a CA rotation overlap window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ca_previous_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinationConfig {
    pub listen: String,
    pub tls: TlsConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayConfig {
    pub listen: String,
    pub advertise_url: String,
    pub relay_id: String,
    pub max_sessions: u32,
    pub tls: TlsConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_public_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_public_key_previous_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_priority")]
    pub priority: u32,
}

/// A remote relay instance that coordination may allocate tickets for.
/// Remote relays share the same Node CA and ticket verification keys as the
/// coordination server. Clients never receive built-in server addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteRelayConfig {
    pub relay_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    pub url: String,
    pub max_sessions: u32,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    #[serde(default = "default_per_node_bandwidth")]
    pub per_node_bandwidth_bps: u64,
    #[serde(default = "default_per_node_sessions")]
    pub per_node_max_sessions: u32,
    #[serde(default = "default_session_duration")]
    pub per_node_max_session_duration_s: u64,
    #[serde(default = "default_monthly_bytes")]
    pub per_node_max_monthly_bytes: u64,
    #[serde(default = "default_connections_per_minute")]
    pub max_connections_per_ip_per_minute: u32,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_s: u64,
    #[serde(default = "default_per_node_pending_sessions")]
    pub per_node_max_pending_sessions: u32,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub denylist: Vec<String>,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            per_node_bandwidth_bps: default_per_node_bandwidth(),
            per_node_max_sessions: default_per_node_sessions(),
            per_node_max_session_duration_s: default_session_duration(),
            per_node_max_monthly_bytes: default_monthly_bytes(),
            max_connections_per_ip_per_minute: default_connections_per_minute(),
            idle_timeout_s: default_idle_timeout(),
            per_node_max_pending_sessions: default_per_node_pending_sessions(),
            allowlist: Vec::new(),
            denylist: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservabilityConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_listen: Option<String>,
    #[serde(default = "default_log_format")]
    pub log_format: String,
    #[serde(default = "default_trace_sample_ratio")]
    pub trace_sample_ratio: f32,
    #[serde(default = "default_audit_enabled")]
    pub audit_enabled: bool,
    /// OTLP/HTTP collector base endpoint (for example `http://127.0.0.1:4318`).
    /// When absent, tracing export is disabled and no external connection is
    /// ever opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_endpoint: Option<String>,
    #[serde(default = "default_otlp_timeout_ms")]
    pub otlp_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_service_name: Option<String>,
    /// Optional CA bundle for an `https://` OTLP collector endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_ca_file: Option<String>,
    /// Exports per-node relay usage labels. Disabled by default to avoid high
    /// Prometheus cardinality on large fleets.
    #[serde(default)]
    pub metrics_per_node_labels: bool,
    /// Container-internal deployments (Docker/Kubernetes) may need listeners
    /// on all container interfaces while host ports stay private. Single-host
    /// deployments must keep admin/health/metrics on loopback; this explicit
    /// opt-in is required before a non-loopback management binding is accepted.
    #[serde(default)]
    pub allow_non_loopback_management: bool,
}

fn default_audit_enabled() -> bool {
    true
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        Self {
            metrics_listen: None,
            health_listen: None,
            log_format: default_log_format(),
            trace_sample_ratio: default_trace_sample_ratio(),
            audit_enabled: true,
            otlp_endpoint: None,
            otlp_timeout_ms: default_otlp_timeout_ms(),
            otlp_service_name: None,
            otlp_ca_file: None,
            metrics_per_node_labels: false,
            allow_non_loopback_management: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolloutConfig {
    #[serde(default = "default_drain_timeout_s")]
    pub drain_timeout_s: u64,
    #[serde(default = "default_protocol_version")]
    pub min_protocol_version: u16,
    #[serde(default = "default_protocol_version")]
    pub max_protocol_version: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_listen: Option<String>,
    #[serde(default)]
    pub hot_reload: bool,
    #[serde(default = "default_cert_ttl_s")]
    pub cert_ttl_s: u64,
    #[serde(default = "default_relay_ticket_ttl_s")]
    pub relay_ticket_ttl_s: u64,
    #[serde(default = "default_node_offline_timeout_s")]
    pub node_offline_timeout_s: u64,
    /// Stable identifier for this server instance. Generated by `init` so
    /// multi-instance rollouts and audit records can correlate requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Public coordination URL for this instance. When omitted, clients use
    /// the URL they dialed to reach this instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise_coordination_url: Option<String>,
    /// Enables canary admission behavior. Only a deterministic percentage of
    /// node ids are admitted; other nodes receive the stable endpoint list.
    #[serde(default)]
    pub canary: bool,
    #[serde(default)]
    pub canary_traffic_percent: u8,
}

impl Default for RolloutConfig {
    fn default() -> Self {
        Self {
            drain_timeout_s: default_drain_timeout_s(),
            min_protocol_version: default_protocol_version(),
            max_protocol_version: default_protocol_version(),
            admin_listen: None,
            hot_reload: false,
            cert_ttl_s: default_cert_ttl_s(),
            relay_ticket_ttl_s: default_relay_ticket_ttl_s(),
            node_offline_timeout_s: default_node_offline_timeout_s(),
            instance_id: None,
            advertise_coordination_url: None,
            canary: false,
            canary_traffic_percent: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedStateConfig {
    /// Weak-state backend: `sqlite` shares the server SQLite database (works
    /// for multiple processes on one host or a shared volume), `memory` keeps
    /// state local to a single process, and `redis` / `etcd` use an external
    /// shared store reachable from every instance.
    #[serde(default = "default_shared_state_backend")]
    pub backend: String,
    /// External backend endpoint. Redis accepts `redis://` or `rediss://`
    /// (optional `/db`); etcd accepts `http://` or `https://` (v3 HTTP JSON
    /// gateway). Credentials must not be embedded in the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Namespace for keys written to external backends.
    #[serde(default = "default_shared_state_key_prefix")]
    pub key_prefix: String,
    /// Optional Redis ACL username or etcd basic-auth username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// File containing the external backend password (never inline plaintext).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_file: Option<String>,
    /// CA bundle required for `rediss://` or `https://` endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    #[serde(default = "default_shared_state_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_shared_state_request_timeout_ms")]
    pub request_timeout_ms: u64,
    /// Behavior when the external backend is unavailable: `fail` returns
    /// `unavailable` with `details.reason=shared_state_unavailable`; `memory`
    /// degrades to an instance-local memory store and retries in the
    /// background (cross-instance consistency is suspended while degraded).
    #[serde(default = "default_shared_state_on_unavailable")]
    pub on_unavailable: String,
    #[serde(default = "default_instance_heartbeat_s")]
    pub instance_heartbeat_s: u64,
    #[serde(default = "default_instance_ttl_s")]
    pub instance_ttl_s: u64,
}

impl Default for SharedStateConfig {
    fn default() -> Self {
        Self {
            backend: default_shared_state_backend(),
            url: None,
            key_prefix: default_shared_state_key_prefix(),
            username: None,
            password_file: None,
            ca_file: None,
            connect_timeout_ms: default_shared_state_connect_timeout_ms(),
            request_timeout_ms: default_shared_state_request_timeout_ms(),
            on_unavailable: default_shared_state_on_unavailable(),
            instance_heartbeat_s: default_instance_heartbeat_s(),
            instance_ttl_s: default_instance_ttl_s(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub region: String,
    pub role: ServerRole,
    pub coordination: CoordinationConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayConfig>,
    /// Additional relay instances for region-aware allocation and failover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<RemoteRelayConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub observability: ObservabilityConfig,
    #[serde(default)]
    pub rollout: RolloutConfig,
    #[serde(default)]
    pub shared_state: SharedStateConfig,
}

#[derive(Debug, Clone, Serialize)]
pub struct EffectiveServerPlan {
    pub valid: bool,
    pub runtime: String,
    pub region: String,
    pub role: ServerRole,
    pub instance_id: Option<String>,
    pub coordination_listen: String,
    pub relay_listen: Option<String>,
    pub relay_advertise_url: Option<String>,
    pub relays: Vec<RemoteRelayConfig>,
    pub protocol_range: [u16; 2],
    pub network: NetworkConfig,
    pub limits: LimitsConfig,
    pub observability: ObservabilityConfig,
    pub rollout: RolloutConfig,
    pub shared_state: SharedStateConfig,
    pub tls_files_checked: bool,
}

pub fn load_config(path: &Path, check_files: bool) -> SkeinResult<ServerConfig> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        SkeinError::invalid_request(format!(
            "cannot read server config {}: {error}",
            path.display()
        ))
    })?;
    let config: ServerConfig = serde_json::from_str(&text).map_err(|error| {
        SkeinError::invalid_request(format!(
            "invalid server config JSON at {}: {error}",
            path.display()
        ))
    })?;
    validate_server_config(&config, check_files)?;
    Ok(config)
}

fn env_value(name: &str) -> Option<String> {
    env_value_exact(name)
        .or_else(|| legacy_env_name(name).and_then(|legacy| env_value_exact(&legacy)))
}

fn env_value_exact(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn legacy_env_name(name: &str) -> Option<String> {
    name.strip_prefix("SKEIN_")
        .map(|suffix| format!("VELA_{suffix}"))
}

fn parse_env_bool(name: &str, value: &str) -> SkeinResult<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(SkeinError::validation(format!(
            "{name} must be a boolean (true/false/1/0)"
        ))),
    }
}

/// Applies explicit `SKEIN_*` environment overrides for container and
/// orchestrated deployments. Configuration files remain the source of truth
/// for all unset values; overrides are re-applied after every hot reload so
/// StatefulSet-provided instance ids and advertised endpoints remain stable.
pub fn apply_env_overrides(config: &mut ServerConfig) -> SkeinResult<()> {
    if let Some(value) = env_value("SKEIN_INSTANCE_ID") {
        config.rollout.instance_id = Some(value);
    }
    if let Some(value) = env_value("SKEIN_REGION") {
        config.region = value;
    }
    if let Some(value) = env_value("SKEIN_DATA_DIR") {
        config.data_dir = Some(value);
    }
    if let Some(value) = env_value("SKEIN_COORDINATION_LISTEN") {
        config.coordination.listen = value;
    }
    if let Some(value) = env_value("SKEIN_COORDINATION_ADVERTISE_URL") {
        config.rollout.advertise_coordination_url = Some(value);
    }
    if let Some(value) = env_value("SKEIN_ADMIN_LISTEN") {
        config.rollout.admin_listen = Some(value);
    }
    if let Some(value) = env_value("SKEIN_METRICS_LISTEN") {
        config.observability.metrics_listen = Some(value);
    }
    if let Some(value) = env_value("SKEIN_HEALTH_LISTEN") {
        config.observability.health_listen = Some(value);
    }
    if let Some(value) = env_value("SKEIN_OTLP_ENDPOINT") {
        config.observability.otlp_endpoint = Some(value);
    }
    if let Some(value) = env_value("SKEIN_OTLP_SERVICE_NAME") {
        config.observability.otlp_service_name = Some(value);
    }
    if let Some(value) = env_value("SKEIN_HOT_RELOAD") {
        config.rollout.hot_reload = parse_env_bool("SKEIN_HOT_RELOAD", &value)?;
    }
    if let Some(value) = env_value("SKEIN_CANARY") {
        config.rollout.canary = parse_env_bool("SKEIN_CANARY", &value)?;
    }
    if let Some(value) = env_value("SKEIN_CANARY_PERCENT") {
        config.rollout.canary_traffic_percent = value.parse::<u8>().map_err(|_| {
            SkeinError::validation("SKEIN_CANARY_PERCENT must be an integer between 0 and 100")
        })?;
    }
    let relay_overrides = [
        ("SKEIN_RELAY_ID", env_value("SKEIN_RELAY_ID")),
        ("SKEIN_RELAY_LISTEN", env_value("SKEIN_RELAY_LISTEN")),
        (
            "SKEIN_RELAY_ADVERTISE_URL",
            env_value("SKEIN_RELAY_ADVERTISE_URL"),
        ),
        ("SKEIN_RELAY_REGION", env_value("SKEIN_RELAY_REGION")),
    ];
    if relay_overrides.iter().any(|(_, value)| value.is_some()) {
        let relay = config.relay.as_mut().ok_or_else(|| {
            SkeinError::validation(
                "SKEIN_RELAY_* environment overrides require a relay configuration section",
            )
        })?;
        for (name, value) in relay_overrides {
            match (name, value) {
                ("SKEIN_RELAY_ID", Some(value)) => relay.relay_id = value,
                ("SKEIN_RELAY_LISTEN", Some(value)) => relay.listen = value,
                ("SKEIN_RELAY_ADVERTISE_URL", Some(value)) => relay.advertise_url = value,
                ("SKEIN_RELAY_REGION", Some(value)) => relay.region = Some(value),
                _ => {}
            }
        }
    }
    Ok(())
}

pub fn validate_server_config(config: &ServerConfig, check_files: bool) -> SkeinResult<()> {
    let mut errors: Vec<String> = Vec::new();

    let region = config.region.trim();
    if region.is_empty()
        || region.len() > 64
        || region
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    {
        errors.push("region must be 1-64 ASCII alphanumeric, '-' or '_' characters".to_owned());
    }

    validate_socket_address(
        "coordination.listen",
        &config.coordination.listen,
        &mut errors,
    );
    validate_tls(
        "coordination.tls",
        &config.coordination.tls,
        check_files,
        &mut errors,
    );

    match config.role {
        ServerRole::SignalingOnly => {
            if config.relay.is_some() {
                errors.push(
                    "role=signaling_only must not define a relay section; use signaling_and_relay for relay deployments"
                        .to_owned(),
                );
            }
        }
        ServerRole::SignalingAndRelay => match &config.relay {
            None => errors.push("role=signaling_and_relay requires a relay section".to_owned()),
            Some(relay) => {
                validate_socket_address("relay.listen", &relay.listen, &mut errors);
                if relay.listen.trim() == config.coordination.listen.trim() {
                    errors.push(
                        "relay.listen must be a separate socket address from coordination.listen; signaling coordination and data relay are separate listeners"
                            .to_owned(),
                    );
                }
                if relay.relay_id.trim().is_empty() || relay.relay_id.len() > 64 {
                    errors.push("relay.relay_id must be 1-64 characters".to_owned());
                }
                if let Err(message) = validate_url("relay.advertise_url", &relay.advertise_url) {
                    errors.push(message);
                }
                if relay.max_sessions == 0 {
                    errors.push("relay.max_sessions must be greater than 0".to_owned());
                }
                validate_tls("relay.tls", &relay.tls, check_files, &mut errors);
                if relay.tls.client_ca_file.is_none() {
                    errors.push(
                        "relay.tls.client_ca_file is required so relay nodes authenticate with mTLS certificates"
                            .to_owned(),
                    );
                }
                if let Some(ticket_public_key_file) = &relay.ticket_public_key_file {
                    validate_tls_file(
                        "relay",
                        "ticket_public_key_file",
                        ticket_public_key_file,
                        check_files,
                        &mut errors,
                    );
                }
                if let Some(previous) = &relay.ticket_public_key_previous_file {
                    validate_tls_file(
                        "relay",
                        "ticket_public_key_previous_file",
                        previous,
                        check_files,
                        &mut errors,
                    );
                }
                if let Some(region) = &relay.region {
                    validate_region_name("relay.region", region, &mut errors);
                }
                if relay.weight == 0 {
                    errors.push("relay.weight must be greater than 0".to_owned());
                }
                if relay.priority == 0 {
                    errors.push("relay.priority must be greater than 0".to_owned());
                }
            }
        },
    }

    let mut relay_ids = std::collections::HashSet::new();
    if let Some(relay) = &config.relay {
        relay_ids.insert(relay.relay_id.trim().to_owned());
    }
    for (index, relay) in config.relays.iter().enumerate() {
        let prefix = format!("relays[{index}]");
        if relay.relay_id.trim().is_empty() || relay.relay_id.len() > 64 {
            errors.push(format!("{prefix}.relay_id must be 1-64 characters"));
        } else if !relay_ids.insert(relay.relay_id.trim().to_owned()) {
            errors.push(format!(
                "{prefix}.relay_id duplicates another relay_id in this configuration"
            ));
        }
        if let Some(region) = &relay.region {
            validate_region_name(&format!("{prefix}.region"), region, &mut errors);
        }
        if let Err(message) = validate_url(&format!("{prefix}.url"), &relay.url) {
            errors.push(message);
        }
        if relay.max_sessions == 0 {
            errors.push(format!("{prefix}.max_sessions must be greater than 0"));
        }
        if relay.weight == 0 {
            errors.push(format!("{prefix}.weight must be greater than 0"));
        }
        if relay.priority == 0 {
            errors.push(format!("{prefix}.priority must be greater than 0"));
        }
    }

    if config.network.name.trim().is_empty() || config.network.name.len() > 64 {
        errors.push("network.name must be 1-64 characters".to_owned());
    }
    if let Err(error) = skein_network::vip::VirtualIpPool::parse(&config.network.cidr) {
        errors.push(format!("network.cidr is invalid: {}", error.message));
    }
    if !(576..=9000).contains(&config.network.mtu) {
        errors.push("network.mtu must be between 576 and 9000".to_owned());
    }
    if config.network.interface_metric == 0 {
        errors.push("network.interface_metric must be greater than zero".to_owned());
    }
    if let Some(data_dir) = &config.data_dir
        && data_dir.trim().is_empty()
    {
        errors.push("data_dir must not be empty when provided".to_owned());
    }

    let limits = &config.limits;
    if limits.per_node_bandwidth_bps == 0 {
        errors.push("limits.per_node_bandwidth_bps must be greater than 0".to_owned());
    }
    if limits.per_node_max_sessions == 0 {
        errors.push("limits.per_node_max_sessions must be greater than 0".to_owned());
    }
    if limits.per_node_max_session_duration_s == 0 {
        errors.push("limits.per_node_max_session_duration_s must be greater than 0".to_owned());
    }
    if limits.per_node_max_monthly_bytes == 0 {
        errors.push("limits.per_node_max_monthly_bytes must be greater than 0".to_owned());
    }
    if limits.max_connections_per_ip_per_minute == 0 {
        errors.push("limits.max_connections_per_ip_per_minute must be greater than 0".to_owned());
    }
    if limits.idle_timeout_s == 0 {
        errors.push("limits.idle_timeout_s must be greater than 0".to_owned());
    }
    if limits.per_node_max_pending_sessions == 0 {
        errors.push("limits.per_node_max_pending_sessions must be greater than 0".to_owned());
    }
    for (field, entries) in [
        ("limits.allowlist", &limits.allowlist),
        ("limits.denylist", &limits.denylist),
    ] {
        if entries.iter().any(|entry| entry.trim().is_empty()) {
            errors.push(format!("{field} must not contain empty entries"));
        }
    }

    let observability = &config.observability;
    for (field, value) in [
        (
            "observability.metrics_listen",
            &observability.metrics_listen,
        ),
        ("observability.health_listen", &observability.health_listen),
    ] {
        if let Some(value) = value {
            validate_management_socket(
                field,
                value,
                observability.allow_non_loopback_management,
                &mut errors,
            );
        }
    }
    if !matches!(observability.log_format.as_str(), "json" | "text") {
        errors.push("observability.log_format must be `json` or `text`".to_owned());
    }
    if !observability.trace_sample_ratio.is_finite()
        || !(0.0..=1.0).contains(&observability.trace_sample_ratio)
    {
        errors.push("observability.trace_sample_ratio must be between 0 and 1".to_owned());
    }
    if let Some(endpoint) = &observability.otlp_endpoint
        && let Err(message) = validate_http_url("observability.otlp_endpoint", endpoint)
    {
        errors.push(message);
    }
    if observability.otlp_timeout_ms == 0 || observability.otlp_timeout_ms > 60_000 {
        errors.push("observability.otlp_timeout_ms must be between 1 and 60000".to_owned());
    }
    if let Some(service_name) = &observability.otlp_service_name
        && (service_name.trim().is_empty() || service_name.len() > 128)
    {
        errors.push(
            "observability.otlp_service_name must be 1-128 characters when provided".to_owned(),
        );
    }
    if let Some(ca_file) = &observability.otlp_ca_file {
        validate_tls_file(
            "observability",
            "otlp_ca_file",
            ca_file,
            check_files,
            &mut errors,
        );
    }

    let rollout = &config.rollout;
    if rollout.drain_timeout_s == 0 || rollout.drain_timeout_s > 3600 {
        errors.push("rollout.drain_timeout_s must be between 1 and 3600".to_owned());
    }
    if rollout.min_protocol_version == 0
        || rollout.max_protocol_version == 0
        || rollout.min_protocol_version > rollout.max_protocol_version
    {
        errors.push(
            "rollout protocol range is invalid: require 0 < min_protocol_version <= max_protocol_version"
                .to_owned(),
        );
    }
    if rollout.min_protocol_version > AGENT_PROTOCOL_MAX
        || rollout.max_protocol_version < AGENT_PROTOCOL_MIN
    {
        errors.push(format!(
            "rollout protocol range [{}..={}] does not overlap this build's supported range [{AGENT_PROTOCOL_MIN}..={AGENT_PROTOCOL_MAX}]",
            rollout.min_protocol_version, rollout.max_protocol_version
        ));
    }
    if let Some(admin_listen) = &rollout.admin_listen {
        validate_management_socket(
            "rollout.admin_listen",
            admin_listen,
            observability.allow_non_loopback_management,
            &mut errors,
        );
    }
    if rollout.cert_ttl_s == 0 || rollout.cert_ttl_s > 31_536_000 {
        errors.push("rollout.cert_ttl_s must be between 1 and 31536000".to_owned());
    }
    if rollout.relay_ticket_ttl_s == 0 || rollout.relay_ticket_ttl_s > 600 {
        errors.push("rollout.relay_ticket_ttl_s must be between 1 and 600".to_owned());
    }
    if rollout.node_offline_timeout_s < 2 || rollout.node_offline_timeout_s > 3600 {
        errors.push("rollout.node_offline_timeout_s must be between 2 and 3600".to_owned());
    }
    if let Some(instance_id) = &rollout.instance_id {
        validate_region_name("rollout.instance_id", instance_id, &mut errors);
    }
    if let Some(advertise) = &rollout.advertise_coordination_url
        && let Err(message) = validate_url("rollout.advertise_coordination_url", advertise)
    {
        errors.push(message);
    }
    if rollout.canary_traffic_percent > 100 {
        errors.push("rollout.canary_traffic_percent must be between 0 and 100".to_owned());
    }

    let shared = &config.shared_state;
    if !matches!(
        shared.backend.as_str(),
        "sqlite" | "memory" | "redis" | "etcd"
    ) {
        errors
            .push("shared_state.backend must be `sqlite`, `memory`, `redis`, or `etcd`".to_owned());
    }
    if !matches!(shared.on_unavailable.as_str(), "fail" | "memory") {
        errors.push("shared_state.on_unavailable must be `fail` or `memory`".to_owned());
    }
    if shared.key_prefix.trim().is_empty()
        || shared.key_prefix.len() > 96
        || shared
            .key_prefix
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        errors.push(
            "shared_state.key_prefix must be 1-96 visible non-whitespace characters".to_owned(),
        );
    }
    if !(100..=60_000).contains(&shared.connect_timeout_ms) {
        errors.push("shared_state.connect_timeout_ms must be between 100 and 60000".to_owned());
    }
    if !(100..=60_000).contains(&shared.request_timeout_ms) {
        errors.push("shared_state.request_timeout_ms must be between 100 and 60000".to_owned());
    }
    if let Some(username) = &shared.username
        && (username.trim().is_empty()
            || username.len() > 128
            || username
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace()))
    {
        errors.push("shared_state.username must be 1-128 non-whitespace characters".to_owned());
    }
    if let Some(password_file) = &shared.password_file {
        validate_tls_file(
            "shared_state",
            "password_file",
            password_file,
            check_files,
            &mut errors,
        );
    }
    if let Some(ca_file) = &shared.ca_file {
        validate_tls_file("shared_state", "ca_file", ca_file, check_files, &mut errors);
    }
    match shared.backend.as_str() {
        "redis" => match shared.url.as_deref() {
            Some(url) => {
                if let Err(message) =
                    validate_external_url("shared_state.url", url, &["redis", "rediss"])
                {
                    errors.push(message);
                }
                if url
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("rediss://")
                    && shared.ca_file.is_none()
                {
                    errors.push(
                        "shared_state.ca_file is required for rediss:// endpoints".to_owned(),
                    );
                }
            }
            None => errors
                .push("shared_state.url is required when shared_state.backend=`redis`".to_owned()),
        },
        "etcd" => match shared.url.as_deref() {
            Some(url) => {
                if let Err(message) =
                    validate_external_url("shared_state.url", url, &["http", "https"])
                {
                    errors.push(message);
                }
                if url
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("https://")
                    && shared.ca_file.is_none()
                {
                    errors
                        .push("shared_state.ca_file is required for https:// endpoints".to_owned());
                }
            }
            None => errors
                .push("shared_state.url is required when shared_state.backend=`etcd`".to_owned()),
        },
        "sqlite" | "memory" if shared.url.is_some() => {
            errors
                .push("shared_state.url must be omitted for `sqlite`/`memory` backends".to_owned());
        }
        "sqlite" | "memory" => {}
        _ => {}
    }
    if shared.instance_heartbeat_s == 0 || shared.instance_heartbeat_s > 300 {
        errors.push("shared_state.instance_heartbeat_s must be between 1 and 300".to_owned());
    }
    if shared.instance_ttl_s < shared.instance_heartbeat_s.saturating_mul(2)
        || shared.instance_ttl_s > 3600
    {
        errors.push(
            "shared_state.instance_ttl_s must be at least 2x instance_heartbeat_s and at most 3600"
                .to_owned(),
        );
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(SkeinError::validation(format!(
            "server configuration is invalid ({} errors)",
            errors.len()
        ))
        .with_details(json!({ "errors": errors })))
    }
}

pub fn effective_plan(config: &ServerConfig, check_files: bool) -> EffectiveServerPlan {
    EffectiveServerPlan {
        valid: true,
        runtime: "config_checked_runtime_m5".to_owned(),
        region: config.region.clone(),
        role: config.role,
        instance_id: config.rollout.instance_id.clone(),
        coordination_listen: config.coordination.listen.clone(),
        relay_listen: config.relay.as_ref().map(|relay| relay.listen.clone()),
        relay_advertise_url: config
            .relay
            .as_ref()
            .map(|relay| relay.advertise_url.clone()),
        relays: config.relays.clone(),
        protocol_range: [
            config.rollout.min_protocol_version,
            config.rollout.max_protocol_version,
        ],
        network: config.network.clone(),
        limits: config.limits.clone(),
        observability: config.observability.clone(),
        rollout: config.rollout.clone(),
        shared_state: config.shared_state.clone(),
        tls_files_checked: check_files,
    }
}

fn validate_socket_address(field: &str, value: &str, errors: &mut Vec<String>) {
    if value.trim().parse::<SocketAddr>().is_err() {
        errors.push(format!(
            "{field} must be an IP socket address such as 0.0.0.0:7443"
        ));
    }
}

fn validate_management_socket(
    field: &str,
    value: &str,
    allow_non_loopback: bool,
    errors: &mut Vec<String>,
) {
    validate_socket_address(field, value, errors);
    if !allow_non_loopback
        && let Ok(addr) = value.parse::<SocketAddr>()
        && !addr.ip().is_loopback()
    {
        errors.push(format!(
            "{field} must bind to a loopback address (127.0.0.1 or ::1); set observability.allow_non_loopback_management=true only for container-internal deployments"
        ));
    }
}

fn validate_tls(field: &str, tls: &TlsConfig, check_files: bool, errors: &mut Vec<String>) {
    validate_tls_file(field, "cert_file", &tls.cert_file, check_files, errors);
    validate_tls_file(field, "key_file", &tls.key_file, check_files, errors);
    if let Some(client_ca) = &tls.client_ca_file {
        validate_tls_file(field, "client_ca_file", client_ca, check_files, errors);
    }
    if let Some(previous_ca) = &tls.client_ca_previous_file {
        validate_tls_file(
            field,
            "client_ca_previous_file",
            previous_ca,
            check_files,
            errors,
        );
    }
    if tls.key_file == tls.cert_file {
        errors.push(format!(
            "{field}.cert_file and {field}.key_file must be different files"
        ));
    }
}

fn validate_region_name(field: &str, value: &str, errors: &mut Vec<String>) {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    {
        errors.push(format!(
            "{field} must be 1-64 ASCII alphanumeric, '-' or '_' characters"
        ));
    }
}

fn validate_tls_file(
    field: &str,
    name: &str,
    path: &str,
    check_files: bool,
    errors: &mut Vec<String>,
) {
    if path.trim().is_empty() {
        errors.push(format!("{field}.{name} must not be empty"));
        return;
    }
    if check_files && !Path::new(path).is_file() {
        errors.push(format!("{field}.{name} file does not exist: {path}"));
    }
}

fn validate_url(field: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(format!(
            "{field} must not contain whitespace or control characters"
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("{field} must include an explicit scheme"));
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "https" | "quic") {
        return Err(format!("{field} must use https:// or quic://"));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(format!(
            "{field} must include a host and must not embed credentials"
        ));
    }
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped
            .split_once(']')
            .map(|(host, _)| host)
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        return Err(format!("{field} must include a non-empty host"));
    }
    Ok(())
}

fn validate_external_url(field: &str, value: &str, schemes: &[&str]) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(format!(
            "{field} must not contain whitespace or control characters"
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("{field} must include an explicit scheme"));
    };
    let scheme = scheme.to_ascii_lowercase();
    if !schemes.iter().any(|allowed| *allowed == scheme) {
        return Err(format!(
            "{field} must use one of: {}",
            schemes
                .iter()
                .map(|value| format!("{value}://"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(format!(
            "{field} must include a host and must not embed credentials; use shared_state.username and shared_state.password_file"
        ));
    }
    Ok(())
}

fn validate_http_url(field: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(format!(
            "{field} must not contain whitespace or control characters"
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("{field} must include an explicit scheme"));
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return Err(format!("{field} must use http:// or https://"));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(format!(
            "{field} must include a host and must not embed credentials"
        ));
    }
    Ok(())
}

pub fn example_config() -> ServerConfig {
    ServerConfig {
        region: "local".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination: CoordinationConfig {
            listen: "0.0.0.0:7443".to_owned(),
            tls: TlsConfig {
                cert_file: "/etc/skein/tls/coordination.crt".to_owned(),
                key_file: "/etc/skein/tls/coordination.key".to_owned(),
                client_ca_file: Some("/etc/skein/tls/node-ca.crt".to_owned()),
                client_ca_previous_file: None,
            },
        },
        relay: Some(RelayConfig {
            listen: "0.0.0.0:7444".to_owned(),
            advertise_url: "quic://relay.example.com:7444".to_owned(),
            relay_id: "relay-a".to_owned(),
            max_sessions: 10_000,
            tls: TlsConfig {
                cert_file: "/etc/skein/tls/relay.crt".to_owned(),
                key_file: "/etc/skein/tls/relay.key".to_owned(),
                client_ca_file: Some("/etc/skein/tls/node-ca.crt".to_owned()),
                client_ca_previous_file: None,
            },
            ticket_public_key_file: None,
            ticket_public_key_previous_file: None,
            region: Some("local".to_owned()),
            weight: 100,
            priority: 100,
        }),
        relays: Vec::new(),
        data_dir: Some("/var/lib/skein-server".to_owned()),
        network: NetworkConfig::default(),
        limits: LimitsConfig::default(),
        observability: ObservabilityConfig {
            metrics_listen: Some("127.0.0.1:9100".to_owned()),
            health_listen: Some("127.0.0.1:8080".to_owned()),
            ..ObservabilityConfig::default()
        },
        rollout: RolloutConfig {
            admin_listen: Some("127.0.0.1:8081".to_owned()),
            hot_reload: true,
            instance_id: Some("local-1".to_owned()),
            ..RolloutConfig::default()
        },
        shared_state: SharedStateConfig::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_is_valid_without_file_checks() {
        let config = example_config();
        validate_server_config(&config, false).unwrap();
        let plan = effective_plan(&config, false);
        assert_eq!(plan.role, ServerRole::SignalingAndRelay);
        assert_eq!(plan.protocol_range, [1, 1]);
    }

    #[test]
    fn role_and_relay_sections_must_agree() {
        let mut signaling_only = example_config();
        signaling_only.role = ServerRole::SignalingOnly;
        let error = validate_server_config(&signaling_only, false).unwrap_err();
        assert!(
            error.details.unwrap()["errors"][0]
                .as_str()
                .unwrap()
                .contains("must not define a relay")
        );

        let mut missing_relay = example_config();
        missing_relay.relay = None;
        assert!(validate_server_config(&missing_relay, false).is_err());
    }

    #[test]
    fn relay_requires_mtls_client_ca_and_sane_limits() {
        let mut config = example_config();
        if let Some(relay) = &mut config.relay {
            relay.tls.client_ca_file = None;
        }
        config.limits.per_node_bandwidth_bps = 0;
        config.observability.trace_sample_ratio = 1.5;
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(errors.iter().any(|e| e.contains("client_ca_file")));
        assert!(errors.iter().any(|e| e.contains("per_node_bandwidth_bps")));
        assert!(errors.iter().any(|e| e.contains("trace_sample_ratio")));
    }

    #[test]
    fn file_checks_validate_tls_files_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let tls = TlsConfig {
            cert_file: dir.path().join("cert.pem").display().to_string(),
            key_file: dir.path().join("key.pem").display().to_string(),
            client_ca_file: None,
            client_ca_previous_file: None,
        };
        std::fs::write(&tls.cert_file, "cert").unwrap();
        std::fs::write(&tls.key_file, "key").unwrap();
        let config = ServerConfig {
            region: "test".to_owned(),
            role: ServerRole::SignalingOnly,
            coordination: CoordinationConfig {
                listen: "127.0.0.1:7443".to_owned(),
                tls: tls.clone(),
            },
            relay: None,
            relays: Vec::new(),
            data_dir: None,
            network: NetworkConfig::default(),
            limits: LimitsConfig::default(),
            observability: ObservabilityConfig::default(),
            rollout: RolloutConfig::default(),
            shared_state: SharedStateConfig::default(),
        };
        validate_server_config(&config, true).unwrap();
        std::fs::remove_file(&tls.key_file).unwrap();
        assert!(validate_server_config(&config, true).is_err());
    }

    #[test]
    fn rejects_shared_listener_and_missing_url_host() {
        let mut config = example_config();
        let coordination_listen = config.coordination.listen.clone();
        let relay = config.relay.as_mut().unwrap();
        relay.listen = coordination_listen;
        relay.advertise_url = "quic:///relay".to_owned();
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(errors.iter().any(|e| e.contains("separate socket address")));
        assert!(errors.iter().any(|e| e.contains("include a host")));
    }

    #[test]
    fn validates_multi_region_relay_directory_and_rollout_settings() {
        let mut config = example_config();
        config.role = ServerRole::SignalingOnly;
        config.relay = None;
        config.relays = vec![
            RemoteRelayConfig {
                relay_id: "relay-a".to_owned(),
                region: Some("eu-west".to_owned()),
                url: "quic://relay-a.example.com:7444".to_owned(),
                max_sessions: 1000,
                weight: 100,
                priority: 10,
                enabled: true,
            },
            RemoteRelayConfig {
                relay_id: "relay-a".to_owned(),
                region: Some("eu-west".to_owned()),
                url: "quic://relay-b.example.com:7444".to_owned(),
                max_sessions: 1000,
                weight: 100,
                priority: 10,
                enabled: true,
            },
        ];
        config.rollout.canary = true;
        config.rollout.canary_traffic_percent = 101;
        config.observability.otlp_endpoint = Some("ftp://collector.example.com".to_owned());
        config.shared_state.instance_ttl_s = 1;
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("duplicates another relay_id"))
        );
        assert!(errors.iter().any(|e| e.contains("canary_traffic_percent")));
        assert!(errors.iter().any(|e| e.contains("otlp_endpoint")));
        assert!(errors.iter().any(|e| e.contains("instance_ttl_s")));
    }

    #[test]
    fn validates_external_shared_state_configuration() {
        let mut config = example_config();
        config.shared_state.backend = "redis".to_owned();
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("shared_state.url is required"))
        );

        config.shared_state.url = Some("redis://user:pass@127.0.0.1:6379".to_owned());
        config.shared_state.on_unavailable = "explode".to_owned();
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("must not embed credentials"))
        );
        assert!(errors.iter().any(|e| e.contains("on_unavailable")));

        config.shared_state.url = Some("rediss://redis.example.com:6380/0".to_owned());
        config.shared_state.on_unavailable = "fail".to_owned();
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(errors.iter().any(|e| e.contains("ca_file is required")));

        config.shared_state.ca_file = Some("/nonexistent/ca.pem".to_owned());
        let error = validate_server_config(&config, true).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("ca_file file does not exist"))
        );

        config.shared_state.backend = "etcd".to_owned();
        config.shared_state.url = Some("http://etcd.example.com:2379".to_owned());
        config.shared_state.ca_file = None;
        validate_server_config(&config, false).unwrap();
    }

    #[test]
    fn management_listeners_default_to_loopback_and_require_explicit_opt_in() {
        let mut config = example_config();
        config.rollout.admin_listen = Some("0.0.0.0:7445".to_owned());
        config.observability.metrics_listen = Some("0.0.0.0:9100".to_owned());
        config.observability.health_listen = Some("0.0.0.0:8080".to_owned());
        let error = validate_server_config(&config, false).unwrap_err();
        let errors = error.details.unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        for field in [
            "rollout.admin_listen",
            "observability.metrics_listen",
            "observability.health_listen",
        ] {
            assert!(
                errors
                    .iter()
                    .any(|value| value.contains(field) && value.contains("loopback")),
                "missing loopback rejection for {field}: {errors:?}"
            );
        }
        config.observability.allow_non_loopback_management = true;
        validate_server_config(&config, false).unwrap();
    }

    #[test]
    fn deployment_examples_parse_and_validate() {
        for raw in [
            include_str!("../../../deploy/examples/shared-state-redis.coordination.json"),
            include_str!("../../../deploy/examples/shared-state-etcd.coordination.json"),
        ] {
            let config: ServerConfig = serde_json::from_str(raw).unwrap();
            validate_server_config(&config, false).unwrap();
            assert!(matches!(
                config.shared_state.backend.as_str(),
                "redis" | "etcd"
            ));
        }
    }

    #[test]
    fn legacy_vela_env_names_are_mapped_to_skein() {
        assert_eq!(
            super::legacy_env_name("SKEIN_DATA_DIR").as_deref(),
            Some("VELA_DATA_DIR")
        );
        assert_eq!(super::legacy_env_name("OTHER"), None);
    }
}
