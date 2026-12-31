//! RPC dispatch: maps validated IPC requests onto shared core services.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use chrono::Utc;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use skein_core::{
    AuditEntry, AuditOutcome, AuditRepository, GroupService, HealthRepository, HostService,
    MutationContext, MutationOutcome,
    credentials::{
        CredentialBundleImportParams, CredentialExportParams, CredentialImportParams,
        CredentialRotateParams, CredentialVault, normalize_credential_label,
    },
    request_hash,
    settings::{build_item, definition, keys as setting_keys, validate_setting_value},
};
use skein_store::{CURRENT_SCHEMA_VERSION, SqliteStore};
use skein_types::{
    AuditId, AuditList, AuditQuery, BatchItemResult, BatchRequest, BatchResult,
    CredentialBundleImportResult, CredentialIdParams, CredentialList, CredentialMetadata,
    CredentialRotateResult, CredentialUpdateParams, DeleteResult, ErrorCode, EventReplayParams,
    EventSubscribe, EventSubscribeResult, ExecStartParams, GroupCreate, GroupDeleteParams,
    GroupIdParams, GroupList, GroupUpdate, Health, HostCreate, HostDeleteParams, HostExportParams,
    HostIdParams, HostImportParams, HostImportResult, HostListQuery, HostUpdate, Operation,
    OperationId, OperationIdParams, OperationListQuery, OperationWaitParams, Request, RequestId,
    Response, ResponseMeta, Session, SessionIdParams, SessionOpenParams, SessionReadParams,
    SessionResizeParams, SessionSendParams, SettingItem, SettingsGetParams, SettingsSetParams,
    SftpGetParams, SftpListParams, SftpMkdirParams, SftpMkdirResult, SftpPutParams, SkeinError,
    SkeinResult, TransferDirection, VersionInfo,
    rpc::{StorageHealth, methods},
    version::{
        AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN, API_VERSION, IPC_PROTOCOL_MAX, IPC_PROTOCOL_MIN,
        PRODUCT_NAME, VERSION,
    },
};
use skein_types::{
    ForwardCreate, ForwardDeleteParams, ForwardIdParams, ForwardList, ForwardStatusParams,
    ForwardTrafficHistoryParams, NetworkConnectParams, NetworkDirectModeParams,
    NetworkGroupCreateParams, NetworkGroupDeleteParams, NetworkGroupListParams,
    NetworkGroupUpdateParams, NetworkNodeList, NetworkServerCreateParams,
    NetworkServerDeployParams, NetworkServerIdParams, NetworkServerNodesParams,
    NetworkServerUpdateParams, NetworkTestParams, NetworkTokenCreateParams, NodeAgentExportParams,
    NodeDeployParams, NodeEnrollParams, NodeInstallCommandParams, NodeListQuery, NodeRevokeParams,
    ServiceCreate, ServiceDeleteParams, ServiceIdParams, ServiceList, ServiceUpdate, VirtualIpList,
};
use zeroize::Zeroizing;

use crate::diagnostics::build_diagnosis;
use crate::events::SubscriptionState;
use crate::forward::ForwardManager;
use crate::import_export::{apply_import, export_hosts, plan_import, preview_for};
use crate::metrics::DaemonMetrics;
use crate::network::NetworkManager;
use crate::operations::OperationManager;
use crate::sessions::SessionManager;
use crate::vault::Vault;

pub const CAPABILITIES: &[&str] = &[
    "hosts",
    "groups",
    "sqlite",
    "events",
    "operations",
    "operation.cancel",
    "host.test_connection",
    "dry-run",
    "idempotency",
    "batch",
    "credentials",
    "credential.rotate",
    "credential.migrate",
    "sessions",
    "session.recovery",
    "pty",
    "ssh",
    "exec",
    "encoding",
    "reconnect",
    "known_hosts",
    "host.certificate_ca",
    "sftp",
    "sftp.put",
    "sftp.get",
    "sftp.list",
    "proxy",
    "proxy_jump",
    "host.import",
    "host.export",
    "settings",
    "audit",
    "event.replay",
    "diagnose",
    "network",
    "network.connect",
    "network.disconnect",
    "network.status",
    "network.node.list",
    "network.server",
    "network.server.crud",
    "network.server.deploy",
    "network.server.nodes",
    "network.group",
    "network.token.create",
    "network.vip.list",
    "network.set_direct_mode",
    "network.test",
    "network.failover",
    "network.relay_failover",
    "node.enroll",
    "node.deploy",
    "node.install_command",
    "node.agent.export",
    "node.revoke",
    "service",
    "service.crud",
    "forward",
    "forward.crud",
    "forward.start",
    "forward.stop",
    "forward.status",
    "forward.traffic.history",
    "forward.events",
    "metrics",
];

const MAX_BATCH_OPERATIONS: usize = 100;

#[derive(Clone)]
pub struct RequestContext {
    pub connection_id: u64,
    pub actor: String,
    pub protocol_version: u16,
    pub subscription: Arc<SubscriptionState>,
}

pub struct DispatchOutcome {
    pub result: Value,
    pub operation_id: Option<OperationId>,
    pub replayed: bool,
}

pub struct Dispatcher {
    hosts: HostService,
    groups: GroupService,
    store: Arc<SqliteStore>,
    operations: Arc<OperationManager>,
    sessions: Arc<SessionManager>,
    vault: Arc<Vault>,
    network: Arc<NetworkManager>,
    forwards: Arc<ForwardManager>,
    events: crate::events::EventBus,
    database_path: PathBuf,
    endpoint: String,
    started_at: Instant,
    active_connections: Arc<AtomicUsize>,
    metrics_listen: Option<String>,
    metrics: Arc<DaemonMetrics>,
    capabilities: Vec<String>,
}

