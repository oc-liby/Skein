//! Self-hosted relay server runtime.
//!
//! Nodes actively connect to the relay, authenticate with their node
//! certificates, present a short-lived coordination ticket, and are paired by
//! relay session id. The relay then copies opaque bytes in both directions.
//! It never parses IP packets, SSH, or application protocols; end-to-end
//! encryption is established between the two nodes over this byte pipe.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use chrono::{Datelike, TimeZone, Utc};
use quinn::VarInt;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use tokio::task::JoinHandle;
use vela_network::crypto::{RelayTicketVerifier, node_id_from_cert_der};
use vela_network::protocol::{
    ALPN_RELAY, MAX_RELAY_REGISTER_BYTES, ProtocolEnvelope, ProtocolResponse, RelayRegisterRequest,
    RelayRegisterResponse, read_json_frame, requests, write_json_frame,
};
use vela_network::rate_limit::{ConnectionLimiter, TokenBucket, rate_limited};
use vela_network::transport::{
    build_quic_server_config, build_server_tls_config, certificate_from_peer_identity,
    node_id_from_peer_certs, tls_acceptor,
};
use vela_types::{ErrorCode, NodeId, RelayTicketClaims, VelaError, VelaResult};

use crate::bootstrap::ServerPaths;
use crate::cluster::{self, RelayLoadRecord, WeakState};
use crate::config::{LimitsConfig, RelayConfig, ServerConfig};
use crate::metrics::ServerMetrics;
use crate::store::{ServerStore, usage_period};
use crate::telemetry::TraceRecorder;

const PAIR_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const USAGE_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
const USAGE_SYNC_INTERVAL: Duration = Duration::from_secs(1);

pub type TrafficObserver = Arc<dyn Fn(&[u8]) + Send + Sync>;

struct RelayInner {
    settings: RwLock<Arc<ServerConfig>>,
    paths: ServerPaths,
    instance_id: String,
    verifier: RwLock<Arc<RelayTicketVerifier>>,
    store: Arc<ServerStore>,
    weak: Arc<dyn WeakState>,
    metrics: Arc<ServerMetrics>,
    trace: TraceRecorder,
    state: Mutex<RelayState>,
    limiter: RwLock<Arc<ConnectionLimiter>>,
    node_usage: Mutex<HashMap<NodeId, Arc<AtomicU64>>>,
    usage_period: Mutex<String>,
    rate_buckets: Mutex<HashMap<NodeId, Arc<TokenBucket>>>,
    force_shutdown: watch::Receiver<bool>,
    #[cfg(feature = "test-support")]
    traffic_observer: Mutex<Option<TrafficObserver>>,
}

#[derive(Default)]
struct RelayState {
    pending: HashMap<String, PendingRelaySession>,
    active: HashMap<String, ActiveRelaySession>,
    node_sessions: HashMap<NodeId, u32>,
}

struct PendingRelaySession {
    claims: RelayTicketClaims,
    first_node: NodeId,
    created: Instant,
    half_tx: Option<oneshot::Sender<RelayHalf>>,
    done_rx: Option<oneshot::Receiver<()>>,
}

struct ActiveRelaySession {
    claims: RelayTicketClaims,
    #[allow(dead_code)]
    started: Instant,
}

struct RelayHalf {
    reader: Box<dyn AsyncRead + Send + Unpin>,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
}

#[allow(clippy::large_enum_variant)]
enum RelayServerStream {
    Quic(quinn::SendStream, quinn::RecvStream),
    Tcp(tokio_rustls::server::TlsStream<TcpStream>),
}

impl RelayServerStream {
    fn into_half(self) -> RelayHalf {
        match self {
            RelayServerStream::Quic(send, recv) => RelayHalf {
                reader: Box::new(recv),
                writer: Box::new(send),
            },
            RelayServerStream::Tcp(stream) => {
                let (reader, writer) = tokio::io::split(stream);
                RelayHalf {
                    reader: Box::new(reader),
                    writer: Box::new(writer),
                }
            }
        }
    }
}

impl AsyncRead for RelayServerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayServerStream::Quic(_, recv) => {
                tokio::io::AsyncRead::poll_read(Pin::new(recv), cx, buf)
            }
            RelayServerStream::Tcp(stream) => {
                tokio::io::AsyncRead::poll_read(Pin::new(stream), cx, buf)
            }
        }
    }
}

impl AsyncWrite for RelayServerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            RelayServerStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_write(Pin::new(send), cx, buf)
            }
            RelayServerStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_write(Pin::new(stream), cx, buf)
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayServerStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_flush(Pin::new(send), cx)
            }
            RelayServerStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_flush(Pin::new(stream), cx)
            }
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            RelayServerStream::Quic(send, _) => {
                tokio::io::AsyncWrite::poll_shutdown(Pin::new(send), cx)
            }
            RelayServerStream::Tcp(stream) => {
                tokio::io::AsyncWrite::poll_shutdown(Pin::new(stream), cx)
            }
        }
    }
}

struct RelayTls {
    cert_pem: String,
    key_pem: String,
    client_ca_pem: String,
}

fn load_relay_tls(config: &ServerConfig) -> VelaResult<RelayTls> {
    let relay = config
        .relay
        .as_ref()
        .ok_or_else(|| VelaError::validation("relay configuration is missing"))?;
    let cert_pem = std::fs::read_to_string(&relay.tls.cert_file).map_err(|error| {
        VelaError::unavailable(format!(
            "cannot read relay certificate {}: {error}",
            relay.tls.cert_file
        ))
    })?;
    let key_pem = std::fs::read_to_string(&relay.tls.key_file).map_err(|error| {
        VelaError::unavailable(format!(
            "cannot read relay key {}: {error}",
            relay.tls.key_file
        ))
    })?;
    let Some(client_ca_file) = &relay.tls.client_ca_file else {
        return Err(VelaError::validation(
            "relay requires client_ca_file for mTLS node authentication",
        ));
    };
    let mut client_ca_pem = std::fs::read_to_string(client_ca_file).map_err(|error| {
        VelaError::unavailable(format!(
            "cannot read relay client CA {client_ca_file}: {error}"
        ))
    })?;
    if let Some(previous) = &relay.tls.client_ca_previous_file {
        let previous_pem = std::fs::read_to_string(previous).map_err(|error| {
            VelaError::unavailable(format!(
                "cannot read previous relay client CA {previous}: {error}"
            ))
        })?;
        client_ca_pem.push('\n');
        client_ca_pem.push_str(&previous_pem);
    }
    Ok(RelayTls {
        cert_pem,
        key_pem,
        client_ca_pem,
    })
}

