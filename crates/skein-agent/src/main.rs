//! `skein-agent` target-machine node Agent CLI.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use base64::Engine as _;
use clap::{Parser, Subcommand};
use serde_json::json;
use skein_agent::background::{
    clear_stale_pid, default_data_dir, log_file, pid_file, prepare_log_file, process_alive,
    remove_pid_if_matches, stop_file, terminate_process, wait_for_process_exit, write_pid,
};
use skein_agent::identity::{EnrolledState, NodeFiles};
use skein_agent::{
    NodeRuntimeConfig, enroll_agent, error_json, example_config, load_config,
    render_install_command, snapshot, start_node, validate_agent_config,
};
use skein_network::crypto::parse_certificates_pem;
use skein_network::protocol::ClientRuntimeConfig;
use skein_types::{
    AgentConfig, DirectMode, ErrorCode, LoopbackServiceProxy, NetworkId, NodeInstallCommandParams,
    ServerEndpoints, SkeinError, SkeinResult, version::VERSION,
};

#[derive(Debug, Parser)]
#[command(
    name = "skein-agent",
    version,
    about = "Skein virtual-LAN node Agent (regular outbound-connecting node service)"
)]
struct Args {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate an explicit agent configuration file.
    Check {
        #[arg(long)]
        config: PathBuf,
    },
    /// Print the persisted node snapshot from enrollment material.
    Status(StatusArgs),
    /// Print an example configuration with user-supplied server endpoints.
    ExampleConfig,
    /// Enroll this node once using a short-lived registration token.
    Enroll(EnrollArgs),
    /// Run the node Agent (enrolls first when a token is supplied).
    Run(RunArgs),
    /// Stop a background Agent process gracefully.
    Stop(StopArgs),
    /// Generate an explicit installation command and service definition.
    #[command(name = "install-command")]
    Install(InstallArgs),
}

#[derive(Debug, Parser)]
struct StatusArgs {
    /// Legacy config file. Optional when --data-dir (or the default) is used.
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long = "data-dir")]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct StopArgs {
    #[arg(long = "data-dir")]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long = "timeout-ms", default_value_t = 10_000)]
    timeout_ms: u64,
}

#[derive(Debug, Parser)]
struct EnrollArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    token: Option<String>,
    #[arg(long)]
    token_file: Option<PathBuf>,
    #[arg(long)]
    token_stdin: bool,
    #[arg(long)]
    ca_file: Option<PathBuf>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    no_tun: bool,
}

#[derive(Debug, Parser, Clone)]
struct RunArgs {
    /// Existing JSON config file. Omit to run directly from the flags below.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Coordination server URL (alias: --coordination-url).
    #[arg(long = "server", alias = "coordination-url")]
    server: Option<String>,
    /// Relay server URL (alias: --relay-url).
    #[arg(long = "relay", alias = "relay-url")]
    relay: Option<String>,
    #[arg(long = "failover-coordination-url")]
    failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    failover_relay_urls: Vec<String>,
    #[arg(long = "network-id")]
    network_id: Option<String>,
    #[arg(long = "node-name")]
    node_name: Option<String>,
    #[arg(long)]
    token: Option<String>,
    #[arg(long)]
    token_file: Option<PathBuf>,
    #[arg(long)]
    token_stdin: bool,
    #[arg(long)]
    ca_file: Option<PathBuf>,
    /// Base64-encoded PEM CA certificate for single-binary one-liners.
    #[arg(long = "ca-pem-base64")]
    ca_pem_base64: Option<String>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    no_tun: bool,
    #[arg(long)]
    relay_only: bool,
    #[arg(long)]
    interface_name: Option<String>,
    #[arg(long)]
    listen_port: Option<u16>,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    service_proxies: Vec<String>,
    /// Detach immediately; logs go to <data-dir>/logs/agent.log.
    #[arg(long)]
    background: bool,
    /// Internal flag used by the background launcher.
    #[arg(long = "__background-child", hide = true)]
    background_child: bool,
}

#[derive(Debug, Parser)]
struct InstallArgs {
    #[arg(long)]
    coordination_url: String,
    #[arg(long)]
    relay_url: Option<String>,
    #[arg(long = "failover-coordination-url")]
    failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    failover_relay_urls: Vec<String>,
    #[arg(long)]
    network_id: NetworkId,
    #[arg(long)]
    node_name: String,
    #[arg(long)]
    token: String,
    #[arg(long)]
    ca_file: PathBuf,
    #[arg(long, default_value = "skein-agent")]
    agent_binary: String,
    #[arg(long)]
    platform: Option<String>,
    #[arg(long, default_value = "system")]
    service_mode: String,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    service_proxies: Vec<String>,
}

