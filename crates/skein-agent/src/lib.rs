//! Target-machine node agent skeleton.
//!
//! Stage 1 defines and validates the explicit user-supplied server
//! configuration and exposes an honest, structured status snapshot. The QUIC
//! tunnel, TUN interface, enrollment, and relay data path are scheduled for
//! milestone M3 and intentionally report `runtime = "skeleton"` here.

use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;
use skein_types::{
    SkeinError, SkeinResult,
    network::{
        AgentConfig, LoopbackServiceProxy, PeerPathState, ServerEndpoints, VirtualInterfaceState,
        validate_service_proxies,
    },
    version::{AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN, VERSION},
};

pub mod background;
pub mod identity;
pub mod install;
pub mod link;
pub mod net;
pub mod peer;
pub mod relay_client;
pub mod runtime;
pub mod service_proxy;
pub mod signaling;

pub use install::render_install_command;
pub use peer::NodeObserver;
pub use runtime::enroll_agent;
pub use runtime::{NodeEvent, NodeRuntimeConfig, RunningNode, start_node};
pub use service_proxy::RunningServiceProxies;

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

#[derive(Debug, Clone, Serialize)]
pub struct AgentSnapshot {
    pub agent_version: String,
    pub protocol_min: u16,
    pub protocol_max: u16,
    pub configured: bool,
    pub enrolled: bool,
    pub runtime: String,
    pub network_id: String,
    pub node_name: String,
    pub server: ServerEndpoints,
    pub virtual_interface: VirtualInterfaceState,
    pub peer_paths: Vec<PeerPathState>,
    pub service_proxies: Vec<LoopbackServiceProxy>,
    pub note: String,
}

pub fn load_config(path: &Path) -> SkeinResult<AgentConfig> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        SkeinError::invalid_request(format!(
            "cannot read agent config {}: {error}",
            path.display()
        ))
    })?;
    let config: AgentConfig = serde_json::from_str(&text).map_err(|error| {
        SkeinError::invalid_request(format!(
            "invalid agent config JSON at {}: {error}",
            path.display()
        ))
    })?;
    validate_agent_config(&config)?;
    Ok(config)
}

pub fn validate_agent_config(config: &AgentConfig) -> SkeinResult<()> {
    let node_name = config.node_name.trim();
    if node_name.is_empty() || node_name.chars().count() > 64 {
        return Err(SkeinError::validation(
            "node_name must be between 1 and 64 characters",
        ));
    }
    if node_name.chars().any(char::is_control) {
        return Err(SkeinError::validation(
            "node_name must not contain control characters",
        ));
    }
    validate_endpoint_url("server.coordination_url", &config.server.coordination_url)?;
    if let Some(relay_url) = &config.server.relay_url {
        validate_endpoint_url("server.relay_url", relay_url)?;
    }
    for (index, url) in config.server.failover_coordination_urls.iter().enumerate() {
        validate_endpoint_url(&format!("server.failover_coordination_urls[{index}]"), url)?;
    }
    for (index, url) in config.server.failover_relay_urls.iter().enumerate() {
        validate_endpoint_url(&format!("server.failover_relay_urls[{index}]"), url)?;
    }
    if let Some(data_dir) = &config.data_dir
        && data_dir.trim().is_empty()
    {
        return Err(SkeinError::validation(
            "data_dir must not be empty when provided",
        ));
    }
    if let Some(ca_file) = &config.ca_file
        && ca_file.trim().is_empty()
    {
        return Err(SkeinError::validation(
            "ca_file must not be empty when provided",
        ));
    }
    if let Some(interface_name) = &config.interface_name {
        let trimmed = interface_name.trim();
        if trimmed.is_empty()
            || trimmed.len() > 15
            || trimmed
                .bytes()
                .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        {
            return Err(SkeinError::validation(
                "interface_name must be 1-15 ASCII alphanumeric, '-' or '_' characters",
            ));
        }
    }
    if config.listen_port == Some(0) {
        return Err(SkeinError::validation(
            "listen_port must be greater than zero when provided",
        ));
    }
    validate_service_proxies(&config.service_proxies)?;
    if config.capabilities.len() > 32 {
        return Err(SkeinError::validation(
            "capabilities must contain at most 32 entries",
        ));
    }
    let mut seen = HashSet::new();
    for capability in &config.capabilities {
        if capability.is_empty()
            || capability.len() > 32
            || capability
                .bytes()
                .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')))
        {
            return Err(SkeinError::validation(format!(
                "invalid capability token `{capability}`; expected 1-32 ASCII alphanumeric, '.', '_' or '-'"
            )));
        }
        if !seen.insert(capability.to_ascii_lowercase()) {
            return Err(SkeinError::validation(format!(
                "duplicate capability `{capability}`"
            )));
        }
    }
    Ok(())
}

