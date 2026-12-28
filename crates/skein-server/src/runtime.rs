//! Complete self-hosted server runtime: coordination, optional relay,
//! admin plane, health/metrics listeners, configuration hot reload, and
//! graceful shutdown.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skein_network::protocol::{
    AdminInstanceSummary, AdminInstancesResponse, AdminRelaySummary, AdminRelaysResponse,
    AdminRolloutSetResponse, AdminRolloutState,
};
use skein_types::{NetworkId, ServerRole, SkeinError, SkeinResult, version::VERSION};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::admin::AdminRuntime;
use crate::bootstrap::ServerPaths;
use crate::ca_cutover::{
    active_node_ca_sha256, complete_ca_cutover, load_ca_cutover_state, node_trust_bundle_sha256,
    promote_ca_cutover,
};
use crate::cluster::{self, InstanceRecord, WeakState, open_weak_state};
use crate::config::{ServerConfig, apply_env_overrides, load_config, validate_server_config};
use crate::coordination::CoordinationRuntime;
use crate::metrics::ServerMetrics;
use crate::observability::ObservabilityServer;
use crate::relay::RelayRuntime;
use crate::store::ServerStore;
use crate::telemetry::TraceRecorder;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReloadReport {
    pub generation: u64,
    pub reloaded: bool,
    pub changed_fields: Vec<String>,
    pub restart_required: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
}

fn role_str(role: ServerRole) -> &'static str {
    match role {
        ServerRole::SignalingOnly => "signaling_only",
        ServerRole::SignalingAndRelay => "signaling_and_relay",
    }
}

/// Runtime control plane shared with the mTLS admin listener and the
/// configuration watcher.
pub struct RuntimeControl {
    config_path: Option<PathBuf>,
    paths: ServerPaths,
    config: RwLock<Arc<ServerConfig>>,
    coordination: Arc<CoordinationRuntime>,
    relay: Option<Arc<RelayRuntime>>,
    admin: RwLock<Option<Arc<AdminRuntime>>>,
    observability: Arc<ObservabilityServer>,
    telemetry: TraceRecorder,
    weak: Arc<dyn WeakState>,
    store: Arc<ServerStore>,
    metrics: Arc<ServerMetrics>,
    instance_id: String,
}

