//! `skein-server` self-hosted coordination/relay server CLI.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use skein_network::crypto::generate_enrollment_token;
use skein_server::bootstrap::ServerPaths;
use skein_server::config::load_config;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{
    AdminClient, CertRotateOptions, CertRotationKind, DEFAULT_CA_CUTOVER_GRACE_SECONDS,
    QuickstartOptions, QuickstartReport, ServerConfig, ServerInitOptions, ServerRuntime,
    begin_ca_cutover, ca_cutover_status, complete_ca_cutover, effective_plan, example_config,
    init_server, prepare_quickstart, promote_ca_cutover, rollback_ca_cutover, rotate_certificate,
    spawn_background_server,
};
use skein_types::{
    NetworkId, NodeId, ServerRole, SkeinError, SkeinResult, version::AGENT_PROTOCOL_MAX,
};

#[derive(Debug, Parser)]
#[command(
    name = "skein-server",
    version,
    about = "Skein self-hosted coordination and relay server"
)]
struct Args {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Validate a self-hosted server configuration.
    Check {
        #[arg(long)]
        config: PathBuf,
        /// Also verify that configured TLS certificate/key/CA files exist.
        #[arg(long)]
        check_files: bool,
    },
    /// Print an example signaling+relay server configuration.
    ExampleConfig,
    /// Generate CA, server/admin certificates, relay ticket keys, and config.
    Init(InitArgs),
    /// Zero-argument setup: generate optimal defaults, reuse valid state, and start.
    #[command(alias = "install")]
    Quickstart(QuickstartArgs),
    /// Run coordination, relay, admin, health, and metrics listeners.
    Run(RunArgs),
    /// Manage short-lived one-time node enrollment tokens.
    Token(TokenArgs),
    /// Inspect or revoke registered nodes.
    Node(NodeArgs),
    /// Inspect virtual IP allocations.
    Vip(VipArgs),
    /// Show persisted server state (works whether or not `run` is active).
    Status(StatusArgs),
    /// Reload hot-reloadable configuration on a running server instance.
    Reload(AdminArgs),
    /// Start graceful drain on a running server instance.
    Drain(DrainArgs),
    /// Cancel an active drain and resume admitting new work.
    Resume(AdminArgs),
    /// Inspect or adjust canary rollout state.
    Rollout(RolloutArgs),
    /// List server instances sharing the weak-state directory.
    Instances(InstancesArgs),
    /// List configured and live relay instances.
    Relays(RelaysArgs),
    /// Rotate server/admin certificates, ticket keys, or stage CA rollover.
    Cert(CertArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ServerRoleArg {
    SignalingOnly,
    SignalingAndRelay,
}

impl ServerRoleArg {
    fn as_role(self) -> ServerRole {
        match self {
            Self::SignalingOnly => ServerRole::SignalingOnly,
            Self::SignalingAndRelay => ServerRole::SignalingAndRelay,
        }
    }
}

#[derive(Debug, Parser)]
struct InitArgs {
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    config_out: Option<PathBuf>,
    #[arg(long, default_value = "local")]
    region: String,
    #[arg(long, value_enum, default_value_t = ServerRoleArg::SignalingAndRelay)]
    role: ServerRoleArg,
    #[arg(long, default_value = "127.0.0.1:7443")]
    listen: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:7444")]
    relay_listen: SocketAddr,
    #[arg(long)]
    advertise_url: Option<String>,
    /// Public hostname/IP used to derive the default relay advertise URL.
    #[arg(long)]
    public_host: Option<String>,
    #[arg(long, default_value = "127.0.0.1:7445")]
    admin_listen: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:9100")]
    metrics_listen: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:8080")]
    health_listen: SocketAddr,
    #[arg(long = "server-name")]
    server_names: Vec<String>,
    #[arg(long)]
    network_id: Option<NetworkId>,
    #[arg(long, default_value = "default")]
    network_name: String,
    #[arg(long, default_value = "10.88.0.0/24")]
    cidr: String,
    #[arg(long, default_value_t = 1380)]
    mtu: u16,
    #[arg(long, default_value_t = 5300)]
    metric: u32,
    #[arg(long, default_value_t = 86_400)]
    cert_ttl_s: u64,
    #[arg(long, default_value_t = 60)]
    relay_ticket_ttl_s: u64,
    #[arg(long, default_value_t = 30)]
    node_offline_timeout_s: u64,
    /// Re-initialize an existing data directory (invalidates existing nodes).
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Parser)]
struct QuickstartArgs {
    /// Data directory (default: platform-specific writable directory).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Path for server.json (default: <data-dir>/server.json).
    #[arg(long = "config-out")]
    config_path: Option<PathBuf>,
    /// Public hostname or IP used in advertised QUIC URLs and TLS SANs.
    #[arg(long)]
    public_host: Option<String>,
    /// Full coordination listen address (overrides --port).
    #[arg(long)]
    listen: Option<SocketAddr>,
    /// Coordination port shortcut (default: 7443).
    #[arg(long)]
    port: Option<u16>,
    /// Full relay listen address (overrides --relay-port).
    #[arg(long)]
    relay_listen: Option<SocketAddr>,
    /// Relay port shortcut (default: 7444).
    #[arg(long)]
    relay_port: Option<u16>,
    /// Admin listen address (default: 127.0.0.1:7445).
    #[arg(long)]
    admin_listen: Option<SocketAddr>,
    /// Health listen address (default: 127.0.0.1:8080).
    #[arg(long)]
    health_listen: Option<SocketAddr>,
    /// Metrics listen address (default: 127.0.0.1:9100).
    #[arg(long)]
    metrics_listen: Option<SocketAddr>,
    #[arg(long, default_value = "local")]
    region: String,
    /// Additional TLS server name/SAN (repeatable).
    #[arg(long = "server-name")]
    server_names: Vec<String>,
    #[arg(long)]
    network_id: Option<NetworkId>,
    #[arg(long, default_value = "default")]
    network_name: String,
    #[arg(long, default_value = "10.88.0.0/24")]
    cidr: String,
    #[arg(long, default_value_t = 1380)]
    mtu: u16,
    #[arg(long, default_value_t = 5300)]
    metric: u32,
    #[arg(long, default_value_t = 86_400)]
    cert_ttl_s: u64,
    #[arg(long, default_value_t = 60)]
    relay_ticket_ttl_s: u64,
    #[arg(long, default_value_t = 30)]
    node_offline_timeout_s: u64,
    /// Re-initialize existing config/keys (invalidates existing nodes).
    #[arg(long)]
    force: bool,
    /// Detach and keep running in the background; logs go to <data-dir>/skein-server.log.
    #[arg(long)]
    background: bool,
    /// Initialize/reuse configuration and print the summary without starting.
    #[arg(long, conflicts_with = "background")]
    init_only: bool,
}

#[derive(Debug, Parser)]
struct RunArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct TokenArgs {
    #[command(subcommand)]
    command: TokenCommand,
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    Create(TokenCreateArgs),
    List(StoreArgs),
    Revoke {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long)]
        token_id: String,
    },
}

