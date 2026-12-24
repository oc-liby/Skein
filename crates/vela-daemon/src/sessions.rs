//! Runtime SSH session manager: remote PTY, bounded output replay, event
//! streaming, disconnect detection, and exponential reconnection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use vela_core::HostRepository;
use vela_core::OperationRepository;
use vela_core::encoding::{
    EncodingSpec, StreamDecoder, decode_bytes, encode_text, safe_prefix_len,
};
use vela_core::ring_buffer::RingBuffer;
use vela_core::ssh::{SshConnection, SshEngine};
use vela_store::{SqliteStore, StoredSession};
use vela_types::{
    ErrorCode, EventEnvelope, EventId, Host, Session, SessionId, SessionList, SessionOpenParams,
    SessionReadParams, SessionReadResult, SessionResizeParams, SessionSendParams,
    SessionSendResult, SessionStatus, VelaError, VelaResult,
    events::topics,
    version::{
        DEFAULT_SESSION_READ_BYTES, MAX_SESSION_COLS, MAX_SESSION_INPUT_BYTES,
        MAX_SESSION_OUTPUT_BUFFER_BYTES, MAX_SESSION_READ_BYTES, MAX_SESSION_ROWS,
        MIN_SESSION_COLS, MIN_SESSION_OUTPUT_BUFFER_BYTES, MIN_SESSION_ROWS,
    },
};

use crate::events::EventBus;

const OUTPUT_FLUSH_INTERVAL: Duration = Duration::from_millis(20);
const MAX_OUTPUT_EVENT_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_EVENTS_PER_FLUSH: usize = 4;
const MAX_PENDING_OUTPUT_BYTES: usize = 256 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct SessionManager {
    engine: Arc<SshEngine>,
    hosts: Arc<dyn HostRepository>,
    repository: Arc<dyn OperationRepository>,
    store: Arc<SqliteStore>,
    events: EventBus,
    sessions: RwLock<HashMap<SessionId, Arc<ManagedSession>>>,
    closing: AtomicBool,
}

struct ManagedSession {
    snapshot: Arc<RwLock<Session>>,
    ring: Arc<Mutex<RingBuffer>>,
    commands: Option<mpsc::Sender<SessionCommand>>,
}

enum SessionCommand {
    Send {
        bytes: Vec<u8>,
        reply: oneshot::Sender<VelaResult<usize>>,
    },
    Resize {
        cols: u16,
        rows: u16,
        pixel_width: u32,
        pixel_height: u32,
        reply: oneshot::Sender<VelaResult<()>>,
    },
    OpenChannel {
        reply: oneshot::Sender<VelaResult<russh::Channel<Msg>>>,
    },
    OpenSftp {
        reply: oneshot::Sender<VelaResult<russh::Channel<Msg>>>,
    },
    Close {
        reply: oneshot::Sender<VelaResult<Session>>,
    },
}

impl SessionManager {
    pub fn new(
        engine: Arc<SshEngine>,
        hosts: Arc<dyn HostRepository>,
        repository: Arc<dyn OperationRepository>,
        store: Arc<SqliteStore>,
        events: EventBus,
    ) -> Self {
        Self {
            engine,
            hosts,
            repository,
            store,
            events,
            sessions: RwLock::new(HashMap::new()),
            closing: AtomicBool::new(false),
        }
    }

    pub async fn open(&self, params: SessionOpenParams) -> VelaResult<Session> {
        self.open_internal(params, None).await
    }

