//! End-to-end mesh grouping tests: default isolation, multi-select groups,
//! explicit admin full-mesh, relay visibility, and admin mTLS authorization.

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::signaling::SignalingClient;
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::{
    HeartbeatRequest, HeartbeatResponse, RelayAllocateRequest, requests,
};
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

struct MultiInstanceEnv {
    _temp: TempDir,
    server_a: ServerRuntime,
    server_b: ServerRuntime,
    network_id: NetworkId,
    coord_b_url: String,
    relay_a_url: String,
    admin_a_url: String,
    ca_pem: String,
    admin_cert: String,
    admin_key: String,
    admin_ca: String,
}

async fn start_multi_instance_env() -> MultiInstanceEnv {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("server");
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
        config_path: Some(temp.path().join("init.json")),
        region: "mesh-multi".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_a}")
            .parse::<SocketAddr>()
            .unwrap(),
        relay_listen: Some(
            format!("127.0.0.1:{relay_a}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_a}")),
        admin_listen: Some(
            format!("127.0.0.1:{admin_a}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        metrics_listen: Some(
            format!("127.0.0.1:{metrics_a}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        health_listen: Some(
            format!("127.0.0.1:{health_a}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "mesh-multi-net".to_owned(),
        cidr: "10.88.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut config_a = load_config(Path::new(&init.config_path), true).unwrap();
    config_a.data_dir = Some(data_dir.display().to_string());
    config_a.rollout.drain_timeout_s = 1;
    config_a.rollout.hot_reload = false;
    config_a.rollout.instance_id = Some("mesh-a".to_owned());
    config_a.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_a}"));
    config_a.shared_state.instance_heartbeat_s = 1;
    config_a.shared_state.instance_ttl_s = 3;
    let mut config_b = config_a.clone();
    config_b.role = ServerRole::SignalingOnly;
    config_b.relay = None;
    config_b.coordination.listen = format!("127.0.0.1:{coord_b}");
    config_b.rollout.admin_listen = Some(format!("127.0.0.1:{admin_b}"));
    config_b.rollout.instance_id = Some("mesh-b".to_owned());
    config_b.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_b}"));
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
    let server_b = ServerRuntime::start(config_b, Some(&config_b_path), Some(&data_dir))
        .await
        .unwrap();
    let paths = ServerPaths::new(&data_dir);
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    MultiInstanceEnv {
        _temp: temp,
        server_a,
        server_b,
        network_id: config_a.network.network_id.clone(),
        coord_b_url: format!("quic://127.0.0.1:{coord_b}"),
        relay_a_url: format!("quic://127.0.0.1:{relay_a}"),
        admin_a_url: format!("https://127.0.0.1:{admin_a}"),
        ca_pem,
        admin_cert: paths.admin_cert.display().to_string(),
        admin_key: paths.admin_key.display().to_string(),
        admin_ca: paths.admin_ca_cert.display().to_string(),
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

fn agent_config_for(
    network_id: &NetworkId,
    coord_url: &str,
    relay_url: Option<&str>,
    name: &str,
    data_dir: &Path,
) -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: coord_url.to_owned(),
            relay_url: relay_url.map(str::to_owned),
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

async fn start_agent(env: &TestEnv, name: &str, data_dir: &Path) -> RunningNode {
    start_agent_on(
        &env.server.store,
        &env.config.network.network_id,
        &env.coord_url,
        Some(&env.relay_url),
        &env.ca_pem,
        name,
        data_dir,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_agent_on(
    store: &ServerStore,
    network_id: &NetworkId,
    coord_url: &str,
    relay_url: Option<&str>,
    ca_pem: &str,
    name: &str,
    data_dir: &Path,
) -> RunningNode {
    let token = token_for(store, network_id, name);
    let node = start_node(NodeRuntimeConfig {
        agent: agent_config_for(network_id, coord_url, relay_url, name, data_dir),
        data_dir: data_dir.to_path_buf(),
        ca_cert_pem: Some(ca_pem.to_owned()),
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

fn local_vip(node: &RunningNode) -> Ipv4Addr {
    node.status()
        .local_node
        .unwrap()
        .virtual_ip
        .unwrap()
        .parse()
        .unwrap()
}

async fn heartbeat_state_seq(
    client: &SignalingClient,
    network_id: &NetworkId,
    node_id: &NodeId,
) -> u64 {
    let request = HeartbeatRequest {
        network_id: network_id.clone(),
        node_id: node_id.clone(),
        trust_anchor_sha256: None,
        client_cert_sha256: None,
    };
    let value = client
        .call(
            requests::HEARTBEAT,
            serde_json::to_value(&request).unwrap(),
            None,
        )
        .await
        .unwrap();
    serde_json::from_value::<HeartbeatResponse>(value)
        .unwrap()
        .state_seq
}

async fn raw_signaling_client(env: &TestEnv, data_dir: &Path) -> SignalingClient {
    raw_signaling_client_at(&env.coord_url, &env.ca_pem, data_dir).await
}

async fn raw_signaling_client_at(
    coord_url: &str,
    ca_pem: &str,
    data_dir: &Path,
) -> SignalingClient {
    let cert = std::fs::read_to_string(data_dir.join("node.crt")).unwrap();
    let key = std::fs::read_to_string(data_dir.join("node.key")).unwrap();
    let endpoint = Arc::new(quinn::Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0))).unwrap());
    SignalingClient::connect(
        endpoint,
        coord_url,
        ca_pem,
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
    let b_vip = local_vip(&node_b);
    let d_vip = local_vip(&node_d);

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
    assert!(
        node_a.inject_packet(b_vip, vec![0_u8; 20]).is_ok(),
        "an established peer route must exist before the peer is removed"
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

    // Removing B from the mesh must stop its peer task and delete the old
    // internal VIP route instead of leaving a stale route behind.
    let narrowed = AdminClient::update_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        &updated.id,
        None,
        Some(&[a_id.clone(), c_id.clone()]),
        Some(false),
        Some(updated.revision),
    )
    .await
    .unwrap();
    assert_eq!(narrowed.node_ids.len(), 2);
    assert!(
        wait_until(Duration::from_secs(10), || {
            let a = node_a.status();
            let b = node_b.status();
            let c = node_c.status();
            !a.peers.iter().any(|peer| peer.node_id == b_id)
                && b.peers.is_empty()
                && a.peers.iter().any(|peer| peer.node_id == c_id)
                && c.peers.iter().any(|peer| peer.node_id == a_id)
        })
        .await,
        "removing a member must converge peer views on every remaining node"
    );
    let removed_route = node_a.inject_packet(b_vip, vec![0_u8; 20]).unwrap_err();
    assert_eq!(
        removed_route.code,
        ErrorCode::NotFound,
        "route for removed peer {b_vip} must be deleted"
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
    let removed_full_route = node_a.inject_packet(d_vip, vec![0_u8; 20]).unwrap_err();
    assert_eq!(
        removed_full_route.code,
        ErrorCode::NotFound,
        "route for peer removed via full-mesh deletion must be deleted"
    );

    AdminClient::delete_group(
        &env.admin_url,
        &cert,
        &key,
        &ca,
        &env.config.network.network_id,
        &narrowed.id,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mesh_group_versions_converge_across_instances() {
    let env = start_multi_instance_env().await;
    let temp = TempDir::new().unwrap();
    let dir1 = temp.path().join("one");
    let dir2 = temp.path().join("two");
    let dir3 = temp.path().join("three");

    // Every node connects to instance B only. Admin group mutations happen on
    // instance A, so there is no local event broadcast to B; convergence must
    // come from the shared group version observed by B's heartbeat response.
    let node1 = start_agent_on(
        &env.server_b.store,
        &env.network_id,
        &env.coord_b_url,
        Some(&env.relay_a_url),
        &env.ca_pem,
        "one",
        &dir1,
    )
    .await;
    let node2 = start_agent_on(
        &env.server_b.store,
        &env.network_id,
        &env.coord_b_url,
        Some(&env.relay_a_url),
        &env.ca_pem,
        "two",
        &dir2,
    )
    .await;
    let node3 = start_agent_on(
        &env.server_b.store,
        &env.network_id,
        &env.coord_b_url,
        Some(&env.relay_a_url),
        &env.ca_pem,
        "three",
        &dir3,
    )
    .await;
    let id1 = local_node_id(&node1);
    let id2 = local_node_id(&node2);
    let id3 = local_node_id(&node3);
    let vip2 = local_vip(&node2);
    assert!(
        wait_until(Duration::from_secs(5), || {
            node1.status().peers.is_empty()
                && node2.status().peers.is_empty()
                && node3.status().peers.is_empty()
        })
        .await
    );

    let client = raw_signaling_client_at(&env.coord_b_url, &env.ca_pem, &dir1).await;
    let seq0 = heartbeat_state_seq(&client, &env.network_id, &id1).await;

    // Create the group through instance A's admin endpoint.
    let group = AdminClient::create_group(
        &env.admin_a_url,
        &env.admin_cert,
        &env.admin_key,
        &env.admin_ca,
        &env.network_id,
        "shared-mesh",
        &[id1.clone(), id2.clone()],
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        env.server_b
            .store
            .network_group_version(&env.network_id)
            .unwrap(),
        1
    );
    let seq1 = heartbeat_state_seq(&client, &env.network_id, &id1).await;
    assert!(
        seq1 > seq0,
        "heartbeat on instance B must observe instance A's shared group version: {seq0} -> {seq1}"
    );
    assert!(
        wait_until(Duration::from_secs(10), || {
            node1
                .status()
                .peers
                .iter()
                .any(|peer| peer.node_id == id2 && peer.online)
                && node2
                    .status()
                    .peers
                    .iter()
                    .any(|peer| peer.node_id == id1 && peer.online)
        })
        .await,
        "nodes on instance B must converge after instance A creates a group"
    );
    assert!(node3.status().peers.is_empty());
    assert!(
        node1.inject_packet(vip2, vec![0_u8; 20]).is_ok(),
        "peer route must exist after group convergence"
    );

    // Update on instance A: remove node2 and add node3.
    let updated = AdminClient::update_group(
        &env.admin_a_url,
        &env.admin_cert,
        &env.admin_key,
        &env.admin_ca,
        &env.network_id,
        &group.id,
        None,
        Some(&[id1.clone(), id3.clone()]),
        Some(false),
        Some(group.revision),
    )
    .await
    .unwrap();
    assert_eq!(updated.node_ids.len(), 2);
    assert_eq!(
        env.server_b
            .store
            .network_group_version(&env.network_id)
            .unwrap(),
        2
    );
    let seq2 = heartbeat_state_seq(&client, &env.network_id, &id1).await;
    assert!(
        seq2 > seq1,
        "heartbeat on instance B must observe the second shared group version: {seq1} -> {seq2}"
    );
    assert!(
        wait_until(Duration::from_secs(10), || {
            let n1 = node1.status();
            let n2 = node2.status();
            let n3 = node3.status();
            !n1.peers.iter().any(|peer| peer.node_id == id2)
                && n1
                    .peers
                    .iter()
                    .any(|peer| peer.node_id == id3 && peer.online)
                && n2.peers.is_empty()
                && n3
                    .peers
                    .iter()
                    .any(|peer| peer.node_id == id1 && peer.online)
        })
        .await,
        "nodes on instance B must converge after instance A removes/updates members"
    );
    let removed_route = node1.inject_packet(vip2, vec![0_u8; 20]).unwrap_err();
    assert_eq!(
        removed_route.code,
        ErrorCode::NotFound,
        "route for peer removed by another instance must be deleted"
    );

    node1.shutdown().await;
    node2.shutdown().await;
    node3.shutdown().await;
    env.server_b.shutdown().await;
    env.server_a.shutdown().await;
}
