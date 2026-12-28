//! Per-peer path state machine: hole-punch + QUIC direct, relay fallback,
//! hysteresis between direct and relay, address updates, and metrics.

use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use skein_network::protocol::{ClientRuntimeConfig, RelayAllocateRequest, requests};
use skein_types::{
    DirectMode, NetworkId, NodeId, NodeState, NodeStateChange, PathChangeEvent, PathChangeKind,
    PathKind, PathMetrics, PeerPathState, RelayAllocation, RelayInfo, TransportProtocol,
};
use tokio::sync::{RwLock, mpsc, watch};
use tokio::task::JoinSet;

use crate::link::{
    HalfStream, LinkFrame, LinkHandle, LinkSignal, PacketSink, ProbeTracker, spawn_link,
};
use crate::net::NodeNet;
use crate::relay_client::connect_relay_and_establish_e2e;
use crate::signaling::SignalingClient;

#[async_trait]
pub trait NodeObserver: Send + Sync {
    fn update_peer(&self, state: PeerPathState);
    fn emit_path_change(&self, event: PathChangeEvent);
    fn emit_node_state(&self, node: NodeState, change: NodeStateChange);
    async fn deliver_packet(&self, from: NodeId, packet: Vec<u8>);
}

struct ObserverSink(Arc<dyn NodeObserver>);

#[async_trait]
impl PacketSink for ObserverSink {
    async fn deliver_packet(&self, from: NodeId, packet: Vec<u8>) {
        self.0.deliver_packet(from, packet).await;
    }
}

pub struct PeerTaskRuntimeConfig {
    pub network_id: NetworkId,
    pub own_node_id: NodeId,
    pub peer: NodeState,
    pub net: Arc<NodeNet>,
    pub signaling: Arc<RwLock<Option<Arc<SignalingClient>>>>,
    pub observer: Arc<dyn NodeObserver>,
    pub runtime: ClientRuntimeConfig,
    pub relay_url_preference: Option<String>,
    pub relay_candidates: Arc<StdRwLock<Vec<String>>>,
    pub candidates_rx: watch::Receiver<Vec<skein_types::CandidateAddr>>,
    pub local_change_rx: watch::Receiver<u64>,
    pub mode_rx: watch::Receiver<DirectMode>,
    pub relay_rx: mpsc::Receiver<RelayAllocation>,
    pub outbound_rx: mpsc::Receiver<Vec<u8>>,
    pub stop_rx: watch::Receiver<bool>,
}

struct DirectAttempt {
    half: HalfStream,
    connection: quinn::Connection,
    addr: String,
}

enum BackgroundResult {
    Probe(bool),
    Direct(Option<DirectAttempt>),
}

enum LinkEnd {
    Shutdown,
    Closed,
    Degraded,
    ModeChanged,
    UpgradedDirect(DirectAttempt),
}

enum DirectLoopEnd {
    Shutdown,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Retry,
    Shutdown,
}

enum MaintainEvent {
    Stop,
    Candidates,
    LocalChange,
    Mode(DirectMode),
    Packet(Option<Vec<u8>>),
    Incoming(Option<quinn::Connection>),
    Relay(Option<RelayAllocation>),
    Signal(Option<LinkSignal>),
    Closed,
    Tick,
    Background(Option<BackgroundResult>),
}

pub async fn run_peer_task(config: PeerTaskRuntimeConfig) {
    tracing::debug!(
        own = %config.own_node_id,
        peer = %config.peer.node_id,
        mode = ?*config.mode_rx.borrow(),
        "peer task starting"
    );
    let (incoming_tx, incoming_rx) = mpsc::channel(8);
    let peer_id = config.peer.node_id.clone();
    config
        .net
        .register_peer_incoming(peer_id.clone(), incoming_tx);
    let initial_local_epoch = *config.local_change_rx.borrow();
    let mut machine = PeerMachine {
        cfg: config,
        incoming_rx,
        candidates: Vec::new(),
        local_epoch: initial_local_epoch,
        renegotiate_pending: false,
        mode: DirectMode::Auto,
        peer_online: true,
        nat_type: None,
        peer_virtual_ip: None,
        peer_agent_version: None,
        active_kind: None,
        active_transport: None,
        direct_addr: None,
        relay_info: None,
        metrics: PathMetrics::default(),
        probe: ProbeTracker::default(),
        pings_since_pong: 0,
        direct_streak: 0,
        direct_cooldown_until: Instant::now(),
        pending_relay: None,
        active_relay_session: None,
        last_emitted_path: PathKind::Connecting,
        last_tx_bytes: 0,
        last_rx_bytes: 0,
    };
    machine.apply_initial_peer();
    let net = Arc::clone(&machine.cfg.net);
    let peer_id = machine.cfg.peer.node_id.clone();
    machine.run().await;
    net.unregister_peer_incoming(&peer_id);
}

