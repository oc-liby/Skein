//! End-to-end tests: a real daemon process/library plus the compiled `skein` CLI.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use skein_daemon::{DaemonConfig, RunningDaemon, spawn_daemon};
use skein_types::{EventEnvelope, OperationStatus};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::timeout;

struct CliResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    json: Option<Value>,
}

impl CliResult {
    fn expect_ok(&self) -> &Value {
        assert_eq!(
            self.code,
            Some(0),
            "CLI failed\nstdout:\n{}\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
        let value = self.json.as_ref().expect("expected JSON output");
        assert_eq!(value["ok"], true, "unexpected JSON: {value:#}");
        value
    }

    fn result(&self) -> &Value {
        &self.expect_ok()["result"]
    }
}

async fn start_daemon(dir: &TempDir) -> RunningDaemon {
    let config = DaemonConfig::resolve(Some(dir.path()), None).unwrap();
    spawn_daemon(config).await.unwrap()
}

async fn run_cli(dir: &TempDir, args: &[&str], stdin: Option<&str>) -> CliResult {
    let mut command = Command::new(env!("CARGO_BIN_EXE_skein"));
    command
        .arg("--data-dir")
        .arg(dir.path())
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn skein CLI");
    if let Some(input) = stdin {
        let mut pipe = child.stdin.take().expect("stdin pipe");
        pipe.write_all(input.as_bytes()).await.unwrap();
        drop(pipe);
    }
    let output = child.wait_with_output().await.expect("wait for skein CLI");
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
async fn health_version_missing_daemon_and_socket_cleanup() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir).await;

    let health = run_cli(&dir, &["--json", "health"], None).await;
    let health_value = health.expect_ok();
    assert_eq!(health_value["result"]["status"], "ok");
    assert_eq!(health_value["result"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health_value["result"]["storage"]["schema_version"], 10);
    assert_eq!(health_value["result"]["storage"]["ok"], true);
    assert_eq!(health_value["result"]["protocol_version"], 1);
    assert_eq!(health_value["meta"]["protocol_version"], 1);
    assert_eq!(health_value["meta"]["dry_run"], false);

    let human_health = run_cli(&dir, &["health"], None).await;
    assert_eq!(human_health.code, Some(0));
    assert!(human_health.stdout.contains("Skein daemon: ok"));

    let version = run_cli(&dir, &["--json", "version"], None).await;
    let version_value = version.expect_ok();
    assert_eq!(version_value["result"]["product"], "skein");
    assert_eq!(version_value["result"]["api_version"], "v1");
    let methods = version_value["result"]["methods"].as_array().unwrap();
    assert!(methods.iter().any(|method| method == "host.create"));
    assert!(methods.iter().any(|method| method == "operation.wait"));
    assert!(methods.iter().any(|method| method == "event.subscribe"));

    // A second daemon on the same data directory must be refused by the lock.
    let second = spawn_daemon(DaemonConfig::resolve(Some(dir.path()), None).unwrap()).await;
    let second_error = match second {
        Ok(unexpected) => {
            let _ = unexpected.shutdown().await;
            panic!("second daemon unexpectedly started");
        }
        Err(error) => error,
    };
    assert_eq!(second_error.code.as_str(), "conflict");

    #[cfg(unix)]
    let socket_path = dir.path().join("run").join("daemon.sock");
    #[cfg(unix)]
    assert!(
        socket_path.exists(),
        "Unix socket should exist while daemon runs"
    );

    daemon.shutdown().await.unwrap();
    #[cfg(unix)]
    assert!(
        !socket_path.exists(),
        "daemon shutdown must remove the Unix socket"
    );

    let missing = run_cli(&dir, &["--json", "health"], None).await;
    assert_eq!(missing.code, Some(6));
    let missing_json = missing.json.as_ref().unwrap();
    assert_eq!(missing_json["ok"], false);
    assert_eq!(missing_json["error"]["code"], "unavailable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_and_group_crud_idempotency_dry_run_and_restart() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir).await;

    let group_out = run_cli(
        &dir,
        &[
            "--json",
            "group",
            "create",
            "--name",
            "Edge",
            "--description",
            "edge hosts",
            "--order",
            "10",
        ],
        None,
    )
    .await;
    let group = group_out.result().clone();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert!(group_id.starts_with("grp_"));
    assert_eq!(group["revision"], 1);
    assert_eq!(group["host_count"], 0);

    let credential_out = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-password",
            "--label",
            "Prod deploy",
        ],
        Some("integration-secret-value"),
    )
    .await;
    let credential = credential_out.result().clone();
    let credential_id = credential["id"].as_str().unwrap().to_owned();
    assert!(credential_id.starts_with("cred_"));
    assert_eq!(credential["kind"], "ssh_password");
    assert_eq!(credential["label"], "Prod deploy");
    assert!(!credential_out.stdout.contains("integration-secret-value"));
    assert!(!credential_out.stderr.contains("integration-secret-value"));