fn build_relay_tls(tls: &RelayTls) -> VelaResult<rustls::ServerConfig> {
    build_server_tls_config(
        &tls.cert_pem,
        &tls.key_pem,
        Some(&tls.client_ca_pem),
        &[ALPN_RELAY],
        false,
    )
}

fn load_relay_verifier(
    config: &ServerConfig,
    paths: &ServerPaths,
) -> VelaResult<RelayTicketVerifier> {
    let relay = config
        .relay
        .as_ref()
        .ok_or_else(|| VelaError::validation("relay configuration is missing"))?;
    let current = relay
        .ticket_public_key_file
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.ticket_pub.clone());
    let previous = relay
        .ticket_public_key_previous_file
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| {
            paths
                .ticket_pub_previous
                .is_file()
                .then(|| paths.ticket_pub_previous.clone())
        });
    RelayTicketVerifier::from_public_key_files(&current, previous.as_deref())
}

struct RelayListenerState {
    endpoint: Arc<quinn::Endpoint>,
    tcp_acceptor: Arc<RwLock<Arc<rustls::ServerConfig>>>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    configured_listen: SocketAddr,
    addr: SocketAddr,
}

impl RelayListenerState {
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

pub struct RelayRuntime {
    inner: Arc<RelayInner>,
    listener: AsyncMutex<RelayListenerState>,
    retired_endpoints: Arc<Mutex<Vec<RetiredEndpoint>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    force_shutdown: watch::Sender<bool>,
    addr: RwLock<SocketAddr>,
}

impl RelayRuntime {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        config: Arc<ServerConfig>,
        paths: &ServerPaths,
        store: Arc<ServerStore>,
        weak: Arc<dyn WeakState>,
        metrics: Arc<ServerMetrics>,
        trace: TraceRecorder,
        shutdown: watch::Receiver<bool>,
    ) -> VelaResult<Option<Self>> {
        let Some(relay) = config.relay.clone() else {
            return Ok(None);
        };
        let listen: SocketAddr = relay.listen.parse().map_err(|_| {
            VelaError::validation(format!("invalid relay.listen address `{}`", relay.listen))
        })?;
        let verifier = load_relay_verifier(&config, paths)?;
        let tls = load_relay_tls(&config)?;
        let (force_shutdown, force_rx) = watch::channel(false);
        let limiter = Arc::new(ConnectionLimiter::new(
            config.limits.max_connections_per_ip_per_minute,
            Duration::from_secs(60),
            10,
            Duration::from_secs(60),
        ));
        let instance_id = config.rollout.instance_id.clone().unwrap_or_else(|| {
            format!("{}-{}", config.region, vela_network::crypto::random_hex(4))
        });
        let inner = Arc::new(RelayInner {
            settings: RwLock::new(Arc::clone(&config)),
            paths: paths.clone(),
            instance_id,
            verifier: RwLock::new(Arc::new(verifier)),
            store,
            weak: Arc::clone(&weak),
            metrics: Arc::clone(&metrics),
            trace,
            state: Mutex::new(RelayState::default()),
            limiter: RwLock::new(limiter),
            node_usage: Mutex::new(HashMap::new()),
            usage_period: Mutex::new(usage_period(Utc::now())),
            rate_buckets: Mutex::new(HashMap::new()),
            force_shutdown: force_rx,
            #[cfg(feature = "test-support")]
            traffic_observer: Mutex::new(None),
        });
        let listener = spawn_relay_listener(&inner, listen, &tls).await?;
        let addr = listener.addr;
        let retired_endpoints = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        {
            let inner = Arc::clone(&inner);
            let retired = Arc::clone(&retired_endpoints);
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
                                inner.publish_relay_load();
                                last_heartbeat = Instant::now();
                            }
                            let grace = Duration::from_secs(inner.settings().rollout.drain_timeout_s);
                            retire_expired_endpoints(&retired, grace);
                        }
                    }
                }
            }));
        }
        metrics
            .relay_capacity_sessions
            .store(relay.max_sessions, Ordering::Relaxed);
        inner.publish_relay_load();
        tracing::info!(
            relay_udp = %addr,
            relay_tcp = %addr,
            relay_id = %relay.relay_id,
            instance_id = %inner.instance_id,
            "relay listener started"
        );
        Ok(Some(Self {
            inner,
            listener: AsyncMutex::new(listener),
            retired_endpoints,
            tasks: Mutex::new(tasks),
            force_shutdown,
            addr: RwLock::new(addr),
        }))
    }

    pub fn addr(&self) -> SocketAddr {
        *self
            .addr
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn active_sessions(&self) -> u32 {
        self.inner
            .state
            .lock()
            .map(|state| state.active.len() as u32)
            .unwrap_or(0)
    }

    pub fn metrics(&self) -> Arc<ServerMetrics> {
        Arc::clone(&self.inner.metrics)
    }

    pub fn config(&self) -> Arc<ServerConfig> {
        self.inner.settings()
    }

    pub fn relay_id(&self) -> Option<String> {
        self.inner
            .settings()
            .relay
            .as_ref()
            .map(|relay| relay.relay_id.clone())
    }

    pub fn is_draining(&self) -> bool {
        self.inner.metrics.draining.load(Ordering::Relaxed)
    }

    pub fn publish_relay_load(&self) {
        self.inner.publish_relay_load();
    }

    #[cfg(feature = "test-support")]
    pub fn set_traffic_observer(&self, observer: TrafficObserver) {
        if let Ok(mut guard) = self.inner.traffic_observer.lock() {
            *guard = Some(observer);
        }
    }

    /// Applies TLS/limits/capacity changes at runtime. Certificate and ticket
    /// key material is reloaded from disk; a changed listen address is bound
    /// before old accept loops are retired so existing sessions keep running.
    pub async fn apply_config(&self, new_config: &ServerConfig) -> VelaResult<()> {
        let Some(new_relay) = new_config.relay.clone() else {
            return Err(VelaError::validation(
                "relay runtime requires a relay configuration section",
            ));
        };
        let new_config = Arc::new(new_config.clone());
        let new_verifier = Arc::new(load_relay_verifier(&new_config, &self.inner.paths)?);
        let tls = load_relay_tls(&new_config)?;
        let new_listen: SocketAddr = new_relay.listen.parse().map_err(|_| {
            VelaError::validation(format!(
                "invalid relay.listen address `{}`",
                new_relay.listen
            ))
        })?;
        let mut guard = self.listener.lock().await;
        if guard.configured_listen != new_listen {
            let new_listener = spawn_relay_listener(&self.inner, new_listen, &tls).await?;
            let old = std::mem::replace(&mut *guard, new_listener);
            if let Ok(mut retired) = self.retired_endpoints.lock() {
                retired.push(RetiredEndpoint {
                    endpoint: Arc::clone(&old.endpoint),
                    retired_at: Instant::now(),
                });
            }
            old.stop_accept();
            *self
                .addr
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = guard.addr;
        } else {
            let quic_tls = build_relay_tls(&tls)?;
            let quic_config = build_quic_server_config(
                quic_tls,
                Duration::from_secs(60),
                Some(Duration::from_secs(10)),
            )?;
            guard.endpoint.set_server_config(Some(quic_config));
            if let Ok(mut slot) = guard.tcp_acceptor.write() {
                *slot = Arc::new(build_relay_tls(&tls)?);
            }
        }
        drop(guard);
        if let Ok(mut slot) = self.inner.settings.write() {
            *slot = Arc::clone(&new_config);
        }
        if let Ok(mut slot) = self.inner.verifier.write() {
            *slot = new_verifier;
        }
        if let Ok(mut slot) = self.inner.limiter.write() {
            *slot = Arc::new(ConnectionLimiter::new(
                new_config.limits.max_connections_per_ip_per_minute,
                Duration::from_secs(60),
                10,
                Duration::from_secs(60),
            ));
        }
        if let Ok(mut buckets) = self.inner.rate_buckets.lock() {
            buckets.clear();
        }
        self.inner
            .metrics
            .relay_capacity_sessions
            .store(new_relay.max_sessions, Ordering::Relaxed);
        self.inner.publish_relay_load();
        Ok(())
    }

    /// Waits for active relay sessions to drain up to `timeout`, then forces
    /// remaining copy loops to close and stops accept tasks.
    pub async fn drain(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.active_sessions() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = self.force_shutdown.send(true);
        let listener = self.listener.lock().await;
        listener.stop_accept();
        listener
            .endpoint
            .close(VarInt::from_u32(0), b"relay draining");
        drop(listener);
        if let Ok(mut retired) = self.retired_endpoints.lock() {
            for entry in retired.drain(..) {
                entry.endpoint.close(VarInt::from_u32(0), b"relay draining");
            }
        }
        if let Some(relay_id) = self.relay_id() {
            let _ = self.inner.weak.remove_relay_load(&relay_id);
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
}

async fn spawn_relay_listener(
    inner: &Arc<RelayInner>,
    listen: SocketAddr,
    tls: &RelayTls,
) -> VelaResult<RelayListenerState> {
    let quic_tls = build_relay_tls(tls)?;
    let quic_config = build_quic_server_config(
        quic_tls,
        Duration::from_secs(60),
        Some(Duration::from_secs(10)),
    )?;
    let endpoint = Arc::new(
        quinn::Endpoint::server(quic_config, listen).map_err(|error| {
            VelaError::unavailable(format!("cannot bind relay QUIC listener {listen}: {error}"))
        })?,
    );
    let udp_addr = endpoint
        .local_addr()
        .map_err(|error| VelaError::internal(format!("cannot read relay UDP address: {error}")))?;
    let tcp_bind = SocketAddr::new(listen.ip(), udp_addr.port());
    let tcp_listener = TcpListener::bind(tcp_bind).await.map_err(|error| {
        VelaError::unavailable(format!(
            "cannot bind relay TCP listener {tcp_bind}: {error}"
        ))
    })?;
    let tcp_acceptor = Arc::new(RwLock::new(Arc::new(build_relay_tls(tls)?)));
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = Vec::new();

    {
        let inner = Arc::clone(inner);
        let endpoint = Arc::clone(&endpoint);
        let mut stop_accept = stop_rx.clone();
        let mut shutdown = inner.force_shutdown.clone();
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
                                ServerMetrics::inc(&inner.metrics.relay_rate_limit_rejections);
                                inner.metrics.record_relay_rejection("connection_rate");
                                tracing::warn!(%remote, code = %error.code, "relay connection rate limited");
                                incoming.refuse();
                                return;
                            }
                            match incoming.await {
                                Ok(connection) => handle_quic_relay_connection(inner, connection, remote).await,
                                Err(error) => tracing::debug!(%remote, %error, "relay QUIC handshake failed"),
                            }
                        });
                    }
                }
            }
        }));
    }

    {
        let inner = Arc::clone(inner);
        let acceptor_slot = Arc::clone(&tcp_acceptor);
        let mut stop_accept = stop_rx.clone();
        let mut shutdown = inner.force_shutdown.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_accept.changed() => break,
                    _ = shutdown.changed() => break,
                    accepted = tcp_listener.accept() => {
                        let Ok((stream, remote)) = accepted else { break; };
                        let limiter = inner.limiter_snapshot();
                        if let Err(error) = limiter.check_connection(&remote.ip().to_string()) {
                            ServerMetrics::inc(&inner.metrics.relay_rate_limit_rejections);
                            inner.metrics.record_relay_rejection("connection_rate");
                            tracing::warn!(%remote, code = %error.code, "relay TCP connection rate limited");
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
                                Ok(tls_stream) => handle_tcp_relay_connection(inner, tls_stream, remote).await,
                                Err(error) => tracing::debug!(%remote, %error, "relay TLS handshake failed"),
                            }
                        });
                    }
                }
            }
        }));
    }

    Ok(RelayListenerState {
        endpoint,
        tcp_acceptor,
        stop: stop_tx,
        tasks,
        configured_listen: listen,
        addr: udp_addr,
    })
}