impl RuntimeControl {
    pub fn current_config(&self) -> Arc<ServerConfig> {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn generation(&self) -> u64 {
        self.metrics.config_generation.load(Ordering::Relaxed)
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn coordination(&self) -> &Arc<CoordinationRuntime> {
        &self.coordination
    }

    pub fn relay(&self) -> Option<&Arc<RelayRuntime>> {
        self.relay.as_ref()
    }

    fn attach_admin(&self, admin: Arc<AdminRuntime>) {
        *self
            .admin
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(admin);
    }

    pub fn metrics(&self) -> &Arc<ServerMetrics> {
        &self.metrics
    }

    pub fn store(&self) -> &Arc<ServerStore> {
        &self.store
    }

    pub fn telemetry(&self) -> &TraceRecorder {
        &self.telemetry
    }

    pub fn rollout_state(&self) -> AdminRolloutState {
        let settings = self.current_config();
        let (canary, percent) = self.coordination.canary_state();
        AdminRolloutState {
            instance_id: self.instance_id.clone(),
            region: settings.region.clone(),
            version: VERSION.to_owned(),
            role: settings.role,
            canary,
            canary_traffic_percent: percent,
            draining: self.metrics.draining.load(Ordering::Relaxed),
            ready: self.metrics.ready.load(Ordering::Relaxed),
            config_generation: self.generation(),
            online_nodes: self.coordination.online_node_count(),
            active_relay_sessions: self.metrics.relay_active_sessions.load(Ordering::Relaxed),
        }
    }

    pub fn set_draining(&self, draining: bool, reason: Option<&str>) {
        self.coordination.set_draining(draining, reason);
        if let Some(relay) = &self.relay {
            relay.publish_relay_load();
        }
        let _ = self.store.record_audit(
            "admin",
            if draining {
                "instance.drain"
            } else {
                "instance.resume"
            },
            Some(&self.instance_id),
            "success",
            reason.map(|reason| json!({ "reason": reason })),
        );
    }

    pub fn set_canary(
        &self,
        instance_id: &str,
        canary: bool,
        percent: u8,
    ) -> SkeinResult<AdminRolloutSetResponse> {
        let instance_id = instance_id.trim();
        if instance_id.is_empty() || instance_id.len() > 64 {
            return Err(SkeinError::validation(
                "instance_id must be between 1 and 64 characters",
            ));
        }
        if percent > 100 {
            return Err(SkeinError::validation(
                "canary_traffic_percent must be between 0 and 100",
            ));
        }
        let raw = serde_json::to_string(&json!({
            "canary": canary,
            "percent": percent,
        }))
        .map_err(|error| SkeinError::internal(format!("serialize rollout state: {error}")))?;
        self.store
            .set_meta(&format!("rollout:{instance_id}"), &raw)?;
        if instance_id == self.instance_id {
            self.coordination.set_canary_state(canary, percent);
        }
        let _ = self.store.record_audit(
            "admin",
            "rollout.set",
            Some(instance_id),
            "success",
            Some(json!({
                "canary": canary,
                "canary_traffic_percent": percent,
            })),
        );
        Ok(AdminRolloutSetResponse {
            instance_id: instance_id.to_owned(),
            canary,
            canary_traffic_percent: percent,
        })
    }

    pub fn list_instances(&self) -> SkeinResult<AdminInstancesResponse> {
        let settings = self.current_config();
        let ttl = Duration::from_secs(settings.shared_state.instance_ttl_s.max(2));
        let mut instances = self.weak.list_instances(Utc::now(), ttl)?;
        let (canary, percent) = self.coordination.canary_state();
        let own = InstanceRecord {
            instance_id: self.instance_id.clone(),
            region: settings.region.clone(),
            role: settings.role,
            version: VERSION.to_owned(),
            coordination_url: settings.rollout.advertise_coordination_url.clone(),
            relay_url: settings
                .relay
                .as_ref()
                .map(|relay| relay.advertise_url.clone()),
            canary,
            canary_traffic_percent: percent,
            status: if self.metrics.draining.load(Ordering::Relaxed) {
                "draining"
            } else {
                "ready"
            }
            .to_owned(),
            max_sessions: settings.relay.as_ref().map(|relay| relay.max_sessions),
            active_sessions: self.metrics.relay_active_sessions.load(Ordering::Relaxed),
            started_at: Utc::now(),
            last_heartbeat: Utc::now(),
        };
        if let Some(existing) = instances
            .iter_mut()
            .find(|instance| instance.instance_id == self.instance_id)
        {
            existing.status = own.status.clone();
            existing.active_sessions = own.active_sessions;
            existing.last_heartbeat = own.last_heartbeat;
            existing.canary = own.canary;
            existing.canary_traffic_percent = own.canary_traffic_percent;
        } else {
            instances.push(own);
        }
        instances.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
        Ok(AdminInstancesResponse {
            items: instances
                .into_iter()
                .map(|instance| AdminInstanceSummary {
                    instance_id: instance.instance_id,
                    region: instance.region,
                    role: instance.role,
                    version: instance.version,
                    coordination_url: instance.coordination_url,
                    relay_url: instance.relay_url,
                    canary: instance.canary,
                    canary_traffic_percent: instance.canary_traffic_percent,
                    status: instance.status,
                    max_sessions: instance.max_sessions,
                    active_sessions: instance.active_sessions,
                    last_heartbeat: instance.last_heartbeat,
                })
                .collect(),
        })
    }

    pub fn list_relays(&self) -> SkeinResult<AdminRelaysResponse> {
        let settings = self.current_config();
        let ttl = Duration::from_secs(settings.shared_state.instance_ttl_s.max(2));
        let dynamic = self.weak.list_relay_loads(Utc::now(), ttl)?;
        let mut items = Vec::new();
        for candidate in cluster::build_relay_candidates(&settings, &dynamic) {
            let load = dynamic
                .iter()
                .find(|load| load.relay_id == candidate.relay_id);
            let status = load.map(|load| load.status.clone()).unwrap_or_else(|| {
                if candidate.active_sessions >= candidate.max_sessions {
                    "saturated".to_owned()
                } else {
                    "configured".to_owned()
                }
            });
            items.push(AdminRelaySummary {
                relay_id: candidate.relay_id,
                region: candidate.region,
                url: candidate.url,
                weight: candidate.weight,
                priority: candidate.priority,
                max_sessions: candidate.max_sessions,
                active_sessions: candidate.active_sessions,
                status,
                last_heartbeat: load
                    .map(|load| load.last_heartbeat)
                    .unwrap_or_else(Utc::now),
            });
        }
        Ok(AdminRelaysResponse { items })
    }

    /// Re-reads the server config file, validates it, and applies every
    /// hot-reloadable field. Invalid configs never disturb the running one.
    pub async fn reload_from_disk(&self) -> ReloadReport {
        let Some(path) = &self.config_path else {
            return ReloadReport {
                generation: self.generation(),
                reloaded: false,
                changed_fields: Vec::new(),
                restart_required: Vec::new(),
                rejected_reason: Some("reload requires a config file path".to_owned()),
            };
        };
        let loaded = load_config(path, true).and_then(|mut config| {
            apply_env_overrides(&mut config)?;
            validate_server_config(&config, true)?;
            Ok(config)
        });
        match loaded {
            Ok(new_config) => self.apply_reload(new_config).await,
            Err(error) => {
                ServerMetrics::inc(&self.metrics.config_reloads_failed);
                let _ = self.store.record_audit(
                    "config",
                    "config.reload",
                    Some(&self.instance_id),
                    "failure",
                    Some(json!({ "code": error.code.as_str() })),
                );
                ReloadReport {
                    generation: self.generation(),
                    reloaded: false,
                    changed_fields: Vec::new(),
                    restart_required: Vec::new(),
                    rejected_reason: Some(format!("{}: {}", error.code, error.message)),
                }
            }
        }
    }

    async fn apply_reload(&self, new_config: ServerConfig) -> ReloadReport {
        let old = self.current_config();
        let (changed_fields, restart_required) = classify_changes(&old, &new_config);
        let effective = merge_hot_fields(&old, &new_config);
        let mut span = self.telemetry.span("config.reload");
        span.attr("current_generation", self.generation() as i64);
        span.attr("changed_count", changed_fields.len() as i64);
        span.attr("restart_required_count", restart_required.len() as i64);
        match self.apply_components(&effective).await {
            Ok(()) => {
                if let Ok(mut guard) = self.config.write() {
                    *guard = Arc::new(effective);
                }
                let generation = self
                    .metrics
                    .config_generation
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                ServerMetrics::inc(&self.metrics.config_reloads_success);
                let _ = self.store.record_audit(
                    "config",
                    "config.reload",
                    Some(&self.instance_id),
                    "success",
                    Some(json!({
                        "generation": generation,
                        "changed_fields": changed_fields,
                        "restart_required": restart_required,
                    })),
                );
                span.attr("generation", generation as i64);
                span.finish();
                ReloadReport {
                    generation,
                    reloaded: true,
                    changed_fields,
                    restart_required,
                    rejected_reason: None,
                }
            }
            Err(error) => {
                let _ = self.apply_components(&old).await;
                ServerMetrics::inc(&self.metrics.config_reloads_failed);
                let _ = self.store.record_audit(
                    "config",
                    "config.reload",
                    Some(&self.instance_id),
                    "failure",
                    Some(json!({
                        "code": error.code.as_str(),
                        "message": error.message,
                    })),
                );
                span.fail(error.code.as_str());
                span.finish();
                ReloadReport {
                    generation: self.generation(),
                    reloaded: false,
                    changed_fields,
                    restart_required,
                    rejected_reason: Some(format!("{}: {}", error.code, error.message)),
                }
            }
        }
    }

    async fn apply_components(&self, config: &ServerConfig) -> SkeinResult<()> {
        self.coordination.apply_config(config).await?;
        if let Some(relay) = &self.relay {
            relay.apply_config(config).await?;
        }
        if let Some(admin) = self
            .admin
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            admin.reload_tls(&self.paths)?;
        }
        self.observability
            .apply_config(config, &self.instance_id)
            .await?;
        self.telemetry.reconfigure(
            &config.observability,
            &config.region,
            role_str(config.role),
            &self.instance_id,
        )?;
        Ok(())
    }

    pub async fn reload_ca_material(&self) -> SkeinResult<()> {
        let config = self.current_config();
        self.apply_components(&config).await
    }

    fn unregister_instance(&self) {
        let _ = self.weak.remove_instance(&self.instance_id);
    }
}

fn collect_changed_fields(prefix: &str, old: &Value, new: &Value, output: &mut Vec<String>) {
    if old == new {
        return;
    }
    if let (Some(old_map), Some(new_map)) = (old.as_object(), new.as_object()) {
        let mut keys = BTreeSet::new();
        keys.extend(old_map.keys().cloned());
        keys.extend(new_map.keys().cloned());
        for key in keys {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match (old_map.get(&key), new_map.get(&key)) {
                (Some(left), Some(right)) => collect_changed_fields(&path, left, right, output),
                _ => output.push(path),
            }
        }
    } else {
        output.push(prefix.to_owned());
    }
}

fn is_restart_required_field(path: &str) -> bool {
    path == "role"
        || path == "data_dir"
        || path == "network"
        || path.starts_with("network.")
        || path == "relay"
        || path == "rollout.admin_listen"
        || path == "rollout.instance_id"
        || (path.starts_with("shared_state.")
            && !path.ends_with("instance_heartbeat_s")
            && !path.ends_with("instance_ttl_s"))
        || path == "observability.log_format"
}

fn classify_changes(old: &ServerConfig, new: &ServerConfig) -> (Vec<String>, Vec<String>) {
    let old_value = serde_json::to_value(old).unwrap_or(Value::Null);
    let new_value = serde_json::to_value(new).unwrap_or(Value::Null);
    let mut paths = Vec::new();
    collect_changed_fields("", &old_value, &new_value, &mut paths);
    let mut changed = Vec::new();
    let mut restart_required = Vec::new();
    for path in paths {
        if is_restart_required_field(&path) {
            restart_required.push(path);
        } else {
            changed.push(path);
        }
    }
    (changed, restart_required)
}

fn merge_hot_fields(old: &ServerConfig, new: &ServerConfig) -> ServerConfig {
    let mut merged = new.clone();
    merged.role = old.role;
    merged.data_dir = old.data_dir.clone();
    merged.network = old.network.clone();
    if old.role != new.role {
        merged.relay = old.relay.clone();
    }
    merged.rollout.admin_listen = old.rollout.admin_listen.clone();
    merged.rollout.instance_id = old.rollout.instance_id.clone();
    let mut merged_shared = old.shared_state.clone();
    merged_shared.instance_heartbeat_s = new.shared_state.instance_heartbeat_s;
    merged_shared.instance_ttl_s = new.shared_state.instance_ttl_s;
    merged.shared_state = merged_shared;
    merged
}

fn config_file_hash(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(hex::encode(Sha256::digest(&bytes)))
}

fn spawn_config_watcher(
    control: Arc<RuntimeControl>,
    path: PathBuf,
    shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_hash = config_file_hash(&path);
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        #[cfg(unix)]
        let mut sighup =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
        let mut shutdown = shutdown;
        loop {
            #[cfg(unix)]
            let hangup = async {
                if let Some(signal) = sighup.as_mut() {
                    let _ = signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            #[cfg(not(unix))]
            let hangup = std::future::pending::<()>();
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = hangup => {
                    last_hash = config_file_hash(&path);
                    let _ = control.reload_from_disk().await;
                }
                _ = ticker.tick() => {
                    if !control.current_config().rollout.hot_reload {
                        continue;
                    }
                    let hash = config_file_hash(&path);
                    if hash.is_some() && hash != last_hash {
                        last_hash = hash;
                        let _ = control.reload_from_disk().await;
                    }
                }
            }
        }
    })
}

