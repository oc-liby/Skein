//! One-click deployment of a Linux `skein-server` over an existing SSH host.
//!
//! The server is uploaded to the SSH user's `~/.local/bin/skein-server`,
//! initialized/started with `quickstart --json --background`, and only the
//! CA/admin certificate files are downloaded into the daemon data directory.
//! Private key contents never enter SQLite, audit logs, events or logs.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use skein_core::sftp::{SftpTransferOptions, sftp_get};
use skein_core::ssh::{SshConnection, SshEngine};
use skein_server::AdminClient;
use skein_types::{
    ErrorCode, Host, NetworkId, NetworkServerDeployParams, SkeinError, SkeinResult,
    TransferVerifyMode,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const MAX_SERVER_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SERVER_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct ServerDeployMetadata {
    pub binary_path: PathBuf,
    pub binary_bytes: u64,
    pub binary_arch: &'static str,
}

#[derive(Debug, Clone)]
pub(crate) struct ServerDeployPreview {
    pub binary_path: PathBuf,
    pub binary_bytes: u64,
    pub binary_arch: &'static str,
    pub binary_sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ServerQuickstartReport {
    pub data_dir: String,
    #[serde(default)]
    pub network_name: Option<String>,
    pub coordination_url: String,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub admin_listen: Option<String>,
    pub ca_cert_file: String,
    pub admin_cert_file: String,
    pub admin_key_file: String,
    pub admin_ca_file: String,
    pub network_id: String,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub log_file: Option<String>,
    #[serde(default)]
    pub ready: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct QuickstartEnvelope {
    ok: bool,
    #[serde(default)]
    result: Option<ServerQuickstartReport>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct DeployedServerFiles {
    pub report: ServerQuickstartReport,
    pub network_id: NetworkId,
    pub network_name: String,
    pub remote_binary_path: String,
    pub local_ca_file: String,
    pub local_admin_cert_file: String,
    pub local_admin_key_file: String,
    pub local_admin_ca_file: String,
}

pub(crate) fn validate_server_deploy_request(
    params: &NetworkServerDeployParams,
) -> SkeinResult<ServerDeployMetadata> {
    validate_deploy_fields(params)?;
    let binary_path = locate_server_binary(params.server_binary_path.as_deref())?;
    let (binary_arch, binary_bytes) = inspect_linux_server_elf(&binary_path)?;
    Ok(ServerDeployMetadata {
        binary_path,
        binary_bytes,
        binary_arch,
    })
}

pub(crate) fn validate_server_deploy_params(
    params: &NetworkServerDeployParams,
) -> SkeinResult<ServerDeployPreview> {
    let metadata = validate_server_deploy_request(params)?;
    let binary_sha256 = crate::deploy::sha256_file(&metadata.binary_path)?;
    Ok(ServerDeployPreview {
        binary_path: metadata.binary_path,
        binary_bytes: metadata.binary_bytes,
        binary_arch: metadata.binary_arch,
        binary_sha256,
    })
}

pub(crate) fn normalized_network_name(params: &NetworkServerDeployParams) -> String {
    params
        .network_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("default")
        .to_owned()
}

pub(crate) fn build_quickstart_command(
    remote_binary: &str,
    params: &NetworkServerDeployParams,
) -> String {
    let public_host = params.public_host.trim();
    let mut command = format!(
        "{} --json quickstart --background --public-host {} --network-name {}",
        crate::deploy::shq(remote_binary),
        crate::deploy::shq(public_host),
        crate::deploy::shq(&normalized_network_name(params))
    );
    if let Some(dir) = params
        .remote_data_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        command.push_str(" --data-dir ");
        command.push_str(&crate::deploy::shq(dir));
    }
    if let Some(port) = params.port {
        command.push_str(&format!(" --port {port}"));
    }
    if let Some(port) = params.relay_port {
        command.push_str(&format!(" --relay-port {port}"));
    }
    if params.force {
        command.push_str(" --force");
    }
    command
}

pub(crate) async fn deploy_server(
    engine: &SshEngine,
    host: &Host,
    params: &NetworkServerDeployParams,
    local_dir: &Path,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<DeployedServerFiles> {
    let preview = validate_server_deploy_params(params)?;
    let connection = tokio::select! {
        _ = &mut *cancel_rx => return Err(cancelled_error()),
        result = engine.connect(host) => result?,
    };
    let outcome =
        deploy_server_connected(&connection, params, &preview, local_dir, cancel_rx).await;
    connection.disconnect().await;
    if outcome.is_err() {
        let _ = remove_private_dir(local_dir);
    }
    outcome
}

async fn deploy_server_connected(
    connection: &SshConnection,
    params: &NetworkServerDeployParams,
    preview: &ServerDeployPreview,
    local_dir: &Path,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<DeployedServerFiles> {
    let os = crate::deploy::remote_exec(connection, "uname -s", Some(cancel_rx)).await?;
    crate::deploy::require_success(&os, "detect remote operating system")?;
    let remote_os = os.stdout.trim();
    if remote_os != "Linux" {
        return Err(SkeinError::validation(format!(
            "one-click server deployment supports Linux SSH targets only; remote host reported `{remote_os}`"
        )));
    }
    let arch_outcome = crate::deploy::remote_exec(connection, "uname -m", Some(cancel_rx)).await?;
    crate::deploy::require_success(&arch_outcome, "detect remote architecture")?;
    let remote_arch = normalize_remote_arch(arch_outcome.stdout.trim()).ok_or_else(|| {
        SkeinError::validation(format!(
            "unsupported remote Linux architecture `{}`; supported: x86_64, aarch64",
            arch_outcome.stdout.trim()
        ))
    })?;
    if remote_arch != preview.binary_arch {
        return Err(SkeinError::validation(format!(
            "skein-server binary architecture {} does not match remote Linux host architecture {}; select a matching Linux binary",
            preview.binary_arch, remote_arch
        )));
    }

    let home_outcome =
        crate::deploy::remote_exec(connection, "printf '%s' \"$HOME\"", Some(cancel_rx)).await?;
    crate::deploy::require_success(&home_outcome, "resolve remote home directory")?;
    let home = home_outcome.stdout.trim();
    if !home.starts_with('/') || home.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(SkeinError::unavailable(format!(
            "remote home directory is not a safe absolute path: {home}"
        )));
    }
    let bin_dir = format!("{home}/.local/bin");
    let remote_binary_path = format!("{bin_dir}/skein-server");
    let nonce = skein_network::crypto::random_hex(6);
    let temp_remote = format!("{bin_dir}/.skein-server-{nonce}");

    crate::deploy::run_checked(
        connection,
        &format!(
            "mkdir -p {} && chmod 700 {}",
            crate::deploy::shq(&bin_dir),
            crate::deploy::shq(&bin_dir)
        ),
        Some(cancel_rx),
        "create remote bin directory",
    )
    .await?;
    crate::deploy::upload(
        connection,
        &preview.binary_path,
        &temp_remote,
        MAX_SERVER_BINARY_BYTES,
        cancel_rx,
    )
    .await?;
    let checksum = crate::deploy::remote_exec(
        connection,
        &format!(
            "chmod 755 {temp} && sha256sum {temp}",
            temp = crate::deploy::shq(&temp_remote)
        ),
        Some(cancel_rx),
    )
    .await?;
    crate::deploy::require_success(&checksum, "verify server binary checksum")?;
    let remote_sha = checksum
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or_default();
    if remote_sha != preview.binary_sha256 {
        let _ = crate::deploy::remote_exec(
            connection,
            &format!("rm -f {}", crate::deploy::shq(&temp_remote)),
            None,
        )
        .await;
        return Err(SkeinError::new(
            ErrorCode::IntegrityMismatch,
            format!(
                "remote skein-server checksum mismatch: expected {}, got {remote_sha}",
                preview.binary_sha256
            ),
        ));
    }
    crate::deploy::run_checked(
        connection,
        &format!(
            "mv -f {temp} {bin}",
            temp = crate::deploy::shq(&temp_remote),
            bin = crate::deploy::shq(&remote_binary_path)
        ),
        Some(cancel_rx),
        "install server binary",
    )
    .await?;

    let quickstart_command = build_quickstart_command(&remote_binary_path, params);
    let quickstart =
        crate::deploy::remote_exec(connection, &quickstart_command, Some(cancel_rx)).await?;
    crate::deploy::require_success(&quickstart, "run skein-server quickstart")?;
    let report = parse_quickstart_output(&quickstart.stdout)?;
    if !report.background {
        return Err(SkeinError::unavailable(
            "skein-server quickstart did not detach into background mode",
        ));
    }
    let pid = validate_quickstart_process(&report)?;
    let alive =
        crate::deploy::remote_exec(connection, &format!("kill -0 {pid}"), Some(cancel_rx)).await?;
    if alive.exit_status != Some(0) {
        let log_file = report.log_file.as_deref().unwrap_or("(not reported)");
        let detail = alive.stderr.trim();
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(SkeinError::unavailable(format!(
            "skein-server background process (pid {pid}) is not running after quickstart; check remote log {log_file}{detail}"
        )));
    }
    let network_id = NetworkId::parse(report.network_id.trim()).map_err(|error| {
        SkeinError::validation(format!("invalid quickstart network id: {error}"))
    })?;
    let network_name = report
        .network_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| normalized_network_name(params));
    validate_remote_report_reference(&report.ca_cert_file, "ca.crt", &report.data_dir)?;
    validate_remote_report_reference(&report.admin_cert_file, "admin.crt", &report.data_dir)?;
    validate_remote_report_reference(&report.admin_key_file, "admin.key", &report.data_dir)?;
    validate_remote_report_reference(&report.admin_ca_file, "admin-ca.crt", &report.data_dir)?;

    create_private_dir(local_dir)?;
    let local_ca = local_dir.join("ca.crt");
    let local_admin_cert = local_dir.join("admin.crt");
    let local_admin_key = local_dir.join("admin.key");
    let local_admin_ca = local_dir.join("admin-ca.crt");
    download_private_file(connection, &report.ca_cert_file, &local_ca, cancel_rx).await?;
    download_private_file(
        connection,
        &report.admin_cert_file,
        &local_admin_cert,
        cancel_rx,
    )
    .await?;
    download_private_file(
        connection,
        &report.admin_key_file,
        &local_admin_key,
        cancel_rx,
    )
    .await?;
    download_private_file(
        connection,
        &report.admin_ca_file,
        &local_admin_ca,
        cancel_rx,
    )
    .await?;

    Ok(DeployedServerFiles {
        report,
        network_id,
        network_name,
        remote_binary_path,
        local_ca_file: local_ca.display().to_string(),
        local_admin_cert_file: local_admin_cert.display().to_string(),
        local_admin_key_file: local_admin_key.display().to_string(),
        local_admin_ca_file: local_admin_ca.display().to_string(),
    })
}

pub(crate) fn admin_endpoint_from_report(
    report: &ServerQuickstartReport,
) -> SkeinResult<(String, u16)> {
    let raw = report
        .admin_listen
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SkeinError::validation("quickstart report did not include an admin listener")
        })?;
    let (host, port) = raw.rsplit_once(':').ok_or_else(|| {
        SkeinError::validation(format!(
            "invalid admin listener in quickstart report: {raw}"
        ))
    })?;
    let port: u16 = port.parse().map_err(|_| {
        SkeinError::validation(format!(
            "invalid admin listener port in quickstart report: {raw}"
        ))
    })?;
    let host = host.trim_matches(['[', ']']).trim();
    if host.is_empty() || port == 0 {
        return Err(SkeinError::validation(format!(
            "invalid admin listener in quickstart report: {raw}"
        )));
    }
    Ok((host.to_owned(), port))
}

fn validate_quickstart_process(report: &ServerQuickstartReport) -> SkeinResult<u32> {
    let log_file = report.log_file.as_deref().unwrap_or("(not reported)");
    match report.ready {
        Some(true) => {}
        Some(false) => {
            return Err(SkeinError::unavailable(format!(
                "skein-server quickstart started but never became ready; check remote log {log_file}"
            )));
        }
        None => {
            return Err(SkeinError::unavailable(format!(
                "skein-server quickstart did not report readiness; check remote log {log_file}"
            )));
        }
    }
    let pid = report.pid.ok_or_else(|| {
        SkeinError::unavailable("skein-server quickstart did not report a background process id")
    })?;
    if pid == 0 {
        return Err(SkeinError::unavailable(
            "skein-server quickstart reported invalid background process id 0",
        ));
    }
    Ok(pid)
}

pub(crate) async fn verify_deployed_admin_access(
    admin_url: &str,
    admin_cert_file: &str,
    admin_key_file: &str,
    admin_ca_file: &str,
) -> SkeinResult<()> {
    AdminClient::list_nodes(
        admin_url,
        admin_cert_file,
        admin_key_file,
        admin_ca_file,
    )
    .await
    .map(|_| ())
    .map_err(|error| {
        SkeinError::unavailable(format!(
            "deployed server admin verification failed (the new instance may not be running or another server answered): {}",
            error.message
        ))
    })
}

pub(crate) async fn start_local_admin_tunnel(
    connection: Arc<SshConnection>,
    remote_host: &str,
    remote_port: u16,
    preferred_local_port: Option<u16>,
) -> SkeinResult<(u16, tokio::task::JoinHandle<()>)> {
    let probe = connection
        .open_direct_tcpip(remote_host, remote_port)
        .await?;
    drop(probe);
    let listener = match preferred_local_port.filter(|port| *port != 0) {
        Some(port) => match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot bind local server admin tunnel: {error}"
                    ))
                })?,
        },
        None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| {
                SkeinError::unavailable(format!("cannot bind local server admin tunnel: {error}"))
            })?,
    };
    let local_port = listener
        .local_addr()
        .map_err(|error| {
            SkeinError::unavailable(format!("cannot read tunnel local port: {error}"))
        })?
        .port();
    let remote_host = remote_host.to_owned();
    let task = tokio::spawn(async move {
        loop {
            let (mut local, _) = match listener.accept().await {
                Ok(value) => value,
                Err(_) => break,
            };
            let connection = Arc::clone(&connection);
            let remote_host = remote_host.clone();
            tokio::spawn(async move {
                let channel = match connection
                    .open_direct_tcpip(&remote_host, remote_port)
                    .await
                {
                    Ok(channel) => channel,
                    Err(_) => return,
                };
                let mut remote = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
            });
        }
    });
    Ok((local_port, task))
}