#[derive(Debug, Parser)]
struct TokenCreateArgs {
    #[command(flatten)]
    store: StoreArgs,
    #[arg(long)]
    tenant_id: Option<String>,
    #[arg(long)]
    node_name: Option<String>,
    #[arg(long, default_value_t = 600)]
    ttl_seconds: u64,
}

#[derive(Debug, Parser)]
struct NodeArgs {
    #[command(subcommand)]
    command: NodeCommand,
}

#[derive(Debug, Subcommand)]
enum NodeCommand {
    List(StoreArgs),
    Revoke {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long)]
        node_id: NodeId,
    },
}

#[derive(Debug, Parser)]
struct VipArgs {
    #[command(subcommand)]
    command: VipCommand,
}

#[derive(Debug, Subcommand)]
enum VipCommand {
    List(StoreArgs),
}

#[derive(Debug, Parser)]
struct StatusArgs {
    #[command(flatten)]
    store: StoreArgs,
    /// Query the running instance through the mTLS admin endpoint.
    #[arg(long)]
    live: bool,
    /// Override the admin URL when using --live.
    #[arg(long)]
    admin_url: Option<String>,
}

#[derive(Debug, Parser, Clone)]
struct StoreArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Parser, Clone)]
struct AdminArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    admin_url: Option<String>,
    #[arg(long)]
    admin_cert: Option<PathBuf>,
    #[arg(long)]
    admin_key: Option<PathBuf>,
    #[arg(long)]
    admin_ca: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct DrainArgs {
    #[command(flatten)]
    admin: AdminArgs,
    #[arg(long)]
    reason: Option<String>,
}

#[derive(Debug, Parser)]
struct RolloutArgs {
    #[command(subcommand)]
    command: RolloutCommand,
}

#[derive(Debug, Subcommand)]
enum RolloutCommand {
    Status(AdminArgs),
    SetCanary {
        #[command(flatten)]
        admin: AdminArgs,
        #[arg(long)]
        instance_id: String,
        /// Percentage of new nodes admitted to the canary. 0 disables canary
        /// admission (effective rollback to stable instances).
        #[arg(long)]
        percent: u8,
    },
}

#[derive(Debug, Parser)]
struct InstancesArgs {
    #[command(subcommand)]
    command: InstancesCommand,
}

#[derive(Debug, Subcommand)]
enum InstancesCommand {
    List(AdminArgs),
}

#[derive(Debug, Parser)]
struct RelaysArgs {
    #[command(subcommand)]
    command: RelaysCommand,
}

#[derive(Debug, Subcommand)]
enum RelaysCommand {
    List(AdminArgs),
}

#[derive(Debug, Parser)]
struct CertArgs {
    #[command(subcommand)]
    command: CertCommand,
}

#[derive(Debug, Subcommand)]
enum CertCommand {
    Rotate(CertRotateArgs),
    #[command(name = "ca-cutover")]
    CaCutover(CaCutoverArgs),
}

#[derive(Debug, Parser)]
struct CaCutoverArgs {
    #[command(subcommand)]
    command: CaCutoverCommand,
}

#[derive(Debug, Parser)]
struct CutoverTargetArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum CaCutoverCommand {
    /// Generate rollover CAs and start the automatic dual-trust window.
    Begin {
        #[command(flatten)]
        target: CutoverTargetArgs,
        #[arg(long, default_value_t = DEFAULT_CA_CUTOVER_GRACE_SECONDS)]
        grace_seconds: u64,
    },
    /// Show active/rollover CA hashes and cutover timing.
    Status {
        #[command(flatten)]
        target: CutoverTargetArgs,
    },
    /// Promote the rollover CA immediately instead of waiting for automatic promotion.
    Promote {
        #[command(flatten)]
        target: CutoverTargetArgs,
    },
    /// Remove the previous CA immediately after promotion.
    Complete {
        #[command(flatten)]
        target: CutoverTargetArgs,
    },
    /// Abort a dual-trust window or restore the previous CA before completion.
    Rollback {
        #[command(flatten)]
        target: CutoverTargetArgs,
    },
}

