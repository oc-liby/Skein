//! Optional OpenTelemetry (OTLP/HTTP JSON) trace export.
//!
//! Export is disabled by default. When `observability.otlp_endpoint` is unset
//! no network connection or background task is created. Export uses the
//! standard OTLP/HTTP JSON shape (`POST <endpoint>/v1/traces`) and is built on
//! the workspace's existing Tokio/Rustls dependencies so enabling it does not
//! pull external tracing SDKs into every build.
//!
//! Span attributes are allow-list friendly: callers pass structured metadata
//! only, sensitive key names are dropped, and values that look like PEM keys
//! or enrollment tokens are replaced with `[redacted]`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde_json::{Value, json};
use skein_network::transport::build_client_tls_config;
use skein_types::{SkeinError, SkeinResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::config::ObservabilityConfig;
use crate::metrics::ServerMetrics;

const MAX_BATCH_SPANS: usize = 64;
const MAX_QUEUED_SPANS: usize = 4096;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
pub enum AttributeValue {
    String(String),
    Int(i64),
    Bool(bool),
}

impl From<&str> for AttributeValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for AttributeValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<i64> for AttributeValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u64> for AttributeValue {
    fn from(value: u64) -> Self {
        Self::Int(i64::try_from(value).unwrap_or(i64::MAX))
    }
}

impl From<bool> for AttributeValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl AttributeValue {
    fn to_otlp(&self) -> Value {
        match self {
            Self::String(value) => json!({ "stringValue": sanitize_value(value) }),
            Self::Int(value) => json!({ "intValue": value.to_string() }),
            Self::Bool(value) => json!({ "boolValue": value }),
        }
    }
}

fn sanitize_value(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if value.contains("BEGIN ")
        || value.contains("PRIVATE KEY")
        || lower.contains("skein_enroll_")
        || lower.contains("vela_enroll_")
        || lower.contains("password=")
        || lower.contains("token=")
    {
        "[redacted]".to_owned()
    } else {
        value.to_owned()
    }
}

fn sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "private_key",
        "ticket",
        "payload",
        "body",
        "authorization",
        "credential",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

#[derive(Debug, Clone)]
struct OtlpSpan {
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    name: String,
    start_unix_nano: u128,
    end_unix_nano: u128,
    attributes: Vec<(String, AttributeValue)>,
    error_code: Option<String>,
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    hex::encode(buffer)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
struct TraceExportConfig {
    service_name: String,
    region: String,
    role: String,
    instance_id: String,
    version: String,
    sample_ratio: f32,
    timeout: Duration,
}

enum ExporterCommand {
    Span(OtlpSpan),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

struct RecorderInner {
    config: TraceExportConfig,
    tx: mpsc::Sender<ExporterCommand>,
    metrics: Arc<ServerMetrics>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RecorderInner {
    async fn shutdown(&self) {
        let (done_tx, done_rx) = oneshot::channel();
        if self
            .tx
            .send(ExporterCommand::Shutdown(done_tx))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_secs(3), done_rx).await;
        }
        let handle = self.task.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }
    }
}

/// Cheaply cloneable handle that can be reconfigured at runtime.
#[derive(Clone)]
pub struct TraceRecorder {
    inner: Arc<RwLock<Option<Arc<RecorderInner>>>>,
    metrics: Arc<ServerMetrics>,
}

impl TraceRecorder {
    pub fn disabled(metrics: Arc<ServerMetrics>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(None)),
            metrics,
        }
    }

    pub fn start(
        config: &ObservabilityConfig,
        region: &str,
        role: &str,
        instance_id: &str,
        metrics: Arc<ServerMetrics>,
    ) -> SkeinResult<Self> {
        let recorder = Self::disabled(metrics);
        recorder.reconfigure(config, region, role, instance_id)?;
        Ok(recorder)
    }

    pub fn reconfigure(
        &self,
        config: &ObservabilityConfig,
        region: &str,
        role: &str,
        instance_id: &str,
    ) -> SkeinResult<()> {
        let Some(endpoint) = config
            .otlp_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            if let Ok(mut guard) = self.inner.write() {
                *guard = None;
            }
            return Ok(());
        };
        let target = HttpTarget::parse(endpoint, config.otlp_ca_file.as_deref())?;
        let export_config = TraceExportConfig {
            service_name: config
                .otlp_service_name
                .clone()
                .unwrap_or_else(|| "skein-server".to_owned()),
            region: region.to_owned(),
            role: role.to_owned(),
            instance_id: instance_id.to_owned(),
            version: skein_types::version::VERSION.to_owned(),
            sample_ratio: config.trace_sample_ratio,
            timeout: Duration::from_millis(config.otlp_timeout_ms.max(1)),
        };
        let (tx, rx) = mpsc::channel(MAX_QUEUED_SPANS);
        let task = tokio::spawn(run_exporter(
            target,
            export_config.clone(),
            rx,
            Arc::clone(&self.metrics),
        ));
        let inner = Arc::new(RecorderInner {
            config: export_config,
            tx,
            metrics: Arc::clone(&self.metrics),
            task: Mutex::new(Some(task)),
        });
        if let Ok(mut guard) = self.inner.write() {
            *guard = Some(inner);
        }
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        self.inner.read().ok().is_some_and(|guard| guard.is_some())
    }

    pub fn span(&self, name: impl Into<String>) -> TraceSpan {
        let inner = self.inner.read().ok().and_then(|guard| guard.clone());
        let Some(inner) = inner else {
            return TraceSpan::noop();
        };
        if inner.config.sample_ratio < 1.0
            && rand::random::<f32>() > inner.config.sample_ratio.max(0.0)
        {
            return TraceSpan::noop();
        }
        TraceSpan {
            recorder: Some(Arc::clone(&inner)),
            span: Some(OtlpSpan {
                trace_id: random_hex(16),
                span_id: random_hex(8),
                parent_span_id: None,
                name: name.into(),
                start_unix_nano: unix_nanos(),
                end_unix_nano: 0,
                attributes: Vec::new(),
                error_code: None,
            }),
            started: Instant::now(),
        }
    }

    pub async fn shutdown(&self) {
        let inner = self.inner.write().ok().and_then(|mut guard| guard.take());
        if let Some(inner) = inner {
            inner.shutdown().await;
        }
    }

    /// Flushes queued spans to the configured OTLP collector.
    pub async fn flush(&self) {
        let inner = self.inner.read().ok().and_then(|guard| guard.clone());
        if let Some(inner) = inner {
            let (tx, rx) = oneshot::channel();
            if inner.tx.send(ExporterCommand::Flush(tx)).await.is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
            }
        }
    }
}

