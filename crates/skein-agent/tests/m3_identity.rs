//! Enrollment, one-time token semantics, certificate renewal, revocation,
//! admin-plane isolation, and standalone signaling-only server deployment.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::identity::{NodeFiles, load_material};
use skein_agent::{NodeRuntimeConfig, enroll_agent, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{AdminClient, ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{AgentConfig, DirectMode, NetworkRuntimeState, ServerEndpoints, ServerRole};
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

async fn wait_runtime(
    node: &skein_agent::RunningNode,
    expected: NetworkRuntimeState,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if node.status().runtime == expected {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn agent_config(
    coordination_url: &str,
    network_id: skein_types::NetworkId,
    name: &str,
    data_dir: &Path,
) -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: coordination_url.to_owned(),
            relay_url: None,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
        },
        network_id: network_id.clone(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enrollment_renewal_revocation_and_admin_isolation() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skein_agent=debug,skein_server=debug")
        .with_test_writer()
        .try_init();
    let temp = tempfile::tempdir().unwrap();
    let server_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "identity".to_owned(),
        role: ServerRole::SignalingOnly,
        coordination_listen: format!("127.0.0.1:{coord_port}")
            .parse::<SocketAddr>()
            .unwrap(),
        relay_listen: None,
        relay_advertise_url: None,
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
        network_name: "identity-net".to_owned(),
        cidr: "10.89.0.0/24".to_owned(),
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
    assert!(
        server.relay.is_none(),
        "signaling_only must not start a relay"
    );
    let paths = ServerPaths::new(&server_dir);
    let network_id = server_config.network.network_id;
    let admin_url = format!("https://127.0.0.1:{admin_port}");
    let admin_cert = paths.admin_cert.display().to_string();
    let admin_key = paths.admin_key.display().to_string();
    let admin_ca = paths.admin_ca_cert.display().to_string();

    // Create the token through the admin mTLS plane.
    let token = AdminClient::create_token(
        &admin_url,
        &admin_cert,
        &admin_key,
        &admin_ca,
        network_id.clone(),
        "tenant-identity",
        Some("identity-node".to_owned()),
        300,
    )
    .await
    .unwrap();
    assert!(token.token.starts_with("skein_enroll_"));
    assert_eq!(token.max_uses, 1);

    let node_dir = temp.path().join("node");
    let config = agent_config(
        &format!("quic://127.0.0.1:{coord_port}"),
        network_id.clone(),
        "identity-node",
        &node_dir,
    );
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();

    let store = ServerStore::open(&paths.database).unwrap();
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let node = start_node(NodeRuntimeConfig {
        agent: config.clone(),
        data_dir: node_dir.clone(),
        ca_cert_pem: Some(ca_pem.clone()),
        enrollment_token: Some(token.token.clone()),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_tx),
        received_packets: None,
    })
    .await
    .unwrap();
    let status = node.wait_connected(Duration::from_secs(5)).await.unwrap();
    assert_eq!(status.server_role, Some(ServerRole::SignalingOnly));
    assert_eq!(status.runtime, NetworkRuntimeState::Connected);
    let node_id = status.local_node.as_ref().unwrap().node_id.clone();
    let files = NodeFiles::new(&node_dir);
    let material = load_material(&files).unwrap();
    assert_eq!(material.identity.node_id(), &node_id);
    let old_cert = std::fs::read_to_string(&files.cert).unwrap();
    let old_not_after = material.enrolled.cert_not_after;

    // One-time token: a second data directory/identity cannot reuse it after
    // the legitimate node has consumed it.
    let other_dir = temp.path().join("other-node");
    let other_config = agent_config(
        &format!("quic://127.0.0.1:{coord_port}"),
        network_id.clone(),
        "identity-node",
        &other_dir,
    );
    let reused = enroll_agent(
        other_config,
        other_dir,
        ca_pem.clone(),
        &token.token,
        false,
        &ClientRuntimeConfig::fast_for_tests(),
    )
    .await;
    assert!(reused.is_err(), "one-time enrollment token was reused");

    // The node certificate must not be accepted on the admin plane.
    let rejected = AdminClient::create_token(
        &admin_url,
        &files.cert.display().to_string(),
        &files.key.display().to_string(),
        &admin_ca,
        network_id.clone(),
        "tenant-evil",
        None,
        60,
    )
    .await;
    assert!(
        rejected.is_err(),
        "node certificate must not authenticate to the admin plane"
    );

    // Certificate renewal updates both the server record and local files.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let renewed_not_after = node.renew_certificate().await.unwrap();
    assert!(renewed_not_after > old_not_after);
    let new_cert = std::fs::read_to_string(&files.cert).unwrap();
    assert_ne!(new_cert, old_cert);
    let renewed = load_material(&files).unwrap();
    assert_eq!(renewed.enrolled.cert_not_after, renewed_not_after);
    assert_eq!(renewed.identity.node_id(), &node_id);

    // Revocation is delivered and the node transitions to failed.
    let revoked =
        AdminClient::revoke_node(&admin_url, &admin_cert, &admin_key, &admin_ca, &node_id)
            .await
            .unwrap();
    assert!(revoked.revoked);
    assert!(
        wait_runtime(&node, NetworkRuntimeState::Failed, Duration::from_secs(5)).await,
        "revoked node did not transition to failed; status={:#?}",
        node.status()
    );
    assert!(node.renew_certificate().await.is_err());

    // A revoked node cannot re-enroll even with a fresh valid token.
    let (_, revoked_token, revoked_hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id: format!("tok_{}", skein_network::crypto::random_hex(16)),
            token_hash: revoked_hash,
            network_id: network_id.clone(),
            tenant_id: "tenant-identity".to_owned(),
            node_name: Some("identity-node".to_owned()),
            max_uses: 1,
            uses: 0,
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            revoked: false,
            created_at: Utc::now(),
        })
        .unwrap();
    let reenroll = enroll_agent(
        config,
        node_dir.clone(),
        ca_pem,
        &revoked_token,
        false,
        &ClientRuntimeConfig::fast_for_tests(),
    )
    .await;
    let reenroll_error = reenroll.expect_err("revoked node must not re-enroll");
    assert_eq!(reenroll_error.code, skein_types::ErrorCode::AuthFailed);
    assert!(
        server
            .metrics
            .registration_failures_total
            .load(Ordering::Relaxed)
            > 0
    );

    node.shutdown().await;
    server.shutdown().await;
}
