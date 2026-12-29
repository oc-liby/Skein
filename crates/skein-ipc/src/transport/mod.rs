//! Local IPC transports with one shared async surface.
//!
//! Unix domain sockets and Windows named pipes remain the default local
//! transport. A loopback-only TCP transport is available for Windows GUI
//! clients connecting to a Linux daemon running inside WSL.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};

use skein_types::{ErrorCode, SkeinError, SkeinResult};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

use crate::paths::Endpoint;

pub const LOOPBACK_TCP_PEER: &str = "tcp:loopback";

pub struct LocalStream {
    inner: StreamInner,
}

enum StreamInner {
    Platform(platform::PlatformStream),
    Tcp(TcpStream),
}

pub struct LocalListener {
    inner: ListenerInner,
}

enum ListenerInner {
    Platform(platform::PlatformListener),
    Tcp {
        listener: TcpListener,
        address: SocketAddr,
    },
}

/// Kernel-reported identity of the IPC peer where the platform exposes it.
/// Unix checks the peer UID; Windows named pipes rely on the per-user pipe and
/// the mutual HMAC token handshake. Loopback TCP is restricted to 127.0.0.1
/// and also authenticates with the per-data-directory HMAC token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    pub description: String,
}

pub fn current_effective_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        Some(unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub fn ensure_peer_allowed(peer: &PeerIdentity) -> SkeinResult<()> {
    if peer.description == LOOPBACK_TCP_PEER {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let daemon_uid = current_effective_uid().ok_or_else(|| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "cannot determine daemon effective UID",
            )
        })?;
        let peer_uid = peer.uid.ok_or_else(|| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "IPC peer credentials are unavailable; refusing connection",
            )
        })?;
        if peer_uid != daemon_uid {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!("IPC peer uid {peer_uid} does not match daemon uid {daemon_uid}"),
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = peer;
    }
    Ok(())
}

impl LocalListener {
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match &self.inner {
            ListenerInner::Tcp { address, .. } => Some(*address),
            ListenerInner::Platform(_) => None,
        }
    }

    pub async fn bind(endpoint: &Endpoint) -> SkeinResult<Self> {
        match endpoint {
            Endpoint::Tcp(address) => {
                validate_loopback_tcp(*address)?;
                let listener = TcpListener::bind(address).await.map_err(|error| {
                    if error.kind() == io::ErrorKind::AddrInUse {
                        SkeinError::new(
                            ErrorCode::Conflict,
                            format!(
                                "IPC TCP endpoint {} is already in use; another Skein daemon may be running",
                                endpoint.display()
                            ),
                        )
                    } else {
                        SkeinError::internal(format!(
                            "cannot bind IPC TCP endpoint {}: {error}",
                            endpoint.display()
                        ))
                    }
                })?;
                let address = listener.local_addr().map_err(|error| {
                    SkeinError::internal(format!(
                        "cannot inspect IPC TCP listener address: {error}"
                    ))
                })?;
                Ok(Self {
                    inner: ListenerInner::Tcp { listener, address },
                })
            }
            _ => Ok(Self {
                inner: ListenerInner::Platform(platform::PlatformListener::bind(endpoint).await?),
            }),
        }
    }

    pub async fn accept(&self) -> SkeinResult<(LocalStream, PeerIdentity)> {
        match &self.inner {
            ListenerInner::Platform(listener) => {
                let (stream, identity) = listener.accept().await?;
                Ok((
                    LocalStream {
                        inner: StreamInner::Platform(stream),
                    },
                    identity,
                ))
            }
            ListenerInner::Tcp { listener, address } => {
                let (stream, peer_address) = listener.accept().await.map_err(|error| {
                    SkeinError::unavailable(format!("IPC TCP accept failed: {error}"))
                        .with_retryable(true)
                })?;
                if !peer_address.ip().is_loopback() {
                    return Err(SkeinError::new(
                        ErrorCode::AuthFailed,
                        format!(
                            "refusing non-loopback IPC TCP peer {peer_address} on {}",
                            address
                        ),
                    ));
                }
                if !address.ip().is_loopback() {
                    return Err(SkeinError::new(
                        ErrorCode::AuthFailed,
                        "IPC TCP listener is not bound to loopback",
                    ));
                }
                stream.set_nodelay(true).map_err(|error| {
                    SkeinError::internal(format!("cannot configure IPC TCP stream: {error}"))
                })?;
                Ok((
                    LocalStream {
                        inner: StreamInner::Tcp(stream),
                    },
                    PeerIdentity {
                        uid: None,
                        pid: None,
                        description: LOOPBACK_TCP_PEER.to_owned(),
                    },
                ))
            }
        }
    }
}