pub struct TraceSpan {
    recorder: Option<Arc<RecorderInner>>,
    span: Option<OtlpSpan>,
    started: Instant,
}

impl TraceSpan {
    fn noop() -> Self {
        Self {
            recorder: None,
            span: None,
            started: Instant::now(),
        }
    }

    pub fn trace_id(&self) -> Option<&str> {
        self.span.as_ref().map(|span| span.trace_id.as_str())
    }

    pub fn span_id(&self) -> Option<&str> {
        self.span.as_ref().map(|span| span.span_id.as_str())
    }

    pub fn set_parent(&mut self, parent_span_id: Option<&str>) {
        if let (Some(span), Some(parent)) = (self.span.as_mut(), parent_span_id) {
            span.parent_span_id = Some(parent.to_owned());
        }
    }

    pub fn attr(&mut self, key: &str, value: impl Into<AttributeValue>) {
        if sensitive_key(key) {
            return;
        }
        if let Some(span) = self.span.as_mut() {
            span.attributes.push((key.to_owned(), value.into()));
        }
    }

    pub fn fail(&mut self, code: &str) {
        if let Some(span) = self.span.as_mut() {
            span.error_code = Some(code.to_owned());
        }
    }

    pub fn finish(mut self) {
        self.emit();
    }

    fn emit(&mut self) {
        let (Some(recorder), Some(mut span)) = (self.recorder.take(), self.span.take()) else {
            return;
        };
        span.end_unix_nano = unix_nanos();
        let elapsed_ms = self.started.elapsed().as_millis() as i64;
        span.attributes
            .push(("duration_ms".to_owned(), AttributeValue::Int(elapsed_ms)));
        if let Err(error) = recorder.tx.try_send(ExporterCommand::Span(span)) {
            match error {
                mpsc::error::TrySendError::Full(_) => {
                    recorder
                        .metrics
                        .trace_dropped_spans
                        .fetch_add(1, Ordering::Relaxed);
                }
                mpsc::error::TrySendError::Closed(_) => {}
            }
        }
    }
}

