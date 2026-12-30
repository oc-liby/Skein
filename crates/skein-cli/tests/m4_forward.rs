#![cfg(target_os = "linux")]

mod support;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde_json::Value;
use skein_agent::{NodeRuntimeConfig, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{
    AgentConfig, DirectMode, ForwardProtocol, LoopbackServiceProxy, ServerEndpoints, ServerRole,
    ServiceId,
};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{
    TcpListener as TokioTcpListener, TcpStream as TokioTcpStream, UdpSocket as TokioUdpSocket,
};
use tokio::process::Command;
use tokio::sync::oneshot;

use support::{CliResult, run_cli, start_daemon};

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn claim_port(port: u16) -> bool {
    ALLOCATED_PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(port)
}

fn free_tcp_port_on(ip: IpAddr) -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind((ip, 0)).expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free TCP port on {ip}");
}

fn free_dual_port_on(ip: IpAddr) -> u16 {
    for _ in 0..200 {
        let udp = UdpSocket::bind((ip, 0)).expect("bind udp");
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind((ip, port)).is_ok() && claim_port(port) {
            return port;
        }
    }
    panic!("no free dual port on {ip}");
}

fn free_local_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free local TCP port");
}

fn free_local_udp_port() -> u16 {
    for _ in 0..200 {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind local udp");
        let port = socket.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free local UDP port");
}

fn unique_suffix(attempt: u64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let counter = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    nanos.rotate_left(19)
        ^ (u64::from(std::process::id()) << 32)
        ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ attempt.wrapping_mul(0xD1B5_4A32_D192_ED03)
}

fn ip_output(args: &[&str]) -> std::process::Output {
    StdCommand::new("ip")
        .args(args)
        .output()
        .expect("run ip command")
}

fn run_ip(args: &[&str]) -> String {
    let output = ip_output(args);
    assert!(
        output.status.success(),
        "ip {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct NetnsGuard {
    name: String,
    host_veth: String,
}

impl Drop for NetnsGuard {
    fn drop(&mut self) {
        let _ = ip_output(&["link", "del", &self.host_veth]);
        let _ = ip_output(&["netns", "del", &self.name]);
    }
}

fn setup_netns() -> (NetnsGuard, Ipv4Addr, Ipv4Addr, String) {
    for attempt in 0..50 {
        let suffix = unique_suffix(attempt);
        let token = format!("{:06x}", suffix & 0xff_ffff);
        let veth_octet = 10 + ((suffix >> 20) % 200) as u8;
        let vpn_octet = 20 + ((suffix >> 36) % 200) as u8;
        let veth_cidr = format!("172.29.{veth_octet}.0/30");
        let vpn_cidr = format!("10.253.{vpn_octet}.0/30");
        if !run_ip(&["route", "show", "exact", &veth_cidr])
            .trim()
            .is_empty()
            || !run_ip(&["route", "show", "exact", &vpn_cidr])
                .trim()
                .is_empty()
        {
            continue;
        }
        let ns = format!("skein4{token}");
        let host_veth = format!("vh{token}");
        let peer_veth = format!("vn{token}");
        let host_ip = Ipv4Addr::new(172, 29, veth_octet, 1);
        let peer_ip = Ipv4Addr::new(172, 29, veth_octet, 2);
        let setup = (|| -> Result<(), String> {
            let steps: Vec<Vec<String>> = vec![
                vec!["netns".into(), "add".into(), ns.clone()],
                vec![
                    "link".into(),
                    "add".into(),
                    host_veth.clone(),
                    "type".into(),
                    "veth".into(),
                    "peer".into(),
                    "name".into(),
                    peer_veth.clone(),
                ],
                vec![
                    "link".into(),
                    "set".into(),
                    peer_veth.clone(),
                    "netns".into(),
                    ns.clone(),
                ],
                vec![
                    "addr".into(),
                    "add".into(),
                    format!("{host_ip}/30"),
                    "dev".into(),
                    host_veth.clone(),
                ],
                vec!["link".into(), "set".into(), host_veth.clone(), "up".into()],
                vec![
                    "-n".into(),
                    ns.clone(),
                    "addr".into(),
                    "add".into(),
                    format!("{peer_ip}/30"),
                    "dev".into(),
                    peer_veth.clone(),
                ],
                vec![
                    "-n".into(),
                    ns.clone(),
                    "link".into(),
                    "set".into(),
                    peer_veth.clone(),
                    "up".into(),
                ],
                vec![
                    "-n".into(),
                    ns.clone(),
                    "link".into(),
                    "set".into(),
                    "lo".into(),
                    "up".into(),
                ],
            ];
            for step in steps {
                let refs: Vec<&str> = step.iter().map(String::as_str).collect();
                let output = ip_output(&refs);
                if !output.status.success() {
                    return Err(format!(
                        "ip {:?} failed: {}",
                        refs,
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
            }
            Ok(())
        })();
        match setup {
            Ok(()) => {
                return (
                    NetnsGuard {
                        name: ns,
                        host_veth,
                    },
                    host_ip,
                    peer_ip,
                    vpn_cidr,
                );
            }
            Err(_) => {
                let _ = ip_output(&["link", "del", &host_veth]);
                let _ = ip_output(&["netns", "del", &ns]);
            }
        }
    }
    panic!("could not create an isolated network namespace");
}

#[derive(Clone, Debug)]
struct NetnsNodeInfo {
    node_id: String,
    vip: Ipv4Addr,
    tcp_port: u16,
    udp_port: u16,
    proxy_tcp_port: Option<u16>,
    proxy_udp_port: Option<u16>,
}

struct NodeLaunch {
    config: AgentConfig,
    data_dir: PathBuf,
    token: Option<String>,
    fixed_ports: Option<(u16, u16)>,
    loopback_proxies: bool,
}

struct NetnsNode {
    info: NetnsNodeInfo,
    stop: Option<oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl NetnsNode {
    async fn start(netns: &str, launch: NodeLaunch) -> Result<Self, String> {
        let netns_path = format!("/var/run/netns/{netns}");
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let join = start_netns_thread(netns_path, launch, ready_tx, stop_rx);
        match tokio::time::timeout(Duration::from_secs(35), ready_rx).await {
            Ok(Ok(Ok(info))) => Ok(Self {
                info,
                stop: Some(stop_tx),
                join: Some(join),
            }),
            Ok(Ok(Err(error))) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(error)
            }
            Ok(Err(_)) => {
                let detail = join
                    .join()
                    .ok()
                    .and_then(|result| result.err())
                    .unwrap_or_else(|| "node thread exited before becoming ready".to_owned());
                Err(detail)
            }
            Err(_) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err("node startup timed out".to_owned())
            }
        }
    }

    async fn stop(&mut self) -> Result<(), String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(join) = self.join.take() {
            let joined = tokio::task::spawn_blocking(move || join.join())
                .await
                .map_err(|error| format!("join node thread: {error}"))?;
            return match joined {
                Ok(result) => result,
                Err(_) => Err("node thread panicked".to_owned()),
            };
        }
        Ok(())
    }
}

impl Drop for NetnsNode {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

fn start_netns_thread(
    netns_path: String,
    launch: NodeLaunch,
    ready_tx: oneshot::Sender<Result<NetnsNodeInfo, String>>,
    stop_rx: oneshot::Receiver<()>,
) -> std::thread::JoinHandle<Result<(), String>> {
    std::thread::spawn(move || {
        let namespace = std::fs::File::open(&netns_path)
            .map_err(|error| format!("open {netns_path}: {error}"))?;
        let result = unsafe { libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNET) };
        if result != 0 {
            return Err(format!(
                "setns {netns_path} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| format!("create netns runtime: {error}"))?;
        runtime.block_on(async move {
            let setup: Result<_, String> = async {
                let (proxy_tcp_listener, proxy_udp_socket) = if launch.loopback_proxies {
                    (
                        Some(bind_tcp_retry(Ipv4Addr::LOCALHOST, None).await?),
                        Some(bind_udp_retry(Ipv4Addr::LOCALHOST, None).await?),
                    )
                } else {
                    (None, None)
                };
                let mut config = launch.config;
                if let (Some(tcp), Some(udp)) = (&proxy_tcp_listener, &proxy_udp_socket) {
                    let tcp_port = tcp
                        .local_addr()
                        .map_err(|error| format!("read loopback TCP port: {error}"))?
                        .port();
                    let udp_port = udp
                        .local_addr()
                        .map_err(|error| format!("read loopback UDP port: {error}"))?
                        .port();
                    config.service_proxies = vec![
                        LoopbackServiceProxy {
                            protocol: ForwardProtocol::Tcp,
                            virtual_port: tcp_port,
                            loopback_port: tcp_port,
                            enabled: true,
                        },
                        LoopbackServiceProxy {
                            protocol: ForwardProtocol::Udp,
                            virtual_port: udp_port,
                            loopback_port: udp_port,
                            enabled: true,
                        },
                    ];
                }
                let node = start_node(NodeRuntimeConfig {
                    agent: config,
                    data_dir: launch.data_dir,
                    ca_cert_pem: None,
                    enrollment_token: launch.token,
                    enable_tun: true,
                    runtime: ClientRuntimeConfig::fast_for_tests(),
                    events: None,
                    received_packets: None,
                })
                .await
                .map_err(|error| format!("start target node: {error}"))?;
                let status = node
                    .wait_connected(Duration::from_secs(20))
                    .await
                    .map_err(|error| format!("wait target node connected: {error}"))?;
                let local = status
                    .local_node
                    .ok_or_else(|| "target node has no local node state".to_owned())?;
                let node_id = local.node_id.to_string();
                let vip: Ipv4Addr = local
                    .virtual_ip
                    .ok_or_else(|| "target node has no virtual IP".to_owned())?
                    .parse()
                    .map_err(|error| format!("invalid target VIP: {error}"))?;
                let tcp_listener =
                    bind_tcp_retry(vip, launch.fixed_ports.map(|ports| ports.0)).await?;
                let udp_socket =
                    bind_udp_retry(vip, launch.fixed_ports.map(|ports| ports.1)).await?;
                let tcp_port = tcp_listener
                    .local_addr()
                    .map_err(|error| format!("read target tcp port: {error}"))?
                    .port();
                let udp_port = udp_socket
                    .local_addr()
                    .map_err(|error| format!("read target udp port: {error}"))?
                    .port();
                let tcp_task = tokio::spawn(tcp_echo_loop(tcp_listener));
                let udp_task = tokio::spawn(udp_echo_loop(udp_socket));
                let proxy_tcp_port = proxy_tcp_listener
                    .as_ref()
                    .map(|listener| listener.local_addr().unwrap().port());
                let proxy_udp_port = proxy_udp_socket
                    .as_ref()
                    .map(|socket| socket.local_addr().unwrap().port());
                let proxy_tcp_task =
                    proxy_tcp_listener.map(|listener| tokio::spawn(tcp_echo_loop(listener)));
                let proxy_udp_task =
                    proxy_udp_socket.map(|socket| tokio::spawn(udp_echo_loop(socket)));
                Ok((
                    node,
                    tcp_task,
                    udp_task,
                    proxy_tcp_task,
                    proxy_udp_task,
                    NetnsNodeInfo {
                        node_id,
                        vip,
                        tcp_port,
                        udp_port,
                        proxy_tcp_port,
                        proxy_udp_port,
                    },
                ))
            }
            .await;
            match setup {
                Ok((node, tcp_task, udp_task, proxy_tcp_task, proxy_udp_task, info)) => {
                    let _ = ready_tx.send(Ok(info));
                    let _ = stop_rx.await;
                    tcp_task.abort();
                    udp_task.abort();
                    let _ = tcp_task.await;
                    let _ = udp_task.await;
                    if let Some(task) = proxy_tcp_task {
                        task.abort();
                        let _ = task.await;
                    }
                    if let Some(task) = proxy_udp_task {
                        task.abort();
                        let _ = task.await;
                    }
                    node.shutdown().await;
                    Ok(())
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error.clone()));
                    Err(error)
                }
            }
        })
    })
}

async fn bind_tcp_retry(vip: Ipv4Addr, port: Option<u16>) -> Result<TokioTcpListener, String> {
    let mut last_error = String::new();
    for _ in 0..40 {
        let address = SocketAddr::new(IpAddr::V4(vip), port.unwrap_or(0));
        match TokioTcpListener::bind(address).await {
            Ok(listener) => return Ok(listener),
            Err(error) => {
                last_error = error.to_string();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    Err(format!("bind target TCP listener on {vip}: {last_error}"))
}

async fn bind_udp_retry(vip: Ipv4Addr, port: Option<u16>) -> Result<TokioUdpSocket, String> {
    let mut last_error = String::new();
    for _ in 0..40 {
        let address = SocketAddr::new(IpAddr::V4(vip), port.unwrap_or(0));
        match TokioUdpSocket::bind(address).await {
            Ok(socket) => return Ok(socket),
            Err(error) => {
                last_error = error.to_string();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    Err(format!("bind target UDP socket on {vip}: {last_error}"))
}

async fn tcp_echo_loop(listener: TokioTcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let (mut reader, mut writer) = stream.into_split();
            let _ = tokio::io::copy(&mut reader, &mut writer).await;
        });
    }
}

async fn udp_echo_loop(socket: TokioUdpSocket) {
    let mut buffer = vec![0_u8; 65_535];
    loop {
        let Ok((count, from)) = socket.recv_from(&mut buffer).await else {
            break;
        };
        let _ = socket.send_to(&buffer[..count], from).await;
    }
}

fn target_agent_config(
    endpoints: &ServerEndpoints,
    network_id: &str,
    data_dir: &Path,
    ca_file: &Path,
    interface_name: &str,
) -> AgentConfig {
    AgentConfig {
        server: endpoints.clone(),
        network_id: skein_types::NetworkId::parse(network_id).unwrap(),
        node_name: "m4-target".to_owned(),
        data_dir: Some(data_dir.display().to_string()),
        capabilities: vec![
            "ipv4".to_owned(),
            "quic".to_owned(),
            "udp".to_owned(),
            "tcp-fallback".to_owned(),
            "hole-punch".to_owned(),
            "tun".to_owned(),
        ],
        ca_file: Some(ca_file.display().to_string()),
        interface_name: Some(interface_name.to_owned()),
        listen_port: None,
        direct_mode: DirectMode::Auto,
        service_proxies: Vec::new(),
    }
}

fn token_for(store: &ServerStore, network_id: skein_types::NetworkId, node_name: &str) -> String {
    let (token_id, token, hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash: hash,
            network_id,
            tenant_id: "tenant-m4".to_owned(),
            node_name: Some(node_name.to_owned()),
            max_uses: 1,
            uses: 0,
            expires_at: Utc::now() + chrono::Duration::minutes(10),
            revoked: false,
            created_at: Utc::now(),
        })
        .unwrap();
    token
}

async fn cli_ok(dir: &TempDir, args: &[&str], stdin: Option<&str>) -> Value {
    let result = run_cli(dir, args, stdin).await;
    assert_eq!(
        result.code,
        Some(0),
        "CLI failed\nargs: {args:?}\nstdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    result.json.expect("expected JSON response")
}

async fn cli_result(dir: &TempDir, args: &[&str], stdin: Option<&str>) -> Value {
    let response = cli_ok(dir, args, stdin).await;
    assert_eq!(response["ok"], true, "unexpected response: {response:#}");
    response["result"].clone()
}

async fn wait_cli<F>(dir: &TempDir, args: &[&str], timeout: Duration, mut predicate: F) -> Value
where
    F: FnMut(&Value) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let result = run_cli(dir, args, None).await;
        if result.code == Some(0)
            && let Some(response) = &result.json
            && response["ok"] == true
            && predicate(&response["result"])
        {
            return response["result"].clone();
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for CLI {:?}; last stdout={} stderr={}",
                args, result.stdout, result.stderr
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

struct EventCollector {
    child: tokio::process::Child,
    reader: tokio::task::JoinHandle<()>,
    events: Arc<Mutex<Vec<Value>>>,
}

async fn start_event_collector(dir: &TempDir, topics: &[&str]) -> EventCollector {
    let mut command = Command::new(env!("CARGO_BIN_EXE_skein"));
    command
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--json", "events"]);
    for topic in topics {
        command.args(["--topic", topic]);
    }
    command
        .args(["--after-seq", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn skein events");
    let stderr = child.stderr.take().unwrap();
    let mut stderr_lines = BufReader::new(stderr).lines();
    let first = tokio::time::timeout(Duration::from_secs(5), stderr_lines.next_line())
        .await
        .expect("events subscribe timeout")
        .expect("read events stderr")
        .unwrap_or_default();
    assert!(
        first.contains("Subscribed"),
        "unexpected events handshake: {first}"
    );
    tokio::spawn(async move { while let Ok(Some(_)) = stderr_lines.next_line().await {} });
    let stdout = child.stdout.take().unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let collected = Arc::clone(&events);
    let reader = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(event) = serde_json::from_str::<Value>(&line) {
                collected.lock().unwrap().push(event);
            }
        }
    });
    EventCollector {
        child,
        reader,
        events,
    }
}

impl EventCollector {
    async fn finish(mut self) -> Vec<Value> {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        let _ = self.reader.await;
        self.events.lock().unwrap().clone()
    }
}

async fn tcp_echo(port: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        TokioTcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map_err(|_| "connect timed out".to_owned())?
    .map_err(|error| format!("connect failed: {error}"))?;
    let _ = stream.set_nodelay(true);
    echo_on_stream(&mut stream, payload).await
}

async fn echo_on_stream(stream: &mut TokioTcpStream, payload: &[u8]) -> Result<Vec<u8>, String> {
    stream
        .write_all(payload)
        .await
        .map_err(|error| format!("write failed: {error}"))?;
    let mut buffer = vec![0_u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut buffer))
        .await
        .map_err(|_| "echo read timed out".to_owned())?
        .map_err(|error| format!("echo read failed: {error}"))?;
    Ok(buffer)
}

async fn udp_echo(port: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
    let socket = TokioUdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind udp client: {error}"))?;
    socket
        .connect(("127.0.0.1", port))
        .await
        .map_err(|error| format!("connect udp client: {error}"))?;
    socket
        .send(payload)
        .await
        .map_err(|error| format!("send udp: {error}"))?;
    let mut buffer = vec![0_u8; payload.len().max(64)];
    let count = tokio::time::timeout(Duration::from_secs(5), socket.recv(&mut buffer))
        .await
        .map_err(|_| "udp echo timed out".to_owned())?
        .map_err(|error| format!("recv udp: {error}"))?;
    Ok(buffer[..count].to_vec())
}

fn expect_error(result: &CliResult, exit_code: i32, code: &str) -> Value {
    assert_eq!(
        result.code,
        Some(exit_code),
        "unexpected exit code\nstdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    let response = result.json.as_ref().expect("expected JSON error");
    assert_eq!(response["ok"], false, "unexpected response: {response:#}");
    assert_eq!(
        response["error"]["code"], code,
        "unexpected error: {response:#}"
    );
    response["error"].clone()
}

fn host_route_snapshot() -> (String, String, String) {
    (
        run_ip(&["route", "show", "default"]),
        run_ip(&["-o", "link", "show"]),
        run_ip(&["route", "show", "table", "main"]),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn real_two_node_forwarding_direct_relay_failover_and_recovery() {
    if unsafe { libc::geteuid() } != 0 || !Path::new("/dev/net/tun").exists() {
        eprintln!("skipping M4 forwarding integration: requires root and /dev/net/tun");
        return;
    }

    let (netns, host_ip, _peer_ip, vpn_cidr) = setup_netns();
    let netns_name = netns.name.clone();
    let token_hex = format!("{:06x}", unique_suffix(0) & 0xff_ffff);
    let tun_a = format!("vel{}", &token_hex[..5]);
    let tun_b = format!("velb{}", &token_hex[..4]);

    let root = TempDir::new().unwrap();
    let server_dir = root.path().join("server");
    let coord_port = free_dual_port_on(IpAddr::V4(host_ip));
    let relay_port = free_dual_port_on(IpAddr::V4(host_ip));
    let admin_port = free_tcp_port_on(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let metrics_port = free_tcp_port_on(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let health_port = free_tcp_port_on(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "m4".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: SocketAddr::new(IpAddr::V4(host_ip), coord_port),
        relay_listen: Some(SocketAddr::new(IpAddr::V4(host_ip), relay_port)),
        relay_advertise_url: Some(format!("quic://{host_ip}:{relay_port}")),
        admin_listen: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), admin_port)),
        metrics_listen: Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            metrics_port,
        )),
        health_listen: Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            health_port,
        )),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "m4-forward".to_owned(),
        cidr: vpn_cidr.clone(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut server_config = load_config(Path::new(&init.config_path), true).unwrap();
    server_config.rollout.drain_timeout_s = 1;
    let server = ServerRuntime::start(
        server_config.clone(),
        Some(Path::new(&init.config_path)),
        None,
    )
    .await
    .unwrap();
    let relay = server.relay.as_ref().unwrap().clone();
    let paths = ServerPaths::new(&server_dir);
    let store = ServerStore::open(&paths.database).unwrap();
    let network_id = server_config.network.network_id.clone();
    store
        .create_network_group(&network_id, "legacy-full-mesh", &[], true)
        .unwrap();
    let token_a = token_for(&store, network_id.clone(), "m4-local");
    let token_b = token_for(&store, network_id.clone(), "m4-target");
    let coordination_url = format!("quic://{host_ip}:{coord_port}");
    let relay_url = format!("quic://{host_ip}:{relay_port}");
    let endpoints = ServerEndpoints {
        coordination_url: coordination_url.clone(),
        relay_url: Some(relay_url.clone()),
        failover_coordination_urls: Vec::new(),
        failover_relay_urls: Vec::new(),
    };

    let daemon_dir = TempDir::new().unwrap();
    let mut daemon = start_daemon(&daemon_dir, None).await;
    let mut events = start_event_collector(&daemon_dir, &["forward.*", "service.*"]).await;

    let connect = cli_result(
        &daemon_dir,
        &[
            "--json",
            "network",
            "connect",
            "--network-id",
            network_id.as_str(),
            "--node-name",
            "m4-local",
            "--coordination-url",
            &coordination_url,
            "--relay-url",
            &relay_url,
            "--ca-file",
            &paths.ca_cert.display().to_string(),
            "--interface-name",
            &tun_a,
            "--auto-connect",
            "--token-stdin",
            "--wait-timeout-ms",
            "30000",
        ],
        Some(&token_a),
    )
    .await;
    assert_eq!(
        connect["status"], "succeeded",
        "connect operation: {connect:#}"
    );
    let network_status = &connect["result"];
    assert_eq!(network_status["runtime"], "connected");
    assert_eq!(network_status["virtual_interface"]["present"], true);
    assert_eq!(
        network_status["virtual_interface"]["routes_installed"],
        true
    );
    assert_eq!(network_status["virtual_interface"]["interface_name"], tun_a);
    let vip_a = network_status["local_node"]["virtual_ip"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(vpn_cidr.starts_with(&vip_a[..vip_a.rfind('.').unwrap()]));

    let target_dir = root.path().join("target-node");
    std::fs::create_dir_all(&target_dir).unwrap();
    let target_config = target_agent_config(
        &endpoints,
        network_id.as_str(),
        &target_dir,
        &paths.ca_cert,
        &tun_b,
    );
    let mut target = NetnsNode::start(
        &netns_name,
        NodeLaunch {
            config: target_config.clone(),
            data_dir: target_dir.clone(),
            token: Some(token_b.clone()),
            fixed_ports: None,
            loopback_proxies: true,
        },
    )
    .await
    .unwrap_or_else(|error| panic!("failed to start target node: {error}"));
    let target_id = target.info.node_id.clone();
    let vip_b = target.info.vip.to_string();
    assert_ne!(vip_a, vip_b);
    assert!(run_ip(&["-o", "link", "show"]).contains(&tun_a));
    assert!(run_ip(&["-n", &netns_name, "-o", "link", "show"]).contains(&tun_b));

    wait_cli(
        &daemon_dir,
        &["--json", "network", "status"],
        Duration::from_secs(25),
        |status| {
            status["peers"].as_array().is_some_and(|peers| {
                peers
                    .iter()
                    .any(|peer| peer["node_id"] == target_id.as_str() && peer["path"] == "direct")
            })
        },
    )
    .await;

    let host_before_forward = host_route_snapshot();
    let netns_links_before_forward = run_ip(&["-n", &netns_name, "-o", "link", "show"]);

    let denied_address = run_cli(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "denied-address",
            "--node-id",
            &target_id,
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &target.info.tcp_port.to_string(),
            "--denied-cidr",
            &format!("{vip_b}/32"),
        ],
        None,
    )
    .await;
    let error = expect_error(&denied_address, 4, "permission_denied");
    assert_eq!(error["details"]["reason"], "target_address_denied");

    let denied_address_allowlist = run_cli(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "denied-allowlist",
            "--node-id",
            &target_id,
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &target.info.tcp_port.to_string(),
            "--allowed-cidr",
            "10.253.250.0/30",
        ],
        None,
    )
    .await;
    let error = expect_error(&denied_address_allowlist, 4, "permission_denied");
    assert_eq!(error["details"]["reason"], "target_address_not_allowed");

    let denied_port = run_cli(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "denied-port",
            "--node-id",
            &target_id,
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &target.info.tcp_port.to_string(),
            "--denied-port",
            &target.info.tcp_port.to_string(),
        ],
        None,
    )
    .await;
    let error = expect_error(&denied_port, 4, "permission_denied");
    assert_eq!(error["details"]["reason"], "target_port_denied");

    let tcp_service = cli_result(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "tcp-echo",
            "--node-id",
            &target_id,
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &target.info.tcp_port.to_string(),
            "--allowed-port",
            &target.info.tcp_port.to_string(),
        ],
        None,
    )
    .await;
    let tcp_service_id = tcp_service["id"].as_str().unwrap().to_owned();
    assert!(tcp_service_id.starts_with("svc_"));
    assert_eq!(
        tcp_service["policy"]["allowed_ports"][0],
        target.info.tcp_port
    );

    let udp_service = cli_result(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "udp-echo",
            "--node-id",
            &target_id,
            "--protocol",
            "udp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &target.info.udp_port.to_string(),
        ],
        None,
    )
    .await;
    let udp_service_id = udp_service["id"].as_str().unwrap().to_owned();

    let nodes = cli_result(&daemon_dir, &["--json", "node", "list"], None).await;
    let target_node = nodes["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["node_id"] == target_id.as_str())
        .expect("target node must be listed");
    assert!(
        target_node["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "service-proxy"),
        "target node must advertise service-proxy: {target_node}"
    );
    let proxy_tcp_port = target
        .info
        .proxy_tcp_port
        .expect("target loopback TCP proxy port");
    let proxy_udp_port = target
        .info
        .proxy_udp_port
        .expect("target loopback UDP proxy port");
    let loopback_tcp_service = cli_result(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "loopback-tcp-echo",
            "--node-id",
            &target_id,
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &proxy_tcp_port.to_string(),
            "--loopback-port",
            &proxy_tcp_port.to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(
        loopback_tcp_service["target_binding"]["mode"],
        "loopback_proxy"
    );
    assert_eq!(
        loopback_tcp_service["target_binding"]["loopback_port"],
        proxy_tcp_port
    );
    let loopback_tcp_service_id = loopback_tcp_service["id"].as_str().unwrap().to_owned();
    let loopback_udp_service = cli_result(
        &daemon_dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            network_id.as_str(),
            "--name",
            "loopback-udp-echo",
            "--node-id",
            &target_id,
            "--protocol",
            "udp",
            "--remote-virtual-ip",
            &vip_b,
            "--remote-port",
            &proxy_udp_port.to_string(),
            "--loopback-port",
            &proxy_udp_port.to_string(),
        ],
        None,
    )
    .await;
    let loopback_udp_service_id = loopback_udp_service["id"].as_str().unwrap().to_owned();
    let service_audit = cli_result(
        &daemon_dir,
        &["--json", "audit", "list", "--method", "service.create"],
        None,
    )
    .await;
    assert!(
        service_audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["resource_id"] == loopback_tcp_service_id.as_str()
                    && item["details"]["target_binding"]["mode"] == "loopback_proxy"
                    && item["details"]["target_binding"]["loopback_port"] == proxy_tcp_port
            }),
        "service.create audit must record target_binding: {service_audit:#}"
    );
    let proxy_local_tcp_port = free_local_tcp_port();
    let proxy_local_udp_port = free_local_udp_port();
    let proxy_tcp_forward = cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "loopback-tcp-forward",
            "--service-id",
            &loopback_tcp_service_id,
            "--local-port",
            &proxy_local_tcp_port.to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(
        proxy_tcp_forward["target_binding"]["mode"],
        "loopback_proxy"
    );
    let proxy_tcp_forward_id = proxy_tcp_forward["id"].as_str().unwrap().to_owned();
    let proxy_udp_forward = cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "loopback-udp-forward",
            "--service-id",
            &loopback_udp_service_id,
            "--local-port",
            &proxy_local_udp_port.to_string(),
        ],
        None,
    )
    .await;
    let proxy_udp_forward_id = proxy_udp_forward["id"].as_str().unwrap().to_owned();

    let local_tcp_port = free_local_tcp_port();
    let local_udp_port = free_local_udp_port();
    let dry_port = free_local_tcp_port();
    let dry_run = cli_ok(
        &daemon_dir,
        &[
            "--json",
            "--dry-run",
            "forward",
            "create",
            "--name",
            "dry-run-forward",
            "--service-id",
            &tcp_service_id,
            "--local-port",
            &dry_port.to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(dry_run["meta"]["dry_run"], true);
    assert_eq!(dry_run["result"]["status"], "stopped");
    let list = cli_result(&daemon_dir, &["--json", "forward", "list"], None).await;
    let listed_forwards = list["items"].as_array().unwrap();
    assert_eq!(listed_forwards.len(), 2);
    assert!(listed_forwards.iter().all(|forward| {
        forward["name"] == "loopback-tcp-forward" || forward["name"] == "loopback-udp-forward"
    }));

    let occupied_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied_port = occupied_listener.local_addr().unwrap().port();
    let occupied = run_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "occupied-port",
            "--service-id",
            &tcp_service_id,
            "--local-port",
            &occupied_port.to_string(),
        ],
        None,
    )
    .await;
    let error = expect_error(&occupied, 5, "conflict");
    assert_eq!(error["details"]["reason"], "local_port_in_use");
    drop(occupied_listener);

    let non_loopback = run_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "non-loopback-denied",
            "--service-id",
            &tcp_service_id,
            "--bind-address",
            "0.0.0.0",
            "--local-port",
            &free_local_tcp_port().to_string(),
        ],
        None,
    )
    .await;
    let error = expect_error(&non_loopback, 2, "validation_failed");
    assert_eq!(
        error["details"]["reason"],
        "non_loopback_bind_requires_confirmation"
    );
    let non_loopback_allowed = cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "non-loopback-allowed",
            "--service-id",
            &tcp_service_id,
            "--bind-address",
            "0.0.0.0",
            "--allow-non-loopback",
            "--local-port",
            &free_local_tcp_port().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(non_loopback_allowed["bind_address"], "0.0.0.0");
    assert_eq!(non_loopback_allowed["allow_non_loopback"], true);
    cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "delete",
            non_loopback_allowed["id"].as_str().unwrap(),
        ],
        None,
    )
    .await;

    let missing_service = ServiceId::new();
    let missing = run_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "unknown-service",
            "--service-id",
            missing_service.as_str(),
            "--local-port",
            &free_local_tcp_port().to_string(),
        ],
        None,
    )
    .await;
    expect_error(&missing, 3, "not_found");

    let create_args = [
        "--json",
        "--idempotency-key",
        "m4-create-tcp-forward",
        "forward",
        "create",
        "--name",
        "tcp-forward",
        "--service-id",
        &tcp_service_id,
        "--local-port",
        &local_tcp_port.to_string(),
    ];
    let first_response = cli_ok(&daemon_dir, &create_args, None).await;
    assert_eq!(first_response["meta"]["idempotent_replay"], false);
    let tcp_forward = first_response["result"].clone();
    let tcp_forward_id = tcp_forward["id"].as_str().unwrap().to_owned();
    assert_eq!(tcp_forward["status"], "stopped");
    assert_eq!(tcp_forward["bind_address"], "127.0.0.1");
    assert_eq!(tcp_forward["remote_virtual_ip"], vip_b.as_str());
    assert_eq!(tcp_forward["remote_port"], target.info.tcp_port);

    let replay_response = cli_ok(&daemon_dir, &create_args, None).await;
    assert_eq!(replay_response["meta"]["idempotent_replay"], true);
    assert_eq!(replay_response["result"]["id"], tcp_forward_id.as_str());

    let duplicate_port = run_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "tcp-forward-duplicate-port",
            "--service-id",
            &tcp_service_id,
            "--local-port",
            &local_tcp_port.to_string(),
        ],
        None,
    )
    .await;
    let error = expect_error(&duplicate_port, 5, "conflict");
    assert_eq!(error["details"]["reason"], "local_port_conflict");

    let duplicate_name = run_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "tcp-forward",
            "--service-id",
            &tcp_service_id,
            "--local-port",
            &free_local_tcp_port().to_string(),
        ],
        None,
    )
    .await;
    let error = expect_error(&duplicate_name, 5, "conflict");
    assert_eq!(error["details"]["reason"], "forward_name_conflict");

    let udp_forward = cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "create",
            "--name",
            "udp-forward",
            "--service-id",
            &udp_service_id,
            "--local-port",
            &local_udp_port.to_string(),
        ],
        None,
    )
    .await;
    let udp_forward_id = udp_forward["id"].as_str().unwrap().to_owned();

    let sample_setting = cli_result(
        &daemon_dir,
        &[
            "--json",
            "settings",
            "set",
            "forward.traffic_sample_interval_s",
            "1",
        ],
        None,
    )
    .await;
    assert_eq!(sample_setting["value"], 1);

    let started_tcp = cli_result(
        &daemon_dir,
        &["--json", "forward", "start", &tcp_forward_id],
        None,
    )
    .await;
    assert_eq!(started_tcp["status"], "active");
    assert_eq!(started_tcp["peer_path"], "direct");
    let started_udp = cli_result(
        &daemon_dir,
        &["--json", "forward", "start", &udp_forward_id],
        None,
    )
    .await;
    assert_eq!(started_udp["status"], "active");
    let started_proxy_tcp = cli_result(
        &daemon_dir,
        &["--json", "forward", "start", &proxy_tcp_forward_id],
        None,
    )
    .await;
    assert_eq!(started_proxy_tcp["status"], "active");
    let started_proxy_udp = cli_result(
        &daemon_dir,
        &["--json", "forward", "start", &proxy_udp_forward_id],
        None,
    )
    .await;
    assert_eq!(started_proxy_udp["status"], "active");

    assert_eq!(host_route_snapshot(), host_before_forward);
    assert_eq!(
        run_ip(&["-n", &netns_name, "-o", "link", "show"]),
        netns_links_before_forward
    );

    let direct_tcp = tcp_echo(local_tcp_port, b"skein-m4-direct-tcp")
        .await
        .expect("direct TCP echo through forward");
    assert_eq!(&direct_tcp, b"skein-m4-direct-tcp");
    let direct_udp = udp_echo(local_udp_port, b"skein-m4-direct-udp")
        .await
        .expect("direct UDP echo through forward");
    assert_eq!(&direct_udp, b"skein-m4-direct-udp");
    let direct_proxy_tcp = tcp_echo(proxy_local_tcp_port, b"skein-m4-loopback-proxy-tcp")
        .await
        .expect("direct TCP echo through target loopback proxy");
    assert_eq!(&direct_proxy_tcp, b"skein-m4-loopback-proxy-tcp");
    let direct_proxy_udp = udp_echo(proxy_local_udp_port, b"skein-m4-loopback-proxy-udp")
        .await
        .expect("direct UDP echo through target loopback proxy");
    assert_eq!(&direct_proxy_udp, b"skein-m4-loopback-proxy-udp");

    let status = cli_result(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        None,
    )
    .await;
    assert_eq!(status["id"], tcp_forward_id.as_str());
    assert!(status["seq"].as_u64().unwrap() > 0);
    let tcp_view = &status["items"][0];
    assert_eq!(tcp_view["status"], "active");
    assert_eq!(tcp_view["peer_path"], "direct");
    assert!(tcp_view["stats"]["connections_total"].as_u64().unwrap() >= 1);
    let direct_payload_len = b"skein-m4-direct-tcp".len() as u64;
    assert!(tcp_view["stats"]["bytes_sent"].as_u64().unwrap() >= direct_payload_len);
    assert!(tcp_view["stats"]["bytes_received"].as_u64().unwrap() >= direct_payload_len);

    // Wait at least one 1s sampling window, then verify persisted history.
    let history = wait_cli(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "history",
            &tcp_forward_id,
            "--limit",
            "20",
        ],
        Duration::from_secs(6),
        |history| {
            history["items"].as_array().is_some_and(|items| {
                items.iter().any(|sample| {
                    sample["stats"]["bytes_sent"].as_u64().unwrap_or(0) >= direct_payload_len
                })
            })
        },
    )
    .await;
    assert_eq!(history["forward_id"], tcp_forward_id.as_str());
    assert_eq!(history["retention"]["sample_interval_s"], 1);
    assert!(!history["items"].as_array().unwrap().is_empty());

    let updated = cli_result(
        &daemon_dir,
        &[
            "--json",
            "forward",
            "update",
            &tcp_forward_id,
            "--max-connections",
            "64",
        ],
        None,
    )
    .await;
    assert_eq!(updated["status"], "active");
    assert_eq!(updated["max_connections"], 64);
    assert_eq!(updated["revision"], 2);
    let updated_tcp = tcp_echo(local_tcp_port, b"skein-m4-updated-tcp")
        .await
        .expect("TCP echo after forward update");
    assert_eq!(&updated_tcp, b"skein-m4-updated-tcp");

    let relay_only = cli_result(
        &daemon_dir,
        &["--json", "network", "direct-mode", "relay-only"],
        None,
    )
    .await;
    assert_eq!(relay_only["direct_mode"], "relay_only");
    wait_cli(
        &daemon_dir,
        &["--json", "network", "status"],
        Duration::from_secs(20),
        |snapshot| {
            snapshot["peers"].as_array().is_some_and(|peers| {
                peers
                    .iter()
                    .any(|peer| peer["node_id"] == target_id.as_str() && peer["path"] == "relayed")
            })
        },
    )
    .await;
    let relayed_status = cli_result(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        None,
    )
    .await;
    assert_eq!(relayed_status["items"][0]["status"], "active");
    assert_eq!(relayed_status["items"][0]["peer_path"], "relayed");

    let relay_before = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    let relayed_tcp = tcp_echo(local_tcp_port, b"skein-m4-relay-tcp")
        .await
        .expect("relayed TCP echo through forward");
    assert_eq!(&relayed_tcp, b"skein-m4-relay-tcp");
    let relayed_udp = udp_echo(local_udp_port, b"skein-m4-relay-udp")
        .await
        .expect("relayed UDP echo through forward");
    assert_eq!(&relayed_udp, b"skein-m4-relay-udp");
    let relayed_proxy_tcp = tcp_echo(proxy_local_tcp_port, b"skein-m4-relay-loopback-proxy")
        .await
        .expect("relayed TCP echo through target loopback proxy");
    assert_eq!(&relayed_proxy_tcp, b"skein-m4-relay-loopback-proxy");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        relay
            .metrics()
            .relay_bytes_forwarded
            .load(Ordering::Relaxed)
            > relay_before,
        "relay forwarding did not carry traffic"
    );

    let mut live_stream = TokioTcpStream::connect(("127.0.0.1", local_tcp_port))
        .await
        .expect("open long-lived relayed TCP stream");
    let before_upgrade = echo_on_stream(&mut live_stream, b"skein-m4-before-upgrade")
        .await
        .expect("echo before upgrade");
    assert_eq!(&before_upgrade, b"skein-m4-before-upgrade");

    let auto = cli_result(
        &daemon_dir,
        &["--json", "network", "direct-mode", "auto"],
        None,
    )
    .await;
    assert_eq!(auto["direct_mode"], "auto");
    wait_cli(
        &daemon_dir,
        &["--json", "network", "status"],
        Duration::from_secs(20),
        |snapshot| {
            snapshot["peers"].as_array().is_some_and(|peers| {
                peers
                    .iter()
                    .any(|peer| peer["node_id"] == target_id.as_str() && peer["path"] == "direct")
            })
        },
    )
    .await;
    let after_upgrade = echo_on_stream(&mut live_stream, b"skein-m4-after-upgrade")
        .await
        .expect("existing TCP stream must survive relay-to-direct upgrade");
    assert_eq!(&after_upgrade, b"skein-m4-after-upgrade");
    let fresh_after_upgrade = tcp_echo(local_tcp_port, b"skein-m4-direct-again")
        .await
        .expect("fresh TCP echo after upgrade");
    assert_eq!(&fresh_after_upgrade, b"skein-m4-direct-again");
    drop(live_stream);

    target.stop().await.expect("stop target node");
    let degraded = wait_cli(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        Duration::from_secs(20),
        |snapshot| {
            snapshot["items"][0]["status"] == "degraded"
                || snapshot["items"][0]["status"] == "failed"
        },
    )
    .await;
    assert_ne!(degraded["items"][0]["status"], "active");
    assert!(
        tokio::time::timeout(
            Duration::from_secs(2),
            TokioTcpStream::connect(("127.0.0.1", local_tcp_port))
        )
        .await
        .map_or(true, |result| result.is_err()),
        "degraded forward must stop accepting new TCP connections"
    );

    target = NetnsNode::start(
        &netns_name,
        NodeLaunch {
            config: target_config,
            data_dir: target_dir,
            token: None,
            fixed_ports: Some((target.info.tcp_port, target.info.udp_port)),
            loopback_proxies: false,
        },
    )
    .await
    .expect("restart target node");
    assert_eq!(target.info.node_id, target_id);
    assert_eq!(target.info.vip.to_string(), vip_b);
    let recovered = wait_cli(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        Duration::from_secs(25),
        |snapshot| snapshot["items"][0]["status"] == "active",
    )
    .await;
    assert_eq!(recovered["items"][0]["status"], "active");
    let recovered_tcp = tcp_echo(local_tcp_port, b"skein-m4-recovered-tcp")
        .await
        .expect("TCP echo after peer recovery");
    assert_eq!(&recovered_tcp, b"skein-m4-recovered-tcp");

    let disconnected = cli_result(&daemon_dir, &["--json", "network", "disconnect"], None).await;
    assert_eq!(disconnected["runtime"], "disconnected");
    let failed = wait_cli(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        Duration::from_secs(10),
        |snapshot| snapshot["items"][0]["status"] == "failed",
    )
    .await;
    assert_eq!(failed["items"][0]["status"], "failed");
    assert!(
        tokio::time::timeout(
            Duration::from_secs(2),
            TokioTcpStream::connect(("127.0.0.1", local_tcp_port))
        )
        .await
        .map_or(true, |result| result.is_err()),
        "failed forward must release its local listener"
    );

    let reconnect = cli_result(
        &daemon_dir,
        &[
            "--json",
            "network",
            "connect",
            "--network-id",
            network_id.as_str(),
            "--node-name",
            "m4-local",
            "--coordination-url",
            &coordination_url,
            "--relay-url",
            &relay_url,
            "--ca-file",
            &paths.ca_cert.display().to_string(),
            "--interface-name",
            &tun_a,
            "--auto-connect",
            "--wait-timeout-ms",
            "30000",
        ],
        None,
    )
    .await;
    assert_eq!(reconnect["status"], "succeeded", "reconnect: {reconnect:#}");
    wait_cli(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        Duration::from_secs(25),
        |snapshot| snapshot["items"][0]["status"] == "active",
    )
    .await;
    let reconnected_tcp = tcp_echo(local_tcp_port, b"skein-m4-reconnected-tcp")
        .await
        .expect("TCP echo after network reconnect");
    assert_eq!(&reconnected_tcp, b"skein-m4-reconnected-tcp");

    // M6: a normal daemon restart must preserve auto-connect and restore both
    // the virtual-LAN path and the previously active forward.
    let pre_restart_events = events.finish().await;
    daemon
        .shutdown()
        .await
        .expect("shutdown daemon for restart");
    daemon = start_daemon(&daemon_dir, None).await;
    events = start_event_collector(&daemon_dir, &["forward.*", "service.*"]).await;
    let restarted_network = wait_cli(
        &daemon_dir,
        &["--json", "network", "status"],
        Duration::from_secs(30),
        |snapshot| {
            snapshot["runtime"] == "connected"
                && snapshot["virtual_interface"]["present"] == true
                && snapshot["virtual_interface"]["routes_installed"] == true
        },
    )
    .await;
    assert_eq!(restarted_network["runtime"], "connected");
    wait_cli(
        &daemon_dir,
        &["--json", "forward", "status", &tcp_forward_id],
        Duration::from_secs(30),
        |snapshot| snapshot["items"][0]["status"] == "active",
    )
    .await;
    let after_daemon_restart = tcp_echo(local_tcp_port, b"skein-m4-after-daemon-restart")
        .await
        .expect("TCP echo after daemon restart");
    assert_eq!(&after_daemon_restart, b"skein-m4-after-daemon-restart");

    let service_in_use = run_cli(
        &daemon_dir,
        &["--json", "service", "delete", &tcp_service_id],
        None,
    )
    .await;
    let error = expect_error(&service_in_use, 5, "conflict");
    assert_eq!(error["details"]["reason"], "service_in_use");

    let stopped = cli_result(
        &daemon_dir,
        &["--json", "forward", "stop", &tcp_forward_id],
        None,
    )
    .await;
    assert_eq!(stopped["status"], "stopped");
    assert!(
        TokioTcpStream::connect(("127.0.0.1", local_tcp_port))
            .await
            .is_err(),
        "stopped forward must release its local port"
    );
    let released = TcpListener::bind(("127.0.0.1", local_tcp_port));
    assert!(released.is_ok(), "local port was not released");
    drop(released);

    cli_result(
        &daemon_dir,
        &["--json", "forward", "delete", &tcp_forward_id],
        None,
    )
    .await;
    cli_result(
        &daemon_dir,
        &["--json", "forward", "delete", &udp_forward_id],
        None,
    )
    .await;
    cli_result(
        &daemon_dir,
        &["--json", "service", "delete", &tcp_service_id],
        None,
    )
    .await;
    for forward_id in [&proxy_tcp_forward_id, &proxy_udp_forward_id] {
        let stopped = cli_result(
            &daemon_dir,
            &["--json", "forward", "stop", forward_id],
            None,
        )
        .await;
        assert_eq!(stopped["status"], "stopped");
        cli_result(
            &daemon_dir,
            &["--json", "forward", "delete", forward_id],
            None,
        )
        .await;
    }
    for service_id in [&loopback_tcp_service_id, &loopback_udp_service_id] {
        cli_result(
            &daemon_dir,
            &["--json", "service", "delete", service_id],
            None,
        )
        .await;
    }
    assert!(TcpListener::bind(("127.0.0.1", proxy_local_tcp_port)).is_ok());
    assert!(UdpSocket::bind(("127.0.0.1", proxy_local_udp_port)).is_ok());
    let remaining_services = cli_result(&daemon_dir, &["--json", "service", "list"], None).await;
    assert_eq!(
        remaining_services["items"].as_array().unwrap().len(),
        1,
        "only the UDP service should remain"
    );

    let audit_result = run_cli(
        &daemon_dir,
        &["--json", "audit", "list", "--limit", "500"],
        None,
    )
    .await;
    assert_eq!(audit_result.code, Some(0));
    assert!(
        !audit_result.stdout.contains(&token_a),
        "enrollment token leaked into audit output"
    );
    let audit = audit_result.json.as_ref().unwrap()["result"]["items"]
        .as_array()
        .unwrap();
    assert!(audit.iter().any(|entry| {
        entry["method"] == "service.create"
            && entry["outcome"] == "failure"
            && entry["error_code"] == "permission_denied"
    }));
    assert!(audit.iter().any(|entry| {
        entry["method"] == "forward.create"
            && entry["outcome"] == "failure"
            && entry["error_code"] == "conflict"
    }));
    assert!(
        audit
            .iter()
            .any(|entry| { entry["method"] == "forward.start" && entry["outcome"] == "success" })
    );
    assert!(audit.iter().any(|entry| {
        entry["method"] == "forward.create"
            && entry["outcome"] == "success"
            && entry["details"]["allow_non_loopback"] == true
    }));
    assert!(
        audit
            .iter()
            .any(|entry| { entry["method"] == "forward.update" && entry["outcome"] == "success" })
    );
    assert!(
        audit
            .iter()
            .any(|entry| { entry["method"] == "forward.stop" && entry["outcome"] == "success" })
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut collected = pre_restart_events;
    collected.extend(events.finish().await);
    let has_event = |topic: &str, status: Option<&str>| {
        collected.iter().any(|event| {
            event["topic"] == topic
                && status.is_none_or(|expected| event["payload"]["status"] == expected)
        })
    };
    assert!(
        has_event("service.created", None),
        "missing service.created"
    );
    assert!(
        has_event("forward.created", None),
        "missing forward.created"
    );
    assert!(
        has_event("forward.updated", None),
        "missing forward.updated"
    );
    assert!(
        has_event("forward.deleted", None),
        "missing forward.deleted"
    );
    for status in ["active", "degraded", "failed", "stopped"] {
        assert!(
            has_event("forward.state", Some(status)),
            "missing forward.state status={status}; events={collected:#?}"
        );
    }

    target.stop().await.expect("stop restarted target node");
    daemon.shutdown().await.expect("shutdown daemon");
    server.shutdown().await;
    assert_eq!(
        run_ip(&["route", "show", "default"]),
        host_before_forward.0,
        "default route changed during M4 forwarding lifecycle"
    );
    drop(netns);
}
