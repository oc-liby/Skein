//! Remote node deployment over an existing SSH host configuration.
//!
//! Reuses the M2 `SshEngine` (credentials, ProxyJump, SOCKS/HTTP proxy) and
//! SFTP transport. All steps are explicit: verify checksum, write config/CA,
//! perform token enrollment, install an optional systemd unit, then start the
//! regular Agent service. The enrollment token is staged as a 0600 file and
//! removed after use; it is never placed on a command line or in audit logs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use skein_agent::install::{AgentRunCommand, linux_systemd_user_unit, render_agent_run_command};
use skein_core::encoding::EncodingSpec;
use skein_core::sftp::{SftpSessionConfig, SftpTransferOptions, sftp_put_with_session_config};
use skein_core::ssh::{
    ExecLimits, SshConnection, SshEngine, execute_channel, execute_channel_with_input,
};
use skein_network::crypto::{parse_certificates_pem, random_hex};
use skein_types::{
    AgentConfig, ErrorCode, NodeDeployParams, NodeDeployResult, NodeServiceMode, ServerEndpoints,
    SkeinError, SkeinResult, TransferVerifyMode, validate_service_proxies,
};
use tokio::sync::oneshot;

const MAX_AGENT_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_EXEC_OUTPUT: usize = 256 * 1024;
const DEPLOY_UPLOAD_CHUNK_BYTES: u32 = 256 * 1024;
const DEPLOY_SFTP_MAX_WRITE_PACKET_LEN: u32 = 128 * 1024;
const DEPLOY_SFTP_MAX_CONCURRENT_WRITES: usize = 32;
const DEPLOY_SFTP_REQUEST_TIMEOUT_SECS: u64 = 45;

#[derive(Debug, Clone)]
pub struct DeployPreview {
    pub binary_bytes: u64,
    pub binary_sha256: String,
    pub ca_fingerprint_sha256: String,
    pub ca_pem: String,
}

#[derive(Debug, Clone)]
pub struct DeployRequestMetadata {
    pub binary_bytes: u64,
    pub ca_fingerprint_sha256: String,
}

pub(crate) fn validate_node_name(node_name: &str) -> SkeinResult<()> {
    if node_name.trim().is_empty()
        || node_name.chars().count() > 64
        || node_name.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(
            "node_name must be 1-64 printable characters",
        ));
    }
    Ok(())
}

pub(crate) fn validate_enrollment_token(token: &str) -> SkeinResult<()> {
    if token.is_empty() || token.len() > 512 || token.chars().any(char::is_control) {
        return Err(SkeinError::validation(
            "enrollment_token must be a non-empty single-line token",
        ));
    }
    Ok(())
}

/// Resolve the CA trust anchor either from inline PEM or a daemon-readable
/// file. The parsed PEM is returned so callers can hash/embed it without
/// re-reading disk.
pub(crate) fn resolve_deploy_ca_pem(params: &NodeDeployParams) -> SkeinResult<String> {
    let pem = if !params.ca_cert_pem.trim().is_empty() {
        params.ca_cert_pem.clone()
    } else if let Some(path) = params
        .ca_file
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        std::fs::read_to_string(path).map_err(|error| {
            SkeinError::validation(format!("cannot read CA file {path}: {error}"))
        })?
    } else {
        return Err(SkeinError::validation("ca_cert_pem or ca_file is required"));
    };
    parse_certificates_pem(&pem)?;
    Ok(pem)
}

#[derive(Clone, Copy)]
pub(crate) struct BinaryLookup<'a> {
    pub label: &'a str,
    pub env_vars: &'a [&'a str],
    pub stem: &'a str,
    pub target_platform: Option<&'a str>,
    pub explicit: Option<&'a str>,
    pub param_name: &'a str,
    pub validate_size: fn(&Path) -> SkeinResult<PathBuf>,
}

pub(crate) fn normalize_binary_target_platform(
    value: Option<&str>,
) -> SkeinResult<Option<&'static str>> {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "linux" => Ok(Some("linux")),
            "windows" | "win32" => Ok(Some("windows")),
            "macos" | "darwin" | "osx" => Ok(Some("macos")),
            _ => Err(SkeinError::validation(format!(
                "unsupported target platform `{raw}`; expected linux, windows or macos"
            ))),
        },
    }
}

fn binary_candidates(stem: &str, platform: Option<&str>) -> Vec<String> {
    match platform {
        Some("windows") => vec![format!("{stem}.exe"), stem.to_owned()],
        Some(_) => vec![stem.to_owned()],
        None if cfg!(windows) => vec![format!("{stem}.exe"), stem.to_owned()],
        None => vec![stem.to_owned()],
    }
}

pub(crate) fn bundled_binary_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Ok(current) = std::env::current_exe()
        && let Some(parent) = current.parent()
    {
        directories.push(parent.to_path_buf());
        directories.push(parent.join("linux"));
        directories.push(parent.join("resources"));
        directories.push(parent.join("resources").join("linux"));
        if let Some(prefix) = parent.parent() {
            directories.push(prefix.join("bin"));
            directories.push(prefix.join("bin").join("linux"));
            directories.push(prefix.join("resources"));
            directories.push(prefix.join("resources").join("linux"));
            if cfg!(target_os = "macos") {
                directories.push(prefix.join("Resources"));
                directories.push(prefix.join("Resources").join("linux"));
                directories.push(prefix.join("Helpers"));
                directories.push(prefix.join("Helpers").join("linux"));
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path_var));
    }
    let mut seen = std::collections::HashSet::new();
    directories
        .into_iter()
        .filter(|directory| seen.insert(directory.clone()))
        .collect()
}

