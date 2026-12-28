//! Opt-in desktop updater.
//!
//! Update channels are disabled by default and no official server is built in.
//! Users explicitly configure a local path or HTTPS manifest plus an Ed25519
//! public key (and a CA bundle for HTTPS). Every manifest is verified before
//! parsing; every downloaded artifact is verified for size and SHA-256 before
//! an installer can be launched with explicit confirmation.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use ring::signature::{ED25519, UnparsedPublicKey};
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use skein_types::{ErrorCode, SkeinError, SkeinResult, version::VERSION};
use tauri::State;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url as WebUrl;

use crate::AppState;

const UPDATE_SCHEMA: &str = "skein.update.v1";
const LEGACY_UPDATE_SCHEMA: &str = "vela.update.v1";
const UPDATE_DIR: &str = "updates";
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_REDIRECTS: u8 = 5;
const MAX_HTTP_HEAD_BYTES: usize = 64 * 1024;
const MAX_HTTP_LINE_BYTES: usize = 8 * 1024;
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub enabled: bool,
    pub manifest_source: String,
    pub signature_source: String,
    pub public_key_path: String,
    pub ca_cert_path: String,
    pub check_on_startup: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateAssetView {
    pub name: String,
    pub platform: String,
    pub arch: String,
    pub kind: String,
    pub size: u64,
    pub sha256: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded_path: Option<String>,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResponse {
    pub enabled: bool,
    pub current_version: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<UpdateAssetView>,
    pub signature_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key_fingerprint: Option<String>,
    pub message: String,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateDownloadResponse {
    pub release: UpdateCheckResponse,
    pub artifact_path: String,
    pub manifest_path: String,
    pub verified: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateInstallRequest {
    pub version: String,
    pub asset_name: String,
    pub confirm: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInstallResponse {
    pub launched: bool,
    pub manual_required: bool,
    pub installer_path: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct UpdateManifest {
    schema: String,
    version: String,
    #[serde(default = "default_min_version")]
    min_version: String,
    #[serde(default = "default_signature_required")]
    signature_required: bool,
    #[serde(default)]
    notes_url: Option<String>,
    #[serde(default)]
    assets: Vec<UpdateAsset>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct UpdateAsset {
    name: String,
    platform: String,
    arch: String,
    kind: String,
    size: u64,
    sha256: String,
    url: String,
}

fn default_min_version() -> String {
    "0.0.0".to_owned()
}

fn default_signature_required() -> bool {
    true
}

#[derive(Debug, Clone)]
enum FetchSource {
    Local(PathBuf),
    Https(WebUrl),
}

impl FetchSource {
    fn display(&self) -> String {
        match self {
            Self::Local(path) => path.display().to_string(),
            Self::Https(url) => url.to_string(),
        }
    }
}

#[derive(Debug)]
struct HttpsResponse {
    stream: tokio_rustls::client::TlsStream<TcpStream>,
    chunked: bool,
    content_length: Option<u64>,
}

#[derive(Debug)]
struct DownloadDigest {
    bytes: u64,
    sha256: String,
}

#[derive(Debug)]
struct VerifiedUpdate {
    manifest: UpdateManifest,
    manifest_bytes: Vec<u8>,
    signature_bytes: Vec<u8>,
    asset: Option<UpdateAsset>,
    asset_source: Option<FetchSource>,
    public_key_fingerprint: String,
    message: String,
    checked_at: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
enum InstallAction {
    Launch { program: String, args: Vec<String> },
    Manual { reason: String },
}

fn update_root(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_DIR)
}

fn config_path(data_dir: &Path) -> PathBuf {
    update_root(data_dir).join("config.json")
}

fn cache_root(data_dir: &Path) -> PathBuf {
    update_root(data_dir).join("cache")
}

fn load_config(data_dir: &Path) -> SkeinResult<UpdateConfig> {
    let path = config_path(data_dir);
    if !path.is_file() {
        return Ok(UpdateConfig::default());
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read update config {}: {error}",
            path.display()
        ))
    })?;
    serde_json::from_slice(&bytes)
        .map_err(|error| SkeinError::validation(format!("invalid update config JSON: {error}")))
}

fn save_config(data_dir: &Path, config: &UpdateConfig) -> SkeinResult<UpdateConfig> {
    validate_config(config, false)?;
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|error| SkeinError::internal(format!("serialize update config: {error}")))?;
    atomic_write(&config_path(data_dir), &bytes, true)?;
    Ok(config.clone())
}

fn validate_config(config: &UpdateConfig, require_ready: bool) -> SkeinResult<()> {
    if !config.manifest_source.trim().is_empty() {
        parse_fetch_source(&config.manifest_source)?;
    }
    if !config.signature_source.trim().is_empty() {
        parse_fetch_source(&config.signature_source)?;
    }
    if !config.public_key_path.trim().is_empty() {
        load_public_key(&config.public_key_path)?;
    }
    if !config.ca_cert_path.trim().is_empty() && !Path::new(&config.ca_cert_path).is_file() {
        return Err(SkeinError::validation(format!(
            "update CA certificate file does not exist: {}",
            config.ca_cert_path
        )));
    }
    if config.enabled || require_ready {
        if config.manifest_source.trim().is_empty() {
            return Err(SkeinError::validation(
                "update manifest source is required when updates are enabled",
            ));
        }
        if config.public_key_path.trim().is_empty() {
            return Err(SkeinError::validation(
                "Ed25519 update public key path is required when updates are enabled",
            ));
        }
        if matches!(
            parse_fetch_source(&config.manifest_source)?,
            FetchSource::Https(_)
        ) && config.ca_cert_path.trim().is_empty()
        {
            return Err(SkeinError::validation(
                "HTTPS update sources require an explicit CA certificate bundle",
            ));
        }
    }
    Ok(())
}

fn parse_fetch_source(raw: &str) -> SkeinResult<FetchSource> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation("update source must not be empty"));
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(SkeinError::validation(
            "update source must not contain whitespace or control characters",
        ));
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.starts_with("http://") {
        return Err(SkeinError::validation(
            "plain HTTP update sources are not allowed; use HTTPS or a local path",
        ));
    }
    if lowered.starts_with("https://") {
        let url = WebUrl::parse(trimmed).map_err(|error| {
            SkeinError::validation(format!("invalid HTTPS update source: {error}"))
        })?;
        if url.host_str().is_none() {
            return Err(SkeinError::validation(
                "HTTPS update source must include a host",
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(SkeinError::validation(
                "HTTPS update source must not embed credentials",
            ));
        }
        return Ok(FetchSource::Https(url));
    }
    if lowered.starts_with("file://") {
        let url = WebUrl::parse(trimmed)
            .map_err(|error| SkeinError::validation(format!("invalid file URL: {error}")))?;
        return url
            .to_file_path()
            .map(FetchSource::Local)
            .map_err(|_| SkeinError::validation("file URL cannot be converted to a local path"));
    }
    if trimmed.contains("://") {
        return Err(SkeinError::validation(
            "update source must be a local path or an https:// URL",
        ));
    }
    Ok(FetchSource::Local(PathBuf::from(trimmed)))
}

fn signature_source_for(
    config: &UpdateConfig,
    manifest_source: &FetchSource,
) -> SkeinResult<FetchSource> {
    if !config.signature_source.trim().is_empty() {
        return parse_fetch_source(&config.signature_source);
    }
    match manifest_source {
        FetchSource::Local(path) => Ok(FetchSource::Local(PathBuf::from(format!(
            "{}.sig",
            path.display()
        )))),
        FetchSource::Https(url) => {
            let signature = format!("{}.sig", url.as_str());
            WebUrl::parse(&signature)
                .map(FetchSource::Https)
                .map_err(|error| SkeinError::validation(format!("invalid signature URL: {error}")))
        }
    }
}

fn resolve_asset_source(
    manifest_source: &FetchSource,
    asset: &UpdateAsset,
) -> SkeinResult<FetchSource> {
    let raw = asset.url.trim();
    if raw.is_empty() {
        return Err(SkeinError::validation("update asset URL must not be empty"));
    }
    if raw.to_ascii_lowercase().starts_with("http://") {
        return Err(SkeinError::validation(
            "plain HTTP update assets are not allowed",
        ));
    }
    if raw.to_ascii_lowercase().starts_with("https://")
        || raw.to_ascii_lowercase().starts_with("file://")
        || Path::new(raw).is_absolute()
    {
        return parse_fetch_source(raw);
    }
    if raw.contains("://") {
        return Err(SkeinError::validation(
            "update asset URL must be https://, file://, or relative",
        ));
    }
    let relative = Path::new(raw);
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(SkeinError::validation(
            "relative update asset URL must not escape the manifest directory",
        ));
    }
    match manifest_source {
        FetchSource::Local(path) => {
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            Ok(FetchSource::Local(parent.join(relative)))
        }
        FetchSource::Https(url) => url
            .join(raw)
            .map(FetchSource::Https)
            .map_err(|error| SkeinError::validation(format!("invalid asset URL: {error}"))),
    }
}

fn validate_public_key(text: &str) -> SkeinResult<Vec<u8>> {
    let begin = "-----BEGIN PUBLIC KEY-----";
    let end = "-----END PUBLIC KEY-----";
    let Some(start) = text.find(begin) else {
        return Err(SkeinError::validation(
            "update public key must be a PEM PUBLIC KEY (Ed25519 SPKI)",
        ));
    };
    let after = &text[start + begin.len()..];
    let Some(finish) = after.find(end) else {
        return Err(SkeinError::validation(
            "update public key PEM is missing its END marker",
        ));
    };
    let compact: String = after[..finish]
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let der = BASE64
        .decode(compact)
        .map_err(|_| SkeinError::validation("update public key PEM is not valid base64"))?;
    if der.len() != 44 || der[..12] != ED25519_SPKI_PREFIX {
        return Err(SkeinError::validation(
            "update public key must be an Ed25519 SubjectPublicKeyInfo",
        ));
    }
    Ok(der[12..].to_vec())
}

fn load_public_key(path: &str) -> SkeinResult<(Vec<u8>, String)> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        SkeinError::unavailable(format!("cannot read update public key {path}: {error}"))
    })?;
    let raw = validate_public_key(&text)?;
    let fingerprint = hex::encode(Sha256::digest(&raw));
    Ok((raw, fingerprint))
}

