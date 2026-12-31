//! JSON RPC envelope, method names, health/version payloads, and batching.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SkeinError;
use crate::ids::{GroupId, HostId, OperationId, RequestId};

pub mod methods {
    pub const SYSTEM_HEALTH: &str = "system.health";
    pub const SYSTEM_VERSION: &str = "system.version";

    pub const HOST_LIST: &str = "host.list";
    pub const HOST_GET: &str = "host.get";
    pub const HOST_CREATE: &str = "host.create";
    pub const HOST_UPDATE: &str = "host.update";
    pub const HOST_DELETE: &str = "host.delete";
    pub const HOST_TEST_CONNECTION: &str = "host.test_connection";
    pub const HOST_EXPORT: &str = "host.export";
    pub const HOST_IMPORT: &str = "host.import";

    pub const GROUP_LIST: &str = "group.list";
    pub const GROUP_GET: &str = "group.get";
    pub const GROUP_CREATE: &str = "group.create";
    pub const GROUP_UPDATE: &str = "group.update";
    pub const GROUP_DELETE: &str = "group.delete";

    pub const OPERATION_GET: &str = "operation.get";
    pub const OPERATION_LIST: &str = "operation.list";
    pub const OPERATION_WAIT: &str = "operation.wait";
    pub const OPERATION_CANCEL: &str = "operation.cancel";

    pub const EVENT_SUBSCRIBE: &str = "event.subscribe";
    pub const EVENT_UNSUBSCRIBE: &str = "event.unsubscribe";
    pub const EVENT_REPLAY: &str = "event.replay";

    pub const BATCH_EXECUTE: &str = "batch.execute";

    pub const CREDENTIAL_STATUS: &str = "credential.status";
    pub const CREDENTIAL_LIST: &str = "credential.list";
    pub const CREDENTIAL_GET: &str = "credential.get";
    pub const CREDENTIAL_IMPORT: &str = "credential.import";
    pub const CREDENTIAL_UPDATE: &str = "credential.update";
    pub const CREDENTIAL_DELETE: &str = "credential.delete";
    pub const CREDENTIAL_ROTATE: &str = "credential.rotate";
    pub const CREDENTIAL_EXPORT: &str = "credential.export";
    pub const CREDENTIAL_IMPORT_BUNDLE: &str = "credential.import_bundle";

    pub const SESSION_OPEN: &str = "session.open";
    pub const SESSION_LIST: &str = "session.list";
    pub const SESSION_GET: &str = "session.get";
    pub const SESSION_READ: &str = "session.read";
    pub const SESSION_SEND: &str = "session.send";
    pub const SESSION_RESIZE: &str = "session.resize";
    pub const SESSION_CLOSE: &str = "session.close";

    pub const EXEC_START: &str = "exec.start";
    pub const SFTP_PUT: &str = "sftp.put";
    pub const SFTP_GET: &str = "sftp.get";
    pub const SFTP_LIST: &str = "sftp.list";
    pub const SFTP_MKDIR: &str = "sftp.mkdir";

    pub const SETTINGS_GET: &str = "settings.get";
    pub const SETTINGS_SET: &str = "settings.set";
    pub const SETTINGS_LIST: &str = "settings.list";

    pub const AUDIT_LIST: &str = "audit.list";
    pub const AUDIT_EXPORT: &str = "audit.export";

    pub const SYSTEM_DIAGNOSE: &str = "system.diagnose";

    pub const NETWORK_STATUS: &str = "network.status";
    pub const NETWORK_CONNECT: &str = "network.connect";
    pub const NETWORK_DISCONNECT: &str = "network.disconnect";
    pub const NETWORK_NODE_LIST: &str = "network.node.list";
    pub const NETWORK_SERVER_LIST: &str = "network.server.list";
    pub const NETWORK_SERVER_CREATE: &str = "network.server.create";
    pub const NETWORK_SERVER_UPDATE: &str = "network.server.update";
    pub const NETWORK_SERVER_DELETE: &str = "network.server.delete";
    pub const NETWORK_SERVER_DEPLOY: &str = "network.server.deploy";
    pub const NETWORK_SERVER_NODES: &str = "network.server.nodes";
    pub const NETWORK_GROUP_CREATE: &str = "network.group.create";
    pub const NETWORK_GROUP_LIST: &str = "network.group.list";
    pub const NETWORK_GROUP_UPDATE: &str = "network.group.update";
    pub const NETWORK_GROUP_DELETE: &str = "network.group.delete";
    pub const NETWORK_TOKEN_CREATE: &str = "network.token.create";
    pub const NETWORK_VIP_LIST: &str = "network.vip.list";
    pub const NETWORK_SET_DIRECT_MODE: &str = "network.set_direct_mode";
    pub const NETWORK_TEST: &str = "network.test";

    pub const NODE_ENROLL: &str = "node.enroll";
    pub const NODE_DEPLOY: &str = "node.deploy";
    pub const NODE_INSTALL_COMMAND: &str = "node.install_command";
    pub const NODE_AGENT_EXPORT: &str = "node.agent.export";
    pub const NODE_REVOKE: &str = "node.revoke";

    pub const SERVICE_LIST: &str = "service.list";
    pub const SERVICE_GET: &str = "service.get";
    pub const SERVICE_CREATE: &str = "service.create";
    pub const SERVICE_UPDATE: &str = "service.update";
    pub const SERVICE_DELETE: &str = "service.delete";

