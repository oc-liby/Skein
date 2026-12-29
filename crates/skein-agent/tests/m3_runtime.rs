//! Real end-to-end virtual-LAN tests: coordination + relay server, two node
//! runtimes, enrollment, direct QUIC, forced relay, E2E encryption, path
//! switching events, and quota/path state.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::{NodeEvent, NodeRuntimeConfig, start_node};
use skein_network::crypto::{generate_enrollment_token, parse_certificates_pem};
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{
    CaCutoverPhase, ServerInitOptions, ServerRuntime, begin_ca_cutover, init_server,
    load_ca_cutover_state, load_config,
};
use skein_types::{
    AgentConfig, DirectMode, NetworkRuntimeState, PathChangeKind, PathKind, ServerEndpoints,
    ServerRole,
};
use tokio::sync::mpsc;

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
    panic!("no free dual TCP/UDP port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free TCP port");
}

fn make_agent_config(
    server: &ServerEndpoints,
    network_id: skein_types::NetworkId,
    name: &str,
    data_dir: &Path,
) -> AgentConfig {
    AgentConfig {
        server: server.clone(),
        network_id,
        node_name: name.to_owned(),
        data_dir: Some(data_dir.display().to_string()),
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
            tenant_id: "tenant-a".to_owned(),
            node_name: Some(node_name.to_owned()),
            max_uses: 1,
            uses: 0,
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            revoked: false,
            created_at: Utc::now(),
        })
        .unwrap();
    token
}

fn ipv4_packet(marker: &[u8]) -> Vec<u8> {
    let mut packet = vec![0_u8; 20 + marker.len()];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&((20 + marker.len()) as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&[10, 88, 0, 2]);
    packet[16..20].copy_from_slice(&[10, 88, 0, 1]);
    packet[20..].copy_from_slice(marker);
    packet
}