fn main() {
    init_tracing();
    tracing::info!(version = VERSION, "skein-agent starting");
    let args = Args::parse();
    std::process::exit(run(args));
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn run(args: Args) -> i32 {
    let json_output = args.json;
    match args.command {
        Command::ExampleConfig => {
            let example = example_config();
            if !json_output {
                eprintln!(
                    "Example Skein agent configuration (replace endpoints and network_id before use); JSON written to stdout"
                );
            }
            println!("{}", serde_json::to_string_pretty(&example).unwrap());
            0
        }
        Command::Check { config } => match load_config(&config) {
            Ok(config) => {
                if json_output {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "valid": true,
                            "agent_version": VERSION,
                            "network_id": config.network_id,
                            "node_name": config.node_name,
                            "server": config.server,
                            "capabilities": config.capabilities,
                            "direct_mode": config.direct_mode,
                            "service_proxies": config.service_proxies,
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Agent config OK: node={} network={} coordination={} relay={} mode={:?}",
                        config.node_name,
                        config.network_id,
                        config.server.coordination_url,
                        config.server.relay_url.as_deref().unwrap_or("(none)"),
                        config.direct_mode
                    );
                }
                0
            }
            Err(error) => emit_error(json_output, error),
        },
        Command::Status(status) => run_status(status, json_output),
        Command::Enroll(args) => match run_enroll(args) {
            Ok(enrolled) => {
                if json_output {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "result": {
                                "node_id": enrolled.node_id,
                                "network_id": enrolled.network_id,
                                "tenant_id": enrolled.tenant_id,
                                "node_name": enrolled.node_name,
                                "virtual_ip": enrolled.virtual_ip,
                                "network": enrolled.network,
                                "server_role": enrolled.server_role,
                                "cert_not_after": enrolled.cert_not_after,
                            }
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Enrolled node {} ({})",
                        enrolled.node_name, enrolled.node_id
                    );
                    println!("Virtual IP: {}", enrolled.virtual_ip);
                    println!(
                        "Network: {} ({})  server role: {:?}",
                        enrolled.network.network_id, enrolled.network.cidr, enrolled.server_role
                    );
                    println!("Certificate expires: {}", enrolled.cert_not_after);
                }
                0
            }
            Err(error) => emit_error(json_output, error),
        },
        Command::Run(args) => run_agent(args, json_output),
        Command::Stop(stop) => run_stop(stop, json_output),
        Command::Install(args) => run_install_command(args, json_output),
    }
}

fn resolve_token(
    token: Option<String>,
    token_file: Option<PathBuf>,
    token_stdin: bool,
) -> SkeinResult<String> {
    if let Some(token) = token {
        let token = token.trim();
        if token.is_empty() {
            return Err(SkeinError::validation("--token must not be empty"));
        }
        return Ok(token.to_owned());
    }
    if let Some(path) = token_file {
        let contents = std::fs::read_to_string(&path).map_err(|error| {
            SkeinError::validation(format!(
                "cannot read token file {}: {error}",
                path.display()
            ))
        })?;
        let token = contents.trim().to_owned();
        if token.is_empty() {
            return Err(SkeinError::validation("token file is empty"));
        }
        return Ok(token);
    }
    if token_stdin {
        let mut token = String::new();
        std::io::stdin()
            .read_to_string(&mut token)
            .map_err(|error| {
                SkeinError::unavailable(format!("cannot read token from stdin: {error}"))
            })?;
        let token = token.trim().to_owned();
        if token.is_empty() {
            return Err(SkeinError::validation("stdin enrollment token is empty"));
        }
        return Ok(token);
    }
    if let Some(token) = enrollment_token_from_env() {
        return Ok(token);
    }
    Err(SkeinError::validation(
        "enrollment token is required (--token, --token-file, --token-stdin, or SKEIN_ENROLL_TOKEN)",
    ))
}

fn enrollment_token_from_env() -> Option<String> {
    ["SKEIN_ENROLL_TOKEN", "VELA_ENROLL_TOKEN"]
        .into_iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|token| token.trim().to_owned())
                .filter(|token| !token.is_empty())
        })
}

fn resolve_ca_file(
    explicit: Option<PathBuf>,
    config: &skein_types::AgentConfig,
) -> SkeinResult<String> {
    let path = explicit
        .or_else(|| config.ca_file.as_ref().map(PathBuf::from))
        .ok_or_else(|| {
            SkeinError::validation("server CA file is required (--ca-file or agent config ca_file)")
        })?;
    std::fs::read_to_string(&path).map_err(|error| {
        SkeinError::validation(format!("cannot read CA file {}: {error}", path.display()))
    })
}

