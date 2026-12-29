//! Self-hosted coordination (signaling) server runtime.
//!
//! Listens on QUIC/UDP and TLS/TCP at the same address, supports token-based
//! enrollment before a node certificate exists, and requires mTLS for every
//! subsequent RPC. Coordination never forwards application data; it exchanges
//! candidates, tracks liveness, and issues short-lived relay tickets.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use quinn::VarInt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skein_network::crypto::{
    CertificateAuthority, RelayTicketSigner, derive_node_id, hash_token, node_id_from_cert_der,
    parse_certificates_pem, random_hex, random_nonce, verify_pop, verify_renew_pop,
};
use skein_network::protocol::{
    AddressUpdateRequest, CertRenewRequest, CertRenewResponse, EventSubscribeRequest,
    GoodbyeRequest, HeartbeatRequest, HeartbeatResponse, HelloRequest, KNOWN_CAPABILITIES,
    MAX_CONTROL_FRAME_BYTES, NatObservation, PeerSyncRequest, PeerSyncResponse, ProtocolEnvelope,
    ProtocolResponse, RegisterRequest, RegisterResponse, RelayAllocateRequest, RelayReleaseRequest,
    RelayServerInfo, ServerEvent, ServerInfoRequest, ServerInfoResponse, WelcomeResponse,
    events as event_kinds, intersect_capabilities, negotiate_protocol, read_json_frame, requests,
    write_json_frame,
};
use skein_network::rate_limit::{ConnectionLimiter, rate_limited};
use skein_network::transport::{
    build_quic_server_config, build_server_tls_config, certificate_from_peer_identity, tls_acceptor,
};
use skein_network::udp_mux::UdpMuxSocket;
use skein_network::vip::VirtualIpPool;
use skein_types::{
    CandidateAddr, CandidateKind, ErrorCode, NetworkConfig, NetworkId, NodeId, NodeState,
    RelayAllocation, RelayTicketClaims, SkeinError, SkeinResult,
    version::{AGENT_PROTOCOL_MAX, VERSION},
};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;

use crate::bootstrap::{ServerPaths, load_relay_ticket_signer};
use crate::ca_cutover::{
    load_ca_cutover_state, load_signing_node_ca, node_trust_bundle, server_client_ca_bundle,
    sha256_hex,
};
use crate::cluster::{self, InstanceRecord, PendingRelayRecord, PresenceRecord, WeakState};
use crate::config::ServerConfig;
use crate::metrics::ServerMetrics;
use crate::store::{NodeRecord, NodeRegistration, ServerStore};
use crate::telemetry::TraceRecorder;

const ALPN_COORDINATION: &[u8] = skein_network::protocol::ALPN_AGENT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Quic,
    Tcp,
}

#[derive(Debug, Clone)]
struct PeerAuth {
    node_id: NodeId,
    network_id: NetworkId,
    #[allow(dead_code)]
    tenant_id: String,
}

#[derive(Debug, Clone)]
struct LiveNode {
    node: NodeState,
    last_seen: Instant,
    event_tx: Option<mpsc::UnboundedSender<ServerEvent>>,
    preferred_relay_url: Option<String>,
    trust_anchor_sha256: Option<String>,
    client_cert_sha256: Option<String>,
    issued_cert_sha256: Option<String>,
    issued_ca_sha256: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingRelay {
    claims: RelayTicketClaims,
    ticket: String,
    fallback_relay_urls: Vec<String>,
}

#[derive(Debug, Default)]
struct CoordState {
    seq: u64,
    live: HashMap<NodeId, LiveNode>,
    pending_relays: Vec<PendingRelay>,
    relay_idempotency: HashMap<(NodeId, String), (Instant, RelayAllocation)>,
    last_presence_sync: HashMap<NodeId, Instant>,
}

struct CoordinationInner {
    store: Arc<ServerStore>,
    paths: ServerPaths,
    instance_id: String,
    started_at: chrono::DateTime<Utc>,
    settings: RwLock<Arc<ServerConfig>>,
    network: NetworkConfig,
    pool: VirtualIpPool,
    ca: RwLock<Arc<CertificateAuthority>>,
    ticket_signer: RwLock<Arc<RelayTicketSigner>>,
    state: Mutex<CoordState>,
    relay_allocate_lock: Mutex<()>,
    limiter: RwLock<Arc<ConnectionLimiter>>,
    metrics: Arc<ServerMetrics>,
    weak: Arc<dyn WeakState>,
    trace: TraceRecorder,
    canary_override: RwLock<Option<(bool, u8)>>,
    shutdown: watch::Receiver<bool>,
}

struct CoordinationTls {
    cert_pem: String,
    key_pem: String,
    client_ca_pem: Option<String>,
}

struct ListenerState {
    endpoint: Arc<quinn::Endpoint>,
    tcp_acceptor: Arc<RwLock<Arc<rustls::ServerConfig>>>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    configured_listen: SocketAddr,
    udp_addr: SocketAddr,
    tcp_addr: SocketAddr,
}

impl ListenerState {
    fn stop_accept(&self) {
        let _ = self.stop.send(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct RetiredEndpoint {
    endpoint: Arc<quinn::Endpoint>,
    retired_at: Instant,
}

fn load_coordination_tls(
    config: &ServerConfig,
    ca: &CertificateAuthority,
    paths: &ServerPaths,
) -> SkeinResult<CoordinationTls> {
    let cert_pem =
        std::fs::read_to_string(&config.coordination.tls.cert_file).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot read coordination certificate {}: {error}",
                config.coordination.tls.cert_file
            ))
        })?;
    let key_pem = std::fs::read_to_string(&config.coordination.tls.key_file).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read coordination key {}: {error}",
            config.coordination.tls.key_file
        ))
    })?;
    let client_ca_pem = Some(server_client_ca_bundle(
        paths,
        config.coordination.tls.client_ca_file.as_deref(),
        config.coordination.tls.client_ca_previous_file.as_deref(),
        ca.cert_pem(),
    )?);
    Ok(CoordinationTls {
        cert_pem,
        key_pem,
        client_ca_pem,
    })
}

fn build_coordination_tls(tls: &CoordinationTls) -> SkeinResult<rustls::ServerConfig> {
    build_server_tls_config(
        &tls.cert_pem,
        &tls.key_pem,
        tls.client_ca_pem.as_deref(),
        &[ALPN_COORDINATION],
        true,
    )
}

async fn spawn_coordination_listener(
    inner: &Arc<CoordinationInner>,
    listen: SocketAddr,
    tls: &CoordinationTls,
) -> SkeinResult<ListenerState> {
    let quic_tls = build_coordination_tls(tls)?;
    let quic_config = build_quic_server_config(
        quic_tls,
        Duration::from_secs(30),
        Some(Duration::from_secs(5)),
    )?;
    // Serve QUIC and STUN-like binding probes from the same UDP socket so the
    // observed address is the exact mapping nodes use for direct QUIC.
    let (mux, _binding_events) = UdpMuxSocket::bind(listen).await.map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot bind coordination QUIC listener {listen}: {error}"
        ))
    })?;
    let endpoint = Arc::new(
        quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(quic_config),
            mux,
            Arc::new(quinn::TokioRuntime),
        )
        .map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create coordination QUIC endpoint for {listen}: {error}"
            ))
        })?,
    );
    let udp_addr = endpoint.local_addr().map_err(|error| {
        SkeinError::internal(format!("cannot read coordination UDP address: {error}"))
    })?;
    let tcp_bind = SocketAddr::new(listen.ip(), udp_addr.port());
    let tcp_listener = TcpListener::bind(tcp_bind).await.map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot bind coordination TCP fallback listener {tcp_bind}: {error}"
        ))
    })?;
    let tcp_addr = tcp_listener.local_addr().map_err(|error| {
        SkeinError::internal(format!("cannot read coordination TCP address: {error}"))
    })?;
    let tcp_acceptor = Arc::new(RwLock::new(Arc::new(build_coordination_tls(tls)?)));
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = Vec::new();

    // QUIC accept loop
    {
        let inner = Arc::clone(inner);
        let endpoint = Arc::clone(&endpoint);
        let mut stop_accept = stop_rx.clone();
        let mut shutdown = inner.shutdown.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_accept.changed() => break,
                    _ = shutdown.changed() => break,
                    incoming = endpoint.accept() => {
                        let Some(incoming) = incoming else { break; };
                        let inner = Arc::clone(&inner);
                        tokio::spawn(async move {
                            let remote = incoming.remote_address();
                            let limiter = inner.limiter_snapshot();
                            if let Err(error) = limiter.check_connection(&remote.ip().to_string()) {
                                tracing::warn!(%remote, code = %error.code, "coordination connection rate limited");
                                incoming.refuse();
                                return;
                            }
                            match incoming.await {
                                Ok(connection) => handle_quic_connection(inner, connection, remote).await,
                                Err(error) => tracing::debug!(%remote, %error, "coordination QUIC handshake failed"),
                            }
                        });
                    }
                }
            }
        }));
    }

    // TCP/TLS fallback accept loop; reads the acceptor slot on every accept
    // so certificate rotation takes effect without dropping the listener.
    {
        let inner = Arc::clone(inner);
        let acceptor_slot = Arc::clone(&tcp_acceptor);
        let mut stop_accept = stop_rx.clone();
        let mut shutdown = inner.shutdown.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_accept.changed() => break,
                    _ = shutdown.changed() => break,
                    accepted = tcp_listener.accept() => {
                        let Ok((stream, remote)) = accepted else { break; };
                        let limiter = inner.limiter_snapshot();
                        if let Err(error) = limiter.check_connection(&remote.ip().to_string()) {
                            tracing::warn!(%remote, code = %error.code, "coordination TCP connection rate limited");
                            continue;
                        }
                        let server_config = acceptor_slot
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        let acceptor = tls_acceptor(server_config);
                        let inner = Arc::clone(&inner);
                        tokio::spawn(async move {
                            match acceptor.accept(stream).await {
                                Ok(stream) => handle_tcp_connection(inner, stream, remote).await,
                                Err(error) => tracing::debug!(%remote, %error, "coordination TLS handshake failed"),
                            }
                        });
                    }
                }
            }
        }));
    }

    Ok(ListenerState {
        endpoint,
        tcp_acceptor,
        stop: stop_tx,
        tasks,
        configured_listen: listen,
        udp_addr,
        tcp_addr,
    })
}

fn retire_expired_endpoints(retired: &Arc<Mutex<Vec<RetiredEndpoint>>>, grace: Duration) {
    let Ok(mut guard) = retired.lock() else {
        return;
    };
    guard.retain(|entry| {
        let keep = entry.endpoint.open_connections() > 0 && entry.retired_at.elapsed() < grace;
        if !keep {
            entry
                .endpoint
                .close(VarInt::from_u32(0), b"listener retired");
        }
        keep
    });
}

pub struct CoordinationRuntime {
    inner: Arc<CoordinationInner>,
    listener: AsyncMutex<ListenerState>,
    retired_endpoints: Arc<Mutex<Vec<RetiredEndpoint>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    udp_addr: RwLock<SocketAddr>,
    tcp_addr: RwLock<SocketAddr>,
}

