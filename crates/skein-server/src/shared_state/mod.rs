//! External weak-state backends (Redis and etcd) with an explicit
//! availability policy.
//!
//! [`WeakState`] is intentionally synchronous because coordination and relay
//! handlers call it from short synchronous sections. Each external backend
//! therefore owns a dedicated OS worker thread running a current-thread Tokio
//! runtime; callers block on a bounded channel wait, never on the caller's
//! Tokio runtime. All operations are individually timed out by
//! `shared_state.request_timeout_ms`.

mod etcd;
mod redis;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde_json::json;
use skein_types::{ErrorCode, NetworkId, NodeId, SkeinError, SkeinResult};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::cluster::{
    InstanceRecord, MemoryWeakState, PendingRelayRecord, PresenceRecord, RelayLoadRecord,
    WeakState, WeakStateStatus,
};
use crate::config::ServerConfig;
use crate::metrics::ServerMetrics;
use crate::store::{RelayUsage, ServerStore};

const STALE_INSTANCE_LIMIT: usize = 256;
const RETRY_BACKOFF: Duration = Duration::from_secs(2);

pub(crate) trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}
pub(crate) type BoxIoStream = Box<dyn IoStream>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Collection {
    Instances,
    Presence,
    PendingRelays,
    RelayLoad,
}

impl Collection {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Instances => "instances",
            Self::Presence => "presence",
            Self::PendingRelays => "pending_relays",
            Self::RelayLoad => "relay_load",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ExternalOptions {
    pub url: String,
    pub key_prefix: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ca_pem: Option<String>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub allow_memory_fallback: bool,
}

pub(crate) trait Backend: Send + Sync {
    fn ping(&self) -> SkeinResult<()>;
    fn get(&self, collection: Collection, id: &str) -> SkeinResult<Option<String>>;
    fn get_all(&self, collection: Collection) -> SkeinResult<Vec<String>>;
    fn put(&self, collection: Collection, id: &str, value: &str) -> SkeinResult<()>;
    fn delete(&self, collection: Collection, id: &str) -> SkeinResult<()>;
    fn add_usage(
        &self,
        node_id: &str,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()>;
    fn get_usage(&self, node_id: &str, period: &str) -> SkeinResult<(u64, u64)>;
}

pub(crate) fn read_secret_file(path: &str) -> SkeinResult<String> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        SkeinError::unavailable(format!("cannot read secret file {path}: {error}"))
    })?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

pub(crate) fn external_unavailable(backend: &str, message: impl Into<String>) -> SkeinError {
    let message = message.into();
    SkeinError::new(
        ErrorCode::Unavailable,
        format!("shared state backend `{backend}` unavailable: {message}"),
    )
    .with_details(json!({ "reason": "shared_state_unavailable", "backend": backend }))
    .with_retryable(true)
}

pub(crate) async fn connect_stream(
    tls: bool,
    host: &str,
    port: u16,
    ca_pem: Option<&str>,
    timeout: Duration,
) -> SkeinResult<BoxIoStream> {
    let connect = async {
        let mut addresses = tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| {
                external_unavailable("external", format!("resolve {host}:{port}: {error}"))
            })?;
        let address = addresses.next().ok_or_else(|| {
            external_unavailable("external", format!("resolve {host}:{port}: no addresses"))
        })?;
        let tcp = TcpStream::connect(address).await.map_err(|error| {
            external_unavailable("external", format!("connect {address}: {error}"))
        })?;
        let _ = tcp.set_nodelay(true);
        if !tls {
            return Ok(Box::new(tcp) as BoxIoStream);
        }
        let ca_pem = ca_pem.ok_or_else(|| {
            SkeinError::validation("CA bundle is required for TLS external backends")
        })?;
        let mut roots = rustls::RootCertStore::empty();
        let mut reader = std::io::BufReader::new(ca_pem.as_bytes());
        let mut added = 0_usize;
        for cert in rustls_pemfile::certs(&mut reader) {
            let cert = cert.map_err(|error| {
                SkeinError::validation(format!("invalid CA bundle for external backend: {error}"))
            })?;
            roots.add(cert).map_err(|error| {
                SkeinError::validation(format!("invalid CA certificate: {error}"))
            })?;
            added += 1;
        }
        if added == 0 {
            return Err(SkeinError::validation(
                "CA bundle for external backend contained no certificates",
            ));
        }
        let provider = skein_network::transport::crypto_provider();
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|error| SkeinError::internal(format!("configure external TLS: {error}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name =
            rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|error| {
                SkeinError::validation(format!("invalid TLS server name `{host}`: {error}"))
            })?;
        let stream = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config))
            .connect(server_name, tcp)
            .await
            .map_err(|error| {
                external_unavailable(
                    "external",
                    format!("TLS handshake with {host}:{port}: {error}"),
                )
            })?;
        Ok(Box::new(stream) as BoxIoStream)
    };
    tokio::time::timeout(timeout, connect).await.map_err(|_| {
        SkeinError::new(
            ErrorCode::Timeout,
            format!("external backend connection to {host}:{port} timed out"),
        )
        .with_retryable(true)
    })?
}

