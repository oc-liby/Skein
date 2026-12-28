//! Automated Node CA / Admin CA dual-trust cutover.
//!
//! `dual_trust` publishes both old and new trust anchors to nodes, signs new
//! node certificates with the rollover CA, and keeps the active server
//! certificates unchanged. Once the grace window and online-node
//! acknowledgements are satisfied, `promoted` swaps the active CAs, reissues
//! server/admin certificates, and keeps the previous CA trusted. After a
//! second grace window `complete` removes the previous CA and rollover files.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use skein_network::crypto::{
    CertificateAuthority, certificate_sans_from_pem, common_name_from_pem, write_private_file,
};
use skein_types::{SkeinError, SkeinResult};

use crate::bootstrap::ServerPaths;
use crate::config::ServerConfig;

pub const CA_CUTOVER_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CA_CUTOVER_GRACE_SECONDS: u64 = 300;
pub const MAX_CA_CUTOVER_GRACE_SECONDS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaCutoverPhase {
    DualTrust,
    Promoted,
    Complete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaCutoverState {
    pub schema_version: u32,
    pub phase: CaCutoverPhase,
    pub started_at: DateTime<Utc>,
    pub promote_at: DateTime<Utc>,
    pub grace_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    pub node_ca_sha256: String,
    pub admin_ca_sha256: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaCutoverStatus {
    pub active: bool,
    pub phase: Option<CaCutoverPhase>,
    pub revision: u64,
    pub started_at: Option<DateTime<Utc>>,
    pub promote_at: Option<DateTime<Utc>>,
    pub grace_seconds: Option<u64>,
    pub promoted_at: Option<DateTime<Utc>>,
    pub cleanup_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub rollover_node_ca_sha256: String,
    pub rollover_admin_ca_sha256: String,
    pub active_node_ca_sha256: String,
    pub active_admin_ca_sha256: String,
    pub rollover_files_present: bool,
    pub previous_node_ca_present: bool,
    pub previous_admin_ca_present: bool,
}

pub fn cutover_file_lock(paths: &ServerPaths) -> SkeinResult<std::fs::File> {
    let path = paths.data_dir.join("ca-cutover.lock");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    let file = options.open(&path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot open CA cutover lock {}: {error}",
            path.display()
        ))
    })?;
    file.lock().map_err(|error| {
        SkeinError::unavailable(format!("cannot lock CA cutover state: {error}"))
    })?;
    Ok(file)
}

pub fn load_ca_cutover_state(paths: &ServerPaths) -> SkeinResult<Option<CaCutoverState>> {
    if !paths.ca_cutover_state.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&paths.ca_cutover_state).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read CA cutover state {}: {error}",
            paths.ca_cutover_state.display()
        ))
    })?;
    let state: CaCutoverState = serde_json::from_str(&text)
        .map_err(|error| SkeinError::internal(format!("CA cutover state is corrupt: {error}")))?;
    if state.schema_version != CA_CUTOVER_SCHEMA_VERSION {
        return Err(SkeinError::internal(format!(
            "unsupported CA cutover schema version {}",
            state.schema_version
        )));
    }
    if state.grace_seconds == 0 || state.grace_seconds > MAX_CA_CUTOVER_GRACE_SECONDS {
        return Err(SkeinError::internal(
            "CA cutover state has invalid grace_seconds",
        ));
    }
    Ok(Some(state))
}

fn write_ca_cutover_state(paths: &ServerPaths, state: &CaCutoverState) -> SkeinResult<()> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| SkeinError::internal(format!("serialize CA cutover state: {error}")))?;
    atomic_write_private(&paths.ca_cutover_state, &bytes)
}