#[derive(Debug, Parser)]
struct CertRotateArgs {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = CertKindArg::Server)]
    kind: CertKindArg,
    #[arg(long = "server-name")]
    server_names: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CertKindArg {
    Server,
    AdminServer,
    Ticket,
    Ca,
}

impl CertKindArg {
    fn as_kind(self) -> CertRotationKind {
        match self {
            Self::Server => CertRotationKind::Server,
            Self::AdminServer => CertRotationKind::AdminServer,
            Self::Ticket => CertRotationKind::Ticket,
            Self::Ca => CertRotationKind::Ca,
        }
    }
}

struct AdminTarget {
    url: String,
    cert: String,
    key: String,
    ca: String,
}

fn main() {
    let args = Args::parse();
    std::process::exit(run(args));
}

fn run(args: Args) -> i32 {
    match args.command {
        Command::ExampleConfig => {
            let config = example_config();
            println!("{}", serde_json::to_string_pretty(&config).unwrap());
            0
        }
        Command::Check {
            config,
            check_files,
        } => match load_config(&config, check_files) {
            Ok(config) => {
                let plan = effective_plan(&config, check_files);
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({ "ok": true, "plan": plan })).unwrap()
                    );
                } else {
                    println!(
                        "Server config OK: region={} role={:?} coordination={} relay={} protocol=[{}..={}]",
                        plan.region,
                        plan.role,
                        plan.coordination_listen,
                        plan.relay_listen.as_deref().unwrap_or("(none)"),
                        plan.protocol_range[0],
                        plan.protocol_range[1]
                    );
                    println!("Runtime: {}", plan.runtime);
                }
                0
            }
            Err(error) => emit_error(args.json, error),
        },
        Command::Init(init) => run_init(args.json, init),
        Command::Quickstart(quickstart) => run_quickstart(args.json, quickstart),
        Command::Run(run_args) => run_server(run_args),
        Command::Token(token) => run_token(args.json, token),
        Command::Node(node) => run_node(args.json, node),
        Command::Vip(vip) => match vip.command {
            VipCommand::List(store) => run_vip_list(args.json, store),
        },
        Command::Status(status) => run_status(args.json, status),
        Command::Reload(admin) => run_reload(args.json, admin),
        Command::Drain(drain) => run_drain(args.json, drain),
        Command::Resume(admin) => run_resume(args.json, admin),
        Command::Rollout(rollout) => run_rollout(args.json, rollout),
        Command::Instances(instances) => match instances.command {
            InstancesCommand::List(admin) => run_instances_list(args.json, admin),
        },
        Command::Relays(relays) => match relays.command {
            RelaysCommand::List(admin) => run_relays_list(args.json, admin),
        },
        Command::Cert(cert) => match cert.command {
            CertCommand::Rotate(rotate) => run_cert_rotate(args.json, rotate),
            CertCommand::CaCutover(cutover) => run_ca_cutover(args.json, cutover),
        },
    }
}

fn run_init(json_output: bool, init: InitArgs) -> i32 {
    let role = init.role.as_role();
    let relay_listen = matches!(role, ServerRole::SignalingAndRelay).then_some(init.relay_listen);
    let relay_url = relay_listen.map(|listen| {
        init.advertise_url.clone().unwrap_or_else(|| {
            let host = init.public_host.clone().unwrap_or_else(|| {
                if listen.ip().is_unspecified() {
                    "127.0.0.1".to_owned()
                } else {
                    listen.ip().to_string()
                }
            });
            if host.contains(':') {
                format!("quic://[{host}]:{}", listen.port())
            } else {
                format!("quic://{host}:{}", listen.port())
            }
        })
    });
    let options = ServerInitOptions {
        data_dir: init.data_dir,
        config_path: init.config_out,
        region: init.region,
        role,
        coordination_listen: init.listen,
        relay_listen,
        relay_advertise_url: relay_url,
        admin_listen: Some(init.admin_listen),
        metrics_listen: Some(init.metrics_listen),
        health_listen: Some(init.health_listen),
        server_names: init.server_names,
        network_id: init.network_id,
        network_name: init.network_name,
        cidr: init.cidr,
        mtu: init.mtu,
        interface_metric: init.metric,
        cert_ttl_s: init.cert_ttl_s,
        relay_ticket_ttl_s: init.relay_ticket_ttl_s,
        node_offline_timeout_s: init.node_offline_timeout_s,
        force: init.force,
    };
    match init_server(options) {
        Ok(result) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": true, "result": result })).unwrap()
                );
            } else {
                println!("Initialized Skein server in {}", result.data_dir);
                println!("Config: {}", result.config_path);
                println!("Instance ID: {}", result.instance_id);
                println!("Node CA: {}", result.ca_cert_file);
                println!(
                    "Coordination: {}  Relay: {}",
                    result.coordination_listen,
                    result.relay_listen.as_deref().unwrap_or("(none)")
                );
                println!(
                    "Admin: {}  admin cert: {}  admin key: {}  admin CA: {}",
                    result.admin_listen.as_deref().unwrap_or("(none)"),
                    result.admin_cert_file,
                    result.admin_key_file,
                    result.admin_ca_file
                );
                println!(
                    "Network: {} ({} MTU {} metric {})",
                    result.network.network_id,
                    result.network.cidr,
                    result.network.mtu,
                    result.network.interface_metric
                );
                println!(
                    "Start the server with: skein-server run --config {}",
                    result.config_path
                );
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn run_quickstart(json_output: bool, args: QuickstartArgs) -> i32 {
    let options = QuickstartOptions {
        data_dir: args.data_dir.clone(),
        config_path: args.config_path.clone(),
        public_host: args.public_host.clone(),
        listen: args.listen,
        relay_listen: args.relay_listen,
        port: args.port,
        relay_port: args.relay_port,
        admin_listen: args.admin_listen,
        health_listen: args.health_listen,
        metrics_listen: args.metrics_listen,
        region: args.region.clone(),
        server_names: args.server_names.clone(),
        network_id: args.network_id.clone(),
        network_name: args.network_name.clone(),
        cidr: args.cidr.clone(),
        mtu: args.mtu,
        interface_metric: args.metric,
        cert_ttl_s: args.cert_ttl_s,
        relay_ticket_ttl_s: args.relay_ticket_ttl_s,
        node_offline_timeout_s: args.node_offline_timeout_s,
        force: args.force,
    };
    let mut report = match prepare_quickstart(options) {
        Ok(report) => report,
        Err(error) => return emit_error(json_output, error),
    };
    if args.init_only {
        emit_quickstart_summary(json_output, &report, &args);
        return 0;
    }
    if args.background {
        match spawn_background_server(
            Path::new(&report.config_path),
            Path::new(&report.data_dir),
            None,
        ) {
            Ok(launch) => {
                report.background = true;
                report.pid = Some(launch.pid);
                report.log_file = Some(launch.log_file);
                report.ready = Some(launch.ready);
                emit_quickstart_summary(json_output, &report, &args);
                0
            }
            Err(error) => emit_error(json_output, error),
        }
    } else {
        serve_quickstart(json_output, &report, &args)
    }
}

fn serve_quickstart(json_output: bool, report: &QuickstartReport, args: &QuickstartArgs) -> i32 {
    let config_path = Path::new(&report.config_path);
    let data_dir = Path::new(&report.data_dir);
    let config = match load_config(config_path, true) {
        Ok(config) => config,
        Err(error) => return emit_error(json_output, error),
    };
    init_tracing(&config);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return emit_error(
                json_output,
                SkeinError::unavailable(format!("cannot create async runtime: {error}")),
            );
        }
    };
    runtime.block_on(async move {
        let server = match ServerRuntime::start(config, Some(config_path), Some(data_dir)).await {
            Ok(server) => server,
            Err(error) => return emit_error(json_output, error),
        };
        emit_quickstart_summary(json_output, report, args);
        let _ = std::io::Write::flush(&mut std::io::stdout());
        wait_for_signal().await;
        tracing::info!("shutdown signal received; draining");
        server.shutdown().await;
        0
    })
}

