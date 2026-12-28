//! Local read-only Prometheus metrics for `skein-daemon`.
//!
//! The listener is restricted to loopback addresses and only answers
//! `GET /metrics`; it is an operations endpoint, not a product Web API.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skein_core::HealthRepository;
use skein_server::metrics::LATENCY_BUCKETS;
use skein_store::SqliteStore;
use skein_types::{ForwardStats, SkeinError, SkeinResult, rpc::methods, version::VERSION};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::events::EventBus;
use crate::forward::ForwardManager;
use crate::operations::OperationManager;

const MAX_REQUEST_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Default)]
struct LatencyStats {
    buckets: [u64; LATENCY_BUCKETS.len()],
    count: u64,
    sum: f64,
}

impl LatencyStats {
    fn observe(&mut self, seconds: f64) {
        let seconds = seconds.max(0.0);
        self.count = self.count.saturating_add(1);
        self.sum += seconds;
        for (index, bucket) in LATENCY_BUCKETS.iter().enumerate() {
            if seconds <= *bucket {
                self.buckets[index] = self.buckets[index].saturating_add(1);
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct MethodStats {
    requests_total: u64,
    errors_total: u64,
    latency: LatencyStats,
}

pub struct DaemonMetrics {
    started_at: Instant,
    rpc_requests_total: AtomicU64,
    rpc_errors_total: AtomicU64,
    idempotent_replays_total: AtomicU64,
    methods: Mutex<BTreeMap<String, MethodStats>>,
    rpc_errors: Mutex<BTreeMap<(String, String), u64>>,
}

impl Default for DaemonMetrics {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            rpc_requests_total: AtomicU64::new(0),
            rpc_errors_total: AtomicU64::new(0),
            idempotent_replays_total: AtomicU64::new(0),
            methods: Mutex::new(BTreeMap::new()),
            rpc_errors: Mutex::new(BTreeMap::new()),
        }
    }
}

impl DaemonMetrics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn record_request(
        &self,
        method: &str,
        seconds: f64,
        error_code: Option<&str>,
        replayed: bool,
    ) {
        let label = if methods::ALL.contains(&method) {
            method
        } else {
            "unknown"
        };
        self.rpc_requests_total.fetch_add(1, Ordering::Relaxed);
        if error_code.is_some() {
            self.rpc_errors_total.fetch_add(1, Ordering::Relaxed);
        }
        if replayed {
            self.idempotent_replays_total
                .fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut guard) = self.methods.lock() {
            let entry = guard.entry(label.to_owned()).or_default();
            entry.requests_total = entry.requests_total.saturating_add(1);
            entry.latency.observe(seconds);
            if error_code.is_some() {
                entry.errors_total = entry.errors_total.saturating_add(1);
            }
        }
        if let Some(code) = error_code
            && let Ok(mut guard) = self.rpc_errors.lock()
        {
            let counter = guard
                .entry((label.to_owned(), code.to_owned()))
                .or_insert(0);
            *counter = counter.saturating_add(1);
        }
    }
}

pub struct DaemonMetricsContext {
    pub metrics: Arc<DaemonMetrics>,
    pub active_connections: Arc<AtomicUsize>,
    pub operations: Arc<OperationManager>,
    pub store: Arc<SqliteStore>,
    pub events: EventBus,
    pub forwards: Arc<ForwardManager>,
}

impl DaemonMetricsContext {
    fn render(&self) -> String {
        let forward_stats = self.forwards.aggregate_stats();
        render_prometheus(
            &self.metrics,
            self.active_connections.load(Ordering::Relaxed),
            self.operations.running_count(),
            self.store.event_seq().unwrap_or(0),
            self.events.subscriber_count(),
            self.store.schema_version().unwrap_or(0),
            &forward_stats,
            self.store.forward_traffic_sample_count().unwrap_or(0),
        )
    }
}

pub struct DaemonMetricsServer {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl DaemonMetricsServer {
    pub async fn start(listen: &str, context: DaemonMetricsContext) -> SkeinResult<Self> {
        let parsed = listen.parse::<SocketAddr>().map_err(|_| {
            SkeinError::validation(format!(
                "daemon metrics listen address `{listen}` must be an IP:port on loopback (for example 127.0.0.1:9187)"
            ))
        })?;
        if !parsed.ip().is_loopback() {
            return Err(SkeinError::validation(format!(
                "daemon metrics listener must bind to a loopback address, refusing `{listen}`"
            )));
        }
        let listener = TcpListener::bind(parsed).await.map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot bind daemon metrics listener {parsed}: {error}"
            ))
        })?;
        let addr = listener.local_addr().map_err(|error| {
            SkeinError::internal(format!("cannot read daemon metrics address: {error}"))
        })?;
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let context = Arc::new(context);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, peer)) = accepted else { break; };
                        if !peer.ip().is_loopback() {
                            continue;
                        }
                        let context = Arc::clone(&context);
                        tokio::spawn(async move {
                            let (method, path) = match tokio::time::timeout(
                                Duration::from_secs(2),
                                read_request_line(&mut stream),
                            )
                            .await
                            {
                                Ok(Ok(value)) => value,
                                _ => return,
                            };
                            let (status, content_type, body) = match (method.as_str(), path.as_str()) {
                                ("GET", "/metrics") => (
                                    "200 OK",
                                    "text/plain; version=0.0.4; charset=utf-8",
                                    context.render(),
                                ),
                                ("GET", _) => {
                                    ("404 Not Found", "text/plain; charset=utf-8", "not found\n".to_owned())
                                }
                                (_, "/metrics") => (
                                    "405 Method Not Allowed",
                                    "text/plain; charset=utf-8",
                                    "method not allowed\n".to_owned(),
                                ),
                                _ => {
                                    ("404 Not Found", "text/plain; charset=utf-8", "not found\n".to_owned())
                                }
                            };
                            let response = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(response.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            stop: stop_tx,
            task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn stop(self) {
        let _ = self.stop.send(true);
        self.task.abort();
        let _ = self.task.await;
    }
}

async fn read_request_line(
    stream: &mut tokio::net::TcpStream,
) -> std::io::Result<(String, String)> {
    let mut buffer = Vec::with_capacity(512);
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n")
            || buffer.len() >= MAX_REQUEST_BYTES
        {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut parts = text.lines().next().unwrap_or_default().split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let path = parts
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default()
        .to_owned();
    Ok((method, path))
}

#[allow(clippy::too_many_arguments)]
pub fn render_prometheus(
    metrics: &DaemonMetrics,
    active_connections: usize,
    running_operations: usize,
    event_seq: u64,
    event_subscribers: usize,
    schema_version: u32,
    forward_stats: &ForwardStats,
    forward_traffic_samples: u64,
) -> String {
    let mut output = String::new();
    push_metric(
        &mut output,
        "skein_daemon_build_info",
        "gauge",
        "Skein daemon build information.",
        &format!("version=\"{}\"", escape_label(VERSION)),
        1,
    );
    for (name, kind, help, value) in [
        (
            "skein_daemon_uptime_seconds",
            "gauge",
            "Seconds since the daemon process started.",
            metrics.started_at.elapsed().as_secs(),
        ),
        (
            "skein_daemon_schema_version",
            "gauge",
            "SQLite schema version opened by the daemon.",
            u64::from(schema_version),
        ),
        (
            "skein_daemon_ipc_connections_active",
            "gauge",
            "Authenticated local IPC connections.",
            active_connections as u64,
        ),
        (
            "skein_daemon_event_seq",
            "gauge",
            "Latest persisted event sequence.",
            event_seq,
        ),
        (
            "skein_daemon_event_subscribers",
            "gauge",
            "Active IPC event subscribers.",
            event_subscribers as u64,
        ),
        (
            "skein_daemon_operations_running",
            "gauge",
            "Asynchronous operations currently running.",
            running_operations as u64,
        ),
        (
            "skein_daemon_forward_connections_active",
            "gauge",
            "Active connections across running forwards.",
            u64::from(forward_stats.connections_active),
        ),
        (
            "skein_daemon_forward_connections_total",
            "counter",
            "Cumulative connections accepted by running forwards.",
            forward_stats.connections_total,
        ),
        (
            "skein_daemon_forward_connections_rejected_total",
            "counter",
            "Cumulative connections rejected by running forwards.",
            forward_stats.connections_rejected,
        ),
        (
            "skein_daemon_forward_bytes_sent_total",
            "counter",
            "Cumulative bytes sent by running forwards.",
            forward_stats.bytes_sent,
        ),
        (
            "skein_daemon_forward_bytes_received_total",
            "counter",
            "Cumulative bytes received by running forwards.",
            forward_stats.bytes_received,
        ),
        (
            "skein_daemon_forward_datagrams_sent_total",
            "counter",
            "Cumulative datagrams sent by running UDP forwards.",
            forward_stats.datagrams_sent,
        ),
        (
            "skein_daemon_forward_datagrams_received_total",
            "counter",
            "Cumulative datagrams received by running UDP forwards.",
            forward_stats.datagrams_received,
        ),
        (
            "skein_daemon_forward_traffic_samples",
            "gauge",
            "Persisted forward traffic history rows.",
            forward_traffic_samples,
        ),
        (
            "skein_daemon_rpc_requests_total",
            "counter",
            "Processed local IPC RPC requests.",
            metrics.rpc_requests_total.load(Ordering::Relaxed),
        ),
        (
            "skein_daemon_rpc_errors_total",
            "counter",
            "Failed local IPC RPC requests.",
            metrics.rpc_errors_total.load(Ordering::Relaxed),
        ),
        (
            "skein_daemon_idempotent_replays_total",
            "counter",
            "RPC requests answered from an idempotency cache.",
            metrics.idempotent_replays_total.load(Ordering::Relaxed),
        ),
    ] {
        push_metric(&mut output, name, kind, help, "", value);
    }

    let method_stats = metrics
        .methods
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if !method_stats.is_empty() {
        output.push_str(
            "# HELP skein_daemon_rpc_method_requests_total Processed RPC requests per method.\n# TYPE skein_daemon_rpc_method_requests_total counter\n",
        );
        for (method, stats) in &method_stats {
            output.push_str(&format!(
                "skein_daemon_rpc_method_requests_total{{method=\"{}\"}} {}\n",
                escape_label(method),
                stats.requests_total
            ));
        }
        output.push_str(
            "# HELP skein_daemon_rpc_request_duration_seconds RPC latency per method.\n# TYPE skein_daemon_rpc_request_duration_seconds histogram\n",
        );
        for (method, stats) in &method_stats {
            for (index, bucket) in LATENCY_BUCKETS.iter().enumerate() {
                output.push_str(&format!(
                    "skein_daemon_rpc_request_duration_seconds_bucket{{method=\"{}\",le=\"{bucket}\"}} {}\n",
                    escape_label(method),
                    stats.latency.buckets[index]
                ));
            }
            output.push_str(&format!(
                "skein_daemon_rpc_request_duration_seconds_bucket{{method=\"{}\",le=\"+Inf\"}} {}\n",
                escape_label(method),
                stats.latency.count
            ));
            output.push_str(&format!(
                "skein_daemon_rpc_request_duration_seconds_sum{{method=\"{}\"}} {}\n",
                escape_label(method),
                stats.latency.sum
            ));
            output.push_str(&format!(
                "skein_daemon_rpc_request_duration_seconds_count{{method=\"{}\"}} {}\n",
                escape_label(method),
                stats.latency.count
            ));
        }
    }
    let errors = metrics
        .rpc_errors
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if !errors.is_empty() {
        output.push_str(
            "# HELP skein_daemon_rpc_method_errors_total Failed RPC requests per method and error code.\n# TYPE skein_daemon_rpc_method_errors_total counter\n",
        );
        for ((method, code), count) in &errors {
            output.push_str(&format!(
                "skein_daemon_rpc_method_errors_total{{method=\"{}\",code=\"{}\"}} {count}\n",
                escape_label(method),
                escape_label(code)
            ));
        }
    }
    output
}

fn push_metric(output: &mut String, name: &str, kind: &str, help: &str, labels: &str, value: u64) {
    output.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
    if labels.is_empty() {
        output.push_str(&format!("{name} {value}\n"));
    } else {
        output.push_str(&format!("{name}{{{labels}}} {value}\n"));
    }
}

fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_rpc_metrics_and_normalizes_unknown_methods() {
        let metrics = DaemonMetrics::default();
        metrics.record_request("host.list", 0.012, None, false);
        metrics.record_request("host.get", 0.02, Some("not_found"), false);
        metrics.record_request("evil.method", 0.5, None, true);
        let rendered = render_prometheus(&metrics, 2, 1, 42, 3, 10, &ForwardStats::default(), 7);
        assert!(rendered.contains("skein_daemon_build_info{version="));
        assert!(rendered.contains("skein_daemon_rpc_requests_total 3"));
        assert!(rendered.contains("skein_daemon_rpc_errors_total 1"));
        assert!(rendered.contains("skein_daemon_idempotent_replays_total 1"));
        assert!(
            rendered.contains("skein_daemon_rpc_method_requests_total{method=\"host.list\"} 1")
        );
        assert!(rendered.contains(
            "skein_daemon_rpc_method_errors_total{method=\"host.get\",code=\"not_found\"} 1"
        ));
        assert!(rendered.contains("method=\"unknown\""));
        assert!(rendered.contains("skein_daemon_forward_traffic_samples 7"));
        assert!(rendered.contains("skein_daemon_event_seq 42"));
    }
}
