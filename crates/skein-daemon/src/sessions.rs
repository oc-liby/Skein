//! Runtime session manager: remote SSH PTY and daemon-local PTY shells, bounded
//! output replay, event streaming, disconnect detection, and reconnect.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use skein_core::HostRepository;
use skein_core::OperationRepository;
use skein_core::encoding::{
    EncodingSpec, StreamDecoder, decode_bytes, encode_text, safe_prefix_len,
};
use skein_core::ring_buffer::RingBuffer;
use skein_core::ssh::{SshConnection, SshEngine};
use skein_store::{SqliteStore, StoredSession};
use skein_types::{
    ErrorCode, EventEnvelope, EventId, Host, Session, SessionId, SessionKind, SessionList,
    SessionOpenParams, SessionReadParams, SessionReadResult, SessionResizeParams,
    SessionSendParams, SessionSendResult, SessionStatus, SkeinError, SkeinResult,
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
const LOCAL_EXIT_GRACE: Duration = Duration::from_millis(500);
const MAX_LOCAL_SHELL_LEN: usize = 1024;
const MAX_LOCAL_ARGS: usize = 64;
const MAX_LOCAL_ARG_LEN: usize = 4096;
const MAX_LOCAL_CWD_LEN: usize = 4096;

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
        reply: oneshot::Sender<SkeinResult<usize>>,
    },
    Resize {
        cols: u16,
        rows: u16,
        pixel_width: u32,
        pixel_height: u32,
        reply: oneshot::Sender<SkeinResult<()>>,
    },
    OpenChannel {
        reply: oneshot::Sender<SkeinResult<russh::Channel<Msg>>>,
    },
    OpenSftp {
        reply: oneshot::Sender<SkeinResult<russh::Channel<Msg>>>,
    },
    Close {
        reply: oneshot::Sender<SkeinResult<Session>>,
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

    pub async fn open(&self, params: SessionOpenParams) -> SkeinResult<Session> {
        self.open_internal(params, None).await
    }

    async fn open_internal(
        &self,
        params: SessionOpenParams,
        restored: Option<StoredSession>,
    ) -> SkeinResult<Session> {
        if self.closing.load(Ordering::Acquire) {
            return Err(SkeinError::unavailable(
                "daemon is shutting down and cannot open new sessions",
            ));
        }
        if restored.is_none() && params.kind == SessionKind::Local {
            return self.open_local(params).await;
        }
        let OpenContext::Ssh { host, encoding } = self.open_context(&params)? else {
            return Err(SkeinError::internal(
                "local shell sessions cannot be restored from SSH checkpoints",
            ));
        };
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
                kind: SessionKind::Ssh,
                host_id: Some(host.id.clone()),
                host_name: host.name.clone(),
                hostname: host.hostname.clone(),
                port: host.port,
                username: host.username.clone(),
                shell: None,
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
                        kind: SessionKind::Ssh,
                        host_id: Some(host.id.clone()),
                        host_name: host.name.clone(),
                        hostname: host.hostname.clone(),
                        port: host.port,
                        username: host.username.clone(),
                        shell: None,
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
            kind: SessionKind::Ssh,
            host_id: Some(host.id.clone()),
            host_name: host.name.clone(),
            hostname: host.hostname.clone(),
            port: host.port,
            username: host.username.clone(),
            shell: None,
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
            host: *host,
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

    async fn open_local(&self, params: SessionOpenParams) -> SkeinResult<Session> {
        validate_open_params(&params)?;
        let context = local_context(&params)?;
        let id = SessionId::new();
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: params.rows,
                cols: params.cols,
                pixel_width: pty_dimension(params.pixel_width),
                pixel_height: pty_dimension(params.pixel_height),
            })
            .map_err(|error| {
                SkeinError::unavailable(format!("failed to allocate local PTY: {error}"))
            })?;
        let mut command = CommandBuilder::new(&context.shell);
        command.args(&context.args);
        command.env("TERM", &params.term);
        if let Some(cwd) = &context.cwd {
            command.cwd(cwd);
        }
        let mut child = pair.slave.spawn_command(command).map_err(|error| {
            SkeinError::unavailable(format!(
                "failed to start local shell {}: {error}",
                context.shell
            ))
        })?;
        drop(pair.slave);
        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                return Err(SkeinError::unavailable(format!(
                    "failed to read local PTY: {error}"
                )));
            }
        };
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(error) => {
                let _ = child.kill();
                return Err(SkeinError::unavailable(format!(
                    "failed to write local PTY: {error}"
                )));
            }
        };
        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(64);
        let reader_id = id.clone();
        let reader_thread = std::thread::Builder::new()
            .name(format!("skein-local-pty-{reader_id}"))
            .spawn(move || read_local_pty(reader, output_tx));
        if let Err(error) = reader_thread {
            let _ = child.kill();
            return Err(SkeinError::unavailable(format!(
                "failed to start local PTY reader: {error}"
            )));
        }

        let connected_at = Utc::now();
        let snapshot = local_session_snapshot(
            id.clone(),
            &params,
            &context,
            SessionStatus::Connected,
            connected_at,
        );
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
        if let Err(error) = self.insert_managed(id.clone(), managed) {
            let _ = child.kill();
            return Err(error);
        }

        let core = LocalActorCore {
            id: id.clone(),
            spec: context.encoding,
            snapshot: snapshot.clone(),
            ring,
            events: self.events.clone(),
            repository: self.repository.clone(),
            output_seq: 0,
            decoder: StreamDecoder::new(context.encoding),
            pending_output: Vec::new(),
            pending_offset: 0,
            pending_gap: 0,
        };
        let master = pair.master;
        tokio::spawn(async move {
            run_local_actor(core, command_rx, output_rx, child, master, writer).await;
        });

        let snapshot = read_snapshot(&snapshot)?;
        emit_status_event(&self.repository, &self.events, &snapshot, None, "opened");
        Ok(snapshot)
    }

    pub async fn restore_checkpoints(&self, checkpoints: Vec<StoredSession>) {
        for checkpoint in checkpoints {
            if self.closing.load(Ordering::Acquire) {
                break;
            }
            let params = SessionOpenParams {
                kind: SessionKind::Ssh,
                host_id: Some(checkpoint.host_id.clone()),
                shell: None,
                args: Vec::new(),
                cwd: None,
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
                    host_id = %checkpoint.host_id,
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

    pub fn preview_open(&self, params: SessionOpenParams) -> SkeinResult<Session> {
        let now = Utc::now();
        match self.open_context(&params)? {
            OpenContext::Ssh { host, encoding } => Ok(Session {
                id: SessionId::new(),
                kind: SessionKind::Ssh,
                host_id: Some(host.id),
                host_name: host.name.clone(),
                hostname: host.hostname,
                port: host.port,
                username: host.username,
                shell: None,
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
            }),
            OpenContext::Local(context) => Ok(local_session_snapshot(
                SessionId::new(),
                &params,
                &context,
                SessionStatus::Created,
                now,
            )),
        }
    }

    pub fn preview_send(&self, params: &SessionSendParams) -> SkeinResult<SessionSendResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
                "session {} is {} and cannot accept input",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let bytes = encode_text(spec, &params.data)?;
        if bytes.len() > MAX_SESSION_INPUT_BYTES {
            return Err(SkeinError::validation(format!(
                "encoded input must not exceed {MAX_SESSION_INPUT_BYTES} bytes"
            )));
        }
        Ok(SessionSendResult {
            session_id: params.id.clone(),
            bytes: bytes.len(),
            sent: false,
        })
    }

    pub fn preview_resize(&self, params: &SessionResizeParams) -> SkeinResult<Session> {
        validate_terminal_size(params.cols, params.rows)?;
        if params.pixel_width > 100_000 || params.pixel_height > 100_000 {
            return Err(SkeinError::validation(
                "pixel dimensions must not exceed 100000",
            ));
        }
        let mut snapshot = self.get(&params.id)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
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

    fn open_context(&self, params: &SessionOpenParams) -> SkeinResult<OpenContext> {
        validate_open_params(params)?;
        match params.kind {
            SessionKind::Ssh => {
                let host_id = params
                    .host_id
                    .as_ref()
                    .ok_or_else(|| SkeinError::validation("SSH sessions require host_id"))?;
                let host = self.hosts.get_host(host_id)?;
                let encoding = match &params.encoding {
                    Some(raw) => EncodingSpec::parse(raw)?,
                    None => EncodingSpec::parse(&host.encoding)?,
                };
                Ok(OpenContext::Ssh {
                    host: Box::new(host),
                    encoding,
                })
            }
            SessionKind::Local => Ok(OpenContext::Local(local_context(params)?)),
        }
    }

    pub fn list(&self) -> SkeinResult<SessionList> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| SkeinError::internal("session registry lock poisoned"))?;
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

    pub fn get(&self, id: &SessionId) -> SkeinResult<Session> {
        let managed = self.managed(id)?;
        read_snapshot(&managed.snapshot)
    }

    pub fn read(&self, params: SessionReadParams) -> SkeinResult<SessionReadResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let max_bytes = params.max_bytes.unwrap_or(DEFAULT_SESSION_READ_BYTES);
        if max_bytes == 0 || max_bytes > MAX_SESSION_READ_BYTES {
            return Err(SkeinError::validation(format!(
                "max_bytes must be between 1 and {MAX_SESSION_READ_BYTES}"
            )));
        }
        let read = {
            let ring = managed
                .ring
                .lock()
                .map_err(|_| SkeinError::internal("session ring buffer lock poisoned"))?;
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
            .map_err(|_| SkeinError::internal("session snapshot lock poisoned"))?;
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

    pub async fn send(&self, params: SessionSendParams) -> SkeinResult<SessionSendResult> {
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
                "session {} is {} and cannot accept input",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        let spec = EncodingSpec::parse(&snapshot.encoding)?;
        let bytes = encode_text(spec, &params.data)?;
        if bytes.len() > MAX_SESSION_INPUT_BYTES {
            return Err(SkeinError::validation(format!(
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
                SkeinError::new(ErrorCode::Timeout, "timed out sending session input")
                    .with_retryable(true)
            })?
            .map_err(|_| SkeinError::unavailable("session actor stopped"))??;
        Ok(SessionSendResult {
            session_id: params.id,
            bytes: result.max(byte_count),
            sent: true,
        })
    }

    pub async fn resize(&self, params: SessionResizeParams) -> SkeinResult<Session> {
        validate_terminal_size(params.cols, params.rows)?;
        if params.pixel_width > 100_000 || params.pixel_height > 100_000 {
            return Err(SkeinError::validation(
                "pixel dimensions must not exceed 100000",
            ));
        }
        let managed = self.managed(&params.id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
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
                SkeinError::new(ErrorCode::Timeout, "timed out resizing session")
                    .with_retryable(true)
            })?
            .map_err(|_| SkeinError::unavailable("session actor stopped"))??;
        read_snapshot(&managed.snapshot)
    }

    pub async fn close(&self, id: &SessionId) -> SkeinResult<Session> {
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
                        Err(_) => Err(SkeinError::new(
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

    pub async fn open_channel(&self, id: &SessionId) -> SkeinResult<russh::Channel<Msg>> {
        let managed = self.managed(id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
                "session {} is {} and cannot open a channel",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        if snapshot.kind == SessionKind::Local {
            return Err(local_channel_unsupported());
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
                SkeinError::new(ErrorCode::Timeout, "timed out opening session channel")
                    .with_retryable(true)
            })?
            .map_err(|_| SkeinError::unavailable("session actor stopped"))?
    }

    pub async fn open_sftp_channel(&self, id: &SessionId) -> SkeinResult<russh::Channel<Msg>> {
        let managed = self.managed(id)?;
        let snapshot = read_snapshot(&managed.snapshot)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SkeinError::unavailable(format!(
                "session {} is {} and cannot open an SFTP channel",
                snapshot.id,
                snapshot.status.as_str()
            )));
        }
        if snapshot.kind == SessionKind::Local {
            return Err(local_channel_unsupported());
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
                SkeinError::new(ErrorCode::Timeout, "timed out opening SFTP channel")
                    .with_retryable(true)
            })?
            .map_err(|_| SkeinError::unavailable("session actor stopped"))?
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

    fn insert_managed(&self, id: SessionId, managed: Arc<ManagedSession>) -> SkeinResult<()> {
        self.sessions
            .write()
            .map_err(|_| SkeinError::internal("session registry lock poisoned"))?
            .insert(id, managed);
        Ok(())
    }

    fn remove_managed(&self, id: &SessionId) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.remove(id);
        }
    }

    fn managed(&self, id: &SessionId) -> SkeinResult<Arc<ManagedSession>> {
        self.sessions
            .read()
            .map_err(|_| SkeinError::internal("session registry lock poisoned"))?
            .get(id)
            .cloned()
            .ok_or_else(|| SkeinError::new(ErrorCode::NotFound, format!("session {id} not found")))
    }
}

async fn send_command(
    sender: Option<&mpsc::Sender<SessionCommand>>,
    command: SessionCommand,
) -> SkeinResult<()> {
    let Some(sender) = sender else {
        return Err(SkeinError::unavailable(
            "session actor is no longer running",
        ));
    };
    tokio::time::timeout(COMMAND_TIMEOUT, sender.send(command))
        .await
        .map_err(|_| {
            SkeinError::new(ErrorCode::Timeout, "session command queue is full")
                .with_retryable(true)
        })?
        .map_err(|_| SkeinError::unavailable("session actor has stopped"))
}

fn mark_closed_snapshot(snapshot: &RwLock<Session>, reason: &str) -> SkeinResult<Session> {
    let mut guard = snapshot
        .write()
        .map_err(|_| SkeinError::internal("session snapshot lock poisoned"))?;
    if guard.status != SessionStatus::Closed {
        let now = Utc::now();
        guard.status = SessionStatus::Closed;
        guard.closed_at.get_or_insert(now);
        guard.disconnected_at.get_or_insert(now);
        guard.updated_at = now;
        if guard.last_error.is_none() && reason == "actor_stopped" {
            guard.last_error = Some("session actor stopped".to_owned());
        }
    }
    Ok(guard.clone())
}

fn validate_terminal_size(cols: u16, rows: u16) -> SkeinResult<()> {
    if !(MIN_SESSION_COLS..=MAX_SESSION_COLS).contains(&cols)
        || !(MIN_SESSION_ROWS..=MAX_SESSION_ROWS).contains(&rows)
    {
        return Err(SkeinError::validation(format!(
            "cols and rows must be between {} and {}",
            MIN_SESSION_COLS, MAX_SESSION_COLS
        )));
    }
    Ok(())
}

fn read_snapshot(snapshot: &RwLock<Session>) -> SkeinResult<Session> {
    snapshot
        .read()
        .map(|guard| guard.clone())
        .map_err(|_| SkeinError::internal("session snapshot lock poisoned"))
}

enum OpenContext {
    Ssh {
        host: Box<Host>,
        encoding: EncodingSpec,
    },
    Local(LocalContext),
}

#[derive(Debug)]
struct LocalContext {
    shell: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    encoding: EncodingSpec,
    username: String,
}

fn validate_open_params(params: &SessionOpenParams) -> SkeinResult<()> {
    if params.kind == SessionKind::Ssh
        && (params.shell.is_some() || !params.args.is_empty() || params.cwd.is_some())
    {
        return Err(SkeinError::validation(
            "shell, args, and cwd are only supported for local sessions",
        ));
    }
    validate_terminal_size(params.cols, params.rows)?;
    if params.term.is_empty() || params.term.len() > 64 || params.term.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(
            "term must be 1-64 printable characters",
        ));
    }
    if !(MIN_SESSION_OUTPUT_BUFFER_BYTES..=MAX_SESSION_OUTPUT_BUFFER_BYTES)
        .contains(&params.output_buffer_bytes)
    {
        return Err(SkeinError::validation(format!(
            "output_buffer_bytes must be between {MIN_SESSION_OUTPUT_BUFFER_BYTES} and {MAX_SESSION_OUTPUT_BUFFER_BYTES}"
        )));
    }
    Ok(())
}