struct ActiveConnectionGuard {
    metrics: Arc<ServerMetrics>,
}

impl ActiveConnectionGuard {
    fn new(metrics: Arc<ServerMetrics>) -> Self {
        metrics
            .coordination_connections
            .fetch_add(1, Ordering::Relaxed);
        Self { metrics }
    }
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.metrics
            .coordination_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

struct EventSubscriptionGuard {
    metrics: Arc<ServerMetrics>,
}

impl EventSubscriptionGuard {
    fn new(metrics: Arc<ServerMetrics>) -> Self {
        metrics.event_subscribers.fetch_add(1, Ordering::Relaxed);
        Self { metrics }
    }
}

impl Drop for EventSubscriptionGuard {
    fn drop(&mut self) {
        self.metrics
            .event_subscribers
            .fetch_sub(1, Ordering::Relaxed);
    }
}

impl CoordinationRuntime {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        config: Arc<ServerConfig>,
        paths: &ServerPaths,
        store: Arc<ServerStore>,
        weak: Arc<dyn WeakState>,
        metrics: Arc<ServerMetrics>,
        trace: TraceRecorder,
        shutdown: watch::Receiver<bool>,
    ) -> SkeinResult<Self> {
        paths.ensure_initialized()?;
        let ca = load_signing_node_ca(paths)?;
        let ticket_signer = load_relay_ticket_signer(paths)?;
        let pool = VirtualIpPool::parse(&config.network.cidr)?;
        let listen: SocketAddr = config.coordination.listen.parse().map_err(|_| {
            SkeinError::validation(format!(
                "invalid coordination.listen address `{}`",
                config.coordination.listen
            ))
        })?;
        let instance_id = config
            .rollout
            .instance_id
            .clone()
            .unwrap_or_else(|| format!("{}-{}", config.region, random_hex(4)));
        let limiter = Arc::new(ConnectionLimiter::new(
            config.limits.max_connections_per_ip_per_minute,
            Duration::from_secs(60),
            10,
            Duration::from_secs(60),
        ));
        let inner = Arc::new(CoordinationInner {
            store,
            paths: paths.clone(),
            instance_id: instance_id.clone(),
            started_at: Utc::now(),
            settings: RwLock::new(Arc::clone(&config)),
            network: config.network.clone(),
            pool,
            ca: RwLock::new(Arc::new(ca)),
            ticket_signer: RwLock::new(Arc::new(ticket_signer)),
            state: Mutex::new(CoordState::default()),
            relay_allocate_lock: Mutex::new(()),
            limiter: RwLock::new(limiter),
            metrics: Arc::clone(&metrics),
            weak: Arc::clone(&weak),
            trace,
            canary_override: RwLock::new(None),
            shutdown: shutdown.clone(),
        });
        inner.apply_canary_state(config.rollout.canary, config.rollout.canary_traffic_percent);
        let tls = load_coordination_tls(&config, &inner.ca_snapshot(), paths)?;
        let listener = spawn_coordination_listener(&inner, listen, &tls).await?;
        let udp_addr = listener.udp_addr;
        let tcp_addr = listener.tcp_addr;
        let retired_endpoints = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();

        // Stale node detector, local presence refresh, and retired endpoint
        // cleanup. Each tick reads the live settings so hot reloads of offline
        // timeouts and drain grace periods take effect without restart.
        {
            let inner = Arc::clone(&inner);
            let retired = Arc::clone(&retired_endpoints);
            let mut stop = shutdown.clone();
            tasks.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(250));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = ticker.tick() => {
                            inner.expire_stale_nodes();
                            inner.reconcile_presence();
                            let grace = Duration::from_secs(inner.settings().rollout.drain_timeout_s);
                            retire_expired_endpoints(&retired, grace);
                        }
                    }
                }
            }));
        }

        // Instance directory heartbeat and shared canary override refresh.
        {
            let inner = Arc::clone(&inner);
            let mut stop = shutdown.clone();
            tasks.push(tokio::spawn(async move {
                let mut last_heartbeat = Instant::now() - Duration::from_secs(3600);
                let mut ticker = tokio::time::interval(Duration::from_millis(250));
                loop {
                    tokio::select! {
                        _ = stop.changed() => break,
                        _ = ticker.tick() => {
                            let interval = Duration::from_secs(
                                inner.settings().shared_state.instance_heartbeat_s.max(1),
                            );
                            if last_heartbeat.elapsed() >= interval {
                                inner.reload_canary_from_shared();
                                inner.publish_instance_heartbeat();
                                last_heartbeat = Instant::now();
                            }
                        }
                    }
                }
            }));
        }
        inner.reload_canary_from_shared();
        inner.publish_instance_heartbeat();

        tracing::info!(
            coordination_udp = %udp_addr,
            coordination_tcp = %tcp_addr,
            network_id = %config.network.network_id,
            instance_id = %instance_id,
            "coordination listener started"
        );
        Ok(Self {
            inner,
            listener: AsyncMutex::new(listener),
            retired_endpoints,
            tasks: Mutex::new(tasks),
            udp_addr: RwLock::new(udp_addr),
            tcp_addr: RwLock::new(tcp_addr),
        })
    }

    pub fn udp_addr(&self) -> SocketAddr {
        *self
            .udp_addr
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn tcp_addr(&self) -> SocketAddr {
        *self
            .tcp_addr
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn online_node_count(&self) -> u32 {
        self.inner.online_count()
    }

    pub fn network_id(&self) -> NetworkId {
        self.inner.network.network_id.clone()
    }

    pub fn instance_id(&self) -> &str {
        &self.inner.instance_id
    }

    pub fn region(&self) -> String {
        self.inner.settings().region.clone()
    }

    pub fn role(&self) -> skein_types::ServerRole {
        self.inner.settings().role
    }

    pub fn config(&self) -> Arc<ServerConfig> {
        self.inner.settings()
    }

    pub fn config_generation(&self) -> u64 {
        self.inner.metrics.config_generation.load(Ordering::Relaxed)
    }

    pub fn is_draining(&self) -> bool {
        self.inner.metrics.draining.load(Ordering::Relaxed)
    }

    pub fn canary_state(&self) -> (bool, u8) {
        self.inner.rollout_state()
    }

    pub fn unacknowledged_nodes(
        &self,
        target_trust_sha256: &str,
        target_ca_sha256: &str,
    ) -> SkeinResult<Vec<NodeId>> {
        self.inner
            .unacknowledged_nodes(target_trust_sha256, target_ca_sha256)
    }

    pub fn relay_directory(&self) -> Vec<RelayServerInfo> {
        self.inner.relay_directory()
    }

    pub fn healthy_coordination_urls(&self, include_self: bool) -> Vec<String> {
        self.inner.healthy_coordination_urls(include_self)
    }

    pub fn node_states(&self) -> SkeinResult<Vec<NodeState>> {
        let persisted = self
            .inner
            .store
            .list_nodes(Some(&self.inner.network.network_id))?;
        let now = Utc::now();
        let ttl = self.inner.presence_ttl();
        let presence = self
            .inner
            .weak
            .list_node_presence(&self.inner.network.network_id, now, ttl)
            .unwrap_or_default();
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(persisted
            .iter()
            .map(|record| {
                if let Some(live) = state.live.get(&record.node_id) {
                    live.node.clone()
                } else if let Some(found) = presence
                    .iter()
                    .find(|presence| presence.node_id == record.node_id)
                {
                    let mut node = found.node.clone();
                    node.online = true;
                    node
                } else {
                    offline_node_state(record)
                }
            })
            .collect())
    }

    pub fn set_canary_state(&self, canary: bool, percent: u8) {
        self.inner.apply_canary_state(canary, percent);
    }

    /// Marks the instance draining or resumes it. Draining rejects new
    /// registrations/hello/relay allocations with redirect details while
    /// existing sessions and heartbeats continue until shutdown.
    pub fn set_draining(&self, draining: bool, reason: Option<&str>) {
        self.inner
            .metrics
            .draining
            .store(draining, Ordering::Relaxed);
        self.inner.metrics.ready.store(!draining, Ordering::Relaxed);
        if draining {
            let (coordination_urls, relay_directory) = self.inner.replacement_endpoints();
            let body = json!({
                "instance_id": self.inner.instance_id,
                "reason": reason.unwrap_or("graceful drain"),
                "retry_after_ms": 1000,
                "coordination_urls": coordination_urls,
                "relay_directory": relay_directory,
            });
            for (node_id, tx) in self.inner.event_recipients() {
                let event = ServerEvent {
                    seq: Utc::now().timestamp_millis().max(0) as u64,
                    kind: event_kinds::SERVER_DRAINING.to_owned(),
                    body: body.clone(),
                };
                if tx.send(event).is_err() {
                    self.inner.clear_event_sender(&node_id, &tx);
                }
            }
            tracing::info!(
                instance_id = %self.inner.instance_id,
                reason = reason.unwrap_or("graceful drain"),
                "coordination instance entering drain"
            );
        } else {
            tracing::info!(
                instance_id = %self.inner.instance_id,
                "coordination instance drain cancelled"
            );
        }
        self.inner.publish_instance_heartbeat();
    }

    /// Applies a validated runtime configuration. TLS material and ticket keys
    /// are reloaded from disk, listeners are rebound without closing existing
    /// connections, and limits/rollout settings take effect immediately.
    pub async fn apply_config(&self, new_config: &ServerConfig) -> SkeinResult<()> {
        let new_config = Arc::new(new_config.clone());
        let new_ca = Arc::new(load_signing_node_ca(&self.inner.paths)?);
        let new_ticket_signer = Arc::new(load_relay_ticket_signer(&self.inner.paths)?);
        let tls = load_coordination_tls(&new_config, &new_ca, &self.inner.paths)?;
        let new_listen: SocketAddr = new_config.coordination.listen.parse().map_err(|_| {
            SkeinError::validation(format!(
                "invalid coordination.listen address `{}`",
                new_config.coordination.listen
            ))
        })?;

        let mut listener_guard = self.listener.lock().await;
        if listener_guard.configured_listen != new_listen {
            let new_listener = spawn_coordination_listener(&self.inner, new_listen, &tls).await?;
            let old = std::mem::replace(&mut *listener_guard, new_listener);
            if let Ok(mut retired) = self.retired_endpoints.lock() {
                retired.push(RetiredEndpoint {
                    endpoint: Arc::clone(&old.endpoint),
                    retired_at: Instant::now(),
                });
            }
            old.stop_accept();
            *self
                .udp_addr
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = listener_guard.udp_addr;
            *self
                .tcp_addr
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = listener_guard.tcp_addr;
        } else {
            let quic_tls = build_coordination_tls(&tls)?;
            let quic_config = build_quic_server_config(
                quic_tls,
                Duration::from_secs(30),
                Some(Duration::from_secs(5)),
            )?;
            listener_guard.endpoint.set_server_config(Some(quic_config));
            let tcp_tls = build_coordination_tls(&tls)?;
            if let Ok(mut slot) = listener_guard.tcp_acceptor.write() {
                *slot = Arc::new(tcp_tls);
            }
        }
        drop(listener_guard);

        if let Ok(mut slot) = self.inner.settings.write() {
            *slot = Arc::clone(&new_config);
        }
        if let Ok(mut slot) = self.inner.ca.write() {
            *slot = new_ca;
        }
        if let Ok(mut slot) = self.inner.ticket_signer.write() {
            *slot = new_ticket_signer;
        }
        if let Ok(mut slot) = self.inner.limiter.write() {
            *slot = Arc::new(ConnectionLimiter::new(
                new_config.limits.max_connections_per_ip_per_minute,
                Duration::from_secs(60),
                10,
                Duration::from_secs(60),
            ));
        }
        self.inner.refresh_canary_after_reload();
        self.inner.publish_instance_heartbeat();
        Ok(())
    }

    pub async fn stop(&self) {
        let live_ids: Vec<NodeId> = self
            .inner
            .state
            .lock()
            .map(|state| state.live.keys().cloned().collect())
            .unwrap_or_default();
        for node_id in live_ids {
            self.inner.remove_presence_if_owned(&node_id);
        }
        let listener = self.listener.lock().await;
        listener.stop_accept();
        listener
            .endpoint
            .close(VarInt::from_u32(0), b"server shutting down");
        drop(listener);
        if let Ok(mut retired) = self.retired_endpoints.lock() {
            for entry in retired.drain(..) {
                entry
                    .endpoint
                    .close(VarInt::from_u32(0), b"server shutting down");
            }
        }
        let handles = self
            .tasks
            .lock()
            .ok()
            .map(|mut tasks| std::mem::take(&mut *tasks))
            .unwrap_or_default();
        for handle in handles {
            handle.abort();
            let _ = handle.await;
        }
    }

    pub fn revoke_node(&self, node_id: &NodeId) -> SkeinResult<NodeRecord> {
        let record = self.inner.store.revoke_node(node_id)?;
        self.inner.remove_presence_if_owned(node_id);
        let mut removed = false;
        let mut event_tx = None;
        if let Ok(mut state) = self.inner.state.lock()
            && let Some(live) = state.live.remove(node_id)
        {
            removed = true;
            event_tx = live.event_tx;
            let removed_pending: Vec<String> = state
                .pending_relays
                .iter()
                .filter(|pending| {
                    pending.claims.node_a == *node_id || pending.claims.node_b == *node_id
                })
                .map(|pending| pending.claims.relay_session_id.clone())
                .collect();
            state.pending_relays.retain(|pending| {
                pending.claims.node_a != *node_id && pending.claims.node_b != *node_id
            });
            for session_id in removed_pending {
                let _ = self.inner.weak.remove_pending_relay(&session_id);
            }
            state.seq = state.seq.saturating_add(1);
        }
        if let Some(tx) = event_tx {
            let _ = tx.send(ServerEvent {
                seq: Utc::now().timestamp_millis().max(0) as u64,
                kind: event_kinds::REVOKED.to_owned(),
                body: json!({ "node_id": node_id }),
            });
        }
        if removed {
            self.inner.broadcast_peer_update();
        }
        let _ = self.inner.store.record_audit(
            "admin",
            "node.revoke",
            Some(node_id.as_str()),
            "success",
            None,
        );
        Ok(record)
    }

    /// Re-evaluates group-derived peer visibility for every live node after
    /// an admin group mutation. Disallowed pending relays are revoked so the
    /// server cannot pair nodes that no longer share a mesh group.
    pub fn notify_mesh_groups_changed(&self) {
        self.inner.prune_disallowed_pending_relays();
        self.inner.broadcast_peer_update();
    }
}

impl CoordinationInner {
    fn settings(&self) -> Arc<ServerConfig> {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn limiter_snapshot(&self) -> Arc<ConnectionLimiter> {
        self.limiter
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn ca_snapshot(&self) -> Arc<CertificateAuthority> {
        self.ca
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn ticket_signer_snapshot(&self) -> Arc<RelayTicketSigner> {
        self.ticket_signer
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn presence_ttl(&self) -> Duration {
        Duration::from_secs(self.settings().shared_state.instance_ttl_s.max(2))
    }

    fn rollout_state(&self) -> (bool, u8) {
        if let Some(overridden) = *self
            .canary_override
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            return overridden;
        }
        let settings = self.settings();
        (
            settings.rollout.canary,
            settings.rollout.canary_traffic_percent,
        )
    }

    fn apply_canary_state(&self, canary: bool, percent: u8) {
        let percent = percent.min(100);
        *self
            .canary_override
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((canary, percent));
        self.metrics
            .canary_traffic_percent
            .store(u32::from(percent), Ordering::Relaxed);
    }

    fn reload_canary_from_shared(&self) {
        let key = format!("rollout:{}", self.instance_id);
        if let Ok(Some(raw)) = self.store.get_meta(&key)
            && let Ok(value) = serde_json::from_str::<Value>(&raw)
        {
            let canary = value
                .get("canary")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let percent = value
                .get("percent")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(100) as u8;
            self.apply_canary_state(canary, percent);
        }
    }

    fn refresh_canary_after_reload(&self) {
        let key = format!("rollout:{}", self.instance_id);
        if self.store.get_meta(&key).ok().flatten().is_none() {
            let settings = self.settings();
            self.apply_canary_state(
                settings.rollout.canary,
                settings.rollout.canary_traffic_percent,
            );
        } else {
            self.reload_canary_from_shared();
        }
    }

    fn publish_instance_heartbeat(&self) {
        let settings = self.settings();
        let (canary, percent) = self.rollout_state();
        let status = if self.metrics.draining.load(Ordering::Relaxed) {
            "draining"
        } else {
            "ready"
        };
        let record = InstanceRecord {
            instance_id: self.instance_id.clone(),
            region: settings.region.clone(),
            role: settings.role,
            version: skein_types::version::VERSION.to_owned(),
            coordination_url: settings.rollout.advertise_coordination_url.clone(),
            relay_url: settings
                .relay
                .as_ref()
                .map(|relay| relay.advertise_url.clone()),
            canary,
            canary_traffic_percent: percent,
            status: status.to_owned(),
            max_sessions: settings.relay.as_ref().map(|relay| relay.max_sessions),
            active_sessions: self.metrics.relay_active_sessions.load(Ordering::Relaxed),
            started_at: self.started_at,
            last_heartbeat: Utc::now(),
        };
        if let Err(error) = self.weak.upsert_instance(&record) {
            tracing::warn!(
                code = %error.code,
                "cannot publish coordination instance heartbeat"
            );
        }
    }

    fn healthy_coordination_urls(&self, include_self: bool) -> Vec<String> {
        let settings = self.settings();
        let instances = self
            .weak
            .list_instances(Utc::now(), self.presence_ttl())
            .unwrap_or_default();
        cluster::coordination_urls(&settings, &self.instance_id, &instances, include_self)
    }

    fn relay_loads(&self) -> Vec<cluster::RelayLoadRecord> {
        self.weak
            .list_relay_loads(Utc::now(), self.presence_ttl())
            .unwrap_or_default()
    }

    fn relay_directory(&self) -> Vec<RelayServerInfo> {
        let settings = self.settings();
        let dynamic = self.relay_loads();
        cluster::build_relay_candidates(&settings, &dynamic)
            .into_iter()
            .map(|candidate| RelayServerInfo {
                relay_id: candidate.relay_id,
                url: candidate.url,
                region: Some(candidate.region),
                max_sessions: Some(candidate.max_sessions),
                active_sessions: Some(candidate.active_sessions),
                weight: Some(candidate.weight),
                priority: Some(candidate.priority),
            })
            .collect()
    }

    fn relay_info(&self) -> Option<RelayServerInfo> {
        let settings = self.settings();
        let dynamic = self.relay_loads();
        cluster::select_relay(&settings, &dynamic, None)
            .ok()
            .map(|selection| RelayServerInfo {
                relay_id: selection.primary.relay_id,
                url: selection.primary.url,
                region: Some(selection.primary.region),
                max_sessions: Some(selection.primary.max_sessions),
                active_sessions: Some(selection.primary.active_sessions),
                weight: Some(selection.primary.weight),
                priority: Some(selection.primary.priority),
            })
    }

    fn replacement_endpoints(&self) -> (Vec<String>, Vec<RelayServerInfo>) {
        (
            self.healthy_coordination_urls(false),
            self.relay_directory(),
        )
    }

    fn availability_error(&self, reason: &str, message: &str) -> SkeinError {
        let (coordination_urls, relay_directory) = self.replacement_endpoints();
        SkeinError::unavailable(message)
            .with_retryable(true)
            .with_details(json!({
                "reason": reason,
                "retry_after_ms": 1000,
                "coordination_urls": coordination_urls,
                "relay_directory": relay_directory,
            }))
    }

    fn admission_check(&self, node_id: &NodeId) -> SkeinResult<()> {
        if self.metrics.draining.load(Ordering::Relaxed) {
            return Err(self.availability_error(
                "draining",
                "coordination instance is draining; reconnect to a healthy instance",
            ));
        }
        let (canary, percent) = self.rollout_state();
        if canary && !cluster::canary_admits(node_id, &self.instance_id, percent) {
            self.metrics
                .canary_rejections_total
                .fetch_add(1, Ordering::Relaxed);
            return Err(self.availability_error(
                "canary_rollout",
                "canary instance skipped this node; use a stable coordination endpoint",
            ));
        }
        Ok(())
    }

    fn peer_is_online(&self, node_id: &NodeId, now: chrono::DateTime<Utc>) -> bool {
        if self
            .state
            .lock()
            .map(|state| state.live.contains_key(node_id))
            .unwrap_or(false)
        {
            return true;
        }
        self.weak
            .get_node_presence(node_id, now, self.presence_ttl())
            .ok()
            .flatten()
            .is_some()
    }

    fn event_recipients(&self) -> Vec<(NodeId, mpsc::UnboundedSender<ServerEvent>)> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .live
            .iter()
            .filter_map(|(node_id, live)| live.event_tx.clone().map(|tx| (node_id.clone(), tx)))
            .collect()
    }

    fn build_peer_sync(&self, for_node: &NodeId) -> SkeinResult<PeerSyncResponse> {
        let settings = self.settings();
        let persisted = self.store.list_nodes(Some(&self.network.network_id))?;
        let visibility = self
            .store
            .mesh_visibility(&self.network.network_id, for_node)?;
        let group_version = self.store.network_group_version(&self.network.network_id)?;
        let now = Utc::now();
        let ttl = self.presence_ttl();
        let presence = self
            .weak
            .list_node_presence(&self.network.network_id, now, ttl)
            .unwrap_or_default();
        let (local_seq, live_snapshot, local_pending) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.seq, state.live.clone(), state.pending_relays.clone())
        };
        // Local liveness events and shared group membership changes both
        // advance the snapshot version. Group mutations increment the store
        // counter atomically, so heartbeat/peer.sync on any coordination
        // instance observe the change even when no local event was broadcast.
        let state_seq = local_seq.saturating_add(group_version);
        let self_state = live_snapshot
            .get(for_node)
            .map(|live| live.node.clone())
            .or_else(|| {
                presence
                    .iter()
                    .find(|presence| &presence.node_id == for_node)
                    .map(|presence| presence.node.clone())
            })
            .or_else(|| {
                persisted
                    .iter()
                    .find(|node| &node.node_id == for_node)
                    .map(offline_node_state)
            })
            .ok_or_else(|| SkeinError::new(ErrorCode::NotFound, "node is not registered"))?;
        let mut peers = Vec::new();
        for record in &persisted {
            if &record.node_id == for_node || !visibility.allows(&record.node_id) {
                continue;
            }
            let node = live_snapshot
                .get(&record.node_id)
                .map(|live| live.node.clone())
                .or_else(|| {
                    presence
                        .iter()
                        .find(|presence| presence.node_id == record.node_id)
                        .map(|presence| {
                            let mut node = presence.node.clone();
                            node.online = true;
                            node
                        })
                })
                .unwrap_or_else(|| offline_node_state(record));
            peers.push(node);
        }
        peers.sort_by(|left, right| left.node_name.cmp(&right.node_name));
        let mut pending_relays = Vec::new();
        let mut seen_sessions = HashSet::new();
        for pending in local_pending {
            if pending.claims.expires_at > now
                && (pending.claims.node_a == *for_node || pending.claims.node_b == *for_node)
                && pending_peer_for(&pending.claims, for_node)
                    .is_some_and(|peer| visibility.allows(peer))
                && seen_sessions.insert(pending.claims.relay_session_id.clone())
            {
                pending_relays.push(allocation_for(
                    &pending.claims,
                    &pending.ticket,
                    for_node,
                    &pending.fallback_relay_urls,
                    None,
                ));
            }
        }
        for pending in self
            .weak
            .list_pending_relays(for_node, now)
            .unwrap_or_default()
        {
            if pending_peer_for(&pending.claims, for_node)
                .is_some_and(|peer| visibility.allows(peer))
                && seen_sessions.insert(pending.claims.relay_session_id.clone())
            {
                pending_relays.push(allocation_for(
                    &pending.claims,
                    &pending.ticket,
                    for_node,
                    &pending.fallback_relay_urls,
                    None,
                ));
            }
        }
        Ok(PeerSyncResponse {
            state_seq,
            network: self.network.clone(),
            self_node: self_state,
            peers,
            server_role: settings.role,
            relay: self.relay_info(),
            pending_relays,
            resync_required: false,
            coordination_urls: self.healthy_coordination_urls(true),
            relay_directory: self.relay_directory(),
        })
    }

    fn broadcast_peer_update(&self) {
        let recipients = self.event_recipients();
        self.metrics
            .online_nodes
            .store(self.online_count(), Ordering::Relaxed);
        for (node_id, tx) in recipients {
            if let Ok(snapshot) = self.build_peer_sync(&node_id)
                && let Ok(body) = serde_json::to_value(&snapshot)
            {
                let event = ServerEvent {
                    seq: snapshot.state_seq,
                    kind: event_kinds::PEER_UPDATE.to_owned(),
                    body,
                };
                ServerMetrics::inc(&self.metrics.peer_updates_total);
                if tx.send(event).is_err() {
                    self.clear_event_sender(&node_id, &tx);
                }
            }
        }
    }

    fn prune_disallowed_pending_relays(&self) {
        let now = Utc::now();
        let (local_pending, live_ids) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                state.pending_relays.clone(),
                state.live.keys().cloned().collect::<Vec<_>>(),
            )
        };
        let mut disallowed = HashSet::new();
        for pending in &local_pending {
            let allowed = self
                .store
                .mesh_pair_allowed(
                    &self.network.network_id,
                    &pending.claims.node_a,
                    &pending.claims.node_b,
                )
                .unwrap_or(false);
            if !allowed {
                disallowed.insert(pending.claims.relay_session_id.clone());
            }
        }
        if !disallowed.is_empty()
            && let Ok(mut state) = self.state.lock()
        {
            state
                .pending_relays
                .retain(|pending| !disallowed.contains(&pending.claims.relay_session_id));
        }
        for node_id in live_ids {
            for pending in self
                .weak
                .list_pending_relays(&node_id, now)
                .unwrap_or_default()
            {
                let allowed = self
                    .store
                    .mesh_pair_allowed(
                        &self.network.network_id,
                        &pending.claims.node_a,
                        &pending.claims.node_b,
                    )
                    .unwrap_or(false);
                if !allowed {
                    disallowed.insert(pending.claims.relay_session_id.clone());
                }
            }
        }
        for session_id in disallowed {
            let _ = self.weak.remove_pending_relay(&session_id);
        }
    }

    fn clear_event_sender(&self, node_id: &NodeId, tx: &mpsc::UnboundedSender<ServerEvent>) {
        if let Ok(mut state) = self.state.lock()
            && let Some(live) = state.live.get_mut(node_id)
            && live
                .event_tx
                .as_ref()
                .is_some_and(|current| current.same_channel(tx))
        {
            live.event_tx = None;
        }
    }

    fn online_count(&self) -> u32 {
        self.state
            .lock()
            .map(|state| state.live.len() as u32)
            .unwrap_or(0)
    }

    fn unacknowledged_nodes(
        &self,
        target_trust_sha256: &str,
        target_ca_sha256: &str,
    ) -> SkeinResult<Vec<NodeId>> {
        let persisted = self.store.list_nodes(Some(&self.network.network_id))?;
        let known_ids: HashSet<NodeId> = persisted
            .iter()
            .map(|record| record.node_id.clone())
            .collect();
        let mut pending: BTreeSet<NodeId> = persisted
            .into_iter()
            .filter(|record| !record.revoked)
            .map(|record| record.node_id)
            .collect();
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (node_id, live) in &state.live {
            let trust_ok = live.trust_anchor_sha256.as_deref() == Some(target_trust_sha256);
            let cert_ok = live.issued_cert_sha256.is_some()
                && live.client_cert_sha256.is_some()
                && live.client_cert_sha256 == live.issued_cert_sha256
                && live.issued_ca_sha256.as_deref() == Some(target_ca_sha256);
            if trust_ok && cert_ok {
                pending.remove(node_id);
            } else if !known_ids.contains(node_id) {
                pending.insert(node_id.clone());
            }
        }
        Ok(pending.into_iter().collect())
    }

    fn send_event_to_node(&self, node_id: &NodeId, event: ServerEvent) {
        let tx = self.state.lock().ok().and_then(|state| {
            state
                .live
                .get(node_id)
                .and_then(|live| live.event_tx.clone())
        });
        if let Some(tx) = tx
            && tx.send(event).is_err()
        {
            self.clear_event_sender(node_id, &tx);
        }
    }

    fn mark_offline(&self, node_id: &NodeId, reason: &str) {
        let removed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let removed = state.live.remove(node_id).is_some();
            state.last_presence_sync.remove(node_id);
            if removed {
                state.pending_relays.retain(|pending| {
                    pending.claims.node_a != *node_id && pending.claims.node_b != *node_id
                });
                state.seq = state.seq.saturating_add(1);
            }
            removed
        };
        self.remove_presence_if_owned(node_id);
        if removed {
            tracing::info!(node = %node_id, reason, "node marked offline");
            self.broadcast_peer_update();
        }
    }

    fn remove_presence_if_owned(&self, node_id: &NodeId) {
        if let Ok(Some(presence)) =
            self.weak
                .get_node_presence(node_id, Utc::now(), self.presence_ttl())
            && presence.instance_id != self.instance_id
        {
            return;
        }
        let _ = self.weak.remove_node_presence(node_id);
    }

    fn expire_stale_nodes(&self) {
        let settings = self.settings();
        let timeout = Duration::from_secs(settings.rollout.node_offline_timeout_s);
        let stale: Vec<NodeId> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .live
                .iter()
                .filter(|(_, live)| live.last_seen.elapsed() > timeout)
                .map(|(node_id, _)| node_id.clone())
                .collect()
        };
        for node_id in stale {
            self.mark_offline(&node_id, "heartbeat timeout");
        }
        // prune expired pending relay allocations and idempotency entries
        if let Ok(mut state) = self.state.lock() {
            let now = Utc::now();
            let ticket_ttl = Duration::from_secs(settings.rollout.relay_ticket_ttl_s);
            state
                .pending_relays
                .retain(|pending| pending.claims.expires_at > now);
            state
                .relay_idempotency
                .retain(|_, (created, _)| created.elapsed() < ticket_ttl);
        }
        let _ = self.weak.prune(Utc::now(), self.presence_ttl());
        self.limiter_snapshot().prune();
    }

    fn reconcile_presence(&self) {
        let interval =
            Duration::from_secs(self.settings().shared_state.instance_heartbeat_s.max(1));
        let stale_timeout =
            Duration::from_secs(self.settings().rollout.node_offline_timeout_s.max(2));
        let to_publish: Vec<(NodeId, NodeState)> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut publish = Vec::new();
            for (node_id, live) in &state.live {
                if live.last_seen.elapsed() > stale_timeout {
                    continue;
                }
                let due = state
                    .last_presence_sync
                    .get(node_id)
                    .map(|last| last.elapsed() >= interval)
                    .unwrap_or(true);
                if due {
                    publish.push((node_id.clone(), live.node.clone()));
                }
            }
            for (node_id, _) in &publish {
                state
                    .last_presence_sync
                    .insert(node_id.clone(), Instant::now());
            }
            publish
        };
        let now = Utc::now();
        for (node_id, node) in to_publish {
            if let Err(error) = self.weak.set_node_presence(&PresenceRecord {
                node_id,
                network_id: self.network.network_id.clone(),
                instance_id: self.instance_id.clone(),
                node,
                last_seen: now,
            }) {
                tracing::warn!(
                    code = %error.code,
                    "cannot refresh node presence in shared state"
                );
            }
        }
    }

    fn publish_presence(&self, node: NodeState) {
        let node_id = node.node_id.clone();
        let record = PresenceRecord {
            node_id: node_id.clone(),
            network_id: self.network.network_id.clone(),
            instance_id: self.instance_id.clone(),
            node,
            last_seen: Utc::now(),
        };
        if let Err(error) = self.weak.set_node_presence(&record) {
            tracing::warn!(
                code = %error.code,
                "cannot publish node presence to shared state"
            );
        }
        if let Ok(mut state) = self.state.lock() {
            state.last_presence_sync.insert(node_id, Instant::now());
        }
    }
}

