//! Envelope-encrypted credential vault.
//!
//! A 256-bit key-encryption key (KEK) is kept in the OS keychain when
//! available, with a 0600 master-key file as the explicit fallback. Each
//! credential gets a random data-encryption key (DEK); secrets are encrypted
//! with XChaCha20-Poly1305 and the DEK is wrapped by the KEK. AAD binds every
//! ciphertext to its `credential_ref` and kind.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use vela_core::credentials::{
    CredentialKind, CredentialMetadata, CredentialStatus, CredentialVault, inspect_secret,
    normalize_credential_label,
};
use vela_store::SqliteStore;
use vela_types::{CredentialRef, ErrorCode, VaultBackend, VelaError, VelaResult};

const VAULT_SCHEMA_VERSION: u32 = 1;
const KEYCHAIN_SERVICE: &str = "dev.vela.Vela";
const KEYCHAIN_ACCOUNT: &str = "vault-master-key-v1";
const MASTER_KEY_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VaultBackendPreference {
    #[default]
    Auto,
    OsKeychain,
    EncryptedFile,
}

impl VaultBackendPreference {
    pub fn from_env() -> Self {
        match std::env::var("VELA_VAULT_BACKEND")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "file" | "encrypted_file" => Self::EncryptedFile,
            "keychain" | "os_keychain" => Self::OsKeychain,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultFile {
    schema_version: u32,
    #[serde(default)]
    key_backend: Option<VaultBackend>,
    items: BTreeMap<String, VaultItem>,
}

impl Default for VaultFile {
    fn default() -> Self {
        Self {
            schema_version: VAULT_SCHEMA_VERSION,
            key_backend: None,
            items: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultItem {
    kind: CredentialKind,
    nonce: String,
    ciphertext: String,
    wrapped_nonce: String,
    wrapped_key: String,
    updated_at: DateTime<Utc>,
}

pub struct Vault {
    store: Arc<SqliteStore>,
    vault_path: PathBuf,
    backend: VaultBackend,
    backend_description: String,
    kek: Zeroizing<[u8; MASTER_KEY_BYTES]>,
    file_lock: Mutex<()>,
}

impl Vault {
    pub fn open(
        store: Arc<SqliteStore>,
        data_dir: &Path,
        preference: VaultBackendPreference,
    ) -> VelaResult<Self> {
        let vault_dir = data_dir.join("vault");
        std::fs::create_dir_all(&vault_dir).map_err(|error| {
            VelaError::internal(format!("cannot create vault directory: {error}"))
        })?;
        set_private_dir(&vault_dir);
        let vault_path = vault_dir.join("credentials.json");
        let master_key_path = vault_dir.join("master.key");

        let preference = match preference {
            VaultBackendPreference::Auto => VaultBackendPreference::from_env(),
            explicit => explicit,
        };
        let existing_backend = peek_vault_backend(&vault_path)?;
        let backend = match existing_backend {
            Some(existing) => {
                let requested = match preference {
                    VaultBackendPreference::Auto => existing,
                    VaultBackendPreference::OsKeychain => VaultBackend::OsKeychain,
                    VaultBackendPreference::EncryptedFile => VaultBackend::EncryptedFile,
                };
                if requested != existing {
                    return Err(VelaError::conflict(format!(
                        "existing vault uses {} but {} was requested; migrate explicitly instead of rekeying",
                        existing.as_str(),
                        requested.as_str()
                    )));
                }
                existing
            }
            None => match preference {
                VaultBackendPreference::EncryptedFile => VaultBackend::EncryptedFile,
                VaultBackendPreference::OsKeychain => VaultBackend::OsKeychain,
                VaultBackendPreference::Auto => {
                    if keychain_probe_available() && load_or_create_keychain_key().is_ok() {
                        VaultBackend::OsKeychain
                    } else {
                        VaultBackend::EncryptedFile
                    }
                }
            },
        };
        let (description, kek) = match backend {
            VaultBackend::EncryptedFile => {
                let key = if existing_backend == Some(VaultBackend::EncryptedFile) {
                    load_existing_master_key(&master_key_path)?
                } else {
                    load_or_create_master_key(&master_key_path)?
                };
                (
                    format!(
                        "encrypted file fallback; master key {} (mode 0600)",
                        master_key_path.display()
                    ),
                    key,
                )
            }
            VaultBackend::OsKeychain => {
                let key = if existing_backend == Some(VaultBackend::OsKeychain) {
                    load_existing_keychain_key()
                } else {
                    load_or_create_keychain_key()
                }
                .map_err(|reason| {
                    VelaError::unavailable(format!(
                        "OS keychain is unavailable for the existing vault: {reason}"
                    ))
                })?;
                (format!("OS keychain master key ({KEYCHAIN_SERVICE})"), key)
            }
        };

        let vault = Self {
            store,
            vault_path,
            backend,
            backend_description: description,
            kek: Zeroizing::new(kek),
            file_lock: Mutex::new(()),
        };
        vault.prune_orphan_secrets();
        Ok(vault)
    }

    fn prune_orphan_secrets(&self) {
        let _guard = match self.file_lock.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let mut file = match self.read_vault_file() {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(code = %error.code, "cannot inspect vault for orphan secrets");
                return;
            }
        };
        let metadata = match self.store.list_credential_metadata() {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(code = %error.code, "cannot list credentials while reconciling vault");
                return;
            }
        };
        let known: std::collections::HashSet<&str> =
            metadata.iter().map(|item| item.id.as_str()).collect();
        let before = file.items.len();
        file.items.retain(|id, _| known.contains(id.as_str()));
        if file.items.len() != before
            && let Err(error) = self.write_vault_file(&file)
        {
            tracing::warn!(code = %error.code, "failed to prune orphan vault entries");
        }
    }

    fn read_vault_file(&self) -> VelaResult<VaultFile> {
        if !self.vault_path.exists() {
            return Ok(VaultFile {
                schema_version: VAULT_SCHEMA_VERSION,
                key_backend: Some(self.backend),
                items: BTreeMap::new(),
            });
        }
        check_private_file(&self.vault_path)?;
        let bytes = std::fs::read(&self.vault_path).map_err(|error| {
            VelaError::internal(format!("cannot read encrypted vault: {error}"))
        })?;
        let mut file: VaultFile = serde_json::from_slice(&bytes)
            .map_err(|error| VelaError::internal(format!("encrypted vault is corrupt: {error}")))?;
        if file.schema_version != VAULT_SCHEMA_VERSION {
            return Err(VelaError::internal(format!(
                "unsupported vault schema version {}",
                file.schema_version
            )));
        }
        if file.key_backend.is_none() {
            file.key_backend = Some(self.backend);
        }
        Ok(file)
    }

    fn write_vault_file(&self, file: &VaultFile) -> VelaResult<()> {
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|error| VelaError::internal(format!("serialize encrypted vault: {error}")))?;
        if let Some(parent) = self.vault_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                VelaError::internal(format!("cannot create vault directory: {error}"))
            })?;
            set_private_dir(parent);
        }
        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let temp = self.vault_path.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        let write_result = (|| -> VelaResult<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            set_create_mode_0600(&mut options);
            let mut handle = options.open(&temp).map_err(|error| {
                VelaError::internal(format!("cannot create temporary vault: {error}"))
            })?;
            handle.write_all(&bytes).map_err(|error| {
                VelaError::internal(format!("cannot write temporary vault: {error}"))
            })?;
            handle.sync_all().map_err(|error| {
                VelaError::internal(format!("cannot sync temporary vault: {error}"))
            })?;
            drop(handle);
            #[cfg(windows)]
            if self.vault_path.exists() {
                std::fs::remove_file(&self.vault_path).map_err(|error| {
                    VelaError::internal(format!("cannot replace encrypted vault: {error}"))
                })?;
            }
            std::fs::rename(&temp, &self.vault_path).map_err(|error| {
                VelaError::internal(format!("cannot replace encrypted vault: {error}"))
            })?;
            set_private_file(&self.vault_path);
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        write_result
    }

