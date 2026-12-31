//! russh-based SSH connection engine shared by the daemon and tests.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::known_hosts::{Entry, HostPatterns, Marker};
use russh::keys::ssh_key::{Algorithm, Certificate, Fingerprint, HashAlg, PublicKey};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect, Preferred, Sig};
use sha1::Sha1;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use skein_types::{
    CredentialKind, CredentialRef, ErrorCode, Host, HostId, HostKeyPolicy, NodeId, SkeinError,
    SkeinResult, SshAlgorithmPreferences, version::VERSION,
};

use crate::credentials::{CredentialVault, decode_private_key_secret};
use crate::encoding::{EncodingSpec, decode_bytes, safe_prefix_len};
use crate::ports::{HostRepository, SettingsRepository};
use crate::proxy::{self, ParsedProxy, parse_proxy_url};
use crate::settings::keys as setting_keys;

static KNOWN_HOSTS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Password,
    PrivateKey,
    SshAgent,
}

/// Resolves a configured `network_node_id` to the node's currently assigned
/// virtual IP. Implemented by the daemon's `NetworkManager`.
pub trait NetworkNodeResolver: Send + Sync {
    fn resolve_node_ip(&self, node_id: &NodeId) -> SkeinResult<String>;
}

fn apply_network_resolution(
    host: &Host,
    resolver: Option<&dyn NetworkNodeResolver>,
) -> SkeinResult<Host> {
    let Some(node_id) = &host.network_node_id else {
        return Ok(host.clone());
    };
    let Some(resolver) = resolver else {
        return Err(SkeinError::unavailable(format!(
            "host {} targets network node {node_id}, but the local virtual LAN runtime is not connected",
            host.id
        ))
        .with_retryable(true)
        .with_details(serde_json::json!({
            "stage": "network_resolve",
            "network_node_id": node_id,
        })));
    };
    let address = resolver.resolve_node_ip(node_id).map_err(|error| {
        if error.code == ErrorCode::NotFound || error.code == ErrorCode::Unavailable {
            error.with_details(serde_json::json!({
                "stage": "network_resolve",
                "network_node_id": node_id,
            }))
        } else {
            error
        }
    })?;
    let mut resolved = host.clone();
    resolved.hostname = address;
    Ok(resolved)
}

impl AuthMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::PrivateKey => "private_key",
            Self::SshAgent => "ssh_agent",
        }
    }
}

#[derive(Debug)]
struct SshHandlerError(SkeinError);

impl std::fmt::Display for SshHandlerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for SshHandlerError {}

impl From<russh::Error> for SshHandlerError {
    fn from(error: russh::Error) -> Self {
        Self(map_russh_error(error, "SSH transport error"))
    }
}

struct HostKeyVerifier {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    pin: Option<Fingerprint>,
    configured_path: Option<PathBuf>,
    skein_known_hosts: PathBuf,
    user_known_hosts: Option<PathBuf>,
    observed_fingerprint: Option<String>,
    observed_outcome: Option<String>,
}

struct MatchedKnownHost {
    line: usize,
    marker: Option<Marker>,
    key: PublicKey,
}

impl HostKeyVerifier {
    fn new(data_dir: &Path, host: &Host) -> SkeinResult<Self> {
        let configured_path = host
            .known_hosts_path
            .as_deref()
            .map(resolve_user_path)
            .transpose()?;
        let pin = host
            .host_key_pin
            .as_deref()
            .map(Fingerprint::from_str)
            .transpose()
            .map_err(|_| {
                SkeinError::validation(
                    "host_key_pin must be an OpenSSH SHA-256/SHA-512 fingerprint",
                )
            })?;
        let user_known_hosts = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(|home| PathBuf::from(home).join(".ssh").join("known_hosts"));
        Ok(Self {
            host: host.hostname.clone(),
            port: host.port,
            policy: host.host_key_policy,
            pin,
            configured_path,
            skein_known_hosts: data_dir.join("known_hosts"),
            user_known_hosts,
            observed_fingerprint: None,
            observed_outcome: None,
        })
    }

    fn verify_server_key(&mut self, key: &PublicKeyOrCertificate) -> SkeinResult<bool> {
        if let Some(certificate) = key.certificate() {
            self.verify_host_certificate(certificate)
        } else {
            let public_key = key.public_key();
            self.verify(&public_key)
        }
    }

    fn verify(&mut self, key: &PublicKey) -> SkeinResult<bool> {
        let sha256 = key.fingerprint(HashAlg::Sha256).to_string();
        self.observed_fingerprint = Some(sha256.clone());

        if let Some(expected) = self.pin {
            let actual = key.fingerprint(expected.algorithm());
            if actual != expected {
                self.observed_outcome = Some("pin_mismatch".to_owned());
                return Err(SkeinError::new(
                    ErrorCode::HostKeyMismatch,
                    format!(
                        "host key for {}:{} does not match the configured pin",
                        self.host, self.port
                    ),
                )
                .with_details(serde_json::json!({
                    "host": self.host,
                    "port": self.port,
                    "expected_pin": expected.to_string(),
                    "actual_fingerprint": actual.to_string(),
                })));
            }
        }

        let known = self.matching_known_hosts()?;
        for entry in &known {
            if entry.marker == Some(Marker::Revoked) && entry.key == *key {
                self.observed_outcome = Some("revoked".to_owned());
                return Err(SkeinError::new(
                    ErrorCode::HostKeyMismatch,
                    format!(
                        "host key for {}:{} is revoked in known_hosts line {}",
                        self.host, self.port, entry.line
                    ),
                )
                .with_details(serde_json::json!({
                    "host": self.host,
                    "port": self.port,
                    "reason": "host_key_revoked",
                    "known_hosts_line": entry.line,
                    "actual_fingerprint": sha256,
                })));
            }
        }

        let mut matched = false;
        for entry in &known {
            if entry.marker.is_some() {
                continue;
            }
            if entry.key.algorithm() == key.algorithm() {
                if entry.key == *key {
                    matched = true;
                } else {
                    self.observed_outcome = Some("known_hosts_mismatch".to_owned());
                    return Err(SkeinError::new(
                        ErrorCode::HostKeyMismatch,
                        format!(
                            "host key for {}:{} conflicts with known_hosts line {}",
                            self.host, self.port, entry.line
                        ),
                    )
                    .with_details(serde_json::json!({
                        "host": self.host,
                        "port": self.port,
                        "known_hosts_line": entry.line,
                        "actual_fingerprint": sha256,
                    })));
                }
            }
        }
        if matched || self.pin.is_some() {
            self.observed_outcome = Some("verified".to_owned());
            return Ok(true);
        }

        match self.policy {
            HostKeyPolicy::Strict => {
                self.observed_outcome = Some("unknown_strict".to_owned());
                Err(SkeinError::new(
                    ErrorCode::HostKeyUnknown,
                    format!(
                        "host key for {}:{} is not present in known_hosts",
                        self.host, self.port
                    ),
                )
                .with_details(serde_json::json!({
                    "host": self.host,
                    "port": self.port,
                    "fingerprint": sha256,
                    "policy": "strict",
                })))
            }
            HostKeyPolicy::AcceptNew => {
                let target = self
                    .configured_path
                    .clone()
                    .unwrap_or_else(|| self.skein_known_hosts.clone());
                self.learn_key(&target, key, self.configured_path.is_none())?;
                self.observed_outcome = Some("learned".to_owned());
                Ok(true)
            }
            HostKeyPolicy::Insecure => {
                self.observed_outcome = Some("accepted_insecure".to_owned());
                tracing::warn!(
                    host = %self.host,
                    port = self.port,
                    fingerprint = %sha256,
                    "accepted unverified SSH host key because host_key_policy is insecure"
                );
                Ok(true)
            }
        }
    }