async fn wait_for<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_relay_e2e_upgrade_and_events() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skein_agent=debug,skein_server=debug,skein_network=debug")
        .with_test_writer()
        .try_init();
    let temp = tempfile::tempdir().unwrap();
    let server_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let coordination_listen: SocketAddr = format!("127.0.0.1:{coord_port}").parse().unwrap();
    let relay_listen: SocketAddr = format!("127.0.0.1:{relay_port}").parse().unwrap();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "test".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen,
        relay_listen: Some(relay_listen),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(format!("127.0.0.1:{admin_port}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_port}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_port}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "test-net".to_owned(),
        cidr: "10.88.0.0/24".to_owned(),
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
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let store = ServerStore::open(&paths.database).unwrap();
    let network_id = config.network.network_id;
    store
        .create_network_group(&network_id, "legacy-full-mesh", &[], true)
        .unwrap();
    let token_a = token_for(&store, network_id.clone(), "alpha");
    let token_b = token_for(&store, network_id.clone(), "beta");
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let server_endpoints = ServerEndpoints {
        coordination_url: format!("quic://127.0.0.1:{coord_port}"),
        relay_url: None,
        failover_coordination_urls: Vec::new(),
        failover_relay_urls: Vec::new(),
    };

    let relay = server.relay.as_ref().unwrap().clone();
    let captured: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_sink = Arc::clone(&captured);
    relay.set_traffic_observer(Arc::new(move |bytes: &[u8]| {
        captured_sink.lock().unwrap().extend_from_slice(bytes);
    }));

    let node_a_dir = temp.path().join("node-a");
    let node_b_dir = temp.path().join("node-b");
    let (events_a_tx, mut events_a_rx) = mpsc::unbounded_channel::<NodeEvent>();
    let (events_b_tx, mut events_b_rx) = mpsc::unbounded_channel::<NodeEvent>();
    let (packets_a_tx, mut packets_a_rx) = mpsc::unbounded_channel();
    let (packets_b_tx, _packets_b_rx) = mpsc::unbounded_channel();

    let node_a = start_node(NodeRuntimeConfig {
        agent: make_agent_config(&server_endpoints, network_id.clone(), "alpha", &node_a_dir),
        data_dir: node_a_dir.clone(),
        ca_cert_pem: Some(ca_pem.clone()),
        enrollment_token: Some(token_a),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_a_tx),
        received_packets: Some(packets_a_tx),
    })
    .await
    .unwrap();
    let node_b = start_node(NodeRuntimeConfig {
        agent: make_agent_config(&server_endpoints, network_id.clone(), "beta", &node_b_dir),
        data_dir: node_b_dir.clone(),
        ca_cert_pem: Some(ca_pem.clone()),
        enrollment_token: Some(token_b),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_b_tx),
        received_packets: Some(packets_b_tx),
    })
    .await
    .unwrap();

    let status_a = match node_a.wait_connected(Duration::from_secs(5)).await {
        Ok(status) => status,
        Err(error) => panic!(
            "node A failed to connect: {error}; status={:#?}",
            node_a.status()
        ),
    };
    let status_b = match node_b.wait_connected(Duration::from_secs(5)).await {
        Ok(status) => status,
        Err(error) => panic!(
            "node B failed to connect: {error}; status={:#?}",
            node_b.status()
        ),
    };
    assert_eq!(status_a.runtime, NetworkRuntimeState::Connected);
    assert_eq!(status_a.server_role, Some(ServerRole::SignalingAndRelay));
    let node_a_id = status_a.local_node.as_ref().unwrap().node_id.clone();
    let node_b_id = status_b.local_node.as_ref().unwrap().node_id.clone();
    let vip_a = status_a
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .clone()
        .unwrap();
    let vip_b = status_b
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .clone()
        .unwrap();
    assert_ne!(vip_a, vip_b);
    assert!(vip_a.starts_with("10.88.0."));
    node_a
        .wait_peer_path(&node_b_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();
    node_b
        .wait_peer_path(&node_a_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();
    let peer_direct = node_a
        .status()
        .peers
        .into_iter()
        .find(|peer| peer.node_id == node_b_id)
        .unwrap();
    assert_eq!(
        peer_direct.transport,
        Some(skein_types::TransportProtocol::Quic)
    );
    assert!(peer_direct.direct_addr.is_some());
    assert!(
        peer_direct
            .candidate_addrs
            .iter()
            .any(|addr| addr.starts_with("127.0.0.1:"))
    );
    let status_b_snapshot = node_b.status();
    let peer_b_view = status_b_snapshot
        .peers
        .iter()
        .find(|peer| peer.node_id == node_a_id)
        .unwrap();
    assert_eq!(peer_b_view.nat_type.as_deref(), Some("open"));
    assert_eq!(
        node_a
            .status()
            .local_node
            .as_ref()
            .and_then(|node| node.nat_type.as_deref()),
        Some("open")
    );

    // Direct path: data reaches the peer and relay bytes remain zero.
    let direct_marker = b"SKEIN-DIRECT-DATA-PATH";
    let direct_packet = ipv4_packet(direct_marker);
    node_b
        .inject_packet(vip_a.parse().unwrap(), direct_packet.clone())
        .unwrap();
    let (from, received) = tokio::time::timeout(Duration::from_secs(5), packets_a_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(from, node_b_id);
    assert_eq!(received, direct_packet);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        relay
            .metrics()
            .relay_bytes_forwarded
            .load(Ordering::Relaxed),
        0
    );

    // Force relay-only; both nodes must fall back to the relay.
    node_a.set_direct_mode(DirectMode::RelayOnly);
    node_b.set_direct_mode(DirectMode::RelayOnly);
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
    assert!(relayed.relay.as_ref().unwrap().relay_session_id.is_some());
    assert!(relayed.relay.as_ref().unwrap().quota_limit_bytes.is_some());

    captured.lock().unwrap().clear();
    let plaintext_marker = b"SSH-2.0-SKEIN-PLAINTEXT-MARKER";
    let relay_packet = ipv4_packet(plaintext_marker);
    node_b
        .inject_packet(vip_a.parse().unwrap(), relay_packet.clone())
        .unwrap();
    let (_, received) = tokio::time::timeout(Duration::from_secs(5), packets_a_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, relay_packet);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let forwarded = captured.lock().unwrap().clone();
    assert!(
        !forwarded.is_empty(),
        "relay must have forwarded encrypted bytes"
    );
    assert!(
        !skein_agent::link::contains_subslice(&forwarded, plaintext_marker),
        "relay forwarded plaintext marker; E2E encryption is broken"
    );
    assert!(relay.active_sessions() >= 1);
    assert!(
        relay
            .metrics()
            .relay_bytes_forwarded
            .load(Ordering::Relaxed)
            > 0
    );

    // Switch back to Auto: relay -> direct upgrade must occur and close relay.
    node_a.set_direct_mode(DirectMode::Auto);
    node_b.set_direct_mode(DirectMode::Auto);
    node_a
        .wait_peer_path(&node_b_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();
    node_b
        .wait_peer_path(&node_a_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || relay.active_sessions() == 0).await,
        "relay session did not close after direct upgrade"
    );
    let relay_bytes_after_upgrade = relay
        .metrics()
        .relay_bytes_forwarded
        .load(Ordering::Relaxed);
    let upgraded = node_a
        .status()
        .peers
        .into_iter()
        .find(|peer| peer.node_id == node_b_id)
        .unwrap();
    assert_eq!(upgraded.path, PathKind::Direct);
    node_b
        .inject_packet(vip_a.parse().unwrap(), ipv4_packet(b"DIRECT-AFTER-UPGRADE"))
        .unwrap();
    let (_, received) = tokio::time::timeout(Duration::from_secs(5), packets_a_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&received[20..], b"DIRECT-AFTER-UPGRADE");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        relay
            .metrics()
            .relay_bytes_forwarded
            .load(Ordering::Relaxed),
        relay_bytes_after_upgrade,
        "direct data after upgrade must not traverse the relay"
    );

    // Drain events and assert the full transition sequence was emitted.
    let mut changes = Vec::new();
    while let Ok(event) = events_a_rx.try_recv() {
        if let NodeEvent::PathChanged(event) = event {
            changes.push(event.change);
        }
    }
    while let Ok(event) = events_b_rx.try_recv() {
        if let NodeEvent::PathChanged(event) = event {
            changes.push(event.change);
        }
    }
    assert!(changes.contains(&PathChangeKind::DirectEstablished));
    assert!(changes.contains(&PathChangeKind::DirectFailedFallbackRelay));
    assert!(changes.contains(&PathChangeKind::RelayUpgradedToDirect));

    // Also verify the daemon-neutral snapshot contains all required fields.
    let final_status = node_a.status();
    assert_eq!(final_status.summary.direct_peers, 1);
    assert_eq!(final_status.summary.online_nodes, 2);
    assert!(final_status.interface_metric.is_some());
    node_b.shutdown().await;
    node_a.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automatic_ca_dual_trust_cutover_keeps_node_reconnectable() {
    let temp = tempfile::tempdir().unwrap();
    let server_dir = temp.path().join("server-ca-cutover");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "ca-test".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_port}").parse().unwrap(),
        relay_listen: Some(format!("127.0.0.1:{relay_port}").parse().unwrap()),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(format!("127.0.0.1:{admin_port}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_port}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_port}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "ca-cutover".to_owned(),
        cidr: "10.89.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 86_400,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut config = load_config(Path::new(&init.config_path), true).unwrap();
    config.rollout.drain_timeout_s = 1;
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let store = ServerStore::open(&paths.database).unwrap();
    let network_id = config.network.network_id.clone();
    let token = token_for(&store, network_id.clone(), "ca-node");
    let old_ca = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let server_endpoints = ServerEndpoints {
        coordination_url: format!("quic://127.0.0.1:{coord_port}"),
        relay_url: None,
        failover_coordination_urls: Vec::new(),
        failover_relay_urls: Vec::new(),
    };
    let node_dir = temp.path().join("ca-node");
    let node = start_node(NodeRuntimeConfig {
        agent: make_agent_config(&server_endpoints, network_id.clone(), "ca-node", &node_dir),
        data_dir: node_dir.clone(),
        ca_cert_pem: Some(old_ca.clone()),
        enrollment_token: Some(token),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: None,
        received_packets: None,
    })
    .await
    .unwrap();
    let connected = node.wait_connected(Duration::from_secs(5)).await.unwrap();
    let node_id = connected.local_node.as_ref().unwrap().node_id.clone();

    begin_ca_cutover(&paths, 1).unwrap();
    let mut saw_dual_trust = false;
    let mut saw_promoted = false;
    let mut completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        if let Some(state) = load_ca_cutover_state(&paths).unwrap() {
            match state.phase {
                CaCutoverPhase::DualTrust => saw_dual_trust = true,
                CaCutoverPhase::Promoted => saw_promoted = true,
                CaCutoverPhase::Complete => {
                    completed = true;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_dual_trust, "dual-trust phase was not observed");
    assert!(saw_promoted, "promoted phase was not observed");
    assert!(
        completed,
        "CA cutover did not complete automatically; state={:?}",
        load_ca_cutover_state(&paths).unwrap()
    );
    assert_ne!(std::fs::read_to_string(&paths.ca_cert).unwrap(), old_ca);
    assert!(!paths.ca_previous_cert.exists());
    let node_bundle = std::fs::read_to_string(node_dir.join("ca.crt")).unwrap();
    assert_eq!(
        parse_certificates_pem(&node_bundle).unwrap().len(),
        2,
        "node must retain the dual-trust CA bundle"
    );
    let renewed_record = store.get_node(&node_id).unwrap();
    let node_cert_file = std::fs::read_to_string(node_dir.join("node.crt")).unwrap();
    assert_eq!(
        node_cert_file.trim(),
        renewed_record.node_cert_pem.trim(),
        "node did not renew its certificate during the cutover"
    );

    // Reconnect with the persisted dual-trust CA and new client certificate
    // against the promoted server certificate.
    node.shutdown().await;
    let restarted = start_node(NodeRuntimeConfig {
        agent: make_agent_config(&server_endpoints, network_id, "ca-node", &node_dir),
        data_dir: node_dir.clone(),
        ca_cert_pem: None,
        enrollment_token: None,
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: None,
        received_packets: None,
    })
    .await
    .unwrap();
    restarted
        .wait_connected(Duration::from_secs(5))
        .await
        .unwrap();
    restarted.shutdown().await;
    server.shutdown().await;
}
