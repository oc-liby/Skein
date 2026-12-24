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
use tokio::io::Interest;
use tokio::sync::mpsc;
use vela_types::NodeId;

const PUNCH_PREFIX: &[u8] = b"VELA-PUNCH/1 ";
const PONG_PREFIX: &[u8] = b"VELA-PONG/1 ";

#[derive(Debug, Clone)]
pub enum PunchEvent {
    Request { from: SocketAddr, nonce: String },
    Response { from: SocketAddr, nonce: String },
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