    fn verify_host_certificate(&mut self, certificate: &Certificate) -> SkeinResult<bool> {
        let leaf = PublicKey::new(certificate.public_key().clone(), "");
        let ca_key = PublicKey::new(certificate.signature_key().clone(), "");
        let leaf_fingerprint = leaf.fingerprint(HashAlg::Sha256).to_string();
        self.observed_fingerprint = Some(leaf_fingerprint.clone());

        if let Some(expected) = self.pin {
            let actual = leaf.fingerprint(expected.algorithm());
            if actual != expected {
                self.observed_outcome = Some("pin_mismatch".to_owned());
                return Err(SkeinError::new(
                    ErrorCode::HostKeyMismatch,
                    format!(
                        "host certificate key for {}:{} does not match the configured pin",
                        self.host, self.port
                    ),
                )
                .with_details(serde_json::json!({
                    "host": self.host,
                    "port": self.port,
                    "expected_pin": expected.to_string(),
                    "actual_fingerprint": actual.to_string(),
                })));
            }
        }

        if !certificate.cert_type().is_host() {
            self.observed_outcome = Some("certificate_wrong_type".to_owned());
            return Err(SkeinError::new(
                ErrorCode::HostKeyMismatch,
                format!(
                    "SSH certificate for {}:{} is not a host certificate",
                    self.host, self.port
                ),
            )
            .with_details(serde_json::json!({
                "host": self.host,
                "port": self.port,
                "reason": "host_certificate_wrong_type",
            })));
        }
        if !certificate.critical_options().is_empty() {
            self.observed_outcome = Some("certificate_unsupported_option".to_owned());
            return Err(SkeinError::new(
                ErrorCode::HostKeyMismatch,
                format!(
                    "SSH host certificate for {}:{} contains unsupported critical options",
                    self.host, self.port
                ),
            )
            .with_details(serde_json::json!({
                "host": self.host,
                "port": self.port,
                "reason": "host_certificate_unsupported_critical_option",
            })));
        }
        let principals = certificate.valid_principals();
        if !principals.is_empty()
            && !principals
                .iter()
                .any(|principal| self.principal_matches(principal))
        {
            self.observed_outcome = Some("certificate_principal_mismatch".to_owned());
            return Err(SkeinError::new(
                ErrorCode::HostKeyMismatch,
                format!(
                    "SSH host certificate for {}:{} is not valid for this host",
                    self.host, self.port
                ),
            )
            .with_details(serde_json::json!({
                "host": self.host,
                "port": self.port,
                "reason": "host_certificate_principal_mismatch",
                "principals": principals,
            })));
        }

        let known = self.matching_known_hosts()?;
        let mut leaf_known = false;
        let mut ca_fingerprints = Vec::new();
        for entry in &known {
            match entry.marker {
                Some(Marker::Revoked) => {
                    if entry.key == leaf || entry.key == ca_key {
                        self.observed_outcome = Some("revoked".to_owned());
                        return Err(SkeinError::new(
                            ErrorCode::HostKeyMismatch,
                            format!(
                                "host certificate for {}:{} is revoked in known_hosts line {}",
                                self.host, self.port, entry.line
                            ),
                        )
                        .with_details(serde_json::json!({
                            "host": self.host,
                            "port": self.port,
                            "reason": "host_key_revoked",
                            "known_hosts_line": entry.line,
                            "actual_fingerprint": leaf_fingerprint,
                        })));
                    }
                }
                Some(Marker::CertAuthority) => {
                    ca_fingerprints.push(entry.key.fingerprint(HashAlg::Sha256));
                }
                None => {
                    if entry.key == leaf {
                        leaf_known = true;
                    }
                }
            }
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if !ca_fingerprints.is_empty() {
            match certificate.validate_at(now, ca_fingerprints.iter()) {
                Ok(()) => {
                    self.observed_outcome = Some("certificate_verified".to_owned());
                    return Ok(true);
                }
                Err(_) => {
                    self.observed_outcome = Some("certificate_invalid".to_owned());
                    return Err(SkeinError::new(
                        ErrorCode::HostKeyMismatch,
                        format!(
                            "SSH host certificate for {}:{} is expired, not yet valid, or its signature does not match the trusted CA",
                            self.host, self.port
                        ),
                    )
                    .with_details(serde_json::json!({
                        "host": self.host,
                        "port": self.port,
                        "reason": "host_certificate_invalid",
                        "actual_fingerprint": leaf_fingerprint,
                    })));
                }
            }
        }
        if leaf_known {
            let self_fingerprint = certificate.signature_key().fingerprint(HashAlg::Sha256);
            match certificate.validate_at(now, [self_fingerprint].iter()) {
                Ok(()) => {
                    self.observed_outcome = Some("certificate_key_pinned".to_owned());
                    return Ok(true);
                }
                Err(_) => {
                    self.observed_outcome = Some("certificate_invalid".to_owned());
                    return Err(SkeinError::new(
                        ErrorCode::HostKeyMismatch,
                        format!(
                            "pinned SSH host certificate for {}:{} is expired or has an invalid signature",
                            self.host, self.port
                        ),
                    )
                    .with_details(serde_json::json!({
                        "host": self.host,
                        "port": self.port,
                        "reason": "host_certificate_invalid",
                        "actual_fingerprint": leaf_fingerprint,
                    })));
                }
            }
        }

        match self.policy {
            HostKeyPolicy::Insecure => {
                self.observed_outcome = Some("accepted_insecure".to_owned());
                tracing::warn!(
                    host = %self.host,
                    port = self.port,
                    fingerprint = %leaf_fingerprint,
                    "accepted untrusted SSH host certificate because host_key_policy is insecure"
                );
                Ok(true)
            }
            HostKeyPolicy::Strict | HostKeyPolicy::AcceptNew => {
                self.observed_outcome = Some("certificate_untrusted".to_owned());
                Err(SkeinError::new(
                    ErrorCode::HostKeyUnknown,
                    format!(
                        "SSH host certificate for {}:{} has no matching @cert-authority entry in known_hosts",
                        self.host, self.port
                    ),
                )
                .with_details(serde_json::json!({
                    "host": self.host,
                    "port": self.port,
                    "reason": "host_certificate_untrusted_ca",
                    "fingerprint": leaf_fingerprint,
                    "policy": self.policy,
                })))
            }
        }
    }

    fn known_hosts_files(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(path) = &self.configured_path {
            paths.push(path.clone());
        } else {
            paths.push(self.skein_known_hosts.clone());
            if let Some(user_path) = &self.user_known_hosts
                && user_path != &self.skein_known_hosts
                && user_path.exists()
            {
                paths.push(user_path.clone());
            }
        }
        paths
    }

    fn matching_known_hosts(&self) -> SkeinResult<Vec<MatchedKnownHost>> {
        let canonical = self.canonical_host();
        let mut matches = Vec::new();
        for path in self.known_hosts_files() {
            let contents = match std::fs::read_to_string(&path) {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(SkeinError::unavailable(format!(
                        "failed to read known_hosts {}: {error}",
                        path.display()
                    )));
                }
            };
            for (index, raw) in contents.lines().enumerate() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let entry: Entry = match line.parse() {
                    Ok(entry) => entry,
                    Err(_) => continue,
                };
                if !host_patterns_match(entry.host_patterns(), &canonical) {
                    continue;
                }
                matches.push(MatchedKnownHost {
                    line: index + 1,
                    marker: entry.marker().copied(),
                    key: entry.public_key().clone(),
                });
            }
        }
        Ok(matches)
    }

    fn canonical_host(&self) -> String {
        let host = self.host.to_ascii_lowercase();
        if self.port == 22 {
            host
        } else {
            format!("[{host}]:{}", self.port)
        }
    }

    fn principal_matches(&self, principal: &str) -> bool {
        let host = self.host.to_ascii_lowercase();
        if wildcard_match(principal, &host) {
            return true;
        }
        let canonical = self.canonical_host();
        wildcard_match(principal, &canonical)
    }

    fn learn_key(&self, path: &Path, key: &PublicKey, skein_managed: bool) -> SkeinResult<()> {
        let _guard = KNOWN_HOSTS_LOCK
            .lock()
            .map_err(|_| SkeinError::internal("known_hosts write lock was poisoned"))?;
        let existed = path.exists();
        if let Some(parent) = path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot create known_hosts directory {}: {error}",
                    parent.display()
                ))
            })?;
            set_private_dir(parent);
        }
        russh::keys::known_hosts::learn_known_hosts_path(&self.host, self.port, key, path)
            .map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot record host key in {}: {error}",
                    path.display()
                ))
            })?;
        if !existed || skein_managed {
            set_private_file(path);
        }
        Ok(())
    }

    fn fingerprint(&self) -> Option<String> {
        self.observed_fingerprint.clone()
    }
}

