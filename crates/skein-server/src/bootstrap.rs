//! Server bootstrap: generate CA material, server/admin certificates, relay
//! ticket signing keys, a validated server config, and an initialized store.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Serialize;
use skein_network::crypto::{CertificateAuthority, RelayTicketSigner, write_private_file};
use skein_network::vip::VirtualIpPool;
use skein_types::{NetworkId, ServerRole, SkeinError, SkeinResult, network::NetworkConfig};

use crate::config::{
    CoordinationConfig, LimitsConfig, ObservabilityConfig, RelayConfig, RolloutConfig,
    ServerConfig, SharedStateConfig, TlsConfig, load_config, validate_server_config,
};
use crate::store::ServerStore;

#[derive(Debug, Clone)]
pub struct ServerPaths {
    pub data_dir: PathBuf,
    pub ca_cert: PathBuf,
    pub ca_key: PathBuf,
    pub ca_rollover_cert: PathBuf,
    pub ca_rollover_key: PathBuf,
    pub ca_previous_cert: PathBuf,
    pub ca_previous_key: PathBuf,
    pub admin_ca_cert: PathBuf,
    pub admin_ca_key: PathBuf,
    pub admin_ca_rollover_cert: PathBuf,
    pub admin_ca_rollover_key: PathBuf,
    pub admin_ca_previous_cert: PathBuf,
    pub admin_ca_previous_key: PathBuf,
    pub server_cert: PathBuf,
    pub server_key: PathBuf,
    pub admin_cert: PathBuf,
    pub admin_key: PathBuf,
    pub admin_server_cert: PathBuf,
    pub admin_server_key: PathBuf,
    pub ticket_key: PathBuf,
    pub ticket_pub: PathBuf,
    pub ticket_pub_previous: PathBuf,
    pub config: PathBuf,
    pub database: PathBuf,
    pub ca_cutover_state: PathBuf,
}

impl ServerPaths {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            ca_cert: data_dir.join("ca.crt"),
            ca_key: data_dir.join("ca.key"),
            ca_rollover_cert: data_dir.join("ca-rollover.crt"),
            ca_rollover_key: data_dir.join("ca-rollover.key"),
            ca_previous_cert: data_dir.join("ca-previous.crt"),
            ca_previous_key: data_dir.join("ca-previous.key"),
            admin_ca_cert: data_dir.join("admin-ca.crt"),
            admin_ca_key: data_dir.join("admin-ca.key"),
            admin_ca_rollover_cert: data_dir.join("admin-ca-rollover.crt"),
            admin_ca_rollover_key: data_dir.join("admin-ca-rollover.key"),
            admin_ca_previous_cert: data_dir.join("admin-ca-previous.crt"),
            admin_ca_previous_key: data_dir.join("admin-ca-previous.key"),
            server_cert: data_dir.join("server.crt"),
            server_key: data_dir.join("server.key"),
            admin_cert: data_dir.join("admin.crt"),
            admin_key: data_dir.join("admin.key"),
            admin_server_cert: data_dir.join("admin-server.crt"),
            admin_server_key: data_dir.join("admin-server.key"),
            ticket_key: data_dir.join("ticket.key"),
            ticket_pub: data_dir.join("ticket.pub"),
            ticket_pub_previous: data_dir.join("ticket.pub.prev"),
            config: data_dir.join("server.json"),
            database: data_dir.join("server.db"),
            ca_cutover_state: data_dir.join("ca-cutover.json"),
            data_dir,
        }
    }

    pub fn resolve(
        config: &ServerConfig,
        config_path: Option<&Path>,
        data_dir_override: Option<&Path>,
    ) -> SkeinResult<Self> {
        let data_dir = if let Some(override_dir) = data_dir_override {
            override_dir.to_path_buf()
        } else if let Some(configured) = &config.data_dir {
            PathBuf::from(configured)
        } else if let Some(path) = config_path
            && let Some(parent) = path.parent()
        {
            default_server_data_dir(parent)
        } else {
            let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            default_server_data_dir(&current)
        };
        let mut paths = Self::new(data_dir);
        if let Some(path) = config_path {
            paths.config = path.to_path_buf();
        }
        Ok(paths)
    }

    pub fn ensure_initialized(&self) -> SkeinResult<()> {
        for path in [
            &self.ca_cert,
            &self.ca_key,
            &self.admin_ca_cert,
            &self.admin_ca_key,
            &self.server_cert,
            &self.server_key,
            &self.admin_server_cert,
            &self.admin_server_key,
            &self.ticket_key,
            &self.ticket_pub,
        ] {
            if !path.is_file() {
                return Err(SkeinError::validation(format!(
                    "server is not initialized: missing {}. Run `skein-server init --data-dir {}` first",
                    path.display(),
                    self.data_dir.display()
                )));
            }
        }
        Ok(())
    }
}