fn verify_signature(
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    public_key: &[u8],
) -> SkeinResult<()> {
    if signature_bytes.len() != 64 {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "update manifest Ed25519 signature must be 64 bytes",
        ));
    }
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(manifest_bytes, signature_bytes)
        .map_err(|_| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "update manifest signature verification failed",
            )
        })
}

fn parse_version(value: &str) -> SkeinResult<((u64, u64, u64), bool)> {
    let cleaned = value.trim().strip_prefix('v').unwrap_or(value.trim());
    if cleaned.is_empty() || cleaned.len() > 64 {
        return Err(SkeinError::validation(format!(
            "invalid semantic version: {value}"
        )));
    }
    let without_build = cleaned.split('+').next().unwrap_or(cleaned);
    let (core_text, is_stable) = match without_build.split_once('-') {
        Some((core, prerelease)) if !prerelease.is_empty() => (core, false),
        Some(_) => {
            return Err(SkeinError::validation(format!(
                "invalid semantic version: {value}"
            )));
        }
        None => (without_build, true),
    };
    let mut parts = core_text.split('.');
    let major = parts.next().and_then(|part| part.parse::<u64>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u64>().ok());
    let patch = parts.next().and_then(|part| part.parse::<u64>().ok());
    if parts.next().is_some() || major.is_none() || minor.is_none() || patch.is_none() {
        return Err(SkeinError::validation(format!(
            "invalid semantic version: {value}"
        )));
    }
    Ok((
        (
            major.unwrap_or_default(),
            minor.unwrap_or_default(),
            patch.unwrap_or_default(),
        ),
        is_stable,
    ))
}

fn is_newer(candidate: ((u64, u64, u64), bool), current: ((u64, u64, u64), bool)) -> bool {
    candidate.0 > current.0 || (candidate.0 == current.0 && candidate.1 && !current.1)
}

fn validate_asset_name(name: &str) -> SkeinResult<()> {
    if name.is_empty()
        || name.len() > 200
        || name == "."
        || name == ".."
        || name.contains("..")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(SkeinError::validation("invalid update asset file name"));
    }
    Ok(())
}

fn validate_version_component(version: &str) -> SkeinResult<()> {
    if version.is_empty()
        || version.len() > 64
        || version == "."
        || version == ".."
        || version.contains("..")
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(SkeinError::validation("invalid update version"));
    }
    Ok(())
}