struct SshClientHandler {
    verifier: Arc<Mutex<HostKeyVerifier>>,
}

impl client::Handler for SshClientHandler {
    type Error = SshHandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let mut verifier = self.verifier.lock().map_err(|_| {
            SshHandlerError(SkeinError::internal("host key verifier lock poisoned"))
        })?;
        verifier
            .verify_server_key(server_public_key)
            .map_err(SshHandlerError)
    }
}

fn host_patterns_match(patterns: &HostPatterns, canonical_host: &str) -> bool {
    match patterns {
        HostPatterns::Patterns(patterns) => {
            let mut matched = false;
            for pattern in patterns {
                let (negated, value) = match pattern.strip_prefix('!') {
                    Some(value) => (true, value),
                    None => (false, pattern.as_str()),
                };
                if wildcard_match(value, canonical_host) {
                    if negated {
                        return false;
                    }
                    matched = true;
                }
            }
            matched
        }
        HostPatterns::HashedName { salt, hash } => {
            let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(salt) else {
                return false;
            };
            mac.update(canonical_host.as_bytes());
            mac.verify_slice(hash).is_ok()
        }
    }
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let value: Vec<char> = value.chars().flat_map(char::to_lowercase).collect();
    let mut pattern_index = 0;
    let mut value_index = 0;
    let mut star_index = None;
    let mut star_value_index = 0;

    while value_index < value.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == value[value_index])
        {
            pattern_index += 1;
            value_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star_index = Some(pattern_index);
            star_value_index = value_index;
            pattern_index += 1;
        } else if let Some(star) = star_index {
            star_value_index += 1;
            pattern_index = star + 1;
            value_index = star_value_index;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

pub struct SshConnection {
    /// Connection chain ordered from the first hop to the target. The last
    /// handle is the authenticated target session.
    handles: Vec<Handle<SshClientHandler>>,
    host_key_fingerprint: String,
    auth_method: AuthMethod,
    route: Vec<String>,
    target_host_id: HostId,
}

impl SshConnection {
    pub fn host_key_fingerprint(&self) -> &str {
        &self.host_key_fingerprint
    }

    pub fn auth_method(&self) -> AuthMethod {
        self.auth_method
    }

    pub fn route(&self) -> &[String] {
        &self.route
    }

    pub fn target_host_id(&self) -> &HostId {
        &self.target_host_id
    }

    pub fn is_closed(&self) -> bool {
        self.target_handle().map(Handle::is_closed).unwrap_or(true)
    }

    pub async fn open_channel(&self) -> SkeinResult<Channel<client::Msg>> {
        self.target_handle()?
            .channel_open_session()
            .await
            .map_err(|error| map_russh_error(error, "cannot open SSH session channel"))
    }

    pub async fn open_sftp_channel(&self) -> SkeinResult<Channel<client::Msg>> {
        let channel = self.open_channel().await?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|error| map_russh_error(error, "SSH server rejected SFTP subsystem"))?;
        Ok(channel)
    }

    pub async fn open_direct_tcpip(
        &self,
        host: &str,
        port: u16,
    ) -> SkeinResult<Channel<client::Msg>> {
        self.target_handle()?
            .channel_open_direct_tcpip(host.to_owned(), u32::from(port), "127.0.0.1".to_owned(), 0)
            .await
            .map_err(|error| map_russh_error(error, "cannot open direct-tcpip channel"))
    }

    pub async fn open_pty_channel(
        &self,
        term: &str,
        cols: u16,
        rows: u16,
        pixel_width: u32,
        pixel_height: u32,
    ) -> SkeinResult<Channel<client::Msg>> {
        let channel = self.open_channel().await?;
        channel
            .request_pty(
                true,
                term,
                u32::from(cols),
                u32::from(rows),
                pixel_width,
                pixel_height,
                &[],
            )
            .await
            .map_err(|error| map_russh_error(error, "SSH server rejected PTY request"))?;
        channel
            .request_shell(true)
            .await
            .map_err(|error| map_russh_error(error, "SSH server rejected shell request"))?;
        Ok(channel)
    }

    pub async fn disconnect(&self) {
        for handle in self.handles.iter().rev() {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        }
    }

    fn target_handle(&self) -> SkeinResult<&Handle<SshClientHandler>> {
        self.handles
            .last()
            .ok_or_else(|| SkeinError::internal("SSH connection has no transport handle"))
    }
}

pub struct SshEngine {
    vault: Arc<dyn CredentialVault>,
    data_dir: PathBuf,
    agent_socket: Option<PathBuf>,
    hosts: Option<Arc<dyn HostRepository>>,
    settings: Option<Arc<dyn SettingsRepository>>,
    network_resolver: Option<Arc<dyn NetworkNodeResolver>>,
}

