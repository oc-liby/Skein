//! Relay quota, connection rate-limit, per-node concurrency, health/metrics
//! endpoint, and status redaction integration tests.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{AgentConfig, DirectMode, PathKind, ServerEndpoints, ServerRole};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

// Integration environments bind ephemeral TCP/UDP ports and share the same
// loopback address; serialize the cases to avoid port and rate-limit bleed.
static TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn claim_port(port: u16) -> bool {
    ALLOCATED_PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(port)
}

fn free_dual_port() -> u16 {
    for _ in 0..200 {
        let udp = UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() && claim_port(port) {
            return port;
        }
    }
    panic!("no free dual port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free tcp port");
}

struct TestEnv {
    _temp: tempfile::TempDir,
    server: ServerRuntime,
    coord_port: u16,
    relay_port: u16,
    metrics_port: u16,
    health_port: u16,
    network_id: skein_types::NetworkId,
    ca_pem: String,
}

async fn start_env(
    cidr: &str,
    monthly_bytes: u64,
    bandwidth_bps: u64,
    max_sessions: u32,
    max_connections_per_ip: u32,
) -> TestEnv {
    let temp = tempfile::tempdir().unwrap();
    let server_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "limits".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_port}")
            .parse::<SocketAddr>()
            .unwrap(),
        relay_listen: Some(
            format!("127.0.0.1:{relay_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(
            format!("127.0.0.1:{admin_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        metrics_listen: Some(
            format!("127.0.0.1:{metrics_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        health_listen: Some(
            format!("127.0.0.1:{health_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "limits-net".to_owned(),
        cidr: cidr.to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut config = load_config(Path::new(&init.config_path), true).unwrap();
    config.rollout.drain_timeout_s = 1;
    config.limits.per_node_max_monthly_bytes = monthly_bytes;
    config.limits.per_node_bandwidth_bps = bandwidth_bps;
    config.limits.per_node_max_sessions = max_sessions;
    config.limits.max_connections_per_ip_per_minute = max_connections_per_ip;
    config.limits.per_node_max_session_duration_s = 60;
    config.limits.idle_timeout_s = 30;
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    server
        .store
        .create_network_group(&config.network.network_id, "legacy-full-mesh", &[], true)
        .unwrap();
    let ca_pem = std::fs::read_to_string(&server.paths.ca_cert).unwrap();
    TestEnv {
        _temp: temp,
        network_id: config.network.network_id,
        coord_port,
        relay_port,
        metrics_port,
        health_port,
        ca_pem,
        server,
    }
}

fn token_for_env(env: &TestEnv, name: &str) -> String {
    let store = ServerStore::open(&env.server.paths.database).unwrap();
    let (token_id, token, hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash: hash,
            network_id: env.network_id.clone(),
            tenant_id: "tenant-limits".to_owned(),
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

async fn start_test_node(env: &TestEnv, temp: &tempfile::TempDir, name: &str) -> RunningNode {
    let dir = temp.path().join(name);
    let config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: format!("quic://127.0.0.1:{}", env.coord_port),
            relay_url: Some(format!("quic://127.0.0.1:{}", env.relay_port)),
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
        },
        network_id: env.network_id.clone(),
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
        direct_mode: DirectMode::RelayOnly,
        service_proxies: Vec::new(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    start_node(NodeRuntimeConfig {
        agent: config,
        data_dir: dir,
        ca_cert_pem: Some(env.ca_pem.clone()),
        enrollment_token: Some(token_for_env(env, name)),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_tx),
        received_packets: None,
    })
    .await
    .unwrap()
}

fn packet_of_size(size: usize) -> Vec<u8> {
    let mut packet = vec![0_u8; size];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(size as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&[10, 90, 0, 2]);
    packet[16..20].copy_from_slice(&[10, 90, 0, 1]);
    packet
}

async fn http_get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_byte_quota_and_observability() {
    let _serial = TEST_SERIAL.lock().await;
    let env = start_env("10.90.0.0/24", 48 * 1024, 2 * 1024 * 1024, 4, 100).await;

    // Health and Prometheus metrics endpoints.
    let ready = http_get(env.health_port, "/readyz").await;
    assert!(ready.contains("200 OK") && ready.contains("ready"));
    let live = http_get(env.health_port, "/livez").await;
    assert!(live.contains("200 OK"));
    let metrics = http_get(env.metrics_port, "/metrics").await;
    assert!(metrics.contains("200 OK"));
    assert!(metrics.contains("skein_coordination_online_nodes"));
    assert!(metrics.contains("skein_relay_bytes_forwarded_total"));
    assert!(metrics.contains("skein_relay_quota_rejections_total"));

    let temp = tempfile::tempdir().unwrap();
    let node_a = start_test_node(&env, &temp, "limit-a").await;
    let node_b = start_test_node(&env, &temp, "limit-b").await;
    let status_a = node_a.wait_connected(Duration::from_secs(5)).await.unwrap();
    let status_b = node_b.wait_connected(Duration::from_secs(5)).await.unwrap();
    let node_a_id = status_a.local_node.as_ref().unwrap().node_id.clone();
    let node_b_id = status_b.local_node.as_ref().unwrap().node_id.clone();
    let vip_a: std::net::Ipv4Addr = status_a
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    let vip_b: std::net::Ipv4Addr = status_b
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    node_a
        .wait_peer_path(&node_b_id, PathKind::Relayed, Duration::from_secs(10))
        .await
        .unwrap();
    node_b
        .wait_peer_path(&node_a_id, PathKind::Relayed, Duration::from_secs(10))
        .await
        .unwrap();
    let relayed = node_a
        .status()
        .peers
        .into_iter()
        .find(|peer| peer.node_id == node_b_id)
        .unwrap();
    let serialized = serde_json::to_string(&node_a.status()).unwrap();
    assert!(
        !serialized.contains("\"ticket\""),
        "relay tickets must never appear in network status"
    );
    assert!(relayed.relay.as_ref().unwrap().quota_limit_bytes == Some(48 * 1024));

    // Send enough bytes to exceed the relay quota.
    let packet = packet_of_size(8 * 1024);
    for _ in 0..40 {
        if node_b.inject_packet(vip_a, packet.clone()).is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let relay = env.server.relay.as_ref().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let quota = relay
            .metrics()
            .relay_quota_rejections
            .load(Ordering::Relaxed);
        if quota >= 1 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "expected relay quota rejection; quota={quota}, status={:#?}",
                node_a.status()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Link control frames and both directions share the session quota; a
    // reconnect may reuse the still-valid ticket, so assert real forwarding
    // here and enforce the per-node ceiling on persisted usage below.
    let forwarded = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    assert!(
        forwarded > 0,
        "relay must forward bytes before quota exhaustion"
    );
    let usage = ServerStore::open(&env.server.paths.database)
        .unwrap()
        .get_usage(&node_b_id)
        .unwrap();
    assert!(
        usage.bytes_in + usage.bytes_out > 0,
        "relay usage must be persisted"
    );
    assert!(
        usage.bytes_in + usage.bytes_out <= 48 * 1024,
        "per-node usage must stay within its configured quota"
    );
    let metrics_after = http_get(env.metrics_port, "/metrics").await;
    assert!(metrics_after.contains("skein_relay_quota_rejections_total"));
    let _ = vip_b;
    node_b.shutdown().await;
    node_a.shutdown().await;
    env.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_connection_rate_limit_rejects_flood() {
    let _serial = TEST_SERIAL.lock().await;
    let env = start_env("10.92.0.0/24", 100 * 1024 * 1024, 10 * 1024 * 1024, 8, 2).await;

    // Two connections are permitted per window; excess attempts must be
    // rejected by the relay listener before any TLS work begins.
    for _ in 0..8 {
        if let Ok(stream) = TcpStream::connect(("127.0.0.1", env.relay_port)).await {
            drop(stream);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let relay = env.server.relay.as_ref().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rejections = relay
            .metrics()
            .relay_rate_limit_rejections
            .load(Ordering::Relaxed);
        if rejections >= 1 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("expected relay connection rate limiting to reject excess connections");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let metrics = http_get(env.metrics_port, "/metrics").await;
    assert!(metrics.contains("skein_relay_rate_limit_rejections_total"));
    env.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_per_node_concurrency_quota_rejects_extra_sessions() {
    let _serial = TEST_SERIAL.lock().await;
    let env = start_env("10.91.0.0/24", 100 * 1024 * 1024, 10 * 1024 * 1024, 1, 100).await;
    let temp = tempfile::tempdir().unwrap();
    let node_a = start_test_node(&env, &temp, "conc-a").await;
    let node_b = start_test_node(&env, &temp, "conc-b").await;
    let node_c = start_test_node(&env, &temp, "conc-c").await;
    node_a.wait_connected(Duration::from_secs(5)).await.unwrap();
    node_b.wait_connected(Duration::from_secs(5)).await.unwrap();
    node_c.wait_connected(Duration::from_secs(5)).await.unwrap();

    let relay = env.server.relay.as_ref().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rejections = relay
            .metrics()
            .relay_rate_limit_rejections
            .load(Ordering::Relaxed);
        if rejections > 0 && relay.active_sessions() <= 1 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "per-node concurrency quota was not enforced; rejections={rejections}, active={}, a={:#?}, b={:#?}, c={:#?}",
                relay.active_sessions(),
                node_a.status().peers,
                node_b.status().peers,
                node_c.status().peers,
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    node_c.shutdown().await;
    node_b.shutdown().await;
    node_a.shutdown().await;
    env.server.shutdown().await;
}
