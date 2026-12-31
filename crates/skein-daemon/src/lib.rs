//! Skein local daemon: owns the SQLite store, IPC listener, event bus, and
//! asynchronous operations. The CLI and GUI never touch the database directly.

pub mod deploy;
pub mod diagnostics;
pub mod dispatcher;
pub mod events;
pub mod forward;
pub mod import_export;
pub mod metrics;
pub mod network;
pub mod operations;
pub mod server;
pub mod server_deploy;
pub mod sessions;
pub mod vault;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use chrono::Utc;
use fs2::FileExt;
use serde_json::json;
use skein_core::ssh::SshEngine;
use skein_core::{
    AuditEntry, AuditOutcome, AuditRepository, EventPublisher, GroupService, HealthRepository,
    HostRepository, HostService, OperationRepository, SettingsRepository,
};
use skein_ipc::{
    AppPaths, Endpoint, InstanceInfo, LocalListener, load_or_create_token, prepare_endpoint,
    remove_runtime_endpoint, write_runtime_endpoint,
};
use skein_store::{CURRENT_SCHEMA_VERSION, SqliteStore};
use skein_types::{
    ErrorCode, SkeinError, SkeinResult,
    version::{IPC_PROTOCOL_MAX, IPC_PROTOCOL_MIN, PRODUCT_NAME, VERSION},
};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::dispatcher::Dispatcher;
use crate::events::EventBus;
use crate::forward::ForwardManager;
use crate::metrics::{DaemonMetrics, DaemonMetricsContext, DaemonMetricsServer};
use crate::network::NetworkManager;
use crate::operations::OperationManager;
use crate::server::{ServerState, run_accept_loop};
use crate::sessions::SessionManager;
use crate::vault::{Vault, VaultBackendPreference};

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub paths: AppPaths,
    pub vault_backend: VaultBackendPreference,
    pub agent_socket: Option<PathBuf>,
    pub metrics_listen: Option<String>,
}

impl DaemonConfig {
    pub fn resolve(data_dir: Option<&Path>, endpoint: Option<&str>) -> SkeinResult<Self> {
        Ok(Self {
            paths: AppPaths::resolve(data_dir, endpoint)?,
            vault_backend: VaultBackendPreference::Auto,
            agent_socket: None,
            metrics_listen: None,
        })
    }
}

pub struct RunningDaemon {
    pub paths: AppPaths,
    shutdown: watch::Sender<bool>,
    join: JoinHandle<SkeinResult<()>>,
    maintenance: JoinHandle<()>,
    sessions: Arc<SessionManager>,
    network: Arc<NetworkManager>,
    forwards: Arc<ForwardManager>,
    metrics_server: Option<DaemonMetricsServer>,
}

impl RunningDaemon {
    pub fn endpoint(&self) -> &Endpoint {
        &self.paths.endpoint
    }

    pub async fn shutdown(self) -> SkeinResult<()> {
        let _ = self.shutdown.send(true);
        let result = match self.join.await {
            Ok(result) => result,
            Err(error) => Err(SkeinError::internal(format!(
                "daemon task failed to join: {error}"
            ))),
        };
        self.maintenance.abort();
        let _ = self.maintenance.await;
        if let Some(server) = self.metrics_server {
            server.stop().await;
        }
        self.sessions.close_all().await;
        self.forwards.shutdown().await;
        self.network.stop_runtime().await;
        result
    }
}