pub struct ServerRuntime {
    pub config: Arc<ServerConfig>,
    pub paths: ServerPaths,
    pub store: Arc<ServerStore>,
    pub metrics: Arc<ServerMetrics>,
    pub coordination: Arc<CoordinationRuntime>,
    pub relay: Option<Arc<RelayRuntime>>,
    control: Arc<RuntimeControl>,
    admin: Option<Arc<AdminRuntime>>,
    observability: Option<Arc<ObservabilityServer>>,
    shutdown: watch::Sender<bool>,
    hot_reload: Mutex<Option<JoinHandle<()>>>,
    ca_cutover_monitor: Mutex<Option<JoinHandle<()>>>,
}

impl ServerRuntime {
    pub async fn start(
        mut config: ServerConfig,
        config_path: Option<&Path>,
        data_dir_override: Option<&Path>,
    ) -> SkeinResult<Self> {
        apply_env_overrides(&mut config)?;
        validate_server_config(&config, true)?;
        if matches!(config.role, ServerRole::SignalingOnly) && config.relay.is_some() {
            return Err(SkeinError::validation(
                "signaling_only deployment must not configure a relay",
            ));
        }
        if matches!(config.role, ServerRole::SignalingAndRelay) && config.relay.is_none() {
            return Err(SkeinError::validation(
                "signaling_and_relay deployment requires a relay section",
            ));
        }
        if config.rollout.instance_id.is_none() {
            config.rollout.instance_id = Some(format!(
                "{}-{}",
                config.region,
                skein_network::crypto::random_hex(4)
            ));
        }
        let instance_id = config
            .rollout
            .instance_id
            .clone()
            .expect("instance id was assigned above");
        let paths = ServerPaths::resolve(&config, config_path, data_dir_override)?;
        paths.ensure_initialized()?;
        let config = Arc::new(config);
        let store = Arc::new(ServerStore::open(&paths.database)?);
        let metrics = Arc::new(ServerMetrics::default());
        let weak = open_weak_state(&config, Arc::clone(&store), Arc::clone(&metrics))?;
        let trace = TraceRecorder::start(
            &config.observability,
            &config.region,
            role_str(config.role),
            &instance_id,
            Arc::clone(&metrics),
        )?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let coordination = Arc::new(
            CoordinationRuntime::start(
                Arc::clone(&config),
                &paths,
                Arc::clone(&store),
                Arc::clone(&weak),
                Arc::clone(&metrics),
                trace.clone(),
                shutdown_rx.clone(),
            )
            .await?,
        );
        let relay = RelayRuntime::start(
            Arc::clone(&config),
            &paths,
            Arc::clone(&store),
            Arc::clone(&weak),
            Arc::clone(&metrics),
            trace.clone(),
            shutdown_rx.clone(),
        )
        .await?
        .map(Arc::new);
        let observability = Arc::new(
            ObservabilityServer::spawn(
                &config,
                &instance_id,
                Arc::clone(&metrics),
                shutdown_rx.clone(),
            )
            .await?,
        );
        let control = Arc::new(RuntimeControl {
            config_path: config_path.map(Path::to_path_buf),
            paths: paths.clone(),
            config: RwLock::new(Arc::clone(&config)),
            coordination: Arc::clone(&coordination),
            relay: relay.clone(),
            admin: RwLock::new(None),
            observability: Arc::clone(&observability),
            telemetry: trace.clone(),
            weak: Arc::clone(&weak),
            store: Arc::clone(&store),
            metrics: Arc::clone(&metrics),
            instance_id: instance_id.clone(),
        });
        let admin = AdminRuntime::start(
            Arc::clone(&config),
            &paths,
            Arc::clone(&store),
            Arc::clone(&coordination),
            Arc::clone(&metrics),
            Arc::clone(&control),
            shutdown_rx.clone(),
        )
        .await?
        .map(Arc::new);
        if let Some(admin) = &admin {
            control.attach_admin(Arc::clone(admin));
        }
        let hot_reload = config_path.map(|path| {
            spawn_config_watcher(
                Arc::clone(&control),
                path.to_path_buf(),
                shutdown_rx.clone(),
            )
        });
        let ca_cutover_monitor = Some(spawn_ca_cutover_monitor(
            Arc::clone(&control),
            paths.clone(),
            shutdown_rx.clone(),
        ));
        metrics.ready.store(true, Ordering::Relaxed);
        Ok(Self {
            config,
            paths,
            store,
            metrics,
            coordination,
            relay,
            control,
            admin,
            observability: Some(observability),
            shutdown: shutdown_tx,
            hot_reload: Mutex::new(hot_reload),
            ca_cutover_monitor: Mutex::new(ca_cutover_monitor),
        })
    }