struct PeerMachine {
    cfg: PeerTaskRuntimeConfig,
    incoming_rx: mpsc::Receiver<quinn::Connection>,
    candidates: Vec<skein_types::CandidateAddr>,
    local_epoch: u64,
    renegotiate_pending: bool,
    mode: DirectMode,
    peer_online: bool,
    nat_type: Option<String>,
    peer_virtual_ip: Option<String>,
    peer_agent_version: Option<String>,
    active_kind: Option<PathKind>,
    active_transport: Option<TransportProtocol>,
    direct_addr: Option<String>,
    relay_info: Option<RelayInfo>,
    metrics: PathMetrics,
    probe: ProbeTracker,
    pings_since_pong: u32,
    direct_streak: u32,
    direct_cooldown_until: Instant,
    pending_relay: Option<RelayAllocation>,
    active_relay_session: Option<String>,
    last_emitted_path: PathKind,
    last_tx_bytes: u64,
    last_rx_bytes: u64,
}

impl PeerMachine {
    fn peer_id(&self) -> &NodeId {
        &self.cfg.peer.node_id
    }

    fn apply_initial_peer(&mut self) {
        self.peer_virtual_ip = self.cfg.peer.virtual_ip.clone();
        self.nat_type = self.cfg.peer.nat_type.clone();
        self.peer_agent_version = self.cfg.peer.agent_version.clone();
        self.candidates = self.cfg.peer.candidates.clone();
        self.mode = *self.cfg.mode_rx.borrow();
        self.cfg
            .observer
            .emit_node_state(self.cfg.peer.clone(), NodeStateChange::Online);
        self.publish_peer(PathKind::Connecting);
    }

    fn build_peer_state(&self, path: PathKind) -> PeerPathState {
        PeerPathState {
            network_id: self.cfg.network_id.clone(),
            node_id: self.cfg.peer.node_id.clone(),
            virtual_ip: self.peer_virtual_ip.clone(),
            online: self.peer_online,
            path,
            transport: self.active_transport,
            direct_addr: if path == PathKind::Direct {
                self.direct_addr.clone()
            } else {
                None
            },
            candidate_addrs: self
                .candidates
                .iter()
                .map(|candidate| candidate.addr.clone())
                .collect(),
            nat_type: self.nat_type.clone(),
            metrics: self.metrics.clone(),
            relay: if path == PathKind::Relayed {
                self.relay_info.clone()
            } else {
                None
            },
            updated_at: Utc::now(),
        }
    }

    fn publish_peer(&self, path: PathKind) {
        self.cfg.observer.update_peer(self.build_peer_state(path));
    }

    fn emit_change(
        &mut self,
        previous: PathKind,
        current: PathKind,
        change: PathChangeKind,
        detail: Option<String>,
    ) {
        self.publish_peer(current);
        self.last_emitted_path = current;
        self.cfg.observer.emit_path_change(PathChangeEvent {
            network_id: self.cfg.network_id.clone(),
            node_id: self.cfg.peer.node_id.clone(),
            change,
            previous,
            current,
            detail,
            occurred_at: Utc::now(),
        });
    }

    fn transport_meta(&self) -> String {
        match &self.cfg.peer.agent_version {
            Some(version) => format!("agent_version={version}"),
            None => String::new(),
        }
    }

    async fn run(mut self) {
        loop {
            if *self.cfg.stop_rx.borrow() {
                self.shutdown_peer();
                return;
            }
            // 1. Attempt direct when policy allows and cooldown has elapsed.
            if self.mode == DirectMode::Auto
                && Instant::now() >= self.direct_cooldown_until
                && let Some(attempt) = self.try_direct_establish().await
            {
                let previous = self.last_emitted_path;
                let change = if previous == PathKind::Relayed {
                    PathChangeKind::RelayUpgradedToDirect
                } else {
                    PathChangeKind::DirectEstablished
                };
                if matches!(
                    self.drive_direct_link(attempt, previous, change, None)
                        .await,
                    DirectLoopEnd::Shutdown
                ) {
                    return;
                }
            }

            // 2. Relay fallback (and relay-only operation).
            if let Some((half, transport, allocation)) = self.try_establish_relay().await {
                let previous = self.last_emitted_path;
                self.install_relay(&allocation, transport);
                let mut link = self.spawn_peer_link(half, None, true);
                let detail = format!(
                    "relay session {} at {}",
                    allocation.relay_session_id, allocation.relay_url
                );
                self.emit_change(
                    previous,
                    PathKind::Relayed,
                    PathChangeKind::DirectFailedFallbackRelay,
                    Some(detail),
                );
                let end = self.maintain_active(&mut link, PathKind::Relayed).await;
                match end {
                    LinkEnd::Shutdown => {
                        link.close();
                        self.shutdown_peer();
                        return;
                    }
                    LinkEnd::UpgradedDirect(attempt) => {
                        let previous = self.last_emitted_path;
                        let change = PathChangeKind::RelayUpgradedToDirect;
                        if matches!(
                            self.drive_direct_link(attempt, previous, change, Some(link))
                                .await,
                            DirectLoopEnd::Shutdown
                        ) {
                            return;
                        }
                    }
                    LinkEnd::Closed | LinkEnd::Degraded | LinkEnd::ModeChanged => {
                        link.close();
                        self.active_kind = None;
                        self.active_transport = None;
                        self.relay_info = None;
                        self.active_relay_session = None;
                        let previous = self.last_emitted_path;
                        if previous == PathKind::Relayed {
                            self.emit_change(
                                previous,
                                PathKind::Connecting,
                                PathChangeKind::Reconnecting,
                                Some("relay path lost; reconnecting".to_owned()),
                            );
                        } else {
                            self.publish_peer(PathKind::Connecting);
                        }
                    }
                }
                continue;
            }

            // 3. Both direct and relay failed.
            let previous = self.last_emitted_path;
            self.active_kind = None;
            self.active_transport = None;
            self.relay_info = None;
            self.active_relay_session = None;
            self.publish_peer(PathKind::Unreachable);
            self.cfg.observer.emit_path_change(PathChangeEvent {
                network_id: self.cfg.network_id.clone(),
                node_id: self.cfg.peer.node_id.clone(),
                change: PathChangeKind::Disconnected,
                previous,
                current: PathKind::Unreachable,
                detail: Some("direct and relay paths unavailable".to_owned()),
                occurred_at: Utc::now(),
            });
            self.last_emitted_path = PathKind::Unreachable;
            if self.wait_retry().await == WaitOutcome::Shutdown {
                self.shutdown_peer();
                return;
            }
        }
    }

