//! SSH host and group configuration resource models.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{CredentialRef, GroupId, HostId, NodeId};
use crate::ssh::{
    DEFAULT_RECONNECT_ENABLED, DEFAULT_RECONNECT_INITIAL_DELAY_MS, DEFAULT_RECONNECT_MAX_ATTEMPTS,
    DEFAULT_RECONNECT_MAX_DELAY_MS, HostKeyPolicy, SshAlgorithmPreferences,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupRef {
    pub id: GroupId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub sort_order: i32,
    pub host_count: u32,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupCreate {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupUpdate {
    pub id: GroupId,
    pub expected_revision: u64,
    pub patch: GroupPatch,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupList {
    #[serde(default)]
    pub items: Vec<Group>,
}

/// Validated, persistence-ready host configuration (without server-assigned
/// metadata). It intentionally has no password or private-key fields: secrets
/// live in a vault and are referenced only through `credential_ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostDraft {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Host {
    pub id: HostId,
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<CredentialRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_credential_ref: Option<CredentialRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jump_host_ids: Vec<HostId>,
    pub connect_timeout_ms: u32,
    pub keepalive_interval_s: u32,
    pub keepalive_max_misses: u32,
    pub encoding: String,
    pub host_key_policy: HostKeyPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_pin: Option<String>,
    pub ssh_algorithms: SshAlgorithmPreferences,
    pub reconnect_enabled: bool,
    pub reconnect_max_attempts: u32,
    pub reconnect_initial_delay_ms: u32,
    pub reconnect_max_delay_ms: u32,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Host {
    pub fn draft(&self) -> HostDraft {
        HostDraft {
            name: self.name.clone(),
            hostname: self.hostname.clone(),
            port: self.port,
            username: self.username.clone(),
            description: self.description.clone(),
            group_id: self.group.as_ref().map(|group| group.id.clone()),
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

pub const DEFAULT_SSH_PORT: u16 = 22;
pub const DEFAULT_CONNECT_TIMEOUT_MS: u32 = 10_000;
pub const DEFAULT_KEEPALIVE_INTERVAL_S: u32 = 30;
pub const DEFAULT_KEEPALIVE_MAX_MISSES: u32 = 3;
pub const DEFAULT_ENCODING: &str = "utf-8";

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
pub struct HostCreate {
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

impl HostCreate {
    pub fn into_draft(self) -> HostDraft {
        HostDraft {
            name: self.name,
            hostname: self.hostname,
            port: self.port,
            username: self.username,
            description: self.description,
            group_id: self.group_id,
            tags: self.tags,
            credential_ref: self.credential_ref,
            network_node_id: self.network_node_id,
            proxy_url: self.proxy_url,
            proxy_credential_ref: self.proxy_credential_ref,
            jump_host_ids: self.jump_host_ids,
            connect_timeout_ms: self.connect_timeout_ms,
            keepalive_interval_s: self.keepalive_interval_s,
            keepalive_max_misses: self.keepalive_max_misses,
            encoding: self.encoding,
            host_key_policy: self.host_key_policy,
            known_hosts_path: self.known_hosts_path,
            host_key_pin: self.host_key_pin,
            ssh_algorithms: self.ssh_algorithms,
            reconnect_enabled: self.reconnect_enabled,
            reconnect_max_attempts: self.reconnect_max_attempts,
            reconnect_initial_delay_ms: self.reconnect_initial_delay_ms,
            reconnect_max_delay_ms: self.reconnect_max_delay_ms,
        }
    }
}

/// PATCH semantics. Absent fields are unchanged; explicit `null` clears
/// nullable fields via the `double_option` deserializer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub group_id: Option<Option<GroupId>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub credential_ref: Option<Option<CredentialRef>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub network_node_id: Option<Option<NodeId>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub proxy_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub proxy_credential_ref: Option<Option<CredentialRef>>,
    #[serde(default)]
    pub jump_host_ids: Option<Vec<HostId>>,
    #[serde(default)]
    pub connect_timeout_ms: Option<u32>,
    #[serde(default)]
    pub keepalive_interval_s: Option<u32>,
    #[serde(default)]
    pub keepalive_max_misses: Option<u32>,
    #[serde(default)]
    pub encoding: Option<String>,
    #[serde(default)]
    pub host_key_policy: Option<HostKeyPolicy>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub known_hosts_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option::deserialize")]
    pub host_key_pin: Option<Option<String>>,
    #[serde(default)]
    pub ssh_algorithms: Option<SshAlgorithmPreferences>,
    #[serde(default)]
    pub reconnect_enabled: Option<bool>,
    #[serde(default)]
    pub reconnect_max_attempts: Option<u32>,
    #[serde(default)]
    pub reconnect_initial_delay_ms: Option<u32>,
    #[serde(default)]
    pub reconnect_max_delay_ms: Option<u32>,
}

impl HostPatch {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.hostname.is_none()
            && self.port.is_none()
            && self.username.is_none()
            && self.description.is_none()
            && self.group_id.is_none()
            && self.tags.is_none()
            && self.credential_ref.is_none()
            && self.network_node_id.is_none()
            && self.proxy_url.is_none()
            && self.proxy_credential_ref.is_none()
            && self.jump_host_ids.is_none()
            && self.connect_timeout_ms.is_none()
            && self.keepalive_interval_s.is_none()
            && self.keepalive_max_misses.is_none()
            && self.encoding.is_none()
            && self.host_key_policy.is_none()
            && self.known_hosts_path.is_none()
            && self.host_key_pin.is_none()
            && self.ssh_algorithms.is_none()
            && self.reconnect_enabled.is_none()
            && self.reconnect_max_attempts.is_none()
            && self.reconnect_initial_delay_ms.is_none()
            && self.reconnect_max_delay_ms.is_none()
    }

    pub fn apply_to(&self, draft: &mut HostDraft) {
        if let Some(name) = &self.name {
            draft.name = name.clone();
        }
        if let Some(hostname) = &self.hostname {
            draft.hostname = hostname.clone();
        }
        if let Some(port) = self.port {
            draft.port = port;
        }
        if let Some(username) = &self.username {
            draft.username = username.clone();
        }
        if let Some(description) = &self.description {
            draft.description = description.clone();
        }
        if let Some(group_id) = &self.group_id {
            draft.group_id = group_id.clone();
        }
        if let Some(tags) = &self.tags {
            draft.tags = tags.clone();
        }
        if let Some(credential_ref) = &self.credential_ref {
            draft.credential_ref = credential_ref.clone();
        }
        if let Some(network_node_id) = &self.network_node_id {
            draft.network_node_id = network_node_id.clone();
        }
        if let Some(proxy_url) = &self.proxy_url {
            draft.proxy_url = proxy_url.clone();
        }
        if let Some(proxy_credential_ref) = &self.proxy_credential_ref {
            draft.proxy_credential_ref = proxy_credential_ref.clone();
        }
        if let Some(jump_host_ids) = &self.jump_host_ids {
            draft.jump_host_ids = jump_host_ids.clone();
        }
        if let Some(timeout) = self.connect_timeout_ms {
            draft.connect_timeout_ms = timeout;
        }
        if let Some(interval) = self.keepalive_interval_s {
            draft.keepalive_interval_s = interval;
        }
        if let Some(misses) = self.keepalive_max_misses {
            draft.keepalive_max_misses = misses;
        }
        if let Some(encoding) = &self.encoding {
            draft.encoding = encoding.clone();
        }
        if let Some(policy) = self.host_key_policy {
            draft.host_key_policy = policy;
        }
        if let Some(path) = &self.known_hosts_path {
            draft.known_hosts_path = path.clone();
        }
        if let Some(pin) = &self.host_key_pin {
            draft.host_key_pin = pin.clone();
        }
        if let Some(preferences) = &self.ssh_algorithms {
            draft.ssh_algorithms = preferences.clone();
        }
        if let Some(enabled) = self.reconnect_enabled {
            draft.reconnect_enabled = enabled;
        }
        if let Some(attempts) = self.reconnect_max_attempts {
            draft.reconnect_max_attempts = attempts;
        }
        if let Some(delay) = self.reconnect_initial_delay_ms {
            draft.reconnect_initial_delay_ms = delay;
        }
        if let Some(delay) = self.reconnect_max_delay_ms {
            draft.reconnect_max_delay_ms = delay;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostUpdate {
    pub id: HostId,
    pub expected_revision: u64,
    pub patch: HostPatch,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSort {
    #[default]
    Name,
    Hostname,
    CreatedAt,
    UpdatedAt,
}

fn default_page_limit() -> u32 {
    crate::version::DEFAULT_PAGE_LIMIT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostListQuery {
    pub search: Option<String>,
    pub group_id: Option<GroupId>,
    pub tags: Vec<String>,
    pub limit: u32,
    pub offset: u32,
    pub sort: HostSort,
    pub descending: bool,
}

impl Default for HostListQuery {
    fn default() -> Self {
        Self {
            search: None,
            group_id: None,
            tags: Vec::new(),
            limit: default_page_limit(),
            offset: 0,
            sort: HostSort::Name,
            descending: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteResult {
    pub id: String,
    pub deleted: bool,
}

pub mod double_option {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_distinguishes_absent_and_null() {
        let patch: HostPatch =
            serde_json::from_str(r#"{"description": null, "tags": ["prod"]}"#).unwrap();
        assert_eq!(patch.description, Some(None));
        assert_eq!(patch.tags, Some(vec!["prod".to_owned()]));
        assert!(patch.name.is_none());
    }

    #[test]
    fn host_payloads_reject_inline_secret_fields() {
        let result = serde_json::from_str::<HostCreate>(
            r#"{"name":"x","hostname":"example.com","username":"root","password":"secret"}"#,
        );
        assert!(result.is_err(), "unknown secret fields must be rejected");
    }
}