fn emit_quickstart_summary(json_output: bool, report: &QuickstartReport, args: &QuickstartArgs) {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "result": report })).unwrap()
        );
        return;
    }
    let status = if report.initialized {
        "initialized"
    } else {
        "reused existing configuration"
    };
    println!("Skein server ready ({status}).");
    println!("  Data dir: {}", report.data_dir);
    println!("  Config: {}", report.config_path);
    println!("  Role: {}", server_role_label(report.role));
    println!(
        "  Coordination: {} (advertise {})",
        report.coordination_listen, report.coordination_url
    );
    match (&report.relay_listen, &report.relay_url) {
        (Some(listen), Some(url)) => println!("  Relay: {listen} (advertise {url})"),
        _ => println!("  Relay: (none)"),
    }
    println!(
        "  Admin (local only): {}",
        report.admin_listen.as_deref().unwrap_or("(none)")
    );
    println!(
        "  Health: {}",
        report
            .health_listen
            .as_deref()
            .map(|listen| format!("http://{listen}/readyz"))
            .unwrap_or_else(|| "(disabled)".to_owned())
    );
    println!(
        "  Metrics: {}",
        report
            .metrics_listen
            .as_deref()
            .map(|listen| format!("http://{listen}/metrics"))
            .unwrap_or_else(|| "(disabled)".to_owned())
    );
    println!("  CA certificate: {}", report.ca_cert_file);
    println!("  Certificate SHA-256: {}", report.server_cert_sha256);
    println!(
        "  Network: {} (DNS SANs: {}; IP SANs: {})",
        report.network_id,
        report.dns_names.join(", "),
        report.ip_addresses.join(", ")
    );
    if let Some(pid) = report.pid {
        println!("  Background PID: {pid}");
    }
    if let Some(log_file) = &report.log_file {
        println!("  Log file: {log_file}");
    }
    if args.init_only {
        println!(
            "  Not started. Start later with: skein-server run --config \"{}\"",
            report.config_path
        );
    } else if args.background {
        match report.ready {
            Some(true) => println!("  Running in the background (readiness confirmed)."),
            Some(false) => println!(
                "  Background process started, but readiness was not confirmed within 5s; check the log."
            ),
            None => println!("  Running in the background."),
        }
    } else {
        println!("  Running in the foreground. Press Ctrl+C to stop (use --background to detach).");
    }
    println!("  Next steps:");
    for (index, step) in report.next_steps.iter().enumerate() {
        println!("    {}. {step}", index + 1);
    }
}

fn server_role_label(role: ServerRole) -> &'static str {
    match role {
        ServerRole::SignalingOnly => "signaling_only",
        ServerRole::SignalingAndRelay => "signaling_and_relay",
    }
}

fn run_server(args: RunArgs) -> i32 {
    let config = match load_config(&args.config, true) {
        Ok(config) => config,
        Err(error) => return emit_error(false, error),
    };
    init_tracing(&config);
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
        let server = match ServerRuntime::start(
            config,
            Some(&args.config),
            args.data_dir.as_deref(),
        )
        .await
        {
            Ok(server) => server,
            Err(error) => return emit_error(false, error),
        };
        println!(
            "{}",
            json!({
                "event": "started",
                "instance_id": server.control().instance_id(),
                "region": server.config.region,
                "coordination_udp": server.coordination_udp_addr().to_string(),
                "coordination_tcp": server.coordination_tcp_addr().to_string(),
                "relay": server.relay_addr().map(|addr| addr.to_string()),
                "network_id": server.network_id(),
            })
        );
        let _ = std::io::Write::flush(&mut std::io::stdout());
        wait_for_signal().await;
        tracing::info!("shutdown signal received; draining");
        server.shutdown().await;
        0
    })
}