    async fn open_internal(
        &self,
        params: SessionOpenParams,
        restored: Option<StoredSession>,
    ) -> VelaResult<Session> {
        if self.closing.load(Ordering::Acquire) {
            return Err(VelaError::unavailable(
                "daemon is shutting down and cannot open new sessions",
            ));
        }
        let (host, encoding) = self.open_context(&params)?;
        let now = Utc::now();
        let id = restored
            .as_ref()
            .map(|checkpoint| checkpoint.id.clone())
            .unwrap_or_default();
        if restored.is_some()
            && let Ok(existing) = self.managed(&id)
        {
            return read_snapshot(&existing.snapshot);
        }
        let created_at = restored
            .as_ref()
            .map(|checkpoint| checkpoint.created_at)
            .unwrap_or(now);
        let restoring = restored.is_some();

        if restoring {
            let reconnecting = Session {
                id: id.clone(),
                host_id: host.id.clone(),
                host_name: host.name.clone(),
                hostname: host.hostname.clone(),
                port: host.port,
                username: host.username.clone(),
                title: host.name.clone(),
                status: SessionStatus::Reconnecting,
                encoding: encoding.as_str().to_owned(),
                term: params.term.clone(),
                cols: params.cols,
                rows: params.rows,
                output_buffer_bytes: params.output_buffer_bytes,
                output_start_offset: 0,
                output_end_offset: 0,
                output_buffered_bytes: 0,
                output_dropped_bytes: 0,
                output_seq: 0,
                reconnect_attempts: 0,
                created_at,
                updated_at: now,
                connected_at: None,
                disconnected_at: Some(now),
                closed_at: None,
                last_error: Some("daemon restarted; reconnecting session".to_owned()),
                host_key_fingerprint: None,
                credential_ref: host.credential_ref.clone(),
            };
            emit_status_event(
                &self.repository,
                &self.events,
                &reconnecting,
                Some(SessionStatus::Failed),
                "daemon_restart",
            );
        }

        let connection = match self.engine.connect(&host).await {
            Ok(connection) => connection,
            Err(error) => {
                if restoring {
                    let failed = Session {
                        id: id.clone(),
                        host_id: host.id.clone(),
                        host_name: host.name.clone(),
                        hostname: host.hostname.clone(),
                        port: host.port,
                        username: host.username.clone(),
                        title: host.name.clone(),
                        status: SessionStatus::Failed,
                        encoding: encoding.as_str().to_owned(),
                        term: params.term.clone(),
                        cols: params.cols,
                        rows: params.rows,
                        output_buffer_bytes: params.output_buffer_bytes,
                        output_start_offset: 0,
                        output_end_offset: 0,
                        output_buffered_bytes: 0,
                        output_dropped_bytes: 0,
                        output_seq: 0,
                        reconnect_attempts: 0,
                        created_at,
                        updated_at: Utc::now(),
                        connected_at: None,
                        disconnected_at: Some(Utc::now()),
                        closed_at: None,
                        last_error: Some(error.message.clone()),
                        host_key_fingerprint: None,
                        credential_ref: host.credential_ref.clone(),
                    };
                    let snapshot = Arc::new(RwLock::new(failed));
                    let ring = Arc::new(Mutex::new(RingBuffer::new(
                        params.output_buffer_bytes as usize,
                    )));
                    self.insert_managed(
                        id.clone(),
                        Arc::new(ManagedSession {
                            snapshot: snapshot.clone(),
                            ring,
                            commands: None,
                        }),
                    )?;
                    let snapshot = read_snapshot(&snapshot)?;
                    emit_status_event(
                        &self.repository,
                        &self.events,
                        &snapshot,
                        Some(SessionStatus::Reconnecting),
                        "restore_failed",
                    );
                    let _ = self.store.delete_session_checkpoint(&id);
                }
                return Err(error);
            }
        };
        let channel = connection
            .open_pty_channel(
                &params.term,
                params.cols,
                params.rows,
                params.pixel_width,
                params.pixel_height,
            )
            .await?;
        let (read_half, write_half) = channel.split();

        let connected_at = Utc::now();
        let snapshot = Session {
            id: id.clone(),
            host_id: host.id.clone(),
            host_name: host.name.clone(),
            hostname: host.hostname.clone(),
            port: host.port,
            username: host.username.clone(),
            title: host.name.clone(),
            status: SessionStatus::Connected,
            encoding: encoding.as_str().to_owned(),
            term: params.term.clone(),
            cols: params.cols,
            rows: params.rows,
            output_buffer_bytes: params.output_buffer_bytes,
            output_start_offset: 0,
            output_end_offset: 0,
            output_buffered_bytes: 0,
            output_dropped_bytes: 0,
            output_seq: 0,
            reconnect_attempts: 0,
            created_at,
            updated_at: connected_at,
            connected_at: Some(connected_at),
            disconnected_at: None,
            closed_at: None,
            last_error: None,
            host_key_fingerprint: Some(connection.host_key_fingerprint().to_owned()),
            credential_ref: host.credential_ref.clone(),
        };
        let snapshot = Arc::new(RwLock::new(snapshot));
        let ring = Arc::new(Mutex::new(RingBuffer::new(
            params.output_buffer_bytes as usize,
        )));
        let (commands, command_rx) = mpsc::channel(64);
        let managed = Arc::new(ManagedSession {
            snapshot: snapshot.clone(),
            ring: ring.clone(),
            commands: Some(commands),
        });
        self.insert_managed(id.clone(), managed)?;
        self.store.upsert_session_checkpoint(&StoredSession {
            id: id.clone(),
            host_id: host.id.clone(),
            term: params.term.clone(),
            cols: params.cols,
            rows: params.rows,
            pixel_width: params.pixel_width,
            pixel_height: params.pixel_height,
            encoding: encoding.as_str().to_owned(),
            output_buffer_bytes: params.output_buffer_bytes,
            created_at,
            updated_at: connected_at,
        })?;

        let core = ActorCore {
            id: id.clone(),
            host,
            spec: encoding,
            snapshot: snapshot.clone(),
            ring,
            events: self.events.clone(),
            repository: self.repository.clone(),
            store: self.store.clone(),
            engine: self.engine.clone(),
            connection: Some(connection),
            output_seq: 0,
            decoder: StreamDecoder::new(encoding),
            pending_output: Vec::new(),
            pending_offset: 0,
            pending_gap: 0,
            shell_exit_status: None,
        };
        tokio::spawn(async move {
            run_actor(core, command_rx, read_half, write_half).await;
        });

        let snapshot = read_snapshot(&snapshot)?;
        if restoring {
            emit_status_event(
                &self.repository,
                &self.events,
                &snapshot,
                Some(SessionStatus::Reconnecting),
                "reconnected",
            );
        } else {
            emit_status_event(&self.repository, &self.events, &snapshot, None, "opened");
        }
        Ok(snapshot)
    }

    pub async fn restore_checkpoints(&self, checkpoints: Vec<StoredSession>) {
        for checkpoint in checkpoints {
            if self.closing.load(Ordering::Acquire) {
                break;
            }
            let params = SessionOpenParams {
                host_id: checkpoint.host_id.clone(),
                cols: checkpoint.cols,
                rows: checkpoint.rows,
                term: checkpoint.term.clone(),
                encoding: Some(checkpoint.encoding.clone()),
                output_buffer_bytes: checkpoint.output_buffer_bytes,
                pixel_width: checkpoint.pixel_width,
                pixel_height: checkpoint.pixel_height,
            };
            match self.open_internal(params, Some(checkpoint.clone())).await {
                Ok(session) => tracing::info!(
                    session_id = %session.id,
                    host_id = %session.host_id,
                    "restored SSH session after daemon restart"
                ),
                Err(error) => tracing::warn!(
                    session_id = %checkpoint.id,
                    code = %error.code,
                    message = %error.message,
                    "failed to restore SSH session after daemon restart"
                ),
            }
        }
    }