impl SshEngine {
    pub fn new(vault: Arc<dyn CredentialVault>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            vault,
            data_dir: data_dir.into(),
            agent_socket: None,
            hosts: None,
            settings: None,
            network_resolver: None,
        }
    }

    pub fn with_agent_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.agent_socket = socket;
        self
    }

    pub fn with_host_repository(mut self, hosts: Arc<dyn HostRepository>) -> Self {
        self.hosts = Some(hosts);
        self
    }

    pub fn with_settings(mut self, settings: Arc<dyn SettingsRepository>) -> Self {
        self.settings = Some(settings);
        self
    }

    pub fn with_network_resolver(mut self, resolver: Arc<dyn NetworkNodeResolver>) -> Self {
        self.network_resolver = Some(resolver);
        self
    }

    pub async fn connect(&self, target: &Host) -> SkeinResult<SshConnection> {
        let chain = self.resolve_chain(target)?;
        let timeout = Duration::from_millis(u64::from(target.connect_timeout_ms));
        let deadline = tokio::time::Instant::now() + timeout;
        let mut handles: Vec<Handle<SshClientHandler>> = Vec::with_capacity(chain.len());
        let mut route = Vec::new();
        let mut target_fingerprint = "unknown".to_owned();
        let mut target_auth = AuthMethod::SshAgent;

        for (index, hop) in chain.iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                disconnect_handles(&mut handles).await;
                return Err(hop_timeout_error(
                    hop,
                    index,
                    "ssh_connect",
                    target.connect_timeout_ms,
                ));
            }
            let auth_plan = match self.resolve_auth(hop) {
                Ok(plan) => plan,
                Err(error) => {
                    disconnect_handles(&mut handles).await;
                    return Err(with_hop_context(error, hop, index));
                }
            };
            let verifier = match HostKeyVerifier::new(&self.data_dir, hop) {
                Ok(verifier) => Arc::new(Mutex::new(verifier)),
                Err(error) => {
                    disconnect_handles(&mut handles).await;
                    return Err(with_hop_context(error, hop, index));
                }
            };
            let config = match build_client_config(hop) {
                Ok(config) => Arc::new(config),
                Err(error) => {
                    disconnect_handles(&mut handles).await;
                    return Err(with_hop_context(error, hop, index));
                }
            };
            let handler = SshClientHandler {
                verifier: verifier.clone(),
            };

            let connection_result = if index == 0 {
                match self.connect_transport(hop, remaining).await {
                    Ok((stream, label)) => {
                        route.push(label);
                        match tokio::time::timeout_at(
                            deadline,
                            client::connect_stream(config, stream, handler),
                        )
                        .await
                        {
                            Ok(Ok(handle)) => Ok(handle),
                            Ok(Err(error)) => Err(error.0),
                            Err(_) => Err(hop_timeout_error(
                                hop,
                                index,
                                "ssh_handshake",
                                target.connect_timeout_ms,
                            )),
                        }
                    }
                    Err(error) => Err(error),
                }
            } else {
                let previous = handles.last().expect("previous hop handle exists");
                let previous_hop = &chain[index - 1];
                match tokio::time::timeout_at(
                    deadline,
                    previous.channel_open_direct_tcpip(
                        hop.hostname.clone(),
                        u32::from(hop.port),
                        "127.0.0.1".to_owned(),
                        0,
                    ),
                )
                .await
                {
                    Ok(Ok(channel)) => {
                        route.push(format!("jump:{}", previous_hop.id));
                        match tokio::time::timeout_at(
                            deadline,
                            client::connect_stream(config, channel.into_stream(), handler),
                        )
                        .await
                        {
                            Ok(Ok(handle)) => Ok(handle),
                            Ok(Err(error)) => Err(with_hop_context(error.0, hop, index)),
                            Err(_) => Err(hop_timeout_error(
                                hop,
                                index,
                                "jump_ssh_handshake",
                                target.connect_timeout_ms,
                            )),
                        }
                    }
                    Ok(Err(error)) => Err(map_channel_open_error(error, previous_hop, hop, index)),
                    Err(_) => Err(hop_timeout_error(
                        hop,
                        index,
                        "jump_channel",
                        target.connect_timeout_ms,
                    )),
                }
            };
            let mut handle = match connection_result {
                Ok(handle) => handle,
                Err(error) => {
                    disconnect_handles(&mut handles).await;
                    return Err(with_hop_context(error, hop, index));
                }
            };

            let auth_result = tokio::time::timeout_at(
                deadline,
                authenticate(&mut handle, hop, auth_plan, self.agent_socket.as_deref()),
            )
            .await;
            let method = match auth_result {
                Ok(Ok(method)) => method,
                Ok(Err(error)) => {
                    let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                    disconnect_handles(&mut handles).await;
                    return Err(with_hop_context(error, hop, index));
                }
                Err(_) => {
                    let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                    disconnect_handles(&mut handles).await;
                    return Err(hop_timeout_error(
                        hop,
                        index,
                        "ssh_auth",
                        target.connect_timeout_ms,
                    ));
                }
            };
            if index + 1 == chain.len() {
                target_fingerprint = verifier
                    .lock()
                    .ok()
                    .and_then(|guard| guard.fingerprint())
                    .unwrap_or_else(|| "unknown".to_owned());
                target_auth = method;
            }
            handles.push(handle);
        }

        Ok(SshConnection {
            handles,
            host_key_fingerprint: target_fingerprint,
            auth_method: target_auth,
            route,
            target_host_id: target.id.clone(),
        })
    }

    fn resolve_chain(&self, target: &Host) -> SkeinResult<Vec<Host>> {
        if target.jump_host_ids.is_empty() {
            return Ok(vec![apply_network_resolution(
                target,
                self.network_resolver.as_deref(),
            )?]);
        }
        if target.proxy_url.is_some() {
            return Err(SkeinError::validation(format!(
                "target host {} sets both jump_host_ids and proxy_url",
                target.id
            )));
        }
        let Some(repository) = &self.hosts else {
            return Err(SkeinError::internal(
                "SshEngine host repository is required for jump hosts",
            ));
        };
        let mut chain = Vec::new();
        let mut stack = HashSet::from([target.id.clone()]);
        for jump_id in &target.jump_host_ids {
            self.expand_jump(repository, jump_id, &mut chain, &mut stack, 0)?;
        }
        if chain.len() > 16 {
            return Err(SkeinError::validation(
                "resolved jump chain exceeds 16 hops",
            ));
        }
        for (index, hop) in chain.iter().enumerate().skip(1) {
            if hop.proxy_url.is_some() {
                return Err(SkeinError::validation(format!(
                    "proxy_url is only supported on the first hop; remove it from hop {} (`{}`, index {})",
                    hop.id, hop.name, index
                )));
            }
        }
        chain.push(target.clone());
        chain
            .iter()
            .map(|hop| apply_network_resolution(hop, self.network_resolver.as_deref()))
            .collect()
    }

    fn expand_jump(
        &self,
        repository: &Arc<dyn HostRepository>,
        jump_id: &HostId,
        chain: &mut Vec<Host>,
        stack: &mut HashSet<HostId>,
        depth: usize,
    ) -> SkeinResult<()> {
        if depth >= 16 {
            return Err(SkeinError::validation(
                "resolved jump chain exceeds 16 hops",
            ));
        }
        if !stack.insert(jump_id.clone()) {
            return Err(SkeinError::validation("jump_host_ids contains a cycle")
                .with_details(serde_json::json!({ "host_id": jump_id })));
        }
        let hop = repository.get_host(jump_id).map_err(|error| {
            if error.code == ErrorCode::NotFound {
                SkeinError::validation(format!("jump host {jump_id} does not exist"))
                    .with_details(serde_json::json!({ "jump_host_id": jump_id }))
            } else {
                error
            }
        })?;
        for parent_id in &hop.jump_host_ids {
            self.expand_jump(repository, parent_id, chain, stack, depth + 1)?;
        }
        stack.remove(jump_id);
        if !chain.iter().any(|existing| existing.id == hop.id) {
            chain.push(hop);
        }
        Ok(())
    }

    async fn connect_transport(
        &self,
        hop: &Host,
        remaining: Duration,
    ) -> SkeinResult<(TcpStream, String)> {
        if let Some(raw_proxy) = &hop.proxy_url {
            let parsed = parse_proxy_url(raw_proxy)?;
            let credentials = self.resolve_proxy_credentials(hop, &parsed)?;
            let stream = proxy::connect_via_proxy(
                &parsed,
                credentials
                    .as_ref()
                    .map(|(username, password)| (username.as_str(), password.as_str())),
                &hop.hostname,
                hop.port,
                remaining,
            )
            .await?;
            return Ok((stream, format!("proxy:{}", parsed.scheme.as_str())));
        }

        let stream = match tokio::time::timeout(
            remaining,
            TcpStream::connect((hop.hostname.as_str(), hop.port)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                return Err(SkeinError::new(
                    ErrorCode::Unavailable,
                    format!("cannot connect to {}:{}: {error}", hop.hostname, hop.port),
                )
                .with_retryable(true)
                .with_details(serde_json::json!({
                    "stage": "tcp_connect",
                    "host": hop.hostname,
                    "port": hop.port,
                })));
            }
            Err(_) => {
                return Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!(
                        "SSH connection to {}:{} timed out after {} ms",
                        hop.hostname, hop.port, hop.connect_timeout_ms
                    ),
                )
                .with_retryable(true)
                .with_details(serde_json::json!({ "stage": "tcp_connect" })));
            }
        };
        let _ = stream.set_nodelay(true);
        Ok((stream, "direct".to_owned()))
    }

    fn resolve_proxy_credentials(
        &self,
        host: &Host,
        parsed: &ParsedProxy,
    ) -> SkeinResult<Option<(String, Zeroizing<String>)>> {
        let Some(username) = &parsed.username else {
            return Ok(None);
        };
        let mut reference = host.proxy_credential_ref.clone();
        if reference.is_none()
            && let Some(settings) = &self.settings
            && let Some(value) = settings.get_setting(setting_keys::PROXY_DEFAULT_CREDENTIAL_REF)?
            && !value.is_null()
        {
            let raw = value.as_str().ok_or_else(|| {
                SkeinError::internal("stored proxy.default_credential_ref is not a string")
            })?;
            reference = Some(CredentialRef::parse(raw).map_err(|_| {
                SkeinError::internal("stored proxy.default_credential_ref is invalid")
            })?);
        }
        let Some(reference) = reference else {
            return Ok(None);
        };
        let metadata = self.vault.metadata(&reference)?;
        if metadata.kind != CredentialKind::ProxyPassword {
            return Err(SkeinError::validation(format!(
                "credential {reference} has kind {} but proxy authentication requires proxy_password",
                metadata.kind.as_str()
            )));
        }
        let mut password = None;
        self.vault.with_secret(&reference, &mut |secret| {
            let text = std::str::from_utf8(secret)
                .map_err(|_| SkeinError::validation("proxy_password secret must be valid UTF-8"))?;
            password = Some(Zeroizing::new(text.to_owned()));
            Ok(())
        })?;
        password
            .map(|password| Some((username.clone(), password)))
            .ok_or_else(|| SkeinError::internal("credential callback did not run"))
    }

    fn resolve_auth(&self, host: &Host) -> SkeinResult<AuthPlan> {
        let Some(reference) = &host.credential_ref else {
            return Ok(AuthPlan::Agent);
        };
        let metadata = self.vault.metadata(reference)?;
        match metadata.kind {
            CredentialKind::SshPassword => {
                let mut password = None;
                self.vault.with_secret(reference, &mut |secret| {
                    let text = std::str::from_utf8(secret).map_err(|_| {
                        SkeinError::validation("ssh_password secret must be valid UTF-8")
                    })?;
                    password = Some(Zeroizing::new(text.to_owned()));
                    Ok(())
                })?;
                password
                    .map(AuthPlan::Password)
                    .ok_or_else(|| SkeinError::internal("credential callback did not run"))
            }
            CredentialKind::SshPrivateKey => {
                let mut key = None;
                self.vault.with_secret(reference, &mut |secret| {
                    key = Some(Box::new(decode_private_key_secret(secret)?));
                    Ok(())
                })?;
                key.map(AuthPlan::PrivateKey)
                    .ok_or_else(|| SkeinError::internal("credential callback did not run"))
            }
            other => Err(SkeinError::validation(format!(
                "credential kind {} cannot be used for SSH host login",
                other.as_str()
            ))),
        }
    }
}