fn resolve_admin_target(admin: &AdminArgs) -> SkeinResult<AdminTarget> {
    let config = load_config(&admin.config, false)?;
    let paths = ServerPaths::resolve(&config, Some(&admin.config), admin.data_dir.as_deref())?;
    paths.ensure_initialized()?;
    let url = match &admin.admin_url {
        Some(url) => url.clone(),
        None => {
            let listen = config.rollout.admin_listen.as_deref().ok_or_else(|| {
                SkeinError::validation("rollout.admin_listen is not configured; pass --admin-url")
            })?;
            let addr: SocketAddr = listen.parse().map_err(|_| {
                SkeinError::validation(format!("invalid rollout.admin_listen `{listen}`"))
            })?;
            let host = if addr.ip().is_unspecified() {
                "127.0.0.1".to_owned()
            } else {
                addr.ip().to_string()
            };
            if host.contains(':') {
                format!("https://[{host}]:{}", addr.port())
            } else {
                format!("https://{host}:{}", addr.port())
            }
        }
    };
    let cert = admin
        .admin_cert
        .clone()
        .unwrap_or_else(|| paths.admin_cert.clone());
    let key = admin
        .admin_key
        .clone()
        .unwrap_or_else(|| paths.admin_key.clone());
    let ca = admin
        .admin_ca
        .clone()
        .unwrap_or_else(|| paths.admin_ca_cert.clone());
    Ok(AdminTarget {
        url,
        cert: cert.display().to_string(),
        key: key.display().to_string(),
        ca: ca.display().to_string(),
    })
}

fn emit_success(json_output: bool, value: Value) -> i32 {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "result": value })).unwrap()
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    }
    0
}

fn run_async_value<F>(json_output: bool, future: F) -> i32
where
    F: std::future::Future<Output = SkeinResult<Value>>,
{
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot create async runtime: {error}");
            return 1;
        }
    };
    match runtime.block_on(future) {
        Ok(value) => emit_success(json_output, value),
        Err(error) => emit_error(json_output, error),
    }
}

fn run_reload(json_output: bool, admin: AdminArgs) -> i32 {
    let target = match resolve_admin_target(&admin) {
        Ok(target) => target,
        Err(error) => return emit_error(json_output, error),
    };
    run_async_value(json_output, async move {
        let report =
            AdminClient::reload_config(&target.url, &target.cert, &target.key, &target.ca).await?;
        let value = serde_json::to_value(&report)
            .map_err(|error| SkeinError::internal(format!("serialize reload report: {error}")))?;
        if !report.reloaded {
            return Err(SkeinError::unavailable(
                report
                    .rejected_reason
                    .unwrap_or_else(|| "configuration reload rejected".to_owned()),
            )
            .with_details(value));
        }
        Ok(value)
    })
}

fn run_drain(json_output: bool, args: DrainArgs) -> i32 {
    let target = match resolve_admin_target(&args.admin) {
        Ok(target) => target,
        Err(error) => return emit_error(json_output, error),
    };
    run_async_value(json_output, async move {
        let state = AdminClient::set_draining(
            &target.url,
            &target.cert,
            &target.key,
            &target.ca,
            false,
            args.reason,
        )
        .await?;
        serde_json::to_value(state)
            .map_err(|error| SkeinError::internal(format!("serialize drain state: {error}")))
    })
}

fn run_resume(json_output: bool, admin: AdminArgs) -> i32 {
    let target = match resolve_admin_target(&admin) {
        Ok(target) => target,
        Err(error) => return emit_error(json_output, error),
    };
    run_async_value(json_output, async move {
        let state = AdminClient::set_draining(
            &target.url,
            &target.cert,
            &target.key,
            &target.ca,
            true,
            None,
        )
        .await?;
        serde_json::to_value(state)
            .map_err(|error| SkeinError::internal(format!("serialize drain state: {error}")))
    })
}

fn run_rollout(json_output: bool, args: RolloutArgs) -> i32 {
    match args.command {
        RolloutCommand::Status(admin) => {
            let target = match resolve_admin_target(&admin) {
                Ok(target) => target,
                Err(error) => return emit_error(json_output, error),
            };
            run_async_value(json_output, async move {
                let state =
                    AdminClient::rollout_status(&target.url, &target.cert, &target.key, &target.ca)
                        .await?;
                serde_json::to_value(state).map_err(|error| {
                    SkeinError::internal(format!("serialize rollout state: {error}"))
                })
            })
        }
        RolloutCommand::SetCanary {
            admin,
            instance_id,
            percent,
        } => {
            if percent > 100 {
                return emit_error(
                    json_output,
                    SkeinError::validation("percent must be between 0 and 100"),
                );
            }
            let target = match resolve_admin_target(&admin) {
                Ok(target) => target,
                Err(error) => return emit_error(json_output, error),
            };
            let canary = percent > 0;
            run_async_value(json_output, async move {
                let response = AdminClient::set_canary(
                    &target.url,
                    &target.cert,
                    &target.key,
                    &target.ca,
                    &instance_id,
                    canary,
                    percent,
                )
                .await?;
                serde_json::to_value(response).map_err(|error| {
                    SkeinError::internal(format!("serialize canary response: {error}"))
                })
            })
        }
    }
}

