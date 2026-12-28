use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use ipnet::IpNet;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use skein_core::forward::{
    ForwardRuntimeConfig, RunningForward, check_local_port_available, start_forward,
};
use skein_core::settings::keys as setting_keys;
use skein_core::{HealthRepository, MutationContext, MutationOutcome};
use skein_store::SqliteStore;
use skein_types::{
    DeleteResult, ErrorCode, EventEnvelope, EventId, ForwardCreate, ForwardDeleteParams, ForwardId,
    ForwardIdParams, ForwardList, ForwardProtocol, ForwardSpec, ForwardStats, ForwardStatus,
    ForwardStatusParams, ForwardStatusSnapshot, ForwardTrafficEvent, ForwardTrafficSample,
    ForwardUpdate, ForwardView, NetworkId, NetworkRuntimeState, NetworkStatus, NodeId, PathKind,
    ServiceCreate, ServiceDeleteParams, ServiceId, ServiceList, ServicePatch, ServiceSpec,
    ServiceTargetBinding, ServiceUpdate, SkeinError, SkeinResult, TargetPolicy,
    events::topics,
    version::{
        DEFAULT_FORWARD_CONNECT_TIMEOUT_MS, DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S,
        MAX_FORWARD_IDLE_TIMEOUT_MS, MAX_FORWARD_MAX_CONNECTIONS, MIN_FORWARD_IDLE_TIMEOUT_MS,
        MIN_FORWARD_MAX_CONNECTIONS,
    },
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;

use crate::events::EventBus;
use crate::network::NetworkManager;

const CONNECTING_GRACE: Duration = Duration::from_secs(10);
const RETRY_BACKOFF: Duration = Duration::from_secs(2);
const TRAFFIC_INTERVAL: Duration = Duration::from_secs(1);

struct ForwardHistoryRecord {
    stats: ForwardStats,
    service_id: ServiceId,
    node_id: NodeId,
    recorded_at: Instant,
}

#[derive(Default)]
struct ForwardRuntimeState {
    running: HashMap<ForwardId, RunningForward>,
    connecting_since: HashMap<ForwardId, Instant>,
    retry_after: HashMap<ForwardId, Instant>,
    last_traffic: HashMap<ForwardId, (ForwardStats, Instant)>,
    last_history: HashMap<ForwardId, ForwardHistoryRecord>,
    monitor_stop: Option<watch::Sender<bool>>,
    monitor: Option<JoinHandle<()>>,
}

pub struct ForwardManager {
    store: Arc<SqliteStore>,
    network: Arc<NetworkManager>,
    events: EventBus,
    state: Mutex<ForwardRuntimeState>,
    mutation_lock: AsyncMutex<()>,
}

enum Readiness {
    Ready,
    Connecting,
    Blocked {
        status: ForwardStatus,
        error: SkeinError,
    },
}

impl ForwardManager {
    pub fn new(
        store: Arc<SqliteStore>,
        network: Arc<NetworkManager>,
        events: EventBus,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            network,
            events,
            state: Mutex::new(ForwardRuntimeState::default()),
            mutation_lock: AsyncMutex::new(()),
        })
    }

    pub fn start_monitor(self: &Arc<Self>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.monitor.is_some() {
            return;
        }
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let manager = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(250));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = ticker.tick() => {
                        if let Err(error) = manager.reconcile().await {
                            tracing::warn!(
                                code = %error.code,
                                message = %error.message,
                                "forward reconciliation failed"
                            );
                        }
                    }
                }
            }
        });
        state.monitor_stop = Some(stop_tx);
        state.monitor = Some(task);
    }

    pub async fn shutdown(&self) {
        let (stop, task) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.monitor_stop.take(), state.monitor.take())
        };
        if let Some(stop) = stop {
            let _ = stop.send(true);
        }
        if let Some(task) = task {
            let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        }
        let _lock = self.mutation_lock.lock().await;
        let running: Vec<(ForwardId, RunningForward)> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.running.drain().collect()
        };
        for (id, runtime) in running {
            self.record_final_sample(&id, &runtime);
            runtime.stop().await;
        }
    }

    pub fn list_services(&self) -> SkeinResult<ServiceList> {
        Ok(ServiceList {
            items: self.store.list_services()?,
        })
    }

    pub fn get_service(&self, id: &ServiceId) -> SkeinResult<ServiceSpec> {
        self.store.get_service(id)
    }

    pub fn create_service(
        &self,
        input: ServiceCreate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ServiceSpec>> {
        if let Some(replayed) = self.lookup_replay(ctx, "service.create")? {
            return Ok(replayed);
        }
        let name = validate_name("service name", &input.name)?;
        let target_ip = parse_ipv4("remote_virtual_ip", &input.remote_virtual_ip)?;
        validate_port(input.remote_port)?;
        validate_target_binding(&input.target_binding)?;
        let policy = normalize_policy(&input.policy)?;
        let network = self.network.status();
        validate_service_network(&network, &input.network_id, &input.node_id, target_ip)?;
        evaluate_policy(
            target_ip,
            input.remote_port,
            &network,
            &input.network_id,
            &policy,
        )?;
        if let Some(existing) = self.store.find_service_by_name(&input.network_id, &name)? {
            return Err(service_name_conflict(&name, &existing.id));
        }
        let now = Utc::now();
        let preview = ServiceSpec {
            id: ServiceId::new(),
            network_id: input.network_id,
            name,
            node_id: input.node_id,
            protocol: input.protocol,
            remote_virtual_ip: target_ip.to_string(),
            remote_port: input.remote_port,
            policy,
            target_binding: input.target_binding,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(preview, None));
        }
        let (created, event) = self.store.insert_service(&preview, Some(&ctx.request_id))?;
        self.events.publish(event);
        self.save_replay(ctx, "service.create", &created)?;
        Ok(MutationOutcome::fresh(created, None))
    }

    pub fn update_service(
        &self,
        input: ServiceUpdate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ServiceSpec>> {
        if let Some(replayed) = self.lookup_replay(ctx, "service.update")? {
            return Ok(replayed);
        }
        ensure_patch_present(
            "service.update",
            [
                input.patch.name.is_some(),
                input.patch.node_id.is_some(),
                input.patch.protocol.is_some(),
                input.patch.remote_virtual_ip.is_some(),
                input.patch.remote_port.is_some(),
                input.patch.policy.is_some(),
                input.patch.target_binding.is_some(),
            ],
        )?;
        let existing = self.store.get_service(&input.id)?;
        if existing.revision != input.expected_revision {
            return Err(revision_conflict(
                "service",
                input.expected_revision,
                existing.revision,
            ));
        }
        let ServicePatch {
            name,
            node_id,
            protocol,
            remote_virtual_ip,
            remote_port,
            policy,
            target_binding,
        } = input.patch;
        let name = validate_name("service name", name.as_deref().unwrap_or(&existing.name))?;
        let node_id = node_id.unwrap_or_else(|| existing.node_id.clone());
        let protocol = protocol.unwrap_or(existing.protocol);
        let target_ip = parse_ipv4(
            "remote_virtual_ip",
            remote_virtual_ip
                .as_deref()
                .unwrap_or(&existing.remote_virtual_ip),
        )?;
        let remote_port = remote_port.unwrap_or(existing.remote_port);
        validate_port(remote_port)?;
        let target_binding = target_binding.unwrap_or(existing.target_binding.clone());
        validate_target_binding(&target_binding)?;
        let policy = normalize_policy(policy.as_ref().unwrap_or(&existing.policy))?;
        let network = self.network.status();
        validate_service_network(&network, &existing.network_id, &node_id, target_ip)?;
        evaluate_policy(
            target_ip,
            remote_port,
            &network,
            &existing.network_id,
            &policy,
        )?;
        if let Some(conflict) = self
            .store
            .find_service_by_name(&existing.network_id, &name)?
            && conflict.id != existing.id
        {
            return Err(service_name_conflict(&name, &conflict.id));
        }
        let candidate = ServiceSpec {
            id: existing.id.clone(),
            network_id: existing.network_id.clone(),
            name,
            node_id,
            protocol,
            remote_virtual_ip: target_ip.to_string(),
            remote_port,
            policy,
            target_binding,
            revision: existing.revision + 1,
            created_at: existing.created_at,
            updated_at: Utc::now(),
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(candidate, None));
        }
        let (updated, event) = self.store.update_service(
            &candidate,
            input.expected_revision,
            Some(&ctx.request_id),
        )?;
        self.events.publish(event);
        self.save_replay(ctx, "service.update", &updated)?;
        Ok(MutationOutcome::fresh(updated, None))
    }

    pub fn delete_service(
        &self,
        params: ServiceDeleteParams,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        if let Some(replayed) = self.lookup_replay(ctx, "service.delete")? {
            return Ok(replayed);
        }
        let existing = self.store.get_service(&params.id)?;
        let references = self.store.services_referenced_by_forwards(&params.id)?;
        if !references.is_empty() {
            return Err(SkeinError::conflict(format!(
                "service {} is still referenced by forwards",
                params.id
            ))
            .with_details(json!({
                "reason": "service_in_use",
                "references": references,
            })));
        }
        if let Some(expected) = params.expected_revision
            && existing.revision != expected
        {
            return Err(revision_conflict("service", expected, existing.revision));
        }
        let preview = DeleteResult {
            id: params.id.to_string(),
            deleted: true,
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(preview, None));
        }
        let (result, event) = self.store.delete_service(
            &params.id,
            params.expected_revision,
            Some(&ctx.request_id),
        )?;
        self.events.publish(event);
        self.save_replay(ctx, "service.delete", &result)?;
        Ok(MutationOutcome::fresh(result, None))
    }

    pub fn list_forwards(&self) -> SkeinResult<ForwardList> {
        let network = self.network.status();
        let spec_items = self.store.list_forwards()?;
        let items = spec_items
            .into_iter()
            .map(|spec| self.build_view(spec, &network))
            .collect();
        Ok(ForwardList { items })
    }

    pub fn get_forward(&self, id: &ForwardId) -> SkeinResult<ForwardView> {
        let network = self.network.status();
        let spec = self.store.get_forward(id)?;
        Ok(self.build_view(spec, &network))
    }

    pub fn forward_status(
        &self,
        params: ForwardStatusParams,
    ) -> SkeinResult<ForwardStatusSnapshot> {
        let network = self.network.status();
        let items = if let Some(id) = &params.id {
            vec![self.build_view(self.store.get_forward(id)?, &network)]
        } else {
            self.store
                .list_forwards()?
                .into_iter()
                .map(|spec| self.build_view(spec, &network))
                .collect()
        };
        let seq = HealthRepository::event_seq(self.store.as_ref()).unwrap_or(0);
        Ok(ForwardStatusSnapshot {
            id: params.id,
            items,
            seq,
            updated_at: Utc::now(),
        })
    }

    pub async fn create_forward(
        &self,
        input: ForwardCreate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ForwardView>> {
        if let Some(replayed) = self.lookup_replay(ctx, "forward.create")? {
            return Ok(replayed);
        }
        let _lock = self.mutation_lock.lock().await;
        let name = validate_name("forward name", &input.name)?;
        let service = self.store.get_service(&input.service_id)?;
        let bind_address = validate_bind_address(&input.bind_address, input.allow_non_loopback)?;
        validate_port(input.local_port)?;
        validate_forward_limits(input.max_connections, input.idle_timeout_ms)?;
        let network = self.network.status();
        let target_ip = parse_ipv4("remote_virtual_ip", &service.remote_virtual_ip)?;
        validate_service_network(&network, &service.network_id, &service.node_id, target_ip)?;
        self.check_forward_conflicts(
            &service.network_id,
            &name,
            service.protocol,
            &bind_address,
            input.local_port,
            None,
            true,
        )?;
        let now = Utc::now();
        let preview = ForwardSpec {
            id: ForwardId::new(),
            name,
            network_id: service.network_id.clone(),
            service_id: service.id.clone(),
            node_id: service.node_id.clone(),
            protocol: service.protocol,
            bind_address,
            local_port: input.local_port,
            remote_virtual_ip: service.remote_virtual_ip.clone(),
            remote_port: service.remote_port,
            target_binding: service.target_binding.clone(),
            enabled: false,
            status: ForwardStatus::Stopped,
            max_connections: input.max_connections,
            idle_timeout_ms: input.idle_timeout_ms,
            allow_non_loopback: input.allow_non_loopback,
            last_error: None,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(
                self.build_view(preview, &network),
                None,
            ));
        }
        let (created, event) = self.store.insert_forward(&preview, Some(&ctx.request_id))?;
        self.events.publish(event);
        let view = self.build_view(created, &network);
        self.save_replay(ctx, "forward.create", &view)?;
        Ok(MutationOutcome::fresh(view, None))
    }

    pub async fn update_forward(
        &self,
        input: ForwardUpdate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ForwardView>> {
        if let Some(replayed) = self.lookup_replay(ctx, "forward.update")? {
            return Ok(replayed);
        }
        ensure_patch_present(
            "forward.update",
            [
                input.patch.name.is_some(),
                input.patch.service_id.is_some(),
                input.patch.bind_address.is_some(),
                input.patch.local_port.is_some(),
                input.patch.max_connections.is_some(),
                input.patch.idle_timeout_ms.is_some(),
                input.patch.allow_non_loopback.is_some(),
            ],
        )?;
        let _lock = self.mutation_lock.lock().await;
        let existing = self.store.get_forward(&input.id)?;
        if existing.revision != input.expected_revision {
            return Err(revision_conflict(
                "forward",
                input.expected_revision,
                existing.revision,
            ));
        }
        let mut candidate = existing.clone();
        if let Some(name) = &input.patch.name {
            candidate.name = validate_name("forward name", name)?;
        }
        if let Some(service_id) = &input.patch.service_id {
            let service = self.store.get_service(service_id)?;
            candidate.service_id = service.id;
            candidate.network_id = service.network_id;
            candidate.node_id = service.node_id;
            candidate.protocol = service.protocol;
            candidate.remote_virtual_ip = service.remote_virtual_ip;
            candidate.remote_port = service.remote_port;
            candidate.target_binding = service.target_binding;
        }
        if let Some(bind_address) = &input.patch.bind_address {
            candidate.bind_address = bind_address.clone();
        }
        if let Some(local_port) = input.patch.local_port {
            candidate.local_port = local_port;
        }
        if let Some(max_connections) = input.patch.max_connections {
            candidate.max_connections = max_connections;
        }
        if let Some(idle_timeout_ms) = input.patch.idle_timeout_ms {
            candidate.idle_timeout_ms = idle_timeout_ms;
        }
        if let Some(allow_non_loopback) = input.patch.allow_non_loopback {
            candidate.allow_non_loopback = allow_non_loopback;
        }
        candidate.bind_address =
            validate_bind_address(&candidate.bind_address, candidate.allow_non_loopback)?;
        validate_port(candidate.local_port)?;
        validate_forward_limits(candidate.max_connections, candidate.idle_timeout_ms)?;
        let network = self.network.status();
        let target_ip = parse_ipv4("remote_virtual_ip", &candidate.remote_virtual_ip)?;
        validate_service_network(
            &network,
            &candidate.network_id,
            &candidate.node_id,
            target_ip,
        )?;
        candidate.revision = existing.revision + 1;
        candidate.updated_at = Utc::now();
        let endpoint_changed = candidate.bind_address != existing.bind_address
            || candidate.local_port != existing.local_port
            || candidate.protocol != existing.protocol;
        let target_changed = candidate.service_id != existing.service_id
            || candidate.node_id != existing.node_id
            || candidate.remote_virtual_ip != existing.remote_virtual_ip
            || candidate.remote_port != existing.remote_port
            || candidate.target_binding != existing.target_binding
            || candidate.network_id != existing.network_id;
        let runtime_changed = endpoint_changed
            || target_changed
            || candidate.max_connections != existing.max_connections
            || candidate.idle_timeout_ms != existing.idle_timeout_ms;
        let was_running = self.is_running(&existing.id);
        self.check_forward_conflicts(
            &candidate.network_id,
            &candidate.name,
            candidate.protocol,
            &candidate.bind_address,
            candidate.local_port,
            Some(&existing.id),
            !was_running || endpoint_changed,
        )?;
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(
                self.build_view(candidate, &network),
                None,
            ));
        }
        if was_running && runtime_changed {
            let old_runtime = self.take_running(&existing.id);
            if let Some(runtime) = old_runtime {
                runtime.stop().await;
            }
            if endpoint_changed
                && let Err(error) = check_local_port_available(
                    candidate.protocol,
                    &candidate.bind_address,
                    candidate.local_port,
                )
            {
                self.restore_runtime(&existing).await;
                return Err(error);
            }
            let new_runtime = match self.start_engine(&candidate).await {
                Ok(runtime) => runtime,
                Err(error) => {
                    self.restore_runtime(&existing).await;
                    return Err(error);
                }
            };
            candidate.enabled = true;
            candidate.status = ForwardStatus::Active;
            candidate.last_error = None;
            let updated = match self.store.update_forward(
                &candidate,
                input.expected_revision,
                Some(&ctx.request_id),
            ) {
                Ok((updated, event)) => {
                    self.events.publish(event);
                    updated
                }
                Err(error) => {
                    new_runtime.stop().await;
                    self.restore_runtime(&existing).await;
                    return Err(error);
                }
            };
            self.insert_running(updated.id.clone(), new_runtime);
            let view = self.build_view(updated, &network);
            self.save_replay(ctx, "forward.update", &view)?;
            return Ok(MutationOutcome::fresh(view, None));
        }
        let updated = self.store.update_forward(
            &candidate,
            input.expected_revision,
            Some(&ctx.request_id),
        )?;
        self.events.publish(updated.1);
        if updated.0.enabled
            && let Err(error) = self.reconcile_locked().await
        {
            tracing::warn!(
                code = %error.code,
                message = %error.message,
                "forward reconciliation after update failed"
            );
        }
        let latest = self.store.get_forward(&updated.0.id)?;
        let network = self.network.status();
        let view = self.build_view(latest, &network);
        self.save_replay(ctx, "forward.update", &view)?;
        Ok(MutationOutcome::fresh(view, None))
    }

    pub async fn delete_forward(
        &self,
        params: ForwardDeleteParams,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        if let Some(replayed) = self.lookup_replay(ctx, "forward.delete")? {
            return Ok(replayed);
        }
        let _lock = self.mutation_lock.lock().await;
        let existing = self.store.get_forward(&params.id)?;
        if let Some(expected) = params.expected_revision
            && existing.revision != expected
        {
            return Err(revision_conflict("forward", expected, existing.revision));
        }
        let preview = DeleteResult {
            id: params.id.to_string(),
            deleted: true,
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(preview, None));
        }
        if let Some(runtime) = self.take_running(&params.id) {
            runtime.stop().await;
        }
        let (result, event) = self.store.delete_forward(
            &params.id,
            params.expected_revision,
            Some(&ctx.request_id),
        )?;
        self.events.publish(event);
        self.clear_runtime_caches(&params.id);
        self.save_replay(ctx, "forward.delete", &result)?;
        Ok(MutationOutcome::fresh(result, None))
    }

    pub async fn start_forward(
        &self,
        params: ForwardIdParams,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ForwardView>> {
        if let Some(replayed) = self.lookup_replay(ctx, "forward.start")? {
            return Ok(replayed);
        }
        let _lock = self.mutation_lock.lock().await;
        let existing = self.store.get_forward(&params.id)?;
        let network = self.network.status();
        if existing.enabled && self.is_running(&existing.id) {
            return Ok(MutationOutcome::fresh(
                self.build_view(existing, &network),
                None,
            ));
        }
        let target_ip = parse_ipv4("remote_virtual_ip", &existing.remote_virtual_ip)?;
        validate_service_network(&network, &existing.network_id, &existing.node_id, target_ip)?;
        match forward_readiness(&network, &existing) {
            Readiness::Ready => {}
            Readiness::Connecting => {
                return Err(
                    SkeinError::unavailable("target peer path is still connecting")
                        .with_details(json!({ "reason": "peer_path_connecting" })),
                );
            }
            Readiness::Blocked { error, .. } => return Err(error),
        }
        let preview = ForwardSpec {
            enabled: true,
            status: ForwardStatus::Active,
            last_error: None,
            updated_at: Utc::now(),
            ..existing.clone()
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(
                self.build_view(preview, &network),
                None,
            ));
        }
        let runtime = self.start_engine(&preview).await?;
        let (updated, event) = match self.store.update_forward_state(
            &existing.id,
            Some(true),
            ForwardStatus::Active,
            None,
            Some("started"),
            false,
            Some(&ctx.request_id),
        )? {
            Some((updated, event)) => (updated, Some(event)),
            None => (self.store.get_forward(&existing.id)?, None),
        };
        if let Some(event) = event {
            self.events.publish(event);
        }
        self.insert_running(updated.id.clone(), runtime);
        self.clear_runtime_caches(&updated.id);
        let view = self.build_view(updated, &network);
        self.save_replay(ctx, "forward.start", &view)?;
        Ok(MutationOutcome::fresh(view, None))
    }

    pub async fn stop_forward(
        &self,
        params: ForwardIdParams,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<ForwardView>> {
        if let Some(replayed) = self.lookup_replay(ctx, "forward.stop")? {
            return Ok(replayed);
        }
        let _lock = self.mutation_lock.lock().await;
        let existing = self.store.get_forward(&params.id)?;
        let network = self.network.status();
        if !existing.enabled
            && !self.is_running(&existing.id)
            && existing.status == ForwardStatus::Stopped
        {
            return Ok(MutationOutcome::fresh(
                self.build_view(existing, &network),
                None,
            ));
        }
        let preview = ForwardSpec {
            enabled: false,
            status: ForwardStatus::Stopped,
            last_error: None,
            updated_at: Utc::now(),
            ..existing.clone()
        };
        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(
                self.build_view(preview, &network),
                None,
            ));
        }
        if let Some(runtime) = self.take_running(&existing.id) {
            runtime.stop().await;
        }
        let (updated, event) = match self.store.update_forward_state(
            &existing.id,
            Some(false),
            ForwardStatus::Stopped,
            None,
            Some("stopped"),
            false,
            Some(&ctx.request_id),
        )? {
            Some((updated, event)) => (updated, Some(event)),
            None => (self.store.get_forward(&existing.id)?, None),
        };
        if let Some(event) = event {
            self.events.publish(event);
        }
        self.clear_runtime_caches(&updated.id);
        let view = self.build_view(updated, &network);
        self.save_replay(ctx, "forward.stop", &view)?;
        Ok(MutationOutcome::fresh(view, None))
    }

    async fn reconcile(&self) -> SkeinResult<()> {
        let _lock = self.mutation_lock.lock().await;
        self.reconcile_locked().await
    }

    async fn reconcile_locked(&self) -> SkeinResult<()> {
        let network = self.network.status();
        let specs = self.store.list_forwards()?;
        let spec_map: HashMap<ForwardId, ForwardSpec> = specs
            .iter()
            .cloned()
            .map(|spec| (spec.id.clone(), spec))
            .collect();
        let enabled_ids: HashSet<ForwardId> = specs
            .iter()
            .filter(|spec| spec.enabled)
            .map(|spec| spec.id.clone())
            .collect();

        let stale_running: Vec<ForwardId> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .running
                .keys()
                .filter(|id| !enabled_ids.contains(*id))
                .cloned()
                .collect()
        };
        for id in stale_running {
            if let Some(runtime) = self.take_running(&id) {
                runtime.stop().await;
            }
        }

        for spec in &specs {
            if !spec.enabled {
                self.clear_runtime_caches(&spec.id);
                continue;
            }
            match forward_readiness(&network, spec) {
                Readiness::Ready => {
                    self.set_connecting_since(&spec.id, None);
                    if self.is_running(&spec.id) {
                        if spec.status != ForwardStatus::Active || spec.last_error.is_some() {
                            self.persist_state(
                                &spec.id,
                                Some(true),
                                ForwardStatus::Active,
                                None,
                                Some("path_ready"),
                            )?;
                        }
                        continue;
                    }
                    if self.retry_pending(&spec.id) {
                        continue;
                    }
                    match self.start_engine(spec).await {
                        Ok(runtime) => {
                            self.insert_running(spec.id.clone(), runtime);
                            self.persist_state(
                                &spec.id,
                                Some(true),
                                ForwardStatus::Active,
                                None,
                                Some("recovered"),
                            )?;
                        }
                        Err(error) => {
                            self.set_retry_after(&spec.id);
                            self.persist_state(
                                &spec.id,
                                Some(true),
                                ForwardStatus::Failed,
                                Some(&error),
                                Some("start_failed"),
                            )?;
                        }
                    }
                }
                Readiness::Connecting => {
                    if self.is_running(&spec.id) {
                        let elapsed = self.connecting_elapsed(&spec.id).unwrap_or_else(|| {
                            self.set_connecting_since(&spec.id, Some(Instant::now()));
                            Duration::ZERO
                        });
                        if elapsed < CONNECTING_GRACE {
                            if spec.status != ForwardStatus::Active || spec.last_error.is_some() {
                                self.persist_state(
                                    &spec.id,
                                    Some(true),
                                    ForwardStatus::Active,
                                    None,
                                    Some("path_switch"),
                                )?;
                            }
                            continue;
                        }
                        if let Some(runtime) = self.take_running(&spec.id) {
                            runtime.stop().await;
                        }
                    } else {
                        self.set_connecting_since(&spec.id, Some(Instant::now()));
                    }
                    let error =
                        peer_error("peer_path_connecting", "target peer path is connecting");
                    self.persist_state(
                        &spec.id,
                        Some(true),
                        ForwardStatus::Degraded,
                        Some(&error),
                        Some("peer_path_connecting"),
                    )?;
                }
                Readiness::Blocked { status, error } => {
                    self.set_connecting_since(&spec.id, None);
                    if let Some(runtime) = self.take_running(&spec.id) {
                        runtime.stop().await;
                    }
                    let reason = error
                        .details
                        .as_ref()
                        .and_then(|value| value.get("reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("path_unavailable");
                    self.persist_state(&spec.id, Some(true), status, Some(&error), Some(reason))?;
                }
            }
        }
        self.emit_traffic_events(&network, &spec_map);
        Ok(())
    }

    fn persist_state(
        &self,
        id: &ForwardId,
        enabled: Option<bool>,
        status: ForwardStatus,
        error: Option<&SkeinError>,
        reason: Option<&str>,
    ) -> SkeinResult<()> {
        if let Some((_, event)) = self
            .store
            .update_forward_state(id, enabled, status, error, reason, false, None)?
        {
            self.events.publish(event);
        }
        Ok(())
    }

    fn emit_traffic_events(
        &self,
        network: &NetworkStatus,
        specs: &HashMap<ForwardId, ForwardSpec>,
    ) {
        let snapshots: Vec<(ForwardId, ForwardStats)> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .running
                .iter()
                .map(|(id, runtime)| (id.clone(), runtime.stats()))
                .collect()
        };
        let now = Utc::now();
        let sample_interval = self
            .store
            .read_setting(setting_keys::FORWARD_TRAFFIC_SAMPLE_INTERVAL_S)
            .ok()
            .flatten()
            .and_then(|value| value.as_u64())
            .unwrap_or(u64::from(DEFAULT_FORWARD_TRAFFIC_SAMPLE_INTERVAL_S))
            .clamp(1, 3600);
        let mut events = Vec::new();
        let mut samples = Vec::new();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (id, stats) in snapshots {
                let Some(spec) = specs.get(&id) else {
                    continue;
                };
                let path = network
                    .peers
                    .iter()
                    .find(|peer| peer.node_id == spec.node_id)
                    .map(|peer| peer.path);
                let should_record = match state.last_history.get(&id) {
                    Some(record) => {
                        record.recorded_at.elapsed() >= Duration::from_secs(sample_interval)
                            && stats_changed(&record.stats, &stats)
                    }
                    None => true,
                };
                if should_record {
                    state.last_history.insert(
                        id.clone(),
                        ForwardHistoryRecord {
                            stats: stats.clone(),
                            service_id: spec.service_id.clone(),
                            node_id: spec.node_id.clone(),
                            recorded_at: Instant::now(),
                        },
                    );
                    samples.push(ForwardTrafficSample {
                        forward_id: id.clone(),
                        service_id: spec.service_id.clone(),
                        node_id: spec.node_id.clone(),
                        path,
                        stats: stats.clone(),
                        sampled_at: now,
                    });
                }
                let should_emit = match state.last_traffic.get(&id) {
                    Some((last, at)) => {
                        at.elapsed() >= TRAFFIC_INTERVAL && stats_changed(last, &stats)
                    }
                    None => true,
                };
                if !should_emit {
                    continue;
                }
                state
                    .last_traffic
                    .insert(id.clone(), (stats.clone(), Instant::now()));
                let payload = ForwardTrafficEvent {
                    forward_id: spec.id.clone(),
                    service_id: spec.service_id.clone(),
                    node_id: spec.node_id.clone(),
                    path,
                    stats,
                    occurred_at: now,
                };
                let event = EventEnvelope {
                    seq: self.events.next_ephemeral_seq(),
                    id: EventId::new(),
                    ts: now,
                    topic: topics::FORWARD_TRAFFIC.to_owned(),
                    resource_id: Some(spec.id.to_string()),
                    request_id: None,
                    payload: serde_json::to_value(&payload).unwrap_or(Value::Null),
                    ephemeral: true,
                };
                events.push(event);
            }
        }
        for event in events {
            self.events.publish(event);
        }
        for sample in samples {
            if let Err(error) = self.store.insert_forward_traffic_sample(&sample) {
                tracing::warn!(
                    code = %error.code,
                    forward_id = %sample.forward_id,
                    "failed to persist forward traffic sample"
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_forward_conflicts(
        &self,
        network_id: &NetworkId,
        name: &str,
        protocol: ForwardProtocol,
        bind_address: &str,
        local_port: u16,
        exclude: Option<&ForwardId>,
        check_os_port: bool,
    ) -> SkeinResult<()> {
        for spec in self.store.forwards_on_port(protocol, local_port, exclude)? {
            if bind_addresses_overlap(&spec.bind_address, bind_address) {
                return Err(SkeinError::conflict(format!(
                    "{} local port {local_port} is already configured by forward {}",
                    protocol.as_str(),
                    spec.id
                ))
                .with_details(json!({
                    "reason": "local_port_conflict",
                    "existing_forward_id": spec.id,
                    "protocol": protocol.as_str(),
                    "bind_address": bind_address,
                    "local_port": local_port,
                })));
            }
        }
        for spec in self.store.list_forwards()? {
            if exclude.is_some_and(|id| id == &spec.id) {
                continue;
            }
            if &spec.network_id == network_id && spec.name.eq_ignore_ascii_case(name) {
                return Err(
                    SkeinError::conflict(format!("forward name `{name}` already exists"))
                        .with_details(json!({
                            "reason": "forward_name_conflict",
                            "existing_forward_id": spec.id,
                        })),
                );
            }
        }
        if check_os_port {
            check_local_port_available(protocol, bind_address, local_port)?;
        }
        Ok(())
    }

    async fn start_engine(&self, spec: &ForwardSpec) -> SkeinResult<RunningForward> {
        start_forward(ForwardRuntimeConfig {
            protocol: spec.protocol,
            bind_address: spec.bind_address.clone(),
            local_port: spec.local_port,
            target_address: spec.remote_virtual_ip.clone(),
            target_port: spec.remote_port,
            max_connections: spec.max_connections,
            idle_timeout_ms: spec.idle_timeout_ms,
            connect_timeout_ms: DEFAULT_FORWARD_CONNECT_TIMEOUT_MS,
        })
        .await
    }

    async fn restore_runtime(&self, spec: &ForwardSpec) {
        if let Ok(runtime) = self.start_engine(spec).await {
            self.insert_running(spec.id.clone(), runtime);
        }
    }

    fn build_view(&self, spec: ForwardSpec, network: &NetworkStatus) -> ForwardView {
        let stats = self
            .state
            .lock()
            .ok()
            .and_then(|state| state.running.get(&spec.id).map(RunningForward::stats))
            .unwrap_or_default();
        let peer_path = network
            .peers
            .iter()
            .find(|peer| peer.node_id == spec.node_id)
            .map(|peer| peer.path);
        ForwardView {
            spec,
            stats,
            peer_path,
        }
    }

    fn is_running(&self, id: &ForwardId) -> bool {
        self.state
            .lock()
            .map(|state| state.running.contains_key(id))
            .unwrap_or(false)
    }

    pub fn aggregate_stats(&self) -> ForwardStats {
        let mut totals = ForwardStats {
            updated_at: Utc::now(),
            ..ForwardStats::default()
        };
        let Ok(state) = self.state.lock() else {
            return totals;
        };
        for runtime in state.running.values() {
            let stats = runtime.stats();
            totals.connections_active = totals
                .connections_active
                .saturating_add(stats.connections_active);
            totals.connections_total = totals
                .connections_total
                .saturating_add(stats.connections_total);
            totals.connections_rejected = totals
                .connections_rejected
                .saturating_add(stats.connections_rejected);
            totals.bytes_sent = totals.bytes_sent.saturating_add(stats.bytes_sent);
            totals.bytes_received = totals.bytes_received.saturating_add(stats.bytes_received);
            totals.datagrams_sent = totals.datagrams_sent.saturating_add(stats.datagrams_sent);
            totals.datagrams_received = totals
                .datagrams_received
                .saturating_add(stats.datagrams_received);
        }
        totals
    }

    fn insert_running(&self, id: ForwardId, runtime: RunningForward) {
        if let Ok(mut state) = self.state.lock() {
            state.last_history.remove(&id);
            state.running.insert(id, runtime);
        }
    }

    fn take_running(&self, id: &ForwardId) -> Option<RunningForward> {
        let runtime = self
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.running.remove(id))?;
        self.record_final_sample(id, &runtime);
        Some(runtime)
    }

    fn record_final_sample(&self, id: &ForwardId, runtime: &RunningForward) {
        let record = self
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.last_history.remove(id));
        let (service_id, node_id) = match record {
            Some(record) => (record.service_id, record.node_id),
            None => match self.store.get_forward(id) {
                Ok(spec) => (spec.service_id, spec.node_id),
                Err(_) => return,
            },
        };
        let sample = ForwardTrafficSample {
            forward_id: id.clone(),
            service_id,
            node_id,
            path: None,
            stats: runtime.stats(),
            sampled_at: Utc::now(),
        };
        if let Err(error) = self.store.insert_forward_traffic_sample(&sample) {
            tracing::warn!(
                code = %error.code,
                forward_id = %id,
                "failed to persist final forward traffic sample"
            );
        }
    }

    fn clear_runtime_caches(&self, id: &ForwardId) {
        if let Ok(mut state) = self.state.lock() {
            state.connecting_since.remove(id);
            state.retry_after.remove(id);
            state.last_traffic.remove(id);
            state.last_history.remove(id);
        }
    }

    fn set_connecting_since(&self, id: &ForwardId, value: Option<Instant>) {
        if let Ok(mut state) = self.state.lock() {
            match value {
                Some(instant) => {
                    state.connecting_since.insert(id.clone(), instant);
                }
                None => {
                    state.connecting_since.remove(id);
                }
            }
        }
    }

    fn connecting_elapsed(&self, id: &ForwardId) -> Option<Duration> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.connecting_since.get(id).map(Instant::elapsed))
    }

    fn set_retry_after(&self, id: &ForwardId) {
        if let Ok(mut state) = self.state.lock() {
            state
                .retry_after
                .insert(id.clone(), Instant::now() + RETRY_BACKOFF);
        }
    }

    fn retry_pending(&self, id: &ForwardId) -> bool {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.retry_after.get(id).copied())
            .is_some_and(|at| Instant::now() < at)
    }

    fn lookup_replay<T: DeserializeOwned>(
        &self,
        ctx: &MutationContext,
        method: &str,
    ) -> SkeinResult<Option<MutationOutcome<T>>> {
        if ctx.dry_run {
            return Ok(None);
        }
        let Some(key) = &ctx.idempotency_key else {
            return Ok(None);
        };
        let Some(cached) = self
            .store
            .lookup_idempotency_record(key, method, &ctx.request_hash)?
        else {
            return Ok(None);
        };
        let value = serde_json::from_value(cached).map_err(|error| {
            SkeinError::internal(format!("invalid stored idempotent result: {error}"))
        })?;
        Ok(Some(MutationOutcome {
            value,
            replayed: true,
            event: None,
        }))
    }

    fn save_replay<T: Serialize>(
        &self,
        ctx: &MutationContext,
        method: &str,
        value: &T,
    ) -> SkeinResult<()> {
        if ctx.dry_run {
            return Ok(());
        }
        let Some(key) = &ctx.idempotency_key else {
            return Ok(());
        };
        let value = serde_json::to_value(value).map_err(|error| {
            SkeinError::internal(format!("serialize idempotent result: {error}"))
        })?;
        self.store
            .save_idempotency_record(key, method, &ctx.request_hash, &value)
    }
}

