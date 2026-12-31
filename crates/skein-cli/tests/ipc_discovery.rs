mod support;

use std::net::TcpListener;
use std::process::Stdio;

use serde_json::Value;
use skein_daemon::vault::VaultBackendPreference;
use skein_daemon::{DaemonConfig, spawn_daemon};
use support::CliResult;
use tempfile::TempDir;
use tokio::process::Command;

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn run_cli_without_ipc_override(dir: &TempDir, args: &[&str]) -> CliResult {
    let output = Command::new(env!("CARGO_BIN_EXE_skein"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(args)
        .env_remove("SKEIN_IPC_ENDPOINT")
        .env_remove("VELA_IPC_ENDPOINT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run skein CLI");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let json = serde_json::from_str::<Value>(stdout.trim()).ok();
    CliResult {
        code: output.status.code(),
        stdout,
        stderr,
        json,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_discovers_tcp_daemon_endpoint_from_runtime_file() {
    let dir = TempDir::new().unwrap();
    let port = free_loopback_port();
    let endpoint = format!("tcp://127.0.0.1:{port}");
    let discovery_path = dir.path().join("run").join("wsl-ipc.endpoint");
    std::fs::create_dir_all(dir.path().join("run")).unwrap();
    std::fs::write(&discovery_path, b"tcp://127.0.0.1:1\n").unwrap();

    let mut config = DaemonConfig::resolve(Some(dir.path()), Some(&endpoint)).unwrap();
    config.vault_backend = VaultBackendPreference::EncryptedFile;
    let daemon = spawn_daemon(config).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(&discovery_path).unwrap().trim(),
        endpoint
    );
    let health = run_cli_without_ipc_override(&dir, &["--json", "health"]).await;
    let value = health.expect_ok();
    assert_eq!(value["result"]["status"], "ok");

    daemon.shutdown().await.unwrap();
    assert!(!discovery_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_removes_stale_tcp_discovery_when_using_default_endpoint() {
    let dir = TempDir::new().unwrap();
    let discovery_path = dir.path().join("run").join("wsl-ipc.endpoint");
    std::fs::create_dir_all(dir.path().join("run")).unwrap();
    std::fs::write(&discovery_path, b"tcp://127.0.0.1:1\n").unwrap();

    let mut config = DaemonConfig::resolve(Some(dir.path()), None).unwrap();
    config.vault_backend = VaultBackendPreference::EncryptedFile;
    let daemon = spawn_daemon(config).await.unwrap();

    assert!(!discovery_path.exists());
    let health = run_cli_without_ipc_override(&dir, &["--json", "health"]).await;
    health.expect_ok();

    daemon.shutdown().await.unwrap();
}