    fn encrypt_item(
        &self,
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> VelaResult<VaultItem> {
        let mut dek = Zeroizing::new([0_u8; MASTER_KEY_BYTES]);
        OsRng.fill_bytes(&mut *dek);
        let mut secret_nonce = [0_u8; 24];
        let mut wrap_nonce = [0_u8; 24];
        OsRng.fill_bytes(&mut secret_nonce);
        OsRng.fill_bytes(&mut wrap_nonce);

        let secret_aad = credential_aad(id, kind, b"vela-credential-v1");
        let cipher = XChaCha20Poly1305::new((&*dek).into());
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&secret_nonce),
                Payload {
                    msg: secret,
                    aad: &secret_aad,
                },
            )
            .map_err(|_| VelaError::internal("credential encryption failed"))?;

        let wrap_aad = credential_aad(id, kind, b"vela-credential-dek-v1");
        let kek_cipher = XChaCha20Poly1305::new((&*self.kek).into());
        let wrapped_key = kek_cipher
            .encrypt(
                XNonce::from_slice(&wrap_nonce),
                Payload {
                    msg: &*dek,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| VelaError::internal("credential data-key wrapping failed"))?;

        Ok(VaultItem {
            kind,
            nonce: BASE64.encode(secret_nonce),
            ciphertext: BASE64.encode(ciphertext),
            wrapped_nonce: BASE64.encode(wrap_nonce),
            wrapped_key: BASE64.encode(wrapped_key),
            updated_at: Utc::now(),
        })
    }

