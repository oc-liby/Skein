//! Cross-platform integration test for the anonymous `server.info` probe used
//! by the GUI "test and save" step and join-mode network discovery.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use skein_agent::signaling::fetch_server_info;
use skein_server::bootstrap::ServerPaths;
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::ServerRole;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_info_is_public_and_reports_network_metadata() {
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
        network_name: "probe-net".to_owned(),
        cidr: "10.89.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let config = load_config(Path::new(&init.config_path), true).unwrap();
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let url = format!("quic://127.0.0.1:{coord_port}");

    let info = fetch_server_info(&url, &ca_pem, Duration::from_secs(5))
        .await
        .expect("anonymous server.info probe should succeed");
    assert_eq!(info.network_id, config.network.network_id);
    assert_eq!(info.network_name, "probe-net");
    assert_eq!(info.server_role, ServerRole::SignalingAndRelay);
    assert!(info.protocol_min <= info.protocol_max);
    assert!(!info.server_version.is_empty());

    let mismatch = fetch_server_info(
        &url,
        "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        Duration::from_secs(2),
    )
    .await;
    assert!(mismatch.is_err(), "untrusted CA must not be accepted");

    server.shutdown().await;
}
