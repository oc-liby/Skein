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
use std::sync::{Arc, Mutex, RwLock};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use skein_core::credentials::{
    CredentialBundle, CredentialBundleImportParams, CredentialBundleImportResult,
    CredentialBundleKdf, CredentialExportParams, CredentialKind, CredentialMetadata,
    CredentialRefMapping, CredentialRotateResult, CredentialStatus, CredentialVault,
    inspect_secret, normalize_credential_label,
};
use skein_store::SqliteStore;
use skein_types::{CredentialRef, ErrorCode, SkeinError, SkeinResult, VaultBackend};

const VAULT_SCHEMA_VERSION: u32 = 1;
const KEYCHAIN_SERVICE: &str = "dev.skein.Skein";
const LEGACY_KEYCHAIN_SERVICE: &str = "dev.vela.Vela";
const KEYCHAIN_ACCOUNT: &str = "vault-master-key-v1";
const MASTER_KEY_BYTES: usize = 32;
const BUNDLE_SCHEMA: &str = "skein.credentials.v1";
const LEGACY_BUNDLE_SCHEMA: &str = "vela.credentials.v1";
const BUNDLE_AAD_PREFIX: &[u8] = b"skein-credentials-bundle-v1\0";
const LEGACY_BUNDLE_AAD_PREFIX: &[u8] = b"vela-credentials-bundle-v1\0";
const BUNDLE_CIPHER: &str = "xchacha20poly1305";
const BUNDLE_KDF_ALGORITHM: &str = "argon2id";
const BUNDLE_MEMORY_KIB: u32 = 64 * 1024;
const BUNDLE_ITERATIONS: u32 = 3;
const BUNDLE_PARALLELISM: u32 = 1;
const BUNDLE_SALT_BYTES: usize = 16;
const BUNDLE_NONCE_BYTES: usize = 24;
const BUNDLE_MAX_ITEMS: usize = 10_000;
const BUNDLE_MAX_CIPHERTEXT_BYTES: usize = 12 * 1024 * 1024;
const MIN_PASSPHRASE_CHARS: usize = 12;
const MAX_PASSPHRASE_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VaultBackendPreference {
    #[default]
    Auto,
    OsKeychain,
    EncryptedFile,
}