fn parse_quickstart_output(stdout: &str) -> SkeinResult<ServerQuickstartReport> {
    let envelope: QuickstartEnvelope = serde_json::from_str(stdout.trim()).map_err(|error| {
        SkeinError::unavailable(format!("invalid skein-server quickstart JSON: {error}"))
    })?;
    if !envelope.ok {
        let message = envelope
            .error
            .and_then(|value| {
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "quickstart reported ok=false".to_owned());
        return Err(SkeinError::unavailable(format!(
            "skein-server quickstart failed: {message}"
        )));
    }
    envelope.result.ok_or_else(|| {
        SkeinError::unavailable("skein-server quickstart response had no result payload")
    })
}

fn validate_deploy_fields(params: &NetworkServerDeployParams) -> SkeinResult<()> {
    let name = params.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(SkeinError::validation(
            "name must be a non-empty single-line string of at most 128 characters",
        ));
    }
    let public_host = params.public_host.trim();
    if public_host.is_empty()
        || public_host.chars().count() > 255
        || public_host
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SkeinError::validation(
            "public_host must be a single hostname or IP address without whitespace",
        ));
    }
    if let Some(network_name) = params.network_name.as_deref().map(str::trim)
        && (!network_name.is_empty()
            && (network_name.chars().count() > 200 || network_name.chars().any(char::is_control)))
    {
        return Err(SkeinError::validation(
            "network_name must be a single-line string of at most 200 characters",
        ));
    }
    if let Some(dir) = params
        .remote_data_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && (!dir.starts_with('/')
            || dir.chars().any(|ch| ch == '\0' || ch.is_control())
            || dir.split('/').any(|part| part == ".."))
    {
        return Err(SkeinError::validation(
            "remote_data_dir must be an absolute POSIX path without `..`",
        ));
    }
    if params.port == Some(0) || params.relay_port == Some(0) {
        return Err(SkeinError::validation(
            "server ports must be between 1 and 65535",
        ));
    }
    if let (Some(port), Some(relay_port)) = (params.port, params.relay_port)
        && port == relay_port
    {
        return Err(SkeinError::validation(
            "coordination port and relay port must be different",
        ));
    }
    Ok(())
}

