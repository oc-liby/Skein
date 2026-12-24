//! Redacted daemon diagnostics snapshot returned by `system.diagnose`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::credential::VaultBackend;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub ts: DateTime<Utc>,
    pub level: String,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogSummary {
    pub captured_entries: usize,
    pub error_count: u64,
    pub warn_count: u64,
    pub recent: Vec<LogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonDiagnostics {
    pub pid: u32,
    pub uptime_s: u64,
    pub active_connections: usize,
    pub running_operations: usize,
    pub endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseDiagnostics {
    pub path: String,
    pub ok: bool,
    pub schema_version: u32,
    pub journal_mode: String,
    pub foreign_keys: bool,
    pub size_bytes: u64,
    pub hosts: u64,
    pub groups: u64,
    pub credentials: u64,
    pub operations_total: u64,
    pub operations_running: u64,
    pub events_total: u64,
    pub audit_total: u64,
    pub idempotency_records: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultDiagnostics {
    pub backend: VaultBackend,
    pub available: bool,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventDiagnostics {
    pub latest_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_retained_seq: Option<u64>,
    pub retained_count: u64,
    pub retention_max_rows: u32,
    pub retention_max_age_hours: u32,
    pub subscribers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnosis {
    pub generated_at: DateTime<Utc>,
    pub product: String,
    pub version: String,
    pub api_version: String,
    pub ipc_protocol_min: u16,
    pub ipc_protocol_max: u16,
    pub agent_protocol_min: u16,
    pub agent_protocol_max: u16,
    pub daemon: DaemonDiagnostics,
    pub database: DatabaseDiagnostics,
    pub vault: VaultDiagnostics,
    pub events: EventDiagnostics,
    pub capabilities: Vec<String>,
    pub log_summary: LogSummary,
}