fn run_instances_list(json_output: bool, admin: AdminArgs) -> i32 {
    let target = match resolve_admin_target(&admin) {
        Ok(target) => target,
        Err(error) => return emit_error(json_output, error),
    };
    run_async_value(json_output, async move {
        let items =
            AdminClient::list_instances(&target.url, &target.cert, &target.key, &target.ca).await?;
        Ok(json!({ "items": items }))
    })
}

fn run_relays_list(json_output: bool, admin: AdminArgs) -> i32 {
    let target = match resolve_admin_target(&admin) {
        Ok(target) => target,
        Err(error) => return emit_error(json_output, error),
    };
    run_async_value(json_output, async move {
        let items =
            AdminClient::list_relays(&target.url, &target.cert, &target.key, &target.ca).await?;
        Ok(json!({ "items": items }))
    })
}

fn run_cert_rotate(json_output: bool, args: CertRotateArgs) -> i32 {
    match rotate_certificate(CertRotateOptions {
        config_path: args.config,
        data_dir_override: args.data_dir,
        kind: args.kind.as_kind(),
        server_names: args.server_names,
    }) {
        Ok(result) => {
            let value = serde_json::to_value(result)
                .unwrap_or_else(|error| json!({ "error": error.to_string() }));
            emit_success(json_output, value)
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn run_ca_cutover(json_output: bool, args: CaCutoverArgs) -> i32 {
    let result = (|| -> SkeinResult<Value> {
        match args.command {
            CaCutoverCommand::Begin {
                target,
                grace_seconds,
            } => {
                let paths = resolve_cutover_paths(&target)?;
                let state = begin_ca_cutover(&paths, grace_seconds)?;
                serde_json::to_value(state)
                    .map_err(|error| SkeinError::internal(format!("serialize cutover: {error}")))
            }
            CaCutoverCommand::Status { target } => {
                let paths = resolve_cutover_paths(&target)?;
                serde_json::to_value(ca_cutover_status(&paths)?)
                    .map_err(|error| SkeinError::internal(format!("serialize cutover: {error}")))
            }
            CaCutoverCommand::Promote { target } => {
                let config = load_config(&target.config, false)?;
                let paths = ServerPaths::resolve(
                    &config,
                    Some(&target.config),
                    target.data_dir.as_deref(),
                )?;
                paths.ensure_initialized()?;
                let state = promote_ca_cutover(&paths, Some(&config))?;
                serde_json::to_value(state)
                    .map_err(|error| SkeinError::internal(format!("serialize cutover: {error}")))
            }
            CaCutoverCommand::Complete { target } => {
                let paths = resolve_cutover_paths(&target)?;
                let state = complete_ca_cutover(&paths)?;
                serde_json::to_value(state)
                    .map_err(|error| SkeinError::internal(format!("serialize cutover: {error}")))
            }
            CaCutoverCommand::Rollback { target } => {
                let config = load_config(&target.config, false)?;
                let paths = ServerPaths::resolve(
                    &config,
                    Some(&target.config),
                    target.data_dir.as_deref(),
                )?;
                paths.ensure_initialized()?;
                let state = rollback_ca_cutover(&paths, Some(&config))?;
                serde_json::to_value(state)
                    .map_err(|error| SkeinError::internal(format!("serialize cutover: {error}")))
            }
        }
    })();
    match result {
        Ok(value) => emit_success(json_output, value),
        Err(error) => emit_error(json_output, error),
    }
}

fn resolve_cutover_paths(target: &CutoverTargetArgs) -> SkeinResult<ServerPaths> {
    let config = load_config(&target.config, false)?;
    let paths = ServerPaths::resolve(&config, Some(&target.config), target.data_dir.as_deref())?;
    paths.ensure_initialized()?;
    Ok(paths)
}

fn init_tracing(config: &ServerConfig) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if config.observability.log_format == "json" {
        let _ = builder.json().try_init();
    } else {
        let _ = builder.try_init();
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

fn run_token(json_output: bool, args: TokenArgs) -> i32 {
    match args.command {
        TokenCommand::Create(create) => {
            let (config, _paths, store) = match open_store(&create.store) {
                Ok(value) => value,
                Err(error) => return emit_error(json_output, error),
            };
            if create.ttl_seconds == 0 || create.ttl_seconds > 3600 {
                return emit_error(
                    json_output,
                    SkeinError::validation("ttl_seconds must be between 1 and 3600"),
                );
            }
            let tenant_id = create.tenant_id.unwrap_or_else(|| "default".to_owned());
            if tenant_id.trim().is_empty() || tenant_id.len() > 64 {
                return emit_error(
                    json_output,
                    SkeinError::validation("tenant_id must be 1-64 characters"),
                );
            }
            let now = Utc::now();
            let (token_id, token, token_hash) = generate_enrollment_token();
            let record = EnrollmentTokenRecord {
                token_id: token_id.clone(),
                token_hash,
                network_id: config.network.network_id,
                tenant_id: tenant_id.clone(),
                node_name: create.node_name,
                max_uses: 1,
                uses: 0,
                expires_at: now + chrono::Duration::seconds(create.ttl_seconds as i64),
                revoked: false,
                created_at: now,
            };
            if let Err(error) = store.create_enrollment_token(&record) {
                return emit_error(json_output, error);
            }
            let _ = store.record_audit(
                "cli",
                "token.create",
                Some(&token_id),
                "success",
                Some(json!({
                    "network_id": record.network_id,
                    "tenant_id": tenant_id,
                    "ttl_seconds": create.ttl_seconds,
                })),
            );
            let result = json!({
                "token_id": token_id,
                "token": token,
                "network_id": record.network_id,
                "tenant_id": tenant_id,
                "node_name": record.node_name,
                "expires_at": record.expires_at,
                "max_uses": 1,
            });
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": true, "result": result })).unwrap()
                );
            } else {
                println!("Token ID: {token_id}");
                println!("Enrollment token (shown once): {token}");
                println!(
                    "Network: {}  tenant: {tenant_id}  expires: {}  uses: 1",
                    record.network_id, record.expires_at
                );
            }
            0
        }
        TokenCommand::List(store_args) => {
            let (_config, _paths, store) = match open_store(&store_args) {
                Ok(value) => value,
                Err(error) => return emit_error(json_output, error),
            };
            match store.list_enrollment_tokens() {
                Ok(tokens) => {
                    let items: Vec<Value> = tokens
                        .iter()
                        .map(|token| {
                            json!({
                                "token_id": token.token_id,
                                "network_id": token.network_id,
                                "tenant_id": token.tenant_id,
                                "node_name": token.node_name,
                                "max_uses": token.max_uses,
                                "uses": token.uses,
                                "expires_at": token.expires_at,
                                "revoked": token.revoked,
                            })
                        })
                        .collect();
                    if json_output {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "result": { "items": items }
                            }))
                            .unwrap()
                        );
                    } else {
                        println!(
                            "{:<38} {:<10} {:<24} {:<20} EXPIRES",
                            "TOKEN ID", "USES", "TENANT", "REVOKED"
                        );
                        for token in &tokens {
                            println!(
                                "{:<38} {:<10} {:<24} {:<20} {}",
                                token.token_id,
                                format!("{}/{}", token.uses, token.max_uses),
                                token.tenant_id,
                                token.revoked,
                                token.expires_at.to_rfc3339()
                            );
                        }
                    }
                    0
                }
                Err(error) => emit_error(json_output, error),
            }
        }
        TokenCommand::Revoke {
            store: store_args,
            token_id,
        } => {
            let (_config, _paths, store) = match open_store(&store_args) {
                Ok(value) => value,
                Err(error) => return emit_error(json_output, error),
            };
            match store.revoke_enrollment_token(&token_id) {
                Ok(revoked) => {
                    let _ = store.record_audit(
                        "cli",
                        "token.revoke",
                        Some(&token_id),
                        if revoked { "success" } else { "not_found" },
                        None,
                    );
                    if json_output {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "result": { "token_id": token_id, "revoked": revoked }
                            }))
                            .unwrap()
                        );
                    } else {
                        println!(
                            "{} token {token_id}",
                            if revoked { "Revoked" } else { "No such" }
                        );
                    }
                    0
                }
                Err(error) => emit_error(json_output, error),
            }
        }
    }
}

