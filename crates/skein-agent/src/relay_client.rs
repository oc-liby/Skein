//! Node-side relay client: connects outbound to the relay (QUIC preferred,
//! TLS/TCP fallback), presents the coordination ticket, and layers an inner
//! mTLS TLS 1.3 session over the relayed byte pipe for end-to-end encryption.

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use skein_network::crypto::{certificate_dns_name, node_id_from_cert_der};
use skein_network::protocol::{
    ALPN_E2E, ALPN_RELAY, MAX_RELAY_REGISTER_BYTES, ProtocolEnvelope, ProtocolResponse,
    RelayRegisterRequest, RelayRegisterResponse, parse_endpoint_url, read_json_frame, requests,
    write_json_frame,
};
use skein_network::transport::{
    build_client_tls_config, build_quic_client_config, build_server_tls_config, connect_quic,
};
use skein_types::{NetworkId, NodeId, RelayAllocation, SkeinError, SkeinResult, TransportProtocol};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::link::HalfStream;
use crate::signaling::{connect_tcp_any, resolve_host_addresses};

#[allow(clippy::large_enum_variant)]
pub enum RelayClientStream {
    Quic(quinn::SendStream, quinn::RecvStream),
    Tcp(tokio_rustls::client::TlsStream<TcpStream>),
}

impl AsyncRead for RelayClientStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayClientStream::Quic(_, recv) => {
                tokio::io::AsyncRead::poll_read(Pin::new(recv), cx, buf)
            }
            RelayClientStream::Tcp(stream) => {
                tokio::io::AsyncRead::poll_read(Pin::new(stream), cx, buf)
            }
        }
    }
}

impl AsyncWrite for RelayClientStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            RelayClientStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_write(Pin::new(send), cx, buf)
            }
            RelayClientStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_write(Pin::new(stream), cx, buf)
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayClientStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_flush(Pin::new(send), cx)
            }
            RelayClientStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_flush(Pin::new(stream), cx)
            }
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayClientStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_shutdown(Pin::new(send), cx)
            }
            RelayClientStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_shutdown(Pin::new(stream), cx)
            }
        }
    }
}

fn resolve_inner_tls_roles(own: &NodeId) -> bool {
    // Deterministic TLS client role avoids simultaneous handshake conflicts.
    let _ = own;
    true
}

#[allow(clippy::too_many_arguments)]
pub async fn connect_relay_and_establish_e2e(
    endpoint: &Arc<quinn::Endpoint>,
    relay_url: &str,
    ca_pem: &str,
    node_cert_pem: &str,
    node_key_pem: &str,
    node_id: &NodeId,
    network_id: &NetworkId,
    allocation: &RelayAllocation,
    timeout: Duration,
) -> SkeinResult<(HalfStream, TransportProtocol)> {
    let (stream, transport) = connect_relay_stream(
        endpoint,
        relay_url,
        ca_pem,
        node_cert_pem,
        node_key_pem,
        node_id,
        network_id,
        allocation,
        timeout,
    )
    .await?;
    let half = establish_e2e_tunnel(
        stream,
        node_id,
        node_cert_pem,
        node_key_pem,
        ca_pem,
        &allocation.peer_node_id,
    )
    .await?;
    Ok((half, transport))
}

#[allow(clippy::too_many_arguments)]
async fn connect_relay_stream(
    endpoint: &Arc<quinn::Endpoint>,
    relay_url: &str,
    ca_pem: &str,
    node_cert_pem: &str,
    node_key_pem: &str,
    node_id: &NodeId,
    network_id: &NetworkId,
    allocation: &RelayAllocation,
    timeout: Duration,
) -> SkeinResult<(RelayClientStream, TransportProtocol)> {
    let (scheme, host, port) = parse_endpoint_url("relay_url", relay_url)?;
    let addresses = resolve_host_addresses(&host, port)?;
    let tls = build_client_tls_config(ca_pem, Some((node_cert_pem, node_key_pem)), &[ALPN_RELAY])?;
    let prefer_tcp = matches!(scheme.as_str(), "https" | "tcp" | "http");
    let mut errors: Vec<String> = Vec::new();

    if !prefer_tcp {
        match connect_quic_relay(endpoint, &addresses, &host, tls.clone(), timeout).await {
            Ok(stream) => {
                return register_stream(
                    stream,
                    host,
                    node_id,
                    network_id,
                    allocation,
                    TransportProtocol::Quic,
                )
                .await;
            }
            Err(error) => errors.push(error.message),
        }
    }
    match connect_tcp_any(&addresses, &host, Arc::new(tls.clone()), timeout).await {
        Ok(stream) => {
            return register_stream(
                RelayClientStream::Tcp(stream),
                host,
                node_id,
                network_id,
                allocation,
                TransportProtocol::Tcp,
            )
            .await;
        }
        Err(error) => errors.push(error.message),
    }
    if prefer_tcp
        && let Ok(stream) = connect_quic_relay(endpoint, &addresses, &host, tls, timeout).await
    {
        return register_stream(
            stream,
            host,
            node_id,
            network_id,
            allocation,
            TransportProtocol::Quic,
        )
        .await;
    }
    Err(SkeinError::unavailable(format!(
        "cannot connect to relay server: {}",
        errors.join("; ")
    )))
}

