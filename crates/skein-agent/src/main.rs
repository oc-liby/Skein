//! `skein-agent` target-machine node Agent CLI.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serde_json::json;
use skein_agent::identity::{EnrolledState, NodeFiles};
use skein_agent::{
    NodeRuntimeConfig, enroll_agent, error_json, example_config, load_config,
    render_install_command, snapshot, start_node, validate_agent_config,
};
use skein_network::protocol::ClientRuntimeConfig;
use skein_types::{
    DirectMode, LoopbackServiceProxy, NetworkId, NodeInstallCommandParams, SkeinError, SkeinResult,
    version::VERSION,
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
    Status {
        #[arg(long)]
        config: PathBuf,
    },
    /// Print an example configuration with user-supplied server endpoints.
    ExampleConfig,
    /// Enroll this node once using a short-lived registration token.
    Enroll(EnrollArgs),
    /// Run the node Agent (enrolls first when a token is supplied).
    Run(RunArgs),
    /// Generate an explicit installation command and service definition.
    #[command(name = "install-command")]
    Install(InstallArgs),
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

#[derive(Debug, Parser)]
struct RunArgs {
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
    #[arg(long)]
    relay_only: bool,
    #[arg(long)]
    interface_name: Option<String>,
    #[arg(long)]
    listen_port: Option<u16>,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    service_proxies: Vec<String>,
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
        Command::Status { config } => match load_config(&config) {
            Ok(config) => {
                let snapshot = snapshot(&config);
                let data_dir = config
                    .data_dir
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                let files = NodeFiles::new(&data_dir);
                let enrolled = if files.is_enrolled() {
                    skein_agent::identity::load_enrolled(&files).ok()
                } else {
                    None
                };
                if json_output {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "snapshot": snapshot,
                            "enrolled": enrolled,
                        }))
                        .unwrap()
                    );
                } else {
                    println!("Node: {} ({})", snapshot.node_name, snapshot.network_id);
                    println!(
                        "Coordination: {}  relay: {}",
                        snapshot.server.coordination_url,
                        snapshot.server.relay_url.as_deref().unwrap_or("(none)")
                    );
                    if !snapshot.service_proxies.is_empty() {
                        println!(
                            "Loopback service proxies: {}",
                            snapshot
                                .service_proxies
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                    match &enrolled {
                        Some(enrolled) => {
                            println!("Enrolled: true");
                            println!("Node ID: {}", enrolled.node_id);
                            println!("Virtual IP: {}", enrolled.virtual_ip);
                            println!(
                                "Network: {} ({})  MTU {}",
                                enrolled.network.network_id,
                                enrolled.network.cidr,
                                enrolled.network.mtu
                            );
                            println!("Certificate expires: {}", enrolled.cert_not_after);
                        }
                        None => println!("Enrolled: false (run `skein-agent enroll` first)"),
                    }
                }
                0
            }
            Err(error) => emit_error(json_output, error),
        },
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
        Command::Install(args) => run_install_command(args, json_output),
    }
}

fn resolve_token(
    token: Option<String>,
    token_file: Option<PathBuf>,
    token_stdin: bool,
) -> SkeinResult<String> {
    if let Some(token) = token {
        return Ok(token);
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

fn run_agent(args: RunArgs, json_output: bool) -> i32 {
    let config = match load_config(&args.config) {
        Ok(config) => config,
        Err(error) => return emit_error(json_output, error),
    };
    let ca_pem = match resolve_ca_file(args.ca_file.clone(), &config) {
        Ok(pem) => Some(pem),
        Err(error) => {
            // An already-enrolled node can fall back to <data_dir>/ca.crt.
            let data_dir = args
                .data_dir
                .clone()
                .or_else(|| config.data_dir.as_ref().map(PathBuf::from));
            match data_dir
                .map(NodeFiles::new)
                .map(|files| files.ca)
                .and_then(|path| std::fs::read_to_string(path).ok())
            {
                Some(pem) => Some(pem),
                None => return emit_error(json_output, error),
            }
        }
    };
    let token = resolve_token(
        args.token.clone(),
        args.token_file.clone(),
        args.token_stdin,
    )
    .ok();
    let config = match effective_config(
        config,
        args.data_dir.clone(),
        args.relay_only,
        args.interface_name.clone(),
        args.listen_port,
        &args.service_proxies,
    ) {
        Ok(config) => config,
        Err(error) => return emit_error(json_output, error),
    };
    let data_dir = match config
        .data_dir
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| args.data_dir.clone())
    {
        Some(dir) => dir,
        None => return emit_error(json_output, SkeinError::validation("missing data_dir")),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot create async runtime: {error}");
            return 1;
        }
    };
    runtime.block_on(async move {
        let node = match start_node(NodeRuntimeConfig {
            agent: config,
            data_dir,
            ca_cert_pem: ca_pem,
            enrollment_token: token,
            enable_tun: !args.no_tun,
            runtime: ClientRuntimeConfig::default(),
            events: None,
            received_packets: None,
        })
        .await
        {
            Ok(node) => node,
            Err(error) => return emit_error(json_output, error),
        };
        let connected = match node.wait_connected(Duration::from_secs(30)).await {
            Ok(status) => status,
            Err(error) => {
                node.shutdown().await;
                return emit_error(json_output, error);
            }
        };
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
        wait_for_signal().await;
        tracing::info!("skein-agent shutting down");
        node.shutdown().await;
        tracing::info!("skein-agent stopped");
        0
    })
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