fn effective_config(
    mut config: skein_types::AgentConfig,
    data_dir: Option<PathBuf>,
    relay_only: bool,
    interface_name: Option<String>,
    listen_port: Option<u16>,
    service_proxies: &[String],
) -> SkeinResult<skein_types::AgentConfig> {
    if let Some(data_dir) = data_dir {
        config.data_dir = Some(data_dir.display().to_string());
    }
    if relay_only {
        config.direct_mode = DirectMode::RelayOnly;
    }
    if let Some(interface_name) = interface_name {
        config.interface_name = Some(interface_name);
    }
    if let Some(listen_port) = listen_port {
        config.listen_port = Some(listen_port);
    }
    if !service_proxies.is_empty() {
        config.service_proxies = service_proxies
            .iter()
            .map(|raw| LoopbackServiceProxy::parse(raw))
            .collect::<SkeinResult<Vec<_>>>()?;
    }
    validate_agent_config(&config)?;
    Ok(config)
}

fn run_enroll(args: EnrollArgs) -> SkeinResult<EnrolledState> {
    let config = load_config(&args.config)?;
    let ca_pem = resolve_ca_file(args.ca_file, &config)?;
    let token = resolve_token(args.token, args.token_file, args.token_stdin)?;
    let config = effective_config(config, args.data_dir, false, None, None, &[])?;
    let data_dir = config
        .data_dir
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| {
            SkeinError::validation("agent config must define data_dir or pass --data-dir")
        })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| SkeinError::internal(format!("cannot create async runtime: {error}")))?;
    runtime.block_on(enroll_agent(
        config,
        data_dir,
        ca_pem,
        &token,
        !args.no_tun,
        &ClientRuntimeConfig::default(),
    ))
}

struct PreparedRun {
    config: AgentConfig,
    ca_pem: String,
    token: Option<String>,
    data_dir: PathBuf,
    enable_tun: bool,
    log_file: PathBuf,
    pid_file: PathBuf,
    stop_file: PathBuf,
}

fn validate_token(token: &str) -> SkeinResult<()> {
    if token.is_empty() || token.len() > 512 || token.chars().any(char::is_control) {
        return Err(SkeinError::validation(
            "enrollment_token must be a non-empty single-line token",
        ));
    }
    Ok(())
}

fn decode_ca_base64(raw: &str) -> SkeinResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation("--ca-pem-base64 must not be empty"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|_| SkeinError::validation("CA PEM base64 is invalid"))?;
    let pem = String::from_utf8(bytes)
        .map_err(|_| SkeinError::validation("CA PEM base64 is not valid UTF-8"))?;
    parse_certificates_pem(&pem)?;
    Ok(pem)
}

fn resolve_run_ca(args: &RunArgs, config: &AgentConfig, data_dir: &Path) -> SkeinResult<String> {
    if let Some(raw) = &args.ca_pem_base64 {
        return decode_ca_base64(raw);
    }
    if let Some(path) = &args.ca_file {
        let pem = std::fs::read_to_string(path).map_err(|error| {
            SkeinError::validation(format!("cannot read CA file {}: {error}", path.display()))
        })?;
        parse_certificates_pem(&pem)?;
        return Ok(pem);
    }
    if let Some(path) = &config.ca_file
        && let Ok(pem) = std::fs::read_to_string(path)
    {
        parse_certificates_pem(&pem)?;
        return Ok(pem);
    }
    let path = data_dir.join("ca.crt");
    let pem = std::fs::read_to_string(&path).map_err(|error| {
        SkeinError::validation(format!(
            "server CA is required (--ca-pem-base64, --ca-file, config ca_file, or {}): {error}",
            path.display()
        ))
    })?;
    parse_certificates_pem(&pem)?;
    Ok(pem)
}

fn config_from_run_args(args: &RunArgs) -> SkeinResult<AgentConfig> {
    let server = args
        .server
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SkeinError::validation(
                "run requires --server (or --coordination-url) and --config is not set",
            )
        })?;
    let network_id_raw = args
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkeinError::validation("run requires --network-id without --config"))?;
    let network_id = NetworkId::parse(network_id_raw).map_err(|error| {
        SkeinError::validation(format!("invalid --network-id `{network_id_raw}`: {error}"))
    })?;
    let node_name = args
        .node_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkeinError::validation("run requires --node-name without --config"))?;
    let service_proxies = args
        .service_proxies
        .iter()
        .map(|raw| LoopbackServiceProxy::parse(raw))
        .collect::<SkeinResult<Vec<_>>>()?;
    let data_dir = args.data_dir.clone().unwrap_or_else(default_data_dir);
    let config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: server.to_owned(),
            relay_url: args.relay.clone().map(|value| value.trim().to_owned()),
            failover_coordination_urls: args.failover_coordination_urls.clone(),
            failover_relay_urls: args.failover_relay_urls.clone(),
        },
        network_id,
        node_name: node_name.to_owned(),
        data_dir: Some(data_dir.display().to_string()),
        capabilities: Vec::new(),
        ca_file: args.ca_file.as_ref().map(|path| path.display().to_string()),
        interface_name: args.interface_name.clone(),
        listen_port: args.listen_port,
        direct_mode: if args.relay_only {
            DirectMode::RelayOnly
        } else {
            DirectMode::Auto
        },
        service_proxies,
    };
    validate_agent_config(&config)?;
    Ok(config)
}