fn default_server_data_dir(base: &Path) -> PathBuf {
    let preferred = base.join("skein-server-data");
    let legacy = base.join("vela-server-data");
    if !preferred.exists() && legacy.is_dir() {
        legacy
    } else {
        preferred
    }
}

#[derive(Debug, Clone)]
pub struct ServerInitOptions {
    pub data_dir: PathBuf,
    pub config_path: Option<PathBuf>,
    pub region: String,
    pub role: ServerRole,
    pub coordination_listen: SocketAddr,
    pub relay_listen: Option<SocketAddr>,
    pub relay_advertise_url: Option<String>,
    pub admin_listen: Option<SocketAddr>,
    pub metrics_listen: Option<SocketAddr>,
    pub health_listen: Option<SocketAddr>,
    pub server_names: Vec<String>,
    pub network_id: Option<NetworkId>,
    pub network_name: String,
    pub cidr: String,
    pub mtu: u16,
    pub interface_metric: u32,
    pub cert_ttl_s: u64,
    pub relay_ticket_ttl_s: u64,
    pub node_offline_timeout_s: u64,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerInitResult {
    pub data_dir: String,
    pub config_path: String,
    pub database_path: String,
    pub instance_id: String,
    pub ca_cert_file: String,
    pub server_cert_file: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub ticket_public_key_file: String,
    pub server_role: ServerRole,
    pub network: NetworkConfig,
    pub coordination_listen: String,
    pub relay_listen: Option<String>,
    pub relay_url: Option<String>,
    pub admin_listen: Option<String>,
    pub server_cert_sha256: String,
}

pub fn init_server(options: ServerInitOptions) -> SkeinResult<ServerInitResult> {
    init_server_with_coordination_url(options, None)
}

pub(crate) fn init_server_with_coordination_url(
    options: ServerInitOptions,
    coordination_advertise_url: Option<String>,
) -> SkeinResult<ServerInitResult> {
    let pool = VirtualIpPool::parse(&options.cidr)?;
    let mut paths = ServerPaths::new(&options.data_dir);
    if let Some(config_path) = &options.config_path {
        paths.config = config_path.clone();
    }
    std::fs::create_dir_all(&options.data_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create data directory {}: {error}",
            options.data_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&options.data_dir, std::fs::Permissions::from_mode(0o700));
    }
    if paths.ca_key.exists() && !options.force {
        return Err(SkeinError::conflict(format!(
            "{} already contains CA material; pass --force to re-initialize (this invalidates existing nodes)",
            options.data_dir.display()
        )));
    }

