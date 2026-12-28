mod support;

use support::{run_cli, start_daemon};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_proxy_cli_validation_and_install_command_config() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;

    let initial_status = run_cli(&dir, &["--json", "network", "status"], None).await;
    assert_eq!(
        initial_status.expect_ok()["result"]["service_proxies"],
        serde_json::json!([])
    );

    let rejected_no_tun = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "network",
            "connect",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "embedded-proxy",
            "--coordination-url",
            "quic://127.0.0.1:7443",
            "--token",
            "one-time-token",
            "--no-tun",
            "--service-proxy",
            "tcp:8080=8080",
        ],
        None,
    )
    .await;
    assert_eq!(rejected_no_tun.code, Some(2));
    assert_eq!(
        rejected_no_tun.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
    assert!(
        rejected_no_tun.json.as_ref().unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("service_proxies require")
    );

    let ca_file = dir.path().join("ca.crt");
    std::fs::write(
        &ca_file,
        "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let preview = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "network",
            "connect",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "embedded-proxy",
            "--coordination-url",
            "quic://127.0.0.1:7443",
            "--ca-file",
            ca_file.to_str().unwrap(),
            "--token",
            "one-time-token",
            "--service-proxy",
            "tcp:8080=127.0.0.1:3000",
        ],
        None,
    )
    .await;
    let preview = preview.expect_ok()["result"].clone();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["service_proxies"][0]["protocol"], "tcp");
    assert_eq!(preview["service_proxies"][0]["virtual_port"], 8080);
    assert_eq!(preview["service_proxies"][0]["loopback_port"], 3000);

    let invalid_port = run_cli(
        &dir,
        &[
            "--json",
            "service",
            "create",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--name",
            "invalid-proxy",
            "--node-id",
            "node_00000000000000000000000000000001",
            "--protocol",
            "tcp",
            "--remote-virtual-ip",
            "10.88.0.2",
            "--remote-port",
            "8080",
            "--loopback-port",
            "0",
        ],
        None,
    )
    .await;
    assert_eq!(invalid_port.code, Some(2));
    assert_eq!(
        invalid_port.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let invalid_spec = run_cli(
        &dir,
        &[
            "--json",
            "node",
            "install-command",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "target",
            "--coordination-url",
            "quic://127.0.0.1:7443",
            "--token",
            "one-time-token",
            "--service-proxy",
            "tcp:8080=192.168.1.20:8080",
        ],
        None,
    )
    .await;
    assert_eq!(invalid_spec.code, Some(2));
    assert_eq!(
        invalid_spec.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let generated = run_cli(
        &dir,
        &[
            "--json",
            "node",
            "install-command",
            "--network-id",
            "net_00000000000000000000000000000001",
            "--node-name",
            "target",
            "--coordination-url",
            "quic://127.0.0.1:7443",
            "--token",
            "one-time-token",
            "--ca-file",
            ca_file.to_str().unwrap(),
            "--platform",
            "linux",
            "--service-proxy",
            "tcp:8080=8080",
            "--service-proxy",
            "udp:5353=127.0.0.1:5353",
        ],
        None,
    )
    .await;
    let result = generated.expect_ok()["result"].clone();
    let install_command = result["install_command"].as_str().unwrap();
    assert!(install_command.contains("\"service_proxies\""));
    assert!(install_command.contains("\"virtual_port\": 8080"));
    assert!(install_command.contains("\"loopback_port\": 5353"));

    let audit = run_cli(
        &dir,
        &[
            "--json",
            "audit",
            "list",
            "--method",
            "node.install_command",
        ],
        None,
    )
    .await
    .result()
    .clone();
    assert!(audit["items"].as_array().unwrap().iter().any(|item| {
        item["outcome"] == "success"
            && item["details"]["service_proxies"]
                .as_array()
                .is_some_and(|proxies| proxies.len() == 2)
    }));
}
