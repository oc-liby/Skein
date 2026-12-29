//! mTLS admin plane used by `skein network token create`, `skein node revoke`,
//! VIP administration, runtime configuration reload, draining, and rollout
//! controls. The admin CA is separate from the node CA, so a node certificate
//! can never administer the server.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::{
    ALPN_ADMIN, AdminConfigReloadResponse, AdminDrainRequest, AdminGroupCreateRequest,
    AdminGroupDeleteRequest, AdminGroupDeleteResponse, AdminGroupListRequest,
    AdminGroupListResponse, AdminGroupUpdateRequest, AdminInstanceSummary, AdminInstancesResponse,
    AdminNodeListRequest, AdminNodeListResponse, AdminNodeRevokeRequest, AdminNodeRevokeResponse,
    AdminRelaySummary, AdminRelaysResponse, AdminRolloutSetRequest, AdminRolloutSetResponse,
    AdminRolloutState, AdminStatusResponse, AdminTokenCreateRequest, AdminTokenCreateResponse,
    AdminTokenListResponse, AdminTokenRevokeRequest, AdminTokenSummary, AdminVipAllocateRequest,
    AdminVipReleaseRequest, MAX_CONTROL_FRAME_BYTES, ProtocolEnvelope, ProtocolResponse,
    admin as admin_kinds, read_json_frame, write_json_frame,
};
use skein_network::transport::{build_client_tls_config, build_server_tls_config, tls_acceptor};
use skein_network::vip::VirtualIpPool;
use skein_types::{
    ErrorCode, NetworkGroup, NetworkGroupId, NetworkId, NodeId, NodeState, SkeinError, SkeinResult,
    VirtualIpAllocation,
    version::{AGENT_PROTOCOL_MAX, VERSION},
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

use crate::bootstrap::ServerPaths;
use crate::ca_cutover::admin_trust_bundle;
use crate::config::ServerConfig;
use crate::coordination::CoordinationRuntime;
use crate::metrics::ServerMetrics;
use crate::runtime::RuntimeControl;
use crate::store::{EnrollmentTokenRecord, ServerStore};

pub struct AdminRuntime {
    tasks: StdMutex<Vec<JoinHandle<()>>>,
    #[allow(dead_code)]
    addr: Option<SocketAddr>,
    acceptor: Arc<RwLock<Arc<tokio_rustls::TlsAcceptor>>>,
}

impl AdminRuntime {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        config: Arc<ServerConfig>,
        paths: &ServerPaths,
        store: Arc<ServerStore>,
        coordination: Arc<CoordinationRuntime>,
        metrics: Arc<ServerMetrics>,
        control: Arc<RuntimeControl>,
        shutdown: watch::Receiver<bool>,
    ) -> SkeinResult<Option<Self>> {
        let Some(admin_listen) = config.rollout.admin_listen.clone() else {
            return Ok(None);
        };
        let addr: SocketAddr = admin_listen.parse().map_err(|_| {
            SkeinError::validation(format!("invalid rollout.admin_listen `{admin_listen}`"))
        })?;
        let acceptor = Arc::new(RwLock::new(Arc::new(build_admin_tls(paths)?)));
        let listener = TcpListener::bind(addr).await.map_err(|error| {
            SkeinError::unavailable(format!("cannot bind admin listener {addr}: {error}"))
        })?;
        let local_addr = listener.local_addr().ok();
        let pool = VirtualIpPool::parse(&config.network.cidr)?;
        let inner = Arc::new(AdminInner {
            store,
            coordination,
            metrics,
            control,
            pool,
        });
        let acceptor_state = Arc::clone(&acceptor);
        let mut stop = shutdown;
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, remote)) = accepted else { break; };
                        let acceptor = acceptor_state
                            .read()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        let inner = Arc::clone(&inner);
                        tokio::spawn(async move {
                            match acceptor.accept(stream).await {
                                Ok(tls_stream) => {
                                    if verify_admin_peer(&tls_stream) {
                                        handle_admin_connection(inner, tls_stream, remote).await;
                                    }
                                }
                                Err(error) => {
                                    tracing::debug!(%remote, %error, "admin TLS handshake failed");
                                }
                            }
                        });
                    }
                }
            }
        });
        Ok(Some(Self {
            tasks: StdMutex::new(vec![task]),
            addr: local_addr,
            acceptor,
        }))
    }

    pub fn reload_tls(&self, paths: &ServerPaths) -> SkeinResult<()> {
        let next = Arc::new(build_admin_tls(paths)?);
        let mut guard = self
            .acceptor
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next;
        Ok(())
    }

    pub async fn stop(&self) {
        let handles = self
            .tasks
            .lock()
            .ok()
            .map(|mut tasks| std::mem::take(&mut *tasks))
            .unwrap_or_default();
        for handle in handles {
            handle.abort();
            let _ = handle.await;
        }
    }
}

