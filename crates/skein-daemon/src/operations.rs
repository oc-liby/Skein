//! Asynchronous operation lifecycle: persistence, cancellation, and waiting.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use russh::{Channel, client::Msg};
use serde::Serialize;
use serde_json::{Value, json};
use skein_core::encoding::EncodingSpec;
use skein_core::settings::{keys as setting_keys, value_as_str, value_as_u64};
use skein_core::ssh::{ExecLimits, SshConnection, SshEngine, execute_channel};
use skein_core::{
    HostRepository, OperationRepository, SettingsRepository,
    sftp::{
        SftpTransferOptions, sftp_get, sftp_list, sftp_mkdir, sftp_put, validate_remote_path,
        validate_transfer_paths,
    },
};
use skein_types::{
    ErrorCode, EventEnvelope, EventId, ExecResult, ExecStartParams, Host, HostId,
    NetworkConnectParams, NetworkServer, NetworkServerDeployParams, NetworkServerDeployResult,
    NetworkServerId, NodeDeployParams, NodeDeployResult, Operation, OperationId, OperationList,
    OperationListQuery, OperationStatus, RequestId, SessionId, SessionKind, SessionStatus,
    SftpGetParams, SftpListParams, SftpListPreview, SftpListResult, SftpMkdirParams,
    SftpMkdirResult, SftpProgress, SftpPutParams, SftpTransferPreview, SftpTransferResult,
    SkeinError, SkeinResult, TransferDirection, TransferVerifyMode,
    events::topics,
    operations::kinds,
    version::{
        DEFAULT_SFTP_LIST_LIMIT, DEFAULT_SFTP_LIST_TIMEOUT_MS, DEFAULT_TRANSFER_CHUNK_BYTES,
        DEFAULT_TRANSFER_MAX_BYTES, MAX_EXEC_COMMAND_BYTES, MAX_EXEC_MAX_OUTPUT_BYTES,
        MAX_EXEC_TIMEOUT_MS, MAX_SFTP_LIST_LIMIT, MAX_SFTP_LIST_TIMEOUT_MS, MAX_WAIT_TIMEOUT_MS,
        MIN_EXEC_MAX_OUTPUT_BYTES, MIN_SFTP_LIST_TIMEOUT_MS,
    },
};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use crate::events::EventBus;
use crate::network::NetworkManager;
use crate::sessions::SessionManager;

#[derive(Debug, Clone)]
struct ProbeTarget {
    host_id: String,
    hostname: String,
    port: u16,
    timeout_ms: u32,
}

impl ProbeTarget {
    fn label(&self) -> String {
        format!("{}:{}", self.hostname, self.port)
    }
}

enum ProbeSignal {
    Cancelled,
    Completed(std::io::Result<TcpStream>),
}

pub struct OperationManager {
    repository: Arc<dyn OperationRepository>,
    events: EventBus,
    running: Mutex<HashMap<OperationId, oneshot::Sender<()>>>,
    exec: Option<ExecRuntime>,
    transfer: Option<TransferRuntime>,
}

struct ExecRuntime {
    hosts: Arc<dyn HostRepository>,
    sessions: Arc<SessionManager>,
    engine: Arc<SshEngine>,
}

struct TransferRuntime {
    hosts: Arc<dyn HostRepository>,
    sessions: Arc<SessionManager>,
    engine: Arc<SshEngine>,
    settings: Arc<dyn SettingsRepository>,
}

#[derive(Debug, Clone)]
enum TransferTarget {
    Host(Box<Host>),
    Session(SessionId),
}

#[derive(Debug, Clone)]
struct ResolvedTransfer {
    direction: TransferDirection,
    target: TransferTarget,
    resource_id: String,
    local_path: String,
    remote_path: String,
    options: SftpTransferOptions,
    local_size_bytes: Option<u64>,
}

struct ExecRequest {
    target: ExecTarget,
    command: String,
    timeout: Option<Duration>,
    max_output_bytes: usize,
    encoding: EncodingSpec,
}

enum ExecTarget {
    Host(Box<Host>),
    Session(SessionId),
}

enum AcquiredExec {
    Host {
        channel: Channel<Msg>,
        connection: SshConnection,
    },
    Session {
        channel: Channel<Msg>,
    },
}

enum ExecInterrupt {
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecPreview {
    pub host_id: Option<HostId>,
    pub session_id: Option<SessionId>,
    pub command_bytes: usize,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: u32,
    pub encoding: String,
}

impl OperationManager {
    pub fn new(repository: Arc<dyn OperationRepository>, events: EventBus) -> Self {
        Self {
            repository,
            events,
            running: Mutex::new(HashMap::new()),
            exec: None,
            transfer: None,
        }
    }

    pub fn with_exec(
        mut self,
        hosts: Arc<dyn HostRepository>,
        sessions: Arc<SessionManager>,
        engine: Arc<SshEngine>,
    ) -> Self {
        self.exec = Some(ExecRuntime {
            hosts,
            sessions,
            engine,
        });
        self
    }

    pub fn with_transfer(
        mut self,
        hosts: Arc<dyn HostRepository>,
        sessions: Arc<SessionManager>,
        engine: Arc<SshEngine>,
        settings: Arc<dyn SettingsRepository>,
    ) -> Self {
        self.transfer = Some(TransferRuntime {
            hosts,
            sessions,
            engine,
            settings,
        });
        self
    }

    pub fn running_count(&self) -> usize {
        self.running.lock().map(|guard| guard.len()).unwrap_or(0)
    }

    pub fn get(&self, id: &OperationId) -> SkeinResult<Operation> {
        self.repository.get_operation(id)
    }

    pub fn list(&self, query: OperationListQuery) -> SkeinResult<OperationList> {
        query.validate()?;
        self.repository.list_operations(&query)
    }

    /// Starts an asynchronous TCP reachability probe. The operation succeeds
    /// when the probe itself completes (even if the host is unreachable);
    /// `result.reachable` carries the outcome.
    pub fn start_test_connection(
        self: &Arc<Self>,
        host: &Host,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let use_ssh_probe = host.proxy_url.is_some() || !host.jump_host_ids.is_empty();
        let ssh_engine = if use_ssh_probe {
            Some(
                self.exec
                    .as_ref()
                    .ok_or_else(|| {
                        SkeinError::internal("SSH engine is required to test proxy or jump hosts")
                    })?
                    .engine
                    .clone(),
            )
        } else {
            None
        };
        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kinds::HOST_TEST_CONNECTION.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(host.id.to_string()),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;

        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }

        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        if let Some(engine) = ssh_engine {
            let host = host.clone();
            let manager = Arc::clone(self);
            let operation_id = operation.id.clone();
            let spawn_request_id = request_id.clone();
            tokio::spawn(async move {
                manager
                    .execute_ssh_probe(operation_id, spawn_request_id, host, engine, cancel_rx)
                    .await;
            });
            return Ok(operation);
        }

