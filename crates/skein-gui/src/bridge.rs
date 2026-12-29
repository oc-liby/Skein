//! Shared local-IPC bridge for the desktop shell.
//!
//! The GUI never opens SQLite. Every read/write goes through the running
//! `skein-daemon` over authenticated local IPC, and the event supervisor keeps
//! a long-lived subscription with cursor replay and snapshot-resync signals.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use skein_ipc::{AppPaths, Endpoint, IpcClient, read_token};
use skein_types::{
    ErrorCode, EventEnvelope, EventReplayResult, Health, OperationId, Request, Response,
    ResponseMeta, SkeinError, SkeinResult, rpc::methods, version::VERSION,
};
use tauri::{AppHandle, Emitter};
use tokio::sync::{broadcast, watch};
use tokio::time::{MissedTickBehavior, timeout};

const RPC_CLIENT_NAME: &str = "skein-gui";
const EVENT_CLIENT_NAME: &str = "skein-gui-events";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RPC_TIMEOUT_MS: u64 = 30_000;
const EVENT_HEALTH_INTERVAL: Duration = Duration::from_secs(15);
const EVENT_REPLAY_PAGE: u32 = 1_000;
const MAX_REPLAY_PAGES_PER_CATCHUP: usize = 64;

pub const EVENT_CONNECTION: &str = "skein://connection";
pub const EVENT_LIVE: &str = "skein://event";
pub const EVENT_RESYNC: &str = "skein://resync";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeStatus {
    pub daemon_connected: bool,
    pub event_stream_connected: bool,
    pub state: String,
    pub endpoint: String,
    pub data_dir: String,
    pub target_kind: String,
    pub distribution: Option<String>,
    pub reconnect_attempts: u32,
    pub last_error: Option<SkeinError>,
    pub daemon_version: Option<String>,
    pub daemon_pid: Option<u32>,
    pub protocol_version: Option<u16>,
    pub last_event_seq: u64,
    pub last_connected_at: Option<String>,
    pub active_connections: Option<usize>,
    pub running_operations: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BridgeRpcRequest {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RpcOutcome {
    pub result: Value,
    pub operation_id: Option<OperationId>,
    pub meta: ResponseMeta,
}

#[derive(Debug, Clone, Serialize)]
struct ResyncNotice {
    reason: String,
    seq: u64,
}

#[derive(Clone)]
struct BridgeTarget {
    kind: &'static str,
    distribution: Option<String>,
    endpoint: Endpoint,
    data_dir: String,
    token: Option<Vec<u8>>,
    generation: u64,
}

struct CachedClient {
    client: Arc<IpcClient>,
    generation: u64,
}

pub struct DaemonBridge {
    paths: AppPaths,
    target: Mutex<BridgeTarget>,
    client: tokio::sync::Mutex<Option<CachedClient>>,
    status: Mutex<BridgeStatus>,
    reconnect_tx: watch::Sender<u64>,
}

impl DaemonBridge {
    pub fn new(paths: AppPaths) -> Self {
        let (reconnect_tx, _) = watch::channel(0_u64);
        let status = BridgeStatus {
            daemon_connected: false,
            event_stream_connected: false,
            state: "connecting".to_owned(),
            endpoint: paths.endpoint.display(),
            data_dir: paths.data_dir.display().to_string(),
            target_kind: "local".to_owned(),
            distribution: None,
            reconnect_attempts: 0,
            last_error: None,
            daemon_version: None,
            daemon_pid: None,
            protocol_version: None,
            last_event_seq: 0,
            last_connected_at: None,
            active_connections: None,
            running_operations: None,
        };
        let target = BridgeTarget {
            kind: "local",
            distribution: None,
            endpoint: paths.endpoint.clone(),
            data_dir: paths.data_dir.display().to_string(),
            token: None,
            generation: 0,
        };
        Self {
            paths,
            target: Mutex::new(target),
            client: tokio::sync::Mutex::new(None),
            status: Mutex::new(status),
            reconnect_tx,
        }
    }

    pub fn status(&self) -> BridgeStatus {
        self.status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn target_distribution(&self) -> Option<String> {
        self.target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .distribution
            .clone()
    }

    pub fn is_wsl_target(&self) -> bool {
        self.target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .kind
            == "wsl"
    }

    pub fn request_reconnect(&self) {
        self.reconnect_tx
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    pub async fn switch_to_local(&self) -> BridgeStatus {
        self.switch_target(BridgeTarget {
            kind: "local",
            distribution: None,
            endpoint: self.paths.endpoint.clone(),
            data_dir: self.paths.data_dir.display().to_string(),
            token: None,
            generation: 0,
        })
        .await
    }

    pub async fn switch_to_wsl(
        &self,
        distribution: String,
        endpoint: Endpoint,
        token: Vec<u8>,
        data_dir: String,
    ) -> BridgeStatus {
        self.switch_target(BridgeTarget {
            kind: "wsl",
            distribution: Some(distribution),
            endpoint,
            data_dir,
            token: Some(token),
            generation: 0,
        })
        .await
    }

    async fn switch_target(&self, mut target: BridgeTarget) -> BridgeStatus {
        *self.client.lock().await = None;
        let mut guard = self
            .target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        target.generation = guard.generation.wrapping_add(1);
        guard.clone_from(&target);
        drop(guard);
        let status = self.mutate_status(|status| {
            status.daemon_connected = false;
            status.event_stream_connected = false;
            status.state = "connecting".to_owned();
            status.endpoint = target.endpoint.display();
            status.data_dir = target.data_dir.clone();
            status.target_kind = target.kind.to_owned();
            status.distribution = target.distribution.clone();
            status.reconnect_attempts = 0;
            status.last_error = None;
            status.daemon_version = None;
            status.daemon_pid = None;
            status.protocol_version = None;
            status.last_event_seq = 0;
            status.last_connected_at = None;
            status.active_connections = None;
            status.running_operations = None;
            status.clone()
        });
        self.request_reconnect();
        status
    }

    fn target_snapshot(&self) -> BridgeTarget {
        self.target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub async fn call(&self, request: BridgeRpcRequest) -> SkeinResult<RpcOutcome> {
        let timeout_ms = normalize_timeout_ms(&request.method, request.timeout_ms);
        let timeout = Duration::from_millis(timeout_ms);
        let mut rpc_request = Request::new(request.method.clone(), request.params);
        rpc_request.dry_run = request.dry_run;
        rpc_request.idempotency_key = request.idempotency_key.clone();
        let retry_safe = is_safe_retry_method(&request.method) || request.idempotency_key.is_some();

        let client = self.client().await?;
        match client.call_raw(rpc_request.clone(), timeout).await {
            Ok(response) => finish_response(response),
            Err(error) if error.code == ErrorCode::Unavailable && retry_safe => {
                self.invalidate().await;
                let client = self.client().await?;
                let response = client.call_raw(rpc_request, timeout).await?;
                finish_response(response)
            }
            Err(error) => {
                if error.code == ErrorCode::Unavailable {
                    self.invalidate().await;
                }
                Err(error)
            }
        }
    }

    async fn client(&self) -> SkeinResult<Arc<IpcClient>> {
        loop {
            let target = self.target_snapshot();
            {
                let mut guard = self.client.lock().await;
                if let Some(cached) = guard.as_ref() {
                    if cached.generation == target.generation && cached.client.is_connected() {
                        return Ok(cached.client.clone());
                    }
                    *guard = None;
                }
            }
            let client_name = format!("{RPC_CLIENT_NAME}/{VERSION}");
            let client = timeout(
                CONNECT_TIMEOUT,
                connect_target(&target, &self.paths, client_name),
            )
            .await
            .map_err(|_| {
                SkeinError::new(
                    ErrorCode::Unavailable,
                    "timed out connecting to the Skein daemon",
                )
                .with_retryable(true)
            })??;
            let client = Arc::new(client);
            let mut guard = self.client.lock().await;
            if self.target_snapshot().generation != target.generation {
                continue;
            }
            *guard = Some(CachedClient {
                client: client.clone(),
                generation: target.generation,
            });
            return Ok(client);
        }
    }

    async fn invalidate(&self) {
        *self.client.lock().await = None;
    }

    fn mutate_status<R>(&self, update: impl FnOnce(&mut BridgeStatus) -> R) -> R {
        let mut guard = self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        update(&mut guard)
    }

    fn update_status_and_emit(
        &self,
        app: &AppHandle,
        update: impl FnOnce(&mut BridgeStatus),
    ) -> BridgeStatus {
        let status = self.mutate_status(|status| {
            update(status);
            status.clone()
        });
        emit_connection(app, &status);
        crate::daemon_control::update_tray_status(
            app,
            status.daemon_connected,
            &status.state,
            status.daemon_pid,
        );
        status
    }

    pub fn spawn_event_supervisor(self: Arc<Self>, app: AppHandle) {
        tauri::async_runtime::spawn(async move {
            self.run_event_supervisor(app).await;
        });
    }

    async fn run_event_supervisor(self: Arc<Self>, app: AppHandle) {
        let mut reconnect_rx = self.reconnect_tx.subscribe();
        let mut attempt: u32 = 0;
        let mut cursor: u64 = 0;
        let mut initialized = false;
        let mut ever_connected = false;
        let mut active_generation = u64::MAX;

        'supervisor: loop {
            let _ = reconnect_rx.borrow_and_update();
            let target = self.target_snapshot();
            if target.generation != active_generation {
                active_generation = target.generation;
                cursor = 0;
                initialized = false;
                ever_connected = false;
            }
            let connecting_state = if ever_connected || attempt > 0 {
                "reconnecting"
            } else {
                "connecting"
            };
            self.update_status_and_emit(&app, |status| {
                status.state = connecting_state.to_owned();
                status.daemon_connected = false;
                status.event_stream_connected = false;
                status.reconnect_attempts = attempt;
            });

            let (client, mut events, health) = match self.connect_event_client(&target).await {
                Ok(value) => value,
                Err(error) => {
                    if self.target_snapshot().generation != active_generation {
                        attempt = 0;
                        continue 'supervisor;
                    }
                    self.update_status_and_emit(&app, |status| {
                        status.state = "disconnected".to_owned();
                        status.daemon_connected = false;
                        status.event_stream_connected = false;
                        status.reconnect_attempts = attempt.saturating_add(1);
                        status.last_error = Some(error);
                    });
                    let delay = backoff_delay(attempt);
                    if wait_with_reconnect(delay, &mut reconnect_rx).await {
                        attempt = 0;
                    } else {
                        attempt = attempt.saturating_add(1);
                    }
                    continue;
                }
            };
            if self.target_snapshot().generation != active_generation {
                attempt = 0;
                continue 'supervisor;
            }

            if !initialized {
                cursor = health.event_seq;
                initialized = true;
            } else if cursor > health.event_seq {
                emit_resync(
                    &app,
                    "daemon event sequence reset; refreshing snapshots",
                    health.event_seq,
                );
                cursor = health.event_seq;
            } else if let Err(error) = replay_since(&client, &app, &mut cursor).await {
                self.update_status_and_emit(&app, |status| {
                    status.daemon_connected = false;
                    status.event_stream_connected = false;
                    status.state = "disconnected".to_owned();
                    status.reconnect_attempts = 1;
                    status.last_error = Some(error);
                });
                let delay = backoff_delay(0);
                if wait_with_reconnect(delay, &mut reconnect_rx).await {
                    attempt = 0;
                } else {
                    attempt = 1;
                }
                continue;
            }

            ever_connected = true;
            self.update_status_and_emit(&app, |status| {
                status.daemon_connected = true;
                status.event_stream_connected = true;
                status.state = "connected".to_owned();
                status.reconnect_attempts = 0;
                status.last_error = None;
                status.daemon_version = Some(health.version.clone());
                status.daemon_pid = Some(health.pid);
                status.protocol_version = Some(health.protocol_version);
                status.active_connections = Some(health.active_connections);
                status.running_operations = Some(health.running_operations);
                status.last_event_seq = cursor;
                status.last_connected_at = Some(Utc::now().to_rfc3339());
            });

            let mut health_tick = tokio::time::interval(EVENT_HEALTH_INTERVAL);
            health_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            health_tick.tick().await;
            let mut disconnect_poll = tokio::time::interval(Duration::from_millis(500));
            disconnect_poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
            disconnect_poll.tick().await;
            let mut disconnect_error: Option<SkeinError> = None;
            let mut manual_reconnect = false;

            loop {
                tokio::select! {
                    changed = reconnect_rx.changed() => {
                        if changed.is_ok() {
                            manual_reconnect = true;
                        }
                        break;
                    }
                    _ = health_tick.tick() => {
                        match fetch_health(&client).await {
                            Ok(next_health) => self.apply_health(&app, next_health),
                            Err(error) => {
                                disconnect_error = Some(error);
                                break;
                            }
                        }
                    }
                    _ = disconnect_poll.tick() => {
                        if !client.is_connected() {
                            disconnect_error = Some(
                                SkeinError::unavailable("IPC connection closed by daemon")
                                    .with_retryable(true),
                            );
                            break;
                        }
                    }
                    event = events.recv() => {
                        match event {
                            Ok(event) => {
                                self.apply_live_event(&app, &mut cursor, &client, &mut events, event).await;
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                emit_resync(
                                    &app,
                                    &format!("event stream lagged by {skipped} events"),
                                    cursor,
                                );
                                if let Err(error) = replay_since(&client, &app, &mut cursor).await {
                                    disconnect_error = Some(error);
                                    break;
                                }
                                self.set_last_event_seq(cursor);
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                disconnect_error = Some(
                                    SkeinError::unavailable("event stream closed by daemon")
                                        .with_retryable(true),
                                );
                                break;
                            }
                        }
                    }
                }
            }

            drop(client);
            if manual_reconnect {
                attempt = 0;
                continue 'supervisor;
            }
            let error = disconnect_error.unwrap_or_else(|| {
                SkeinError::unavailable("event stream disconnected").with_retryable(true)
            });
            self.update_status_and_emit(&app, |status| {
                status.daemon_connected = false;
                status.event_stream_connected = false;
                status.state = "disconnected".to_owned();
                status.reconnect_attempts = 1;
                status.last_error = Some(error);
            });
            let delay = backoff_delay(0);
            if wait_with_reconnect(delay, &mut reconnect_rx).await {
                attempt = 0;
            } else {
                attempt = 1;
            }
        }
    }

    async fn apply_live_event(
        &self,
        app: &AppHandle,
        cursor: &mut u64,
        client: &IpcClient,
        events: &mut broadcast::Receiver<EventEnvelope>,
        event: EventEnvelope,
    ) {
        if event.ephemeral {
            emit_event(app, &event);
            return;
        }
        if event.seq <= *cursor {
            return;
        }
        if event.seq > cursor.saturating_add(1) {
            if let Err(error) = replay_since(client, app, cursor).await {
                let _ = app.emit(
                    EVENT_RESYNC,
                    ResyncNotice {
                        reason: format!("event replay failed after gap: {}", error.code),
                        seq: *cursor,
                    },
                );
            }
            self.set_last_event_seq(*cursor);
            while let Ok(queued) = events.try_recv() {
                if queued.ephemeral {
                    emit_event(app, &queued);
                } else if queued.seq > *cursor {
                    *cursor = queued.seq;
                    self.set_last_event_seq(*cursor);
                    emit_event(app, &queued);
                }
            }
        }
        if event.seq > *cursor {
            *cursor = event.seq;
            self.set_last_event_seq(*cursor);
            emit_event(app, &event);
        }
    }

    async fn connect_event_client(
        &self,
        target: &BridgeTarget,
    ) -> SkeinResult<(IpcClient, broadcast::Receiver<EventEnvelope>, Health)> {
        let client_name = format!("{EVENT_CLIENT_NAME}/{VERSION}");
        let client = timeout(
            CONNECT_TIMEOUT,
            connect_target(target, &self.paths, client_name),
        )
        .await
        .map_err(|_| {
            SkeinError::new(
                ErrorCode::Unavailable,
                "timed out connecting to the Skein daemon",
            )
            .with_retryable(true)
        })??;
        let (_ack, receiver) = timeout(
            HEALTH_TIMEOUT,
            client.subscribe_events(Vec::new(), HEALTH_TIMEOUT),
        )
        .await
        .map_err(|_| {
            SkeinError::new(ErrorCode::Timeout, "timed out subscribing to daemon events")
                .with_retryable(true)
        })??;
        let health = fetch_health(&client).await?;
        Ok((client, receiver, health))
    }

    fn apply_health(&self, app: &AppHandle, health: Health) {
        let changed = self.mutate_status(|status| {
            let changed = status.daemon_pid != Some(health.pid)
                || status.daemon_version.as_deref() != Some(health.version.as_str())
                || status.active_connections != Some(health.active_connections)
                || status.running_operations != Some(health.running_operations);
            status.daemon_version = Some(health.version.clone());
            status.daemon_pid = Some(health.pid);
            status.protocol_version = Some(health.protocol_version);
            status.active_connections = Some(health.active_connections);
            status.running_operations = Some(health.running_operations);
            changed
        });
        if changed {
            emit_connection(app, &self.status());
        }
    }

    fn set_last_event_seq(&self, seq: u64) {
        self.mutate_status(|status| {
            status.last_event_seq = seq;
        });
    }
}

async fn connect_target(
    target: &BridgeTarget,
    local_paths: &AppPaths,
    client_name: String,
) -> SkeinResult<IpcClient> {
    let token = match &target.token {
        Some(token) => token.clone(),
        None => read_token(&local_paths.token_path)?,
    };
    IpcClient::connect_with_token(&target.endpoint, &token, client_name).await
}

async fn fetch_health(client: &IpcClient) -> SkeinResult<Health> {
    let response = client
        .call(
            Request::new(methods::SYSTEM_HEALTH, json!({})),
            HEALTH_TIMEOUT,
        )
        .await?;
    let value = response
        .result
        .ok_or_else(|| SkeinError::internal("system.health returned no result"))?;
    serde_json::from_value(value)
        .map_err(|error| SkeinError::internal(format!("invalid system.health result: {error}")))
}

async fn replay_since(client: &IpcClient, app: &AppHandle, cursor: &mut u64) -> SkeinResult<()> {
    for _ in 0..MAX_REPLAY_PAGES_PER_CATCHUP {
        let request = Request::new(
            methods::EVENT_REPLAY,
            json!({ "after_seq": *cursor, "limit": EVENT_REPLAY_PAGE }),
        );
        let response = client.call(request, Duration::from_secs(10)).await?;
        let value = response
            .result
            .ok_or_else(|| SkeinError::internal("event.replay returned no result"))?;
        let replay: EventReplayResult = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid event.replay result: {error}"))
        })?;
        if replay.resync_required {
            *cursor = replay.latest_seq;
            emit_resync(
                app,
                "event history gap detected; refreshing daemon snapshots",
                *cursor,
            );
            return Ok(());
        }
        for event in replay.events {
            if event.ephemeral || event.seq <= *cursor {
                continue;
            }
            *cursor = event.seq;
            emit_event(app, &event);
        }
        if !replay.has_more {
            return Ok(());
        }
    }
    emit_resync(
        app,
        "event catch-up exceeded page limit; refreshing daemon snapshots",
        *cursor,
    );
    Ok(())
}

async fn wait_with_reconnect(delay: Duration, reconnect_rx: &mut watch::Receiver<u64>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => false,
        changed = reconnect_rx.changed() => changed.is_ok(),
    }
}

fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let base = 500_u64.saturating_mul(1_u64 << shift);
    Duration::from_millis(base.min(10_000))
}