fn prepare_run(args: &RunArgs) -> SkeinResult<PreparedRun> {
    if args.config.is_some()
        && (args.server.is_some()
            || args.relay.is_some()
            || args.network_id.is_some()
            || args.node_name.is_some())
    {
        return Err(SkeinError::validation(
            "--config cannot be combined with --server, --relay, --network-id, or --node-name",
        ));
    }
    let mut config = if let Some(path) = &args.config {
        let loaded = load_config(path)?;
        let mut updated = effective_config(
            loaded,
            args.data_dir.clone(),
            args.relay_only,
            args.interface_name.clone(),
            args.listen_port,
            &args.service_proxies,
        )?;
        if !args.failover_coordination_urls.is_empty() {
            updated.server.failover_coordination_urls = args.failover_coordination_urls.clone();
        }
        if !args.failover_relay_urls.is_empty() {
            updated.server.failover_relay_urls = args.failover_relay_urls.clone();
        }
        validate_agent_config(&updated)?;
        updated
    } else {
        config_from_run_args(args)?
    };
    let data_dir = args
        .data_dir
        .clone()
        .or_else(|| config.data_dir.as_ref().map(PathBuf::from))
        .unwrap_or_else(default_data_dir);
    config.data_dir = Some(data_dir.display().to_string());
    let ca_pem = resolve_run_ca(args, &config, &data_dir)?;
    let has_token_source = args.token.is_some()
        || args.token_file.is_some()
        || args.token_stdin
        || enrollment_token_from_env().is_some();
    let token = if has_token_source {
        Some(resolve_token(
            args.token.clone(),
            args.token_file.clone(),
            args.token_stdin,
        )?)
    } else {
        None
    };
    if let Some(token) = &token {
        validate_token(token)?;
    }
    if token.is_none() && !NodeFiles::new(&data_dir).is_enrolled() {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "node is not enrolled; provide an enrollment token",
        ));
    }
    let enable_tun = !args.no_tun;
    if !enable_tun && config.service_proxies.iter().any(|proxy| proxy.enabled) {
        return Err(SkeinError::validation(
            "service_proxies require the virtual network interface; remove --no-tun or disable the proxies",
        ));
    }
    Ok(PreparedRun {
        config,
        ca_pem,
        token,
        log_file: log_file(&data_dir),
        pid_file: pid_file(&data_dir),
        stop_file: stop_file(&data_dir),
        data_dir,
        enable_tun,
    })
}

fn push_opt_flag(out: &mut Vec<OsString>, flag: &str, value: &Option<String>) {
    if let Some(value) = value
        && !value.is_empty()
    {
        out.push(OsString::from(flag));
        out.push(OsString::from(value));
    }
}

fn push_opt_path(out: &mut Vec<OsString>, flag: &str, value: &Option<PathBuf>) {
    if let Some(value) = value {
        out.push(OsString::from(flag));
        out.push(value.as_os_str().to_os_string());
    }
}

fn build_child_args(args: &RunArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("run"),
        OsString::from("--__background-child"),
    ];
    push_opt_path(&mut out, "--config", &args.config);
    push_opt_flag(&mut out, "--server", &args.server);
    push_opt_flag(&mut out, "--relay", &args.relay);
    for url in &args.failover_coordination_urls {
        out.push(OsString::from("--failover-coordination-url"));
        out.push(OsString::from(url));
    }
    for url in &args.failover_relay_urls {
        out.push(OsString::from("--failover-relay-url"));
        out.push(OsString::from(url));
    }
    push_opt_flag(&mut out, "--network-id", &args.network_id);
    push_opt_flag(&mut out, "--node-name", &args.node_name);
    push_opt_path(&mut out, "--ca-file", &args.ca_file);
    push_opt_flag(&mut out, "--ca-pem-base64", &args.ca_pem_base64);
    push_opt_path(&mut out, "--data-dir", &args.data_dir);
    if args.no_tun {
        out.push(OsString::from("--no-tun"));
    }
    if args.relay_only {
        out.push(OsString::from("--relay-only"));
    }
    push_opt_flag(&mut out, "--interface-name", &args.interface_name);
    if let Some(port) = args.listen_port {
        out.push(OsString::from("--listen-port"));
        out.push(OsString::from(port.to_string()));
    }
    for proxy in &args.service_proxies {
        out.push(OsString::from("--service-proxy"));
        out.push(OsString::from(proxy));
    }
    out
}