    let node_ca = CertificateAuthority::generate("Skein Node CA")?;
    let admin_ca = CertificateAuthority::generate("Skein Admin CA")?;
    let mut dns_names: Vec<String> = Vec::new();
    let mut ips: Vec<IpAddr> = vec![
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    for name in &options.server_names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        } else if !dns_names.iter().any(|existing| existing == trimmed) {
            dns_names.push(trimmed.to_owned());
        }
    }
    if dns_names.is_empty() {
        dns_names.push("localhost".to_owned());
        dns_names.push("skein.local".to_owned());
        dns_names.push("vela.local".to_owned());
    }
    for listen in [Some(options.coordination_listen), options.relay_listen]
        .into_iter()
        .flatten()
    {
        if !listen.ip().is_unspecified() && !ips.contains(&listen.ip()) {
            ips.push(listen.ip());
        }
    }
    let server_cert = node_ca.issue_server_certificate(&dns_names, &ips, 3650)?;
    let admin_server_cert = admin_ca.issue_server_certificate(&dns_names, &ips, 3650)?;
    let admin_cert = admin_ca.issue_client_certificate("skein-admin", 3650)?;
    let ticket_signer = RelayTicketSigner::generate()?;

    write_private_file(&paths.ca_key, node_ca.key_pem().as_bytes())?;
    write_cert_file(&paths.ca_cert, node_ca.cert_pem())?;
    write_private_file(&paths.admin_ca_key, admin_ca.key_pem().as_bytes())?;
    write_cert_file(&paths.admin_ca_cert, admin_ca.cert_pem())?;
    write_private_file(
        &paths.server_key,
        server_cert
            .key_pem
            .as_deref()
            .ok_or_else(|| SkeinError::internal("server certificate has no private key"))?
            .as_bytes(),
    )?;
    write_cert_file(&paths.server_cert, &server_cert.cert_pem)?;
    write_private_file(
        &paths.admin_key,
        admin_cert
            .key_pem
            .as_deref()
            .ok_or_else(|| SkeinError::internal("admin certificate has no private key"))?
            .as_bytes(),
    )?;
    write_cert_file(&paths.admin_cert, &admin_cert.cert_pem)?;
    write_private_file(
        &paths.admin_server_key,
        admin_server_cert
            .key_pem
            .as_deref()
            .ok_or_else(|| SkeinError::internal("admin server certificate has no private key"))?
            .as_bytes(),
    )?;
    write_cert_file(&paths.admin_server_cert, &admin_server_cert.cert_pem)?;
    write_private_file(&paths.ticket_key, ticket_signer.key_pem().as_bytes())?;
    write_private_file(
        &paths.ticket_pub,
        format!("skein-ed25519:{}\n", ticket_signer.public_key_hex()).as_bytes(),
    )?;

    let network_id = options.network_id.unwrap_or_default();
    let network = NetworkConfig {
        network_id,
        name: options.network_name.clone(),
        cidr: pool.cidr(),
        mtu: options.mtu,
        interface_metric: options.interface_metric,
    };
    let relay = match options.role {
        ServerRole::SignalingOnly => None,
        ServerRole::SignalingAndRelay => {
            let relay_listen = options.relay_listen.ok_or_else(|| {
                SkeinError::validation("relay listen address is required for signaling_and_relay")
            })?;
            let advertise_url = options
                .relay_advertise_url
                .clone()
                .unwrap_or_else(|| format!("quic://127.0.0.1:{}", relay_listen.port()));
            Some(RelayConfig {
                listen: relay_listen.to_string(),
                advertise_url,
                relay_id: format!("relay-{}", options.region),
                max_sessions: 10_000,
                tls: TlsConfig {
                    cert_file: paths.server_cert.display().to_string(),
                    key_file: paths.server_key.display().to_string(),
                    client_ca_file: Some(paths.ca_cert.display().to_string()),
                    client_ca_previous_file: None,
                },
                ticket_public_key_file: Some(paths.ticket_pub.display().to_string()),
                ticket_public_key_previous_file: None,
                region: Some(options.region.clone()),
                weight: 100,
                priority: 100,
            })
        }
    };
    let instance_id = format!(
        "{}-{}",
        options.region,
        skein_network::crypto::random_hex(4)
    );
    let config = ServerConfig {
        region: options.region.clone(),
        role: options.role,
        coordination: CoordinationConfig {
            listen: options.coordination_listen.to_string(),
            tls: TlsConfig {
                cert_file: paths.server_cert.display().to_string(),
                key_file: paths.server_key.display().to_string(),
                client_ca_file: Some(paths.ca_cert.display().to_string()),
                client_ca_previous_file: None,
            },
        },
        relay,
        relays: Vec::new(),
        data_dir: Some(options.data_dir.display().to_string()),
        network: network.clone(),
        limits: LimitsConfig::default(),
        observability: ObservabilityConfig {
            metrics_listen: options.metrics_listen.map(|addr| addr.to_string()),
            health_listen: options.health_listen.map(|addr| addr.to_string()),
            ..ObservabilityConfig::default()
        },
        rollout: RolloutConfig {
            admin_listen: options.admin_listen.map(|addr| addr.to_string()),
            cert_ttl_s: options.cert_ttl_s,
            relay_ticket_ttl_s: options.relay_ticket_ttl_s,
            node_offline_timeout_s: options.node_offline_timeout_s,
            instance_id: Some(instance_id.clone()),
            advertise_coordination_url: coordination_advertise_url,
            ..RolloutConfig::default()
        },
        shared_state: SharedStateConfig::default(),
    };
    validate_server_config(&config, true)?;
    let config_json = serde_json::to_string_pretty(&config)
        .map_err(|error| SkeinError::internal(format!("serialize server config: {error}")))?;
    write_private_file(&paths.config, format!("{config_json}\n").as_bytes())?;
    // Touch the SQLite store to validate migrations and permissions early.
    drop(ServerStore::open(&paths.database)?);

    Ok(ServerInitResult {
        data_dir: paths.data_dir.display().to_string(),
        config_path: paths.config.display().to_string(),
        database_path: paths.database.display().to_string(),
        instance_id,
        ca_cert_file: paths.ca_cert.display().to_string(),
        server_cert_file: paths.server_cert.display().to_string(),
        admin_cert_file: paths.admin_cert.display().to_string(),
        admin_key_file: paths.admin_key.display().to_string(),
        admin_ca_file: paths.admin_ca_cert.display().to_string(),
        ticket_public_key_file: paths.ticket_pub.display().to_string(),
        server_role: options.role,
        network,
        coordination_listen: options.coordination_listen.to_string(),
        relay_listen: options.relay_listen.map(|addr| addr.to_string()),
        relay_url: config
            .relay
            .as_ref()
            .map(|relay| relay.advertise_url.clone()),
        admin_listen: options.admin_listen.map(|addr| addr.to_string()),
        server_cert_sha256: sha256_hex(&server_cert.cert_pem),
    })
}