    fn decrypt_item(
        &self,
        id: &CredentialRef,
        kind: CredentialKind,
        item: &VaultItem,
    ) -> VelaResult<Zeroizing<Vec<u8>>> {
        if item.kind != kind {
            return Err(VelaError::internal(
                "stored credential kind does not match vault metadata",
            ));
        }
        let wrap_nonce = decode_fixed::<24>(&item.wrapped_nonce, "wrapped nonce")?;
        let wrapped_key = BASE64
            .decode(&item.wrapped_key)
            .map_err(|_| VelaError::internal("wrapped data key is not valid base64"))?;
        let wrap_aad = credential_aad(id, kind, b"vela-credential-dek-v1");
        let kek_cipher = XChaCha20Poly1305::new((&*self.kek).into());
        let dek_bytes = kek_cipher
            .decrypt(
                XNonce::from_slice(&wrap_nonce),
                Payload {
                    msg: &wrapped_key,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| VelaError::internal("credential data-key unwrapping failed"))?;
        let dek_array: [u8; MASTER_KEY_BYTES] = dek_bytes
            .try_into()
            .map_err(|_| VelaError::internal("unwrapped credential data key has invalid length"))?;
        let dek = Zeroizing::new(dek_array);

        let secret_nonce = decode_fixed::<24>(&item.nonce, "secret nonce")?;
        let ciphertext = BASE64
            .decode(&item.ciphertext)
            .map_err(|_| VelaError::internal("credential ciphertext is not valid base64"))?;
        let secret_aad = credential_aad(id, kind, b"vela-credential-v1");
        let cipher = XChaCha20Poly1305::new((&*dek).into());
        let plaintext = cipher
            .decrypt(
                XNonce::from_slice(&secret_nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &secret_aad,
                },
            )
            .map_err(|_| VelaError::internal("credential decryption failed"))?;
        Ok(Zeroizing::new(plaintext))
    }

    fn password_fingerprint(
        &self,
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> VelaResult<String> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&*self.kek)
            .map_err(|_| VelaError::internal("cannot initialize credential fingerprint HMAC"))?;
        mac.update(b"vela-credential-fingerprint-v1\0");
        mac.update(id.as_str().as_bytes());
        mac.update(b"\0");
        mac.update(kind.as_str().as_bytes());
        mac.update(b"\0");
        mac.update(secret);
        let digest = mac.finalize().into_bytes();
        let mut truncated = [0_u8; 16];
        truncated.copy_from_slice(&digest[..16]);
        let fingerprint = format!("hmac-sha256:{}", hex::encode(truncated));
        truncated.zeroize();
        Ok(fingerprint)
    }

    fn compute_fingerprint(
        &self,
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> VelaResult<Option<String>> {
        Ok(Some(match inspect_secret(kind, secret)? {
            Some(public) => public,
            None => self.password_fingerprint(id, kind, secret)?,
        }))
    }
}

impl CredentialVault for Vault {
    fn status(&self) -> CredentialStatus {
        CredentialStatus {
            backend: self.backend,
            available: true,
            description: self.backend_description.clone(),
        }
    }

    fn list_metadata(&self) -> VelaResult<Vec<CredentialMetadata>> {
        self.store.list_credential_metadata()
    }