    pub fn coordination_udp_addr(&self) -> std::net::SocketAddr {
        self.coordination.udp_addr()
    }

    pub fn coordination_tcp_addr(&self) -> std::net::SocketAddr {
        self.coordination.tcp_addr()
    }

    pub fn relay_addr(&self) -> Option<std::net::SocketAddr> {
        self.relay.as_ref().map(|relay| relay.addr())
    }

    pub fn network_id(&self) -> NetworkId {
        self.coordination.network_id()
    }

    pub fn control(&self) -> Arc<RuntimeControl> {
        Arc::clone(&self.control)
    }

    pub async fn reload(&self) -> ReloadReport {
        self.control.reload_from_disk().await
    }

    pub async fn shutdown(mut self) {
        self.metrics.draining.store(true, Ordering::Relaxed);
        self.metrics.ready.store(false, Ordering::Relaxed);
        self.coordination.set_draining(true, Some("shutdown"));
        let drain =
            Duration::from_secs(self.control.current_config().rollout.drain_timeout_s.max(1));
        if let Some(relay) = &self.relay {
            relay.drain(drain).await;
        }
        if let Some(admin) = self.admin.take() {
            admin.stop().await;
        }
        self.coordination.stop().await;
        self.control.unregister_instance();
        let _ = self.shutdown.send(true);
        if let Some(observability) = self.observability.take() {
            observability.shutdown().await;
        }
        self.control.telemetry().shutdown().await;
        let reload_task = self
            .hot_reload
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(task) = reload_task {
            task.abort();
            let _ = task.await;
        }
        let ca_task = self
            .ca_cutover_monitor
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(task) = ca_task {
            task.abort();
            let _ = task.await;
        }
    }
}