pub(crate) fn locate_platform_binary(lookup: &BinaryLookup<'_>) -> SkeinResult<PathBuf> {
    let env_values = lookup
        .env_vars
        .iter()
        .map(|variable| {
            std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .collect::<Vec<_>>();
    let directories = bundled_binary_directories();
    locate_platform_binary_in(lookup, &env_values, &directories)
}

pub(crate) fn locate_platform_binary_in(
    lookup: &BinaryLookup<'_>,
    env_values: &[Option<PathBuf>],
    directories: &[PathBuf],
) -> SkeinResult<PathBuf> {
    let requested_platform = normalize_binary_target_platform(lookup.target_platform)?;
    if let Some(raw) = lookup
        .explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let path = (lookup.validate_size)(Path::new(raw))?;
        return ensure_binary_platform(path, requested_platform, lookup.label);
    }
    for value in env_values.iter().flatten() {
        if value.is_file() {
            let path = (lookup.validate_size)(value)?;
            return ensure_binary_platform(path, requested_platform, lookup.label);
        }
    }
    let names = binary_candidates(lookup.stem, requested_platform);
    let (found, incompatible) = search_binary_in_directories(
        directories,
        &names,
        requested_platform,
        lookup.validate_size,
    )?;
    if let Some(path) = found {
        return Ok(path);
    }
    let env_hint = lookup
        .env_vars
        .first()
        .map(|variable| format!(" or set {variable}"))
        .unwrap_or_default();
    let mut message = format!(
        "cannot locate a {} {} binary; pass {}{}; searched bundled directories and PATH",
        requested_platform.unwrap_or(std::env::consts::OS),
        lookup.label,
        lookup.param_name,
        env_hint
    );
    if !incompatible.is_empty() {
        message.push_str("; found matching names for another platform: ");
        message.push_str(&incompatible.join(", "));
    }
    Err(SkeinError::validation(message))
}

fn search_binary_in_directories(
    directories: &[PathBuf],
    names: &[String],
    expected_platform: Option<&str>,
    validate_size: fn(&Path) -> SkeinResult<PathBuf>,
) -> SkeinResult<(Option<PathBuf>, Vec<String>)> {
    let mut incompatible = Vec::new();
    for directory in directories {
        for name in names {
            let candidate = directory.join(name);
            if !candidate.is_file() {
                continue;
            }
            let candidate = validate_size(&candidate)?;
            match detect_agent_binary_platform(&candidate) {
                Ok(platform) if expected_platform.is_none_or(|expected| expected == platform) => {
                    return Ok((Some(candidate), incompatible));
                }
                Ok(platform) => incompatible.push(format!("{} ({platform})", candidate.display())),
                Err(_) => {
                    incompatible.push(format!("{} (unrecognized header)", candidate.display()))
                }
            }
        }
    }
    Ok((None, incompatible))
}

fn ensure_binary_platform(
    path: PathBuf,
    expected_platform: Option<&str>,
    label: &str,
) -> SkeinResult<PathBuf> {
    let actual = detect_agent_binary_platform(&path)?;
    if let Some(expected_platform) = expected_platform
        && actual != expected_platform
    {
        let detail = match actual {
            "windows" => "a Windows PE executable",
            "macos" => "a macOS Mach-O executable",
            "linux" => "a Linux ELF executable",
            _ => "an unsupported executable",
        };
        return Err(SkeinError::validation(format!(
            "{label} binary {} is {detail}, but target platform is {expected_platform}",
            path.display()
        )));
    }
    Ok(path)
}

pub(crate) fn locate_agent_binary(
    explicit: Option<&str>,
    target_platform: Option<&str>,
) -> SkeinResult<PathBuf> {
    locate_platform_binary(&BinaryLookup {
        label: "Agent",
        env_vars: &["SKEIN_AGENT_BIN", "VELA_AGENT_BIN"],
        stem: "skein-agent",
        target_platform,
        explicit,
        param_name: "agent_binary_path",
        validate_size: validate_agent_binary,
    })
}

fn validate_agent_binary(path: &Path) -> SkeinResult<PathBuf> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read agent binary {}: {error}",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(SkeinError::validation(format!(
            "agent binary {} is not a regular file",
            path.display()
        )));
    }
    if metadata.len() == 0 || metadata.len() > MAX_AGENT_BINARY_BYTES {
        return Err(SkeinError::validation(format!(
            "agent binary size {} bytes is outside 1..={MAX_AGENT_BINARY_BYTES}",
            metadata.len()
        )));
    }
    Ok(path.to_path_buf())
}

pub(crate) fn detect_agent_binary_platform(path: &Path) -> SkeinResult<&'static str> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| {
        SkeinError::validation(format!("cannot read binary {}: {error}", path.display()))
    })?;
    let mut magic = [0_u8; 4];
    let read = file.read(&mut magic).map_err(|error| {
        SkeinError::validation(format!("cannot read binary {}: {error}", path.display()))
    })?;
    let head = &magic[..read];
    if head.starts_with(b"MZ") {
        return Ok("windows");
    }
    if head == b"\x7FELF" {
        return Ok("linux");
    }
    if matches!(
        head,
        [0xFE, 0xED, 0xFA, 0xCE]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCF, 0xFA, 0xED, 0xFE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    ) {
        return Ok("macos");
    }
    Err(SkeinError::validation(format!(
        "cannot determine platform of binary {} from its file header",
        path.display()
    )))
}

/// Scan a binary for the embedded Wintun container marker without loading the
/// whole file into memory.
pub(crate) fn binary_embeds_wintun(path: &Path) -> SkeinResult<bool> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read agent binary {}: {error}",
            path.display()
        ))
    })?;
    let keep = skein_network::tun::WINTUN_EMBEDDED_MARKER.len() + 1;
    let mut tail = Vec::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            SkeinError::validation(format!(
                "cannot read agent binary {}: {error}",
                path.display()
            ))
        })?;
        if read == 0 {
            return Ok(false);
        }
        let mut chunk = std::mem::take(&mut tail);
        chunk.extend_from_slice(&buffer[..read]);
        if skein_network::tun::binary_contains_embedded_wintun(&chunk) {
            return Ok(true);
        }
        let keep_len = keep.min(chunk.len());
        tail = chunk[chunk.len() - keep_len..].to_vec();
    }
}