enum AuthPlan {
    Password(Zeroizing<String>),
    PrivateKey(Box<russh::keys::PrivateKey>),
    Agent,
}

async fn disconnect_handles(handles: &mut Vec<Handle<SshClientHandler>>) {
    while let Some(handle) = handles.pop() {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

fn hop_timeout_error(hop: &Host, index: usize, stage: &str, total_timeout_ms: u32) -> SkeinError {
    SkeinError::new(
        ErrorCode::Timeout,
        format!(
            "SSH hop {} ({}) timed out during {stage} after {total_timeout_ms} ms",
            index + 1,
            hop.id
        ),
    )
    .with_retryable(true)
    .with_details(serde_json::json!({
        "stage": stage,
        "hop_index": index,
        "hop_host_id": hop.id,
    }))
}

fn with_hop_context(mut error: SkeinError, hop: &Host, index: usize) -> SkeinError {
    let mut details = error
        .details
        .take()
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(object) = details.as_object_mut() {
        object
            .entry("hop_index".to_owned())
            .or_insert_with(|| serde_json::json!(index));
        object
            .entry("hop_host_id".to_owned())
            .or_insert_with(|| serde_json::json!(hop.id));
    } else {
        details = serde_json::json!({
            "detail": details,
            "hop_index": index,
            "hop_host_id": hop.id,
        });
    }
    error.details = Some(details);
    error
}

fn map_channel_open_error(
    error: russh::Error,
    previous: &Host,
    next: &Host,
    index: usize,
) -> SkeinError {
    let (code, retryable) = match &error {
        russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::AdministrativelyProhibited) => {
            (ErrorCode::PermissionDenied, false)
        }
        russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::UnknownChannelType) => {
            (ErrorCode::ProtocolUnsupported, false)
        }
        russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ConnectFailed)
        | russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ResourceShortage) => {
            (ErrorCode::Unavailable, true)
        }
        _ => (ErrorCode::Unavailable, true),
    };
    SkeinError::new(
        code,
        format!(
            "jump host {} could not forward to {}:{}: {error}",
            previous.id, next.hostname, next.port
        ),
    )
    .with_retryable(retryable)
    .with_details(serde_json::json!({
        "stage": "jump_channel",
        "jump_host_id": previous.id,
        "hop_index": index,
        "hop_host_id": next.id,
    }))
}

async fn authenticate(
    handle: &mut Handle<SshClientHandler>,
    host: &Host,
    plan: AuthPlan,
    agent_socket: Option<&Path>,
) -> SkeinResult<AuthMethod> {
    let result = match plan {
        AuthPlan::Password(password) => {
            let result = handle
                .authenticate_password(host.username.clone(), password.as_str())
                .await
                .map_err(|error| map_russh_error(error, "SSH password authentication failed"))?;
            if !result.success() {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    format!("SSH password authentication failed for {}", host.username),
                ));
            }
            AuthMethod::Password
        }
        AuthPlan::PrivateKey(key) => {
            let hash_alg = handle
                .best_supported_rsa_hash()
                .await
                .map_err(|error| map_russh_error(error, "cannot negotiate RSA signature hash"))?
                .flatten();
            let result = handle
                .authenticate_publickey(
                    host.username.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(*key), hash_alg),
                )
                .await
                .map_err(|error| map_russh_error(error, "SSH public-key authentication failed"))?;
            if !result.success() {
                return Err(SkeinError::new(
                    ErrorCode::AuthFailed,
                    format!("SSH public-key authentication failed for {}", host.username),
                ));
            }
            AuthMethod::PrivateKey
        }
        AuthPlan::Agent => {
            authenticate_agent(handle, &host.username, agent_socket).await?;
            AuthMethod::SshAgent
        }
    };
    Ok(result)
}