impl VaultBackendPreference {
    pub fn from_env() -> Self {
        let raw = std::env::var("SKEIN_VAULT_BACKEND")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                std::env::var("VELA_VAULT_BACKEND")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "file" | "encrypted_file" => Self::EncryptedFile,
            "keychain" | "os_keychain" => Self::OsKeychain,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultFile {
    schema_version: u32,
    #[serde(default)]
    key_backend: Option<VaultBackend>,
    #[serde(default)]
    kek_id: Option<String>,
    #[serde(default)]
    kek_rotated_at: Option<DateTime<Utc>>,
    items: BTreeMap<String, VaultItem>,
}

impl Default for VaultFile {
    fn default() -> Self {
        Self {
            schema_version: VAULT_SCHEMA_VERSION,
            key_backend: None,
            kek_id: None,
            kek_rotated_at: None,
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
    #[serde(default)]
    dek_rotated_at: Option<DateTime<Utc>>,
}

pub struct Vault {
    store: Arc<SqliteStore>,
    vault_dir: PathBuf,
    vault_path: PathBuf,
    backend: VaultBackend,
    backend_description: String,
    kek: RwLock<Zeroizing<[u8; MASTER_KEY_BYTES]>>,
    kek_id: Mutex<Option<String>>,
    file_lock: Mutex<()>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleCredentialPayload {
    source_ref: CredentialRef,
    kind: CredentialKind,
    label: String,
    secret_base64: String,
}

impl Drop for BundleCredentialPayload {
    fn drop(&mut self) {
        self.secret_base64.zeroize();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundlePayload {
    credentials: Vec<BundleCredentialPayload>,
}

impl Serialize for BundlePayload {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct BorrowedCredential<'a> {
            source_ref: &'a CredentialRef,
            kind: CredentialKind,
            label: &'a str,
            secret_base64: &'a str,
        }
        #[derive(Serialize)]
        struct BorrowedPayload<'a> {
            credentials: Vec<BorrowedCredential<'a>>,
        }
        BorrowedPayload {
            credentials: self
                .credentials
                .iter()
                .map(|item| BorrowedCredential {
                    source_ref: &item.source_ref,
                    kind: item.kind,
                    label: &item.label,
                    secret_base64: &item.secret_base64,
                })
                .collect(),
        }
        .serialize(serializer)
    }
}

impl Vault {
    pub fn open(
        store: Arc<SqliteStore>,
        data_dir: &Path,
        preference: VaultBackendPreference,
    ) -> SkeinResult<Self> {
        let vault_dir = data_dir.join("vault");
        std::fs::create_dir_all(&vault_dir).map_err(|error| {
            SkeinError::internal(format!("cannot create vault directory: {error}"))
        })?;
        set_private_dir(&vault_dir);
        let vault_path = vault_dir.join("credentials.json");
        let legacy_master_key_path = vault_dir.join("master.key");

        let preference = match preference {
            VaultBackendPreference::Auto => VaultBackendPreference::from_env(),
            explicit => explicit,
        };
        let existing_file = peek_vault_file(&vault_path)?;
        let existing_backend = existing_file
            .as_ref()
            .map(|file| resolve_existing_backend(&vault_path, file))
            .transpose()?
            .flatten();
        let backend = match existing_backend {
            Some(existing) => {
                let requested = match preference {
                    VaultBackendPreference::Auto => existing,
                    VaultBackendPreference::OsKeychain => VaultBackend::OsKeychain,
                    VaultBackendPreference::EncryptedFile => VaultBackend::EncryptedFile,
                };
                if requested != existing {
                    return Err(SkeinError::conflict(format!(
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
                    if keychain_probe_available()
                        && load_or_create_keychain_key(KEYCHAIN_ACCOUNT).is_ok()
                    {
                        VaultBackend::OsKeychain
                    } else {
                        VaultBackend::EncryptedFile
                    }
                }
            },
        };
        let stored_kek_id = existing_file
            .as_ref()
            .filter(|_| existing_backend == Some(backend))
            .and_then(|file| file.kek_id.clone());
        let (description, kek) = match backend {
            VaultBackend::EncryptedFile => {
                let key_path = master_key_path(&vault_dir, stored_kek_id.as_deref())?;
                let key = if existing_backend == Some(VaultBackend::EncryptedFile) {
                    load_existing_master_key(&key_path)?
                } else {
                    load_or_create_master_key(&legacy_master_key_path)?
                };
                (
                    format!(
                        "encrypted file fallback; master key {} (mode 0600)",
                        key_path.display()
                    ),
                    key,
                )
            }
            VaultBackend::OsKeychain => {
                let account = keychain_account(stored_kek_id.as_deref())?;
                let key = if existing_backend == Some(VaultBackend::OsKeychain) {
                    load_existing_keychain_key(&account)
                } else {
                    load_or_create_keychain_key(&account)
                }
                .map_err(|reason| {
                    SkeinError::unavailable(format!(
                        "OS keychain is unavailable for the existing vault: {reason}"
                    ))
                })?;
                (format!("OS keychain master key ({KEYCHAIN_SERVICE})"), key)
            }
        };

        let vault = Self {
            store,
            vault_dir,
            vault_path,
            backend,
            backend_description: description,
            kek: RwLock::new(Zeroizing::new(kek)),
            kek_id: Mutex::new(stored_kek_id),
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
        let mut normalized = false;
        if file.kek_rotated_at.is_none() {
            file.kek_rotated_at = Some(
                file.items
                    .values()
                    .map(|item| item.updated_at)
                    .max()
                    .unwrap_or_else(Utc::now),
            );
            normalized = true;
        }
        for item in file.items.values_mut() {
            if item.dek_rotated_at.is_none() {
                item.dek_rotated_at = Some(item.updated_at);
                normalized = true;
            }
        }
        if (file.items.len() != before || normalized)
            && let Err(error) = self.write_vault_file(&file)
        {
            tracing::warn!(code = %error.code, "failed to prune orphan vault entries");
        }
    }

    fn read_vault_file(&self) -> SkeinResult<VaultFile> {
        if !self.vault_path.exists() {
            return Ok(VaultFile {
                schema_version: VAULT_SCHEMA_VERSION,
                key_backend: Some(self.backend),
                kek_id: self.kek_id.lock().ok().and_then(|guard| guard.clone()),
                kek_rotated_at: Some(Utc::now()),
                items: BTreeMap::new(),
            });
        }
        check_private_file(&self.vault_path)?;
        let bytes = std::fs::read(&self.vault_path).map_err(|error| {
            SkeinError::internal(format!("cannot read encrypted vault: {error}"))
        })?;
        let mut file: VaultFile = serde_json::from_slice(&bytes).map_err(|error| {
            SkeinError::internal(format!("encrypted vault is corrupt: {error}"))
        })?;
        if file.schema_version != VAULT_SCHEMA_VERSION {
            return Err(SkeinError::internal(format!(
                "unsupported vault schema version {}",
                file.schema_version
            )));
        }
        if file.key_backend.is_none() {
            file.key_backend = Some(self.backend);
        }
        Ok(file)
    }

    fn write_vault_file(&self, file: &VaultFile) -> SkeinResult<()> {
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|error| SkeinError::internal(format!("serialize encrypted vault: {error}")))?;
        if let Some(parent) = self.vault_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::internal(format!("cannot create vault directory: {error}"))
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
        let write_result = (|| -> SkeinResult<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            set_create_mode_0600(&mut options);
            let mut handle = options.open(&temp).map_err(|error| {
                SkeinError::internal(format!("cannot create temporary vault: {error}"))
            })?;
            handle.write_all(&bytes).map_err(|error| {
                SkeinError::internal(format!("cannot write temporary vault: {error}"))
            })?;
            handle.sync_all().map_err(|error| {
                SkeinError::internal(format!("cannot sync temporary vault: {error}"))
            })?;
            drop(handle);
            #[cfg(windows)]
            if self.vault_path.exists() {
                std::fs::remove_file(&self.vault_path).map_err(|error| {
                    SkeinError::internal(format!("cannot replace encrypted vault: {error}"))
                })?;
            }
            std::fs::rename(&temp, &self.vault_path).map_err(|error| {
                SkeinError::internal(format!("cannot replace encrypted vault: {error}"))
            })?;
            set_private_file(&self.vault_path);
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        write_result
    }

    fn current_kek(&self) -> SkeinResult<Zeroizing<[u8; MASTER_KEY_BYTES]>> {
        let guard = self
            .kek
            .read()
            .map_err(|_| SkeinError::internal("vault key lock poisoned"))?;
        Ok(Zeroizing::new(**guard))
    }

    fn encrypt_item(
        kek: &[u8; MASTER_KEY_BYTES],
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> SkeinResult<VaultItem> {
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
            .map_err(|_| SkeinError::internal("credential encryption failed"))?;

        let wrap_aad = credential_aad(id, kind, b"vela-credential-dek-v1");
        let kek_cipher = XChaCha20Poly1305::new(kek.into());
        let wrapped_key = kek_cipher
            .encrypt(
                XNonce::from_slice(&wrap_nonce),
                Payload {
                    msg: &*dek,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| SkeinError::internal("credential data-key wrapping failed"))?;

        let now = Utc::now();
        Ok(VaultItem {
            kind,
            nonce: BASE64.encode(secret_nonce),
            ciphertext: BASE64.encode(ciphertext),
            wrapped_nonce: BASE64.encode(wrap_nonce),
            wrapped_key: BASE64.encode(wrapped_key),
            updated_at: now,
            dek_rotated_at: Some(now),
        })
    }

    fn rewrap_item(
        old_kek: &[u8; MASTER_KEY_BYTES],
        new_kek: &[u8; MASTER_KEY_BYTES],
        id: &CredentialRef,
        kind: CredentialKind,
        item: &VaultItem,
    ) -> SkeinResult<VaultItem> {
        if item.kind != kind {
            return Err(SkeinError::internal(
                "stored credential kind does not match vault metadata",
            ));
        }
        let wrap_nonce = decode_fixed::<24>(&item.wrapped_nonce, "wrapped nonce")?;
        let wrapped_key = BASE64
            .decode(&item.wrapped_key)
            .map_err(|_| SkeinError::internal("wrapped data key is not valid base64"))?;
        let wrap_aad = credential_aad(id, kind, b"vela-credential-dek-v1");
        let old_cipher = XChaCha20Poly1305::new(old_kek.into());
        let dek_bytes = old_cipher
            .decrypt(
                XNonce::from_slice(&wrap_nonce),
                Payload {
                    msg: &wrapped_key,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| SkeinError::internal("credential data-key unwrapping failed"))?;
        let dek = Zeroizing::new(dek_bytes);
        let new_wrap_nonce = random_bytes::<24>();
        let new_cipher = XChaCha20Poly1305::new(new_kek.into());
        let new_wrapped_key = new_cipher
            .encrypt(
                XNonce::from_slice(&new_wrap_nonce),
                Payload {
                    msg: &dek,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| SkeinError::internal("credential data-key wrapping failed"))?;
        Ok(VaultItem {
            kind: item.kind,
            nonce: item.nonce.clone(),
            ciphertext: item.ciphertext.clone(),
            wrapped_nonce: BASE64.encode(new_wrap_nonce),
            wrapped_key: BASE64.encode(new_wrapped_key),
            updated_at: Utc::now(),
            dek_rotated_at: item.dek_rotated_at.or(Some(item.updated_at)),
        })
    }

    fn decrypt_item(
        kek: &[u8; MASTER_KEY_BYTES],
        id: &CredentialRef,
        kind: CredentialKind,
        item: &VaultItem,
    ) -> SkeinResult<Zeroizing<Vec<u8>>> {
        if item.kind != kind {
            return Err(SkeinError::internal(
                "stored credential kind does not match vault metadata",
            ));
        }
        let wrap_nonce = decode_fixed::<24>(&item.wrapped_nonce, "wrapped nonce")?;
        let wrapped_key = BASE64
            .decode(&item.wrapped_key)
            .map_err(|_| SkeinError::internal("wrapped data key is not valid base64"))?;
        let wrap_aad = credential_aad(id, kind, b"vela-credential-dek-v1");
        let kek_cipher = XChaCha20Poly1305::new(kek.into());
        let dek_bytes = kek_cipher
            .decrypt(
                XNonce::from_slice(&wrap_nonce),
                Payload {
                    msg: &wrapped_key,
                    aad: &wrap_aad,
                },
            )
            .map_err(|_| SkeinError::internal("credential data-key unwrapping failed"))?;
        let dek_array: [u8; MASTER_KEY_BYTES] = dek_bytes.try_into().map_err(|_| {
            SkeinError::internal("unwrapped credential data key has invalid length")
        })?;
        let dek = Zeroizing::new(dek_array);

        let secret_nonce = decode_fixed::<24>(&item.nonce, "secret nonce")?;
        let ciphertext = BASE64
            .decode(&item.ciphertext)
            .map_err(|_| SkeinError::internal("credential ciphertext is not valid base64"))?;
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
            .map_err(|_| SkeinError::internal("credential decryption failed"))?;
        Ok(Zeroizing::new(plaintext))
    }

    fn password_fingerprint(
        kek: &[u8; MASTER_KEY_BYTES],
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> SkeinResult<String> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(kek)
            .map_err(|_| SkeinError::internal("cannot initialize credential fingerprint HMAC"))?;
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
        kek: &[u8; MASTER_KEY_BYTES],
        id: &CredentialRef,
        kind: CredentialKind,
        secret: &[u8],
    ) -> SkeinResult<Option<String>> {
        Ok(Some(match inspect_secret(kind, secret)? {
            Some(public) => public,
            None => Self::password_fingerprint(kek, id, kind, secret)?,
        }))
    }

    fn persist_key(&self, kek_id: &str, key: &[u8; MASTER_KEY_BYTES]) -> SkeinResult<()> {
        match self.backend {
            VaultBackend::EncryptedFile => {
                let path = master_key_path(&self.vault_dir, Some(kek_id))?;
                write_master_key_file(&path, key)
            }
            VaultBackend::OsKeychain => {
                let account = keychain_account(Some(kek_id))?;
                let entry = keyring::Entry::new(KEYCHAIN_SERVICE, &account)
                    .map_err(|error| SkeinError::unavailable(error.to_string()))?;
                let encoded = Zeroizing::new(hex::encode(key));
                entry
                    .set_password(&encoded)
                    .map_err(|error| SkeinError::unavailable(error.to_string()))
            }
        }
    }

    fn remove_replaced_key(&self, old_kek_id: Option<&str>) -> SkeinResult<()> {
        match self.backend {
            VaultBackend::EncryptedFile => {
                let path = master_key_path(&self.vault_dir, old_kek_id)?;
                if path.exists() {
                    std::fs::remove_file(&path).map_err(|error| {
                        SkeinError::internal(format!("cannot remove old master key: {error}"))
                    })?;
                }
                Ok(())
            }
            VaultBackend::OsKeychain => {
                let account = keychain_account(old_kek_id)?;
                delete_keychain_key(KEYCHAIN_SERVICE, &account)
                    .map_err(|error| SkeinError::unavailable(error.to_string()))?;
                let _ = delete_keychain_key(LEGACY_KEYCHAIN_SERVICE, &account);
                Ok(())
            }
        }
    }

    fn rotate_deks_selected(
        &self,
        selected: Option<&std::collections::BTreeSet<String>>,
        dry_run: bool,
    ) -> SkeinResult<CredentialRotateResult> {
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let kek = self.current_kek()?;
        let metadata = self.store.list_credential_metadata()?;
        let known_ids: std::collections::BTreeSet<&str> =
            metadata.iter().map(|item| item.id.as_str()).collect();
        if let Some(selected) = selected {
            for id in selected {
                if !known_ids.contains(id.as_str()) {
                    return Err(SkeinError::new(
                        ErrorCode::CredentialNotFound,
                        format!("credential {id} not found"),
                    ));
                }
            }
        }
        let mut file = self.read_vault_file()?;
        let mut rotated_ids = Vec::new();
        for (raw_id, item) in file.items.iter_mut() {
            if selected.is_some_and(|ids| !ids.contains(raw_id)) {
                continue;
            }
            let id = vault_credential_ref(raw_id)?;
            let secret = Self::decrypt_item(&kek, &id, item.kind, item)?;
            *item = Self::encrypt_item(&kek, &id, item.kind, &secret)?;
            rotated_ids.push(id);
        }
        if let Some(selected) = selected {
            for id in selected {
                if !rotated_ids
                    .iter()
                    .any(|rotated| rotated.as_str() == id.as_str())
                {
                    return Err(SkeinError::internal(format!(
                        "credential {id} metadata exists but its secret is missing from the vault"
                    )));
                }
            }
        }
        if !dry_run && !rotated_ids.is_empty() {
            self.write_vault_file(&file)?;
        }
        Ok(CredentialRotateResult {
            rotated_deks: rotated_ids.len() as u32,
            rotated_kek: false,
            rotated_ids,
            dry_run,
        })
    }

    pub fn rotate_deks(
        &self,
        id: Option<&CredentialRef>,
        dry_run: bool,
    ) -> SkeinResult<CredentialRotateResult> {
        if let Some(id) = id {
            self.metadata(id)?;
            let selected = std::collections::BTreeSet::from([id.as_str().to_owned()]);
            return self.rotate_deks_selected(Some(&selected), dry_run);
        }
        self.rotate_deks_selected(None, dry_run)
    }

    pub fn rotate_kek(&self, dry_run: bool) -> SkeinResult<CredentialRotateResult> {
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let old_kek = self.current_kek()?;
        let original_file = self.read_vault_file()?;
        let old_kek_id = original_file.kek_id.clone();
        let mut file = original_file.clone();
        let mut new_kek = Zeroizing::new([0_u8; MASTER_KEY_BYTES]);
        OsRng.fill_bytes(&mut *new_kek);
        let mut new_kek_id_bytes = [0_u8; 8];
        OsRng.fill_bytes(&mut new_kek_id_bytes);
        let new_kek_id = hex::encode(new_kek_id_bytes);
        let now = Utc::now();
        let mut fingerprint_updates = Vec::new();
        let mut rotated_ids = Vec::new();
        for (raw_id, item) in file.items.iter_mut() {
            let id = vault_credential_ref(raw_id)?;
            let rewrapped = Self::rewrap_item(&old_kek, &new_kek, &id, item.kind, item)?;
            let secret = Self::decrypt_item(&new_kek, &id, item.kind, &rewrapped)?;
            let fingerprint = Self::compute_fingerprint(&new_kek, &id, item.kind, &secret)?;
            *item = rewrapped;
            fingerprint_updates.push((id.clone(), fingerprint, now));
            rotated_ids.push(id);
        }
        file.kek_id = Some(new_kek_id.clone());
        file.kek_rotated_at = Some(now);
        let result = CredentialRotateResult {
            rotated_deks: 0,
            rotated_kek: true,
            rotated_ids,
            dry_run,
        };
        if dry_run {
            return Ok(result);
        }

        self.persist_key(&new_kek_id, &new_kek)?;
        if let Err(error) = self.write_vault_file(&file) {
            let _ = self.remove_replaced_key(Some(&new_kek_id));
            return Err(error);
        }
        if let Err(error) = self
            .store
            .update_credential_fingerprints(&fingerprint_updates)
        {
            let _ = self.write_vault_file(&original_file);
            let _ = self.remove_replaced_key(Some(&new_kek_id));
            return Err(error);
        }
        {
            let mut guard = self
                .kek
                .write()
                .map_err(|_| SkeinError::internal("vault key lock poisoned"))?;
            *guard = new_kek;
        }
        {
            let mut guard = self
                .kek_id
                .lock()
                .map_err(|_| SkeinError::internal("vault key id lock poisoned"))?;
            *guard = Some(new_kek_id);
        }
        if let Err(error) = self.remove_replaced_key(old_kek_id.as_deref()) {
            tracing::warn!(code = %error.code, "failed to remove replaced vault KEK");
        }
        Ok(result)
    }

    pub fn rotate_due(
        &self,
        now: DateTime<Utc>,
        dek_interval_days: u64,
        kek_interval_days: u64,
    ) -> SkeinResult<Vec<CredentialRotateResult>> {
        let (rotate_kek_due, due_deks) = {
            let _guard = self
                .file_lock
                .lock()
                .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
            let file = self.read_vault_file()?;
            let kek_due = kek_interval_days > 0
                && file.kek_rotated_at.is_some_and(|at| {
                    now.signed_duration_since(at) >= ChronoDuration::days(kek_interval_days as i64)
                });
            let dek_cutoff = ChronoDuration::days(dek_interval_days as i64);
            let mut due = std::collections::BTreeSet::new();
            if dek_interval_days > 0 {
                for (id, item) in &file.items {
                    let last = item.dek_rotated_at.unwrap_or(item.updated_at);
                    if now.signed_duration_since(last) >= dek_cutoff {
                        due.insert(id.clone());
                    }
                }
            }
            (kek_due, due)
        };
        let mut results = Vec::new();
        if rotate_kek_due {
            results.push(self.rotate_kek(false)?);
        }
        if !due_deks.is_empty() {
            results.push(self.rotate_deks_selected(Some(&due_deks), false)?);
        }
        Ok(results)
    }

    pub fn export_bundle(&self, params: &CredentialExportParams) -> SkeinResult<CredentialBundle> {
        validate_passphrase(&params.passphrase)?;
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let kek = self.current_kek()?;
        let all_metadata = self.store.list_credential_metadata()?;
        let selected = if params.ids.is_empty() {
            all_metadata
        } else {
            let mut by_id = BTreeMap::new();
            for item in all_metadata {
                by_id.insert(item.id.to_string(), item);
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut selected = Vec::new();
            for id in &params.ids {
                if !seen.insert(id.clone()) {
                    continue;
                }
                selected.push(by_id.get(id.as_str()).cloned().ok_or_else(|| {
                    SkeinError::new(
                        ErrorCode::CredentialNotFound,
                        format!("credential {id} not found"),
                    )
                })?);
            }
            selected
        };
        if selected.is_empty() {
            return Err(SkeinError::validation(
                "credential export requires at least one credential",
            ));
        }
        let file = self.read_vault_file()?;
        let mut credentials = Vec::with_capacity(selected.len());
        for metadata in selected {
            let item = file.items.get(metadata.id.as_str()).ok_or_else(|| {
                SkeinError::internal(format!(
                    "credential {} metadata exists but its secret is missing from the vault",
                    metadata.id
                ))
            })?;
            let secret = Self::decrypt_item(&kek, &metadata.id, metadata.kind, item)?;
            if let Some(fingerprint) = &metadata.fingerprint
                && Self::compute_fingerprint(&kek, &metadata.id, metadata.kind, &secret)?.as_deref()
                    != Some(fingerprint.as_str())
            {
                return Err(SkeinError::new(
                    ErrorCode::IntegrityMismatch,
                    format!(
                        "credential {} fingerprint does not match vault contents",
                        metadata.id
                    ),
                ));
            }
            credentials.push(BundleCredentialPayload {
                source_ref: metadata.id,
                kind: metadata.kind,
                label: metadata.label,
                secret_base64: BASE64.encode(&*secret),
            });
        }
        let item_count = credentials.len() as u32;
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&BundlePayload { credentials }).map_err(
                |error| SkeinError::internal(format!("serialize credential bundle: {error}")),
            )?);
        if plaintext.len() > BUNDLE_MAX_CIPHERTEXT_BYTES {
            return Err(SkeinError::validation(
                "credential bundle plaintext exceeds the 12 MiB limit",
            ));
        }
        let salt = random_bytes::<BUNDLE_SALT_BYTES>();
        let nonce = random_bytes::<BUNDLE_NONCE_BYTES>();
        let kdf = CredentialBundleKdf {
            algorithm: BUNDLE_KDF_ALGORITHM.to_owned(),
            salt: BASE64.encode(salt),
            memory_kib: BUNDLE_MEMORY_KIB,
            iterations: BUNDLE_ITERATIONS,
            parallelism: BUNDLE_PARALLELISM,
        };
        let key = derive_bundle_key(&params.passphrase, &kdf)?;
        let aad = bundle_aad(BUNDLE_SCHEMA, BUNDLE_AAD_PREFIX, &kdf, BUNDLE_CIPHER);
        let cipher = XChaCha20Poly1305::new((&*key).into());
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| SkeinError::internal("credential bundle encryption failed"))?;
        let digest = hex::encode(Sha256::digest(&ciphertext));
        Ok(CredentialBundle {
            schema: BUNDLE_SCHEMA.to_owned(),
            kdf,
            cipher: BUNDLE_CIPHER.to_owned(),
            nonce: BASE64.encode(nonce),
            ciphertext: BASE64.encode(ciphertext),
            ciphertext_sha256: digest,
            item_count,
        })
    }

    pub fn import_bundle(
        &self,
        params: CredentialBundleImportParams,
        dry_run: bool,
    ) -> SkeinResult<CredentialBundleImportResult> {
        validate_passphrase(&params.passphrase)?;
        let payload = decrypt_bundle(&params.bundle, &params.passphrase)?;
        if payload.credentials.len() > BUNDLE_MAX_ITEMS {
            return Err(SkeinError::validation(format!(
                "credential bundle exceeds {BUNDLE_MAX_ITEMS} items"
            )));
        }
        if payload.credentials.len() != params.bundle.item_count as usize {
            return Err(SkeinError::new(
                ErrorCode::IntegrityMismatch,
                "credential bundle item_count does not match decrypted payload",
            ));
        }

        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let kek = self.current_kek()?;
        let mut file = self.read_vault_file()?;
        let original_file = file.clone();
        let mut reserved_ids: std::collections::BTreeSet<String> = self
            .store
            .list_credential_metadata()?
            .into_iter()
            .map(|item| item.id.to_string())
            .collect();
        let now = Utc::now();
        let mut new_items = Vec::new();
        let mut mappings = Vec::new();
        let mut imported_metadata = Vec::new();
        let mut conflicts = Vec::new();
        for credential in &payload.credentials {
            let label = normalize_credential_label(&credential.label)?;
            let secret =
                Zeroizing::new(BASE64.decode(&credential.secret_base64).map_err(|_| {
                    SkeinError::validation("credential bundle contains invalid base64 secret")
                })?);
            inspect_secret(credential.kind, &secret)?;
            let imported_ref = if params.preserve_refs {
                credential.source_ref.clone()
            } else {
                CredentialRef::new()
            };
            if reserved_ids.contains(imported_ref.as_str())
                || file.items.contains_key(imported_ref.as_str())
            {
                conflicts.push(imported_ref.clone());
                continue;
            }
            reserved_ids.insert(imported_ref.to_string());
            let fingerprint =
                Self::compute_fingerprint(&kek, &imported_ref, credential.kind, &secret)?;
            let item = Self::encrypt_item(&kek, &imported_ref, credential.kind, &secret)?;
            let metadata = CredentialMetadata {
                id: imported_ref.clone(),
                kind: credential.kind,
                label: label.clone(),
                fingerprint,
                created_at: now,
                updated_at: now,
            };
            new_items.push((imported_ref.clone(), item));
            mappings.push(CredentialRefMapping {
                source_ref: credential.source_ref.clone(),
                imported_ref,
                kind: credential.kind,
                label,
            });
            imported_metadata.push(metadata);
        }
        if !conflicts.is_empty() {
            return Err(SkeinError::conflict(
                "one or more credential references already exist in the target vault",
            )
            .with_details(serde_json::json!({ "conflicts": conflicts })));
        }
        if !dry_run {
            for (id, item) in &new_items {
                file.items.insert(id.to_string(), item.clone());
            }
            if let Err(error) = self.write_vault_file(&file) {
                let _ = self.write_vault_file(&original_file);
                return Err(error);
            }
            if let Err(error) = self
                .store
                .insert_credential_metadata_batch(&imported_metadata)
            {
                let _ = self.write_vault_file(&original_file);
                return Err(error);
            }
        }
        Ok(CredentialBundleImportResult {
            imported: imported_metadata,
            mappings,
            dry_run,
        })
    }
}

impl CredentialVault for Vault {
    fn status(&self) -> CredentialStatus {
        CredentialStatus {
            backend: self.backend,
            available: true,
            description: self.backend_description.clone(),
            kek_rotated_at: self
                .read_vault_file()
                .ok()
                .and_then(|file| file.kek_rotated_at),
        }
    }

    fn list_metadata(&self) -> SkeinResult<Vec<CredentialMetadata>> {
        self.store.list_credential_metadata()
    }

    fn metadata(&self, id: &CredentialRef) -> SkeinResult<CredentialMetadata> {
        self.store.get_credential_metadata(id)
    }

    fn inspect_secret(&self, kind: CredentialKind, secret: &[u8]) -> SkeinResult<Option<String>> {
        inspect_secret(kind, secret)
    }

    fn preview_metadata(
        &self,
        kind: CredentialKind,
        label: &str,
        secret: &[u8],
    ) -> SkeinResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        let id = CredentialRef::new();
        let kek = self.current_kek()?;
        let fingerprint = Self::compute_fingerprint(&kek, &id, kind, secret)?;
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
    ) -> SkeinResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        let id = CredentialRef::new();
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let kek = self.current_kek()?;
        let fingerprint = Self::compute_fingerprint(&kek, &id, kind, secret)?;
        let now = Utc::now();
        let item = Self::encrypt_item(&kek, &id, kind, secret)?;
        let metadata = CredentialMetadata {
            id: id.clone(),
            kind,
            label,
            fingerprint,
            created_at: now,
            updated_at: now,
        };
        let original_file = self.read_vault_file()?;
        let mut file = original_file.clone();
        file.items.insert(id.as_str().to_owned(), item);
        self.write_vault_file(&file)?;
        if let Err(error) = self.store.insert_credential_metadata(&metadata) {
            let _ = self.write_vault_file(&original_file);
            return Err(error);
        }
        Ok(metadata)
    }

    fn update_label(&self, id: &CredentialRef, label: &str) -> SkeinResult<CredentialMetadata> {
        let label = normalize_credential_label(label)?;
        self.store.update_credential_label(id, &label, Utc::now())
    }

    fn with_secret(
        &self,
        id: &CredentialRef,
        use_secret: &mut dyn FnMut(&[u8]) -> SkeinResult<()>,
    ) -> SkeinResult<()> {
        let metadata = self.metadata(id)?;
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
        let kek = self.current_kek()?;
        let file = self.read_vault_file()?;
        let item = file.items.get(id.as_str()).ok_or_else(|| {
            SkeinError::internal(format!(
                "credential {id} metadata exists but its secret is missing from the vault"
            ))
        })?;
        let secret = Self::decrypt_item(&kek, id, metadata.kind, item)?;
        use_secret(&secret)
    }

    fn delete(&self, id: &CredentialRef) -> SkeinResult<()> {
        let references = self.store.hosts_referencing_credential(id)?;
        if !references.is_empty() {
            return Err(SkeinError::new(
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
                .map_err(|_| SkeinError::internal("vault lock poisoned"))?;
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

fn decode_fixed<const N: usize>(encoded: &str, label: &str) -> SkeinResult<[u8; N]> {
    let decoded = BASE64
        .decode(encoded)
        .map_err(|_| SkeinError::internal(format!("{label} is not valid base64")))?;
    decoded
        .try_into()
        .map_err(|_| SkeinError::internal(format!("{label} has invalid length")))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn vault_credential_ref(raw: &str) -> SkeinResult<CredentialRef> {
    CredentialRef::parse(raw).map_err(|error| {
        SkeinError::internal(format!("vault contains a corrupt credential ref: {error}"))
    })
}

pub(crate) fn validate_passphrase(passphrase: &str) -> SkeinResult<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(SkeinError::validation(format!(
            "credential bundle passphrase must be at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(SkeinError::validation(
            "credential bundle passphrase must be at most 1024 bytes",
        ));
    }
    if passphrase.contains('\0') {
        return Err(SkeinError::validation(
            "credential bundle passphrase must not contain NUL bytes",
        ));
    }
    Ok(())
}

fn derive_bundle_key(
    passphrase: &str,
    kdf: &CredentialBundleKdf,
) -> SkeinResult<Zeroizing<[u8; MASTER_KEY_BYTES]>> {
    if kdf.algorithm != BUNDLE_KDF_ALGORITHM {
        return Err(SkeinError::validation(format!(
            "unsupported credential bundle KDF: {}",
            kdf.algorithm
        )));
    }
    if !(16 * 1024..=256 * 1024).contains(&kdf.memory_kib)
        || !(1..=8).contains(&kdf.iterations)
        || !(1..=8).contains(&kdf.parallelism)
    {
        return Err(SkeinError::validation(
            "credential bundle Argon2id parameters are outside the accepted bounds",
        ));
    }
    let salt = decode_fixed::<BUNDLE_SALT_BYTES>(&kdf.salt, "bundle salt")?;
    let params = Params::new(
        kdf.memory_kib,
        kdf.iterations,
        kdf.parallelism,
        Some(MASTER_KEY_BYTES),
    )
    .map_err(|error| {
        SkeinError::validation(format!("invalid credential bundle KDF parameters: {error}"))
    })?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; MASTER_KEY_BYTES]);
    argon2
        .hash_password_into(passphrase.as_bytes(), &salt, &mut *key)
        .map_err(|error| {
            SkeinError::validation(format!("credential bundle key derivation failed: {error}"))
        })?;
    Ok(key)
}

fn bundle_aad(schema: &str, prefix: &[u8], kdf: &CredentialBundleKdf, cipher: &str) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(prefix);
    let memory_kib = kdf.memory_kib.to_string();
    let iterations = kdf.iterations.to_string();
    let parallelism = kdf.parallelism.to_string();
    for part in [
        schema,
        kdf.algorithm.as_str(),
        kdf.salt.as_str(),
        memory_kib.as_str(),
        iterations.as_str(),
        parallelism.as_str(),
        cipher,
    ] {
        aad.extend_from_slice(part.as_bytes());
        aad.push(0);
    }
    aad
}

fn decrypt_bundle(bundle: &CredentialBundle, passphrase: &str) -> SkeinResult<BundlePayload> {
    let (schema, prefix) = match bundle.schema.as_str() {
        BUNDLE_SCHEMA => (BUNDLE_SCHEMA, BUNDLE_AAD_PREFIX),
        LEGACY_BUNDLE_SCHEMA => (LEGACY_BUNDLE_SCHEMA, LEGACY_BUNDLE_AAD_PREFIX),
        _ => {
            return Err(SkeinError::validation(format!(
                "unsupported credential bundle schema: {}",
                bundle.schema
            )));
        }
    };
    if bundle.cipher != BUNDLE_CIPHER {
        return Err(SkeinError::validation(format!(
            "unsupported credential bundle cipher: {}",
            bundle.cipher
        )));
    }
    if bundle.item_count == 0 || bundle.item_count as usize > BUNDLE_MAX_ITEMS {
        return Err(SkeinError::validation(
            "credential bundle item_count is outside the accepted bounds",
        ));
    }
    let ciphertext = BASE64.decode(&bundle.ciphertext).map_err(|_| {
        SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "bundle ciphertext is not valid base64",
        )
    })?;
    if ciphertext.len() > BUNDLE_MAX_CIPHERTEXT_BYTES {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "credential bundle ciphertext exceeds the size limit",
        ));
    }
    let expected_digest = hex::decode(&bundle.ciphertext_sha256).map_err(|_| {
        SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "bundle checksum is not valid hex",
        )
    })?;
    if expected_digest.as_slice() != Sha256::digest(&ciphertext).as_slice() {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "credential bundle ciphertext checksum mismatch",
        ));
    }
    let key = derive_bundle_key(passphrase, &bundle.kdf)?;
    let nonce = decode_fixed::<BUNDLE_NONCE_BYTES>(&bundle.nonce, "bundle nonce")
        .map_err(|_| SkeinError::new(ErrorCode::IntegrityMismatch, "bundle nonce is invalid"))?;
    let aad = bundle_aad(schema, prefix, &bundle.kdf, &bundle.cipher);
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let plaintext = cipher
        .decrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "credential bundle passphrase is incorrect or the payload is corrupted",
            )
        })?;
    let plaintext = Zeroizing::new(plaintext);
    serde_json::from_slice(&plaintext).map_err(|_| {
        SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "decrypted credential bundle payload is invalid",
        )
    })
}