/// Fast request-path validation that avoids hashing the whole Agent binary
/// before the RPC response returns. The full checksum is computed once inside
/// the background deployment operation.
pub fn validate_deploy_request(params: &NodeDeployParams) -> SkeinResult<DeployRequestMetadata> {
    validate_node_name(&params.node_name)?;
    skein_agent::validate_endpoint_url("coordination_url", &params.coordination_url)?;
    if let Some(relay_url) = &params.relay_url {
        skein_agent::validate_endpoint_url("relay_url", relay_url)?;
    }
    validate_enrollment_token(&params.enrollment_token)?;
    let ca_pem = resolve_deploy_ca_pem(params)?;
    validate_service_proxies(&params.service_proxies)?;
    if params.service_proxies.iter().any(|proxy| proxy.enabled) && !params.enable_tun {
        return Err(SkeinError::validation(
            "service_proxies require the virtual network interface; enable TUN or remove them",
        ));
    }
    if let Some(dir) = &params.remote_bin_dir
        && (dir.trim().is_empty() || dir.chars().any(|ch| ch == '\0' || ch == '\n' || ch == '\r'))
    {
        return Err(SkeinError::validation(
            "remote_bin_dir must be a non-empty single-line path",
        ));
    }
    let binary = validate_agent_binary(Path::new(&params.agent_binary_path))?;
    if params.single_binary {
        let platform = detect_agent_binary_platform(&binary)?;
        if platform != "linux" {
            return Err(SkeinError::validation(format!(
                "single-binary SSH deployment supports Linux targets only; agent binary {} is for {platform}. Export/build a Linux skein-agent on a Linux host or use the matching install command",
                binary.display()
            )));
        }
    }
    let metadata = std::fs::metadata(&binary).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read agent binary {}: {error}",
            binary.display()
        ))
    })?;
    let ca_hash = hex::encode(Sha256::digest(ca_pem.as_bytes()));
    Ok(DeployRequestMetadata {
        binary_bytes: metadata.len(),
        ca_fingerprint_sha256: ca_hash,
    })
}

pub fn validate_deploy_params(params: &NodeDeployParams) -> SkeinResult<DeployPreview> {
    let metadata = validate_deploy_request(params)?;
    let ca_pem = resolve_deploy_ca_pem(params)?;
    let binary_sha256 = sha256_file(Path::new(&params.agent_binary_path))?;
    Ok(DeployPreview {
        binary_bytes: metadata.binary_bytes,
        binary_sha256,
        ca_fingerprint_sha256: metadata.ca_fingerprint_sha256,
        ca_pem,
    })
}

pub async fn deploy_node(
    engine: &SshEngine,
    host: &skein_types::Host,
    params: NodeDeployParams,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<NodeDeployResult> {
    let preview_params = params.clone();
    let preview = tokio::select! {
        _ = &mut *cancel_rx => return Err(cancelled_error()),
        result = tokio::task::spawn_blocking(move || validate_deploy_params(&preview_params)) => {
            result
                .map_err(|error| SkeinError::internal(format!("deployment validation task failed: {error}")))?
                ?
        }
    };
    let connection = tokio::select! {
        _ = &mut *cancel_rx => return Err(cancelled_error()),
        result = engine.connect(host) => result?,
    };
    let result = deploy_connected(&connection, &params, &preview, cancel_rx).await;
    connection.disconnect().await;
    result
}

async fn deploy_connected(
    connection: &SshConnection,
    params: &NodeDeployParams,
    preview: &DeployPreview,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<NodeDeployResult> {
    let system_mode = matches!(params.service_mode, NodeServiceMode::SystemdSystem);
    let home_output = remote_exec(connection, "printf '%s' \"$HOME\"", None).await?;
    require_success(&home_output, "resolve remote home directory")?;
    let home = if home_output.stdout.trim().is_empty() {
        ".".to_owned()
    } else {
        home_output.stdout.trim().to_owned()
    };
    if !home.starts_with('/') || home.contains('\0') {
        return Err(SkeinError::unavailable(format!(
            "remote home directory is not an absolute path: {home}"
        )));
    }
    if params.single_binary {
        return deploy_single_binary(connection, params, preview, cancel_rx, &home).await;
    }
    let nonce = random_hex(6);
    let stage_dir = format!("{home}/.skein-deploy-{nonce}");
    let staged = system_mode;
    let (bin_path, config_dir, data_dir, unit_path) = if system_mode {
        (
            "/usr/local/bin/skein-agent".to_owned(),
            "/etc/skein-agent".to_owned(),
            "/var/lib/skein-agent".to_owned(),
            Some("/etc/systemd/system/skein-agent.service".to_owned()),
        )
    } else {
        let bin_dir = match &params.remote_bin_dir {
            Some(dir) if dir.starts_with('/') => dir.clone(),
            Some(dir) => format!("{home}/{dir}"),
            None => format!("{home}/.local/bin"),
        };
        let unit_path = match params.service_mode {
            NodeServiceMode::SystemdUser => {
                Some(format!("{home}/.config/systemd/user/skein-agent.service"))
            }
            _ => None,
        };
        (
            format!("{bin_dir}/skein-agent"),
            format!("{home}/.config/skein-agent"),
            format!("{home}/.local/share/skein-agent"),
            unit_path,
        )
    };
    let config_path = format!("{config_dir}/config.json");
    let ca_path = format!("{config_dir}/ca.crt");
    let token_path = if staged {
        format!("{stage_dir}/.enroll-token")
    } else {
        format!("{config_dir}/.enroll-token")
    };

    let local_temp = tempfile::tempdir().map_err(|error| {
        SkeinError::internal(format!(
            "cannot create local deployment temp directory: {error}"
        ))
    })?;
    let local_config = local_temp.path().join("config.json");
    let local_ca = local_temp.path().join("ca.crt");
    let local_token = local_temp.path().join(".enroll-token");
    let local_unit = local_temp.path().join("skein-agent.service");

    let mut capabilities = vec![
        "ipv4".to_owned(),
        "quic".to_owned(),
        "udp".to_owned(),
        "tcp-fallback".to_owned(),
        "hole-punch".to_owned(),
    ];
    if params.enable_tun {
        capabilities.push("tun".to_owned());
    }
    let config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: params.coordination_url.clone(),
            relay_url: params.relay_url.clone(),
            failover_coordination_urls: params.failover_coordination_urls.clone(),
            failover_relay_urls: params.failover_relay_urls.clone(),
        },
        network_id: params.network_id.clone(),
        node_name: params.node_name.clone(),
        data_dir: Some(data_dir.clone()),
        capabilities,
        ca_file: Some(ca_path.clone()),
        interface_name: None,
        listen_port: None,
        direct_mode: params.direct_mode,
        service_proxies: params.service_proxies.clone(),
    };
    write_local(
        &local_config,
        &serde_json::to_string_pretty(&config).unwrap_or_default(),
    )?;
    write_local(&local_ca, preview.ca_pem.trim())?;
    write_local(&local_token, params.enrollment_token.trim())?;

    let no_tun_flag = if params.enable_tun { "" } else { " --no-tun" };
    let unit_text = if unit_path.is_some() {
        if system_mode {
            format!(
                "[Unit]\nDescription=Skein Virtual-LAN Node Agent\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nExecStart={bin_path} run --config {config_path}{no_tun_flag}\nRestart=on-failure\nRestartSec=3\nNoNewPrivileges=true\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\nProtectSystem=strict\nProtectHome=true\nReadWritePaths={data_dir}\nPrivateTmp=true\n\n[Install]\nWantedBy=multi-user.target\n"
            )
        } else {
            linux_systemd_user_unit(&bin_path, &config_path, false).replace(
                &format!("run --config {config_path}"),
                &format!("run --config {config_path}{no_tun_flag}"),
            )
        }
    } else {
        String::new()
    };
    if !unit_text.is_empty() {
        write_local(&local_unit, &unit_text)?;
    }

    let cleanup = Cleanup {
        home_stage: if staged {
            Some(stage_dir.clone())
        } else {
            None
        },
        token_path: token_path.clone(),
    };
    let outcome = deploy_steps(
        connection,
        params,
        preview,
        cancel_rx,
        &home,
        &stage_dir,
        &bin_path,
        &config_path,
        &ca_path,
        &token_path,
        unit_path.as_deref(),
        &local_config,
        &local_ca,
        &local_token,
        &local_unit,
        &unit_text,
    )
    .await;
    cleanup.run(connection).await;
    outcome
}