fn validate_name(field: &str, value: &str) -> SkeinResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 128 {
        return Err(SkeinError::validation(format!(
            "{field} must be between 1 and 128 characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn parse_ipv4(field: &str, value: &str) -> SkeinResult<Ipv4Addr> {
    let parsed: Ipv4Addr = value
        .trim()
        .parse()
        .map_err(|_| SkeinError::validation(format!("{field} must be a valid IPv4 address")))?;
    if parsed.is_unspecified() || parsed.is_multicast() || parsed.is_broadcast() {
        return Err(SkeinError::validation(format!(
            "{field} must be a unicast IPv4 virtual address"
        )));
    }
    Ok(parsed)
}

fn validate_port(port: u16) -> SkeinResult<()> {
    if port == 0 {
        return Err(SkeinError::validation("port must be between 1 and 65535"));
    }
    Ok(())
}

fn validate_target_binding(binding: &ServiceTargetBinding) -> SkeinResult<()> {
    if let ServiceTargetBinding::LoopbackProxy { loopback_port } = binding {
        validate_port(*loopback_port)?;
    }
    Ok(())
}

fn validate_forward_limits(max_connections: u32, idle_timeout_ms: u64) -> SkeinResult<()> {
    if !(MIN_FORWARD_MAX_CONNECTIONS..=MAX_FORWARD_MAX_CONNECTIONS).contains(&max_connections) {
        return Err(SkeinError::validation(format!(
            "max_connections must be between {MIN_FORWARD_MAX_CONNECTIONS} and {MAX_FORWARD_MAX_CONNECTIONS}"
        )));
    }
    if !(MIN_FORWARD_IDLE_TIMEOUT_MS..=MAX_FORWARD_IDLE_TIMEOUT_MS).contains(&idle_timeout_ms) {
        return Err(SkeinError::validation(format!(
            "idle_timeout_ms must be between {MIN_FORWARD_IDLE_TIMEOUT_MS} and {MAX_FORWARD_IDLE_TIMEOUT_MS}"
        )));
    }
    Ok(())
}

fn normalize_policy(policy: &TargetPolicy) -> SkeinResult<TargetPolicy> {
    let allowed_cidrs = normalize_cidrs("allowed_cidrs", &policy.allowed_cidrs)?;
    let denied_cidrs = normalize_cidrs("denied_cidrs", &policy.denied_cidrs)?;
    let allowed_ports = normalize_ports("allowed_ports", &policy.allowed_ports)?;
    let denied_ports = normalize_ports("denied_ports", &policy.denied_ports)?;
    Ok(TargetPolicy {
        allowed_cidrs,
        denied_cidrs,
        allowed_ports,
        denied_ports,
    })
}

fn normalize_cidrs(field: &str, values: &[String]) -> SkeinResult<Vec<String>> {
    if values.len() > 64 {
        return Err(SkeinError::validation(format!(
            "{field} supports at most 64 CIDRs"
        )));
    }
    let mut result = Vec::new();
    for raw in values {
        let net: IpNet = raw.trim().parse().map_err(|_| {
            SkeinError::validation(format!("{field} contains invalid CIDR `{raw}`"))
        })?;
        if !net.addr().is_ipv4() {
            return Err(SkeinError::validation(format!(
                "{field} supports IPv4 CIDRs only"
            )));
        }
        let canonical = net.to_string();
        if !result.contains(&canonical) {
            result.push(canonical);
        }
    }
    result.sort();
    Ok(result)
}

fn normalize_ports(field: &str, values: &[u16]) -> SkeinResult<Vec<u16>> {
    if values.len() > 64 {
        return Err(SkeinError::validation(format!(
            "{field} supports at most 64 ports"
        )));
    }
    let mut result = Vec::new();
    for port in values {
        validate_port(*port)?;
        if !result.contains(port) {
            result.push(*port);
        }
    }
    result.sort_unstable();
    Ok(result)
}

fn validate_service_network(
    network: &NetworkStatus,
    network_id: &NetworkId,
    node_id: &NodeId,
    target: Ipv4Addr,
) -> SkeinResult<()> {
    let Some(active_network_id) = network.network_id.as_ref() else {
        return Err(SkeinError::unavailable(
            "virtual LAN is not configured; connect or enroll the local node first",
        )
        .with_details(json!({ "reason": "network_not_configured" })));
    };
    if active_network_id != network_id {
        return Err(SkeinError::validation(format!(
            "network_id {network_id} does not match the configured virtual LAN {active_network_id}"
        ))
        .with_details(json!({ "reason": "network_id_mismatch" })));
    }
    if network.virtual_cidr.is_none() {
        return Err(SkeinError::unavailable(
            "virtual LAN CIDR is unknown; connect or enroll the local node first",
        )
        .with_details(json!({ "reason": "network_cidr_unknown" })));
    }
    if let Some(local_vip) = network
        .local_node
        .as_ref()
        .and_then(|node| node.virtual_ip.as_deref())
        .and_then(|value| value.parse::<Ipv4Addr>().ok())
        && local_vip == target
    {
        return Err(SkeinError::validation(
            "remote_virtual_ip must target a peer node, not the local node",
        ));
    }
    if let Some(cidr) = network
        .virtual_cidr
        .as_deref()
        .and_then(|value| value.parse::<IpNet>().ok())
    {
        if let IpNet::V4(v4) = cidr
            && (target == v4.network() || target == v4.broadcast())
        {
            return Err(SkeinError::validation(
                "remote_virtual_ip must be a usable host address inside the virtual LAN",
            )
            .with_details(json!({ "reason": "target_is_network_or_broadcast" })));
        }
        if !cidr.contains(&IpAddr::V4(target)) {
            return Err(SkeinError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "target {target} is outside the virtual LAN CIDR {}",
                    network.virtual_cidr.as_deref().unwrap_or("-")
                ),
            )
            .with_details(json!({
                "reason": "target_outside_virtual_network",
                "target": target.to_string(),
            })));
        }
    }
    if let Some(node) = network.nodes.iter().find(|node| &node.node_id == node_id) {
        if let Some(vip) = node.virtual_ip.as_deref()
            && vip.parse::<Ipv4Addr>().ok() != Some(target)
        {
            return Err(SkeinError::validation(format!(
                "remote_virtual_ip {target} does not match node {node_id} virtual IP {vip}"
            ))
            .with_details(json!({ "reason": "node_virtual_ip_mismatch" })));
        }
    } else if network.runtime == NetworkRuntimeState::Connected {
        return Err(SkeinError::not_found(format!(
            "network node {node_id} is not known"
        )));
    }
    Ok(())
}

fn evaluate_policy(
    target: Ipv4Addr,
    port: u16,
    network: &NetworkStatus,
    network_id: &NetworkId,
    policy: &TargetPolicy,
) -> SkeinResult<()> {
    let Some(active_network_id) = network.network_id.as_ref() else {
        return Err(SkeinError::unavailable("virtual LAN is not configured"));
    };
    if active_network_id != network_id {
        return Err(SkeinError::validation("network_id mismatch"));
    }
    if let Some(cidr) = network
        .virtual_cidr
        .as_deref()
        .and_then(|value| value.parse::<IpNet>().ok())
        && !cidr.contains(&IpAddr::V4(target))
    {
        return Err(policy_denied(
            "target_outside_virtual_network",
            format!("target {target} is outside the virtual LAN"),
        ));
    }
    if policy.denied_cidrs.iter().any(|raw| {
        raw.parse::<IpNet>()
            .is_ok_and(|net| net.contains(&IpAddr::V4(target)))
    }) {
        return Err(policy_denied(
            "target_address_denied",
            format!("target address {target} is denied by policy"),
        ));
    }
    if !policy.allowed_cidrs.is_empty()
        && !policy.allowed_cidrs.iter().any(|raw| {
            raw.parse::<IpNet>()
                .is_ok_and(|net| net.contains(&IpAddr::V4(target)))
        })
    {
        return Err(policy_denied(
            "target_address_not_allowed",
            format!("target address {target} is not in allowed_cidrs"),
        ));
    }
    if policy.denied_ports.contains(&port) {
        return Err(policy_denied(
            "target_port_denied",
            format!("target port {port} is denied by policy"),
        ));
    }
    if !policy.allowed_ports.is_empty() && !policy.allowed_ports.contains(&port) {
        return Err(policy_denied(
            "target_port_not_allowed",
            format!("target port {port} is not in allowed_ports"),
        ));
    }
    Ok(())
}

fn policy_denied(reason: &str, message: String) -> SkeinError {
    SkeinError::new(ErrorCode::PermissionDenied, message)
        .with_details(json!({ "reason": reason }))
        .with_retryable(false)
}

fn validate_bind_address(value: &str, allow_non_loopback: bool) -> SkeinResult<String> {
    let ip: IpAddr = value
        .trim()
        .parse()
        .map_err(|_| SkeinError::validation("bind_address must be a valid IP address"))?;
    if ip.is_multicast() {
        return Err(SkeinError::validation(
            "bind_address must not be a multicast address",
        ));
    }
    if !ip.is_loopback() && !allow_non_loopback {
        return Err(SkeinError::validation(
            "binding to a non-loopback address requires allow_non_loopback=true",
        )
        .with_details(json!({
            "reason": "non_loopback_bind_requires_confirmation",
            "bind_address": ip.to_string(),
        })));
    }
    Ok(ip.to_string())
}

fn bind_addresses_overlap(left: &str, right: &str) -> bool {
    let Ok(left) = left.parse::<IpAddr>() else {
        return left == right;
    };
    let Ok(right) = right.parse::<IpAddr>() else {
        return false;
    };
    left == right || left.is_unspecified() || right.is_unspecified()
}

fn forward_readiness(network: &NetworkStatus, spec: &ForwardSpec) -> Readiness {
    if network.runtime != NetworkRuntimeState::Connected {
        return Readiness::Blocked {
            status: ForwardStatus::Failed,
            error: SkeinError::unavailable("virtual LAN is not connected")
                .with_details(json!({ "reason": "network_not_connected" })),
        };
    }
    let iface = &network.virtual_interface;
    if !iface.present || !iface.up || !iface.routes_installed {
        return Readiness::Blocked {
            status: ForwardStatus::Failed,
            error: SkeinError::unavailable(
                "virtual network interface or virtual subnet route is unavailable",
            )
            .with_details(json!({ "reason": "virtual_interface_unavailable" })),
        };
    }
    if network.network_id.as_ref() != Some(&spec.network_id) {
        return Readiness::Blocked {
            status: ForwardStatus::Failed,
            error: SkeinError::unavailable("configured virtual LAN does not match forward")
                .with_details(json!({ "reason": "network_mismatch" })),
        };
    }
    if let Some(cidr) = network
        .virtual_cidr
        .as_deref()
        .and_then(|value| value.parse::<IpNet>().ok())
        && spec
            .remote_virtual_ip
            .parse::<Ipv4Addr>()
            .is_ok_and(|target| !cidr.contains(&IpAddr::V4(target)))
    {
        return Readiness::Blocked {
            status: ForwardStatus::Failed,
            error: SkeinError::new(
                ErrorCode::PermissionDenied,
                "forward target is outside the virtual LAN",
            )
            .with_details(json!({ "reason": "target_outside_virtual_network" })),
        };
    }
    let Some(node) = network
        .nodes
        .iter()
        .find(|node| node.node_id == spec.node_id)
    else {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable("target node is not known").with_details(json!({
                "reason": "target_node_unknown",
                "node_id": spec.node_id,
            })),
        };
    };
    if !node.online {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable("target peer is offline").with_details(json!({
                "reason": "target_peer_offline",
                "node_id": spec.node_id,
            })),
        };
    }
    if node.virtual_ip.as_deref() != Some(spec.remote_virtual_ip.as_str()) {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable("target peer virtual IP changed").with_details(json!({
                "reason": "target_virtual_ip_mismatch",
                "node_id": spec.node_id,
            })),
        };
    }
    if !node
        .capabilities
        .iter()
        .any(|capability| capability.eq_ignore_ascii_case("tun"))
    {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable(
                "target node does not advertise virtual interface support",
            )
            .with_details(json!({
                "reason": "target_tun_unavailable",
                "node_id": spec.node_id,
            })),
        };
    }
    if matches!(
        spec.target_binding,
        ServiceTargetBinding::LoopbackProxy { .. }
    ) && !node
        .capabilities
        .iter()
        .any(|capability| capability.eq_ignore_ascii_case("service-proxy"))
    {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable(
                "target node does not advertise loopback service proxy support; configure service_proxies on the target agent",
            )
            .with_details(json!({
                "reason": "target_service_proxy_unavailable",
                "node_id": spec.node_id,
            })),
        };
    }
    let Some(peer) = network
        .peers
        .iter()
        .find(|peer| peer.node_id == spec.node_id)
    else {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable("peer path is not available").with_details(json!({
                "reason": "peer_path_unavailable",
                "node_id": spec.node_id,
            })),
        };
    };
    if !peer.online {
        return Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: SkeinError::unavailable("target peer is offline").with_details(json!({
                "reason": "target_peer_offline",
                "node_id": spec.node_id,
            })),
        };
    }
    match peer.path {
        PathKind::Direct | PathKind::Relayed => Readiness::Ready,
        PathKind::Connecting => Readiness::Connecting,
        PathKind::Unreachable => Readiness::Blocked {
            status: ForwardStatus::Degraded,
            error: peer_error("peer_unreachable", "target peer is unreachable"),
        },
    }
}

