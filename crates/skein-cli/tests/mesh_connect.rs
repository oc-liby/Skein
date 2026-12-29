//! CLI + daemon integration tests for server node directory, multi-select
//! small-mesh connections, admin group management, and secret hygiene.

mod support;

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use skein_agent::{NodeRuntimeConfig, RunningNode, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{AgentConfig, DirectMode, NetworkId, NodeId, ServerEndpoints, ServerRole};
use support::{assert_secret_absent_in_tree, run_cli, start_daemon};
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

fn token_for(store: &ServerStore, network_id: &NetworkId, name: &str) -> String {
    let (token_id, token, hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash: hash,
            network_id: network_id.clone(),
            tenant_id: "tenant-cli-mesh".to_owned(),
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

async fn start_remote_node(
    store: &ServerStore,
    network_id: &NetworkId,
    coord_url: &str,
    relay_url: &str,
    ca_pem: &str,
    name: &str,
    data_dir: &Path,
) -> RunningNode {
    let token = token_for(store, network_id, name);
    let config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: coord_url.to_owned(),
            relay_url: Some(relay_url.to_owned()),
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
    };
    let node = start_node(NodeRuntimeConfig {
        agent: config,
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

fn local_node_id(node: &RunningNode) -> NodeId {
    node.status().local_node.unwrap().node_id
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
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_cli_status<F: Fn(&Value) -> bool>(
    daemon_dir: &TempDir,
    timeout: Duration,
    predicate: F,
) -> Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let result = run_cli(daemon_dir, &["--json", "network", "status"], None).await;
        let status = result.result().clone();
        if predicate(&status) {
            return status;
        }
        if tokio::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_node_directory_multi_select_mesh_and_secret_hygiene() {
    let root = TempDir::new().unwrap();
    let server_dir = root.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "cli-mesh-test".to_owned(),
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
        network_name: "cli-mesh-net".to_owned(),
        cidr: "10.88.0.0/24".to_owned(),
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
    let paths = ServerPaths::new(&server_dir);
    let network_id = server_config.network.network_id.clone();
    let coord_url = format!("quic://127.0.0.1:{coord_port}");
    let relay_url = format!("quic://127.0.0.1:{relay_port}");
    let admin_url = format!("https://127.0.0.1:{admin_port}");
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let admin_cert = paths.admin_cert.display().to_string();
    let admin_key = paths.admin_key.display().to_string();
    let admin_ca = paths.admin_ca_cert.display().to_string();
    let ca_file = paths.ca_cert.display().to_string();
    let admin_key_text = std::fs::read_to_string(&paths.admin_key).unwrap();
    let admin_key_line = admin_key_text
        .lines()
        .find(|line| !line.starts_with("-----"))
        .unwrap();

    let nodes_temp = TempDir::new().unwrap();
    let node_beta = start_remote_node(
        &server.store,
        &network_id,
        &coord_url,
        &relay_url,
        &ca_pem,
        "beta",
        &nodes_temp.path().join("beta"),
    )
    .await;
    let node_gamma = start_remote_node(
        &server.store,
        &network_id,
        &coord_url,
        &relay_url,
        &ca_pem,
        "gamma",
        &nodes_temp.path().join("gamma"),
    )
    .await;
    let node_delta = start_remote_node(
        &server.store,
        &network_id,
        &coord_url,
        &relay_url,
        &ca_pem,
        "delta",
        &nodes_temp.path().join("delta"),
    )
    .await;
    let beta_id = local_node_id(&node_beta);
    let gamma_id = local_node_id(&node_gamma);
    let delta_id = local_node_id(&node_delta);

    let daemon_dir = TempDir::new().unwrap();
    let daemon = start_daemon(&daemon_dir, None).await;

    // Server node directory is fetched through admin mTLS and exposes only
    // node id/name/online/VIP, never admin key material.
    let nodes_result = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "nodes",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
        ],
        None,
    )
    .await;
    let nodes = nodes_result.result().clone();
    assert_eq!(nodes["items"].as_array().unwrap().len(), 3);
    assert!(
        nodes["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["online"] == true
                && node["virtual_ip"].as_str().is_some()
                && node["node_name"].is_string())
    );
    for node in nodes["items"].as_array().unwrap() {
        for key in node.as_object().unwrap().keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "node_id" | "node_name" | "online" | "virtual_ip"
                ),
                "node directory leaked unexpected field `{key}`"
            );
        }
    }
    assert!(!nodes_result.stdout.contains(admin_key_line));
    assert!(!nodes_result.stderr.contains(admin_key_line));

    // Admin group CLI CRUD works through the daemon's local RPC + admin mTLS.
    let create_group = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "create",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
            "--name",
            "admin-managed",
            "--node-id",
            beta_id.as_ref(),
        ],
        None,
    )
    .await;
    let created = create_group.result().clone();
    assert_eq!(created["name"], "admin-managed");
    assert_eq!(created["node_ids"], json!([beta_id.to_string()]));
    let created_id = created["id"].as_str().unwrap().to_owned();
    let list_groups = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "list",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
        ],
        None,
    )
    .await;
    assert!(
        list_groups.result()["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["id"] == created_id && group["name"] == "admin-managed")
    );
    let update_group = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "update",
            &created_id,
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
            "--node-id",
            beta_id.as_ref(),
            "--node-id",
            gamma_id.as_ref(),
            "--explicit-nodes",
            "--revision",
            "1",
        ],
        None,
    )
    .await;
    let updated_group = update_group.result().clone();
    assert_eq!(updated_group["revision"], 2);
    assert_eq!(updated_group["node_ids"].as_array().unwrap().len(), 2);
    assert_eq!(updated_group["all_nodes"], false);
    let delete_group = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "delete",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
            &created_id,
            "--revision",
            "2",
        ],
        None,
    )
    .await;
    assert_eq!(delete_group.result()["deleted"], true);

    let token = token_for(&server.store, &network_id, "daemon-alpha");

    // Dry-run must not enroll, consume the token, or create TUN/network state.
    let dry_run = run_cli(
        &daemon_dir,
        &[
            "--json",
            "--dry-run",
            "network",
            "connect",
            "--network-id",
            network_id.as_ref(),
            "--node-name",
            "daemon-alpha",
            "--coordination-url",
            &coord_url,
            "--relay-url",
            &relay_url,
            "--ca-file",
            &ca_file,
            "--no-tun",
            "--token-stdin",
            "--node-id",
            beta_id.as_ref(),
            "--node-id",
            gamma_id.as_ref(),
            "--group",
            "cli-mesh",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
        ],
        Some(token.as_str()),
    )
    .await;
    let preview = dry_run.result().clone();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["requires_mesh_group"], true);
    assert_eq!(preview["selected_node_ids"].as_array().unwrap().len(), 2);
    let dry_status = run_cli(&daemon_dir, &["--json", "network", "status"], None).await;
    assert_eq!(dry_status.result()["runtime"], "disconnected");
    assert!(!daemon_dir.path().join("network/enrolled.json").exists());

    // Multi-select connect: user confirmation enrolls the daemon node,
    // creates a group containing self + beta + gamma, and excludes delta.
    let connect = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "connect",
            "--network-id",
            network_id.as_ref(),
            "--node-name",
            "daemon-alpha",
            "--coordination-url",
            &coord_url,
            "--relay-url",
            &relay_url,
            "--ca-file",
            &ca_file,
            "--no-tun",
            "--token-stdin",
            "--node-id",
            beta_id.as_ref(),
            "--node-id",
            gamma_id.as_ref(),
            "--group",
            "cli-mesh",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--wait-timeout-ms",
            "30000",
        ],
        Some(token.as_str()),
    )
    .await;
    let operation = connect.result().clone();
    assert_eq!(operation["status"], "succeeded");
    let connected = &operation["result"];
    assert_eq!(connected["runtime"], "connected");
    let daemon_node_id = connected["local_node"]["node_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(connected["mesh_group"]["name"], "cli-mesh");
    assert_eq!(
        connected["mesh_group"]["node_ids"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    let status = wait_cli_status(&daemon_dir, Duration::from_secs(15), |status| {
        let peers = status["peers"].as_array().cloned().unwrap_or_default();
        peers
            .iter()
            .any(|peer| peer["node_id"] == beta_id.to_string())
            && peers
                .iter()
                .any(|peer| peer["node_id"] == gamma_id.to_string())
            && peers.iter().all(|peer| {
                peer["node_id"] != delta_id.to_string()
                    && peer["path"].as_str().is_some_and(|path| path == "direct")
            })
    })
    .await;
    assert_eq!(
        status["mesh_group"]["name"], "cli-mesh",
        "status did not converge: {status:#}"
    );
    assert_eq!(status["virtual_interface"]["present"], false);
    assert_eq!(status["summary"]["direct_peers"], 2);
    assert_eq!(status["summary"]["online_nodes"], 3);
    assert!(
        node_delta.status().peers.is_empty(),
        "unselected node must not join the small mesh"
    );
    assert!(
        wait_until(Duration::from_secs(10), || {
            let beta = node_beta.status();
            let gamma = node_gamma.status();
            beta.peers
                .iter()
                .any(|peer| peer.node_id.to_string() == daemon_node_id && peer.online)
                && gamma
                    .peers
                    .iter()
                    .any(|peer| peer.node_id.to_string() == daemon_node_id && peer.online)
                && !beta.peers.iter().any(|peer| peer.node_id == delta_id)
        })
        .await,
        "selected nodes must see the daemon node and not unselected nodes"
    );

    // Admin explicit full-mesh makes the unselected node visible; deleting it
    // removes that visibility again.
    let full = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "create",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
            "--name",
            "cli-all",
            "--all-nodes",
        ],
        None,
    )
    .await;
    let full_group_id = full.result()["id"].as_str().unwrap().to_owned();
    let with_full = wait_cli_status(&daemon_dir, Duration::from_secs(10), |status| {
        status["peers"].as_array().is_some_and(|peers| {
            peers
                .iter()
                .any(|peer| peer["node_id"] == delta_id.to_string())
        })
    })
    .await;
    assert!(
        with_full["peers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["node_id"] == delta_id.to_string()),
        "explicit full-mesh should include delta: {with_full:#}"
    );
    let _ = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "group",
            "delete",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &admin_cert,
            "--admin-key-file",
            &admin_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
            &full_group_id,
        ],
        None,
    )
    .await;
    let after_full_delete = wait_cli_status(&daemon_dir, Duration::from_secs(10), |status| {
        status["peers"].as_array().is_some_and(|peers| {
            peers
                .iter()
                .all(|peer| peer["node_id"] != delta_id.to_string())
        })
    })
    .await;
    assert!(
        after_full_delete["peers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|peer| peer["node_id"] != delta_id.to_string()),
        "deleting full-mesh should drop delta from status: {after_full_delete:#}"
    );

    // A non-admin node certificate must be rejected by the server admin plane.
    let beta_node_cert = nodes_temp
        .path()
        .join("beta/node.crt")
        .display()
        .to_string();
    let beta_node_key = nodes_temp
        .path()
        .join("beta/node.key")
        .display()
        .to_string();
    let rejected = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "nodes",
            "--server-url",
            &admin_url,
            "--admin-cert-file",
            &beta_node_cert,
            "--admin-key-file",
            &beta_node_key,
            "--admin-ca-file",
            &admin_ca,
            "--network-id",
            network_id.as_ref(),
        ],
        None,
    )
    .await;
    assert_ne!(rejected.code, Some(0));

    // Secret hygiene: admin key and enrollment token must never leak into
    // daemon storage, audit, events, status, or CLI output.
    let audit = run_cli(
        &daemon_dir,
        &["--json", "audit", "list", "--limit", "200"],
        None,
    )
    .await;
    let audit_text = audit.stdout;
    assert!(audit_text.contains("network.connect"));
    assert!(audit_text.contains("network.group.create"));
    assert!(!audit_text.contains(&token));
    assert!(!audit_text.contains(admin_key_line));
    assert!(!audit_text.contains("admin_key_file"));
    assert!(!status.to_string().contains(&token));
    assert!(!status.to_string().contains(admin_key_line));
    assert_secret_absent_in_tree(daemon_dir.path(), token.as_bytes());
    assert_secret_absent_in_tree(daemon_dir.path(), admin_key_line.as_bytes());
    let daemon_node_key =
        std::fs::read_to_string(daemon_dir.path().join("network/node.key")).unwrap();
    let daemon_key_line = daemon_node_key
        .lines()
        .find(|line| !line.starts_with("-----"))
        .unwrap();
    for db_path in [
        daemon_dir.path().join("skein.db"),
        daemon_dir.path().join("skein.db-wal"),
    ] {
        if let Ok(bytes) = std::fs::read(&db_path) {
            assert!(
                !bytes
                    .windows(daemon_key_line.len())
                    .any(|window| window == daemon_key_line.as_bytes()),
                "daemon node private key leaked into {}",
                db_path.display()
            );
        }
    }

    let disconnect = run_cli(&daemon_dir, &["--json", "network", "disconnect"], None).await;
    assert_eq!(disconnect.result()["runtime"], "disconnected");

    node_beta.shutdown().await;
    node_gamma.shutdown().await;
    node_delta.shutdown().await;
    daemon.shutdown().await.unwrap();
    server.shutdown().await;
}
