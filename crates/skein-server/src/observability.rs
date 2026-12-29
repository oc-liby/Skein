//! Operational HTTP endpoints for Prometheus metrics and liveness /
//! readiness probes. These are server operations endpoints, not a product API.
//!
//! Both listeners can be rebound at runtime without dropping the remaining
//! listener: the replacement socket is bound first and only then is the old
//! accept loop stopped.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use skein_types::{ErrorCode, ServerRole, SkeinError, SkeinResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::ServerConfig;
use crate::metrics::{RenderContext, ServerMetrics, render_prometheus};

#[derive(Debug, Clone)]
struct RenderMeta {
    region: String,
    role: String,
    instance_id: String,
    per_node_labels: bool,
    shared_state_backend: String,
}

struct ListenerSlot {
    addr: String,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl ListenerSlot {
    async fn stop(self) {
        let _ = self.stop.send(true);
        self.task.abort();
        let _ = self.task.await;
    }
}

struct Slots {
    metrics: Option<ListenerSlot>,
    health: Option<ListenerSlot>,
}

pub struct ObservabilityServer {
    slots: Mutex<Slots>,
    apply_lock: tokio::sync::Mutex<()>,
    meta: Arc<RwLock<RenderMeta>>,
    metrics: Arc<ServerMetrics>,
    shutdown: watch::Receiver<bool>,
}

impl ObservabilityServer {
    pub async fn spawn(
        config: &ServerConfig,
        instance_id: &str,
        metrics: Arc<ServerMetrics>,
        shutdown: watch::Receiver<bool>,
    ) -> SkeinResult<Self> {
        let meta = Arc::new(RwLock::new(render_meta(config, instance_id)));
        let mut slots = Slots {
            metrics: None,
            health: None,
        };
        if let Some(addr) = config.observability.metrics_listen.clone() {
            slots.metrics = Some(
                spawn_metrics(
                    &addr,
                    Arc::clone(&meta),
                    Arc::clone(&metrics),
                    shutdown.clone(),
                )
                .await?,
            );
        }
        if let Some(addr) = config.observability.health_listen.clone() {
            slots.health = Some(
                spawn_health(
                    &addr,
                    Arc::clone(&meta),
                    Arc::clone(&metrics),
                    shutdown.clone(),
                )
                .await?,
            );
        }
        Ok(Self {
            slots: Mutex::new(slots),
            apply_lock: tokio::sync::Mutex::new(()),
            meta,
            metrics,
            shutdown,
        })
    }

