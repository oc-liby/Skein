#![cfg(target_os = "linux")]

mod support;

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use skein_server::bootstrap::ServerPaths;
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::ServerRole;
use support::{assert_secret_absent_in_tree, run_cli, start_daemon};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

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

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_network_lifecycle_events_and_secret_hygiene() {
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
        region: "test".to_owned(),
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
        network_name: "cli-net".to_owned(),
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
    let network_id = server_config.network.network_id.to_string();

    let daemon_dir = TempDir::new().unwrap();
    let daemon = start_daemon(&daemon_dir, None).await;

    // Generate a one-time token through the server admin mTLS plane using the
    // local CLI + running daemon.
    let token_result = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "token",
            "create",
            "--admin-url",
            &format!("https://127.0.0.1:{admin_port}"),
            "--admin-cert-file",
            &paths.admin_cert.display().to_string(),
            "--admin-key-file",
            &paths.admin_key.display().to_string(),
            "--admin-ca-file",
            &paths.admin_ca_cert.display().to_string(),
            "--network-id",
            &network_id,
            "--tenant-id",
            "tenant-cli",
            "--node-name",
            "cli-node",
            "--ttl-seconds",
            "300",
        ],
        None,
    )
    .await;
    let token_json = token_result.result().clone();
    let enrollment_token = token_json["token"].as_str().unwrap().to_owned();
    assert!(enrollment_token.starts_with("skein_enroll_"));

    // Connect the daemon's embedded node without TUN using the token on stdin.
    let connect = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "connect",
            "--network-id",
            &network_id,
            "--node-name",
            "cli-node",
            "--coordination-url",
            &format!("quic://127.0.0.1:{coord_port}"),
            "--relay-url",
            &format!("quic://127.0.0.1:{relay_port}"),
            "--ca-file",
            &paths.ca_cert.display().to_string(),
            "--no-tun",
            "--token-stdin",
            "--wait-timeout-ms",
            "30000",
        ],
        Some(&enrollment_token),
    )
    .await;
    let operation = connect.result().clone();
    assert_eq!(operation["kind"], "network.connect");
    assert_eq!(operation["status"], "succeeded");
    let connected_status = &operation["result"];
    assert_eq!(connected_status["runtime"], "connected");
    assert_eq!(connected_status["server_role"], "signaling_and_relay");
    assert_eq!(connected_status["virtual_interface"]["present"], false);
    let local_node_id = connected_status["local_node"]["node_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let vip = connected_status["local_node"]["virtual_ip"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(vip.starts_with("10.88.0."));
    assert_eq!(
        connected_status["server"]["coordination_url"],
        format!("quic://127.0.0.1:{coord_port}")
    );

    // Status snapshot carries the complete real-time field set.
    let status_result = run_cli(&daemon_dir, &["--json", "network", "status"], None).await;
    let status = status_result.result().clone();
    assert_eq!(status["runtime"], "connected");
    assert_eq!(status["local_node"]["node_id"], local_node_id);
    assert_eq!(status["local_node"]["online"], true);
    assert_eq!(status["virtual_cidr"], "10.88.0.0/24");
    assert_eq!(status["mtu"], 1380);
    assert_eq!(status["interface_metric"], 5300);
    assert!(status["seq"].as_u64().unwrap() > 0);
    assert!(status.get("ticket").is_none());

    let nodes_result = run_cli(&daemon_dir, &["--json", "node", "list"], None).await;
    let nodes = nodes_result.result().clone();
    assert!(
        nodes["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["node_id"] == local_node_id
                && node["virtual_ip"] == vip
                && node["online"] == true)
    );

    let vips_result = run_cli(&daemon_dir, &["--json", "vip", "list"], None).await;
    let vips = vips_result.result().clone();
    assert!(
        vips["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["address"] == vip
                && item["node_name"] == "cli-node"
                && item["online"] == true)
    );

    // Generate an install command and ensure the token is not baked into the
    // service unit (only the one-time enrollment invocation).
    let command_token = "skein_enroll_install_command_test_token";
    let install_result = run_cli(
        &daemon_dir,
        &[
            "--json",
            "node",
            "install-command",
            "--network-id",
            &network_id,
            "--node-name",
            "install-node",
            "--coordination-url",
            &format!("quic://127.0.0.1:{coord_port}"),
            "--relay-url",
            &format!("quic://127.0.0.1:{relay_port}"),
            "--ca-file",
            &paths.ca_cert.display().to_string(),
            "--agent-binary",
            "/opt/skein/skein-agent",
            "--platform",
            "linux",
            "--token",
            command_token,
        ],
        None,
    )
    .await;
    let install = install_result.result().clone();
    assert_eq!(install["platform"], "linux");
    assert!(
        install["install_command"]
            .as_str()
            .unwrap()
            .contains("systemd/system/skein-agent.service")
    );
    assert!(
        install["service_unit"]
            .as_str()
            .unwrap()
            .contains("ExecStart=/usr/local/bin/skein-agent")
    );
    assert!(
        !install["service_unit"]
            .as_str()
            .unwrap()
            .contains(command_token)
    );
    assert!(
        install["uninstall_command"]
            .as_str()
            .unwrap()
            .contains("systemctl disable")
    );

    // Subscribe to the real network event stream, then disconnect and observe
    // the offline node state event through the CLI.
    let mut event_child = Command::new(env!("CARGO_BIN_EXE_skein"))
        .arg("--data-dir")
        .arg(daemon_dir.path())
        .args([
            "--json",
            "events",
            "--topic",
            "network.*",
            "--after-seq",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn skein events");
    let stdout = event_child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let disconnect = run_cli(&daemon_dir, &["--json", "network", "disconnect"], None).await;
    let disconnected = disconnect.result().clone();
    assert_eq!(disconnected["runtime"], "disconnected");
    assert_eq!(disconnected["virtual_interface"]["present"], false);

    let saw_offline = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if event["topic"] == "network.node.state"
                && event["payload"]["node"]["node_id"] == local_node_id
                && event["payload"]["node"]["online"] == false
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    let _ = event_child.kill().await;
    assert!(
        saw_offline,
        "expected network.node.state offline event through `skein events`"
    );

    // Audit records and snapshots must never contain the enrollment token or
    // node private key material.
    let audit = run_cli(
        &daemon_dir,
        &["--json", "audit", "list", "--limit", "200"],
        None,
    )
    .await;
    let audit_text = audit.stdout.clone();
    assert!(audit_text.contains("network.connect"));
    assert!(audit_text.contains("network.disconnect"));
    assert!(audit_text.contains("network.token.create"));
    assert!(!audit_text.contains(&enrollment_token));
    assert!(!audit_text.contains(command_token));
    assert_secret_absent_in_tree(daemon_dir.path(), enrollment_token.as_bytes());
    assert_secret_absent_in_tree(daemon_dir.path(), command_token.as_bytes());

    let private_key = std::fs::read_to_string(daemon_dir.path().join("network/node.key")).unwrap();
    let key_line = private_key
        .lines()
        .find(|line| !line.starts_with("-----"))
        .unwrap();
    for path in [
        daemon_dir.path().join("skein.db"),
        daemon_dir.path().join("skein.db-wal"),
    ] {
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !contains_bytes(&bytes, key_line.as_bytes()),
                "node private key leaked into {}",
                path.display()
            );
        }
    }
    let status_text = status_result.stdout;
    assert!(!status_text.contains(&enrollment_token));
    assert!(!status_text.contains(key_line));
    assert!(!status_text.contains("\"ticket\""));

    daemon.shutdown().await.unwrap();
    server.shutdown().await;
}
