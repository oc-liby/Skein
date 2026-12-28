//! Node-side control signaling client with QUIC/UDP preference and TLS/TCP
//! fallback. Enrollment uses the same protocol without a client certificate.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use skein_network::crypto::{NodeIdentity, certificate_dns_name};
use skein_network::protocol::{
    ALPN_AGENT, EventSubscribeRequest, MAX_CONTROL_FRAME_BYTES, ProtocolEnvelope, ProtocolResponse,
    RegisterRequest, RegisterResponse, ServerEvent, ServerInfoResponse, parse_endpoint_url,
    read_json_frame, requests, write_json_frame,
};
use skein_network::transport::{
    build_client_tls_config, build_quic_client_config, connect_quic, connect_tls_tcp,
};
use skein_types::{
    NetworkId, NodeId, SkeinError, SkeinResult,
    version::{AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN},
};
use tokio::net::TcpStream;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

/// Probe a coordination server with an anonymous TLS/QUIC connection and fetch
/// its public onboarding metadata (`server.info`).
pub async fn fetch_server_info(
    url: &str,
    ca_pem: &str,
    timeout: Duration,
) -> SkeinResult<ServerInfoResponse> {
    let endpoint = quinn::Endpoint::client(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], 0)))
        .or_else(|_| quinn::Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0))))
        .map_err(|error| {
            SkeinError::unavailable(format!("cannot create probe QUIC endpoint: {error}"))
        })?;
    let client = SignalingClient::connect(Arc::new(endpoint), url, ca_pem, None, timeout).await?;
    let value = client
        .call(requests::SERVER_INFO, serde_json::json!({}), None)
        .await?;
    serde_json::from_value(value)
        .map_err(|error| SkeinError::internal(format!("invalid server.info response: {error}")))
}

pub fn resolve_host_addresses(host: &str, port: u16) -> SkeinResult<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let mut addresses: Vec<SocketAddr> = std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
        .map_err(|error| {
            SkeinError::validation(format!("cannot resolve server host `{host}`: {error}"))
        })?
        .collect();
    addresses.sort_by_key(|addr| u8::from(addr.is_ipv6()));
    if addresses.is_empty() {
        return Err(SkeinError::validation(format!(
            "server host `{host}` resolved to no addresses"
        )));
    }
    Ok(addresses)
}

pub struct SignalingClient {
    transport: SignalingTransport,
    endpoint: Arc<quinn::Endpoint>,
    tcp_tls: Arc<rustls::ClientConfig>,
    ca_pem: String,
    identity: Option<(String, String)>,
    host: String,
    addresses: Vec<SocketAddr>,
    timeout: Duration,
}