/// Validates a transport URL. Credentials in URLs are always rejected; plain
/// `http://` is accepted only for loopback development endpoints.
pub fn validate_endpoint_url(field: &str, value: &str) -> SkeinResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation(format!("{field} must not be empty")));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SkeinError::validation(format!(
            "{field} must not contain whitespace or control characters"
        )));
    }
    let (scheme, rest) = trimmed.split_once("://").ok_or_else(|| {
        SkeinError::validation(format!(
            "{field} must include an explicit scheme such as quic:// or https://"
        ))
    })?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "quic" | "https" | "http") {
        return Err(SkeinError::validation(format!(
            "{field} uses unsupported scheme `{scheme}`; expected quic, https, or loopback http"
        )));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return Err(SkeinError::validation(format!("{field} is missing a host")));
    }
    if authority.contains('@') {
        return Err(SkeinError::validation(format!(
            "{field} must not embed credentials; use enrollment tokens instead"
        )));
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
        return Err(SkeinError::validation(format!(
            "{field} is missing a valid host"
        )));
    }
    if scheme == "http" && !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err(SkeinError::validation(format!(
            "{field} uses plaintext http for non-loopback host `{host}`"
        )));
    }
    Ok(trimmed.to_owned())
}

pub fn snapshot(config: &AgentConfig) -> AgentSnapshot {
    AgentSnapshot {
        agent_version: VERSION.to_owned(),
        protocol_min: AGENT_PROTOCOL_MIN,
        protocol_max: AGENT_PROTOCOL_MAX,
        configured: true,
        enrolled: false,
        runtime: "skeleton".to_owned(),
        network_id: config.network_id.to_string(),
        node_name: config.node_name.clone(),
        server: config.server.clone(),
        virtual_interface: VirtualInterfaceState::default(),
        peer_paths: Vec::new(),
        service_proxies: config.service_proxies.clone(),
        note: "Milestone M3 implements enrollment, QUIC transport, TUN interface, and path state reporting."
            .to_owned(),
    }
}

pub fn example_config() -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: "quic://coordination.example.com:7443".to_owned(),
            relay_url: Some("quic://relay.example.com:7444".to_owned()),
            failover_coordination_urls: vec!["https://coordination-b.example.com:7443".to_owned()],
            failover_relay_urls: vec!["https://relay-b.example.com:7444".to_owned()],
        },
        network_id: skein_types::NetworkId::parse("net_0193c5e0d4b27f3a8b1c5e9f6a2d4b70")
            .expect("static example network id is valid"),
        node_name: "my-server".to_owned(),
        data_dir: Some("/var/lib/skein-agent".to_owned()),
        capabilities: vec![
            "ipv4".to_owned(),
            "quic".to_owned(),
            "udp".to_owned(),
            "tcp-fallback".to_owned(),
            "tun".to_owned(),
        ],
        ca_file: None,
        interface_name: None,
        listen_port: None,
        direct_mode: Default::default(),
        service_proxies: Vec::new(),
    }
}

/// Returns a structured error for invalid configuration without exposing
/// secrets; agent configs never carry secret material.
pub fn error_json(error: &SkeinError) -> serde_json::Value {
    serde_json::json!({ "ok": false, "error": error })
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::ErrorCode;

    #[test]
    fn example_config_is_valid_and_has_no_builtin_server_defaults() {
        let config = example_config();
        validate_agent_config(&config).unwrap();
        assert!(config.server.coordination_url.contains("example.com"));
        assert_eq!(ErrorCode::ValidationFailed.exit_code(), 2);
    }

    #[test]
    fn rejects_embedded_credentials_and_remote_plain_http() {
        let error = validate_endpoint_url(
            "server.coordination_url",
            "https://user:pass@coord.example.com:7443",
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);

        let error =
            validate_endpoint_url("server.coordination_url", "http://coord.example.com:7443")
                .unwrap_err();
        assert!(error.message.contains("non-loopback"));

        validate_endpoint_url("server.coordination_url", "http://127.0.0.1:7443").unwrap();
        validate_endpoint_url("server.relay_url", "quic://relay.example.com:7444").unwrap();
    }

    #[test]
    fn validates_capabilities_and_duplicate_tokens() {
        let mut config = example_config();
        config.capabilities.push("IPv4".to_owned());
        assert!(validate_agent_config(&config).is_err());
        config.capabilities = vec!["bad capability".to_owned()];
        assert!(validate_agent_config(&config).is_err());
    }

    #[test]
    fn validates_explicit_loopback_service_proxies() {
        let mut config = example_config();
        config.service_proxies = vec![
            LoopbackServiceProxy::parse("tcp:8080=8080").unwrap(),
            LoopbackServiceProxy::parse("udp:5353=127.0.0.1:5353").unwrap(),
        ];
        validate_agent_config(&config).unwrap();
        assert_eq!(config.service_proxies[0].to_string(), "tcp:8080=8080");

        config
            .service_proxies
            .push(LoopbackServiceProxy::parse("tcp:8080=9090").unwrap());
        assert!(validate_agent_config(&config).is_err());

        assert!(LoopbackServiceProxy::parse("tcp:8080=192.168.1.5:8080").is_err());
        assert!(LoopbackServiceProxy::parse("tcp:0=8080").is_err());
    }
}