impl Dispatcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        hosts: HostService,
        groups: GroupService,
        store: Arc<SqliteStore>,
        operations: Arc<OperationManager>,
        sessions: Arc<SessionManager>,
        vault: Arc<Vault>,
        network: Arc<NetworkManager>,
        forwards: Arc<ForwardManager>,
        events: crate::events::EventBus,
        database_path: PathBuf,
        endpoint: String,
        started_at: Instant,
        active_connections: Arc<AtomicUsize>,
        metrics_listen: Option<String>,
        metrics: Arc<DaemonMetrics>,
    ) -> Self {
        Self {
            hosts,
            groups,
            store,
            operations,
            sessions,
            vault,
            network,
            forwards,
            events,
            database_path,
            endpoint,
            started_at,
            active_connections,
            metrics_listen,
            metrics,
            capabilities: CAPABILITIES
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        }
    }

    pub async fn dispatch(&self, request: Request, ctx: &RequestContext) -> Response {
        let started = Instant::now();
        let request_id = request.id.clone();
        let method = request.method.clone();
        let dry_run = request.dry_run;
        let idempotency_key = request.idempotency_key.clone();
        let result = self.execute_request(&request, ctx).await;
        let elapsed = started.elapsed();
        let elapsed_seconds = elapsed.as_secs_f64();
        match &result {
            Ok(outcome) => {
                self.metrics
                    .record_request(&method, elapsed_seconds, None, outcome.replayed);
            }
            Err(error) => {
                self.metrics.record_request(
                    &method,
                    elapsed_seconds,
                    Some(error.code.as_str()),
                    false,
                );
            }
        }
        let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match result {
            Ok(outcome) => {
                let meta = ResponseMeta {
                    server_version: VERSION.to_owned(),
                    protocol_version: ctx.protocol_version,
                    duration_ms,
                    dry_run,
                    idempotent_replay: outcome.replayed,
                };
                Response::success(request_id, outcome.result, outcome.operation_id, meta)
            }
            Err(error) => {
                if is_audited_failure_method(&method) {
                    self.audit_failure(
                        &request_id,
                        &method,
                        ctx,
                        idempotency_key.as_deref(),
                        &error,
                    );
                }
                let meta = ResponseMeta {
                    server_version: VERSION.to_owned(),
                    protocol_version: ctx.protocol_version,
                    duration_ms,
                    dry_run,
                    idempotent_replay: false,
                };
                Response::failure(request_id, error, meta)
            }
        }
    }

    fn execute_request<'a>(
        &'a self,
        request: &'a Request,
        ctx: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = SkeinResult<DispatchOutcome>> + Send + 'a>> {
        Box::pin(async move {
            if !is_known_method(&request.method) {
                return Err(SkeinError::new(
                    ErrorCode::MethodNotFound,
                    format!("unknown RPC method: {}", request.method),
                ));
            }
            if request.idempotency_key.is_some() && !allows_idempotency(&request.method) {
                return Err(SkeinError::invalid_request(format!(
                    "idempotency_key is not supported for {}",
                    request.method
                )));
            }

            match request.method.as_str() {
                methods::SYSTEM_HEALTH => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let health = self.health(ctx);
                    Ok(DispatchOutcome {
                        result: to_value("health", &health)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SYSTEM_VERSION => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let info = self.version_info();
                    Ok(DispatchOutcome {
                        result: to_value("version", &info)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::HOST_LIST => {
                    let query: HostListQuery = parse_params(&request.method, &request.params)?;
                    let page = self.hosts.list(query)?;
                    Ok(DispatchOutcome {
                        result: to_value("host list", &page)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::HOST_GET => {
                    let params: HostIdParams = parse_params(&request.method, &request.params)?;
                    let host = self.hosts.get(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("host", &host)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::HOST_CREATE => {
                    let params: HostCreate = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome = self.hosts.create(params, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "host", outcome)
                }
                methods::HOST_UPDATE => {
                    let params: HostUpdate = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome = self.hosts.update(params, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "host", outcome)
                }
                methods::HOST_DELETE => {
                    let params: HostDeleteParams = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome =
                        self.hosts
                            .delete(params.id, params.expected_revision, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "host", outcome)
                }
                methods::HOST_TEST_CONNECTION => self.host_test_connection(request, ctx).await,
                methods::HOST_EXPORT => {
                    let params: HostExportParams = parse_params(&request.method, &request.params)?;
                    let document = export_hosts(&self.hosts, &self.groups, params)?;
                    Ok(DispatchOutcome {
                        result: to_value("host export", &document)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::HOST_IMPORT => self.host_import(request, ctx),
                methods::GROUP_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let groups: GroupList = self.groups.list()?;
                    Ok(DispatchOutcome {
                        result: to_value("group list", &groups)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::GROUP_GET => {
                    let params: GroupIdParams = parse_params(&request.method, &request.params)?;
                    let group = self.groups.get(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("group", &group)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::GROUP_CREATE => {
                    let params: GroupCreate = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome = self.groups.create(params, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "group", outcome)
                }
                methods::GROUP_UPDATE => {
                    let params: GroupUpdate = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome = self.groups.update(params, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "group", outcome)
                }
                methods::GROUP_DELETE => {
                    let params: GroupDeleteParams = parse_params(&request.method, &request.params)?;
                    let mutation_ctx = mutation_context(request, ctx);
                    let outcome =
                        self.groups
                            .delete(params.id, params.expected_revision, &mutation_ctx)?;
                    self.finish_mutation(request, ctx, "group", outcome)
                }
                methods::OPERATION_GET => {
                    let params: OperationIdParams = parse_params(&request.method, &request.params)?;
                    let operation = self.operations.get(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("operation", &operation)?,
                        operation_id: Some(params.id),
                        replayed: false,
                    })
                }
                methods::OPERATION_LIST => {
                    let query: OperationListQuery = parse_params(&request.method, &request.params)?;
                    let result = self.operations.list(query)?;
                    Ok(DispatchOutcome {
                        result: to_value("operation list", &result)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::OPERATION_WAIT => {
                    let params: OperationWaitParams =
                        parse_params(&request.method, &request.params)?;
                    let operation = self.operations.wait(&params.id, params.timeout_ms).await?;
                    Ok(DispatchOutcome {
                        result: to_value("operation", &operation)?,
                        operation_id: Some(params.id),
                        replayed: false,
                    })
                }
                methods::OPERATION_CANCEL => {
                    let params: OperationIdParams = parse_params(&request.method, &request.params)?;
                    if request.dry_run {
                        let operation = self.operations.get(&params.id)?;
                        let value = to_value("operation", &operation)?;
                        self.audit_simple(
                            request,
                            ctx,
                            Some("operation"),
                            Some(operation.id.as_str()),
                            AuditOutcome::DryRun,
                            None,
                        );
                        return Ok(DispatchOutcome {
                            result: value,
                            operation_id: Some(params.id),
                            replayed: false,
                        });
                    }
                    let hash = request_hash(&request.method, &request.params);
                    if let Some(key) = &request.idempotency_key
                        && let Some(cached) =
                            self.store
                                .lookup_idempotency_record(key, &request.method, &hash)?
                    {
                        let operation: Operation =
                            serde_json::from_value(cached).map_err(|error| {
                                SkeinError::internal(format!(
                                    "stored idempotent operation result is invalid: {error}"
                                ))
                            })?;
                        self.audit_simple(
                            request,
                            ctx,
                            Some("operation"),
                            Some(operation.id.as_str()),
                            AuditOutcome::Replayed,
                            None,
                        );
                        return Ok(DispatchOutcome {
                            result: to_value("operation", &operation)?,
                            operation_id: Some(operation.id),
                            replayed: true,
                        });
                    }
                    let operation = self.operations.cancel(&params.id).await?;
                    let value = to_value("operation", &operation)?;
                    if let Some(key) = &request.idempotency_key {
                        self.store
                            .save_idempotency_record(key, &request.method, &hash, &value)?;
                    }
                    self.audit_simple(
                        request,
                        ctx,
                        Some("operation"),
                        Some(operation.id.as_str()),
                        AuditOutcome::Success,
                        None,
                    );
                    Ok(DispatchOutcome {
                        result: value,
                        operation_id: Some(params.id),
                        replayed: false,
                    })
                }
                methods::EVENT_SUBSCRIBE => {
                    let params: EventSubscribe = parse_params(&request.method, &request.params)?;
                    let subscription_id = ctx.subscription.subscribe(params.topics.clone());
                    let result = EventSubscribeResult {
                        subscription_id,
                        topics: params.topics,
                    };
                    Ok(DispatchOutcome {
                        result: to_value("event subscription", &result)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::EVENT_UNSUBSCRIBE => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let removed = ctx.subscription.unsubscribe();
                    Ok(DispatchOutcome {
                        result: json!({ "unsubscribed": removed }),
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::EVENT_REPLAY => {
                    let params: EventReplayParams = parse_params(&request.method, &request.params)?;
                    self.store.prune_events()?;
                    let result =
                        self.store
                            .replay_events(params.after_seq, &params.topics, params.limit)?;
                    Ok(DispatchOutcome {
                        result: to_value("event replay", &result)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::CREDENTIAL_STATUS => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let status = self.vault.status();
                    Ok(DispatchOutcome {
                        result: to_value("credential status", &status)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::CREDENTIAL_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list = CredentialList {
                        items: self.vault.list_metadata()?,
                    };
                    Ok(DispatchOutcome {
                        result: to_value("credential list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::CREDENTIAL_GET => {
                    let params: CredentialIdParams =
                        parse_params(&request.method, &request.params)?;
                    let metadata = self.vault.metadata(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("credential metadata", &metadata)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::CREDENTIAL_IMPORT => self.credential_import(request, ctx),
                methods::CREDENTIAL_UPDATE => self.credential_update(request, ctx),
                methods::CREDENTIAL_DELETE => self.credential_delete(request, ctx),
                methods::CREDENTIAL_ROTATE => self.credential_rotate(request, ctx),
                methods::CREDENTIAL_EXPORT => self.credential_export(request, ctx),
                methods::CREDENTIAL_IMPORT_BUNDLE => self.credential_import_bundle(request, ctx),
                methods::SESSION_OPEN => self.session_open(request, ctx).await,
                methods::SESSION_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list = self.sessions.list()?;
                    Ok(DispatchOutcome {
                        result: to_value("session list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SESSION_GET => {
                    let params: SessionIdParams = parse_params(&request.method, &request.params)?;
                    let session = self.sessions.get(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("session", &session)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SESSION_READ => {
                    let params: SessionReadParams = parse_params(&request.method, &request.params)?;
                    let result = self.sessions.read(params)?;
                    Ok(DispatchOutcome {
                        result: to_value("session read", &result)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SESSION_SEND => self.session_send(request, ctx).await,
                methods::SESSION_RESIZE => self.session_resize(request, ctx).await,
                methods::SESSION_CLOSE => self.session_close(request, ctx).await,
                methods::EXEC_START => self.exec_start(request, ctx),
                methods::SFTP_PUT => self.sftp_start(request, ctx, TransferDirection::Put),
                methods::SFTP_GET => self.sftp_start(request, ctx, TransferDirection::Get),
                methods::SFTP_LIST => self.sftp_list(request, ctx).await,
                methods::SFTP_MKDIR => self.sftp_mkdir(request, ctx).await,
                methods::SETTINGS_GET => {
                    let params: SettingsGetParams = parse_params(&request.method, &request.params)?;
                    let item = self.store.get_setting_item(&params.key)?;
                    Ok(DispatchOutcome {
                        result: to_value("setting", &item)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SETTINGS_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list = self.store.list_setting_items()?;
                    Ok(DispatchOutcome {
                        result: to_value("settings list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SETTINGS_SET => self.settings_set(request, ctx),
                methods::AUDIT_LIST => {
                    let query: AuditQuery = parse_params(&request.method, &request.params)?;
                    let list = self.store.list_audit(&query)?;
                    Ok(DispatchOutcome {
                        result: to_value("audit list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::AUDIT_EXPORT => self.audit_export(request),
                methods::SYSTEM_DIAGNOSE => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let diagnosis = build_diagnosis(
                        &self.store,
                        &self.vault,
                        &self.events,
                        &self.operations,
                        self.started_at,
                        self.active_connections.load(Ordering::Relaxed),
                        &self.endpoint,
                        &self.database_path,
                        &self.capabilities,
                    )?;
                    Ok(DispatchOutcome {
                        result: to_value("diagnosis", &diagnosis)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::BATCH_EXECUTE => self.execute_batch(request, ctx).await,
                methods::NETWORK_STATUS => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let status = self.network.status();
                    Ok(DispatchOutcome {
                        result: to_value("network status", &status)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::NETWORK_CONNECT => self.network_connect(request, ctx).await,
                methods::NETWORK_DISCONNECT => self.network_disconnect(request, ctx).await,
                methods::NETWORK_NODE_LIST => {
                    let _query: NodeListQuery = parse_params(&request.method, &request.params)?;
                    let list: NetworkNodeList = self.network.list_nodes();
                    Ok(DispatchOutcome {
                        result: to_value("network node list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::NETWORK_SERVER_LIST => self.network_server_list(request),
                methods::NETWORK_SERVER_CREATE => self.network_server_create(request, ctx),
                methods::NETWORK_SERVER_UPDATE => self.network_server_update(request, ctx),
                methods::NETWORK_SERVER_DELETE => self.network_server_delete(request, ctx),
                methods::NETWORK_SERVER_DEPLOY => self.network_server_deploy(request, ctx),
                methods::NETWORK_SERVER_NODES => self.network_server_nodes(request, ctx).await,
                methods::NETWORK_GROUP_CREATE => self.network_group_create(request, ctx).await,
                methods::NETWORK_GROUP_LIST => self.network_group_list(request, ctx).await,
                methods::NETWORK_GROUP_UPDATE => self.network_group_update(request, ctx).await,
                methods::NETWORK_GROUP_DELETE => self.network_group_delete(request, ctx).await,
                methods::NETWORK_TOKEN_CREATE => self.network_token_create(request, ctx).await,
                methods::NETWORK_VIP_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list: VirtualIpList = self.network.list_vips();
                    Ok(DispatchOutcome {
                        result: to_value("virtual IP list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::NETWORK_SET_DIRECT_MODE => self.network_set_direct_mode(request, ctx),
                methods::NETWORK_TEST => self.network_test(request, ctx).await,
                methods::NODE_ENROLL => self.node_enroll(request, ctx).await,
                methods::NODE_DEPLOY => self.node_deploy(request, ctx),
                methods::NODE_INSTALL_COMMAND => self.node_install_command(request, ctx),
                methods::NODE_AGENT_EXPORT => self.node_agent_export(request, ctx),
                methods::NODE_REVOKE => self.node_revoke(request, ctx).await,
                methods::SERVICE_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list: ServiceList = self.forwards.list_services()?;
                    Ok(DispatchOutcome {
                        result: to_value("service list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SERVICE_GET => {
                    let params: ServiceIdParams = parse_params(&request.method, &request.params)?;
                    let service = self.forwards.get_service(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("service", &service)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::SERVICE_CREATE => self.service_create(request, ctx),
                methods::SERVICE_UPDATE => self.service_update(request, ctx),
                methods::SERVICE_DELETE => self.service_delete(request, ctx),
                methods::FORWARD_LIST => {
                    ensure_empty_params(&request.method, &request.params)?;
                    let list: ForwardList = self.forwards.list_forwards()?;
                    Ok(DispatchOutcome {
                        result: to_value("forward list", &list)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::FORWARD_GET => {
                    let params: ForwardIdParams = parse_params(&request.method, &request.params)?;
                    let forward = self.forwards.get_forward(&params.id)?;
                    Ok(DispatchOutcome {
                        result: to_value("forward", &forward)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::FORWARD_CREATE => self.forward_create(request, ctx).await,
                methods::FORWARD_UPDATE => self.forward_update(request, ctx).await,
                methods::FORWARD_DELETE => self.forward_delete(request, ctx).await,
                methods::FORWARD_START => self.forward_start(request, ctx).await,
                methods::FORWARD_STOP => self.forward_stop(request, ctx).await,
                methods::FORWARD_STATUS => {
                    let params: ForwardStatusParams =
                        parse_params(&request.method, &request.params)?;
                    let snapshot = self.forwards.forward_status(params)?;
                    Ok(DispatchOutcome {
                        result: to_value("forward status", &snapshot)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                methods::FORWARD_TRAFFIC_HISTORY => {
                    let params: ForwardTrafficHistoryParams =
                        parse_params(&request.method, &request.params)?;
                    let history = self.store.list_forward_traffic_samples(&params)?;
                    Ok(DispatchOutcome {
                        result: to_value("forward traffic history", &history)?,
                        operation_id: None,
                        replayed: false,
                    })
                }
                other => Err(SkeinError::new(
                    ErrorCode::MethodNotFound,
                    format!("unknown RPC method: {other}"),
                )),
            }
        })
    }

    fn finish_mutation<T: Serialize>(
        &self,
        request: &Request,
        ctx: &RequestContext,
        resource_type: &str,
        outcome: MutationOutcome<T>,
    ) -> SkeinResult<DispatchOutcome> {
        let value = to_value(resource_type, &outcome.value)?;
        let resource_id = value.get("id").and_then(Value::as_str).map(str::to_owned);
        if outcome.replayed || request.dry_run {
            let audit_outcome = if outcome.replayed {
                AuditOutcome::Replayed
            } else {
                AuditOutcome::DryRun
            };
            self.audit_simple(
                request,
                ctx,
                Some(resource_type),
                resource_id.as_deref(),
                audit_outcome,
                None,
            );
        }
        Ok(DispatchOutcome {
            result: value,
            operation_id: None,
            replayed: outcome.replayed,
        })
    }

    fn finish_forward_mutation<T: Serialize>(
        &self,
        request: &Request,
        ctx: &RequestContext,
        resource_type: &str,
        outcome: MutationOutcome<T>,
        details: Value,
    ) -> SkeinResult<DispatchOutcome> {
        let value = to_value(resource_type, &outcome.value)?;
        let resource_id = value.get("id").and_then(Value::as_str).map(str::to_owned);
        let audit_outcome = if outcome.replayed {
            AuditOutcome::Replayed
        } else if request.dry_run {
            AuditOutcome::DryRun
        } else {
            AuditOutcome::Success
        };
        self.audit_simple(
            request,
            ctx,
            Some(resource_type),
            resource_id.as_deref(),
            audit_outcome,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: None,
            replayed: outcome.replayed,
        })
    }

    fn network_set_direct_mode(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkDirectModeParams = parse_params(&request.method, &request.params)?;
        if let Some(cached) = self.lookup_cached::<skein_types::NetworkStatus>(request)? {
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                cached.network_id.as_ref().map(|id| id.as_str()),
                AuditOutcome::Replayed,
                Some(json!({ "direct_mode": params.mode })),
            );
            return Ok(DispatchOutcome {
                result: to_value("network status", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        if request.dry_run {
            let status = self.network.status();
            let mut value = to_value("network status", &status)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("dry_run".to_owned(), Value::Bool(true));
                object.insert("requested_direct_mode".to_owned(), json!(params.mode));
            }
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                status.network_id.as_ref().map(|id| id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({ "direct_mode": params.mode })),
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }
        let status = self.network.set_direct_mode(params.mode)?;
        self.save_cached(request, &status)?;
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            status.network_id.as_ref().map(|id| id.as_str()),
            AuditOutcome::Success,
            Some(json!({ "direct_mode": params.mode })),
        );
        Ok(DispatchOutcome {
            result: to_value("network status", &status)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn service_create(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ServiceCreate = parse_params(&request.method, &request.params)?;
        let details = json!({
            "network_id": params.network_id,
            "name": params.name,
            "node_id": params.node_id,
            "protocol": params.protocol,
            "remote_virtual_ip": params.remote_virtual_ip,
            "remote_port": params.remote_port,
            "target_binding": params.target_binding,
        });
        let outcome = self
            .forwards
            .create_service(params, &mutation_context(request, ctx))?;
        self.finish_forward_mutation(request, ctx, "service", outcome, details)
    }

    fn service_update(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ServiceUpdate = parse_params(&request.method, &request.params)?;
        let details = json!({
            "service_id": params.id,
            "expected_revision": params.expected_revision,
            "patch": params.patch,
        });
        let outcome = self
            .forwards
            .update_service(params, &mutation_context(request, ctx))?;
        self.finish_forward_mutation(request, ctx, "service", outcome, details)
    }

    fn service_delete(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ServiceDeleteParams = parse_params(&request.method, &request.params)?;
        let details = json!({ "service_id": params.id });
        let outcome = self
            .forwards
            .delete_service(params, &mutation_context(request, ctx))?;
        self.finish_forward_mutation(request, ctx, "service", outcome, details)
    }

    async fn forward_create(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ForwardCreate = parse_params(&request.method, &request.params)?;
        let details = json!({
            "service_id": params.service_id,
            "bind_address": params.bind_address,
            "local_port": params.local_port,
            "max_connections": params.max_connections,
            "idle_timeout_ms": params.idle_timeout_ms,
            "allow_non_loopback": params.allow_non_loopback,
        });
        let outcome = self
            .forwards
            .create_forward(params, &mutation_context(request, ctx))
            .await?;
        self.finish_forward_mutation(request, ctx, "forward", outcome, details)
    }

    async fn forward_update(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: skein_types::ForwardUpdate = parse_params(&request.method, &request.params)?;
        let details = json!({
            "forward_id": params.id,
            "expected_revision": params.expected_revision,
        });
        let outcome = self
            .forwards
            .update_forward(params, &mutation_context(request, ctx))
            .await?;
        self.finish_forward_mutation(request, ctx, "forward", outcome, details)
    }

    async fn forward_delete(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ForwardDeleteParams = parse_params(&request.method, &request.params)?;
        let details = json!({ "forward_id": params.id });
        let outcome = self
            .forwards
            .delete_forward(params, &mutation_context(request, ctx))
            .await?;
        self.finish_forward_mutation(request, ctx, "forward", outcome, details)
    }

    async fn forward_start(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ForwardIdParams = parse_params(&request.method, &request.params)?;
        let details = json!({ "forward_id": params.id });
        let outcome = self
            .forwards
            .start_forward(params, &mutation_context(request, ctx))
            .await?;
        self.finish_forward_mutation(request, ctx, "forward", outcome, details)
    }

    async fn forward_stop(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: ForwardIdParams = parse_params(&request.method, &request.params)?;
        let details = json!({ "forward_id": params.id });
        let outcome = self
            .forwards
            .stop_forward(params, &mutation_context(request, ctx))
            .await?;
        self.finish_forward_mutation(request, ctx, "forward", outcome, details)
    }

    fn credential_import(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialImportParams = parse_params(&request.method, &request.params)?;
        let CredentialImportParams {
            kind,
            label,
            secret,
        } = params;
        let label = normalize_credential_label(&label)?;
        let secret = Zeroizing::new(secret.into_bytes());
        let metadata = if request.dry_run {
            let preview = self.vault.preview_metadata(kind, &label, &secret)?;
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(preview.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "kind": kind.as_str(),
                    "fingerprint": preview.fingerprint,
                })),
            );
            preview
        } else {
            let metadata = self.vault.store_secret(kind, &label, &secret)?;
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(metadata.id.as_str()),
                AuditOutcome::Success,
                Some(json!({
                    "kind": kind.as_str(),
                    "fingerprint": metadata.fingerprint,
                })),
            );
            metadata
        };
        Ok(DispatchOutcome {
            result: to_value("credential metadata", &metadata)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn credential_update(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialUpdateParams = parse_params(&request.method, &request.params)?;
        let label = normalize_credential_label(&params.label)?;
        let cached: Option<CredentialMetadata> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("credential metadata", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let metadata = if request.dry_run {
            let mut preview = self.vault.metadata(&params.id)?;
            preview.label = label;
            preview.updated_at = Utc::now();
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(preview.id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
            preview
        } else {
            let metadata = self.vault.update_label(&params.id, &label)?;
            self.save_cached(request, &metadata)?;
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(metadata.id.as_str()),
                AuditOutcome::Success,
                None,
            );
            metadata
        };
        Ok(DispatchOutcome {
            result: to_value("credential metadata", &metadata)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn credential_delete(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialIdParams = parse_params(&request.method, &request.params)?;
        let cached: Option<DeleteResult> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(params.id.as_ref()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("credential delete", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let metadata = self.vault.metadata(&params.id)?;
        let references = self.store.hosts_referencing_credential(&params.id)?;
        let setting_references = self.store.settings_referencing_credential(&params.id)?;
        if !references.is_empty() || !setting_references.is_empty() {
            return Err(SkeinError::conflict(format!(
                "credential {} is still referenced by hosts or settings",
                metadata.id
            ))
            .with_details(json!({
                "references": references,
                "settings": setting_references,
            })));
        }
        let result = DeleteResult {
            id: metadata.id.to_string(),
            deleted: true,
        };
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(metadata.id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
        } else {
            self.vault.delete(&params.id)?;
            self.save_cached(request, &result)?;
            self.audit_simple(
                request,
                ctx,
                Some("credential"),
                Some(metadata.id.as_str()),
                AuditOutcome::Success,
                None,
            );
        }
        Ok(DispatchOutcome {
            result: to_value("credential delete", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn credential_rotate(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialRotateParams = parse_params(&request.method, &request.params)?;
        if params.rotate_kek && params.id.is_some() {
            return Err(SkeinError::validation(
                "credential.rotate cannot combine rotate_kek with a single credential id",
            ));
        }
        let cached: Option<CredentialRotateResult> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("vault"),
                Some("vault"),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("credential rotation", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let result = if params.rotate_kek {
            self.vault.rotate_kek(request.dry_run)?
        } else {
            self.vault
                .rotate_deks(params.id.as_ref(), request.dry_run)?
        };
        if !request.dry_run {
            self.save_cached(request, &result)?;
        }
        let resource_id = params
            .id
            .as_ref()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "vault".to_owned());
        self.audit_simple(
            request,
            ctx,
            Some("vault"),
            Some(&resource_id),
            if request.dry_run {
                AuditOutcome::DryRun
            } else {
                AuditOutcome::Success
            },
            Some(json!({
                "rotated_deks": result.rotated_deks,
                "rotated_kek": result.rotated_kek,
                "credential_ids": result.rotated_ids,
                "dry_run": result.dry_run,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("credential rotation", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn credential_export(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialExportParams = parse_params(&request.method, &request.params)?;
        crate::vault::validate_passphrase(&params.passphrase)?;
        if request.dry_run {
            let mut ids = std::collections::BTreeSet::new();
            if params.ids.is_empty() {
                for item in self.vault.list_metadata()? {
                    ids.insert(item.id);
                }
            } else {
                for id in &params.ids {
                    self.vault.metadata(id)?;
                    ids.insert(id.clone());
                }
            }
            if ids.is_empty() {
                return Err(SkeinError::validation(
                    "credential export requires at least one credential",
                ));
            }
            let ids: Vec<_> = ids.into_iter().collect();
            let count = ids.len();
            self.audit_simple(
                request,
                ctx,
                Some("vault"),
                Some("vault"),
                AuditOutcome::DryRun,
                Some(json!({
                    "count": count,
                    "credential_ids": &ids,
                })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "credential.export",
                    "count": count,
                    "credential_ids": ids,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let bundle = self.vault.export_bundle(&params)?;
        self.audit_simple(
            request,
            ctx,
            Some("vault"),
            Some("vault"),
            AuditOutcome::Success,
            Some(json!({
                "item_count": bundle.item_count,
                "schema": bundle.schema,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("credential bundle", &bundle)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn credential_import_bundle(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: CredentialBundleImportParams = parse_params(&request.method, &request.params)?;
        let cached: Option<CredentialBundleImportResult> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("vault"),
                Some("vault"),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("credential bundle import", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let result = self.vault.import_bundle(params, request.dry_run)?;
        if !request.dry_run {
            self.save_cached(request, &result)?;
        }
        self.audit_simple(
            request,
            ctx,
            Some("vault"),
            Some("vault"),
            if request.dry_run {
                AuditOutcome::DryRun
            } else {
                AuditOutcome::Success
            },
            Some(json!({
                "imported": result.imported.len(),
                "dry_run": result.dry_run,
                "mappings": result.mappings,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("credential bundle import", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn session_open(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SessionOpenParams = parse_params(&request.method, &request.params)?;
        if !request.dry_run
            && let Some(key) = &request.idempotency_key
        {
            let hash = request_hash(&request.method, &request.params);
            if let Some(cached) =
                self.store
                    .lookup_idempotency_record(key, &request.method, &hash)?
                && let Ok(cached) = serde_json::from_value::<Session>(cached)
                && let Ok(current) = self.sessions.get(&cached.id)
            {
                self.audit_simple(
                    request,
                    ctx,
                    Some("session"),
                    Some(current.id.as_str()),
                    AuditOutcome::Replayed,
                    None,
                );
                return Ok(DispatchOutcome {
                    result: to_value("session", &current)?,
                    operation_id: None,
                    replayed: true,
                });
            }
        }
        let session = if request.dry_run {
            let preview = self.sessions.preview_open(params)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(preview.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "kind": preview.kind.as_str(),
                    "host_id": preview.host_id,
                    "shell": preview.shell,
                    "cols": preview.cols,
                    "rows": preview.rows,
                })),
            );
            preview
        } else {
            let session = self.sessions.open(params).await?;
            self.save_cached(request, &session)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(session.id.as_str()),
                AuditOutcome::Success,
                Some(json!({
                    "kind": session.kind.as_str(),
                    "host_id": session.host_id,
                    "shell": session.shell,
                    "cols": session.cols,
                    "rows": session.rows,
                })),
            );
            session
        };
        Ok(DispatchOutcome {
            result: to_value("session", &session)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn session_send(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SessionSendParams = parse_params(&request.method, &request.params)?;
        let result = if request.dry_run {
            let preview = self.sessions.preview_send(&params)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(params.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({ "bytes": preview.bytes })),
            );
            preview
        } else {
            let result = self.sessions.send(params).await?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(result.session_id.as_str()),
                AuditOutcome::Success,
                Some(json!({ "bytes": result.bytes })),
            );
            result
        };
        Ok(DispatchOutcome {
            result: to_value("session send", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn session_resize(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SessionResizeParams = parse_params(&request.method, &request.params)?;
        let cached: Option<Session> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("session", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let session = if request.dry_run {
            let preview = self.sessions.preview_resize(&params)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(preview.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({ "cols": preview.cols, "rows": preview.rows })),
            );
            preview
        } else {
            let session = self.sessions.resize(params).await?;
            self.save_cached(request, &session)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(session.id.as_str()),
                AuditOutcome::Success,
                Some(json!({ "cols": session.cols, "rows": session.rows })),
            );
            session
        };
        Ok(DispatchOutcome {
            result: to_value("session", &session)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn session_close(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SessionIdParams = parse_params(&request.method, &request.params)?;
        let cached: Option<Session> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                result: to_value("session", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let session = if request.dry_run {
            let snapshot = self.sessions.get(&params.id)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(snapshot.id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
            snapshot
        } else {
            let session = self.sessions.close(&params.id).await?;
            self.save_cached(request, &session)?;
            self.audit_simple(
                request,
                ctx,
                Some("session"),
                Some(session.id.as_str()),
                AuditOutcome::Success,
                None,
            );
            session
        };
        Ok(DispatchOutcome {
            result: to_value("session", &session)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn exec_start(&self, request: &Request, ctx: &RequestContext) -> SkeinResult<DispatchOutcome> {
        let params: ExecStartParams = parse_params(&request.method, &request.params)?;
        let cached: Option<Operation> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("operation"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                operation_id: Some(cached.id.clone()),
                result: to_value("operation", &cached)?,
                replayed: true,
            });
        }
        let preview = self.operations.preview_exec(&params)?;
        let details = json!({
            "host_id": preview.host_id,
            "session_id": preview.session_id,
            "command_bytes": preview.command_bytes,
            "timeout_ms": preview.timeout_ms,
            "max_output_bytes": preview.max_output_bytes,
        });
        if request.dry_run {
            let mut value = to_value("exec preview", &preview)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("dry_run".to_owned(), Value::Bool(true));
            }
            self.audit_simple(
                request,
                ctx,
                Some("exec"),
                None,
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }
        let operation = self.operations.start_exec(params, request.id.clone())?;
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        self.save_cached(request, &operation)?;
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    fn host_import(&self, request: &Request, ctx: &RequestContext) -> SkeinResult<DispatchOutcome> {
        let params: HostImportParams = parse_params(&request.method, &request.params)?;
        if !request.dry_run {
            let cached: Option<HostImportResult> = self.lookup_cached(request)?;
            if let Some(cached) = cached {
                self.audit_simple(
                    request,
                    ctx,
                    Some("import"),
                    Some("hosts"),
                    AuditOutcome::Replayed,
                    None,
                );
                return Ok(DispatchOutcome {
                    result: to_value("host import", &cached)?,
                    operation_id: None,
                    replayed: true,
                });
            }
        }
        let execution = plan_import(
            &self.store,
            &self.hosts,
            &self.groups,
            self.vault.as_ref(),
            params,
        )?;
        if request.dry_run {
            let preview = preview_for(execution, true);
            self.audit_simple(
                request,
                ctx,
                Some("import"),
                Some("hosts"),
                AuditOutcome::DryRun,
                Some(json!({
                    "would_fail": preview.would_fail,
                    "conflicts": preview.conflicts.len(),
                    "hosts_to_create": preview.hosts_to_create.len(),
                    "hosts_updated": preview.hosts_updated.len(),
                    "hosts_skipped": preview.hosts_skipped.len(),
                })),
            );
            return Ok(DispatchOutcome {
                result: to_value("host import preview", &preview)?,
                operation_id: None,
                replayed: false,
            });
        }
        let outcome = apply_import(
            &self.store,
            &execution,
            request.id.clone(),
            ctx.actor.clone(),
            request.idempotency_key.clone(),
            &request.params,
        )?;
        for event in &outcome.events {
            self.events.publish(event.clone());
        }
        if outcome.replayed {
            self.audit_simple(
                request,
                ctx,
                Some("import"),
                Some("hosts"),
                AuditOutcome::Replayed,
                None,
            );
        }
        Ok(DispatchOutcome {
            result: to_value("host import", &outcome.result)?,
            operation_id: None,
            replayed: outcome.replayed,
        })
    }

    fn settings_set(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SettingsSetParams = parse_params(&request.method, &request.params)?;
        let normalized = validate_setting_value(&params.key, &params.value)?;
        self.validate_sensitive_setting(&params.key, &normalized)?;
        if !request.dry_run {
            let cached: Option<SettingItem> = self.lookup_cached(request)?;
            if let Some(cached) = cached {
                self.audit_simple(
                    request,
                    ctx,
                    Some("setting"),
                    Some(&params.key),
                    AuditOutcome::Replayed,
                    None,
                );
                return Ok(DispatchOutcome {
                    result: to_value("setting", &cached)?,
                    operation_id: None,
                    replayed: true,
                });
            }
        }
        if request.dry_run {
            let def = definition(&params.key)
                .ok_or_else(|| SkeinError::not_found(format!("unknown setting: {}", params.key)))?;
            let item = build_item(&def, Some((normalized, Utc::now())));
            self.audit_simple(
                request,
                ctx,
                Some("setting"),
                Some(&params.key),
                AuditOutcome::DryRun,
                Some(json!({ "key": params.key })),
            );
            return Ok(DispatchOutcome {
                result: to_value("setting", &item)?,
                operation_id: None,
                replayed: false,
            });
        }
        let meta = mutation_context(request, ctx).meta(&request.method);
        let outcome = self.store.set_setting(
            &request.method,
            &SettingsSetParams {
                key: params.key.clone(),
                value: normalized,
            },
            &meta,
        )?;
        if let Some(event) = &outcome.event {
            self.events.publish(event.clone());
        }
        if outcome.replayed {
            self.audit_simple(
                request,
                ctx,
                Some("setting"),
                Some(&params.key),
                AuditOutcome::Replayed,
                None,
            );
        }
        Ok(DispatchOutcome {
            result: to_value("setting", &outcome.value)?,
            operation_id: None,
            replayed: outcome.replayed,
        })
    }

    fn validate_sensitive_setting(&self, key: &str, value: &Value) -> SkeinResult<()> {
        if key != setting_keys::PROXY_DEFAULT_CREDENTIAL_REF || value.is_null() {
            return Ok(());
        }
        let raw = value.as_str().ok_or_else(|| {
            SkeinError::validation(format!("{key} must be null or a credential_ref"))
        })?;
        let reference = skein_types::CredentialRef::parse(raw).map_err(|_| {
            SkeinError::validation(format!("{key} must be an opaque credential_ref"))
        })?;
        let metadata = self.vault.metadata(&reference)?;
        if metadata.kind != skein_types::CredentialKind::ProxyPassword {
            return Err(SkeinError::validation(format!(
                "{key} must reference a proxy_password credential"
            )));
        }
        Ok(())
    }

    fn audit_export(&self, request: &Request) -> SkeinResult<DispatchOutcome> {
        let mut query: AuditQuery = parse_params(&request.method, &request.params)?;
        if request.params.get("limit").is_none() {
            query.limit = 1_000;
        }
        let list: AuditList = self.store.list_audit(&query)?;
        Ok(DispatchOutcome {
            result: to_value("audit export", &list)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn sftp_start(
        &self,
        request: &Request,
        ctx: &RequestContext,
        direction: TransferDirection,
    ) -> SkeinResult<DispatchOutcome> {
        if !request.dry_run {
            let cached: Option<Operation> = self.lookup_cached(request)?;
            if let Some(cached) = cached {
                self.audit_simple(
                    request,
                    ctx,
                    Some("operation"),
                    Some(cached.id.as_str()),
                    AuditOutcome::Replayed,
                    None,
                );
                return Ok(DispatchOutcome {
                    operation_id: Some(cached.id.clone()),
                    result: to_value("operation", &cached)?,
                    replayed: true,
                });
            }
        }

        let preview = match direction {
            TransferDirection::Put => {
                let params: SftpPutParams = parse_params(&request.method, &request.params)?;
                self.operations.preview_sftp_put(&params)?
            }
            TransferDirection::Get => {
                let params: SftpGetParams = parse_params(&request.method, &request.params)?;
                self.operations.preview_sftp_get(&params)?
            }
        };
        let details = json!({
            "direction": direction.as_str(),
            "max_bytes": preview.max_bytes,
            "chunk_size_bytes": preview.chunk_size_bytes,
            "verify": preview.verify.as_str(),
            "resume": preview.resume,
            "overwrite": preview.overwrite,
            "rate_limit_bps": preview.rate_limit_bps,
        });
        if request.dry_run {
            let mut value = to_value("sftp preview", &preview)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("dry_run".to_owned(), Value::Bool(true));
            }
            self.audit_simple(
                request,
                ctx,
                Some("sftp"),
                None,
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }

        let operation = match direction {
            TransferDirection::Put => {
                let params: SftpPutParams = parse_params(&request.method, &request.params)?;
                self.operations.start_sftp_put(params, request.id.clone())?
            }
            TransferDirection::Get => {
                let params: SftpGetParams = parse_params(&request.method, &request.params)?;
                self.operations.start_sftp_get(params, request.id.clone())?
            }
        };
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        self.save_cached(request, &operation)?;
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    async fn sftp_list(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SftpListParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            let preview = self.operations.preview_sftp_list(&params)?;
            let mut value = to_value("sftp list preview", &preview)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("dry_run".to_owned(), Value::Bool(true));
            }
            let resource_id = preview
                .host_id
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| preview.session_id.as_ref().map(ToString::to_string));
            self.audit_simple(
                request,
                ctx,
                Some("sftp"),
                resource_id.as_deref(),
                AuditOutcome::DryRun,
                Some(json!({
                    "path": preview.path,
                    "max_entries": preview.max_entries,
                    "timeout_ms": preview.timeout_ms,
                })),
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }

        let requested_timeout_ms = params.timeout_ms;
        let result = self.operations.list_sftp(params).await?;
        let resource_id = result
            .host_id
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| result.session_id.as_ref().map(ToString::to_string));
        let details = json!({
            "path": result.path,
            "returned_entries": result.returned_entries,
            "total_entries": result.total_entries,
            "truncated": result.truncated,
            "max_entries": result.max_entries,
            "timeout_ms": requested_timeout_ms,
        });
        let value = to_value("sftp list", &result)?;
        self.audit_simple(
            request,
            ctx,
            Some("sftp"),
            resource_id.as_deref(),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: None,
            replayed: false,
        })
    }

    async fn sftp_mkdir(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: SftpMkdirParams = parse_params(&request.method, &request.params)?;
        if !request.dry_run
            && let Some(cached) = self.lookup_cached::<SftpMkdirResult>(request)?
        {
            let resource_id = cached
                .host_id
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| cached.session_id.as_ref().map(ToString::to_string));
            self.audit_simple(
                request,
                ctx,
                Some("sftp"),
                resource_id.as_deref(),
                AuditOutcome::Replayed,
                Some(json!({ "path": cached.path })),
            );
            return Ok(DispatchOutcome {
                result: to_value("sftp mkdir", &cached)?,
                operation_id: None,
                replayed: true,
            });
        }
        let result = if request.dry_run {
            SftpMkdirResult {
                host_id: params.host_id.clone(),
                session_id: params.session_id.clone(),
                path: params.path.clone(),
            }
        } else {
            self.operations.mkdir_sftp(params).await?
        };
        if !request.dry_run {
            self.save_cached(request, &result)?;
        }
        let value = to_value("sftp mkdir", &result)?;
        let resource_id = result
            .host_id
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| result.session_id.as_ref().map(ToString::to_string));
        self.audit_simple(
            request,
            ctx,
            Some("sftp"),
            resource_id.as_deref(),
            if request.dry_run {
                AuditOutcome::DryRun
            } else {
                AuditOutcome::Success
            },
            Some(json!({ "path": result.path })),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_connect(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkConnectParams = parse_params(&request.method, &request.params)?;
        let cached: Option<Operation> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("operation"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                operation_id: Some(cached.id.clone()),
                result: to_value("operation", &cached)?,
                replayed: true,
            });
        }
        let stored = self.network.validate_connect(&params)?;
        let requires_mesh_group = !params.selected_node_ids.is_empty();
        let details = json!({
            "network_id": params.network_id,
            "node_name": params.node_name,
            "coordination_url": params.coordination_url,
            "relay_url": params.relay_url,
            "direct_mode": params.direct_mode,
            "enable_tun": params.enable_tun,
            "auto_connect": params.auto_connect,
            "service_proxies": params.service_proxies,
            "selected_node_ids": params.selected_node_ids,
            "network_group": params.network_group,
            "requires_mesh_group": requires_mesh_group,
            "requires_enrollment": params.enrollment_token.is_some(),
        });
        if request.dry_run {
            let preview = json!({
                "dry_run": true,
                "action": "network.connect",
                "network_id": stored.network_id,
                "node_name": stored.node_name,
                "coordination_url": stored.coordination_url,
                "relay_url": stored.relay_url,
                "direct_mode": stored.direct_mode,
                "enable_tun": stored.enable_tun,
                "auto_connect": stored.auto_connect,
                "service_proxies": stored.service_proxies,
                "selected_node_ids": params.selected_node_ids,
                "network_group": params.network_group,
                "requires_mesh_group": requires_mesh_group,
                "requires_enrollment": params.enrollment_token.is_some(),
            });
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                Some(stored.network_id.as_str()),
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: preview,
                operation_id: None,
                replayed: false,
            });
        }
        let mesh_group = self.network.ensure_mesh_group(&params).await?;
        let operation = self.operations.start_network_connect(
            Arc::clone(&self.network),
            params,
            request.id.clone(),
        )?;
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        self.save_cached(request, &operation)?;
        let mut details = details;
        if let (Some(object), Some(group)) = (details.as_object_mut(), mesh_group.as_ref()) {
            object.insert("mesh_group_id".to_owned(), json!(group.id));
            object.insert("mesh_group".to_owned(), json!(group.name));
            object.insert(
                "mesh_group_node_count".to_owned(),
                json!(group.node_ids.len()),
            );
        }
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    async fn network_disconnect(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        ensure_empty_params(&request.method, &request.params)?;
        if request.dry_run {
            let status = self.network.status();
            let mut value = to_value("network status", &status)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("dry_run".to_owned(), Value::Bool(true));
            }
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                status.network_id.as_ref().map(|id| id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }
        let status = self.network.disconnect().await?;
        let resource_id = status.network_id.as_ref().map(|id| id.to_string());
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            resource_id.as_deref(),
            AuditOutcome::Success,
            None,
        );
        Ok(DispatchOutcome {
            result: to_value("network status", &status)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_token_create(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkTokenCreateParams = parse_params(&request.method, &request.params)?;
        if params.ttl_seconds == 0 || params.ttl_seconds > 3600 {
            return Err(SkeinError::validation(
                "ttl_seconds must be between 1 and 3600",
            ));
        }
        if request.dry_run {
            let preview = json!({
                "dry_run": true,
                "action": "network.token.create",
                "server_url": params.server_url,
                "network_id": params.network_id,
                "tenant_id": params.tenant_id,
                "node_name": params.node_name,
                "ttl_seconds": params.ttl_seconds,
            });
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                Some(params.network_id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "tenant_id": params.tenant_id,
                    "ttl_seconds": params.ttl_seconds,
                })),
            );
            return Ok(DispatchOutcome {
                result: preview,
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.token_create(params.clone()).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network_token"),
            Some(&result.token_id),
            AuditOutcome::Success,
            Some(json!({
                "network_id": result.network_id,
                "tenant_id": result.tenant_id,
                "expires_at": result.expires_at,
                "max_uses": result.max_uses,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network token", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_server_nodes(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkServerNodesParams = parse_params(&request.method, &request.params)?;
        let result = self.network.server_nodes(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            Some(result.network_id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "action": "network.server.nodes",
                "node_count": result.items.len(),
                "online_count": result.items.iter().filter(|node| node.online).count(),
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network server nodes", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn network_server_list(&self, request: &Request) -> SkeinResult<DispatchOutcome> {
        ensure_empty_params(&request.method, &request.params)?;
        let result = self.network.list_network_servers()?;
        Ok(DispatchOutcome {
            result: to_value("network server list", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn network_server_create(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkServerCreateParams = parse_params(&request.method, &request.params)?;
        self.network.validate_network_server_create(&params)?;
        let preview = json!({
            "dry_run": true,
            "action": "network.server.create",
            "name": params.name.trim(),
            "coordination_url": params.coordination_url.trim(),
            "relay_url": params.relay_url.as_deref().map(str::trim).filter(|value| !value.is_empty()),
            "network_id": params.network_id,
            "admin_configured": params.admin_url.as_deref().is_some_and(|value| !value.trim().is_empty()),
        });
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_server"),
                None,
                AuditOutcome::DryRun,
                Some(json!({
                    "name": params.name.trim(),
                    "network_id": params.network_id,
                    "admin_configured": params.admin_url.as_deref().is_some_and(|value| !value.trim().is_empty()),
                })),
            );
            return Ok(DispatchOutcome {
                result: preview,
                operation_id: None,
                replayed: false,
            });
        }
        let server = self.network.create_network_server(params)?;
        self.audit_simple(
            request,
            ctx,
            Some("network_server"),
            Some(server.id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "name": server.name,
                "coordination_url": server.coordination_url,
                "relay_url": server.relay_url,
                "network_id": server.network_id,
                "admin_configured": server.admin_url.is_some(),
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network server", &server)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn network_server_update(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkServerUpdateParams = parse_params(&request.method, &request.params)?;
        self.network.validate_network_server_update(&params)?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_server"),
                Some(params.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "name": params.name.trim(),
                    "network_id": params.network_id,
                    "admin_configured": params.admin_url.as_deref().is_some_and(|value| !value.trim().is_empty()),
                })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.server.update",
                    "id": params.id,
                    "name": params.name.trim(),
                    "coordination_url": params.coordination_url.trim(),
                    "relay_url": params.relay_url.as_deref().map(str::trim).filter(|value| !value.is_empty()),
                    "network_id": params.network_id,
                    "admin_configured": params.admin_url.as_deref().is_some_and(|value| !value.trim().is_empty()),
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let server = self.network.update_network_server(params)?;
        self.audit_simple(
            request,
            ctx,
            Some("network_server"),
            Some(server.id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "name": server.name,
                "coordination_url": server.coordination_url,
                "relay_url": server.relay_url,
                "network_id": server.network_id,
                "admin_configured": server.admin_url.is_some(),
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network server", &server)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn network_server_delete(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkServerIdParams = parse_params(&request.method, &request.params)?;
        let existing = self
            .network
            .get_network_server(&params.id)?
            .ok_or_else(|| {
                SkeinError::not_found(format!("network server {} not found", params.id))
            })?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_server"),
                Some(existing.id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({ "name": existing.name })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.server.delete",
                    "id": existing.id,
                    "name": existing.name,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.delete_network_server(&params.id)?;
        self.audit_simple(
            request,
            ctx,
            Some("network_server"),
            Some(result.id.as_str()),
            AuditOutcome::Success,
            Some(json!({ "name": existing.name, "deleted": result.deleted })),
        );
        Ok(DispatchOutcome {
            result: to_value("network server delete", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn network_server_deploy(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkServerDeployParams = parse_params(&request.method, &request.params)?;
        let host = self.hosts.get(&params.host_id)?;
        let cached: Option<Operation> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("operation"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                operation_id: Some(cached.id.clone()),
                result: to_value("operation", &cached)?,
                replayed: true,
            });
        }
        let metadata = crate::server_deploy::validate_server_deploy_request(&params)?;
        let full_preview = if request.dry_run {
            Some(crate::server_deploy::validate_server_deploy_params(
                &params,
            )?)
        } else {
            None
        };
        let network_name = crate::server_deploy::normalized_network_name(&params);
        let details = json!({
            "host_id": host.id,
            "name": params.name.trim(),
            "public_host": params.public_host.trim(),
            "network_name": network_name,
            "port": params.port,
            "relay_port": params.relay_port,
            "force": params.force,
            "binary_bytes": metadata.binary_bytes,
            "binary_arch": metadata.binary_arch,
            "binary_sha256": full_preview.as_ref().map(|preview| preview.binary_sha256.clone()),
        });
        if request.dry_run {
            let preview = full_preview.expect("dry-run preview was computed");
            self.audit_simple(
                request,
                ctx,
                Some("host"),
                Some(host.id.as_str()),
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.server.deploy",
                    "host_id": host.id,
                    "name": params.name.trim(),
                    "public_host": params.public_host.trim(),
                    "network_name": network_name,
                    "port": params.port,
                    "relay_port": params.relay_port,
                    "force": params.force,
                    "binary_bytes": preview.binary_bytes,
                    "binary_sha256": preview.binary_sha256,
                    "binary_arch": preview.binary_arch,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let operation = self.operations.start_network_server_deploy(
            host.clone(),
            params,
            request.id.clone(),
            Arc::clone(&self.network),
        )?;
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        self.save_cached(request, &operation)?;
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    async fn network_group_create(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkGroupCreateParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_group"),
                None,
                AuditOutcome::DryRun,
                Some(json!({
                    "action": "network.group.create",
                    "network_id": &params.network_id,
                    "name": &params.name,
                    "node_count": params.node_ids.len(),
                    "all_nodes": params.all_nodes,
                })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.group.create",
                    "network_id": &params.network_id,
                    "name": &params.name,
                    "node_ids": &params.node_ids,
                    "all_nodes": params.all_nodes,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.group_create(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network_group"),
            Some(result.id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "network_id": &result.network_id,
                "name": &result.name,
                "node_count": result.node_ids.len(),
                "all_nodes": result.all_nodes,
                "revision": result.revision,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network group", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_group_list(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkGroupListParams = parse_params(&request.method, &request.params)?;
        let network_id = params.network_id.clone();
        let result = self.network.group_list(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            Some(network_id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "action": "network.group.list",
                "group_count": result.items.len(),
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network group list", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_group_update(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkGroupUpdateParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_group"),
                Some(params.group_id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "action": "network.group.update",
                    "network_id": &params.network_id,
                    "name": &params.name,
                    "node_count": params.node_ids.as_ref().map(Vec::len),
                    "all_nodes": params.all_nodes,
                    "expected_revision": params.expected_revision,
                })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.group.update",
                    "network_id": &params.network_id,
                    "group_id": &params.group_id,
                    "name": &params.name,
                    "node_ids": &params.node_ids,
                    "all_nodes": params.all_nodes,
                    "expected_revision": params.expected_revision,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.group_update(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network_group"),
            Some(result.id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "network_id": &result.network_id,
                "name": &result.name,
                "node_count": result.node_ids.len(),
                "all_nodes": result.all_nodes,
                "revision": result.revision,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("network group", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_group_delete(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkGroupDeleteParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("network_group"),
                Some(params.group_id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({
                    "action": "network.group.delete",
                    "network_id": &params.network_id,
                    "expected_revision": params.expected_revision,
                })),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.group.delete",
                    "network_id": &params.network_id,
                    "group_id": &params.group_id,
                    "expected_revision": params.expected_revision,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.group_delete(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("network_group"),
            Some(result.group_id.as_str()),
            AuditOutcome::Success,
            Some(json!({ "deleted": result.deleted })),
        );
        Ok(DispatchOutcome {
            result: to_value("network group delete", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn node_enroll(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NodeEnrollParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            skein_agent::validate_endpoint_url("coordination_url", &params.coordination_url)?;
            let preview = json!({
                "dry_run": true,
                "action": "node.enroll",
                "network_id": params.network_id,
                "node_name": params.node_name,
                "coordination_url": params.coordination_url,
            });
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                Some(params.network_id.as_str()),
                AuditOutcome::DryRun,
                Some(json!({ "node_name": params.node_name })),
            );
            return Ok(DispatchOutcome {
                result: preview,
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.enroll_local(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("node"),
            Some(result.node_id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "network_id": result.network.network_id,
                "virtual_ip": result.virtual_ip,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("node enrollment", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn node_deploy(&self, request: &Request, ctx: &RequestContext) -> SkeinResult<DispatchOutcome> {
        let params: NodeDeployParams = parse_params(&request.method, &request.params)?;
        let cached: Option<Operation> = self.lookup_cached(request)?;
        if let Some(cached) = cached {
            self.audit_simple(
                request,
                ctx,
                Some("operation"),
                Some(cached.id.as_str()),
                AuditOutcome::Replayed,
                None,
            );
            return Ok(DispatchOutcome {
                operation_id: Some(cached.id.clone()),
                result: to_value("operation", &cached)?,
                replayed: true,
            });
        }
        let host = self.hosts.get(&params.host_id)?;
        let metadata = crate::deploy::validate_deploy_request(&params)?;
        let full_preview = if request.dry_run {
            Some(crate::deploy::validate_deploy_params(&params)?)
        } else {
            None
        };
        let binary_sha256 = full_preview
            .as_ref()
            .map(|preview| preview.binary_sha256.clone());
        let details = json!({
            "host_id": host.id,
            "node_name": params.node_name,
            "service_mode": params.service_mode,
            "coordination_url": params.coordination_url,
            "relay_url": params.relay_url,
            "enable_tun": params.enable_tun,
            "direct_mode": params.direct_mode,
            "binary_bytes": metadata.binary_bytes,
            "binary_sha256": binary_sha256,
            "force_install": params.force_install,
            "single_binary": params.single_binary,
            "service_proxies": params.service_proxies,
        });
        if request.dry_run {
            let preview = full_preview.expect("dry-run preview was computed");
            self.audit_simple(
                request,
                ctx,
                Some("host"),
                Some(host.id.as_str()),
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "node.deploy",
                    "host_id": host.id,
                    "node_name": params.node_name,
                    "service_mode": params.service_mode,
                    "binary_bytes": preview.binary_bytes,
                    "binary_sha256": preview.binary_sha256,
                    "enable_tun": params.enable_tun,
                    "direct_mode": params.direct_mode,
                    "force_install": params.force_install,
                    "single_binary": params.single_binary,
                    "service_proxies": params.service_proxies,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let operation = self
            .operations
            .start_node_deploy(params, request.id.clone())?;
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        self.save_cached(request, &operation)?;
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(details),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    fn node_install_command(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NodeInstallCommandParams = parse_params(&request.method, &request.params)?;
        let result = self.network.install_command(&params)?;
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            Some(params.network_id.as_str()),
            if request.dry_run {
                AuditOutcome::DryRun
            } else {
                AuditOutcome::Success
            },
            Some(json!({
                "platform": result.platform,
                "node_name": params.node_name,
                "agent_binary_path": params.agent_binary_path,
                "service_proxies": params.service_proxies,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("node install command", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn network_test(
        &self,
        request: &Request,
        _ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NetworkTestParams = parse_params(&request.method, &request.params)?;
        self.network.validate_test(&params)?;
        self.network.validate_test_ca(&params)?;
        if request.dry_run {
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "network.test",
                    "coordination_url": params.coordination_url.trim(),
                    "relay_url": params.relay_url,
                    "failover_coordination_urls": params.failover_coordination_urls,
                    "failover_relay_urls": params.failover_relay_urls,
                    "timeout_ms": params.timeout_ms.unwrap_or(10_000),
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.test_server(&params).await?;
        Ok(DispatchOutcome {
            result: to_value("network test", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn node_agent_export(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NodeAgentExportParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            let plan = self.network.plan_agent_export(&params)?;
            let details = json!({
                "platform": plan.platform,
                "node_name": plan.node_name,
                "binary_path": plan.target_path,
                "source_binary_path": plan.source_binary_path,
                "directory": plan.directory,
                "file_name": plan.file_name,
                "binary_bytes": plan.binary_bytes,
                "binary_sha256": plan.binary_sha256,
                "service_proxies": params.service_proxies,
            });
            self.audit_simple(
                request,
                ctx,
                Some("network"),
                Some(params.network_id.as_str()),
                AuditOutcome::DryRun,
                Some(details),
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "node.agent.export",
                    "platform": plan.platform,
                    "binary_path": plan.target_path,
                    "source_binary_path": plan.source_binary_path,
                    "directory": plan.directory,
                    "file_name": plan.file_name,
                    "binary_bytes": plan.binary_bytes,
                    "binary_sha256": plan.binary_sha256,
                    "network_id": params.network_id,
                    "node_name": plan.node_name,
                    "default_data_dir": plan.default_data_dir,
                    "log_file_hint": plan.log_file_hint,
                    "stop_command_hint": plan.stop_command_hint,
                    "service_proxies": params.service_proxies,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.export_agent(&params)?;
        self.audit_simple(
            request,
            ctx,
            Some("network"),
            Some(params.network_id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "platform": result.platform,
                "node_name": result.node_name,
                "binary_path": result.binary_path,
                "source_binary_path": result.source_binary_path,
                "directory": result.directory,
                "file_name": result.file_name,
                "binary_bytes": result.binary_bytes,
                "binary_sha256": result.binary_sha256,
                "service_proxies": params.service_proxies,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("node agent export", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    async fn node_revoke(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: NodeRevokeParams = parse_params(&request.method, &request.params)?;
        if request.dry_run {
            self.audit_simple(
                request,
                ctx,
                Some("node"),
                Some(params.node_id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
            return Ok(DispatchOutcome {
                result: json!({
                    "dry_run": true,
                    "action": "node.revoke",
                    "node_id": params.node_id,
                    "server_url": params.server_url,
                }),
                operation_id: None,
                replayed: false,
            });
        }
        let result = self.network.node_revoke(params).await?;
        self.audit_simple(
            request,
            ctx,
            Some("node"),
            Some(result.node_id.as_str()),
            AuditOutcome::Success,
            Some(json!({
                "revoked": result.revoked,
                "revoked_at": result.revoked_at,
            })),
        );
        Ok(DispatchOutcome {
            result: to_value("node revoke", &result)?,
            operation_id: None,
            replayed: false,
        })
    }

    fn lookup_cached<T: DeserializeOwned>(&self, request: &Request) -> SkeinResult<Option<T>> {
        if request.dry_run {
            return Ok(None);
        }
        let Some(key) = &request.idempotency_key else {
            return Ok(None);
        };
        let hash = request_hash(&request.method, &request.params);
        match self
            .store
            .lookup_idempotency_record(key, &request.method, &hash)?
        {
            Some(value) => serde_json::from_value(value).map(Some).map_err(|error| {
                SkeinError::internal(format!("stored idempotent result is invalid: {error}"))
            }),
            None => Ok(None),
        }
    }

    fn save_cached<T: Serialize>(&self, request: &Request, value: &T) -> SkeinResult<()> {
        if request.dry_run {
            return Ok(());
        }
        let Some(key) = &request.idempotency_key else {
            return Ok(());
        };
        let hash = request_hash(&request.method, &request.params);
        let value = to_value("idempotent result", value)?;
        self.store
            .save_idempotency_record(key, &request.method, &hash, &value)
    }

    async fn host_test_connection(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let params: HostIdParams = parse_params(&request.method, &request.params)?;
        let host = self.hosts.get(&params.id)?;
        if request.dry_run {
            let value = json!({
                "dry_run": true,
                "host_id": host.id,
                "target": format!("{}:{}", host.hostname, host.port),
                "connect_timeout_ms": host.connect_timeout_ms,
            });
            self.audit_simple(
                request,
                ctx,
                Some("host"),
                Some(host.id.as_str()),
                AuditOutcome::DryRun,
                None,
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: false,
            });
        }

        let hash = request_hash(&request.method, &request.params);
        if let Some(key) = &request.idempotency_key
            && let Some(cached) =
                self.store
                    .lookup_idempotency_record(key, &request.method, &hash)?
        {
            let operation: Operation = serde_json::from_value(cached).map_err(|error| {
                SkeinError::internal(format!(
                    "stored idempotent operation result is invalid: {error}"
                ))
            })?;
            self.audit_simple(
                request,
                ctx,
                Some("operation"),
                Some(operation.id.as_str()),
                AuditOutcome::Replayed,
                Some(json!({ "host_id": host.id.as_str() })),
            );
            return Ok(DispatchOutcome {
                operation_id: Some(operation.id.clone()),
                result: to_value("operation", &operation)?,
                replayed: true,
            });
        }

        let operation = self
            .operations
            .start_test_connection(&host, request.id.clone())?;
        let operation_id = operation.id.clone();
        let value = to_value("operation", &operation)?;
        if let Some(key) = &request.idempotency_key {
            self.store
                .save_idempotency_record(key, &request.method, &hash, &value)?;
        }
        self.audit_simple(
            request,
            ctx,
            Some("operation"),
            Some(operation_id.as_str()),
            AuditOutcome::Success,
            Some(json!({ "host_id": host.id.as_str() })),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: Some(operation_id),
            replayed: false,
        })
    }

    async fn execute_batch(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> SkeinResult<DispatchOutcome> {
        let batch: BatchRequest = if request.params.is_null() {
            return Err(SkeinError::invalid_request(
                "batch.execute requires operations",
            ));
        } else if request.params.is_array() {
            BatchRequest {
                operations: serde_json::from_value(request.params.clone())
                    .map_err(|error| invalid_params(&request.method, error))?,
                stop_on_error: false,
            }
        } else {
            parse_params(&request.method, &request.params)?
        };
        if batch.operations.is_empty() {
            return Err(SkeinError::validation(
                "batch must contain at least one operation",
            ));
        }
        if batch.operations.len() > MAX_BATCH_OPERATIONS {
            return Err(SkeinError::validation(format!(
                "batch supports at most {MAX_BATCH_OPERATIONS} operations"
            )));
        }
        for (index, item) in batch.operations.iter().enumerate() {
            if !is_known_method(&item.method) {
                return Err(SkeinError::new(
                    ErrorCode::MethodNotFound,
                    format!("batch item {index} uses unknown method: {}", item.method),
                ));
            }
            if matches!(
                item.method.as_str(),
                methods::EVENT_SUBSCRIBE
                    | methods::EVENT_UNSUBSCRIBE
                    | methods::BATCH_EXECUTE
                    | methods::CREDENTIAL_IMPORT
                    | methods::CREDENTIAL_EXPORT
                    | methods::CREDENTIAL_IMPORT_BUNDLE
                    | methods::NETWORK_TOKEN_CREATE
                    | methods::NETWORK_SERVER_LIST
                    | methods::NETWORK_SERVER_CREATE
                    | methods::NETWORK_SERVER_UPDATE
                    | methods::NETWORK_SERVER_DELETE
                    | methods::NETWORK_SERVER_DEPLOY
                    | methods::NETWORK_SERVER_NODES
                    | methods::NETWORK_GROUP_CREATE
                    | methods::NETWORK_GROUP_LIST
                    | methods::NETWORK_GROUP_UPDATE
                    | methods::NETWORK_GROUP_DELETE
                    | methods::NODE_AGENT_EXPORT
            ) {
                return Err(SkeinError::validation(format!(
                    "batch item {index} uses a connection-scoped, secret-bearing, or nested method {}",
                    item.method
                )));
            }
        }

        let batch_hash = request_hash(&request.method, &request.params);
        if !request.dry_run
            && let Some(key) = &request.idempotency_key
            && let Some(cached) =
                self.store
                    .lookup_idempotency_record(key, &request.method, &batch_hash)?
        {
            let result: BatchResult = serde_json::from_value(cached).map_err(|error| {
                SkeinError::internal(format!(
                    "stored idempotent batch result is invalid: {error}"
                ))
            })?;
            let value = to_value("batch result", &result)?;
            self.audit_simple(
                request,
                ctx,
                Some("batch"),
                None,
                AuditOutcome::Replayed,
                Some(json!({
                    "succeeded": result.succeeded,
                    "failed": result.failed,
                })),
            );
            return Ok(DispatchOutcome {
                result: value,
                operation_id: None,
                replayed: true,
            });
        }

        let mut items = Vec::with_capacity(batch.operations.len());
        let mut succeeded = 0_u32;
        let mut failed = 0_u32;
        let mut stopped_early = false;
        for (index, item) in batch.operations.iter().enumerate() {
            let item_request = Request {
                id: RequestId::new(),
                method: item.method.clone(),
                params: item.params.clone(),
                dry_run: request.dry_run || item.dry_run,
                idempotency_key: item.idempotency_key.clone(),
            };
            match self.execute_request(&item_request, ctx).await {
                Ok(outcome) => {
                    succeeded += 1;
                    items.push(BatchItemResult {
                        index: index as u32,
                        ok: true,
                        result: Some(outcome.result),
                        error: None,
                        operation_id: outcome.operation_id,
                    });
                }
                Err(error) => {
                    failed += 1;
                    if is_audited_failure_method(&item.method) {
                        self.audit_failure(
                            &item_request.id,
                            &item.method,
                            ctx,
                            item.idempotency_key.as_deref(),
                            &error,
                        );
                    }
                    items.push(BatchItemResult {
                        index: index as u32,
                        ok: false,
                        result: None,
                        error: Some(error),
                        operation_id: None,
                    });
                    if batch.stop_on_error {
                        stopped_early = true;
                        break;
                    }
                }
            }
        }

        let result = BatchResult {
            items,
            succeeded,
            failed,
            stopped_early,
        };
        let value = to_value("batch result", &result)?;
        if !request.dry_run
            && let Some(key) = &request.idempotency_key
        {
            self.store
                .save_idempotency_record(key, &request.method, &batch_hash, &value)?;
        }
        self.audit_simple(
            request,
            ctx,
            Some("batch"),
            None,
            if request.dry_run {
                AuditOutcome::DryRun
            } else {
                AuditOutcome::Success
            },
            Some(json!({
                "succeeded": result.succeeded,
                "failed": result.failed,
                "stopped_early": result.stopped_early,
            })),
        );
        Ok(DispatchOutcome {
            result: value,
            operation_id: None,
            replayed: false,
        })
    }

    fn health(&self, ctx: &RequestContext) -> Health {
        let schema_version = self.store.schema_version().unwrap_or(0);
        let storage_ok = schema_version == CURRENT_SCHEMA_VERSION;
        Health {
            status: if storage_ok { "ok" } else { "degraded" }.to_owned(),
            version: VERSION.to_owned(),
            api_version: API_VERSION.to_owned(),
            protocol_version: ctx.protocol_version,
            pid: std::process::id(),
            uptime_s: self.started_at.elapsed().as_secs(),
            storage: StorageHealth {
                ok: storage_ok,
                schema_version,
            },
            active_connections: self.active_connections.load(Ordering::Relaxed),
            event_seq: self.store.event_seq().unwrap_or(0),
            running_operations: self.operations.running_count(),
            capabilities: self.capabilities.clone(),
            metrics_listen: self.metrics_listen.clone(),
        }
    }

    fn version_info(&self) -> VersionInfo {
        VersionInfo {
            product: PRODUCT_NAME.to_owned(),
            version: VERSION.to_owned(),
            api_version: API_VERSION.to_owned(),
            ipc_protocol_min: IPC_PROTOCOL_MIN,
            ipc_protocol_max: IPC_PROTOCOL_MAX,
            agent_protocol_min: AGENT_PROTOCOL_MIN,
            agent_protocol_max: AGENT_PROTOCOL_MAX,
            methods: methods::ALL
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            features: self.capabilities.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_simple(
        &self,
        request: &Request,
        ctx: &RequestContext,
        resource_type: Option<&str>,
        resource_id: Option<&str>,
        outcome: AuditOutcome,
        details: Option<Value>,
    ) {
        let entry = AuditEntry {
            id: AuditId::new(),
            ts: Utc::now(),
            request_id: Some(request.id.clone()),
            actor: ctx.actor.clone(),
            method: request.method.clone(),
            resource_type: resource_type.map(str::to_owned),
            resource_id: resource_id.map(str::to_owned),
            outcome,
            error_code: None,
            idempotency_key: request.idempotency_key.clone(),
            details,
        };
        if let Err(error) = self.store.record_audit(entry) {
            tracing::warn!(code = %error.code, "failed to record audit entry");
        }
    }

    fn audit_failure(
        &self,
        request_id: &RequestId,
        method: &str,
        ctx: &RequestContext,
        idempotency_key: Option<&str>,
        error: &SkeinError,
    ) {
        crate::diagnostics::record(
            "warn",
            "skein_daemon::dispatcher",
            &format!("{method} failed with {}", error.code),
        );
        let entry = AuditEntry {
            id: AuditId::new(),
            ts: Utc::now(),
            request_id: Some(request_id.clone()),
            actor: ctx.actor.clone(),
            method: method.to_owned(),
            resource_type: None,
            resource_id: None,
            outcome: AuditOutcome::Failure,
            error_code: Some(error.code),
            idempotency_key: idempotency_key.map(str::to_owned),
            details: Some(json!({ "retryable": error.retryable })),
        };
        if let Err(audit_error) = self.store.record_audit(entry) {
            tracing::warn!(code = %audit_error.code, "failed to record failure audit entry");
        }
    }
}

fn mutation_context(request: &Request, ctx: &RequestContext) -> MutationContext {
    MutationContext::new(
        request.id.clone(),
        ctx.actor.clone(),
        request.dry_run,
        request.idempotency_key.clone(),
        request_hash(&request.method, &request.params),
    )
}

fn to_value<T: Serialize>(context: &str, value: &T) -> SkeinResult<Value> {
    serde_json::to_value(value)
        .map_err(|error| SkeinError::internal(format!("failed to serialize {context}: {error}")))
}

fn parse_params<T: DeserializeOwned>(method: &str, params: &Value) -> SkeinResult<T> {
    let owned = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params.clone()
    };
    serde_json::from_value(owned).map_err(|error| invalid_params(method, error))
}

fn invalid_params(method: &str, error: serde_json::Error) -> SkeinError {
    SkeinError::invalid_request(format!("invalid params for {method}: {error}"))
}

fn ensure_empty_params(method: &str, params: &Value) -> SkeinResult<()> {
    if params.is_null() || params.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err(SkeinError::invalid_request(format!(
            "{method} does not accept params"
        )))
    }
}

fn is_known_method(method: &str) -> bool {
    methods::ALL.contains(&method)
}

fn is_audited_failure_method(method: &str) -> bool {
    is_mutating_method(method) || matches!(method, methods::SFTP_LIST | methods::CREDENTIAL_EXPORT)
}

fn is_mutating_method(method: &str) -> bool {
    matches!(
        method,
        methods::HOST_CREATE
            | methods::HOST_UPDATE
            | methods::HOST_DELETE
            | methods::HOST_TEST_CONNECTION
            | methods::HOST_IMPORT
            | methods::GROUP_CREATE
            | methods::GROUP_UPDATE
            | methods::GROUP_DELETE
            | methods::OPERATION_CANCEL
            | methods::CREDENTIAL_IMPORT
            | methods::CREDENTIAL_UPDATE
            | methods::CREDENTIAL_DELETE
            | methods::CREDENTIAL_ROTATE
            | methods::CREDENTIAL_IMPORT_BUNDLE
            | methods::SESSION_OPEN
            | methods::SESSION_SEND
            | methods::SESSION_RESIZE
            | methods::SESSION_CLOSE
            | methods::EXEC_START
            | methods::SFTP_PUT
            | methods::SFTP_GET
            | methods::SFTP_MKDIR
            | methods::SETTINGS_SET
            | methods::BATCH_EXECUTE
            | methods::NETWORK_CONNECT
            | methods::NETWORK_DISCONNECT
            | methods::NETWORK_SERVER_CREATE
            | methods::NETWORK_SERVER_UPDATE
            | methods::NETWORK_SERVER_DELETE
            | methods::NETWORK_SERVER_DEPLOY
            | methods::NETWORK_TOKEN_CREATE
            | methods::NETWORK_GROUP_CREATE
            | methods::NETWORK_GROUP_UPDATE
            | methods::NETWORK_GROUP_DELETE
            | methods::NODE_ENROLL
            | methods::NODE_DEPLOY
            | methods::NODE_AGENT_EXPORT
            | methods::NODE_REVOKE
            | methods::NETWORK_SET_DIRECT_MODE
            | methods::SERVICE_CREATE
            | methods::SERVICE_UPDATE
            | methods::SERVICE_DELETE
            | methods::FORWARD_CREATE
            | methods::FORWARD_UPDATE
            | methods::FORWARD_DELETE
            | methods::FORWARD_START
            | methods::FORWARD_STOP
    )
}

fn allows_idempotency(method: &str) -> bool {
    matches!(
        method,
        methods::HOST_CREATE
            | methods::HOST_UPDATE
            | methods::HOST_DELETE
            | methods::HOST_TEST_CONNECTION
            | methods::HOST_IMPORT
            | methods::GROUP_CREATE
            | methods::GROUP_UPDATE
            | methods::GROUP_DELETE
            | methods::OPERATION_CANCEL
            | methods::CREDENTIAL_UPDATE
            | methods::CREDENTIAL_DELETE
            | methods::CREDENTIAL_ROTATE
            | methods::CREDENTIAL_IMPORT_BUNDLE
            | methods::SESSION_OPEN
            | methods::SESSION_RESIZE
            | methods::SESSION_CLOSE
            | methods::EXEC_START
            | methods::SFTP_PUT
            | methods::SFTP_GET
            | methods::SFTP_MKDIR
            | methods::SETTINGS_SET
            | methods::BATCH_EXECUTE
            | methods::NETWORK_CONNECT
            | methods::NETWORK_SET_DIRECT_MODE
            | methods::NODE_DEPLOY
            | methods::NETWORK_SERVER_DEPLOY
            | methods::NODE_REVOKE
            | methods::SERVICE_CREATE
            | methods::SERVICE_UPDATE
            | methods::SERVICE_DELETE
            | methods::FORWARD_CREATE
            | methods::FORWARD_UPDATE
            | methods::FORWARD_DELETE
            | methods::FORWARD_START
            | methods::FORWARD_STOP
    )
}