    /// Applies changes to the Prometheus label set and rebinds metrics/health
    /// listeners when their socket addresses changed. New sockets are bound
    /// before old accept loops are stopped.
    pub async fn apply_config(&self, config: &ServerConfig, instance_id: &str) -> SkeinResult<()> {
        let _apply_guard = self.apply_lock.lock().await;
        let new_meta = render_meta(config, instance_id);
        let metrics_addr = config.observability.metrics_listen.clone();
        let health_addr = config.observability.health_listen.clone();
        if let Some(addr) = metrics_addr.as_deref()
            && let Some(health) = health_addr.as_deref()
            && addr == health
        {
            return Err(SkeinError::validation(
                "observability.metrics_listen and observability.health_listen must differ",
            ));
        }

        let (current_metrics, current_health) = {
            let slots = self
                .slots
                .lock()
                .map_err(|_| SkeinError::internal("observability listener lock poisoned"))?;
            (
                slots.metrics.as_ref().map(|slot| slot.addr.clone()),
                slots.health.as_ref().map(|slot| slot.addr.clone()),
            )
        };
        let metrics_changed = metrics_addr != current_metrics;
        let health_changed = health_addr != current_health;
        let new_metrics = if metrics_changed {
            match metrics_addr.as_deref() {
                Some(addr) => Some(
                    spawn_metrics(
                        addr,
                        Arc::clone(&self.meta),
                        Arc::clone(&self.metrics),
                        self.shutdown.clone(),
                    )
                    .await?,
                ),
                None => None,
            }
        } else {
            None
        };
        let new_health = if health_changed {
            match health_addr.as_deref() {
                Some(addr) => Some(
                    spawn_health(
                        addr,
                        Arc::clone(&self.meta),
                        Arc::clone(&self.metrics),
                        self.shutdown.clone(),
                    )
                    .await?,
                ),
                None => None,
            }
        } else {
            None
        };

        if let Ok(mut guard) = self.meta.write() {
            *guard = new_meta;
        }
        let old_metrics = {
            let mut slots = self
                .slots
                .lock()
                .map_err(|_| SkeinError::internal("observability listener lock poisoned"))?;
            let mut old_metrics = None;
            if metrics_changed {
                old_metrics = slots.metrics.take();
                slots.metrics = new_metrics;
            }
            if health_changed {
                let old = slots.health.take();
                slots.health = new_health;
                if let Some(old) = old {
                    let _ = old.stop.send(true);
                    old.task.abort();
                }
            }
            old_metrics
        };
        if let Some(old) = old_metrics {
            let _ = old.stop.send(true);
            old.task.abort();
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let mut slots = match self.slots.lock() {
            Ok(mut guard) => std::mem::replace(
                &mut *guard,
                Slots {
                    metrics: None,
                    health: None,
                },
            ),
            Err(poisoned) => std::mem::replace(
                &mut *poisoned.into_inner(),
                Slots {
                    metrics: None,
                    health: None,
                },
            ),
        };
        if let Some(slot) = slots.metrics.take() {
            slot.stop().await;
        }
        if let Some(slot) = slots.health.take() {
            slot.stop().await;
        }
    }
}

fn render_meta(config: &ServerConfig, instance_id: &str) -> RenderMeta {
    RenderMeta {
        region: config.region.clone(),
        role: match config.role {
            ServerRole::SignalingOnly => "signaling_only",
            ServerRole::SignalingAndRelay => "signaling_and_relay",
        }
        .to_owned(),
        instance_id: instance_id.to_owned(),
        per_node_labels: config.observability.metrics_per_node_labels,
        shared_state_backend: config.shared_state.backend.clone(),
    }
}

async fn spawn_metrics(
    addr: &str,
    meta: Arc<RwLock<RenderMeta>>,
    metrics: Arc<ServerMetrics>,
    mut shutdown: watch::Receiver<bool>,
) -> SkeinResult<ListenerSlot> {
    let listener = bind(addr, "metrics")?;
    let local_addr = listener
        .local_addr()
        .map(|value| value.to_string())
        .unwrap_or_else(|_| addr.to_owned());
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = stop_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break; };
                    let path = read_request_path(&mut stream).await;
                    let (status, content_type, body) = match path.as_str() {
                        "/metrics" => {
                            let rendered = {
                                let guard = meta
                                    .read()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                render_prometheus(
                                    &metrics,
                                    &RenderContext {
                                        region: &guard.region,
                                        role: &guard.role,
                                        instance_id: &guard.instance_id,
                                        version: skein_types::version::VERSION,
                                        per_node_labels: guard.per_node_labels,
                                    },
                                )
                            };
                            ("200 OK", "text/plain; version=0.0.4", rendered)
                        }
                        "/livez" => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_owned()),
                        "/status" => ("200 OK", "application/json", status_json(&metrics, &meta)),
                        _ => ("404 Not Found", "text/plain; charset=utf-8", "not found\n".to_owned()),
                    };
                    let _ = write_http(&mut stream, status, content_type, &body, &[]).await;
                }
            }
        }
    });
    Ok(ListenerSlot {
        addr: local_addr,
        stop: stop_tx,
        task,
    })
}

