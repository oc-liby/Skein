//! Durable event topics and subscription envelopes.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{EventId, RequestId, SubscriptionId};

/// Event topics follow `<domain>.<action>` and are extensible within API v1.
pub mod topics {
    pub const HOST_CREATED: &str = "host.created";
    pub const HOST_UPDATED: &str = "host.updated";
    pub const HOST_DELETED: &str = "host.deleted";

    pub const GROUP_CREATED: &str = "group.created";
    pub const GROUP_UPDATED: &str = "group.updated";
    pub const GROUP_DELETED: &str = "group.deleted";

    pub const OPERATION_QUEUED: &str = "operation.queued";
    pub const OPERATION_UPDATED: &str = "operation.updated";
    pub const OPERATION_COMPLETED: &str = "operation.completed";
    pub const OPERATION_FAILED: &str = "operation.failed";
    pub const OPERATION_CANCELLED: &str = "operation.cancelled";

    pub const NETWORK_NODE_STATE: &str = "network.node.state";
    pub const NETWORK_PATH_CHANGED: &str = "network.path.changed";
    pub const SERVICE_CREATED: &str = "service.created";
    pub const SERVICE_UPDATED: &str = "service.updated";
    pub const SERVICE_DELETED: &str = "service.deleted";
    pub const FORWARD_CREATED: &str = "forward.created";
    pub const FORWARD_UPDATED: &str = "forward.updated";
    pub const FORWARD_DELETED: &str = "forward.deleted";
    pub const FORWARD_STATE: &str = "forward.state";
    pub const FORWARD_TRAFFIC: &str = "forward.traffic";
    pub const SERVICE_PROXY_STATE: &str = "service.proxy.state";

    pub const SESSION_STATUS: &str = "session.status";
    pub const SESSION_RESIZED: &str = "session.resized";
    pub const SESSION_OUTPUT: &str = "session.output";

    pub const SFTP_PROGRESS: &str = "sftp.progress";
    pub const SETTINGS_UPDATED: &str = "settings.updated";
    pub const HOST_IMPORTED: &str = "host.imported";

    pub const ALL: &[&str] = &[
        HOST_CREATED,
        HOST_UPDATED,
        HOST_DELETED,
        GROUP_CREATED,
        GROUP_UPDATED,
        GROUP_DELETED,
        OPERATION_QUEUED,
        OPERATION_UPDATED,
        OPERATION_COMPLETED,
        OPERATION_FAILED,
        OPERATION_CANCELLED,
        NETWORK_NODE_STATE,
        NETWORK_PATH_CHANGED,
        SERVICE_CREATED,
        SERVICE_UPDATED,
        SERVICE_DELETED,
        FORWARD_CREATED,
        FORWARD_UPDATED,
        FORWARD_DELETED,
        FORWARD_STATE,
        FORWARD_TRAFFIC,
        SERVICE_PROXY_STATE,
        SESSION_STATUS,
        SESSION_RESIZED,
        SESSION_OUTPUT,
        SFTP_PROGRESS,
        SETTINGS_UPDATED,
        HOST_IMPORTED,
    ];
}

/// Matches exact topics and trailing `*` prefixes, e.g. `host.*`.
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => topic.starts_with(prefix),
        None => pattern == topic,
    }
}

pub fn any_topic_matches(patterns: &[String], topic: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|pattern| topic_matches(pattern, topic))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub id: EventId,
    pub ts: DateTime<Utc>,
    pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    pub payload: Value,
    /// Ephemeral events (for example terminal output) are delivered live and
    /// are not persisted to `event_log`. Their `seq` uses a disjoint high-bit
    /// range and `payload.seq` / offsets carry per-resource ordering.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ephemeral: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSubscribe {
    /// Empty means all topics. Supports exact names and trailing `*` prefixes.
    #[serde(default)]
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSubscribeResult {
    pub subscription_id: SubscriptionId,
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventReplayParams {
    #[serde(default)]
    pub after_seq: u64,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventReplayResult {
    pub events: Vec<EventEnvelope>,
    pub requested_after_seq: u64,
    pub latest_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_available_seq: Option<u64>,
    pub next_after_seq: u64,
    pub has_more: bool,
    pub resync_required: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_topics_match_by_prefix() {
        assert!(topic_matches("host.*", "host.created"));
        assert!(!topic_matches("host.*", "group.created"));
        assert!(topic_matches("host.created", "host.created"));
        assert!(any_topic_matches(&[], "anything.at.all"));
    }
}