fn validate_sha256(raw: &str) -> SkeinResult<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(SkeinError::validation(
            "update asset sha256 must be 64 hexadecimal characters",
        ));
    }
    Ok(normalized)
}

fn current_platform() -> &'static str {
    std::env::consts::OS
}

fn current_arch() -> &'static str {
    std::env::consts::ARCH
}

fn platform_preferences(platform: &str) -> &'static [&'static str] {
    match platform {
        "windows" => &["msi", "nsis", "zip"],
        "macos" => &["dmg", "pkg"],
        "linux" => &["deb", "rpm", "tar.gz", "appimage", "zip"],
        _ => &[],
    }
}

fn select_asset(manifest: &UpdateManifest) -> SkeinResult<UpdateAsset> {
    let platform = current_platform();
    let arch = current_arch();
    let matching: Vec<&UpdateAsset> = manifest
        .assets
        .iter()
        .filter(|asset| asset.platform == platform && asset.arch == arch)
        .collect();
    if matching.is_empty() {
        return Err(SkeinError::validation(format!(
            "update manifest has no asset for {platform}/{arch}"
        )));
    }
    let selected = platform_preferences(platform)
        .iter()
        .find_map(|preferred| {
            matching
                .iter()
                .find(|asset| asset.kind == *preferred)
                .copied()
        })
        .or_else(|| matching.first().copied())
        .ok_or_else(|| SkeinError::validation("no compatible update asset"))?;
    validate_asset_name(&selected.name)?;
    validate_sha256(&selected.sha256)?;
    if selected.size == 0 || selected.size > MAX_ASSET_BYTES {
        return Err(SkeinError::validation(format!(
            "update asset size must be between 1 byte and {MAX_ASSET_BYTES} bytes"
        )));
    }
    Ok(selected.clone())
}

fn parse_manifest(
    manifest_bytes: &[u8],
    manifest_source: &FetchSource,
) -> SkeinResult<(
    UpdateManifest,
    Option<UpdateAsset>,
    Option<FetchSource>,
    String,
)> {
    let manifest: UpdateManifest = serde_json::from_slice(manifest_bytes).map_err(|error| {
        SkeinError::validation(format!("invalid update manifest JSON: {error}"))
    })?;
    if manifest.schema != UPDATE_SCHEMA && manifest.schema != LEGACY_UPDATE_SCHEMA {
        return Err(SkeinError::validation(format!(
            "unsupported update manifest schema: {}; expected `{UPDATE_SCHEMA}` or legacy `{LEGACY_UPDATE_SCHEMA}`",
            manifest.schema,
        )));
    }
    if !manifest.signature_required {
        return Err(SkeinError::validation(
            "update manifest has signature_required=false; refusing unsigned updates",
        ));
    }
    if let Some(notes) = &manifest.notes_url
        && !notes.trim().is_empty()
    {
        let url = WebUrl::parse(notes.trim()).map_err(|error| {
            SkeinError::validation(format!("invalid update notes_url: {error}"))
        })?;
        if url.scheme() != "https" {
            return Err(SkeinError::validation(
                "update notes_url must use https:// when present",
            ));
        }
    }
    let current = parse_version(VERSION)?;
    let candidate = parse_version(&manifest.version)?;
    let minimum = parse_version(&manifest.min_version)?;
    if current.0 < minimum.0 {
        return Err(SkeinError::validation(format!(
            "current version {VERSION} is below manifest min_version {}",
            manifest.min_version
        )));
    }
    if !is_newer(candidate, current) {
        return Ok((
            manifest,
            None,
            None,
            format!("当前版本 {VERSION} 已是最新版本"),
        ));
    }
    let asset = select_asset(&manifest)?;
    let source = resolve_asset_source(manifest_source, &asset)?;
    let message = format!("发现新版本 {}", manifest.version);
    Ok((manifest, Some(asset), Some(source), message))
}

async fn load_verified_update(config: &UpdateConfig) -> SkeinResult<VerifiedUpdate> {
    validate_config(config, true)?;
    if !config.enabled {
        return Err(SkeinError::validation(
            "automatic updates are disabled; enable and configure a source first",
        ));
    }
    let manifest_source = parse_fetch_source(&config.manifest_source)?;
    let signature_source = signature_source_for(config, &manifest_source)?;
    let ca_path = optional_nonempty(&config.ca_cert_path);
    let (public_key, public_key_fingerprint) = load_public_key(&config.public_key_path)?;
    let manifest_bytes = fetch_bytes(&manifest_source, ca_path, MAX_MANIFEST_BYTES).await?;
    let signature_bytes = fetch_bytes(&signature_source, ca_path, MAX_SIGNATURE_BYTES).await?;
    verify_signature(&manifest_bytes, &signature_bytes, &public_key)?;
    let (manifest, asset, asset_source, message) =
        parse_manifest(&manifest_bytes, &manifest_source)?;
    Ok(VerifiedUpdate {
        manifest,
        manifest_bytes,
        signature_bytes,
        asset,
        asset_source,
        public_key_fingerprint,
        message,
        checked_at: Utc::now(),
    })
}

fn optional_nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn build_check_response(verified: &VerifiedUpdate) -> UpdateCheckResponse {
    let asset = verified.asset.as_ref().map(|asset| UpdateAssetView {
        name: asset.name.clone(),
        platform: asset.platform.clone(),
        arch: asset.arch.clone(),
        kind: asset.kind.clone(),
        size: asset.size,
        sha256: asset.sha256.to_ascii_lowercase(),
        source: verified
            .asset_source
            .as_ref()
            .map(FetchSource::display)
            .unwrap_or_default(),
        downloaded_path: None,
        verified: false,
    });
    UpdateCheckResponse {
        enabled: true,
        current_version: VERSION.to_owned(),
        available: asset.is_some(),
        version: Some(verified.manifest.version.clone()),
        min_version: Some(verified.manifest.min_version.clone()),
        notes_url: verified
            .manifest
            .notes_url
            .clone()
            .filter(|value| !value.trim().is_empty()),
        asset,
        signature_verified: true,
        public_key_fingerprint: Some(verified.public_key_fingerprint.clone()),
        message: verified.message.clone(),
        checked_at: verified.checked_at,
    }
}

async fn check_update(config: &UpdateConfig) -> SkeinResult<UpdateCheckResponse> {
    if !config.enabled {
        return Ok(UpdateCheckResponse {
            enabled: false,
            current_version: VERSION.to_owned(),
            available: false,
            version: None,
            min_version: None,
            notes_url: None,
            asset: None,
            signature_verified: false,
            public_key_fingerprint: None,
            message: "自动更新默认关闭；请先启用并配置更新源与信任公钥。".to_owned(),
            checked_at: Utc::now(),
        });
    }
    let verified = load_verified_update(config).await?;
    Ok(build_check_response(&verified))
}

