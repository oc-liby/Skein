//! Command-line definitions for the `skein` local AI/human interface.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "skein",
    version,
    about = "Skein local SSH manager CLI (connects to a running skein-daemon)"
)]
pub struct Cli {
    /// Emit structured JSON on stdout (errors included).
    #[arg(long, global = true)]
    pub json: bool,
    /// Override the Skein data directory used to discover the daemon endpoint.
    #[arg(long, global = true, env = "SKEIN_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
    /// Override the IPC endpoint (Unix socket, Windows pipe, or tcp://127.0.0.1:<port>).
    #[arg(long, global = true, env = "SKEIN_IPC_ENDPOINT")]
    pub ipc: Option<String>,
    /// Local IPC request timeout in milliseconds (default: 30000; legacy alias: --timeout-ms).
    #[arg(long = "ipc-timeout-ms", global = true, default_value_t = 30_000)]
    pub timeout_ms: u64,
    /// Validate and preview a mutating request without persisting changes.
    #[arg(long, global = true)]
    pub dry_run: bool,
    /// Opaque idempotency key for retry-safe mutations (1-128 ASCII chars).
    #[arg(long, global = true)]
    pub idempotency_key: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

pub fn normalize_legacy_ipc_timeout_args(args: Vec<OsString>) -> Vec<OsString> {
    const GLOBAL_VALUE_OPTIONS: &[&str] = &[
        "--data-dir",
        "--ipc",
        "--ipc-timeout-ms",
        "--timeout-ms",
        "--idempotency-key",
    ];
    let mut command_index = None;
    let mut index = 1;
    while index < args.len() {
        let text = args[index].to_string_lossy();
        if text == "--" {
            break;
        }
        if text.starts_with('-') {
            if !text.contains('=') && GLOBAL_VALUE_OPTIONS.contains(&text.as_ref()) {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        command_index = Some(index);
        break;
    }
    let network_test_index = command_index.and_then(|command_index| {
        if args[command_index].to_str() != Some("network") {
            return None;
        }
        let mut index = command_index + 1;
        while index < args.len() {
            let text = args[index].to_string_lossy();
            if text == "--" {
                return None;
            }
            if text.starts_with('-') {
                if !text.contains('=') && GLOBAL_VALUE_OPTIONS.contains(&text.as_ref()) {
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }
            return (text == "test").then_some(index);
        }
        None
    });
    let mut normalized = args;
    for (index, arg) in normalized.iter_mut().enumerate().skip(1) {
        let text = arg.to_string_lossy().into_owned();
        if command_index.is_some_and(|command_index| index > command_index) && text == "--" {
            break;
        }
        if network_test_index.is_some_and(|test_index| index > test_index) {
            continue;
        }
        if text == "--timeout-ms" {
            *arg = OsString::from("--ipc-timeout-ms");
        } else if let Some(value) = text.strip_prefix("--timeout-ms=") {
            *arg = OsString::from(format!("--ipc-timeout-ms={value}"));
        }
    }
    normalized
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Query daemon health, storage, connections, and event sequence.
    Health,
    /// Show the resolved IPC endpoint, daemon status, hosts, and sessions.
    Status,
    /// Show product and protocol version capabilities.
    Version,
    /// Manage SSH host configurations.
    #[command(
        after_help = "Examples:\n  skein host list --search vps\n  skein host create --name \"VPS 43.161.223.60\" --hostname 43.161.223.60 --username root\n  skein --json host export --host tag:vps --output vps-hosts.json"
    )]
    Host(Box<HostArgs>),
    /// Manage host groups.
    Group(Box<GroupArgs>),
    /// Inspect, wait for, print logs from, or cancel asynchronous operations.
    #[command(
        after_help = "Examples:\n  skein operation wait op_... --wait-timeout-ms 60000\n  skein operation logs op_...\n  skein operation kill op_...\n  skein --json operation get op_...\n\nExec output is captured when the operation finishes; `operation logs` does not stream a running command."
    )]
    Operation(OperationArgs),
    /// Subscribe to the realtime event stream (NDJSON with --json).
    Events(EventsArgs),
    /// Execute a JSON batch of RPC operations.
    Batch(BatchArgs),
    /// Manage encrypted credentials (metadata-only; secrets are written once via stdin).
    Credential(CredentialArgs),
    /// Open and operate remote PTY sessions.
    #[command(
        after_help = "Examples:\n  skein session open host_...\n  skein session read ses_... --offset 0 --max-bytes 65536 --strip-ansi\n  skein --json session read ses_... --offset 0"
    )]
    Session(SessionArgs),
    /// Execute a non-interactive command on a host or existing session.
    #[command(
        after_help = "Examples:\n  skein exec --host \"VPS 43.161.223.60\" --command 'uname -a'\n  skein exec --host ubuntu --command 'echo ok' --quiet\n  skein exec --hosts tag:vps --command 'uptime'\n  skein exec --host ubuntu --detach --command 'sleep 60'\n  skein exec --host ubuntu --shell-escape -- printf '%s\\n' 'hello world'\n  skein operation wait op_... --wait-timeout-ms 60000\n\n--host and --hosts accept host IDs, exact names, hostnames, tags, or explicit tag:<tag> references.\nTrailing `-- <args...>` is joined verbatim by default; --shell-escape applies POSIX shell quoting.\n--quiet/--raw writes only remote stdout/stderr and is incompatible with --json, --dry-run, --detach, and --hosts."
    )]
    Exec(ExecArgs),
    /// Upload or download files over SFTP.
    #[command(
        after_help = "Examples:\n  skein sftp ls --host ubuntu /var/log --max-entries 200\n  skein sftp put --host ubuntu ./app.tar.gz /tmp/app.tar.gz --verify sha256\n  skein sftp put --host ubuntu --recursive ./dist /srv/app\n  skein sftp get --session ses_... --recursive /srv/app ./downloads"
    )]
    Sftp(SftpArgs),
    /// Inspect or change daemon settings.
    Settings(SettingsArgs),
    /// Query or export the redacted audit log.
    Audit(AuditArgs),
    /// Collect a redacted daemon/database/vault diagnostic snapshot.
    Diagnose,
    /// Manage the local virtual-LAN network and node runtime.
    Network(NetworkArgs),
    /// Manage target service definitions for P2P port forwarding.
    Service(ServiceArgs),
    /// Manage local loopback forwards that reuse the virtual LAN path.
    Forward(ForwardArgs),
    /// Inspect, enroll, deploy, or revoke virtual-LAN nodes.
    Node(NodeArgs),
    /// Inspect virtual IP allocations.
    Vip(VipArgs),
}

#[derive(Debug, Args)]
pub struct NetworkArgs {
    #[command(subcommand)]
    pub command: NetworkCommand,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum NetworkCommand {
    /// Show the complete real-time virtual-LAN snapshot.
    Status,
    /// Test coordination-server reachability and discover network metadata.
    Test(NetworkTestArgs),
    /// Connect the local daemon's embedded node to a coordination server.
    Connect(NetworkConnectArgs),
    /// Disconnect the local node and clean up its interface and routes.
    Disconnect,
    /// List nodes registered on the coordination server (admin mTLS).
    #[command(name = "nodes", alias = "server-nodes")]
    Nodes(NetworkServerNodesArgs),
    /// Manage network-scoped mesh groups on the coordination server (admin mTLS).
    Group(NetworkGroupArgs),
    /// Generate short-lived node enrollment tokens on a self-hosted server.
    Token(NetworkTokenArgs),
    /// Switch the local peer path policy between automatic direct and relay-only.
    #[command(name = "direct-mode")]
    DirectMode(NetworkDirectModeArgs),
}

#[derive(Debug, Args)]
pub struct NetworkTestArgs {
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "relay-url")]
    pub relay_url: Option<String>,
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    pub failover_relay_urls: Vec<String>,
    #[arg(long = "ca-file")]
    pub ca_file: Option<String>,
    #[arg(long = "network-id")]
    pub network_id: Option<String>,
    #[arg(id = "network_test_timeout_ms", long = "timeout-ms")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum NetworkDirectModeArg {
    Auto,
    #[value(name = "relay-only", alias = "relay_only")]
    RelayOnly,
}

