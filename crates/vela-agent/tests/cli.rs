//! Regression tests for the agent CLI's JSON piping workflow.

use std::process::Command;

use serde_json::Value;

#[test]
fn example_config_stdout_is_valid_and_passes_check() {
    let directory = tempfile::tempdir().unwrap();
    let example = Command::new(env!("CARGO_BIN_EXE_vela-agent"))
        .arg("example-config")
        .output()
        .unwrap();
    assert!(example.status.success());
    let parsed: Value =
        serde_json::from_slice(&example.stdout).expect("example-config stdout must be pure JSON");
    assert_eq!(parsed["node_name"], "my-server");

    let config_path = directory.path().join("agent.json");
    std::fs::write(&config_path, &example.stdout).unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_vela-agent"))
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