fn launch_background(args: &RunArgs, prepared: PreparedRun, json_output: bool) -> i32 {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::unavailable(format!("cannot resolve agent executable: {error}")),
            );
        }
    };
    if let Err(error) = std::fs::create_dir_all(&prepared.data_dir) {
        return emit_error(
            json_output,
            SkeinError::unavailable(format!(
                "cannot create agent data directory {}: {error}",
                prepared.data_dir.display()
            )),
        );
    }
    let log = match prepare_log_file(&prepared.log_file) {
        Ok(file) => file,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::unavailable(format!(
                    "cannot open agent log file {}: {error}",
                    prepared.log_file.display()
                )),
            );
        }
    };
    let log_err = match log.try_clone() {
        Ok(file) => file,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::unavailable(format!("cannot duplicate agent log handle: {error}")),
            );
        }
    };
    let mut command = StdCommand::new(executable);
    command
        .args(build_child_args(args))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    if let Some(token) = &prepared.token {
        command.env("SKEIN_ENROLL_TOKEN", token);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        skein_agent::background::detach_standard_handles_from_inheritance();
        command.creation_flags(skein_agent::background::background_creation_flags());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and detaches the background child
        // from the parent's controlling terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::unavailable(format!("cannot start background agent: {error}")),
            );
        }
    };
    let pid = child.id();
    if let Err(error) = write_pid(&prepared.pid_file, pid) {
        let _ = terminate_process(pid);
        return emit_error(
            json_output,
            SkeinError::unavailable(format!(
                "cannot write agent pid file {}: {error}",
                prepared.pid_file.display()
            )),
        );
    }
    if json_output {
        println!(
            "{}",
            json!({
                "ok": true,
                "event": "background_started",
                "pid": pid,
                "data_dir": prepared.data_dir,
                "log_file": prepared.log_file,
                "pid_file": prepared.pid_file,
            })
        );
    } else {
        println!("Skein agent running in background (pid {pid})");
        println!("Data dir: {}", prepared.data_dir.display());
        println!("Log: {}", prepared.log_file.display());
        println!(
            "Stop: skein-agent stop --data-dir {}",
            prepared.data_dir.display()
        );
    }
    0
}