impl NetworkDirectModeArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::RelayOnly => "relay_only",
        }
    }
}

#[derive(Debug, Args)]
pub struct NetworkDirectModeArgs {
    #[arg(value_enum)]
    pub mode: NetworkDirectModeArg,
}

#[derive(Debug, Args)]
pub struct ServiceArgs {
    #[command(subcommand)]
    pub command: ServiceCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ForwardProtocolArg {
    Tcp,
    Udp,
}

impl ForwardProtocolArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ServiceCommand {
    /// List service definitions.
    #[command(alias = "ls")]
    List,
    /// Fetch one service definition.
    #[command(alias = "show")]
    Get { id: String },
    /// Create a target service definition with optional target policy.
    #[command(alias = "add")]
    Create(ServiceCreateArgs),
    /// Update a service definition.
    Update(ServiceUpdateArgs),
    /// Delete an unreferenced service definition.
    #[command(alias = "rm")]
    Delete {
        id: String,
        #[arg(long)]
        revision: Option<u64>,
    },
}

#[derive(Debug, Args)]
pub struct ServiceCreateArgs {
    /// JSON file matching service.create params; use `-` for stdin.
    #[arg(long)]
    pub file: Option<String>,
    /// Configured virtual-LAN network ID.
    #[arg(long, conflicts_with = "file")]
    pub network_id: Option<String>,
    /// Service name, unique per network.
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    /// Target node ID from `skein node list`.
    #[arg(long = "node-id", conflicts_with = "file")]
    pub node_id: Option<String>,
    /// Target protocol: tcp or udp.
    #[arg(long, value_enum, conflicts_with = "file")]
    pub protocol: Option<ForwardProtocolArg>,
    /// Target IPv4 address inside the virtual LAN.
    #[arg(long = "remote-virtual-ip", conflicts_with = "file")]
    pub remote_virtual_ip: Option<String>,
    /// Target port on the remote node.
    #[arg(long = "remote-port", conflicts_with = "file")]
    pub remote_port: Option<u16>,
    /// Allowed target IPv4 CIDR (repeatable; empty means virtual LAN only).
    #[arg(long = "allowed-cidr", conflicts_with = "file")]
    pub allowed_cidrs: Vec<String>,
    /// Denied target IPv4 CIDR (repeatable; deny wins).
    #[arg(long = "denied-cidr", conflicts_with = "file")]
    pub denied_cidrs: Vec<String>,
    /// Allowed target port (repeatable; empty means unrestricted).
    #[arg(long = "allowed-port", conflicts_with = "file")]
    pub allowed_ports: Vec<u16>,
    /// Denied target port (repeatable; deny wins).
    #[arg(long = "denied-port", conflicts_with = "file")]
    pub denied_ports: Vec<u16>,
    /// Expose this VIP port via the target Agent's explicit 127.0.0.1 proxy.
    #[arg(long = "loopback-port", conflicts_with = "file")]
    pub loopback_port: Option<u16>,
}

#[derive(Debug, Args)]
pub struct ServiceUpdateArgs {
    pub id: String,
    /// JSON object containing only ServicePatch fields; `-` reads stdin.
    #[arg(long)]
    pub file: Option<String>,
    /// Change the service name.
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    /// Change the target node.
    #[arg(long = "node-id", conflicts_with = "file")]
    pub node_id: Option<String>,
    /// Change the target protocol.
    #[arg(long, value_enum, conflicts_with = "file")]
    pub protocol: Option<ForwardProtocolArg>,
    /// Change the target virtual IP.
    #[arg(long = "remote-virtual-ip", conflicts_with = "file")]
    pub remote_virtual_ip: Option<String>,
    /// Change the target port.
    #[arg(long = "remote-port", conflicts_with = "file")]
    pub remote_port: Option<u16>,
    /// Replace allowed target IPv4 CIDRs.
    #[arg(long = "allowed-cidr", conflicts_with = "file")]
    pub allowed_cidrs: Vec<String>,
    /// Replace denied target IPv4 CIDRs.
    #[arg(long = "denied-cidr", conflicts_with = "file")]
    pub denied_cidrs: Vec<String>,
    /// Replace allowed target ports.
    #[arg(long = "allowed-port", conflicts_with = "file")]
    pub allowed_ports: Vec<u16>,
    /// Replace denied target ports.
    #[arg(long = "denied-port", conflicts_with = "file")]
    pub denied_ports: Vec<u16>,
    /// Switch the service to a target-side 127.0.0.1 proxy on this loopback port.
    #[arg(
        long = "loopback-port",
        conflicts_with_all = ["file", "virtual_ip_target"]
    )]
    pub loopback_port: Option<u16>,
    /// Switch the service back to a target listening on the virtual IP/wildcard.
    #[arg(
        long = "virtual-ip-target",
        conflicts_with_all = ["file", "loopback_port"]
    )]
    pub virtual_ip_target: bool,
    /// Optimistic-lock revision. If omitted, the CLI fetches the current revision.
    #[arg(long)]
    pub revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct ForwardArgs {
    #[command(subcommand)]
    pub command: ForwardCommand,
}

#[derive(Debug, Subcommand)]
pub enum ForwardCommand {
    /// List local forwards with live status and traffic counters.
    #[command(alias = "ls")]
    List,
    /// Fetch one forward.
    #[command(alias = "show")]
    Get { id: String },
    /// Create a loopback forward bound to an existing service.
    #[command(alias = "add")]
    Create(ForwardCreateArgs),
    /// Update a forward definition.
    Update(ForwardUpdateArgs),
    /// Delete a forward and stop its local listener.
    #[command(alias = "rm")]
    Delete {
        id: String,
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Start a forward using the existing virtual LAN path.
    Start { id: String },
    /// Stop a forward and release its local port.
    Stop { id: String },
    /// Show the indexed forward status snapshot (all or one).
    Status { id: Option<String> },
    /// Show persisted forward traffic history samples.
    History {
        /// Forward ID to filter (all forwards when omitted).
        id: Option<String>,
        /// Include samples at or after this RFC3339 timestamp.
        #[arg(long)]
        since: Option<String>,
        /// Include samples at or before this RFC3339 timestamp.
        #[arg(long)]
        until: Option<String>,
        /// Maximum samples to return (default 200, max 5000).
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[derive(Debug, Args)]
pub struct ForwardCreateArgs {
    /// JSON file matching forward.create params; use `-` for stdin.
    #[arg(long)]
    pub file: Option<String>,
    /// Forward name, unique per network.
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    /// Service definition to expose locally.
    #[arg(long = "service-id", conflicts_with = "file")]
    pub service_id: Option<String>,
    /// Local bind address (defaults to loopback 127.0.0.1).
    #[arg(
        long = "bind-address",
        default_value = "127.0.0.1",
        conflicts_with = "file"
    )]
    pub bind_address: String,
    /// Local port to listen on.
    #[arg(long = "local-port", conflicts_with = "file")]
    pub local_port: Option<u16>,
    /// Maximum concurrent TCP connections or UDP client sessions.
    #[arg(
        long = "max-connections",
        default_value_t = 128,
        conflicts_with = "file"
    )]
    pub max_connections: u32,
    /// Idle timeout in milliseconds.
    #[arg(
        long = "idle-timeout-ms",
        default_value_t = 300_000,
        conflicts_with = "file"
    )]
    pub idle_timeout_ms: u64,
    /// Explicitly allow binding to a non-loopback address.
    #[arg(long = "allow-non-loopback", conflicts_with = "file")]
    pub allow_non_loopback: bool,
}