    pub fn preview_open(&self, params: SessionOpenParams) -> VelaResult<Session> {
        let (host, encoding) = self.open_context(&params)?;
        let now = Utc::now();
        Ok(Session {
            id: SessionId::new(),
            host_id: host.id,
            host_name: host.name.clone(),
            hostname: host.hostname,
            port: host.port,
            username: host.username,
            title: host.name,
            status: SessionStatus::Created,
            encoding: encoding.as_str().to_owned(),
            term: params.term,
            cols: params.cols,
            rows: params.rows,
            output_buffer_bytes: params.output_buffer_bytes,
            output_start_offset: 0,
            output_end_offset: 0,
            output_buffered_bytes: 0,
            output_dropped_bytes: 0,
            output_seq: 0,
            reconnect_attempts: 0,
            created_at: now,
            updated_at: now,
            connected_at: None,
            disconnected_at: None,
            closed_at: None,
            last_error: None,
            host_key_fingerprint: None,
            credential_ref: host.credential_ref,
        })
    }

    pub fn preview_send(&self, params: &SessionSendParams) -> VelaResult<SessionSendResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot accept input",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let bytes = encode_text(spec, &params.data)?;
        if bytes.len() > MAX_SESSION_INPUT_BYTES {
            return Err(VelaError::validation(format!(
                "encoded input must not exceed {MAX_SESSION_INPUT_BYTES} bytes"
            )));
        }
        Ok(SessionSendResult {
            session_id: params.id.clone(),
            bytes: bytes.len(),
            sent: false,
        })
    }

    pub fn preview_resize(&self, params: &SessionResizeParams) -> VelaResult<Session> {
        validate_terminal_size(params.cols, params.rows)?;
        if params.pixel_width > 100_000 || params.pixel_height > 100_000 {
            return Err(VelaError::validation(
                "pixel dimensions must not exceed 100000",
            ));
        }
        let mut snapshot = self.get(&params.id)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot be resized",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        snapshot.cols = params.cols;
        snapshot.rows = params.rows;
        snapshot.updated_at = Utc::now();
        Ok(snapshot)
    }

    fn open_context(&self, params: &SessionOpenParams) -> VelaResult<(Host, EncodingSpec)> {
        validate_terminal_size(params.cols, params.rows)?;
        if params.term.is_empty()
            || params.term.len() > 64
            || params.term.chars().any(char::is_control)
        {
            return Err(VelaError::validation(
                "term must be 1-64 printable characters",
            ));
        }
        if !(MIN_SESSION_OUTPUT_BUFFER_BYTES..=MAX_SESSION_OUTPUT_BUFFER_BYTES)
            .contains(&params.output_buffer_bytes)
        {
            return Err(VelaError::validation(format!(
                "output_buffer_bytes must be between {MIN_SESSION_OUTPUT_BUFFER_BYTES} and {MAX_SESSION_OUTPUT_BUFFER_BYTES}"
            )));
        }

        let host = self.hosts.get_host(&params.host_id)?;
        let encoding = match &params.encoding {
            Some(raw) => EncodingSpec::parse(raw)?,
            None => EncodingSpec::parse(&host.encoding)?,
        };
        Ok((host, encoding))
    }

    pub fn list(&self) -> VelaResult<SessionList> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| VelaError::internal("session registry lock poisoned"))?;
        let mut items = Vec::with_capacity(sessions.len());
        for managed in sessions.values() {
            items.push(read_snapshot(&managed.snapshot)?);
        }
        drop(sessions);
        items.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(SessionList { items })
    }

    pub fn get(&self, id: &SessionId) -> VelaResult<Session> {
        let managed = self.managed(id)?;
        read_snapshot(&managed.snapshot)
    }

    pub fn read(&self, params: SessionReadParams) -> VelaResult<SessionReadResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let max_bytes = params.max_bytes.unwrap_or(DEFAULT_SESSION_READ_BYTES);
        if max_bytes == 0 || max_bytes > MAX_SESSION_READ_BYTES {
            return Err(VelaError::validation(format!(
                "max_bytes must be between 1 and {MAX_SESSION_READ_BYTES}"
            )));
        }
        let read = {
            let ring = managed
                .ring
                .lock()
                .map_err(|_| VelaError::internal("session ring buffer lock poisoned"))?;
            ring.read(params.offset, (max_bytes as usize).saturating_add(4))?
        };

        let safe = safe_prefix_len(spec, &read.bytes);
        let consumed = safe;
        let data = if consumed == 0 {
            String::new()
        } else {
            decode_bytes(spec, &read.bytes[..consumed], true)
        };
        let next_offset = read.offset.saturating_add(consumed as u64);
        let latest_offset = read.stats.latest_offset;
        let mut snapshot = managed
            .snapshot
            .write()
            .map_err(|_| VelaError::internal("session snapshot lock poisoned"))?;
        snapshot.output_start_offset = read.stats.oldest_offset;
        snapshot.output_end_offset = read.stats.latest_offset;
        snapshot.output_buffered_bytes = read.stats.buffered_bytes as u64;
        snapshot.output_dropped_bytes = read.stats.dropped_bytes;
        Ok(SessionReadResult {
            session_id: params.id,
            offset: read.offset,
            next_offset,
            oldest_offset: read.stats.oldest_offset,
            latest_offset,
            data,
            bytes: consumed,
            encoding: spec.as_str().to_owned(),
            truncated: latest_offset > next_offset,
        })
    }

    pub async fn send(&self, params: SessionSendParams) -> VelaResult<SessionSendResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot accept input",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let bytes = encode_text(spec, &params.data)?;
        if bytes.len() > MAX_SESSION_INPUT_BYTES {
            return Err(VelaError::validation(format!(
                "encoded input must not exceed {MAX_SESSION_INPUT_BYTES} bytes"
            )));
        }
        let byte_count = bytes.len();
        let (reply_tx, reply_rx) = oneshot::channel();
        send_command(
            managed.commands.as_ref(),
            SessionCommand::Send {
                bytes,
                reply: reply_tx,
            },
        )
        .await?;
        let result = tokio::time::timeout(COMMAND_TIMEOUT, reply_rx)
            .await
            .map_err(|_| {
                VelaError::new(ErrorCode::Timeout, "timed out sending session input")
                    .with_retryable(true)
            })?
            .map_err(|_| VelaError::unavailable("session actor stopped"))??;
        Ok(SessionSendResult {
            session_id: params.id,
            bytes: result.max(byte_count),
            sent: true,
        })
    }

    pub async fn resize(&self, params: SessionResizeParams) -> VelaResult<Session> {
        validate_terminal_size(params.cols, params.rows)?;
        if params.pixel_width > 100_000 || params.pixel_height > 100_000 {
            return Err(VelaError::validation(
                "pixel dimensions must not exceed 100000",
            ));
        }
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot be resized",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        send_command(
            managed.commands.as_ref(),
            SessionCommand::Resize {
                cols: params.cols,
                rows: params.rows,
                pixel_width: params.pixel_width,
                pixel_height: params.pixel_height,
                reply: reply_tx,
            },
        )
        .await?;
        tokio::time::timeout(COMMAND_TIMEOUT, reply_rx)
            .await
            .map_err(|_| {
                VelaError::new(ErrorCode::Timeout, "timed out resizing session")
                    .with_retryable(true)
            })?
            .map_err(|_| VelaError::unavailable("session actor stopped"))??;
        read_snapshot(&managed.snapshot)
    }

    pub async fn close(&self, id: &SessionId) -> VelaResult<Session> {
        let managed = self.managed(id)?;
        let result = match managed.commands.as_ref() {
            Some(commands) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                let send_result =
                    send_command(Some(commands), SessionCommand::Close { reply: reply_tx }).await;
                match send_result {
                    Ok(()) => match tokio::time::timeout(CLOSE_TIMEOUT, reply_rx).await {
                        Ok(Ok(result)) => result,
                        Ok(Err(_)) => mark_closed_snapshot(&managed.snapshot, "actor_stopped"),
                        Err(_) => Err(VelaError::new(
                            ErrorCode::Timeout,
                            format!("timed out closing session {id}"),
                        )),
                    },
                    Err(_) => mark_closed_snapshot(&managed.snapshot, "actor_stopped"),
                }
            }
            None => mark_closed_snapshot(&managed.snapshot, "user_closed"),
        };
        if let Err(error) = self.store.delete_session_checkpoint(id) {
            tracing::warn!(session_id = %id, code = %error.code, "failed to delete session checkpoint");
        }
        self.remove_managed(id);
        result
    }

    pub async fn open_channel(&self, id: &SessionId) -> VelaResult<russh::Channel<Msg>> {
        let managed = self.managed(id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot open a channel",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        send_command(
            managed.commands.as_ref(),
            SessionCommand::OpenChannel { reply: reply_tx },
        )
        .await?;
        tokio::time::timeout(COMMAND_TIMEOUT, reply_rx)
            .await
            .map_err(|_| {
                VelaError::new(ErrorCode::Timeout, "timed out opening session channel")
                    .with_retryable(true)
            })?
            .map_err(|_| VelaError::unavailable("session actor stopped"))?
    }

    pub async fn open_sftp_channel(&self, id: &SessionId) -> VelaResult<russh::Channel<Msg>> {
        let managed = self.managed(id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(VelaError::unavailable(format!(
                "session {} is {} and cannot open an SFTP channel",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        send_command(
            managed.commands.as_ref(),
            SessionCommand::OpenSftp { reply: reply_tx },
        )
        .await?;
        tokio::time::timeout(COMMAND_TIMEOUT, reply_rx)
            .await
            .map_err(|_| {
                VelaError::new(ErrorCode::Timeout, "timed out opening SFTP channel")
                    .with_retryable(true)
            })?
            .map_err(|_| VelaError::unavailable("session actor stopped"))?
    }

    pub async fn close_all(&self) {
        self.closing.store(true, Ordering::Release);
        let ids: Vec<SessionId> = match self.sessions.read() {
            Ok(sessions) => sessions.keys().cloned().collect(),
            Err(_) => return,
        };
        for id in ids {
            if let Err(error) = self.close(&id).await {
                tracing::warn!(session_id = %id, code = %error.code, "failed to close session");
            }
        }
    }

    fn insert_managed(&self, id: SessionId, managed: Arc<ManagedSession>) -> VelaResult<()> {
        self.sessions
            .write()
            .map_err(|_| VelaError::internal("session registry lock poisoned"))?
            .insert(id, managed);
        Ok(())
    }

    fn remove_managed(&self, id: &SessionId) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.remove(id);
        }
    }

    fn managed(&self, id: &SessionId) -> VelaResult<Arc<ManagedSession>> {
        self.sessions
            .read()
            .map_err(|_| VelaError::internal("session registry lock poisoned"))?
            .get(id)
            .cloned()
            .ok_or_else(|| VelaError::new(ErrorCode::NotFound, format!("session {id} not found")))
    }
}

async fn send_command(
    sender: Option<&mpsc::Sender<SessionCommand>>,
    command: SessionCommand,
) -> VelaResult<()> {
    let Some(sender) = sender else {
        return Err(VelaError::unavailable("session actor is no longer running"));
    };
    tokio::time::timeout(COMMAND_TIMEOUT, sender.send(command))
        .await
        .map_err(|_| {
            VelaError::new(ErrorCode::Timeout, "session command queue is full").with_retryable(true)
        })?
        .map_err(|_| VelaError::unavailable("session actor has stopped"))
}

fn mark_closed_snapshot(snapshot: &RwLock<Session>, reason: &str) -> VelaResult<Session> {
    let mut guard = snapshot
        .write()
        .map_err(|_| VelaError::internal("session snapshot lock poisoned"))?;
    let now = Utc::now();
    guard.status = SessionStatus::Closed;
    guard.closed_at = Some(now);
    guard.disconnected_at.get_or_insert(now);
    guard.updated_at = now;
    if guard.last_error.is_none() && reason == "actor_stopped" {
        guard.last_error = Some("session actor stopped".to_owned());
    }
    Ok(guard.clone())
}

fn validate_terminal_size(cols: u16, rows: u16) -> VelaResult<()> {
    if !(MIN_SESSION_COLS..=MAX_SESSION_COLS).contains(&cols)
        || !(MIN_SESSION_ROWS..=MAX_SESSION_ROWS).contains(&rows)
    {
        return Err(VelaError::validation(format!(
            "cols and rows must be between {} and {}",
            MIN_SESSION_COLS, MAX_SESSION_COLS
        )));
    }
    Ok(())
}

fn read_snapshot(snapshot: &RwLock<Session>) -> VelaResult<Session> {
    snapshot
        .read()
        .map(|guard| guard.clone())
        .map_err(|_| VelaError::internal("session snapshot lock poisoned"))
}

struct ActorCore {
    id: SessionId,
    host: Host,
    spec: EncodingSpec,
    snapshot: Arc<RwLock<Session>>,
    ring: Arc<Mutex<RingBuffer>>,
    events: EventBus,
    repository: Arc<dyn OperationRepository>,
    store: Arc<SqliteStore>,
    engine: Arc<SshEngine>,
    connection: Option<SshConnection>,
    output_seq: u64,
    decoder: StreamDecoder,
    pending_output: Vec<u8>,
    pending_offset: u64,
    pending_gap: u64,
    shell_exit_status: Option<u32>,
}

impl ActorCore {
    fn snapshot(&self) -> VelaResult<Session> {
        read_snapshot(&self.snapshot)
    }

    fn update_snapshot(&self, update: impl FnOnce(&mut Session)) -> VelaResult<Session> {
        let mut guard = self
            .snapshot
            .write()
            .map_err(|_| VelaError::internal("session snapshot lock poisoned"))?;
        update(&mut guard);
        guard.updated_at = Utc::now();
        Ok(guard.clone())
    }

    fn emit_status(&self, snapshot: &Session, previous: SessionStatus, reason: &str) {
        emit_status_event(
            &self.repository,
            &self.events,
            snapshot,
            Some(previous),
            reason,
        );
    }

    fn set_reconnecting(&mut self, reason: &str) -> VelaResult<Session> {
        let previous = self.snapshot()?.status;
        let now = Utc::now();
        let snapshot = self.update_snapshot(|session| {
            session.status = SessionStatus::Reconnecting;
            session.disconnected_at = Some(now);
            session.last_error = Some(reason.to_owned());
            session.reconnect_attempts = 0;
        })?;
        self.emit_status(&snapshot, previous, reason);
        Ok(snapshot)
    }

    fn set_connected(&mut self, attempt: u32) -> VelaResult<Session> {
        let previous = self.snapshot()?.status;
        let now = Utc::now();
        let snapshot = self.update_snapshot(|session| {
            session.status = SessionStatus::Connected;
            session.connected_at = Some(now);
            session.disconnected_at = None;
            session.last_error = None;
            session.reconnect_attempts = attempt;
        })?;
        self.emit_status(&snapshot, previous, "reconnected");
        Ok(snapshot)
    }

    fn update_reconnect_attempt(
        &self,
        attempt: u32,
        last_error: Option<String>,
    ) -> VelaResult<Session> {
        let snapshot = self.update_snapshot(|session| {
            session.reconnect_attempts = attempt;
            if let Some(error) = last_error {
                session.last_error = Some(error);
            }
        })?;
        self.emit_status(&snapshot, SessionStatus::Reconnecting, "reconnect_attempt");
        Ok(snapshot)
    }

    fn mark_closed(&mut self, reason: &str) -> VelaResult<Session> {
        let previous = self.snapshot()?.status;
        let now = Utc::now();
        let snapshot = self.update_snapshot(|session| {
            session.status = SessionStatus::Closed;
            session.closed_at = Some(now);
            session.disconnected_at.get_or_insert(now);
        })?;
        self.emit_status(&snapshot, previous, reason);
        Ok(snapshot)
    }

    fn mark_failed(&mut self, reason: &str) -> VelaResult<Session> {
        let previous = self.snapshot()?.status;
        let now = Utc::now();
        let snapshot = self.update_snapshot(|session| {
            session.status = SessionStatus::Failed;
            session.last_error = Some(reason.to_owned());
            session.disconnected_at.get_or_insert(now);
        })?;
        self.emit_status(&snapshot, previous, reason);
        Ok(snapshot)
    }

    fn update_resize(
        &self,
        cols: u16,
        rows: u16,
        pixel_width: u32,
        pixel_height: u32,
    ) -> VelaResult<Session> {
        let snapshot = self.update_snapshot(|session| {
            session.cols = cols;
            session.rows = rows;
        })?;
        if let Err(error) = self.store.update_session_checkpoint_size(
            &self.id,
            cols,
            rows,
            pixel_width,
            pixel_height,
        ) {
            tracing::warn!(
                session_id = %self.id,
                code = %error.code,
                "failed to persist session resize"
            );
        }
        let payload = json!({
            "session_id": self.id,
            "cols": cols,
            "rows": rows,
        });
        match self.repository.append_event(
            topics::SESSION_RESIZED,
            Some(self.id.as_str()),
            None,
            payload,
        ) {
            Ok(event) => self.events.publish(event),
            Err(error) => {
                tracing::warn!(code = %error.code, "failed to persist session resize event");
            }
        }
        Ok(snapshot)
    }

    fn record_output(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let (stats, append_offset) = match self.ring.lock() {
            Ok(mut ring) => {
                let offset = ring.append(data);
                (ring.stats(), offset)
            }
            Err(_) => return,
        };
        if self.pending_output.is_empty() {
            self.pending_offset = append_offset;
        }
        self.pending_output.extend_from_slice(data);
        if self.pending_output.len() > MAX_PENDING_OUTPUT_BYTES {
            let overflow = self.pending_output.len() - MAX_PENDING_OUTPUT_BYTES;
            self.pending_output.drain(..overflow);
            self.pending_offset = self.pending_offset.saturating_add(overflow as u64);
            self.pending_gap = self.pending_gap.saturating_add(overflow as u64);
        }
        self.sync_stats(stats);
        if self.pending_output.len() >= MAX_OUTPUT_EVENT_BYTES {
            self.flush_pending(false, MAX_OUTPUT_EVENTS_PER_FLUSH);
        }
    }

    fn flush_pending(&mut self, last: bool, max_events: usize) {
        let mut emitted = 0;
        while emitted < max_events {
            if self.pending_output.is_empty() {
                if last {
                    let tail = self.decoder.finish();
                    if !tail.is_empty() {
                        let gap_bytes = std::mem::take(&mut self.pending_gap);
                        self.emit_output_chunk(self.pending_offset, 0, tail, gap_bytes);
                    }
                }
                break;
            }
            let window = self.pending_output.len().min(MAX_OUTPUT_EVENT_BYTES);
            let safe = safe_prefix_len(self.spec, &self.pending_output[..window]);
            let take = if last && self.pending_output.len() <= window {
                self.pending_output.len()
            } else if safe > 0 {
                safe
            } else if self.pending_output.len() >= MAX_OUTPUT_EVENT_BYTES {
                window
            } else {
                break;
            };
            if take == 0 {
                break;
            }
            let chunk: Vec<u8> = self.pending_output.drain(..take).collect();
            let offset = self.pending_offset;
            self.pending_offset = self.pending_offset.saturating_add(take as u64);
            let is_last = last && self.pending_output.is_empty();
            let text = self.decoder.decode(&chunk, is_last);
            let gap_bytes = std::mem::take(&mut self.pending_gap);
            if !text.is_empty() || gap_bytes > 0 {
                self.emit_output_chunk(offset, chunk.len(), text, gap_bytes);
            }
            emitted += 1;
        }
        if let Ok(ring) = self.ring.lock() {
            self.sync_stats(ring.stats());
        }
    }

    fn emit_output_chunk(&mut self, offset: u64, bytes: usize, data: String, gap_bytes: u64) {
        self.output_seq = self.output_seq.saturating_add(1);
        let seq = self.output_seq;
        let mut payload = json!({
            "session_id": self.id,
            "seq": seq,
            "offset": offset,
            "bytes": bytes,
            "encoding": self.spec.as_str(),
            "data": data,
        });
        if gap_bytes > 0 {
            payload["gap_bytes"] = json!(gap_bytes);
        }
        let event = EventEnvelope {
            seq: self.events.next_ephemeral_seq(),
            id: EventId::new(),
            ts: Utc::now(),
            topic: topics::SESSION_OUTPUT.to_owned(),
            resource_id: Some(self.id.to_string()),
            request_id: None,
            payload,
            ephemeral: true,
        };
        self.events.publish(event);
        let _ = self.update_snapshot(|session| session.output_seq = seq);
    }

    fn sync_stats(&self, stats: vela_core::ring_buffer::RingStats) {
        if let Ok(mut snapshot) = self.snapshot.write() {
            snapshot.output_start_offset = stats.oldest_offset;
            snapshot.output_end_offset = stats.latest_offset;
            snapshot.output_buffered_bytes = stats.buffered_bytes as u64;
            snapshot.output_dropped_bytes = stats.dropped_bytes;
        }
    }
}

enum ConnectedExit {
    Exit,
    Reconnect,
    Failed,
}

enum ReconnectExit {
    Connected(ChannelReadHalf, ChannelWriteHalf<Msg>),
    Exit,
    Failed,
}

async fn run_actor(
    mut core: ActorCore,
    mut commands: mpsc::Receiver<SessionCommand>,
    read_half: ChannelReadHalf,
    write_half: ChannelWriteHalf<Msg>,
) {
    let mut flush_tick = tokio::time::interval(OUTPUT_FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut live = Some((read_half, write_half));
    loop {
        let Some((read_half, write_half)) = live.take() else {
            break;
        };
        match run_connected(
            &mut core,
            &mut commands,
            read_half,
            write_half,
            &mut flush_tick,
        )
        .await
        {
            ConnectedExit::Exit => break,
            ConnectedExit::Reconnect => match run_reconnect(&mut core, &mut commands).await {
                ReconnectExit::Connected(read_half, write_half) => {
                    live = Some((read_half, write_half));
                }
                ReconnectExit::Exit => break,
                ReconnectExit::Failed => {
                    run_failed(&mut core, &mut commands).await;
                    break;
                }
            },
            ConnectedExit::Failed => {
                run_failed(&mut core, &mut commands).await;
                break;
            }
        }
    }
    if let Err(error) = core.store.delete_session_checkpoint(&core.id) {
        tracing::warn!(
            session_id = %core.id,
            code = %error.code,
            "failed to clean up session checkpoint"
        );
    }
}

async fn run_connected(
    core: &mut ActorCore,
    commands: &mut mpsc::Receiver<SessionCommand>,
    mut read_half: ChannelReadHalf,
    write_half: ChannelWriteHalf<Msg>,
    flush_tick: &mut tokio::time::Interval,
) -> ConnectedExit {
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                match command {
                    None => {
                        let _ = core.mark_closed("daemon_closed");
                        return ConnectedExit::Exit;
                    }
                    Some(SessionCommand::Send { bytes, reply }) => {
                        let byte_count = bytes.len();
                        let result = write_half
                            .data_bytes(bytes)
                            .await
                            .map(|()| byte_count)
                            .map_err(|error| VelaError::unavailable(format!("cannot send terminal input: {error}")));
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::Resize { cols, rows, pixel_width, pixel_height, reply }) => {
                        let result = write_half
                            .window_change(u32::from(cols), u32::from(rows), pixel_width, pixel_height)
                            .await
                            .map_err(|error| VelaError::unavailable(format!("cannot resize PTY: {error}")));
                        if result.is_ok() {
                            let _ = core.update_resize(cols, rows, pixel_width, pixel_height);
                        }
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::OpenChannel { reply }) => {
                        let result = match core.connection.as_ref() {
                            Some(connection) => connection.open_channel().await,
                            None => Err(VelaError::unavailable("session has no live SSH connection")),
                        };
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::OpenSftp { reply }) => {
                        let result = match core.connection.as_ref() {
                            Some(connection) => connection.open_sftp_channel().await,
                            None => Err(VelaError::unavailable("session has no live SSH connection")),
                        };
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::Close { reply }) => {
                        let _ = write_half.eof().await;
                        let _ = write_half.close().await;
                        if let Some(connection) = core.connection.take() {
                            connection.disconnect().await;
                        }
                        let snapshot = core
                            .mark_closed("user_closed")
                            .unwrap_or_else(|_| core.snapshot().unwrap_or_else(|_| placeholder_closed(core)));
                        let _ = reply.send(Ok(snapshot));
                        return ConnectedExit::Exit;
                    }
                }
            }
            message = read_half.wait() => {
                match message {
                    Some(ChannelMsg::Data { data })
                    | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        core.record_output(&data);
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        core.shell_exit_status = Some(exit_status);
                    }
                    Some(ChannelMsg::Close) | None => {
                        if let Some(connection) = core.connection.take() {
                            connection.disconnect().await;
                        }
                        core.flush_pending(true, usize::MAX);
                        if core.shell_exit_status.is_some() {
                            let _ = core.mark_closed("shell_exit");
                            return ConnectedExit::Exit;
                        }
                        if core.host.reconnect_enabled {
                            return ConnectedExit::Reconnect;
                        }
                        let _ = core.mark_failed("SSH connection closed and reconnect is disabled");
                        return ConnectedExit::Failed;
                    }
                    Some(ChannelMsg::Failure) => {
                        tracing::warn!(session_id = %core.id, "SSH server sent channel failure");
                    }
                    _ => {}
                }
            }
            _ = flush_tick.tick() => {
                if !core.pending_output.is_empty() {
                    core.flush_pending(false, MAX_OUTPUT_EVENTS_PER_FLUSH);
                }
            }
        }
    }
}

