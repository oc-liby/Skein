//! M5 operations integration tests: hot reload, listener rebinding, ticket
//! and certificate rotation, graceful drain controls, and the operator CLI.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use vela_server::{
    AdminClient, CertRotateOptions, CertRotationKind, ServerConfig, ServerInitOptions,
    ServerRuntime, init_server, load_config, rotate_certificate,
};
use vela_types::ServerRole;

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

struct TestServer {
    _temp: tempfile::TempDir,
    runtime: ServerRuntime,
    config_path: std::path::PathBuf,
    config: ServerConfig,
    admin_port: u16,
    health_port: u16,
    admin_cert: String,
    admin_key: String,
    admin_ca: String,
}

async fn start_server() -> TestServer {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("server-data");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: data_dir.clone(),
        config_path: Some(data_dir.join("server.json")),
        region: "m5-test".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_port}").parse().unwrap(),
        relay_listen: Some(format!("127.0.0.1:{relay_port}").parse().unwrap()),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(format!("127.0.0.1:{admin_port}").parse().unwrap()),
        metrics_listen: Some(format!("127.0.0.1:{metrics_port}").parse().unwrap()),
        health_listen: Some(format!("127.0.0.1:{health_port}").parse().unwrap()),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "m5-net".to_owned(),
        cidr: "10.97.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 5,
        force: false,
    })
    .unwrap();
    let mut config = load_config(Path::new(&init.config_path), true).unwrap();
    config.rollout.drain_timeout_s = 1;
    config.rollout.hot_reload = false;
    config.rollout.advertise_coordination_url = Some(format!("quic://127.0.0.1:{coord_port}"));
    std::fs::write(
        &init.config_path,
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    let runtime = ServerRuntime::start(
        config.clone(),
        Some(Path::new(&init.config_path)),
        Some(&data_dir),
    )
    .await
    .unwrap();
    TestServer {
        _temp: temp,
        runtime,
        config_path: data_dir.join("server.json"),
        config,
        admin_port,
        health_port,
        admin_cert: init.admin_cert_file.clone(),
        admin_key: init.admin_key_file.clone(),
        admin_ca: init.admin_ca_file.clone(),
    }
}

fn write_config(path: &Path, config: &ServerConfig) {
    let text = serde_json::to_string_pretty(config).unwrap();
    std::fs::write(path, format!("{text}\n")).unwrap();
}

fn http_status(port: u16, path: &str) -> Option<u16> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
}

