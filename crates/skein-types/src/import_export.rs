//! Portable host configuration import/export contracts. Documents contain
//! connection settings and opaque credential references, never secrets.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{CredentialRef, GroupId, HostId, NodeId};
use crate::model::{
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_ENCODING, DEFAULT_KEEPALIVE_INTERVAL_S,
    DEFAULT_KEEPALIVE_MAX_MISSES, DEFAULT_SSH_PORT, Host, HostDraft,
};
use crate::ssh::{
    DEFAULT_RECONNECT_ENABLED, DEFAULT_RECONNECT_INITIAL_DELAY_MS, DEFAULT_RECONNECT_MAX_ATTEMPTS,
    DEFAULT_RECONNECT_MAX_DELAY_MS, HostKeyPolicy, SshAlgorithmPreferences,
};

pub const HOST_EXPORT_FORMAT: &str = "skein.hosts";
pub const LEGACY_HOST_EXPORT_FORMAT: &str = "vela.hosts";
pub const HOST_EXPORT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportedGroup {
    #[serde(default)]
    pub id: GroupId,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportedHost {
    #[serde(default)]
    pub id: HostId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jump_host_names: Vec<String>,
    pub name: String,
    pub hostname: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub group_id: Option<GroupId>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub credential_ref: Option<CredentialRef>,
    #[serde(default)]
    pub network_node_id: Option<NodeId>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_credential_ref: Option<CredentialRef>,
    #[serde(default)]
    pub jump_host_ids: Vec<HostId>,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u32,
    #[serde(default = "default_keepalive_interval_s")]
    pub keepalive_interval_s: u32,
    #[serde(default = "default_keepalive_max_misses")]
    pub keepalive_max_misses: u32,
    #[serde(default = "default_encoding")]
    pub encoding: String,
    #[serde(default)]
    pub host_key_policy: HostKeyPolicy,
    #[serde(default)]
    pub known_hosts_path: Option<String>,
    #[serde(default)]
    pub host_key_pin: Option<String>,
    #[serde(default)]
    pub ssh_algorithms: SshAlgorithmPreferences,
    #[serde(default = "default_reconnect_enabled")]
    pub reconnect_enabled: bool,
    #[serde(default = "default_reconnect_max_attempts")]
    pub reconnect_max_attempts: u32,
    #[serde(default = "default_reconnect_initial_delay_ms")]
    pub reconnect_initial_delay_ms: u32,
    #[serde(default = "default_reconnect_max_delay_ms")]
    pub reconnect_max_delay_ms: u32,
}

impl ExportedHost {
    pub fn from_host(
        host: &Host,
        group_name: Option<String>,
        jump_host_names: Vec<String>,
    ) -> Self {
        let draft = host.draft();
        Self {
            id: host.id.clone(),
            group_name,
            jump_host_names,
            name: draft.name,
            hostname: draft.hostname,
            port: draft.port,
            username: draft.username,
            description: draft.description,
            group_id: draft.group_id,
            tags: draft.tags,
            credential_ref: draft.credential_ref,
            network_node_id: draft.network_node_id,
            proxy_url: draft.proxy_url,
            proxy_credential_ref: draft.proxy_credential_ref,
            jump_host_ids: draft.jump_host_ids,
            connect_timeout_ms: draft.connect_timeout_ms,
            keepalive_interval_s: draft.keepalive_interval_s,
            keepalive_max_misses: draft.keepalive_max_misses,
            encoding: draft.encoding,
            host_key_policy: draft.host_key_policy,
            known_hosts_path: draft.known_hosts_path,
            host_key_pin: draft.host_key_pin,
            ssh_algorithms: draft.ssh_algorithms,
            reconnect_enabled: draft.reconnect_enabled,
            reconnect_max_attempts: draft.reconnect_max_attempts,
            reconnect_initial_delay_ms: draft.reconnect_initial_delay_ms,
            reconnect_max_delay_ms: draft.reconnect_max_delay_ms,
        }
    }

    pub fn draft(&self) -> HostDraft {
        HostDraft {
            name: self.name.clone(),
            hostname: self.hostname.clone(),
            port: self.port,
            username: self.username.clone(),
            description: self.description.clone(),
            group_id: self.group_id.clone(),
            tags: self.tags.clone(),
            credential_ref: self.credential_ref.clone(),
            network_node_id: self.network_node_id.clone(),
            proxy_url: self.proxy_url.clone(),
            proxy_credential_ref: self.proxy_credential_ref.clone(),
            jump_host_ids: self.jump_host_ids.clone(),
            connect_timeout_ms: self.connect_timeout_ms,
            keepalive_interval_s: self.keepalive_interval_s,
            keepalive_max_misses: self.keepalive_max_misses,
            encoding: self.encoding.clone(),
            host_key_policy: self.host_key_policy,
            known_hosts_path: self.known_hosts_path.clone(),
            host_key_pin: self.host_key_pin.clone(),
            ssh_algorithms: self.ssh_algorithms.clone(),
            reconnect_enabled: self.reconnect_enabled,
            reconnect_max_attempts: self.reconnect_max_attempts,
            reconnect_initial_delay_ms: self.reconnect_initial_delay_ms,
            reconnect_max_delay_ms: self.reconnect_max_delay_ms,
        }
    }
}

fn default_port() -> u16 {
    DEFAULT_SSH_PORT
}

fn default_connect_timeout_ms() -> u32 {
    DEFAULT_CONNECT_TIMEOUT_MS
}

fn default_keepalive_interval_s() -> u32 {
    DEFAULT_KEEPALIVE_INTERVAL_S
}

fn default_keepalive_max_misses() -> u32 {
    DEFAULT_KEEPALIVE_MAX_MISSES
}

fn default_encoding() -> String {
    DEFAULT_ENCODING.to_owned()
}

fn default_reconnect_enabled() -> bool {
    DEFAULT_RECONNECT_ENABLED
}

fn default_reconnect_max_attempts() -> u32 {
    DEFAULT_RECONNECT_MAX_ATTEMPTS
}

fn default_reconnect_initial_delay_ms() -> u32 {
    DEFAULT_RECONNECT_INITIAL_DELAY_MS
}

fn default_reconnect_max_delay_ms() -> u32 {
    DEFAULT_RECONNECT_MAX_DELAY_MS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostExportDocument {
    pub format: String,
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    #[serde(default)]
    pub groups: Vec<ExportedGroup>,
    #[serde(default)]
    pub hosts: Vec<ExportedHost>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostExportParams {
    #[serde(default)]
    pub host_ids: Vec<HostId>,
    #[serde(default)]
    pub group_id: Option<GroupId>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportConflictPolicy {
    #[default]
    Fail,
    Skip,
    Overwrite,
    Rename,
}

impl ImportConflictPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Overwrite => "overwrite",
            Self::Rename => "rename",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostImportParams {
    pub document: HostExportDocument,
    #[serde(default)]
    pub conflict_policy: ImportConflictPolicy,
    #[serde(default)]
    pub allow_missing_credentials: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostImportConflict {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub resolution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostImportWarning {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostImportRef {
    pub id: HostId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostImportPreview {
    pub dry_run: bool,
    pub conflict_policy: ImportConflictPolicy,
    pub groups_to_create: u32,
    pub groups_updated: u32,
    pub hosts_to_create: Vec<String>,
    pub hosts_updated: Vec<String>,
    pub hosts_skipped: Vec<String>,
    pub hosts_renamed: Vec<String>,
    pub conflicts: Vec<HostImportConflict>,
    pub warnings: Vec<HostImportWarning>,
    pub would_fail: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostImportResult {
    pub conflict_policy: ImportConflictPolicy,
    pub groups_created: u32,
    pub groups_updated: u32,
    pub hosts_created: Vec<HostImportRef>,
    pub hosts_updated: Vec<HostImportRef>,
    pub hosts_skipped: Vec<String>,
    pub hosts_renamed: Vec<String>,
    pub warnings: Vec<HostImportWarning>,
}