enum DelayOutcome {
    Ready,
    Closed(oneshot::Sender<VelaResult<Session>>),
    ManagerGone,
}

async fn run_reconnect(
    core: &mut ActorCore,
    commands: &mut mpsc::Receiver<SessionCommand>,
) -> ReconnectExit {
    core.flush_pending(true, usize::MAX);
    core.decoder = StreamDecoder::new(core.spec);
    if let Err(error) = core.set_reconnecting("SSH connection lost") {
        tracing::warn!(code = %error.code, "failed to mark session reconnecting");
    }

    let max_attempts = core.host.reconnect_max_attempts;
    for attempt in 1..=max_attempts {
        let delay = backoff_delay(
            core.host.reconnect_initial_delay_ms,
            core.host.reconnect_max_delay_ms,
            attempt,
        );
        match wait_reconnect_delay(commands, delay).await {
            DelayOutcome::Ready => {}
            DelayOutcome::Closed(reply) => {
                let snapshot = core.mark_closed("user_closed").unwrap_or_else(|_| {
                    core.snapshot().unwrap_or_else(|_| placeholder_closed(core))
                });
                let _ = reply.send(Ok(snapshot));
                return ReconnectExit::Exit;
            }
            DelayOutcome::ManagerGone => {
                let _ = core.mark_closed("daemon_closed");
                return ReconnectExit::Exit;
            }
        }

        let _ = core.update_reconnect_attempt(attempt, None);
        let host = core.host.clone();
        let engine = core.engine.clone();
        let snapshot = core.snapshot().unwrap_or_else(|_| placeholder_closed(core));
        let connect = tokio::time::timeout(
            Duration::from_millis(u64::from(host.connect_timeout_ms)),
            async {
                let connection = engine.connect(&host).await?;
                let channel = connection
                    .open_pty_channel(&snapshot.term, snapshot.cols, snapshot.rows, 0, 0)
                    .await?;
                Ok::<_, VelaError>((connection, channel))
            },
        )
        .await;

        match connect {
            Ok(Ok((connection, channel))) => {
                let (read_half, write_half) = channel.split();
                core.connection = Some(connection);
                core.shell_exit_status = None;
                let _ = core.set_connected(attempt);
                return ReconnectExit::Connected(read_half, write_half);
            }
            Ok(Err(error)) => {
                let _ = core.update_reconnect_attempt(attempt, Some(error.message));
            }
            Err(_) => {
                let _ = core.update_reconnect_attempt(
                    attempt,
                    Some("reconnect attempt timed out".to_owned()),
                );
            }
        }
    }

    let _ = core.mark_failed("reconnect attempts exhausted");
    ReconnectExit::Failed
}