async fn wait_ready(port: u16) {
    for _ in 0..200 {
        if http_status(port, "/readyz") == Some(200) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server health endpoint did not become ready");
}

fn admin_url(port: u16) -> String {
    format!("https://127.0.0.1:{port}")
}

fn run_cli(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_vela-server"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "vela-server {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "not JSON: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_reload_applies_hot_fields_and_rejects_invalid_config() {
    let server = start_server().await;
    let config_path = server.config_path.clone();
    let mut config = server.config.clone();

    config.limits.per_node_bandwidth_bps = 12_345_678;
    config.limits.denylist = vec!["tenant-blocked".to_owned()];
    write_config(&config_path, &config);
    let report = server.runtime.reload().await;
    assert!(report.reloaded, "{report:?}");
    assert_eq!(report.generation, 2);
    assert!(
        report
            .changed_fields
            .contains(&"limits.per_node_bandwidth_bps".to_owned())
    );
    assert!(
        report
            .changed_fields
            .contains(&"limits.denylist".to_owned())
    );
    let current = server.runtime.control().current_config();
    assert_eq!(current.limits.per_node_bandwidth_bps, 12_345_678);
    assert_eq!(current.limits.denylist, vec!["tenant-blocked"]);

    // Changing network.mtu requires a restart; limits still hot-reload.
    config.network.mtu = 1400;
    config.limits.max_connections_per_ip_per_minute = 777;
    write_config(&config_path, &config);
    let report = server.runtime.reload().await;
    assert!(report.reloaded);
    assert!(report.restart_required.contains(&"network.mtu".to_owned()));
    assert!(
        report
            .changed_fields
            .contains(&"limits.max_connections_per_ip_per_minute".to_owned())
    );
    let current = server.runtime.control().current_config();
    assert_eq!(current.network.mtu, 1380);
    assert_eq!(current.limits.max_connections_per_ip_per_minute, 777);

    let generation = server.runtime.control().generation();
    std::fs::write(&config_path, "{ invalid json").unwrap();
    let report = server.runtime.reload().await;
    assert!(!report.reloaded);
    assert!(report.rejected_reason.is_some());
    assert_eq!(server.runtime.control().generation(), generation);
    assert_eq!(
        server.runtime.control().current_config().limits.denylist,
        vec!["tenant-blocked"]
    );

    // A valid config written again recovers the watcher path.
    write_config(&config_path, &config);
    let report = server.runtime.reload().await;
    assert!(report.reloaded, "{report:?}");
    server.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_and_ticket_rotation_reloads_in_place() {
    let server = start_server().await;
    let old_server_cert =
        std::fs::read_to_string(&server.config.coordination.tls.cert_file).unwrap();
    let relay = server.config.relay.as_ref().unwrap();
    let ticket_pub = relay.ticket_public_key_file.as_deref().unwrap();
    let old_ticket_pub = std::fs::read_to_string(ticket_pub).unwrap();

    let rotated = rotate_certificate(CertRotateOptions {
        config_path: server.config_path.clone(),
        data_dir_override: None,
        kind: CertRotationKind::Server,
        server_names: Vec::new(),
    })
    .unwrap();
    assert!(rotated.rotated);
    assert!(
        rotated
            .backup_dir
            .as_deref()
            .is_some_and(|dir| Path::new(dir).is_dir())
    );
    assert!(rotated.certificate_sha256.is_some());
    let new_server_cert =
        std::fs::read_to_string(&server.config.coordination.tls.cert_file).unwrap();
    assert_ne!(old_server_cert, new_server_cert);

    let rotated_ticket = rotate_certificate(CertRotateOptions {
        config_path: server.config_path.clone(),
        data_dir_override: None,
        kind: CertRotationKind::Ticket,
        server_names: Vec::new(),
    })
    .unwrap();
    assert!(rotated_ticket.rotated);
    let previous = Path::new(ticket_pub)
        .parent()
        .unwrap()
        .join("ticket.pub.prev");
    assert_eq!(std::fs::read_to_string(&previous).unwrap(), old_ticket_pub);
    assert_ne!(std::fs::read_to_string(ticket_pub).unwrap(), old_ticket_pub);

    let report = server.runtime.reload().await;
    assert!(report.reloaded, "{report:?}");
    let status = AdminClient::status(
        &admin_url(server.admin_port),
        &server.admin_cert,
        &server.admin_key,
        &server.admin_ca,
    )
    .await
    .unwrap();
    assert_eq!(status.config_generation, 2);
    assert_eq!(status.region.as_deref(), Some("m5-test"));
    assert!(status.ready);

    // Existing coordination TCP listener still accepts connections after the
    // TLS hot swap.
    let _ = tokio::net::TcpStream::connect(server.runtime.coordination_tcp_addr())
        .await
        .unwrap();
    server.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_reload_rebinds_listeners_and_keeps_existing_connections() {
    let server = start_server().await;
    let old_coord = server.runtime.coordination_tcp_addr();
    let old_relay = server.runtime.relay_addr().unwrap();

    // Establish a raw TCP connection before the rebind. The server keeps the
    // accepted connection task alive while waiting for the TLS handshake.
    let mut old_connection = tokio::net::TcpStream::connect(old_coord).await.unwrap();

    let new_coord_port = free_dual_port();
    let new_relay_port = free_dual_port();
    let mut config = server.config.clone();
    config.coordination.listen = format!("127.0.0.1:{new_coord_port}");
    if let Some(relay) = config.relay.as_mut() {
        relay.listen = format!("127.0.0.1:{new_relay_port}");
        relay.advertise_url = format!("quic://127.0.0.1:{new_relay_port}");
    }
    write_config(&server.config_path, &config);
    let report = server.runtime.reload().await;
    assert!(report.reloaded, "{report:?}");
    assert!(
        report
            .changed_fields
            .contains(&"coordination.listen".to_owned())
    );
    assert!(report.changed_fields.contains(&"relay.listen".to_owned()));
    assert_eq!(
        server.runtime.coordination_tcp_addr().port(),
        new_coord_port
    );
    assert_eq!(server.runtime.relay_addr().unwrap().port(), new_relay_port);

    // New listeners accept connections; old listeners stopped accepting.
    let _ = tokio::net::TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], new_coord_port)))
        .await
        .unwrap();
    assert!(
        tokio::net::TcpStream::connect(old_coord).await.is_err(),
        "old coordination listener should stop accepting new connections"
    );
    assert!(
        tokio::net::TcpStream::connect(old_relay).await.is_err(),
        "old relay listener should stop accepting new connections"
    );

    // The pre-existing connection remains open (read times out instead of
    // seeing EOF).
    let mut buf = [0_u8; 1];
    let read =
        tokio::time::timeout(Duration::from_millis(200), old_connection.read(&mut buf)).await;
    assert!(
        read.is_err(),
        "existing connection should survive listener rebinding"
    );
    server.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_resume_and_rollout_controls_update_readiness() {
    let server = start_server().await;
    wait_ready(server.health_port).await;
    assert_eq!(http_status(server.health_port, "/readyz"), Some(200));

    let state = AdminClient::set_draining(
        &admin_url(server.admin_port),
        &server.admin_cert,
        &server.admin_key,
        &server.admin_ca,
        false,
        Some("maintenance".to_owned()),
    )
    .await
    .unwrap();
    assert!(state.draining);
    assert!(!state.ready);
    assert_eq!(http_status(server.health_port, "/readyz"), Some(503));

    let resumed = AdminClient::set_draining(
        &admin_url(server.admin_port),
        &server.admin_cert,
        &server.admin_key,
        &server.admin_ca,
        true,
        None,
    )
    .await
    .unwrap();
    assert!(!resumed.draining);
    assert!(resumed.ready);
    assert_eq!(http_status(server.health_port, "/readyz"), Some(200));

    let instance_id = server.runtime.control().instance_id().to_owned();
    let canary = AdminClient::set_canary(
        &admin_url(server.admin_port),
        &server.admin_cert,
        &server.admin_key,
        &server.admin_ca,
        &instance_id,
        true,
        25,
    )
    .await
    .unwrap();
    assert!(canary.canary);
    assert_eq!(canary.canary_traffic_percent, 25);
    let rollout = AdminClient::rollout_status(
        &admin_url(server.admin_port),
        &server.admin_cert,
        &server.admin_key,
        &server.admin_ca,
    )
    .await
    .unwrap();
    assert!(rollout.canary);
    assert_eq!(rollout.canary_traffic_percent, 25);
    assert_eq!(rollout.instance_id, instance_id);
    server.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn operator_cli_reloads_drains_and_lists_instances() {
    let server = start_server().await;
    let config_path = server.config_path.display().to_string();
    let admin_port = server.admin_port;
    let health_port = server.health_port;
    // Keep ownership of the runtime in this process while the CLI talks to
    // it; start a separate server process only for the `run` command would
    // duplicate ports, so exercise all operator subcommands against the
    // in-process runtime via the CLI's mTLS admin client path.
    let _ = (config_path.as_str(), admin_port);

    // Drop the in-process runtime server: CLI subcommands need a separate
    // `vela-server run` process because they discover admin endpoints from
    // the config file.
    let config_clone = server.config.clone();
    let data_dir = Path::new(&server.config_path)
        .parent()
        .unwrap()
        .to_path_buf();
    let admin_cert = server.admin_cert.clone();
    let admin_key = server.admin_key.clone();
    let admin_ca = server.admin_ca.clone();
    server.runtime.shutdown().await;

    // The ports are free; start a fresh background server process.
    let mut child: Child = Command::new(env!("CARGO_BIN_EXE_vela-server"))
        .args(["run", "--config", &config_path])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let admin_url = admin_url(admin_port);
    let mut ready = false;
    for _ in 0..200 {
        if http_status(health_port, "/readyz") == Some(200) {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "background vela-server did not become ready");

    let status = run_cli(&["--json", "status", "--config", &config_path, "--live"]);
    assert_eq!(status["ok"], true);
    assert_eq!(status["result"]["region"], config_clone.region);
    assert_eq!(status["result"]["ready"], true);
    assert!(status["result"]["instance_id"].as_str().is_some());

    let rollout = run_cli(&["--json", "rollout", "status", "--config", &config_path]);
    assert_eq!(rollout["ok"], true);
    assert_eq!(rollout["result"]["draining"], false);

    let instances = run_cli(&["--json", "instances", "list", "--config", &config_path]);
    assert_eq!(instances["ok"], true);
    assert!(
        instances["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["region"] == config_clone.region)
    );

    let relays = run_cli(&["--json", "relays", "list", "--config", &config_path]);
    assert_eq!(relays["ok"], true);
    assert!(
        relays["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["region"] == config_clone.region)
    );

    let drained = run_cli(&[
        "--json",
        "drain",
        "--config",
        &config_path,
        "--reason",
        "cli-test",
    ]);
    assert_eq!(drained["ok"], true);
    assert_eq!(drained["result"]["draining"], true);
    assert_eq!(http_status(health_port, "/readyz"), Some(503));

    let resumed = run_cli(&["--json", "resume", "--config", &config_path]);
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["result"]["draining"], false);
    assert_eq!(http_status(health_port, "/readyz"), Some(200));

    let reloaded = run_cli(&["--json", "reload", "--config", &config_path]);
    assert_eq!(reloaded["ok"], true);
    assert_eq!(reloaded["result"]["reloaded"], true);

    let rotated = run_cli(&[
        "--json",
        "cert",
        "rotate",
        "--config",
        &config_path,
        "--kind",
        "ticket",
    ]);
    assert_eq!(rotated["ok"], true);
    assert_eq!(rotated["result"]["rotated"], true);

    // Sanity check that the CLI's admin client also sees the same instance
    // and that a fresh reload picks up the rotated ticket key.
    let reloaded = run_cli(&["--json", "reload", "--config", &config_path]);
    assert_eq!(reloaded["ok"], true);
    let status = AdminClient::status(&admin_url, &admin_cert, &admin_key, &admin_ca)
        .await
        .unwrap();
    assert_eq!(status.region.as_deref(), Some(config_clone.region.as_str()));

    let _ = child.kill();
    let _ = child.wait();
    let _ = data_dir;
}