fn offline_node_state(record: &NodeRecord) -> NodeState {
    NodeState {
        network_id: record.network_id.clone(),
        node_id: record.node_id.clone(),
        node_name: record.node_name.clone(),
        tenant_id: record.tenant_id.clone(),
        virtual_ip: Some(record.virtual_ip.clone()),
        online: false,
        capabilities: record.capabilities.clone(),
        candidates: Vec::new(),
        observed_addr: None,
        nat_type: None,
        agent_version: None,
        cert_not_after: Some(record.cert_not_after),
        updated_at: record.updated_at,
    }
}

fn normalize_candidates(candidates: &[CandidateAddr]) -> Vec<CandidateAddr> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for candidate in candidates {
        if candidate.addr.parse::<SocketAddr>().is_err() {
            continue;
        }
        let key = (candidate.kind, candidate.addr.clone());
        if seen.insert(key) {
            result.push(candidate.clone());
        }
    }
    result
}

fn classify_nat(
    own_observed: Option<SocketAddr>,
    observations: &[NatObservation],
    candidates: &[CandidateAddr],
    listen_port: Option<u16>,
) -> Option<String> {
    // Deduplicate by observer, then treat our own QUIC observation as an
    // additional point only when it is not already among the reported ones.
    let mut observed_by_observer: HashMap<&str, SocketAddr> = HashMap::new();
    for observation in observations.iter().take(8) {
        let Ok(addr) = observation.observed_addr.trim().parse::<SocketAddr>() else {
            continue;
        };
        if addr.ip().is_unspecified() || addr.ip().is_multicast() {
            continue;
        }
        observed_by_observer.insert(observation.observer.as_str(), addr);
    }
    let mut observed: Vec<SocketAddr> = observed_by_observer.into_values().collect();
    if let Some(own) = own_observed
        && !own.ip().is_unspecified()
        && !observed.contains(&own)
    {
        observed.push(own);
    }
    if observed.is_empty() {
        return None;
    }
    let host_addrs: Vec<SocketAddr> = candidates
        .iter()
        .filter(|candidate| candidate.kind == CandidateKind::Host)
        .filter_map(|candidate| candidate.addr.parse::<SocketAddr>().ok())
        .collect();
    let host_exact = |addr: &SocketAddr| host_addrs.iter().any(|host| host == addr);
    let host_ip_matches = |addr: &SocketAddr| host_addrs.iter().any(|host| host.ip() == addr.ip());
    if observed.len() >= 2 {
        let first = observed[0];
        if observed.iter().all(|addr| *addr == first) {
            return Some(if host_exact(&first) {
                "open".to_owned()
            } else {
                "cone".to_owned()
            });
        }
        return Some("symmetric".to_owned());
    }
    let addr = observed[0];
    if host_exact(&addr) {
        return Some("open".to_owned());
    }
    if host_ip_matches(&addr) || listen_port.is_some_and(|port| port == addr.port()) {
        // Single-observer heuristics: port preservation or a matching local
        // address strongly suggests endpoint-independent mapping.
        return Some("cone".to_owned());
    }
    Some("unknown".to_owned())
}