pub(crate) struct WorkerRequest {
    pub operation: WorkerOperation,
    pub reply: std::sync::mpsc::SyncSender<SkeinResult<WorkerReply>>,
}

#[derive(Debug, Clone)]
pub(crate) enum WorkerOperation {
    Ping,
    Get {
        collection: Collection,
        id: String,
    },
    GetAll {
        collection: Collection,
    },
    Put {
        collection: Collection,
        id: String,
        value: String,
    },
    Delete {
        collection: Collection,
        id: String,
    },
    AddUsage {
        node_id: String,
        period: String,
        bytes_in: u64,
        bytes_out: u64,
    },
    GetUsage {
        node_id: String,
        period: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum WorkerReply {
    Empty,
    Value(Option<String>),
    Values(Vec<String>),
    Usage { bytes_in: u64, bytes_out: u64 },
}

pub(crate) fn call_worker(
    tx: &std::sync::mpsc::SyncSender<WorkerRequest>,
    operation: WorkerOperation,
    timeout: Duration,
) -> SkeinResult<WorkerReply> {
    let (reply, receiver) = std::sync::mpsc::sync_channel(1);
    let deadline = Instant::now() + timeout;
    let mut request = WorkerRequest { operation, reply };
    loop {
        match tx.try_send(request) {
            Ok(()) => break,
            Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(SkeinError::new(
                        ErrorCode::Timeout,
                        "external backend request queue timed out",
                    )
                    .with_retryable(true));
                }
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
                request = returned;
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                return Err(external_unavailable(
                    "external",
                    "backend worker is not running",
                ));
            }
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(
            SkeinError::new(ErrorCode::Timeout, "external backend operation timed out")
                .with_retryable(true),
        );
    }
    match receiver.recv_timeout(remaining) {
        Ok(result) => result,
        Err(_) => Err(
            SkeinError::new(ErrorCode::Timeout, "external backend operation timed out")
                .with_retryable(true),
        ),
    }
}

pub(crate) fn worker_timeout(backend: &str) -> SkeinError {
    SkeinError::new(ErrorCode::Timeout, format!("{backend} request timed out")).with_retryable(true)
}

struct CircuitState {
    open_until: Option<Instant>,
    last_error: Option<String>,
}

/// A [`WeakState`] backed by Redis or etcd, with optional local memory
/// fallback governed by `shared_state.on_unavailable`.
pub struct ExternalWeakState {
    backend: Box<dyn Backend>,
    backend_name: String,
    fallback: Option<Arc<MemoryWeakState>>,
    store: Arc<ServerStore>,
    circuit: Mutex<CircuitState>,
    metrics: Arc<ServerMetrics>,
}

impl ExternalWeakState {
    fn new(
        backend: Box<dyn Backend>,
        backend_name: String,
        options: &ExternalOptions,
        store: Arc<ServerStore>,
        metrics: Arc<ServerMetrics>,
    ) -> Self {
        Self {
            backend,
            backend_name,
            fallback: options
                .allow_memory_fallback
                .then(|| Arc::new(MemoryWeakState::default())),
            store,
            circuit: Mutex::new(CircuitState {
                open_until: None,
                last_error: None,
            }),
            metrics,
        }
    }

    fn lock_circuit(&self) -> std::sync::MutexGuard<'_, CircuitState> {
        self.circuit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn mark_healthy(&self) {
        let mut circuit = self.lock_circuit();
        circuit.open_until = None;
        circuit.last_error = None;
        self.metrics.shared_state_up.store(true, Ordering::Relaxed);
        self.metrics
            .shared_state_degraded
            .store(false, Ordering::Relaxed);
    }

    fn mark_failure(&self, error: &SkeinError) {
        let mut circuit = self.lock_circuit();
        circuit.open_until = Some(Instant::now() + RETRY_BACKOFF);
        circuit.last_error = Some(error.message.clone());
        self.metrics.shared_state_up.store(false, Ordering::Relaxed);
        self.metrics
            .shared_state_degraded
            .store(self.fallback.is_some(), Ordering::Relaxed);
        self.metrics
            .shared_state_errors
            .fetch_add(1, Ordering::Relaxed);
    }

    fn unavailable_error(&self, source: &SkeinError) -> SkeinError {
        let mut error = external_unavailable(&self.backend_name, source.message.clone());
        if let Some(details) = error
            .details
            .as_mut()
            .and_then(|value| value.as_object_mut())
        {
            details.insert("degraded".to_owned(), json!(self.fallback.is_some()));
            details.insert("source_code".to_owned(), json!(source.code.as_str()));
        }
        error
    }