async fn download_update(
    data_dir: &Path,
    config: &UpdateConfig,
) -> SkeinResult<UpdateDownloadResponse> {
    let verified = load_verified_update(config).await?;
    let Some(asset) = verified.asset.clone() else {
        return Err(SkeinError::validation(verified.message));
    };
    let Some(asset_source) = verified.asset_source.as_ref() else {
        return Err(SkeinError::internal("verified update has no asset source"));
    };
    validate_version_component(&verified.manifest.version)?;
    validate_asset_name(&asset.name)?;
    let expected_sha = validate_sha256(&asset.sha256)?;
    let directory = cache_root(data_dir).join(&verified.manifest.version);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create update cache directory {}: {error}",
                directory.display()
            ))
        })?;
    let artifact_path = directory.join(&asset.name);
    let mut reused = false;
    if artifact_path.is_file() {
        let path = artifact_path.clone();
        let digest = tokio::task::spawn_blocking(move || hash_file(&path))
            .await
            .map_err(|error| SkeinError::internal(format!("update hash task failed: {error}")))??;
        if digest.bytes == asset.size && digest.sha256 == expected_sha {
            reused = true;
        } else {
            tokio::fs::remove_file(&artifact_path)
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot replace invalid cached update {}: {error}",
                        artifact_path.display()
                    ))
                })?;
        }
    }
    if !reused {
        let temp = directory.join(format!(
            "{}.part-{}-{}",
            asset.name,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let digest = fetch_to_file(
            asset_source,
            optional_nonempty(&config.ca_cert_path),
            &temp,
            MAX_ASSET_BYTES,
        )
        .await;
        let digest = match digest {
            Ok(digest) => digest,
            Err(error) => {
                let _ = tokio::fs::remove_file(&temp).await;
                return Err(error);
            }
        };
        if digest.bytes != asset.size {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(SkeinError::new(
                ErrorCode::IntegrityMismatch,
                format!(
                    "update asset size mismatch: expected {}, got {}",
                    asset.size, digest.bytes
                ),
            ));
        }
        if digest.sha256 != expected_sha {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(SkeinError::new(
                ErrorCode::IntegrityMismatch,
                "update asset SHA-256 mismatch",
            ));
        }
        if artifact_path.exists() {
            tokio::fs::remove_file(&artifact_path)
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot replace cached update {}: {error}",
                        artifact_path.display()
                    ))
                })?;
        }
        tokio::fs::rename(&temp, &artifact_path)
            .await
            .map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot install verified update cache {}: {error}",
                    artifact_path.display()
                ))
            })?;
    }
    let manifest_path = directory.join("manifest.json");
    let signature_path = directory.join("manifest.json.sig");
    atomic_write(&manifest_path, &verified.manifest_bytes, false)?;
    atomic_write(&signature_path, &verified.signature_bytes, false)?;

    let mut response = build_check_response(&verified);
    if let Some(view) = response.asset.as_mut() {
        view.downloaded_path = Some(artifact_path.display().to_string());
        view.verified = true;
    }
    response.message = format!(
        "{} 已下载并通过 SHA-256 校验{}",
        verified.manifest.version,
        if reused {
            "（复用已验证缓存）"
        } else {
            ""
        }
    );
    Ok(UpdateDownloadResponse {
        release: response,
        artifact_path: artifact_path.display().to_string(),
        manifest_path: manifest_path.display().to_string(),
        verified: true,
    })
}

async fn install_update(
    data_dir: &Path,
    config: &UpdateConfig,
    request: UpdateInstallRequest,
) -> SkeinResult<UpdateInstallResponse> {
    validate_config(config, true)?;
    if !config.enabled {
        return Err(SkeinError::validation(
            "automatic updates are disabled; refusing to launch an installer",
        ));
    }
    if !request.confirm {
        return Err(SkeinError::validation(
            "explicit user confirmation is required before launching an installer",
        ));
    }
    validate_version_component(request.version.trim())?;
    validate_asset_name(request.asset_name.trim())?;
    let directory = cache_root(data_dir).join(request.version.trim());
    let manifest_path = directory.join("manifest.json");
    let signature_path = directory.join("manifest.json.sig");
    let artifact_path = directory.join(request.asset_name.trim());
    let manifest_bytes = std::fs::read(&manifest_path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read cached update manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    let signature_bytes = std::fs::read(&signature_path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read cached update signature {}: {error}",
            signature_path.display()
        ))
    })?;
    let (public_key, _) = load_public_key(&config.public_key_path)?;
    verify_signature(&manifest_bytes, &signature_bytes, &public_key)?;
    let manifest_source = parse_fetch_source(&config.manifest_source)?;
    let (manifest, asset, _, _) = parse_manifest(&manifest_bytes, &manifest_source)?;
    if manifest.version != request.version.trim() {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "cached manifest version does not match the install request",
        ));
    }
    let asset = asset.ok_or_else(|| SkeinError::validation("cached update is not newer"))?;
    if asset.name != request.asset_name.trim() {
        return Err(SkeinError::validation(
            "requested asset does not match the verified manifest selection",
        ));
    }
    let expected_sha = validate_sha256(&asset.sha256)?;
    let path = artifact_path.clone();
    let digest = tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(|error| SkeinError::internal(format!("update hash task failed: {error}")))??;
    if digest.bytes != asset.size || digest.sha256 != expected_sha {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "cached update artifact no longer matches the signed manifest",
        ));
    }
    let action = installer_action(current_platform(), &asset.kind, &artifact_path);
    let response = match action {
        InstallAction::Manual { reason } => UpdateInstallResponse {
            launched: false,
            manual_required: true,
            installer_path: artifact_path.display().to_string(),
            message: format!("{reason}；安装包已保存在 {}", artifact_path.display()),
        },
        InstallAction::Launch { program, args } => {
            let mut command = std::process::Command::new(&program);
            command.args(&args);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            let child = command.spawn().map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot launch update installer {program}: {error}"
                ))
            })?;
            UpdateInstallResponse {
                launched: true,
                manual_required: false,
                installer_path: artifact_path.display().to_string(),
                message: format!(
                    "已启动安装程序（PID {}）；请按安装器提示确认完成升级",
                    child.id()
                ),
            }
        }
    };
    let record = serde_json::json!({
        "version": manifest.version,
        "asset_name": asset.name,
        "installer_path": artifact_path.display().to_string(),
        "launched": response.launched,
        "manual_required": response.manual_required,
        "at": Utc::now(),
    });
    let record_bytes = serde_json::to_vec_pretty(&record)
        .map_err(|error| SkeinError::internal(format!("serialize install record: {error}")))?;
    let _ = atomic_write(
        &update_root(data_dir).join("last-install.json"),
        &record_bytes,
        false,
    );
    Ok(response)
}