fn run_node(json_output: bool, args: NodeArgs) -> i32 {
    match args.command {
        NodeCommand::List(store_args) => {
            let (config, _paths, store) = match open_store(&store_args) {
                Ok(value) => value,
                Err(error) => return emit_error(json_output, error),
            };
            match store.list_nodes(Some(&config.network.network_id)) {
                Ok(nodes) => {
                    let items: Vec<Value> = nodes
                        .iter()
                        .map(|node| {
                            json!({
                                "node_id": node.node_id,
                                "node_name": node.node_name,
                                "tenant_id": node.tenant_id,
                                "virtual_ip": node.virtual_ip,
                                "revoked": node.revoked,
                                "cert_not_after": node.cert_not_after,
                                "updated_at": node.updated_at,
                            })
                        })
                        .collect();
                    if json_output {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "result": { "items": items }
                            }))
                            .unwrap()
                        );
                    } else {
                        println!(
                            "{:<38} {:<22} {:<16} {:<8} CERT EXPIRES",
                            "NODE ID", "NAME", "VIRTUAL IP", "REVOKED"
                        );
                        for node in &nodes {
                            println!(
                                "{:<38} {:<22} {:<16} {:<8} {}",
                                node.node_id,
                                truncate(&node.node_name, 22),
                                node.virtual_ip,
                                node.revoked,
                                node.cert_not_after.to_rfc3339()
                            );
                        }
                    }
                    0
                }
                Err(error) => emit_error(json_output, error),
            }
        }
        NodeCommand::Revoke {
            store: store_args,
            node_id,
        } => {
            let (_config, _paths, store) = match open_store(&store_args) {
                Ok(value) => value,
                Err(error) => return emit_error(json_output, error),
            };
            match store.revoke_node(&node_id) {
                Ok(record) => {
                    let _ = store.record_audit(
                        "cli",
                        "node.revoke",
                        Some(node_id.as_str()),
                        "success",
                        None,
                    );
                    if json_output {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "result": {
                                    "node_id": record.node_id,
                                    "revoked": record.revoked,
                                    "revoked_at": record.updated_at,
                                }
                            }))
                            .unwrap()
                        );
                    } else {
                        println!("Revoked node {}", record.node_id);
                    }
                    0
                }
                Err(error) => emit_error(json_output, error),
            }
        }
    }
}