fn build_admin_tls(paths: &ServerPaths) -> SkeinResult<tokio_rustls::TlsAcceptor> {
    let cert_pem = std::fs::read_to_string(&paths.admin_server_cert).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read admin server certificate {}: {error}",
            paths.admin_server_cert.display()
        ))
    })?;
    let key_pem = std::fs::read_to_string(&paths.admin_server_key).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read admin server key {}: {error}",
            paths.admin_server_key.display()
        ))
    })?;
    let trusted_ca = admin_trust_bundle(paths)?;
    let tls =
        build_server_tls_config(&cert_pem, &key_pem, Some(&trusted_ca), &[ALPN_ADMIN], false)?;
    Ok(tls_acceptor(Arc::new(tls)))
}

struct AdminInner {
    store: Arc<ServerStore>,
    coordination: Arc<CoordinationRuntime>,
    metrics: Arc<ServerMetrics>,
    control: Arc<RuntimeControl>,
    pool: VirtualIpPool,
}

fn verify_admin_peer(stream: &tokio_rustls::server::TlsStream<TcpStream>) -> bool {
    let Some(certs) = stream.get_ref().1.peer_certificates() else {
        return false;
    };
    let Some(cert) = certs.first() else {
        return false;
    };
    match skein_network::crypto::common_name_from_der(cert.as_ref()) {
        Ok(name) => is_admin_common_name(&name),
        Err(_) => false,
    }
}

fn is_admin_common_name(name: &str) -> bool {
    matches!(name, "skein-admin" | "vela-admin")
}

async fn handle_admin_connection(
    inner: Arc<AdminInner>,
    stream: tokio_rustls::server::TlsStream<TcpStream>,
    remote: SocketAddr,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);
    loop {
        let envelope = match read_json_frame::<_, ProtocolEnvelope>(
            &mut reader,
            MAX_CONTROL_FRAME_BYTES,
        )
        .await
        {
            Ok(Some(envelope)) => envelope,
            Ok(None) => break,
            Err(error) => {
                let response = ProtocolResponse::failure("unknown", error);
                let _ = write_json_frame(&mut writer, &response).await;
                break;
            }
        };
        let message_id = envelope.message_id.clone();
        let response = match inner.dispatch(&envelope, remote).await {
            Ok(value) => ProtocolResponse::success(message_id.clone(), value)
                .unwrap_or_else(|error| ProtocolResponse::failure(message_id, error)),
            Err(error) => ProtocolResponse::failure(message_id, error),
        };
        if write_json_frame(&mut writer, &response).await.is_err() {
            break;
        }
    }
}

