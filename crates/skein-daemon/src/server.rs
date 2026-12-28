//! IPC accept loop and per-connection protocol handling.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use skein_ipc::{
    Frame, FrameKind, InstanceInfo, LocalListener, LocalStream, PeerIdentity, ensure_peer_allowed,
    read_frame, server_handshake, write_frame,
};
use skein_types::{
    ErrorCode, Request, RequestId, Response, ResponseMeta, SkeinError, SkeinResult,
    version::VERSION,
};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinSet;

use crate::dispatcher::{Dispatcher, RequestContext};
use crate::events::{EventBus, SubscriptionState};

const OUTGOING_CAPACITY: usize = 256;
const INCOMING_CAPACITY: usize = 64;
const HANDSHAKE_WALL_TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_IN_FLIGHT_REQUESTS: usize = 32;
const REQUEST_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_HARD_TIMEOUT: Duration = Duration::from_secs(150);
const OPERATION_WAIT_GRACE: Duration = Duration::from_secs(10);
const MAX_OPERATION_WAIT_MS: u64 = 300_000;

#[derive(Clone)]
pub struct ServerState {
    pub dispatcher: Arc<Dispatcher>,
    pub events: EventBus,
    pub token: Arc<Vec<u8>>,
    pub active_connections: Arc<AtomicUsize>,
    pub next_connection_id: Arc<AtomicU64>,
    pub instance_info: InstanceInfo,
}

