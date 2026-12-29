//! Regression tests for the server CLI's JSON piping workflow.

use std::collections::HashSet;
use std::net::{TcpListener, UdpSocket};
use std::process::Command;
use std::sync::{LazyLock, Mutex};

use serde_json::Value;

#[test]
fn example_config_stdout_is_valid_and_passes_check() {
    let directory = tempfile::tempdir().unwrap();
    let example = Command::new(env!("CARGO_BIN_EXE_skein-server"))
        .arg("example-config")
        .output()
        .unwrap();
    assert!(example.status.success());
    let parsed: Value =
        serde_json::from_slice(&example.stdout).expect("example-config stdout must be pure JSON");
    assert_eq!(parsed["role"], "signaling_and_relay");

    let config_path = directory.path().join("server.json");
    std::fs::write(&config_path, &example.stdout).unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_skein-server"))
        .args(["--json", "check", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    let checked: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(checked["ok"], true);
    assert_eq!(checked["plan"]["role"], "signaling_and_relay");
}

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

fn run_json(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_skein-server"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "skein-server {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout must be JSON")
}

#[test]
fn init_token_status_node_and_vip_cli_flow() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("server-data");
    let coord = free_dual_port();
    let relay = free_dual_port();
    let admin = free_tcp_port();
    let metrics = free_tcp_port();
    let health = free_tcp_port();
    let init = run_json(&[
        "--json",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--listen",
        &format!("127.0.0.1:{coord}"),
        "--relay-listen",
        &format!("127.0.0.1:{relay}"),
        "--advertise-url",
        &format!("quic://127.0.0.1:{relay}"),
        "--admin-listen",
        &format!("127.0.0.1:{admin}"),
        "--metrics-listen",
        &format!("127.0.0.1:{metrics}"),
        "--health-listen",
        &format!("127.0.0.1:{health}"),
        "--region",
        "cli-test",
        "--network-name",
        "cli-net",
        "--cidr",
        "10.93.0.0/24",
        "--server-name",
        "localhost",
    ]);
    assert_eq!(init["ok"], true);
    let result = &init["result"];
    let config_path = result["config_path"].as_str().unwrap().to_owned();
    let network_id = result["network"]["network_id"].as_str().unwrap().to_owned();
    assert_eq!(result["network"]["cidr"], "10.93.0.0/24");

    let check = run_json(&["--json", "check", "--config", &config_path, "--check-files"]);
    assert_eq!(check["ok"], true);

    let created = run_json(&[
        "--json",
        "token",
        "create",
        "--config",
        &config_path,
        "--tenant-id",
        "tenant-cli",
        "--node-name",
        "node-cli",
        "--ttl-seconds",
        "300",
    ]);
    assert_eq!(created["ok"], true);
    let token = created["result"]["token"].as_str().unwrap();
    let token_id = created["result"]["token_id"].as_str().unwrap();
    assert!(token.starts_with("skein_enroll_"));

    let list = run_json(&["--json", "token", "list", "--config", &config_path]);
    let items = list["result"]["items"].as_array().unwrap();
    assert!(items.iter().any(|item| item["token_id"] == token_id));
    assert!(
        items
            .iter()
            .all(|item| item.get("token").is_none() && item.get("token_hash").is_none())
    );

    let status = run_json(&["--json", "status", "--config", &config_path]);
    assert_eq!(status["ok"], true);
    assert_eq!(status["result"]["total_nodes"], 0);
    assert_eq!(status["result"]["active_enrollment_tokens"], 1);
    assert_eq!(status["result"]["network"]["network_id"], network_id);

    let nodes = run_json(&["--json", "node", "list", "--config", &config_path]);
    assert_eq!(nodes["result"]["items"].as_array().unwrap().len(), 0);
    let vips = run_json(&["--json", "vip", "list", "--config", &config_path]);
    assert_eq!(vips["result"]["items"].as_array().unwrap().len(), 0);

    let revoked = run_json(&[
        "--json",
        "token",
        "revoke",
        "--config",
        &config_path,
        "--token-id",
        token_id,
    ]);
    assert_eq!(revoked["result"]["revoked"], true);
    let status_after = run_json(&["--json", "status", "--config", &config_path]);
    assert_eq!(status_after["result"]["active_enrollment_tokens"], 0);
}

#[test]
fn quickstart_cli_json_reuses_state_and_force_rebuilds() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("quickstart-data");
    let data_dir_arg = data_dir.to_str().unwrap();
    let first = run_json(&[
        "--json",
        "quickstart",
        "--init-only",
        "--data-dir",
        data_dir_arg,
    ]);
    assert_eq!(first["ok"], true);
    let first_result = &first["result"];
    assert_eq!(first_result["initialized"], true);
    assert_eq!(first_result["already_initialized"], false);
    assert_eq!(first_result["role"], "signaling_and_relay");
    assert_eq!(first_result["coordination_listen"], "0.0.0.0:7443");
    assert_eq!(first_result["relay_listen"], "0.0.0.0:7444");
    assert_eq!(first_result["admin_listen"], "127.0.0.1:7445");
    assert_eq!(first_result["health_listen"], "127.0.0.1:8080");
    assert_eq!(first_result["metrics_listen"], "127.0.0.1:9100");
    let next_steps = first_result["next_steps"].as_array().unwrap();
    let connect_step = next_steps
        .iter()
        .filter_map(|step| step.as_str())
        .find(|step| step.contains("skein network connect"))
        .expect("quickstart report must include a network connect next step");
    let network_id = first_result["network_id"].as_str().unwrap();
    assert_eq!(first_result["network_name"], "default");
    assert!(
        connect_step.contains(&format!("--network-id {network_id}")),
        "connect step missing network id: {connect_step}"
    );
    assert!(
        connect_step.contains("--node-name <node-name>"),
        "connect step missing node name: {connect_step}"
    );
    assert!(connect_step.contains("--coordination-url quic://"));
    assert!(connect_step.contains("--relay-url quic://"));
    let coordination_url = first_result["coordination_url"].as_str().unwrap();
    assert!(
        coordination_url.starts_with("quic://") && coordination_url.ends_with(":7443"),
        "unexpected coordination URL: {coordination_url}"
    );
    let relay_url = first_result["relay_url"].as_str().unwrap();
    assert!(
        relay_url.starts_with("quic://") && relay_url.ends_with(":7444"),
        "unexpected relay URL: {relay_url}"
    );
    let dns_names: Vec<&str> = first_result["dns_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    for expected in ["localhost", "skein.local", "vela.local"] {
        assert!(
            dns_names.contains(&expected),
            "missing DNS SAN {expected}: {dns_names:?}"
        );
    }
    let ip_addresses: Vec<&str> = first_result["ip_addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(ip_addresses.contains(&"127.0.0.1"));
    let fingerprint = first_result["server_cert_sha256"].as_str().unwrap();
    assert_eq!(fingerprint.len(), 64);
    let config_path = first_result["config_path"].as_str().unwrap().to_owned();
    let config = std::fs::read_to_string(&config_path).unwrap();
    assert!(config.contains("\"signaling_and_relay\""));
    assert!(config.contains("\"advertise_coordination_url\": \"quic://"));

    let token = run_json(&[
        "--json",
        "token",
        "create",
        "--config",
        &config_path,
        "--ttl-seconds",
        "300",
    ]);
    let token_id = token["result"]["token_id"].as_str().unwrap().to_owned();

    let second = run_json(&[
        "--json",
        "quickstart",
        "--init-only",
        "--data-dir",
        data_dir_arg,
    ]);
    assert_eq!(second["result"]["initialized"], false);
    assert_eq!(second["result"]["already_initialized"], true);
    assert_eq!(second["result"]["instance_id"], first_result["instance_id"]);
    assert_eq!(second["result"]["server_cert_sha256"], fingerprint);
    let tokens = run_json(&["--json", "token", "list", "--config", &config_path]);
    assert!(
        tokens["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["token_id"] == token_id)
    );

    let forced = run_json(&[
        "--json",
        "quickstart",
        "--init-only",
        "--force",
        "--data-dir",
        data_dir_arg,
    ]);
    assert_eq!(forced["result"]["initialized"], true);
    assert_eq!(forced["result"]["already_initialized"], false);
    assert_ne!(forced["result"]["server_cert_sha256"], fingerprint);
}

#[test]
fn quickstart_cli_requires_force_for_incomplete_existing_data() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("partial-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("ca.key"), b"partial").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_skein-server"))
        .args(["--json", "quickstart", "--init-only", "--data-dir"])
        .arg(&data_dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let parsed: Value =
        serde_json::from_slice(&output.stdout).expect("quickstart error stdout must be JSON");
    assert_eq!(parsed["ok"], false);
    let message = parsed["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("--force"),
        "unexpected quickstart error: {message}"
    );

    let forced = Command::new(env!("CARGO_BIN_EXE_skein-server"))
        .args([
            "--json",
            "quickstart",
            "--init-only",
            "--force",
            "--data-dir",
        ])
        .arg(&data_dir)
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&forced.stdout),
        String::from_utf8_lossy(&forced.stderr)
    );
    let forced_json: Value = serde_json::from_slice(&forced.stdout).unwrap();
    assert_eq!(forced_json["result"]["initialized"], true);
}
