//! Asynchronous operation model for long-running CLI/GUI work.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SkeinError;
use crate::ids::{OperationId, RequestId};
use crate::version::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};

pub mod kinds {
    pub const HOST_TEST_CONNECTION: &str = "host.test_connection";
    pub const EXEC: &str = "exec";
    pub const SFTP_PUT: &str = "sftp.put";
    pub const SFTP_GET: &str = "sftp.get";
    pub const NETWORK_CONNECT: &str = "network.connect";
    pub const NODE_DEPLOY: &str = "node.deploy";
    pub const NETWORK_SERVER_DEPLOY: &str = "network.server.deploy";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl OperationStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub id: OperationId,
    pub kind: String,
    pub status: OperationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SkeinError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

fn default_operation_limit() -> u32 {
    DEFAULT_PAGE_LIMIT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OperationListQuery {
    pub status: Option<OperationStatus>,
    pub limit: u32,
    pub offset: u32,
}

impl Default for OperationListQuery {
    fn default() -> Self {
        Self {
            status: None,
            limit: default_operation_limit(),
            offset: 0,
        }
    }
}

impl OperationListQuery {
    pub fn validate(&self) -> Result<(), SkeinError> {
        if self.limit == 0 || self.limit > MAX_PAGE_LIMIT {
            return Err(SkeinError::validation(format!(
                "limit must be between 1 and {MAX_PAGE_LIMIT}"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationList {
    pub items: Vec<Operation>,
    pub total: u32,
    pub limit: u32,
    pub offset: u32,
}