fn run_agent(args: RunArgs, json_output: bool) -> i32 {
    let prepared = match prepare_run(&args) {
        Ok(prepared) => prepared,
        Err(error) => return emit_error(json_output, error),
    };
    let _ = std::fs::remove_file(&prepared.stop_file);
    if args.background && !args.background_child {
        return launch_background(&args, prepared, json_output);
    }
    let pid = std::process::id();
    let background_child = args.background_child;
    if background_child {
        if let Err(error) = write_pid(&prepared.pid_file, pid) {
            eprintln!(
                "error[unavailable]: cannot write agent pid file {}: {error}",
                prepared.pid_file.display()
            );
            return 1;
        }
        let _ = std::fs::remove_file(&prepared.stop_file);
        tracing::info!(
            pid,
            data_dir = %prepared.data_dir.display(),
            log_file = %prepared.log_file.display(),
            "skein-agent background process started"
        );
    }
    let log_path = prepared.log_file.clone();
    let pid_path = prepared.pid_file.clone();
    let stop_path = prepared.stop_file.clone();
    let cleanup_stop_path = stop_path.clone();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot create async runtime: {error}");
            if background_child {
                remove_pid_if_matches(&pid_path, pid);
            }
            return 1;
        }
    };
    let result: SkeinResult<i32> = runtime.block_on(async move {
        let node = start_node(NodeRuntimeConfig {
            agent: prepared.config,
            data_dir: prepared.data_dir,
            ca_cert_pem: Some(prepared.ca_pem),
            enrollment_token: prepared.token,
            enable_tun: prepared.enable_tun,
            runtime: ClientRuntimeConfig::default(),
            events: None,
            received_packets: None,
        })
        .await?;
        if background_child {
            let connected = tokio::select! {
                result = node.wait_connected(Duration::from_secs(30)) => Some(result),
                _ = wait_for_signal_or_stop(&stop_path) => None,
            };
            let mut signal_received = connected.is_none();
            match connected {
                Some(Ok(status)) => tracing::info!(
                    node_id = status
                        .local_node
                        .as_ref()
                        .map(|node| node.node_id.to_string())
                        .unwrap_or_else(|| "-".to_owned()),
                    virtual_ip = status
                        .local_node
                        .as_ref()
                        .and_then(|node| node.virtual_ip.as_deref())
                        .unwrap_or("-"),
                    "skein-agent connected"
                ),
                Some(Err(error)) if error.code == ErrorCode::Timeout => tracing::warn!(
                    code = %error.code,
                    log_file = %log_path.display(),
                    "skein-agent not connected yet; continuing in background"
                ),
                Some(Err(error)) => {
                    node.shutdown().await;
                    return Err(error);
                }
                None => {
                    signal_received = true;
                }
            }
            if !signal_received {
                wait_for_signal_or_stop(&stop_path).await;
            }
            tracing::info!("skein-agent shutting down");
            node.shutdown().await;
            tracing::info!("skein-agent stopped");
            return Ok(0);
        }
        let connected = node.wait_connected(Duration::from_secs(30)).await?;
        tracing::info!(
            node_id = connected
                .local_node
                .as_ref()
                .map(|node| node.node_id.to_string())
                .unwrap_or_else(|| "-".to_owned()),
            virtual_ip = connected
                .local_node
                .as_ref()
                .and_then(|node| node.virtual_ip.as_deref())
                .unwrap_or("-"),
            "skein-agent connected"
        );
        if json_output {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "event": "started",
                    "node_id": connected.local_node.as_ref().map(|node| node.node_id.clone()),
                    "virtual_ip": connected.local_node.as_ref().and_then(|node| node.virtual_ip.clone()),
                    "network_id": connected.network_id,
                    "virtual_interface": connected.virtual_interface,
                    "service_proxies": node.proxy_status(),
                    "coordination_url": connected.server.as_ref().map(|server| server.coordination_url.clone()),
                })
            );
        } else {
            println!(
                "Skein agent connected: node={} virtual_ip={} coordination={}",
                connected
                    .local_node
                    .as_ref()
                    .map(|node| node.node_id.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
                connected
                    .local_node
                    .as_ref()
                    .and_then(|node| node.virtual_ip.as_deref())
                    .unwrap_or("-"),
                connected
                    .server
                    .as_ref()
                    .map(|server| server.coordination_url.as_str())
                    .unwrap_or("-")
            );
            for proxy in node.proxy_status() {
                println!(
                    "Service proxy: {} {} -> 127.0.0.1:{} ({:?})",
                    proxy.protocol.as_str(),
                    proxy.bind_address,
                    proxy.loopback_port,
                    proxy.state
                );
            }
        }
        let _ = std::io::Write::flush(&mut std::io::stdout());
        wait_for_signal_or_stop(&stop_path).await;
        tracing::info!("skein-agent shutting down");
        node.shutdown().await;
        tracing::info!("skein-agent stopped");
        Ok(0)
    });
    if background_child {
        remove_pid_if_matches(&pid_path, pid);
        let _ = std::fs::remove_file(&cleanup_stop_path);
    }
    match result {
        Ok(code) => code,
        Err(error) => {
            if background_child {
                eprintln!("error[{}]: {}", error.code, error.message);
                error.code.exit_code()
            } else {
                emit_error(json_output, error)
            }
        }
    }
}

