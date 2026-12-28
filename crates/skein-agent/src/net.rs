//! Node data-plane endpoint and hole-punch plumbing.
//!
//! A single UDP port carries QUIC signaling (as a client), incoming direct
//! QUIC peer connections (as a server), and hole-punch probes. Sharing the
//! port is what lets the coordination-observed reflexive address be reused
//! for peer-to-peer QUIC without a second NAT mapping.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ipnet::IpNet;
use skein_network::crypto::{certificate_dns_name, node_id_from_cert_der};
use skein_network::protocol::ALPN_DATA;
use skein_network::transport::{
    build_quic_client_config, build_quic_server_config, build_server_tls_config, connect_quic,
};
use skein_network::udp_mux::{PunchEvent, UdpMuxSocket, host_ipv4_candidates};
use skein_types::{CandidateAddr, CandidateKind, NodeId, SkeinError, SkeinResult};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

const BINDING_TTL: Duration = Duration::from_secs(15);

struct BindingWaiter {
    sender: oneshot::Sender<SocketAddr>,
    created_at: Instant,
}

struct BindingGuard<'a> {
    bindings: &'a Mutex<HashMap<String, BindingWaiter>>,
    nonce: String,
}

impl Drop for BindingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.bindings.lock() {
            guard.remove(&self.nonce);
        }
    }
}