impl Drop for TraceSpan {
    fn drop(&mut self) {
        self.emit();
    }
}

fn encode_otlp_batch(config: &TraceExportConfig, spans: &[OtlpSpan]) -> Value {
    let spans_json: Vec<Value> = spans
        .iter()
        .map(|span| {
            let mut value = json!({
                "traceId": span.trace_id,
                "spanId": span.span_id,
                "name": span.name,
                "kind": 1,
                "startTimeUnixNano": span.start_unix_nano.to_string(),
                "endTimeUnixNano": span.end_unix_nano.to_string(),
                "attributes": span
                    .attributes
                    .iter()
                    .map(|(key, value)| json!({ "key": key, "value": value.to_otlp() }))
                    .collect::<Vec<_>>(),
                "status": if span.error_code.is_some() {
                    json!({ "code": 2 })
                } else {
                    json!({ "code": 1 })
                }
            });
            if let Some(parent) = &span.parent_span_id
                && let Some(object) = value.as_object_mut()
            {
                object.insert("parentSpanId".to_owned(), Value::String(parent.clone()));
            }
            if let Some(code) = &span.error_code
                && let Some(status) = value.get_mut("status").and_then(Value::as_object_mut)
            {
                status.insert("message".to_owned(), Value::String(code.clone()));
            }
            value
        })
        .collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": config.service_name } },
                    { "key": "service.version", "value": { "stringValue": config.version } },
                    { "key": "skein.region", "value": { "stringValue": config.region } },
                    { "key": "skein.role", "value": { "stringValue": config.role } },
                    { "key": "skein.instance_id", "value": { "stringValue": config.instance_id } }
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "skein-server", "version": config.version },
                "spans": spans_json
            }]
        }]
    })
}

async fn run_exporter(
    target: HttpTarget,
    config: TraceExportConfig,
    mut rx: mpsc::Receiver<ExporterCommand>,
    metrics: Arc<ServerMetrics>,
) {
    let mut batch: Vec<OtlpSpan> = Vec::new();
    let mut interval = tokio::time::interval(FLUSH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                flush_batch(&target, &config, &mut batch, &metrics).await;
            }
            command = rx.recv() => {
                match command {
                    Some(ExporterCommand::Span(span)) => {
                        batch.push(span);
                        if batch.len() >= MAX_BATCH_SPANS {
                            flush_batch(&target, &config, &mut batch, &metrics).await;
                        }
                    }
                    Some(ExporterCommand::Flush(done)) => {
                        flush_batch(&target, &config, &mut batch, &metrics).await;
                        let _ = done.send(());
                    }
                    Some(ExporterCommand::Shutdown(done)) => {
                        flush_batch(&target, &config, &mut batch, &metrics).await;
                        let _ = done.send(());
                        return;
                    }
                    None => {
                        flush_batch(&target, &config, &mut batch, &metrics).await;
                        return;
                    }
                }
            }
        }
    }
}

