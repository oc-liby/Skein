//! Credential metadata and one-way enrollment contracts.
//!
//! Secret bytes are accepted only by the one-way `credential.import` request
//! and are never returned through RPC, events, logs, or SQLite. Every
//! subsequent operation references a credential by `CredentialRef`.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::CredentialRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    SshPassword,
    SshPrivateKey,
    SshKeyPassphrase,
    ProxyPassword,
}

impl CredentialKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SshPassword => "ssh_password",
            Self::SshPrivateKey => "ssh_private_key",
            Self::SshKeyPassphrase => "ssh_key_passphrase",
            Self::ProxyPassword => "proxy_password",
        }
    }

    pub const fn is_ssh_login(self) -> bool {
        matches!(self, Self::SshPassword | Self::SshPrivateKey)
    }
}

/// Metadata safe to return through IPC, render in GUI lists, and record in
/// audits. It contains no reversible representation of the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialMetadata {
    pub id: CredentialRef,
    pub kind: CredentialKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialList {
    pub items: Vec<CredentialMetadata>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultBackend {
    OsKeychain,
    EncryptedFile,
}

impl VaultBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OsKeychain => "os_keychain",
            Self::EncryptedFile => "encrypted_file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialStatus {
    pub backend: VaultBackend,
    pub available: bool,
    pub description: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialImportParams {
    pub kind: CredentialKind,
    pub label: String,
    pub secret: String,
}

impl fmt::Debug for CredentialImportParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialImportParams")
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("secret", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialIdParams {
    pub id: CredentialRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialUpdateParams {
    pub id: CredentialRef,
    pub label: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_debug_redacts_secret() {
        let params = CredentialImportParams {
            kind: CredentialKind::SshPassword,
            label: "prod".to_owned(),
            secret: "top-secret-value".to_owned(),
        };
        let rendered = format!("{params:?}");
        assert!(!rendered.contains("top-secret-value"));
        assert!(rendered.contains("<redacted>"));
    }
}