fn installer_action(platform: &str, kind: &str, artifact: &Path) -> InstallAction {
    let path = artifact.display().to_string();
    match (platform, kind) {
        ("windows", "msi") => InstallAction::Launch {
            program: "msiexec.exe".to_owned(),
            args: vec!["/i".to_owned(), path],
        },
        ("windows", "nsis") => InstallAction::Launch {
            program: path,
            args: Vec::new(),
        },
        ("macos", "pkg") => InstallAction::Launch {
            program: "installer".to_owned(),
            args: vec!["-pkg".to_owned(), path],
        },
        ("macos", "dmg") => InstallAction::Launch {
            program: "open".to_owned(),
            args: vec![path],
        },
        ("linux", "deb") => InstallAction::Launch {
            program: "pkexec".to_owned(),
            args: vec!["dpkg".to_owned(), "-i".to_owned(), path],
        },
        ("linux", "rpm") => InstallAction::Launch {
            program: "pkexec".to_owned(),
            args: vec!["rpm".to_owned(), "-Uvh".to_owned(), path],
        },
        _ => InstallAction::Manual {
            reason: format!("{platform}/{kind} 不支持自动启动安装器"),
        },
    }
}

fn build_https_client(ca_path: &str) -> SkeinResult<rustls::ClientConfig> {
    let pem = std::fs::read_to_string(ca_path).map_err(|error| {
        SkeinError::unavailable(format!("cannot read update CA bundle {ca_path}: {error}"))
    })?;
    let mut roots = rustls::RootCertStore::empty();
    let mut cursor = std::io::Cursor::new(pem.as_bytes());
    let mut count = 0usize;
    for certificate in rustls_pemfile::certs(&mut cursor) {
        let certificate = certificate.map_err(|error| {
            SkeinError::validation(format!("invalid update CA certificate PEM: {error}"))
        })?;
        roots
            .add(certificate)
            .map_err(|error| SkeinError::validation(format!("invalid update CA: {error}")))?;
        count += 1;
    }
    if count == 0 {
        return Err(SkeinError::validation(
            "update CA bundle must contain at least one certificate",
        ));
    }
    #[allow(deprecated)]
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .map_err(|error| SkeinError::internal(format!("configure update TLS: {error}")))?;
    Ok(builder.with_root_certificates(roots).with_no_client_auth())
}

async fn open_https(start: WebUrl, ca_path: &str) -> SkeinResult<HttpsResponse> {
    let client = Arc::new(build_https_client(ca_path)?);
    let connector = TlsConnector::from(client);
    let mut url = start;
    let mut redirects = 0u8;
    loop {
        if url.scheme() != "https" {
            return Err(SkeinError::validation(
                "only https:// update endpoints are allowed",
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| SkeinError::validation("HTTPS update URL is missing a host"))?
            .to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|error| {
                SkeinError::unavailable(format!("cannot connect to {host}:{port}: {error}"))
            })?;
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| SkeinError::validation("invalid HTTPS update host name"))?;
        let mut stream = connector.connect(server_name, tcp).await.map_err(|error| {
            SkeinError::unavailable(format!("update TLS handshake failed: {error}"))
        })?;
        let mut path = url.path().to_owned();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        let host_header = url
            .host()
            .map(|host| host.to_string())
            .unwrap_or_else(|| host.clone());
        let host_header = if url.port().is_some() {
            format!("{host_header}:{port}")
        } else {
            host_header
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: skein-gui/{VERSION}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| {
                SkeinError::unavailable(format!("cannot write update HTTP request: {error}"))
            })?;
        stream.flush().await.map_err(|error| {
            SkeinError::unavailable(format!("cannot flush update HTTP request: {error}"))
        })?;
        let head = read_http_head(&mut stream).await?;
        let (status, headers) = parse_http_head(&head)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = headers
                .iter()
                .find(|(name, _)| name == "location")
                .map(|(_, value)| value.trim())
                .ok_or_else(|| SkeinError::validation("update redirect is missing Location"))?;
            if redirects >= MAX_REDIRECTS {
                return Err(SkeinError::validation(
                    "update source exceeded the redirect limit",
                ));
            }
            url = url.join(location).map_err(|error| {
                SkeinError::validation(format!("invalid update redirect: {error}"))
            })?;
            if url.scheme() != "https" {
                return Err(SkeinError::validation(
                    "update redirect must remain on https://",
                ));
            }
            redirects += 1;
            continue;
        }
        if status != 200 {
            return Err(SkeinError::unavailable(format!(
                "update source returned HTTP status {status}"
            )));
        }
        let chunked = headers.iter().any(|(name, value)| {
            name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
        });
        let content_length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .map(|(_, value)| {
                value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| SkeinError::validation("update HTTP Content-Length is invalid"))
            })
            .transpose()?;
        return Ok(HttpsResponse {
            stream,
            chunked,
            content_length,
        });
    }
}

async fn read_http_head(
    stream: &mut tokio_rustls::client::TlsStream<TcpStream>,
) -> SkeinResult<Vec<u8>> {
    let mut head = Vec::with_capacity(1024);
    loop {
        let byte = stream.read_u8().await.map_err(|error| {
            SkeinError::unavailable(format!("cannot read update HTTP response: {error}"))
        })?;
        head.push(byte);
        if head.len() > MAX_HTTP_HEAD_BYTES {
            return Err(SkeinError::validation(
                "update HTTP response headers exceed the size limit",
            ));
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            return Ok(head);
        }
    }
}

fn parse_http_head(head: &[u8]) -> SkeinResult<(u16, Vec<(String, String)>)> {
    let text = std::str::from_utf8(head)
        .map_err(|_| SkeinError::validation("update HTTP headers are not valid UTF-8"))?;
    let mut lines = text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| SkeinError::validation("update HTTP response is missing a status line"))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| SkeinError::validation("update HTTP status line is invalid"))?;
    let mut headers = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(SkeinError::validation("update HTTP header is malformed"));
        };
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    Ok((status, headers))
}

