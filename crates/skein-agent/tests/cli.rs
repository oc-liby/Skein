//! Regression tests for the agent CLI's JSON piping workflow.

use std::process::Command;

use serde_json::Value;

#[test]
fn example_config_stdout_is_valid_and_passes_check() {
    let directory = tempfile::tempdir().unwrap();
    let example = Command::new(env!("CARGO_BIN_EXE_skein-agent"))
        .arg("example-config")
        .output()
        .unwrap();
    assert!(example.status.success());
    let parsed: Value =
        serde_json::from_slice(&example.stdout).expect("example-config stdout must be pure JSON");
    assert_eq!(parsed["node_name"], "my-server");

    let config_path = directory.path().join("agent.json");
    std::fs::write(&config_path, &example.stdout).unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_skein-agent"))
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
    assert_eq!(checked["valid"], true);
}

#[test]
fn service_proxy_config_and_install_command_are_explicit() {
    let directory = tempfile::tempdir().unwrap();
    let mut config: Value = serde_json::from_slice(
        &Command::new(env!("CARGO_BIN_EXE_skein-agent"))
            .arg("example-config")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    config["service_proxies"] = serde_json::json!([
        {
            "protocol": "tcp",
            "virtual_port": 8080,
            "loopback_port": 8080,
            "enabled": true
        }
    ]);
    let config_path = directory.path().join("agent-proxy.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

    let check = Command::new(env!("CARGO_BIN_EXE_skein-agent"))
        .args(["--json", "check", "--config"])
        .arg(&config_path)
        .output()
        .unwrap();
    assert!(check.status.success());
    let checked: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(checked["service_proxies"][0]["virtual_port"], 8080);
    assert_eq!(checked["service_proxies"][0]["loopback_port"], 8080);

    let ca_path = directory.path().join("ca.crt");
    std::fs::write(
        &ca_path,
        "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let install = Command::new(env!("CARGO_BIN_EXE_skein-agent"))
        .args([
            "--json",
            "install-command",
            "--coordination-url",
            "quic://127.0.0.1:7443",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "target",
            "--token",
            "one-time-token",
            "--ca-file",
        ])
        .arg(&ca_path)
        .args(["--platform", "linux", "--service-proxy", "tcp:8080=8080"])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let installed: Value = serde_json::from_slice(&install.stdout).unwrap();
    let install_command = installed["result"]["install_command"].as_str().unwrap();
    assert!(install_command.contains("\"service_proxies\""));
    assert!(install_command.contains("\"virtual_port\": 8080"));
}

#[test]
fn rust_log_writes_to_stderr_without_polluting_json_stdout() {
    let output = Command::new(env!("CARGO_BIN_EXE_skein-agent"))
        .env("RUST_LOG", "info")
        .args(["--json", "example-config"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value =
        serde_json::from_slice(&output.stdout).expect("stdout must remain pure JSON");
    assert_eq!(parsed["node_name"], "my-server");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("skein-agent starting"),
        "expected tracing output on stderr, got: {stderr}"
    );
}