    fn execute<T>(
        &self,
        external: impl FnOnce(&dyn Backend) -> SkeinResult<T>,
        fallback: impl FnOnce(&MemoryWeakState) -> SkeinResult<T>,
    ) -> SkeinResult<T> {
        let cached = {
            let circuit = self.lock_circuit();
            if circuit
                .open_until
                .is_some_and(|until| Instant::now() < until)
            {
                Some(circuit.last_error.clone().unwrap_or_else(|| {
                    "external weak-state backend is temporarily unavailable".to_owned()
                }))
            } else {
                None
            }
        };
        if let Some(message) = cached {
            return self.degrade_or_error(fallback, &message);
        }
        match external(self.backend.as_ref()) {
            Ok(value) => {
                self.mark_healthy();
                Ok(value)
            }
            Err(error) => {
                self.mark_failure(&error);
                self.degrade_or_error(fallback, &error.message)
            }
        }
    }

    fn degrade_or_error<T>(
        &self,
        fallback: impl FnOnce(&MemoryWeakState) -> SkeinResult<T>,
        message: &str,
    ) -> SkeinResult<T> {
        if let Some(memory) = &self.fallback {
            self.metrics
                .shared_state_degraded
                .store(true, Ordering::Relaxed);
            return fallback(memory);
        }
        Err(self.unavailable_error(&SkeinError::unavailable(message.to_owned())))
    }

    fn execute_usage<T>(
        &self,
        external: impl FnOnce(&dyn Backend) -> SkeinResult<T>,
        local_store: impl FnOnce(&ServerStore) -> SkeinResult<T>,
        memory_fallback: impl FnOnce(&MemoryWeakState) -> SkeinResult<T>,
    ) -> SkeinResult<T> {
        let cached = {
            let circuit = self.lock_circuit();
            if circuit
                .open_until
                .is_some_and(|until| Instant::now() < until)
            {
                Some(circuit.last_error.clone().unwrap_or_else(|| {
                    "external weak-state backend is temporarily unavailable".to_owned()
                }))
            } else {
                None
            }
        };
        if let Some(message) = cached {
            return if let Some(memory) = &self.fallback {
                self.metrics
                    .shared_state_degraded
                    .store(true, Ordering::Relaxed);
                local_store(&self.store).or_else(|_| memory_fallback(memory))
            } else {
                Err(self.unavailable_error(&SkeinError::unavailable(message)))
            };
        }
        match external(self.backend.as_ref()) {
            Ok(value) => {
                self.mark_healthy();
                Ok(value)
            }
            Err(error) => {
                self.mark_failure(&error);
                if let Some(memory) = &self.fallback {
                    self.metrics
                        .shared_state_degraded
                        .store(true, Ordering::Relaxed);
                    local_store(&self.store).or_else(|_| memory_fallback(memory))
                } else {
                    Err(self.unavailable_error(&error))
                }
            }
        }
    }

    fn encode<T: serde::Serialize>(record: &T) -> SkeinResult<String> {
        serde_json::to_string(record)
            .map_err(|error| SkeinError::internal(format!("serialize weak-state record: {error}")))
    }

    fn decode<T: DeserializeOwned>(raw: &str) -> SkeinResult<T> {
        serde_json::from_str(raw)
            .map_err(|error| SkeinError::internal(format!("corrupt weak-state record: {error}")))
    }
}

pub fn open_external_weak_state(
    config: &ServerConfig,
    store: Arc<ServerStore>,
    metrics: Arc<ServerMetrics>,
) -> SkeinResult<Arc<dyn WeakState>> {
    let shared = &config.shared_state;
    let url = shared.url.clone().ok_or_else(|| {
        SkeinError::validation("shared_state.url is required for external backends")
    })?;
    let password = match &shared.password_file {
        Some(path) => Some(read_secret_file(path)?),
        None => None,
    };
    let ca_pem = match &shared.ca_file {
        Some(path) => Some(std::fs::read_to_string(path).map_err(|error| {
            SkeinError::unavailable(format!("cannot read shared_state.ca_file {path}: {error}"))
        })?),
        None => None,
    };
    let options = ExternalOptions {
        url,
        key_prefix: shared.key_prefix.clone(),
        username: shared.username.clone(),
        password,
        ca_pem,
        connect_timeout: Duration::from_millis(shared.connect_timeout_ms),
        request_timeout: Duration::from_millis(shared.request_timeout_ms),
        allow_memory_fallback: shared.on_unavailable == "memory",
    };
    let backend: Box<dyn Backend> = match shared.backend.as_str() {
        "redis" => Box::new(redis::RedisBackend::spawn(&options)?),
        "etcd" => Box::new(etcd::EtcdBackend::spawn(&options)?),
        other => {
            return Err(SkeinError::validation(format!(
                "unsupported shared_state.backend `{other}`"
            )));
        }
    };
    let state = ExternalWeakState::new(
        backend,
        shared.backend.clone(),
        &options,
        store,
        metrics.clone(),
    );
    match state.backend.ping() {
        Ok(()) => {
            state.mark_healthy();
            tracing::info!(
                backend = %shared.backend,
                mode = if options.allow_memory_fallback { "memory-on-failure" } else { "fail" },
                "external weak-state backend connected"
            );
            Ok(Arc::new(state))
        }
        Err(error) => {
            if options.allow_memory_fallback {
                state.mark_failure(&error);
                tracing::warn!(
                    backend = %shared.backend,
                    code = %error.code,
                    "external weak-state backend unavailable at startup; serving from memory fallback"
                );
                Ok(Arc::new(state))
            } else {
                state.mark_failure(&error);
                Err(state.unavailable_error(&error))
            }
        }
    }
}

impl WeakState for ExternalWeakState {
    fn status(&self) -> WeakStateStatus {
        let circuit = self.lock_circuit();
        let open = circuit
            .open_until
            .is_some_and(|until| Instant::now() < until);
        WeakStateStatus {
            backend: self.backend_name.clone(),
            mode: if open && self.fallback.is_some() {
                "memory_fallback".to_owned()
            } else {
                "external".to_owned()
            },
            healthy: !open,
            degraded: open && self.fallback.is_some(),
            last_error: circuit.last_error.clone(),
        }
    }

