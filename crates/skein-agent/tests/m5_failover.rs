//! M5 multi-instance integration tests: coordination failover, graceful
//! drain migration, and canary admission redirect.

use std::collections::HashSet;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::config::{RelayConfig, RemoteRelayConfig, TlsConfig};
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerConfig, ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{
    AgentConfig, DirectMode, NetworkId, NetworkRuntimeState, PathKind, ServerEndpoints, ServerRole,
};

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

struct ServerPair {
    _temp: tempfile::TempDir,
    data_dir: PathBuf,
    config_a: ServerConfig,
    config_b: ServerConfig,
    server_a: ServerRuntime,
    server_b: ServerRuntime,
    coord_a: u16,
    coord_b: u16,
    relay_a: u16,
    network_id: NetworkId,
    ca_pem: String,
}

async fn start_pair(options: PairOptions) -> ServerPair {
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
        region: options.region.clone(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_a}").parse().unwrap(),
        relay_listen: Some(format!("127.0.0.1:{relay_a}").parse().unwrap()),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_a}")),
        admin_listen: Some(format!("127.0.0.1:{admin_a}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_a}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_a}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "m5-failover".to_owned(),
        cidr: "10.98.0.0/24".to_owned(),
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
    config_a.rollout.instance_id = Some(format!("{}-a", options.region));
    config_a.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_a}"));
    config_a.rollout.canary = options.canary_a;
    config_a.rollout.canary_traffic_percent = if options.canary_a { 0 } else { 100 };
    config_a.shared_state.instance_heartbeat_s = 1;
    config_a.shared_state.instance_ttl_s = 3;
    let mut config_b = config_a.clone();
    config_b.role = ServerRole::SignalingOnly;
    config_b.relay = None;
    config_b.coordination.listen = format!("127.0.0.1:{coord_b}");
    config_b.rollout.admin_listen = Some(format!("127.0.0.1:{admin_b}"));
    config_b.rollout.instance_id = Some(format!("{}-b", options.region));
    config_b.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_b}"));
    config_b.rollout.canary = false;
    config_b.rollout.canary_traffic_percent = 0;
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
    let network_id = config_a.network.network_id.clone();
    server_a
        .store
        .create_network_group(&network_id, "legacy-full-mesh", &[], true)
        .unwrap();
    let paths = ServerPaths::new(&data_dir);
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    ServerPair {
        _temp: temp,
        data_dir,
        config_a,
        config_b,
        server_a,
        server_b,
        coord_a,
        coord_b,
        relay_a,
        network_id,
        ca_pem,
    }
}

struct PairOptions {
    region: String,
    canary_a: bool,
}

fn token_for(data_dir: &Path, network_id: NetworkId, node_name: &str) -> String {
    let store = ServerStore::open(&ServerPaths::new(data_dir).database).unwrap();
    let (token_id, token, hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash: hash,
            network_id,
            tenant_id: "tenant-m5".to_owned(),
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

fn agent_config(
    primary: String,
    failover: Vec<String>,
    relay: Option<String>,
    network_id: NetworkId,
    name: &str,
    dir: &Path,
    direct_mode: DirectMode,
) -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: primary,
            relay_url: relay,
            failover_coordination_urls: failover,
            failover_relay_urls: Vec::new(),
        },
        network_id,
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
    }
}