fn emit_connection(app: &AppHandle, status: &BridgeStatus) {
    let _ = app.emit(EVENT_CONNECTION, status);
}

fn emit_event(app: &AppHandle, event: &EventEnvelope) {
    let _ = app.emit(EVENT_LIVE, event);
}

fn emit_resync(app: &AppHandle, reason: &str, seq: u64) {
    let _ = app.emit(
        EVENT_RESYNC,
        ResyncNotice {
            reason: reason.to_owned(),
            seq,
        },
    );
}

pub fn finish_response(response: Response) -> SkeinResult<RpcOutcome> {
    if !response.ok {
        return Err(response.error.unwrap_or_else(|| {
            SkeinError::internal("daemon returned ok=false without an error object")
        }));
    }
    Ok(RpcOutcome {
        result: response.result.unwrap_or(Value::Null),
        operation_id: response.operation_id,
        meta: response.meta,
    })
}

pub fn normalize_timeout_ms(method: &str, requested: Option<u64>) -> u64 {
    if method == methods::OPERATION_WAIT {
        let wait_ms = requested.unwrap_or(30_000).clamp(1_000, 300_000);
        return wait_ms.saturating_add(10_000).min(310_000);
    }
    requested
        .unwrap_or(DEFAULT_RPC_TIMEOUT_MS)
        .clamp(1_000, 155_000)
}