async fn read_http_line(
    stream: &mut tokio_rustls::client::TlsStream<TcpStream>,
) -> SkeinResult<String> {
    let mut bytes = Vec::with_capacity(64);
    loop {
        let byte = stream.read_u8().await.map_err(|error| {
            SkeinError::unavailable(format!("cannot read update HTTP body: {error}"))
        })?;
        bytes.push(byte);
        if bytes.len() > MAX_HTTP_LINE_BYTES {
            return Err(SkeinError::validation(
                "update HTTP line exceeds the size limit",
            ));
        }
        if byte == b'\n' {
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len() - 2);
            } else {
                bytes.pop();
            }
            return String::from_utf8(bytes)
                .map_err(|_| SkeinError::validation("update HTTP chunk header is invalid UTF-8"));
        }
    }
}

async fn consume_crlf(stream: &mut tokio_rustls::client::TlsStream<TcpStream>) -> SkeinResult<()> {
    let first = stream.read_u8().await.map_err(|error| {
        SkeinError::unavailable(format!("cannot read update HTTP body: {error}"))
    })?;
    if first == b'\r' {
        let second = stream.read_u8().await.map_err(|error| {
            SkeinError::unavailable(format!("cannot read update HTTP body: {error}"))
        })?;
        if second != b'\n' {
            return Err(SkeinError::validation(
                "update HTTP chunk delimiter is invalid",
            ));
        }
    } else if first != b'\n' {
        return Err(SkeinError::validation(
            "update HTTP chunk delimiter is invalid",
        ));
    }
    Ok(())
}

async fn read_body_bytes(mut response: HttpsResponse, max_bytes: u64) -> SkeinResult<Vec<u8>> {
    let mut output = Vec::new();
    if response.chunked {
        loop {
            let line = read_http_line(&mut response.stream).await?;
            let size_text = line.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size_text, 16)
                .map_err(|_| SkeinError::validation("update HTTP chunk size is invalid"))?;
            if size == 0 {
                while !read_http_line(&mut response.stream).await?.is_empty() {}
                break;
            }
            let projected = u64::try_from(output.len())
                .unwrap_or(u64::MAX)
                .saturating_add(size);
            if projected > max_bytes {
                return Err(SkeinError::validation(
                    "downloaded update exceeds the size limit",
                ));
            }
            let remaining = usize::try_from(size)
                .map_err(|_| SkeinError::validation("update HTTP chunk is too large"))?;
            let start = output.len();
            output.resize(start + remaining, 0);
            response
                .stream
                .read_exact(&mut output[start..])
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!("truncated update HTTP chunk: {error}"))
                })?;
            consume_crlf(&mut response.stream).await?;
        }
    } else {
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = response.stream.read(&mut buffer).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot read update HTTP body: {error}"))
            })?;
            if read == 0 {
                break;
            }
            let projected = u64::try_from(output.len())
                .unwrap_or(u64::MAX)
                .saturating_add(read as u64);
            if projected > max_bytes {
                return Err(SkeinError::validation(
                    "downloaded update exceeds the size limit",
                ));
            }
            output.extend_from_slice(&buffer[..read]);
        }
    }
    if let Some(expected) = response.content_length
        && u64::try_from(output.len()).unwrap_or(u64::MAX) != expected
    {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "update HTTP response length mismatch",
        ));
    }
    Ok(output)
}

async fn write_body_to_file(
    mut response: HttpsResponse,
    destination: &Path,
    max_bytes: u64,
) -> SkeinResult<DownloadDigest> {
    let mut file = tokio::fs::File::create(destination)
        .await
        .map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create update temporary file {}: {error}",
                destination.display()
            ))
        })?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0_u8; 64 * 1024];
    if response.chunked {
        loop {
            let line = read_http_line(&mut response.stream).await?;
            let size_text = line.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size_text, 16)
                .map_err(|_| SkeinError::validation("update HTTP chunk size is invalid"))?;
            if size == 0 {
                while !read_http_line(&mut response.stream).await?.is_empty() {}
                break;
            }
            if total.saturating_add(size) > max_bytes {
                return Err(SkeinError::validation(
                    "downloaded update exceeds the size limit",
                ));
            }
            let mut remaining = size;
            while remaining > 0 {
                let chunk =
                    usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
                response
                    .stream
                    .read_exact(&mut buffer[..chunk])
                    .await
                    .map_err(|error| {
                        SkeinError::unavailable(format!("truncated update HTTP chunk: {error}"))
                    })?;
                file.write_all(&buffer[..chunk]).await.map_err(|error| {
                    SkeinError::unavailable(format!("cannot write update cache: {error}"))
                })?;
                hasher.update(&buffer[..chunk]);
                total = total.saturating_add(chunk as u64);
                remaining -= chunk as u64;
            }
            consume_crlf(&mut response.stream).await?;
        }
    } else {
        loop {
            let read = response.stream.read(&mut buffer).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot read update HTTP body: {error}"))
            })?;
            if read == 0 {
                break;
            }
            if total.saturating_add(read as u64) > max_bytes {
                return Err(SkeinError::validation(
                    "downloaded update exceeds the size limit",
                ));
            }
            file.write_all(&buffer[..read]).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot write update cache: {error}"))
            })?;
            hasher.update(&buffer[..read]);
            total = total.saturating_add(read as u64);
        }
    }
    file.flush()
        .await
        .map_err(|error| SkeinError::unavailable(format!("cannot flush update cache: {error}")))?;
    file.sync_all()
        .await
        .map_err(|error| SkeinError::unavailable(format!("cannot sync update cache: {error}")))?;
    if let Some(expected) = response.content_length
        && total != expected
    {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            "update HTTP response length mismatch",
        ));
    }
    Ok(DownloadDigest {
        bytes: total,
        sha256: hex::encode(hasher.finalize()),
    })
}