async fn wait_reconnect_delay(
    commands: &mut mpsc::Receiver<SessionCommand>,
    delay: Duration,
) -> DelayOutcome {
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return DelayOutcome::Ready,
            command = commands.recv() => match command {
                None => return DelayOutcome::ManagerGone,
                Some(SessionCommand::Close { reply }) => return DelayOutcome::Closed(reply),
                Some(SessionCommand::Send { reply, .. }) => {
                    let _ = reply.send(Err(session_unavailable("reconnecting")));
                }
                Some(SessionCommand::Resize { reply, .. }) => {
                    let _ = reply.send(Err(session_unavailable("reconnecting")));
                }
                Some(SessionCommand::OpenChannel { reply }) => {
                    let _ = reply.send(Err(session_unavailable("reconnecting")));
                }
                Some(SessionCommand::OpenSftp { reply }) => {
                    let _ = reply.send(Err(session_unavailable("reconnecting")));
                }
            }
        }
    }
}

async fn run_failed(core: &mut ActorCore, commands: &mut mpsc::Receiver<SessionCommand>) {
    loop {
        match commands.recv().await {
            None => {
                let _ = core.mark_closed("daemon_closed");
                break;
            }
            Some(SessionCommand::Close { reply }) => {
                let snapshot = core.mark_closed("user_closed").unwrap_or_else(|_| {
                    core.snapshot().unwrap_or_else(|_| placeholder_closed(core))
                });
                let _ = reply.send(Ok(snapshot));
                break;
            }
            Some(SessionCommand::Send { reply, .. }) => {
                let _ = reply.send(Err(session_unavailable("failed")));
            }
            Some(SessionCommand::Resize { reply, .. }) => {
                let _ = reply.send(Err(session_unavailable("failed")));
            }
            Some(SessionCommand::OpenChannel { reply }) => {
                let _ = reply.send(Err(session_unavailable("failed")));
            }
            Some(SessionCommand::OpenSftp { reply }) => {
                let _ = reply.send(Err(session_unavailable("failed")));
            }
        }
    }
}