    fn metadata(&self, id: &CredentialRef) -> VelaResult<CredentialMetadata> {
        self.store.get_credential_metadata(id)
    }

    fn inspect_secret(&self, kind: CredentialKind, secret: &[u8]) -> VelaResult<Option<String>> {
        inspect_secret(kind, secret)
    }

    fn preview_metadata(
        &self,
        kind: CredentialKind,
        label: &str,
        secret: &[u8],
    ) -> VelaResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        let id = CredentialRef::new();
        let fingerprint = self.compute_fingerprint(&id, kind, secret)?;
        let now = Utc::now();
        Ok(CredentialMetadata {
            id,
            kind,
            label,
            fingerprint,
            created_at: now,
            updated_at: now,
        })
    }

    fn store_secret(
        &self,
        kind: CredentialKind,
        label: &str,
        secret: &[u8],
    ) -> VelaResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        let id = CredentialRef::new();
        let fingerprint = self.compute_fingerprint(&id, kind, secret)?;
        let now = Utc::now();
        let item = self.encrypt_item(&id, kind, secret)?;
        let metadata = CredentialMetadata {
            id: id.clone(),
            kind,
            label,
            fingerprint,
            created_at: now,
            updated_at: now,
        };

        {
            let _guard = self
                .file_lock
                .lock()
                .map_err(|_| VelaError::internal("vault lock poisoned"))?;
            let mut file = self.read_vault_file()?;
            file.items.insert(id.as_str().to_owned(), item.clone());
            self.write_vault_file(&file)?;
        }
        if let Err(error) = self.store.insert_credential_metadata(&metadata) {
            if let Ok(_guard) = self.file_lock.lock()
                && let Ok(mut file) = self.read_vault_file()
            {
                file.items.remove(id.as_str());
                let _ = self.write_vault_file(&file);
            }
            return Err(error);
        }
        Ok(metadata)
    }

    fn update_label(&self, id: &CredentialRef, label: &str) -> VelaResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        self.store.update_credential_label(id, &label, Utc::now())
    }

    fn with_secret(
        &self,
        id: &CredentialRef,
        use_secret: &mut dyn FnMut(&[u8]) -> VelaResult<()>,
    ) -> VelaResult<()> {
        let metadata = self.metadata(id)?;
        let item = {
            let _guard = self
                .file_lock
                .lock()
                .map_err(|_| VelaError::internal("vault lock poisoned"))?;
            let file = self.read_vault_file()?;
            file.items.get(id.as_str()).cloned().ok_or_else(|| {
                VelaError::internal(format!(
                    "credential {id} metadata exists but its secret is missing from the vault"
                ))
            })?
        };
        let secret = self.decrypt_item(id, metadata.kind, &item)?;
        use_secret(&secret)
    }

    fn delete(&self, id: &CredentialRef) -> VelaResult<()> {
        let references = self.store.hosts_referencing_credential(id)?;
        if !references.is_empty() {
            return Err(VelaError::new(
                ErrorCode::Conflict,
                format!("credential {id} is still referenced by hosts"),
            )
            .with_details(serde_json::json!({
                "references": references,
            })));
        }
        self.metadata(id)?;
        let removed = {
            let _guard = self
                .file_lock
                .lock()
                .map_err(|_| VelaError::internal("vault lock poisoned"))?;
            let mut file = self.read_vault_file()?;
            let removed = file.items.remove(id.as_str());
            self.write_vault_file(&file)?;
            removed
        };
        if let Err(error) = self.store.delete_credential_metadata(id) {
            if let Some(item) = removed
                && let Ok(_guard) = self.file_lock.lock()
                && let Ok(mut file) = self.read_vault_file()
            {
                file.items.insert(id.as_str().to_owned(), item);
                let _ = self.write_vault_file(&file);
            }
            return Err(error);
        }
        Ok(())
    }
}

fn credential_aad(id: &CredentialRef, kind: CredentialKind, prefix: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(prefix.len() + 1 + id.as_str().len() + 1 + 16);
    aad.extend_from_slice(prefix);
    aad.push(0);
    aad.extend_from_slice(id.as_str().as_bytes());
    aad.push(0);
    aad.extend_from_slice(kind.as_str().as_bytes());
    aad
}