#[cfg(unix)]
async fn authenticate_agent(
    handle: &mut Handle<SshClientHandler>,
    username: &str,
    agent_socket: Option<&Path>,
) -> SkeinResult<()> {
    let mut agent = if let Some(path) = agent_socket {
        AgentClient::connect_uds(path)
            .await
            .map_err(|error| agent_error(error, "cannot connect to ssh-agent socket"))?
    } else {
        AgentClient::connect_env()
            .await
            .map_err(|error| agent_error(error, "cannot connect to ssh-agent"))?
    };
    if let Some(binding) = handle.agent_session_binding().cloned() {
        let _ = agent.bind_session(&binding, false).await;
    }
    let rsa_hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(|error| map_russh_error(error, "cannot negotiate RSA signature hash"))?
        .flatten();
    let identities = agent
        .request_identities()
        .await
        .map_err(|error| agent_error(error, "cannot list ssh-agent identities"))?;
    for identity in identities {
        if let AgentIdentity::PublicKey { .. } = identity {
            let key = identity.public_key().into_owned();
            let hash_alg = if key.algorithm().is_rsa() {
                rsa_hash
            } else {
                None
            };
            match handle
                .authenticate_publickey_with(username.to_owned(), key, hash_alg, &mut agent)
                .await
            {
                Ok(result) if result.success() => return Ok(()),
                Ok(_) => continue,
                Err(error) => {
                    tracing::debug!(%error, "ssh-agent identity authentication attempt failed");
                    continue;
                }
            }
        }
    }
    Err(SkeinError::new(
        ErrorCode::AuthFailed,
        "ssh-agent has no identity accepted by the SSH server",
    ))
}

#[cfg(windows)]
async fn authenticate_agent(
    handle: &mut Handle<SshClientHandler>,
    username: &str,
    _agent_socket: Option<&Path>,
) -> SkeinResult<()> {
    let mut agent = AgentClient::connect_pageant()
        .await
        .map_err(|error| agent_error(error, "cannot connect to Pageant"))?;
    let rsa_hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(|error| map_russh_error(error, "cannot negotiate RSA signature hash"))?
        .flatten();
    let identities = agent
        .request_identities()
        .await
        .map_err(|error| agent_error(error, "cannot list Pageant identities"))?;
    for identity in identities {
        if let AgentIdentity::PublicKey { .. } = identity {
            let key = identity.public_key().into_owned();
            let hash_alg = if key.algorithm().is_rsa() {
                rsa_hash
            } else {
                None
            };
            match handle
                .authenticate_publickey_with(username.to_owned(), key, hash_alg, &mut agent)
                .await
            {
                Ok(result) if result.success() => return Ok(()),
                Ok(_) => continue,
                Err(error) => {
                    tracing::debug!(%error, "Pageant identity authentication attempt failed");
                    continue;
                }
            }
        }
    }
    Err(SkeinError::new(
        ErrorCode::AuthFailed,
        "Pageant has no identity accepted by the SSH server",
    ))
}

fn agent_error(error: russh::keys::Error, context: &str) -> SkeinError {
    SkeinError::new(ErrorCode::AuthFailed, format!("{context}: {error}")).with_retryable(false)
}

fn build_client_config(host: &Host) -> SkeinResult<client::Config> {
    let mut preferred = Preferred::default();
    let preferences: &SshAlgorithmPreferences = &host.ssh_algorithms;
    if !preferences.kex.is_empty() {
        let mut values = preferences
            .kex
            .iter()
            .map(|name| {
                russh::kex::Name::try_from(name.as_str()).map_err(|_| {
                    SkeinError::validation(format!("unsupported kex algorithm: {name}"))
                })
            })
            .collect::<SkeinResult<Vec<_>>>()?;
        if !values.contains(&russh::kex::EXTENSION_SUPPORT_AS_CLIENT) {
            values.push(russh::kex::EXTENSION_SUPPORT_AS_CLIENT);
        }
        if !values.contains(&russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT) {
            values.push(russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT);
        }
        preferred.kex = Cow::Owned(values);
    }
    if !preferences.ciphers.is_empty() {
        let values = preferences
            .ciphers
            .iter()
            .map(|name| {
                russh::cipher::Name::try_from(name.as_str()).map_err(|_| {
                    SkeinError::validation(format!("unsupported cipher algorithm: {name}"))
                })
            })
            .collect::<SkeinResult<Vec<_>>>()?;
        preferred.cipher = Cow::Owned(values);
    }
    if !preferences.macs.is_empty() {
        let values = preferences
            .macs
            .iter()
            .map(|name| {
                russh::mac::Name::try_from(name.as_str()).map_err(|_| {
                    SkeinError::validation(format!("unsupported MAC algorithm: {name}"))
                })
            })
            .collect::<SkeinResult<Vec<_>>>()?;
        preferred.mac = Cow::Owned(values);
    }
    if !preferences.host_key_algorithms.is_empty() {
        let values = preferences
            .host_key_algorithms
            .iter()
            .map(|name| {
                Algorithm::from_str(name).map_err(|_| {
                    SkeinError::validation(format!("unsupported host key algorithm: {name}"))
                })
            })
            .collect::<SkeinResult<Vec<_>>>()?;
        preferred.key = Cow::Owned(values);
    }

    Ok(client::Config {
        client_id: russh::SshId::Standard(Cow::Owned(format!("SSH-2.0-Skein_{VERSION}"))),
        preferred,
        keepalive_interval: (host.keepalive_interval_s > 0)
            .then(|| Duration::from_secs(u64::from(host.keepalive_interval_s))),
        keepalive_max: host.keepalive_max_misses as usize,
        nodelay: true,
        ..client::Config::default()
    })
}

fn map_russh_error(error: russh::Error, context: &str) -> SkeinError {
    let code = match error {
        russh::Error::NoCommonAlgo { .. } | russh::Error::UnknownAlgo => {
            ErrorCode::ProtocolUnsupported
        }
        russh::Error::NotAuthenticated | russh::Error::UnsupportedAuthMethod => {
            ErrorCode::AuthFailed
        }
        russh::Error::Disconnect | russh::Error::SendError | russh::Error::RecvError => {
            ErrorCode::Unavailable
        }
        _ => ErrorCode::Unavailable,
    };
    SkeinError::new(code, format!("{context}: {error}"))
        .with_retryable(matches!(code, ErrorCode::Unavailable))
}

fn resolve_user_path(raw: &str) -> SkeinResult<PathBuf> {
    let path = if let Some(rest) = raw.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SkeinError::validation("cannot expand `~` without HOME"))?;
        PathBuf::from(home).join(rest)
    } else if raw == "~" {
        PathBuf::from(
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .ok_or_else(|| SkeinError::validation("cannot expand `~` without HOME"))?,
        )
    } else {
        PathBuf::from(raw)
    };
    if path.is_relative() {
        std::path::absolute(&path).map_err(|error| {
            SkeinError::validation(format!("cannot resolve known_hosts path: {error}"))
        })
    } else {
        Ok(path)
    }
}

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

#[derive(Debug)]
pub struct ExecLimits {
    pub encoding: EncodingSpec,
    pub max_output_bytes: usize,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_status: Option<u32>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration_ms: u64,
}

enum ExecInterrupt {
    Cancelled,
    TimedOut,
}

const TERMINAL_OUTPUT_DRAIN_GRACE: Duration = Duration::from_millis(100);

/// Runs an SSH exec request on an already opened session channel. Output is
/// capped per stream while continuing to drain the remote channel so the
/// remote process is never blocked by local backpressure.
pub async fn execute_channel(
    channel: Channel<client::Msg>,
    command: &str,
    limits: ExecLimits,
    cancel_rx: Option<oneshot::Receiver<()>>,
) -> SkeinResult<ExecOutcome> {
    execute_channel_with_input(channel, command, limits, cancel_rx, None).await
}