fn local_context(params: &SessionOpenParams) -> SkeinResult<LocalContext> {
    if params.host_id.is_some() {
        return Err(SkeinError::validation(
            "local sessions must not specify host_id",
        ));
    }
    if params.args.len() > MAX_LOCAL_ARGS {
        return Err(SkeinError::validation(format!(
            "local shell accepts at most {MAX_LOCAL_ARGS} arguments"
        )));
    }
    for (index, arg) in params.args.iter().enumerate() {
        if arg.len() > MAX_LOCAL_ARG_LEN {
            return Err(SkeinError::validation(format!(
                "local shell argument {} exceeds {MAX_LOCAL_ARG_LEN} bytes",
                index + 1
            )));
        }
        if arg.contains('\0') {
            return Err(SkeinError::validation(format!(
                "local shell argument {} must not contain NUL",
                index + 1
            )));
        }
    }
    let (shell, mut args) = match &params.shell {
        Some(shell) => {
            validate_local_shell(shell)?;
            (shell.clone(), Vec::new())
        }
        None => local_default_shell(),
    };
    args.extend(params.args.iter().cloned());
    let cwd = match &params.cwd {
        Some(raw) => {
            if raw.trim().is_empty()
                || raw.len() > MAX_LOCAL_CWD_LEN
                || raw.chars().any(char::is_control)
            {
                return Err(SkeinError::validation(format!(
                    "cwd must be 1-{MAX_LOCAL_CWD_LEN} printable characters"
                )));
            }
            let path = PathBuf::from(raw);
            let metadata = std::fs::metadata(&path).map_err(|error| {
                SkeinError::validation(format!("cwd {} is not accessible: {error}", path.display()))
            })?;
            if !metadata.is_dir() {
                return Err(SkeinError::validation(format!(
                    "cwd {} must be a directory",
                    path.display()
                )));
            }
            Some(path)
        }
        None => None,
    };
    let encoding = match &params.encoding {
        Some(raw) => EncodingSpec::parse(raw)?,
        None => EncodingSpec::Utf8,
    };
    Ok(LocalContext {
        shell,
        args,
        cwd,
        encoding,
        username: local_username(),
    })
}