#[allow(clippy::large_enum_variant)]
enum SignalingTransport {
    Quic(quinn::Connection),
    Tcp(AsyncMutex<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl SignalingClient {
    pub async fn connect(
        endpoint: Arc<quinn::Endpoint>,
        url: &str,
        ca_pem: &str,
        identity: Option<(String, String)>,
        timeout: Duration,
    ) -> SkeinResult<Self> {
        let (scheme, host, port) = parse_endpoint_url("coordination_url", url)?;
        let addresses = resolve_host_addresses(&host, port)?;
        let tls = build_client_tls_config(
            ca_pem,
            identity
                .as_ref()
                .map(|(cert, key)| (cert.as_str(), key.as_str())),
            &[ALPN_AGENT],
        )?;
        let tcp_tls = Arc::new(tls.clone());
        let prefer_tcp = matches!(scheme.as_str(), "https" | "tcp" | "http");
        let mut errors: Vec<String> = Vec::new();
        if prefer_tcp {
            match connect_tcp_any(&addresses, &host, Arc::clone(&tcp_tls), timeout).await {
                Ok(stream) => {
                    return Ok(Self {
                        transport: SignalingTransport::Tcp(AsyncMutex::new(stream)),
                        endpoint,
                        tcp_tls,
                        ca_pem: ca_pem.to_owned(),
                        identity,
                        host,
                        addresses,
                        timeout,
                    });
                }
                Err(error) => errors.push(error.message),
            }
            match connect_quic_any(&endpoint, &addresses, &host, tls, timeout).await {
                Ok(connection) => {
                    return Ok(Self {
                        transport: SignalingTransport::Quic(connection),
                        endpoint,
                        tcp_tls,
                        ca_pem: ca_pem.to_owned(),
                        identity,
                        host,
                        addresses,
                        timeout,
                    });
                }
                Err(error) => errors.push(error.message),
            }
        } else {
            match connect_quic_any(&endpoint, &addresses, &host, tls.clone(), timeout).await {
                Ok(connection) => {
                    return Ok(Self {
                        transport: SignalingTransport::Quic(connection),
                        endpoint,
                        tcp_tls,
                        ca_pem: ca_pem.to_owned(),
                        identity,
                        host,
                        addresses,
                        timeout,
                    });
                }
                Err(error) => errors.push(error.message),
            }
            match connect_tcp_any(&addresses, &host, Arc::clone(&tcp_tls), timeout).await {
                Ok(stream) => {
                    return Ok(Self {
                        transport: SignalingTransport::Tcp(AsyncMutex::new(stream)),
                        endpoint,
                        tcp_tls,
                        ca_pem: ca_pem.to_owned(),
                        identity,
                        host,
                        addresses,
                        timeout,
                    });
                }
                Err(error) => errors.push(error.message),
            }
        }
        Err(SkeinError::unavailable(format!(
            "cannot connect to coordination server {url}: {}",
            errors.join("; ")
        )))
    }

    pub fn is_quic(&self) -> bool {
        matches!(self.transport, SignalingTransport::Quic(_))
    }

    pub fn remote_addr(&self) -> Option<SocketAddr> {
        match &self.transport {
            SignalingTransport::Quic(connection) => Some(connection.remote_address()),
            SignalingTransport::Tcp(_) => self.addresses.first().copied(),
        }
    }

    pub fn endpoint(&self) -> &Arc<quinn::Endpoint> {
        &self.endpoint
    }

    pub async fn call(
        &self,
        kind: &str,
        body: serde_json::Value,
        idempotency_key: Option<&str>,
    ) -> SkeinResult<serde_json::Value> {
        let mut envelope = ProtocolEnvelope::new(kind, body)?;
        if let Some(key) = idempotency_key {
            envelope.idempotency_key = Some(key.to_owned());
        }
        let message_id = envelope.message_id.clone();
        let response: ProtocolResponse = match &self.transport {
            SignalingTransport::Quic(connection) => {
                let (mut send, mut recv) = connection.open_bi().await.map_err(|error| {
                    SkeinError::unavailable(format!("open signaling stream: {error}"))
                })?;
                write_json_frame(&mut send, &envelope).await?;
                let _ = send.finish();
                read_json_frame(&mut recv, MAX_CONTROL_FRAME_BYTES)
                    .await?
                    .ok_or_else(|| {
                        SkeinError::unavailable("coordination server closed signaling stream")
                    })?
            }
            SignalingTransport::Tcp(stream) => {
                let mut guard = stream.lock().await;
                write_json_frame(&mut *guard, &envelope).await?;
                read_json_frame(&mut *guard, MAX_CONTROL_FRAME_BYTES)
                    .await?
                    .ok_or_else(|| {
                        SkeinError::unavailable("coordination server closed signaling connection")
                    })?
            }
        };
        if response.message_id != message_id {
            return Err(SkeinError::internal(
                "signaling response correlation mismatch",
            ));
        }
        response.parse_result()
    }

    pub async fn subscribe_events(
        &self,
        node_id: &NodeId,
        network_id: &NetworkId,
        last_seq: Option<u64>,
    ) -> SkeinResult<mpsc::Receiver<ServerEvent>> {
        let request = EventSubscribeRequest {
            network_id: network_id.clone(),
            node_id: node_id.clone(),
            last_seq,
        };
        let envelope = ProtocolEnvelope::new(requests::EVENTS_SUBSCRIBE, &request)?;
        let message_id = envelope.message_id.clone();
        let (tx, rx) = mpsc::channel(512);

        match &self.transport {
            SignalingTransport::Quic(connection) => {
                let (mut send, mut recv) = connection.open_bi().await.map_err(|error| {
                    SkeinError::unavailable(format!("open event stream: {error}"))
                })?;
                write_json_frame(&mut send, &envelope).await?;
                let response: ProtocolResponse =
                    read_json_frame(&mut recv, MAX_CONTROL_FRAME_BYTES)
                        .await?
                        .ok_or_else(|| {
                            SkeinError::unavailable("coordination server closed event stream")
                        })?;
                if response.message_id != message_id || !response.ok {
                    return Err(response.error.unwrap_or_else(|| {
                        SkeinError::unavailable("event subscription rejected")
                    }));
                }
                tokio::spawn(async move {
                    // Keep the send half alive; dropping it in QUIC resets the
                    // stream and makes the server tear down the subscription.
                    let _send_guard = send;
                    while let Ok(Some(event)) =
                        read_json_frame::<_, ServerEvent>(&mut recv, MAX_CONTROL_FRAME_BYTES).await
                    {
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                });
            }
            SignalingTransport::Tcp(_) => {
                let stream = connect_tcp_any(
                    &self.addresses,
                    &self.host,
                    Arc::clone(&self.tcp_tls),
                    self.timeout,
                )
                .await?;
                let (mut reader, mut writer) = tokio::io::split(stream);
                write_json_frame(&mut writer, &envelope).await?;
                let response: ProtocolResponse =
                    read_json_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await?
                        .ok_or_else(|| {
                            SkeinError::unavailable("coordination server closed event stream")
                        })?;
                if response.message_id != message_id || !response.ok {
                    return Err(response.error.unwrap_or_else(|| {
                        SkeinError::unavailable("event subscription rejected")
                    }));
                }
                tokio::spawn(async move {
                    while let Ok(Some(event)) =
                        read_json_frame::<_, ServerEvent>(&mut reader, MAX_CONTROL_FRAME_BYTES)
                            .await
                    {
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
        Ok(rx)
    }

    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    pub fn identity(&self) -> Option<&(String, String)> {
        self.identity.as_ref()
    }
}

async fn connect_quic_any(
    endpoint: &quinn::Endpoint,
    addresses: &[SocketAddr],
    host: &str,
    tls: rustls::ClientConfig,
    timeout: Duration,
) -> SkeinResult<quinn::Connection> {
    let mut last_error = None;
    for addr in addresses {
        let config = build_quic_client_config(
            tls.clone(),
            Duration::from_secs(30),
            Some(Duration::from_secs(5)),
        )?;
        match connect_quic(endpoint, *addr, host, config, timeout).await {
            Ok(connection) => return Ok(connection),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| SkeinError::unavailable("no QUIC address available")))
}

pub async fn connect_tcp_any(
    addresses: &[SocketAddr],
    host: &str,
    tls: Arc<rustls::ClientConfig>,
    timeout: Duration,
) -> SkeinResult<tokio_rustls::client::TlsStream<TcpStream>> {
    let mut last_error = None;
    for addr in addresses {
        match connect_tls_tcp(*addr, host, Arc::clone(&tls), timeout).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| SkeinError::unavailable("no TCP address available")))
}

/// Performs token-based enrollment over QUIC/TLS (preferred) with TCP/TLS
/// fallback. The node proves possession of its key and binds the request to
/// the token hash, network id, and node name.
#[allow(clippy::too_many_arguments)]
pub async fn enroll_node(
    coordination_url: &str,
    ca_pem: &str,
    identity: &NodeIdentity,
    network_id: &NetworkId,
    node_name: &str,
    capabilities: &[String],
    enrollment_token: &str,
    timeout: Duration,
) -> SkeinResult<RegisterResponse> {
    let (scheme, host, port) = parse_endpoint_url("coordination_url", coordination_url)?;
    let addresses = resolve_host_addresses(&host, port)?;
    let token_hash = skein_network::crypto::hash_token(enrollment_token);
    let csr_pem = identity.build_csr(network_id, "default")?;
    let pop_signature = identity.sign_pop(&token_hash, network_id, node_name)?;
    let request = RegisterRequest {
        enrollment_token: enrollment_token.to_owned(),
        network_id: network_id.clone(),
        node_name: node_name.to_owned(),
        node_id: identity.node_id().clone(),
        public_key: identity.public_key_base64(),
        csr_pem,
        pop_signature,
        capabilities: capabilities.to_vec(),
        protocol_min: AGENT_PROTOCOL_MIN,
        protocol_max: AGENT_PROTOCOL_MAX,
        candidates: Vec::new(),
        listen_port: None,
        agent_version: Some(skein_types::version::VERSION.to_owned()),
    };
    let envelope = ProtocolEnvelope::new(requests::REGISTER, &request)?;
    let message_id = envelope.message_id.clone();
    let tls = build_client_tls_config(ca_pem, None, &[ALPN_AGENT])?;
    let prefer_tcp = matches!(scheme.as_str(), "https" | "tcp" | "http");

    let mut errors: Vec<String> = Vec::new();
    if !prefer_tcp {
        match enroll_over_quic(
            &addresses,
            &host,
            tls.clone(),
            &envelope,
            &message_id,
            timeout,
        )
        .await
        {
            Ok(response) => return Ok(response),
            Err(error)
                if matches!(
                    error.code,
                    skein_types::ErrorCode::AuthFailed
                        | skein_types::ErrorCode::ValidationFailed
                        | skein_types::ErrorCode::Conflict
                        | skein_types::ErrorCode::ProtocolUnsupported
                ) =>
            {
                return Err(error);
            }
            Err(error) => errors.push(error.message),
        }
    }
    match enroll_over_tcp(
        &addresses,
        &host,
        Arc::new(tls.clone()),
        &envelope,
        &message_id,
        timeout,
    )
    .await
    {
        Ok(response) => return Ok(response),
        Err(error)
            if matches!(
                error.code,
                skein_types::ErrorCode::AuthFailed
                    | skein_types::ErrorCode::ValidationFailed
                    | skein_types::ErrorCode::Conflict
                    | skein_types::ErrorCode::ProtocolUnsupported
            ) =>
        {
            return Err(error);
        }
        Err(error) => errors.push(error.message),
    }
    if prefer_tcp
        && let Ok(response) =
            enroll_over_quic(&addresses, &host, tls, &envelope, &message_id, timeout).await
    {
        return Ok(response);
    }
    Err(SkeinError::unavailable(format!(
        "node enrollment transport failed: {}",
        errors.join("; ")
    )))
}

async fn enroll_over_quic(
    addresses: &[SocketAddr],
    host: &str,
    tls: rustls::ClientConfig,
    envelope: &ProtocolEnvelope,
    message_id: &str,
    timeout: Duration,
) -> SkeinResult<RegisterResponse> {
    let endpoint =
        quinn::Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0))).map_err(|error| {
            SkeinError::unavailable(format!("create QUIC client endpoint: {error}"))
        })?;
    let result = async {
        let connection = connect_quic_any(&endpoint, addresses, host, tls, timeout).await?;
        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .map_err(|error| SkeinError::unavailable(format!("open enrollment stream: {error}")))?;
        write_json_frame(&mut send, envelope).await?;
        let _ = send.finish();
        let response: ProtocolResponse = read_json_frame(&mut recv, MAX_CONTROL_FRAME_BYTES)
            .await?
            .ok_or_else(|| {
                SkeinError::unavailable("coordination server closed enrollment stream")
            })?;
        if response.message_id != message_id {
            return Err(SkeinError::internal(
                "enrollment response correlation mismatch",
            ));
        }
        response.parse_result::<RegisterResponse>()
    }
    .await;
    endpoint.close(quinn::VarInt::from_u32(0), b"enrollment complete");
    result
}

async fn enroll_over_tcp(
    addresses: &[SocketAddr],
    host: &str,
    tls: Arc<rustls::ClientConfig>,
    envelope: &ProtocolEnvelope,
    message_id: &str,
    timeout: Duration,
) -> SkeinResult<RegisterResponse> {
    let stream = connect_tcp_any(addresses, host, tls, timeout).await?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    write_json_frame(&mut writer, envelope).await?;
    let response: ProtocolResponse = read_json_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
        .await?
        .ok_or_else(|| {
            SkeinError::unavailable("coordination server closed enrollment connection")
        })?;
    if response.message_id != message_id {
        return Err(SkeinError::internal(
            "enrollment response correlation mismatch",
        ));
    }
    response.parse_result::<RegisterResponse>()
}

/// Builds the valid certificate DNS name used as TLS SNI for peer-to-peer
/// QUIC connections.
pub fn peer_server_name(peer_id: &NodeId) -> String {
    certificate_dns_name(peer_id)
}