impl AdminInner {
    async fn dispatch(
        &self,
        envelope: &ProtocolEnvelope,
        remote: SocketAddr,
    ) -> SkeinResult<Value> {
        let settings = self.control.current_config();
        let network_id = settings.network.network_id.clone();
        let value = match envelope.kind.as_str() {
            admin_kinds::TOKEN_CREATE => {
                let request: AdminTokenCreateRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::new(
                        ErrorCode::NotFound,
                        "network_id does not match this server",
                    ));
                }
                if request.ttl_seconds == 0 || request.ttl_seconds > 3600 {
                    return Err(SkeinError::validation(
                        "ttl_seconds must be between 1 and 3600",
                    ));
                }
                if request.tenant_id.trim().is_empty() || request.tenant_id.len() > 64 {
                    return Err(SkeinError::validation("tenant_id must be 1-64 characters"));
                }
                let now = Utc::now();
                let (token_id, token, token_hash) = generate_enrollment_token();
                let record = EnrollmentTokenRecord {
                    token_id: token_id.clone(),
                    token_hash,
                    network_id: network_id.clone(),
                    tenant_id: request.tenant_id.clone(),
                    node_name: request.node_name.clone(),
                    max_uses: 1,
                    uses: 0,
                    expires_at: now + chrono::Duration::seconds(request.ttl_seconds as i64),
                    revoked: false,
                    created_at: now,
                };
                self.store.create_enrollment_token(&record)?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "token.create",
                    Some(&token_id),
                    "success",
                    Some(json!({
                        "network_id": network_id.clone(),
                        "tenant_id": request.tenant_id,
                        "ttl_seconds": request.ttl_seconds,
                    })),
                );
                to_value(AdminTokenCreateResponse {
                    token_id,
                    token,
                    network_id: network_id.clone(),
                    tenant_id: request.tenant_id,
                    expires_at: record.expires_at,
                    max_uses: 1,
                })?
            }
            admin_kinds::TOKEN_LIST => {
                let items = self
                    .store
                    .list_enrollment_tokens()?
                    .into_iter()
                    .map(|token| AdminTokenSummary {
                        token_id: token.token_id,
                        network_id: token.network_id,
                        tenant_id: token.tenant_id,
                        node_name: token.node_name,
                        max_uses: token.max_uses,
                        uses: token.uses,
                        expires_at: token.expires_at,
                        revoked: token.revoked,
                    })
                    .collect();
                to_value(AdminTokenListResponse { items })?
            }
            admin_kinds::TOKEN_REVOKE => {
                let request: AdminTokenRevokeRequest = envelope.parse_body()?;
                let revoked = self.store.revoke_enrollment_token(&request.token_id)?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "token.revoke",
                    Some(&request.token_id),
                    if revoked { "success" } else { "not_found" },
                    None,
                );
                json!({ "token_id": request.token_id, "revoked": revoked })
            }
            admin_kinds::NODE_LIST => {
                let request = if envelope.body.is_null() {
                    AdminNodeListRequest::default()
                } else {
                    envelope.parse_body::<AdminNodeListRequest>()?
                };
                if let Some(requested) = &request.network_id
                    && requested != &network_id
                {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let items = self.coordination.node_states()?;
                to_value(AdminNodeListResponse { items })?
            }
            admin_kinds::NODE_REVOKE => {
                let request: AdminNodeRevokeRequest = envelope.parse_body()?;
                let record = self.coordination.revoke_node(&request.node_id)?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "node.revoke",
                    Some(request.node_id.as_str()),
                    "success",
                    None,
                );
                to_value(AdminNodeRevokeResponse {
                    node_id: record.node_id,
                    revoked: record.revoked,
                    revoked_at: record.updated_at,
                })?
            }
            admin_kinds::GROUP_CREATE => {
                let request: AdminGroupCreateRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let group = self.store.create_network_group(
                    &network_id,
                    &request.name,
                    &request.node_ids,
                    request.all_nodes,
                )?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "group.create",
                    Some(group.id.as_str()),
                    "success",
                    Some(json!({
                        "network_id": &network_id,
                        "name": &group.name,
                        "node_count": group.node_ids.len(),
                        "all_nodes": group.all_nodes,
                    })),
                );
                self.coordination.notify_mesh_groups_changed();
                to_value(group)?
            }
            admin_kinds::GROUP_LIST => {
                let request = if envelope.body.is_null() {
                    AdminGroupListRequest { network_id: None }
                } else {
                    envelope.parse_body::<AdminGroupListRequest>()?
                };
                if let Some(requested) = &request.network_id
                    && requested != &network_id
                {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let items = self.store.list_network_groups(&network_id)?;
                to_value(AdminGroupListResponse { items })?
            }
            admin_kinds::GROUP_UPDATE => {
                let request: AdminGroupUpdateRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                if request.name.is_none()
                    && request.node_ids.is_none()
                    && request.all_nodes.is_none()
                {
                    return Err(SkeinError::validation(
                        "group update requires at least one of name, node_ids, or all_nodes",
                    ));
                }
                let group = self.store.update_network_group(
                    &network_id,
                    &request.group_id,
                    request.name.as_deref(),
                    request.node_ids.as_deref(),
                    request.all_nodes,
                    request.expected_revision,
                )?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "group.update",
                    Some(group.id.as_str()),
                    "success",
                    Some(json!({
                        "network_id": &network_id,
                        "name": &group.name,
                        "node_count": group.node_ids.len(),
                        "all_nodes": group.all_nodes,
                        "revision": group.revision,
                    })),
                );
                self.coordination.notify_mesh_groups_changed();
                to_value(group)?
            }
            admin_kinds::GROUP_DELETE => {
                let request: AdminGroupDeleteRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let deleted = self.store.delete_network_group(
                    &network_id,
                    &request.group_id,
                    request.expected_revision,
                )?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "group.delete",
                    Some(request.group_id.as_str()),
                    if deleted { "success" } else { "not_found" },
                    Some(json!({ "network_id": &network_id })),
                );
                self.coordination.notify_mesh_groups_changed();
                to_value(AdminGroupDeleteResponse {
                    group_id: request.group_id,
                    deleted,
                })?
            }
            admin_kinds::VIP_LIST => {
                let items = self.store.list_vip_allocations(&network_id)?;
                json!({ "items": items })
            }
            admin_kinds::VIP_ALLOCATE => {
                let request: AdminVipAllocateRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let preferred = request
                    .address
                    .as_deref()
                    .map(str::parse::<std::net::Ipv4Addr>)
                    .transpose()
                    .map_err(|error| {
                        SkeinError::validation(format!("invalid VIP address: {error}"))
                    })?;
                let allocation = self.store.allocate_vip(
                    &network_id,
                    &request.node_id,
                    preferred,
                    &self.pool,
                )?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "vip.allocate",
                    Some(&allocation.address),
                    "success",
                    Some(json!({ "node_id": request.node_id })),
                );
                to_value(allocation)?
            }
            admin_kinds::VIP_RELEASE => {
                let request: AdminVipReleaseRequest = envelope.parse_body()?;
                if request.network_id != network_id {
                    return Err(SkeinError::not_found(
                        "network_id does not match this server",
                    ));
                }
                let released = self.store.release_vip(&network_id, &request.node_id)?;
                let _ = self.store.record_audit(
                    &format!("admin:{remote}"),
                    "vip.release",
                    Some(request.node_id.as_str()),
                    if released { "success" } else { "not_found" },
                    None,
                );
                json!({ "node_id": request.node_id, "released": released })
            }
            admin_kinds::STATUS => {
                let states = self.coordination.node_states()?;
                let online_nodes = states.iter().filter(|node| node.online).count() as u32;
                let total_nodes = states.len() as u32;
                let (canary, percent) = self.coordination.canary_state();
                to_value(AdminStatusResponse {
                    role: settings.role,
                    network: settings.network.clone(),
                    online_nodes,
                    total_nodes,
                    active_relay_sessions: self
                        .metrics
                        .relay_active_sessions
                        .load(Ordering::Relaxed),
                    draining: self.metrics.draining.load(Ordering::Relaxed),
                    protocol_version: AGENT_PROTOCOL_MAX,
                    instance_id: Some(self.control.instance_id().to_owned()),
                    region: Some(settings.region.clone()),
                    version: Some(VERSION.to_owned()),
                    canary,
                    canary_traffic_percent: percent,
                    ready: self.metrics.ready.load(Ordering::Relaxed),
                    config_generation: self.control.generation(),
                    relay_directory: self.coordination.relay_directory(),
                })?
            }
            admin_kinds::CONFIG_RELOAD => {
                let report = self.control.reload_from_disk().await;
                let response = AdminConfigReloadResponse {
                    generation: report.generation,
                    reloaded: report.reloaded,
                    changed_fields: report.changed_fields,
                    restart_required: report.restart_required,
                    rejected_reason: report.rejected_reason,
                };
                to_value(response)?
            }
            admin_kinds::ROLLOUT_STATUS => to_value(self.control.rollout_state())?,
            admin_kinds::ROLLOUT_DRAIN => {
                let request: AdminDrainRequest = envelope.parse_body()?;
                self.control
                    .set_draining(!request.resume, request.reason.as_deref());
                to_value(self.control.rollout_state())?
            }
            admin_kinds::ROLLOUT_SET => {
                let request: AdminRolloutSetRequest = envelope.parse_body()?;
                let response = self.control.set_canary(
                    &request.instance_id,
                    request.canary,
                    request.canary_traffic_percent,
                )?;
                to_value(response)?
            }
            admin_kinds::INSTANCES_LIST => to_value(self.control.list_instances()?)?,
            admin_kinds::RELAYS_LIST => to_value(self.control.list_relays()?)?,
            other => {
                return Err(SkeinError::new(
                    ErrorCode::MethodNotFound,
                    format!("unknown admin method `{other}`"),
                ));
            }
        };
        Ok(value)
    }
}