    async fn drive_direct_link(
        &mut self,
        mut attempt: DirectAttempt,
        mut previous: PathKind,
        mut change: PathChangeKind,
        mut stale_link: Option<LinkHandle>,
    ) -> DirectLoopEnd {
        loop {
            let addr = attempt.addr.clone();
            let detail = if change == PathChangeKind::AddressUpdated {
                format!("direct quic renegotiated {addr}")
            } else if change == PathChangeKind::RelayUpgradedToDirect {
                format!("direct quic {addr}")
            } else {
                format!("direct quic {addr} {}", self.transport_meta())
            };
            self.become_direct(&attempt, previous, change, detail.trim());
            let DirectAttempt {
                half, connection, ..
            } = attempt;
            let mut link = self.spawn_peer_link(half, Some(connection), true);
            // Make-before-break: the replacement QUIC path is already
            // established before the previous link is closed.
            if let Some(mut old) = stale_link.take() {
                old.close();
            }
            let end = self.maintain_active(&mut link, PathKind::Direct).await;
            match end {
                LinkEnd::Shutdown => {
                    link.close();
                    self.shutdown_peer();
                    return DirectLoopEnd::Shutdown;
                }
                LinkEnd::UpgradedDirect(next) => {
                    stale_link = Some(link);
                    attempt = next;
                    previous = PathKind::Direct;
                    change = PathChangeKind::AddressUpdated;
                }
                LinkEnd::Closed | LinkEnd::Degraded | LinkEnd::ModeChanged => {
                    link.close();
                    self.mark_direct_lost();
                    return DirectLoopEnd::Lost;
                }
            }
        }
    }

    fn become_direct(
        &mut self,
        attempt: &DirectAttempt,
        previous: PathKind,
        change: PathChangeKind,
        detail: &str,
    ) {
        self.direct_addr = Some(attempt.addr.clone());
        self.relay_info = None;
        self.active_relay_session = None;
        self.active_kind = Some(PathKind::Direct);
        self.active_transport = Some(TransportProtocol::Quic);
        self.direct_streak = 0;
        self.probe = ProbeTracker::default();
        self.pings_since_pong = 0;
        self.renegotiate_pending = false;
        self.emit_change(previous, PathKind::Direct, change, Some(detail.to_owned()));
    }

    fn mark_direct_lost(&mut self) {
        self.active_kind = None;
        self.active_transport = None;
        self.direct_addr = None;
        self.direct_streak = 0;
        self.probe = ProbeTracker::default();
        self.pings_since_pong = 0;
        self.direct_cooldown_until = Instant::now() + self.cfg.runtime.direct_retry_interval;
        self.publish_peer(PathKind::Connecting);
    }

    fn install_relay(&mut self, allocation: &RelayAllocation, transport: TransportProtocol) {
        self.active_relay_session = Some(allocation.relay_session_id.clone());
        self.pending_relay = None;
        self.relay_info = Some(RelayInfo {
            server: allocation.relay_url.clone(),
            relay_session_id: Some(allocation.relay_session_id.clone()),
            quota_used_bytes: Some(0),
            quota_limit_bytes: Some(allocation.max_bytes),
        });
        self.direct_addr = None;
        self.active_kind = Some(PathKind::Relayed);
        self.active_transport = Some(transport);
    }

    fn spawn_peer_link(
        &self,
        half: HalfStream,
        connection: Option<quinn::Connection>,
        active: bool,
    ) -> LinkHandle {
        spawn_link(
            half,
            self.cfg.peer.node_id.clone(),
            Arc::new(ObserverSink(Arc::clone(&self.cfg.observer))),
            connection,
            active,
        )
    }