async fn spawn_health(
    addr: &str,
    meta: Arc<RwLock<RenderMeta>>,
    metrics: Arc<ServerMetrics>,
    mut shutdown: watch::Receiver<bool>,
) -> SkeinResult<ListenerSlot> {
    let listener = bind(addr, "health")?;
    let local_addr = listener
        .local_addr()
        .map(|value| value.to_string())
        .unwrap_or_else(|_| addr.to_owned());
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let pid = std::process::id().to_string();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = stop_rx.changed() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break; };
                    let path = read_request_path(&mut stream).await;
                    let draining = metrics.draining.load(Ordering::Relaxed);
                    let ready = metrics.ready.load(Ordering::Relaxed);
                    let (status, content_type, body) = match path.as_str() {
                        "/livez" => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_owned()),
                        "/readyz" if draining => (
                            "503 Service Unavailable",
                            "text/plain; charset=utf-8",
                            "draining\n".to_owned(),
                        ),
                        "/readyz" if !ready => (
                            "503 Service Unavailable",
                            "text/plain; charset=utf-8",
                            "not ready\n".to_owned(),
                        ),
                        "/readyz" => ("200 OK", "text/plain; charset=utf-8", "ready\n".to_owned()),
                        "/status" => ("200 OK", "application/json", status_json(&metrics, &meta)),
                        _ => ("404 Not Found", "text/plain; charset=utf-8", "not found\n".to_owned()),
                    };
                    let _ = write_http(
                        &mut stream,
                        status,
                        content_type,
                        &body,
                        &[("X-Skein-Pid", pid.as_str())],
                    )
                    .await;
                }
            }
        }
    });
    Ok(ListenerSlot {
        addr: local_addr,
        stop: stop_tx,
        task,
    })
}

fn status_json(metrics: &ServerMetrics, meta: &Arc<RwLock<RenderMeta>>) -> String {
    let guard = meta.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    serde_json::json!({
        "region": guard.region,
        "role": guard.role,
        "instance_id": guard.instance_id,
        "version": skein_types::version::VERSION,
        "draining": metrics.draining.load(Ordering::Relaxed),
        "ready": metrics.ready.load(Ordering::Relaxed),
        "config_generation": metrics.config_generation.load(Ordering::Relaxed),
        "uptime_seconds": metrics.started_at.elapsed().as_secs(),
        "online_nodes": metrics.online_nodes.load(Ordering::Relaxed),
        "active_relay_sessions": metrics.relay_active_sessions.load(Ordering::Relaxed),
        "shared_state": {
            "backend": guard.shared_state_backend,
            "up": metrics.shared_state_up.load(Ordering::Relaxed),
            "degraded": metrics.shared_state_degraded.load(Ordering::Relaxed),
            "errors_total": metrics.shared_state_errors.load(Ordering::Relaxed),
        },
    })
    .to_string()
}

fn bind(addr: &str, label: &str) -> SkeinResult<TcpListener> {
    let listener = std::net::TcpListener::bind(addr).map_err(|error| {
        SkeinError::unavailable(format!("cannot bind {label} listener {addr}: {error}"))
    })?;
    listener.set_nonblocking(true).map_err(|error| {
        SkeinError::internal(format!("cannot set {label} listener nonblocking: {error}"))
    })?;
    TcpListener::from_std(listener)
        .map_err(|error| SkeinError::internal(format!("cannot register {label} listener: {error}")))
}

async fn read_request_path(stream: &mut tokio::net::TcpStream) -> String {
    let mut buffer = [0_u8; 4096];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(0);
    let request = String::from_utf8_lossy(&buffer[..read]);
    request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(|path| path.split('?').next().unwrap_or(path).to_owned())
        .unwrap_or_default()
}

async fn write_http(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut extra_headers = String::new();
    for (name, value) in headers {
        extra_headers.push_str(name);
        extra_headers.push_str(": ");
        extra_headers.push_str(value);
        extra_headers.push_str("\r\n");
    }
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n{extra_headers}\r\n{body}",
        body.len(),
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

pub fn readiness_error(reason: &str) -> SkeinError {
    SkeinError::new(
        ErrorCode::Unavailable,
        format!("server is not ready: {reason}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn readyz_exposes_instance_pid_header() {
        let metrics = Arc::new(ServerMetrics::default());
        metrics.ready.store(true, Ordering::Relaxed);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let slot = spawn_health(
            "127.0.0.1:0",
            Arc::new(RwLock::new(RenderMeta {
                region: "test".to_owned(),
                role: "signaling_only".to_owned(),
                instance_id: "instance-test".to_owned(),
                per_node_labels: false,
                shared_state_backend: "sqlite".to_owned(),
            })),
            metrics,
            shutdown_rx,
        )
        .await
        .unwrap();
        let addr: std::net::SocketAddr = slot.addr.parse().unwrap();
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(
            response
                .to_ascii_lowercase()
                .contains(&format!("x-skein-pid: {}", std::process::id())),
            "{response}"
        );
        slot.stop().await;
    }
}