fn spawn_ca_cutover_monitor(
    control: Arc<RuntimeControl>,
    paths: ServerPaths,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_revision: Option<u64> = None;
        let mut last_wait_log = std::time::Instant::now()
            .checked_sub(Duration::from_secs(30))
            .unwrap_or_else(std::time::Instant::now);
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = ticker.tick() => {
                    let state = match load_ca_cutover_state(&paths) {
                        Ok(state) => state,
                        Err(error) => {
                            tracing::warn!(code = %error.code, "failed to read CA cutover state");
                            continue;
                        }
                    };
                    let revision = state.as_ref().map(|state| state.revision);
                    let mut reload = revision != last_revision;
                    if let Some(state) = &state {
                        match state.phase {
                            crate::ca_cutover::CaCutoverPhase::DualTrust => {
                                if Utc::now() >= state.promote_at {
                                    let pending_result = match (
                                        node_trust_bundle_sha256(&paths),
                                        active_node_ca_sha256(&paths),
                                    ) {
                                        (Ok(target_sha), Ok(target_ca_sha)) => control
                                            .coordination()
                                            .unacknowledged_nodes(&target_sha, &target_ca_sha),
                                        (Err(error), _) | (_, Err(error)) => Err(error),
                                    };
                                    match pending_result {
                                        Ok(pending) if pending.is_empty() => {
                                                match promote_ca_cutover(
                                                    &paths,
                                                    Some(&control.current_config()),
                                                ) {
                                                    Ok(promoted) => {
                                                        reload = true;
                                                        tracing::info!(
                                                            revision = promoted.revision,
                                                            "CA cutover automatically promoted"
                                                        );
                                                    }
                                                    Err(error) => {
                                                        tracing::warn!(
                                                            code = %error.code,
                                                            "automatic CA cutover promotion failed"
                                                        );
                                                    }
                                                }
                                        }
                                        Ok(pending) => {
                                            if last_wait_log.elapsed() >= Duration::from_secs(10) {
                                                last_wait_log = std::time::Instant::now();
                                                tracing::info!(
                                                    pending_nodes = pending.len(),
                                                    "CA cutover waiting for nodes to acknowledge dual trust"
                                                );
                                            }
                                        }
                                        Err(error) => {
                                            tracing::warn!(
                                                code = %error.code,
                                                "cannot verify node acknowledgements during CA cutover"
                                            );
                                        }
                                    }
                                }
                            }
                            crate::ca_cutover::CaCutoverPhase::Promoted => {
                                if state.cleanup_at.is_some_and(|at| Utc::now() >= at) {
                                    let pending_result = match (
                                        node_trust_bundle_sha256(&paths),
                                        active_node_ca_sha256(&paths),
                                    ) {
                                        (Ok(trust_sha), Ok(ca_sha)) => control
                                            .coordination()
                                            .unacknowledged_nodes(&trust_sha, &ca_sha),
                                        (Err(error), _) | (_, Err(error)) => Err(error),
                                    };
                                    match pending_result {
                                        Ok(pending) if !pending.is_empty() => {
                                            if last_wait_log.elapsed() >= Duration::from_secs(10) {
                                                last_wait_log = std::time::Instant::now();
                                                tracing::info!(
                                                    pending_nodes = pending.len(),
                                                    "CA cutover waiting for nodes to renew under the new CA"
                                                );
                                            }
                                        }
                                        Ok(_) => {
                                            match complete_ca_cutover(&paths) {
                                                Ok(completed) => {
                                                    reload = true;
                                                    tracing::info!(
                                                        revision = completed.revision,
                                                        "CA cutover completed; previous CA removed"
                                                    );
                                                }
                                                Err(error) => {
                                                    tracing::warn!(
                                                        code = %error.code,
                                                        "automatic CA cutover cleanup failed"
                                                    );
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            tracing::warn!(
                                                code = %error.code,
                                                "cannot verify node acknowledgements before CA cleanup"
                                            );
                                        }
                                    }
                                }
                            }
                            crate::ca_cutover::CaCutoverPhase::Complete => {}
                        }
                    }
                    if reload {
                        match load_ca_cutover_state(&paths) {
                            Ok(current) => {
                                last_revision = current.map(|state| state.revision);
                            }
                            Err(_) => last_revision = revision,
                        }
                        if let Err(error) = control.reload_ca_material().await {
                            tracing::warn!(
                                code = %error.code,
                                "reloading TLS material after CA cutover failed"
                            );
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_hot_reloadable_and_restart_required_fields() {
        let old = crate::config::example_config();
        let mut new = old.clone();
        new.limits.per_node_bandwidth_bps += 1;
        new.coordination.listen = "0.0.0.0:9443".to_owned();
        new.network.mtu = 1400;
        new.rollout.canary = true;
        new.rollout.canary_traffic_percent = 10;
        let (changed, restart) = classify_changes(&old, &new);
        assert!(
            changed
                .iter()
                .any(|field| field == "limits.per_node_bandwidth_bps")
        );
        assert!(changed.iter().any(|field| field == "coordination.listen"));
        assert!(changed.iter().any(|field| field == "rollout.canary"));
        assert!(restart.iter().any(|field| field == "network.mtu"));

        let merged = merge_hot_fields(&old, &new);
        assert_eq!(merged.network.mtu, old.network.mtu);
        assert_eq!(merged.coordination.listen, new.coordination.listen);
        assert_eq!(merged.rollout.canary_traffic_percent, 10);
    }
}