fn authenticate_peer(
    inner: &CoordinationInner,
    peer_cert: Option<&[u8]>,
    remote: SocketAddr,
    _transport: TransportKind,
) -> SkeinResult<Option<PeerAuth>> {
    let Some(cert) = peer_cert else {
        return Ok(None);
    };
    let node_id = match node_id_from_cert_der(cert) {
        Ok(node_id) => node_id,
        Err(_) => {
            inner
                .limiter_snapshot()
                .record_failure(&remote.ip().to_string());
            ServerMetrics::inc(&inner.metrics.auth_failures_total);
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "invalid node certificate",
            ));
        }
    };
    let record = match inner.store.get_node(&node_id) {
        Ok(record) => record,
        Err(_) => {
            inner
                .limiter_snapshot()
                .record_failure(&remote.ip().to_string());
            ServerMetrics::inc(&inner.metrics.auth_failures_total);
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node certificate is not registered",
            ));
        }
    };
    if record.revoked {
        ServerMetrics::inc(&inner.metrics.auth_failures_total);
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "node has been revoked",
        ));
    }
    if record.network_id != inner.network.network_id {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "node belongs to a different network",
        ));
    }
    Ok(Some(PeerAuth {
        node_id,
        network_id: record.network_id,
        tenant_id: record.tenant_id,
    }))
}