async fn connect_quic_relay(
    endpoint: &Arc<quinn::Endpoint>,
    addresses: &[SocketAddr],
    host: &str,
    tls: rustls::ClientConfig,
    timeout: Duration,
) -> SkeinResult<RelayClientStream> {
    let mut last_error = None;
    for addr in addresses {
        let config = build_quic_client_config(
            tls.clone(),
            Duration::from_secs(30),
            Some(Duration::from_secs(10)),
        )?;
        match connect_quic(endpoint, *addr, host, config, timeout).await {
            Ok(connection) => {
                let (send, recv) = connection.open_bi().await.map_err(|error| {
                    SkeinError::unavailable(format!("open relay stream: {error}"))
                })?;
                return Ok(RelayClientStream::Quic(send, recv));
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| SkeinError::unavailable("no relay QUIC address worked")))
}

async fn register_stream(
    mut stream: RelayClientStream,
    _host: String,
    node_id: &NodeId,
    network_id: &NetworkId,
    allocation: &RelayAllocation,
    transport: TransportProtocol,
) -> SkeinResult<(RelayClientStream, TransportProtocol)> {
    let request = RelayRegisterRequest {
        ticket: allocation.ticket.clone(),
        node_id: node_id.clone(),
        network_id: network_id.clone(),
        relay_session_id: allocation.relay_session_id.clone(),
        peer_node_id: allocation.peer_node_id.clone(),
    };
    let envelope = ProtocolEnvelope::new(requests::RELAY_REGISTER, &request)?;
    let message_id = envelope.message_id.clone();
    write_json_frame(&mut stream, &envelope).await?;
    let response: ProtocolResponse = read_json_frame(&mut stream, MAX_RELAY_REGISTER_BYTES)
        .await?
        .ok_or_else(|| SkeinError::unavailable("relay server closed registration stream"))?;
    if response.message_id != message_id {
        return Err(SkeinError::internal("relay registration response mismatch"));
    }
    let registered: RelayRegisterResponse = response.parse_result()?;
    if !registered.accepted
        || registered.relay_session_id != allocation.relay_session_id
        || registered.peer_node_id != allocation.peer_node_id
    {
        return Err(SkeinError::new(
            skein_types::ErrorCode::AuthFailed,
            "relay registration was not accepted",
        ));
    }
    Ok((stream, transport))
}

pub async fn establish_e2e_tunnel(
    stream: RelayClientStream,
    own_node: &NodeId,
    node_cert_pem: &str,
    node_key_pem: &str,
    ca_pem: &str,
    peer_node: &NodeId,
) -> SkeinResult<HalfStream> {
    let own_is_initiator = own_node < peer_node;
    if own_is_initiator {
        let tls =
            build_client_tls_config(ca_pem, Some((node_cert_pem, node_key_pem)), &[ALPN_E2E])?;
        let connector = TlsConnector::from(Arc::new(tls));
        let server_name = rustls::pki_types::ServerName::try_from(certificate_dns_name(peer_node))
            .map_err(|error| {
                SkeinError::validation(format!("invalid peer server name: {error}"))
            })?;
        let tls_stream = connector
            .connect(server_name, stream)
            .await
            .map_err(|error| {
                SkeinError::unavailable(format!("relay inner TLS handshake failed: {error}"))
            })?;
        let certs = tls_stream.get_ref().1.peer_certificates().ok_or_else(|| {
            SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay peer did not present a node certificate",
            )
        })?;
        let first = certs.first().ok_or_else(|| {
            SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay peer certificate chain is empty",
            )
        })?;
        let remote_node = node_id_from_cert_der(first.as_ref())?;
        if &remote_node != peer_node {
            return Err(SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay inner TLS peer identity mismatch",
            ));
        }
        let (reader, writer) = tokio::io::split(tls_stream);
        Ok(HalfStream {
            reader: Box::new(reader),
            writer: Box::new(writer),
        })
    } else {
        let tls = build_server_tls_config(
            node_cert_pem,
            node_key_pem,
            Some(ca_pem),
            &[ALPN_E2E],
            false,
        )?;
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let tls_stream = acceptor.accept(stream).await.map_err(|error| {
            SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                format!("relay inner TLS accept failed: {error}"),
            )
        })?;
        let certs = tls_stream.get_ref().1.peer_certificates().ok_or_else(|| {
            SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay peer did not present a node certificate",
            )
        })?;
        let first = certs.first().ok_or_else(|| {
            SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay peer certificate chain is empty",
            )
        })?;
        let remote_node = node_id_from_cert_der(first.as_ref())?;
        if &remote_node != peer_node {
            return Err(SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "relay inner TLS peer identity mismatch",
            ));
        }
        let (reader, writer) = tokio::io::split(tls_stream);
        Ok(HalfStream {
            reader: Box::new(reader),
            writer: Box::new(writer),
        })
    }
}

#[allow(dead_code)]
fn _role_helper(own: &NodeId) -> bool {
    resolve_inner_tls_roles(own)
}