fn decode_fixed<const N: usize>(encoded: &str, label: &str) -> VelaResult<[u8; N]> {
    let decoded = BASE64
        .decode(encoded)
        .map_err(|_| VelaError::internal(format!("{label} is not valid base64")))?;
    decoded
        .try_into()
        .map_err(|_| VelaError::internal(format!("{label} has invalid length")))
}

fn load_or_create_master_key(path: &Path) -> VelaResult<[u8; MASTER_KEY_BYTES]> {
    if path.exists() {
        return load_existing_master_key(path);
    }
    let mut key = [0_u8; MASTER_KEY_BYTES];
    OsRng.fill_bytes(&mut key);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    set_create_mode_0600(&mut options);
    let mut handle = options
        .open(path)
        .map_err(|error| VelaError::internal(format!("cannot create master key file: {error}")))?;
    handle
        .write_all(&key)
        .and_then(|_| handle.sync_all())
        .map_err(|error| VelaError::internal(format!("cannot write master key file: {error}")))?;
    set_private_file(path);
    Ok(key)
}

fn load_existing_master_key(path: &Path) -> VelaResult<[u8; MASTER_KEY_BYTES]> {
    if !path.exists() {
        return Err(VelaError::unavailable(format!(
            "existing encrypted vault requires master key file {}",
            path.display()
        )));
    }
    check_private_file(path)?;
    let bytes = std::fs::read(path)
        .map_err(|error| VelaError::internal(format!("cannot read master key file: {error}")))?;
    if bytes.len() != MASTER_KEY_BYTES {
        return Err(VelaError::internal(
            "master key file must contain exactly 32 bytes",
        ));
    }
    let mut key = [0_u8; MASTER_KEY_BYTES];
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn peek_vault_backend(path: &Path) -> VelaResult<Option<VaultBackend>> {
    if !path.exists() {
        return Ok(None);
    }
    check_private_file(path)?;
    let bytes = std::fs::read(path)
        .map_err(|error| VelaError::internal(format!("cannot read vault: {error}")))?;
    let file: VaultFile = serde_json::from_slice(&bytes)
        .map_err(|error| VelaError::internal(format!("encrypted vault is corrupt: {error}")))?;
    if file.schema_version != VAULT_SCHEMA_VERSION {
        return Err(VelaError::internal(format!(
            "unsupported vault schema version {}",
            file.schema_version
        )));
    }
    if file.key_backend.is_none() && !file.items.is_empty() {
        let master_key_exists = path
            .parent()
            .map(|parent| parent.join("master.key").exists())
            .unwrap_or(false);
        if master_key_exists {
            return Ok(Some(VaultBackend::EncryptedFile));
        }
    }
    Ok(file.key_backend)
}

fn keychain_probe_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|value| !value.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn load_or_create_keychain_key() -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
        .map_err(|error| error.to_string())?;
    let key = match entry.get_password() {
        Ok(encoded) => decode_hex_key(&encoded)?,
        Err(keyring::Error::NoEntry) => {
            let mut generated = [0_u8; MASTER_KEY_BYTES];
            OsRng.fill_bytes(&mut generated);
            let encoded = Zeroizing::new(hex::encode(generated));
            entry
                .set_password(&encoded)
                .map_err(|error| error.to_string())?;
            generated
        }
        Err(error) => return Err(error.to_string()),
    };
    Ok(key)
}

fn load_existing_keychain_key() -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
        .map_err(|error| error.to_string())?;
    let encoded = entry.get_password().map_err(|error| error.to_string())?;
    decode_hex_key(&encoded)
}

fn decode_hex_key(encoded: &str) -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let bytes =
        hex::decode(encoded.trim()).map_err(|_| "master key is not valid hex".to_owned())?;
    bytes
        .try_into()
        .map_err(|_| "master key has invalid length".to_owned())
}