struct Cleanup {
    home_stage: Option<String>,
    token_path: String,
}

impl Cleanup {
    async fn run(&self, connection: &SshConnection) {
        if let Some(stage) = &self.home_stage {
            let _ = remote_exec(connection, &format!("rm -rf {}", shq(stage)), None).await;
        } else {
            let _ = remote_exec(
                connection,
                &format!("rm -f {}", shq(&self.token_path)),
                None,
            )
            .await;
        }
    }
}

async fn deploy_single_binary(
    connection: &SshConnection,
    params: &NodeDeployParams,
    preview: &DeployPreview,
    cancel_rx: &mut oneshot::Receiver<()>,
    home: &str,
) -> SkeinResult<NodeDeployResult> {
    let system_mode = matches!(params.service_mode, NodeServiceMode::SystemdSystem);
    let bin_path = if system_mode {
        "/usr/local/bin/skein-agent".to_owned()
    } else {
        let bin_dir = match &params.remote_bin_dir {
            Some(dir) if dir.starts_with('/') => dir.clone(),
            Some(dir) => format!("{home}/{dir}"),
            None => format!("{home}/.local/bin"),
        };
        format!("{bin_dir}/skein-agent")
    };
    let data_dir = if system_mode {
        "/var/lib/skein-agent".to_owned()
    } else {
        format!("{home}/.local/share/skein-agent")
    };
    let stage_dir = format!("{home}/.skein-agent-{}", random_hex(6));
    let outcome = async {
        let os_output = remote_exec(connection, "uname -s", Some(cancel_rx)).await?;
        require_success(&os_output, "detect remote operating system")?;
        let remote_os = os_output.stdout.trim();
        if remote_os != "Linux" {
            return Err(SkeinError::validation(format!(
                "single-binary SSH deployment supports Linux targets only; remote host reported `{remote_os}`. Use a Linux target or the cross-platform install command"
            )));
        }
        if !params.force_install {
            let check = remote_exec(
                connection,
                &format!("if [ -e {} ]; then echo exists; fi", shq(&bin_path)),
                Some(cancel_rx),
            )
            .await?;
            require_success(&check, "check existing remote binary")?;
            if check.stdout.trim() == "exists" {
                return Err(SkeinError::conflict(format!(
                    "remote binary {bin_path} already exists; set force_install to replace it"
                )));
            }
        }
        let bin_dir = Path::new(&bin_path)
            .parent()
            .and_then(|path| path.to_str())
            .unwrap_or("/usr/local/bin");
        if system_mode {
            run_checked(
                connection,
                &format!(
                    "mkdir -p {} && chmod 700 {}",
                    shq(&stage_dir),
                    shq(&stage_dir)
                ),
                Some(cancel_rx),
                "create remote stage directory",
            )
            .await?;
            upload(
                connection,
                Path::new(&params.agent_binary_path),
                &format!("{stage_dir}/skein-agent"),
                MAX_AGENT_BINARY_BYTES,
                cancel_rx,
            )
            .await?;
            run_checked(
                connection,
                &format!(
                    "set -e; chmod 755 {stage}/skein-agent; sudo -n install -d -m 0755 {dir}; sudo -n install -m 0755 {stage}/skein-agent {bin}",
                    stage = shq(&stage_dir),
                    dir = shq(bin_dir),
                    bin = shq(&bin_path),
                ),
                Some(cancel_rx),
                "install single binary",
            )
            .await?;
        } else {
            run_checked(
                connection,
                &format!("mkdir -p {}", shq(bin_dir)),
                Some(cancel_rx),
                "create remote bin directory",
            )
            .await?;
            upload(
                connection,
                Path::new(&params.agent_binary_path),
                &bin_path,
                MAX_AGENT_BINARY_BYTES,
                cancel_rx,
            )
            .await?;
            run_checked(
                connection,
                &format!("chmod 755 {}", shq(&bin_path)),
                Some(cancel_rx),
                "set remote binary permissions",
            )
            .await?;
        }
        let checksum_output = remote_exec(
            connection,
            &format!("sha256sum {}", shq(&bin_path)),
            Some(cancel_rx),
        )
        .await?;
        require_success(&checksum_output, "verify remote binary checksum")?;
        let remote_sha = checksum_output
            .stdout
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned();
        if remote_sha != preview.binary_sha256 {
            return Err(SkeinError::new(
                ErrorCode::IntegrityMismatch,
                format!(
                    "remote binary checksum mismatch: expected {}, got {}",
                    preview.binary_sha256, remote_sha
                ),
            ));
        }
        let mut started = false;
        if !matches!(params.service_mode, NodeServiceMode::FilesOnly) {
            let command = render_agent_run_command(&AgentRunCommand {
                platform: "linux",
                executable: &bin_path,
                server: &params.coordination_url,
                relay: params.relay_url.as_deref(),
                failover_coordination_urls: &params.failover_coordination_urls,
                failover_relay_urls: &params.failover_relay_urls,
                network_id: params.network_id.as_str(),
                node_name: &params.node_name,
                token: None,
                token_stdin: true,
                ca_pem: &preview.ca_pem,
                direct_mode: params.direct_mode,
                enable_tun: params.enable_tun,
                service_proxies: &params.service_proxies,
                data_dir: Some(&data_dir),
                background: true,
            })?;
            let launch = if system_mode {
                format!("sudo -n {command}")
            } else {
                command
            };
            let launch_output = remote_exec_with_stdin(
                connection,
                &launch,
                Some(cancel_rx),
                params.enrollment_token.as_bytes().to_vec(),
            )
            .await?;
            require_success(&launch_output, "start background agent")?;
            tokio::time::sleep(Duration::from_millis(350)).await;
            let pid_path = format!("{data_dir}/agent.pid");
            let log_path = format!("{data_dir}/logs/agent.log");
            let verify = remote_exec(
                connection,
                &if system_mode {
                    format!(
                        "sudo -n kill -0 \"$(sudo -n cat {pid})\" 2>/dev/null && echo running || echo dead",
                        pid = shq(&pid_path)
                    )
                } else {
                    format!(
                        "kill -0 \"$(cat {pid})\" 2>/dev/null && echo running || echo dead",
                        pid = shq(&pid_path)
                    )
                },
                None,
            )
            .await?;
            if verify.stdout.trim() != "running" {
                let tail = remote_exec(
                    connection,
                    &if system_mode {
                        format!(
                            "sudo -n tail -n 20 {log} 2>/dev/null || true",
                            log = shq(&log_path)
                        )
                    } else {
                        format!("tail -n 20 {log} 2>/dev/null || true", log = shq(&log_path))
                    },
                    None,
                )
                .await
                .map(|outcome| outcome.stdout)
                .unwrap_or_default();
                return Err(SkeinError::unavailable(format!(
                    "agent process exited immediately after launch: {}",
                    tail.trim()
                )));
            }
            started = true;
        }
        Ok(NodeDeployResult {
            host_id: params.host_id.clone(),
            node_name: params.node_name.clone(),
            service_mode: params.service_mode,
            remote_binary_path: bin_path.clone(),
            remote_config_path: String::new(),
            remote_ca_path: String::new(),
            binary_sha256: preview.binary_sha256.clone(),
            binary_bytes: preview.binary_bytes,
            installed: true,
            started,
            service_unit_path: None,
            single_binary: true,
        })
    }
    .await;
    if system_mode {
        let _ = remote_exec(connection, &format!("rm -rf {}", shq(&stage_dir)), None).await;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn deploy_steps(
    connection: &SshConnection,
    params: &NodeDeployParams,
    preview: &DeployPreview,
    cancel_rx: &mut oneshot::Receiver<()>,
    home: &str,
    stage_dir: &str,
    bin_path: &str,
    config_path: &str,
    ca_path: &str,
    token_path: &str,
    unit_path: Option<&str>,
    local_config: &Path,
    local_ca: &Path,
    local_token: &Path,
    local_unit: &Path,
    unit_text: &str,
) -> SkeinResult<NodeDeployResult> {
    let system_mode = matches!(params.service_mode, NodeServiceMode::SystemdSystem);
    let sudo = if system_mode { "sudo -n " } else { "" };
    let config_dir = Path::new(config_path)
        .parent()
        .and_then(|path| path.to_str())
        .unwrap_or("/etc/skein-agent");
    let data_dir = if system_mode {
        "/var/lib/skein-agent".to_owned()
    } else {
        format!("{home}/.local/share/skein-agent")
    };
    let bin_dir = Path::new(bin_path)
        .parent()
        .and_then(|path| path.to_str())
        .unwrap_or("/usr/local/bin");

    if !params.force_install {
        let check = remote_exec(
            connection,
            &format!("if [ -e {} ]; then echo exists; fi", shq(bin_path)),
            Some(cancel_rx),
        )
        .await?;
        require_success(&check, "check existing remote binary")?;
        if check.stdout.trim() == "exists" {
            return Err(SkeinError::conflict(format!(
                "remote binary {bin_path} already exists; set force_install to replace it"
            )));
        }
    }

    let directories = if system_mode {
        format!(
            "mkdir -p {} && chmod 700 {} && {}install -d -m 0755 {} {} {}",
            shq(stage_dir),
            shq(stage_dir),
            sudo,
            shq(config_dir),
            shq(bin_dir),
            shq(&data_dir),
        )
    } else {
        format!(
            "mkdir -p {} {} {}",
            shq(bin_dir),
            shq(config_dir),
            shq(&data_dir)
        )
    };
    run_checked(
        connection,
        &directories,
        Some(cancel_rx),
        "create remote directories",
    )
    .await?;

    if system_mode {
        upload(
            connection,
            local_config,
            &format!("{stage_dir}/config.json"),
            MAX_CONFIG_BYTES,
            cancel_rx,
        )
        .await?;
        upload(
            connection,
            local_ca,
            &format!("{stage_dir}/ca.crt"),
            MAX_CONFIG_BYTES,
            cancel_rx,
        )
        .await?;
        upload(
            connection,
            local_token,
            &format!("{stage_dir}/.enroll-token"),
            MAX_CONFIG_BYTES,
            cancel_rx,
        )
        .await?;
        upload(
            connection,
            Path::new(&params.agent_binary_path),
            &format!("{stage_dir}/skein-agent"),
            MAX_AGENT_BINARY_BYTES,
            cancel_rx,
        )
        .await?;
        let install = format!(
            "set -e; chmod 600 {stage}/config.json {stage}/ca.crt {stage}/.enroll-token; chmod 755 {stage}/skein-agent; {sudo}install -m 0755 {stage}/skein-agent {bin}; {sudo}install -m 0600 {stage}/config.json {cfg}; {sudo}install -m 0644 {stage}/ca.crt {ca}",
            stage = shq(stage_dir),
            sudo = sudo,
            bin = shq(bin_path),
            cfg = shq(config_path),
            ca = shq(ca_path),
        );
        run_checked(connection, &install, Some(cancel_rx), "install agent files").await?;
    } else {
        upload(
            connection,
            Path::new(&params.agent_binary_path),
            bin_path,
            MAX_AGENT_BINARY_BYTES,
            cancel_rx,
        )
        .await?;
        upload(
            connection,
            local_config,
            config_path,
            MAX_CONFIG_BYTES,
            cancel_rx,
        )
        .await?;
        upload(connection, local_ca, ca_path, MAX_CONFIG_BYTES, cancel_rx).await?;
        upload(
            connection,
            local_token,
            token_path,
            MAX_CONFIG_BYTES,
            cancel_rx,
        )
        .await?;
        let chmod = format!(
            "chmod 0755 {} && chmod 0600 {} {} {}",
            shq(bin_path),
            shq(config_path),
            shq(ca_path),
            shq(token_path)
        );
        run_checked(
            connection,
            &chmod,
            Some(cancel_rx),
            "set remote file permissions",
        )
        .await?;
    }

    let checksum_output = remote_exec(
        connection,
        &format!("sha256sum {}", shq(bin_path)),
        Some(cancel_rx),
    )
    .await?;
    require_success(&checksum_output, "verify remote binary checksum")?;
    let remote_sha = checksum_output
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    if remote_sha != preview.binary_sha256 {
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            format!(
                "remote binary checksum mismatch: expected {}, got {}",
                preview.binary_sha256, remote_sha
            ),
        ));
    }

    let enroll_command = format!(
        "{sudo}{bin} enroll --config {cfg} --token-file {token}{no_tun}",
        sudo = if system_mode { "sudo -n " } else { "" },
        bin = shq(bin_path),
        cfg = shq(config_path),
        token = shq(token_path),
        no_tun = if params.enable_tun { "" } else { " --no-tun" },
    );
    run_checked(
        connection,
        &enroll_command,
        Some(cancel_rx),
        "enroll node agent",
    )
    .await?;
    let _ = remote_exec(connection, &format!("rm -f {}", shq(token_path)), None).await;

    let mut started = false;
    let mut service_unit_path = None;
    match params.service_mode {
        NodeServiceMode::FilesOnly => {}
        NodeServiceMode::UserProcess => {
            let launch = format!(
                "mkdir -p {data} && cd {data} && (nohup {bin} run --config {cfg}{no_tun} >> {data}/agent.log 2>&1 < /dev/null & echo $! > {data}/agent.pid)",
                data = shq(&data_dir),
                bin = shq(bin_path),
                cfg = shq(config_path),
                no_tun = if params.enable_tun { "" } else { " --no-tun" },
            );
            run_checked(connection, &launch, Some(cancel_rx), "start agent process").await?;
            tokio::time::sleep(Duration::from_millis(350)).await;
            let verify = remote_exec(
                connection,
                &format!(
                    "kill -0 \"$(cat {data}/agent.pid)\" 2>/dev/null && echo running || echo dead",
                    data = shq(&data_dir)
                ),
                None,
            )
            .await?;
            if verify.stdout.trim() != "running" {
                let tail = remote_exec(
                    connection,
                    &format!(
                        "tail -n 20 {data}/agent.log 2>/dev/null || true",
                        data = shq(&data_dir)
                    ),
                    None,
                )
                .await
                .map(|outcome| outcome.stdout)
                .unwrap_or_default();
                return Err(SkeinError::unavailable(format!(
                    "agent process exited immediately after launch: {}",
                    tail.trim()
                )));
            }
            started = true;
        }
        NodeServiceMode::SystemdUser => {
            let unit =
                unit_path.ok_or_else(|| SkeinError::internal("missing systemd user unit path"))?;
            let unit_dir = Path::new(unit)
                .parent()
                .and_then(|path| path.to_str())
                .unwrap_or(".");
            run_checked(
                connection,
                &format!("mkdir -p {}", shq(unit_dir)),
                Some(cancel_rx),
                "create systemd user directory",
            )
            .await?;
            upload(connection, local_unit, unit, MAX_CONFIG_BYTES, cancel_rx).await?;
            run_checked(
                connection,
                &format!(
                    "chmod 0644 {unit} && systemctl --user daemon-reload && systemctl --user enable --now skein-agent",
                    unit = shq(unit)
                ),
                Some(cancel_rx),
                "enable systemd user service",
            )
            .await?;
            started = true;
            service_unit_path = Some(unit.to_owned());
        }
        NodeServiceMode::SystemdSystem => {
            let unit = unit_path
                .ok_or_else(|| SkeinError::internal("missing systemd system unit path"))?;
            let stage_unit = format!("{stage_dir}/skein-agent.service");
            upload(
                connection,
                local_unit,
                &stage_unit,
                MAX_CONFIG_BYTES,
                cancel_rx,
            )
            .await?;
            let install = format!(
                "sudo -n install -m 0644 {stage} {unit} && sudo -n systemctl daemon-reload && sudo -n systemctl enable --now skein-agent",
                stage = shq(&stage_unit),
                unit = shq(unit),
            );
            run_checked(
                connection,
                &install,
                Some(cancel_rx),
                "enable systemd system service",
            )
            .await?;
            started = true;
            service_unit_path = Some(unit.to_owned());
        }
    }
    let _ = unit_text;

    Ok(NodeDeployResult {
        host_id: params.host_id.clone(),
        node_name: params.node_name.clone(),
        service_mode: params.service_mode,
        remote_binary_path: bin_path.to_owned(),
        remote_config_path: config_path.to_owned(),
        remote_ca_path: ca_path.to_owned(),
        binary_sha256: preview.binary_sha256.clone(),
        binary_bytes: preview.binary_bytes,
        installed: true,
        started,
        service_unit_path,
        single_binary: false,
    })
}

