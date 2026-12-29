//! Integration tests for the daemon-local Prometheus endpoint and persisted
//! forward traffic history RPC/CLI contract.

mod support;

use std::time::Duration;

use serde_json::json;
use skein_daemon::vault::VaultBackendPreference;
use skein_daemon::{DaemonConfig, RunningDaemon, spawn_daemon};
use support::run_cli;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn start_daemon_with_metrics(dir: &TempDir, listen: &str) -> RunningDaemon {
    let mut config = DaemonConfig::resolve(Some(dir.path()), None).unwrap();
    config.vault_backend = VaultBackendPreference::EncryptedFile;
    config.metrics_listen = Some(listen.to_owned());
    spawn_daemon(config).await.unwrap()
}

async fn http_request(port: u16, request: &str) -> String {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .unwrap()
    .unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_metrics_endpoint_and_forward_history_contract() {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let dir = tempfile::tempdir().unwrap();
    let daemon = start_daemon_with_metrics(&dir, &format!("127.0.0.1:{port}")).await;

    let health = run_cli(&dir, &["--json", "health"], None).await;
    let health = health.expect_ok();
    assert_eq!(
        health["result"]["metrics_listen"],
        json!(format!("127.0.0.1:{port}"))
    );
    let capabilities = health["result"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .collect::<Vec<_>>();
    assert!(capabilities.contains(&"forward.traffic.history"));
    assert!(capabilities.contains(&"metrics"));

    let empty = run_cli(&dir, &["--json", "forward", "history"], None).await;
    let empty = empty.expect_ok();
    assert_eq!(empty["result"]["items"], json!([]));
    assert_eq!(empty["result"]["truncated"], false);
    assert_eq!(empty["result"]["retention"]["max_rows"], 50_000);
    assert_eq!(empty["result"]["retention"]["max_age_hours"], 168);
    assert_eq!(empty["result"]["retention"]["sample_interval_s"], 10);

    let set = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "forward.traffic_sample_interval_s",
            "5",
        ],
        None,
    )
    .await;
    set.expect_ok();
    let updated = run_cli(&dir, &["--json", "forward", "history"], None).await;
    assert_eq!(
        updated.expect_ok()["result"]["retention"]["sample_interval_s"],
        5
    );

    let metrics = http_request(
        port,
        "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(metrics.starts_with("HTTP/1.1 200 OK"), "{metrics}");
    assert!(metrics.contains("text/plain; version=0.0.4"), "{metrics}");
    assert!(metrics.contains("skein_daemon_build_info{version="));
    assert!(metrics.contains("skein_daemon_schema_version 12"));
    assert!(metrics.contains("skein_daemon_forward_traffic_samples 0"));
    assert!(
        metrics
            .contains("skein_daemon_rpc_method_requests_total{method=\"forward.traffic.history\"}"),
        "{metrics}"
    );
    let total = metrics
        .lines()
        .find_map(|line| line.strip_prefix("skein_daemon_rpc_requests_total "))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .expect("rpc request total metric");
    assert!(total >= 4, "unexpected rpc total {total}\n{metrics}");

    let not_found = http_request(
        port,
        "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        not_found.starts_with("HTTP/1.1 404 Not Found"),
        "{not_found}"
    );
    let not_allowed = http_request(
        port,
        "POST /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
    )
    .await;
    assert!(
        not_allowed.starts_with("HTTP/1.1 405 Method Not Allowed"),
        "{not_allowed}"
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_metrics_listener_rejects_non_loopback_bind() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = DaemonConfig::resolve(Some(dir.path()), None).unwrap();
    config.vault_backend = VaultBackendPreference::EncryptedFile;
    config.metrics_listen = Some("0.0.0.0:0".to_owned());
    let error = match spawn_daemon(config).await {
        Ok(_) => panic!("non-loopback metrics listener must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.code, skein_types::ErrorCode::ValidationFailed);
    assert!(error.message.contains("loopback"));
}
