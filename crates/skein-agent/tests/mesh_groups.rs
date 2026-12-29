//! End-to-end mesh grouping tests: default isolation, multi-select groups,
//! explicit admin full-mesh, relay visibility, and admin mTLS authorization.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::signaling::SignalingClient;
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::{RelayAllocateRequest, requests};
use skein_server::bootstrap::ServerPaths;
use skein_server::config::ServerConfig;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{AdminClient, ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{
    AgentConfig, DirectMode, ErrorCode, NetworkId, NodeId, ServerEndpoints, ServerRole,
};
use tempfile::TempDir;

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

struct TestEnv {
    _temp: TempDir,
    server: ServerRuntime,
    config: ServerConfig,
    paths: ServerPaths,
    coord_url: String,
    relay_url: String,
    admin_url: String,
    ca_pem: String,
}

async fn start_env() -> TestEnv {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: data_dir.clone(),
        config_path: Some(data_dir.join("server.json")),
        region: "mesh-test".to_owned(),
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
        network_name: "mesh-net".to_owned(),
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
    let paths = ServerPaths::new(&data_dir);
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    TestEnv {
        _temp: temp,
        server,
        config,
        paths,
        coord_url: format!("quic://127.0.0.1:{coord_port}"),
        relay_url: format!("quic://127.0.0.1:{relay_port}"),
        admin_url: format!("https://127.0.0.1:{admin_port}"),
        ca_pem,
    }
}

fn admin_paths(env: &TestEnv) -> (String, String, String) {
    (
        env.paths.admin_cert.display().to_string(),
        env.paths.admin_key.display().to_string(),
        env.paths.admin_ca_cert.display().to_string(),
    )
}

fn token_for(store: &ServerStore, network_id: &NetworkId, name: &str) -> String {
    let (token_id, token, hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash: hash,
            network_id: network_id.clone(),
            tenant_id: "tenant-mesh".to_owned(),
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

fn agent_config(env: &TestEnv, name: &str, data_dir: &Path) -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: env.coord_url.clone(),
            relay_url: Some(env.relay_url.clone()),
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
        },
        network_id: env.config.network.network_id.clone(),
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

async fn start_agent(env: &TestEnv, name: &str, data_dir: &Path) -> RunningNode {
    let token = token_for(&env.server.store, &env.config.network.network_id, name);
    let node = start_node(NodeRuntimeConfig {
        agent: agent_config(env, name, data_dir),
        data_dir: data_dir.to_path_buf(),
        ca_cert_pem: Some(env.ca_pem.clone()),
        enrollment_token: Some(token),
        enable_tun: false,
        runtime: skein_network::protocol::ClientRuntimeConfig::fast_for_tests(),
        events: None,
        received_packets: None,
    })
    .await
    .unwrap();
    node.wait_connected(Duration::from_secs(10)).await.unwrap();
    node
}

async fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut predicate: F) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn local_node_id(node: &RunningNode) -> NodeId {
    node.status().local_node.unwrap().node_id
}

async fn raw_signaling_client(env: &TestEnv, data_dir: &Path) -> SignalingClient {
    let cert = std::fs::read_to_string(data_dir.join("node.crt")).unwrap();
    let key = std::fs::read_to_string(data_dir.join("node.key")).unwrap();
    let endpoint = Arc::new(quinn::Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0))).unwrap());
    SignalingClient::connect(
        endpoint,
        &env.coord_url,
        &env.ca_pem,
        Some((cert, key)),
        Duration::from_secs(5),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mesh_groups_isolate_peers_and_require_admin_mtls() {
    let env = start_env().await;
    let temp = TempDir::new().unwrap();
    let dir_a = temp.path().join("alpha");
    let dir_b = temp.path().join("beta");
    let dir_c = temp.path().join("gamma");
    let dir_d = temp.path().join("delta");

    let node_a = start_agent(&env, "alpha", &dir_a).await;
    let node_b = start_agent(&env, "beta", &dir_b).await;
    let node_c = start_agent(&env, "gamma", &dir_c).await;
    let node_d = start_agent(&env, "delta", &dir_d).await;
    let a_id = local_node_id(&node_a);
    let b_id = local_node_id(&node_b);
    let c_id = local_node_id(&node_c);
    let d_id = local_node_id(&node_d);

    // Nodes without any group stay online but must not auto-mesh.
    assert!(
        wait_until(Duration::from_secs(5), || {
            node_a.status().peers.is_empty()
                && node_b.status().peers.is_empty()
                && node_c.status().peers.is_empty()
                && node_d.status().peers.is_empty()
        })
        .await
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(node_a.status().peers.is_empty());
    assert!(node_c.status().peers.is_empty());

    let (cert, key, ca) = admin_paths(&env);
    let nodes = AdminClient::list_nodes_for_network(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
    )
    .await
    .unwrap();
    assert_eq!(nodes.len(), 4);
    assert!(nodes.iter().all(|node| node.online));
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.virtual_ip.is_some())
            .count(),
        4
    );

    let wrong_network =
        AdminClient::list_nodes_for_network(&env.admin_url, &cert, &key, &ca, &NetworkId::new())
            .await
            .unwrap_err();
    assert_eq!(wrong_network.code, ErrorCode::NotFound);

    // A regular node certificate is signed by the Node CA and must never be
    // accepted by the separate Admin CA mTLS listener.
    let node_cert = dir_c.join("node.crt");
    let node_key = dir_c.join("node.key");
    let rejected = AdminClient::list_nodes(
        &env.admin_url,
        node_cert.to_str().unwrap(),
        node_key.to_str().unwrap(),
        &ca,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            rejected.code,
            ErrorCode::AuthFailed | ErrorCode::Unavailable
        ),
        "node certificate must be rejected by admin mTLS, got {rejected:?}"
    );

    let group = AdminClient::create_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        "mesh-ab",
        &[a_id.clone(), b_id.clone()],
        false,
    )
    .await
    .unwrap();
    assert!(!group.all_nodes);
    let mut expected = vec![a_id.clone(), b_id.clone()];
    expected.sort();
    assert_eq!(group.node_ids, expected);

    assert!(
        wait_until(Duration::from_secs(10), || {
            let a = node_a.status();
            let b = node_b.status();
            a.peers
                .iter()
                .any(|peer| peer.node_id == b_id && peer.online)
                && b.peers
                    .iter()
                    .any(|peer| peer.node_id == a_id && peer.online)
        })
        .await,
        "same-group nodes must see each other"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(node_c.status().peers.is_empty());
    assert!(node_d.status().peers.is_empty());
    assert!(
        !node_a
            .status()
            .peers
            .iter()
            .any(|peer| peer.node_id == c_id || peer.node_id == d_id)
    );

    // A grouped peer may request a relay ticket; an ungrouped node may not
    // allocate a relay session with a grouped node.
    let client_a = raw_signaling_client(&env, &dir_a).await;
    let same_group_request = RelayAllocateRequest {
        network_id: env.config.network.network_id.clone(),
        node_id: a_id.clone(),
        peer_node_id: b_id.clone(),
        reason: Some("mesh-test".to_owned()),
        preferred_relay_url: None,
    };
    let allowed = client_a
        .call(
            requests::RELAY_ALLOCATE,
            serde_json::to_value(&same_group_request).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(allowed["relay_session_id"].is_string());

    let client_c = raw_signaling_client(&env, &dir_c).await;
    let cross_group_request = RelayAllocateRequest {
        network_id: env.config.network.network_id.clone(),
        node_id: c_id.clone(),
        peer_node_id: a_id.clone(),
        reason: Some("mesh-test".to_owned()),
        preferred_relay_url: None,
    };
    let denied = client_c
        .call(
            requests::RELAY_ALLOCATE,
            serde_json::to_value(&cross_group_request).unwrap(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::NotFound);

    // Multi-select update: A, B, and C share one small mesh; D remains
    // ungrouped and must neither see nor be seen by the group.
    let updated = AdminClient::update_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        &group.id,
        None,
        Some(&[a_id.clone(), b_id.clone(), c_id.clone()]),
        Some(false),
        Some(group.revision),
    )
    .await
    .unwrap();
    assert_eq!(updated.node_ids.len(), 3);
    assert!(
        wait_until(Duration::from_secs(10), || {
            let a = node_a.status();
            let b = node_b.status();
            let c = node_c.status();
            a.peers.iter().any(|peer| peer.node_id == c_id)
                && b.peers.iter().any(|peer| peer.node_id == c_id)
                && c.peers.iter().any(|peer| peer.node_id == a_id)
                && c.peers.iter().any(|peer| peer.node_id == b_id)
        })
        .await,
        "multi-select group members must see every other member"
    );
    assert!(node_d.status().peers.is_empty());
    assert!(
        !node_a
            .status()
            .peers
            .iter()
            .any(|peer| peer.node_id == d_id)
    );

    // Explicit admin full-mesh group restores legacy visibility for every
    // node, including nodes that were not explicitly listed.
    let full = AdminClient::create_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        "legacy-full-mesh",
        &[],
        true,
    )
    .await
    .unwrap();
    assert!(full.all_nodes);
    assert!(
        wait_until(Duration::from_secs(10), || {
            let d = node_d.status();
            let a = node_a.status();
            d.peers
                .iter()
                .any(|peer| peer.node_id == a_id && peer.online)
                && a.peers
                    .iter()
                    .any(|peer| peer.node_id == d_id && peer.online)
        })
        .await,
        "explicit all-nodes group must include previously ungrouped nodes"
    );

    let deleted = AdminClient::delete_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        &full.id,
        None,
    )
    .await
    .unwrap();
    assert!(deleted.deleted);
    assert!(
        wait_until(Duration::from_secs(10), || {
            let d = node_d.status();
            let a = node_a.status();
            d.peers.is_empty() && !a.peers.iter().any(|peer| peer.node_id == d_id)
        })
        .await,
        "deleting full-mesh must remove non-group peers from live status: a={:?} d={:?}",
        node_a.status().peers,
        node_d.status().peers
    );

    AdminClient::delete_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        &updated.id,
        None,
    )
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || {
            node_a.status().peers.is_empty()
                && node_b.status().peers.is_empty()
                && node_c.status().peers.is_empty()
        })
        .await,
        "deleting the small mesh must disconnect its members"
    );

    node_a.shutdown().await;
    node_b.shutdown().await;
    node_c.shutdown().await;
    node_d.shutdown().await;
    env.server.shutdown().await;
}