fn master_key_path(vault_dir: &Path, kek_id: Option<&str>) -> SkeinResult<PathBuf> {
    match kek_id {
        None => Ok(vault_dir.join("master.key")),
        Some(id) => {
            if id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(SkeinError::internal("vault KEK identifier is invalid"));
            }
            Ok(vault_dir.join(format!("master.key.{id}")))
        }
    }
}

fn keychain_account(kek_id: Option<&str>) -> SkeinResult<String> {
    match kek_id {
        None => Ok(KEYCHAIN_ACCOUNT.to_owned()),
        Some(id) => {
            if id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(SkeinError::internal("vault KEK identifier is invalid"));
            }
            Ok(format!("{KEYCHAIN_ACCOUNT}-{id}"))
        }
    }
}

fn write_master_key_file(path: &Path, key: &[u8; MASTER_KEY_BYTES]) -> SkeinResult<()> {
    if path.exists() {
        return Err(SkeinError::internal(format!(
            "refusing to overwrite existing master key file {}",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            SkeinError::internal(format!("cannot create vault key directory: {error}"))
        })?;
        set_private_dir(parent);
    }
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        hex::encode(random_bytes::<8>())
    ));
    let result = (|| -> SkeinResult<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        set_create_mode_0600(&mut options);
        let mut handle = options.open(&temp).map_err(|error| {
            SkeinError::internal(format!("cannot create temporary master key: {error}"))
        })?;
        handle
            .write_all(key)
            .and_then(|_| handle.sync_all())
            .map_err(|error| SkeinError::internal(format!("cannot write master key: {error}")))?;
        drop(handle);
        std::fs::rename(&temp, path)
            .map_err(|error| SkeinError::internal(format!("cannot install master key: {error}")))?;
        set_private_file(path);
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn load_or_create_master_key(path: &Path) -> SkeinResult<[u8; MASTER_KEY_BYTES]> {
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
        .map_err(|error| SkeinError::internal(format!("cannot create master key file: {error}")))?;
    handle
        .write_all(&key)
        .and_then(|_| handle.sync_all())
        .map_err(|error| SkeinError::internal(format!("cannot write master key file: {error}")))?;
    set_private_file(path);
    Ok(key)
}

fn load_existing_master_key(path: &Path) -> SkeinResult<[u8; MASTER_KEY_BYTES]> {
    if !path.exists() {
        return Err(SkeinError::unavailable(format!(
            "existing encrypted vault requires master key file {}",
            path.display()
        )));
    }
    check_private_file(path)?;
    let bytes = std::fs::read(path)
        .map_err(|error| SkeinError::internal(format!("cannot read master key file: {error}")))?;
    if bytes.len() != MASTER_KEY_BYTES {
        return Err(SkeinError::internal(
            "master key file must contain exactly 32 bytes",
        ));
    }
    let mut key = [0_u8; MASTER_KEY_BYTES];
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn peek_vault_file(path: &Path) -> SkeinResult<Option<VaultFile>> {
    if !path.exists() {
        return Ok(None);
    }
    check_private_file(path)?;
    let bytes = std::fs::read(path)
        .map_err(|error| SkeinError::internal(format!("cannot read vault: {error}")))?;
    let file: VaultFile = serde_json::from_slice(&bytes)
        .map_err(|error| SkeinError::internal(format!("encrypted vault is corrupt: {error}")))?;
    if file.schema_version != VAULT_SCHEMA_VERSION {
        return Err(SkeinError::internal(format!(
            "unsupported vault schema version {}",
            file.schema_version
        )));
    }
    Ok(Some(file))
}

fn resolve_existing_backend(path: &Path, file: &VaultFile) -> SkeinResult<Option<VaultBackend>> {
    if file.key_backend.is_none() && !file.items.is_empty() {
        let master_key_exists = match path.parent() {
            Some(parent) => master_key_path(parent, file.kek_id.as_deref())?.exists(),
            None => false,
        };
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

fn load_or_create_keychain_key(
    account: &str,
) -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let entry =
        keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|error| error.to_string())?;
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

fn load_existing_keychain_key(
    account: &str,
) -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let entry =
        keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|error| error.to_string())?;
    match entry.get_password() {
        Ok(encoded) => decode_hex_key(&encoded),
        Err(keyring::Error::NoEntry) => {
            let legacy = keyring::Entry::new(LEGACY_KEYCHAIN_SERVICE, account)
                .map_err(|error| error.to_string())?;
            let encoded = legacy.get_password().map_err(|error| error.to_string())?;
            let key = decode_hex_key(&encoded)?;
            let _ = entry.set_password(&encoded);
            Ok(key)
        }
        Err(error) => Err(error.to_string()),
    }
}

fn delete_keychain_key(service: &str, account: &str) -> std::result::Result<(), keyring::Error> {
    let entry = keyring::Entry::new(service, account)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    }
}