pub fn begin_ca_cutover(paths: &ServerPaths, grace_seconds: u64) -> SkeinResult<CaCutoverState> {
    let _lock = cutover_file_lock(paths)?;
    if grace_seconds == 0 || grace_seconds > MAX_CA_CUTOVER_GRACE_SECONDS {
        return Err(SkeinError::validation(format!(
            "grace_seconds must be between 1 and {MAX_CA_CUTOVER_GRACE_SECONDS}"
        )));
    }
    if let Some(existing) = load_ca_cutover_state(paths)?
        && existing.phase != CaCutoverPhase::Complete
    {
        return Err(SkeinError::conflict(format!(
            "CA cutover is already active in phase {:?}; complete or roll it back first",
            existing.phase
        )));
    }
    paths.ensure_initialized()?;
    ensure_rollover_cas(paths)?;
    let rollover_node = load_rollover_node_ca(paths)?;
    let rollover_admin = load_rollover_admin_ca(paths)?;
    let now = Utc::now();
    let previous_revision = load_ca_cutover_state(paths)?
        .map(|state| state.revision)
        .unwrap_or(0);
    let state = CaCutoverState {
        schema_version: CA_CUTOVER_SCHEMA_VERSION,
        phase: CaCutoverPhase::DualTrust,
        started_at: now,
        promote_at: now + Duration::seconds(grace_seconds as i64),
        grace_seconds,
        promoted_at: None,
        cleanup_at: None,
        completed_at: None,
        node_ca_sha256: sha256_hex(rollover_node.cert_pem()),
        admin_ca_sha256: sha256_hex(rollover_admin.cert_pem()),
        revision: previous_revision + 1,
    };
    write_ca_cutover_state(paths, &state)?;
    Ok(state)
}

fn ensure_rollover_cas(paths: &ServerPaths) -> SkeinResult<()> {
    if paths.ca_rollover_cert.is_file() && paths.ca_rollover_key.is_file() {
        load_rollover_node_ca(paths)?;
    } else {
        let node_ca = CertificateAuthority::generate("Skein Node CA (rollover)")?;
        atomic_write_cert(&paths.ca_rollover_cert, node_ca.cert_pem())?;
        atomic_write_private(&paths.ca_rollover_key, node_ca.key_pem().as_bytes())?;
    }
    if paths.admin_ca_rollover_cert.is_file() && paths.admin_ca_rollover_key.is_file() {
        load_rollover_admin_ca(paths)?;
    } else {
        let admin_ca = CertificateAuthority::generate("Skein Admin CA (rollover)")?;
        atomic_write_cert(&paths.admin_ca_rollover_cert, admin_ca.cert_pem())?;
        atomic_write_private(&paths.admin_ca_rollover_key, admin_ca.key_pem().as_bytes())?;
    }
    Ok(())
}

pub fn promote_ca_cutover(
    paths: &ServerPaths,
    config: Option<&ServerConfig>,
) -> SkeinResult<CaCutoverState> {
    let _lock = cutover_file_lock(paths)?;
    let mut state = load_ca_cutover_state(paths)?
        .ok_or_else(|| SkeinError::conflict("no CA cutover has been started"))?;
    if state.phase == CaCutoverPhase::Promoted {
        return Ok(state);
    }
    if state.phase != CaCutoverPhase::DualTrust {
        return Err(SkeinError::conflict(
            "CA cutover is already complete and cannot be promoted again",
        ));
    }
    let rollover_node = load_rollover_node_ca(paths)?;
    let rollover_admin = load_rollover_admin_ca(paths)?;

    backup_active_ca_if_missing(paths)?;
    replace_active_cas(paths, &rollover_node, &rollover_admin)?;
    reissue_data_plane_certificates(paths, config, &rollover_node)?;
    reissue_admin_certificates(paths, &rollover_admin)?;

    let now = Utc::now();
    state.phase = CaCutoverPhase::Promoted;
    state.promoted_at = Some(now);
    state.cleanup_at = Some(now + Duration::seconds(state.grace_seconds as i64));
    state.revision += 1;
    write_ca_cutover_state(paths, &state)?;
    Ok(state)
}