#[derive(Debug, Args)]
pub struct ForwardUpdateArgs {
    pub id: String,
    /// JSON object containing only ForwardPatch fields; `-` reads stdin.
    #[arg(long)]
    pub file: Option<String>,
    /// Change the forward name.
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    /// Point the forward at another service definition.
    #[arg(long = "service-id", conflicts_with = "file")]
    pub service_id: Option<String>,
    /// Change the local bind address.
    #[arg(long = "bind-address", conflicts_with = "file")]
    pub bind_address: Option<String>,
    /// Change the local listen port.
    #[arg(long = "local-port", conflicts_with = "file")]
    pub local_port: Option<u16>,
    /// Change the concurrency/session limit.
    #[arg(long = "max-connections", conflicts_with = "file")]
    pub max_connections: Option<u32>,
    /// Change the idle timeout in milliseconds.
    #[arg(long = "idle-timeout-ms", conflicts_with = "file")]
    pub idle_timeout_ms: Option<u64>,
    /// Explicitly allow a non-loopback bind address.
    #[arg(long = "allow-non-loopback", conflicts_with = "file")]
    pub allow_non_loopback: bool,
    /// Optimistic-lock revision. If omitted, the CLI fetches the current revision.
    #[arg(long)]
    pub revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct NetworkTokenArgs {
    #[command(subcommand)]
    pub command: NetworkTokenCommand,
}

#[derive(Debug, Subcommand)]
pub enum NetworkTokenCommand {
    /// Create a one-time short-lived enrollment token via the server admin plane.
    Create(NetworkTokenCreateArgs),
}

#[derive(Debug, Args, Clone)]
pub struct EnrollmentTokenArgs {
    /// One-time enrollment token (prefer --token-file or --token-stdin).
    #[arg(long)]
    pub token: Option<String>,
    /// Read the enrollment token from a local file.
    #[arg(long = "token-file")]
    pub token_file: Option<String>,
    /// Read the enrollment token from stdin.
    #[arg(long = "token-stdin")]
    pub token_stdin: bool,
}

#[derive(Debug, Args)]
pub struct NetworkConnectArgs {
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "node-name")]
    pub node_name: String,
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "relay-url")]
    pub relay_url: Option<String>,
    /// Additional coordination endpoints for multi-instance failover.
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    /// Additional relay endpoints for multi-region failover.
    #[arg(long = "failover-relay-url")]
    pub failover_relay_urls: Vec<String>,
    #[arg(long = "ca-file")]
    pub ca_file: Option<String>,
    #[command(flatten)]
    pub enrollment: EnrollmentTokenArgs,
    #[arg(long = "interface-name")]
    pub interface_name: Option<String>,
    #[arg(long = "listen-port")]
    pub listen_port: Option<u16>,
    /// Operate through the relay only (do not accept/attempt direct QUIC).
    #[arg(long = "relay-only")]
    pub relay_only: bool,
    /// Do not create the OS virtual network interface (diagnostics/tests).
    #[arg(long = "no-tun")]
    pub no_tun: bool,
    /// Reconnect this network automatically when the daemon starts.
    #[arg(long = "auto-connect")]
    pub auto_connect: bool,
    /// Explicit target-side 127.0.0.1 proxy allowlist for the embedded node.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    pub service_proxies: Vec<String>,
    /// Select a peer node to include in this node's small mesh (repeatable).
    #[arg(long = "node-id", alias = "select-node")]
    pub node_ids: Vec<String>,
    /// Mesh group name; defaults to a stable hash of the selected members.
    #[arg(long = "group")]
    pub group: Option<String>,
    /// Admin mTLS endpoint used for node directory and mesh group management.
    #[arg(long = "server-url", alias = "admin-url")]
    pub server_url: Option<String>,
    /// Admin client certificate file (mTLS, Admin CA).
    #[arg(long = "admin-cert-file")]
    pub admin_cert_file: Option<String>,
    /// Admin client private key file (mTLS, Admin CA).
    #[arg(long = "admin-key-file")]
    pub admin_key_file: Option<String>,
    /// Admin CA certificate file used to verify the admin endpoint.
    #[arg(long = "admin-ca-file")]
    pub admin_ca_file: Option<String>,
    /// Return immediately after starting the operation.
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Args, Clone)]
pub struct AdminEndpointArgs {
    /// Admin mTLS endpoint of the user-deployed coordination server.
    #[arg(long = "server-url", alias = "admin-url")]
    pub server_url: String,
    #[arg(long = "admin-cert-file")]
    pub admin_cert_file: String,
    #[arg(long = "admin-key-file")]
    pub admin_key_file: String,
    #[arg(long = "admin-ca-file")]
    pub admin_ca_file: String,
    #[arg(long = "network-id")]
    pub network_id: String,
}

#[derive(Debug, Args)]
pub struct NetworkServerNodesArgs {
    #[command(flatten)]
    pub admin: AdminEndpointArgs,
}

#[derive(Debug, Args)]
pub struct NetworkGroupArgs {
    #[command(subcommand)]
    pub command: NetworkGroupCommand,
}

#[derive(Debug, Subcommand)]
pub enum NetworkGroupCommand {
    /// Create a network-scoped mesh group.
    Create(NetworkGroupCreateArgs),
    /// List mesh groups in a network.
    List(NetworkGroupListArgs),
    /// Update a mesh group's name or membership.
    Update(NetworkGroupUpdateArgs),
    /// Delete a mesh group.
    Delete(NetworkGroupDeleteArgs),
}

#[derive(Debug, Args)]
pub struct NetworkGroupCreateArgs {
    #[command(flatten)]
    pub admin: AdminEndpointArgs,
    #[arg(long)]
    pub name: String,
    /// Explicit member node ID (repeatable).
    #[arg(long = "node-id")]
    pub node_ids: Vec<String>,
    /// Create the explicit full-mesh group (every node in the network).
    #[arg(long = "all-nodes")]
    pub all_nodes: bool,
}

#[derive(Debug, Args)]
pub struct NetworkGroupListArgs {
    #[command(flatten)]
    pub admin: AdminEndpointArgs,
}

#[derive(Debug, Args)]
pub struct NetworkGroupUpdateArgs {
    #[command(flatten)]
    pub admin: AdminEndpointArgs,
    pub group_id: String,
    #[arg(long)]
    pub name: Option<String>,
    /// Replace the member list with these node IDs (repeatable).
    #[arg(long = "node-id", conflicts_with = "clear_nodes")]
    pub node_ids: Vec<String>,
    /// Clear the explicit member list.
    #[arg(long = "clear-nodes", conflicts_with = "node_ids")]
    pub clear_nodes: bool,
    /// Convert the group into the explicit full-mesh group.
    #[arg(long = "all-nodes", conflicts_with = "explicit_nodes")]
    pub all_nodes: bool,
    /// Convert the group into an explicit-membership group.
    #[arg(long = "explicit-nodes", conflicts_with = "all_nodes")]
    pub explicit_nodes: bool,
    #[arg(long)]
    pub revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct NetworkGroupDeleteArgs {
    #[command(flatten)]
    pub admin: AdminEndpointArgs,
    pub group_id: String,
    #[arg(long)]
    pub revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct NetworkTokenCreateArgs {
    /// Admin TLS endpoint of the user-deployed coordination server.
    #[arg(long = "admin-url")]
    pub admin_url: String,
    #[arg(long = "admin-cert-file")]
    pub admin_cert_file: String,
    #[arg(long = "admin-key-file")]
    pub admin_key_file: String,
    #[arg(long = "admin-ca-file")]
    pub admin_ca_file: String,
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "tenant-id", default_value = "default")]
    pub tenant_id: String,
    #[arg(long = "node-name")]
    pub node_name: Option<String>,
    #[arg(long = "ttl-seconds", default_value_t = 600)]
    pub ttl_seconds: u64,
}

