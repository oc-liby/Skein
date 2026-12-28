//! Remote node deployment over an existing SSH host configuration.
//!
//! Reuses the M2 `SshEngine` (credentials, ProxyJump, SOCKS/HTTP proxy) and
//! SFTP transport. All steps are explicit: verify checksum, write config/CA,
//! perform token enrollment, install an optional systemd unit, then start the
//! regular Agent service. The enrollment token is staged as a 0600 file and
//! removed after use; it is never placed on a command line or in audit logs.

use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use skein_agent::install::linux_systemd_user_unit;
use skein_core::encoding::EncodingSpec;
use skein_core::sftp::{SftpTransferOptions, sftp_put};
use skein_core::ssh::{ExecLimits, SshConnection, SshEngine, execute_channel};
use skein_network::crypto::{parse_certificates_pem, random_hex};
use skein_types::{
    AgentConfig, ErrorCode, NodeDeployParams, NodeDeployResult, NodeServiceMode, ServerEndpoints,
    SkeinError, SkeinResult, TransferVerifyMode, validate_service_proxies,
};
use tokio::sync::oneshot;

const MAX_AGENT_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_EXEC_OUTPUT: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct DeployPreview {
    pub binary_bytes: u64,
    pub binary_sha256: String,
    pub ca_fingerprint_sha256: String,
}

#[derive(Debug, Clone)]
pub struct DeployRequestMetadata {
    pub binary_bytes: u64,
    pub ca_fingerprint_sha256: String,
}

/// Fast request-path validation that avoids hashing the whole Agent binary
/// before the RPC response returns. The full checksum is computed once inside
/// the background deployment operation.
pub fn validate_deploy_request(params: &NodeDeployParams) -> SkeinResult<DeployRequestMetadata> {
    let node_name = params.node_name.trim();
    if node_name.is_empty()
        || node_name.chars().count() > 64
        || node_name.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(
            "node_name must be 1-64 printable characters",
        ));
    }
    skein_agent::validate_endpoint_url("coordination_url", &params.coordination_url)?;
    if let Some(relay_url) = &params.relay_url {
        skein_agent::validate_endpoint_url("relay_url", relay_url)?;
    }
    if params.enrollment_token.is_empty()
        || params.enrollment_token.len() > 512
        || params.enrollment_token.chars().any(char::is_control)
    {
        return Err(SkeinError::validation(
            "enrollment_token must be a non-empty single-line token",
        ));
    }
    parse_certificates_pem(&params.ca_cert_pem)?;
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
    let metadata = std::fs::metadata(&params.agent_binary_path).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read agent binary {}: {error}",
            params.agent_binary_path
        ))
    })?;
    if !metadata.is_file() {
        return Err(SkeinError::validation(format!(
            "agent binary {} is not a regular file",
            params.agent_binary_path
        )));
    }
    if metadata.len() == 0 || metadata.len() > MAX_AGENT_BINARY_BYTES {
        return Err(SkeinError::validation(format!(
            "agent binary size {} bytes is outside 1..={MAX_AGENT_BINARY_BYTES}",
            metadata.len()
        )));
    }
    let ca_hash = hex::encode(Sha256::digest(params.ca_cert_pem.as_bytes()));
    Ok(DeployRequestMetadata {
        binary_bytes: metadata.len(),
        ca_fingerprint_sha256: ca_hash,
    })
}

pub fn validate_deploy_params(params: &NodeDeployParams) -> SkeinResult<DeployPreview> {
    let metadata = validate_deploy_request(params)?;
    let binary_sha256 = sha256_file(Path::new(&params.agent_binary_path))?;
    Ok(DeployPreview {
        binary_bytes: metadata.binary_bytes,
        binary_sha256,
        ca_fingerprint_sha256: metadata.ca_fingerprint_sha256,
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
    write_local(&local_ca, params.ca_cert_pem.trim())?;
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
    })
}

async fn upload(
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
    let options = SftpTransferOptions {
        chunk_size_bytes: 64 * 1024,
        max_bytes,
        verify: TransferVerifyMode::Sha256,
        resume: false,
        overwrite: true,
        rate_limit_bps: None,
    };
    let mut progress = |_transferred: u64, _total: u64| {};
    sftp_put(
        channel,
        local,
        remote_path,
        options,
        Some(cancel_rx),
        &mut progress,
    )
    .await?;
    Ok(())
}

async fn run_checked(
    connection: &SshConnection,
    command: &str,
    cancel: Option<&mut oneshot::Receiver<()>>,
    label: &str,
) -> SkeinResult<()> {
    let outcome = remote_exec(connection, command, cancel).await?;
    require_success(&outcome, label)
}

async fn remote_exec(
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

fn require_success(outcome: &skein_core::ssh::ExecOutcome, label: &str) -> SkeinResult<()> {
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

fn sha256_file(path: &Path) -> SkeinResult<String> {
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

fn shq(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn cancelled_error() -> SkeinError {
    SkeinError::new(ErrorCode::Cancelled, "node deployment cancelled")
}
