//! Multiplexed local IPC client used by the CLI, GUI, and tests.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use skein_types::{
    ErrorCode, EventEnvelope, EventSubscribe, EventSubscribeResult, Request, Response, SessionId,
    SkeinError, SkeinResult, rpc::methods,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::frame::{Frame, FrameKind, read_frame, write_frame};
use crate::handshake::{ClientHandshake, client_handshake};
use crate::paths::{AppPaths, Endpoint, read_token};
use crate::transport::LocalStream;

pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const EVENT_CHANNEL_CAPACITY: usize = 1024;
const OUTGOING_CHANNEL_CAPACITY: usize = 64;

type PendingSender = oneshot::Sender<SkeinResult<Response>>;

#[derive(Default)]
struct ClientState {
    closed: Option<SkeinError>,
    pending: HashMap<u32, PendingSender>,
}

pub struct IpcClient {
    outgoing: mpsc::Sender<Frame>,
    state: Arc<Mutex<ClientState>>,
    events: broadcast::Sender<EventEnvelope>,
    next_correlation: AtomicU32,
    handshake: ClientHandshake,
    writer_task: JoinHandle<()>,
    reader_task: JoinHandle<()>,
}

impl IpcClient {
    pub async fn connect(paths: &AppPaths, client_name: impl Into<String>) -> SkeinResult<Self> {
        let token = read_token(&paths.token_path)?;
        Self::connect_with_token(&paths.endpoint, &token, client_name).await
    }

    pub async fn connect_with_token(
        endpoint: &Endpoint,
        token: &[u8],
        client_name: impl Into<String>,
    ) -> SkeinResult<Self> {
        let mut stream = LocalStream::connect(endpoint).await?;
        let handshake = client_handshake(&mut stream, token, client_name.into()).await?;
        Ok(Self::from_stream(stream, handshake))
    }

    pub(crate) fn from_stream<S>(stream: S, handshake: ClientHandshake) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (reader, writer) = tokio::io::split(stream);
        let (outgoing, outgoing_rx) = mpsc::channel::<Frame>(OUTGOING_CHANNEL_CAPACITY);
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let state = Arc::new(Mutex::new(ClientState::default()));

        let writer_task = spawn_writer(writer, outgoing_rx, state.clone());
        let reader_task = spawn_reader(reader, outgoing.clone(), state.clone(), events.clone());

