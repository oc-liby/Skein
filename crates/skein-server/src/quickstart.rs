//! Zero-argument server quickstart: pick a writable platform data directory,
//! generate optimal default config/keys on first run, reuse existing state on
//! later runs, and optionally detach the server in the background.

use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use skein_network::crypto::certificate_sans_from_pem;
use skein_types::{NetworkId, ServerRole, SkeinError, SkeinResult};

use crate::bootstrap::{
    ServerInitOptions, ServerPaths, init_server_with_coordination_url, load_node_ca,
    load_relay_ticket_signer, sha256_hex,
};
use crate::config::{ServerConfig, load_config};
use crate::store::ServerStore;

pub const QUICKSTART_DEFAULT_COORDINATION_PORT: u16 = 7443;
pub const QUICKSTART_DEFAULT_RELAY_PORT: u16 = 7444;
pub const QUICKSTART_DEFAULT_ADMIN_PORT: u16 = 7445;
pub const QUICKSTART_DEFAULT_HEALTH_PORT: u16 = 8080;
pub const QUICKSTART_DEFAULT_METRICS_PORT: u16 = 9100;

const SERVER_MATERIAL_FILES: &[&str] = &[
    "server.json",
    "server.db",
    "ca.crt",
    "ca.key",
    "server.crt",
    "server.key",
    "admin-ca.crt",
    "admin-ca.key",
    "admin-server.crt",
    "admin-server.key",
    "ticket.key",
    "ticket.pub",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickstartPlatform {
    Linux,
    Windows,
    MacOs,
}

impl QuickstartPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickstartHost {
    pub hostname: Option<String>,
    pub lan_ipv4: Vec<String>,
}

impl QuickstartHost {
    pub fn detect() -> Self {
        Self {
            hostname: detect_hostname(),
            lan_ipv4: detect_lan_ipv4(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuickstartOptions {
    pub data_dir: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub public_host: Option<String>,
    pub listen: Option<SocketAddr>,
    pub relay_listen: Option<SocketAddr>,
    pub port: Option<u16>,
    pub relay_port: Option<u16>,
    pub admin_listen: Option<SocketAddr>,
    pub health_listen: Option<SocketAddr>,
    pub metrics_listen: Option<SocketAddr>,
    pub region: String,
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

impl Default for QuickstartOptions {
    fn default() -> Self {
        Self {
            data_dir: None,
            config_path: None,
            public_host: None,
            listen: None,
            relay_listen: None,
            port: None,
            relay_port: None,
            admin_listen: None,
            health_listen: None,
            metrics_listen: None,
            region: "local".to_owned(),
            server_names: Vec::new(),
            network_id: None,
            network_name: "default".to_owned(),
            cidr: "10.88.0.0/24".to_owned(),
            mtu: 1380,
            interface_metric: 5300,
            cert_ttl_s: 86_400,
            relay_ticket_ttl_s: 60,
            node_offline_timeout_s: 30,
            force: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QuickstartReport {
    pub initialized: bool,
    pub already_initialized: bool,
    pub data_dir: String,
    pub config_path: String,
    pub database_path: String,
    pub instance_id: String,
    pub role: ServerRole,
    pub region: String,
    pub coordination_listen: String,
    pub coordination_url: String,
    pub relay_listen: Option<String>,
    pub relay_url: Option<String>,
    pub admin_listen: Option<String>,
    pub health_listen: Option<String>,
    pub metrics_listen: Option<String>,
    pub ca_cert_file: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub server_cert_sha256: String,
    pub network_id: String,
    pub network_name: String,
    pub dns_names: Vec<String>,
    pub ip_addresses: Vec<String>,
    pub hostname: Option<String>,
    pub lan_ipv4: Vec<String>,
    pub background: bool,
    pub pid: Option<u32>,
    pub log_file: Option<String>,
    pub ready: Option<bool>,
    pub next_steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundLaunch {
    pub pid: u32,
    pub log_file: String,
    pub ready: bool,
}

struct ReportContext<'a> {
    config: &'a ServerConfig,
    config_path: &'a Path,
    data_dir_override: Option<&'a Path>,
    initialized: bool,
    already_initialized: bool,
    hostname: Option<&'a str>,
    lan_ipv4: &'a [String],
}

/// Pick the platform default directory, trying the system location first and
/// falling back to the per-user location when writing there is denied.
pub fn default_quickstart_data_dir() -> SkeinResult<PathBuf> {
    let platform = QuickstartPlatform::current();
    let home = env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| env_path(if cfg!(windows) { "HOME" } else { "USERPROFILE" }));
    let program_data = env_path("ProgramData");
    let local_app_data = env_path("LOCALAPPDATA");
    let candidates = candidate_quickstart_dirs(
        platform,
        home.as_deref(),
        program_data.as_deref(),
        local_app_data.as_deref(),
    );
    select_writable_candidate(&candidates, directory_writable)
}

pub fn prepare_quickstart(options: QuickstartOptions) -> SkeinResult<QuickstartReport> {
    let host = QuickstartHost::detect();
    prepare_quickstart_with_host(&options, &host)
}

pub fn prepare_quickstart_with_host(
    options: &QuickstartOptions,
    host: &QuickstartHost,
) -> SkeinResult<QuickstartReport> {
    let hostname = host.hostname.as_deref().and_then(sanitize_hostname);
    let lan_ipv4 = normalize_lan_ipv4(&host.lan_ipv4);
    let data_dir = match &options.data_dir {
        Some(path) => absolutize(path)?,
        None => default_quickstart_data_dir()?,
    };
    let config_path = match &options.config_path {
        Some(path) => absolutize(path)?,
        None => data_dir.join("server.json"),
    };

    if !options.force
        && let Some(report) =
            inspect_existing_quickstart(&data_dir, &config_path, hostname.as_deref(), &lan_ipv4)?
    {
        return Ok(report);
    }

    let public_host = normalized_public_host(options.public_host.as_deref())?;
    let coordination_listen = options.listen.unwrap_or_else(|| {
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            options.port.unwrap_or(QUICKSTART_DEFAULT_COORDINATION_PORT),
        )
    });
    let relay_listen = options.relay_listen.unwrap_or_else(|| {
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            options.relay_port.unwrap_or(QUICKSTART_DEFAULT_RELAY_PORT),
        )
    });
    let admin_listen = options
        .admin_listen
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], QUICKSTART_DEFAULT_ADMIN_PORT)));
    let health_listen = options
        .health_listen
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], QUICKSTART_DEFAULT_HEALTH_PORT)));
    let metrics_listen = options
        .metrics_listen
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], QUICKSTART_DEFAULT_METRICS_PORT)));

    let advertise_host = select_advertise_host(
        public_host.as_deref(),
        coordination_listen,
        relay_listen,
        &lan_ipv4,
    );
    let coordination_url = quic_url(&advertise_host, coordination_listen.port());
    let relay_url = quic_url(&advertise_host, relay_listen.port());
    let mut server_names =
        build_server_names(hostname.as_deref(), &lan_ipv4, public_host.as_deref());
    for extra in &options.server_names {
        push_unique_name(&mut server_names, extra);
    }

    let init_options = ServerInitOptions {
        data_dir: data_dir.clone(),
        config_path: Some(config_path.clone()),
        region: options.region.clone(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen,
        relay_listen: Some(relay_listen),
        relay_advertise_url: Some(relay_url),
        admin_listen: Some(admin_listen),
        metrics_listen: Some(metrics_listen),
        health_listen: Some(health_listen),
        server_names,
        network_id: options.network_id.clone(),
        network_name: options.network_name.clone(),
        cidr: options.cidr.clone(),
        mtu: options.mtu,
        interface_metric: options.interface_metric,
        cert_ttl_s: options.cert_ttl_s,
        relay_ticket_ttl_s: options.relay_ticket_ttl_s,
        node_offline_timeout_s: options.node_offline_timeout_s,
        force: options.force,
    };
    init_server_with_coordination_url(init_options, Some(coordination_url))?;

    let config = load_config(&config_path, false)?;
    report_from_config(ReportContext {
        config: &config,
        config_path: &config_path,
        data_dir_override: Some(&data_dir),
        initialized: true,
        already_initialized: false,
        hostname: hostname.as_deref(),
        lan_ipv4: &lan_ipv4,
    })
}