/// Same as [`execute_channel`], with optional stdin bytes written before EOF.
/// Remote callers use this to pass one-time enrollment tokens over stdin
/// without placing them on a command line or in a remote file.
pub async fn execute_channel_with_input(
    mut channel: Channel<client::Msg>,
    command: &str,
    limits: ExecLimits,
    mut cancel_rx: Option<oneshot::Receiver<()>>,
    input: Option<Vec<u8>>,
) -> SkeinResult<ExecOutcome> {
    let started = Instant::now();
    channel
        .exec(true, command.as_bytes().to_vec())
        .await
        .map_err(|error| map_russh_error(error, "cannot start SSH exec request"))?;
    if let Some(input) = input {
        let mut cursor = std::io::Cursor::new(input);
        channel
            .data(&mut cursor)
            .await
            .map_err(|error| map_russh_error(error, "cannot send SSH stdin"))?;
        channel
            .eof()
            .await
            .map_err(|error| map_russh_error(error, "cannot close SSH stdin"))?;
    }

    let deadline = limits
        .timeout
        .map(|timeout| tokio::time::Instant::now() + timeout);
    let max_bytes = limits.max_output_bytes;
    let mut stdout_raw = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut stderr_raw = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut stdout_bytes = 0_u64;
    let mut stderr_bytes = 0_u64;
    let mut captured_total = 0_usize;
    let mut stdout_truncated = false;
    let mut stderr_truncated = false;
    let mut exit_status = None;
    let mut exit_signal = None;
    let mut request_failed = false;
    let mut terminal_status_received = false;
    let mut output_eof_received = false;
    let mut output_drain_deadline: Option<tokio::time::Instant> = None;

    loop {
        let cancel_future = async {
            match cancel_rx.as_mut() {
                Some(receiver) => receiver.await.ok().map(|_| ExecInterrupt::Cancelled),
                None => std::future::pending::<Option<ExecInterrupt>>().await,
            }
        };
        let timeout_future = async {
            match deadline {
                Some(deadline) => {
                    tokio::time::sleep_until(deadline).await;
                    ExecInterrupt::TimedOut
                }
                None => std::future::pending::<ExecInterrupt>().await,
            }
        };
        let output_drain_future = async {
            match output_drain_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            interrupt = cancel_future => {
                if let Some(interrupt) = interrupt {
                    let _ = channel.signal(Sig::TERM).await;
                    let _ = channel.close().await;
                    return Err(interrupt_error(interrupt));
                }
                cancel_rx = None;
            }
            interrupt = timeout_future => {
                let _ = channel.signal(Sig::KILL).await;
                let _ = channel.close().await;
                return Err(interrupt_error(interrupt));
            }
            _ = output_drain_future => {
                break;
            }
            message = channel.wait() => {
                let Some(message) = message else {
                    break;
                };
                match message {
                    ChannelMsg::Data { data } => {
                        stdout_bytes = stdout_bytes.saturating_add(data.len() as u64);
                        if captured_total < max_bytes {
                            let take = (max_bytes - captured_total).min(data.len());
                            stdout_raw.extend_from_slice(&data[..take]);
                            captured_total += take;
                            if take < data.len() {
                                stdout_truncated = true;
                            }
                        } else {
                            stdout_truncated = true;
                        }
                        if terminal_status_received {
                            output_drain_deadline = Some(
                                tokio::time::Instant::now() + TERMINAL_OUTPUT_DRAIN_GRACE,
                            );
                        }
                    }
                    ChannelMsg::ExtendedData { data, ext: 1 } => {
                        stderr_bytes = stderr_bytes.saturating_add(data.len() as u64);
                        if captured_total < max_bytes {
                            let take = (max_bytes - captured_total).min(data.len());
                            stderr_raw.extend_from_slice(&data[..take]);
                            captured_total += take;
                            if take < data.len() {
                                stderr_truncated = true;
                            }
                        } else {
                            stderr_truncated = true;
                        }
                        if terminal_status_received {
                            output_drain_deadline = Some(
                                tokio::time::Instant::now() + TERMINAL_OUTPUT_DRAIN_GRACE,
                            );
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status: status } => {
                        exit_status = Some(status);
                        terminal_status_received = true;
                        if output_eof_received {
                            break;
                        }
                        output_drain_deadline.get_or_insert_with(|| {
                            tokio::time::Instant::now() + TERMINAL_OUTPUT_DRAIN_GRACE
                        });
                    }
                    ChannelMsg::ExitSignal { signal_name, .. } => {
                        exit_signal = Some(format!("{signal_name:?}"));
                        terminal_status_received = true;
                        if output_eof_received {
                            break;
                        }
                        output_drain_deadline.get_or_insert_with(|| {
                            tokio::time::Instant::now() + TERMINAL_OUTPUT_DRAIN_GRACE
                        });
                    }
                    ChannelMsg::Failure => {
                        request_failed = true;
                    }
                    ChannelMsg::Success => {}
                    ChannelMsg::Eof => {
                        output_eof_received = true;
                        if terminal_status_received {
                            break;
                        }
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
        }
    }
    if terminal_status_received {
        let _ = channel.close().await;
    }

    if request_failed
        && exit_status.is_none()
        && exit_signal.is_none()
        && stdout_bytes == 0
        && stderr_bytes == 0
    {
        return Err(SkeinError::new(
            ErrorCode::Unavailable,
            "SSH server rejected the exec request",
        ));
    }

    let stdout_len = if stdout_truncated {
        safe_prefix_len(limits.encoding, &stdout_raw)
    } else {
        stdout_raw.len()
    };
    let stderr_len = if stderr_truncated {
        safe_prefix_len(limits.encoding, &stderr_raw)
    } else {
        stderr_raw.len()
    };

    Ok(ExecOutcome {
        exit_status,
        signal: exit_signal,
        stdout: decode_bytes(limits.encoding, &stdout_raw[..stdout_len], true),
        stderr: decode_bytes(limits.encoding, &stderr_raw[..stderr_len], true),
        stdout_bytes,
        stderr_bytes,
        stdout_truncated,
        stderr_truncated,
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
    })
}

fn interrupt_error(interrupt: ExecInterrupt) -> SkeinError {
    match interrupt {
        ExecInterrupt::Cancelled => SkeinError::new(ErrorCode::Cancelled, "exec cancelled"),
        ExecInterrupt::TimedOut => {
            SkeinError::new(ErrorCode::Timeout, "exec timed out").with_retryable(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::{DEFAULT_CONNECT_TIMEOUT_MS, HostId};

    fn sample_host() -> Host {
        Host {
            id: HostId::new(),
            name: "test".to_owned(),
            hostname: "127.0.0.1".to_owned(),
            port: 22,
            username: "user".to_owned(),
            description: None,
            group: None,
            tags: Vec::new(),
            credential_ref: None,
            network_node_id: None,
            proxy_url: None,
            proxy_credential_ref: None,
            jump_host_ids: Vec::new(),
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            keepalive_interval_s: 30,
            keepalive_max_misses: 3,
            encoding: "utf-8".to_owned(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            known_hosts_path: None,
            host_key_pin: None,
            ssh_algorithms: SshAlgorithmPreferences::default(),
            reconnect_enabled: true,
            reconnect_max_attempts: 5,
            reconnect_initial_delay_ms: 500,
            reconnect_max_delay_ms: 30_000,
            revision: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn maps_algorithm_preferences_and_keeps_strict_kex_extension() {
        let mut host = sample_host();
        host.ssh_algorithms.kex = vec!["curve25519-sha256".to_owned()];
        host.ssh_algorithms.ciphers = vec!["chacha20-poly1305@openssh.com".to_owned()];
        host.ssh_algorithms.macs = vec!["hmac-sha2-256-etm@openssh.com".to_owned()];
        host.ssh_algorithms.host_key_algorithms = vec!["ssh-ed25519".to_owned()];

        let config = build_client_config(&host).unwrap();
        assert!(config.preferred.kex.contains(&russh::kex::CURVE25519));
        assert!(
            config
                .preferred
                .kex
                .contains(&russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT)
        );
        assert_eq!(config.preferred.cipher.len(), 1);
        assert_eq!(config.preferred.mac.len(), 1);
        assert_eq!(config.preferred.key, vec![Algorithm::Ed25519]);
    }

    #[test]
    fn rejects_unknown_preference_names() {
        let mut host = sample_host();
        host.ssh_algorithms.ciphers = vec!["made-up-cipher".to_owned()];
        let error = build_client_config(&host).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
    }

    struct MockNetworkResolver {
        node_id: NodeId,
        address: String,
    }

    impl NetworkNodeResolver for MockNetworkResolver {
        fn resolve_node_ip(&self, node_id: &NodeId) -> SkeinResult<String> {
            if node_id == &self.node_id {
                Ok(self.address.clone())
            } else {
                Err(SkeinError::not_found("network node is not known"))
            }
        }
    }

    #[test]
    fn resolves_network_node_target_to_current_virtual_ip() {
        let node_id = NodeId::new();
        let resolver = MockNetworkResolver {
            node_id: node_id.clone(),
            address: "10.88.0.7".to_owned(),
        };
        let mut host = sample_host();
        host.network_node_id = Some(node_id);
        let resolved =
            apply_network_resolution(&host, Some(&resolver)).expect("resolve virtual IP");
        assert_eq!(resolved.hostname, "10.88.0.7");
        assert_eq!(resolved.id, host.id);
    }

    #[test]
    fn rejects_network_target_without_running_virtual_lan() {
        let mut host = sample_host();
        host.network_node_id = Some(NodeId::new());
        let error = apply_network_resolution(&host, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.details.unwrap()["stage"], "network_resolve");
    }

    fn build_host_certificate(
        ca: &russh::keys::PrivateKey,
        leaf: &russh::keys::PrivateKey,
        principal: &str,
        valid_after: u64,
        valid_before: u64,
    ) -> Certificate {
        use russh::keys::ssh_key::certificate::{Builder, CertType};

        let mut rng = russh::keys::ssh_key::rand_core::UnwrapErr(getrandom::SysRng);
        let mut builder = Builder::new_with_random_nonce(
            &mut rng,
            leaf.public_key().clone(),
            valid_after,
            valid_before,
        )
        .unwrap();
        builder.cert_type(CertType::Host).unwrap();
        builder.valid_principal(principal).unwrap();
        builder.sign(ca).unwrap()
    }

    fn now_unix_seconds() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    #[test]
    fn validates_host_certificates_against_known_hosts_ca_entries() {
        let mut rng = russh::keys::ssh_key::rand_core::UnwrapErr(getrandom::SysRng);
        let ca = russh::keys::PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
        let leaf = russh::keys::PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
        let now = now_unix_seconds();
        let cert = build_host_certificate(
            &ca,
            &leaf,
            "node.example.test",
            now.saturating_sub(60),
            now + 3_600,
        );
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");

        let ca_line = format!(
            "@cert-authority *.example.test {}\n",
            ca.public_key().to_openssh().unwrap()
        );
        std::fs::write(&known_hosts, &ca_line).unwrap();
        let mut host = sample_host();
        host.hostname = "node.example.test".to_owned();
        host.host_key_policy = HostKeyPolicy::Strict;
        host.known_hosts_path = Some(known_hosts.to_string_lossy().into_owned());

        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        assert!(verifier.verify_host_certificate(&cert).unwrap());
        assert_eq!(
            verifier.fingerprint().as_deref(),
            Some(
                leaf.public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string()
                    .as_str()
            )
        );

        let wrong_principal = build_host_certificate(
            &ca,
            &leaf,
            "other.example.test",
            now.saturating_sub(60),
            now + 3_600,
        );
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        let error = verifier
            .verify_host_certificate(&wrong_principal)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::HostKeyMismatch);
        assert_eq!(
            error.details.unwrap()["reason"],
            "host_certificate_principal_mismatch"
        );

        let expired = build_host_certificate(
            &ca,
            &leaf,
            "node.example.test",
            now.saturating_sub(3_600),
            now.saturating_sub(60),
        );
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        let error = verifier.verify_host_certificate(&expired).unwrap_err();
        assert_eq!(error.code, ErrorCode::HostKeyMismatch);
        assert_eq!(error.details.unwrap()["reason"], "host_certificate_invalid");

        std::fs::write(&known_hosts, "").unwrap();
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        let error = verifier.verify_host_certificate(&cert).unwrap_err();
        assert_eq!(error.code, ErrorCode::HostKeyUnknown);
        assert_eq!(
            error.details.unwrap()["reason"],
            "host_certificate_untrusted_ca"
        );

        let revoked_line = format!(
            "@revoked *.example.test {}\n",
            ca.public_key().to_openssh().unwrap()
        );
        std::fs::write(&known_hosts, revoked_line).unwrap();
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        let error = verifier.verify_host_certificate(&cert).unwrap_err();
        assert_eq!(error.code, ErrorCode::HostKeyMismatch);
        assert_eq!(error.details.unwrap()["reason"], "host_key_revoked");

        std::fs::write(&known_hosts, "").unwrap();
        host.host_key_policy = HostKeyPolicy::Insecure;
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        assert!(verifier.verify_host_certificate(&cert).unwrap());
    }

    #[test]
    fn plain_key_verification_coexists_with_ca_entries() {
        let mut rng = russh::keys::ssh_key::rand_core::UnwrapErr(getrandom::SysRng);
        let ca = russh::keys::PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
        let leaf = russh::keys::PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");
        let contents = format!(
            "@cert-authority *.example.test {}\nnode.example.test {}\n",
            ca.public_key().to_openssh().unwrap(),
            leaf.public_key().to_openssh().unwrap()
        );
        std::fs::write(&known_hosts, contents).unwrap();
        let mut host = sample_host();
        host.hostname = "node.example.test".to_owned();
        host.host_key_policy = HostKeyPolicy::Strict;
        host.known_hosts_path = Some(known_hosts.to_string_lossy().into_owned());
        let mut verifier = HostKeyVerifier::new(dir.path(), &host).unwrap();
        assert!(verifier.verify(leaf.public_key()).unwrap());
    }

    #[test]
    fn matches_wildcard_and_hashed_known_hosts_patterns() {
        assert!(wildcard_match("*.example.test", "node.example.test"));
        assert!(!wildcard_match("*.example.test", "example.test"));
        assert!(wildcard_match(
            "[node.example.test]:2222",
            "[node.example.test]:2222"
        ));
        assert!(!wildcard_match(
            "[node.example.test]:2222",
            "[node.example.test]:22"
        ));

        let salt = b"skein-test-salt".to_vec();
        let mut mac = Hmac::<Sha1>::new_from_slice(&salt).unwrap();
        mac.update(b"[node.example.test]:2222");
        let hash: [u8; 20] = mac.finalize().into_bytes().into();
        let patterns = HostPatterns::HashedName { salt, hash };
        assert!(host_patterns_match(&patterns, "[node.example.test]:2222"));
        assert!(!host_patterns_match(&patterns, "[node.example.test]:22"));
    }
}