pub fn complete_ca_cutover(paths: &ServerPaths) -> SkeinResult<CaCutoverState> {
    let _lock = cutover_file_lock(paths)?;
    let mut state = load_ca_cutover_state(paths)?
        .ok_or_else(|| SkeinError::conflict("no CA cutover has been started"))?;
    if state.phase == CaCutoverPhase::Complete {
        return Ok(state);
    }
    if state.phase != CaCutoverPhase::Promoted {
        return Err(SkeinError::conflict(
            "CA cutover must be promoted before it can be completed",
        ));
    }
    for path in [
        &paths.ca_previous_cert,
        &paths.ca_previous_key,
        &paths.admin_ca_previous_cert,
        &paths.admin_ca_previous_key,
        &paths.ca_rollover_cert,
        &paths.ca_rollover_key,
        &paths.admin_ca_rollover_cert,
        &paths.admin_ca_rollover_key,
    ] {
        remove_if_exists(path)?;
    }
    let now = Utc::now();
    state.phase = CaCutoverPhase::Complete;
    state.cleanup_at = None;
    state.completed_at = Some(now);
    state.revision += 1;
    write_ca_cutover_state(paths, &state)?;
    Ok(state)
}

pub fn rollback_ca_cutover(
    paths: &ServerPaths,
    _config: Option<&ServerConfig>,
) -> SkeinResult<CaCutoverState> {
    let _lock = cutover_file_lock(paths)?;
    let mut state = load_ca_cutover_state(paths)?
        .ok_or_else(|| SkeinError::conflict("no CA cutover has been started"))?;
    if state.phase != CaCutoverPhase::DualTrust {
        return Err(SkeinError::conflict(
            "CA cutover can only be rolled back during the dual-trust phase",
        ));
    }
    for path in [
        &paths.ca_previous_cert,
        &paths.ca_previous_key,
        &paths.admin_ca_previous_cert,
        &paths.admin_ca_previous_key,
        &paths.ca_rollover_cert,
        &paths.ca_rollover_key,
        &paths.admin_ca_rollover_cert,
        &paths.admin_ca_rollover_key,
    ] {
        remove_if_exists(path)?;
    }
    let now = Utc::now();
    state.phase = CaCutoverPhase::Complete;
    state.cleanup_at = None;
    state.completed_at = Some(now);
    state.revision += 1;
    write_ca_cutover_state(paths, &state)?;
    Ok(state)
}

pub fn ca_cutover_status(paths: &ServerPaths) -> SkeinResult<CaCutoverStatus> {
    let state = load_ca_cutover_state(paths)?;
    let active_node = read_existing(&paths.ca_cert).unwrap_or_default();
    let active_admin = read_existing(&paths.admin_ca_cert).unwrap_or_default();
    let rollover_node = read_existing(&paths.ca_rollover_cert).unwrap_or_default();
    let rollover_admin = read_existing(&paths.admin_ca_rollover_cert).unwrap_or_default();
    Ok(CaCutoverStatus {
        active: state
            .as_ref()
            .is_some_and(|state| state.phase != CaCutoverPhase::Complete),
        phase: state.as_ref().map(|state| state.phase),
        revision: state.as_ref().map(|state| state.revision).unwrap_or(0),
        started_at: state.as_ref().map(|state| state.started_at),
        promote_at: state.as_ref().map(|state| state.promote_at),
        grace_seconds: state.as_ref().map(|state| state.grace_seconds),
        promoted_at: state.as_ref().and_then(|state| state.promoted_at),
        cleanup_at: state.as_ref().and_then(|state| state.cleanup_at),
        completed_at: state.as_ref().and_then(|state| state.completed_at),
        rollover_node_ca_sha256: sha256_hex(&rollover_node),
        rollover_admin_ca_sha256: sha256_hex(&rollover_admin),
        active_node_ca_sha256: sha256_hex(&active_node),
        active_admin_ca_sha256: sha256_hex(&active_admin),
        rollover_files_present: paths.ca_rollover_cert.is_file()
            && paths.ca_rollover_key.is_file()
            && paths.admin_ca_rollover_cert.is_file()
            && paths.admin_ca_rollover_key.is_file(),
        previous_node_ca_present: paths.ca_previous_cert.is_file()
            && paths.ca_previous_key.is_file(),
        previous_admin_ca_present: paths.admin_ca_previous_cert.is_file()
            && paths.admin_ca_previous_key.is_file(),
    })
}

