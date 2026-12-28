//! Reproducible M5 load and fault-drill harness.
//!
//! Scenarios:
//!   rolling  - graceful drain with two coordination instances
//!   failover - abrupt primary coordination failure
//!   load     - concurrent relay sessions and injected IPv4 payload throughput
//!   quota    - per-node monthly byte quota enforcement and accounting
//!
//! Run with:
//!   cargo run --release -p skein-agent --example m5_drill -- --scenario rolling
//!   cargo run --release -p skein-agent --example m5_drill -- --scenario load --node-pairs 2

use std::collections::HashSet;
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use clap::Parser;
use serde_json::{Value, json};
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{
    AgentConfig, DirectMode, NetworkId, NetworkRuntimeState, NodeId, PathKind, ServerEndpoints,
    ServerRole, version::VERSION,
};
use tokio::sync::mpsc;

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, Parser)]
#[command(name = "m5_drill", about = "Skein M5 load and fault drill harness")]
struct Args {
    #[arg(long, default_value = "rolling")]
    scenario: String,
    #[arg(long, default_value_t = 2)]
    node_pairs: usize,
    #[arg(long, default_value_t = 32)]
    packets: usize,
    #[arg(long, default_value_t = 4096)]
    packet_bytes: usize,
    #[arg(long, default_value_t = 64)]
    quota_kib: u64,
    #[arg(long, default_value_t = 30)]
    timeout_s: u64,
}

fn claim_port(port: u16) -> bool {
    ALLOCATED_PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(port)
}

fn free_dual_port() -> u16 {
    for _ in 0..200 {
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() && claim_port(port) {
            return port;
        }
    }
    panic!("no free dual port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free tcp port");
}

struct Cluster {
    _temp: tempfile::TempDir,
    data_dir: PathBuf,
    network_id: NetworkId,
    ca_pem: String,
    coord_a: u16,
    coord_b: u16,
    relay_a: u16,
    health_a: u16,
    server_a: ServerRuntime,
    server_b: ServerRuntime,
}

impl Cluster {
    fn coord_a_url(&self) -> String {
        format!("quic://127.0.0.1:{}", self.coord_a)
    }

    fn coord_b_url(&self) -> String {
        format!("quic://127.0.0.1:{}", self.coord_b)
    }

    fn relay_a_url(&self) -> String {
        format!("quic://127.0.0.1:{}", self.relay_a)
    }

    fn token_for(&self, name: &str) -> String {
        let store = ServerStore::open(&ServerPaths::new(&self.data_dir).database).unwrap();
        let (token_id, token, hash) = generate_enrollment_token();
        store
            .create_enrollment_token(&EnrollmentTokenRecord {
                token_id,
                token_hash: hash,
                network_id: self.network_id.clone(),
                tenant_id: "tenant-m5".to_owned(),
                node_name: Some(name.to_owned()),
                max_uses: 1,
                uses: 0,
                expires_at: Utc::now() + chrono::Duration::minutes(5),
                revoked: false,
                created_at: Utc::now(),
            })
            .unwrap();
        token
    }
}