fn locate_server_binary(explicit: Option<&str>) -> SkeinResult<PathBuf> {
    crate::deploy::locate_platform_binary(&crate::deploy::BinaryLookup {
        label: "skein-server",
        env_vars: &["SKEIN_SERVER_BIN", "VELA_SERVER_BIN"],
        stem: "skein-server",
        target_platform: Some("linux"),
        explicit,
        param_name: "server_binary_path",
        validate_size: validate_server_binary_file,
    })
}

fn validate_server_binary_file(path: &Path) -> SkeinResult<PathBuf> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read skein-server binary {}: {error}",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(SkeinError::validation(format!(
            "skein-server binary {} is not a regular file",
            path.display()
        )));
    }
    if metadata.len() == 0 || metadata.len() > MAX_SERVER_BINARY_BYTES {
        return Err(SkeinError::validation(format!(
            "skein-server binary size {} bytes is outside 1..={MAX_SERVER_BINARY_BYTES}",
            metadata.len()
        )));
    }
    Ok(path.to_path_buf())
}

fn inspect_linux_server_elf(path: &Path) -> SkeinResult<(&'static str, u64)> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read skein-server binary {}: {error}",
            path.display()
        ))
    })?;
    let metadata = file.metadata().map_err(|error| {
        SkeinError::validation(format!(
            "cannot stat skein-server binary {}: {error}",
            path.display()
        ))
    })?;
    let mut header = [0_u8; 20];
    let header_len = file.read(&mut header).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read ELF header from {}: {error}",
            path.display()
        ))
    })?;
    let header = &header[..header_len];
    if header.starts_with(b"MZ") {
        return Err(SkeinError::validation(format!(
            "skein-server binary {} is a Windows PE executable; Linux VPS deployment requires a Linux ELF binary",
            path.display()
        )));
    }
    if header.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || header.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
    {
        return Err(SkeinError::validation(format!(
            "skein-server binary {} is a macOS Mach-O executable; Linux VPS deployment requires a Linux ELF binary",
            path.display()
        )));
    }
    if !header.starts_with(b"\x7fELF") {
        return Err(SkeinError::validation(format!(
            "skein-server binary {} is not a Linux ELF executable",
            path.display()
        )));
    }
    if header.len() < 20 {
        return Err(SkeinError::validation(format!(
            "truncated ELF header in {}",
            path.display()
        )));
    }
    if header[4] != 2 || header[5] != 1 {
        return Err(SkeinError::validation(format!(
            "skein-server binary {} must be a 64-bit little-endian ELF executable",
            path.display()
        )));
    }
    let machine = u16::from_le_bytes([header[18], header[19]]);
    let arch = match machine {
        0x3e => "x86_64",
        0xb7 => "aarch64",
        _ => {
            return Err(SkeinError::validation(format!(
                "unsupported ELF architecture 0x{machine:04x} in {}; supported targets: x86_64, aarch64",
                path.display()
            )));
        }
    };
    Ok((arch, metadata.len()))
}