fn run_vip_list(json_output: bool, store_args: StoreArgs) -> i32 {
    let (config, _paths, store) = match open_store(&store_args) {
        Ok(value) => value,
        Err(error) => return emit_error(json_output, error),
    };
    match store.list_vip_allocations(&config.network.network_id) {
        Ok(items) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "result": { "items": items }
                    }))
                    .unwrap()
                );
            } else {
                println!("{:<38} {:<16} NODE ID", "VIP ID", "ADDRESS");
                for item in &items {
                    println!("{:<38} {:<16} {}", item.id, item.address, item.node_id);
                }
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn run_status(json_output: bool, status: StatusArgs) -> i32 {
    let StatusArgs {
        store: store_args,
        live,
        admin_url,
    } = status;
    if live {
        let admin = AdminArgs {
            config: store_args.config.clone(),
            data_dir: store_args.data_dir.clone(),
            admin_url,
            admin_cert: None,
            admin_key: None,
            admin_ca: None,
        };
        let target = match resolve_admin_target(&admin) {
            Ok(target) => target,
            Err(error) => return emit_error(json_output, error),
        };
        return run_async_value(json_output, async move {
            let response =
                AdminClient::status(&target.url, &target.cert, &target.key, &target.ca).await?;
            serde_json::to_value(response)
                .map_err(|error| SkeinError::internal(format!("serialize status: {error}")))
        });
    }
    let (config, paths, store) = match open_store(&store_args) {
        Ok(value) => value,
        Err(error) => return emit_error(json_output, error),
    };
    let status = (|| -> SkeinResult<Value> {
        let nodes = store.list_nodes(Some(&config.network.network_id))?;
        let revoked = nodes.iter().filter(|node| node.revoked).count();
        let now = Utc::now();
        let tokens = store.list_enrollment_tokens()?;
        let active_tokens = tokens
            .iter()
            .filter(|token| !token.revoked && token.expires_at > now && token.uses < token.max_uses)
            .count();
        Ok(json!({
            "region": config.region,
            "role": config.role,
            "network": config.network,
            "total_nodes": nodes.len(),
            "revoked_nodes": revoked,
            "active_enrollment_tokens": active_tokens,
            "database_path": paths.database.display().to_string(),
            "protocol_version": AGENT_PROTOCOL_MAX,
        }))
    })();
    match status {
        Ok(value) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "ok": true, "result": value })).unwrap()
                );
            } else {
                println!("Region: {}", value["region"]);
                println!("Role: {}", value["role"]);
                println!(
                    "Network: {} ({} MTU {} metric {})",
                    value["network"]["network_id"],
                    value["network"]["cidr"],
                    value["network"]["mtu"],
                    value["network"]["interface_metric"]
                );
                println!(
                    "Nodes: {} (revoked {}), active enrollment tokens: {}",
                    value["total_nodes"], value["revoked_nodes"], value["active_enrollment_tokens"]
                );
                println!("Database: {}", value["database_path"]);
            }
            0
        }
        Err(error) => emit_error(json_output, error),
    }
}

fn open_store(args: &StoreArgs) -> SkeinResult<(ServerConfig, ServerPaths, Arc<ServerStore>)> {
    let config = load_config(&args.config, false)?;
    let paths = ServerPaths::resolve(
        &config,
        Some(Path::new(&args.config)),
        args.data_dir.as_deref(),
    )?;
    paths.ensure_initialized()?;
    let store = Arc::new(ServerStore::open(&paths.database)?);
    Ok((config, paths, store))
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut output: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    output.push('…');
    output
}

fn emit_error(json_output: bool, error: SkeinError) -> i32 {
    let code = error.code.exit_code();
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": false,
                "error": error,
            }))
            .unwrap()
        );
    } else {
        eprintln!("error[{}]: {}", error.code, error.message);
        if let Some(details) = &error.details {
            eprintln!("{details}");
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quickstart_parses_with_zero_arguments() {
        let args = Args::try_parse_from(["skein-server", "quickstart"]).unwrap();
        assert!(!args.json);
        let Command::Quickstart(quickstart) = args.command else {
            panic!("expected quickstart command");
        };
        assert!(quickstart.data_dir.is_none());
        assert!(quickstart.config_path.is_none());
        assert!(quickstart.public_host.is_none());
        assert!(quickstart.listen.is_none());
        assert!(quickstart.relay_listen.is_none());
        assert!(quickstart.port.is_none());
        assert!(quickstart.relay_port.is_none());
        assert!(quickstart.admin_listen.is_none());
        assert!(quickstart.health_listen.is_none());
        assert!(quickstart.metrics_listen.is_none());
        assert_eq!(quickstart.region, "local");
        assert_eq!(quickstart.network_name, "default");
        assert_eq!(quickstart.cidr, "10.88.0.0/24");
        assert_eq!(quickstart.mtu, 1380);
        assert_eq!(quickstart.metric, 5300);
        assert_eq!(quickstart.cert_ttl_s, 86_400);
        assert_eq!(quickstart.relay_ticket_ttl_s, 60);
        assert_eq!(quickstart.node_offline_timeout_s, 30);
        assert!(!quickstart.force);
        assert!(!quickstart.background);
        assert!(!quickstart.init_only);
    }

    #[test]
    fn install_alias_accepts_json_and_optional_overrides() {
        let args = Args::try_parse_from([
            "skein-server",
            "--json",
            "install",
            "--data-dir",
            "D:\\skein-test",
            "--public-host",
            "vpn.example.com",
            "--port",
            "9443",
            "--background",
        ])
        .unwrap();
        assert!(args.json);
        let Command::Quickstart(quickstart) = args.command else {
            panic!("expected quickstart command");
        };
        assert_eq!(quickstart.data_dir, Some(PathBuf::from("D:\\skein-test")));
        assert_eq!(quickstart.public_host.as_deref(), Some("vpn.example.com"));
        assert_eq!(quickstart.port, Some(9443));
        assert!(quickstart.background);
        assert!(!quickstart.init_only);
    }

    #[test]
    fn quickstart_background_and_init_only_conflict() {
        assert!(
            Args::try_parse_from(["skein-server", "quickstart", "--background", "--init-only"])
                .is_err()
        );
    }
}