        Self {
            outgoing,
            state,
            events,
            next_correlation: AtomicU32::new(1),
            handshake,
            writer_task,
            reader_task,
        }
    }

    pub fn server_info(&self) -> &ClientHandshake {
        &self.handshake
    }

    pub fn session_id(&self) -> &SessionId {
        &self.handshake.session_id
    }

    pub fn is_connected(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.closed.is_none())
            .unwrap_or(false)
    }

    /// Sends one request and returns the raw RPC response, including structured
    /// `ok=false` errors. Transport and protocol failures return `Err`.
    pub async fn call_raw(&self, request: Request, timeout: Duration) -> SkeinResult<Response> {
        if let Some(error) = self.closed_error()? {
            return Err(error);
        }
        let correlation_id = self.next_correlation();
        let frame = Frame::encode_json(
            self.handshake.protocol_version,
            FrameKind::Request,
            correlation_id,
            &request,
        )?;
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| SkeinError::internal("IPC client state mutex poisoned"))?;
            if let Some(error) = &state.closed {
                return Err(error.clone());
            }
            state.pending.insert(correlation_id, sender);
        }
        if self.outgoing.send(frame).await.is_err() {
            if let Ok(mut state) = self.state.lock() {
                state.pending.remove(&correlation_id);
            }
            return Err(SkeinError::unavailable("IPC writer is closed").with_retryable(true));
        }

        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(SkeinError::unavailable(
                "IPC connection closed before a response arrived",
            )
            .with_retryable(true)),
            Err(_) => {
                if let Ok(mut state) = self.state.lock() {
                    state.pending.remove(&correlation_id);
                }
                Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!(
                        "request {} timed out after {} ms",
                        request.id,
                        timeout.as_millis()
                    ),
                )
                .with_retryable(true)
                .with_request_id(request.id))
            }
        }
    }

    /// Sends one request and converts `ok=false` responses into `Err`.
    pub async fn call(&self, request: Request, timeout: Duration) -> SkeinResult<Response> {
        let response = self.call_raw(request, timeout).await?;
        if response.ok {
            Ok(response)
        } else {
            Err(response.error.unwrap_or_else(|| {
                SkeinError::internal("server returned ok=false without an error object")
            }))
        }
    }

    /// Subscribes to live events, returning the subscription ack and a
    /// broadcast receiver. The receiver is registered before the request is
    /// sent so no events between acknowledgement and return are lost.
    pub async fn subscribe_events(
        &self,
        topics: Vec<String>,
        timeout: Duration,
    ) -> SkeinResult<(EventSubscribeResult, broadcast::Receiver<EventEnvelope>)> {
        let receiver = self.events.subscribe();
        let params = serde_json::to_value(EventSubscribe { topics }).map_err(|error| {
            SkeinError::internal(format!("serialize event subscription: {error}"))
        })?;
        let request = Request::new(methods::EVENT_SUBSCRIBE, params);
        let response = self.call(request, timeout).await?;
        let result: EventSubscribeResult = response
            .result
            .ok_or_else(|| SkeinError::internal("event.subscribe returned no result"))
            .and_then(|value| {
                serde_json::from_value(value).map_err(|error| {
                    SkeinError::internal(format!("invalid event.subscribe result: {error}"))
                })
            })?;
        Ok((result, receiver))
    }

    fn next_correlation(&self) -> u32 {
        loop {
            let value = self.next_correlation.fetch_add(1, Ordering::Relaxed);
            if value != 0 {
                return value;
            }
        }
    }

    fn closed_error(&self) -> SkeinResult<Option<SkeinError>> {
        self.state
            .lock()
            .map(|state| state.closed.clone())
            .map_err(|_| SkeinError::internal("IPC client state mutex poisoned"))
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        // Abort both transport halves so the server observes EOF immediately.
        // Otherwise dropping a short-lived client (for example, one GUI health
        // refresh) would leave its reader task parked and the socket open.
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

fn fail_all(state: &Arc<Mutex<ClientState>>, error: SkeinError) {
    if let Ok(mut state) = state.lock() {
        if state.closed.is_none() {
            state.closed = Some(error.clone());
        }
        let pending: Vec<_> = state.pending.drain().collect();
        drop(state);
        for (_, sender) in pending {
            let _ = sender.send(Err(error.clone()));
        }
    }
}

fn spawn_writer<S>(
    mut writer: WriteHalf<S>,
    mut outgoing_rx: mpsc::Receiver<Frame>,
    state: Arc<Mutex<ClientState>>,
) -> JoinHandle<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        while let Some(frame) = outgoing_rx.recv().await {
            if let Err(error) = write_frame(&mut writer, &frame).await {
                fail_all(&state, error);
                break;
            }
        }
    })
}