pub fn load_signing_node_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    crate::bootstrap::load_node_ca(paths)
}

pub fn load_signing_admin_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    crate::bootstrap::load_admin_ca(paths)
}

pub fn active_node_ca_sha256(paths: &ServerPaths) -> SkeinResult<String> {
    Ok(sha256_hex(&read_required(&paths.ca_cert)?))
}

pub fn node_trust_bundle(paths: &ServerPaths) -> SkeinResult<String> {
    let mut parts = vec![read_required(&paths.ca_cert)?];
    match load_ca_cutover_state(paths)?.map(|state| state.phase) {
        Some(CaCutoverPhase::DualTrust) => {
            parts.push(read_required(&paths.ca_rollover_cert)?);
        }
        Some(CaCutoverPhase::Promoted) if paths.ca_previous_cert.is_file() => {
            parts.push(read_required(&paths.ca_previous_cert)?);
        }
        _ => {}
    }
    Ok(canonical_bundle(&parts))
}

pub fn node_trust_bundle_sha256(paths: &ServerPaths) -> SkeinResult<String> {
    Ok(sha256_hex(&node_trust_bundle(paths)?))
}

pub fn server_client_ca_bundle(
    paths: &ServerPaths,
    configured: Option<&str>,
    configured_previous: Option<&str>,
    fallback_active: &str,
) -> SkeinResult<String> {
    let mut parts = vec![read_required(&paths.ca_cert)?];
    if !fallback_active.trim().is_empty() {
        parts.push(fallback_active.to_owned());
    }
    if let Some(path) = configured {
        parts.push(read_required(Path::new(path))?);
    }
    if let Some(path) = configured_previous {
        parts.push(read_required(Path::new(path))?);
    }
    match load_ca_cutover_state(paths)?.map(|state| state.phase) {
        Some(CaCutoverPhase::DualTrust) => {
            parts.push(read_required(&paths.ca_rollover_cert)?);
        }
        Some(CaCutoverPhase::Promoted) if paths.ca_previous_cert.is_file() => {
            parts.push(read_required(&paths.ca_previous_cert)?);
        }
        _ => {}
    }
    Ok(canonical_bundle(&parts))
}

pub fn relay_client_ca_bundle(
    paths: &ServerPaths,
    configured: &str,
    configured_previous: Option<&str>,
) -> SkeinResult<String> {
    server_client_ca_bundle(paths, Some(configured), configured_previous, "")
}

pub fn admin_trust_bundle(paths: &ServerPaths) -> SkeinResult<String> {
    let mut parts = vec![read_required(&paths.admin_ca_cert)?];
    match load_ca_cutover_state(paths)?.map(|state| state.phase) {
        Some(CaCutoverPhase::DualTrust) => {
            parts.push(read_required(&paths.admin_ca_rollover_cert)?);
        }
        Some(CaCutoverPhase::Promoted) if paths.admin_ca_previous_cert.is_file() => {
            parts.push(read_required(&paths.admin_ca_previous_cert)?);
        }
        _ => {}
    }
    Ok(canonical_bundle(&parts))
}

fn backup_active_ca_if_missing(paths: &ServerPaths) -> SkeinResult<()> {
    if !paths.ca_previous_cert.is_file() {
        atomic_write_cert(&paths.ca_previous_cert, &read_required(&paths.ca_cert)?)?;
    }
    if !paths.ca_previous_key.is_file() {
        atomic_write_private(
            &paths.ca_previous_key,
            read_required(&paths.ca_key)?.as_bytes(),
        )?;
    }
    if !paths.admin_ca_previous_cert.is_file() {
        atomic_write_cert(
            &paths.admin_ca_previous_cert,
            &read_required(&paths.admin_ca_cert)?,
        )?;
    }
    if !paths.admin_ca_previous_key.is_file() {
        atomic_write_private(
            &paths.admin_ca_previous_key,
            read_required(&paths.admin_ca_key)?.as_bytes(),
        )?;
    }
    Ok(())
}