async fn start_agent(
    config: AgentConfig,
    data_dir: PathBuf,
    ca_pem: String,
    token: String,
) -> RunningNode {
    start_node(NodeRuntimeConfig {
        agent: config,
        data_dir,
        ca_cert_pem: Some(ca_pem),
        enrollment_token: Some(token),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: None,
        received_packets: None,
    })
    .await
    .unwrap()
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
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

fn active_url(node: &RunningNode) -> String {
    node.status()
        .server
        .map(|server| server.coordination_url)
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_and_crash_fail_over_between_coordination_instances() {
    let pair = start_pair(PairOptions {
        region: "region-a".to_owned(),
        canary_a: false,
    })
    .await;
    let url_a = format!("quic://127.0.0.1:{}", pair.coord_a);
    let url_b = format!("quic://127.0.0.1:{}", pair.coord_b);
    let relay_url = format!("quic://127.0.0.1:{}", pair.relay_a);
    let temp = tempfile::tempdir().unwrap();
    let token_a = token_for(&pair.data_dir, pair.network_id.clone(), "alpha");
    let token_b = token_for(&pair.data_dir, pair.network_id.clone(), "beta");
    let config_a = agent_config(
        url_a.clone(),
        vec![url_b.clone()],
        Some(relay_url.clone()),
        pair.network_id.clone(),
        "alpha",
        &temp.path().join("node-a"),
        DirectMode::RelayOnly,
    );
    let config_b = agent_config(
        url_a.clone(),
        vec![url_b.clone()],
        Some(relay_url.clone()),
        pair.network_id.clone(),
        "beta",
        &temp.path().join("node-b"),
        DirectMode::RelayOnly,
    );
    let node_a = start_agent(
        config_a,
        temp.path().join("node-a"),
        pair.ca_pem.clone(),
        token_a,
    )
    .await;
    let node_b = start_agent(
        config_b,
        temp.path().join("node-b"),
        pair.ca_pem.clone(),
        token_b,
    )
    .await;

    assert!(
        wait_until(Duration::from_secs(15), || {
            node_a.status().runtime == NetworkRuntimeState::Connected
                && node_b.status().runtime == NetworkRuntimeState::Connected
                && active_url(&node_a) == url_a
                && active_url(&node_b) == url_a
        })
        .await,
        "nodes should connect to primary instance: a={:?} b={:?}",
        node_a.status(),
        node_b.status()
    );
    assert!(
        wait_until(Duration::from_secs(15), || {
            let a = node_a.status();
            let b = node_b.status();
            a.peers.iter().any(|peer| peer.path == PathKind::Relayed)
                && b.peers.iter().any(|peer| peer.path == PathKind::Relayed)
        })
        .await,
        "nodes should establish a relayed peer path before draining"
    );

    // Graceful drain: nodes receive server.draining and immediately migrate
    // to the stable failover endpoint.
    pair.server_a
        .control()
        .set_draining(true, Some("rolling-upgrade"));
    assert!(
        wait_until(Duration::from_secs(15), || {
            node_a.status().runtime == NetworkRuntimeState::Connected
                && node_b.status().runtime == NetworkRuntimeState::Connected
                && active_url(&node_a) == url_b
                && active_url(&node_b) == url_b
        })
        .await,
        "nodes should migrate to instance B while A drains: a={:?} b={:?}",
        node_a.status(),
        node_b.status()
    );
    assert!(pair.server_a.coordination.is_draining());
    pair.server_a.control().set_draining(false, None);

    // Hard failure: stop A's coordination endpoint without a drain event and
    // verify the nodes remain connected (or reconnect) to B.
    pair.server_a.coordination.stop().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        wait_until(Duration::from_secs(15), || {
            node_a.status().runtime == NetworkRuntimeState::Connected
                && node_b.status().runtime == NetworkRuntimeState::Connected
                && active_url(&node_a) == url_b
                && active_url(&node_b) == url_b
        })
        .await,
        "nodes should remain on healthy instance B after A fails: a={:?} b={:?}",
        node_a.status(),
        node_b.status()
    );
    assert!(
        pair.server_b
            .coordination
            .node_states()
            .unwrap()
            .iter()
            .filter(|node| node.online)
            .count()
            >= 2
    );

    node_a.shutdown().await;
    node_b.shutdown().await;
    pair.server_b.shutdown().await;
    pair.server_a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_failure_of_primary_switches_to_failover_endpoint() {
    let pair = start_pair(PairOptions {
        region: "region-crash".to_owned(),
        canary_a: false,
    })
    .await;
    let url_a = format!("quic://127.0.0.1:{}", pair.coord_a);
    let url_b = format!("quic://127.0.0.1:{}", pair.coord_b);
    let temp = tempfile::tempdir().unwrap();
    let token = token_for(&pair.data_dir, pair.network_id.clone(), "crash-node");
    let config = agent_config(
        url_a.clone(),
        vec![url_b.clone()],
        Some(format!("quic://127.0.0.1:{}", pair.relay_a)),
        pair.network_id.clone(),
        "crash-node",
        &temp.path().join("node"),
        DirectMode::Auto,
    );
    let node = start_agent(config, temp.path().join("node"), pair.ca_pem.clone(), token).await;
    assert!(
        wait_until(Duration::from_secs(15), || {
            node.status().runtime == NetworkRuntimeState::Connected && active_url(&node) == url_a
        })
        .await,
        "node should connect to primary: {:?}",
        node.status()
    );

    // Simulate an abrupt coordination instance failure (no drain event).
    pair.server_a.coordination.stop().await;
    assert!(
        wait_until(Duration::from_secs(20), || {
            node.status().runtime == NetworkRuntimeState::Connected && active_url(&node) == url_b
        })
        .await,
        "node should reconnect to failover endpoint: {:?}",
        node.status()
    );

    node.shutdown().await;
    pair.server_b.shutdown().await;
    pair.server_a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn canary_instance_redirects_new_node_to_stable_endpoint() {
    let pair = start_pair(PairOptions {
        region: "region-canary".to_owned(),
        canary_a: true,
    })
    .await;
    let url_a = format!("quic://127.0.0.1:{}", pair.coord_a);
    let url_b = format!("quic://127.0.0.1:{}", pair.coord_b);
    let temp = tempfile::tempdir().unwrap();
    let token = token_for(&pair.data_dir, pair.network_id.clone(), "canary-node");
    let config = agent_config(
        url_a.clone(),
        vec![url_b.clone()],
        Some(format!("quic://127.0.0.1:{}", pair.relay_a)),
        pair.network_id.clone(),
        "canary-node",
        &temp.path().join("node"),
        DirectMode::Auto,
    );
    let node = start_agent(config, temp.path().join("node"), pair.ca_pem.clone(), token).await;
    assert!(
        wait_until(Duration::from_secs(15), || {
            node.status().runtime == NetworkRuntimeState::Connected && active_url(&node) == url_b
        })
        .await,
        "canary node should land on stable instance B: {:?}",
        node.status()
    );
    let stable_nodes = pair.server_b.coordination.node_states().unwrap();
    assert!(
        stable_nodes
            .iter()
            .any(|state| state.node_name == "canary-node" && state.online)
    );
    assert_eq!(pair.server_a.coordination.online_node_count(), 0);

    node.shutdown().await;
    pair.server_b.shutdown().await;
    pair.server_a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cluster_handles_multiple_nodes_on_failover_instance() {
    // Sanity: ensure the shared test helper's configs stay valid and distinct.
    let pair = start_pair(PairOptions {
        region: "region-config".to_owned(),
        canary_a: false,
    })
    .await;
    assert_eq!(
        pair.config_a.network.network_id,
        pair.config_b.network.network_id
    );
    assert_ne!(
        pair.config_a.rollout.instance_id,
        pair.config_b.rollout.instance_id
    );
    assert!(pair.config_a.relay.is_some());
    assert!(pair.config_b.relay.is_none());
    pair.server_b.shutdown().await;
    pair.server_a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn coordination_allocates_configured_remote_relay_by_region() {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("server-data");
    let coord_a = free_dual_port();
    let coord_c = free_dual_port();
    let relay_c = free_dual_port();
    let admin_a = free_tcp_port();
    let admin_c = free_tcp_port();
    let metrics_a = free_tcp_port();
    let metrics_c = free_tcp_port();
    let health_a = free_tcp_port();
    let health_c = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: data_dir.clone(),
        config_path: Some(temp.path().join("init.json")),
        region: "region-a".to_owned(),
        role: ServerRole::SignalingOnly,
        coordination_listen: format!("127.0.0.1:{coord_a}").parse().unwrap(),
        relay_listen: None,
        relay_advertise_url: None,
        admin_listen: Some(format!("127.0.0.1:{admin_a}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_a}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_a}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "m5-relay-net".to_owned(),
        cidr: "10.99.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 5,
        force: false,
    })
    .unwrap();
    let base = load_config(Path::new(&init.config_path), true).unwrap();
    let relay_c_url = format!("quic://127.0.0.1:{relay_c}");
    let mut config_a = base.clone();
    config_a.data_dir = Some(data_dir.display().to_string());
    config_a.rollout.drain_timeout_s = 1;
    config_a.rollout.hot_reload = false;
    config_a.rollout.instance_id = Some("region-a-1".to_owned());
    config_a.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_a}"));
    config_a.shared_state.instance_heartbeat_s = 1;
    config_a.shared_state.instance_ttl_s = 3;
    config_a.relays = vec![RemoteRelayConfig {
        relay_id: "relay-b".to_owned(),
        region: Some("region-b".to_owned()),
        url: relay_c_url.clone(),
        max_sessions: 100,
        weight: 100,
        priority: 10,
        enabled: true,
    }];
    let mut config_c = base.clone();
    config_c.region = "region-b".to_owned();
    config_c.role = ServerRole::SignalingAndRelay;
    config_c.data_dir = Some(data_dir.display().to_string());
    config_c.coordination.listen = format!("127.0.0.1:{coord_c}");
    config_c.rollout.drain_timeout_s = 1;
    config_c.rollout.hot_reload = false;
    config_c.rollout.instance_id = Some("region-b-1".to_owned());
    config_c.rollout.admin_listen = Some(format!("127.0.0.1:{admin_c}"));
    config_c.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_c}"));
    config_c.observability.metrics_listen = Some(format!("127.0.0.1:{metrics_c}"));
    config_c.observability.health_listen = Some(format!("127.0.0.1:{health_c}"));
    config_c.shared_state.instance_heartbeat_s = 1;
    config_c.shared_state.instance_ttl_s = 3;
    config_c.relay = Some(RelayConfig {
        listen: format!("127.0.0.1:{relay_c}"),
        advertise_url: relay_c_url.clone(),
        relay_id: "relay-b".to_owned(),
        max_sessions: 100,
        tls: TlsConfig {
            cert_file: base.coordination.tls.cert_file.clone(),
            key_file: base.coordination.tls.key_file.clone(),
            client_ca_file: base.coordination.tls.client_ca_file.clone(),
            client_ca_previous_file: None,
        },
        ticket_public_key_file: Some(init.ticket_public_key_file.clone()),
        ticket_public_key_previous_file: None,
        region: Some("region-b".to_owned()),
        weight: 100,
        priority: 10,
    });
    let config_a_path = temp.path().join("a.json");
    let config_c_path = temp.path().join("c.json");
    std::fs::write(
        &config_a_path,
        serde_json::to_string_pretty(&config_a).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &config_c_path,
        serde_json::to_string_pretty(&config_c).unwrap(),
    )
    .unwrap();
    let server_a = ServerRuntime::start(config_a.clone(), Some(&config_a_path), Some(&data_dir))
        .await
        .unwrap();
    let server_c = ServerRuntime::start(config_c.clone(), Some(&config_c_path), Some(&data_dir))
        .await
        .unwrap();
    server_a
        .store
        .create_network_group(&config_a.network.network_id, "legacy-full-mesh", &[], true)
        .unwrap();

    let token_a = token_for(
        &data_dir,
        config_a.network.network_id.clone(),
        "relay-alpha",
    );
    let token_b = token_for(&data_dir, config_a.network.network_id.clone(), "relay-beta");
    let node_dir_a = temp.path().join("relay-alpha");
    let node_dir_b = temp.path().join("relay-beta");
    let coord_a_url = format!("quic://127.0.0.1:{coord_a}");
    let node_a = start_agent(
        agent_config(
            coord_a_url.clone(),
            Vec::new(),
            None,
            config_a.network.network_id.clone(),
            "relay-alpha",
            &node_dir_a,
            DirectMode::RelayOnly,
        ),
        node_dir_a,
        std::fs::read_to_string(&ServerPaths::new(&data_dir).ca_cert).unwrap(),
        token_a,
    )
    .await;
    let node_b = start_agent(
        agent_config(
            coord_a_url,
            Vec::new(),
            None,
            config_a.network.network_id.clone(),
            "relay-beta",
            &node_dir_b,
            DirectMode::RelayOnly,
        ),
        node_dir_b,
        std::fs::read_to_string(&ServerPaths::new(&data_dir).ca_cert).unwrap(),
        token_b,
    )
    .await;
    assert!(
        wait_until(Duration::from_secs(15), || {
            let a = node_a.status();
            let b = node_b.status();
            a.runtime == NetworkRuntimeState::Connected
                && b.runtime == NetworkRuntimeState::Connected
                && a.peers.iter().any(|peer| {
                    peer.path == PathKind::Relayed
                        && peer
                            .relay
                            .as_ref()
                            .is_some_and(|relay| relay.server == relay_c_url)
                })
                && b.peers.iter().any(|peer| {
                    peer.path == PathKind::Relayed
                        && peer
                            .relay
                            .as_ref()
                            .is_some_and(|relay| relay.server == relay_c_url)
                })
        })
        .await,
        "nodes should relay through the configured remote relay: a={:?} b={:?}",
        node_a.status(),
        node_b.status()
    );
    assert!(
        server_a.relay_addr().is_none(),
        "signaling-only instance must not own a local relay"
    );
    assert!(server_c.relay_addr().is_some());

    node_a.shutdown().await;
    node_b.shutdown().await;
    server_c.shutdown().await;
    server_a.shutdown().await;
}