impl RelayInner {
    fn settings(&self) -> Arc<ServerConfig> {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn limits_snapshot(&self) -> LimitsConfig {
        self.settings().limits.clone()
    }

    fn limiter_snapshot(&self) -> Arc<ConnectionLimiter> {
        self.limiter
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn verifier_snapshot(&self) -> Arc<RelayTicketVerifier> {
        self.verifier
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn presence_ttl(&self) -> Duration {
        Duration::from_secs(self.settings().shared_state.instance_ttl_s.max(2))
    }

    fn relay_config(&self) -> VelaResult<RelayConfig> {
        self.settings().relay.clone().ok_or_else(|| {
            VelaError::unavailable("relay is not configured on this instance")
                .with_details(json!({ "reason": "signaling_only" }))
        })
    }

    fn relay_allowed(&self, claims: &RelayTicketClaims, node_id: &NodeId) -> bool {
        let limits = self.limits_snapshot();
        let matches = |entry: &String| {
            entry == node_id.as_str()
                || entry == &claims.tenant_id
                || entry == claims.network_id.as_str()
        };
        if limits.denylist.iter().any(matches) {
            return false;
        }
        if !limits.allowlist.is_empty() && !limits.allowlist.iter().any(matches) {
            return false;
        }
        true
    }

    fn publish_relay_load(&self) {
        let settings = self.settings();
        let Some(relay) = settings.relay.as_ref() else {
            return;
        };
        let draining = self.metrics.draining.load(Ordering::Relaxed);
        let (active_sessions, pending_sessions) = self
            .state
            .lock()
            .map(|state| (state.active.len() as u32, state.pending.len() as u32))
            .unwrap_or((0, 0));
        let record = RelayLoadRecord {
            relay_id: relay.relay_id.clone(),
            region: relay
                .region
                .clone()
                .unwrap_or_else(|| settings.region.clone()),
            url: relay.advertise_url.clone(),
            max_sessions: relay.max_sessions,
            weight: relay.weight,
            priority: relay.priority,
            active_sessions,
            status: if draining { "draining" } else { "active" }.to_owned(),
            last_heartbeat: Utc::now(),
        };
        if let Err(error) = self.weak.upsert_relay_load(&record) {
            tracing::warn!(
                code = %error.code,
                "cannot publish relay load heartbeat"
            );
        }
        self.metrics
            .relay_capacity_sessions
            .store(relay.max_sessions, Ordering::Relaxed);
        self.metrics
            .relay_pending_sessions
            .store(pending_sessions, Ordering::Relaxed);
        let _ = active_sessions;
    }

    fn healthy_relay_urls(&self) -> Vec<String> {
        let settings = self.settings();
        let dynamic = self
            .weak
            .list_relay_loads(Utc::now(), self.presence_ttl())
            .unwrap_or_default();
        let own_relay_id = settings.relay.as_ref().map(|relay| relay.relay_id.clone());
        let mut urls = Vec::new();
        for candidate in cluster::build_relay_candidates(&settings, &dynamic) {
            if Some(&candidate.relay_id) == own_relay_id.as_ref()
                || candidate.active_sessions >= candidate.max_sessions
            {
                continue;
            }
            cluster::push_unique(&mut urls, &candidate.url);
        }
        for relay in &settings.relays {
            if relay.enabled && Some(&relay.relay_id) != own_relay_id.as_ref() {
                cluster::push_unique(&mut urls, &relay.url);
            }
        }
        urls
    }

    fn ensure_usage_period(&self) -> String {
        let period = usage_period(Utc::now());
        let mut current = self
            .usage_period
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current != period {
            *current = period.clone();
            if let Ok(mut usage) = self.node_usage.lock() {
                usage.clear();
            }
        }
        period
    }

    fn node_usage_counter(&self, node_id: &NodeId) -> VelaResult<Arc<AtomicU64>> {
        let period = self.ensure_usage_period();
        if let Ok(guard) = self.node_usage.lock()
            && let Some(counter) = guard.get(node_id)
        {
            return Ok(Arc::clone(counter));
        }
        let usage = self.store.get_period_usage(node_id, &period)?;
        let counter = Arc::new(AtomicU64::new(
            usage.bytes_in.saturating_add(usage.bytes_out),
        ));
        let mut guard = self
            .node_usage
            .lock()
            .map_err(|_| VelaError::internal("relay usage lock poisoned"))?;
        Ok(Arc::clone(guard.entry(node_id.clone()).or_insert(counter)))
    }

    fn rate_bucket(&self, node_id: &NodeId, bps: u64) -> Arc<TokenBucket> {
        if let Ok(guard) = self.rate_buckets.lock()
            && let Some(bucket) = guard.get(node_id)
        {
            return Arc::clone(bucket);
        }
        let burst = bps.saturating_mul(2).max(64 * 1024);
        let bucket = Arc::new(TokenBucket::new(bps, burst));
        let mut guard = self
            .rate_buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(guard.entry(node_id.clone()).or_insert(bucket))
    }

    fn finish_session(&self, session_id: &str) {
        let removed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let removed = state.active.remove(session_id);
            if let Some(active) = &removed {
                for node_id in [&active.claims.node_a, &active.claims.node_b] {
                    if let Some(count) = state.node_sessions.get_mut(node_id) {
                        *count = count.saturating_sub(1);
                    }
                }
            }
            if removed.is_some() {
                self.metrics
                    .relay_active_sessions
                    .store(state.active.len() as u32, Ordering::Relaxed);
            }
            removed.is_some()
        };
        if removed {
            self.metrics
                .relay_pending_sessions
                .store(self.pending_count(), Ordering::Relaxed);
        }
    }

    fn pending_count(&self) -> u32 {
        self.state
            .lock()
            .map(|state| state.pending.len() as u32)
            .unwrap_or(0)
    }
}

async fn verify_relay_peer(inner: &RelayInner, cert: Option<&[u8]>) -> VelaResult<NodeId> {
    let Some(cert) = cert else {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "relay connections require a node certificate",
        ));
    };
    let node_id = node_id_from_cert_der(cert).map_err(|_| {
        ServerMetrics::inc(&inner.metrics.auth_failures_total);
        VelaError::new(ErrorCode::AuthFailed, "invalid node certificate")
    })?;
    let record = inner.store.get_node(&node_id).map_err(|_| {
        ServerMetrics::inc(&inner.metrics.auth_failures_total);
        VelaError::new(ErrorCode::AuthFailed, "node is not registered")
    })?;
    if record.revoked {
        ServerMetrics::inc(&inner.metrics.auth_failures_total);
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "node has been revoked",
        ));
    }
    if record.network_id != inner.settings().network.network_id {
        ServerMetrics::inc(&inner.metrics.auth_failures_total);
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "node belongs to a different network",
        ));
    }
    Ok(node_id)
}

