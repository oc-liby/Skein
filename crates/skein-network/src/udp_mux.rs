//! UDP socket multiplexer that lets QUIC and hole-punch probes share one
//! local port. Hole-punch traffic uses a distinct ASCII prefix and never
//! reaches Quinn; all other datagrams are delivered unchanged.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use skein_types::NodeId;
use tokio::io::Interest;
use tokio::sync::mpsc;

// UDP hole-punch framing is wire protocol and remains compatible with existing peers.
const PUNCH_PREFIX: &[u8] = b"VELA-PUNCH/1 ";
const PONG_PREFIX: &[u8] = b"VELA-PONG/1 ";
const BIND_PREFIX: &[u8] = b"VELA-BIND/1 ";
const BOUND_PREFIX: &[u8] = b"VELA-BOUND/1 ";
const MAX_NONCE_LEN: usize = 64;

#[derive(Debug, Clone)]
pub enum PunchEvent {
    Request { from: SocketAddr, nonce: String },
    Response { from: SocketAddr, nonce: String },
    BindingRequest { from: SocketAddr, nonce: String },
    BindingObserved { observed: SocketAddr, nonce: String },
}

#[derive(Debug)]
pub struct UdpMuxSocket {
    io: tokio::net::UdpSocket,
    events: mpsc::UnboundedSender<PunchEvent>,
}

impl UdpMuxSocket {
    pub async fn bind(
        addr: SocketAddr,
    ) -> io::Result<(Arc<Self>, mpsc::UnboundedReceiver<PunchEvent>)> {
        let io = tokio::net::UdpSocket::bind(addr).await?;
        let (events, receiver) = mpsc::unbounded_channel();
        Ok((Arc::new(Self { io, events }), receiver))
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }

    pub async fn send_punch(
        &self,
        target: SocketAddr,
        from_node: &NodeId,
        nonce: &str,
    ) -> io::Result<usize> {
        let packet = format!(
            "{} {} {}\n",
            String::from_utf8_lossy(PUNCH_PREFIX),
            from_node,
            nonce
        );
        self.io.send_to(packet.as_bytes(), target).await
    }

    pub async fn send_pong(&self, target: SocketAddr, nonce: &str) -> io::Result<usize> {
        let packet = format!("{} {}\n", String::from_utf8_lossy(PONG_PREFIX), nonce);
        self.io.send_to(packet.as_bytes(), target).await
    }

    /// Sends a STUN-like binding probe. The receiver replies with the source
    /// address it observed (`SKEIN-BOUND/1 <observed-addr> <nonce>`), which lets
    /// nodes compare mappings across independent observation points.
    pub async fn send_bind(&self, target: SocketAddr, nonce: &str) -> io::Result<usize> {
        let packet = format!("{} {}\n", String::from_utf8_lossy(BIND_PREFIX), nonce);
        self.io.send_to(packet.as_bytes(), target).await
    }
}

fn parse_punch(body: &[u8]) -> Option<(String, String)> {
    let text = std::str::from_utf8(body).ok()?.trim();
    let mut parts = text.split_whitespace();
    let from = parts.next()?.to_owned();
    let nonce = parts.next()?.to_owned();
    Some((from, nonce))
}

fn parse_pong(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    Some(text.split_whitespace().next()?.to_owned())
}

