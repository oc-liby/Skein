//! In-process server metrics shared by the coordination, relay, and
//! observability listeners.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use skein_types::NodeId;

pub const LATENCY_BUCKETS: [f64; 11] = [
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
];

#[derive(Debug, Clone, Default)]
pub struct LatencyStats {
    pub buckets: [u64; LATENCY_BUCKETS.len()],
    pub count: u64,
    pub sum: f64,
}

impl LatencyStats {
    pub fn observe(&mut self, seconds: f64) {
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
pub struct MethodStats {
    pub requests_total: u64,
    pub errors_total: u64,
    pub latency: LatencyStats,
}

#[derive(Debug)]
pub struct ServerMetrics {
    pub registrations_total: AtomicU64,
    pub registration_failures_total: AtomicU64,
    pub auth_failures_total: AtomicU64,
    pub renewals_total: AtomicU64,
    pub relay_allocations_total: AtomicU64,
    pub relay_active_sessions: AtomicU32,
    pub relay_sessions_total: AtomicU64,
    pub relay_bytes_forwarded: AtomicU64,
    pub relay_quota_rejections: AtomicU64,
    pub relay_rate_limit_rejections: AtomicU64,
    pub relay_pending_sessions: AtomicU32,
    pub relay_capacity_sessions: AtomicU32,
    pub relay_session_bytes_total: AtomicU64,
    pub online_nodes: AtomicU32,
    pub draining: AtomicBool,
    pub ready: AtomicBool,
    pub config_generation: AtomicU64,
    pub config_reloads_success: AtomicU64,
    pub config_reloads_failed: AtomicU64,
    pub canary_rejections_total: AtomicU64,
    pub canary_traffic_percent: AtomicU32,
    pub coordination_connections: AtomicU32,
    pub event_subscribers: AtomicU32,
    pub hello_total: AtomicU64,
    pub heartbeat_total: AtomicU64,
    pub peer_updates_total: AtomicU64,
    pub address_updates_total: AtomicU64,
    pub goodbye_total: AtomicU64,
    pub trace_dropped_spans: AtomicU64,
    pub shared_state_up: AtomicBool,
    pub shared_state_degraded: AtomicBool,
    pub shared_state_errors: AtomicU64,
    pub started_at: Instant,
    pub bytes_by_node: Mutex<BTreeMap<NodeId, u64>>,
    methods: Mutex<BTreeMap<String, MethodStats>>,
    rpc_errors: Mutex<BTreeMap<(String, String), u64>>,
    relay_rejections: Mutex<BTreeMap<String, u64>>,
    relay_session_latency: Mutex<LatencyStats>,
}

impl Default for ServerMetrics {
    fn default() -> Self {
        Self {
            registrations_total: AtomicU64::new(0),
            registration_failures_total: AtomicU64::new(0),
            auth_failures_total: AtomicU64::new(0),
            renewals_total: AtomicU64::new(0),
            relay_allocations_total: AtomicU64::new(0),
            relay_active_sessions: AtomicU32::new(0),
            relay_sessions_total: AtomicU64::new(0),
            relay_bytes_forwarded: AtomicU64::new(0),
            relay_quota_rejections: AtomicU64::new(0),
            relay_rate_limit_rejections: AtomicU64::new(0),
            relay_pending_sessions: AtomicU32::new(0),
            relay_capacity_sessions: AtomicU32::new(0),
            relay_session_bytes_total: AtomicU64::new(0),
            online_nodes: AtomicU32::new(0),
            draining: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            config_generation: AtomicU64::new(1),
            config_reloads_success: AtomicU64::new(0),
            config_reloads_failed: AtomicU64::new(0),
            canary_rejections_total: AtomicU64::new(0),
            canary_traffic_percent: AtomicU32::new(0),
            coordination_connections: AtomicU32::new(0),
            event_subscribers: AtomicU32::new(0),
            hello_total: AtomicU64::new(0),
            heartbeat_total: AtomicU64::new(0),
            peer_updates_total: AtomicU64::new(0),
            address_updates_total: AtomicU64::new(0),
            goodbye_total: AtomicU64::new(0),
            trace_dropped_spans: AtomicU64::new(0),
            shared_state_up: AtomicBool::new(true),
            shared_state_degraded: AtomicBool::new(false),
            shared_state_errors: AtomicU64::new(0),
            started_at: Instant::now(),
            bytes_by_node: Mutex::new(BTreeMap::new()),
            methods: Mutex::new(BTreeMap::new()),
            rpc_errors: Mutex::new(BTreeMap::new()),
            relay_rejections: Mutex::new(BTreeMap::new()),
            relay_session_latency: Mutex::new(LatencyStats::default()),
        }
    }
}

impl ServerMetrics {
    pub fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add_bytes_for_node(&self, node_id: &NodeId, bytes: u64) {
        self.relay_bytes_forwarded
            .fetch_add(bytes, Ordering::Relaxed);
        self.relay_session_bytes_total
            .fetch_add(bytes, Ordering::Relaxed);
        if let Ok(mut guard) = self.bytes_by_node.lock() {
            let entry = guard.entry(node_id.clone()).or_insert(0);
            *entry = entry.saturating_add(bytes);
        }
    }

    pub fn bytes_for_node(&self, node_id: &NodeId) -> u64 {
        self.bytes_by_node
            .lock()
            .ok()
            .and_then(|guard| guard.get(node_id).copied())
            .unwrap_or(0)
    }

    pub fn record_request(&self, method: &str, seconds: f64, error_code: Option<&str>) {
        if let Ok(mut guard) = self.methods.lock() {
            let entry = guard.entry(method.to_owned()).or_default();
            entry.requests_total = entry.requests_total.saturating_add(1);
            entry.latency.observe(seconds);
            if let Some(code) = error_code {
                entry.errors_total = entry.errors_total.saturating_add(1);
                drop(guard);
                if let Ok(mut errors) = self.rpc_errors.lock() {
                    let counter = errors
                        .entry((method.to_owned(), code.to_owned()))
                        .or_insert(0);
                    *counter = counter.saturating_add(1);
                }
            }
        }
    }

    pub fn record_relay_rejection(&self, reason: &str) {
        if let Ok(mut guard) = self.relay_rejections.lock() {
            let counter = guard.entry(reason.to_owned()).or_insert(0);
            *counter = counter.saturating_add(1);
        }
    }

    pub fn observe_relay_session(&self, seconds: f64) {
        if let Ok(mut guard) = self.relay_session_latency.lock() {
            guard.observe(seconds);
        }
    }
}

pub struct RenderContext<'a> {
    pub region: &'a str,
    pub role: &'a str,
    pub instance_id: &'a str,
    pub version: &'a str,
    pub per_node_labels: bool,
}

pub fn render_prometheus(metrics: &ServerMetrics, context: &RenderContext<'_>) -> String {
    let region = escape_label(context.region);
    let role = escape_label(context.role);
    let mut output = String::new();
    push_metric(
        &mut output,
        "skein_coordination_online_nodes",
        "gauge",
        "Number of currently online nodes.",
        &region,
        "",
        u64::from(metrics.online_nodes.load(Ordering::Relaxed)),
    );
    for (name, kind, help, value) in [
        (
            "skein_coordination_registrations_total",
            "counter",
            "Successful node registrations.",
            metrics.registrations_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_registration_failures_total",
            "counter",
            "Failed node registrations.",
            metrics.registration_failures_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_auth_failures_total",
            "counter",
            "Authentication failures across coordination and relay.",
            metrics.auth_failures_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_cert_renewals_total",
            "counter",
            "Issued node certificate renewals.",
            metrics.renewals_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_relay_allocations_total",
            "counter",
            "Allocated relay tickets.",
            metrics.relay_allocations_total.load(Ordering::Relaxed),
        ),
        (
            "skein_relay_active_sessions",
            "gauge",
            "Active relay forwarding sessions.",
            u64::from(metrics.relay_active_sessions.load(Ordering::Relaxed)),
        ),
        (
            "skein_relay_pending_sessions",
            "gauge",
            "Relay sessions waiting for the second node.",
            u64::from(metrics.relay_pending_sessions.load(Ordering::Relaxed)),
        ),
        (
            "skein_relay_capacity_sessions",
            "gauge",
            "Configured relay session capacity.",
            u64::from(metrics.relay_capacity_sessions.load(Ordering::Relaxed)),
        ),
        (
            "skein_relay_sessions_total",
            "counter",
            "Total paired relay forwarding sessions.",
            metrics.relay_sessions_total.load(Ordering::Relaxed),
        ),
        (
            "skein_relay_bytes_forwarded_total",
            "counter",
            "Opaque bytes forwarded by the relay.",
            metrics.relay_bytes_forwarded.load(Ordering::Relaxed),
        ),
        (
            "skein_relay_session_bytes_total",
            "counter",
            "Opaque bytes attributed to completed relay sessions.",
            metrics.relay_session_bytes_total.load(Ordering::Relaxed),
        ),
        (
            "skein_relay_quota_rejections_total",
            "counter",
            "Relay sessions terminated by byte or duration quotas.",
            metrics.relay_quota_rejections.load(Ordering::Relaxed),
        ),
        (
            "skein_relay_rate_limit_rejections_total",
            "counter",
            "Relay registrations rejected by connection rate limiting.",
            metrics.relay_rate_limit_rejections.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_hello_total",
            "counter",
            "Completed node hello handshakes.",
            metrics.hello_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_heartbeats_total",
            "counter",
            "Processed node heartbeats.",
            metrics.heartbeat_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_peer_updates_total",
            "counter",
            "Peer update notifications broadcast to nodes.",
            metrics.peer_updates_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_address_updates_total",
            "counter",
            "Node candidate address updates.",
            metrics.address_updates_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_goodbye_total",
            "counter",
            "Graceful node goodbyes.",
            metrics.goodbye_total.load(Ordering::Relaxed),
        ),
        (
            "skein_coordination_canary_rejections_total",
            "counter",
            "New node admissions redirected away from a canary instance.",
            metrics.canary_rejections_total.load(Ordering::Relaxed),
        ),
    ] {
        push_metric(&mut output, name, kind, help, &region, &role, value);
    }
    for (name, help, value) in [
        (
            "skein_coordination_connections_active",
            "Active coordination connections.",
            u64::from(metrics.coordination_connections.load(Ordering::Relaxed)),
        ),
        (
            "skein_coordination_event_subscribers",
            "Active coordination event subscriptions.",
            u64::from(metrics.event_subscribers.load(Ordering::Relaxed)),
        ),
    ] {
        push_metric(&mut output, name, "gauge", help, &region, &role, value);
    }
    push_metric(
        &mut output,
        "skein_server_draining",
        "gauge",
        "Whether the server instance is draining.",
        &region,
        &role,
        u64::from(metrics.draining.load(Ordering::Relaxed)),
    );
    push_metric(
        &mut output,
        "skein_server_ready",
        "gauge",
        "Whether the server instance reports ready.",
        &region,
        &role,
        u64::from(metrics.ready.load(Ordering::Relaxed)),
    );
    push_metric(
        &mut output,
        "skein_server_uptime_seconds",
        "gauge",
        "Process uptime in seconds.",
        &region,
        &role,
        metrics.started_at.elapsed().as_secs(),
    );
    push_metric(
        &mut output,
        "skein_server_config_generation",
        "gauge",
        "Current configuration generation.",
        &region,
        &role,
        metrics.config_generation.load(Ordering::Relaxed),
    );
    push_metric(
        &mut output,
        "skein_server_canary_traffic_percent",
        "gauge",
        "Configured canary traffic percentage for this instance.",
        &region,
        &role,
        u64::from(metrics.canary_traffic_percent.load(Ordering::Relaxed)),
    );
    push_metric(
        &mut output,
        "skein_server_trace_dropped_spans_total",
        "counter",
        "Spans dropped because the OTLP export queue was full or disabled.",
        &region,
        &role,
        metrics.trace_dropped_spans.load(Ordering::Relaxed),
    );
    push_metric(
        &mut output,
        "skein_server_config_reloads_total",
        "counter",
        "Successful configuration reloads.",
        &region,
        &role,
        metrics.config_reloads_success.load(Ordering::Relaxed),
    );
    push_metric(
        &mut output,
        "skein_server_config_reload_failures_total",
        "counter",
        "Rejected or failed configuration reloads.",
        &region,
        &role,
        metrics.config_reloads_failed.load(Ordering::Relaxed),
    );
    push_metric(
        &mut output,
        "skein_server_shared_state_up",
        "gauge",
        "Whether the configured weak-state backend is currently reachable.",
        &region,
        &role,
        u64::from(metrics.shared_state_up.load(Ordering::Relaxed)),
    );
    push_metric(
        &mut output,
        "skein_server_shared_state_degraded",
        "gauge",
        "Whether the instance is serving weak state from memory fallback.",
        &region,
        &role,
        u64::from(metrics.shared_state_degraded.load(Ordering::Relaxed)),
    );
    push_metric(
        &mut output,
        "skein_server_shared_state_errors_total",
        "counter",
        "Weak-state backend operation failures.",
        &region,
        &role,
        metrics.shared_state_errors.load(Ordering::Relaxed),
    );

    output.push_str(
        "# HELP skein_server_build_info Build information.\n# TYPE skein_server_build_info gauge\n",
    );
    output.push_str(&format!(
        "skein_server_build_info{{region=\"{region}\",role=\"{role}\",instance_id=\"{}\",version=\"{}\"}} 1\n",
        escape_label(context.instance_id),
        escape_label(context.version),
    ));

    render_coordination_methods(&mut output, metrics, &region, &role);
    render_relay_rejections(&mut output, metrics, &region, &role);
    render_relay_session_latency(&mut output, metrics, &region, &role);
    if context.per_node_labels
        && let Ok(guard) = metrics.bytes_by_node.lock()
    {
        output.push_str("# HELP skein_relay_node_usage_bytes Opaque bytes forwarded per node.\n");
        output.push_str("# TYPE skein_relay_node_usage_bytes counter\n");
        for (node_id, bytes) in guard.iter() {
            output.push_str(&format!(
                "skein_relay_node_usage_bytes{{region=\"{region}\",role=\"{role}\",node_id=\"{}\"}} {bytes}\n",
                escape_label(node_id.as_str()),
            ));
        }
    }
    output
}

fn render_coordination_methods(
    output: &mut String,
    metrics: &ServerMetrics,
    region: &str,
    role: &str,
) {
    let methods = metrics
        .methods
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if methods.is_empty() {
        return;
    }
    output.push_str(
        "# HELP skein_coordination_requests_total Processed coordination RPC requests.\n# TYPE skein_coordination_requests_total counter\n",
    );
    for (method, stats) in &methods {
        output.push_str(&format!(
            "skein_coordination_requests_total{{region=\"{region}\",role=\"{role}\",method=\"{}\"}} {}\n",
            escape_label(method),
            stats.requests_total,
        ));
    }
    output.push_str(
        "# HELP skein_coordination_request_duration_seconds Coordination RPC latency.\n# TYPE skein_coordination_request_duration_seconds histogram\n",
    );
    for (method, stats) in &methods {
        for (index, bucket) in LATENCY_BUCKETS.iter().enumerate() {
            output.push_str(&format!(
                "skein_coordination_request_duration_seconds_bucket{{region=\"{region}\",role=\"{role}\",method=\"{}\",le=\"{bucket}\"}} {}\n",
                escape_label(method),
                stats.latency.buckets[index],
            ));
        }
        output.push_str(&format!(
            "skein_coordination_request_duration_seconds_bucket{{region=\"{region}\",role=\"{role}\",method=\"{}\",le=\"+Inf\"}} {}\n",
            escape_label(method),
            stats.latency.count,
        ));
        output.push_str(&format!(
            "skein_coordination_request_duration_seconds_sum{{region=\"{region}\",role=\"{role}\",method=\"{}\"}} {}\n",
            escape_label(method),
            stats.latency.sum,
        ));
        output.push_str(&format!(
            "skein_coordination_request_duration_seconds_count{{region=\"{region}\",role=\"{role}\",method=\"{}\"}} {}\n",
            escape_label(method),
            stats.latency.count,
        ));
    }
    let errors = metrics
        .rpc_errors
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if !errors.is_empty() {
        output.push_str(
            "# HELP skein_coordination_rpc_errors_total Coordination RPC errors by method and code.\n# TYPE skein_coordination_rpc_errors_total counter\n",
        );
        for ((method, code), count) in &errors {
            output.push_str(&format!(
                "skein_coordination_rpc_errors_total{{region=\"{region}\",role=\"{role}\",method=\"{}\",code=\"{}\"}} {count}\n",
                escape_label(method),
                escape_label(code),
            ));
        }
    }
}

fn render_relay_rejections(output: &mut String, metrics: &ServerMetrics, region: &str, role: &str) {
    let rejections = metrics
        .relay_rejections
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if rejections.is_empty() {
        return;
    }
    output.push_str(
        "# HELP skein_relay_rejections_total Relay registrations rejected by reason.\n# TYPE skein_relay_rejections_total counter\n",
    );
    for (reason, count) in &rejections {
        output.push_str(&format!(
            "skein_relay_rejections_total{{region=\"{region}\",role=\"{role}\",reason=\"{}\"}} {count}\n",
            escape_label(reason),
        ));
    }
}

fn render_relay_session_latency(
    output: &mut String,
    metrics: &ServerMetrics,
    region: &str,
    role: &str,
) {
    let stats = metrics
        .relay_session_latency
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    if stats.count == 0 {
        return;
    }
    output.push_str(
        "# HELP skein_relay_session_duration_seconds Completed relay session durations.\n# TYPE skein_relay_session_duration_seconds histogram\n",
    );
    for (index, bucket) in LATENCY_BUCKETS.iter().enumerate() {
        output.push_str(&format!(
            "skein_relay_session_duration_seconds_bucket{{region=\"{region}\",role=\"{role}\",le=\"{bucket}\"}} {}\n",
            stats.buckets[index],
        ));
    }
    output.push_str(&format!(
        "skein_relay_session_duration_seconds_bucket{{region=\"{region}\",role=\"{role}\",le=\"+Inf\"}} {}\n",
        stats.count,
    ));
    output.push_str(&format!(
        "skein_relay_session_duration_seconds_sum{{region=\"{region}\",role=\"{role}\"}} {}\n",
        stats.sum,
    ));
    output.push_str(&format!(
        "skein_relay_session_duration_seconds_count{{region=\"{region}\",role=\"{role}\"}} {}\n",
        stats.count,
    ));
}

fn push_metric(
    output: &mut String,
    name: &str,
    kind: &str,
    help: &str,
    region: &str,
    role: &str,
    value: u64,
) {
    output.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
    if role.is_empty() {
        output.push_str(&format!("{name}{{region=\"{region}\"}} {value}\n"));
    } else {
        output.push_str(&format!(
            "{name}{{region=\"{region}\",role=\"{role}\"}} {value}\n"
        ));
    }
}

fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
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
    fn renders_histograms_errors_and_build_info() {
        let metrics = ServerMetrics::default();
        metrics.record_request("relay.allocate", 0.012, Some("rate_limited"));
        metrics.observe_relay_session(0.25);
        metrics.record_relay_rejection("capacity");
        metrics.ready.store(true, Ordering::Relaxed);
        let rendered = render_prometheus(
            &metrics,
            &RenderContext {
                region: "cn-east",
                role: "signaling_and_relay",
                instance_id: "cn-east-1",
                version: "0.1.0",
                per_node_labels: false,
            },
        );
        assert!(rendered.contains("skein_server_build_info"));
        assert!(rendered.contains("skein_coordination_request_duration_seconds_bucket"));
        assert!(rendered.contains("skein_coordination_rpc_errors_total"));
        assert!(rendered.contains("skein_relay_session_duration_seconds_count"));
        assert!(rendered.contains("skein_relay_rejections_total"));
        assert!(rendered.contains("le=\"+Inf\""));
        assert!(
            rendered
                .contains("skein_server_ready{region=\"cn-east\",role=\"signaling_and_relay\"} 1")
        );
    }
}