async fn handle_quic_relay_connection(
    inner: Arc<RelayInner>,
    connection: quinn::Connection,
    remote: SocketAddr,
) {
    let peer_cert = certificate_from_peer_identity(connection.peer_identity()).ok();
    let peer_node_id = match verify_relay_peer(&inner, peer_cert.as_deref()).await {
        Ok(node_id) => node_id,
        Err(error) => {
            tracing::debug!(%remote, code = %error.code, message = %error.message, "relay peer verification failed");
            connection.close(VarInt::from_u32(0x01), b"auth_failed");
            return;
        }
    };
    let mut stop = inner.force_shutdown.clone();
    loop {
        tokio::select! {
            _ = stop.changed() => {
                connection.close(VarInt::from_u32(0x00), b"relay draining");
                break;
            }
            accepted = connection.accept_bi() => {
                match accepted {
                    Ok((send, recv)) => {
                        let inner = Arc::clone(&inner);
                        let peer_node_id = peer_node_id.clone();
                        tokio::spawn(async move {
                            let stream = RelayServerStream::Quic(send, recv);
                            handle_relay_stream(inner, stream, peer_node_id, remote).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        }
    }
}

async fn handle_tcp_relay_connection(
    inner: Arc<RelayInner>,
    stream: tokio_rustls::server::TlsStream<TcpStream>,
    remote: SocketAddr,
) {
    let certs = stream
        .get_ref()
        .1
        .peer_certificates()
        .map(|chain| chain.to_vec());
    let peer_node_id = match node_id_from_peer_certs(certs.as_deref()) {
        Ok(node_id) => node_id,
        Err(_) => return,
    };
    if verify_relay_peer(
        &inner,
        certs
            .as_deref()
            .and_then(|chain| chain.first())
            .map(|cert| cert.as_ref()),
    )
    .await
    .is_err()
    {
        return;
    }
    handle_relay_stream(inner, RelayServerStream::Tcp(stream), peer_node_id, remote).await;
}

enum PairAction {
    First {
        session_id: String,
        claims: RelayTicketClaims,
        half_rx: oneshot::Receiver<RelayHalf>,
        done_tx: oneshot::Sender<()>,
    },
    Second {
        pending: PendingRelaySession,
    },
}

async fn handle_relay_stream(
    inner: Arc<RelayInner>,
    mut stream: RelayServerStream,
    peer_node_id: NodeId,
    remote: SocketAddr,
) {
    if let Err(error) = inner
        .limiter_snapshot()
        .check_connection(&format!("relay-node:{}", peer_node_id))
    {
        ServerMetrics::inc(&inner.metrics.relay_rate_limit_rejections);
        inner.metrics.record_relay_rejection("node_rate");
        let envelope =
            read_json_frame::<_, ProtocolEnvelope>(&mut stream, MAX_RELAY_REGISTER_BYTES)
                .await
                .ok()
                .flatten();
        if let Some(envelope) = envelope {
            let _ = write_json_frame(
                &mut stream,
                &ProtocolResponse::failure(envelope.message_id, error),
            )
            .await;
        }
        return;
    }
    let envelope = match read_json_frame::<_, ProtocolEnvelope>(
        &mut stream,
        MAX_RELAY_REGISTER_BYTES,
    )
    .await
    {
        Ok(Some(envelope)) => envelope,
        Ok(None) => return,
        Err(error) => {
            tracing::debug!(%remote, code = %error.code, "relay registration frame read failed");
            return;
        }
    };
    if envelope.kind != requests::RELAY_REGISTER {
        let _ = write_json_frame(
            &mut stream,
            &ProtocolResponse::failure(
                envelope.message_id,
                VelaError::invalid_request("relay stream must start with relay.register"),
            ),
        )
        .await;
        return;
    }
    let request: RelayRegisterRequest = match envelope.parse_body() {
        Ok(request) => request,
        Err(error) => {
            let _ = write_json_frame(
                &mut stream,
                &ProtocolResponse::failure(envelope.message_id, error),
            )
            .await;
            return;
        }
    };
    let message_id = envelope.message_id.clone();
    match register_relay_session(&inner, &peer_node_id, &request) {
        Ok(action) => match action {
            PairAction::First {
                session_id,
                claims,
                half_rx,
                done_tx,
            } => {
                let wait = (claims.expires_at - Utc::now())
                    .to_std()
                    .unwrap_or(Duration::from_millis(100))
                    .min(PAIR_WAIT_TIMEOUT);
                let second_half = match tokio::time::timeout(wait, half_rx).await {
                    Ok(Ok(half)) => half,
                    _ => {
                        remove_pending(&inner, &session_id, &peer_node_id);
                        let _ = write_json_frame(
                            &mut stream,
                            &ProtocolResponse::failure(
                                message_id,
                                VelaError::new(
                                    ErrorCode::Timeout,
                                    "peer did not join the relay session in time",
                                ),
                            ),
                        )
                        .await;
                        return;
                    }
                };
                let response = RelayRegisterResponse {
                    accepted: true,
                    relay_session_id: session_id.clone(),
                    quota_limit_bytes: claims.max_bytes,
                    expires_at: claims.expires_at,
                    peer_node_id: request.peer_node_id.clone(),
                };
                let ack = ProtocolResponse::success_or_failure(message_id.clone(), response);
                if write_json_frame(&mut stream, &ack).await.is_err() {
                    inner.finish_session(&session_id);
                    let _ = done_tx.send(());
                    return;
                }
                let first_half = stream.into_half();
                run_relay_pair(inner.clone(), claims, first_half, second_half).await;
                inner.finish_session(&session_id);
                let _ = done_tx.send(());
            }
            PairAction::Second { mut pending } => {
                let session_id = pending.claims.relay_session_id.clone();
                let response = RelayRegisterResponse {
                    accepted: true,
                    relay_session_id: session_id.clone(),
                    quota_limit_bytes: pending.claims.max_bytes,
                    expires_at: pending.claims.expires_at,
                    peer_node_id: request.peer_node_id.clone(),
                };
                let ack = ProtocolResponse::success_or_failure(message_id.clone(), response);
                if write_json_frame(&mut stream, &ack).await.is_err() {
                    inner.finish_session(&session_id);
                    return;
                }
                let second_half = stream.into_half();
                if let Some(half_tx) = pending.half_tx.take()
                    && half_tx.send(second_half).is_err()
                {
                    inner.finish_session(&session_id);
                    return;
                }
                if let Some(done_rx) = pending.done_rx.take() {
                    let max_wait = Duration::from_secs(pending.claims.max_duration_s.min(3600) + 5);
                    match tokio::time::timeout(max_wait, done_rx).await {
                        Ok(Ok(())) => {}
                        _ => inner.finish_session(&session_id),
                    }
                }
            }
        },
        Err(error) => {
            tracing::debug!(
                %remote,
                node = %peer_node_id,
                code = %error.code,
                message = %error.message,
                "relay registration rejected"
            );
            if error.code == ErrorCode::RateLimited {
                ServerMetrics::inc(&inner.metrics.relay_rate_limit_rejections);
                inner.metrics.record_relay_rejection("rate_limit");
            }
            if error.code == ErrorCode::AuthFailed {
                ServerMetrics::inc(&inner.metrics.auth_failures_total);
            }
            if error.code == ErrorCode::Unavailable
                && error
                    .details
                    .as_ref()
                    .and_then(|details| details.get("reason"))
                    .and_then(|reason| reason.as_str())
                    == Some("draining")
            {
                inner.metrics.record_relay_rejection("draining");
            }
            let _ =
                write_json_frame(&mut stream, &ProtocolResponse::failure(message_id, error)).await;
        }
    }
    let _ = remote;
}

fn register_relay_session(
    inner: &RelayInner,
    peer_node_id: &NodeId,
    request: &RelayRegisterRequest,
) -> VelaResult<PairAction> {
    let mut span = inner.trace.span("relay.register");
    span.attr("node_id", peer_node_id.as_str());
    let result = register_relay_session_inner(inner, peer_node_id, request, &mut span);
    if let Err(error) = &result {
        span.fail(error.code.as_str());
    }
    span.finish();
    result
}

fn register_relay_session_inner(
    inner: &RelayInner,
    peer_node_id: &NodeId,
    request: &RelayRegisterRequest,
    span: &mut crate::telemetry::TraceSpan,
) -> VelaResult<PairAction> {
    if inner.metrics.draining.load(Ordering::Relaxed) {
        return Err(VelaError::unavailable("relay instance is draining")
            .with_retryable(true)
            .with_details(json!({
                "reason": "draining",
                "retry_after_ms": 1000,
                "relay_urls": inner.healthy_relay_urls(),
            })));
    }
    let settings = inner.settings();
    let limits = settings.limits.clone();
    let relay = inner.relay_config()?;
    span.attr("relay_id", relay.relay_id.as_str());
    if &request.node_id != peer_node_id {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "relay registration node_id does not match the mTLS peer",
        ));
    }
    if request.network_id != settings.network.network_id {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "relay registration is for a different network",
        ));
    }
    let claims = inner
        .verifier_snapshot()
        .verify(&request.ticket, Utc::now(), &relay.relay_id)?;
    if claims.network_id != settings.network.network_id
        || claims.relay_session_id != request.relay_session_id
        || !vela_network::protocol::ticket_allows_pair(
            &claims,
            &request.node_id,
            &request.peer_node_id,
        )
    {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "relay ticket does not authorize this node pair/session",
        ));
    }
    if !inner.relay_allowed(&claims, peer_node_id) {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            "node is not permitted to use the relay",
        ));
    }
    let period = usage_period(Utc::now());
    let usage_counter = inner.node_usage_counter(peer_node_id)?;
    let shared_usage = inner
        .store
        .get_period_usage(peer_node_id, &period)
        .map(|usage| usage.bytes_in.saturating_add(usage.bytes_out))
        .unwrap_or(0);
    if usage_counter.load(Ordering::Relaxed).max(shared_usage) >= limits.per_node_max_monthly_bytes
    {
        inner.metrics.record_relay_rejection("monthly_quota");
        ServerMetrics::inc(&inner.metrics.relay_quota_rejections);
        return Err(rate_limited(
            "relay monthly byte quota exhausted for node",
            millis_until_next_month(Utc::now()),
        ));
    }

    let session_id = claims.relay_session_id.clone();
    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.active.contains_key(&session_id) {
        return Err(VelaError::conflict(
            "relay session is already paired and active",
        ));
    }
    if let Some(pending) = state.pending.remove(&session_id) {
        if pending.first_node == *peer_node_id {
            state.pending.insert(session_id.clone(), pending);
            return Err(VelaError::conflict(
                "the same node cannot pair a relay session with itself",
            ));
        }
        if pending.created.elapsed() > PAIR_WAIT_TIMEOUT || pending.claims.expires_at <= Utc::now()
        {
            state.pending.insert(session_id.clone(), pending);
            inner
                .metrics
                .relay_pending_sessions
                .store(state.pending.len() as u32, Ordering::Relaxed);
            return Err(VelaError::new(
                ErrorCode::Timeout,
                "pending relay session has expired",
            ));
        }
        if pending.claims != claims {
            state.pending.insert(session_id.clone(), pending);
            return Err(VelaError::new(
                ErrorCode::AuthFailed,
                "relay tickets do not belong to the same session",
            ));
        }
        if state.active.len() >= relay.max_sessions as usize {
            return Err(rate_limited("relay instance is at session capacity", 5_000));
        }
        for node_id in [&claims.node_a, &claims.node_b] {
            let sessions = state.node_sessions.get(node_id).copied().unwrap_or(0);
            if sessions >= limits.per_node_max_sessions {
                return Err(rate_limited("node relay session quota exceeded", 5_000));
            }
        }
        for node_id in [&claims.node_a, &claims.node_b] {
            *state.node_sessions.entry(node_id.clone()).or_insert(0) += 1;
        }
        state.active.insert(
            session_id.clone(),
            ActiveRelaySession {
                claims: claims.clone(),
                started: Instant::now(),
            },
        );
        inner
            .metrics
            .relay_active_sessions
            .store(state.active.len() as u32, Ordering::Relaxed);
        inner
            .metrics
            .relay_pending_sessions
            .store(state.pending.len() as u32, Ordering::Relaxed);
        ServerMetrics::inc(&inner.metrics.relay_sessions_total);
        Ok(PairAction::Second { pending })
    } else {
        let pending_for_node = state
            .pending
            .values()
            .filter(|pending| {
                pending.claims.node_a == *peer_node_id || pending.claims.node_b == *peer_node_id
            })
            .count();
        if pending_for_node >= limits.per_node_max_pending_sessions as usize {
            return Err(rate_limited(
                "node pending relay allocation quota exceeded",
                5_000,
            ));
        }
        let sessions = state.node_sessions.get(peer_node_id).copied().unwrap_or(0);
        if sessions >= limits.per_node_max_sessions {
            return Err(rate_limited("node relay session quota exceeded", 5_000));
        }
        if state.active.len() >= relay.max_sessions as usize {
            return Err(rate_limited("relay instance is at session capacity", 5_000));
        }
        let (half_tx, half_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        state.pending.insert(
            session_id.clone(),
            PendingRelaySession {
                claims: claims.clone(),
                first_node: peer_node_id.clone(),
                created: Instant::now(),
                half_tx: Some(half_tx),
                done_rx: Some(done_rx),
            },
        );
        inner
            .metrics
            .relay_pending_sessions
            .store(state.pending.len() as u32, Ordering::Relaxed);
        Ok(PairAction::First {
            session_id,
            claims,
            half_rx,
            done_tx,
        })
    }
}