pub fn is_safe_retry_method(method: &str) -> bool {
    matches!(
        method,
        methods::SYSTEM_HEALTH
            | methods::SYSTEM_VERSION
            | methods::SYSTEM_DIAGNOSE
            | methods::HOST_LIST
            | methods::HOST_GET
            | methods::HOST_EXPORT
            | methods::GROUP_LIST
            | methods::GROUP_GET
            | methods::OPERATION_GET
            | methods::OPERATION_LIST
            | methods::OPERATION_WAIT
            | methods::EVENT_SUBSCRIBE
            | methods::EVENT_UNSUBSCRIBE
            | methods::EVENT_REPLAY
            | methods::CREDENTIAL_STATUS
            | methods::CREDENTIAL_LIST
            | methods::CREDENTIAL_GET
            | methods::SESSION_LIST
            | methods::SESSION_GET
            | methods::SESSION_READ
            | methods::SETTINGS_GET
            | methods::SETTINGS_LIST
            | methods::AUDIT_LIST
            | methods::AUDIT_EXPORT
            | methods::NETWORK_STATUS
            | methods::NETWORK_NODE_LIST
            | methods::NETWORK_VIP_LIST
            | methods::NETWORK_SERVER_LIST
            | methods::NETWORK_SERVER_NODES
            | methods::NETWORK_GROUP_LIST
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_wait_timeout_includes_ipc_grace() {
        assert_eq!(normalize_timeout_ms(methods::OPERATION_WAIT, None), 40_000);
        assert_eq!(
            normalize_timeout_ms(methods::OPERATION_WAIT, Some(120_000)),
            130_000
        );
        assert_eq!(
            normalize_timeout_ms(methods::OPERATION_WAIT, Some(300_000)),
            310_000
        );
    }

    #[test]
    fn normal_rpc_timeout_is_bounded() {
        assert_eq!(normalize_timeout_ms(methods::HOST_LIST, None), 30_000);
        assert_eq!(normalize_timeout_ms(methods::HOST_LIST, Some(1)), 1_000);
        assert_eq!(
            normalize_timeout_ms(methods::HOST_LIST, Some(999_999)),
            155_000
        );
    }

    #[test]
    fn only_read_methods_are_retry_safe_without_idempotency_key() {
        assert!(is_safe_retry_method(methods::HOST_LIST));
        assert!(is_safe_retry_method(methods::SESSION_READ));
        assert!(is_safe_retry_method(methods::NETWORK_SERVER_LIST));
        assert!(is_safe_retry_method(methods::NETWORK_SERVER_NODES));
        assert!(is_safe_retry_method(methods::NETWORK_GROUP_LIST));
        assert!(!is_safe_retry_method(methods::HOST_CREATE));
        assert!(!is_safe_retry_method(methods::SESSION_SEND));
        assert!(!is_safe_retry_method(methods::CREDENTIAL_IMPORT));
        assert!(!is_safe_retry_method(methods::NETWORK_CONNECT));
        assert!(!is_safe_retry_method(methods::NETWORK_SERVER_CREATE));
        assert!(!is_safe_retry_method(methods::NETWORK_SERVER_UPDATE));
        assert!(!is_safe_retry_method(methods::NETWORK_SERVER_DELETE));
        assert!(!is_safe_retry_method(methods::NETWORK_GROUP_CREATE));
    }

    #[test]
    fn backoff_is_capped() {
        assert_eq!(backoff_delay(0), Duration::from_millis(500));
        assert_eq!(backoff_delay(1), Duration::from_millis(1_000));
        assert_eq!(backoff_delay(20), Duration::from_millis(10_000));
    }
}
