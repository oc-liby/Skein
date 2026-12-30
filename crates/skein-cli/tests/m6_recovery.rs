#![cfg(target_os = "linux")]

mod support;

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{CliResult, TestSshServer, run_cli};
use tempfile::TempDir;
use tokio::process::{Child, Command};

fn daemon_binary() -> PathBuf {
    let skein = PathBuf::from(env!("CARGO_BIN_EXE_skein"));
    let candidate = skein.with_file_name("skein-daemon");
    assert!(
        candidate.is_file(),
        "skein-daemon binary not found at {}; run `cargo build -p skein-daemon` before `cargo test --workspace`",
        candidate.display()
    );
    candidate
}

async fn spawn_daemon_process(dir: &TempDir) -> Child {
    let log_path = dir.path().join("daemon-test.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open daemon test log");
    let log_err = log.try_clone().expect("clone daemon test log");
    let mut command = Command::new(daemon_binary());
    command
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--log")
        .arg("debug")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_err));
    let child = command.spawn().expect("spawn skein-daemon process");
    wait_for_daemon(dir).await;
    child
}

async fn wait_for_daemon(dir: &TempDir) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let result = run_cli(dir, &["--json", "health"], None).await;
        if result.code == Some(0) {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "daemon did not become ready\nstdout:\n{}\nstderr:\n{}",
                result.stdout, result.stderr
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn kill_daemon(mut child: Child) {
    child.kill().await.expect("kill daemon");
    let _ = child.wait().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
}

async fn read_until(dir: &TempDir, session_id: &str, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut offset = 0_u64;
    let mut captured = String::new();
    loop {
        let result = run_cli(
            dir,
            &[
                "--json",
                "session",
                "read",
                session_id,
                "--offset",
                &offset.to_string(),
                "--max-bytes",
                "65536",
            ],
            None,
        )
        .await;
        let value = result.result();
        if let Some(data) = value["data"].as_str() {
            captured.push_str(data);
        }
        offset = value["next_offset"].as_u64().unwrap_or(offset);
        if captured.contains(needle) {
            return captured;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for `{needle}` in session output; captured:\n{captured}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn expect_ok<'a>(result: &'a CliResult, context: &str) -> &'a Value {
    assert_eq!(
        result.code,
        Some(0),
        "{context} failed\nstdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    assert_eq!(result.json.as_ref().unwrap()["ok"], true);
    &result.json.as_ref().unwrap()["result"]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_crash_recovery_restores_sessions_interrupts_operations_and_cleans_locks() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let mut daemon = spawn_daemon_process(&dir).await;

    let credential = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-password",
            "--label",
            "crash-recovery",
        ],
        Some(&server.password),
    )
    .await;
    let credential_id = expect_ok(&credential, "credential import")["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let port = server.port.to_string();
    let known_hosts = server.known_hosts_path.display().to_string();
    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "crash-recovery-host",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port,
            "--username",
            &server.username,
            "--known-hosts",
            &known_hosts,
            "--host-key-policy",
            "accept-new",
            "--credential-ref",
            &credential_id,
            "--connect-timeout-ms",
            "5000",
            "--keepalive-interval-s",
            "5",
            "--keepalive-max-misses",
            "2",
            "--reconnect-max-attempts",
            "10",
            "--reconnect-initial-delay-ms",
            "100",
            "--reconnect-max-delay-ms",
            "300",
        ],
        None,
    )
    .await;
    let host_id = expect_ok(&host, "host create")["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let opened = run_cli(
        &dir,
        &[
            "--json", "session", "open", &host_id, "--cols", "100", "--rows", "30",
        ],
        None,
    )
    .await;
    let opened_value = expect_ok(&opened, "session open");
    let session_id = opened_value["id"].as_str().unwrap().to_owned();
    assert_eq!(opened_value["cols"], 100);
    assert_eq!(opened_value["rows"], 30);

    let sent = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "printf 'before-crash\\n'\n",
        ],
        None,
    )
    .await;
    expect_ok(&sent, "session send before crash");
    let before = read_until(&dir, &session_id, "before-crash", Duration::from_secs(8)).await;
    assert!(before.contains("before-crash"));

    let exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--no-wait",
            "--command",
            "sleep 30",
        ],
        None,
    )
    .await;
    let operation_id = exec.expect_ok()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::sleep(Duration::from_millis(200)).await;

    kill_daemon(daemon).await;
    let unavailable = run_cli(&dir, &["--json", "health"], None).await;
    assert_eq!(unavailable.code, Some(6));
    assert_eq!(
        unavailable.json.as_ref().unwrap()["error"]["code"],
        "unavailable"
    );

    daemon = spawn_daemon_process(&dir).await;

    let interrupted = run_cli(&dir, &["--json", "operation", "get", &operation_id], None).await;
    let interrupted_value = expect_ok(&interrupted, "operation get after crash");
    assert_eq!(interrupted_value["status"], "interrupted");

    let restore_deadline = Instant::now() + Duration::from_secs(12);
    let restored = loop {
        let list = run_cli(&dir, &["--json", "session", "list"], None).await;
        let items = list.json.as_ref().unwrap()["result"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(item) = items
            .iter()
            .find(|item| item["id"].as_str() == Some(session_id.as_str()))
        {
            if item["status"] == "connected" {
                break item.clone();
            }
            assert_ne!(item["status"], "failed", "session restore failed: {item:#}");
        }
        if Instant::now() >= restore_deadline {
            let daemon_log =
                std::fs::read_to_string(dir.path().join("daemon-test.log")).unwrap_or_default();
            panic!(
                "session was not restored after daemon restart: {:#?}\n\ndaemon log:\n{daemon_log}",
                list.json
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(restored["id"], session_id);
    assert_eq!(restored["host_id"], host_id);
    assert_eq!(restored["cols"], 100);
    assert_eq!(restored["rows"], 30);

    let sent_after = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "printf 'after-restart\\n'\n",
        ],
        None,
    )
    .await;
    expect_ok(&sent_after, "session send after restart");
    let after = read_until(&dir, &session_id, "after-restart", Duration::from_secs(8)).await;
    assert!(after.contains("after-restart"));

    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(expect_ok(&closed, "session close")["status"], "closed");

    kill_daemon(daemon).await;
    let third = spawn_daemon_process(&dir).await;
    let after_close = run_cli(&dir, &["--json", "session", "list"], None).await;
    let closed_items = after_close.json.as_ref().unwrap()["result"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        closed_items
            .iter()
            .all(|item| item["id"].as_str() != Some(session_id.as_str())),
        "closed session checkpoint must not be restored: {:#?}",
        after_close.json
    );

    kill_daemon(third).await;
    server.cleanup().await;
}