fn remove_pending(inner: &RelayInner, session_id: &str, node_id: &NodeId) {
    if let Ok(mut state) = inner.state.lock()
        && let Some(pending) = state.pending.get(session_id)
        && pending.first_node == *node_id
    {
        state.pending.remove(session_id);
        inner
            .metrics
            .relay_pending_sessions
            .store(state.pending.len() as u32, Ordering::Relaxed);
    }
}

struct SessionMeter {
    session_bytes: AtomicU64,
    session_limit: u64,
    node_limits: HashMap<NodeId, (Arc<AtomicU64>, u64)>,
    pending_by_node: Mutex<HashMap<NodeId, u64>>,
    store: Arc<ServerStore>,
    metrics: Arc<ServerMetrics>,
}

impl SessionMeter {
    fn charge(&self, node_id: &NodeId, bytes: u64) -> VelaResult<()> {
        let session_total = self
            .session_bytes
            .fetch_add(bytes, Ordering::AcqRel)
            .saturating_add(bytes);
        if session_total > self.session_limit {
            return Err(rate_limited(
                "relay session byte quota exceeded",
                millis_until_next_month(Utc::now()),
            ));
        }
        if let Some((counter, limit)) = self.node_limits.get(node_id) {
            let node_total = counter
                .fetch_add(bytes, Ordering::AcqRel)
                .saturating_add(bytes);
            if node_total > *limit {
                return Err(rate_limited(
                    "relay node byte quota exceeded",
                    millis_until_next_month(Utc::now()),
                ));
            }
        }
        if let Ok(mut guard) = self.pending_by_node.lock() {
            let entry = guard.entry(node_id.clone()).or_insert(0);
            *entry = entry.saturating_add(bytes);
        }
        self.metrics.add_bytes_for_node(node_id, bytes);
        Ok(())
    }

