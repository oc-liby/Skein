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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kek_rotated_at: Option<DateTime<Utc>>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialRotateParams {
    #[serde(default)]
    pub id: Option<CredentialRef>,
    #[serde(default)]
    pub rotate_kek: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRotateResult {
    pub rotated_deks: u32,
    pub rotated_kek: bool,
    pub rotated_ids: Vec<CredentialRef>,
    pub dry_run: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialExportParams {
    #[serde(default)]
    pub ids: Vec<CredentialRef>,
    pub passphrase: String,
}

impl fmt::Debug for CredentialExportParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialExportParams")
            .field("ids", &self.ids)
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialBundleKdf {
    pub algorithm: String,
    pub salt: String,
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialBundle {
    pub schema: String,
    pub kdf: CredentialBundleKdf,
    pub cipher: String,
    pub nonce: String,
    pub ciphertext: String,
    pub ciphertext_sha256: String,
    pub item_count: u32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialBundleImportParams {
    pub bundle: CredentialBundle,
    pub passphrase: String,
    #[serde(default = "default_preserve_refs")]
    pub preserve_refs: bool,
}

impl fmt::Debug for CredentialBundleImportParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialBundleImportParams")
            .field("bundle", &self.bundle)
            .field("passphrase", &"<redacted>")
            .field("preserve_refs", &self.preserve_refs)
            .finish()
    }
}

fn default_preserve_refs() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRefMapping {
    pub source_ref: CredentialRef,
    pub imported_ref: CredentialRef,
    pub kind: CredentialKind,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialBundleImportResult {
    pub imported: Vec<CredentialMetadata>,
    pub mappings: Vec<CredentialRefMapping>,
    pub dry_run: bool,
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