async fn flush_batch(
    target: &HttpTarget,
    config: &TraceExportConfig,
    batch: &mut Vec<OtlpSpan>,
    metrics: &ServerMetrics,
) {
    if batch.is_empty() {
        return;
    }
    let spans = std::mem::take(batch);
    let payload = encode_otlp_batch(config, &spans).to_string();
    if let Err(error) = target
        .post_json("/v1/traces", &payload, config.timeout)
        .await
    {
        tracing::warn!(
            code = %error.code,
            dropped = spans.len(),
            "OTLP trace export failed; spans dropped"
        );
        metrics
            .trace_dropped_spans
            .fetch_add(spans.len() as u64, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
struct HttpTarget {
    scheme: String,
    host: String,
    port: u16,
    base_path: String,
    ca_pem: Option<String>,
}

impl HttpTarget {
    fn parse(endpoint: &str, ca_file: Option<&str>) -> SkeinResult<Self> {
        let trimmed = endpoint.trim().trim_end_matches('/');
        let Some((scheme, rest)) = trimmed.split_once("://") else {
            return Err(SkeinError::validation(
                "observability.otlp_endpoint must include http:// or https://",
            ));
        };
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https") {
            return Err(SkeinError::validation(
                "observability.otlp_endpoint must use http:// or https://",
            ));
        }
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, format!("/{path}")),
            None => (rest, String::new()),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(SkeinError::validation(
                "observability.otlp_endpoint must include a host and no credentials",
            ));
        }
        let (host, port_text) = if let Some(stripped) = authority.strip_prefix('[') {
            let Some((host, remainder)) = stripped.split_once(']') else {
                return Err(SkeinError::validation(
                    "observability.otlp_endpoint has an unterminated IPv6 host",
                ));
            };
            (host.to_owned(), remainder.strip_prefix(':'))
        } else if let Some((host, port)) = authority.rsplit_once(':') {
            (host.to_owned(), Some(port))
        } else {
            (authority.to_owned(), None)
        };
        let default_port = if scheme == "https" { 443 } else { 80 };
        let port = match port_text {
            Some(raw) => raw.parse::<u16>().map_err(|_| {
                SkeinError::validation(format!(
                    "observability.otlp_endpoint has an invalid port `{raw}`"
                ))
            })?,
            None => default_port,
        };
        if port == 0 {
            return Err(SkeinError::validation(
                "observability.otlp_endpoint port must be greater than zero",
            ));
        }
        let base_path = if path.ends_with("/v1/traces") {
            path.trim_end_matches("/v1/traces")
                .trim_end_matches('/')
                .to_owned()
        } else {
            path.trim_end_matches('/').to_owned()
        };
        let ca_pem = match ca_file {
            Some(path) => Some(std::fs::read_to_string(path).map_err(|error| {
                SkeinError::unavailable(format!("cannot read OTLP CA file {path}: {error}"))
            })?),
            None => None,
        };
        if scheme == "https" && ca_pem.is_none() {
            return Err(SkeinError::validation(
                "observability.otlp_endpoint uses https; set observability.otlp_ca_file",
            ));
        }
        Ok(Self {
            scheme,
            host,
            port,
            base_path,
            ca_pem,
        })
    }

    async fn post_json(&self, relative: &str, body: &str, timeout: Duration) -> SkeinResult<()> {
        let path = format!("{}{relative}", self.base_path);
        let host_header = if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let future = async {
            let stream = TcpStream::connect((self.host.as_str(), self.port))
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!("connect OTLP collector: {error}"))
                })?;
            if self.scheme == "https" {
                let ca_pem = self
                    .ca_pem
                    .as_deref()
                    .ok_or_else(|| SkeinError::validation("missing OTLP CA bundle"))?;
                let tls = build_client_tls_config(ca_pem, None, &[b"http/1.1"])?;
                let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
                let server_name = rustls::pki_types::ServerName::try_from(self.host.clone())
                    .map_err(|error| {
                        SkeinError::validation(format!("invalid OTLP server name: {error}"))
                    })?;
                let mut tls_stream =
                    connector
                        .connect(server_name, stream)
                        .await
                        .map_err(|error| {
                            SkeinError::unavailable(format!("OTLP TLS handshake failed: {error}"))
                        })?;
                tls_stream
                    .write_all(request.as_bytes())
                    .await
                    .map_err(|error| {
                        SkeinError::unavailable(format!("write OTLP request: {error}"))
                    })?;
                let mut response = [0_u8; 64];
                let read = tls_stream.read(&mut response).await.unwrap_or(0);
                check_http_status(&response[..read])
            } else {
                let mut stream = stream;
                stream
                    .write_all(request.as_bytes())
                    .await
                    .map_err(|error| {
                        SkeinError::unavailable(format!("write OTLP request: {error}"))
                    })?;
                let mut response = [0_u8; 64];
                let read = stream.read(&mut response).await.unwrap_or(0);
                check_http_status(&response[..read])
            }
        };
        tokio::time::timeout(timeout, future).await.map_err(|_| {
            SkeinError::new(skein_types::ErrorCode::Timeout, "OTLP export timed out")
        })?
    }
}