fn run_status(args: StatusArgs, json_output: bool) -> i32 {
    let result: SkeinResult<serde_json::Value> = (|| {
        let config = args
            .config
            .as_ref()
            .map(|path| load_config(path))
            .transpose()?;
        let data_dir = args
            .data_dir
            .clone()
            .or_else(|| {
                config
                    .as_ref()
                    .and_then(|config| config.data_dir.as_ref().map(PathBuf::from))
            })
            .unwrap_or_else(default_data_dir);
        let pid_path = pid_file(&data_dir);
        let pid = clear_stale_pid(&pid_path);
        let running = pid.is_some_and(process_alive);
        let files = NodeFiles::new(&data_dir);
        let enrolled = if files.is_enrolled() {
            skein_agent::identity::load_enrolled(&files).ok()
        } else {
            None
        };
        let config_snapshot = config.as_ref().map(snapshot);
        let log = log_file(&data_dir);
        if json_output {
            Ok(json!({
                "ok": true,
                "data_dir": data_dir,
                "log_file": log,
                "pid": pid.filter(|_| running),
                "running": running,
                "enrolled": enrolled,
                "snapshot": config_snapshot,
            }))
        } else {
            match pid.filter(|_| running) {
                Some(pid) => println!("Agent: running (pid {pid})"),
                None => println!("Agent: stopped"),
            }
            println!("Data dir: {}", data_dir.display());
            println!("Log file: {}", log.display());
            if let Some(config) = &config_snapshot {
                println!("Node: {} ({})", config.node_name, config.network_id);
                println!(
                    "Coordination: {}  relay: {}",
                    config.server.coordination_url,
                    config.server.relay_url.as_deref().unwrap_or("(none)")
                );
            }
            match &enrolled {
                Some(enrolled) => {
                    println!("Enrolled: true");
                    println!("Node ID: {}", enrolled.node_id);
                    println!("Virtual IP: {}", enrolled.virtual_ip);
                    println!(
                        "Network: {} ({})  MTU {}",
                        enrolled.network.network_id, enrolled.network.cidr, enrolled.network.mtu
                    );
                    println!("Certificate expires: {}", enrolled.cert_not_after);
                }
                None => println!("Enrolled: false (run `skein-agent enroll` first)"),
            }
            Ok(serde_json::Value::Null)
        }
    })();
    match result {
        Ok(value) => {
            if json_output {
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn run_stop(args: StopArgs, json_output: bool) -> i32 {
    let result: SkeinResult<serde_json::Value> = (|| {
        let config = args
            .config
            .as_ref()
            .map(|path| load_config(path))
            .transpose()?;
        let data_dir = args
            .data_dir
            .clone()
            .or_else(|| {
                config
                    .as_ref()
                    .and_then(|config| config.data_dir.as_ref().map(PathBuf::from))
            })
            .unwrap_or_else(default_data_dir);
        let pid_path = pid_file(&data_dir);
        let stop_path = stop_file(&data_dir);
        let log = log_file(&data_dir);
        let Some(pid) = clear_stale_pid(&pid_path) else {
            let _ = std::fs::remove_file(&stop_path);
            return Ok(json!({
                "ok": true,
                "stopped": false,
                "reason": "not_running",
                "data_dir": data_dir,
                "log_file": log,
            }));
        };
        if let Some(parent) = stop_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot create agent data directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        std::fs::write(&stop_path, format!("{pid}\n")).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot write stop request {}: {error}",
                stop_path.display()
            ))
        })?;
        let timeout = Duration::from_millis(args.timeout_ms.clamp(500, 60_000));
        let graceful = wait_for_process_exit(pid, timeout);
        let forced = if graceful {
            false
        } else {
            let _ = terminate_process(pid);
            let _ = wait_for_process_exit(pid, Duration::from_secs(2));
            true
        };
        let stopped = !process_alive(pid);
        if stopped {
            remove_pid_if_matches(&pid_path, pid);
            let _ = std::fs::remove_file(&stop_path);
        }
        if !stopped {
            return Err(SkeinError::unavailable(format!(
                "agent process {pid} did not stop"
            )));
        }
        Ok(json!({
            "ok": true,
            "stopped": true,
            "forced": forced,
            "pid": pid,
            "data_dir": data_dir,
            "log_file": log,
        }))
    })();
    match result {
        Ok(value) => {
            if json_output {
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            } else if value["stopped"].as_bool() == Some(true) {
                println!(
                    "Skein agent stopped (pid {}, forced={})",
                    value["pid"], value["forced"]
                );
            } else {
                println!("Skein agent is not running");
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

async fn wait_for_signal_or_stop(stop_path: &Path) {
    let mut ticker = tokio::time::interval(Duration::from_millis(200));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let signal = wait_for_signal();
    tokio::pin!(signal);
    loop {
        tokio::select! {
            _ = &mut signal => return,
            _ = ticker.tick() => {
                if stop_path.exists() {
                    return;
                }
            }
        }
    }
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn run_install_command(args: InstallArgs, json_output: bool) -> i32 {
    let service_proxies = match args
        .service_proxies
        .iter()
        .map(|raw| LoopbackServiceProxy::parse(raw))
        .collect::<SkeinResult<Vec<_>>>()
    {
        Ok(proxies) => proxies,
        Err(error) => return emit_error(json_output, error),
    };
    let ca_pem = match std::fs::read_to_string(&args.ca_file) {
        Ok(pem) => pem,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::validation(format!(
                    "cannot read CA file {}: {error}",
                    args.ca_file.display()
                )),
            );
        }
    };
    let params = NodeInstallCommandParams {
        network_id: args.network_id,
        node_name: args.node_name,
        coordination_url: args.coordination_url,
        relay_url: args.relay_url,
        failover_coordination_urls: args.failover_coordination_urls,
        failover_relay_urls: args.failover_relay_urls,
        enrollment_token: args.token,
        platform: args.platform,
        agent_binary_path: Some(args.agent_binary),
        ca_file: Some(args.ca_file.display().to_string()),
        service_proxies,
    };
    match render_install_command(&params, &ca_pem, &args.service_mode) {
        Ok(result) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": true, "result": result })).unwrap()
                );
            } else {
                println!("Platform: {}", result.platform);
                println!("Install command:\n{}\n", result.install_command);
                println!("Service definition:\n{}\n", result.service_unit);
                println!("Uninstall command:\n{}", result.uninstall_command);
                for note in &result.notes {
                    println!("Note: {note}");
                }
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn emit_error(json_output: bool, error: SkeinError) -> i32 {
    let code = error.code.exit_code();
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&error_json(&error)).unwrap()
        );
    } else {
        eprintln!("error[{}]: {}", error.code, error.message);
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(argv: &[&str]) -> Args {
        Args::parse_from(argv)
    }

    fn run_args(argv: &[&str]) -> RunArgs {
        match parse(argv).command {
            Command::Run(args) => args,
            other => panic!("expected run command, got {other:?}"),
        }
    }

    #[test]
    fn run_accepts_single_binary_and_background_flags() {
        let args = run_args(&[
            "skein-agent",
            "run",
            "--server",
            "quic://127.0.0.1:7443",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "node-a",
            "--token",
            "one-time-token",
            "--relay-only",
            "--service-proxy",
            "tcp:8080=8080",
            "--background",
        ]);
        assert_eq!(args.server.as_deref(), Some("quic://127.0.0.1:7443"));
        assert_eq!(args.node_name.as_deref(), Some("node-a"));
        assert!(args.relay_only);
        assert!(args.background);
        assert!(!args.background_child);
        assert_eq!(args.service_proxies, vec!["tcp:8080=8080"]);
    }

    #[test]
    fn background_child_args_keep_configuration_but_drop_token_and_background() {
        let args = run_args(&[
            "skein-agent",
            "run",
            "--config",
            "agent.json",
            "--token",
            "secret-token",
            "--token-stdin",
            "--token-file",
            "ignored-token-file",
            "--background",
            "--no-tun",
        ]);
        let child = build_child_args(&args)
            .into_iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(child.contains(&"--__background-child".to_owned()));
        assert!(child.contains(&"--config".to_owned()));
        assert!(child.contains(&"agent.json".to_owned()));
        assert!(child.contains(&"--no-tun".to_owned()));
        assert!(!child.contains(&"--background".to_owned()));
        assert!(!child.contains(&"--token".to_owned()));
        assert!(!child.contains(&"--token-stdin".to_owned()));
        assert!(!child.contains(&"--token-file".to_owned()));
        assert!(!child.iter().any(|value| value.contains("secret-token")));
    }

    #[test]
    fn zero_config_run_builds_valid_agent_config() {
        let args = run_args(&[
            "skein-agent",
            "run",
            "--server",
            "quic://127.0.0.1:7443",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "node-a",
            "--relay",
            "quic://127.0.0.1:7444",
            "--failover-coordination-url",
            "quic://127.0.0.1:7543",
            "--ca-pem-base64",
            "dGVzdA==",
        ]);
        let config = config_from_run_args(&args).unwrap();
        assert_eq!(config.server.coordination_url, "quic://127.0.0.1:7443");
        assert_eq!(
            config.server.relay_url.as_deref(),
            Some("quic://127.0.0.1:7444")
        );
        assert_eq!(config.server.failover_coordination_urls.len(), 1);
        assert_eq!(config.node_name, "node-a");
    }

    #[test]
    fn zero_config_run_requires_server_and_identity() {
        let args = run_args(&["skein-agent", "run", "--node-name", "node-a"]);
        let error = config_from_run_args(&args).unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(error.message.contains("--server"));
    }

    #[test]
    fn status_and_stop_accept_data_dir_without_config() {
        let status = parse(&["skein-agent", "status", "--data-dir", "agent-data"]);
        match status.command {
            Command::Status(args) => {
                assert_eq!(args.data_dir, Some(PathBuf::from("agent-data")));
                assert!(args.config.is_none());
            }
            other => panic!("expected status, got {other:?}"),
        }
        let stop = parse(&["skein-agent", "stop", "--data-dir", "agent-data"]);
        match stop.command {
            Command::Stop(args) => {
                assert_eq!(args.data_dir, Some(PathBuf::from("agent-data")));
                assert_eq!(args.timeout_ms, 10_000);
            }
            other => panic!("expected stop, got {other:?}"),
        }
    }
}
