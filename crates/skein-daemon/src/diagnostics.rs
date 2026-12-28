//! Sanitized in-memory diagnostic log capture and snapshot assembly.

use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use chrono::Utc;
use skein_core::SettingsRepository;
use skein_core::credentials::CredentialVault;
use skein_core::redaction::redact_text;
use skein_core::settings::{definition, keys as setting_keys};
use skein_store::SqliteStore;
use skein_types::{
    DaemonDiagnostics, Diagnosis, EventDiagnostics, LogEntry, LogSummary, SkeinResult,
    VaultDiagnostics,
    version::{
        AGENT_PROTOCOL_MAX, AGENT_PROTOCOL_MIN, API_VERSION, IPC_PROTOCOL_MAX, IPC_PROTOCOL_MIN,
        PRODUCT_NAME, VERSION,
    },
};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use crate::events::EventBus;
use crate::operations::OperationManager;
use crate::vault::Vault;

const LOG_RING_CAPACITY: usize = 512;

#[derive(Clone)]
pub struct LogRing {
    inner: Arc<Mutex<LogRingInner>>,
}

struct LogRingInner {
    entries: VecDeque<LogEntry>,
    error_count: u64,
    warn_count: u64,
}

impl LogRing {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(LogRingInner {
                entries: VecDeque::with_capacity(LOG_RING_CAPACITY),
                error_count: 0,
                warn_count: 0,
            })),
        }
    }

    pub fn push(&self, level: impl Into<String>, target: impl Into<String>, message: &str) {
        let level = level.into().to_ascii_lowercase();
        let entry = LogEntry {
            ts: Utc::now(),
            level: level.clone(),
            target: target.into(),
            message: redact_text(message),
        };
        if let Ok(mut guard) = self.inner.lock() {
            if level == "error" {
                guard.error_count = guard.error_count.saturating_add(1);
            } else if level == "warn" || level == "warning" {
                guard.warn_count = guard.warn_count.saturating_add(1);
            }
            if guard.entries.len() >= LOG_RING_CAPACITY {
                guard.entries.pop_front();
            }
            guard.entries.push_back(entry);
        }
    }

    pub fn summary(&self, limit: usize) -> LogSummary {
        let guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(_) => {
                return LogSummary {
                    captured_entries: 0,
                    error_count: 0,
                    warn_count: 0,
                    recent: Vec::new(),
                };
            }
        };
        let recent = guard
            .entries
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        LogSummary {
            captured_entries: guard.entries.len(),
            error_count: guard.error_count,
            warn_count: guard.warn_count,
            recent,
        }
    }
}

impl Default for LogRing {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_LOG_RING: OnceLock<LogRing> = OnceLock::new();

pub fn global_log_ring() -> &'static LogRing {
    GLOBAL_LOG_RING.get_or_init(LogRing::new)
}

pub fn record(level: &str, target: &str, message: &str) {
    global_log_ring().push(level, target, message);
}

#[derive(Default)]
struct FieldVisitor {
    message: String,
    fields: Vec<String>,
}

impl FieldVisitor {
    fn record(&mut self, field: &Field, rendered: String) {
        if field.name() == "message" {
            self.message = rendered.trim_matches('"').to_owned();
        } else {
            self.fields.push(format!("{}={rendered}", field.name()));
        }
    }
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.record(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record(field, value.to_owned());
    }
}

pub struct LogCaptureLayer;

impl<S> Layer<S> for LogCaptureLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        let message = if visitor.fields.is_empty() {
            visitor.message
        } else if visitor.message.is_empty() {
            visitor.fields.join(" ")
        } else {
            format!("{} {}", visitor.message, visitor.fields.join(" "))
        };
        global_log_ring().push(
            event.metadata().level().as_str(),
            event.metadata().target(),
            &message,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_diagnosis(
    store: &SqliteStore,
    vault: &Vault,
    events: &EventBus,
    operations: &OperationManager,
    started_at: Instant,
    active_connections: usize,
    endpoint: &str,
    database_path: &Path,
    capabilities: &[String],
) -> SkeinResult<Diagnosis> {
    let vault_status = vault.status();
    let database = store.database_diagnostics(&redact_path(database_path))?;
    let event_diagnostics = build_event_diagnostics(store, events)?;
    let tail_limit = store
        .read_setting(setting_keys::DIAGNOSTICS_LOG_TAIL_LINES)
        .ok()
        .flatten()
        .and_then(|value| value.as_u64())
        .map(|value| value as usize)
        .unwrap_or_else(|| {
            definition(setting_keys::DIAGNOSTICS_LOG_TAIL_LINES)
                .and_then(|def| def.default_value.as_u64())
                .map(|value| value as usize)
                .unwrap_or(200)
        });
    Ok(Diagnosis {
        generated_at: Utc::now(),
        product: PRODUCT_NAME.to_owned(),
        version: VERSION.to_owned(),
        api_version: API_VERSION.to_owned(),
        ipc_protocol_min: IPC_PROTOCOL_MIN,
        ipc_protocol_max: IPC_PROTOCOL_MAX,
        agent_protocol_min: AGENT_PROTOCOL_MIN,
        agent_protocol_max: AGENT_PROTOCOL_MAX,
        daemon: DaemonDiagnostics {
            pid: std::process::id(),
            uptime_s: started_at.elapsed().as_secs(),
            active_connections,
            running_operations: operations.running_count(),
            endpoint: redact_endpoint(endpoint),
        },
        database,
        vault: VaultDiagnostics {
            backend: vault_status.backend,
            available: vault_status.available,
            description: vault_status.description,
        },
        events: event_diagnostics,
        capabilities: capabilities.to_vec(),
        log_summary: global_log_ring().summary(tail_limit),
    })
}

fn build_event_diagnostics(
    store: &SqliteStore,
    events: &EventBus,
) -> SkeinResult<EventDiagnostics> {
    let (latest_seq, oldest_retained_seq, retained_count) =
        store.event_bounds().unwrap_or((0, None, 0));
    let retention_max_rows = store
        .get_setting(setting_keys::EVENTS_RETENTION_MAX_ROWS)
        .ok()
        .flatten()
        .and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or_else(|| {
            definition(setting_keys::EVENTS_RETENTION_MAX_ROWS)
                .and_then(|def| def.default_value.as_u64())
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(10_000)
        });
    let retention_max_age_hours = store
        .get_setting(setting_keys::EVENTS_RETENTION_MAX_AGE_HOURS)
        .ok()
        .flatten()
        .and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or_else(|| {
            definition(setting_keys::EVENTS_RETENTION_MAX_AGE_HOURS)
                .and_then(|def| def.default_value.as_u64())
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(168)
        });
    Ok(EventDiagnostics {
        latest_seq,
        oldest_retained_seq,
        retained_count,
        retention_max_rows,
        retention_max_age_hours,
        subscribers: events.subscriber_count(),
    })
}

fn redact_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    for variable in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(variable)
            && !home.is_empty()
            && let Some(rest) = raw.strip_prefix(&home)
        {
            return format!("~{rest}");
        }
    }
    raw.into_owned()
}

fn redact_endpoint(endpoint: &str) -> String {
    if endpoint.starts_with(r"\\.\pipe\") {
        endpoint.to_owned()
    } else {
        redact_path(Path::new(endpoint))
    }
}