fn replace_active_cas(
    paths: &ServerPaths,
    node_ca: &CertificateAuthority,
    admin_ca: &CertificateAuthority,
) -> SkeinResult<()> {
    atomic_write_cert(&paths.ca_cert, node_ca.cert_pem())?;
    atomic_write_private(&paths.ca_key, node_ca.key_pem().as_bytes())?;
    atomic_write_cert(&paths.admin_ca_cert, admin_ca.cert_pem())?;
    atomic_write_private(&paths.admin_ca_key, admin_ca.key_pem().as_bytes())?;
    Ok(())
}

fn reissue_data_plane_certificates(
    paths: &ServerPaths,
    config: Option<&ServerConfig>,
    ca: &CertificateAuthority,
) -> SkeinResult<()> {
    let mut pairs: Vec<(PathBuf, PathBuf)> =
        vec![(paths.server_cert.clone(), paths.server_key.clone())];
    if let Some(config) = config {
        pairs.push((
            PathBuf::from(&config.coordination.tls.cert_file),
            PathBuf::from(&config.coordination.tls.key_file),
        ));
        if let Some(relay) = &config.relay {
            pairs.push((
                PathBuf::from(&relay.tls.cert_file),
                PathBuf::from(&relay.tls.key_file),
            ));
        }
    }
    pairs.sort();
    pairs.dedup();
    for (cert, key) in pairs {
        if !cert.is_file() {
            continue;
        }
        reissue_server_pair(ca, &cert, &key)?;
    }
    Ok(())
}

fn reissue_admin_certificates(
    paths: &ServerPaths,
    admin_ca: &CertificateAuthority,
) -> SkeinResult<()> {
    if paths.admin_server_cert.is_file() {
        reissue_server_pair(admin_ca, &paths.admin_server_cert, &paths.admin_server_key)?;
    }
    let common_name = if paths.admin_cert.is_file() {
        common_name_from_pem(&read_required(&paths.admin_cert)?)?
    } else {
        "skein-admin".to_owned()
    };
    let issued = admin_ca.issue_client_certificate(&common_name, 3650)?;
    atomic_write_cert(&paths.admin_cert, &issued.cert_pem)?;
    let key = issued
        .key_pem
        .as_deref()
        .ok_or_else(|| SkeinError::internal("issued admin certificate has no key"))?;
    atomic_write_private(&paths.admin_key, key.as_bytes())?;
    Ok(())
}

fn reissue_server_pair(
    ca: &CertificateAuthority,
    cert_path: &Path,
    key_path: &Path,
) -> SkeinResult<()> {
    let old_cert = read_required(cert_path)?;
    let (dns_names, ips): (Vec<String>, Vec<IpAddr>) = certificate_sans_from_pem(&old_cert)?;
    let issued = ca.issue_server_certificate(&dns_names, &ips, 3650)?;
    let key = issued
        .key_pem
        .as_deref()
        .ok_or_else(|| SkeinError::internal("issued server certificate has no key"))?;
    atomic_write_cert(cert_path, &issued.cert_pem)?;
    atomic_write_private(key_path, key.as_bytes())?;
    Ok(())
}

fn load_rollover_node_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    CertificateAuthority::from_pem(
        &read_required(&paths.ca_rollover_cert)?,
        &read_required(&paths.ca_rollover_key)?,
    )
}

fn load_rollover_admin_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    CertificateAuthority::from_pem(
        &read_required(&paths.admin_ca_rollover_cert)?,
        &read_required(&paths.admin_ca_rollover_key)?,
    )
}