impl LocalStream {
    pub async fn connect(endpoint: &Endpoint) -> SkeinResult<Self> {
        match endpoint {
            Endpoint::Tcp(address) => {
                validate_loopback_tcp(*address)?;
                let stream = TcpStream::connect(address).await.map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot connect to Skein daemon at {}: {error}",
                        endpoint.display()
                    ))
                    .with_retryable(true)
                })?;
                stream.set_nodelay(true).map_err(|error| {
                    SkeinError::internal(format!("cannot configure IPC TCP stream: {error}"))
                })?;
                Ok(Self {
                    inner: StreamInner::Tcp(stream),
                })
            }
            _ => Ok(Self {
                inner: StreamInner::Platform(platform::PlatformStream::connect(endpoint).await?),
            }),
        }
    }
}

impl AsyncRead for LocalStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            StreamInner::Platform(inner) => Pin::new(inner).poll_read(cx, buf),
            StreamInner::Tcp(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for LocalStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            StreamInner::Platform(inner) => Pin::new(inner).poll_write(cx, buf),
            StreamInner::Tcp(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            StreamInner::Platform(inner) => Pin::new(inner).poll_flush(cx),
            StreamInner::Tcp(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            StreamInner::Platform(inner) => Pin::new(inner).poll_shutdown(cx),
            StreamInner::Tcp(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

pub fn prepare_endpoint(endpoint: &Endpoint) -> SkeinResult<()> {
    match endpoint {
        Endpoint::Tcp(address) => validate_loopback_tcp(*address),
        _ => platform::prepare_endpoint(endpoint),
    }
}

fn validate_loopback_tcp(address: SocketAddr) -> SkeinResult<()> {
    if address.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(SkeinError::validation(format!(
            "loopback TCP IPC endpoint must bind to 127.0.0.1, got {address}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InstanceInfo, IpcClient, server_handshake};
    use skein_types::version::{IPC_PROTOCOL_MAX, IPC_PROTOCOL_MIN, PRODUCT_NAME, VERSION};

    fn server_info() -> InstanceInfo {
        InstanceInfo {
            product: PRODUCT_NAME.to_owned(),
            version: VERSION.to_owned(),
            protocol_min: IPC_PROTOCOL_MIN,
            protocol_max: IPC_PROTOCOL_MAX,
        }
    }

    #[tokio::test]
    async fn loopback_tcp_runs_mutual_hmac_handshake() {
        let listener = LocalListener::bind(&Endpoint::Tcp("127.0.0.1:0".parse().unwrap()))
            .await
            .expect("bind loopback listener");
        let address = listener.local_addr().expect("tcp local address");
        let token = vec![7_u8; 32];
        let server_token = token.clone();
        let server = tokio::spawn(async move {
            let (mut stream, peer) = listener.accept().await.expect("accept TCP IPC");
            assert_eq!(peer.description, LOOPBACK_TCP_PEER);
            ensure_peer_allowed(&peer).expect("loopback peer is allowed");
            server_handshake(&mut stream, &server_token, server_info()).await
        });

        let client = IpcClient::connect_with_token(&Endpoint::Tcp(address), &token, "tcp-ipc-test")
            .await
            .expect("client handshake");
        assert_eq!(client.server_info().server_version, VERSION);
        let server = server.await.unwrap().expect("server handshake");
        assert_eq!(server.client_name, "tcp-ipc-test");
    }

    #[tokio::test]
    async fn loopback_tcp_rejects_wrong_token() {
        let listener = LocalListener::bind(&Endpoint::Tcp("127.0.0.1:0".parse().unwrap()))
            .await
            .expect("bind loopback listener");
        let address = listener.local_addr().expect("tcp local address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept TCP IPC");
            server_handshake(&mut stream, &[1_u8; 32], server_info()).await
        });
        let error = match IpcClient::connect_with_token(
            &Endpoint::Tcp(address),
            &[2_u8; 32],
            "wrong-token",
        )
        .await
        {
            Ok(_) => panic!("wrong token must fail"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::AuthFailed);
        let server_error = server.await.unwrap().expect_err("server must reject");
        assert_eq!(server_error.code, ErrorCode::AuthFailed);
    }

    #[test]
    fn tcp_transport_refuses_non_loopback_bind_addresses() {
        let endpoint = Endpoint::Tcp("0.0.0.0:43127".parse().unwrap());
        let error = validate_loopback_tcp(endpoint.as_tcp().unwrap()).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
    }
}