fn to_value<T: serde::Serialize>(value: T) -> SkeinResult<Value> {
    serde_json::to_value(value)
        .map_err(|error| SkeinError::internal(format!("serialize admin response: {error}")))
}

/// Thin mTLS admin client used by the CLI and daemon.
pub struct AdminClient;

impl AdminClient {
    pub async fn call(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        kind: &str,
        body: Value,
    ) -> SkeinResult<Value> {
        let (_, host, port) =
            skein_network::protocol::parse_endpoint_url("server_url", server_url)?;
        let cert_pem = std::fs::read_to_string(admin_cert_file).map_err(|error| {
            SkeinError::unavailable(format!("cannot read admin certificate: {error}"))
        })?;
        let key_pem = std::fs::read_to_string(admin_key_file)
            .map_err(|error| SkeinError::unavailable(format!("cannot read admin key: {error}")))?;
        let ca_pem = std::fs::read_to_string(admin_ca_file)
            .map_err(|error| SkeinError::unavailable(format!("cannot read admin CA: {error}")))?;
        let tls = build_client_tls_config(&ca_pem, Some((&cert_pem, &key_pem)), &[ALPN_ADMIN])?;
        let connector = TlsConnector::from(Arc::new(tls));
        let server_name =
            rustls::pki_types::ServerName::try_from(host.clone()).map_err(|error| {
                SkeinError::validation(format!("invalid admin server name: {error}"))
            })?;
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect((host.as_str(), port)),
        )
        .await
        .map_err(|_| SkeinError::new(ErrorCode::Timeout, "admin connection timed out"))?
        .map_err(|error| {
            SkeinError::unavailable(format!("cannot connect to admin endpoint: {error}"))
        })?;
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            connector.connect(server_name, stream),
        )
        .await
        .map_err(|_| SkeinError::new(ErrorCode::Timeout, "admin TLS handshake timed out"))?
        .map_err(|error| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                format!("admin TLS handshake failed: {error}"),
            )
        })?;
        let (mut reader, mut writer) = tokio::io::split(stream);
        let envelope = ProtocolEnvelope::new(kind, body)?;
        let message_id = envelope.message_id.clone();
        write_json_frame(&mut writer, &envelope).await?;
        let response: ProtocolResponse = read_json_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
            .await?
            .ok_or_else(|| SkeinError::unavailable("admin server closed the connection"))?;
        if response.message_id != message_id {
            return Err(SkeinError::internal("admin response correlation mismatch"));
        }
        response.parse_result()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_token(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: NetworkId,
        tenant_id: &str,
        node_name: Option<String>,
        ttl_seconds: u64,
    ) -> SkeinResult<AdminTokenCreateResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::TOKEN_CREATE,
            json!({
                "network_id": network_id,
                "tenant_id": tenant_id,
                "node_name": node_name,
                "ttl_seconds": ttl_seconds,
            }),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid token response: {error}")))
    }

    pub async fn revoke_node(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        node_id: &NodeId,
    ) -> SkeinResult<AdminNodeRevokeResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::NODE_REVOKE,
            json!({ "node_id": node_id }),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid revoke response: {error}")))
    }

    pub async fn list_nodes(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<Vec<NodeState>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::NODE_LIST,
            json!({}),
        )
        .await?;
        let response: AdminNodeListResponse = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid node list response: {error}"))
        })?;
        Ok(response.items)
    }

    pub async fn list_nodes_for_network(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: &NetworkId,
    ) -> SkeinResult<Vec<NodeState>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::NODE_LIST,
            json!({ "network_id": network_id }),
        )
        .await?;
        let response: AdminNodeListResponse = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid node list response: {error}"))
        })?;
        Ok(response.items)
    }

    pub async fn list_groups(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: &NetworkId,
    ) -> SkeinResult<Vec<NetworkGroup>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::GROUP_LIST,
            json!({ "network_id": network_id }),
        )
        .await?;
        let response: AdminGroupListResponse = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid group list response: {error}"))
        })?;
        Ok(response.items)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_group(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: &NetworkId,
        name: &str,
        node_ids: &[NodeId],
        all_nodes: bool,
    ) -> SkeinResult<NetworkGroup> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::GROUP_CREATE,
            json!({
                "network_id": network_id,
                "name": name,
                "node_ids": node_ids,
                "all_nodes": all_nodes,
            }),
        )
        .await?;
        serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid group create response: {error}"))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_group(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: &NetworkId,
        group_id: &NetworkGroupId,
        name: Option<&str>,
        node_ids: Option<&[NodeId]>,
        all_nodes: Option<bool>,
        expected_revision: Option<u64>,
    ) -> SkeinResult<NetworkGroup> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::GROUP_UPDATE,
            json!({
                "network_id": network_id,
                "group_id": group_id,
                "name": name,
                "node_ids": node_ids,
                "all_nodes": all_nodes,
                "expected_revision": expected_revision,
            }),
        )
        .await?;
        serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid group update response: {error}"))
        })
    }

    pub async fn delete_group(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        network_id: &NetworkId,
        group_id: &NetworkGroupId,
        expected_revision: Option<u64>,
    ) -> SkeinResult<AdminGroupDeleteResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::GROUP_DELETE,
            json!({
                "network_id": network_id,
                "group_id": group_id,
                "expected_revision": expected_revision,
            }),
        )
        .await?;
        serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid group delete response: {error}"))
        })
    }

    pub async fn list_vips(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<Vec<VirtualIpAllocation>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::VIP_LIST,
            json!({}),
        )
        .await?;
        let items = value
            .get("items")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        serde_json::from_value(items)
            .map_err(|error| SkeinError::internal(format!("invalid VIP list response: {error}")))
    }

    pub async fn status(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<AdminStatusResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::STATUS,
            json!({}),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid status response: {error}")))
    }

    pub async fn reload_config(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<AdminConfigReloadResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::CONFIG_RELOAD,
            json!({}),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid reload response: {error}")))
    }

    pub async fn rollout_status(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<AdminRolloutState> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::ROLLOUT_STATUS,
            json!({}),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid rollout response: {error}")))
    }

    pub async fn set_draining(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        resume: bool,
        reason: Option<String>,
    ) -> SkeinResult<AdminRolloutState> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::ROLLOUT_DRAIN,
            json!({ "resume": resume, "reason": reason }),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid drain response: {error}")))
    }

    pub async fn set_canary(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
        instance_id: &str,
        canary: bool,
        percent: u8,
    ) -> SkeinResult<AdminRolloutSetResponse> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::ROLLOUT_SET,
            json!({
                "instance_id": instance_id,
                "canary": canary,
                "canary_traffic_percent": percent,
            }),
        )
        .await?;
        serde_json::from_value(value)
            .map_err(|error| SkeinError::internal(format!("invalid canary response: {error}")))
    }

    pub async fn list_instances(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<Vec<AdminInstanceSummary>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::INSTANCES_LIST,
            json!({}),
        )
        .await?;
        let response: AdminInstancesResponse = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid instance list response: {error}"))
        })?;
        Ok(response.items)
    }

    pub async fn list_relays(
        server_url: &str,
        admin_cert_file: &str,
        admin_key_file: &str,
        admin_ca_file: &str,
    ) -> SkeinResult<Vec<AdminRelaySummary>> {
        let value = Self::call(
            server_url,
            admin_cert_file,
            admin_key_file,
            admin_ca_file,
            admin_kinds::RELAYS_LIST,
            json!({}),
        )
        .await?;
        let response: AdminRelaysResponse = serde_json::from_value(value).map_err(|error| {
            SkeinError::internal(format!("invalid relay list response: {error}"))
        })?;
        Ok(response.items)
    }
}

/// Returns the admin endpoint URL derived from a configured admin listen
/// address and loopback/remote host.
pub fn admin_url(host: &str, admin_listen: &str) -> Option<String> {
    let addr: SocketAddr = admin_listen.parse().ok()?;
    Some(format!("https://{host}:{}", addr.port()))
}

#[cfg(test)]
mod tests {
    use super::is_admin_common_name;

    #[test]
    fn accepts_current_and_legacy_admin_common_names() {
        assert!(is_admin_common_name("skein-admin"));
        assert!(is_admin_common_name("vela-admin"));
        assert!(!is_admin_common_name("node"));
    }
}
