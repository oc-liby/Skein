//! SSH/local PTY session, and non-interactive exec contracts.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{CredentialRef, HostId, SessionId};
use crate::version::{
    DEFAULT_EXEC_MAX_OUTPUT_BYTES, DEFAULT_SESSION_COLS, DEFAULT_SESSION_OUTPUT_BUFFER_BYTES,
    DEFAULT_SESSION_ROWS, DEFAULT_SESSION_TERM,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Created,
    Connecting,
    Authenticating,
    Connected,
    Reconnecting,
    Closed,
    Failed,
}

impl SessionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Connecting => "connecting",
            Self::Authenticating => "authenticating",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Closed => "closed",
            Self::Failed => "failed",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Created | Self::Connecting | Self::Authenticating | Self::Connected
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Ssh,
    Local,
}

impl SessionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Local => "local",
        }
    }
}

/// Point-in-time session snapshot. Output bytes stay in a bounded in-memory
/// ring buffer; this snapshot only reports offsets and counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    pub host_name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    pub title: String,
    pub status: SessionStatus,
    pub encoding: String,
    pub term: String,
    pub cols: u16,
    pub rows: u16,
    pub output_buffer_bytes: u32,
    pub output_start_offset: u64,
    pub output_end_offset: u64,
    pub output_buffered_bytes: u64,
    pub output_dropped_bytes: u64,
    pub output_seq: u64,
    pub reconnect_attempts: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disconnected_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<CredentialRef>,
}

fn default_cols() -> u16 {
    DEFAULT_SESSION_COLS
}

fn default_rows() -> u16 {
    DEFAULT_SESSION_ROWS
}

fn default_term() -> String {
    DEFAULT_SESSION_TERM.to_owned()
}

fn default_output_buffer_bytes() -> u32 {
    DEFAULT_SESSION_OUTPUT_BUFFER_BYTES
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionOpenParams {
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default)]
    pub host_id: Option<HostId>,
    /// Local-only shell executable. Empty/omitted selects the platform default.
    #[serde(default)]
    pub shell: Option<String>,
    /// Local-only shell arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Local-only working directory; must exist and be a directory.
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default = "default_term")]
    pub term: String,
    #[serde(default)]
    pub encoding: Option<String>,
    #[serde(default = "default_output_buffer_bytes")]
    pub output_buffer_bytes: u32,
    #[serde(default)]
    pub pixel_width: u32,
    #[serde(default)]
    pub pixel_height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionList {
    pub items: Vec<Session>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionIdParams {
    pub id: SessionId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionReadParams {
    pub id: SessionId,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub max_bytes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReadResult {
    pub session_id: SessionId,
    pub offset: u64,
    pub next_offset: u64,
    pub oldest_offset: u64,
    pub latest_offset: u64,
    pub data: String,
    pub bytes: usize,
    pub encoding: String,
    pub truncated: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSendParams {
    pub id: SessionId,
    pub data: String,
}

impl fmt::Debug for SessionSendParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionSendParams")
            .field("id", &self.id)
            .field("data", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSendResult {
    pub session_id: SessionId,
    pub bytes: usize,
    pub sent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionResizeParams {
    pub id: SessionId,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub pixel_width: u32,
    #[serde(default)]
    pub pixel_height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecStartParams {
    #[serde(default)]
    pub host_id: Option<HostId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    pub command: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default = "default_exec_max_output_bytes")]
    pub max_output_bytes: u32,
    #[serde(default)]
    pub encoding: Option<String>,
}

fn default_exec_max_output_bytes() -> u32 {
    DEFAULT_EXEC_MAX_OUTPUT_BYTES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub truncated: bool,
    pub duration_ms: u64,
    pub encoding: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_session_params_default_to_utf8_pty_and_allow_no_host() {
        let params: SessionOpenParams = serde_json::from_value(serde_json::json!({
            "kind": "local",
            "shell": "powershell.exe",
            "args": ["-NoLogo"],
            "cwd": "C:\\work"
        }))
        .unwrap();
        assert_eq!(params.kind, SessionKind::Local);
        assert!(params.host_id.is_none());
        assert_eq!(params.shell.as_deref(), Some("powershell.exe"));
        assert_eq!(params.args, vec!["-NoLogo"]);
        assert_eq!(params.cwd.as_deref(), Some("C:\\work"));
        assert_eq!(params.cols, DEFAULT_SESSION_COLS);
        assert_eq!(params.rows, DEFAULT_SESSION_ROWS);
        assert_eq!(params.term, DEFAULT_SESSION_TERM);
        assert!(params.encoding.is_none());
    }

    #[test]
    fn ssh_params_default_kind_for_backward_compatibility() {
        let params: SessionOpenParams = serde_json::from_value(serde_json::json!({
            "host_id": "host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70"
        }))
        .unwrap();
        assert_eq!(params.kind, SessionKind::Ssh);
        assert_eq!(
            params.host_id.unwrap().as_str(),
            "host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70"
        );
        assert!(params.shell.is_none());
        assert!(params.args.is_empty());
        assert!(params.cwd.is_none());
    }

    #[test]
    fn session_serializes_optional_local_fields_without_nulls() {
        let session = Session {
            id: SessionId::new(),
            kind: SessionKind::Local,
            host_id: None,
            host_name: "Local shell".to_owned(),
            hostname: "localhost".to_owned(),
            port: 0,
            username: "tester".to_owned(),
            shell: Some("/bin/sh".to_owned()),
            title: "Local shell".to_owned(),
            status: SessionStatus::Connected,
            encoding: "utf-8".to_owned(),
            term: DEFAULT_SESSION_TERM.to_owned(),
            cols: 80,
            rows: 24,
            output_buffer_bytes: DEFAULT_SESSION_OUTPUT_BUFFER_BYTES,
            output_start_offset: 0,
            output_end_offset: 0,
            output_buffered_bytes: 0,
            output_dropped_bytes: 0,
            output_seq: 0,
            reconnect_attempts: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            connected_at: None,
            disconnected_at: None,
            closed_at: None,
            last_error: None,
            host_key_fingerprint: None,
            credential_ref: None,
        };
        let value = serde_json::to_value(&session).unwrap();
        assert_eq!(value["kind"], "local");
        assert!(value.get("host_id").is_none());
        assert_eq!(value["shell"], "/bin/sh");
        assert!(value.get("credential_ref").is_none());
    }
}