async fn handle_quic_connection(
    inner: Arc<CoordinationInner>,
    connection: quinn::Connection,
    remote: SocketAddr,
) {
    let _connection_guard = ActiveConnectionGuard::new(Arc::clone(&inner.metrics));
    let peer_cert = certificate_from_peer_identity(connection.peer_identity()).ok();
    let auth = match authenticate_peer(&inner, peer_cert.as_deref(), remote, TransportKind::Quic) {
        Ok(auth) => auth,
        Err(_) => {
            connection.close(VarInt::from_u32(0x01), b"auth_failed");
            return;
        }
    };
    let mut stop = inner.shutdown.clone();
    loop {
        tokio::select! {
            _ = stop.changed() => {
                connection.close(VarInt::from_u32(0x00), b"server draining");
                break;
            }
            accepted = connection.accept_bi() => {
                match accepted {
                    Ok((send, recv)) => {
                        let inner = Arc::clone(&inner);
                        let auth = auth.clone();
                        tokio::spawn(async move {
                            handle_quic_bi(inner, send, recv, auth, remote).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        }
    }
    let _ = connection.closed().await;
}

async fn handle_quic_bi(
    inner: Arc<CoordinationInner>,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    auth: Option<PeerAuth>,
    remote: SocketAddr,
) {
    let envelope =
        match read_json_frame::<_, ProtocolEnvelope>(&mut recv, MAX_CONTROL_FRAME_BYTES).await {
            Ok(Some(envelope)) => envelope,
            Ok(None) => return,
            Err(error) => {
                let response = ProtocolResponse::failure("unknown", error);
                let _ = write_json_frame(&mut send, &response).await;
                return;
            }
        };
    if envelope.kind == requests::EVENTS_SUBSCRIBE {
        handle_quic_events(&inner, send, recv, envelope, auth, remote).await;
        return;
    }
    let response = process_request(
        &inner,
        &envelope,
        auth.as_ref(),
        remote,
        TransportKind::Quic,
    );
    let _ = write_json_frame(&mut send, &response).await;
    let _ = send.finish();
}

async fn handle_quic_events(
    inner: &Arc<CoordinationInner>,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    envelope: ProtocolEnvelope,
    auth: Option<PeerAuth>,
    remote: SocketAddr,
) {
    let message_id = envelope.message_id.clone();
    let Some(auth) = auth else {
        let response = ProtocolResponse::failure(
            message_id,
            SkeinError::new(ErrorCode::AuthFailed, "events.subscribe requires mTLS"),
        );
        let _ = write_json_frame(&mut send, &response).await;
        return;
    };
    let request = match envelope.parse_body::<EventSubscribeRequest>() {
        Ok(request) => request,
        Err(error) => {
            let _ =
                write_json_frame(&mut send, &ProtocolResponse::failure(message_id, error)).await;
            return;
        }
    };
    if request.node_id != auth.node_id || request.network_id != inner.network.network_id {
        let _ = write_json_frame(
            &mut send,
            &ProtocolResponse::failure(
                message_id,
                SkeinError::new(ErrorCode::AuthFailed, "subscription identity mismatch"),
            ),
        )
        .await;
        return;
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerEvent>();
    let subscribed = {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(live) = state.live.get_mut(&auth.node_id) {
            live.event_tx = Some(tx.clone());
            true
        } else {
            false
        }
    };
    if !subscribed {
        let _ = write_json_frame(
            &mut send,
            &ProtocolResponse::failure(
                message_id,
                SkeinError::unavailable("node must complete hello before subscribing"),
            ),
        )
        .await;
        return;
    }
    let _subscription_guard = EventSubscriptionGuard::new(Arc::clone(&inner.metrics));
    let subscribe_response = ProtocolResponse::success_or_failure(
        message_id,
        json!({ "subscribed": true, "last_seq": request.last_seq }),
    );
    if let Err(error) = write_json_frame(&mut send, &subscribe_response).await {
        tracing::debug!(%remote, code = %error.code, "failed to acknowledge event subscription");
        return;
    }
    if let Ok(snapshot) = inner.build_peer_sync(&auth.node_id) {
        let _ = tx.send(ServerEvent {
            seq: snapshot.state_seq,
            kind: event_kinds::PEER_UPDATE.to_owned(),
            body: serde_json::to_value(snapshot).unwrap_or(Value::Null),
        });
    }
    let mut stop = inner.shutdown.clone();
    let mut discard = [0_u8; 64];
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            event = rx.recv() => {
                let Some(event) = event else { break; };
                if write_json_frame(&mut send, &event).await.is_err() {
                    break;
                }
            }
            read = recv.read(&mut discard) => {
                match read {
                    Ok(Some(_)) => continue,
                    _ => break,
                }
            }
        }
    }
    inner.clear_event_sender(&auth.node_id, &tx);
    let _ = send.finish();
}

async fn handle_tcp_connection(
    inner: Arc<CoordinationInner>,
    stream: tokio_rustls::server::TlsStream<TcpStream>,
    remote: SocketAddr,
) {
    let _connection_guard = ActiveConnectionGuard::new(Arc::clone(&inner.metrics));
    let peer_cert = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .map(|cert| cert.as_ref().to_vec());
    let auth = match authenticate_peer(&inner, peer_cert.as_deref(), remote, TransportKind::Tcp) {
        Ok(auth) => auth,
        Err(_) => return,
    };
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut stop = inner.shutdown.clone();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            frame = read_json_frame::<_, ProtocolEnvelope>(&mut reader, MAX_CONTROL_FRAME_BYTES) => {
                match frame {
                    Ok(Some(envelope)) => {
                        if envelope.kind == requests::EVENTS_SUBSCRIBE {
                            handle_tcp_events(&inner, &mut writer, &mut reader, envelope, auth.as_ref()).await;
                            break;
                        }
                        let response = process_request(&inner, &envelope, auth.as_ref(), remote, TransportKind::Tcp);
                        if write_json_frame(&mut writer, &response).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let response = ProtocolResponse::failure("unknown", error);
                        let _ = write_json_frame(&mut writer, &response).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn handle_tcp_events(
    inner: &Arc<CoordinationInner>,
    writer: &mut tokio::io::WriteHalf<tokio_rustls::server::TlsStream<TcpStream>>,
    reader: &mut tokio::io::ReadHalf<tokio_rustls::server::TlsStream<TcpStream>>,
    envelope: ProtocolEnvelope,
    auth: Option<&PeerAuth>,
) {
    let message_id = envelope.message_id.clone();
    let Some(auth) = auth else {
        let _ = write_json_frame(
            writer,
            &ProtocolResponse::failure(
                message_id,
                SkeinError::new(ErrorCode::AuthFailed, "events.subscribe requires mTLS"),
            ),
        )
        .await;
        return;
    };
    let request = match envelope.parse_body::<EventSubscribeRequest>() {
        Ok(request) => request,
        Err(error) => {
            let _ = write_json_frame(writer, &ProtocolResponse::failure(message_id, error)).await;
            return;
        }
    };
    if request.node_id != auth.node_id || request.network_id != inner.network.network_id {
        let _ = write_json_frame(
            writer,
            &ProtocolResponse::failure(
                message_id,
                SkeinError::new(ErrorCode::AuthFailed, "subscription identity mismatch"),
            ),
        )
        .await;
        return;
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerEvent>();
    let subscribed = {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(live) = state.live.get_mut(&auth.node_id) {
            live.event_tx = Some(tx.clone());
            true
        } else {
            false
        }
    };
    if !subscribed {
        let _ = write_json_frame(
            writer,
            &ProtocolResponse::failure(
                message_id,
                SkeinError::unavailable("node must complete hello before subscribing"),
            ),
        )
        .await;
        return;
    }
    let _subscription_guard = EventSubscriptionGuard::new(Arc::clone(&inner.metrics));
    let subscribe_response = ProtocolResponse::success_or_failure(
        message_id,
        json!({ "subscribed": true, "last_seq": request.last_seq }),
    );
    if write_json_frame(writer, &subscribe_response).await.is_err() {
        return;
    }
    if let Ok(snapshot) = inner.build_peer_sync(&auth.node_id) {
        let _ = tx.send(ServerEvent {
            seq: snapshot.state_seq,
            kind: event_kinds::PEER_UPDATE.to_owned(),
            body: serde_json::to_value(snapshot).unwrap_or(Value::Null),
        });
    }
    let mut stop = inner.shutdown.clone();
    let mut discard = [0_u8; 64];
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            event = rx.recv() => {
                let Some(event) = event else { break; };
                if write_json_frame(writer, &event).await.is_err() {
                    break;
                }
            }
            read = reader.read(&mut discard) => {
                match read {
                    Ok(0) => break,
                    Ok(_) => continue,
                    _ => break,
                }
            }
        }
    }
    inner.clear_event_sender(&auth.node_id, &tx);
}

fn process_request(
    inner: &CoordinationInner,
    envelope: &ProtocolEnvelope,
    auth: Option<&PeerAuth>,
    remote: SocketAddr,
    transport: TransportKind,
) -> ProtocolResponse {
    let message_id = envelope.message_id.clone();
    let started = Instant::now();
    let mut span = inner.trace.span(format!("coordination.{}", envelope.kind));
    span.attr("method", envelope.kind.as_str());
    span.attr(
        "transport",
        match transport {
            TransportKind::Quic => "quic",
            TransportKind::Tcp => "tcp",
        },
    );
    if let Some(auth) = auth {
        span.attr("node_id", auth.node_id.as_str());
    }
    let result = dispatch(inner, envelope, auth, remote, transport);
    let elapsed = started.elapsed().as_secs_f64();
    match &result {
        Ok(_) => inner.metrics.record_request(&envelope.kind, elapsed, None),
        Err(error) => {
            inner
                .metrics
                .record_request(&envelope.kind, elapsed, Some(error.code.as_str()));
            span.fail(error.code.as_str());
        }
    }
    span.attr("duration_ms", elapsed.mul_add(1000.0, 0.0) as i64);
    span.finish();
    match result {
        Ok(value) => ProtocolResponse::success(message_id.clone(), value)
            .unwrap_or_else(|error| ProtocolResponse::failure(message_id, error)),
        Err(error) => ProtocolResponse::failure(message_id, error),
    }
}

fn dispatch(
    inner: &CoordinationInner,
    envelope: &ProtocolEnvelope,
    auth: Option<&PeerAuth>,
    remote: SocketAddr,
    transport: TransportKind,
) -> SkeinResult<Value> {
    if envelope.kind == requests::SERVER_INFO {
        let _: ServerInfoRequest = envelope.parse_body()?;
        let settings = inner.settings();
        return to_value(Ok::<ServerInfoResponse, SkeinError>(ServerInfoResponse {
            network_id: inner.network.network_id.clone(),
            network_name: inner.network.name.clone(),
            server_role: settings.role,
            protocol_min: settings.rollout.min_protocol_version,
            protocol_max: settings.rollout.max_protocol_version,
            server_version: VERSION.to_owned(),
        }));
    }
    if envelope.kind == requests::REGISTER {
        let request: RegisterRequest = match envelope.parse_body() {
            Ok(request) => request,
            Err(error) => {
                ServerMetrics::inc(&inner.metrics.registration_failures_total);
                return Err(error);
            }
        };
        return match inner.register(request, remote) {
            Ok(response) => to_value(Ok::<RegisterResponse, SkeinError>(response)),
            Err(error) => {
                ServerMetrics::inc(&inner.metrics.registration_failures_total);
                Err(error)
            }
        };
    }
    let Some(auth) = auth else {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "operation requires a node mTLS certificate",
        ));
    };
    if auth.network_id != inner.network.network_id {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "node belongs to a different network",
        ));
    }
    // Re-check the persisted record on every RPC so revocations take effect
    // immediately even on long-lived signaling connections.
    let record = inner.store.get_node(&auth.node_id)?;
    if record.revoked {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "node has been revoked",
        ));
    }
    match envelope.kind.as_str() {
        requests::HELLO => {
            let request: HelloRequest = envelope.parse_body()?;
            to_value(inner.hello(auth, request, remote, transport))
        }
        requests::PEER_SYNC => {
            let request: PeerSyncRequest = envelope.parse_body()?;
            to_value(inner.peer_sync(auth, request))
        }
        requests::ADDRESS_UPDATE => {
            let request: AddressUpdateRequest = envelope.parse_body()?;
            to_value(inner.address_update(auth, request, remote, transport))
        }
        requests::RELAY_ALLOCATE => {
            let request: RelayAllocateRequest = envelope.parse_body()?;
            to_value(inner.relay_allocate(auth, request, envelope.idempotency_key.as_deref()))
        }
        requests::RELAY_RELEASE => {
            let request: RelayReleaseRequest = envelope.parse_body()?;
            to_value(inner.relay_release(auth, request))
        }
        requests::CERT_RENEW => {
            let request: CertRenewRequest = envelope.parse_body()?;
            to_value(inner.cert_renew(auth, request))
        }
        requests::HEARTBEAT => {
            let request: HeartbeatRequest = envelope.parse_body()?;
            to_value(inner.heartbeat(auth, request))
        }
        requests::GOODBYE => {
            let request: GoodbyeRequest = envelope.parse_body()?;
            to_value(inner.goodbye(auth, request))
        }
        requests::EVENTS_SUBSCRIBE => Err(SkeinError::invalid_request(
            "events.subscribe must be sent on a dedicated event stream",
        )),
        other => Err(SkeinError::invalid_request(format!(
            "unsupported coordination request type `{other}`"
        ))),
    }
}

fn to_value<T: serde::Serialize>(result: SkeinResult<T>) -> SkeinResult<Value> {
    let value = result?;
    serde_json::to_value(value)
        .map_err(|error| SkeinError::internal(format!("serialize coordination response: {error}")))
}

impl CoordinationInner {
    fn register(
        &self,
        request: RegisterRequest,
        remote: SocketAddr,
    ) -> SkeinResult<RegisterResponse> {
        let settings = self.settings();
        self.admission_check(&request.node_id)?;
        let now = Utc::now();
        let token_hash = hash_token(&request.enrollment_token);
        let token = match self
            .store
            .consume_enrollment_token(&token_hash, &request.network_id, now)
        {
            Ok(token) => token,
            Err(error) => {
                let banned = self
                    .limiter_snapshot()
                    .record_failure(&remote.ip().to_string());
                tracing::warn!(
                    %remote,
                    banned,
                    "node enrollment rejected: invalid or expired token"
                );
                return Err(error);
            }
        };
        let validate_registration = || -> SkeinResult<()> {
            if request.network_id != self.network.network_id {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    "invalid or expired enrollment token",
                ));
            }
            if let Some(expected_name) = &token.node_name
                && expected_name != &request.node_name
            {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    "invalid or expired enrollment token",
                ));
            }
            let name = request.node_name.trim();
            if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
                return Err(SkeinError::validation(
                    "node_name must be 1-64 printable characters",
                ));
            }
            if request.capabilities.len() > 32 {
                return Err(SkeinError::validation("too many capabilities"));
            }
            Ok(())
        };
        validate_registration()?;
        let raw_public_key =
            skein_network::crypto::NodeIdentity::public_key_from_base64(&request.public_key)?;
        let derived = derive_node_id(&raw_public_key)?;
        if derived != request.node_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node_id does not match the submitted public key",
            ));
        }
        verify_pop(
            &raw_public_key,
            &token_hash,
            &request.network_id,
            &request.node_name,
            &request.pop_signature,
        )?;
        let protocol_version = negotiate_protocol(
            request.protocol_min,
            request.protocol_max,
            settings.rollout.min_protocol_version,
            settings.rollout.max_protocol_version,
        )?;
        let cert_ttl = Duration::from_secs(settings.rollout.cert_ttl_s);
        let ca = self.ca_snapshot();
        let issued = ca.issue_node_certificate(
            &request.csr_pem,
            &request.node_id,
            &token.tenant_id,
            cert_ttl,
        )?;
        let capabilities = intersect_capabilities(&request.capabilities, KNOWN_CAPABILITIES);
        let record = self.store.register_node(
            NodeRegistration {
                node_id: request.node_id.clone(),
                network_id: self.network.network_id.clone(),
                tenant_id: token.tenant_id.clone(),
                node_name: request.node_name.clone(),
                public_key: request.public_key.clone(),
                node_cert_pem: issued.cert_pem.clone(),
                cert_serial: issued.serial.clone(),
                cert_not_after: issued.not_after,
                capabilities: capabilities.clone(),
                preferred_virtual_ip: None,
            },
            &self.pool,
        )?;
        ServerMetrics::inc(&self.metrics.registrations_total);
        let _ = self.store.record_audit(
            request.node_id.as_ref(),
            "node.register",
            Some(&record.virtual_ip),
            "success",
            Some(json!({
                "network_id": self.network.network_id,
                "tenant_id": token.tenant_id,
                "token_id": token.token_id,
                "instance_id": self.instance_id,
                "region": settings.region,
            })),
        );
        Ok(RegisterResponse {
            node_id: request.node_id,
            tenant_id: token.tenant_id,
            virtual_ip: record.virtual_ip,
            network: self.network.clone(),
            node_cert_pem: issued.cert_pem,
            ca_cert_pem: node_trust_bundle(&self.paths)?,
            cert_not_after: issued.not_after,
            server_role: settings.role,
            protocol_version,
            capabilities,
            refresh_after_s: (settings.rollout.cert_ttl_s / 2).clamp(10, 3600),
            coordination_urls: self.healthy_coordination_urls(true),
            relay_directory: self.relay_directory(),
        })
    }

    fn hello(
        &self,
        auth: &PeerAuth,
        request: HelloRequest,
        remote: SocketAddr,
        transport: TransportKind,
    ) -> SkeinResult<WelcomeResponse> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "hello identity does not match the mTLS peer certificate",
            ));
        }
        let settings = self.settings();
        self.admission_check(&auth.node_id)?;
        let record = self.store.get_node(&auth.node_id)?;
        if record.revoked {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node has been revoked",
            ));
        }
        let protocol_version = negotiate_protocol(
            request.protocol_min,
            request.protocol_max,
            settings.rollout.min_protocol_version,
            settings.rollout.max_protocol_version,
        )?;
        let capabilities = intersect_capabilities(&request.capabilities, KNOWN_CAPABILITIES);
        let mut candidates = normalize_candidates(&request.candidates);
        let observed = match transport {
            TransportKind::Quic => Some(remote),
            TransportKind::Tcp => None,
        };
        if let Some(observed) = observed {
            let entry = CandidateAddr {
                kind: CandidateKind::Srflx,
                addr: observed.to_string(),
            };
            if !candidates.contains(&entry) {
                candidates.push(entry);
            }
        }
        let nat_type = classify_nat(
            observed,
            &request.nat_observations,
            &candidates,
            request.listen_port,
        );
        let now = Utc::now();
        let node_state = NodeState {
            network_id: self.network.network_id.clone(),
            node_id: auth.node_id.clone(),
            node_name: record.node_name.clone(),
            tenant_id: record.tenant_id.clone(),
            virtual_ip: Some(record.virtual_ip.clone()),
            online: true,
            capabilities,
            candidates,
            observed_addr: observed.map(|addr| addr.to_string()),
            nat_type,
            agent_version: request.agent_version,
            cert_not_after: Some(record.cert_not_after),
            updated_at: now,
        };
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = state.live.remove(&auth.node_id);
            let event_tx = previous.as_ref().and_then(|live| live.event_tx.clone());
            state.live.insert(
                auth.node_id.clone(),
                LiveNode {
                    node: node_state.clone(),
                    last_seen: Instant::now(),
                    event_tx,
                    preferred_relay_url: request
                        .preferred_relay_url
                        .clone()
                        .filter(|value| !value.trim().is_empty()),
                    trust_anchor_sha256: previous
                        .as_ref()
                        .and_then(|live| live.trust_anchor_sha256.clone()),
                    client_cert_sha256: previous
                        .as_ref()
                        .and_then(|live| live.client_cert_sha256.clone()),
                    issued_cert_sha256: certificate_der_sha256(&record.node_cert_pem).ok(),
                    issued_ca_sha256: None,
                },
            );
            state.seq = state.seq.saturating_add(1);
        }
        ServerMetrics::inc(&self.metrics.hello_total);
        self.publish_presence(node_state);
        self.broadcast_peer_update();
        let sync = self.build_peer_sync(&auth.node_id)?;
        Ok(WelcomeResponse {
            protocol_version,
            capabilities: sync.self_node.capabilities.clone(),
            network: sync.network,
            self_node: sync.self_node,
            peers: sync.peers,
            server_role: sync.server_role,
            relay: sync.relay,
            state_seq: sync.state_seq,
            refresh_after_s: (settings.rollout.cert_ttl_s / 2).clamp(10, 3600),
            pending_relays: sync.pending_relays,
            coordination_urls: sync.coordination_urls,
            relay_directory: sync.relay_directory,
        })
    }

    fn peer_sync(
        &self,
        auth: &PeerAuth,
        request: PeerSyncRequest,
    ) -> SkeinResult<PeerSyncResponse> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "peer.sync identity mismatch",
            ));
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(live) = state.live.get_mut(&auth.node_id) else {
                return Err(SkeinError::unavailable(
                    "node must complete hello before peer.sync",
                ));
            };
            live.last_seen = Instant::now();
        }
        self.reconcile_presence();
        let mut sync = self.build_peer_sync(&auth.node_id)?;
        if let Some(last_seq) = request.last_seq
            && last_seq > sync.state_seq
        {
            sync.resync_required = true;
        }
        Ok(sync)
    }

    fn address_update(
        &self,
        auth: &PeerAuth,
        request: AddressUpdateRequest,
        remote: SocketAddr,
        transport: TransportKind,
    ) -> SkeinResult<PeerSyncResponse> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "address update identity mismatch",
            ));
        }
        let observed = match transport {
            TransportKind::Quic => Some(remote),
            TransportKind::Tcp => None,
        };
        let mut candidates = normalize_candidates(&request.candidates);
        let observed_for_node = observed.or_else(|| {
            request
                .nat_observations
                .iter()
                .find_map(|observation| observation.observed_addr.parse::<SocketAddr>().ok())
        });
        if let Some(observed_addr) = observed_for_node {
            let entry = CandidateAddr {
                kind: CandidateKind::Srflx,
                addr: observed_addr.to_string(),
            };
            if !candidates.contains(&entry) {
                candidates.push(entry);
            }
        }
        let mut changed = false;
        let updated_node = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(live) = state.live.get_mut(&auth.node_id) else {
                return Err(SkeinError::unavailable(
                    "node must complete hello before address updates",
                ));
            };
            let observed_text = observed_for_node
                .map(|addr| addr.to_string())
                .or_else(|| live.node.observed_addr.clone());
            let nat_type = classify_nat(
                observed,
                &request.nat_observations,
                &candidates,
                request.listen_port,
            );
            if live.node.candidates != candidates
                || live.node.observed_addr != observed_text
                || live.node.nat_type != nat_type
            {
                live.node.candidates = candidates;
                live.node.observed_addr = observed_text;
                live.node.nat_type = nat_type;
                live.node.updated_at = Utc::now();
                live.last_seen = Instant::now();
                changed = true;
            } else {
                live.last_seen = Instant::now();
            }
            let updated_node = Some(live.node.clone());
            if changed {
                state.seq = state.seq.saturating_add(1);
            }
            updated_node
        };
        ServerMetrics::inc(&self.metrics.address_updates_total);
        if let Some(node) = updated_node {
            self.publish_presence(node);
        }
        if changed {
            self.broadcast_peer_update();
        }
        self.build_peer_sync(&auth.node_id)
    }

    fn relay_allocate(
        &self,
        auth: &PeerAuth,
        request: RelayAllocateRequest,
        idempotency_key: Option<&str>,
    ) -> SkeinResult<RelayAllocation> {
        // Serialize allocation for all peers so two nodes requesting at the
        // same time cannot both observe "no pending session" and end up with
        // different relay sessions that can never pair.
        let _allocate_guard = self
            .relay_allocate_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "relay allocation identity mismatch",
            ));
        }
        let settings = self.settings();
        self.admission_check(&auth.node_id)?;
        if request.peer_node_id == auth.node_id {
            return Err(SkeinError::validation(
                "relay allocation requires a distinct peer_node_id",
            ));
        }
        let peer_record = self.store.get_node(&request.peer_node_id)?;
        if peer_record.revoked || peer_record.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "peer node is not available in this network",
            ));
        }
        if !self.store.mesh_pair_allowed(
            &self.network.network_id,
            &auth.node_id,
            &request.peer_node_id,
        )? {
            return Err(SkeinError::not_found(
                "peer node is not in the same network group",
            ));
        }
        let now_utc = Utc::now();
        if !self.peer_is_online(&request.peer_node_id, now_utc) {
            return Err(SkeinError::unavailable("peer node is currently offline"));
        }
        let ttl = Duration::from_secs(settings.rollout.relay_ticket_ttl_s);
        let preferred_relay_url = request.preferred_relay_url.clone().or_else(|| {
            self.state.lock().ok().and_then(|state| {
                state
                    .live
                    .get(&auth.node_id)
                    .and_then(|live| live.preferred_relay_url.clone())
            })
        });
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .pending_relays
                .retain(|pending| pending.claims.expires_at > now_utc);
            state
                .relay_idempotency
                .retain(|_, (created, _)| created.elapsed() < ttl);
            if let Some(key) = idempotency_key
                && let Some((created, cached)) = state
                    .relay_idempotency
                    .get(&(auth.node_id.clone(), key.to_owned()))
                && created.elapsed() < ttl
                && cached.peer_node_id == request.peer_node_id
            {
                return Ok(cached.clone());
            }
            if let Some(existing) = state.pending_relays.iter().find(|pending| {
                pending.claims.expires_at > now_utc
                    && ((pending.claims.node_a == auth.node_id
                        && pending.claims.node_b == request.peer_node_id)
                        || (pending.claims.node_b == auth.node_id
                            && pending.claims.node_a == request.peer_node_id))
            }) {
                let allocation = allocation_for(
                    &existing.claims,
                    &existing.ticket,
                    &auth.node_id,
                    &existing.fallback_relay_urls,
                    None,
                );
                if let Some(key) = idempotency_key {
                    state.relay_idempotency.insert(
                        (auth.node_id.clone(), key.to_owned()),
                        (Instant::now(), allocation.clone()),
                    );
                }
                return Ok(allocation);
            }
        }
        // A peer may have requested the allocation on another coordination
        // instance; reuse the shared pending allocation instead of creating a
        // second unpaired session.
        let shared_pending = self
            .weak
            .list_pending_relays(&auth.node_id, now_utc)
            .unwrap_or_default();
        if let Some(existing) = shared_pending.iter().find(|pending| {
            pending.claims.expires_at > now_utc
                && ((pending.claims.node_a == auth.node_id
                    && pending.claims.node_b == request.peer_node_id)
                    || (pending.claims.node_b == auth.node_id
                        && pending.claims.node_a == request.peer_node_id))
        }) {
            let allocation = allocation_for(
                &existing.claims,
                &existing.ticket,
                &auth.node_id,
                &existing.fallback_relay_urls,
                None,
            );
            if let Ok(mut state) = self.state.lock()
                && let Some(key) = idempotency_key
            {
                state.relay_idempotency.insert(
                    (auth.node_id.clone(), key.to_owned()),
                    (Instant::now(), allocation.clone()),
                );
            }
            return Ok(allocation);
        }
        if shared_pending.len() >= settings.limits.per_node_max_pending_sessions as usize {
            return Err(rate_limited(
                "node pending relay allocation quota exceeded",
                5_000,
            ));
        }

        let dynamic_relays = self.relay_loads();
        let selection =
            cluster::select_relay(&settings, &dynamic_relays, preferred_relay_url.as_deref())?;
        let primary = selection.primary.clone();
        let (node_a, node_b) = if auth.node_id < request.peer_node_id {
            (auth.node_id.clone(), request.peer_node_id.clone())
        } else {
            (request.peer_node_id.clone(), auth.node_id.clone())
        };
        let now = Utc::now();
        let claims = RelayTicketClaims {
            ticket_id: format!("tkt_{}", random_hex(12)),
            network_id: self.network.network_id.clone(),
            tenant_id: auth.tenant_id.clone(),
            relay_id: primary.relay_id.clone(),
            relay_url: primary.url.clone(),
            relay_session_id: format!("rs_{}", random_hex(16)),
            node_a,
            node_b,
            issued_at: now,
            expires_at: now
                + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(60)),
            max_bytes: settings.limits.per_node_max_monthly_bytes,
            max_duration_s: settings.limits.per_node_max_session_duration_s,
            bandwidth_bps: settings.limits.per_node_bandwidth_bps,
            nonce: random_nonce(),
        };
        let ticket = self.ticket_signer_snapshot().sign(&claims)?;
        let allocation = allocation_for(
            &claims,
            &ticket,
            &auth.node_id,
            &selection.fallbacks,
            Some(primary.region.clone()),
        );
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.pending_relays.push(PendingRelay {
                claims: claims.clone(),
                ticket: ticket.clone(),
                fallback_relay_urls: selection.fallbacks.clone(),
            });
            if let Some(key) = idempotency_key {
                state.relay_idempotency.insert(
                    (auth.node_id.clone(), key.to_owned()),
                    (Instant::now(), allocation.clone()),
                );
            }
        }
        if let Err(error) = self.weak.save_pending_relay(&PendingRelayRecord {
            claims: claims.clone(),
            ticket: ticket.clone(),
            fallback_relay_urls: selection.fallbacks.clone(),
            created_at: now,
            expires_at: claims.expires_at,
        }) {
            tracing::warn!(
                code = %error.code,
                "cannot persist pending relay allocation in shared state"
            );
        }
        ServerMetrics::inc(&self.metrics.relay_allocations_total);
        let peer_allocation = allocation_for(
            &claims,
            &ticket,
            &request.peer_node_id,
            &selection.fallbacks,
            Some(primary.region.clone()),
        );
        self.send_event_to_node(
            &request.peer_node_id,
            ServerEvent {
                seq: Utc::now().timestamp_millis().max(0) as u64,
                kind: event_kinds::RELAY_ALLOCATED.to_owned(),
                body: serde_json::to_value(peer_allocation).unwrap_or(Value::Null),
            },
        );
        let _ = self.store.record_audit(
            auth.node_id.as_ref(),
            "relay.allocate",
            Some(&claims.relay_session_id),
            "success",
            Some(json!({
                "peer_node_id": request.peer_node_id,
                "relay_id": claims.relay_id,
                "region": primary.region,
                "fallback_count": selection.fallbacks.len(),
                "instance_id": self.instance_id,
            })),
        );
        Ok(allocation)
    }

    fn relay_release(&self, auth: &PeerAuth, request: RelayReleaseRequest) -> SkeinResult<Value> {
        if request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "relay release network mismatch",
            ));
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.pending_relays.retain(|pending| {
                pending.claims.relay_session_id != request.relay_session_id
                    || (pending.claims.node_a != auth.node_id
                        && pending.claims.node_b != auth.node_id)
            });
        }
        let _ = self.weak.remove_pending_relay(&request.relay_session_id);
        // Release is idempotent: repeated release returns success.
        Ok(json!({ "released": true }))
    }

    fn cert_renew(
        &self,
        auth: &PeerAuth,
        request: CertRenewRequest,
    ) -> SkeinResult<CertRenewResponse> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "certificate renewal identity mismatch",
            ));
        }
        let record = self.store.get_node(&auth.node_id)?;
        if record.revoked {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "node has been revoked",
            ));
        }
        let settings = self.settings();
        let ca = self.ca_snapshot();
        let raw_public_key =
            skein_network::crypto::NodeIdentity::public_key_from_base64(&request.public_key)?;
        if derive_node_id(&raw_public_key)? != auth.node_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "renewal public key does not match node identity",
            ));
        }
        verify_renew_pop(
            &raw_public_key,
            &auth.node_id,
            &request.public_key,
            &request.pop_signature,
        )?;
        let issued = ca.issue_node_certificate(
            &request.csr_pem,
            &auth.node_id,
            &record.tenant_id,
            Duration::from_secs(settings.rollout.cert_ttl_s),
        )?;
        let issued_cert_sha256 = certificate_der_sha256(&issued.cert_pem)?;
        let issued_ca_sha256 = sha256_hex(ca.cert_pem());
        self.store.update_node_certificate(
            &auth.node_id,
            &request.public_key,
            &issued.cert_pem,
            &issued.serial,
            issued.not_after,
        )?;
        ServerMetrics::inc(&self.metrics.renewals_total);
        let updated_node = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.live.get_mut(&auth.node_id).map(|live| {
                live.node.cert_not_after = Some(issued.not_after);
                live.node.updated_at = Utc::now();
                live.issued_cert_sha256 = Some(issued_cert_sha256);
                live.issued_ca_sha256 = Some(issued_ca_sha256);
                live.node.clone()
            })
        };
        if let Some(node) = updated_node {
            self.publish_presence(node);
        }
        let _ = self.store.record_audit(
            auth.node_id.as_ref(),
            "cert.renew",
            Some(auth.node_id.as_ref()),
            "success",
            None,
        );
        Ok(CertRenewResponse {
            node_id: auth.node_id.clone(),
            node_cert_pem: issued.cert_pem,
            ca_cert_pem: node_trust_bundle(&self.paths)?,
            cert_not_after: issued.not_after,
            virtual_ip: record.virtual_ip,
        })
    }

    fn heartbeat(
        &self,
        auth: &PeerAuth,
        request: HeartbeatRequest,
    ) -> SkeinResult<HeartbeatResponse> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "heartbeat identity mismatch",
            ));
        }
        let trust_bundle = node_trust_bundle(&self.paths)?;
        let trust_anchor_sha256 = sha256_hex(&trust_bundle);
        let current_ca_sha256 = sha256_hex(self.ca_snapshot().cert_pem());
        let cutover_active = load_ca_cutover_state(&self.paths)?
            .is_some_and(|state| state.phase != crate::ca_cutover::CaCutoverPhase::Complete);
        let (node_snapshot, ca_rotation_required) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(live) = state.live.get_mut(&auth.node_id) else {
                return Err(SkeinError::unavailable(
                    "node must complete hello before sending heartbeats",
                ));
            };
            live.last_seen = Instant::now();
            if let Some(value) = request.trust_anchor_sha256 {
                live.trust_anchor_sha256 = Some(value);
            }
            if let Some(value) = request.client_cert_sha256 {
                live.client_cert_sha256 = Some(value);
            }
            let trust_ok =
                live.trust_anchor_sha256.as_deref() == Some(trust_anchor_sha256.as_str());
            let cert_ok = live.issued_cert_sha256.is_some()
                && live.client_cert_sha256.is_some()
                && live.client_cert_sha256 == live.issued_cert_sha256
                && live.issued_ca_sha256.as_deref() == Some(current_ca_sha256.as_str());
            (live.node.clone(), cutover_active && !(trust_ok && cert_ok))
        };
        ServerMetrics::inc(&self.metrics.heartbeat_total);
        self.publish_presence(node_snapshot);
        let sync = self.build_peer_sync(&auth.node_id)?;
        Ok(HeartbeatResponse {
            server_time: Utc::now(),
            state_seq: sync.state_seq,
            pending_relays: sync.pending_relays,
            coordination_urls: sync.coordination_urls,
            relay_directory: sync.relay_directory,
            ca_rotation_required,
            trust_anchor_sha256: Some(trust_anchor_sha256),
        })
    }

    fn goodbye(&self, auth: &PeerAuth, request: GoodbyeRequest) -> SkeinResult<Value> {
        if request.node_id != auth.node_id || request.network_id != self.network.network_id {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                "goodbye identity mismatch",
            ));
        }
        ServerMetrics::inc(&self.metrics.goodbye_total);
        self.mark_offline(
            &auth.node_id,
            request.reason.as_deref().unwrap_or("goodbye"),
        );
        Ok(json!({ "disconnected": true }))
    }
}

