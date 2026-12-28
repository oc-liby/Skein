//! Cross-platform integration test for the single-binary `--background` flow:
//! enroll once, stop the server, launch with CLI flags, verify pid/log/status,
//! then stop gracefully through the stop file.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::Value;
use skein_agent::background::{log_file, pid_file, process_alive, stop_file, terminate_process};
use skein_agent::enroll_agent;
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{AgentConfig, DirectMode, ServerEndpoints, ServerRole};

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

struct ChildGuard {
    data_dir: PathBuf,
    pid: Option<u32>,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            let _ = std::fs::write(stop_file(&self.data_dir), format!("{pid}\n"));
            for _ in 0..30 {
                if !process_alive(pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if process_alive(pid) {
                let _ = terminate_process(pid);
            }
        }
    }
}

async fn wait_for(mut predicate: impl FnMut() -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if predicate() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_config_agent_runs_in_background_logs_and_stops() {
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
        network_name: "bg-net".to_owned(),
        cidr: "10.91.0.0/24".to_owned(),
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
    let store = ServerStore::open(&paths.database).unwrap();
    let (token_id, token, token_hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash,
            network_id: config.network.network_id.clone(),
            tenant_id: "default".to_owned(),
            node_name: Some("bg-node".to_owned()),
            max_uses: 1,
            uses: 0,
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            revoked: false,
            created_at: Utc::now(),
        })
        .unwrap();
    let ca_file = paths.ca_cert.display().to_string();
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let coord_url = format!("quic://127.0.0.1:{coord_port}");
    let network_id = config.network.network_id.clone();
    let data_dir = temp.path().join("agent-data");
    let agent_config = AgentConfig {
        server: ServerEndpoints {
            coordination_url: coord_url.clone(),
            relay_url: None,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
        },
        network_id: network_id.clone(),
        node_name: "bg-node".to_owned(),
        data_dir: Some(data_dir.display().to_string()),
        capabilities: Vec::new(),
        ca_file: Some(ca_file.clone()),
        interface_name: None,
        listen_port: None,
        direct_mode: DirectMode::Auto,
        service_proxies: Vec::new(),
    };
    enroll_agent(
        agent_config,
        data_dir.clone(),
        ca_pem,
        &token,
        false,
        &ClientRuntimeConfig::fast_for_tests(),
    )
    .await
    .unwrap();
    server.shutdown().await;

    let exe = env!("CARGO_BIN_EXE_skein-agent");
    let network_id_text = network_id.to_string();
    let data_dir_text = data_dir.display().to_string();
    let output = Command::new(exe)
        .args([
            "--json",
            "run",
            "--server",
            &coord_url,
            "--network-id",
            &network_id_text,
            "--node-name",
            "bg-node",
            "--ca-file",
            &ca_file,
            "--data-dir",
            &data_dir_text,
            "--no-tun",
            "--background",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let started: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(started["ok"], true);
    assert_eq!(started["event"], "background_started");
    let pid = started["pid"].as_u64().unwrap() as u32;
    let mut guard = ChildGuard {
        data_dir: data_dir.clone(),
        pid: Some(pid),
    };

    let log_path = log_file(&data_dir);
    let pid_path = pid_file(&data_dir);
    wait_for(
        || {
            log_path.is_file()
                && pid_path.is_file()
                && std::fs::read_to_string(&log_path)
                    .map(|text| text.contains("skein-agent background process started"))
                    .unwrap_or(false)
        },
        "background pid/log files",
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&pid_path).unwrap().trim(),
        pid.to_string()
    );
    assert!(process_alive(pid), "background Agent should stay running");

    let status = Command::new(exe)
        .args(["--json", "status", "--data-dir", &data_dir_text])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_json["running"], true);
    assert_eq!(status_json["pid"], pid);
    assert_eq!(status_json["enrolled"]["node_name"], "bg-node");

    let stopped = Command::new(exe)
        .args([
            "--json",
            "stop",
            "--data-dir",
            &data_dir_text,
            "--timeout-ms",
            "5000",
        ])
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&stopped.stdout),
        String::from_utf8_lossy(&stopped.stderr)
    );
    let stop_json: Value = serde_json::from_slice(&stopped.stdout).unwrap();
    assert_eq!(stop_json["stopped"], true);
    assert_eq!(stop_json["forced"], false);
    guard.pid = None;
    wait_for(|| !process_alive(pid), "background process exit").await;
    assert!(!pid_path.exists(), "stop must clean the pid file");
    assert!(!stop_file(&data_dir).exists());
}