/// Initializes storage, acquires the single-instance lock, binds the local IPC
/// endpoint, and starts the accept loop in a background task.
pub async fn spawn_daemon(config: DaemonConfig) -> SkeinResult<RunningDaemon> {
    let paths = config.paths;
    paths.ensure_directories()?;

    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&paths.lock_path)
        .map_err(|error| {
            SkeinError::internal(format!(
                "cannot open daemon lock {}: {error}",
                paths.lock_path.display()
            ))
        })?;
    FileExt::try_lock_exclusive(&lock_file).map_err(|error| {
        SkeinError::new(
            ErrorCode::Conflict,
            format!(
                "another Skein daemon is already running for {}: {error}",
                paths.data_dir.display()
            ),
        )
    })?;
    {
        let mut lock_writer = &lock_file;
        let _ = lock_file.set_len(0);
        let _ = writeln!(lock_writer, "{}", std::process::id());
        let _ = lock_writer.flush();
    }
    remove_runtime_endpoint(&paths.data_dir)?;

    let token = load_or_create_token(&paths.token_path)?;
    let store = Arc::new(SqliteStore::open(&paths.database_path)?);
    let _ = store.prune_events()?;
    let _ = store.prune_audit()?;
    let _ = store.prune_forward_traffic()?;
    let interrupted = store.mark_interrupted_operations()?;
    if interrupted > 0 {
        tracing::warn!(
            interrupted,
            "marked unfinished operations from a previous run as interrupted"
        );
    }
    let schema_version = store.schema_version()?;
    if schema_version != CURRENT_SCHEMA_VERSION {
        return Err(SkeinError::internal(format!(
            "database schema version {schema_version} does not match supported {CURRENT_SCHEMA_VERSION}"
        )));
    }

    prepare_endpoint(&paths.endpoint)?;
    let listener = LocalListener::bind(&paths.endpoint).await?;

    let events = EventBus::new();
    let vault = Arc::new(Vault::open(
        store.clone(),
        &paths.data_dir,
        config.vault_backend,
    )?);
    let network = NetworkManager::new(store.clone(), events.clone(), paths.data_dir.clone());
    let host_repository: Arc<dyn HostRepository> = store.clone();
    let settings_repository: Arc<dyn SettingsRepository> = store.clone();
    let engine = Arc::new(
        SshEngine::new(vault.clone(), &paths.data_dir)
            .with_agent_socket(config.agent_socket)
            .with_host_repository(host_repository.clone())
            .with_settings(settings_repository.clone())
            .with_network_resolver(network.clone()),
    );
    network.attach_ssh_engine(engine.clone());
    network.restore_server_tunnels();
    let operation_repository: Arc<dyn OperationRepository> = store.clone();
    let sessions = Arc::new(SessionManager::new(
        engine.clone(),
        host_repository.clone(),
        operation_repository.clone(),
        store.clone(),
        events.clone(),
    ));
    let startup_session_checkpoints = match store.list_session_checkpoints() {
        Ok(checkpoints) => checkpoints,
        Err(error) => {
            tracing::warn!(
                code = %error.code,
                message = %error.message,
                "failed to snapshot session checkpoints at startup"
            );
            Vec::new()
        }
    };
    let operations = Arc::new(
        OperationManager::new(operation_repository, events.clone())
            .with_exec(host_repository.clone(), sessions.clone(), engine.clone())
            .with_transfer(
                host_repository,
                sessions.clone(),
                engine,
                settings_repository,
            ),
    );
    let publisher: Arc<dyn EventPublisher> = Arc::new(events.clone());
    let forwards = ForwardManager::new(store.clone(), network.clone(), events.clone());
    forwards.start_monitor();
    let hosts = HostService::new(
        store.clone(),
        store.clone(),
        publisher.clone(),
        vault.clone(),
    );
    let groups = GroupService::new(store.clone(), publisher);
    let started_at = Instant::now();
    let active_connections = Arc::new(AtomicUsize::new(0));
    let metrics_registry = DaemonMetrics::new();
    let metrics_server = match config.metrics_listen.as_deref() {
        Some(listen) => {
            let context = DaemonMetricsContext {
                metrics: Arc::clone(&metrics_registry),
                active_connections: Arc::clone(&active_connections),
                operations: Arc::clone(&operations),
                store: Arc::clone(&store),
                events: events.clone(),
                forwards: Arc::clone(&forwards),
            };
            match DaemonMetricsServer::start(listen, context).await {
                Ok(server) => Some(server),
                Err(error) if error.code == ErrorCode::ValidationFailed => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        code = %error.code,
                        message = %error.message,
                        "daemon metrics listener disabled"
                    );
                    None
                }
            }
        }
        None => None,
    };
    let metrics_listen = metrics_server
        .as_ref()
        .map(|server| server.addr().to_string());
    if let Some(addr) = &metrics_listen {
        tracing::info!(metrics_listen = %addr, "daemon local metrics endpoint ready");
    }
    let diagnostic_endpoint = paths.endpoint.display();
    let diagnostic_database_path = paths.database_path.clone();
    let dispatcher = Arc::new(Dispatcher::new(
        hosts,
        groups,
        store.clone(),
        operations,
        sessions.clone(),
        vault.clone(),
        network.clone(),
        forwards.clone(),
        events.clone(),
        diagnostic_database_path,
        diagnostic_endpoint,
        started_at,
        active_connections.clone(),
        metrics_listen,
        Arc::clone(&metrics_registry),
    ));

    let state = ServerState {
        dispatcher,
        events,
        token: Arc::new(token),
        active_connections,
        next_connection_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        instance_info: InstanceInfo {
            product: PRODUCT_NAME.to_owned(),
            version: VERSION.to_owned(),
            protocol_min: IPC_PROTOCOL_MIN,
            protocol_max: IPC_PROTOCOL_MAX,
        },
    };

    let (shutdown, shutdown_rx) = watch::channel(false);
    let maintenance_store = store.clone();
    let maintenance_vault = vault.clone();
    let mut maintenance_shutdown = shutdown.subscribe();
    let maintenance = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = maintenance_shutdown.changed() => break,
                _ = ticker.tick() => {
                    if let Err(error) = maintenance_store.prune_events() {
                        tracing::warn!(code = %error.code, "background event retention failed");
                    }
                    if let Err(error) = maintenance_store.prune_audit() {
                        tracing::warn!(code = %error.code, "background audit retention failed");
                    }
                    if let Err(error) = maintenance_store.prune_forward_traffic() {
                        tracing::warn!(
                            code = %error.code,
                            "background forward traffic retention failed"
                        );
                    }
                    let dek_days = maintenance_store
                        .read_setting(skein_core::settings::keys::VAULT_DEK_ROTATE_INTERVAL_DAYS)
                        .ok()
                        .flatten()
                        .and_then(|value| value.as_u64())
                        .unwrap_or(u64::from(
                            skein_types::version::DEFAULT_VAULT_DEK_ROTATE_INTERVAL_DAYS,
                        ));
                    let kek_days = maintenance_store
                        .read_setting(skein_core::settings::keys::VAULT_KEK_ROTATE_INTERVAL_DAYS)
                        .ok()
                        .flatten()
                        .and_then(|value| value.as_u64())
                        .unwrap_or(u64::from(
                            skein_types::version::DEFAULT_VAULT_KEK_ROTATE_INTERVAL_DAYS,
                        ));
                    match maintenance_vault.rotate_due(Utc::now(), dek_days, kek_days) {
                        Ok(results) if !results.is_empty() => {
                            let deks: u32 = results.iter().map(|item| item.rotated_deks).sum();
                            let kek = results.iter().any(|item| item.rotated_kek);
                            let credential_ids: Vec<_> = results
                                .iter()
                                .flat_map(|item| item.rotated_ids.clone())
                                .collect();
                            tracing::info!(
                                rotated_deks = deks,
                                rotated_kek = kek,
                                "completed scheduled credential vault rotation"
                            );
                            let mut entry = AuditEntry::new("daemon", "credential.rotate");
                            entry.resource_type = Some("vault".to_owned());
                            entry.resource_id = Some("vault".to_owned());
                            entry.outcome = AuditOutcome::Success;
                            entry.details = Some(json!({
                                "trigger": "scheduled",
                                "rotated_deks": deks,
                                "rotated_kek": kek,
                                "credential_ids": credential_ids,
                            }));
                            if let Err(error) = maintenance_store.record_audit(entry) {
                                tracing::warn!(
                                    code = %error.code,
                                    "failed to audit scheduled credential vault rotation"
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            let code = error.code;
                            tracing::warn!(
                                code = %code,
                                "scheduled credential vault rotation failed"
                            );
                            let mut entry = AuditEntry::new("daemon", "credential.rotate");
                            entry.resource_type = Some("vault".to_owned());
                            entry.resource_id = Some("vault".to_owned());
                            entry.outcome = AuditOutcome::Failure;
                            entry.error_code = Some(code);
                            entry.details = Some(json!({
                                "trigger": "scheduled",
                                "retryable": error.retryable,
                            }));
                            if let Err(audit_error) = maintenance_store.record_audit(entry) {
                                tracing::warn!(
                                    code = %audit_error.code,
                                    "failed to audit scheduled credential vault rotation failure"
                                );
                            }
                        }
                    }
                }
            }
        }
    });
    if paths.endpoint.as_tcp().is_ok() {
        write_runtime_endpoint(&paths.data_dir, &paths.endpoint)?;
    }
    let cleanup_paths = paths.clone();
    let join = tokio::spawn(async move {
        let result = run_accept_loop(listener, state, shutdown_rx).await;
        #[cfg(unix)]
        if let Endpoint::Path(socket_path) = &cleanup_paths.endpoint {
            let _ = std::fs::remove_file(socket_path);
        }
        let _ = remove_runtime_endpoint(&cleanup_paths.data_dir);
        #[cfg(not(unix))]
        let _ = &cleanup_paths;
        drop(lock_file);
        result
    });

    tracing::info!(
        endpoint = %paths.endpoint.display(),
        data_dir = %paths.data_dir.display(),
        pid = std::process::id(),
        version = VERSION,
        "Skein daemon started"
    );
    diagnostics::record("info", "skein_daemon", "Skein daemon started");
    network.auto_connect().await;
    let restore_sessions = sessions.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        restore_sessions
            .restore_checkpoints(startup_session_checkpoints)
            .await;
    });

    Ok(RunningDaemon {
        paths,
        shutdown,
        join,
        maintenance,
        sessions,
        network,
        forwards,
        metrics_server,
    })
}