pub async fn run_accept_loop(
    listener: LocalListener,
    state: ServerState,
    mut shutdown: watch::Receiver<bool>,
) -> SkeinResult<()> {
    let mut connections = JoinSet::new();
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        if let Err(error) = ensure_peer_allowed(&peer) {
                            tracing::warn!(
                                code = %error.code,
                                peer = %peer.description,
                                "rejected IPC peer"
                            );
                            crate::diagnostics::record(
                                "warn",
                                "skein_daemon::server",
                                &format!("rejected IPC peer: {}", error.code),
                            );
                            continue;
                        }
                        let connection_id = state.next_connection_id.fetch_add(1, Ordering::Relaxed);
                        let state = state.clone();
                        let connection_shutdown = shutdown.clone();
                        connections.spawn(async move {
                            handle_connection(stream, peer, connection_id, state, connection_shutdown).await;
                        });
                    }
                    Err(error) => {
                        tracing::warn!(code = %error.code, "IPC accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }

    drop(listener);
    let drain = async {
        while let Some(result) = connections.join_next().await {
            if let Err(error) = result {
                tracing::debug!(%error, "IPC connection task ended abnormally");
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(1), drain)
        .await
        .is_err()
    {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
    Ok(())
}

struct ConnectionGuard {
    active_connections: Arc<AtomicUsize>,
}

impl ConnectionGuard {
    fn new(active_connections: Arc<AtomicUsize>) -> Self {
        active_connections.fetch_add(1, Ordering::Relaxed);
        Self { active_connections }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn handle_connection(
    mut stream: LocalStream,
    peer: PeerIdentity,
    connection_id: u64,
    state: ServerState,
    mut shutdown: watch::Receiver<bool>,
) {
    let handshake = match tokio::time::timeout(
        HANDSHAKE_WALL_TIMEOUT,
        server_handshake(&mut stream, &state.token, state.instance_info.clone()),
    )
    .await
    {
        Ok(Ok(handshake)) => handshake,
        Ok(Err(error)) => {
            tracing::warn!(
                connection_id,
                code = %error.code,
                peer = %peer.description,
                "IPC handshake failed"
            );
            crate::diagnostics::record(
                "warn",
                "skein_daemon::server",
                &format!("IPC handshake failed: {}", error.code),
            );
            return;
        }
        Err(_) => {
            tracing::warn!(
                connection_id,
                peer = %peer.description,
                "IPC handshake timed out"
            );
            return;
        }
    };

    let _guard = ConnectionGuard::new(state.active_connections.clone());
    let actor = handshake.client_name.clone();
    let protocol_version = handshake.protocol_version;
    tracing::info!(
        connection_id,
        client = %actor,
        peer = %peer.description,
        session = %handshake.session_id,
        protocol_version,
        "IPC client authenticated"
    );

    let (mut reader, mut writer) = tokio::io::split(stream);
    let (incoming_tx, mut incoming_rx) =
        mpsc::channel::<SkeinResult<Option<Frame>>>(INCOMING_CAPACITY);
    let reader_task = tokio::spawn(async move {
        loop {
            let result = read_frame(&mut reader).await;
            let terminal = result.is_err() || matches!(result, Ok(None));
            if incoming_tx.send(result).await.is_err() {
                break;
            }
            if terminal {
                break;
            }
        }
    });
    let (outgoing, mut outgoing_rx) = mpsc::channel::<Frame>(OUTGOING_CAPACITY);
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = outgoing_rx.recv().await {
            if let Err(error) = write_frame(&mut writer, &frame).await {
                tracing::debug!(
                    connection_id,
                    code = %error.code,
                    "IPC writer stopped"
                );
                break;
            }
        }
    });

    let subscription = Arc::new(SubscriptionState::default());
    let event_task = spawn_event_pump(
        state.events.subscribe(),
        outgoing.clone(),
        subscription.clone(),
        protocol_version,
        connection_id,
    );

    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS));
    let mut request_tasks = JoinSet::new();
    'connection: loop {
        while request_tasks.try_join_next().is_some() {}
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            completed = request_tasks.join_next(), if !request_tasks.is_empty() => {
                if let Some(Err(error)) = completed {
                    tracing::debug!(%error, "IPC request task ended abnormally");
                }
            }
            incoming = incoming_rx.recv() => {
                match incoming {
                    Some(Ok(Some(frame))) => {
                        match frame.kind {
                            FrameKind::Request => {
                                let correlation_id = frame.correlation_id;
                                let request = match frame.decode_json::<Request>() {
                                    Ok(request) => request,
                                    Err(error) => {
                                        let response = Response::failure(
                                            RequestId::new(),
                                            error,
                                            ResponseMeta {
                                                server_version: VERSION.to_owned(),
                                                protocol_version,
                                                duration_ms: 0,
                                                dry_run: false,
                                                idempotent_replay: false,
                                            },
                                        );
                                        if let Ok(response_frame) = Frame::encode_json(
                                            protocol_version,
                                            FrameKind::Response,
                                            correlation_id,
                                            &response,
                                        ) {
                                            let _ = outgoing.send(response_frame).await;
                                        }
                                        continue;
                                    }
                                };
                                let request_id = request.id.clone();
                                let request_dry_run = request.dry_run;
                                let request_timeout = request_timeout_for(&request);
                                let acquire = tokio::time::timeout(
                                    REQUEST_ACQUIRE_TIMEOUT,
                                    in_flight.clone().acquire_owned(),
                                );
                                let permit = tokio::select! {
                                    _ = shutdown.changed() => break 'connection,
                                    acquired = acquire => match acquired {
                                        Ok(Ok(permit)) => Some(permit),
                                        Ok(Err(_)) => None,
                                        Err(_) => None,
                                    },
                                };
                                let Some(permit) = permit else {
                                    crate::diagnostics::record(
                                        "warn",
                                        "skein_daemon::server",
                                        "connection hit in-flight request limit",
                                    );
                                    let error = SkeinError::new(
                                        ErrorCode::RateLimited,
                                        format!(
                                            "connection has {MAX_IN_FLIGHT_REQUESTS} in-flight requests; retry after pending requests complete"
                                        ),
                                    )
                                    .with_retryable(true);
                                    let response = Response::failure(
                                        request_id,
                                        error,
                                        ResponseMeta {
                                            server_version: VERSION.to_owned(),
                                            protocol_version,
                                            duration_ms: 0,
                                            dry_run: request.dry_run,
                                            idempotent_replay: false,
                                        },
                                    );
                                    if let Ok(response_frame) = Frame::encode_json(
                                        protocol_version,
                                        FrameKind::Response,
                                        correlation_id,
                                        &response,
                                    ) {
                                        let _ = outgoing.send(response_frame).await;
                                    }
                                    continue;
                                };
                                let request_ctx = RequestContext {
                                    connection_id,
                                    actor: actor.clone(),
                                    protocol_version,
                                    subscription: subscription.clone(),
                                };
                                let dispatcher = state.dispatcher.clone();
                                let outgoing = outgoing.clone();
                                request_tasks.spawn(async move {
                                    let _permit = permit;
                                    let response = match tokio::time::timeout(
                                        request_timeout,
                                        dispatcher.dispatch(request, &request_ctx),
                                    )
                                    .await
                                    {
                                        Ok(response) => response,
                                        Err(_) => {
                                            crate::diagnostics::record(
                                                "warn",
                                                "skein_daemon::server",
                                                "request exceeded server hard timeout",
                                            );
                                            Response::failure(
                                                request_id,
                                                SkeinError::new(
                                                    ErrorCode::Timeout,
                                                    format!(
                                                        "request exceeded hard timeout of {} ms",
                                                        request_timeout.as_millis()
                                                    ),
                                                )
                                                .with_retryable(true),
                                                ResponseMeta {
                                                    server_version: VERSION.to_owned(),
                                                    protocol_version,
                                                    duration_ms: request_timeout
                                                        .as_millis()
                                                        .min(u128::from(u64::MAX))
                                                        as u64,
                                                    dry_run: request_dry_run,
                                                    idempotent_replay: false,
                                                },
                                            )
                                        }
                                    };
                                    if let Ok(response_frame) = Frame::encode_json(
                                        protocol_version,
                                        FrameKind::Response,
                                        correlation_id,
                                        &response,
                                    ) {
                                        let _ = outgoing.send(response_frame).await;
                                    }
                                });
                            }
                            FrameKind::Ping => {
                                let pong = Frame {
                                    version: protocol_version,
                                    kind: FrameKind::Pong,
                                    flags: 0,
                                    correlation_id: frame.correlation_id,
                                    payload: frame.payload,
                                };
                                if outgoing.send(pong).await.is_err() {
                                    break;
                                }
                            }
                            FrameKind::Pong => {}
                            FrameKind::Goodbye => break,
                            other => {
                                tracing::warn!(
                                    connection_id,
                                    kind = ?other,
                                    "unexpected IPC frame from client"
                                );
                                let error = SkeinError::new(
                                    ErrorCode::ProtocolUnsupported,
                                    "unexpected IPC frame kind on server",
                                );
                                if let Ok(frame) = Frame::encode_json(
                                    protocol_version,
                                    FrameKind::Goodbye,
                                    0,
                                    &error,
                                ) {
                                    let _ = outgoing.send(frame).await;
                                }
                                break;
                            }
                        }
                    }
                    Some(Ok(None)) => break,
                    Some(Err(error)) => {
                        tracing::debug!(
                            connection_id,
                            code = %error.code,
                            "IPC reader stopped"
                        );
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    request_tasks.abort_all();
    while request_tasks.join_next().await.is_some() {}
    reader_task.abort();
    let _ = reader_task.await;
    event_task.abort();
    let _ = event_task.await;
    drop(outgoing);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer_task).await;
    tracing::info!(connection_id, client = %actor, "IPC client disconnected");
}

pub fn request_timeout_for(request: &Request) -> Duration {
    if request.method == skein_types::rpc::methods::OPERATION_WAIT {
        let wait_ms = request
            .params
            .get("timeout_ms")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(30_000)
            .min(MAX_OPERATION_WAIT_MS);
        return Duration::from_millis(
            wait_ms.saturating_add(OPERATION_WAIT_GRACE.as_millis() as u64),
        );
    }
    REQUEST_HARD_TIMEOUT
}

fn spawn_event_pump(
    mut receiver: broadcast::Receiver<skein_types::EventEnvelope>,
    outgoing: mpsc::Sender<Frame>,
    subscription: Arc<SubscriptionState>,
    protocol_version: u16,
    connection_id: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    if !subscription.matches(&event.topic) {
                        continue;
                    }
                    match Frame::encode_json(protocol_version, FrameKind::Event, 0, &event) {
                        Ok(frame) => {
                            if outgoing.send(frame).await.is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                connection_id,
                                code = %error.code,
                                "failed to encode event frame"
                            );
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        connection_id,
                        skipped,
                        "IPC subscriber lagged behind the event bus"
                    );
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use skein_types::rpc::methods;

    #[test]
    fn request_timeout_covers_operation_wait_with_grace() {
        let wait = Request::new(
            methods::OPERATION_WAIT,
            json!({ "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70", "timeout_ms": 300_000 }),
        );
        assert_eq!(
            request_timeout_for(&wait),
            Duration::from_millis(300_000 + 10_000)
        );
        let default_wait = Request::new(
            methods::OPERATION_WAIT,
            json!({ "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70" }),
        );
        assert_eq!(
            request_timeout_for(&default_wait),
            Duration::from_millis(30_000 + 10_000)
        );
        let capped = Request::new(
            methods::OPERATION_WAIT,
            json!({ "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70", "timeout_ms": 999_999 }),
        );
        assert_eq!(
            request_timeout_for(&capped),
            Duration::from_millis(300_000 + 10_000)
        );
        let normal = Request::new(methods::SYSTEM_HEALTH, json!({}));
        assert_eq!(request_timeout_for(&normal), REQUEST_HARD_TIMEOUT);
    }
}