#[cfg(unix)]
fn check_private_file(path: &Path) -> VelaResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)
        .map_err(|error| VelaError::internal(format!("cannot inspect private file: {error}")))?;
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(VelaError::new(
            ErrorCode::AuthFailed,
            format!(
                "private file {} has unsafe permissions {:o}; expected 0600",
                path.display(),
                mode
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private_file(_path: &Path) -> VelaResult<()> {
    Ok(())
}

#[cfg(unix)]
fn set_create_mode_0600(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn set_create_mode_0600(_options: &mut OpenOptions) {}

#[cfg(unix)]
fn set_private_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_private_dir(_path: &Path) {}

#[cfg(unix)]
fn set_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_files(root: &Path, output: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, output);
            } else {
                output.push(path);
            }
        }
    }

    fn open_test_vault(dir: &Path) -> Vault {
        let store = Arc::new(SqliteStore::open(&dir.join("vela.db")).unwrap());
        Vault::open(store, dir, VaultBackendPreference::EncryptedFile).unwrap()
    }

    #[test]
    fn envelope_vault_never_writes_plaintext_and_uses_0600_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let vault = open_test_vault(dir.path());
        let secret = b"vault-super-secret-123!";
        let metadata = vault
            .store_secret(CredentialKind::SshPassword, "Prod", secret)
            .unwrap();
        let file_document: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("vault").join("credentials.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(file_document["key_backend"], "encrypted_file");
        let reopened_store = Arc::new(SqliteStore::open(&dir.path().join("vela.db")).unwrap());
        let reopened = Vault::open(
            reopened_store.clone(),
            dir.path(),
            VaultBackendPreference::EncryptedFile,
        )
        .unwrap();
        assert_eq!(reopened.status().backend, VaultBackend::EncryptedFile);
        let mismatch = match Vault::open(
            reopened_store,
            dir.path(),
            VaultBackendPreference::OsKeychain,
        ) {
            Ok(_) => panic!("switching an existing file vault to keychain must fail"),
            Err(error) => error,
        };
        assert_eq!(mismatch.code, ErrorCode::Conflict);
        assert_eq!(metadata.kind, CredentialKind::SshPassword);
        assert!(metadata.fingerprint.is_some());
        assert!(!format!("{metadata:?}").contains("vault-super-secret"));

        let mut round_trip = Vec::new();
        vault
            .with_secret(&metadata.id, &mut |bytes| {
                round_trip.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(round_trip, secret);

        let mut files = Vec::new();
        collect_files(dir.path(), &mut files);
        assert!(!files.is_empty());
        for path in &files {
            let bytes = std::fs::read(path).unwrap();
            assert!(
                !bytes.windows(secret.len()).any(|window| window == secret),
                "plaintext secret leaked into {}",
                path.display()
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let vault_file = dir.path().join("vault").join("credentials.json");
            let master_key = dir.path().join("vault").join("master.key");
            for path in [vault_file, master_key] {
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "unexpected mode for {}", path.display());
            }
        }

        let renamed = vault.update_label(&metadata.id, "Prod root").unwrap();
        assert_eq!(renamed.label, "Prod root");
        assert_eq!(vault.list_metadata().unwrap().len(), 1);

        vault.delete(&metadata.id).unwrap();
        assert!(vault.list_metadata().unwrap().is_empty());
        assert_eq!(
            vault
                .with_secret(&metadata.id, &mut |_| Ok(()))
                .unwrap_err()
                .code,
            ErrorCode::CredentialNotFound
        );
    }

    #[test]
    fn ciphertext_is_bound_to_credential_ref_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        let vault = open_test_vault(dir.path());
        let first = vault
            .store_secret(CredentialKind::SshPassword, "First", b"first-secret")
            .unwrap();
        let second = vault
            .store_secret(CredentialKind::SshPassword, "Second", b"second-secret")
            .unwrap();

        let vault_file = dir.path().join("vault").join("credentials.json");
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&vault_file).unwrap()).unwrap();
        let first_cipher = document["items"][first.id.as_str()]["ciphertext"].clone();
        let first_nonce = document["items"][first.id.as_str()]["nonce"].clone();
        document["items"][first.id.as_str()]["ciphertext"] =
            document["items"][second.id.as_str()]["ciphertext"].clone();
        document["items"][first.id.as_str()]["nonce"] =
            document["items"][second.id.as_str()]["nonce"].clone();
        document["items"][second.id.as_str()]["ciphertext"] = first_cipher;
        document["items"][second.id.as_str()]["nonce"] = first_nonce;
        std::fs::write(&vault_file, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
        set_private_file(&vault_file);

        let error = vault.with_secret(&first.id, &mut |_| Ok(())).unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
    }
}