fn pending_peer_for<'a>(claims: &'a RelayTicketClaims, for_node: &NodeId) -> Option<&'a NodeId> {
    if &claims.node_a == for_node {
        Some(&claims.node_b)
    } else if &claims.node_b == for_node {
        Some(&claims.node_a)
    } else {
        None
    }
}

fn allocation_for(
    claims: &RelayTicketClaims,
    ticket: &str,
    for_node: &NodeId,
    fallback_relay_urls: &[String],
    region: Option<String>,
) -> RelayAllocation {
    let peer_node_id = if claims.node_a == *for_node {
        claims.node_b.clone()
    } else {
        claims.node_a.clone()
    };
    RelayAllocation {
        network_id: claims.network_id.clone(),
        relay_id: claims.relay_id.clone(),
        relay_url: claims.relay_url.clone(),
        relay_session_id: claims.relay_session_id.clone(),
        ticket: ticket.to_owned(),
        peer_node_id,
        expires_at: claims.expires_at,
        max_bytes: claims.max_bytes,
        max_duration_s: claims.max_duration_s,
        bandwidth_bps: claims.bandwidth_bps,
        region,
        fallback_relay_urls: fallback_relay_urls.to_vec(),
    }
}

fn certificate_der_sha256(cert_pem: &str) -> SkeinResult<String> {
    let certs = parse_certificates_pem(cert_pem)?;
    let first = certs
        .first()
        .ok_or_else(|| SkeinError::internal("certificate PEM contains no certificate"))?;
    Ok(hex::encode(Sha256::digest(first)))
}