fn canonical_bundle(parts: &[String]) -> String {
    let mut unique: BTreeSet<String> = BTreeSet::new();
    for part in parts {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            unique.insert(trimmed.to_owned());
        }
    }
    let mut output = unique.into_iter().collect::<Vec<_>>().join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

fn read_required(path: &Path) -> SkeinResult<String> {
    std::fs::read_to_string(path).map_err(|error| {
        SkeinError::unavailable(format!("cannot read {}: {error}", path.display()))
    })
}

fn read_existing(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn remove_if_exists(path: &Path) -> SkeinResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SkeinError::unavailable(format!(
            "cannot remove {}: {error}",
            path.display()
        ))),
    }
}

pub fn sha256_hex(bytes: &str) -> String {
    hex::encode(Sha256::digest(bytes.as_bytes()))
}

fn atomic_write_cert(path: &Path, contents: &str) -> SkeinResult<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, contents).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot write temporary certificate {}: {error}",
            temporary.display()
        ))
    })?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        SkeinError::unavailable(format!(
            "cannot atomically replace {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

fn atomic_write_private(path: &Path, contents: &[u8]) -> SkeinResult<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    write_private_file(&temporary, contents)?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        SkeinError::unavailable(format!(
            "cannot atomically replace {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::{ServerInitOptions, init_server};
    use crate::config::load_config;
    use skein_network::crypto::parse_certificates_pem;
    use skein_types::ServerRole;
    use std::net::SocketAddr;

    fn init_test_server(data_dir: &Path) -> ServerPaths {
        let coordination: SocketAddr = "127.0.0.1:17443".parse().unwrap();
        init_server(ServerInitOptions {
            data_dir: data_dir.to_path_buf(),
            config_path: Some(data_dir.join("server.json")),
            region: "cutover-test".to_owned(),
            role: ServerRole::SignalingOnly,
            coordination_listen: coordination,
            relay_listen: None,
            relay_advertise_url: None,
            admin_listen: None,
            metrics_listen: None,
            health_listen: None,
            server_names: vec!["localhost".to_owned()],
            network_id: None,
            network_name: "cutover-test".to_owned(),
            cidr: "10.90.0.0/24".to_owned(),
            mtu: 1380,
            interface_metric: 5300,
            cert_ttl_s: 3600,
            relay_ticket_ttl_s: 30,
            node_offline_timeout_s: 5,
            force: false,
        })
        .unwrap();
        ServerPaths::new(data_dir)
    }

    #[test]
    fn external_client_ca_bundle_keeps_active_ca_after_promotion() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("server-data");
        let paths = init_test_server(&data_dir);
        let old_ca = std::fs::read_to_string(&paths.ca_cert).unwrap();
        let external_ca = dir.path().join("external-node-ca.crt");
        std::fs::write(&external_ca, &old_ca).unwrap();
        let external = external_ca.display().to_string();
        let mut config = load_config(&paths.config, false).unwrap();
        config.coordination.tls.client_ca_file = Some(external.clone());

        begin_ca_cutover(&paths, 60).unwrap();
        let promoted = promote_ca_cutover(&paths, Some(&config)).unwrap();
        assert_eq!(promoted.phase, CaCutoverPhase::Promoted);
        let new_ca = std::fs::read_to_string(&paths.ca_cert).unwrap();
        assert_ne!(new_ca, old_ca);

        let coordination_bundle =
            server_client_ca_bundle(&paths, Some(&external), None, &new_ca).unwrap();
        assert_eq!(
            parse_certificates_pem(&coordination_bundle).unwrap().len(),
            2
        );
        assert!(coordination_bundle.contains(old_ca.trim()));
        assert!(coordination_bundle.contains(new_ca.trim()));

        let relay_bundle = relay_client_ca_bundle(&paths, &external, None).unwrap();
        assert_eq!(parse_certificates_pem(&relay_bundle).unwrap().len(), 2);
        assert!(relay_bundle.contains(old_ca.trim()));
        assert!(relay_bundle.contains(new_ca.trim()));
    }
}