async fn start_cluster(quota_bytes: u64, bandwidth_bps: u64) -> Cluster {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("server-data");
    let coord_a = free_dual_port();
    let coord_b = free_dual_port();
    let relay_a = free_dual_port();
    let admin_a = free_tcp_port();
    let admin_b = free_tcp_port();
    let metrics_a = free_tcp_port();
    let metrics_b = free_tcp_port();
    let health_a = free_tcp_port();
    let health_b = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: data_dir.clone(),
        config_path: Some(temp.path().join("init-server.json")),
        region: "drill-a".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_a}").parse().unwrap(),
        relay_listen: Some(format!("127.0.0.1:{relay_a}").parse().unwrap()),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_a}")),
        admin_listen: Some(format!("127.0.0.1:{admin_a}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_a}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_a}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "drill-net".to_owned(),
        cidr: "10.100.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 5,
        force: false,
    })
    .unwrap();
    let mut config_a = load_config(Path::new(&init.config_path), true).unwrap();
    config_a.data_dir = Some(data_dir.display().to_string());
    config_a.rollout.drain_timeout_s = 1;
    config_a.rollout.hot_reload = false;
    config_a.rollout.instance_id = Some("drill-a".to_owned());
    config_a.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_a}"));
    config_a.shared_state.instance_heartbeat_s = 1;
    config_a.shared_state.instance_ttl_s = 3;
    config_a.limits.per_node_max_monthly_bytes = quota_bytes.max(16 * 1024);
    config_a.limits.per_node_bandwidth_bps = bandwidth_bps;
    let mut config_b = config_a.clone();
    config_b.role = ServerRole::SignalingOnly;
    config_b.relay = None;
    config_b.coordination.listen = format!("127.0.0.1:{coord_b}");
    config_b.rollout.instance_id = Some("drill-b".to_owned());
    config_b.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_b}"));
    config_b.rollout.admin_listen = Some(format!("127.0.0.1:{admin_b}"));
    config_b.observability.metrics_listen = Some(format!("127.0.0.1:{metrics_b}"));
    config_b.observability.health_listen = Some(format!("127.0.0.1:{health_b}"));
    let config_a_path = temp.path().join("server-a.json");
    let config_b_path = temp.path().join("server-b.json");
    std::fs::write(
        &config_a_path,
        serde_json::to_string_pretty(&config_a).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &config_b_path,
        serde_json::to_string_pretty(&config_b).unwrap(),
    )
    .unwrap();
    let server_a = ServerRuntime::start(config_a.clone(), Some(&config_a_path), Some(&data_dir))
        .await
        .unwrap();
    let server_b = ServerRuntime::start(config_b.clone(), Some(&config_b_path), Some(&data_dir))
        .await
        .unwrap();
    let ca_pem = std::fs::read_to_string(ServerPaths::new(&data_dir).ca_cert).unwrap();
    Cluster {
        _temp: temp,
        data_dir,
        network_id: config_a.network.network_id,
        ca_pem,
        coord_a,
        coord_b,
        relay_a,
        health_a,
        server_a,
        server_b,
    }
}

struct DrillNode {
    node: RunningNode,
    received: Arc<AtomicUsize>,
}

async fn start_drill_node(
    cluster: &Cluster,
    name: &str,
    relay_url: Option<String>,
    failover: Vec<String>,
    direct_mode: DirectMode,
) -> DrillNode {
    let dir = cluster
        ._temp
        .path()
        .join(format!("node-{name}-{}", free_tcp_port()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: cluster.coord_a_url(),
            relay_url,
            failover_coordination_urls: failover,
            failover_relay_urls: Vec::new(),
        },
        network_id: cluster.network_id.clone(),
        node_name: name.to_owned(),
        data_dir: Some(dir.display().to_string()),
        capabilities: vec![
            "ipv4".to_owned(),
            "quic".to_owned(),
            "udp".to_owned(),
            "tcp-fallback".to_owned(),
            "hole-punch".to_owned(),
        ],
        ca_file: None,
        interface_name: None,
        listen_port: None,
        direct_mode,
        service_proxies: Vec::new(),
    };
    let token = cluster.token_for(name);
    let (packets_tx, mut packets_rx) = mpsc::unbounded_channel::<(NodeId, Vec<u8>)>();
    let received = Arc::new(AtomicUsize::new(0));
    let received_sink = Arc::clone(&received);
    tokio::spawn(async move {
        while packets_rx.recv().await.is_some() {
            received_sink.fetch_add(1, Ordering::Relaxed);
        }
    });
    let node = start_node(NodeRuntimeConfig {
        agent: config,
        data_dir: dir,
        ca_cert_pem: Some(cluster.ca_pem.clone()),
        enrollment_token: Some(token),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: None,
        received_packets: Some(packets_tx),
    })
    .await
    .unwrap();
    DrillNode { node, received }
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn active_url(node: &RunningNode) -> String {
    node.status()
        .server
        .map(|server| server.coordination_url)
        .unwrap_or_default()
}

fn ipv4_packet(src: Ipv4Addr, dst: Ipv4Addr, size: usize) -> Vec<u8> {
    let size = size.max(28);
    let mut packet = vec![0_u8; size];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(size as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());
    for (index, byte) in packet[20..].iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    packet
}

fn node_vip(node: &RunningNode) -> Option<Ipv4Addr> {
    node.status()
        .local_node
        .and_then(|node| node.virtual_ip)
        .and_then(|ip| ip.parse().ok())
}

fn peer_relayed(node: &RunningNode) -> bool {
    node.status()
        .peers
        .iter()
        .any(|peer| peer.path == PathKind::Relayed)
}

async fn inject_packets(
    sender: &RunningNode,
    destination: Ipv4Addr,
    packet: &[u8],
    count: usize,
) -> usize {
    let source = node_vip(sender).unwrap_or(Ipv4Addr::new(10, 100, 0, 1));
    let mut injected = 0;
    for _ in 0..count {
        let mut payload = packet.to_vec();
        payload[12..16].copy_from_slice(&source.octets());
        payload[16..20].copy_from_slice(&destination.octets());
        loop {
            match sender.inject_packet(destination, payload.clone()) {
                Ok(()) => {
                    injected += 1;
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        }
    }
    injected
}

fn environment() -> Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu_parallelism": std::thread::available_parallelism().map(|value| value.get()).unwrap_or(1),
        "skein_version": VERSION,
    })
}