fn peer_error(reason: &str, message: &str) -> SkeinError {
    SkeinError::unavailable(message).with_details(json!({ "reason": reason }))
}

fn ensure_patch_present<const N: usize>(method: &str, fields: [bool; N]) -> SkeinResult<()> {
    if fields.into_iter().any(|present| present) {
        Ok(())
    } else {
        Err(SkeinError::validation(format!(
            "{method} requires at least one patch field"
        )))
    }
}

fn service_name_conflict(name: &str, existing: &ServiceId) -> SkeinError {
    SkeinError::conflict(format!("service name `{name}` already exists")).with_details(json!({
        "reason": "service_name_conflict",
        "existing_service_id": existing,
    }))
}

fn revision_conflict(entity: &str, expected: u64, current: u64) -> SkeinError {
    SkeinError::new(
        ErrorCode::Conflict,
        format!("{entity} revision mismatch: expected {expected}, current {current}"),
    )
    .with_details(json!({
        "expected_revision": expected,
        "current_revision": current,
    }))
}

fn stats_changed(previous: &ForwardStats, current: &ForwardStats) -> bool {
    previous.connections_active != current.connections_active
        || previous.connections_total != current.connections_total
        || previous.connections_rejected != current.connections_rejected
        || previous.bytes_sent != current.bytes_sent
        || previous.bytes_received != current.bytes_received
        || previous.datagrams_sent != current.datagrams_sent
        || previous.datagrams_received != current.datagrams_received
        || previous.last_error != current.last_error
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use skein_types::{
        CandidateAddr, NodeState, PathMetrics, PeerPathState, VirtualInterfaceState,
    };

    fn loopback_forward(loopback_port: u16) -> ForwardSpec {
        let now = Utc::now();
        ForwardSpec {
            id: ForwardId::new(),
            name: "loopback".to_owned(),
            network_id: NetworkId::parse("net_00000000000000000000000000000001").unwrap(),
            service_id: ServiceId::new(),
            node_id: NodeId::parse("node_00000000000000000000000000000002").unwrap(),
            protocol: ForwardProtocol::Tcp,
            bind_address: "127.0.0.1".to_owned(),
            local_port: 18080,
            remote_virtual_ip: "10.88.0.2".to_owned(),
            remote_port: 8080,
            target_binding: ServiceTargetBinding::LoopbackProxy { loopback_port },
            enabled: true,
            status: ForwardStatus::Stopped,
            max_connections: 128,
            idle_timeout_ms: 300_000,
            allow_non_loopback: false,
            last_error: None,
            revision: 1,
            created_at: now,
            updated_at: now,
        }
    }

    fn connected_network(node_capabilities: &[&str]) -> NetworkStatus {
        let now = Utc::now();
        let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
        let node_id = NodeId::parse("node_00000000000000000000000000000002").unwrap();
        let node = NodeState {
            network_id: network_id.clone(),
            node_id: node_id.clone(),
            node_name: "target".to_owned(),
            tenant_id: "default".to_owned(),
            virtual_ip: Some("10.88.0.2".to_owned()),
            online: true,
            capabilities: node_capabilities
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            candidates: Vec::<CandidateAddr>::new(),
            observed_addr: None,
            nat_type: None,
            agent_version: None,
            cert_not_after: None,
            updated_at: now,
        };
        let peer = PeerPathState {
            network_id: network_id.clone(),
            node_id,
            virtual_ip: Some("10.88.0.2".to_owned()),
            online: true,
            path: PathKind::Direct,
            transport: None,
            direct_addr: Some("127.0.0.1:40000".to_owned()),
            candidate_addrs: Vec::new(),
            nat_type: None,
            metrics: PathMetrics::default(),
            relay: None,
            updated_at: now,
        };
        NetworkStatus {
            network_id: Some(network_id),
            virtual_cidr: Some("10.88.0.0/24".to_owned()),
            runtime: NetworkRuntimeState::Connected,
            virtual_interface: VirtualInterfaceState {
                present: true,
                interface_name: Some("skein0".to_owned()),
                up: true,
                local_virtual_ip: Some("10.88.0.1".to_owned()),
                virtual_cidr: Some("10.88.0.0/24".to_owned()),
                mtu: Some(1380),
                metric: Some(5300),
                routes_installed: true,
            },
            nodes: vec![node],
            peers: vec![peer],
            updated_at: now,
            ..NetworkStatus::default()
        }
    }

    #[test]
    fn validates_loopback_proxy_ports() {
        validate_target_binding(&ServiceTargetBinding::VirtualIp).unwrap();
        validate_target_binding(&ServiceTargetBinding::LoopbackProxy {
            loopback_port: 8080,
        })
        .unwrap();
        let error =
            validate_target_binding(&ServiceTargetBinding::LoopbackProxy { loopback_port: 0 })
                .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn loopback_forward_requires_target_service_proxy_capability() {
        let spec = loopback_forward(8080);
        match forward_readiness(&connected_network(&["tun"]), &spec) {
            Readiness::Blocked { status, error } => {
                assert_eq!(status, ForwardStatus::Degraded);
                assert_eq!(
                    error.details.as_ref().unwrap()["reason"],
                    "target_service_proxy_unavailable"
                );
            }
            _ => panic!("loopback proxy without capability must be degraded"),
        }
        assert!(matches!(
            forward_readiness(&connected_network(&["tun", "service-proxy"]), &spec),
            Readiness::Ready
        ));
    }
}