pub struct NodeNet {
    pub node_id: NodeId,
    pub endpoint: Arc<quinn::Endpoint>,
    pub mux: Arc<UdpMuxSocket>,
    pub listen_addr: SocketAddr,
    ca_pem: String,
    node_cert_pem: String,
    node_key_pem: String,
    host_candidates: RwLock<Vec<CandidateAddr>>,
    candidate_override: RwLock<Option<Vec<CandidateAddr>>>,
    virtual_cidr: Option<IpNet>,
    pongs: Mutex<HashMap<String, oneshot::Sender<SocketAddr>>>,
    bindings: Mutex<HashMap<String, BindingWaiter>>,
    peer_incoming: Mutex<HashMap<NodeId, mpsc::Sender<quinn::Connection>>>,
    pending_incoming: Mutex<HashMap<NodeId, Vec<quinn::Connection>>>,
    stop_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl NodeNet {
    pub async fn start(
        node_id: NodeId,
        node_cert_pem: String,
        node_key_pem: String,
        ca_pem: String,
        listen_port: Option<u16>,
        virtual_cidr: Option<IpNet>,
    ) -> SkeinResult<Arc<Self>> {
        let bind_addr = SocketAddr::from(([0, 0, 0, 0], listen_port.unwrap_or(0)));
        let (mux, mut punch_rx) = UdpMuxSocket::bind(bind_addr).await.map_err(|error| {
            SkeinError::unavailable(format!("cannot bind node UDP socket {bind_addr}: {error}"))
        })?;
        let listen_addr = mux.local_addr().map_err(|error| {
            SkeinError::internal(format!("cannot read node UDP local address: {error}"))
        })?;
        let server_tls = build_server_tls_config(
            &node_cert_pem,
            &node_key_pem,
            Some(&ca_pem),
            &[ALPN_DATA],
            false,
        )?;
        let quic_server = build_quic_server_config(
            server_tls,
            Duration::from_secs(30),
            Some(Duration::from_secs(5)),
        )?;
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(quic_server),
            mux.clone(),
            Arc::new(quinn::TokioRuntime),
        )
        .map_err(|error| {
            SkeinError::unavailable(format!("cannot create node QUIC endpoint: {error}"))
        })?;
        let endpoint = Arc::new(endpoint);
        let host_candidates = build_host_candidates(listen_addr.port(), virtual_cidr.as_ref());
        let (stop_tx, stop_rx) = watch::channel(false);
        let net = Arc::new(Self {
            node_id,
            endpoint: Arc::clone(&endpoint),
            mux,
            listen_addr,
            ca_pem,
            node_cert_pem,
            node_key_pem,
            host_candidates: RwLock::new(host_candidates),
            candidate_override: RwLock::new(None),
            virtual_cidr,
            pongs: Mutex::new(HashMap::new()),
            bindings: Mutex::new(HashMap::new()),
            peer_incoming: Mutex::new(HashMap::new()),
            pending_incoming: Mutex::new(HashMap::new()),
            stop_tx,
            tasks: Mutex::new(Vec::new()),
        });

        // Dispatch hole-punch pong events to waiting peer probes.
        let punch_net = Arc::clone(&net);
        let mut punch_stop = stop_rx.clone();
        let punch_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = punch_stop.changed() => break,
                    event = punch_rx.recv() => {
                        let Some(event) = event else { break; };
                        let (from, nonce) = match event {
                            PunchEvent::Response { from, nonce } => (from, nonce),
                            PunchEvent::Request { from, nonce } => {
                                // Echoing is done directly by UdpMux; record
                                // the source for diagnostics and reclaim the
                                // waiting pong slot if a peer combined both.
                                (from, nonce)
                            }
                            PunchEvent::BindingObserved { observed, nonce } => {
                                if let Ok(mut guard) = punch_net.bindings.lock()
                                    && let Some(waiter) = guard.remove(&nonce)
                                {
                                    let _ = waiter.sender.send(observed);
                                }
                                continue;
                            }
                            PunchEvent::BindingRequest { .. } => continue,
                        };
                        if let Ok(mut guard) = punch_net.pongs.lock()
                            && let Some(sender) = guard.remove(&nonce)
                        {
                            let _ = sender.send(from);
                        }
                    }
                }
            }
        });

        // Accept incoming peer QUIC connections and route by verified node id.
        let accept_net = Arc::clone(&net);
        let mut accept_stop = stop_rx.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = accept_stop.changed() => break,
                    incoming = accept_net.endpoint.accept() => {
                        let Some(incoming) = incoming else { break; };
                        let net = Arc::clone(&accept_net);
                        tokio::spawn(async move {
                            let connection = match incoming.await {
                                Ok(connection) => connection,
                                Err(error) => {
                                    tracing::debug!(%error, "incoming direct QUIC handshake failed");
                                    return;
                                }
                            };
                            let peer_cert = match skein_network::transport::certificate_from_peer_identity(
                                connection.peer_identity(),
                            ) {
                                Ok(cert) => cert,
                                Err(_) => {
                                    connection.close(quinn::VarInt::from_u32(1), b"missing certificate");
                                    return;
                                }
                            };
                            let peer_id = match node_id_from_cert_der(&peer_cert) {
                                Ok(peer_id) => peer_id,
                                Err(_) => {
                                    connection.close(quinn::VarInt::from_u32(1), b"invalid certificate");
                                    return;
                                }
                            };
                            tracing::debug!(
                                peer = %peer_id,
                                remote = %connection.remote_address(),
                                "incoming direct peer connection"
                            );
                            let sender = net
                                .peer_incoming
                                .lock()
                                .ok()
                                .and_then(|guard| guard.get(&peer_id).cloned());
                            if let Some(sender) = sender {
                                if sender.send(connection.clone()).await.is_err() {
                                    connection.close(quinn::VarInt::from_u32(0), b"peer task stopped");
                                }
                            } else {
                                if let Ok(mut pending) = net.pending_incoming.lock() {
                                    let queue = pending.entry(peer_id).or_default();
                                    if queue.len() >= 4 {
                                        let oldest = queue.remove(0);
                                        oldest.close(
                                            quinn::VarInt::from_u32(0),
                                            b"superseded pending peer connection",
                                        );
                                    }
                                    queue.push(connection);
                                } else {
                                    connection.close(quinn::VarInt::from_u32(0), b"unknown peer");
                                }
                            }
                        });
                    }
                }
            }
        });

        if let Ok(mut tasks) = net.tasks.lock() {
            tasks.push(punch_task);
            tasks.push(accept_task);
        }
        Ok(net)
    }

    pub fn host_candidates(&self) -> Vec<CandidateAddr> {
        self.host_candidates
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn tls_material(&self) -> (&str, &str, &str) {
        (&self.ca_pem, &self.node_cert_pem, &self.node_key_pem)
    }

    /// Recomputes local interface candidates; returns true when the list
    /// changed (for example after switching networks).
    pub fn refresh_host_candidates(&self) -> bool {
        let next = self
            .candidate_override
            .read()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(|| {
                build_host_candidates(self.listen_addr.port(), self.virtual_cidr.as_ref())
            });
        if let Ok(mut guard) = self.host_candidates.write()
            && *guard != next
        {
            *guard = next;
            return true;
        }
        false
    }

    /// Test hook: overrides the host candidate provider used by the runtime's
    /// periodic refresh; `None` restores OS interface enumeration.
    #[doc(hidden)]
    pub fn set_candidate_override(&self, candidates: Option<Vec<CandidateAddr>>) {
        if let Ok(mut guard) = self.candidate_override.write() {
            *guard = candidates;
        }
    }

    pub fn usable_candidate_addrs(&self, candidates: &[CandidateAddr]) -> Vec<SocketAddr> {
        candidate_socket_addrs(candidates)
            .into_iter()
            .filter(|addr| {
                self.virtual_cidr
                    .as_ref()
                    .is_none_or(|cidr| !cidr.contains(&addr.ip()))
            })
            .collect()
    }

    pub fn data_client_config(&self) -> SkeinResult<quinn::ClientConfig> {
        let tls = skein_network::transport::build_client_tls_config(
            &self.ca_pem,
            Some((&self.node_cert_pem, &self.node_key_pem)),
            &[ALPN_DATA],
        )?;
        build_quic_client_config(tls, Duration::from_secs(30), Some(Duration::from_secs(5)))
    }

    pub fn register_pong(&self, nonce: String) -> oneshot::Receiver<SocketAddr> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.pongs.lock() {
            guard.insert(nonce, tx);
        }
        rx
    }

    pub async fn punch_once(&self, target: SocketAddr, nonce: &str) {
        let _ = self.mux.send_punch(target, &self.node_id, nonce).await;
    }

    pub async fn punch_wave(&self, targets: &[SocketAddr], nonce: &str) {
        for target in targets {
            let _ = self.mux.send_punch(*target, &self.node_id, nonce).await;
        }
    }

    pub fn register_binding(&self, nonce: String) -> oneshot::Receiver<SocketAddr> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.bindings.lock() {
            let now = Instant::now();
            guard
                .retain(|_, waiter| now.saturating_duration_since(waiter.created_at) < BINDING_TTL);
            guard.insert(
                nonce,
                BindingWaiter {
                    sender: tx,
                    created_at: now,
                },
            );
        }
        rx
    }

    /// Sends STUN-like binding probes to one observation point and returns
    /// the reflexive address it reported for our shared data UDP socket.
    pub async fn probe_binding(&self, target: SocketAddr, timeout: Duration) -> Option<SocketAddr> {
        let nonce = skein_network::crypto::random_nonce();
        let mut waiter = self.register_binding(nonce.clone());
        let _guard = BindingGuard {
            bindings: &self.bindings,
            nonce: nonce.clone(),
        };
        let deadline = Instant::now() + timeout;
        let mut last_sent: Option<Instant> = None;
        loop {
            if Instant::now() >= deadline {
                return None;
            }
            if last_sent.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(120)) {
                let _ = self.mux.send_bind(target, &nonce).await;
                last_sent = Some(Instant::now());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            tokio::select! {
                result = &mut waiter => return result.ok(),
                _ = tokio::time::sleep(remaining.min(Duration::from_millis(80))) => {}
            }
        }
    }

    pub async fn connect_direct(
        &self,
        peer_id: &NodeId,
        addr: SocketAddr,
        timeout: Duration,
    ) -> SkeinResult<quinn::Connection> {
        let config = self.data_client_config()?;
        let connection = connect_quic(
            &self.endpoint,
            addr,
            &certificate_dns_name(peer_id),
            config,
            timeout,
        )
        .await?;
        let cert =
            skein_network::transport::certificate_from_peer_identity(connection.peer_identity())?;
        let remote_node = node_id_from_cert_der(&cert)?;
        if &remote_node != peer_id {
            connection.close(quinn::VarInt::from_u32(1), b"identity mismatch");
            return Err(SkeinError::new(
                skein_types::ErrorCode::AuthFailed,
                "direct QUIC peer identity mismatch",
            ));
        }
        Ok(connection)
    }

    pub fn register_peer_incoming(&self, peer_id: NodeId, sender: mpsc::Sender<quinn::Connection>) {
        let pending = if let Ok(mut guard) = self.peer_incoming.lock() {
            guard.insert(peer_id.clone(), sender.clone());
            self.pending_incoming
                .lock()
                .ok()
                .and_then(|mut pending| pending.remove(&peer_id))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for connection in pending {
            if sender.try_send(connection.clone()).is_err() {
                connection.close(quinn::VarInt::from_u32(0), b"peer incoming queue full");
            }
        }
    }

    pub fn unregister_peer_incoming(&self, peer_id: &NodeId) {
        if let Ok(mut guard) = self.peer_incoming.lock() {
            guard.remove(peer_id);
        }
        if let Some(pending) = self
            .pending_incoming
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(peer_id))
        {
            for connection in pending {
                connection.close(quinn::VarInt::from_u32(0), b"peer task stopped");
            }
        }
    }

    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        self.endpoint
            .close(quinn::VarInt::from_u32(0), b"node shutdown");
        let tasks = self
            .tasks
            .lock()
            .ok()
            .map(|mut tasks| std::mem::take(&mut *tasks))
            .unwrap_or_default();
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
    }
}