fn inspect_existing_quickstart(
    data_dir: &Path,
    config_path: &Path,
    hostname: Option<&str>,
    lan_ipv4: &[String],
) -> SkeinResult<Option<QuickstartReport>> {
    let config_exists = config_path.is_file();
    let material_exists = data_dir_has_server_material(data_dir);
    if !config_exists && !material_exists {
        return Ok(None);
    }
    if !config_exists {
        return Err(SkeinError::conflict(format!(
            "found existing Skein server data in {} but no {}; rerun with --force to rebuild (this invalidates existing nodes) or restore server.json",
            data_dir.display(),
            config_path.display()
        )));
    }

    let existing = (|| -> SkeinResult<QuickstartReport> {
        let config = load_config(config_path, true)?;
        let paths = if config.data_dir.is_some() {
            ServerPaths::resolve(&config, Some(config_path), None)?
        } else {
            ServerPaths::resolve(&config, Some(config_path), Some(data_dir))?
        };
        paths.ensure_initialized()?;
        load_node_ca(&paths)?;
        if config.relay.is_some() {
            load_relay_ticket_signer(&paths)?;
        }
        if paths.database.exists() {
            let _ = ServerStore::open(&paths.database)?;
        }
        report_from_config(ReportContext {
            config: &config,
            config_path,
            data_dir_override: None,
            initialized: false,
            already_initialized: true,
            hostname,
            lan_ipv4,
        })
    })();
    existing.map(Some).map_err(|error| {
        SkeinError::conflict(format!(
            "existing Skein server state in {} could not be reused: {}; rerun with --force to rebuild (this invalidates existing nodes)",
            data_dir.display(),
            error.message
        ))
    })
}

fn report_from_config(context: ReportContext<'_>) -> SkeinResult<QuickstartReport> {
    let paths = ServerPaths::resolve(
        context.config,
        Some(context.config_path),
        context.data_dir_override,
    )?;
    let server_cert_pem = std::fs::read_to_string(&paths.server_cert).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot read {}: {error}",
            paths.server_cert.display()
        ))
    })?;
    let (dns_names, ip_addresses) = certificate_sans_from_pem(&server_cert_pem)?;
    let ip_addresses: Vec<String> = ip_addresses.into_iter().map(|ip| ip.to_string()).collect();
    let coordination_url = context
        .config
        .rollout
        .advertise_coordination_url
        .clone()
        .unwrap_or_else(|| {
            fallback_quic_url(&context.config.coordination.listen, context.lan_ipv4)
        });
    let relay_listen = context
        .config
        .relay
        .as_ref()
        .map(|relay| relay.listen.clone());
    let relay_url = context
        .config
        .relay
        .as_ref()
        .map(|relay| relay.advertise_url.clone());
    let network_id = context.config.network.network_id.to_string();
    let next_steps = build_next_steps(
        &paths.config.display().to_string(),
        &network_id,
        &coordination_url,
        relay_url.as_deref(),
        &paths.ca_cert.display().to_string(),
    );
    Ok(QuickstartReport {
        initialized: context.initialized,
        already_initialized: context.already_initialized,
        data_dir: paths.data_dir.display().to_string(),
        config_path: paths.config.display().to_string(),
        database_path: paths.database.display().to_string(),
        instance_id: context
            .config
            .rollout
            .instance_id
            .clone()
            .unwrap_or_default(),
        role: context.config.role,
        region: context.config.region.clone(),
        coordination_listen: context.config.coordination.listen.clone(),
        coordination_url,
        relay_listen,
        relay_url,
        admin_listen: context.config.rollout.admin_listen.clone(),
        health_listen: context.config.observability.health_listen.clone(),
        metrics_listen: context.config.observability.metrics_listen.clone(),
        ca_cert_file: paths.ca_cert.display().to_string(),
        admin_cert_file: paths.admin_cert.display().to_string(),
        admin_key_file: paths.admin_key.display().to_string(),
        admin_ca_file: paths.admin_ca_cert.display().to_string(),
        server_cert_sha256: sha256_hex(&server_cert_pem),
        network_id,
        network_name: context.config.network.name.clone(),
        dns_names,
        ip_addresses,
        hostname: context.hostname.map(str::to_owned),
        lan_ipv4: context.lan_ipv4.to_vec(),
        background: false,
        pid: None,
        log_file: None,
        ready: None,
        next_steps,
    })
}

fn candidate_quickstart_dirs(
    platform: QuickstartPlatform,
    home: Option<&Path>,
    program_data: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    match platform {
        QuickstartPlatform::Linux => {
            candidates.push(PathBuf::from("/var/lib/skein-server"));
            if let Some(home) = home {
                candidates.push(home.join(".local").join("share").join("skein-server"));
            }
        }
        QuickstartPlatform::Windows => {
            if let Some(program_data) = program_data {
                candidates.push(program_data.join("SkeinServer"));
            }
            if let Some(local_app_data) = local_app_data {
                candidates.push(local_app_data.join("Skein").join("SkeinServer"));
            } else if let Some(home) = home {
                candidates.push(
                    home.join("AppData")
                        .join("Local")
                        .join("Skein")
                        .join("SkeinServer"),
                );
            }
        }
        QuickstartPlatform::MacOs => {
            if let Some(home) = home {
                candidates.push(
                    home.join("Library")
                        .join("Application Support")
                        .join("SkeinServer"),
                );
            }
        }
    }
    candidates
}