fn valid_nonce(nonce: &str) -> bool {
    nonce.len() >= 8
        && nonce.len() <= MAX_NONCE_LEN
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn parse_bind(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    let nonce = text.split_whitespace().next()?.to_owned();
    valid_nonce(&nonce).then_some(nonce)
}

fn parse_bound(body: &[u8]) -> Option<(SocketAddr, String)> {
    let text = std::str::from_utf8(body).ok()?.trim();
    let mut parts = text.split_whitespace();
    let observed = parts.next()?.parse::<SocketAddr>().ok()?;
    let nonce = parts.next()?.to_owned();
    valid_nonce(&nonce).then_some((observed, nonce))
}

impl AsyncUdpSocket for UdpMuxSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(MuxPoller { socket: self })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        match self.io.try_send_to(transmit.contents, transmit.destination) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(error),
            Err(error) => {
                // Like quinn-udp, non-fatal UDP send errors (for example
                // ICMP port unreachable) must not tear down the endpoint.
                tracing::debug!(%error, destination = %transmit.destination, "UDP send failed");
                Ok(())
            }
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            std::task::ready!(self.io.poll_recv_ready(cx))?;
            let buffer = &mut bufs[0];
            match self
                .io
                .try_io(Interest::READABLE, || self.io.try_recv_from(buffer))
            {
                Ok((len, source)) => {
                    let received = &buffer[..len];
                    if received.starts_with(PUNCH_PREFIX) {
                        if let Some((_from, nonce)) = parse_punch(&received[PUNCH_PREFIX.len()..]) {
                            let _ = self.io.try_send_to(
                                format!("{} {}\n", String::from_utf8_lossy(PONG_PREFIX), nonce)
                                    .as_bytes(),
                                source,
                            );
                            let _ = self.events.send(PunchEvent::Request {
                                from: source,
                                nonce,
                            });
                        }
                        continue;
                    }
                    if received.starts_with(PONG_PREFIX) {
                        if let Some(nonce) = parse_pong(&received[PONG_PREFIX.len()..]) {
                            let _ = self.events.send(PunchEvent::Response {
                                from: source,
                                nonce,
                            });
                        }
                        continue;
                    }
                    if received.starts_with(BIND_PREFIX) {
                        if let Some(nonce) = parse_bind(&received[BIND_PREFIX.len()..]) {
                            let response = format!(
                                "{} {} {}\n",
                                String::from_utf8_lossy(BOUND_PREFIX),
                                source,
                                nonce
                            );
                            let _ = self.io.try_send_to(response.as_bytes(), source);
                            let _ = self.events.send(PunchEvent::BindingRequest {
                                from: source,
                                nonce,
                            });
                        }
                        continue;
                    }
                    if received.starts_with(BOUND_PREFIX) {
                        if let Some((observed, nonce)) =
                            parse_bound(&received[BOUND_PREFIX.len()..])
                        {
                            let _ = self
                                .events
                                .send(PunchEvent::BindingObserved { observed, nonce });
                        }
                        continue;
                    }
                    meta[0] = RecvMeta {
                        addr: source,
                        len,
                        stride: len,
                        ecn: None,
                        dst_ip: None,
                    };
                    return Poll::Ready(Ok(1));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        true
    }
}

#[derive(Debug)]
struct MuxPoller {
    socket: Arc<UdpMuxSocket>,
}

impl UdpPoller for MuxPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.socket.io.poll_send_ready(cx)
    }
}

/// Collects non-loopback IPv4 interface addresses plus loopback for local
/// tests. Link-local addresses are excluded because they are not useful for
/// cross-node virtual-LAN candidates.
pub fn host_ipv4_candidates() -> Vec<IpAddr> {
    let mut result = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let IpAddr::V4(ipv4) = interface.addr.ip()
                && !ipv4.is_link_local()
                && !ipv4.is_unspecified()
                && !result.contains(&IpAddr::V4(ipv4))
            {
                result.push(IpAddr::V4(ipv4));
            }
        }
    }
    if !result.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)) {
        result.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    result
}

pub fn parse_socket_addr(value: &str) -> Option<SocketAddr> {
    value.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn drive_mux(mux: Arc<UdpMuxSocket>) {
        let mut buffer = [0_u8; 2048];
        loop {
            let mut bufs = [std::io::IoSliceMut::new(&mut buffer)];
            let mut meta = [RecvMeta {
                addr: "0.0.0.0:0".parse().unwrap(),
                len: 0,
                stride: 0,
                ecn: None,
                dst_ip: None,
            }];
            if std::future::poll_fn(|cx| mux.poll_recv(cx, &mut bufs, &mut meta))
                .await
                .is_err()
            {
                break;
            }
        }
    }

    #[tokio::test]
    async fn binding_endpoint_reports_observed_source_address() {
        let (server, _server_events) = UdpMuxSocket::bind("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let (client, mut client_events) = UdpMuxSocket::bind("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let server_driver = tokio::spawn(drive_mux(Arc::clone(&server)));
        let client_driver = tokio::spawn(drive_mux(Arc::clone(&client)));
        let client_addr = client.local_addr().unwrap();
        client
            .send_bind(server.local_addr().unwrap(), "probe-123")
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), client_events.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            PunchEvent::BindingObserved { observed, nonce } => {
                assert_eq!(observed, client_addr);
                assert_eq!(nonce, "probe-123");
            }
            other => panic!("unexpected punch event: {other:?}"),
        }
        server_driver.abort();
        client_driver.abort();
    }

    #[test]
    fn binding_nonce_validation_rejects_injection() {
        assert!(valid_nonce("abcdef0123-_."));
        assert!(!valid_nonce("short"));
        assert!(!valid_nonce(""));
        assert!(!valid_nonce("bad nonce"));
        assert!(!valid_nonce(&"a".repeat(65)));
    }
}