fn check_http_status(response: &[u8]) -> SkeinResult<()> {
    let text = String::from_utf8_lossy(response);
    let status_line = text.lines().next().unwrap_or_default();
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(SkeinError::unavailable(format!(
            "OTLP collector returned HTTP {code}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otlp_batch_drops_sensitive_attributes_and_redacts_values() {
        let config = TraceExportConfig {
            service_name: "skein-server".to_owned(),
            region: "test".to_owned(),
            role: "signaling_only".to_owned(),
            instance_id: "test-1".to_owned(),
            version: "0.1.0".to_owned(),
            sample_ratio: 1.0,
            timeout: Duration::from_secs(1),
        };
        let span = OtlpSpan {
            trace_id: "00".repeat(16),
            span_id: "11".repeat(8),
            parent_span_id: None,
            name: "node.register".to_owned(),
            start_unix_nano: 1,
            end_unix_nano: 2,
            attributes: vec![
                (
                    "node_id".to_owned(),
                    AttributeValue::String("node_ok".to_owned()),
                ),
                (
                    "enrollment_token".to_owned(),
                    AttributeValue::String("skein_enroll_secret".to_owned()),
                ),
                (
                    "detail".to_owned(),
                    AttributeValue::String("-----BEGIN PRIVATE KEY-----".to_owned()),
                ),
            ],
            error_code: None,
        };
        assert!(sensitive_key("enrollment_token"));
        assert!(sensitive_key("ticket"));
        assert!(!sensitive_key("node_id"));
        let encoded = encode_otlp_batch(&config, &[span]).to_string();
        assert!(encoded.contains("node_ok"));
        assert!(!encoded.contains("skein_enroll_secret"));
        assert!(!encoded.contains("BEGIN PRIVATE KEY"));
        assert!(encoded.contains("[redacted]"));
        assert!(encoded.contains("resourceSpans"));
    }

    #[tokio::test]
    async fn exporter_posts_otlp_json_to_local_collector() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0_u8; 16_384];
            let n = stream.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..n]).into_owned();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            request
        });
        let metrics = Arc::new(ServerMetrics::default());
        let config = ObservabilityConfig {
            otlp_endpoint: Some(format!("http://{addr}")),
            trace_sample_ratio: 1.0,
            ..ObservabilityConfig::default()
        };
        let recorder = TraceRecorder::start(
            &config,
            "test",
            "signaling_only",
            "test-1",
            Arc::clone(&metrics),
        )
        .unwrap();
        let mut span = recorder.span("relay.allocate");
        span.attr("node_id", "node_test");
        span.attr("ticket", "secret-ticket");
        span.finish();
        tokio::time::sleep(Duration::from_millis(100)).await;
        recorder.shutdown().await;
        let request = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(request.starts_with("POST /v1/traces HTTP/1.1"), "{request}");
        assert!(request.contains("resourceSpans"));
        assert!(request.contains("node_test"));
        assert!(!request.contains("secret-ticket"));
        assert!(!request.contains("\"ticket\""));
    }
}
