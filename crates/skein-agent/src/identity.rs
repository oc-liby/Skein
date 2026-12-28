//! Durable local node identity, enrollment material, and atomic file writes.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use skein_network::crypto::{NodeIdentity, write_private_file};
use skein_types::{NetworkConfig, NetworkId, NodeId, ServerRole, SkeinError, SkeinResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrolledState {
    pub node_id: NodeId,
    pub network_id: NetworkId,
    pub tenant_id: String,
    pub node_name: String,
    pub virtual_ip: String,
    pub network: NetworkConfig,
    pub server_role: ServerRole,
    pub cert_not_after: DateTime<Utc>,
    pub coordination_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
}

pub struct NodeMaterial {
    pub identity: NodeIdentity,
    pub node_cert_pem: String,
    pub ca_cert_pem: String,
    pub enrolled: EnrolledState,
}

#[derive(Debug, Clone)]
pub struct NodeFiles {
    pub data_dir: PathBuf,
    pub key: PathBuf,
    pub cert: PathBuf,
    pub ca: PathBuf,
    pub enrolled: PathBuf,
    pub lock: PathBuf,
}

impl NodeFiles {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            key: data_dir.join("node.key"),
            cert: data_dir.join("node.crt"),
            ca: data_dir.join("ca.crt"),
            enrolled: data_dir.join("enrolled.json"),
            lock: data_dir.join("node.lock"),
            data_dir,
        }
    }

    pub fn is_enrolled(&self) -> bool {
        self.key.is_file() && self.cert.is_file() && self.ca.is_file() && self.enrolled.is_file()
    }
}

pub fn atomic_write_private(path: &Path, contents: &[u8]) -> SkeinResult<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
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

pub fn load_identity(files: &NodeFiles) -> SkeinResult<NodeIdentity> {
    let pem = std::fs::read_to_string(&files.key).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read node identity {}: {error}",
            files.key.display()
        ))
    })?;
    NodeIdentity::from_key_pem(&pem)
}

pub fn load_or_generate_identity(files: &NodeFiles) -> SkeinResult<NodeIdentity> {
    if files.key.is_file() {
        return load_identity(files);
    }
    std::fs::create_dir_all(&files.data_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create node data directory {}: {error}",
            files.data_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&files.data_dir, std::fs::Permissions::from_mode(0o700));
    }
    let identity = NodeIdentity::generate()?;
    atomic_write_private(&files.key, identity.key_pem().as_bytes())?;
    Ok(identity)
}

pub fn load_material(files: &NodeFiles) -> SkeinResult<NodeMaterial> {
    let identity = load_identity(files)?;
    let node_cert_pem = std::fs::read_to_string(&files.cert).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read node certificate {}: {error}",
            files.cert.display()
        ))
    })?;
    let ca_cert_pem = std::fs::read_to_string(&files.ca).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read server CA {}: {error}",
            files.ca.display()
        ))
    })?;
    let raw = std::fs::read_to_string(&files.enrolled).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read enrollment state {}: {error}",
            files.enrolled.display()
        ))
    })?;
    let enrolled: EnrolledState = serde_json::from_str(&raw).map_err(|error| {
        SkeinError::validation(format!(
            "invalid enrollment state {}: {error}",
            files.enrolled.display()
        ))
    })?;
    if enrolled.node_id != *identity.node_id() {
        return Err(SkeinError::new(
            skein_types::ErrorCode::AuthFailed,
            "enrollment state does not match the local node key",
        ));
    }
    Ok(NodeMaterial {
        identity,
        node_cert_pem,
        ca_cert_pem,
        enrolled,
    })
}

pub fn save_enrollment(
    files: &NodeFiles,
    identity: &NodeIdentity,
    node_cert_pem: &str,
    ca_cert_pem: &str,
    enrolled: &EnrolledState,
) -> SkeinResult<()> {
    std::fs::create_dir_all(&files.data_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create node data directory {}: {error}",
            files.data_dir.display()
        ))
    })?;
    atomic_write_private(&files.key, identity.key_pem().as_bytes())?;
    atomic_write_private(&files.cert, node_cert_pem.as_bytes())?;
    atomic_write_private(&files.ca, ca_cert_pem.as_bytes())?;
    let encoded = serde_json::to_string_pretty(enrolled)
        .map_err(|error| SkeinError::internal(format!("serialize enrollment state: {error}")))?;
    atomic_write_private(&files.enrolled, format!("{encoded}\n").as_bytes())
}

pub fn save_renewed_certificate(
    files: &NodeFiles,
    node_cert_pem: &str,
    ca_cert_pem: &str,
    cert_not_after: DateTime<Utc>,
) -> SkeinResult<()> {
    atomic_write_private(&files.cert, node_cert_pem.as_bytes())?;
    atomic_write_private(&files.ca, ca_cert_pem.as_bytes())?;
    let mut enrolled = load_enrolled(files)?;
    enrolled.cert_not_after = cert_not_after;
    let encoded = serde_json::to_string_pretty(&enrolled)
        .map_err(|error| SkeinError::internal(format!("serialize enrollment state: {error}")))?;
    atomic_write_private(&files.enrolled, format!("{encoded}\n").as_bytes())
}

pub fn load_enrolled(files: &NodeFiles) -> SkeinResult<EnrolledState> {
    let raw = std::fs::read_to_string(&files.enrolled).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read enrollment state {}: {error}",
            files.enrolled.display()
        ))
    })?;
    serde_json::from_str(&raw).map_err(|error| {
        SkeinError::validation(format!(
            "invalid enrollment state {}: {error}",
            files.enrolled.display()
        ))
    })
}

pub fn is_certificate_expired(enrolled: &EnrolledState, now: DateTime<Utc>) -> bool {
    enrolled.cert_not_after <= now
}
