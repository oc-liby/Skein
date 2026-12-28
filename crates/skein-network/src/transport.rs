//! TLS 1.3 and QUIC transport construction shared by every network role.
//!
//! The same certificates and ALPN policy are used for QUIC/UDP (preferred) and
//! TLS-over-TCP fallback so signatures, peer identity checks, and revocation
//! behavior remain identical on both transports.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, ServerConfig,
    SignatureScheme,
};
use skein_types::{ErrorCode, NodeId, SkeinError, SkeinResult};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::crypto::{node_id_from_cert_der, parse_certificates_pem, parse_private_key_pem};

#[allow(deprecated)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn build_root_store(ca_pem: &str) -> SkeinResult<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for cert in parse_certificates_pem(ca_pem)? {
        roots
            .add(CertificateDer::from(cert))
            .map_err(|error| SkeinError::validation(format!("invalid CA certificate: {error}")))?;
    }
    Ok(roots)
}

fn load_cert_chain(cert_pem: &str) -> SkeinResult<Vec<CertificateDer<'static>>> {
    Ok(parse_certificates_pem(cert_pem)?
        .into_iter()
        .map(CertificateDer::from)
        .collect())
}

fn load_private_key(key_pem: &str) -> SkeinResult<PrivateKeyDer<'static>> {
    let der = parse_private_key_pem(key_pem)?;
    Ok(PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(der),
    ))
}

/// Builds a TLS 1.3 server configuration. When `client_ca_pem` is present,
/// `allow_unauthenticated` controls whether anonymous clients may connect
/// (used by the coordination listener so enrollment can present a token
/// before a node certificate exists). All non-enrollment RPCs still require
/// an authenticated mTLS peer certificate at the application layer.
pub fn build_server_tls_config(
    cert_pem: &str,
    key_pem: &str,
    client_ca_pem: Option<&str>,
    alpn: &[&[u8]],
    allow_unauthenticated: bool,
) -> SkeinResult<ServerConfig> {
    let provider = crypto_provider();
    let verifier = match client_ca_pem {
        Some(ca_pem) => {
            let roots = build_root_store(ca_pem)?;
            let builder =
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone());
            let builder = if allow_unauthenticated {
                builder.allow_unauthenticated()
            } else {
                builder
            };
            builder
                .build()
                .map_err(|error| SkeinError::validation(format!("invalid client CA: {error}")))?
        }
        None => WebPkiClientVerifier::no_client_auth(),
    };
    let certs = load_cert_chain(cert_pem)?;
    let key = load_private_key(key_pem)?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| SkeinError::internal(format!("configure TLS 1.3 server: {error}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|error| SkeinError::validation(format!("invalid server certificate: {error}")))?;
    config.alpn_protocols = alpn.iter().map(|value| value.to_vec()).collect();
    Ok(config)
}

#[derive(Debug)]
struct LocalNameCompatServerVerifier {
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for LocalNameCompatServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(primary_error) => {
                let Some(alternate) = alternate_local_server_name(server_name) else {
                    return Err(primary_error);
                };
                self.inner
                    .verify_server_cert(end_entity, intermediates, &alternate, ocsp_response, now)
                    .map_err(|_| primary_error)
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn alternate_local_server_name(server_name: &ServerName<'_>) -> Option<ServerName<'static>> {
    let ServerName::DnsName(name) = server_name else {
        return None;
    };
    let text = name.as_ref();
    let alias = match text {
        "skein.local" => "vela.local".to_owned(),
        "vela.local" => "skein.local".to_owned(),
        _ => {
            let (prefix, target_suffix) = if let Some(prefix) = text.strip_suffix(".skein.local") {
                (prefix, "vela.local")
            } else if let Some(prefix) = text.strip_suffix(".vela.local") {
                (prefix, "skein.local")
            } else {
                return None;
            };
            if prefix.is_empty() {
                return None;
            }
            format!("{prefix}.{target_suffix}")
        }
    };
    ServerName::try_from(alias).ok()
}

pub fn build_client_tls_config(
    ca_pem: &str,
    identity: Option<(&str, &str)>,
    alpn: &[&[u8]],
) -> SkeinResult<ClientConfig> {
    let provider = crypto_provider();
    let roots = build_root_store(ca_pem)?;
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|error| SkeinError::validation(format!("invalid CA certificate: {error}")))?;
    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| SkeinError::internal(format!("configure TLS 1.3 client: {error}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(LocalNameCompatServerVerifier {
            inner: verifier,
        }));
    let mut config = match identity {
        Some((cert_pem, key_pem)) => {
            let certs = load_cert_chain(cert_pem)?;
            let key = load_private_key(key_pem)?;
            builder.with_client_auth_cert(certs, key).map_err(|error| {
                SkeinError::validation(format!("invalid client certificate: {error}"))
            })?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = alpn.iter().map(|value| value.to_vec()).collect();
    Ok(config)
}

fn build_transport_config(
    max_idle_timeout: Duration,
    keep_alive_interval: Option<Duration>,
) -> SkeinResult<Arc<quinn::TransportConfig>> {
    let mut transport = quinn::TransportConfig::default();
    let idle = quinn::IdleTimeout::try_from(max_idle_timeout)
        .map_err(|error| SkeinError::validation(format!("invalid QUIC idle timeout: {error}")))?;
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(keep_alive_interval);
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(128));
    transport.max_concurrent_uni_streams(quinn::VarInt::from_u32(64));
    Ok(Arc::new(transport))
}

pub fn build_quic_server_config(
    tls: ServerConfig,
    max_idle_timeout: Duration,
    keep_alive_interval: Option<Duration>,
) -> SkeinResult<quinn::ServerConfig> {
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .map_err(|error| SkeinError::internal(format!("QUIC server TLS config: {error}")))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(build_transport_config(
        max_idle_timeout,
        keep_alive_interval,
    )?);
    // Keep QUIC active path migration enabled so a peer can follow NAT
    // rebinding or an interface switch without tearing down the E2E stream.
    config.migration(true);
    Ok(config)
}

pub fn build_quic_client_config(
    tls: ClientConfig,
    max_idle_timeout: Duration,
    keep_alive_interval: Option<Duration>,
) -> SkeinResult<quinn::ClientConfig> {
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|error| SkeinError::internal(format!("QUIC client TLS config: {error}")))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(build_transport_config(
        max_idle_timeout,
        keep_alive_interval,
    )?);
    Ok(config)
}

pub async fn connect_quic(
    endpoint: &quinn::Endpoint,
    addr: SocketAddr,
    server_name: &str,
    client_config: quinn::ClientConfig,
    timeout: Duration,
) -> SkeinResult<quinn::Connection> {
    let connecting = endpoint
        .connect_with(client_config, addr, server_name)
        .map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot initiate QUIC connection to {addr}: {error}"
            ))
            .with_retryable(true)
        })?;
    match tokio::time::timeout(timeout, connecting).await {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(error)) => Err(SkeinError::unavailable(format!(
            "QUIC connection to {addr} failed: {error}"
        ))
        .with_retryable(true)),
        Err(_) => Err(SkeinError::new(
            ErrorCode::Timeout,
            format!(
                "QUIC connection to {addr} timed out after {} ms",
                timeout.as_millis()
            ),
        )),
    }
}