    let host_out = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Prod Web",
            "--hostname",
            "127.0.0.1",
            "--port",
            "2200",
            "--username",
            "deploy",
            "--group",
            &group_id,
            "--tag",
            "prod",
            "--tag",
            "web",
            "--credential-ref",
            &credential_id,
            "--description",
            "frontend",
        ],
        None,
    )
    .await;
    let host_value = host_out.expect_ok();
    assert_eq!(host_value["meta"]["idempotent_replay"], false);
    let host = host_value["result"].clone();
    let host_id = host["id"].as_str().unwrap().to_owned();
    assert!(host_id.starts_with("host_"));
    assert_eq!(host["name"], "Prod Web");
    assert_eq!(host["port"], 2200);
    assert_eq!(host["revision"], 1);
    assert_eq!(host["group"]["id"], group_id);
    assert_eq!(host["group"]["name"], "Edge");
    assert_eq!(host["tags"], json!(["prod", "web"]));
    assert_eq!(host["credential_ref"], credential_id);

    let second_payload = json!({
        "name": "Staging DB",
        "hostname": "db.internal",
        "port": 22,
        "username": "postgres",
        "description": "100% backup_ready",
        "tags": ["staging"]
    })
    .to_string();
    let second_out = run_cli(
        &dir,
        &["--json", "host", "create", "--file", "-"],
        Some(&second_payload),
    )
    .await;
    let second_host = second_out.result().clone();
    let second_id = second_host["id"].as_str().unwrap().to_owned();
    assert_eq!(second_host["name"], "Staging DB");
    assert_eq!(second_host["tags"], json!(["staging"]));

    let all = run_cli(&dir, &["--json", "host", "list"], None).await;
    assert_eq!(all.result()["total"], 2);
    assert_eq!(all.result()["items"].as_array().unwrap().len(), 2);

    let search_tag = run_cli(&dir, &["--json", "host", "list", "--search", "web"], None).await;
    assert_eq!(search_tag.result()["total"], 1);
    assert_eq!(search_tag.result()["items"][0]["id"], host_id);

    let search_group = run_cli(&dir, &["--json", "host", "list", "--search", "edge"], None).await;
    assert_eq!(search_group.result()["total"], 1);
    assert_eq!(search_group.result()["items"][0]["id"], host_id);

    let search_like = run_cli(&dir, &["--json", "host", "list", "--search", "100%"], None).await;
    assert_eq!(search_like.result()["total"], 1);
    assert_eq!(search_like.result()["items"][0]["id"], second_id);

    let search_underscore = run_cli(
        &dir,
        &["--json", "host", "list", "--search", "backup_ready"],
        None,
    )
    .await;
    assert_eq!(search_underscore.result()["total"], 1);

    let filtered = run_cli(
        &dir,
        &[
            "--json", "host", "list", "--group", &group_id, "--tag", "PROD",
        ],
        None,
    )
    .await;
    assert_eq!(filtered.result()["total"], 1);
    assert_eq!(filtered.result()["items"][0]["id"], host_id);

    let paged = run_cli(
        &dir,
        &[
            "--json", "host", "list", "--limit", "1", "--offset", "1", "--sort", "name",
        ],
        None,
    )
    .await;
    assert_eq!(paged.result()["total"], 2);
    assert_eq!(paged.result()["items"].as_array().unwrap().len(), 1);
    assert_eq!(paged.result()["items"][0]["name"], "Staging DB");

    let human_list = run_cli(&dir, &["host", "list"], None).await;
    assert_eq!(human_list.code, Some(0));
    assert!(human_list.stdout.contains("Prod Web"));
    assert!(human_list.stdout.contains(&host_id));

    let fetched = run_cli(&dir, &["--json", "host", "get", &host_id], None).await;
    assert_eq!(fetched.result()["hostname"], "127.0.0.1");

    let updated = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &host_id,
            "--name",
            "Prod Web v2",
            "--port",
            "2222",
            "--clear-description",
            "--clear-group",
            "--tag",
            "v2",
        ],
        None,
    )
    .await;
    let updated_host = updated.result().clone();
    assert_eq!(updated_host["name"], "Prod Web v2");
    assert_eq!(updated_host["port"], 2222);
    assert_eq!(updated_host["revision"], 2);
    assert!(updated_host.get("description").is_none());
    assert!(updated_host.get("group").is_none());
    assert_eq!(updated_host["tags"], json!(["v2"]));
    assert_eq!(updated_host["credential_ref"], credential_id);

    let stale = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &host_id,
            "--revision",
            "1",
            "--name",
            "Stale",
        ],
        None,
    )
    .await;
    assert_eq!(stale.code, Some(5));
    let stale_json = stale.json.as_ref().unwrap();
    assert_eq!(stale_json["ok"], false);
    assert_eq!(stale_json["error"]["code"], "conflict");
    assert_eq!(stale_json["error"]["details"]["current_revision"], 2);

    // Dry-run never persists and does not consume its idempotency key.
    let dry_preview = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "--idempotency-key",
            "keyed-create",
            "host",
            "create",
            "--name",
            "Keyed Host",
            "--hostname",
            "keyed.example",
            "--username",
            "root",
        ],
        None,
    )
    .await;
    let dry_preview_value = dry_preview.expect_ok();
    assert_eq!(dry_preview_value["meta"]["dry_run"], true);
    let preview_id = dry_preview_value["result"]["id"].as_str().unwrap();
    let dry_lookup = run_cli(
        &dir,
        &["--json", "host", "list", "--search", "Keyed Host"],
        None,
    )
    .await;
    assert_eq!(dry_lookup.result()["total"], 0);

    let keyed_args = [
        "--json",
        "--idempotency-key",
        "keyed-create",
        "host",
        "create",
        "--name",
        "Keyed Host",
        "--hostname",
        "keyed.example",
        "--username",
        "root",
    ];
    let keyed_create = run_cli(&dir, &keyed_args, None).await;
    let keyed_value = keyed_create.expect_ok();
    assert_eq!(keyed_value["meta"]["idempotent_replay"], false);
    let keyed_id = keyed_value["result"]["id"].as_str().unwrap().to_owned();
    assert_ne!(keyed_id, preview_id);

    let keyed_replay = run_cli(&dir, &keyed_args, None).await;
    let replay_value = keyed_replay.expect_ok();
    assert_eq!(replay_value["meta"]["idempotent_replay"], true);
    assert_eq!(replay_value["result"]["id"], keyed_id);
    let keyed_count = run_cli(
        &dir,
        &["--json", "host", "list", "--search", "Keyed Host"],
        None,
    )
    .await;
    assert_eq!(keyed_count.result()["total"], 1);

    let keyed_conflict = run_cli(
        &dir,
        &[
            "--json",
            "--idempotency-key",
            "keyed-create",
            "host",
            "create",
            "--name",
            "Different Host",
            "--hostname",
            "other.example",
            "--username",
            "root",
        ],
        None,
    )
    .await;
    assert_eq!(keyed_conflict.code, Some(5));
    assert_eq!(
        keyed_conflict.json.as_ref().unwrap()["error"]["code"],
        "idempotency_conflict"
    );

    // Idempotent update retries keep explicit expected_revision so the request
    // fingerprint is stable even after the first update advances the revision.
    let idem_update_args = [
        "--json",
        "--idempotency-key",
        "update-1",
        "host",
        "update",
        &host_id,
        "--revision",
        "2",
        "--encoding",
        "gbk",
    ];
    let first_update = run_cli(&dir, &idem_update_args, None).await;
    assert_eq!(first_update.result()["revision"], 3);
    assert_eq!(first_update.result()["encoding"], "gbk");
    assert_eq!(first_update.expect_ok()["meta"]["idempotent_replay"], false);
    let replay_update = run_cli(&dir, &idem_update_args, None).await;
    assert_eq!(replay_update.result()["revision"], 3);
    assert_eq!(replay_update.expect_ok()["meta"]["idempotent_replay"], true);

    // Update from a JSON file through stdin.
    let patch_file = json!({"description": "patched via file", "tags": ["db", "prod"]}).to_string();
    let file_update = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &second_id,
            "--revision",
            "1",
            "--file",
            "-",
        ],
        Some(&patch_file),
    )
    .await;
    assert_eq!(file_update.result()["description"], "patched via file");
    assert_eq!(file_update.result()["tags"], json!(["db", "prod"]));
    assert_eq!(file_update.result()["revision"], 2);

    // Assign and then ungroup through group deletion.
    let assign = run_cli(
        &dir,
        &["--json", "host", "update", &second_id, "--group", &group_id],
        None,
    )
    .await;
    assert_eq!(assign.result()["group"]["id"], group_id);
    let group_updated = run_cli(
        &dir,
        &[
            "--json",
            "group",
            "update",
            &group_id,
            "--name",
            "Edge v2",
            "--clear-description",
        ],
        None,
    )
    .await;
    assert_eq!(group_updated.result()["name"], "Edge v2");
    assert_eq!(group_updated.result()["revision"], 2);
    assert!(group_updated.result().get("description").is_none());
    let group_deleted = run_cli(&dir, &["--json", "group", "delete", &group_id], None).await;
    assert_eq!(group_deleted.result()["deleted"], true);
    let ungrouped = run_cli(&dir, &["--json", "host", "get", &second_id], None).await;
    assert!(ungrouped.result().get("group").is_none());

    // Deletion is idempotent under the same key, even after the resource is gone.
    let delete_args = [
        "--json",
        "--idempotency-key",
        "delete-1",
        "host",
        "delete",
        &host_id,
        "--revision",
        "3",
    ];
    let deleted = run_cli(&dir, &delete_args, None).await;
    assert_eq!(deleted.result()["deleted"], true);
    let missing = run_cli(&dir, &["--json", "host", "get", &host_id], None).await;
    assert_eq!(missing.code, Some(3));
    assert_eq!(missing.json.as_ref().unwrap()["error"]["code"], "not_found");
    let delete_replay = run_cli(&dir, &delete_args, None).await;
    assert_eq!(delete_replay.expect_ok()["meta"]["idempotent_replay"], true);
    let second_delete = run_cli(&dir, &["--json", "host", "delete", &host_id], None).await;
    assert_eq!(second_delete.code, Some(3));

    // Non-mutating calls reject idempotency keys explicitly.
    let read_key = run_cli(
        &dir,
        &["--json", "--idempotency-key", "read-key", "host", "list"],
        None,
    )
    .await;
    assert_eq!(read_key.code, Some(2));
    assert_eq!(
        read_key.json.as_ref().unwrap()["error"]["code"],
        "invalid_request"
    );

    // Restart the daemon: SQLite state and event sequence must survive.
    let event_seq_before = {
        let health = run_cli(&dir, &["--json", "health"], None).await;
        health.result()["event_seq"].as_u64().unwrap()
    };
    daemon.shutdown().await.unwrap();
    let restarted = start_daemon(&dir).await;
    let after_restart = run_cli(&dir, &["--json", "host", "list"], None).await;
    assert_eq!(after_restart.result()["total"], 2);
    let surviving = run_cli(&dir, &["--json", "host", "get", &second_id], None).await;
    assert_eq!(surviving.result()["name"], "Staging DB");
    let health_after = run_cli(&dir, &["--json", "health"], None).await;
    assert!(health_after.result()["event_seq"].as_u64().unwrap() >= event_seq_before);
    restarted.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_operations_wait_list_and_terminal_cancel() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Reachable",
            "--hostname",
            "127.0.0.1",
            "--port",
            &address.port().to_string(),
            "--username",
            "tester",
            "--connect-timeout-ms",
            "3000",
        ],
        None,
    )
    .await;
    let host_id = host.result()["id"].as_str().unwrap().to_owned();

    let started = run_cli(&dir, &["--json", "host", "test", &host_id], None).await;
    let started_value = started.expect_ok();
    let operation_id = started_value["operation_id"]
        .as_str()
        .expect("top-level operation_id")
        .to_owned();
    assert_eq!(started_value["result"]["kind"], "host.test_connection");
    assert_eq!(started_value["result"]["status"], "queued");

    let waited = run_cli(
        &dir,
        &[
            "--json",
            "operation",
            "wait",
            &operation_id,
            "--wait-timeout-ms",
            "5000",
        ],
        None,
    )
    .await;
    let waited_value = waited.expect_ok();
    assert_eq!(waited_value["result"]["status"], "succeeded");
    assert_eq!(waited_value["result"]["result"]["reachable"], true);
    assert!(waited_value["result"]["result"]["latency_ms"].is_number());

    let fetched = run_cli(&dir, &["--json", "operation", "get", &operation_id], None).await;
    assert_eq!(fetched.result()["status"], "succeeded");
    let typed: skein_types::Operation = serde_json::from_value(fetched.result().clone()).unwrap();
    assert_eq!(typed.status, OperationStatus::Succeeded);

    let listed = run_cli(
        &dir,
        &["--json", "operation", "list", "--status", "succeeded"],
        None,
    )
    .await;
    assert_eq!(listed.result()["total"], 1);
    assert_eq!(listed.result()["items"][0]["id"], operation_id);

    // test --wait collapses the async flow for humans/scripts.
    let waited_shortcut = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "test",
            &host_id,
            "--wait",
            "--wait-timeout-ms",
            "5000",
        ],
        None,
    )
    .await;
    assert_eq!(waited_shortcut.result()["status"], "succeeded");
    assert_eq!(waited_shortcut.result()["result"]["reachable"], true);

    // Cancelling an already-terminal operation surfaces a stable error code.
    let cancel = run_cli(
        &dir,
        &["--json", "operation", "cancel", &operation_id],
        None,
    )
    .await;
    assert_eq!(cancel.code, Some(5));
    assert_eq!(
        cancel.json.as_ref().unwrap()["error"]["code"],
        "operation_not_cancellable"
    );

    // Closed local port: the probe itself succeeds and reports reachable=false.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let unreachable_host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Unreachable",
            "--hostname",
            "127.0.0.1",
            "--port",
            &closed_port.to_string(),
            "--username",
            "tester",
            "--connect-timeout-ms",
            "1000",
        ],
        None,
    )
    .await;
    let unreachable_id = unreachable_host.result()["id"].as_str().unwrap();
    let unreachable_test = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "test",
            unreachable_id,
            "--wait",
            "--wait-timeout-ms",
            "5000",
        ],
        None,
    )
    .await;
    assert_eq!(unreachable_test.result()["result"]["reachable"], false);
    assert!(
        unreachable_test.result()["result"]["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );

    drop(listener);
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_stream_realtime_sync_and_batch_execution() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir).await;

    let mut events_child = Command::new(env!("CARGO_BIN_EXE_skein"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--json", "events", "--topic", "host.*"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn skein events");
    let events_stdout = events_child.stdout.take().unwrap();
    let events_stderr = events_child.stderr.take().unwrap();
    let mut stderr_lines = BufReader::new(events_stderr).lines();
    let ack = timeout(Duration::from_secs(5), stderr_lines.next_line())
        .await
        .expect("subscription ack timed out")
        .expect("read ack")
        .expect("ack line missing");
    assert!(ack.contains("Subscribed"), "unexpected ack: {ack}");
    let mut stdout_lines = BufReader::new(events_stdout).lines();

    let created = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Live Host",
            "--hostname",
            "127.0.0.1",
            "--username",
            "root",
        ],
        None,
    )
    .await;
    let live_id = created.result()["id"].as_str().unwrap().to_owned();

    let created_line = timeout(Duration::from_secs(5), stdout_lines.next_line())
        .await
        .expect("host.created event timed out")
        .unwrap()
        .expect("event line missing");
    let created_event: EventEnvelope = serde_json::from_str(&created_line).unwrap();
    assert_eq!(created_event.topic, "host.created");
    assert_eq!(created_event.resource_id.as_deref(), Some(live_id.as_str()));
    assert_eq!(created_event.payload["name"], "Live Host");
    assert_eq!(created_event.payload["id"], live_id);
    assert!(created_event.seq >= 1);

    // Non-matching topics (group.created) must not appear on this subscription.
    let _ = run_cli(
        &dir,
        &["--json", "group", "create", "--name", "Filtered Group"],
        None,
    )
    .await;
    let updated = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &live_id,
            "--name",
            "Live Host v2",
        ],
        None,
    )
    .await;
    assert_eq!(updated.result()["revision"], 2);
    let updated_line = timeout(Duration::from_secs(5), stdout_lines.next_line())
        .await
        .expect("host.updated event timed out")
        .unwrap()
        .expect("update event line missing");
    let updated_event: EventEnvelope = serde_json::from_str(&updated_line).unwrap();
    assert_eq!(
        updated_event.topic, "host.updated",
        "group events must be filtered out"
    );
    assert_eq!(updated_event.payload["name"], "Live Host v2");
    assert!(updated_event.seq > created_event.seq);

    events_child.kill().await.unwrap();
    let _ = events_child.wait().await;

    // Valid idempotent batch through stdin, replayed with the same key.
    let batch = json!([
        {
            "method": "group.create",
            "params": {"name": "Batch Group"},
            "idempotency_key": "batch-group-1"
        },
        {
            "method": "host.create",
            "params": {"name": "Batch Host", "hostname": "127.0.0.1", "username": "root"},
            "idempotency_key": "batch-host-1"
        }
    ])
    .to_string();
    let batch_args = [
        "--json",
        "--idempotency-key",
        "batch-run-1",
        "batch",
        "--file",
        "-",
    ];
    let first_batch = run_cli(&dir, &batch_args, Some(&batch)).await;
    let first_batch_value = first_batch.expect_ok();
    assert_eq!(first_batch_value["meta"]["idempotent_replay"], false);
    assert_eq!(first_batch_value["result"]["succeeded"], 2);
    assert_eq!(first_batch_value["result"]["failed"], 0);
    assert_eq!(first_batch_value["result"]["items"][0]["ok"], true);
    assert_eq!(first_batch_value["result"]["items"][1]["ok"], true);

    let replay_batch = run_cli(&dir, &batch_args, Some(&batch)).await;
    let replay_batch_value = replay_batch.expect_ok();
    assert_eq!(replay_batch_value["meta"]["idempotent_replay"], true);
    assert_eq!(replay_batch_value["result"]["succeeded"], 2);

    let batch_hosts = run_cli(
        &dir,
        &["--json", "host", "list", "--search", "Batch Host"],
        None,
    )
    .await;
    assert_eq!(batch_hosts.result()["total"], 1);
    let groups = run_cli(&dir, &["--json", "group", "list"], None).await;
    let batch_groups = groups.result()["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|group| group["name"] == "Batch Group")
        .count();
    assert_eq!(batch_groups, 1);

    // Partial failure without stop_on_error: both items run, exit code follows
    // the first failed item while stdout remains a complete batch response.
    let partial = json!([
        {"method": "host.create", "params": {"name": "Bad", "hostname": "x", "username": "u", "port": 0}},
        {"method": "host.create", "params": {"name": "Good Host", "hostname": "good.example", "username": "u"}}
    ])
    .to_string();
    let partial_out = run_cli(&dir, &["--json", "batch", "--file", "-"], Some(&partial)).await;
    assert_eq!(partial_out.code, Some(2));
    let partial_json = partial_out.json.as_ref().unwrap();
    assert_eq!(partial_json["ok"], true);
    assert_eq!(partial_json["result"]["succeeded"], 1);
    assert_eq!(partial_json["result"]["failed"], 1);
    assert_eq!(partial_json["result"]["stopped_early"], false);
    assert_eq!(partial_json["result"]["items"][0]["ok"], false);
    assert_eq!(
        partial_json["result"]["items"][0]["error"]["code"],
        "validation_failed"
    );
    assert_eq!(partial_json["result"]["items"][1]["ok"], true);

    let stop_payload = json!({
        "operations": [
            {"method": "host.create", "params": {"name": "Bad 2", "hostname": "x", "username": "u", "port": 0}},
            {"method": "host.create", "params": {"name": "Should Not Exist", "hostname": "never.example", "username": "u"}}
        ],
        "stop_on_error": true
    })
    .to_string();
    let stopped = run_cli(
        &dir,
        &["--json", "batch", "--file", "-"],
        Some(&stop_payload),
    )
    .await;
    assert_eq!(stopped.code, Some(2));
    let stopped_json = stopped.json.as_ref().unwrap();
    assert_eq!(stopped_json["result"]["stopped_early"], true);
    assert_eq!(stopped_json["result"]["succeeded"], 0);
    assert_eq!(stopped_json["result"]["failed"], 1);
    assert_eq!(stopped_json["result"]["items"].as_array().unwrap().len(), 1);
    let not_created = run_cli(
        &dir,
        &["--json", "host", "list", "--search", "Should Not Exist"],
        None,
    )
    .await;
    assert_eq!(not_created.result()["total"], 0);

    daemon.shutdown().await.unwrap();
}