fn select_writable_candidate(
    candidates: &[PathBuf],
    mut writable: impl FnMut(&Path) -> bool,
) -> SkeinResult<PathBuf> {
    for candidate in candidates {
        if writable(candidate) {
            return Ok(candidate.clone());
        }
    }
    Err(SkeinError::unavailable(
        "cannot find a writable data directory; pass --data-dir <dir>",
    ))
}

fn directory_writable(path: &Path) -> bool {
    if path.exists() {
        if !path.is_dir() {
            return false;
        }
    } else if std::fs::create_dir_all(path).is_err() {
        return false;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let probe = path.join(format!(".skein-write-test-{}-{nanos}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn absolutize(path: &Path) -> SkeinResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        let current = std::env::current_dir().map_err(|error| {
            SkeinError::unavailable(format!("cannot resolve current directory: {error}"))
        })?;
        Ok(current.join(path))
    }
}

fn data_dir_has_server_material(data_dir: &Path) -> bool {
    SERVER_MATERIAL_FILES
        .iter()
        .any(|name| data_dir.join(name).exists())
}

fn detect_hostname() -> Option<String> {
    #[cfg(windows)]
    if let Some(name) = env_path("COMPUTERNAME")
        .and_then(|path| path.to_str().map(str::to_owned))
        .and_then(|name| sanitize_hostname(&name))
    {
        return Some(name);
    }
    #[cfg(unix)]
    if let Some(name) = unix_hostname() {
        return Some(name);
    }
    env_path("HOSTNAME")
        .and_then(|path| path.to_str().map(str::to_owned))
        .and_then(|name| sanitize_hostname(&name))
}

#[cfg(unix)]
fn unix_hostname() -> Option<String> {
    let mut buffer = [0_u8; 256];
    // SAFETY: gethostname writes at most buffer.len() bytes into the provided buffer.
    let result =
        unsafe { libc::gethostname(buffer.as_mut_ptr().cast::<libc::c_char>(), buffer.len()) };
    if result != 0 {
        return None;
    }
    buffer[buffer.len() - 1] = 0;
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    sanitize_hostname(&String::from_utf8_lossy(&buffer[..end]))
}

fn sanitize_hostname(raw: &str) -> Option<String> {
    let name = raw.trim().trim_end_matches('.');
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return None;
    }
    if name.bytes().any(|byte| {
        byte.is_ascii_whitespace()
            || byte.is_ascii_control()
            || !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    }) {
        return None;
    }
    Some(name.to_owned())
}

pub fn detect_lan_ipv4() -> Vec<String> {
    let interfaces = if_addrs::get_if_addrs()
        .map(|interfaces| {
            interfaces
                .into_iter()
                .filter_map(|interface| match interface.addr.ip() {
                    IpAddr::V4(ipv4) => Some((interface.name, ipv4)),
                    IpAddr::V6(_) => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ordered_lan_ipv4(interfaces)
}

fn normalize_lan_ipv4(values: &[String]) -> Vec<String> {
    let addresses = values
        .iter()
        .filter_map(|value| value.trim().parse::<Ipv4Addr>().ok())
        .collect::<Vec<_>>();
    filter_lan_ipv4(addresses)
}

fn filter_lan_ipv4(ips: impl IntoIterator<Item = Ipv4Addr>) -> Vec<String> {
    ordered_lan_ipv4(ips.into_iter().map(|ip| (String::new(), ip)))
}

fn ordered_lan_ipv4(entries: impl IntoIterator<Item = (String, Ipv4Addr)>) -> Vec<String> {
    let mut physical_private = Vec::new();
    let mut physical_other = Vec::new();
    let mut virtual_private = Vec::new();
    let mut virtual_other = Vec::new();
    for (name, ip) in entries {
        if ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
        {
            continue;
        }
        let text = ip.to_string();
        let bucket = match (looks_like_virtual_interface(&name), ip.is_private()) {
            (false, true) => &mut physical_private,
            (false, false) => &mut physical_other,
            (true, true) => &mut virtual_private,
            (true, false) => &mut virtual_other,
        };
        if !bucket.contains(&text) {
            bucket.push(text);
        }
    }
    physical_private.extend(physical_other);
    physical_private.extend(virtual_private);
    physical_private.extend(virtual_other);
    physical_private
}

fn looks_like_virtual_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const VIRTUAL_MARKERS: &[&str] = &[
        "vethernet",
        "wsl",
        "hyper-v",
        "vmware",
        "virtualbox",
        "vbox",
        "docker",
        "podman",
        "veth",
        "virbr",
        "br-",
        "tailscale",
        "zerotier",
        "loopback",
        "dummy",
        "utun",
    ];
    VIRTUAL_MARKERS.iter().any(|marker| lower.contains(marker))
        || lower.starts_with("tun")
        || lower.starts_with("tap")
}

fn normalized_public_host(raw: Option<&str>) -> SkeinResult<Option<String>> {
    let Some(host) = raw.map(str::trim).filter(|host| !host.is_empty()) else {
        return Ok(None);
    };
    let host = trim_brackets(host);
    if host.is_empty()
        || host
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/')
    {
        return Err(SkeinError::validation(
            "public_host must be a hostname or IP address without scheme or path",
        ));
    }
    Ok(Some(host.to_owned()))
}

fn trim_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

fn select_advertise_host(
    public_host: Option<&str>,
    coordination_listen: SocketAddr,
    relay_listen: SocketAddr,
    lan_ipv4: &[String],
) -> String {
    if let Some(host) = public_host {
        return host.to_owned();
    }
    for listen in [coordination_listen, relay_listen] {
        if !listen.ip().is_unspecified() {
            return listen.ip().to_string();
        }
    }
    lan_ipv4
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

fn quic_url(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("quic://[{host}]:{port}")
    } else {
        format!("quic://{host}:{port}")
    }
}

fn fallback_quic_url(listen: &str, lan_ipv4: &[String]) -> String {
    match listen.parse::<SocketAddr>() {
        Ok(addr) => {
            let host = if addr.ip().is_unspecified() {
                lan_ipv4
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "127.0.0.1".to_owned())
            } else {
                addr.ip().to_string()
            };
            quic_url(&host, addr.port())
        }
        Err(_) => "quic://127.0.0.1:7443".to_owned(),
    }
}

fn push_unique_name(names: &mut Vec<String>, name: &str) {
    let trimmed = name.trim();
    if !trimmed.is_empty() && !names.iter().any(|existing| existing == trimmed) {
        names.push(trimmed.to_owned());
    }
}

fn build_server_names(
    hostname: Option<&str>,
    lan_ipv4: &[String],
    public_host: Option<&str>,
) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(hostname) = hostname {
        push_unique_name(&mut names, hostname);
    }
    push_unique_name(&mut names, "localhost");
    for ip in lan_ipv4 {
        push_unique_name(&mut names, ip);
    }
    push_unique_name(&mut names, "skein.local");
    push_unique_name(&mut names, "vela.local");
    if let Some(host) = public_host {
        push_unique_name(&mut names, host);
    }
    names
}

fn build_next_steps(
    config_path: &str,
    network_id: &str,
    coordination_url: &str,
    relay_url: Option<&str>,
    ca_cert_file: &str,
) -> Vec<String> {
    let mut steps = vec![format!(
        "Create an enrollment token: skein-server --json token create --config \"{config_path}\" --ttl-seconds 600"
    )];
    match relay_url {
        Some(relay_url) => steps.push(format!(
            "Connect a node: skein network connect --network-id {network_id} --node-name <node-name> --coordination-url {coordination_url} --relay-url {relay_url} --ca-file \"{ca_cert_file}\" --token-file <token-file>"
        )),
        None => steps.push(format!(
            "Connect a node: skein network connect --network-id {network_id} --node-name <node-name> --coordination-url {coordination_url} --ca-file \"{ca_cert_file}\" --token-file <token-file>"
        )),
    }
    steps.push(format!(
        "Check live status: skein-server --json status --config \"{config_path}\" --live"
    ));
    steps
}

pub fn spawn_background_server(
    config_path: &Path,
    data_dir: &Path,
    log_path: Option<&Path>,
) -> SkeinResult<BackgroundLaunch> {
    let config = load_config(config_path, true)?;
    preflight_background_ports(&config)?;
    let log_path = log_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.join("skein-server.log"));
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create log directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let log = open_log_file(&log_path)?;
    let log_err = log.try_clone().map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot duplicate log handle {}: {error}",
            log_path.display()
        ))
    })?;
    let executable = std::env::current_exe().map_err(|error| {
        SkeinError::unavailable(format!("cannot resolve skein-server executable: {error}"))
    })?;
    let mut command = std::process::Command::new(executable);
    command
        .arg("run")
        .arg("--config")
        .arg(config_path)
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log_err));
    detach_command(&mut command);
    #[cfg(windows)]
    let mut child = {
        // Keep the detached child from inheriting the caller's stdout/stderr
        // pipes so shells and captured-output callers return immediately.
        let _guard = windows_stdio::StdHandleGuard::disable_inheritance();
        command.spawn()
    }
    .map_err(|error| SkeinError::unavailable(format!("cannot start background server: {error}")))?;
    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(|error| {
        SkeinError::unavailable(format!("cannot start background server: {error}"))
    })?;
    let pid = child.id();
    let health = config
        .observability
        .health_listen
        .as_deref()
        .and_then(|value| value.parse::<SocketAddr>().ok());
    let ready = wait_for_background_ready(&mut child, health, &log_path)?;
    Ok(BackgroundLaunch {
        pid,
        log_file: log_path.display().to_string(),
        ready,
    })
}