pub async fn connect_tls_tcp(
    addr: SocketAddr,
    server_name: &str,
    tls: Arc<ClientConfig>,
    timeout: Duration,
) -> SkeinResult<tokio_rustls::client::TlsStream<TcpStream>> {
    let name = ServerName::try_from(server_name.to_owned())
        .map_err(|error| SkeinError::validation(format!("invalid TLS server name: {error}")))?;
    let connector = TlsConnector::from(tls);
    let future = async move {
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|error| SkeinError::unavailable(format!("TCP connect to {addr}: {error}")))?;
        let _ = stream.set_nodelay(true);
        connector
            .connect(name, stream)
            .await
            .map_err(|error| SkeinError::unavailable(format!("TLS handshake with {addr}: {error}")))
    };
    match tokio::time::timeout(timeout, future).await {
        Ok(result) => result.map_err(|error| error.with_retryable(true)),
        Err(_) => Err(SkeinError::new(
            ErrorCode::Timeout,
            format!("TLS/TCP connection to {addr} timed out"),
        )),
    }
}

pub async fn accept_tls_tcp(
    listener: &TcpListener,
    acceptor: TlsAcceptor,
) -> SkeinResult<tokio_rustls::server::TlsStream<TcpStream>> {
    let (stream, _) = listener
        .accept()
        .await
        .map_err(|error| SkeinError::unavailable(format!("TCP accept: {error}")))?;
    let _ = stream.set_nodelay(true);
    acceptor
        .accept(stream)
        .await
        .map_err(|error| SkeinError::new(ErrorCode::AuthFailed, format!("TLS accept: {error}")))
}