fn decode_hex_key(encoded: &str) -> std::result::Result<[u8; MASTER_KEY_BYTES], String> {
    let bytes =
        hex::decode(encoded.trim()).map_err(|_| "master key is not valid hex".to_owned())?;
    bytes
        .try_into()
        .map_err(|_| "master key has invalid length".to_owned())
}

#[cfg(unix)]
fn check_private_file(path: &Path) -> SkeinResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path)
        .map_err(|error| SkeinError::internal(format!("cannot inspect private file: {error}")))?;
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SkeinError::new(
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
fn check_private_file(_path: &Path) -> SkeinResult<()> {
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
        let store = Arc::new(SqliteStore::open(&dir.join("skein.db")).unwrap());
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
        let reopened_store = Arc::new(SqliteStore::open(&dir.path().join("skein.db")).unwrap());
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

    fn read_secret(vault: &Vault, id: &CredentialRef) -> Vec<u8> {
        let mut output = Vec::new();
        vault
            .with_secret(id, &mut |bytes| {
                output.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        output
    }

    #[test]
    fn rotates_deks_kek_and_due_items_without_losing_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let vault = open_test_vault(dir.path());
        let secret = b"rotation-secret-value";
        let metadata = vault
            .store_secret(CredentialKind::SshPassword, "Rotating", secret)
            .unwrap();
        let vault_file = dir.path().join("vault").join("credentials.json");
        let before: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&vault_file).unwrap()).unwrap();
        let cipher_before = before["items"][metadata.id.as_str()]["ciphertext"]
            .as_str()
            .unwrap()
            .to_owned();
        let fingerprint_before = vault.metadata(&metadata.id).unwrap().fingerprint;

        let dry = vault.rotate_deks(Some(&metadata.id), true).unwrap();
        assert_eq!(dry.rotated_deks, 1);
        assert!(dry.dry_run);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&vault_file).unwrap())
                .unwrap(),
            before
        );

        let rotated = vault.rotate_deks(Some(&metadata.id), false).unwrap();
        assert_eq!(rotated.rotated_deks, 1);
        assert_eq!(rotated.rotated_ids, vec![metadata.id.clone()]);
        assert_eq!(read_secret(&vault, &metadata.id), secret);
        let after_dek: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&vault_file).unwrap()).unwrap();
        assert_ne!(
            after_dek["items"][metadata.id.as_str()]["ciphertext"]
                .as_str()
                .unwrap(),
            cipher_before
        );
        assert_eq!(
            vault.metadata(&metadata.id).unwrap().fingerprint,
            fingerprint_before
        );

        let kek = vault.rotate_kek(false).unwrap();
        assert!(kek.rotated_kek);
        assert_eq!(kek.rotated_ids, vec![metadata.id.clone()]);
        assert_eq!(read_secret(&vault, &metadata.id), secret);
        assert_ne!(
            vault.metadata(&metadata.id).unwrap().fingerprint,
            fingerprint_before
        );
        assert!(!dir.path().join("vault").join("master.key").exists());
        assert!(vault.status().kek_rotated_at.is_some());

        let reopened = open_test_vault(dir.path());
        assert_eq!(read_secret(&reopened, &metadata.id), secret);
        let due_none = reopened.rotate_due(Utc::now(), 30, 90).unwrap();
        assert!(due_none.is_empty());
        let due_dek = reopened
            .rotate_due(Utc::now() + ChronoDuration::days(31), 30, 90)
            .unwrap();
        assert_eq!(due_dek.len(), 1);
        assert_eq!(due_dek[0].rotated_deks, 1);
        assert!(!due_dek[0].rotated_kek);
        let due_all = reopened
            .rotate_due(Utc::now() + ChronoDuration::days(100), 30, 90)
            .unwrap();
        assert!(due_all.iter().any(|item| item.rotated_kek));
        assert_eq!(read_secret(&reopened, &metadata.id), secret);
    }

    #[test]
    fn encrypted_bundle_round_trips_and_rejects_wrong_passphrase_or_tampering() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = open_test_vault(source_dir.path());
        let secret = b"bundle-migration-secret";
        let metadata = source
            .store_secret(CredentialKind::SshPassword, "Migrating", secret)
            .unwrap();
        let passphrase = "correct-horse-battery-staple";
        let bundle = source
            .export_bundle(&CredentialExportParams {
                ids: vec![metadata.id.clone()],
                passphrase: passphrase.to_owned(),
            })
            .unwrap();
        let serialized = serde_json::to_string(&bundle).unwrap();
        assert!(!serialized.contains(std::str::from_utf8(secret).unwrap()));
        assert_eq!(bundle.item_count, 1);

        let target_dir = tempfile::tempdir().unwrap();
        let target = open_test_vault(target_dir.path());
        let wrong = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: bundle.clone(),
                    passphrase: "wrong-passphrase-value".to_owned(),
                    preserve_refs: true,
                },
                false,
            )
            .unwrap_err();
        assert_eq!(wrong.code, ErrorCode::AuthFailed);

        let mut tampered = bundle.clone();
        let mut ciphertext = BASE64.decode(&tampered.ciphertext).unwrap();
        ciphertext[0] ^= 0x01;
        tampered.ciphertext = BASE64.encode(ciphertext);
        let tampered_error = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: tampered,
                    passphrase: passphrase.to_owned(),
                    preserve_refs: true,
                },
                false,
            )
            .unwrap_err();
        assert_eq!(tampered_error.code, ErrorCode::IntegrityMismatch);

        let dry = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: bundle.clone(),
                    passphrase: passphrase.to_owned(),
                    preserve_refs: true,
                },
                true,
            )
            .unwrap();
        assert!(dry.dry_run);
        assert!(target.list_metadata().unwrap().is_empty());

        let imported = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: bundle.clone(),
                    passphrase: passphrase.to_owned(),
                    preserve_refs: true,
                },
                false,
            )
            .unwrap();
        assert_eq!(imported.imported.len(), 1);
        assert_eq!(imported.mappings[0].imported_ref, metadata.id);
        assert_eq!(read_secret(&target, &metadata.id), secret);

        let conflict = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: bundle.clone(),
                    passphrase: passphrase.to_owned(),
                    preserve_refs: true,
                },
                false,
            )
            .unwrap_err();
        assert_eq!(conflict.code, ErrorCode::Conflict);

        let remapped_dir = tempfile::tempdir().unwrap();
        let remapped = open_test_vault(remapped_dir.path());
        let result = remapped
            .import_bundle(
                CredentialBundleImportParams {
                    bundle,
                    passphrase: passphrase.to_owned(),
                    preserve_refs: false,
                },
                false,
            )
            .unwrap();
        let new_ref = result.mappings[0].imported_ref.clone();
        assert_ne!(new_ref, metadata.id);
        assert_eq!(read_secret(&remapped, &new_ref), secret);
    }

    #[test]
    fn legacy_vela_credential_bundle_is_still_accepted() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = open_test_vault(source_dir.path());
        let secret = b"legacy-bundle-secret";
        let metadata = source
            .store_secret(CredentialKind::SshPassword, "Legacy", secret)
            .unwrap();
        let passphrase = "correct-horse-battery-staple";
        let bundle = source
            .export_bundle(&CredentialExportParams {
                ids: vec![metadata.id.clone()],
                passphrase: passphrase.to_owned(),
            })
            .unwrap();

        let payload = decrypt_bundle(&bundle, passphrase).unwrap();
        let plaintext = Zeroizing::new(serde_json::to_vec(&payload).unwrap());
        let mut nonce = [0_u8; BUNDLE_NONCE_BYTES];
        nonce[0] = 7;
        let key = derive_bundle_key(passphrase, &bundle.kdf).unwrap();
        let aad = bundle_aad(
            LEGACY_BUNDLE_SCHEMA,
            LEGACY_BUNDLE_AAD_PREFIX,
            &bundle.kdf,
            &bundle.cipher,
        );
        let cipher = XChaCha20Poly1305::new((&*key).into());
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_slice(),
                    aad: &aad,
                },
            )
            .unwrap();
        let legacy_bundle = CredentialBundle {
            schema: LEGACY_BUNDLE_SCHEMA.to_owned(),
            kdf: bundle.kdf.clone(),
            cipher: bundle.cipher.clone(),
            nonce: BASE64.encode(nonce),
            ciphertext_sha256: hex::encode(Sha256::digest(&ciphertext)),
            ciphertext: BASE64.encode(ciphertext),
            item_count: bundle.item_count,
        };

        let target_dir = tempfile::tempdir().unwrap();
        let target = open_test_vault(target_dir.path());
        let imported = target
            .import_bundle(
                CredentialBundleImportParams {
                    bundle: legacy_bundle,
                    passphrase: passphrase.to_owned(),
                    preserve_refs: true,
                },
                false,
            )
            .unwrap();
        assert_eq!(imported.imported.len(), 1);
        assert_eq!(read_secret(&target, &metadata.id), secret);
    }
}