#[derive(Debug, Clone, Copy)]
enum PreflightProtocol {
    Tcp,
    Udp,
}

impl PreflightProtocol {
    fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }
}

/// Fail before spawning when any listener that the background server will bind
/// is already occupied. The child-side PID check remains the final authority,
/// but this turns the common port-conflict case into an immediate, actionable
/// error instead of letting a shared health port impersonate the new process.
fn preflight_background_ports(config: &ServerConfig) -> SkeinResult<()> {
    preflight_listen_port(
        "coordination",
        PreflightProtocol::Udp,
        &config.coordination.listen,
    )?;
    preflight_listen_port(
        "coordination",
        PreflightProtocol::Tcp,
        &config.coordination.listen,
    )?;
    if let Some(relay) = &config.relay {
        preflight_listen_port("relay", PreflightProtocol::Udp, &relay.listen)?;
        preflight_listen_port("relay", PreflightProtocol::Tcp, &relay.listen)?;
    }
    if let Some(admin_listen) = &config.rollout.admin_listen {
        preflight_listen_port("admin", PreflightProtocol::Tcp, admin_listen)?;
    }
    if let Some(health_listen) = &config.observability.health_listen {
        preflight_listen_port("health", PreflightProtocol::Tcp, health_listen)?;
    }
    if let Some(metrics_listen) = &config.observability.metrics_listen {
        preflight_listen_port("metrics", PreflightProtocol::Tcp, metrics_listen)?;
    }
    Ok(())
}

fn preflight_listen_port(label: &str, protocol: PreflightProtocol, value: &str) -> SkeinResult<()> {
    let addr = value.parse::<SocketAddr>().map_err(|error| {
        SkeinError::validation(format!(
            "invalid {label} {} listen address {value}: {error}",
            protocol.label()
        ))
    })?;
    let result = match protocol {
        PreflightProtocol::Tcp => TcpListener::bind(addr).map(drop),
        PreflightProtocol::Udp => UdpSocket::bind(addr).map(drop),
    };
    result.map_err(|error| {
        let detail = if error.kind() == std::io::ErrorKind::AddrInUse {
            "is already in use; stop the existing skein-server or choose different ports".to_owned()
        } else {
            format!("cannot be bound ({error}); check permissions or choose different ports")
        };
        SkeinError::unavailable(format!(
            "cannot start background server: {label} {} port {addr} {detail}",
            protocol.label()
        ))
    })
}

fn open_log_file(path: &Path) -> SkeinResult<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|error| {
        SkeinError::unavailable(format!("cannot open log file {}: {error}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

fn detach_command(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and only detaches the child from
        // the current terminal session before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(
            WINDOWS_DETACHED_PROCESS | WINDOWS_CREATE_NEW_PROCESS_GROUP | WINDOWS_CREATE_NO_WINDOW,
        );
    }
}

#[cfg(windows)]
const WINDOWS_DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const WINDOWS_CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
mod windows_stdio {
    use core::ffi::c_void;

    type Handle = *mut c_void;

    const STD_INPUT_HANDLE: u32 = -10_i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11_i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12_i32 as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const INVALID_HANDLE_VALUE: Handle = usize::MAX as Handle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(std_handle: u32) -> Handle;
        fn GetHandleInformation(object: Handle, flags: *mut u32) -> i32;
        fn SetHandleInformation(object: Handle, mask: u32, flags: u32) -> i32;
    }

    pub struct StdHandleGuard {
        saved: Vec<(Handle, u32)>,
    }

    impl StdHandleGuard {
        pub fn disable_inheritance() -> Self {
            let mut saved = Vec::new();
            for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                // SAFETY: GetStdHandle returns a borrowed handle value for this process.
                let handle = unsafe { GetStdHandle(id) };
                if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                    continue;
                }
                let mut flags = 0_u32;
                // SAFETY: handle is a valid std handle and flags is writable.
                let read_ok = unsafe { GetHandleInformation(handle, &mut flags) };
                if read_ok == 0 {
                    continue;
                }
                let cleared = flags & !HANDLE_FLAG_INHERIT;
                // SAFETY: handle was validated above; only the inherit bit changes.
                let write_ok =
                    unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, cleared) };
                if write_ok != 0 {
                    saved.push((handle, flags));
                }
            }
            Self { saved }
        }
    }

    impl Drop for StdHandleGuard {
        fn drop(&mut self) {
            for (handle, flags) in &self.saved {
                // SAFETY: restoring the inheritance flags captured before spawn.
                unsafe {
                    SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, flags & HANDLE_FLAG_INHERIT);
                }
            }
        }
    }
}