pub fn certificate_from_peer_identity(
    identity: Option<Box<dyn std::any::Any>>,
) -> SkeinResult<Vec<u8>> {
    let identity = identity.ok_or_else(|| {
        SkeinError::new(
            ErrorCode::AuthFailed,
            "peer did not present a client certificate",
        )
    })?;
    let certs = identity
        .downcast::<Vec<CertificateDer<'static>>>()
        .map_err(|_| SkeinError::new(ErrorCode::AuthFailed, "unexpected peer identity type"))?;
    certs
        .first()
        .map(|cert| cert.as_ref().to_vec())
        .ok_or_else(|| SkeinError::new(ErrorCode::AuthFailed, "peer certificate chain is empty"))
}

pub fn node_id_from_peer_certs(certs: Option<&[CertificateDer<'static>]>) -> SkeinResult<NodeId> {
    let cert = certs.and_then(|chain| chain.first()).ok_or_else(|| {
        SkeinError::new(
            ErrorCode::AuthFailed,
            "peer did not present a client certificate",
        )
    })?;
    node_id_from_cert_der(cert.as_ref())
}

pub fn node_id_from_quic_connection(connection: &quinn::Connection) -> SkeinResult<NodeId> {
    let cert = certificate_from_peer_identity(connection.peer_identity())?;
    node_id_from_cert_der(&cert)
}

pub fn is_rate_limited(error: &SkeinError) -> bool {
    error.code == ErrorCode::RateLimited
}

pub fn is_auth_failed(error: &SkeinError) -> bool {
    matches!(
        error.code,
        ErrorCode::AuthFailed | ErrorCode::Unauthorized | ErrorCode::PermissionDenied
    )
}

pub fn tls_acceptor(config: Arc<ServerConfig>) -> TlsAcceptor {
    TlsAcceptor::from(config)
}

pub fn tls_connector(config: Arc<ClientConfig>) -> TlsConnector {
    TlsConnector::from(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{
        CertificateAuthority, NodeIdentity, certificate_dns_name, legacy_certificate_dns_name,
    };
    use crate::udp_mux::UdpMuxSocket;
    use skein_types::NetworkId;

    async fn complete_tls_handshake(
        server_config: ServerConfig,
        client_config: Arc<ClientConfig>,
        server_name: &str,
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_config));
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            acceptor.accept(stream).await.unwrap()
        });
        let client = connect_tls_tcp(addr, server_name, client_config, Duration::from_secs(5))
            .await
            .unwrap();
        let _server_stream = server.await.unwrap();
        client
    }

    #[test]
    fn builds_tls_and_quic_configs_from_issued_certificates() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let server = ca
            .issue_server_certificate(
                &["localhost".to_owned()],
                &["127.0.0.1".parse().unwrap()],
                7,
            )
            .unwrap();
        let server_tls = build_server_tls_config(
            &server.cert_pem,
            server.key_pem.as_deref().unwrap(),
            Some(ca.cert_pem()),
            &[b"vela-agent/1"],
            true,
        )
        .unwrap();
        build_quic_server_config(server_tls, Duration::from_secs(10), None).unwrap();

        let client_tls = build_client_tls_config(ca.cert_pem(), None, &[b"vela-agent/1"]).unwrap();
        build_quic_client_config(client_tls, Duration::from_secs(10), None).unwrap();
    }

    #[tokio::test]
    async fn new_client_accepts_legacy_vela_local_node_certificate() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let csr = identity.build_csr(&NetworkId::new(), "tenant-a").unwrap();
        let legacy_issued = ca
            .issue_node_certificate_with_dns_names(
                &csr,
                identity.node_id(),
                "tenant-a",
                Duration::from_secs(3600),
                &[legacy_certificate_dns_name(identity.node_id())],
            )
            .unwrap();
        let server_config = build_server_tls_config(
            &legacy_issued.cert_pem,
            identity.key_pem(),
            Some(ca.cert_pem()),
            &[b"test/1"],
            true,
        )
        .unwrap();
        let client_config =
            Arc::new(build_client_tls_config(ca.cert_pem(), None, &[b"test/1"]).unwrap());
        let stream = complete_tls_handshake(
            server_config,
            client_config,
            &certificate_dns_name(identity.node_id()),
        )
        .await;
        let certs = stream.get_ref().1.peer_certificates().unwrap();
        assert_eq!(
            node_id_from_cert_der(certs[0].as_ref()).unwrap(),
            *identity.node_id()
        );
    }

    #[tokio::test]
    async fn old_vela_local_name_accepts_new_dual_san_node_certificate() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let csr = identity.build_csr(&NetworkId::new(), "tenant-a").unwrap();
        let issued = ca
            .issue_node_certificate(
                &csr,
                identity.node_id(),
                "tenant-a",
                Duration::from_secs(3600),
            )
            .unwrap();
        let server_config = build_server_tls_config(
            &issued.cert_pem,
            identity.key_pem(),
            Some(ca.cert_pem()),
            &[b"test/1"],
            true,
        )
        .unwrap();
        let roots = build_root_store(ca.cert_pem()).unwrap();
        let mut old_client = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        old_client.alpn_protocols = vec![b"test/1".to_vec()];
        let stream = complete_tls_handshake(
            server_config,
            Arc::new(old_client),
            &legacy_certificate_dns_name(identity.node_id()),
        )
        .await;
        let certs = stream.get_ref().1.peer_certificates().unwrap();
        assert_eq!(
            node_id_from_cert_der(certs[0].as_ref()).unwrap(),
            *identity.node_id()
        );
    }

    #[tokio::test]
    async fn new_client_accepts_legacy_vela_local_server_certificate() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let legacy_server = ca
            .issue_server_certificate_with_dns_names(&["vela.local".to_owned()], &[], 7)
            .unwrap();
        let server_config = build_server_tls_config(
            &legacy_server.cert_pem,
            legacy_server.key_pem.as_deref().unwrap(),
            Some(ca.cert_pem()),
            &[b"test/1"],
            true,
        )
        .unwrap();
        let client_config =
            Arc::new(build_client_tls_config(ca.cert_pem(), None, &[b"test/1"]).unwrap());
        let _stream = complete_tls_handshake(server_config, client_config, "skein.local").await;
    }

    #[tokio::test]
    async fn old_vela_local_name_accepts_new_dual_san_server_certificate() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let server = ca
            .issue_server_certificate(&["skein.local".to_owned()], &[], 7)
            .unwrap();
        let server_config = build_server_tls_config(
            &server.cert_pem,
            server.key_pem.as_deref().unwrap(),
            Some(ca.cert_pem()),
            &[b"test/1"],
            true,
        )
        .unwrap();
        let roots = build_root_store(ca.cert_pem()).unwrap();
        let mut old_client = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        old_client.alpn_protocols = vec![b"test/1".to_vec()];
        let _stream =
            complete_tls_handshake(server_config, Arc::new(old_client), "vela.local").await;
    }

    #[tokio::test]
    async fn quic_connection_survives_udp_socket_rebind() {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let server = ca
            .issue_server_certificate(
                &["localhost".to_owned()],
                &["127.0.0.1".parse().unwrap()],
                7,
            )
            .unwrap();
        let server_tls = build_server_tls_config(
            &server.cert_pem,
            server.key_pem.as_deref().unwrap(),
            Some(ca.cert_pem()),
            &[b"skein-test/1"],
            true,
        )
        .unwrap();
        let server_config =
            build_quic_server_config(server_tls, Duration::from_secs(10), None).unwrap();
        let server_endpoint =
            quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let server_addr = server_endpoint.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let incoming = server_endpoint.accept().await.unwrap();
            let connection = incoming.await.unwrap();
            let first_remote = connection.remote_address();
            let (mut send_first, mut recv_first) = connection.accept_bi().await.unwrap();
            let mut first = [0_u8; 3];
            recv_first.read_exact(&mut first).await.unwrap();
            assert_eq!(&first, b"one");
            let _ = send_first.finish();
            let (_send_second, mut recv_second) = connection.accept_bi().await.unwrap();
            let mut second = [0_u8; 3];
            recv_second.read_exact(&mut second).await.unwrap();
            assert_eq!(&second, b"two");
            (first_remote, connection.remote_address())
        });

        let client_tls = build_client_tls_config(ca.cert_pem(), None, &[b"skein-test/1"]).unwrap();
        let client_config =
            build_quic_client_config(client_tls, Duration::from_secs(10), None).unwrap();
        let (mux, _events) = UdpMuxSocket::bind("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let client_endpoint = Arc::new(
            quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                None,
                mux,
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap(),
        );
        let connection = connect_quic(
            &client_endpoint,
            server_addr,
            "localhost",
            client_config,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let (mut first_send, _first_recv) = connection.open_bi().await.unwrap();
        first_send.write_all(b"one").await.unwrap();
        first_send.finish().unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let (rebound_mux, _rebound_events) = UdpMuxSocket::bind("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let rebound_addr = rebound_mux.local_addr().unwrap();
        client_endpoint.rebind_abstract(rebound_mux).unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let (mut second_send, _second_recv) = connection.open_bi().await.unwrap();
        second_send.write_all(b"two").await.unwrap();
        second_send.finish().unwrap();

        let (first_remote, migrated_remote) =
            tokio::time::timeout(Duration::from_secs(5), server_task)
                .await
                .unwrap()
                .unwrap();
        assert_ne!(first_remote, migrated_remote);
        assert_eq!(migrated_remote.port(), rebound_addr.port());
    }
}