pub fn build_host_candidates(port: u16, virtual_cidr: Option<&IpNet>) -> Vec<CandidateAddr> {
    let mut result = Vec::new();
    for ip in host_ipv4_candidates() {
        if virtual_cidr.is_some_and(|cidr| cidr.contains(&ip)) {
            continue;
        }
        let addr = CandidateAddr {
            kind: CandidateKind::Host,
            addr: SocketAddr::new(ip, port).to_string(),
        };
        if !result.contains(&addr) {
            result.push(addr);
        }
    }
    result
}

pub fn candidate_socket_addrs(candidates: &[CandidateAddr]) -> Vec<SocketAddr> {
    let mut srflx = Vec::new();
    let mut host = Vec::new();
    for candidate in candidates {
        if let Ok(addr) = candidate.addr.parse::<SocketAddr>()
            && !addr.ip().is_unspecified()
            && !srflx.contains(&addr)
            && !host.contains(&addr)
        {
            match candidate.kind {
                CandidateKind::Srflx => srflx.push(addr),
                CandidateKind::Host => host.push(addr),
                CandidateKind::Relay => {}
            }
        }
    }
    srflx.extend(host);
    srflx.sort_by_key(|addr| addr.ip().is_loopback());
    srflx
}

/// Adds reflexive addresses learned from binding probes to the candidate list
/// so they travel with `hello` / `peer.address_update` even when signaling
/// itself falls back to TCP.
pub fn merge_srflx_candidates(candidates: &mut Vec<CandidateAddr>, observed: &[String]) {
    for addr in observed {
        let entry = CandidateAddr {
            kind: CandidateKind::Srflx,
            addr: addr.clone(),
        };
        if !candidates.contains(&entry) {
            candidates.push(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;
    use std::time::Duration;

    use skein_network::crypto::{CertificateAuthority, NodeIdentity};
    use skein_types::NetworkId;

    use super::*;

    async fn node_net() -> Arc<NodeNet> {
        let ca = CertificateAuthority::generate("Skein Test CA").unwrap();
        let identity = NodeIdentity::generate().unwrap();
        let network_id = NetworkId::new();
        let csr = identity.build_csr(&network_id, "tenant-a").unwrap();
        let issued = ca
            .issue_node_certificate(
                &csr,
                identity.node_id(),
                "tenant-a",
                Duration::from_secs(3600),
            )
            .unwrap();
        NodeNet::start(
            identity.node_id().clone(),
            issued.cert_pem,
            identity.key_pem().to_owned(),
            ca.cert_pem().to_owned(),
            None,
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn probe_binding_reports_reflexive_address() {
        let server = node_net().await;
        let client = node_net().await;
        let target = SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            server.listen_addr.port(),
        );
        let observed = client
            .probe_binding(target, Duration::from_secs(2))
            .await
            .expect("binding observation");
        assert_eq!(
            observed,
            SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                client.listen_addr.port()
            )
        );
        client.shutdown().await;
        server.shutdown().await;
        assert!(
            client.bindings.lock().unwrap().is_empty(),
            "successful binding probes must not leave pending waiters"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn probe_binding_timeout_removes_pending_entry() {
        let client = node_net().await;
        let blackhole = UdpSocket::bind("127.0.0.1:0").unwrap();
        let observed = client
            .probe_binding(blackhole.local_addr().unwrap(), Duration::from_millis(120))
            .await;
        assert!(observed.is_none());
        assert!(
            client.bindings.lock().unwrap().is_empty(),
            "timed-out binding probes must not leak waiters"
        );
        client.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_binding_prunes_expired_waiters() {
        let net = node_net().await;
        let (sender, _receiver) = oneshot::channel();
        net.bindings.lock().unwrap().insert(
            "stale".to_owned(),
            BindingWaiter {
                sender,
                created_at: Instant::now() - BINDING_TTL - Duration::from_secs(1),
            },
        );
        let _fresh = net.register_binding("fresh-nonce".to_owned());
        {
            let guard = net.bindings.lock().unwrap();
            assert!(!guard.contains_key("stale"));
            assert!(guard.contains_key("fresh-nonce"));
        }
        net.bindings.lock().unwrap().remove("fresh-nonce");
        net.shutdown().await;
    }

    #[test]
    fn merges_observed_srflx_candidates_without_duplicates() {
        let mut candidates = vec![CandidateAddr {
            kind: CandidateKind::Host,
            addr: "192.168.1.2:40000".to_owned(),
        }];
        merge_srflx_candidates(
            &mut candidates,
            &[
                "203.0.113.10:51000".to_owned(),
                "203.0.113.10:51000".to_owned(),
            ],
        );
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[1].kind, CandidateKind::Srflx);
    }
}
