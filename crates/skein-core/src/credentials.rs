//! Credential boundary: secrets remain inside the daemon/vault and are never
//! accepted from or returned to the AI CLI or local IPC clients.

use serde::Deserialize;

pub use skein_types::{
    CredentialBundle, CredentialBundleImportParams, CredentialBundleImportResult,
    CredentialBundleKdf, CredentialExportParams, CredentialImportParams, CredentialKind,
    CredentialList, CredentialMetadata, CredentialRefMapping, CredentialRotateParams,
    CredentialRotateResult, CredentialStatus, CredentialUpdateParams, VaultBackend,
};
use skein_types::{CredentialRef, SkeinError, SkeinResult};

const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_PRIVATE_KEY_BYTES: usize = 1024 * 1024;

/// Internal-only vault port for the daemon's SSH engine. Implementations back
/// this with the OS keychain or an envelope-encrypted store; no RPC method
/// maps to `store_secret` or `with_secret`, and neither CLI nor GUI ever
/// receives secret bytes through IPC.
pub trait CredentialVault: Send + Sync {
    fn status(&self) -> CredentialStatus;
    fn list_metadata(&self) -> SkeinResult<Vec<CredentialMetadata>>;
    fn metadata(&self, id: &CredentialRef) -> SkeinResult<CredentialMetadata>;
    fn inspect_secret(&self, kind: CredentialKind, secret: &[u8]) -> SkeinResult<Option<String>>;
    fn preview_metadata(
        &self,
        kind: CredentialKind,
        label: &str,
        secret: &[u8],
    ) -> SkeinResult<CredentialMetadata>;
    fn store_secret(
        &self,
        kind: CredentialKind,
        label: &str,
        secret: &[u8],
    ) -> SkeinResult<CredentialMetadata>;
    fn update_label(&self, id: &CredentialRef, label: &str) -> SkeinResult<CredentialMetadata>;
    fn with_secret(
        &self,
        id: &CredentialRef,
        use_secret: &mut dyn FnMut(&[u8]) -> SkeinResult<()>,
    ) -> SkeinResult<()>;
    fn delete(&self, id: &CredentialRef) -> SkeinResult<()>;
}

pub fn normalize_credential_label(raw: &str) -> SkeinResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation("credential label must not be empty"));
    }
    if trimmed.chars().count() > 128 {
        return Err(SkeinError::validation(
            "credential label must be at most 128 characters",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SkeinError::validation(
            "credential label must not contain control characters",
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_host_credential_kind(kind: CredentialKind) -> SkeinResult<()> {
    if kind.is_ssh_login() {
        Ok(())
    } else {
        Err(SkeinError::validation(format!(
            "credential kind {} cannot be used for SSH host login",
            kind.as_str()
        )))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateKeyEnvelope {
    private_key: String,
    #[serde(default)]
    passphrase: Option<String>,
}

fn split_private_key_secret(secret_text: &str) -> SkeinResult<(String, Option<String>)> {
    let trimmed = secret_text.trim();
    if trimmed.starts_with('{') {
        let envelope: PrivateKeyEnvelope = serde_json::from_str(trimmed).map_err(|error| {
            SkeinError::validation(format!("ssh_private_key secret JSON is invalid: {error}"))
        })?;
        Ok((envelope.private_key, envelope.passphrase))
    } else {
        Ok((secret_text.to_owned(), None))
    }
}

/// Decodes an OpenSSH/PEM private key from vault bytes. Input may be raw key
/// text or a JSON envelope `{"private_key":"...","passphrase":"..."}`.
pub fn decode_private_key_secret(secret: &[u8]) -> SkeinResult<russh::keys::PrivateKey> {
    if secret.is_empty() || secret.len() > MAX_PRIVATE_KEY_BYTES {
        return Err(SkeinError::validation(
            "ssh_private_key secret must be between 1 byte and 1 MiB",
        ));
    }
    let text = std::str::from_utf8(secret)
        .map_err(|_| SkeinError::validation("ssh_private_key secret must be valid UTF-8"))?;
    let (key_text, passphrase) = split_private_key_secret(text)?;
    russh::keys::decode_secret_key(&key_text, passphrase.as_deref()).map_err(|error| {
        if matches!(error, russh::keys::Error::KeyIsEncrypted) {
            SkeinError::validation(
                "ssh_private_key is encrypted; provide JSON with `private_key` and `passphrase`",
            )
        } else {
            SkeinError::validation(format!("invalid ssh_private_key: {error}"))
        }
    })
}

/// Validates secret shape without returning or persisting secret bytes.
/// Private keys yield a public-key SHA-256 fingerprint; other kinds use a
/// vault-keyed HMAC computed by the vault implementation.
pub fn inspect_secret(kind: CredentialKind, secret: &[u8]) -> SkeinResult<Option<String>> {
    if secret.is_empty() {
        return Err(SkeinError::validation("secret must not be empty"));
    }
    match kind {
        CredentialKind::SshPrivateKey => {
            let key = decode_private_key_secret(secret)?;
            Ok(Some(
                key.public_key()
                    .fingerprint(russh::keys::ssh_key::HashAlg::Sha256)
                    .to_string(),
            ))
        }
        CredentialKind::SshPassword
        | CredentialKind::SshKeyPassphrase
        | CredentialKind::ProxyPassword => {
            if secret.len() > MAX_PASSWORD_BYTES {
                return Err(SkeinError::validation(
                    "password secret must be at most 1024 bytes",
                ));
            }
            if secret.contains(&0) {
                return Err(SkeinError::validation(
                    "password secret must not contain NUL bytes",
                ));
            }
            std::str::from_utf8(secret)
                .map_err(|_| SkeinError::validation("password secret must be valid UTF-8"))?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_labels_and_host_credential_kinds() {
        assert_eq!(
            normalize_credential_label("  Prod root  ").unwrap(),
            "Prod root"
        );
        assert!(normalize_credential_label(" ").is_err());
        assert!(validate_host_credential_kind(CredentialKind::SshPassword).is_ok());
        assert!(validate_host_credential_kind(CredentialKind::SshPrivateKey).is_ok());
        assert!(validate_host_credential_kind(CredentialKind::ProxyPassword).is_err());
    }

    #[test]
    fn validates_password_secret_without_leaking_it() {
        assert!(inspect_secret(CredentialKind::SshPassword, b"correct horse").is_ok());
        let error = inspect_secret(CredentialKind::SshPassword, b"has\0nul").unwrap_err();
        assert!(!error.message.contains("has"));
    }
}