fn write_cert_file(path: &Path, contents: &str) -> SkeinResult<()> {
    std::fs::write(path, contents).map_err(|error| {
        SkeinError::unavailable(format!("cannot write {}: {error}", path.display()))
    })?;
    Ok(())
}

pub fn sha256_hex(bytes: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes.as_bytes()))
}

pub fn load_node_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    let cert = std::fs::read_to_string(&paths.ca_cert).map_err(|error| {
        SkeinError::unavailable(format!("cannot read {}: {error}", paths.ca_cert.display()))
    })?;
    let key = std::fs::read_to_string(&paths.ca_key).map_err(|error| {
        SkeinError::unavailable(format!("cannot read {}: {error}", paths.ca_key.display()))
    })?;
    CertificateAuthority::from_pem(&cert, &key)
}

pub fn load_relay_ticket_signer(paths: &ServerPaths) -> SkeinResult<RelayTicketSigner> {
    let key = std::fs::read_to_string(&paths.ticket_key).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read {}: {error}",
            paths.ticket_key.display()
        ))
    })?;
    RelayTicketSigner::from_pem(&key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertRotationKind {
    Server,
    AdminServer,
    Ticket,
    Ca,
}

#[derive(Debug, Clone)]
pub struct CertRotateOptions {
    pub config_path: PathBuf,
    pub data_dir_override: Option<PathBuf>,
    pub kind: CertRotationKind,
    pub server_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CertRotateResult {
    pub kind: CertRotationKind,
    pub data_dir: String,
    pub rotated: bool,
    pub replaced_files: Vec<String>,
    pub backup_dir: Option<String>,
    pub certificate_sha256: Option<String>,
    pub notes: Vec<String>,
}

/// Rotates one certificate family in place while keeping rollback copies.
///
/// * `server` / `admin-server`: re-issues the certificate with the existing
///   SANs (plus any supplied `--server-name`) and atomically replaces the
///   certificate/key pair. A following `reload` (or SIGHUP) hot-swaps TLS.
/// * `ticket`: generates a new Ed25519 relay ticket key, archives the previous
///   public key to `ticket.pub.prev`, and atomically replaces `ticket.key` /
///   `ticket.pub`. Relays trust both keys during the overlap window.
/// * `ca`: generates rollover Node/Admin CAs without replacing the active CA,
///   so operators can stage a dual-CA trust window before cutting over.
pub fn rotate_certificate(options: CertRotateOptions) -> SkeinResult<CertRotateResult> {
    let config = load_config(&options.config_path, false)?;
    let paths = ServerPaths::resolve(
        &config,
        Some(&options.config_path),
        options.data_dir_override.as_deref(),
    )?;
    paths.ensure_initialized()?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let backup_dir = paths
        .data_dir
        .join("backups")
        .join(format!("rotate-{stamp}"));
    std::fs::create_dir_all(&backup_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create backup directory {}: {error}",
            backup_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&backup_dir, std::fs::Permissions::from_mode(0o700));
    }

    match options.kind {
        CertRotationKind::Server => {
            let ca = crate::ca_cutover::load_signing_node_ca(&paths)?;
            let old_cert = std::fs::read_to_string(&paths.server_cert).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot read {}: {error}",
                    paths.server_cert.display()
                ))
            })?;
            let (mut dns_names, mut ips) =
                skein_network::crypto::certificate_sans_from_pem(&old_cert)?;
            merge_server_names(&mut dns_names, &mut ips, &options.server_names);
            let issued = ca.issue_server_certificate(&dns_names, &ips, 3650)?;
            let key_pem = issued
                .key_pem
                .as_deref()
                .ok_or_else(|| SkeinError::internal("issued server certificate has no key"))?;
            backup_file(&paths.server_cert, &backup_dir)?;
            backup_file(&paths.server_key, &backup_dir)?;
            atomic_write_cert(&paths.server_cert, &issued.cert_pem)?;
            atomic_write_private(&paths.server_key, key_pem.as_bytes())?;
            let sha = sha256_hex(&issued.cert_pem);
            Ok(CertRotateResult {
                kind: options.kind,
                data_dir: paths.data_dir.display().to_string(),
                rotated: true,
                replaced_files: vec![
                    paths.server_cert.display().to_string(),
                    paths.server_key.display().to_string(),
                ],
                backup_dir: Some(backup_dir.display().to_string()),
                certificate_sha256: Some(sha.clone()),
                notes: vec![
                    "Run `skein-server reload --config <config>` (or send SIGHUP) to load the new TLS certificate without dropping existing connections.".to_owned(),
                    format!("Previous certificate/key were copied to {}.", backup_dir.display()),
                ],
            })
        }
        CertRotationKind::AdminServer => {
            let ca = crate::ca_cutover::load_signing_admin_ca(&paths)?;
            let old_cert = std::fs::read_to_string(&paths.admin_server_cert).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot read {}: {error}",
                    paths.admin_server_cert.display()
                ))
            })?;
            let (mut dns_names, mut ips) =
                skein_network::crypto::certificate_sans_from_pem(&old_cert)?;
            merge_server_names(&mut dns_names, &mut ips, &options.server_names);
            let issued = ca.issue_server_certificate(&dns_names, &ips, 3650)?;
            let key_pem = issued
                .key_pem
                .as_deref()
                .ok_or_else(|| SkeinError::internal("issued admin certificate has no key"))?;
            backup_file(&paths.admin_server_cert, &backup_dir)?;
            backup_file(&paths.admin_server_key, &backup_dir)?;
            atomic_write_cert(&paths.admin_server_cert, &issued.cert_pem)?;
            atomic_write_private(&paths.admin_server_key, key_pem.as_bytes())?;
            let sha = sha256_hex(&issued.cert_pem);
            Ok(CertRotateResult {
                kind: options.kind,
                data_dir: paths.data_dir.display().to_string(),
                rotated: true,
                replaced_files: vec![
                    paths.admin_server_cert.display().to_string(),
                    paths.admin_server_key.display().to_string(),
                ],
                backup_dir: Some(backup_dir.display().to_string()),
                certificate_sha256: Some(sha),
                notes: vec![
                    "Restart the admin listener (or roll the instance) so the mTLS admin endpoint presents the renewed certificate.".to_owned(),
                    format!("Previous admin certificate/key were copied to {}.", backup_dir.display()),
                ],
            })
        }
        CertRotationKind::Ticket => {
            let signer = RelayTicketSigner::generate()?;
            let old_public = std::fs::read_to_string(&paths.ticket_pub).ok();
            backup_file(&paths.ticket_key, &backup_dir)?;
            backup_file(&paths.ticket_pub, &backup_dir)?;
            if let Some(old_public) = old_public {
                atomic_write_private(&paths.ticket_pub_previous, old_public.as_bytes())?;
            }
            atomic_write_private(&paths.ticket_key, signer.key_pem().as_bytes())?;
            atomic_write_private(
                &paths.ticket_pub,
                format!("skein-ed25519:{}\n", signer.public_key_hex()).as_bytes(),
            )?;
            Ok(CertRotateResult {
                kind: options.kind,
                data_dir: paths.data_dir.display().to_string(),
                rotated: true,
                replaced_files: vec![
                    paths.ticket_key.display().to_string(),
                    paths.ticket_pub.display().to_string(),
                    paths.ticket_pub_previous.display().to_string(),
                ],
                backup_dir: Some(backup_dir.display().to_string()),
                certificate_sha256: None,
                notes: vec![
                    "The previous public key was written to ticket.pub.prev; relays accept both current and previous keys during the overlap window.".to_owned(),
                    "Run `skein-server reload --config <config>` on coordination and relays. New tickets are signed immediately; in-flight tickets remain valid until their short TTL expires.".to_owned(),
                ],
            })
        }
        CertRotationKind::Ca => {
            let node_ca = CertificateAuthority::generate("Skein Node CA (rollover)")?;
            let admin_ca = CertificateAuthority::generate("Skein Admin CA (rollover)")?;
            let rollover_node_cert = paths.ca_rollover_cert.clone();
            let rollover_node_key = paths.ca_rollover_key.clone();
            let rollover_admin_cert = paths.admin_ca_rollover_cert.clone();
            let rollover_admin_key = paths.admin_ca_rollover_key.clone();
            atomic_write_cert(&rollover_node_cert, node_ca.cert_pem())?;
            atomic_write_private(&rollover_node_key, node_ca.key_pem().as_bytes())?;
            atomic_write_cert(&rollover_admin_cert, admin_ca.cert_pem())?;
            atomic_write_private(&rollover_admin_key, admin_ca.key_pem().as_bytes())?;
            Ok(CertRotateResult {
                kind: options.kind,
                data_dir: paths.data_dir.display().to_string(),
                rotated: false,
                replaced_files: vec![
                    rollover_node_cert.display().to_string(),
                    rollover_node_key.display().to_string(),
                    rollover_admin_cert.display().to_string(),
                    rollover_admin_key.display().to_string(),
                ],
                backup_dir: None,
                certificate_sha256: Some(sha256_hex(node_ca.cert_pem())),
                notes: vec![
                    "Rollover CAs were generated without replacing the active trust anchors.".to_owned(),
                    "Configure `coordination.tls.client_ca_previous_file` / `relay.tls.client_ca_previous_file` with the old CA, issue server certificates from the rollover CA, then renew nodes in a controlled window before switching ca.crt and removing the previous CA.".to_owned(),
                ],
            })
        }
    }
}