#[derive(Debug, Args)]
pub struct NodeArgs {
    #[command(subcommand)]
    pub command: NodeCommand,
}

#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    /// List nodes known to the local network runtime (local + peers).
    #[command(alias = "ls")]
    List,
    /// Enroll the local daemon node once (without starting the data plane).
    Enroll(NodeEnrollArgs),
    /// Deploy and optionally start the Agent on a known SSH host.
    Deploy(NodeDeployArgs),
    /// Generate a regular Agent install command and service definition.
    #[command(name = "install-command")]
    InstallCommand(NodeInstallCommandArgs),
    /// Export the single-file Agent binary and a copyable start command.
    #[command(name = "agent-export", alias = "agent-bundle")]
    AgentExport(NodeAgentExportArgs),
    /// Revoke a node through the coordination server admin plane.
    Revoke(NodeRevokeArgs),
}

#[derive(Debug, Args)]
pub struct NodeEnrollArgs {
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "node-name")]
    pub node_name: String,
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    #[arg(long = "ca-file")]
    pub ca_file: Option<String>,
    #[command(flatten)]
    pub enrollment: EnrollmentTokenArgs,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DeployServiceModeArg {
    #[value(name = "systemd-user")]
    SystemdUser,
    #[value(name = "systemd-system")]
    SystemdSystem,
    #[value(name = "user-process")]
    UserProcess,
    #[value(name = "files-only")]
    FilesOnly,
}

impl DeployServiceModeArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SystemdUser => "systemd_user",
            Self::SystemdSystem => "systemd_system",
            Self::UserProcess => "user_process",
            Self::FilesOnly => "files_only",
        }
    }
}

#[derive(Debug, Args)]
pub struct NodeDeployArgs {
    /// Configured SSH host ID to deploy onto.
    #[arg(long = "host-id")]
    pub host_id: String,
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "node-name")]
    pub node_name: String,
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "relay-url")]
    pub relay_url: Option<String>,
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    pub failover_relay_urls: Vec<String>,
    /// Local PEM CA certificate to upload to the target host.
    #[arg(long = "ca-file")]
    pub ca_file: String,
    /// Local path to the skein-agent binary to upload.
    #[arg(long = "agent-binary")]
    pub agent_binary: String,
    #[command(flatten)]
    pub enrollment: EnrollmentTokenArgs,
    #[arg(long = "service-mode", value_enum, default_value_t = DeployServiceModeArg::UserProcess)]
    pub service_mode: DeployServiceModeArg,
    #[arg(long = "remote-bin-dir")]
    pub remote_bin_dir: Option<String>,
    #[arg(long = "relay-only")]
    pub relay_only: bool,
    #[arg(long = "no-tun")]
    pub no_tun: bool,
    #[arg(long = "force-install")]
    pub force_install: bool,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    pub service_proxies: Vec<String>,
    /// Upload only the Agent binary and launch it with --background (no remote config/script files).
    #[arg(long = "single-binary")]
    pub single_binary: bool,
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    #[arg(long = "wait-timeout-ms", default_value_t = 60_000)]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct NodeInstallCommandArgs {
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "node-name")]
    pub node_name: String,
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "relay-url")]
    pub relay_url: Option<String>,
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    pub failover_relay_urls: Vec<String>,
    #[arg(long = "ca-file")]
    pub ca_file: Option<String>,
    #[command(flatten)]
    pub enrollment: EnrollmentTokenArgs,
    #[arg(long)]
    pub platform: Option<String>,
    #[arg(long = "agent-binary", default_value = "skein-agent")]
    pub agent_binary: String,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    pub service_proxies: Vec<String>,
}

#[derive(Debug, Args)]
pub struct NodeAgentExportArgs {
    #[arg(long = "network-id")]
    pub network_id: String,
    #[arg(long = "node-name")]
    pub node_name: String,
    #[arg(long = "coordination-url")]
    pub coordination_url: String,
    #[arg(long = "relay-url")]
    pub relay_url: Option<String>,
    #[arg(long = "failover-coordination-url")]
    pub failover_coordination_urls: Vec<String>,
    #[arg(long = "failover-relay-url")]
    pub failover_relay_urls: Vec<String>,
    #[arg(long = "ca-file")]
    pub ca_file: Option<String>,
    /// Override the Agent binary to export; defaults to the packaged sidecar.
    #[arg(long = "agent-binary")]
    pub agent_binary: Option<String>,
    /// Directory for the exported single binary; defaults to the user download directory.
    #[arg(long = "output-dir")]
    pub output_dir: Option<String>,
    #[arg(long = "relay-only")]
    pub relay_only: bool,
    #[arg(long = "no-tun")]
    pub no_tun: bool,
    /// Expose a target 127.0.0.1 service on the virtual IP (repeatable), e.g. tcp:8080=8080.
    #[arg(long = "service-proxy", alias = "loopback-proxy")]
    pub service_proxies: Vec<String>,
    #[command(flatten)]
    pub enrollment: EnrollmentTokenArgs,
}

#[derive(Debug, Args)]
pub struct NodeRevokeArgs {
    #[arg(long = "admin-url")]
    pub admin_url: String,
    #[arg(long = "admin-cert-file")]
    pub admin_cert_file: String,
    #[arg(long = "admin-key-file")]
    pub admin_key_file: String,
    #[arg(long = "admin-ca-file")]
    pub admin_ca_file: String,
    #[arg(long = "node-id")]
    pub node_id: String,
}

#[derive(Debug, Args)]
pub struct VipArgs {
    #[command(subcommand)]
    pub command: VipCommand,
}

#[derive(Debug, Subcommand)]
pub enum VipCommand {
    /// List virtual IPs currently known to the local network runtime.
    #[command(alias = "ls")]
    List,
}

#[derive(Debug, Args)]
pub struct HostArgs {
    #[command(subcommand)]
    pub command: HostCommand,
}

#[derive(Debug, Subcommand)]
pub enum HostCommand {
    /// List hosts with search, group, and tag filters.
    #[command(alias = "ls")]
    List(HostListArgs),
    /// Fetch one host by ID.
    #[command(alias = "show")]
    Get { id: String },
    /// Create a host from flags or a JSON file (`--file -` reads stdin).
    #[command(alias = "add")]
    Create(HostCreateArgs),
    /// Patch a host. Revision is auto-read unless `--revision` is supplied.
    Update(HostUpdateArgs),
    /// Delete a host.
    #[command(alias = "rm")]
    Delete {
        id: String,
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Start an asynchronous connectivity test (direct TCP or proxy/jump SSH).
    Test(HostTestArgs),
    /// Export portable host configuration JSON without secrets.
    Export(HostExportArgs),
    /// Import host configuration JSON with conflict handling.
    Import(HostImportArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HostSortArg {
    Name,
    Hostname,
    CreatedAt,
    UpdatedAt,
}

impl HostSortArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Hostname => "hostname",
            Self::CreatedAt => "created_at",
            Self::UpdatedAt => "updated_at",
        }
    }
}

#[derive(Debug, Args)]
pub struct HostListArgs {
    /// Free-text search across name, hostname, username, description, group, tags.
    #[arg(long)]
    pub search: Option<String>,
    /// Filter by group ID.
    #[arg(long)]
    pub group: Option<String>,
    /// Filter by tag (repeatable; all tags must match, case-insensitive).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long, default_value_t = 50)]
    pub limit: u32,
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    #[arg(long, value_enum, default_value_t = HostSortArg::Name)]
    pub sort: HostSortArg,
    #[arg(long)]
    pub desc: bool,
}