fn backoff_delay(initial_ms: u32, max_ms: u32, attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(20);
    let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
    let delay = initial_ms.saturating_mul(factor).min(max_ms);
    Duration::from_millis(u64::from(delay))
}

fn session_unavailable(status: &str) -> VelaError {
    VelaError::unavailable(format!("session is {status}")).with_retryable(true)
}

fn placeholder_closed(core: &ActorCore) -> Session {
    let now = Utc::now();
    Session {
        id: core.id.clone(),
        host_id: core.host.id.clone(),
        host_name: core.host.name.clone(),
        hostname: core.host.hostname.clone(),
        port: core.host.port,
        username: core.host.username.clone(),
        title: core.host.name.clone(),
        status: SessionStatus::Closed,
        encoding: core.spec.as_str().to_owned(),
        term: "xterm-256color".to_owned(),
        cols: 80,
        rows: 24,
        output_buffer_bytes: 0,
        output_start_offset: 0,
        output_end_offset: 0,
        output_buffered_bytes: 0,
        output_dropped_bytes: 0,
        output_seq: 0,
        reconnect_attempts: 0,
        created_at: now,
        updated_at: now,
        connected_at: None,
        disconnected_at: Some(now),
        closed_at: Some(now),
        last_error: None,
        host_key_fingerprint: None,
        credential_ref: core.host.credential_ref.clone(),
    }
}

fn emit_status_event(
    repository: &Arc<dyn OperationRepository>,
    events: &EventBus,
    snapshot: &Session,
    previous: Option<SessionStatus>,
    reason: &str,
) {
    let payload = json!({
        "session": snapshot,
        "previous_status": previous.map(SessionStatus::as_str),
        "reason": reason,
    });
    match repository.append_event(
        topics::SESSION_STATUS,
        Some(snapshot.id.as_str()),
        None,
        payload,
    ) {
        Ok(event) => events.publish(event),
        Err(error) => {
            tracing::warn!(
                session_id = %snapshot.id,
                code = %error.code,
                "failed to persist session status event"
            );
        }
    }
}