fn normalize_remote_arch(value: &str) -> Option<&'static str> {
    match value.trim() {
        "x86_64" | "amd64" => Some("x86_64"),
        "aarch64" | "arm64" => Some("aarch64"),
        _ => None,
    }
}

fn validate_remote_report_reference(
    remote_path: &str,
    expected_name: &str,
    data_dir: &str,
) -> SkeinResult<()> {
    if !remote_path.starts_with('/') || remote_path.chars().any(|ch| ch == '\0' || ch.is_control())
    {
        return Err(SkeinError::validation(format!(
            "quickstart report contained an unsafe remote file path: {remote_path}"
        )));
    }
    let (parent, name) = remote_path.rsplit_once('/').ok_or_else(|| {
        SkeinError::validation(format!(
            "quickstart report contained an invalid remote file path: {remote_path}"
        ))
    })?;
    if name != expected_name
        || parent.trim_end_matches('/') != data_dir.trim().trim_end_matches('/')
    {
        return Err(SkeinError::validation(format!(
            "quickstart report file {remote_path} is outside data directory or has an unexpected name"
        )));
    }
    Ok(())
}

async fn download_private_file(
    connection: &SshConnection,
    remote_path: &str,
    local_path: &Path,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> SkeinResult<()> {
    let local = local_path.to_str().ok_or_else(|| {
        SkeinError::validation(format!(
            "local destination path is not UTF-8: {}",
            local_path.display()
        ))
    })?;
    let channel = tokio::select! {
        _ = &mut *cancel_rx => return Err(cancelled_error()),
        result = connection.open_sftp_channel() => result?,
    };
    let options = SftpTransferOptions {
        chunk_size_bytes: 64 * 1024,
        max_bytes: MAX_SERVER_CONFIG_BYTES,
        verify: TransferVerifyMode::Sha256,
        resume: false,
        overwrite: true,
        rate_limit_bps: None,
    };
    let mut progress = |_transferred: u64, _total: u64| {};
    sftp_get(
        channel,
        remote_path,
        local,
        options,
        Some(cancel_rx),
        &mut progress,
    )
    .await?;
    set_private_file(local_path)?;
    Ok(())
}

fn create_private_dir(path: &Path) -> SkeinResult<()> {
    std::fs::create_dir_all(path).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create server data directory {}: {error}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| {
                SkeinError::internal(format!(
                    "cannot protect server data directory {}: {error}",
                    path.display()
                ))
            },
        )?;
    }
    Ok(())
}