pub(crate) async fn upload(
    connection: &SshConnection,
    local_path: &Path,
    remote_path: &str,
    max_bytes: u64,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<()> {
    let channel = tokio::select! {
        _ = &mut *cancel_rx => return Err(cancelled_error()),
        result = connection.open_sftp_channel() => result?,
    };
    let local = local_path.to_str().ok_or_else(|| {
        SkeinError::validation(format!("local path is not UTF-8: {}", local_path.display()))
    })?;
    let options = deploy_upload_options(max_bytes);
    let session_config = deploy_sftp_session_config();
    let mut progress = |_transferred: u64, _total: u64| {};
    sftp_put_with_session_config(
        channel,
        local,
        remote_path,
        options,
        session_config,
        Some(cancel_rx),
        &mut progress,
    )
    .await?;
    Ok(())
}

pub(crate) fn deploy_upload_options(max_bytes: u64) -> SftpTransferOptions {
    SftpTransferOptions {
        chunk_size_bytes: DEPLOY_UPLOAD_CHUNK_BYTES,
        max_bytes,
        verify: TransferVerifyMode::Size,
        resume: false,
        overwrite: true,
        rate_limit_bps: None,
    }
}

pub(crate) fn deploy_sftp_session_config() -> SftpSessionConfig {
    SftpSessionConfig {
        max_write_packet_len: DEPLOY_SFTP_MAX_WRITE_PACKET_LEN,
        max_concurrent_writes: DEPLOY_SFTP_MAX_CONCURRENT_WRITES,
        request_timeout_secs: DEPLOY_SFTP_REQUEST_TIMEOUT_SECS,
        ..SftpSessionConfig::default()
    }
}

pub(crate) async fn run_checked(
    connection: &SshConnection,
    command: &str,
    cancel: Option<&mut oneshot::Receiver<()>>,
    label: &str,
) -> SkeinResult<()> {
    let outcome = remote_exec(connection, command, cancel).await?;
    require_success(&outcome, label)
}

pub(crate) async fn remote_exec(
    connection: &SshConnection,
    command: &str,
    cancel: Option<&mut oneshot::Receiver<()>>,
) -> SkeinResult<skein_core::ssh::ExecOutcome> {
    let channel = connection.open_channel().await?;
    let limits = ExecLimits {
        encoding: EncodingSpec::parse("utf-8")?,
        max_output_bytes: MAX_EXEC_OUTPUT,
        timeout: Some(Duration::from_secs(180)),
    };
    match cancel {
        Some(cancel_rx) => {
            tokio::select! {
                _ = cancel_rx => Err(cancelled_error()),
                result = execute_channel(channel, command, limits, None) => result,
            }
        }
        None => execute_channel(channel, command, limits, None).await,
    }
}

async fn remote_exec_with_stdin(
    connection: &SshConnection,
    command: &str,
    cancel: Option<&mut oneshot::Receiver<()>>,
    input: Vec<u8>,
) -> SkeinResult<skein_core::ssh::ExecOutcome> {
    let channel = connection.open_channel().await?;
    let limits = ExecLimits {
        encoding: EncodingSpec::parse("utf-8")?,
        max_output_bytes: MAX_EXEC_OUTPUT,
        timeout: Some(Duration::from_secs(180)),
    };
    match cancel {
        Some(cancel_rx) => {
            tokio::select! {
                _ = cancel_rx => Err(cancelled_error()),
                result = execute_channel_with_input(channel, command, limits, None, Some(input)) => result,
            }
        }
        None => execute_channel_with_input(channel, command, limits, None, Some(input)).await,
    }
}

pub(crate) fn require_success(
    outcome: &skein_core::ssh::ExecOutcome,
    label: &str,
) -> SkeinResult<()> {
    if outcome.exit_status == Some(0) {
        return Ok(());
    }
    let stderr = outcome.stderr.trim();
    let detail = if stderr.is_empty() {
        outcome.stdout.trim().to_owned()
    } else {
        stderr.to_owned()
    };
    let detail: String = detail.chars().take(2000).collect();
    Err(SkeinError::unavailable(format!(
        "{label} failed (exit {:?}): {detail}",
        outcome.exit_status
    )))
}

fn write_local(path: &Path, contents: &str) -> SkeinResult<()> {
    std::fs::write(path, contents).map_err(|error| {
        SkeinError::internal(format!(
            "cannot write temp file {}: {error}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub(crate) fn sha256_file(path: &Path) -> SkeinResult<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| {
        SkeinError::validation(format!("cannot read {}: {error}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            SkeinError::validation(format!("cannot read {}: {error}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn shq(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn cancelled_error() -> SkeinError {
    SkeinError::new(ErrorCode::Cancelled, "node deployment cancelled")
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_network::crypto::CertificateAuthority;
    use skein_types::{DirectMode, HostId, NetworkId, NodeServiceMode};

    fn deploy_params(
        ca_cert_pem: String,
        ca_file: Option<String>,
        binary: &Path,
        single_binary: bool,
    ) -> NodeDeployParams {
        NodeDeployParams {
            host_id: HostId::new(),
            network_id: NetworkId::new(),
            node_name: "deploy-node".to_owned(),
            coordination_url: "quic://127.0.0.1:7443".to_owned(),
            relay_url: None,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            ca_cert_pem,
            ca_file,
            enrollment_token: "one-time-token".to_owned(),
            agent_binary_path: binary.display().to_string(),
            service_mode: NodeServiceMode::UserProcess,
            remote_bin_dir: None,
            direct_mode: DirectMode::Auto,
            enable_tun: true,
            force_install: false,
            wait: false,
            wait_timeout_ms: 30_000,
            single_binary,
            service_proxies: Vec::new(),
        }
    }

    #[test]
    fn deploy_accepts_local_ca_file_and_single_binary_flag() {
        let directory = tempfile::tempdir().unwrap();
        let ca = CertificateAuthority::generate("deploy-test-ca").unwrap();
        let ca_path = directory.path().join("ca.crt");
        std::fs::write(&ca_path, ca.cert_pem()).unwrap();
        let binary = directory.path().join("skein-agent");
        std::fs::write(&binary, b"\x7FELFfake-agent-binary").unwrap();

        let params = deploy_params(
            String::new(),
            Some(ca_path.display().to_string()),
            &binary,
            true,
        );
        let metadata = validate_deploy_request(&params).unwrap();
        assert_eq!(metadata.binary_bytes, 21);
        assert_eq!(metadata.ca_fingerprint_sha256.len(), 64);
        let preview = validate_deploy_params(&params).unwrap();
        assert_eq!(preview.ca_pem, ca.cert_pem());
        assert_eq!(preview.binary_sha256.len(), 64);
    }

    #[test]
    fn deploy_rejects_missing_ca_and_missing_binary() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("skein-agent");
        std::fs::write(&binary, b"\x7FELFfake-agent-binary").unwrap();
        let no_ca = deploy_params(String::new(), None, &binary, true);
        let error = validate_deploy_request(&no_ca).unwrap_err();
        assert!(error.message.contains("ca_cert_pem or ca_file"));

        let ca = CertificateAuthority::generate("deploy-test-ca").unwrap();
        let missing_binary = directory.path().join("missing-agent");
        let no_binary = deploy_params(ca.cert_pem().to_owned(), None, &missing_binary, true);
        let error = validate_deploy_request(&no_binary).unwrap_err();
        assert!(error.message.contains("agent binary"));
    }

    #[test]
    fn locate_agent_binary_accepts_explicit_file_and_rejects_missing() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("skein-agent");
        std::fs::write(&binary, b"\x7FELFfake-agent-binary").unwrap();
        assert_eq!(
            locate_agent_binary(Some(binary.to_str().unwrap()), None).unwrap(),
            binary
        );
        assert!(
            locate_agent_binary(Some("definitely-missing-skein-agent"), Some("linux")).is_err()
        );
    }

    #[test]
    fn locate_agent_binary_finds_bundled_linux_binary_and_rejects_wrong_platform() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let linux_dir = root.join("linux");
        std::fs::create_dir_all(&linux_dir).unwrap();
        let linux_agent = linux_dir.join("skein-agent");
        std::fs::write(&linux_agent, b"\x7FELFlinux-agent").unwrap();
        let windows_agent = root.join("skein-agent.exe");
        std::fs::write(&windows_agent, b"MZwindows-agent").unwrap();

        let lookup = BinaryLookup {
            label: "Agent",
            env_vars: &["SKEIN_AGENT_BIN"],
            stem: "skein-agent",
            target_platform: Some("linux"),
            explicit: None,
            param_name: "agent_binary_path",
            validate_size: validate_agent_binary,
        };
        let found =
            locate_platform_binary_in(&lookup, &[None], &[root.to_path_buf(), linux_dir.clone()])
                .unwrap();
        assert_eq!(found, linux_agent);

        let from_env =
            locate_platform_binary_in(&lookup, &[Some(linux_agent.clone())], &[root.to_path_buf()])
                .unwrap();
        assert_eq!(from_env, linux_agent);

        let mismatch = locate_platform_binary_in(
            &BinaryLookup {
                explicit: Some(windows_agent.to_str().unwrap()),
                ..lookup
            },
            &[None],
            &[root.to_path_buf()],
        )
        .unwrap_err();
        assert!(
            mismatch.message.contains("Windows PE"),
            "{}",
            mismatch.message
        );
        assert!(
            mismatch.message.contains("target platform is linux"),
            "{}",
            mismatch.message
        );

        let wrong_named = root.join("skein-agent");
        std::fs::write(&wrong_named, b"MZwindows-agent").unwrap();
        let missing =
            locate_platform_binary_in(&lookup, &[None], &[root.to_path_buf()]).unwrap_err();
        assert!(
            missing
                .message
                .contains("cannot locate a linux Agent binary"),
            "{}",
            missing.message
        );
        assert!(missing.message.contains("(windows)"), "{}", missing.message);
    }

    #[test]
    fn single_binary_rejects_non_linux_agent_binary() {
        let directory = tempfile::tempdir().unwrap();
        let ca = CertificateAuthority::generate("deploy-test-ca").unwrap();
        let binary = directory.path().join("skein-agent.exe");
        std::fs::write(&binary, b"MZfake-windows-agent").unwrap();
        let params = deploy_params(ca.cert_pem().to_owned(), None, &binary, true);
        let error = validate_deploy_request(&params).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(
            error.message.contains("Linux targets only"),
            "{}",
            error.message
        );
        assert!(error.message.contains("windows"), "{}", error.message);
    }

    #[test]
    fn detects_agent_binary_platforms_from_file_headers() {
        let directory = tempfile::tempdir().unwrap();
        let elf = directory.path().join("agent-linux");
        std::fs::write(&elf, b"\x7FELFlinux").unwrap();
        assert_eq!(detect_agent_binary_platform(&elf).unwrap(), "linux");

        let pe = directory.path().join("agent-windows.exe");
        std::fs::write(&pe, b"MZwindows").unwrap();
        assert_eq!(detect_agent_binary_platform(&pe).unwrap(), "windows");

        let macho = directory.path().join("agent-macos");
        std::fs::write(&macho, [0xCF_u8, 0xFA, 0xED, 0xFE, b'm', b'a', b'c']).unwrap();
        assert_eq!(detect_agent_binary_platform(&macho).unwrap(), "macos");

        let unknown = directory.path().join("agent-unknown");
        std::fs::write(&unknown, b"not-a-binary").unwrap();
        assert!(detect_agent_binary_platform(&unknown).is_err());
    }

    #[test]
    fn deploy_upload_uses_size_verification_and_tuned_sftp_session() {
        let options = deploy_upload_options(MAX_AGENT_BINARY_BYTES);
        assert_eq!(options.verify, TransferVerifyMode::Size);
        assert_eq!(options.chunk_size_bytes, 256 * 1024);
        assert!(!options.resume);
        assert!(options.overwrite);

        let session = deploy_sftp_session_config();
        assert!((128 * 1024..=256 * 1024).contains(&session.max_write_packet_len));
        assert!((32..=64).contains(&session.max_concurrent_writes));
        assert!((30..=60).contains(&session.request_timeout_secs));
        assert_eq!(
            session.max_packet_len,
            SftpSessionConfig::default().max_packet_len
        );
        assert_eq!(
            session.max_concurrent_reads,
            SftpSessionConfig::default().max_concurrent_reads
        );
    }
}