    async fn accept_swap_connection(&self, connection: quinn::Connection) -> Option<DirectAttempt> {
        let accept = tokio::time::timeout(Duration::from_secs(1), connection.accept_bi()).await;
        if let Ok(Ok((send, recv))) = accept {
            let addr = connection.remote_address().to_string();
            Some(DirectAttempt {
                half: HalfStream {
                    reader: Box::new(recv),
                    writer: Box::new(send),
                },
                connection,
                addr,
            })
        } else {
            connection.close(quinn::VarInt::from_u32(0), b"unexpected direct connection");
            None
        }
    }

    async fn try_accept_incoming_swap(&mut self, wait: Duration) -> Option<DirectAttempt> {
        if self.mode != DirectMode::Auto || self.cfg.own_node_id <= self.cfg.peer.node_id {
            return None;
        }
        let deadline = Instant::now() + wait;
        loop {
            let connection = match self.incoming_rx.try_recv() {
                Ok(connection) => connection,
                Err(mpsc::error::TryRecvError::Disconnected) => return None,
                Err(mpsc::error::TryRecvError::Empty) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return None;
                    }
                    match tokio::time::timeout(remaining, self.incoming_rx.recv()).await {
                        Ok(Some(connection)) => connection,
                        _ => return None,
                    }
                }
            };
            if let Some(attempt) = self.accept_swap_connection(connection).await {
                return Some(attempt);
            }
        }
    }

    async fn try_direct_establish(&mut self) -> Option<DirectAttempt> {
        if self.mode == DirectMode::RelayOnly {
            return None;
        }
        let targets = self.cfg.net.usable_candidate_addrs(&self.candidates);
        if targets.is_empty() {
            return None;
        }
        let initiator = self.cfg.own_node_id < self.cfg.peer.node_id;
        let direct_timeout = self.cfg.runtime.direct_timeout;
        if initiator {
            let deadline = Instant::now() + direct_timeout;
            let mut last_punch = Instant::now() - Duration::from_secs(1);
            loop {
                if Instant::now() >= deadline || *self.cfg.stop_rx.borrow() {
                    return None;
                }
                if last_punch.elapsed() >= Duration::from_millis(80) {
                    let nonce = skein_network::crypto::random_nonce();
                    self.cfg.net.punch_wave(&targets, &nonce).await;
                    last_punch = Instant::now();
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                if let Some(attempt) = race_direct_attempts(
                    &self.cfg.net,
                    self.peer_id(),
                    &targets,
                    remaining.min(Duration::from_millis(500)),
                )
                .await
                {
                    return Some(attempt);
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        } else {
            let deadline = Instant::now() + direct_timeout;
            let mut last_punch = Instant::now() - Duration::from_secs(1);
            loop {
                if Instant::now() >= deadline || *self.cfg.stop_rx.borrow() {
                    return None;
                }
                if last_punch.elapsed() >= Duration::from_millis(80) {
                    let nonce = skein_network::crypto::random_nonce();
                    self.cfg.net.punch_wave(&targets, &nonce).await;
                    last_punch = Instant::now();
                }
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    return None;
                }
                let next = tokio::select! {
                    _ = self.cfg.stop_rx.changed() => return None,
                    incoming = self.incoming_rx.recv() => {
                        if let Some(connection) = incoming {
                            let open = tokio::time::timeout(
                                wait.max(Duration::from_millis(100)),
                                connection.accept_bi(),
                            ).await;
                            if let Ok(Ok((send, recv))) = open {
                                let addr = connection.remote_address().to_string();
                                return Some(DirectAttempt {
                                    half: HalfStream {
                                        reader: Box::new(recv),
                                        writer: Box::new(send),
                                    },
                                    connection,
                                    addr,
                                });
                            }
                            connection.close(quinn::VarInt::from_u32(0), b"stream accept failed");
                        }
                        Duration::from_millis(20)
                    }
                    _ = tokio::time::sleep(Duration::from_millis(60).min(wait)) => Duration::from_millis(0),
                };
                if !next.is_zero() {
                    tokio::time::sleep(next).await;
                }
            }
        }
    }

    async fn try_establish_relay(
        &mut self,
    ) -> Option<(HalfStream, TransportProtocol, RelayAllocation)> {
        let deadline = Instant::now() + self.cfg.runtime.relay_connect_timeout;
        loop {
            if Instant::now() >= deadline || *self.cfg.stop_rx.borrow() {
                return None;
            }
            let allocation = if let Some(pending) = self.pending_relay.take() {
                if pending.expires_at > Utc::now() {
                    pending
                } else {
                    continue;
                }
            } else {
                let Some(signaling) = self.cfg.signaling.read().await.as_ref().cloned() else {
                    tracing::debug!(peer = %self.cfg.peer.node_id, "relay allocation skipped: signaling unavailable");
                    return None;
                };
                let request = RelayAllocateRequest {
                    network_id: self.cfg.network_id.clone(),
                    node_id: self.cfg.own_node_id.clone(),
                    peer_node_id: self.cfg.peer.node_id.clone(),
                    reason: Some("direct path unavailable".to_owned()),
                    preferred_relay_url: self.cfg.relay_url_preference.clone(),
                };
                let value = match signaling
                    .call(
                        requests::RELAY_ALLOCATE,
                        serde_json::to_value(&request).ok()?,
                        Some(&format!("relay-{}", skein_network::crypto::random_nonce())),
                    )
                    .await
                {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::debug!(
                            code = %error.code,
                            message = %error.message,
                            peer = %self.cfg.peer.node_id,
                            "relay allocation failed"
                        );
                        return None;
                    }
                };
                let allocation: RelayAllocation = match serde_json::from_value(value) {
                    Ok(allocation) => allocation,
                    Err(error) => {
                        tracing::debug!(%error, "invalid relay allocation response");
                        return None;
                    }
                };
                if allocation.peer_node_id != self.cfg.peer.node_id {
                    return None;
                }
                allocation
            };
            if self.active_relay_session.as_deref() == Some(&allocation.relay_session_id) {
                return None;
            }
            let (ca_pem, cert_pem, key_pem) = self.cfg.net.tls_material();
            let (ca_pem, cert_pem, key_pem) =
                (ca_pem.to_owned(), cert_pem.to_owned(), key_pem.to_owned());
            let mut relay_urls = Vec::new();
            if let Some(preferred) = &self.cfg.relay_url_preference {
                push_unique_url(&mut relay_urls, preferred);
            }
            push_unique_url(&mut relay_urls, &allocation.relay_url);
            for url in &allocation.fallback_relay_urls {
                push_unique_url(&mut relay_urls, url);
            }
            if let Ok(guard) = self.cfg.relay_candidates.read() {
                for url in guard.iter() {
                    push_unique_url(&mut relay_urls, url);
                }
            }
            let mut last_error: Option<skein_types::SkeinError> = None;
            for relay_url in &relay_urls {
                if Instant::now() >= deadline || *self.cfg.stop_rx.borrow() {
                    break;
                }
                match connect_relay_and_establish_e2e(
                    &self.cfg.net.endpoint,
                    relay_url,
                    &ca_pem,
                    &cert_pem,
                    &key_pem,
                    &self.cfg.own_node_id,
                    &self.cfg.network_id,
                    &allocation,
                    self.cfg.runtime.relay_connect_timeout,
                )
                .await
                {
                    Ok((half, transport)) => return Some((half, transport, allocation)),
                    Err(error) => {
                        tracing::debug!(
                            code = %error.code,
                            message = %error.message,
                            peer = %self.cfg.peer.node_id,
                            relay = %relay_url,
                            "relay connection attempt failed; trying next relay"
                        );
                        last_error = Some(error);
                    }
                }
            }
            last_error.as_ref()?;
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    async fn maintain_active(&mut self, link: &mut LinkHandle, kind: PathKind) -> LinkEnd {
        let tick = self
            .cfg
            .runtime
            .heartbeat_interval
            .min(Duration::from_secs(1))
            .max(Duration::from_millis(150));
        let mut ticker = tokio::time::interval(tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_upgrade_at = Instant::now() + self.cfg.runtime.direct_retry_interval;
        let (bg_tx, mut bg_rx) = mpsc::unbounded_channel::<BackgroundResult>();
        let mut bg_in_flight = false;
        let mut bg_direct = false;
        let mut last_tick = Instant::now();
        loop {
            let event = tokio::select! {
                _ = self.cfg.stop_rx.changed() => MaintainEvent::Stop,
                _ = self.cfg.candidates_rx.changed() => MaintainEvent::Candidates,
                changed = self.cfg.local_change_rx.changed() => {
                    let _ = changed;
                    MaintainEvent::LocalChange
                }
                changed = self.cfg.mode_rx.changed() => {
                    let _ = changed;
                    MaintainEvent::Mode(*self.cfg.mode_rx.borrow())
                }
                packet = self.cfg.outbound_rx.recv() => MaintainEvent::Packet(packet),
                incoming = self.incoming_rx.recv() => MaintainEvent::Incoming(incoming),
                relay = self.cfg.relay_rx.recv() => MaintainEvent::Relay(relay),
                signal = link.signals.recv() => MaintainEvent::Signal(signal),
                changed = link.closed.changed() => {
                    let _ = changed;
                    MaintainEvent::Closed
                }
                _ = ticker.tick() => MaintainEvent::Tick,
                result = bg_rx.recv(), if bg_in_flight => MaintainEvent::Background(result),
            };
            match event {
                MaintainEvent::Stop => return LinkEnd::Shutdown,
                MaintainEvent::Candidates => {
                    let next = self.cfg.candidates_rx.borrow().clone();
                    if next != self.candidates {
                        self.candidates = next;
                        self.renegotiate_pending = true;
                        next_upgrade_at = Instant::now();
                        let current = self.active_kind.unwrap_or(kind);
                        if self.last_emitted_path != PathKind::Connecting {
                            self.last_emitted_path = current;
                            self.publish_peer(current);
                            self.cfg.observer.emit_path_change(PathChangeEvent {
                                network_id: self.cfg.network_id.clone(),
                                node_id: self.cfg.peer.node_id.clone(),
                                change: PathChangeKind::AddressUpdated,
                                previous: current,
                                current,
                                detail: Some("peer candidate addresses updated".to_owned()),
                                occurred_at: Utc::now(),
                            });
                        } else {
                            self.publish_peer(current);
                        }
                    }
                }
                MaintainEvent::LocalChange => {
                    let epoch = *self.cfg.local_change_rx.borrow();
                    if epoch != self.local_epoch {
                        self.local_epoch = epoch;
                        self.renegotiate_pending = true;
                        self.direct_streak = 0;
                        next_upgrade_at = Instant::now();
                        let current = self.active_kind.unwrap_or(kind);
                        if self.last_emitted_path != PathKind::Connecting {
                            self.last_emitted_path = current;
                            self.publish_peer(current);
                            self.cfg.observer.emit_path_change(PathChangeEvent {
                                network_id: self.cfg.network_id.clone(),
                                node_id: self.cfg.peer.node_id.clone(),
                                change: PathChangeKind::AddressUpdated,
                                previous: current,
                                current,
                                detail: Some(
                                    "local network interface candidates changed; renegotiating path"
                                        .to_owned(),
                                ),
                                occurred_at: Utc::now(),
                            });
                        } else {
                            self.publish_peer(current);
                        }
                    }
                }
                MaintainEvent::Mode(mode) => {
                    self.mode = mode;
                    if mode == DirectMode::RelayOnly && kind == PathKind::Direct {
                        return LinkEnd::ModeChanged;
                    }
                    if mode == DirectMode::Auto && kind == PathKind::Relayed {
                        next_upgrade_at = Instant::now();
                    }
                }
                MaintainEvent::Packet(Some(packet)) => {
                    let sent = link.outbound.try_send(LinkFrame::Data(packet)).is_ok();
                    if !sent {
                        tracing::debug!(peer = %self.cfg.peer.node_id, "peer outbound queue full; packet dropped");
                    }
                }
                MaintainEvent::Packet(None) => {}
                MaintainEvent::Incoming(Some(connection)) => {
                    let accept_swap = self.mode == DirectMode::Auto
                        && self.cfg.own_node_id > self.cfg.peer.node_id;
                    if accept_swap {
                        if let Some(attempt) = self.accept_swap_connection(connection).await {
                            return LinkEnd::UpgradedDirect(attempt);
                        }
                        if let Some(attempt) = self.try_accept_incoming_swap(Duration::ZERO).await {
                            return LinkEnd::UpgradedDirect(attempt);
                        }
                    } else {
                        connection
                            .close(quinn::VarInt::from_u32(0), b"unexpected direct connection");
                    }
                }
                MaintainEvent::Incoming(None) => {}
                MaintainEvent::Relay(Some(allocation)) => {
                    if self.active_relay_session.as_deref() != Some(&allocation.relay_session_id) {
                        self.pending_relay = Some(allocation);
                    }
                }
                MaintainEvent::Relay(None) => {}
                MaintainEvent::Signal(Some(LinkSignal::Pong(nonce))) => {
                    self.probe.observe_pong(nonce);
                    self.pings_since_pong = 0;
                    if let Some(rtt) = self.probe.rtt_ms() {
                        self.metrics.rtt_ms = Some(rtt);
                    }
                    if let Some(jitter) = self.probe.jitter_ms() {
                        self.metrics.jitter_ms = Some(jitter);
                    }
                    self.metrics.packet_loss_pct = self.probe.loss_pct();
                    self.publish_peer(kind);
                }
                MaintainEvent::Signal(Some(LinkSignal::Closed))
                | MaintainEvent::Signal(None)
                | MaintainEvent::Closed => {
                    // Make-before-break: the peer may switch to the replacement
                    // path and close this link before we poll our in-flight
                    // direct dial. Wait for that result instead of discarding a
                    // freshly established connection.
                    if bg_in_flight
                        && bg_direct
                        && let Ok(Some(BackgroundResult::Direct(result))) =
                            tokio::time::timeout(self.cfg.runtime.direct_timeout, bg_rx.recv())
                                .await
                        && let Some(attempt) = result
                    {
                        return LinkEnd::UpgradedDirect(attempt);
                    }
                    let swap_wait = if self.renegotiate_pending {
                        self.cfg.runtime.direct_timeout.min(Duration::from_secs(2))
                    } else {
                        Duration::ZERO
                    };
                    if let Some(attempt) = self.try_accept_incoming_swap(swap_wait).await {
                        return LinkEnd::UpgradedDirect(attempt);
                    }
                    return LinkEnd::Closed;
                }
                MaintainEvent::Tick => {
                    let now = Instant::now();
                    let elapsed = now
                        .saturating_duration_since(last_tick)
                        .as_secs_f64()
                        .max(0.001);
                    last_tick = now;
                    let (tx_bytes, rx_bytes, _, _) = link.stats.snapshot();
                    let delta_tx = tx_bytes.saturating_sub(self.last_tx_bytes) as f64;
                    let delta_rx = rx_bytes.saturating_sub(self.last_rx_bytes) as f64;
                    self.last_tx_bytes = tx_bytes;
                    self.last_rx_bytes = rx_bytes;
                    self.metrics.throughput_tx_bps = Some((delta_tx / elapsed) as u64);
                    self.metrics.throughput_rx_bps = Some((delta_rx / elapsed) as u64);
                    if let Some(relay) = &mut self.relay_info {
                        relay.quota_used_bytes = Some(tx_bytes.saturating_add(rx_bytes));
                    }
                    if kind == PathKind::Direct {
                        self.pings_since_pong = self.pings_since_pong.saturating_add(1);
                        if self.pings_since_pong >= self.cfg.runtime.direct_downgrade_misses {
                            self.metrics.packet_loss_pct = Some(100.0);
                            self.publish_peer(kind);
                            return LinkEnd::Degraded;
                        }
                    }
                    let nonce = self.probe.arm();
                    let _ = link.outbound.try_send(LinkFrame::Ping(nonce));
                    self.metrics.packet_loss_pct = self.probe.loss_pct();
                    self.publish_peer(kind);

                    if kind == PathKind::Relayed
                        && self.mode == DirectMode::Auto
                        && !bg_in_flight
                        && Instant::now() >= next_upgrade_at
                    {
                        next_upgrade_at = Instant::now() + self.cfg.runtime.direct_retry_interval;
                        if self.cfg.own_node_id < self.cfg.peer.node_id {
                            let net = Arc::clone(&self.cfg.net);
                            let candidates = self.candidates.clone();
                            let tx = bg_tx.clone();
                            let deadline = self.cfg.runtime.direct_timeout;
                            bg_in_flight = true;
                            bg_direct = false;
                            tokio::spawn(async move {
                                let targets = net.usable_candidate_addrs(&candidates);
                                let mut success = false;
                                if !targets.is_empty() {
                                    let nonce = skein_network::crypto::random_nonce();
                                    let pong = net.register_pong(nonce.clone());
                                    net.punch_wave(&targets, &nonce).await;
                                    tokio::time::sleep(Duration::from_millis(40)).await;
                                    net.punch_wave(&targets, &nonce).await;
                                    success = matches!(
                                        tokio::time::timeout(
                                            deadline.min(Duration::from_millis(350)),
                                            pong,
                                        )
                                        .await,
                                        Ok(Ok(_))
                                    );
                                }
                                let _ = tx.send(BackgroundResult::Probe(success));
                            });
                        }
                    }
                    if kind == PathKind::Direct
                        && self.renegotiate_pending
                        && self.mode == DirectMode::Auto
                        && !bg_in_flight
                        && self.cfg.own_node_id < self.cfg.peer.node_id
                    {
                        self.renegotiate_pending = false;
                        let net = Arc::clone(&self.cfg.net);
                        let candidates = self.candidates.clone();
                        let tx = bg_tx.clone();
                        let peer_id = self.cfg.peer.node_id.clone();
                        let timeout = self.cfg.runtime.direct_timeout;
                        let requested = self.cfg.stop_rx.clone();
                        bg_in_flight = true;
                        bg_direct = true;
                        tokio::spawn(async move {
                            let result = connect_direct_once(
                                &net,
                                &peer_id,
                                &candidates,
                                timeout,
                                requested,
                            )
                            .await;
                            let _ = tx.send(BackgroundResult::Direct(result));
                        });
                    }
                }
                MaintainEvent::Background(Some(BackgroundResult::Probe(success))) => {
                    bg_in_flight = false;
                    bg_direct = false;
                    if success {
                        self.direct_streak = self.direct_streak.saturating_add(1);
                        if self.direct_streak >= self.cfg.runtime.direct_upgrade_threshold
                            && kind == PathKind::Relayed
                            && self.mode == DirectMode::Auto
                        {
                            let net = Arc::clone(&self.cfg.net);
                            let candidates = self.candidates.clone();
                            let tx = bg_tx.clone();
                            let peer_id = self.cfg.peer.node_id.clone();
                            let timeout = self.cfg.runtime.direct_timeout;
                            let requested = self.cfg.stop_rx.clone();
                            bg_in_flight = true;
                            bg_direct = true;
                            tokio::spawn(async move {
                                let result = connect_direct_once(
                                    &net,
                                    &peer_id,
                                    &candidates,
                                    timeout,
                                    requested,
                                )
                                .await;
                                let _ = tx.send(BackgroundResult::Direct(result));
                            });
                        }
                    } else {
                        self.direct_streak = 0;
                    }
                }
                MaintainEvent::Background(Some(BackgroundResult::Direct(result))) => {
                    bg_in_flight = false;
                    bg_direct = false;
                    if let Some(attempt) = result {
                        return LinkEnd::UpgradedDirect(attempt);
                    }
                    self.direct_streak = 0;
                }
                MaintainEvent::Background(None) => {
                    bg_in_flight = false;
                    bg_direct = false;
                }
            }
        }
    }

    async fn wait_retry(&mut self) -> WaitOutcome {
        let delay = self
            .cfg
            .runtime
            .direct_retry_interval
            .min(Duration::from_secs(3))
            .max(Duration::from_millis(100));
        tokio::select! {
            _ = self.cfg.stop_rx.changed() => WaitOutcome::Shutdown,
            _ = tokio::time::sleep(delay) => WaitOutcome::Retry,
            _ = self.cfg.candidates_rx.changed() => {
                self.candidates = self.cfg.candidates_rx.borrow().clone();
                WaitOutcome::Retry
            }
            _ = self.cfg.local_change_rx.changed() => {
                self.local_epoch = *self.cfg.local_change_rx.borrow();
                self.renegotiate_pending = true;
                WaitOutcome::Retry
            }
            changed = self.cfg.mode_rx.changed() => {
                let _ = changed;
                self.mode = *self.cfg.mode_rx.borrow();
                if self.mode == DirectMode::Auto {
                    self.direct_cooldown_until = Instant::now();
                }
                WaitOutcome::Retry
            }
            relay = self.cfg.relay_rx.recv() => {
                if let Some(allocation) = relay {
                    self.pending_relay = Some(allocation);
                    WaitOutcome::Retry
                } else {
                    WaitOutcome::Shutdown
                }
            }
        }
    }

    fn shutdown_peer(&mut self) {
        self.peer_online = false;
        let previous = if self.last_emitted_path == PathKind::Unreachable {
            PathKind::Connecting
        } else {
            self.last_emitted_path
        };
        if self.last_emitted_path != PathKind::Unreachable {
            self.publish_peer(PathKind::Unreachable);
            self.cfg.observer.emit_path_change(PathChangeEvent {
                network_id: self.cfg.network_id.clone(),
                node_id: self.cfg.peer.node_id.clone(),
                change: PathChangeKind::Disconnected,
                previous,
                current: PathKind::Unreachable,
                detail: Some("peer path stopped".to_owned()),
                occurred_at: Utc::now(),
            });
            self.last_emitted_path = PathKind::Unreachable;
        }
    }
}

async fn connect_direct_once(
    net: &Arc<NodeNet>,
    peer_id: &NodeId,
    candidates: &[skein_types::CandidateAddr],
    timeout: Duration,
    stop: watch::Receiver<bool>,
) -> Option<DirectAttempt> {
    let targets = net.usable_candidate_addrs(candidates);
    if targets.is_empty() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    let mut last_punch = Instant::now() - Duration::from_secs(1);
    let mut stop = stop;
    loop {
        if Instant::now() >= deadline || *stop.borrow() {
            return None;
        }
        if last_punch.elapsed() >= Duration::from_millis(80) {
            let nonce = skein_network::crypto::random_nonce();
            net.punch_wave(&targets, &nonce).await;
            last_punch = Instant::now();
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        if let Some(attempt) = race_direct_attempts(
            net,
            peer_id,
            &targets,
            remaining.min(Duration::from_millis(500)),
        )
        .await
        {
            return Some(attempt);
        }
        tokio::select! {
            _ = stop.changed() => return None,
            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
        }
    }
}

async fn race_direct_attempts(
    net: &Arc<NodeNet>,
    peer_id: &NodeId,
    targets: &[std::net::SocketAddr],
    timeout: Duration,
) -> Option<DirectAttempt> {
    if targets.is_empty() || timeout.is_zero() {
        return None;
    }
    let attempt_timeout = timeout
        .min(Duration::from_millis(450))
        .max(Duration::from_millis(50));
    let mut set = JoinSet::new();
    for addr in targets {
        let net = Arc::clone(net);
        let peer_id = peer_id.clone();
        let addr = *addr;
        set.spawn(async move {
            match net.connect_direct(&peer_id, addr, attempt_timeout).await {
                Ok(connection) => match connection.open_bi().await {
                    Ok((send, recv)) => Some((connection, addr, send, recv)),
                    Err(_) => {
                        connection.close(quinn::VarInt::from_u32(0), b"stream open failed");
                        None
                    }
                },
                Err(error) => {
                    tracing::debug!(
                        peer = %peer_id,
                        addr = %addr,
                        code = %error.code,
                        message = %error.message,
                        "direct QUIC attempt failed"
                    );
                    None
                }
            }
        });
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let mut result = None;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, set.join_next()).await {
            Ok(Some(Ok(Some((connection, addr, send, recv))))) => {
                result = Some(DirectAttempt {
                    half: HalfStream {
                        reader: Box::new(recv),
                        writer: Box::new(send),
                    },
                    connection,
                    addr: addr.to_string(),
                });
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    set.abort_all();
    result
}

fn push_unique_url(urls: &mut Vec<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() || urls.iter().any(|existing| existing == trimmed) {
        return;
    }
    urls.push(trimmed.to_owned());
}