fn set_private_file(path: &Path) -> SkeinResult<()> {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                SkeinError::internal(format!(
                    "cannot protect server credential file {}: {error}",
                    path.display()
                ))
            },
        )?;
    }
    Ok(())
}

fn remove_private_dir(path: &Path) -> SkeinResult<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SkeinError::internal(format!(
            "cannot clean server data directory {}: {error}",
            path.display()
        ))),
    }
}

fn cancelled_error() -> SkeinError {
    SkeinError::new(ErrorCode::Cancelled, "server deployment cancelled")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_params(binary: &Path) -> NetworkServerDeployParams {
        NetworkServerDeployParams {
            host_id: skein_types::HostId::new(),
            name: "edge".to_owned(),
            public_host: "vpn.example.com".to_owned(),
            network_name: Some("office".to_owned()),
            server_binary_path: Some(binary.display().to_string()),
            remote_data_dir: Some("/var/lib/skein-server".to_owned()),
            port: Some(7443),
            relay_port: Some(7444),
            force: false,
            wait: false,
            wait_timeout_ms: 30_000,
        }
    }

    fn write_elf(path: &Path, machine: u16) {
        let mut bytes = vec![0_u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn quickstart_report(ready: Option<bool>, pid: Option<u32>) -> ServerQuickstartReport {
        ServerQuickstartReport {
            data_dir: "/var/lib/skein-server".to_owned(),
            network_name: Some("office".to_owned()),
            coordination_url: "quic://vpn.example.com:7443".to_owned(),
            relay_url: Some("quic://vpn.example.com:7444".to_owned()),
            admin_listen: Some("127.0.0.1:7445".to_owned()),
            ca_cert_file: "/var/lib/skein-server/ca.crt".to_owned(),
            admin_cert_file: "/var/lib/skein-server/admin.crt".to_owned(),
            admin_key_file: "/var/lib/skein-server/admin.key".to_owned(),
            admin_ca_file: "/var/lib/skein-server/admin-ca.crt".to_owned(),
            network_id: "net_00000000000000000000000000000001".to_owned(),
            background: true,
            pid,
            log_file: Some("/var/lib/skein-server/skein-server.log".to_owned()),
            ready,
        }
    }

    #[test]
    fn quickstart_process_validation_requires_ready_live_pid() {
        assert_eq!(
            validate_quickstart_process(&quickstart_report(Some(true), Some(4321))).unwrap(),
            4321
        );
        let error =
            validate_quickstart_process(&quickstart_report(Some(false), Some(4321))).unwrap_err();
        assert!(
            error.message.contains("never became ready"),
            "{}",
            error.message
        );
        let error = validate_quickstart_process(&quickstart_report(None, Some(4321))).unwrap_err();
        assert!(
            error.message.contains("did not report readiness"),
            "{}",
            error.message
        );
        let error = validate_quickstart_process(&quickstart_report(Some(true), None)).unwrap_err();
        assert!(error.message.contains("process id"), "{}", error.message);
        let error =
            validate_quickstart_process(&quickstart_report(Some(true), Some(0))).unwrap_err();
        assert!(
            error.message.contains("invalid background process id 0"),
            "{}",
            error.message
        );
    }

    #[test]
    fn validates_linux_elf_architectures_and_rejects_other_platforms() {
        let directory = tempfile::tempdir().unwrap();
        let x64 = directory.path().join("skein-server-x64");
        write_elf(&x64, 0x3e);
        let metadata = validate_server_deploy_request(&test_params(&x64)).unwrap();
        assert_eq!(metadata.binary_arch, "x86_64");
        assert_eq!(metadata.binary_bytes, 64);

        let arm = directory.path().join("skein-server-arm");
        write_elf(&arm, 0xb7);
        assert_eq!(
            validate_server_deploy_request(&test_params(&arm))
                .unwrap()
                .binary_arch,
            "aarch64"
        );

        let pe = directory.path().join("skein-server.exe");
        std::fs::write(&pe, b"MZfake-windows-binary").unwrap();
        let error = validate_server_deploy_request(&test_params(&pe)).unwrap_err();
        assert!(error.message.contains("Windows PE"));

        let macho = directory.path().join("skein-server-macos");
        std::fs::write(&macho, [0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]).unwrap();
        let error = validate_server_deploy_request(&test_params(&macho)).unwrap_err();
        assert!(error.message.contains("Mach-O"));
    }

    #[test]
    fn validates_public_host_ports_and_remote_data_dir() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("skein-server");
        write_elf(&binary, 0x3e);
        let mut params = test_params(&binary);
        params.public_host = "bad host".to_owned();
        assert_eq!(
            validate_server_deploy_request(&params).unwrap_err().code,
            ErrorCode::ValidationFailed
        );
        let mut params = test_params(&binary);
        params.port = Some(7444);
        params.relay_port = Some(7444);
        assert!(validate_server_deploy_request(&params).is_err());
        let mut params = test_params(&binary);
        params.remote_data_dir = Some("../relative".to_owned());
        assert!(validate_server_deploy_request(&params).is_err());
    }

    #[test]
    fn locate_server_binary_finds_bundled_linux_subdirectory_and_checks_headers() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let linux_dir = root.join("linux");
        std::fs::create_dir_all(&linux_dir).unwrap();
        let linux_server = linux_dir.join("skein-server");
        write_elf(&linux_server, 0x3e);
        let windows_server = root.join("skein-server.exe");
        std::fs::write(&windows_server, b"MZfake-windows-binary").unwrap();

        let lookup = crate::deploy::BinaryLookup {
            label: "skein-server",
            env_vars: &["SKEIN_SERVER_BIN"],
            stem: "skein-server",
            target_platform: Some("linux"),
            explicit: None,
            param_name: "server_binary_path",
            validate_size: validate_server_binary_file,
        };
        let found = crate::deploy::locate_platform_binary_in(
            &lookup,
            &[None],
            &[root.to_path_buf(), linux_dir],
        )
        .unwrap();
        assert_eq!(found, linux_server);

        let mismatch = crate::deploy::locate_platform_binary_in(
            &crate::deploy::BinaryLookup {
                explicit: Some(windows_server.to_str().unwrap()),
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
    }

    #[test]
    fn quickstart_command_and_report_path_checks_are_strict() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("skein-server");
        write_elf(&binary, 0x3e);
        let command =
            build_quickstart_command("/home/ops/.local/bin/skein-server", &test_params(&binary));
        assert!(command.contains("--json quickstart --background"));
        assert!(command.contains("--public-host 'vpn.example.com'"));
        assert!(command.contains("--network-name 'office'"));
        assert!(command.contains("--data-dir '/var/lib/skein-server'"));
        assert!(command.contains("--port 7443 --relay-port 7444"));

        assert!(
            validate_remote_report_reference(
                "/var/lib/skein-server/admin.key",
                "admin.key",
                "/var/lib/skein-server",
            )
            .is_ok()
        );
        assert!(
            validate_remote_report_reference("/etc/shadow", "admin.key", "/var/lib/skein-server",)
                .is_err()
        );
        assert!(
            validate_remote_report_reference(
                "/var/lib/skein-server/../admin.key",
                "admin.key",
                "/var/lib/skein-server",
            )
            .is_err()
        );

        let report = parse_quickstart_output(
            r#"{
              "ok": true,
              "result": {
                "data_dir": "/var/lib/skein-server",
                "network_name": "office",
                "coordination_url": "quic://vpn.example.com:7443",
                "relay_url": "quic://vpn.example.com:7444",
                "admin_listen": "127.0.0.1:7445",
                "ca_cert_file": "/var/lib/skein-server/ca.crt",
                "admin_cert_file": "/var/lib/skein-server/admin.crt",
                "admin_key_file": "/var/lib/skein-server/admin.key",
                "admin_ca_file": "/var/lib/skein-server/admin-ca.crt",
                "network_id": "net_00000000000000000000000000000001",
                "background": true,
                "ready": true
              }
            }"#,
        )
        .unwrap();
        assert_eq!(report.network_name.as_deref(), Some("office"));
        assert_eq!(
            admin_endpoint_from_report(&report).unwrap(),
            ("127.0.0.1".to_owned(), 7445)
        );
    }
}