fn merge_server_names(dns_names: &mut Vec<String>, ips: &mut Vec<IpAddr>, additions: &[String]) {
    for name in additions {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        } else if !dns_names.iter().any(|existing| existing == trimmed) {
            dns_names.push(trimmed.to_owned());
        }
    }
    if dns_names.is_empty() && ips.is_empty() {
        dns_names.push("localhost".to_owned());
        ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
}

pub(crate) fn load_admin_ca(paths: &ServerPaths) -> SkeinResult<CertificateAuthority> {
    let cert = std::fs::read_to_string(&paths.admin_ca_cert).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read {}: {error}",
            paths.admin_ca_cert.display()
        ))
    })?;
    let key = std::fs::read_to_string(&paths.admin_ca_key).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read {}: {error}",
            paths.admin_ca_key.display()
        ))
    })?;
    CertificateAuthority::from_pem(&cert, &key)
}

fn backup_file(path: &Path, backup_dir: &Path) -> SkeinResult<()> {
    if !path.is_file() {
        return Ok(());
    }
    let name = path
        .file_name()
        .ok_or_else(|| SkeinError::internal("cannot determine backup file name"))?;
    let target = backup_dir.join(name);
    std::fs::copy(path, &target).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot back up {} to {}: {error}",
            path.display(),
            target.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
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
    use super::{ServerInitOptions, default_server_data_dir, init_server};
    use skein_types::ServerRole;

    #[test]
    fn reuses_legacy_server_data_dir_when_new_dir_absent() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("vela-server-data");
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(default_server_data_dir(dir.path()), legacy);

        let preferred = dir.path().join("skein-server-data");
        std::fs::create_dir_all(&preferred).unwrap();
        assert_eq!(default_server_data_dir(dir.path()), preferred);
    }

    #[test]
    fn default_server_certificates_include_current_and_legacy_local_sans() {
        let dir = tempfile::tempdir().unwrap();
        let result = init_server(ServerInitOptions {
            data_dir: dir.path().join("server-data"),
            config_path: None,
            region: "test".to_owned(),
            role: ServerRole::SignalingOnly,
            coordination_listen: "127.0.0.1:19001".parse().unwrap(),
            relay_listen: None,
            relay_advertise_url: None,
            admin_listen: Some("127.0.0.1:19002".parse().unwrap()),
            metrics_listen: None,
            health_listen: None,
            server_names: Vec::new(),
            network_id: None,
            network_name: "test-net".to_owned(),
            cidr: "10.98.0.0/24".to_owned(),
            mtu: 1380,
            interface_metric: 5300,
            cert_ttl_s: 3600,
            relay_ticket_ttl_s: 30,
            node_offline_timeout_s: 5,
            force: false,
        })
        .unwrap();

        for path in [
            std::path::PathBuf::from(&result.server_cert_file),
            std::path::Path::new(&result.data_dir).join("admin-server.crt"),
        ] {
            let pem = std::fs::read_to_string(&path).unwrap();
            let (dns_names, _) = skein_network::crypto::certificate_sans_from_pem(&pem).unwrap();
            assert!(
                dns_names.contains(&"skein.local".to_owned()),
                "{} is missing skein.local: {dns_names:?}",
                path.display()
            );
            assert!(
                dns_names.contains(&"vela.local".to_owned()),
                "{} is missing vela.local: {dns_names:?}",
                path.display()
            );
        }
    }
}