    fn upsert_instance(&self, record: &InstanceRecord) -> SkeinResult<()> {
        let encoded = Self::encode(record)?;
        let id = record.instance_id.clone();
        self.execute(
            |backend| backend.put(Collection::Instances, &id, &encoded),
            |memory| memory.upsert_instance(record),
        )
    }

    fn remove_instance(&self, instance_id: &str) -> SkeinResult<()> {
        self.execute(
            |backend| backend.delete(Collection::Instances, instance_id),
            |memory| memory.remove_instance(instance_id),
        )
    }

    fn list_instances(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<InstanceRecord>> {
        let raw = self.execute(
            |backend| backend.get_all(Collection::Instances),
            |memory| {
                Ok(memory
                    .list_instances(now, ttl)?
                    .into_iter()
                    .filter_map(|record| serde_json::to_string(&record).ok())
                    .collect::<Vec<_>>())
            },
        )?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut items = Vec::new();
        for encoded in raw {
            let instance: InstanceRecord = Self::decode(&encoded)?;
            if now.signed_duration_since(instance.last_heartbeat) <= ttl {
                items.push(instance);
            }
        }
        items.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
        items.truncate(STALE_INSTANCE_LIMIT);
        Ok(items)
    }

    fn set_node_presence(&self, record: &PresenceRecord) -> SkeinResult<()> {
        let encoded = Self::encode(record)?;
        let id = record.node_id.as_str().to_owned();
        self.execute(
            |backend| backend.put(Collection::Presence, &id, &encoded),
            |memory| memory.set_node_presence(record),
        )
    }

    fn remove_node_presence(&self, node_id: &NodeId) -> SkeinResult<()> {
        self.execute(
            |backend| backend.delete(Collection::Presence, node_id.as_str()),
            |memory| memory.remove_node_presence(node_id),
        )
    }

    fn get_node_presence(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Option<PresenceRecord>> {
        let raw = self.execute(
            |backend| backend.get(Collection::Presence, node_id.as_str()),
            |memory| {
                Ok(memory
                    .get_node_presence(node_id, now, ttl)?
                    .and_then(|record| serde_json::to_string(&record).ok()))
            },
        )?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let record: PresenceRecord = Self::decode(&raw)?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        if now.signed_duration_since(record.last_seen) > ttl {
            return Ok(None);
        }
        Ok(Some(record))
    }

    fn list_node_presence(
        &self,
        network_id: &NetworkId,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<PresenceRecord>> {
        let raw = self.execute(
            |backend| backend.get_all(Collection::Presence),
            |memory| {
                Ok(memory
                    .list_node_presence(network_id, now, ttl)?
                    .into_iter()
                    .filter_map(|record| serde_json::to_string(&record).ok())
                    .collect::<Vec<_>>())
            },
        )?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut records = Vec::new();
        for encoded in raw {
            let record: PresenceRecord = Self::decode(&encoded)?;
            if &record.network_id == network_id
                && now.signed_duration_since(record.last_seen) <= ttl
            {
                records.push(record);
            }
        }
        records.sort_by(|left, right| left.node_id.as_str().cmp(right.node_id.as_str()));
        Ok(records)
    }

    fn save_pending_relay(&self, record: &PendingRelayRecord) -> SkeinResult<()> {
        let encoded = Self::encode(record)?;
        let id = record.claims.relay_session_id.clone();
        self.execute(
            |backend| backend.put(Collection::PendingRelays, &id, &encoded),
            |memory| memory.save_pending_relay(record),
        )
    }

    fn list_pending_relays(
        &self,
        node_id: &NodeId,
        now: DateTime<Utc>,
    ) -> SkeinResult<Vec<PendingRelayRecord>> {
        let raw = self.execute(
            |backend| backend.get_all(Collection::PendingRelays),
            |memory| {
                Ok(memory
                    .list_pending_relays(node_id, now)?
                    .into_iter()
                    .filter_map(|record| serde_json::to_string(&record).ok())
                    .collect::<Vec<_>>())
            },
        )?;
        let mut records = Vec::new();
        for encoded in raw {
            let record: PendingRelayRecord = Self::decode(&encoded)?;
            if (&record.claims.node_a == node_id || &record.claims.node_b == node_id)
                && record.expires_at > now
            {
                records.push(record);
            }
        }
        records.sort_by_key(|left| left.created_at);
        Ok(records)
    }

    fn remove_pending_relay(&self, relay_session_id: &str) -> SkeinResult<()> {
        self.execute(
            |backend| backend.delete(Collection::PendingRelays, relay_session_id),
            |memory| memory.remove_pending_relay(relay_session_id),
        )
    }

    fn upsert_relay_load(&self, record: &RelayLoadRecord) -> SkeinResult<()> {
        let encoded = Self::encode(record)?;
        let id = record.relay_id.clone();
        self.execute(
            |backend| backend.put(Collection::RelayLoad, &id, &encoded),
            |memory| memory.upsert_relay_load(record),
        )
    }

    fn remove_relay_load(&self, relay_id: &str) -> SkeinResult<()> {
        self.execute(
            |backend| backend.delete(Collection::RelayLoad, relay_id),
            |memory| memory.remove_relay_load(relay_id),
        )
    }

    fn list_relay_loads(
        &self,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> SkeinResult<Vec<RelayLoadRecord>> {
        let raw = self.execute(
            |backend| backend.get_all(Collection::RelayLoad),
            |memory| {
                Ok(memory
                    .list_relay_loads(now, ttl)?
                    .into_iter()
                    .filter_map(|record| serde_json::to_string(&record).ok())
                    .collect::<Vec<_>>())
            },
        )?;
        let ttl = chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::seconds(15));
        let mut records = Vec::new();
        for encoded in raw {
            let record: RelayLoadRecord = Self::decode(&encoded)?;
            if now.signed_duration_since(record.last_heartbeat) <= ttl {
                records.push(record);
            }
        }
        records.sort_by(|left, right| left.relay_id.cmp(&right.relay_id));
        Ok(records)
    }

    fn add_node_usage(
        &self,
        node_id: &NodeId,
        period: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) -> SkeinResult<()> {
        self.execute_usage(
            |backend| backend.add_usage(node_id.as_str(), period, bytes_in, bytes_out),
            |store| store.add_period_usage(node_id, period, bytes_in, bytes_out),
            |memory| memory.add_node_usage(node_id, period, bytes_in, bytes_out),
        )
    }

    fn get_node_usage(&self, node_id: &NodeId, period: &str) -> SkeinResult<RelayUsage> {
        let (bytes_in, bytes_out) = self.execute_usage(
            |backend| backend.get_usage(node_id.as_str(), period),
            |store| {
                let usage = store.get_period_usage(node_id, period)?;
                Ok((usage.bytes_in, usage.bytes_out))
            },
            |memory| {
                let usage = memory.get_node_usage(node_id, period)?;
                Ok((usage.bytes_in, usage.bytes_out))
            },
        )?;
        Ok(RelayUsage {
            node_id: node_id.clone(),
            bytes_in,
            bytes_out,
            updated_at: Utc::now(),
        })
    }

    fn prune(&self, now: DateTime<Utc>, presence_ttl: Duration) -> SkeinResult<()> {
        self.execute(
            |backend| {
                for encoded in backend.get_all(Collection::PendingRelays)? {
                    let record: PendingRelayRecord = Self::decode(&encoded)?;
                    if record.expires_at <= now {
                        backend
                            .delete(Collection::PendingRelays, &record.claims.relay_session_id)?;
                    }
                }
                let cutoff = now
                    - chrono::Duration::from_std(presence_ttl)
                        .unwrap_or(chrono::Duration::seconds(15));
                for encoded in backend.get_all(Collection::Presence)? {
                    let record: PresenceRecord = Self::decode(&encoded)?;
                    if record.last_seen <= cutoff {
                        backend.delete(Collection::Presence, record.node_id.as_str())?;
                    }
                }
                Ok(())
            },
            |memory| memory.prune(now, presence_ttl),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::Utc;
    use skein_types::{CandidateAddr, NetworkId, NodeId, NodeState, RelayTicketClaims};

    use super::*;
    use crate::cluster::{PendingRelayRecord, PresenceRecord};
    use crate::config::example_config;
    use crate::metrics::ServerMetrics;
    use crate::shared_state::etcd::fake::FakeEtcd;
    use crate::shared_state::redis::fake::FakeRedis;

    fn external_config(backend: &str, url: &str, on_unavailable: &str) -> ServerConfig {
        let mut config = example_config();
        config.role = skein_types::ServerRole::SignalingOnly;
        config.relay = None;
        config.shared_state.backend = backend.to_owned();
        config.shared_state.url = Some(url.to_owned());
        config.shared_state.key_prefix = "test/skein/".to_owned();
        config.shared_state.on_unavailable = on_unavailable.to_owned();
        config.shared_state.connect_timeout_ms = 300;
        config.shared_state.request_timeout_ms = 1000;
        config
    }

    fn presence(network_id: &NetworkId, node_id: &NodeId, now: DateTime<Utc>) -> PresenceRecord {
        PresenceRecord {
            node_id: node_id.clone(),
            network_id: network_id.clone(),
            instance_id: "inst-a".to_owned(),
            node: NodeState {
                network_id: network_id.clone(),
                node_id: node_id.clone(),
                node_name: "node-a".to_owned(),
                tenant_id: "tenant".to_owned(),
                virtual_ip: Some("10.88.0.1".to_owned()),
                online: true,
                capabilities: Vec::new(),
                candidates: Vec::<CandidateAddr>::new(),
                observed_addr: None,
                nat_type: None,
                agent_version: None,
                cert_not_after: None,
                updated_at: now,
            },
            last_seen: now,
        }
    }

    fn test_store() -> (tempfile::TempDir, Arc<ServerStore>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ServerStore::open(&dir.path().join("server.db")).unwrap());
        (dir, store)
    }

    fn pending_relay(
        network_id: &NetworkId,
        node_id: &NodeId,
        now: DateTime<Utc>,
    ) -> PendingRelayRecord {
        let claims = RelayTicketClaims {
            ticket_id: "tkt_test".to_owned(),
            network_id: network_id.clone(),
            tenant_id: "tenant".to_owned(),
            relay_id: "relay-a".to_owned(),
            relay_url: "quic://relay.example.com:7444".to_owned(),
            relay_session_id: "rs_test".to_owned(),
            node_a: node_id.clone(),
            node_b: NodeId::new(),
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(60),
            max_bytes: 1024,
            max_duration_s: 60,
            bandwidth_bps: 1024,
            nonce: "nonce".to_owned(),
        };
        PendingRelayRecord {
            expires_at: claims.expires_at,
            created_at: now,
            claims,
            ticket: "ticket".to_owned(),
            fallback_relay_urls: Vec::new(),
        }
    }

    fn exercise_state(state_a: Arc<dyn WeakState>, state_b: Arc<dyn WeakState>) {
        let now = Utc::now();
        let network_id = NetworkId::new();
        let node_id = NodeId::new();
        state_a
            .set_node_presence(&presence(&network_id, &node_id, now))
            .unwrap();
        let seen = state_b
            .get_node_presence(&node_id, now, Duration::from_secs(30))
            .unwrap()
            .expect("presence visible from second instance");
        assert_eq!(seen.instance_id, "inst-a");
        assert_eq!(
            state_b
                .list_node_presence(&network_id, now, Duration::from_secs(30))
                .unwrap()
                .len(),
            1
        );
        assert!(
            state_b
                .get_node_presence(
                    &node_id,
                    now + chrono::Duration::seconds(60),
                    Duration::from_secs(30)
                )
                .unwrap()
                .is_none()
        );
        state_a
            .save_pending_relay(&pending_relay(&network_id, &node_id, now))
            .unwrap();
        let pending = state_b.list_pending_relays(&node_id, now).unwrap();
        assert_eq!(pending.len(), 1);
        state_b.remove_pending_relay("rs_test").unwrap();
        assert!(
            state_a
                .list_pending_relays(&node_id, now)
                .unwrap()
                .is_empty()
        );

        let stale = presence(&network_id, &node_id, now - chrono::Duration::seconds(120));
        state_a.set_node_presence(&stale).unwrap();
        state_b.prune(now, Duration::from_secs(30)).unwrap();
        assert!(
            state_a
                .get_node_presence(
                    &stale.node_id,
                    now + chrono::Duration::seconds(10),
                    Duration::from_secs(3600)
                )
                .unwrap()
                .is_none()
        );

        assert_eq!(
            (
                state_b
                    .get_node_usage(&node_id, "2026-12")
                    .unwrap()
                    .bytes_in,
                state_b
                    .get_node_usage(&node_id, "2026-12")
                    .unwrap()
                    .bytes_out
            ),
            (0, 0)
        );
        state_a.add_node_usage(&node_id, "2026-12", 10, 20).unwrap();
        let usage = state_b.get_node_usage(&node_id, "2026-12").unwrap();
        assert_eq!((usage.bytes_in, usage.bytes_out), (10, 20));
        state_b.add_node_usage(&node_id, "2026-12", 0, 30).unwrap();
        let usage = state_a.get_node_usage(&node_id, "2026-12").unwrap();
        assert_eq!((usage.bytes_in, usage.bytes_out), (10, 50));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_adapter_shares_state_and_prunes() {
        let fake = FakeRedis::start().await;
        let url = format!("redis://{}", fake.address);
        let config = external_config("redis", &url, "fail");
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state_a =
            open_external_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics)).unwrap();
        let state_b =
            open_external_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics)).unwrap();
        assert_eq!(state_a.status().backend, "redis");
        assert!(state_a.status().healthy);
        tokio::task::spawn_blocking(move || exercise_state(state_a, state_b))
            .await
            .unwrap();
        assert!(metrics.shared_state_up.load(Ordering::Relaxed));
        assert!(fake.state.lock().await.commands > 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn etcd_adapter_shares_state_and_prunes() {
        let fake = FakeEtcd::start().await;
        let config = external_config("etcd", &fake.url, "fail");
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state_a =
            open_external_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics)).unwrap();
        let state_b =
            open_external_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics)).unwrap();
        assert_eq!(state_a.status().backend, "etcd");
        tokio::task::spawn_blocking(move || exercise_state(state_a, state_b))
            .await
            .unwrap();
        assert!(fake.state.lock().await.requests > 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_uses_password_file_and_acl_username() {
        let fake = FakeRedis::start().await;
        let dir = tempfile::tempdir().unwrap();
        let password_file = dir.path().join("redis.pass");
        std::fs::write(&password_file, "s3cret-value\n").unwrap();
        let mut config = external_config("redis", &format!("redis://{}/2", fake.address), "fail");
        config.shared_state.username = Some("skein".to_owned());
        config.shared_state.password_file = Some(password_file.display().to_string());
        let metrics = Arc::new(ServerMetrics::default());
        let (_db_dir, store) = test_store();
        let state = open_external_weak_state(&config, store, metrics).unwrap();
        tokio::task::spawn_blocking(move || {
            state.list_instances(Utc::now(), Duration::from_secs(30))
        })
        .await
        .unwrap()
        .unwrap();
        let guard = fake.state.lock().await;
        assert_eq!(
            guard.auth_commands[0],
            vec![
                "AUTH".to_owned(),
                "skein".to_owned(),
                "s3cret-value".to_owned()
            ]
        );
        assert_eq!(
            guard.auth_commands[1],
            vec!["SELECT".to_owned(), "2".to_owned()]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn etcd_uses_basic_auth_from_password_file() {
        use base64::Engine;
        let state = Arc::new(tokio::sync::Mutex::new(
            crate::shared_state::etcd::fake::FakeEtcdState::default(),
        ));
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("skein:s3cret-value")
        );
        state.lock().await.expected_authorization = Some(expected);
        let fake = FakeEtcd::start_with(state).await;
        let dir = tempfile::tempdir().unwrap();
        let password_file = dir.path().join("etcd.pass");
        std::fs::write(&password_file, "s3cret-value\n").unwrap();
        let mut config = external_config("etcd", &fake.url, "fail");
        config.shared_state.username = Some("skein".to_owned());
        config.shared_state.password_file = Some(password_file.display().to_string());
        let metrics = Arc::new(ServerMetrics::default());
        let (_db_dir, store) = test_store();
        let state = open_external_weak_state(&config, store, metrics).unwrap();
        tokio::task::spawn_blocking(move || {
            state.list_instances(Utc::now(), Duration::from_secs(30))
        })
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unavailable_external_backend_honors_fail_and_memory_policies() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let url = format!("redis://127.0.0.1:{port}");

        let fail_config = external_config("redis", &url, "fail");
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let error =
            open_external_weak_state(&fail_config, Arc::clone(&store), Arc::clone(&metrics))
                .err()
                .expect("fail policy must fail startup");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.details.unwrap()["reason"], "shared_state_unavailable");
        assert!(!metrics.shared_state_up.load(Ordering::Relaxed));

        let memory_config = external_config("redis", &url, "memory");
        let metrics = Arc::new(ServerMetrics::default());
        let state =
            open_external_weak_state(&memory_config, Arc::clone(&store), Arc::clone(&metrics))
                .unwrap();
        let status = state.status();
        assert_eq!(status.mode, "memory_fallback");
        assert!(status.degraded);
        assert!(!status.healthy);
        assert!(status.last_error.is_some());
        let now = Utc::now();
        let network_id = NetworkId::new();
        let node_id = NodeId::new();
        state
            .set_node_presence(&presence(&network_id, &node_id, now))
            .unwrap();
        assert!(
            state
                .get_node_presence(&node_id, now, Duration::from_secs(30))
                .unwrap()
                .is_some()
        );
        assert!(metrics.shared_state_degraded.load(Ordering::Relaxed));
        state.add_node_usage(&node_id, "2026-12", 0, 123).unwrap();
        let usage = state.get_node_usage(&node_id, "2026-12").unwrap();
        assert_eq!(usage.bytes_out, 123);
        let local = store.get_period_usage(&node_id, "2026-12").unwrap();
        assert_eq!(local.bytes_out, 123);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn call_worker_times_out_when_queue_is_full() {
        let (tx, _rx) = std::sync::mpsc::sync_channel::<WorkerRequest>(1);
        let (dummy_tx, _dummy_rx) = std::sync::mpsc::sync_channel(1);
        tx.try_send(WorkerRequest {
            operation: WorkerOperation::Ping,
            reply: dummy_tx,
        })
        .unwrap();
        let started = Instant::now();
        let error = call_worker(&tx, WorkerOperation::Ping, Duration::from_millis(80)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_timeout_covers_full_roundtrip_and_recovers() {
        let fake = FakeRedis::start().await;
        let mut config = external_config("redis", &format!("redis://{}", fake.address), "fail");
        config.shared_state.request_timeout_ms = 120;
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state = open_external_weak_state(&config, store, metrics).unwrap();
        let retry_state = Arc::clone(&state);
        let node_id = NodeId::new();
        let retry_node = node_id.clone();
        fake.state.lock().await.stall = true;
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(move || state.get_node_usage(&node_id, "2026-12"))
            .await
            .unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        let details = error.details.expect("timeout details");
        assert_eq!(details["reason"], "shared_state_unavailable");
        assert_eq!(details["source_code"], "timeout");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "timeout should be bounded by request_timeout_ms"
        );
        fake.state.lock().await.stall = false;
        tokio::time::sleep(Duration::from_millis(2_100)).await;
        let value =
            tokio::task::spawn_blocking(move || retry_state.get_node_usage(&retry_node, "2026-12"))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(value.bytes_out, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn etcd_timeout_covers_full_roundtrip() {
        let fake = FakeEtcd::start().await;
        let mut config = external_config("etcd", &fake.url, "fail");
        config.shared_state.request_timeout_ms = 120;
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state = open_external_weak_state(&config, store, metrics).unwrap();
        let node_id = NodeId::new();
        fake.state.lock().await.stall = true;
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(move || state.get_node_usage(&node_id, "2026-12"))
            .await
            .unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        let details = error.details.expect("timeout details");
        assert_eq!(details["reason"], "shared_state_unavailable");
        assert_eq!(details["source_code"], "timeout");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_outage_mid_flight_falls_back_or_errors() {
        let fake_state = Arc::new(tokio::sync::Mutex::new(
            crate::shared_state::redis::fake::FakeRedisState {
                fail_after: Some(1),
                ..Default::default()
            },
        ));
        let fake = FakeRedis::start_with(fake_state).await;
        let url = format!("redis://{}", fake.address);
        let now = Utc::now();
        let network_id = NetworkId::new();
        let node_id = NodeId::new();

        let fail_config = external_config("redis", &url, "fail");
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state =
            open_external_weak_state(&fail_config, Arc::clone(&store), Arc::clone(&metrics))
                .unwrap();
        let result = tokio::task::spawn_blocking(move || {
            state.set_node_presence(&presence(&network_id, &node_id, now))
        })
        .await
        .unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.details.unwrap()["reason"], "shared_state_unavailable");
        assert!(!metrics.shared_state_up.load(Ordering::Relaxed));
        assert!(!metrics.shared_state_degraded.load(Ordering::Relaxed));

        let memory_config = external_config("redis", &url, "memory");
        let metrics = Arc::new(ServerMetrics::default());
        let state =
            open_external_weak_state(&memory_config, Arc::clone(&store), Arc::clone(&metrics))
                .unwrap();
        let network_id = NetworkId::new();
        let node_id = NodeId::new();
        let result = tokio::task::spawn_blocking(move || {
            state.set_node_presence(&presence(&network_id, &node_id, now))?;
            state.get_node_presence(&node_id, now, Duration::from_secs(30))
        })
        .await
        .unwrap();
        assert!(result.unwrap().is_some());
        assert!(metrics.shared_state_degraded.load(Ordering::Relaxed));
    }

    async fn run_concurrent_usage(backend: &str, url: &str) {
        let mut config = external_config(backend, url, "fail");
        config.shared_state.request_timeout_ms = 2_000;
        let metrics = Arc::new(ServerMetrics::default());
        let (_dir, store) = test_store();
        let state_a: Arc<dyn WeakState> =
            open_external_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics)).unwrap();
        let state_b: Arc<dyn WeakState> =
            open_external_weak_state(&config, store, Arc::clone(&metrics)).unwrap();
        let node_id = NodeId::new();
        let mut handles = Vec::new();
        for state in [Arc::clone(&state_a), state_b] {
            let node_id = node_id.clone();
            handles.push(tokio::task::spawn_blocking(move || {
                for _ in 0..10 {
                    state.add_node_usage(&node_id, "2026-12", 0, 5).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        let usage = state_a.get_node_usage(&node_id, "2026-12").unwrap();
        assert_eq!(usage.bytes_out, 100, "backend {backend} lost an increment");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_backends_share_atomic_usage_counters() {
        let redis = FakeRedis::start().await;
        run_concurrent_usage("redis", &format!("redis://{}", redis.address)).await;
        let etcd = FakeEtcd::start().await;
        run_concurrent_usage("etcd", &etcd.url).await;
    }
}