fn validate_local_shell(shell: &str) -> SkeinResult<()> {
    if shell.trim().is_empty()
        || shell.len() > MAX_LOCAL_SHELL_LEN
        || shell.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(format!(
            "shell must be 1-{MAX_LOCAL_SHELL_LEN} printable characters"
        )));
    }
    Ok(())
}

fn local_default_shell() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        ("powershell.exe".to_owned(), vec!["-NoLogo".to_owned()])
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|value| validate_local_shell(value).is_ok())
            .unwrap_or_else(|| "/bin/sh".to_owned());
        (shell, Vec::new())
    }
}

fn local_username() -> String {
    #[cfg(windows)]
    let candidates = ["USERNAME", "USER"];
    #[cfg(not(windows))]
    let candidates = ["USER", "LOGNAME"];
    candidates
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "local".to_owned())
}

fn local_session_snapshot(
    id: SessionId,
    params: &SessionOpenParams,
    context: &LocalContext,
    status: SessionStatus,
    now: DateTime<Utc>,
) -> Session {
    Session {
        id,
        kind: SessionKind::Local,
        host_id: None,
        host_name: "Local shell".to_owned(),
        hostname: "localhost".to_owned(),
        port: 0,
        username: context.username.clone(),
        shell: Some(context.shell.clone()),
        title: "Local shell".to_owned(),
        status,
        encoding: context.encoding.as_str().to_owned(),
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
        created_at: now,
        updated_at: now,
        connected_at: (status == SessionStatus::Connected).then_some(now),
        disconnected_at: None,
        closed_at: None,
        last_error: None,
        host_key_fingerprint: None,
        credential_ref: None,
    }
}