fn http_status(port: u16, path: &str) -> Option<u16> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    response
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

async fn scenario_rolling(args: &Args) -> Value {
    let cluster = start_cluster(1024 * 1024 * 1024, 100_000_000).await;
    let relay = Some(cluster.relay_a_url());
    let node_a = start_drill_node(
        &cluster,
        "rolling-a",
        relay.clone(),
        vec![cluster.coord_b_url()],
        DirectMode::RelayOnly,
    )
    .await;
    let node_b = start_drill_node(
        &cluster,
        "rolling-b",
        relay,
        vec![cluster.coord_b_url()],
        DirectMode::RelayOnly,
    )
    .await;
    let timeout = Duration::from_secs(args.timeout_s);
    assert!(
        wait_until(timeout, || {
            node_a.node.status().runtime == NetworkRuntimeState::Connected
                && node_b.node.status().runtime == NetworkRuntimeState::Connected
                && active_url(&node_a.node) == cluster.coord_a_url()
        })
        .await,
        "nodes did not connect to primary"
    );
    assert!(
        wait_until(timeout, || {
            peer_relayed(&node_a.node) && peer_relayed(&node_b.node)
        })
        .await,
        "relayed path was not established"
    );

    let started = Instant::now();
    cluster
        .server_a
        .control()
        .set_draining(true, Some("drill-rolling-upgrade"));
    let ready_during_drain = cluster.server_a.coordination.is_draining()
        && wait_until(timeout, || {
            http_status(cluster.health_a, "/readyz") == Some(503)
        })
        .await;
    let migrated = wait_until(timeout, || {
        node_a.node.status().runtime == NetworkRuntimeState::Connected
            && node_b.node.status().runtime == NetworkRuntimeState::Connected
            && active_url(&node_a.node) == cluster.coord_b_url()
            && active_url(&node_b.node) == cluster.coord_b_url()
    })
    .await;
    let migration_ms = started.elapsed().as_millis() as u64;
    cluster.server_a.control().set_draining(false, None);
    let resumed = wait_until(timeout, || {
        http_status(cluster.health_a, "/readyz") == Some(200)
    })
    .await;
    node_a.node.shutdown().await;
    node_b.node.shutdown().await;
    cluster.server_b.shutdown().await;
    cluster.server_a.shutdown().await;
    json!({
        "ok": migrated && ready_during_drain && resumed,
        "migration_ms": migration_ms,
        "nodes_connected_on_stable": u8::from(migrated) * 2,
        "drain_rejected_new_admissions": ready_during_drain,
        "resume_ready": resumed,
    })
}