        let target = ProbeTarget {
            host_id: host.id.to_string(),
            hostname: host.hostname.clone(),
            port: host.port,
            timeout_ms: host.connect_timeout_ms,
        };
        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        let spawn_request_id = request_id.clone();
        let hostname = target.hostname.clone();
        let port = target.port;
        let timeout_ms = target.timeout_ms;
        tokio::spawn(async move {
            let probe = async move {
                let timeout = Duration::from_millis(u64::from(timeout_ms));
                match tokio::time::timeout(timeout, TcpStream::connect((hostname.as_str(), port)))
                    .await
                {
                    Ok(result) => result,
                    Err(_) => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "connection timed out",
                    )),
                }
            };
            manager
                .execute_probe(operation_id, spawn_request_id, target, cancel_rx, probe)
                .await;
        });

        Ok(operation)
    }

    pub fn start_exec(
        self: &Arc<Self>,
        params: ExecStartParams,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let runtime = self
            .exec
            .as_ref()
            .ok_or_else(|| SkeinError::internal("exec runtime is not configured"))?;
        validate_exec_params(&params)?;

        let (target, encoding_raw, resource_id) = if let Some(host_id) = &params.host_id {
            let host = runtime.hosts.get_host(host_id)?;
            (
                ExecTarget::Host(Box::new(host.clone())),
                params
                    .encoding
                    .clone()
                    .unwrap_or_else(|| host.encoding.clone()),
                host.id.to_string(),
            )
        } else if let Some(session_id) = &params.session_id {
            let session = runtime.sessions.get(session_id)?;
            if session.kind == SessionKind::Local {
                return Err(SkeinError::invalid_request(
                    "exec --session cannot target a local shell session; local shell sessions do not expose SSH channels",
                ));
            }
            if session.status != SessionStatus::Connected {
                return Err(SkeinError::unavailable(format!(
                    "session {session_id} is {} and cannot run commands",
                    session.status.as_str()
                )));
            }
            (
                ExecTarget::Session(session_id.clone()),
                params
                    .encoding
                    .clone()
                    .unwrap_or_else(|| session.encoding.clone()),
                session.id.to_string(),
            )
        } else {
            return Err(SkeinError::validation(
                "exec requires exactly one of host_id or session_id",
            ));
        };
        let encoding = EncodingSpec::parse(&encoding_raw)?;
        let request = ExecRequest {
            target,
            command: params.command,
            timeout: params.timeout_ms.map(Duration::from_millis),
            max_output_bytes: params.max_output_bytes as usize,
            encoding,
        };

        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kinds::EXEC.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(resource_id),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }
        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        tokio::spawn(async move {
            manager
                .execute_exec(operation_id, request_id, request, cancel_rx)
                .await;
        });
        Ok(operation)
    }

    pub fn preview_exec(&self, params: &ExecStartParams) -> SkeinResult<ExecPreview> {
        validate_exec_params(params)?;
        let runtime = self
            .exec
            .as_ref()
            .ok_or_else(|| SkeinError::internal("exec runtime is not configured"))?;
        let encoding_raw = if let Some(host_id) = &params.host_id {
            let host = runtime.hosts.get_host(host_id)?;
            params
                .encoding
                .clone()
                .unwrap_or_else(|| host.encoding.clone())
        } else if let Some(session_id) = &params.session_id {
            let session = runtime.sessions.get(session_id)?;
            if session.kind == SessionKind::Local {
                return Err(SkeinError::invalid_request(
                    "exec --session cannot target a local shell session; local shell sessions do not expose SSH channels",
                ));
            }
            if session.status != SessionStatus::Connected {
                return Err(SkeinError::unavailable(format!(
                    "session {session_id} is {} and cannot run commands",
                    session.status.as_str()
                )));
            }
            params
                .encoding
                .clone()
                .unwrap_or_else(|| session.encoding.clone())
        } else {
            return Err(SkeinError::validation(
                "exec requires exactly one of host_id or session_id",
            ));
        };
        let encoding = EncodingSpec::parse(&encoding_raw)?;
        Ok(ExecPreview {
            host_id: params.host_id.clone(),
            session_id: params.session_id.clone(),
            command_bytes: params.command.len(),
            timeout_ms: params.timeout_ms,
            max_output_bytes: params.max_output_bytes,
            encoding: encoding.as_str().to_owned(),
        })
    }

    pub fn preview_sftp_put(&self, params: &SftpPutParams) -> SkeinResult<SftpTransferPreview> {
        let resolved = self.resolve_sftp_put(params)?;
        Ok(Self::preview_from_resolved(&resolved))
    }

    pub fn preview_sftp_get(&self, params: &SftpGetParams) -> SkeinResult<SftpTransferPreview> {
        let resolved = self.resolve_sftp_get(params)?;
        Ok(Self::preview_from_resolved(&resolved))
    }

    pub fn preview_sftp_list(&self, params: &SftpListParams) -> SkeinResult<SftpListPreview> {
        let runtime = self
            .transfer
            .as_ref()
            .ok_or_else(|| SkeinError::internal("SFTP transfer runtime is not configured"))?;
        let (path, max_entries, timeout_ms) = resolve_sftp_list_options(params)?;
        let (target, _resource_id) =
            resolve_transfer_target(runtime, params.host_id.as_ref(), params.session_id.as_ref())?;
        let (host_id, session_id) = transfer_target_ids(&target);
        Ok(SftpListPreview {
            host_id,
            session_id,
            path,
            max_entries,
            timeout_ms,
        })
    }

    pub async fn list_sftp(&self, params: SftpListParams) -> SkeinResult<SftpListResult> {
        let runtime = self
            .transfer
            .as_ref()
            .ok_or_else(|| SkeinError::internal("SFTP transfer runtime is not configured"))?;
        let (path, max_entries, timeout_ms) = resolve_sftp_list_options(&params)?;
        let (target, _resource_id) =
            resolve_transfer_target(runtime, params.host_id.as_ref(), params.session_id.as_ref())?;
        let started = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        let acquire = async {
            match &target {
                TransferTarget::Host(host) => {
                    let connection = runtime.engine.connect(host).await?;
                    let channel = connection.open_sftp_channel().await?;
                    Ok::<_, SkeinError>((channel, Some(connection)))
                }
                TransferTarget::Session(id) => {
                    let channel = runtime.sessions.open_sftp_channel(id).await?;
                    Ok((channel, None))
                }
            }
        };
        let remaining = timeout
            .checked_sub(started.elapsed())
            .ok_or_else(|| sftp_list_timeout_error(timeout_ms, &path))?;
        let (channel, connection) = tokio::time::timeout(remaining, acquire)
            .await
            .map_err(|_| sftp_list_timeout_error(timeout_ms, &path))??;
        let remaining = timeout
            .checked_sub(started.elapsed())
            .ok_or_else(|| sftp_list_timeout_error(timeout_ms, &path))?;
        let listing = tokio::time::timeout(remaining, sftp_list(channel, &path, max_entries)).await;
        if let Some(connection) = connection {
            connection.disconnect().await;
        }
        let mut result = listing.map_err(|_| sftp_list_timeout_error(timeout_ms, &path))??;
        let (host_id, session_id) = transfer_target_ids(&target);
        result.host_id = host_id;
        result.session_id = session_id;
        Ok(result)
    }

    pub async fn mkdir_sftp(&self, params: SftpMkdirParams) -> SkeinResult<SftpMkdirResult> {
        let runtime = self
            .transfer
            .as_ref()
            .ok_or_else(|| SkeinError::internal("SFTP transfer runtime is not configured"))?;
        validate_remote_path(&params.path)?;
        let (target, _resource_id) =
            resolve_transfer_target(runtime, params.host_id.as_ref(), params.session_id.as_ref())?;
        let acquire = async {
            match &target {
                TransferTarget::Host(host) => {
                    let connection = runtime.engine.connect(host).await?;
                    let channel = connection.open_sftp_channel().await?;
                    Ok::<_, SkeinError>((channel, Some(connection)))
                }
                TransferTarget::Session(id) => {
                    let channel = runtime.sessions.open_sftp_channel(id).await?;
                    Ok((channel, None))
                }
            }
        };
        let (channel, connection) = acquire.await?;
        let path = sftp_mkdir(channel, &params.path).await;
        if let Some(connection) = connection {
            connection.disconnect().await;
        }
        let (host_id, session_id) = transfer_target_ids(&target);
        Ok(SftpMkdirResult {
            host_id,
            session_id,
            path: path?,
        })
    }

    pub fn start_sftp_put(
        self: &Arc<Self>,
        params: SftpPutParams,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let resolved = self.resolve_sftp_put(&params)?;
        self.start_transfer(resolved, kinds::SFTP_PUT, request_id)
    }

    pub fn start_sftp_get(
        self: &Arc<Self>,
        params: SftpGetParams,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let resolved = self.resolve_sftp_get(&params)?;
        self.start_transfer(resolved, kinds::SFTP_GET, request_id)
    }

    pub fn start_network_connect(
        self: &Arc<Self>,
        network: Arc<NetworkManager>,
        params: NetworkConnectParams,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        network.prepare_connect(&params)?;
        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kinds::NETWORK_CONNECT.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(params.network_id.to_string()),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }
        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        tokio::spawn(async move {
            manager
                .execute_network_connect(operation_id, request_id, network, params, cancel_rx)
                .await;
        });
        Ok(operation)
    }

    pub fn start_node_deploy(
        self: &Arc<Self>,
        params: NodeDeployParams,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let runtime = self.exec.as_ref().ok_or_else(|| {
            SkeinError::internal("SSH runtime is not configured for node deployment")
        })?;
        let host = runtime.hosts.get_host(&params.host_id)?;
        crate::deploy::validate_deploy_request(&params)?;
        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kinds::NODE_DEPLOY.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(host.id.to_string()),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }
        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        tokio::spawn(async move {
            manager
                .execute_node_deploy(operation_id, request_id, host, params, cancel_rx)
                .await;
        });
        Ok(operation)
    }

    pub fn start_network_server_deploy(
        self: &Arc<Self>,
        host: Host,
        params: NetworkServerDeployParams,
        request_id: RequestId,
        network: Arc<NetworkManager>,
    ) -> SkeinResult<Operation> {
        if self.exec.is_none() {
            return Err(SkeinError::internal(
                "SSH runtime is not configured for server deployment",
            ));
        }
        crate::server_deploy::validate_server_deploy_request(&params)?;
        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kinds::NETWORK_SERVER_DEPLOY.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(host.id.to_string()),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }
        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        tokio::spawn(async move {
            manager
                .execute_network_server_deploy(
                    operation_id,
                    request_id,
                    host,
                    params,
                    network,
                    cancel_rx,
                )
                .await;
        });
        Ok(operation)
    }

    async fn execute_network_connect(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        network: Arc<NetworkManager>,
        params: NetworkConnectParams,
        cancel_rx: oneshot::Receiver<()>,
    ) {
        let started = Instant::now();
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load network connect operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.05);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark network connect running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let result = network.connect_runtime(params, cancel_rx).await;
        let value = result.and_then(|status| {
            serde_json::to_value(status)
                .map_err(|error| SkeinError::internal(format!("serialize network status: {error}")))
        });
        self.finish_generic_operation(operation, &request_id, started, value, "connected");
    }

    async fn execute_node_deploy(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        host: Host,
        params: NodeDeployParams,
        mut cancel_rx: oneshot::Receiver<()>,
    ) {
        let started = Instant::now();
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load node deploy operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.05);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark node deploy running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let result = async {
            let Some(runtime) = self.exec.as_ref() else {
                return Err(SkeinError::internal("SSH runtime is not configured"));
            };
            let engine = runtime.engine.clone();
            crate::deploy::deploy_node(&engine, &host, params, &mut cancel_rx).await
        }
        .await;
        let value = result.and_then(|deployed: NodeDeployResult| {
            serde_json::to_value(deployed)
                .map_err(|error| SkeinError::internal(format!("serialize deploy result: {error}")))
        });
        self.finish_generic_operation(operation, &request_id, started, value, "deployed");
    }

    async fn execute_network_server_deploy(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        host: Host,
        params: NetworkServerDeployParams,
        network: Arc<NetworkManager>,
        mut cancel_rx: oneshot::Receiver<()>,
    ) {
        let started = Instant::now();
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load server deploy operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.05);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark server deploy running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );
        let result = async {
            let Some(runtime) = self.exec.as_ref() else {
                return Err(SkeinError::internal("SSH runtime is not configured"));
            };
            let engine = runtime.engine.clone();
            let server_id = NetworkServerId::new();
            let local_dir = network.server_data_dir(&server_id);
            let files = crate::server_deploy::deploy_server(
                &engine,
                &host,
                &params,
                &local_dir,
                &mut cancel_rx,
            )
            .await?;
            let (admin_remote_host, admin_remote_port) =
                match crate::server_deploy::admin_endpoint_from_report(&files.report) {
                    Ok(endpoint) => endpoint,
                    Err(error) => {
                        let _ = std::fs::remove_dir_all(&local_dir);
                        return Err(error);
                    }
                };
            let (local_port, task) = match network
                .open_server_tunnel(&host.id, &admin_remote_host, admin_remote_port, None)
                .await
            {
                Ok(tunnel) => tunnel,
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&local_dir);
                    return Err(error);
                }
            };
            let admin_url = format!("https://127.0.0.1:{local_port}");
            let server = Self::finalize_deployed_server(
                network.as_ref(),
                server_id.clone(),
                host.id.clone(),
                &params,
                &files,
                admin_url.clone(),
                admin_remote_host,
                admin_remote_port,
                local_port,
                &local_dir,
                task,
                crate::server_deploy::verify_deployed_admin_access(
                    &admin_url,
                    &files.local_admin_cert_file,
                    &files.local_admin_key_file,
                    &files.local_admin_ca_file,
                ),
            )
            .await?;
            Ok(NetworkServerDeployResult {
                host_id: host.id.clone(),
                server,
                public_host: params.public_host.trim().to_owned(),
                network_id: files.network_id,
                network_name: files.network_name,
                coordination_url: files.report.coordination_url,
                relay_url: files.report.relay_url,
                admin_url,
                ca_file: files.local_ca_file,
                admin_cert_file: files.local_admin_cert_file,
                admin_key_file: files.local_admin_key_file,
                admin_ca_file: files.local_admin_ca_file,
                remote_binary_path: files.remote_binary_path,
                remote_data_dir: files.report.data_dir,
                log_file: files.report.log_file,
                pid: files.report.pid,
                ready: files.report.ready,
            })
        }
        .await;
        let value = result.and_then(|deployed: NetworkServerDeployResult| {
            serde_json::to_value(deployed).map_err(|error| {
                SkeinError::internal(format!("serialize server deploy result: {error}"))
            })
        });
        self.finish_generic_operation(operation, &request_id, started, value, "server deployed");
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_deployed_server(
        network: &NetworkManager,
        server_id: NetworkServerId,
        host_id: HostId,
        params: &NetworkServerDeployParams,
        files: &crate::server_deploy::DeployedServerFiles,
        admin_url: String,
        admin_remote_host: String,
        admin_remote_port: u16,
        local_port: u16,
        local_dir: &std::path::Path,
        tunnel_task: tokio::task::JoinHandle<()>,
        admin_check: impl std::future::Future<Output = SkeinResult<()>> + Send,
    ) -> SkeinResult<NetworkServer> {
        if let Err(error) = admin_check.await {
            abort_tunnel_and_cleanup(tunnel_task, local_dir).await;
            return Err(error);
        }
        match network.register_deployed_server(
            server_id.clone(),
            host_id,
            params,
            files,
            admin_url,
            admin_remote_host,
            admin_remote_port,
            local_port,
        ) {
            Ok(server) => {
                network.keep_server_tunnel(server_id, tunnel_task);
                Ok(server)
            }
            Err(error) => {
                abort_tunnel_and_cleanup(tunnel_task, local_dir).await;
                Err(error)
            }
        }
    }

    fn finish_generic_operation(
        &self,
        mut operation: Operation,
        request_id: &RequestId,
        started: Instant,
        result: SkeinResult<Value>,
        success_message: &str,
    ) {
        let finished = Utc::now();
        let topic = match result {
            Ok(value) => {
                operation.status = OperationStatus::Succeeded;
                operation.progress = Some(1.0);
                operation.result = Some(value);
                operation.error = None;
                operation.message = Some(success_message.to_owned());
                operation.finished_at = Some(finished);
                topics::OPERATION_COMPLETED
            }
            Err(error) if error.code == ErrorCode::Cancelled => {
                operation.status = OperationStatus::Cancelled;
                operation.error = None;
                operation.message = Some("cancelled".to_owned());
                operation.finished_at = Some(finished);
                topics::OPERATION_CANCELLED
            }
            Err(error) => {
                operation.status = OperationStatus::Failed;
                operation.error = Some(error);
                operation.message = Some("failed".to_owned());
                operation.finished_at = Some(finished);
                topics::OPERATION_FAILED
            }
        };
        let _ = started;
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to finalize operation");
        }
        self.publish_event(topic, operation.id.as_str(), Some(request_id), &operation);
        self.remove_running(&operation.id);
    }

    fn start_transfer(
        self: &Arc<Self>,
        resolved: ResolvedTransfer,
        kind: &str,
        request_id: RequestId,
    ) -> SkeinResult<Operation> {
        let now = Utc::now();
        let operation = Operation {
            id: OperationId::new(),
            kind: kind.to_owned(),
            status: OperationStatus::Queued,
            resource_id: Some(resolved.resource_id.clone()),
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(request_id.clone()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        self.repository.create_operation(operation.clone())?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Ok(mut running) = self.running.lock()
            && let Some(previous) = running.insert(operation.id.clone(), cancel_tx)
        {
            let _ = previous.send(());
        }
        self.publish_event(
            topics::OPERATION_QUEUED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let manager = Arc::clone(self);
        let operation_id = operation.id.clone();
        tokio::spawn(async move {
            manager
                .execute_sftp(operation_id, request_id, resolved, cancel_rx)
                .await;
        });
        Ok(operation)
    }

    fn resolve_sftp_put(&self, params: &SftpPutParams) -> SkeinResult<ResolvedTransfer> {
        let runtime = self
            .transfer
            .as_ref()
            .ok_or_else(|| SkeinError::internal("SFTP transfer runtime is not configured"))?;
        validate_transfer_paths(&params.local_path, &params.remote_path)?;
        let (target, resource_id) =
            resolve_transfer_target(runtime, params.host_id.as_ref(), params.session_id.as_ref())?;
        let options = resolve_transfer_options(
            &runtime.settings,
            params.max_bytes,
            params.chunk_size_bytes,
            params.verify,
            params.resume,
            params.overwrite,
            params.rate_limit_bps,
        )?;
        let metadata = std::fs::metadata(&params.local_path).map_err(|error| {
            SkeinError::validation(format!(
                "cannot read local source {}: {error}",
                params.local_path
            ))
        })?;
        if !metadata.is_file() {
            return Err(SkeinError::validation(format!(
                "local source {} is not a regular file",
                params.local_path
            )));
        }
        if metadata.len() > options.max_bytes {
            return Err(SkeinError::validation(format!(
                "transfer size {} bytes exceeds max_bytes limit {}",
                metadata.len(),
                options.max_bytes
            ))
            .with_details(json!({
                "actual_bytes": metadata.len(),
                "max_bytes": options.max_bytes,
            })));
        }
        Ok(ResolvedTransfer {
            direction: TransferDirection::Put,
            target,
            resource_id,
            local_path: params.local_path.clone(),
            remote_path: params.remote_path.clone(),
            options,
            local_size_bytes: Some(metadata.len()),
        })
    }

    fn resolve_sftp_get(&self, params: &SftpGetParams) -> SkeinResult<ResolvedTransfer> {
        let runtime = self
            .transfer
            .as_ref()
            .ok_or_else(|| SkeinError::internal("SFTP transfer runtime is not configured"))?;
        validate_transfer_paths(&params.local_path, &params.remote_path)?;
        let (target, resource_id) =
            resolve_transfer_target(runtime, params.host_id.as_ref(), params.session_id.as_ref())?;
        let options = resolve_transfer_options(
            &runtime.settings,
            params.max_bytes,
            params.chunk_size_bytes,
            params.verify,
            params.resume,
            params.overwrite,
            params.rate_limit_bps,
        )?;
        let destination = std::path::Path::new(&params.local_path);
        let parent = destination
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        if !parent.is_dir() {
            return Err(SkeinError::validation(format!(
                "local destination directory {} does not exist",
                parent.display()
            )));
        }
        if destination.exists() && !options.overwrite {
            return Err(SkeinError::conflict(format!(
                "local destination {} already exists and overwrite is disabled",
                params.local_path
            )));
        }
        Ok(ResolvedTransfer {
            direction: TransferDirection::Get,
            target,
            resource_id,
            local_path: params.local_path.clone(),
            remote_path: params.remote_path.clone(),
            options,
            local_size_bytes: destination
                .metadata()
                .ok()
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len()),
        })
    }

    fn preview_from_resolved(resolved: &ResolvedTransfer) -> SftpTransferPreview {
        let (host_id, session_id) = transfer_target_ids(&resolved.target);
        SftpTransferPreview {
            direction: resolved.direction,
            host_id,
            session_id,
            local_path: resolved.local_path.clone(),
            remote_path: resolved.remote_path.clone(),
            local_size_bytes: resolved.local_size_bytes,
            max_bytes: resolved.options.max_bytes,
            chunk_size_bytes: resolved.options.chunk_size_bytes,
            verify: resolved.options.verify,
            resume: resolved.options.resume,
            overwrite: resolved.options.overwrite,
            rate_limit_bps: resolved.options.rate_limit_bps,
        }
    }

    async fn execute_sftp(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        request: ResolvedTransfer,
        mut cancel_rx: oneshot::Receiver<()>,
    ) {
        let started = Instant::now();
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load queued transfer operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.05);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark transfer operation running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let Some(runtime) = self.transfer.as_ref() else {
            self.finish_sftp_failure(
                operation,
                &request_id,
                started,
                SkeinError::internal("SFTP transfer runtime is not configured"),
            );
            return;
        };
        let acquire = async {
            match &request.target {
                TransferTarget::Host(host) => {
                    let connection = runtime.engine.connect(host).await?;
                    let channel = connection.open_sftp_channel().await?;
                    Ok::<_, SkeinError>((channel, Some(connection)))
                }
                TransferTarget::Session(id) => {
                    let channel = runtime.sessions.open_sftp_channel(id).await?;
                    Ok((channel, None))
                }
            }
        };
        let acquired = tokio::select! {
            biased;
            _ = &mut cancel_rx => {
                self.finish_sftp_cancelled(operation, &request_id);
                return;
            }
            result = acquire => result,
        };
        let (channel, connection) = match acquired {
            Ok(acquired) => acquired,
            Err(error) => {
                self.finish_sftp_failure(operation, &request_id, started, error);
                return;
            }
        };

        let (host_id, session_id) = transfer_target_ids(&request.target);
        let mut reporter = SftpProgressReporter::new(
            self.repository.clone(),
            self.events.clone(),
            operation.clone(),
            request.direction,
            host_id.clone(),
            session_id.clone(),
            request.local_path.clone(),
            request.remote_path.clone(),
        );
        let outcome = {
            let mut on_progress = |transferred, total| {
                reporter.report(transferred, total);
            };
            match request.direction {
                TransferDirection::Put => {
                    sftp_put(
                        channel,
                        &request.local_path,
                        &request.remote_path,
                        request.options.clone(),
                        Some(&mut cancel_rx),
                        &mut on_progress,
                    )
                    .await
                }
                TransferDirection::Get => {
                    sftp_get(
                        channel,
                        &request.remote_path,
                        &request.local_path,
                        request.options.clone(),
                        Some(&mut cancel_rx),
                        &mut on_progress,
                    )
                    .await
                }
            }
        };
        if let Some(connection) = connection {
            connection.disconnect().await;
        }

        let mut operation = self
            .repository
            .get_operation(&operation_id)
            .unwrap_or(operation);
        match outcome {
            Ok(outcome) => {
                let result = SftpTransferResult {
                    direction: request.direction,
                    host_id,
                    session_id,
                    local_path: outcome.local_path,
                    remote_path: outcome.remote_path,
                    file_bytes: outcome.file_bytes,
                    resumed_bytes: outcome.resumed_bytes,
                    transferred_bytes: outcome.transferred_bytes,
                    sha256: outcome.sha256,
                    verified_by: outcome.verified_by,
                    chunk_size_bytes: outcome.chunk_size_bytes,
                    duration_ms: outcome
                        .duration_ms
                        .max(started.elapsed().as_millis() as u64),
                    completed_at: Utc::now(),
                };
                operation.status = OperationStatus::Succeeded;
                operation.progress = Some(1.0);
                operation.message = Some("completed".to_owned());
                operation.error = None;
                operation.result = match serde_json::to_value(&result) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        operation.status = OperationStatus::Failed;
                        operation.error = Some(SkeinError::internal(format!(
                            "serialize transfer result: {error}"
                        )));
                        None
                    }
                };
                operation.finished_at = Some(Utc::now());
                if let Err(error) = self.repository.update_operation(&operation) {
                    tracing::error!(%error, "failed to finalize transfer operation");
                }
                let topic = if operation.status == OperationStatus::Succeeded {
                    topics::OPERATION_COMPLETED
                } else {
                    topics::OPERATION_FAILED
                };
                self.publish_event(topic, operation.id.as_str(), Some(&request_id), &operation);
                self.remove_running(&operation_id);
            }
            Err(error) if error.code == ErrorCode::Cancelled => {
                self.finish_sftp_cancelled(operation, &request_id);
            }
            Err(error) => {
                self.finish_sftp_failure(operation, &request_id, started, error);
            }
        }
    }

    fn finish_sftp_cancelled(&self, mut operation: Operation, request_id: &RequestId) {
        operation.status = OperationStatus::Cancelled;
        operation.progress = Some(1.0);
        operation.message = Some("cancelled".to_owned());
        operation.error = None;
        operation.finished_at = Some(Utc::now());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to finalize cancelled transfer operation");
        }
        self.publish_event(
            topics::OPERATION_CANCELLED,
            operation.id.as_str(),
            Some(request_id),
            &operation,
        );
        self.remove_running(&operation.id);
    }

    fn finish_sftp_failure(
        &self,
        mut operation: Operation,
        request_id: &RequestId,
        started: Instant,
        error: SkeinError,
    ) {
        crate::diagnostics::record(
            "warn",
            "skein_daemon::operations",
            &format!("SFTP transfer failed with {}", error.code),
        );
        operation.status = OperationStatus::Failed;
        operation.progress = Some(1.0);
        operation.message = Some(format!("failed after {} ms", started.elapsed().as_millis()));
        operation.error = Some(error);
        operation.finished_at = Some(Utc::now());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to finalize failed transfer operation");
        }
        self.publish_event(
            topics::OPERATION_FAILED,
            operation.id.as_str(),
            Some(request_id),
            &operation,
        );
        self.remove_running(&operation.id);
    }

    async fn execute_exec(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        request: ExecRequest,
        mut cancel_rx: oneshot::Receiver<()>,
    ) {
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load queued exec operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.1);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark exec operation running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let started = Instant::now();
        let deadline = request
            .timeout
            .map(|timeout| tokio::time::Instant::now() + timeout);
        let Some(runtime) = self.exec.as_ref() else {
            operation.status = OperationStatus::Failed;
            operation.error = Some(SkeinError::internal("exec runtime is not configured"));
            operation.finished_at = Some(Utc::now());
            let _ = self.repository.update_operation(&operation);
            self.publish_event(
                topics::OPERATION_FAILED,
                operation.id.as_str(),
                Some(&request_id),
                &operation,
            );
            self.remove_running(&operation_id);
            return;
        };

        let host_id = match &request.target {
            ExecTarget::Host(host) => Some(host.id.clone()),
            ExecTarget::Session(_) => None,
        };
        let session_id = match &request.target {
            ExecTarget::Host(_) => None,
            ExecTarget::Session(id) => Some(id.clone()),
        };
        let acquire = async {
            match &request.target {
                ExecTarget::Host(host) => {
                    let connection = runtime.engine.connect(host).await?;
                    let channel = connection.open_channel().await?;
                    Ok::<_, SkeinError>(AcquiredExec::Host {
                        channel,
                        connection,
                    })
                }
                ExecTarget::Session(id) => {
                    let channel = runtime.sessions.open_channel(id).await?;
                    Ok::<_, SkeinError>(AcquiredExec::Session { channel })
                }
            }
        };
        let deadline_future = async {
            match deadline {
                Some(deadline) => {
                    tokio::time::sleep_until(deadline).await;
                    ExecInterrupt::TimedOut
                }
                None => std::future::pending::<ExecInterrupt>().await,
            }
        };
        let cancel_future = async {
            match (&mut cancel_rx).await {
                Ok(()) => ExecInterrupt::Cancelled,
                Err(_) => std::future::pending::<ExecInterrupt>().await,
            }
        };
        let acquired = tokio::select! {
            biased;
            interrupt = cancel_future => Err(exec_interrupt_error(interrupt)),
            interrupt = deadline_future => Err(exec_interrupt_error(interrupt)),
            result = acquire => result,
        };

        let (channel, connection) = match acquired {
            Ok(AcquiredExec::Host {
                channel,
                connection,
            }) => (channel, Some(connection)),
            Ok(AcquiredExec::Session { channel }) => (channel, None),
            Err(error) => {
                self.finish_exec_operation(&mut operation, &request_id, started, error);
                return;
            }
        };

        let remaining = deadline
            .map(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()));
        let limits = ExecLimits {
            encoding: request.encoding,
            max_output_bytes: request.max_output_bytes,
            timeout: remaining,
        };
        let outcome = execute_channel(channel, &request.command, limits, Some(cancel_rx)).await;
        let route = connection
            .as_ref()
            .map(|connection| connection.route().to_vec())
            .unwrap_or_default();
        if let Some(connection) = connection {
            connection.disconnect().await;
        }

        match outcome {
            Ok(outcome) => {
                let result = ExecResult {
                    host_id,
                    session_id,
                    exit_status: outcome.exit_status,
                    signal: outcome.signal,
                    stdout: outcome.stdout,
                    stderr: outcome.stderr,
                    stdout_bytes: outcome.stdout_bytes,
                    stderr_bytes: outcome.stderr_bytes,
                    stdout_truncated: outcome.stdout_truncated,
                    stderr_truncated: outcome.stderr_truncated,
                    truncated: outcome.stdout_truncated || outcome.stderr_truncated,
                    duration_ms: outcome
                        .duration_ms
                        .max(started.elapsed().as_millis() as u64),
                    encoding: request.encoding.as_str().to_owned(),
                    route,
                };
                operation.status = OperationStatus::Succeeded;
                operation.progress = Some(1.0);
                operation.message = Some("completed".to_owned());
                operation.result = match serde_json::to_value(result) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        operation.status = OperationStatus::Failed;
                        operation.error = Some(SkeinError::internal(format!(
                            "serialize exec result: {error}"
                        )));
                        None
                    }
                };
                operation.finished_at = Some(Utc::now());
                if let Err(error) = self.repository.update_operation(&operation) {
                    tracing::error!(%error, "failed to finalize exec operation");
                }
                let topic = if operation.status == OperationStatus::Succeeded {
                    topics::OPERATION_COMPLETED
                } else {
                    topics::OPERATION_FAILED
                };
                self.publish_event(topic, operation.id.as_str(), Some(&request_id), &operation);
            }
            Err(error) => {
                self.finish_exec_operation(&mut operation, &request_id, started, error);
            }
        }
        self.remove_running(&operation_id);
    }

    fn finish_exec_operation(
        &self,
        operation: &mut Operation,
        request_id: &RequestId,
        started: Instant,
        error: SkeinError,
    ) {
        operation.finished_at = Some(Utc::now());
        operation.progress = Some(1.0);
        operation.result = None;
        let topic = if error.code == ErrorCode::Cancelled {
            operation.status = OperationStatus::Cancelled;
            operation.message = Some("cancelled".to_owned());
            operation.error = None;
            topics::OPERATION_CANCELLED
        } else {
            operation.status = OperationStatus::Failed;
            operation.message = Some(format!("failed after {} ms", started.elapsed().as_millis()));
            operation.error = Some(error);
            crate::diagnostics::record("warn", "skein_daemon::operations", "exec operation failed");
            topics::OPERATION_FAILED
        };
        if let Err(error) = self.repository.update_operation(operation) {
            tracing::error!(%error, "failed to finalize exec operation");
        }
        self.publish_event(topic, operation.id.as_str(), Some(request_id), operation);
    }

    async fn execute_probe<F>(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        target: ProbeTarget,
        cancel_rx: oneshot::Receiver<()>,
        probe: F,
    ) where
        F: Future<Output = std::io::Result<TcpStream>> + Send,
    {
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load queued operation");
                self.remove_running(&operation_id);
                return;
            }
        };

        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.1);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark operation running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let started = Instant::now();
        let signal = tokio::select! {
            _ = cancel_rx => ProbeSignal::Cancelled,
            result = probe => ProbeSignal::Completed(result),
        };

        let finished_at = Utc::now();
        operation.finished_at = Some(finished_at);
        operation.progress = Some(1.0);
        match signal {
            ProbeSignal::Cancelled => {
                operation.status = OperationStatus::Cancelled;
                operation.message = Some("cancelled".to_owned());
                operation.result = None;
            }
            ProbeSignal::Completed(Ok(stream)) => {
                drop(stream);
                let latency_ms = started.elapsed().as_millis() as u64;
                operation.status = OperationStatus::Succeeded;
                operation.message = Some("reachable".to_owned());
                operation.result = Some(json!({
                    "reachable": true,
                    "target": target.label(),
                    "latency_ms": latency_ms,
                }));
            }
            ProbeSignal::Completed(Err(error)) => {
                let timed_out = error.kind() == std::io::ErrorKind::TimedOut;
                operation.status = OperationStatus::Succeeded;
                operation.message = Some(if timed_out {
                    "timed out".to_owned()
                } else {
                    "unreachable".to_owned()
                });
                operation.result = Some(json!({
                    "reachable": false,
                    "timed_out": timed_out,
                    "target": target.label(),
                    "timeout_ms": target.timeout_ms,
                    "error": error.to_string(),
                    "host_id": target.host_id,
                }));
            }
        }

        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to finalize operation");
        }
        let topic = match operation.status {
            OperationStatus::Cancelled => topics::OPERATION_CANCELLED,
            OperationStatus::Failed => topics::OPERATION_FAILED,
            _ => topics::OPERATION_COMPLETED,
        };
        self.publish_event(topic, operation.id.as_str(), Some(&request_id), &operation);
        self.remove_running(&operation_id);
    }

    async fn execute_ssh_probe(
        self: Arc<Self>,
        operation_id: OperationId,
        request_id: RequestId,
        host: Host,
        engine: Arc<SshEngine>,
        cancel_rx: oneshot::Receiver<()>,
    ) {
        let mut operation = match self.repository.get_operation(&operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::error!(%error, "failed to load queued SSH probe operation");
                self.remove_running(&operation_id);
                return;
            }
        };
        operation.status = OperationStatus::Running;
        operation.started_at = Some(Utc::now());
        operation.progress = Some(0.1);
        operation.message = Some("connecting".to_owned());
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to mark SSH probe running");
            self.remove_running(&operation_id);
            return;
        }
        self.publish_event(
            topics::OPERATION_UPDATED,
            operation.id.as_str(),
            Some(&request_id),
            &operation,
        );

        let started = Instant::now();
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(u64::from(host.connect_timeout_ms));
        let target_label = format!("{}:{}", host.hostname, host.port);
        let connect = async {
            let connection = engine.connect(&host).await?;
            let route = connection.route().to_vec();
            let fingerprint = connection.host_key_fingerprint().to_owned();
            connection.disconnect().await;
            Ok::<_, SkeinError>((route, fingerprint))
        };
        let mut cancel_rx = cancel_rx;
        let outcome = tokio::select! {
            biased;
            _ = &mut cancel_rx => Err(SkeinError::new(ErrorCode::Cancelled, "connection test cancelled")),
            _ = tokio::time::sleep_until(deadline) => Err(SkeinError::new(
                ErrorCode::Timeout,
                format!(
                    "SSH connection test to {} timed out after {} ms",
                    target_label, host.connect_timeout_ms
                ),
            )),
            result = connect => result,
        };
        operation.finished_at = Some(Utc::now());
        operation.progress = Some(1.0);
        match outcome {
            Ok((route, fingerprint)) => {
                operation.status = OperationStatus::Succeeded;
                operation.message = Some("authenticated".to_owned());
                operation.result = Some(json!({
                    "reachable": true,
                    "authenticated": true,
                    "target": target_label,
                    "latency_ms": started.elapsed().as_millis() as u64,
                    "host_id": host.id,
                    "route": route,
                    "host_key_fingerprint": fingerprint,
                }));
            }
            Err(error) if error.code == ErrorCode::Cancelled => {
                operation.status = OperationStatus::Cancelled;
                operation.message = Some("cancelled".to_owned());
                operation.result = None;
            }
            Err(error) => {
                operation.status = OperationStatus::Succeeded;
                operation.message = Some(error.code.as_str().to_owned());
                operation.result = Some(json!({
                    "reachable": false,
                    "authenticated": false,
                    "timed_out": error.code == ErrorCode::Timeout,
                    "target": target_label,
                    "host_id": host.id,
                    "error_code": error.code.as_str(),
                    "error": error.message,
                    "retryable": error.retryable,
                    "details": error.details,
                }));
            }
        }
        if let Err(error) = self.repository.update_operation(&operation) {
            tracing::error!(%error, "failed to finalize SSH probe operation");
        }
        let topic = match operation.status {
            OperationStatus::Cancelled => topics::OPERATION_CANCELLED,
            _ => topics::OPERATION_COMPLETED,
        };
        self.publish_event(topic, operation.id.as_str(), Some(&request_id), &operation);
        self.remove_running(&operation_id);
    }

    pub async fn wait(&self, id: &OperationId, timeout_ms: u64) -> SkeinResult<Operation> {
        if timeout_ms == 0 || timeout_ms > MAX_WAIT_TIMEOUT_MS {
            return Err(SkeinError::validation(format!(
                "timeout_ms must be between 1 and {MAX_WAIT_TIMEOUT_MS}"
            )));
        }
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let operation = self.repository.get_operation(id)?;
            if operation.status.is_terminal() {
                return Ok(operation);
            }
            if Instant::now() >= deadline {
                return Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!("operation {id} did not finish within {timeout_ms} ms"),
                )
                .with_retryable(true)
                .with_details(json!({ "operation": operation })));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn cancel(&self, id: &OperationId) -> SkeinResult<Operation> {
        let operation = self.repository.get_operation(id)?;
        if operation.status.is_terminal() {
            return match operation.status {
                OperationStatus::Cancelled => Ok(operation),
                _ => Err(SkeinError::new(
                    ErrorCode::OperationNotCancellable,
                    format!(
                        "operation {id} is already {} and cannot be cancelled",
                        operation.status.as_str()
                    ),
                )
                .with_details(json!({ "operation": operation }))),
            };
        }

        let cancel_signal = self
            .running
            .lock()
            .ok()
            .and_then(|mut running| running.remove(id));
        if let Some(signal) = cancel_signal {
            let _ = signal.send(());
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                let current = self.repository.get_operation(id)?;
                if current.status.is_terminal() || Instant::now() >= deadline {
                    return Ok(current);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        // No live task owns this queued/running row (for example after a race
        // with process shutdown); finalize it directly as cancelled.
        let mut orphan = operation;
        orphan.status = OperationStatus::Cancelled;
        orphan.message = Some("cancelled".to_owned());
        orphan.finished_at = Some(Utc::now());
        self.repository.update_operation(&orphan)?;
        self.publish_event(
            topics::OPERATION_CANCELLED,
            orphan.id.as_str(),
            orphan.request_id.as_ref(),
            &orphan,
        );
        Ok(orphan)
    }

    fn remove_running(&self, id: &OperationId) {
        if let Ok(mut running) = self.running.lock() {
            running.remove(id);
        }
    }

    fn publish_event(
        &self,
        topic: &str,
        operation_id: &str,
        request_id: Option<&RequestId>,
        operation: &Operation,
    ) {
        match self.repository.append_event(
            topic,
            Some(operation_id),
            request_id,
            json!({ "operation": operation }),
        ) {
            Ok(event) => self.events.publish(event),
            Err(error) => tracing::warn!(
                code = %error.code,
                topic,
                "failed to persist operation event"
            ),
        }
    }
}

fn resolve_transfer_target(
    runtime: &TransferRuntime,
    host_id: Option<&HostId>,
    session_id: Option<&SessionId>,
) -> SkeinResult<(TransferTarget, String)> {
    if host_id.is_some() == session_id.is_some() {
        return Err(SkeinError::validation(
            "SFTP transfer requires exactly one of host_id or session_id",
        ));
    }
    if let Some(host_id) = host_id {
        let host = runtime.hosts.get_host(host_id)?;
        let resource_id = host.id.to_string();
        return Ok((TransferTarget::Host(Box::new(host)), resource_id));
    }
    let Some(session_id) = session_id else {
        return Err(SkeinError::validation(
            "SFTP transfer requires exactly one of host_id or session_id",
        ));
    };
    let session = runtime.sessions.get(session_id)?;
    if session.kind == SessionKind::Local {
        return Err(SkeinError::invalid_request(
            "SFTP transfers cannot target a local shell session; local shell sessions do not expose SSH SFTP channels",
        ));
    }
    if session.status != SessionStatus::Connected {
        return Err(SkeinError::unavailable(format!(
            "session {session_id} is {} and cannot transfer files",
            session.status.as_str()
        )));
    }
    Ok((
        TransferTarget::Session(session_id.clone()),
        session_id.to_string(),
    ))
}

fn resolve_transfer_options(
    settings: &Arc<dyn SettingsRepository>,
    max_bytes: Option<u64>,
    chunk_size_bytes: Option<u32>,
    verify: Option<TransferVerifyMode>,
    resume: bool,
    overwrite: bool,
    rate_limit_bps: Option<u64>,
) -> SkeinResult<SftpTransferOptions> {
    let max_bytes = match max_bytes {
        Some(value) => value,
        None => settings
            .get_setting(setting_keys::TRANSFER_MAX_FILE_BYTES)?
            .as_ref()
            .and_then(value_as_u64)
            .unwrap_or(DEFAULT_TRANSFER_MAX_BYTES),
    };
    let chunk_size_bytes = match chunk_size_bytes {
        Some(value) => value,
        None => settings
            .get_setting(setting_keys::TRANSFER_CHUNK_SIZE_BYTES)?
            .as_ref()
            .and_then(value_as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(DEFAULT_TRANSFER_CHUNK_BYTES),
    };
    let verify = match verify {
        Some(value) => value,
        None => {
            let stored = settings.get_setting(setting_keys::TRANSFER_VERIFY_MODE)?;
            match stored.as_ref().and_then(value_as_str) {
                Some("sha256") => TransferVerifyMode::Sha256,
                _ => TransferVerifyMode::Size,
            }
        }
    };
    let options = SftpTransferOptions {
        chunk_size_bytes,
        max_bytes,
        verify,
        resume,
        overwrite,
        rate_limit_bps,
    };
    options.validate()?;
    Ok(options)
}

fn resolve_sftp_list_options(params: &SftpListParams) -> SkeinResult<(String, u32, u64)> {
    validate_remote_path(&params.path)?;
    let max_entries = params.max_entries.unwrap_or(DEFAULT_SFTP_LIST_LIMIT);
    if !(1..=MAX_SFTP_LIST_LIMIT).contains(&max_entries) {
        return Err(SkeinError::validation(format!(
            "max_entries must be between 1 and {MAX_SFTP_LIST_LIMIT}"
        )));
    }
    let timeout_ms = params.timeout_ms.unwrap_or(DEFAULT_SFTP_LIST_TIMEOUT_MS);
    if !(MIN_SFTP_LIST_TIMEOUT_MS..=MAX_SFTP_LIST_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(SkeinError::validation(format!(
            "timeout_ms must be between {MIN_SFTP_LIST_TIMEOUT_MS} and {MAX_SFTP_LIST_TIMEOUT_MS}"
        )));
    }
    Ok((params.path.clone(), max_entries, timeout_ms))
}

fn sftp_list_timeout_error(timeout_ms: u64, path: &str) -> SkeinError {
    SkeinError::new(
        ErrorCode::Timeout,
        format!("SFTP directory listing timed out after {timeout_ms} ms"),
    )
    .with_retryable(true)
    .with_details(json!({
        "timeout_ms": timeout_ms,
        "path": path,
    }))
}

fn transfer_target_ids(target: &TransferTarget) -> (Option<HostId>, Option<SessionId>) {
    match target {
        TransferTarget::Host(host) => (Some(host.id.clone()), None),
        TransferTarget::Session(id) => (None, Some(id.clone())),
    }
}

struct SftpProgressReporter {
    repository: Arc<dyn OperationRepository>,
    events: EventBus,
    operation: Operation,
    direction: TransferDirection,
    host_id: Option<HostId>,
    session_id: Option<SessionId>,
    local_path: String,
    remote_path: String,
    last_emit: Instant,
    last_percent: f32,
}

impl SftpProgressReporter {
    #[allow(clippy::too_many_arguments)]
    fn new(
        repository: Arc<dyn OperationRepository>,
        events: EventBus,
        operation: Operation,
        direction: TransferDirection,
        host_id: Option<HostId>,
        session_id: Option<SessionId>,
        local_path: String,
        remote_path: String,
    ) -> Self {
        Self {
            repository,
            events,
            operation,
            direction,
            host_id,
            session_id,
            local_path,
            remote_path,
            last_emit: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            last_percent: -1.0,
        }
    }

    fn report(&mut self, transferred: u64, total: u64) {
        let ratio = if total == 0 {
            1.0
        } else {
            (transferred as f64 / total as f64).clamp(0.0, 1.0)
        };
        let percent = (ratio * 100.0) as f32;
        let now = Instant::now();
        let completed = transferred >= total;
        if !completed
            && now.duration_since(self.last_emit) < Duration::from_millis(100)
            && percent - self.last_percent < 1.0
        {
            return;
        }
        self.last_emit = now;
        self.last_percent = percent;
        self.operation.progress = Some((0.05 + ratio * 0.90) as f32);
        self.operation.message = Some("transferring".to_owned());
        if let Err(error) = self.repository.update_operation(&self.operation) {
            tracing::warn!(code = %error.code, "failed to persist transfer progress");
        }
        let progress = SftpProgress {
            operation_id: self.operation.id.clone(),
            direction: self.direction,
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            local_path: self.local_path.clone(),
            remote_path: self.remote_path.clone(),
            transferred_bytes: transferred,
            total_bytes: total,
            percent,
        };
        let payload = serde_json::to_value(progress).unwrap_or_else(|_| json!({}));
        let event = EventEnvelope {
            seq: self.events.next_ephemeral_seq(),
            id: EventId::new(),
            ts: Utc::now(),
            topic: topics::SFTP_PROGRESS.to_owned(),
            resource_id: Some(self.operation.id.to_string()),
            request_id: self.operation.request_id.clone(),
            payload,
            ephemeral: true,
        };
        self.events.publish(event);
    }
}

fn validate_exec_params(params: &ExecStartParams) -> SkeinResult<()> {
    if params.host_id.is_some() == params.session_id.is_some() {
        return Err(SkeinError::validation(
            "exec requires exactly one of host_id or session_id",
        ));
    }
    if params.command.trim().is_empty() {
        return Err(SkeinError::validation("exec command must not be empty"));
    }
    if params.command.len() > MAX_EXEC_COMMAND_BYTES {
        return Err(SkeinError::validation(format!(
            "exec command must not exceed {MAX_EXEC_COMMAND_BYTES} bytes"
        )));
    }
    if let Some(timeout_ms) = params.timeout_ms
        && (timeout_ms == 0 || timeout_ms > MAX_EXEC_TIMEOUT_MS)
    {
        return Err(SkeinError::validation(format!(
            "timeout_ms must be between 1 and {MAX_EXEC_TIMEOUT_MS}"
        )));
    }
    if !(MIN_EXEC_MAX_OUTPUT_BYTES..=MAX_EXEC_MAX_OUTPUT_BYTES).contains(&params.max_output_bytes) {
        return Err(SkeinError::validation(format!(
            "max_output_bytes must be between {MIN_EXEC_MAX_OUTPUT_BYTES} and {MAX_EXEC_MAX_OUTPUT_BYTES}"
        )));
    }
    Ok(())
}

fn exec_interrupt_error(interrupt: ExecInterrupt) -> SkeinError {
    match interrupt {
        ExecInterrupt::Cancelled => SkeinError::new(ErrorCode::Cancelled, "exec cancelled"),
        ExecInterrupt::TimedOut => SkeinError::new(ErrorCode::Timeout, "exec timed out"),
    }
}

async fn abort_tunnel_and_cleanup(
    tunnel_task: tokio::task::JoinHandle<()>,
    local_dir: &std::path::Path,
) {
    tunnel_task.abort();
    let _ = tunnel_task.await;
    let _ = std::fs::remove_dir_all(local_dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_store::SqliteStore;
    use skein_types::NetworkId;

    fn test_manager() -> (Arc<OperationManager>, EventBus, Arc<SqliteStore>) {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let events = EventBus::new();
        let manager = Arc::new(OperationManager::new(store.clone(), events.clone()));
        (manager, events, store)
    }

    fn queued_operation() -> Operation {
        Operation {
            id: OperationId::new(),
            kind: kinds::HOST_TEST_CONNECTION.to_owned(),
            status: OperationStatus::Queued,
            resource_id: None,
            progress: Some(0.0),
            message: Some("queued".to_owned()),
            result: None,
            error: None,
            request_id: Some(RequestId::new()),
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
        }
    }

    #[tokio::test]
    async fn cancelling_a_running_probe_transitions_to_cancelled() {
        let (manager, events, store) = test_manager();
        let operation = queued_operation();
        store.create_operation(operation.clone()).unwrap();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        manager
            .running
            .lock()
            .unwrap()
            .insert(operation.id.clone(), cancel_tx);
        let mut event_rx = events.subscribe();
        let request_id = operation.request_id.clone().unwrap();
        let target = ProbeTarget {
            host_id: "host_test".to_owned(),
            hostname: "192.0.2.1".to_owned(),
            port: 22,
            timeout_ms: 60_000,
        };
        let task = tokio::spawn(manager.clone().execute_probe(
            operation.id.clone(),
            request_id,
            target,
            cancel_rx,
            std::future::pending::<std::io::Result<TcpStream>>(),
        ));

        for _ in 0..100 {
            if store.get_operation(&operation.id).unwrap().status == OperationStatus::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            store.get_operation(&operation.id).unwrap().status,
            OperationStatus::Running
        );

        let cancelled = manager.cancel(&operation.id).await.unwrap();
        assert_eq!(cancelled.status, OperationStatus::Cancelled);
        task.await.unwrap();
        assert_eq!(
            store.get_operation(&operation.id).unwrap().status,
            OperationStatus::Cancelled
        );
        let mut saw_cancelled_event = false;
        while let Ok(event) = event_rx.try_recv() {
            if event.topic == topics::OPERATION_CANCELLED {
                saw_cancelled_event = true;
            }
        }
        assert!(saw_cancelled_event);
    }

    #[tokio::test]
    async fn wait_times_out_with_operation_snapshot() {
        let (manager, _events, store) = test_manager();
        let operation = queued_operation();
        store.create_operation(operation.clone()).unwrap();
        let error = manager.wait(&operation.id, 30).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert_eq!(
            error.details.as_ref().unwrap()["operation"]["status"],
            "queued"
        );
    }

    fn deploy_params(host_id: HostId) -> NetworkServerDeployParams {
        NetworkServerDeployParams {
            host_id,
            name: "edge".to_owned(),
            public_host: "vpn.example.com".to_owned(),
            network_name: Some("office".to_owned()),
            server_binary_path: None,
            remote_data_dir: Some("/var/lib/skein-server".to_owned()),
            port: Some(7443),
            relay_port: Some(7444),
            force: false,
            wait: false,
            wait_timeout_ms: 30_000,
        }
    }

    fn deployed_files(directory: &std::path::Path) -> crate::server_deploy::DeployedServerFiles {
        let data_dir = directory.join("remote-report");
        crate::server_deploy::DeployedServerFiles {
            report: crate::server_deploy::ServerQuickstartReport {
                data_dir: "/var/lib/skein-server".to_owned(),
                network_name: Some("office".to_owned()),
                coordination_url: "quic://vpn.example.com:7443".to_owned(),
                relay_url: Some("quic://vpn.example.com:7444".to_owned()),
                admin_listen: Some("127.0.0.1:7445".to_owned()),
                ca_cert_file: "/var/lib/skein-server/ca.crt".to_owned(),
                admin_cert_file: "/var/lib/skein-server/admin.crt".to_owned(),
                admin_key_file: "/var/lib/skein-server/admin.key".to_owned(),
                admin_ca_file: "/var/lib/skein-server/admin-ca.crt".to_owned(),
                network_id: "net_00000000000000000000000000000001".to_owned(),
                background: true,
                pid: Some(4321),
                log_file: Some("/var/lib/skein-server/skein-server.log".to_owned()),
                ready: Some(true),
            },
            network_id: NetworkId::parse("net_00000000000000000000000000000001").unwrap(),
            network_name: "office".to_owned(),
            remote_binary_path: "/home/ops/.local/bin/skein-server".to_owned(),
            local_ca_file: data_dir.join("ca.crt").display().to_string(),
            local_admin_cert_file: data_dir.join("admin.crt").display().to_string(),
            local_admin_key_file: data_dir.join("admin.key").display().to_string(),
            local_admin_ca_file: data_dir.join("admin-ca.crt").display().to_string(),
        }
    }

    async fn pending_tunnel() -> (
        tokio::task::JoinHandle<()>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_task = Arc::clone(&closed);
        let (started_tx, started_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            struct CloseGuard(Arc<std::sync::atomic::AtomicBool>);

            impl Drop for CloseGuard {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }

            let _guard = CloseGuard(closed_task);
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();
        (task, closed)
    }

    #[tokio::test]
    async fn server_deploy_admin_failure_does_not_write_list_and_cleans_up() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let network = NetworkManager::new(
            store.clone(),
            EventBus::new(),
            directory.path().to_path_buf(),
        );
        let host_id = HostId::new();
        let params = deploy_params(host_id.clone());
        let files = deployed_files(directory.path());
        let server_id = NetworkServerId::new();
        let local_dir = network.server_data_dir(&server_id);
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::write(local_dir.join("admin.key"), b"private-key").unwrap();
        let (tunnel_task, tunnel_closed) = pending_tunnel().await;

        let error = OperationManager::finalize_deployed_server(
            network.as_ref(),
            server_id.clone(),
            host_id,
            &params,
            &files,
            "https://127.0.0.1:40000".to_owned(),
            "127.0.0.1".to_owned(),
            7445,
            40000,
            &local_dir,
            tunnel_task,
            async {
                Err::<(), _>(SkeinError::unavailable(
                    "deployed server admin verification failed: admin TLS handshake failed",
                ))
            },
        )
        .await
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("admin verification failed"));
        assert!(tunnel_closed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!local_dir.exists());
        assert!(network.list_network_servers().unwrap().items.is_empty());
        assert!(store.list_network_server_tunnels().unwrap().is_empty());
    }

    #[tokio::test]
    async fn server_deploy_registers_only_after_admin_verification() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let network = NetworkManager::new(
            store.clone(),
            EventBus::new(),
            directory.path().to_path_buf(),
        );
        let host_id = HostId::new();
        let params = deploy_params(host_id.clone());
        let files = deployed_files(directory.path());
        let server_id = NetworkServerId::new();
        let local_dir = network.server_data_dir(&server_id);
        std::fs::create_dir_all(&local_dir).unwrap();
        let (tunnel_task, tunnel_closed) = pending_tunnel().await;

        let server = OperationManager::finalize_deployed_server(
            network.as_ref(),
            server_id.clone(),
            host_id,
            &params,
            &files,
            "https://127.0.0.1:40000".to_owned(),
            "127.0.0.1".to_owned(),
            7445,
            40000,
            &local_dir,
            tunnel_task,
            std::future::ready(Ok(())),
        )
        .await
        .unwrap();

        assert_eq!(server.id, server_id);
        assert_eq!(network.list_network_servers().unwrap().items.len(), 1);
        assert_eq!(store.list_network_server_tunnels().unwrap().len(), 1);
        assert!(local_dir.exists());
        assert!(!tunnel_closed.load(std::sync::atomic::Ordering::SeqCst));
        network.close_server_tunnel(&server_id);
        for _ in 0..100 {
            if tunnel_closed.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(tunnel_closed.load(std::sync::atomic::Ordering::SeqCst));
    }
}