#[derive(Debug, Args)]
pub struct HostCreateArgs {
    /// JSON file matching host.create params; use `-` for stdin.
    #[arg(long)]
    pub file: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub hostname: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub port: Option<u16>,
    #[arg(long, conflicts_with = "file")]
    pub username: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub description: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub group: Option<String>,
    #[arg(long = "tag", conflicts_with = "file")]
    pub tags: Vec<String>,
    #[arg(long = "credential-ref", conflicts_with = "file")]
    pub credential_ref: Option<String>,
    #[arg(long = "network-node", conflicts_with = "file")]
    pub network_node: Option<String>,
    #[arg(long = "proxy-url", conflicts_with = "file")]
    pub proxy_url: Option<String>,
    #[arg(long = "proxy-credential-ref", conflicts_with = "file")]
    pub proxy_credential_ref: Option<String>,
    #[arg(long = "jump-host", conflicts_with = "file")]
    pub jump_hosts: Vec<String>,
    #[arg(long = "connect-timeout-ms", conflicts_with = "file")]
    pub connect_timeout_ms: Option<u32>,
    #[arg(long = "keepalive-interval-s", conflicts_with = "file")]
    pub keepalive_interval_s: Option<u32>,
    #[arg(long = "keepalive-max-misses", conflicts_with = "file")]
    pub keepalive_max_misses: Option<u32>,
    #[arg(long, conflicts_with = "file")]
    pub encoding: Option<String>,
    #[arg(long, value_enum, conflicts_with = "file")]
    pub host_key_policy: Option<HostKeyPolicyArg>,
    #[arg(long = "known-hosts", conflicts_with = "file")]
    pub known_hosts_path: Option<String>,
    #[arg(long = "host-key-pin", conflicts_with = "file")]
    pub host_key_pin: Option<String>,
    #[arg(long = "ssh-kex", conflicts_with = "file")]
    pub ssh_kex: Vec<String>,
    #[arg(long = "ssh-cipher", conflicts_with = "file")]
    pub ssh_ciphers: Vec<String>,
    #[arg(long = "ssh-mac", conflicts_with = "file")]
    pub ssh_macs: Vec<String>,
    #[arg(long = "ssh-host-key", conflicts_with = "file")]
    pub ssh_host_keys: Vec<String>,
    #[arg(long = "no-reconnect", conflicts_with = "file")]
    pub no_reconnect: bool,
    #[arg(long = "reconnect-max-attempts", conflicts_with = "file")]
    pub reconnect_max_attempts: Option<u32>,
    #[arg(long = "reconnect-initial-delay-ms", conflicts_with = "file")]
    pub reconnect_initial_delay_ms: Option<u32>,
    #[arg(long = "reconnect-max-delay-ms", conflicts_with = "file")]
    pub reconnect_max_delay_ms: Option<u32>,
}

#[derive(Debug, Args)]
pub struct HostUpdateArgs {
    pub id: String,
    /// JSON object containing only the HostPatch fields; `-` reads stdin.
    #[arg(long)]
    pub file: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub name: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub hostname: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub port: Option<u16>,
    #[arg(long, conflicts_with = "file")]
    pub username: Option<String>,
    #[arg(long, conflicts_with_all = ["file", "clear_description"])]
    pub description: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_description: bool,
    #[arg(long, conflicts_with_all = ["file", "clear_group"])]
    pub group: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_group: bool,
    #[arg(long = "tag", conflicts_with_all = ["file", "clear_tags"])]
    pub tags: Vec<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_tags: bool,
    #[arg(long = "credential-ref", conflicts_with_all = ["file", "clear_credential"])]
    pub credential_ref: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_credential: bool,
    #[arg(long = "network-node", conflicts_with_all = ["file", "clear_network_node"])]
    pub network_node: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_network_node: bool,
    #[arg(long = "proxy-url", conflicts_with_all = ["file", "clear_proxy_url"])]
    pub proxy_url: Option<String>,
    #[arg(long)]
    pub clear_proxy_url: bool,
    #[arg(
        long = "proxy-credential-ref",
        conflicts_with_all = ["file", "clear_proxy_credential"]
    )]
    pub proxy_credential_ref: Option<String>,
    #[arg(long)]
    pub clear_proxy_credential: bool,
    #[arg(long = "jump-host", conflicts_with_all = ["file", "clear_jump_hosts"])]
    pub jump_hosts: Vec<String>,
    #[arg(long)]
    pub clear_jump_hosts: bool,
    #[arg(long = "connect-timeout-ms", conflicts_with = "file")]
    pub connect_timeout_ms: Option<u32>,
    #[arg(long = "keepalive-interval-s", conflicts_with = "file")]
    pub keepalive_interval_s: Option<u32>,
    #[arg(long = "keepalive-max-misses", conflicts_with = "file")]
    pub keepalive_max_misses: Option<u32>,
    #[arg(long, conflicts_with = "file")]
    pub encoding: Option<String>,
    #[arg(long, value_enum, conflicts_with = "file")]
    pub host_key_policy: Option<HostKeyPolicyArg>,
    #[arg(long = "known-hosts", conflicts_with_all = ["file", "clear_known_hosts"])]
    pub known_hosts_path: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_known_hosts: bool,
    #[arg(long = "host-key-pin", conflicts_with_all = ["file", "clear_host_key_pin"])]
    pub host_key_pin: Option<String>,
    #[arg(long, conflicts_with = "file")]
    pub clear_host_key_pin: bool,
    #[arg(long = "ssh-kex", conflicts_with = "file")]
    pub ssh_kex: Vec<String>,
    #[arg(long = "ssh-cipher", conflicts_with = "file")]
    pub ssh_ciphers: Vec<String>,
    #[arg(long = "ssh-mac", conflicts_with = "file")]
    pub ssh_macs: Vec<String>,
    #[arg(long = "ssh-host-key", conflicts_with = "file")]
    pub ssh_host_keys: Vec<String>,
    #[arg(long, conflicts_with = "no_reconnect")]
    pub reconnect: bool,
    #[arg(long, conflicts_with = "reconnect")]
    pub no_reconnect: bool,
    #[arg(long = "reconnect-max-attempts", conflicts_with = "file")]
    pub reconnect_max_attempts: Option<u32>,
    #[arg(long = "reconnect-initial-delay-ms", conflicts_with = "file")]
    pub reconnect_initial_delay_ms: Option<u32>,
    #[arg(long = "reconnect-max-delay-ms", conflicts_with = "file")]
    pub reconnect_max_delay_ms: Option<u32>,
    /// Optimistic-lock revision. If omitted, the CLI fetches the current revision.
    #[arg(long)]
    pub revision: Option<u64>,
}

#[derive(Debug, Args)]
pub struct HostTestArgs {
    pub id: String,
    /// Wait for the operation to reach a terminal state.
    #[arg(long)]
    pub wait: bool,
    /// Operation wait timeout in milliseconds (max 300000).
    #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct HostExportArgs {
    /// Write the raw export document to a file instead of stdout.
    #[arg(long)]
    pub output: Option<String>,
    /// Export only the specified host IDs (repeatable).
    #[arg(long = "host")]
    pub hosts: Vec<String>,
    #[arg(long)]
    pub group: Option<String>,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ImportConflictPolicyArg {
    Fail,
    Skip,
    Overwrite,
    Rename,
}

impl ImportConflictPolicyArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Overwrite => "overwrite",
            Self::Rename => "rename",
        }
    }
}

#[derive(Debug, Args)]
pub struct HostImportArgs {
    /// JSON export document; use `-` for stdin.
    pub file: String,
    #[arg(long, value_enum, default_value_t = ImportConflictPolicyArg::Fail)]
    pub conflict_policy: ImportConflictPolicyArg,
    #[arg(long)]
    pub allow_missing_credentials: bool,
}