async fn fetch_bytes(
    source: &FetchSource,
    ca_path: Option<&str>,
    max_bytes: u64,
) -> SkeinResult<Vec<u8>> {
    match source {
        FetchSource::Local(path) => {
            let metadata = tokio::fs::metadata(path).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot inspect {}: {error}", path.display()))
            })?;
            if !metadata.is_file() {
                return Err(SkeinError::validation(format!(
                    "update source is not a regular file: {}",
                    path.display()
                )));
            }
            if metadata.len() > max_bytes {
                return Err(SkeinError::validation("update file exceeds the size limit"));
            }
            tokio::fs::read(path).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot read {}: {error}", path.display()))
            })
        }
        FetchSource::Https(url) => {
            let ca_path = ca_path.ok_or_else(|| {
                SkeinError::validation("HTTPS update sources require an explicit CA bundle")
            })?;
            let response = open_https(url.clone(), ca_path).await?;
            read_body_bytes(response, max_bytes).await
        }
    }
}

async fn fetch_to_file(
    source: &FetchSource,
    ca_path: Option<&str>,
    destination: &Path,
    max_bytes: u64,
) -> SkeinResult<DownloadDigest> {
    match source {
        FetchSource::Local(path) => {
            let mut input = tokio::fs::File::open(path).await.map_err(|error| {
                SkeinError::unavailable(format!("cannot open {}: {error}", path.display()))
            })?;
            let mut output = tokio::fs::File::create(destination)
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot create update temporary file {}: {error}",
                        destination.display()
                    ))
                })?;
            let mut hasher = Sha256::new();
            let mut buffer = [0_u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let read = input.read(&mut buffer).await.map_err(|error| {
                    SkeinError::unavailable(format!("cannot read update source: {error}"))
                })?;
                if read == 0 {
                    break;
                }
                if total.saturating_add(read as u64) > max_bytes {
                    return Err(SkeinError::validation(
                        "downloaded update exceeds the size limit",
                    ));
                }
                output.write_all(&buffer[..read]).await.map_err(|error| {
                    SkeinError::unavailable(format!("cannot write update cache: {error}"))
                })?;
                hasher.update(&buffer[..read]);
                total = total.saturating_add(read as u64);
            }
            output.flush().await.map_err(|error| {
                SkeinError::unavailable(format!("cannot flush update cache: {error}"))
            })?;
            output.sync_all().await.map_err(|error| {
                SkeinError::unavailable(format!("cannot sync update cache: {error}"))
            })?;
            Ok(DownloadDigest {
                bytes: total,
                sha256: hex::encode(hasher.finalize()),
            })
        }
        FetchSource::Https(url) => {
            let ca_path = ca_path.ok_or_else(|| {
                SkeinError::validation("HTTPS update sources require an explicit CA bundle")
            })?;
            let response = open_https(url.clone(), ca_path).await?;
            write_body_to_file(response, destination, max_bytes).await
        }
    }
}