fn wait_for_background_ready(
    child: &mut std::process::Child,
    health: Option<SocketAddr>,
    log_path: &Path,
) -> SkeinResult<bool> {
    let Some(health) = health else {
        std::thread::sleep(Duration::from_millis(300));
        if let Some(status) = child.try_wait().map_err(|error| {
            SkeinError::unavailable(format!("cannot check background server status: {error}"))
        })? {
            return Err(background_exit_error(status, log_path));
        }
        return Ok(false);
    };
    let expected_pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| {
            SkeinError::unavailable(format!("cannot check background server status: {error}"))
        })? {
            return Err(background_exit_error(status, log_path));
        }
        if probe_http_ready(health, expected_pid) {
            if let Some(status) = child.try_wait().map_err(|error| {
                SkeinError::unavailable(format!("cannot check background server status: {error}"))
            })? {
                return Err(background_exit_error(status, log_path));
            }
            return Ok(true);
        }
        if Instant::now() >= deadline {
            if let Some(status) = child.try_wait().map_err(|error| {
                SkeinError::unavailable(format!("cannot check background server status: {error}"))
            })? {
                return Err(background_exit_error(status, log_path));
            }
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn background_exit_error(status: std::process::ExitStatus, log_path: &Path) -> SkeinError {
    let tail = read_log_tail(log_path);
    let detail = if tail.trim().is_empty() {
        String::new()
    } else {
        format!(": {}", tail.trim())
    };
    SkeinError::unavailable(format!(
        "background server exited before becoming ready (status {status}); see {}{detail}",
        log_path.display()
    ))
}

fn probe_http_ready(addr: SocketAddr, expected_pid: u32) -> bool {
    let probe_addr = if addr.ip().is_unspecified() {
        match addr {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port()),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port()),
        }
    } else {
        addr
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&probe_addr, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    if stream
        .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = Vec::with_capacity(512);
    let mut chunk = [0_u8; 512];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                response.extend_from_slice(&chunk[..read]);
                if response.windows(4).any(|window| window == b"\r\n\r\n") || response.len() >= 8192
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    ready_response_matches_pid(&response, expected_pid)
}

fn ready_response_matches_pid(response: &[u8], expected_pid: u32) -> bool {
    let text = String::from_utf8_lossy(response);
    let mut lines = text.split("\r\n");
    let status_ok = lines
        .next()
        .is_some_and(|line| line.split_whitespace().nth(1) == Some("200"));
    if !status_ok {
        return false;
    }
    let expected_pid = expected_pid.to_string();
    lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            name.trim().eq_ignore_ascii_case("x-skein-pid") && value.trim() == expected_pid.as_str()
        })
}