#[derive(Debug, Args)]
pub struct GroupArgs {
    #[command(subcommand)]
    pub command: GroupCommand,
}

#[derive(Debug, Subcommand)]
pub enum GroupCommand {
    /// List host groups.
    #[command(alias = "ls")]
    List,
    /// Show one host group by ID.
    #[command(alias = "show")]
    Get { id: String },
    /// Create a host group.
    #[command(alias = "add")]
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        order: Option<i32>,
    },
    /// Rename, reorder, or clear the description of a host group.
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, conflicts_with = "clear_description")]
        description: Option<String>,
        #[arg(long)]
        clear_description: bool,
        #[arg(long)]
        order: Option<i32>,
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Delete a host group.
    #[command(alias = "rm")]
    Delete {
        id: String,
        #[arg(long)]
        revision: Option<u64>,
    },
}

#[derive(Debug, Args)]
pub struct OperationArgs {
    #[command(subcommand)]
    pub command: OperationCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OperationStatusArg {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl OperationStatusArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum OperationCommand {
    /// Show one asynchronous operation by ID.
    Get { id: String },
    /// List recent asynchronous operations, optionally filtered by status.
    List {
        #[arg(long, value_enum)]
        status: Option<OperationStatusArg>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
        #[arg(long, default_value_t = 0)]
        offset: u32,
    },
    /// Wait for an asynchronous operation to finish.
    Wait {
        id: String,
        /// Wait timeout in milliseconds (default: 30000, max: 300000; separate from --ipc-timeout-ms).
        #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
        wait_timeout_ms: u64,
    },
    /// Cancel (or kill) a queued or running asynchronous operation.
    #[command(alias = "kill")]
    Cancel { id: String },
    /// Print captured stdout/stderr of a completed exec operation.
    Logs { id: String },
}

#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Topic filter (exact or trailing `*`). Repeatable; empty means all.
    #[arg(long = "topic")]
    pub topics: Vec<String>,
    /// Replay durable events after this sequence before streaming live events.
    #[arg(long = "after-seq")]
    pub after_seq: Option<u64>,
    /// Stop after emitting this many events (0 means unlimited).
    #[arg(long)]
    pub limit: Option<u32>,
}

#[derive(Debug, Args)]
pub struct BatchArgs {
    /// JSON array of BatchItem objects or object with `operations`; `-` reads stdin.
    #[arg(long)]
    pub file: String,
    /// Stop after the first failed item.
    #[arg(long)]
    pub stop_on_error: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HostKeyPolicyArg {
    Strict,
    #[value(name = "accept_new", alias = "accept-new")]
    AcceptNew,
    Insecure,
}

impl HostKeyPolicyArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::AcceptNew => "accept_new",
            Self::Insecure => "insecure",
        }
    }
}

#[derive(Debug, Args)]
pub struct CredentialArgs {
    #[command(subcommand)]
    pub command: CredentialCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CredentialKindArg {
    #[value(name = "ssh-password", alias = "ssh_password")]
    SshPassword,
    #[value(name = "ssh-private-key", alias = "ssh_private_key")]
    SshPrivateKey,
    #[value(name = "ssh-key-passphrase", alias = "ssh_key_passphrase")]
    SshKeyPassphrase,
    #[value(name = "proxy-password", alias = "proxy_password")]
    ProxyPassword,
}

impl CredentialKindArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SshPassword => "ssh_password",
            Self::SshPrivateKey => "ssh_private_key",
            Self::SshKeyPassphrase => "ssh_key_passphrase",
            Self::ProxyPassword => "proxy_password",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum CredentialCommand {
    /// Show the active vault backend and availability.
    Status,
    /// List credential metadata (never secrets).
    #[command(alias = "ls")]
    List,
    /// Fetch one credential's metadata.
    #[command(alias = "show")]
    Get { id: String },
    /// Enroll a secret once from stdin. The response contains only metadata.
    Import {
        #[arg(long, value_enum)]
        kind: CredentialKindArg,
        #[arg(long)]
        label: String,
        /// Keep stdin byte-for-byte instead of stripping one trailing newline.
        #[arg(long)]
        raw: bool,
    },
    /// Update a credential's label.
    Update {
        id: String,
        #[arg(long)]
        label: String,
    },
    /// Delete an unreferenced credential.
    #[command(alias = "rm")]
    Delete { id: String },
    /// Rotate one/all credential DEKs or the vault KEK.
    Rotate {
        /// Rotate only this credential's DEK; omit to rotate all DEKs.
        id: Option<String>,
        /// Rotate the vault KEK and rewrap all DEKs (cannot combine with an id).
        #[arg(long)]
        kek: bool,
    },
    /// Export an encrypted, passphrase-protected credential migration bundle.
    Export {
        /// Export only this credential ID (repeatable); omit to export all.
        #[arg(long = "id")]
        ids: Vec<String>,
        /// Write the encrypted bundle JSON to a file instead of stdout.
        #[arg(long)]
        output: Option<String>,
        /// Read the bundle passphrase from a file instead of stdin.
        #[arg(long = "passphrase-file")]
        passphrase_file: Option<String>,
    },
    /// Import an encrypted credential bundle exported from another vault.
    ImportBundle {
        /// Encrypted bundle JSON file; use `-` only with --passphrase-file.
        file: String,
        /// Read the bundle passphrase from this file instead of stdin.
        #[arg(long = "passphrase-file")]
        passphrase_file: Option<String>,
        /// Generate new credential refs instead of preserving source refs.
        #[arg(long = "no-preserve-refs")]
        no_preserve_refs: bool,
    },
}

#[derive(Debug, Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub command: SessionCommand,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Open a remote SSH PTY shell or a daemon-local PTY shell.
    Open(SessionOpenArgs),
    /// List active and reconnecting sessions.
    #[command(alias = "ls")]
    List,
    /// Fetch one session snapshot.
    #[command(alias = "show")]
    Get { id: String },
    /// Read buffered output by absolute byte offset.
    Read(SessionReadArgs),
    /// Send terminal input to a session.
    Send(SessionSendArgs),
    /// Resize a session PTY.
    Resize(SessionResizeArgs),
    /// Close a session and terminate its shell/connection.
    #[command(alias = "rm")]
    Close { id: String },
}

#[derive(Debug, Args)]
pub struct SessionOpenArgs {
    /// SSH host ID. Omit when opening a local shell with `--local`.
    #[arg(required_unless_present = "local", conflicts_with = "local")]
    pub host_id: Option<String>,
    /// Open a PTY shell on the daemon host instead of connecting over SSH.
    #[arg(long)]
    pub local: bool,
    /// Local only: shell executable (default: powershell.exe on Windows, $SHELL or /bin/sh elsewhere).
    #[arg(long, requires = "local")]
    pub shell: Option<String>,
    /// Local only: existing working directory for the shell.
    #[arg(long, requires = "local")]
    pub cwd: Option<String>,
    /// Local only: arguments passed to the shell; place after `--`.
    #[arg(last = true, requires = "local")]
    pub args: Vec<String>,
    #[arg(long, default_value_t = 80)]
    pub cols: u16,
    #[arg(long, default_value_t = 24)]
    pub rows: u16,
    #[arg(long, default_value = "xterm-256color")]
    pub term: String,
    #[arg(long)]
    pub encoding: Option<String>,
    #[arg(long = "buffer-bytes", default_value_t = 262_144)]
    pub output_buffer_bytes: u32,
    #[arg(long, default_value_t = 0)]
    pub pixel_width: u32,
    #[arg(long, default_value_t = 0)]
    pub pixel_height: u32,
}