fn pty_dimension(value: u32) -> u16 {
    value.min(u32::from(u16::MAX)) as u16
}

fn local_channel_unsupported() -> SkeinError {
    SkeinError::invalid_request("local shell sessions do not support SSH channels or SFTP")
}

fn read_local_pty(mut reader: Box<dyn Read + Send>, output: mpsc::Sender<Vec<u8>>) {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if output.blocking_send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

struct OutputFilter {
    #[cfg(windows)]
    tail: Vec<u8>,
}

impl OutputFilter {
    fn new() -> Self {
        Self {
            #[cfg(windows)]
            tail: Vec::new(),
        }
    }

    #[cfg(windows)]
    fn process(&mut self, data: &[u8]) -> (Vec<u8>, usize) {
        const NEEDLE: &[u8] = b"\x1b[6n";
        let mut combined = std::mem::take(&mut self.tail);
        combined.extend_from_slice(data);
        let mut clean = Vec::with_capacity(combined.len());
        let mut cursor = 0;
        let mut replies = 0;
        while let Some(relative) = combined[cursor..]
            .windows(NEEDLE.len())
            .position(|window| window == NEEDLE)
        {
            let start = cursor + relative;
            clean.extend_from_slice(&combined[cursor..start]);
            cursor = start + NEEDLE.len();
            replies += 1;
        }
        let remainder = &combined[cursor..];
        let mut held = 0;
        for length in (1..NEEDLE.len()).rev() {
            if remainder.ends_with(&NEEDLE[..length]) {
                held = length;
                break;
            }
        }
        clean.extend_from_slice(&remainder[..remainder.len() - held]);
        if held > 0 {
            self.tail = remainder[remainder.len() - held..].to_vec();
        }
        (clean, replies)
    }

    #[cfg(not(windows))]
    fn process(&mut self, data: &[u8]) -> (Vec<u8>, usize) {
        (data.to_vec(), 0)
    }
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
    fn snapshot(&self) -> SkeinResult<Session> {
        read_snapshot(&self.snapshot)
    }

    fn update_snapshot(&self, update: impl FnOnce(&mut Session)) -> SkeinResult<Session> {
        let mut guard = self
            .snapshot
            .write()
            .map_err(|_| SkeinError::internal("session snapshot lock poisoned"))?;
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

    fn set_reconnecting(&mut self, reason: &str) -> SkeinResult<Session> {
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

    fn set_connected(&mut self, attempt: u32) -> SkeinResult<Session> {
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
    ) -> SkeinResult<Session> {
        let snapshot = self.update_snapshot(|session| {
            session.reconnect_attempts = attempt;
            if let Some(error) = last_error {
                session.last_error = Some(error);
            }
        })?;
        self.emit_status(&snapshot, SessionStatus::Reconnecting, "reconnect_attempt");
        Ok(snapshot)
    }

    fn mark_closed(&mut self, reason: &str) -> SkeinResult<Session> {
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

    fn mark_failed(&mut self, reason: &str) -> SkeinResult<Session> {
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
    ) -> SkeinResult<Session> {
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

    fn sync_stats(&self, stats: skein_core::ring_buffer::RingStats) {
        if let Ok(mut snapshot) = self.snapshot.write() {
            snapshot.output_start_offset = stats.oldest_offset;
            snapshot.output_end_offset = stats.latest_offset;
            snapshot.output_buffered_bytes = stats.buffered_bytes as u64;
            snapshot.output_dropped_bytes = stats.dropped_bytes;
        }
    }
}

struct LocalActorCore {
    id: SessionId,
    spec: EncodingSpec,
    snapshot: Arc<RwLock<Session>>,
    ring: Arc<Mutex<RingBuffer>>,
    events: EventBus,
    repository: Arc<dyn OperationRepository>,
    output_seq: u64,
    decoder: StreamDecoder,
    pending_output: Vec<u8>,
    pending_offset: u64,
    pending_gap: u64,
}

impl LocalActorCore {
    fn snapshot(&self) -> SkeinResult<Session> {
        read_snapshot(&self.snapshot)
    }

    fn update_snapshot(&self, update: impl FnOnce(&mut Session)) -> SkeinResult<Session> {
        let mut guard = self
            .snapshot
            .write()
            .map_err(|_| SkeinError::internal("session snapshot lock poisoned"))?;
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

    fn mark_closed(&mut self, reason: &str) -> SkeinResult<Session> {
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

    fn mark_failed(&mut self, reason: &str) -> SkeinResult<Session> {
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
        _pixel_width: u32,
        _pixel_height: u32,
    ) -> SkeinResult<Session> {
        let snapshot = self.update_snapshot(|session| {
            session.cols = cols;
            session.rows = rows;
        })?;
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

    fn sync_stats(&self, stats: skein_core::ring_buffer::RingStats) {
        if let Ok(mut snapshot) = self.snapshot.write() {
            snapshot.output_start_offset = stats.oldest_offset;
            snapshot.output_end_offset = stats.latest_offset;
            snapshot.output_buffered_bytes = stats.buffered_bytes as u64;
            snapshot.output_dropped_bytes = stats.dropped_bytes;
        }
    }
}

async fn run_local_actor(
    mut core: LocalActorCore,
    mut commands: mpsc::Receiver<SessionCommand>,
    mut output_rx: mpsc::Receiver<Vec<u8>>,
    mut child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    mut writer: Box<dyn Write + Send>,
) {
    let mut flush_tick = tokio::time::interval(OUTPUT_FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut output_open = true;
    let mut output_filter = OutputFilter::new();
    let mut exit_deadline: Option<Instant> = None;
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                match command {
                    None => {
                        let _ = child.kill();
                        core.flush_pending(true, usize::MAX);
                        let _ = core.mark_closed("daemon_closed");
                        break;
                    }
                    Some(SessionCommand::Send { bytes, reply }) => {
                        let byte_count = bytes.len();
                        let result = writer
                            .write_all(&bytes)
                            .and_then(|()| writer.flush())
                            .map(|()| byte_count)
                            .map_err(|error| {
                                SkeinError::unavailable(format!("cannot send terminal input: {error}"))
                            });
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::Resize { cols, rows, pixel_width, pixel_height, reply }) => {
                        let result = master
                            .resize(PtySize {
                                rows,
                                cols,
                                pixel_width: pty_dimension(pixel_width),
                                pixel_height: pty_dimension(pixel_height),
                            })
                            .map_err(|error| SkeinError::unavailable(format!("cannot resize PTY: {error}")));
                        if result.is_ok() {
                            let _ = core.update_resize(cols, rows, pixel_width, pixel_height);
                        }
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::OpenChannel { reply }) => {
                        let _ = reply.send(Err(local_channel_unsupported()));
                    }
                    Some(SessionCommand::OpenSftp { reply }) => {
                        let _ = reply.send(Err(local_channel_unsupported()));
                    }
                    Some(SessionCommand::Close { reply }) => {
                        let _ = child.kill();
                        core.flush_pending(true, usize::MAX);
                        let _ = reply.send(core.mark_closed("user_closed"));
                        break;
                    }
                }
            }
            data = output_rx.recv(), if output_open => {
                match data {
                    Some(bytes) => {
                        let (clean, replies) = output_filter.process(&bytes);
                        for _ in 0..replies {
                            if let Err(error) = writer
                                .write_all(b"\x1b[1;1R")
                                .and_then(|()| writer.flush())
                            {
                                tracing::warn!(
                                    session_id = %core.id,
                                    %error,
                                    "failed to answer local PTY cursor query"
                                );
                                break;
                            }
                        }
                        core.record_output(&clean);
                    }
                    None => {
                        output_open = false;
                        if exit_deadline.is_some() {
                            core.flush_pending(true, usize::MAX);
                            let _ = core.mark_closed("shell_exit");
                            break;
                        }
                    }
                }
            }
            _ = flush_tick.tick() => {
                if exit_deadline.is_none() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            tracing::info!(
                                session_id = %core.id,
                                exit_code = status.exit_code(),
                                signal = ?status.signal(),
                                "local shell exited"
                            );
                            if !output_open {
                                core.flush_pending(true, usize::MAX);
                                let _ = core.mark_closed("shell_exit");
                                break;
                            }
                            exit_deadline = Some(Instant::now() + LOCAL_EXIT_GRACE);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = child.kill();
                            core.flush_pending(true, usize::MAX);
                            let _ = core.mark_failed(&format!(
                                "failed to monitor local shell: {error}"
                            ));
                            break;
                        }
                    }
                } else if exit_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    core.flush_pending(true, usize::MAX);
                    let _ = core.mark_closed("shell_exit");
                    break;
                }
                if !core.pending_output.is_empty() {
                    core.flush_pending(false, MAX_OUTPUT_EVENTS_PER_FLUSH);
                }
            }
        }
    }
    let _ = child.kill();
    drop(writer);
    drop(master);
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
                            .map_err(|error| SkeinError::unavailable(format!("cannot send terminal input: {error}")));
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::Resize { cols, rows, pixel_width, pixel_height, reply }) => {
                        let result = write_half
                            .window_change(u32::from(cols), u32::from(rows), pixel_width, pixel_height)
                            .await
                            .map_err(|error| SkeinError::unavailable(format!("cannot resize PTY: {error}")));
                        if result.is_ok() {
                            let _ = core.update_resize(cols, rows, pixel_width, pixel_height);
                        }
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::OpenChannel { reply }) => {
                        let result = match core.connection.as_ref() {
                            Some(connection) => connection.open_channel().await,
                            None => Err(SkeinError::unavailable("session has no live SSH connection")),
                        };
                        let _ = reply.send(result);
                    }
                    Some(SessionCommand::OpenSftp { reply }) => {
                        let result = match core.connection.as_ref() {
                            Some(connection) => connection.open_sftp_channel().await,
                            None => Err(SkeinError::unavailable("session has no live SSH connection")),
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
    Closed(oneshot::Sender<SkeinResult<Session>>),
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
                Ok::<_, SkeinError>((connection, channel))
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

fn session_unavailable(status: &str) -> SkeinError {
    SkeinError::unavailable(format!("session is {status}")).with_retryable(true)
}

fn placeholder_closed(core: &ActorCore) -> Session {
    let now = Utc::now();
    Session {
        id: core.id.clone(),
        kind: SessionKind::Ssh,
        host_id: Some(core.host.id.clone()),
        host_name: core.host.name.clone(),
        hostname: core.host.hostname.clone(),
        port: core.host.port,
        username: core.host.username.clone(),
        shell: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local_params() -> SessionOpenParams {
        serde_json::from_value(json!({ "kind": "local" })).unwrap()
    }

    #[test]
    fn local_context_resolves_defaults_and_preserves_explicit_values() {
        let default = local_context(&local_params()).unwrap();
        #[cfg(windows)]
        {
            assert_eq!(default.shell, "powershell.exe");
            assert_eq!(default.args, vec!["-NoLogo"]);
        }
        #[cfg(not(windows))]
        {
            assert!(!default.shell.is_empty());
            assert!(default.args.is_empty());
        }
        assert_eq!(default.encoding, EncodingSpec::Utf8);
        assert!(default.cwd.is_none());

        let dir = tempfile::tempdir().unwrap();
        let mut params = local_params();
        params.shell = Some("custom-shell".to_owned());
        params.args = vec!["-x".to_owned()];
        params.cwd = Some(dir.path().to_string_lossy().into_owned());
        let context = local_context(&params).unwrap();
        assert_eq!(context.shell, "custom-shell");
        assert_eq!(context.args, vec!["-x"]);
        assert_eq!(context.cwd.as_deref(), Some(dir.path()));
    }

    #[test]
    fn local_context_rejects_invalid_host_shell_args_cwd_and_encoding() {
        let mut params = local_params();
        params.host_id = Some(skein_types::HostId::new());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.shell = Some("  ".to_owned());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.shell = Some("bad\nshell".to_owned());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.args = vec!["x".to_owned(); MAX_LOCAL_ARGS + 1];
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.args = vec!["bad\0arg".to_owned()];
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.cwd = Some("skein-path-that-does-not-exist".to_owned());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        std::fs::write(&file, "not a directory").unwrap();
        let mut params = local_params();
        params.cwd = Some(file.to_string_lossy().into_owned());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut params = local_params();
        params.encoding = Some("no-such-encoding".to_owned());
        assert_eq!(
            local_context(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn open_params_reject_ssh_local_only_fields_and_invalid_common_values() {
        let base: SessionOpenParams = serde_json::from_value(json!({
            "host_id": "host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70"
        }))
        .unwrap();
        assert!(validate_open_params(&base).is_ok());

        let mut with_shell = base.clone();
        with_shell.shell = Some("bash".to_owned());
        assert_eq!(
            validate_open_params(&with_shell).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut with_cwd = base.clone();
        with_cwd.cwd = Some("/tmp".to_owned());
        assert_eq!(
            validate_open_params(&with_cwd).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut with_args = base;
        with_args.args = vec!["-l".to_owned()];
        assert_eq!(
            validate_open_params(&with_args).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut bad_term = local_params();
        bad_term.term = "bad\nterm".to_owned();
        assert_eq!(
            validate_open_params(&bad_term).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut bad_size = local_params();
        bad_size.cols = 0;
        assert_eq!(
            validate_open_params(&bad_size).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut bad_buffer = local_params();
        bad_buffer.output_buffer_bytes = MIN_SESSION_OUTPUT_BUFFER_BYTES - 1;
        assert_eq!(
            validate_open_params(&bad_buffer).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }
}