fn hash_file(path: &Path) -> SkeinResult<DownloadDigest> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|error| {
        SkeinError::unavailable(format!("cannot open {}: {error}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            SkeinError::unavailable(format!("cannot read {}: {error}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total = total.saturating_add(read as u64);
    }
    Ok(DownloadDigest {
        bytes: total,
        sha256: hex::encode(hasher.finalize()),
    })
}

fn atomic_write(path: &Path, bytes: &[u8], private: bool) -> SkeinResult<()> {
    #[cfg(not(unix))]
    let _ = private;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create directory {}: {error}",
                parent.display()
            ))
        })?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    let result = (|| -> SkeinResult<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|error| {
            SkeinError::unavailable(format!("cannot create {}: {error}", temp.display()))
        })?;
        file.write_all(bytes).map_err(|error| {
            SkeinError::unavailable(format!("cannot write {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            SkeinError::unavailable(format!("cannot sync {}: {error}", temp.display()))
        })?;
        drop(file);
        #[cfg(windows)]
        if path.exists() {
            std::fs::remove_file(path).map_err(|error| {
                SkeinError::unavailable(format!("cannot replace {}: {error}", path.display()))
            })?;
        }
        std::fs::rename(&temp, path).map_err(|error| {
            SkeinError::unavailable(format!("cannot replace {}: {error}", path.display()))
        })?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn data_dir(state: &AppState) -> PathBuf {
    state.bridge.paths().data_dir.clone()
}

#[tauri::command]
pub async fn update_config_get(state: State<'_, AppState>) -> Result<UpdateConfig, SkeinError> {
    load_config(&data_dir(&state))
}

#[tauri::command]
pub async fn update_config_set(
    state: State<'_, AppState>,
    config: UpdateConfig,
) -> Result<UpdateConfig, SkeinError> {
    let _guard = state.update_lock.lock().await;
    save_config(&data_dir(&state), &config)
}

#[tauri::command]
pub async fn update_check(state: State<'_, AppState>) -> Result<UpdateCheckResponse, SkeinError> {
    let _guard = state.update_lock.lock().await;
    let config = load_config(&data_dir(&state))?;
    check_update(&config).await
}

#[tauri::command]
pub async fn update_download(
    state: State<'_, AppState>,
) -> Result<UpdateDownloadResponse, SkeinError> {
    let _guard = state.update_lock.lock().await;
    let dir = data_dir(&state);
    let config = load_config(&dir)?;
    download_update(&dir, &config).await
}

#[tauri::command]
pub async fn update_install(
    state: State<'_, AppState>,
    request: UpdateInstallRequest,
) -> Result<UpdateInstallResponse, SkeinError> {
    let _guard = state.update_lock.lock().await;
    let dir = data_dir(&state);
    let config = load_config(&dir)?;
    install_update(&dir, &config, request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn test_keypair() -> (Ed25519KeyPair, String) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let public_key = pair.public_key().as_ref();
        let mut spki = Vec::from(ED25519_SPKI_PREFIX);
        spki.extend_from_slice(public_key);
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            BASE64.encode(spki)
        );
        (pair, pem)
    }

    fn write_test_update(
        dir: &Path,
        pair: &Ed25519KeyPair,
        public_key_pem: &str,
        asset_platform: &str,
        asset_arch: &str,
    ) -> UpdateConfig {
        let asset_name = "skein-9.9.9-test.zip";
        let asset_bytes = b"verified update payload";
        let asset_path = dir.join(asset_name);
        std::fs::write(&asset_path, asset_bytes).unwrap();
        let manifest = serde_json::json!({
            "schema": UPDATE_SCHEMA,
            "version": "9.9.9",
            "min_version": "0.1.0",
            "signature_required": true,
            "assets": [{
                "name": asset_name,
                "platform": asset_platform,
                "arch": asset_arch,
                "kind": "zip",
                "size": asset_bytes.len(),
                "sha256": hex::encode(Sha256::digest(asset_bytes)),
                "url": asset_name
            }]
        });
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        let signature = pair.sign(&manifest_bytes);
        let manifest_path = dir.join("update-manifest.json");
        let signature_path = dir.join("update-manifest.json.sig");
        let public_key_path = dir.join("update-public-key.pem");
        std::fs::write(&manifest_path, &manifest_bytes).unwrap();
        std::fs::write(&signature_path, signature.as_ref()).unwrap();
        std::fs::write(&public_key_path, public_key_pem).unwrap();
        UpdateConfig {
            enabled: true,
            manifest_source: manifest_path.display().to_string(),
            signature_source: String::new(),
            public_key_path: public_key_path.display().to_string(),
            ca_cert_path: String::new(),
            check_on_startup: false,
        }
    }

    #[test]
    fn updater_is_disabled_by_default_and_rejects_http() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_config(dir.path()).unwrap(), UpdateConfig::default());
        let mut config = UpdateConfig {
            enabled: true,
            manifest_source: "http://example.test/update-manifest.json".to_owned(),
            public_key_path: dir.path().join("missing.pem").display().to_string(),
            ..UpdateConfig::default()
        };
        assert!(validate_config(&config, false).is_err());
        config.manifest_source = "https://example.test/update-manifest.json".to_owned();
        assert!(validate_config(&config, false).is_err());
    }

    #[test]
    fn version_comparison_and_asset_selection_are_strict() {
        assert!(is_newer(
            parse_version("0.2.0").unwrap(),
            parse_version("0.1.0").unwrap()
        ));
        assert!(!is_newer(
            parse_version("0.1.0-rc1").unwrap(),
            parse_version("0.1.0").unwrap()
        ));
        assert!(is_newer(
            parse_version("0.1.0").unwrap(),
            parse_version("0.1.0-rc1").unwrap()
        ));
        assert!(parse_version("1.2").is_err());
        assert!(validate_asset_name("../evil.zip").is_err());
        assert!(validate_asset_name("skein-1.2.3-x64.msi").is_ok());
        let manifest = UpdateManifest {
            schema: UPDATE_SCHEMA.to_owned(),
            version: "9.9.9".to_owned(),
            min_version: "0.0.0".to_owned(),
            signature_required: true,
            notes_url: None,
            assets: vec![UpdateAsset {
                name: "skein-9.9.9-x64.msi".to_owned(),
                platform: current_platform().to_owned(),
                arch: current_arch().to_owned(),
                kind: "msi".to_owned(),
                size: 1,
                sha256: "a".repeat(64),
                url: "skein-9.9.9-x64.msi".to_owned(),
            }],
        };
        assert_eq!(select_asset(&manifest).unwrap().name, "skein-9.9.9-x64.msi");
    }

    #[test]
    fn accepts_legacy_update_manifest_schema() {
        let manifest = serde_json::json!({
            "schema": LEGACY_UPDATE_SCHEMA,
            "version": "9.9.9",
            "min_version": "0.0.0",
            "signature_required": true,
            "assets": [{
                "name": "skein-9.9.9-test.zip",
                "platform": current_platform(),
                "arch": current_arch(),
                "kind": "zip",
                "size": 1,
                "sha256": "a".repeat(64),
                "url": "skein-9.9.9-test.zip"
            }]
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let source = parse_fetch_source("https://example.test/update-manifest.json").unwrap();
        let (parsed, asset, _, _) = parse_manifest(&bytes, &source).unwrap();
        assert_eq!(parsed.schema, LEGACY_UPDATE_SCHEMA);
        assert_eq!(asset.unwrap().name, "skein-9.9.9-test.zip");
    }

    #[test]
    fn installer_actions_never_use_a_shell() {
        let path = Path::new("/tmp/skein.msi");
        let action = installer_action("windows", "msi", path);
        assert_eq!(
            action,
            InstallAction::Launch {
                program: "msiexec.exe".to_owned(),
                args: vec!["/i".to_owned(), path.display().to_string()],
            }
        );
        assert!(matches!(
            installer_action("linux", "deb", path),
            InstallAction::Launch { .. }
        ));
        assert!(matches!(
            installer_action("windows", "zip", path),
            InstallAction::Manual { .. }
        ));
    }

    #[tokio::test]
    async fn signed_local_update_checks_downloads_and_requires_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let source_dir = dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let (pair, public_key_pem) = test_keypair();
        let config = write_test_update(
            &source_dir,
            &pair,
            &public_key_pem,
            current_platform(),
            current_arch(),
        );
        save_config(&data_dir, &config).unwrap();
        let checked = check_update(&config).await.unwrap();
        assert!(checked.available);
        assert!(checked.signature_verified);
        assert_eq!(checked.version.as_deref(), Some("9.9.9"));
        let downloaded = download_update(&data_dir, &config).await.unwrap();
        assert!(downloaded.verified);
        assert_eq!(
            std::fs::read(&downloaded.artifact_path).unwrap(),
            b"verified update payload"
        );

        let no_confirm = install_update(
            &data_dir,
            &config,
            UpdateInstallRequest {
                version: "9.9.9".to_owned(),
                asset_name: "skein-9.9.9-test.zip".to_owned(),
                confirm: false,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(no_confirm.code, ErrorCode::ValidationFailed);

        std::fs::write(&downloaded.artifact_path, b"tampered update payload").unwrap();
        let tampered = install_update(
            &data_dir,
            &config,
            UpdateInstallRequest {
                version: "9.9.9".to_owned(),
                asset_name: "skein-9.9.9-test.zip".to_owned(),
                confirm: true,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(tampered.code, ErrorCode::IntegrityMismatch);

        std::fs::write(&downloaded.artifact_path, b"verified update payload").unwrap();
        let manual = install_update(
            &data_dir,
            &config,
            UpdateInstallRequest {
                version: "9.9.9".to_owned(),
                asset_name: "skein-9.9.9-test.zip".to_owned(),
                confirm: true,
            },
        )
        .await
        .unwrap();
        assert!(manual.manual_required);
        assert!(!manual.launched);

        let original = std::fs::read(source_dir.join("update-manifest.json")).unwrap();
        std::fs::write(
            source_dir.join("update-manifest.json"),
            [b" ".as_slice(), original.as_slice()].concat(),
        )
        .unwrap();
        let error = load_verified_update(&config).await.unwrap_err();
        assert!(matches!(
            error.code,
            ErrorCode::AuthFailed | ErrorCode::IntegrityMismatch
        ));
    }
}