#[derive(Debug, Args)]
pub struct SessionReadArgs {
    pub id: String,
    #[arg(long)]
    pub offset: Option<u64>,
    #[arg(long = "max-bytes")]
    pub max_bytes: Option<u32>,
    /// Remove ANSI/VT escape sequences from returned data; offsets remain raw stream offsets.
    #[arg(long = "strip-ansi")]
    pub strip_ansi: bool,
}

#[derive(Debug, Args)]
pub struct SessionSendArgs {
    pub id: String,
    #[arg(long, conflicts_with = "file")]
    pub data: Option<String>,
    /// Read raw input from a file or `-` for stdin.
    #[arg(long, conflicts_with = "data")]
    pub file: Option<String>,
}

#[derive(Debug, Args)]
pub struct SessionResizeArgs {
    pub id: String,
    #[arg(long)]
    pub cols: u16,
    #[arg(long)]
    pub rows: u16,
    #[arg(long = "pixel-width", default_value_t = 0)]
    pub pixel_width: u32,
    #[arg(long = "pixel-height", default_value_t = 0)]
    pub pixel_height: u32,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Execute on a configured host: host ID, exact name, hostname, tag, or `tag:<tag>` (opens a dedicated SSH connection).
    #[arg(long, conflicts_with = "session")]
    pub host: Option<String>,
    /// Execute the same command on multiple host references (repeatable; IDs, names, hostnames, tags, or `tag:<tag>`).
    #[arg(long = "hosts", value_name = "HOST_REF", conflicts_with_all = ["host", "session"])]
    pub hosts: Vec<String>,
    /// Execute on an already-open session connection.
    #[arg(long, conflicts_with = "host")]
    pub session: Option<String>,
    /// Raw command string. Mutually exclusive with trailing `-- <args...>`.
    #[arg(long, conflicts_with = "args")]
    pub command: Option<String>,
    /// Remote command timeout in milliseconds (default: none; 1-86400000; separate from local --ipc-timeout-ms).
    #[arg(long = "exec-timeout-ms")]
    pub exec_timeout_ms: Option<u64>,
    /// Maximum captured stdout+stderr bytes (1024-2097152; default: 1048576).
    #[arg(long = "max-output-bytes")]
    pub max_output_bytes: Option<u32>,
    /// Remote output encoding (default: host encoding; e.g. utf-8, gbk, big5).
    #[arg(long)]
    pub encoding: Option<String>,
    /// Return immediately with a queryable operation ID (`--no-wait` is a legacy alias).
    #[arg(long = "detach", visible_alias = "no-wait")]
    pub detach: bool,
    /// Print only remote stdout to stdout and remote stderr to stderr (alias: --raw); incompatible with --json, --dry-run, --detach, and --hosts.
    #[arg(short = 'q', long = "quiet", visible_alias = "raw")]
    pub quiet: bool,
    /// POSIX-shell quote each trailing `-- <arg>` before joining (not for --command or PowerShell/cmd).
    #[arg(long = "shell-escape")]
    pub shell_escape: bool,
    /// Operation wait timeout in milliseconds (default: 30000, max: 300000).
    #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
    pub wait_timeout_ms: u64,
    /// Command words appended after `--`; joined verbatim by default, or POSIX-quoted with --shell-escape.
    #[arg(last = true, conflicts_with = "command")]
    pub args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SftpArgs {
    #[command(subcommand)]
    pub command: SftpCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum TransferVerifyArg {
    Size,
    Sha256,
}

impl TransferVerifyArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Sha256 => "sha256",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum SftpCommand {
    /// List a remote directory through SFTP.
    #[command(alias = "list", visible_alias = "readdir")]
    Ls(SftpListArgs),
    /// Upload a local file to a host or open session.
    Put(SftpPutArgs),
    /// Download a remote file from a host or open session.
    Get(SftpGetArgs),
}

#[derive(Debug, Args)]
pub struct SftpListArgs {
    /// Host ID, name, hostname, tag, or `tag:<tag>`.
    #[arg(long, conflicts_with = "session")]
    pub host: Option<String>,
    #[arg(long, conflicts_with = "host")]
    pub session: Option<String>,
    /// Remote directory path (defaults to the login home directory).
    #[arg(default_value = ".")]
    pub path: String,
    /// Maximum entries returned; larger directories are truncated.
    #[arg(long = "max-entries", alias = "limit")]
    pub max_entries: Option<u32>,
    /// Total listing timeout in milliseconds (separate from the global IPC timeout).
    #[arg(long = "list-timeout-ms")]
    pub list_timeout_ms: Option<u64>,
}

#[derive(Debug, Args)]
pub struct SftpPutArgs {
    /// Host ID, name, hostname, tag, or `tag:<tag>`.
    #[arg(long, conflicts_with = "session")]
    pub host: Option<String>,
    #[arg(long, conflicts_with = "host")]
    pub session: Option<String>,
    pub local_path: String,
    pub remote_path: String,
    #[arg(long)]
    pub max_bytes: Option<u64>,
    #[arg(long = "chunk-bytes")]
    pub chunk_size_bytes: Option<u32>,
    #[arg(long, value_enum)]
    pub verify: Option<TransferVerifyArg>,
    #[arg(long)]
    pub resume: bool,
    #[arg(long = "no-overwrite")]
    pub no_overwrite: bool,
    #[arg(long = "rate-limit-bps")]
    pub rate_limit_bps: Option<u64>,
    /// Upload a local directory recursively; LOCAL_DIR maps to REMOTE_DIR and existing directories are merged. Cannot be combined with --dry-run or --no-wait.
    #[arg(long)]
    pub recursive: bool,
    #[arg(long)]
    pub no_wait: bool,
    #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct SftpGetArgs {
    /// Host ID, name, hostname, tag, or `tag:<tag>`.
    #[arg(long, conflicts_with = "session")]
    pub host: Option<String>,
    #[arg(long, conflicts_with = "host")]
    pub session: Option<String>,
    pub remote_path: String,
    pub local_path: String,
    #[arg(long)]
    pub max_bytes: Option<u64>,
    #[arg(long = "chunk-bytes")]
    pub chunk_size_bytes: Option<u32>,
    #[arg(long, value_enum)]
    pub verify: Option<TransferVerifyArg>,
    #[arg(long)]
    pub resume: bool,
    #[arg(long = "no-overwrite")]
    pub no_overwrite: bool,
    #[arg(long = "rate-limit-bps")]
    pub rate_limit_bps: Option<u64>,
    /// Download a remote directory recursively; REMOTE_DIR maps to LOCAL_DIR and existing directories are merged. Cannot be combined with --dry-run or --no-wait.
    #[arg(long)]
    pub recursive: bool,
    #[arg(long)]
    pub no_wait: bool,
    #[arg(long = "wait-timeout-ms", default_value_t = 30_000)]
    pub wait_timeout_ms: u64,
}

#[derive(Debug, Args)]
pub struct SettingsArgs {
    #[command(subcommand)]
    pub command: SettingsCommand,
}

#[derive(Debug, Subcommand)]
pub enum SettingsCommand {
    /// List all settings with current values, defaults, and descriptions.
    #[command(alias = "ls")]
    List,
    /// Show one setting by key (alias: show).
    #[command(alias = "show")]
    Get { key: String },
    /// Validate and update one setting from a JSON value or file.
    Set {
        key: String,
        /// JSON value, e.g. `2048`, `"sha256"`, `true`, or `null`.
        #[arg(conflicts_with = "file")]
        value: Option<String>,
        /// Read the JSON value from a file or `-` for stdin.
        #[arg(long, conflicts_with = "value")]
        file: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct AuditArgs {
    #[command(subcommand)]
    pub command: AuditCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AuditOutcomeArg {
    Success,
    Failure,
    Replayed,
    DryRun,
}

impl AuditOutcomeArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Replayed => "replayed",
            Self::DryRun => "dry_run",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct AuditFilterArgs {
    #[arg(long)]
    pub method: Option<String>,
    #[arg(long = "resource-type")]
    pub resource_type: Option<String>,
    #[arg(long = "resource-id")]
    pub resource_id: Option<String>,
    #[arg(long, value_enum)]
    pub outcome: Option<AuditOutcomeArg>,
    #[arg(long)]
    pub actor: Option<String>,
    #[arg(long = "request-id")]
    pub request_id: Option<String>,
    /// RFC3339 lower timestamp bound.
    #[arg(long)]
    pub since: Option<String>,
    /// RFC3339 upper timestamp bound.
    #[arg(long)]
    pub until: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// List matching redacted audit records.
    #[command(alias = "ls")]
    List {
        #[command(flatten)]
        filter: AuditFilterArgs,
        #[arg(long, default_value_t = 50)]
        limit: u32,
        #[arg(long, default_value_t = 0)]
        offset: u32,
    },
    /// Export matching audit records as redacted NDJSON.
    Export {
        #[command(flatten)]
        filter: AuditFilterArgs,
        /// Write to a file instead of stdout.
        #[arg(long)]
        output: Option<String>,
        /// Maximum total records to export (default: all).
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::ffi::OsString;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let normalized =
            normalize_legacy_ipc_timeout_args(args.iter().map(OsString::from).collect::<Vec<_>>());
        Cli::try_parse_from(normalized)
    }

    fn assert_subcommands_documented(command: &clap::Command, path: &str) {
        for subcommand in command.get_subcommands() {
            if subcommand.get_name() == "help" {
                continue;
            }
            let about = subcommand
                .get_about()
                .map(ToString::to_string)
                .unwrap_or_default();
            assert!(
                !about.trim().is_empty(),
                "subcommand `{path} {}` is missing help text",
                subcommand.get_name()
            );
            assert_subcommands_documented(subcommand, &format!("{path} {}", subcommand.get_name()));
        }
    }

    #[test]
    fn every_subcommand_has_help_text() {
        let command = Cli::command();
        assert_subcommands_documented(&command, "skein");
    }

    #[test]
    fn legacy_and_new_cli_spellings_parse() {
        let cli = Cli::try_parse_from([
            "skein",
            "--ipc-timeout-ms",
            "12000",
            "exec",
            "--hosts",
            "tag:vps",
            "--command",
            "uptime",
            "--detach",
            "--raw",
        ])
        .unwrap();
        assert_eq!(cli.timeout_ms, 12_000);
        let Command::Exec(exec) = cli.command else {
            panic!("expected exec command");
        };
        assert_eq!(exec.hosts, vec!["tag:vps"]);
        assert!(exec.detach);
        assert!(exec.quiet);

        let cli = parse(&[
            "skein",
            "--timeout-ms",
            "9000",
            "exec",
            "--host",
            "VPS 43.161.223.60",
            "--no-wait",
            "--",
            "printf",
            "%s",
            "hello world",
        ])
        .unwrap();
        assert_eq!(cli.timeout_ms, 9_000);
        let Command::Exec(exec) = cli.command else {
            panic!("expected exec command");
        };
        assert!(exec.detach);
        assert_eq!(exec.args, vec!["printf", "%s", "hello world"]);

        let cli = parse(&[
            "skein",
            "exec",
            "--timeout-ms",
            "7000",
            "--host",
            "ubuntu",
            "--command",
            "echo ok",
        ])
        .unwrap();
        assert_eq!(cli.timeout_ms, 7_000);
        let cli = parse(&[
            "skein",
            "exec",
            "--host",
            "ubuntu",
            "--",
            "echo",
            "--timeout-ms",
            "5",
        ])
        .unwrap();
        let Command::Exec(exec) = cli.command else {
            panic!("expected exec command");
        };
        assert_eq!(exec.args, vec!["echo", "--timeout-ms", "5"]);

        let cli = Cli::try_parse_from([
            "skein",
            "session",
            "read",
            "ses_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "--strip-ansi",
        ])
        .unwrap();
        let Command::Session(session) = cli.command else {
            panic!("expected session command");
        };
        let SessionCommand::Read(read) = session.command else {
            panic!("expected session read");
        };
        assert!(read.strip_ansi);

        let cli = Cli::try_parse_from([
            "skein",
            "sftp",
            "put",
            "--host",
            "ubuntu",
            "--recursive",
            "./dist",
            "/srv/dist",
        ])
        .unwrap();
        let Command::Sftp(sftp) = cli.command else {
            panic!("expected sftp command");
        };
        let SftpCommand::Put(put) = sftp.command else {
            panic!("expected sftp put");
        };
        assert!(put.recursive);
    }

    #[test]
    fn network_test_timeout_still_uses_subcommand_option() {
        let cli = parse(&[
            "skein",
            "--timeout-ms",
            "9000",
            "network",
            "test",
            "--coordination-url",
            "https://example.com",
            "--timeout-ms",
            "500",
        ])
        .unwrap();
        assert_eq!(cli.timeout_ms, 9000);
        let Command::Network(network) = cli.command else {
            panic!("expected network command");
        };
        let NetworkCommand::Test(test) = network.command else {
            panic!("expected network test");
        };
        assert_eq!(test.timeout_ms, Some(500));

        let cli = parse(&[
            "skein",
            "network",
            "--timeout-ms",
            "8000",
            "test",
            "--coordination-url",
            "https://example.com",
            "--timeout-ms",
            "400",
        ])
        .unwrap();
        assert_eq!(cli.timeout_ms, 8000);
        let Command::Network(network) = cli.command else {
            panic!("expected network command");
        };
        let NetworkCommand::Test(test) = network.command else {
            panic!("expected network test");
        };
        assert_eq!(test.timeout_ms, Some(400));
    }

    #[test]
    fn settings_show_operation_kill_and_logs_aliases_parse() {
        let cli = Cli::try_parse_from(["skein", "settings", "show", "network.mtu"]).unwrap();
        let Command::Settings(settings) = cli.command else {
            panic!("expected settings command");
        };
        let SettingsCommand::Get { key } = settings.command else {
            panic!("expected settings get");
        };
        assert_eq!(key, "network.mtu");

        let cli = Cli::try_parse_from(["skein", "operation", "kill", "op_test"]).unwrap();
        let Command::Operation(operation) = cli.command else {
            panic!("expected operation command");
        };
        let OperationCommand::Cancel { id } = operation.command else {
            panic!("expected operation cancel");
        };
        assert_eq!(id, "op_test");

        let cli = Cli::try_parse_from(["skein", "operation", "logs", "op_test"]).unwrap();
        let Command::Operation(operation) = cli.command else {
            panic!("expected operation command");
        };
        assert!(matches!(operation.command, OperationCommand::Logs { .. }));

        let error = Cli::try_parse_from(["skein", "settings", "show"]).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("<KEY>") || text.contains("required"),
            "{text}"
        );
    }

    #[test]
    fn typos_list_similar_subcommands() {
        let error = Cli::try_parse_from(["skein", "exex"]).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("exec"), "{text}");
        let error = Cli::try_parse_from(["skein", "operation", "lgos"]).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("logs"), "{text}");
    }

    #[test]
    fn common_help_includes_examples_and_timeout_guidance() {
        let command = Cli::command();
        let mut exec = command
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == "exec")
            .unwrap()
            .clone();
        let help = exec.render_long_help().to_string();
        assert!(help.contains("Examples:"), "{help}");
        assert!(help.contains("--shell-escape"), "{help}");
        assert!(help.contains("--ipc-timeout-ms"), "{help}");
        assert!(help.contains("default: 30000"), "{help}");
        let mut operation = command
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == "operation")
            .unwrap()
            .clone();
        let help = operation.render_long_help().to_string();
        assert!(help.contains("operation logs"), "{help}");
        assert!(help.contains("operation kill"), "{help}");
    }
}