fn spawn_reader<S>(
    mut reader: ReadHalf<S>,
    outgoing: mpsc::Sender<Frame>,
    state: Arc<Mutex<ClientState>>,
    events: broadcast::Sender<EventEnvelope>,
) -> JoinHandle<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let terminal_error = loop {
            match read_frame(&mut reader).await {
                Ok(Some(frame)) => {
                    let correlation_id = frame.correlation_id;
                    match frame.kind {
                        FrameKind::Response => {
                            let parsed = frame.decode_json::<Response>();
                            let sender = state
                                .lock()
                                .ok()
                                .and_then(|mut state| state.pending.remove(&correlation_id));
                            if let Some(sender) = sender {
                                let _ = sender.send(parsed);
                            }
                        }
                        FrameKind::Event => match frame.decode_json::<EventEnvelope>() {
                            Ok(event) => {
                                let _ = events.send(event);
                            }
                            Err(error) => break Some(error),
                        },
                        FrameKind::Ping => {
                            let pong = Frame {
                                version: frame.version,
                                kind: FrameKind::Pong,
                                flags: 0,
                                correlation_id: frame.correlation_id,
                                payload: frame.payload,
                            };
                            if outgoing.send(pong).await.is_err() {
                                break Some(SkeinError::unavailable("IPC writer is closed"));
                            }
                        }
                        FrameKind::Pong => {}
                        FrameKind::Goodbye => {
                            let error = frame.decode_json::<SkeinError>().unwrap_or_else(|_| {
                                SkeinError::unavailable("Skein daemon closed the IPC connection")
                            });
                            break Some(error);
                        }
                        other => {
                            break Some(SkeinError::new(
                                ErrorCode::ProtocolUnsupported,
                                format!("unexpected IPC frame kind {other:?} from daemon"),
                            ));
                        }
                    }
                }
                Ok(None) => {
                    break Some(SkeinError::unavailable(
                        "IPC connection closed by Skein daemon",
                    ));
                }
                Err(error) => break Some(error),
            }
        };
        fail_all(
            &state,
            terminal_error.unwrap_or_else(|| SkeinError::unavailable("IPC connection closed")),
        );
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use skein_types::RequestId;
    use tokio::io::duplex;

    fn handshake() -> ClientHandshake {
        ClientHandshake {
            protocol_version: 1,
            session_id: SessionId::new(),
            server_version: "0.1.0".to_owned(),
        }
    }

    #[tokio::test]
    async fn multiplexes_responses_and_events_by_correlation_id() {
        let (client_io, mut server_io) = duplex(32 * 1024);
        let client = IpcClient::from_stream(client_io, handshake());

        let server = tokio::spawn(async move {
            let first = read_frame(&mut server_io).await.unwrap().unwrap();
            let second = read_frame(&mut server_io).await.unwrap().unwrap();
            // Reply out of order; the client must match by correlation_id.
            let second_request: Request = second.decode_json().unwrap();
            let second_response = Response::success(
                second_request.id,
                json!({"which": "second"}),
                None,
                skein_types::ResponseMeta {
                    server_version: "0.1.0".to_owned(),
                    protocol_version: 1,
                    duration_ms: 1,
                    dry_run: false,
                    idempotent_replay: false,
                },
            );
            write_frame(
                &mut server_io,
                &Frame::encode_json(
                    1,
                    FrameKind::Response,
                    second.correlation_id,
                    &second_response,
                )
                .unwrap(),
            )
            .await
            .unwrap();

            let event = EventEnvelope {
                seq: 7,
                id: skein_types::EventId::new(),
                ts: chrono::Utc::now(),
                topic: "host.created".to_owned(),
                resource_id: Some("host_x".to_owned()),
                request_id: None,
                payload: json!({"name": "demo"}),
                ephemeral: false,
            };
            write_frame(
                &mut server_io,
                &Frame::encode_json(1, FrameKind::Event, 0, &event).unwrap(),
            )
            .await
            .unwrap();

            let first_request: Request = first.decode_json().unwrap();
            let first_response = Response::success(
                first_request.id,
                json!({"which": "first"}),
                None,
                skein_types::ResponseMeta {
                    server_version: "0.1.0".to_owned(),
                    protocol_version: 1,
                    duration_ms: 2,
                    dry_run: false,
                    idempotent_replay: false,
                },
            );
            write_frame(
                &mut server_io,
                &Frame::encode_json(
                    1,
                    FrameKind::Response,
                    first.correlation_id,
                    &first_response,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        });

        let mut events = client.events.subscribe();
        let request_a = Request::new("system.health", json!({}));
        let request_b = Request::new("system.version", json!({}));
        let (response_a, response_b) = tokio::join!(
            client.call_raw(request_a, Duration::from_secs(2)),
            client.call_raw(request_b, Duration::from_secs(2)),
        );
        assert_eq!(response_a.unwrap().result.unwrap()["which"], "first");
        assert_eq!(response_b.unwrap().result.unwrap()["which"], "second");
        let received_event = events.recv().await.unwrap();
        assert_eq!(received_event.seq, 7);
        assert_eq!(received_event.topic, "host.created");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rpc_error_is_returned_as_structured_error() {
        let (client_io, mut server_io) = duplex(16 * 1024);
        let client = IpcClient::from_stream(client_io, handshake());
        let server = tokio::spawn(async move {
            let request_frame = read_frame(&mut server_io).await.unwrap().unwrap();
            let request: Request = request_frame.decode_json().unwrap();
            let response = Response::failure(
                request.id,
                SkeinError::validation("name is required"),
                skein_types::ResponseMeta {
                    server_version: "0.1.0".to_owned(),
                    protocol_version: 1,
                    duration_ms: 1,
                    dry_run: false,
                    idempotent_replay: false,
                },
            );
            write_frame(
                &mut server_io,
                &Frame::encode_json(
                    1,
                    FrameKind::Response,
                    request_frame.correlation_id,
                    &response,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        });
        let error = client
            .call(
                Request {
                    id: RequestId::new(),
                    method: "host.create".to_owned(),
                    params: json!({}),
                    dry_run: false,
                    idempotency_key: None,
                },
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(error.request_id.is_some());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn closed_connection_fails_pending_and_future_requests() {
        let (client_io, server_io) = duplex(1024);
        let client = IpcClient::from_stream(client_io, handshake());
        drop(server_io);
        // Give the reader task a moment to observe EOF.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let error = client
            .call_raw(
                Request::new("system.health", json!({})),
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn dropping_a_client_closes_the_transport() {
        let (client_io, mut server_io) = duplex(4096);
        let client = IpcClient::from_stream(client_io, handshake());
        drop(client);
        let frame = tokio::time::timeout(Duration::from_secs(1), read_frame(&mut server_io))
            .await
            .expect("dropping IpcClient must close the transport promptly")
            .expect("read frame");
        assert!(frame.is_none(), "server side must observe EOF");
    }
}