async fn scenario_failover(args: &Args) -> Value {
    let cluster = start_cluster(1024 * 1024 * 1024, 100_000_000).await;
    let node = start_drill_node(
        &cluster,
        "failover-a",
        Some(cluster.relay_a_url()),
        vec![cluster.coord_b_url()],
        DirectMode::RelayOnly,
    )
    .await;
    let timeout = Duration::from_secs(args.timeout_s);
    assert!(
        wait_until(timeout, || {
            node.node.status().runtime == NetworkRuntimeState::Connected
                && active_url(&node.node) == cluster.coord_a_url()
        })
        .await,
        "node did not connect to primary"
    );
    let started = Instant::now();
    cluster.server_a.coordination.stop().await;
    let switched = wait_until(timeout, || {
        node.node.status().runtime == NetworkRuntimeState::Connected
            && active_url(&node.node) == cluster.coord_b_url()
    })
    .await;
    let switch_ms = started.elapsed().as_millis() as u64;
    let active_endpoint = cluster.coord_b_url();
    let _ = args;
    node.node.shutdown().await;
    cluster.server_b.shutdown().await;
    cluster.server_a.shutdown().await;
    json!({
        "ok": switched,
        "switch_ms": switch_ms,
        "active_endpoint": active_endpoint,
    })
}

