//! SFTP streaming transfer contracts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{HostId, OperationId, SessionId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransferVerifyMode {
    /// Verify destination byte length after the transfer completes.
    #[default]
    Size,
    /// Re-read the destination and compare SHA-256 with the source digest.
    Sha256,
}

impl TransferVerifyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Sha256 => "sha256",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Put,
    Get,
}

impl TransferDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Put => "put",
            Self::Get => "get",
        }
    }
}

fn default_overwrite() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SftpPutParams {
    #[serde(default)]
    pub host_id: Option<HostId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    pub local_path: String,
    pub remote_path: String,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub chunk_size_bytes: Option<u32>,
    #[serde(default)]
    pub verify: Option<TransferVerifyMode>,
    #[serde(default)]
    pub resume: bool,
    #[serde(default = "default_overwrite")]
    pub overwrite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_bps: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SftpGetParams {
    #[serde(default)]
    pub host_id: Option<HostId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    pub remote_path: String,
    pub local_path: String,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub chunk_size_bytes: Option<u32>,
    #[serde(default)]
    pub verify: Option<TransferVerifyMode>,
    #[serde(default)]
    pub resume: bool,
    #[serde(default = "default_overwrite")]
    pub overwrite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_bps: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpTransferPreview {
    pub direction: TransferDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub local_path: String,
    pub remote_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_size_bytes: Option<u64>,
    pub max_bytes: u64,
    pub chunk_size_bytes: u32,
    pub verify: TransferVerifyMode,
    pub resume: bool,
    pub overwrite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_bps: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpTransferResult {
    pub direction: TransferDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub local_path: String,
    pub remote_path: String,
    pub file_bytes: u64,
    pub resumed_bytes: u64,
    pub transferred_bytes: u64,
    pub sha256: String,
    pub verified_by: TransferVerifyMode,
    pub chunk_size_bytes: u32,
    pub duration_ms: u64,
    pub completed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SftpMkdirParams {
    #[serde(default)]
    pub host_id: Option<HostId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpMkdirResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpProgress {
    pub operation_id: OperationId,
    pub direction: TransferDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub local_path: String,
    pub remote_path: String,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub percent: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SftpEntryType {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: SftpEntryType,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
}

fn default_list_path() -> String {
    ".".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SftpListParams {
    #[serde(default)]
    pub host_id: Option<HostId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    #[serde(default = "default_list_path")]
    pub path: String,
    #[serde(default)]
    pub max_entries: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpListPreview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub path: String,
    pub max_entries: u32,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SftpListResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub path: String,
    pub entries: Vec<SftpEntry>,
    pub total_entries: u64,
    pub returned_entries: u32,
    pub max_entries: u32,
    pub truncated: bool,
}