pub fn runtime_admin_status(runtime: &CoordinationRuntime) -> Value {
    let online = runtime.online_node_count();
    let settings = runtime.config();
    let (canary, percent) = runtime.canary_state();
    json!({
        "role": settings.role,
        "network": runtime.inner.network,
        "instance_id": runtime.instance_id(),
        "region": settings.region,
        "online_nodes": online,
        "draining": runtime.is_draining(),
        "canary": canary,
        "canary_traffic_percent": percent,
        "protocol_version": AGENT_PROTOCOL_MAX,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_candidate(addr: &str) -> CandidateAddr {
        CandidateAddr {
            kind: CandidateKind::Host,
            addr: addr.to_owned(),
        }
    }

    fn observation(observer: &str, addr: &str) -> NatObservation {
        NatObservation {
            observer: observer.to_owned(),
            observed_addr: addr.to_owned(),
        }
    }

    #[test]
    fn classifies_open_and_single_observer_heuristics() {
        let candidates = vec![host_candidate("192.168.1.10:40000")];
        assert_eq!(
            classify_nat(
                Some("192.168.1.10:40000".parse().unwrap()),
                &[],
                &candidates,
                Some(40000)
            ),
            Some("open".to_owned())
        );
        assert_eq!(
            classify_nat(
                Some("203.0.113.5:40000".parse().unwrap()),
                &[],
                &candidates,
                Some(40000)
            ),
            Some("cone".to_owned())
        );
        assert_eq!(
            classify_nat(
                Some("203.0.113.5:51234".parse().unwrap()),
                &[],
                &candidates,
                Some(40000)
            ),
            Some("unknown".to_owned())
        );
    }

    #[test]
    fn classifies_cone_and_symmetric_from_multiple_observers() {
        let candidates = vec![host_candidate("192.168.1.10:40000")];
        let same = vec![
            observation("quic://coord-a:7443", "203.0.113.5:51000"),
            observation("quic://coord-b:7443", "203.0.113.5:51000"),
        ];
        assert_eq!(
            classify_nat(
                Some("203.0.113.5:51000".parse().unwrap()),
                &same,
                &candidates,
                Some(40000)
            ),
            Some("cone".to_owned())
        );
        let different = vec![
            observation("quic://coord-a:7443", "203.0.113.5:51000"),
            observation("quic://coord-b:7443", "203.0.113.5:51001"),
        ];
        assert_eq!(
            classify_nat(
                Some("203.0.113.5:51000".parse().unwrap()),
                &different,
                &candidates,
                Some(40000)
            ),
            Some("symmetric".to_owned())
        );
    }

    #[test]
    fn self_observation_does_not_fake_multiple_observation_points() {
        let candidates = vec![host_candidate("192.168.1.10:40000")];
        let reported = vec![observation("quic://coord-a:7443", "203.0.113.5:51234")];
        assert_eq!(
            classify_nat(
                Some("203.0.113.5:51234".parse().unwrap()),
                &reported,
                &candidates,
                Some(40000)
            ),
            Some("unknown".to_owned())
        );
    }

    #[test]
    fn tcp_fallback_can_classify_with_reported_observations() {
        let candidates = vec![host_candidate("192.168.1.10:40000")];
        let reported = vec![
            observation("quic://coord-a:7443", "203.0.113.5:51000"),
            observation("quic://coord-b:7443", "203.0.113.5:51000"),
        ];
        assert_eq!(
            classify_nat(None, &reported, &candidates, Some(40000)),
            Some("cone".to_owned())
        );
        assert_eq!(classify_nat(None, &[], &candidates, Some(40000)), None);
    }
}