fn read_log_tail(path: &Path) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = length.saturating_sub(4096);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if file.read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct TestNetworkConnectCommand {
        #[arg(long = "network-id")]
        network_id: String,
        #[arg(long = "node-name")]
        node_name: String,
        #[arg(long = "coordination-url")]
        coordination_url: String,
        #[arg(long = "relay-url")]
        relay_url: Option<String>,
        #[arg(long = "ca-file")]
        ca_file: Option<String>,
        #[arg(long = "token-file")]
        token_file: Option<String>,
    }

    fn split_command_line(input: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        for ch in input.chars() {
            match ch {
                '"' => in_quotes = !in_quotes,
                ch if ch.is_whitespace() && !in_quotes => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                ch => current.push(ch),
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        tokens
    }

    fn parse_connect_step(step: &str) -> TestNetworkConnectCommand {
        let prefix = "Connect a node: skein network connect ";
        let arguments = step
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("unexpected connect step: {step}"));
        let mut argv = vec!["skein".to_owned()];
        argv.extend(split_command_line(arguments));
        TestNetworkConnectCommand::try_parse_from(argv).unwrap()
    }

    fn test_options(data_dir: &Path) -> QuickstartOptions {
        QuickstartOptions {
            data_dir: Some(data_dir.to_path_buf()),
            ..QuickstartOptions::default()
        }
    }

    fn test_host() -> QuickstartHost {
        QuickstartHost {
            hostname: Some("demo-host".to_owned()),
            lan_ipv4: vec![
                "192.168.10.20".to_owned(),
                "10.0.0.5".to_owned(),
                "169.254.1.1".to_owned(),
                "127.0.0.1".to_owned(),
            ],
        }
    }

    #[test]
    fn platform_default_directories_follow_contract() {
        let home = PathBuf::from("/home/alice");
        let program_data = PathBuf::from(r"C:\ProgramData");
        let local_app_data = PathBuf::from(r"C:\Users\alice\AppData\Local");

        let linux = candidate_quickstart_dirs(
            QuickstartPlatform::Linux,
            Some(&home),
            Some(&program_data),
            Some(&local_app_data),
        );
        assert_eq!(
            linux,
            vec![
                PathBuf::from("/var/lib/skein-server"),
                home.join(".local").join("share").join("skein-server"),
            ]
        );

        let windows = candidate_quickstart_dirs(
            QuickstartPlatform::Windows,
            Some(&home),
            Some(&program_data),
            Some(&local_app_data),
        );
        assert_eq!(
            windows,
            vec![
                program_data.join("SkeinServer"),
                local_app_data.join("Skein").join("SkeinServer"),
            ]
        );

        let macos = candidate_quickstart_dirs(
            QuickstartPlatform::MacOs,
            Some(&home),
            Some(&program_data),
            Some(&local_app_data),
        );
        assert_eq!(
            macos,
            vec![
                home.join("Library")
                    .join("Application Support")
                    .join("SkeinServer"),
            ]
        );
    }

    #[test]
    fn permissions_fall_back_from_system_to_user_directory() {
        let home = PathBuf::from("/home/alice");
        let program_data = PathBuf::from(r"C:\ProgramData");
        let local_app_data = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let candidates = candidate_quickstart_dirs(
            QuickstartPlatform::Windows,
            Some(&home),
            Some(&program_data),
            Some(&local_app_data),
        );
        let selected =
            select_writable_candidate(&candidates, |path| path == candidates[1]).unwrap();
        assert_eq!(selected, candidates[1]);
        let error = select_writable_candidate(&candidates, |_| false).unwrap_err();
        assert!(error.message.contains("--data-dir"));
    }

    #[test]
    fn writable_probe_checks_real_directories_and_rejects_files() {
        let directory = tempfile::tempdir().unwrap();
        assert!(directory_writable(directory.path()));
        let nested = directory.path().join("nested").join("server");
        assert!(directory_writable(&nested));
        assert!(nested.is_dir());
        let file = directory.path().join("not-a-directory");
        std::fs::write(&file, b"x").unwrap();
        assert!(!directory_writable(&file));
    }

    #[test]
    fn default_quickstart_config_is_single_instance_optimal() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("server-data");
        let report = prepare_quickstart_with_host(&test_options(&data_dir), &test_host()).unwrap();
        assert!(report.initialized);
        assert!(!report.already_initialized);
        assert_eq!(report.role, ServerRole::SignalingAndRelay);
        assert_eq!(report.coordination_listen, "0.0.0.0:7443");
        assert_eq!(report.relay_listen.as_deref(), Some("0.0.0.0:7444"));
        assert_eq!(report.admin_listen.as_deref(), Some("127.0.0.1:7445"));
        assert_eq!(report.health_listen.as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(report.metrics_listen.as_deref(), Some("127.0.0.1:9100"));
        assert_eq!(report.coordination_url, "quic://192.168.10.20:7443");
        assert_eq!(
            report.relay_url.as_deref(),
            Some("quic://192.168.10.20:7444")
        );
        assert_eq!(report.hostname.as_deref(), Some("demo-host"));
        assert_eq!(report.lan_ipv4, vec!["192.168.10.20", "10.0.0.5"]);
        assert_eq!(report.server_cert_sha256.len(), 64);

        for expected in ["demo-host", "localhost", "skein.local", "vela.local"] {
            assert!(
                report.dns_names.iter().any(|name| name == expected),
                "missing DNS SAN {expected}: {:?}",
                report.dns_names
            );
        }
        for expected in ["127.0.0.1", "::1", "192.168.10.20", "10.0.0.5"] {
            assert!(
                report.ip_addresses.iter().any(|ip| ip == expected),
                "missing IP SAN {expected}: {:?}",
                report.ip_addresses
            );
        }
        assert!(!report.dns_names.iter().any(|name| name == "192.168.10.20"));
        assert!(!report.ip_addresses.iter().any(|ip| ip == "169.254.1.1"));

        let config = load_config(Path::new(&report.config_path), true).unwrap();
        assert_eq!(config.role, ServerRole::SignalingAndRelay);
        assert_eq!(config.coordination.listen, "0.0.0.0:7443");
        let relay = config.relay.as_ref().unwrap();
        assert_eq!(relay.listen, "0.0.0.0:7444");
        assert_eq!(relay.advertise_url, "quic://192.168.10.20:7444");
        assert_eq!(
            config.rollout.advertise_coordination_url.as_deref(),
            Some("quic://192.168.10.20:7443")
        );
        assert_eq!(
            config.rollout.admin_listen.as_deref(),
            Some("127.0.0.1:7445")
        );
        assert_eq!(
            config.observability.health_listen.as_deref(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(
            config.observability.metrics_listen.as_deref(),
            Some("127.0.0.1:9100")
        );
        assert!(Path::new(&report.database_path).is_file());

        let admin_cert =
            std::fs::read_to_string(Path::new(&report.data_dir).join("admin-server.crt")).unwrap();
        let (admin_dns, admin_ips) = certificate_sans_from_pem(&admin_cert).unwrap();
        for expected in ["demo-host", "localhost", "skein.local", "vela.local"] {
            assert!(
                admin_dns.iter().any(|name| name == expected),
                "missing admin DNS SAN {expected}: {admin_dns:?}"
            );
        }
        for expected in [
            "127.0.0.1".parse::<IpAddr>().unwrap(),
            "::1".parse::<IpAddr>().unwrap(),
            "192.168.10.20".parse::<IpAddr>().unwrap(),
            "10.0.0.5".parse::<IpAddr>().unwrap(),
        ] {
            assert!(
                admin_ips.contains(&expected),
                "missing admin IP SAN {expected}: {admin_ips:?}"
            );
        }
    }

    #[test]
    fn quickstart_rejects_non_loopback_management_overrides() {
        let directory = tempfile::tempdir().unwrap();
        let mut options = test_options(&directory.path().join("server-data"));
        options.admin_listen = Some("0.0.0.0:7445".parse().unwrap());
        let error = prepare_quickstart_with_host(&options, &test_host()).unwrap_err();
        let text = error.details.unwrap_or_default()["errors"].to_string();
        assert!(
            text.contains("loopback") || text.contains("allow_non_loopback_management"),
            "unexpected quickstart error: {text}"
        );
    }

    #[test]
    fn advertise_url_falls_back_to_loopback_without_lan_ip() {
        let directory = tempfile::tempdir().unwrap();
        let host = QuickstartHost {
            hostname: Some("demo-host".to_owned()),
            lan_ipv4: Vec::new(),
        };
        let report = prepare_quickstart_with_host(
            &test_options(&directory.path().join("server-data")),
            &host,
        )
        .unwrap();
        assert_eq!(report.coordination_url, "quic://127.0.0.1:7443");
        assert_eq!(report.relay_url.as_deref(), Some("quic://127.0.0.1:7444"));
        for expected in ["demo-host", "localhost", "skein.local", "vela.local"] {
            assert!(report.dns_names.iter().any(|name| name == expected));
        }
    }

    #[test]
    fn overrides_apply_to_ports_public_host_and_sans() {
        let directory = tempfile::tempdir().unwrap();
        let options = QuickstartOptions {
            data_dir: Some(directory.path().join("server-data")),
            public_host: Some("vpn.example.com".to_owned()),
            port: Some(9443),
            relay_port: Some(9444),
            ..QuickstartOptions::default()
        };
        let report = prepare_quickstart_with_host(&options, &test_host()).unwrap();
        assert_eq!(report.coordination_listen, "0.0.0.0:9443");
        assert_eq!(report.relay_listen.as_deref(), Some("0.0.0.0:9444"));
        assert_eq!(report.coordination_url, "quic://vpn.example.com:9443");
        assert_eq!(
            report.relay_url.as_deref(),
            Some("quic://vpn.example.com:9444")
        );
        assert!(report.dns_names.contains(&"vpn.example.com".to_owned()));

        let ipv6_directory = tempfile::tempdir().unwrap();
        let ipv6_options = QuickstartOptions {
            data_dir: Some(ipv6_directory.path().join("server-data")),
            public_host: Some("[2001:db8::1]".to_owned()),
            ..QuickstartOptions::default()
        };
        let ipv6_report = prepare_quickstart_with_host(&ipv6_options, &test_host()).unwrap();
        assert_eq!(ipv6_report.coordination_url, "quic://[2001:db8::1]:7443");
        assert_eq!(
            ipv6_report.relay_url.as_deref(),
            Some("quic://[2001:db8::1]:7444")
        );
        assert!(ipv6_report.ip_addresses.contains(&"2001:db8::1".to_owned()));
    }

    #[test]
    fn second_prepare_reuses_config_and_preserves_store_data() {
        let directory = tempfile::tempdir().unwrap();
        let options = test_options(&directory.path().join("server-data"));
        let host = test_host();
        let first = prepare_quickstart_with_host(&options, &host).unwrap();
        let ca_before = std::fs::read(Path::new(&first.data_dir).join("ca.crt")).unwrap();
        let server_cert_before =
            std::fs::read(Path::new(&first.data_dir).join("server.crt")).unwrap();
        let ticket_before = std::fs::read(Path::new(&first.data_dir).join("ticket.key")).unwrap();
        {
            let store = ServerStore::open(Path::new(&first.database_path)).unwrap();
            store.set_meta("quickstart-idempotency", "kept").unwrap();
        }

        let second = prepare_quickstart_with_host(&options, &host).unwrap();
        assert!(!second.initialized);
        assert!(second.already_initialized);
        assert_eq!(second.instance_id, first.instance_id);
        assert_eq!(second.server_cert_sha256, first.server_cert_sha256);
        assert_eq!(
            std::fs::read(Path::new(&second.data_dir).join("ca.crt")).unwrap(),
            ca_before
        );
        assert_eq!(
            std::fs::read(Path::new(&second.data_dir).join("server.crt")).unwrap(),
            server_cert_before
        );
        assert_eq!(
            std::fs::read(Path::new(&second.data_dir).join("ticket.key")).unwrap(),
            ticket_before
        );
        let store = ServerStore::open(Path::new(&second.database_path)).unwrap();
        assert_eq!(
            store.get_meta("quickstart-idempotency").unwrap().as_deref(),
            Some("kept")
        );
    }

    #[test]
    fn force_rebuild_replaces_existing_material() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("server-data");
        let host = test_host();
        let first = prepare_quickstart_with_host(&test_options(&data_dir), &host).unwrap();
        let ca_first = std::fs::read(Path::new(&first.data_dir).join("ca.crt")).unwrap();

        let mut options = test_options(&data_dir);
        options.force = true;
        let rebuilt = prepare_quickstart_with_host(&options, &host).unwrap();
        assert!(rebuilt.initialized);
        assert!(!rebuilt.already_initialized);
        let ca_second = std::fs::read(Path::new(&rebuilt.data_dir).join("ca.crt")).unwrap();
        assert_ne!(ca_first, ca_second);
    }

    #[test]
    fn partial_existing_data_requires_force() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("partial");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join("ca.key"), b"not-a-valid-key").unwrap();

        let error =
            prepare_quickstart_with_host(&test_options(&data_dir), &test_host()).unwrap_err();
        assert!(
            error.message.contains("--force"),
            "unexpected error: {}",
            error.message
        );

        let mut options = test_options(&data_dir);
        options.force = true;
        let report = prepare_quickstart_with_host(&options, &test_host()).unwrap();
        assert!(report.initialized);
        assert!(Path::new(&report.config_path).is_file());
    }

    #[test]
    fn lan_ipv4_filter_prioritizes_private_addresses_and_deduplicates() {
        let ips = filter_lan_ipv4([
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 1, 1),
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(192, 168, 1, 5),
            Ipv4Addr::new(10, 0, 0, 7),
            Ipv4Addr::new(192, 168, 1, 5),
        ]);
        assert_eq!(ips, vec!["192.168.1.5", "10.0.0.7", "8.8.8.8"]);
    }

    #[test]
    fn virtual_interfaces_are_deprioritized_for_advertise_address() {
        let ips = ordered_lan_ipv4([
            ("vEthernet (WSL)".to_owned(), Ipv4Addr::new(172, 18, 112, 1)),
            ("以太网".to_owned(), Ipv4Addr::new(192, 168, 1, 5)),
            ("docker0".to_owned(), Ipv4Addr::new(172, 17, 0, 1)),
            ("eth0".to_owned(), Ipv4Addr::new(10, 0, 0, 8)),
        ]);
        assert_eq!(
            ips,
            vec!["192.168.1.5", "10.0.0.8", "172.18.112.1", "172.17.0.1"]
        );
    }

    #[test]
    fn hostname_sanitization_rejects_invalid_values() {
        assert_eq!(
            sanitize_hostname(" Demo-Host.local. "),
            Some("Demo-Host.local".to_owned())
        );
        assert_eq!(sanitize_hostname("bad host"), None);
        assert_eq!(sanitize_hostname("bad/host"), None);
        assert_eq!(sanitize_hostname(""), None);
    }

    #[test]
    fn next_steps_include_required_network_connect_arguments() {
        let directory = tempfile::tempdir().unwrap();
        let report = prepare_quickstart_with_host(
            &test_options(&directory.path().join("server-data")),
            &test_host(),
        )
        .unwrap();
        let connect_step = report
            .next_steps
            .iter()
            .find(|step| step.starts_with("Connect a node:"))
            .expect("missing connect next step");
        assert!(
            connect_step.contains(&format!("--network-id {}", report.network_id)),
            "connect step missing network id: {connect_step}"
        );
        assert!(
            connect_step.contains("--node-name <node-name>"),
            "connect step missing node name: {connect_step}"
        );
        let parsed = parse_connect_step(connect_step);
        assert_eq!(parsed.network_id, report.network_id);
        assert_eq!(parsed.node_name, "<node-name>");
        assert_eq!(parsed.coordination_url, report.coordination_url);
        assert_eq!(parsed.relay_url.as_deref(), report.relay_url.as_deref());
        assert_eq!(
            parsed.ca_file.as_deref(),
            Some(report.ca_cert_file.as_str())
        );
        assert_eq!(parsed.token_file.as_deref(), Some("<token-file>"));
    }

    #[test]
    fn next_steps_without_relay_keep_required_connect_arguments() {
        let network_id = "net_0123456789abcdef0123456789abcdef";
        let steps = build_next_steps(
            "/tmp/server.json",
            network_id,
            "quic://192.168.1.10:7443",
            None,
            "/tmp/ca.crt",
        );
        let connect_step = steps
            .iter()
            .find(|step| step.starts_with("Connect a node:"))
            .expect("missing connect next step");
        assert!(!connect_step.contains("--relay-url"));
        assert!(connect_step.contains(&format!("--network-id {network_id}")));
        assert!(connect_step.contains("--node-name <node-name>"));
        let parsed = parse_connect_step(connect_step);
        assert_eq!(parsed.network_id, network_id);
        assert_eq!(parsed.node_name, "<node-name>");
        assert_eq!(parsed.coordination_url, "quic://192.168.1.10:7443");
        assert_eq!(parsed.relay_url, None);
        assert_eq!(parsed.ca_file.as_deref(), Some("/tmp/ca.crt"));
        assert_eq!(parsed.token_file.as_deref(), Some("<token-file>"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_background_flags_match_detachment_contract() {
        assert_eq!(WINDOWS_DETACHED_PROCESS, 0x0000_0008);
        assert_eq!(WINDOWS_CREATE_NO_WINDOW, 0x0800_0000);
    }

    fn free_tcp_addrs(count: usize) -> Vec<SocketAddr> {
        let listeners: Vec<TcpListener> = (0..count)
            .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
            .collect();
        let addrs = listeners
            .iter()
            .map(|listener| listener.local_addr().unwrap())
            .collect();
        drop(listeners);
        addrs
    }

    fn free_dual_port() -> u16 {
        for _ in 0..200 {
            let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = udp.local_addr().unwrap().port();
            if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
                return port;
            }
        }
        panic!("no free dual port");
    }

    fn background_options(data_dir: &Path) -> QuickstartOptions {
        let tcp_addrs = free_tcp_addrs(3);
        QuickstartOptions {
            data_dir: Some(data_dir.to_path_buf()),
            public_host: Some("127.0.0.1".to_owned()),
            listen: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, free_dual_port()))),
            relay_listen: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, free_dual_port()))),
            admin_listen: Some(tcp_addrs[0]),
            health_listen: Some(tcp_addrs[1]),
            metrics_listen: Some(tcp_addrs[2]),
            ..QuickstartOptions::default()
        }
    }

    fn mock_http_server(
        response: String,
        accepts: usize,
    ) -> (SocketAddr, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..accepts {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut request = [0_u8; 512];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (addr, handle)
    }

    #[test]
    fn background_preflight_rejects_occupied_listener_ports() {
        let directory = tempfile::tempdir().unwrap();
        let options = background_options(&directory.path().join("data"));
        let report = prepare_quickstart_with_host(&options, &test_host()).unwrap();
        let config = load_config(Path::new(&report.config_path), true).unwrap();
        preflight_background_ports(&config).unwrap();

        let tcp_cases = [
            (
                "coordination",
                config
                    .coordination
                    .listen
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
            (
                "relay",
                config
                    .relay
                    .as_ref()
                    .unwrap()
                    .listen
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
            (
                "admin",
                config
                    .rollout
                    .admin_listen
                    .as_deref()
                    .unwrap()
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
            (
                "health",
                config
                    .observability
                    .health_listen
                    .as_deref()
                    .unwrap()
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
            (
                "metrics",
                config
                    .observability
                    .metrics_listen
                    .as_deref()
                    .unwrap()
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
        ];
        for (label, port) in tcp_cases {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
            let error = preflight_background_ports(&config).unwrap_err();
            assert!(
                error.message.contains(&format!("{label} TCP port")),
                "unexpected error for {label}: {}",
                error.message
            );
            assert!(
                error.message.contains("already in use"),
                "{}",
                error.message
            );
            assert!(
                error
                    .message
                    .contains("stop the existing skein-server or choose different ports"),
                "{}",
                error.message
            );
            drop(listener);
        }

        let udp_cases = [
            (
                "coordination",
                config
                    .coordination
                    .listen
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
            (
                "relay",
                config
                    .relay
                    .as_ref()
                    .unwrap()
                    .listen
                    .parse::<SocketAddr>()
                    .unwrap()
                    .port(),
            ),
        ];
        for (label, port) in udp_cases {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
            let error = preflight_background_ports(&config).unwrap_err();
            assert!(
                error.message.contains(&format!("{label} UDP port")),
                "unexpected error for {label}: {}",
                error.message
            );
            assert!(
                error.message.contains("already in use"),
                "{}",
                error.message
            );
            drop(socket);
        }
    }

    #[test]
    fn occupied_port_fails_background_launch_before_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let occupied_addr = occupied.local_addr().unwrap();
        let mut options = background_options(&directory.path().join("data"));
        options.health_listen = Some(occupied_addr);
        let report = prepare_quickstart_with_host(&options, &test_host()).unwrap();
        assert!(report.ready.is_none());

        let error = spawn_background_server(
            Path::new(&report.config_path),
            Path::new(&report.data_dir),
            None,
        )
        .unwrap_err();
        assert!(
            error
                .message
                .contains("cannot start background server: health TCP port"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("already in use"),
            "{}",
            error.message
        );
        assert!(
            error
                .message
                .contains("stop the existing skein-server or choose different ports"),
            "{}",
            error.message
        );
        assert!(
            !Path::new(&report.data_dir)
                .join("skein-server.log")
                .exists()
        );
        drop(occupied);
    }

    #[test]
    fn ready_probe_requires_matching_instance_pid() {
        let pid = std::process::id();
        let matching = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nX-Skein-Pid: {pid}\r\nConnection: close\r\n\r\nready\n"
        );
        let (addr, handle) = mock_http_server(matching, 2);
        assert!(probe_http_ready(addr, pid));
        assert!(!probe_http_ready(addr, pid + 1));
        handle.join().unwrap();

        let legacy = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nConnection: close\r\n\r\nready\n".to_owned();
        let (addr, handle) = mock_http_server(legacy, 1);
        assert!(!probe_http_ready(addr, pid));
        handle.join().unwrap();

        let draining = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nX-Skein-Pid: {pid}\r\nConnection: close\r\n\r\ndraining\n"
        );
        let (addr, handle) = mock_http_server(draining, 1);
        assert!(!probe_http_ready(addr, pid));
        handle.join().unwrap();
    }

    fn sleeper_child() -> std::process::Child {
        #[cfg(windows)]
        {
            std::process::Command::new("ping")
                .args(["-n", "10", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        }
        #[cfg(unix)]
        {
            std::process::Command::new("sh")
                .args(["-c", "exec sleep 10"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        }
    }

    fn exited_child() -> std::process::Child {
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .unwrap();
        #[cfg(unix)]
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
        child
    }

    #[test]
    fn background_ready_requires_live_child_with_matching_pid() {
        let directory = tempfile::tempdir().unwrap();
        let log_path = directory.path().join("server.log");

        let mut child = sleeper_child();
        let pid = child.id();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nX-Skein-Pid: {pid}\r\nConnection: close\r\n\r\nready\n"
        );
        let (addr, handle) = mock_http_server(response, 1);
        assert!(wait_for_background_ready(&mut child, Some(addr), &log_path).unwrap());
        handle.join().unwrap();
        let _ = child.kill();
        let _ = child.wait();

        let mut dead_child = exited_child();
        let dead_pid = dead_child.id();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nX-Skein-Pid: {dead_pid}\r\nConnection: close\r\n\r\nready\n"
        );
        let (addr, handle) = mock_http_server(response, 0);
        let error = wait_for_background_ready(&mut dead_child, Some(addr), &log_path).unwrap_err();
        assert!(
            error
                .message
                .contains("background server exited before becoming ready"),
            "{}",
            error.message
        );
        drop(handle);
    }
}