    pub const FORWARD_LIST: &str = "forward.list";
    pub const FORWARD_GET: &str = "forward.get";
    pub const FORWARD_CREATE: &str = "forward.create";
    pub const FORWARD_UPDATE: &str = "forward.update";
    pub const FORWARD_DELETE: &str = "forward.delete";
    pub const FORWARD_START: &str = "forward.start";
    pub const FORWARD_STOP: &str = "forward.stop";
    pub const FORWARD_STATUS: &str = "forward.status";
    pub const FORWARD_TRAFFIC_HISTORY: &str = "forward.traffic.history";

    pub const ALL: &[&str] = &[
        SYSTEM_HEALTH,
        SYSTEM_VERSION,
        HOST_LIST,
        HOST_GET,
        HOST_CREATE,
        HOST_UPDATE,
        HOST_DELETE,
        HOST_TEST_CONNECTION,
        HOST_EXPORT,
        HOST_IMPORT,
        GROUP_LIST,
        GROUP_GET,
        GROUP_CREATE,
        GROUP_UPDATE,
        GROUP_DELETE,
        OPERATION_GET,
        OPERATION_LIST,
        OPERATION_WAIT,
        OPERATION_CANCEL,
        EVENT_SUBSCRIBE,
        EVENT_UNSUBSCRIBE,
        EVENT_REPLAY,
        BATCH_EXECUTE,
        CREDENTIAL_STATUS,
        CREDENTIAL_LIST,
        CREDENTIAL_GET,
        CREDENTIAL_IMPORT,
        CREDENTIAL_UPDATE,
        CREDENTIAL_DELETE,
        CREDENTIAL_ROTATE,
        CREDENTIAL_EXPORT,
        CREDENTIAL_IMPORT_BUNDLE,
        SESSION_OPEN,
        SESSION_LIST,
        SESSION_GET,
        SESSION_READ,
        SESSION_SEND,
        SESSION_RESIZE,
        SESSION_CLOSE,
        EXEC_START,
        SFTP_PUT,
        SFTP_GET,
        SFTP_LIST,
        SFTP_MKDIR,
        SETTINGS_GET,
        SETTINGS_SET,
        SETTINGS_LIST,
        AUDIT_LIST,
        AUDIT_EXPORT,
        SYSTEM_DIAGNOSE,
        NETWORK_STATUS,
        NETWORK_CONNECT,
        NETWORK_DISCONNECT,
        NETWORK_NODE_LIST,
        NETWORK_SERVER_LIST,
        NETWORK_SERVER_CREATE,
        NETWORK_SERVER_UPDATE,
        NETWORK_SERVER_DELETE,
        NETWORK_SERVER_DEPLOY,
        NETWORK_SERVER_NODES,
        NETWORK_GROUP_CREATE,
        NETWORK_GROUP_LIST,
        NETWORK_GROUP_UPDATE,
        NETWORK_GROUP_DELETE,
        NETWORK_TOKEN_CREATE,
        NETWORK_VIP_LIST,
        NETWORK_SET_DIRECT_MODE,
        NETWORK_TEST,
        NODE_ENROLL,
        NODE_DEPLOY,
        NODE_INSTALL_COMMAND,
        NODE_AGENT_EXPORT,
        NODE_REVOKE,
        SERVICE_LIST,
        SERVICE_GET,
        SERVICE_CREATE,
        SERVICE_UPDATE,
        SERVICE_DELETE,
        FORWARD_LIST,
        FORWARD_GET,
        FORWARD_CREATE,
        FORWARD_UPDATE,
        FORWARD_DELETE,
        FORWARD_START,
        FORWARD_STOP,
        FORWARD_STATUS,
        FORWARD_TRAFFIC_HISTORY,
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: RequestId,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

impl Request {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            id: RequestId::new(),
            method: method.into(),
            params,
            dry_run: false,
            idempotency_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseMeta {
    pub server_version: String,
    pub protocol_version: u16,
    pub duration_ms: u64,
    pub dry_run: bool,
    pub idempotent_replay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SkeinError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    pub meta: ResponseMeta,
}

impl Response {
    pub fn success(
        id: RequestId,
        result: Value,
        operation_id: Option<OperationId>,
        meta: ResponseMeta,
    ) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
            operation_id,
            meta,
        }
    }

    pub fn failure(id: RequestId, error: SkeinError, meta: ResponseMeta) -> Self {
        let error = if error.request_id.is_some() {
            error
        } else {
            error.with_request_id(id.clone())
        };
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error),
            operation_id: None,
            meta,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub product: String,
    pub version: String,
    pub api_version: String,
    pub ipc_protocol_min: u16,
    pub ipc_protocol_max: u16,
    pub agent_protocol_min: u16,
    pub agent_protocol_max: u16,
    pub methods: Vec<String>,
    pub features: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageHealth {
    pub ok: bool,
    pub schema_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub status: String,
    pub version: String,
    pub api_version: String,
    pub protocol_version: u16,
    pub pid: u32,
    pub uptime_s: u64,
    pub storage: StorageHealth,
    pub active_connections: usize,
    pub event_seq: u64,
    pub running_operations: usize,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_listen: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostIdParams {
    pub id: HostId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupIdParams {
    pub id: GroupId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationIdParams {
    pub id: OperationId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostDeleteParams {
    pub id: HostId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupDeleteParams {
    pub id: GroupId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

fn default_wait_timeout_ms() -> u64 {
    crate::version::DEFAULT_WAIT_TIMEOUT_MS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationWaitParams {
    pub id: OperationId,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchItem {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchRequest {
    pub operations: Vec<BatchItem>,
    #[serde(default)]
    pub stop_on_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchItemResult {
    pub index: u32,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SkeinError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResult {
    pub items: Vec<BatchItemResult>,
    pub succeeded: u32,
    pub failed: u32,
    pub stopped_early: bool,
}