    fn flush(&self) {
        let pending = self
            .pending_by_node
            .lock()
            .ok()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let period = usage_period(Utc::now());
        for (node_id, bytes) in pending {
            match self.store.add_period_usage(&node_id, &period, 0, bytes) {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(code = %error.code, "failed to persist relay usage");
                    if let Ok(mut guard) = self.pending_by_node.lock() {
                        let entry = guard.entry(node_id).or_insert(0);
                        *entry = entry.saturating_add(bytes);
                    }
                }
            }
        }
        self.sync_shared_usage();
    }

    fn sync_shared_usage(&self) {
        let period = usage_period(Utc::now());
        for (node_id, (counter, _)) in &self.node_limits {
            if let Ok(usage) = self.store.get_period_usage(node_id, &period) {
                let shared = usage.bytes_in.saturating_add(usage.bytes_out);
                counter.fetch_max(shared, Ordering::AcqRel);
            }
        }
    }
}

async fn run_relay_pair(
    inner: Arc<RelayInner>,
    claims: RelayTicketClaims,
    first: RelayHalf,
    second: RelayHalf,
) {
    let Ok(relay) = inner.relay_config() else {
        return;
    };
    let limits = inner.settings().limits.clone();
    let mut span = inner.trace.span("relay.session");
    span.attr("session_id", claims.relay_session_id.as_str());
    span.attr("relay_id", relay.relay_id.as_str());
    span.attr("node_a", claims.node_a.as_str());
    span.attr("node_b", claims.node_b.as_str());
    let started = Instant::now();
    let max_session_bytes = claims.max_bytes.min(limits.per_node_max_monthly_bytes);
    let mut node_limits = HashMap::new();
    for node_id in [&claims.node_a, &claims.node_b] {
        match inner.node_usage_counter(node_id) {
            Ok(counter) => {
                node_limits.insert(
                    node_id.clone(),
                    (counter, limits.per_node_max_monthly_bytes),
                );
            }
            Err(error) => {
                tracing::warn!(code = %error.code, "cannot initialize relay quota counter");
                span.fail(error.code.as_str());
                span.finish();
                return;
            }
        }
    }
    let meter = Arc::new(SessionMeter {
        session_bytes: AtomicU64::new(0),
        session_limit: max_session_bytes,
        node_limits,
        pending_by_node: Mutex::new(HashMap::new()),
        store: Arc::clone(&inner.store),
        metrics: Arc::clone(&inner.metrics),
    });
    let bandwidth = claims.bandwidth_bps.min(limits.per_node_bandwidth_bps);
    let bucket_a = inner.rate_bucket(&claims.node_a, bandwidth);
    let bucket_b = inner.rate_bucket(&claims.node_b, bandwidth);
    let idle_timeout = Duration::from_secs(limits.idle_timeout_s);
    let max_duration = Duration::from_secs(
        claims
            .max_duration_s
            .min(limits.per_node_max_session_duration_s),
    );
    let a_to_b = copy_direction(
        first.reader,
        second.writer,
        &claims.node_a,
        Arc::clone(&meter),
        bucket_a,
        idle_timeout,
        Arc::clone(&inner),
    );
    let b_to_a = copy_direction(
        second.reader,
        first.writer,
        &claims.node_b,
        Arc::clone(&meter),
        bucket_b,
        idle_timeout,
        Arc::clone(&inner),
    );
    tokio::pin!(a_to_b);
    tokio::pin!(b_to_a);
    let mut force = inner.force_shutdown.clone();
    let mut flush_tick = tokio::time::interval(USAGE_FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sync_tick = tokio::time::interval(USAGE_SYNC_INTERVAL);
    sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut quota_limited = false;
    let mut quota_reason = "session_quota";
    let quota_result = tokio::time::timeout(max_duration, async {
        loop {
            tokio::select! {
                result = &mut a_to_b => break result,
                result = &mut b_to_a => break result,
                _ = force.changed() => break Ok(()),
                _ = flush_tick.tick() => meter.flush(),
                _ = sync_tick.tick() => meter.sync_shared_usage(),
            }
        }
    })
    .await;
    match quota_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            if error.code == ErrorCode::RateLimited {
                quota_limited = true;
                quota_reason = if error.message.contains("duration") {
                    "duration_quota"
                } else {
                    "session_quota"
                };
            }
            span.fail(error.code.as_str());
            tracing::debug!(code = %error.code, "relay forwarding ended with quota/rate limit");
        }
        Err(_) => {
            quota_limited = true;
            quota_reason = "duration_quota";
            span.fail("rate_limited");
            tracing::debug!(session = %claims.relay_session_id, "relay session exceeded max duration");
        }
    }
    meter.flush();
    let elapsed = started.elapsed();
    inner.metrics.observe_relay_session(elapsed.as_secs_f64());
    span.attr("duration_ms", elapsed.as_millis() as i64);
    span.attr("session_bytes", meter.session_bytes.load(Ordering::Relaxed));
    span.finish();
    inner.finish_session(&claims.relay_session_id);
    if quota_limited {
        ServerMetrics::inc(&inner.metrics.relay_quota_rejections);
        inner.metrics.record_relay_rejection(quota_reason);
    }
}