async fn scenario_load(args: &Args) -> Value {
    let pairs = args.node_pairs.clamp(1, 8);
    let packet_size = args.packet_bytes.max(28);
    let cluster = start_cluster(1024 * 1024 * 1024, 100_000_000).await;
    let mut nodes = Vec::new();
    for pair in 0..pairs {
        for side in 0..2 {
            nodes.push(
                start_drill_node(
                    &cluster,
                    &format!("load-{pair}-{side}"),
                    Some(cluster.relay_a_url()),
                    Vec::new(),
                    DirectMode::RelayOnly,
                )
                .await,
            );
        }
    }
    let timeout = Duration::from_secs(args.timeout_s);
    assert!(
        wait_until(timeout, || {
            nodes.iter().all(|node| {
                node.node.status().runtime == NetworkRuntimeState::Connected
                    && peer_relayed(&node.node)
            })
        })
        .await,
        "not all nodes established relayed paths"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let relay = cluster.server_a.relay.clone().unwrap();
    let bytes_before = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    let active_sessions = relay.active_sessions();

    let started = Instant::now();
    let mut injected_total = 0usize;
    for pair in 0..pairs {
        let destination = node_vip(&nodes[pair * 2 + 1].node).expect("receiver vip");
        let source = node_vip(&nodes[pair * 2].node).expect("sender vip");
        let packet = ipv4_packet(source, destination, packet_size);
        injected_total +=
            inject_packets(&nodes[pair * 2].node, destination, &packet, args.packets).await;
    }
    let delivered = wait_until(timeout, || {
        nodes
            .iter()
            .skip(1)
            .step_by(2)
            .map(|node| node.received.load(Ordering::Relaxed))
            .sum::<usize>()
            >= injected_total
    })
    .await;
    let elapsed = started.elapsed();
    let bytes_after = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    let relay_bytes = bytes_after.saturating_sub(bytes_before);
    let payload_bytes = injected_total.saturating_mul(packet_size) as u64;
    let elapsed_s = elapsed.as_secs_f64().max(0.001);
    let total_delivered: usize = nodes
        .iter()
        .skip(1)
        .step_by(2)
        .map(|node| node.received.load(Ordering::Relaxed))
        .sum();
    for node in nodes {
        node.node.shutdown().await;
    }
    cluster.server_b.shutdown().await;
    cluster.server_a.shutdown().await;
    json!({
        "ok": delivered,
        "node_pairs": pairs,
        "nodes": pairs * 2,
        "active_sessions_at_start": active_sessions,
        "packets_injected": injected_total,
        "packets_received": total_delivered,
        "payload_bytes": payload_bytes,
        "relay_bytes_forwarded": relay_bytes,
        "elapsed_ms": elapsed.as_millis() as u64,
        "payload_mbps": (payload_bytes as f64 * 8.0 / elapsed_s / 1_000_000.0),
        "relay_mbps": (relay_bytes as f64 * 8.0 / elapsed_s / 1_000_000.0),
    })
}

async fn scenario_quota(args: &Args) -> Value {
    let quota_bytes = args.quota_kib.max(16) * 1024;
    let packet_size = args.packet_bytes.max(28);
    let cluster = start_cluster(quota_bytes, 100_000_000).await;
    let node_a = start_drill_node(
        &cluster,
        "quota-a",
        Some(cluster.relay_a_url()),
        Vec::new(),
        DirectMode::RelayOnly,
    )
    .await;
    let node_b = start_drill_node(
        &cluster,
        "quota-b",
        Some(cluster.relay_a_url()),
        Vec::new(),
        DirectMode::RelayOnly,
    )
    .await;
    let timeout = Duration::from_secs(args.timeout_s);
    assert!(
        wait_until(timeout, || {
            node_a.node.status().runtime == NetworkRuntimeState::Connected
                && node_b.node.status().runtime == NetworkRuntimeState::Connected
                && peer_relayed(&node_a.node)
                && peer_relayed(&node_b.node)
        })
        .await,
        "quota nodes did not establish a relayed path"
    );
    let source = node_vip(&node_a.node).expect("source vip");
    let destination = node_vip(&node_b.node).expect("destination vip");
    let packet = ipv4_packet(source, destination, packet_size);
    let attempts = (quota_bytes / packet_size as u64).max(64) as usize * 4;
    let _ = inject_packets(&node_a.node, destination, &packet, attempts).await;
    let relay = cluster.server_a.relay.clone().unwrap();
    let rejected = wait_until(timeout, || {
        relay
            .metrics()
            .relay_quota_rejections
            .load(Ordering::Relaxed)
            >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let node_id = node_a
        .node
        .status()
        .local_node
        .map(|node| node.node_id)
        .expect("node id");
    let node_b_id = node_b
        .node
        .status()
        .local_node
        .map(|node| node.node_id)
        .expect("node id");
    let usage = ServerStore::open(&ServerPaths::new(&cluster.data_dir).database)
        .unwrap()
        .get_usage(&node_id)
        .unwrap();
    let usage_b = ServerStore::open(&ServerPaths::new(&cluster.data_dir).database)
        .unwrap()
        .get_usage(&node_b_id)
        .unwrap();
    let used = usage.bytes_in.saturating_add(usage.bytes_out);
    let used_b = usage_b.bytes_in.saturating_add(usage_b.bytes_out);
    let relay_bytes = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    let relay_sessions = relay.metrics().relay_sessions_total.load(Ordering::Relaxed);
    node_a.node.shutdown().await;
    node_b.node.shutdown().await;
    cluster.server_b.shutdown().await;
    cluster.server_a.shutdown().await;
    json!({
        "ok": rejected && used <= quota_bytes,
        "quota_bytes": quota_bytes,
        "persisted_usage_bytes": used,
        "persisted_usage_peer_bytes": used_b,
        "within_quota": used <= quota_bytes,
        "quota_rejections": relay.metrics().relay_quota_rejections.load(Ordering::Relaxed),
        "relay_sessions_total": relay_sessions,
        "relay_bytes_forwarded": relay_bytes,
        "attempted_packets": attempts,
    })
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let args = Args::parse();
    let result = match args.scenario.as_str() {
        "rolling" => scenario_rolling(&args).await,
        "failover" => scenario_failover(&args).await,
        "load" => scenario_load(&args).await,
        "quota" => scenario_quota(&args).await,
        other => {
            let report = json!({
                "ok": false,
                "error": format!("unsupported scenario `{other}`; expected rolling, failover, load, or quota"),
            });
            println!("{report}");
            std::process::exit(2);
        }
    };
    let report = json!({
        "scenario": args.scenario,
        "environment": environment(),
        "params": {
            "node_pairs": args.node_pairs,
            "packets": args.packets,
            "packet_bytes": args.packet_bytes,
            "quota_kib": args.quota_kib,
            "timeout_s": args.timeout_s,
        },
        "result": result,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if report["result"]["ok"] != Value::Bool(true) {
        std::process::exit(1);
    }
}