async fn copy_direction(
    mut reader: Box<dyn AsyncRead + Send + Unpin>,
    mut writer: Box<dyn AsyncWrite + Send + Unpin>,
    sender_node: &NodeId,
    meter: Arc<SessionMeter>,
    bucket: Arc<TokenBucket>,
    idle_timeout: Duration,
    inner: Arc<RelayInner>,
) -> VelaResult<()> {
    let mut buffer = vec![0_u8; 16 * 1024];
    let sender_node = sender_node.clone();
    let mut force = inner.force_shutdown.clone();
    loop {
        if *force.borrow() {
            return Ok(());
        }
        let read = tokio::select! {
            _ = force.changed() => return Ok(()),
            read = tokio::time::timeout(idle_timeout, reader.read(&mut buffer)) => read,
        };
        let count = match read {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(count)) => count,
            Ok(Err(_)) => return Ok(()),
            Err(_) => return Ok(()),
        };
        let bytes = count as u64;
        // Charge quotas and per-node bandwidth before forwarding. The
        // observer (test builds only) sees only opaque relayed bytes.
        meter.charge(&sender_node, bytes)?;
        #[cfg(feature = "test-support")]
        if let Ok(guard) = inner.traffic_observer.lock()
            && let Some(observer) = guard.as_ref()
        {
            observer(&buffer[..count]);
        }
        bucket.acquire(bytes).await;
        writer
            .write_all(&buffer[..count])
            .await
            .map_err(|error| VelaError::unavailable(format!("relay write failed: {error}")))?;
        writer
            .flush()
            .await
            .map_err(|error| VelaError::unavailable(format!("relay flush failed: {error}")))?;
    }
}

fn millis_until_next_month(now: chrono::DateTime<Utc>) -> u64 {
    let (year, month) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    let next = Utc
        .with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .unwrap_or(now + chrono::Duration::days(1));
    let millis = (next - now).num_milliseconds().max(1000) as u64;
    millis.min(31 * 24 * 3600 * 1000)
}
