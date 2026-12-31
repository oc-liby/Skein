#![cfg(target_os = "linux")]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skein_ipc::{AppPaths, IpcClient};
use skein_types::{ErrorCode, Request, rpc::methods};
use support::{TestSshServer, assert_secret_absent_in_tree, run_cli, start_daemon, unique_name};
use tempfile::TempDir;

async fn run_cli_strings(
    dir: &TempDir,
    args: &[String],
    stdin: Option<&str>,
) -> support::CliResult {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(dir, &refs, stdin).await
}

async fn import_credential(dir: &TempDir, kind: &str, label: &str, secret: &str) -> String {
    let result = run_cli(
        dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            kind,
            "--label",
            label,
        ],
        Some(secret),
    )
    .await;
    result.result()["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_events_audit_diagnose_and_restart() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let list = run_cli(&dir, &["--json", "settings", "list"], None).await;
    let items = list.result()["items"].as_array().unwrap();
    let chunk = items
        .iter()
        .find(|item| item["key"] == "transfer.chunk_size_bytes")
        .unwrap();
    assert_eq!(chunk["value"], 32768);
    assert_eq!(chunk["is_default"], true);
    assert_eq!(chunk["sensitive"], false);

    let paths = AppPaths::resolve(Some(dir.path()), None).unwrap();
    let client = IpcClient::connect(&paths, "settings-test").await.unwrap();
    let (_subscription, mut setting_events) = client
        .subscribe_events(vec!["settings.updated".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();

    let changed = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "transfer.chunk_size_bytes",
            "65536",
        ],
        None,
    )
    .await;
    let changed_value = changed.expect_ok()["result"].clone();
    assert_eq!(changed_value["value"], 65536);
    assert_eq!(changed_value["is_default"], false);
    let event = tokio::time::timeout(Duration::from_secs(2), setting_events.recv())
        .await
        .expect("settings.updated event timed out")
        .unwrap();
    assert_eq!(event.topic, "settings.updated");
    assert_eq!(event.payload["key"], "transfer.chunk_size_bytes");
    assert_eq!(event.payload["value"], 65536);
    assert_eq!(event.payload["previous_value"], Value::Null);

    let invalid = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "transfer.chunk_size_bytes",
            "1",
        ],
        None,
    )
    .await;
    assert_eq!(invalid.code, Some(2));
    assert_eq!(
        invalid.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let secret_attempt = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "proxy.default_credential_ref",
            r#"{"password":"supersecret-setting-value"}"#,
        ],
        None,
    )
    .await;
    assert_eq!(secret_attempt.code, Some(2));
    assert!(!secret_attempt.stdout.contains("supersecret-setting-value"));
    assert_secret_absent_in_tree(dir.path(), b"supersecret-setting-value");

    let proxy_secret = "proxy-vault-secret";
    let proxy_credential =
        import_credential(&dir, "proxy-password", "Default proxy", proxy_secret).await;
    let sensitive = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "settings".to_owned(),
            "set".to_owned(),
            "proxy.default_credential_ref".to_owned(),
            format!("\"{proxy_credential}\""),
        ],
        None,
    )
    .await;
    let sensitive_value = sensitive.expect_ok()["result"].clone();
    assert_eq!(sensitive_value["value"], proxy_credential);
    assert_eq!(sensitive_value["sensitive"], true);
    assert_secret_absent_in_tree(dir.path(), proxy_secret.as_bytes());
    let protected_credential = run_cli(
        &dir,
        &["--json", "credential", "delete", &proxy_credential],
        None,
    )
    .await;
    assert_eq!(protected_credential.code, Some(5));
    assert!(
        protected_credential.json.as_ref().unwrap()["error"]["details"]["settings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "proxy.default_credential_ref")
    );

    let audit = run_cli(
        &dir,
        &["--json", "audit", "list", "--method", "settings.set"],
        None,
    )
    .await;
    let audit_value = audit.expect_ok()["result"].clone();
    assert!(audit_value["total"].as_u64().unwrap() >= 3);
    assert!(
        audit_value["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["method"] == "settings.set")
    );
    let failed_audit = run_cli(
        &dir,
        &[
            "--json",
            "audit",
            "list",
            "--method",
            "settings.set",
            "--outcome",
            "failure",
        ],
        None,
    )
    .await;
    assert!(
        failed_audit.expect_ok()["result"]["total"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let export_path = dir.path().join("audit.ndjson");
    let export = run_cli(
        &dir,
        &[
            "--json",
            "audit",
            "export",
            "--method",
            "settings.set",
            "--output",
            export_path.to_str().unwrap(),
        ],
        None,
    )
    .await;
    assert_eq!(export.code, Some(0), "stderr: {}", export.stderr);
    let exported = std::fs::read_to_string(&export_path).unwrap();
    let lines: Vec<Value> = exported
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(lines.len() >= 3);
    assert!(lines.iter().all(|line| line["method"] == "settings.set"));
    assert!(!exported.contains(proxy_secret));
    assert_secret_absent_in_tree(dir.path(), b"supersecret-setting-value");

    let stdout_export = run_cli(
        &dir,
        &[
            "--json",
            "audit",
            "export",
            "--method",
            "settings.set",
            "--limit",
            "2",
        ],
        None,
    )
    .await;
    assert_eq!(stdout_export.code, Some(0));
    let stdout_lines: Vec<Value> = stdout_export
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(stdout_lines.len(), 2);

    let diagnose = run_cli(&dir, &["--json", "diagnose"], None).await;
    let diagnosis = diagnose.expect_ok()["result"].clone();
    assert_eq!(diagnosis["product"], "skein");
    assert_eq!(diagnosis["database"]["schema_version"], 12);
    assert_eq!(diagnosis["database"]["ok"], true);
    assert_eq!(diagnosis["database"]["journal_mode"], "wal");
    assert_eq!(diagnosis["vault"]["backend"], "encrypted_file");
    assert!(diagnosis["events"]["latest_seq"].as_u64().unwrap() > 0);
    assert!(
        diagnosis["log_summary"]["captured_entries"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert!(!diagnose.stdout.contains(proxy_secret));

    daemon.shutdown().await.unwrap();
    let _restarted = start_daemon(&dir, None).await;
    let persisted = run_cli(
        &dir,
        &["--json", "settings", "get", "transfer.chunk_size_bytes"],
        None,
    )
    .await;
    assert_eq!(persisted.expect_ok()["result"]["value"], 65536);
    let persisted_ref = run_cli(
        &dir,
        &["--json", "settings", "get", "proxy.default_credential_ref"],
        None,
    )
    .await;
    assert_eq!(
        persisted_ref.expect_ok()["result"]["value"],
        proxy_credential
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_export_import_dry_run_conflicts_and_secret_rejection() {
    let source_dir = TempDir::new().unwrap();
    let _source_daemon = start_daemon(&source_dir, None).await;
    let ssh_secret = "exported-ssh-secret-value";
    let credential =
        import_credential(&source_dir, "ssh-password", "Export login", ssh_secret).await;
    let group = run_cli(
        &source_dir,
        &[
            "--json",
            "group",
            "create",
            "--name",
            "Prod",
            "--description",
            "Production",
        ],
        None,
    )
    .await;
    let group_id = group.result()["id"].as_str().unwrap().to_owned();
    let host1 = run_cli(
        &source_dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "h1",
            "--hostname",
            "127.0.0.1",
            "--port",
            "2222",
            "--username",
            "deploy",
            "--group",
            &group_id,
            "--tag",
            "prod",
            "--tag",
            "edge",
            "--credential-ref",
            &credential,
            "--description",
            "primary",
        ],
        None,
    )
    .await;
    let host1_id = host1.result()["id"].as_str().unwrap().to_owned();
    let host2 = run_cli(
        &source_dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "h2",
            "--hostname",
            "127.0.0.1",
            "--port",
            "2223",
            "--username",
            "deploy",
            "--group",
            &group_id,
            "--jump-host",
            &host1_id,
        ],
        None,
    )
    .await;
    let host2_id = host2.result()["id"].as_str().unwrap().to_owned();

    let export_path = source_dir.path().join("hosts.json");
    let exported = run_cli(
        &source_dir,
        &[
            "--json",
            "host",
            "export",
            "--output",
            export_path.to_str().unwrap(),
        ],
        None,
    )
    .await;
    assert_eq!(exported.code, Some(0), "stderr: {}", exported.stderr);
    let export_text = std::fs::read_to_string(&export_path).unwrap();
    let document: Value = serde_json::from_str(&export_text).unwrap();
    assert_eq!(document["format"], "skein.hosts");
    assert_eq!(document["version"], 1);
    assert!(
        document["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["name"] == "Prod")
    );
    assert_eq!(document["hosts"].as_array().unwrap().len(), 2);
    let exported_h1 = document["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["name"] == "h1")
        .unwrap();
    assert_eq!(exported_h1["credential_ref"], credential);
    assert_eq!(exported_h1["tags"], serde_json::json!(["prod", "edge"]));
    assert!(!export_text.contains(ssh_secret));
    assert_secret_absent_in_tree(source_dir.path(), ssh_secret.as_bytes());

    let target_dir = TempDir::new().unwrap();
    let _target_daemon = start_daemon(&target_dir, None).await;
    let target_export = target_dir.path().join("hosts.json");
    std::fs::copy(&export_path, &target_export).unwrap();

    let dry_run = run_cli(
        &target_dir,
        &[
            "--json",
            "--dry-run",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
        ],
        None,
    )
    .await;
    let preview = dry_run.expect_ok()["result"].clone();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["hosts_to_create"].as_array().unwrap().len(), 2);
    assert_eq!(preview["groups_to_create"], 1);
    assert!(
        preview["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "credential_missing")
    );
    let empty = run_cli(&target_dir, &["--json", "host", "list"], None).await;
    assert_eq!(empty.result()["total"], 0);

    let imported = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
        ],
        None,
    )
    .await;
    let imported_result = imported.expect_ok()["result"].clone();
    assert_eq!(imported_result["groups_created"], 1);
    assert_eq!(
        imported_result["hosts_created"].as_array().unwrap().len(),
        2
    );
    assert!(
        imported_result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "credential_missing")
    );

    let imported_h1 = run_cli(&target_dir, &["--json", "host", "get", &host1_id], None).await;
    let imported_h1_value = imported_h1.result().clone();
    assert_eq!(imported_h1_value["name"], "h1");
    assert_eq!(imported_h1_value["group"]["name"], "Prod");
    assert_eq!(imported_h1_value["credential_ref"], credential);
    assert_eq!(
        imported_h1_value["tags"],
        serde_json::json!(["prod", "edge"])
    );
    let imported_h2 = run_cli(&target_dir, &["--json", "host", "get", &host2_id], None).await;
    assert_eq!(
        imported_h2.result()["jump_host_ids"],
        serde_json::json!([host1_id])
    );

    let conflict = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
        ],
        None,
    )
    .await;
    assert_eq!(conflict.code, Some(5));
    let conflict_error = &conflict.json.as_ref().unwrap()["error"];
    assert_eq!(conflict_error["code"], "conflict");
    assert!(
        conflict_error["details"]["conflicts"]
            .as_array()
            .unwrap()
            .len()
            >= 3
    );

    let skipped_dry = run_cli(
        &target_dir,
        &[
            "--json",
            "--dry-run",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
            "--conflict-policy",
            "skip",
        ],
        None,
    )
    .await;
    let skipped_preview = skipped_dry.expect_ok()["result"].clone();
    assert_eq!(
        skipped_preview["hosts_skipped"].as_array().unwrap().len(),
        2
    );
    assert_eq!(skipped_preview["would_fail"], false);
    let skipped = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
            "--conflict-policy",
            "skip",
        ],
        None,
    )
    .await;
    assert_eq!(
        skipped.expect_ok()["result"]["hosts_skipped"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let mut modified = document.clone();
    let modified_host = modified["hosts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|host| host["name"] == "h1")
        .unwrap();
    modified_host["description"] = json!("updated via import");
    let modified_path = target_dir.path().join("modified.json");
    std::fs::write(
        &modified_path,
        serde_json::to_string_pretty(&modified).unwrap(),
    )
    .unwrap();
    let overwritten = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            modified_path.to_str().unwrap(),
            "--allow-missing-credentials",
            "--conflict-policy",
            "overwrite",
        ],
        None,
    )
    .await;
    let overwritten_value = overwritten.expect_ok()["result"].clone();
    assert_eq!(
        overwritten_value["hosts_updated"].as_array().unwrap().len(),
        2
    );
    let updated_h1 = run_cli(&target_dir, &["--json", "host", "get", &host1_id], None).await;
    assert_eq!(updated_h1.result()["description"], "updated via import");

    let renamed = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            target_export.to_str().unwrap(),
            "--allow-missing-credentials",
            "--conflict-policy",
            "rename",
        ],
        None,
    )
    .await;
    let renamed_value = renamed.expect_ok()["result"].clone();
    assert_eq!(renamed_value["hosts_created"].as_array().unwrap().len(), 2);
    assert_eq!(renamed_value["hosts_renamed"].as_array().unwrap().len(), 2);

    let mut bad = document.clone();
    bad["hosts"][0]["password"] = json!("hunter2-import-secret");
    let bad_input = TempDir::new().unwrap();
    let bad_path = bad_input.path().join("bad.json");
    std::fs::write(&bad_path, serde_json::to_string_pretty(&bad).unwrap()).unwrap();
    let rejected = run_cli(
        &target_dir,
        &[
            "--json",
            "host",
            "import",
            bad_path.to_str().unwrap(),
            "--allow-missing-credentials",
        ],
        None,
    )
    .await;
    assert_eq!(rejected.code, Some(2));
    assert_eq!(
        rejected.json.as_ref().unwrap()["error"]["code"],
        "invalid_request"
    );
    assert!(!rejected.stdout.contains("hunter2-import-secret"));
    assert_secret_absent_in_tree(target_dir.path(), b"hunter2-import-secret");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_replay_retention_cli_cursor_and_gap_detection() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let group = run_cli(
        &dir,
        &["--json", "group", "create", "--name", "Replay"],
        None,
    )
    .await;
    let _ = group.expect_ok();
    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "replay-host",
            "--hostname",
            "127.0.0.1",
            "--username",
            "u",
        ],
        None,
    )
    .await;
    let _ = host.expect_ok();

    let paths = AppPaths::resolve(Some(dir.path()), None).unwrap();
    let client = IpcClient::connect(&paths, "replay-test").await.unwrap();
    let first_page = client
        .call(
            Request::new(methods::EVENT_REPLAY, json!({ "after_seq": 0, "limit": 1 })),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let first = first_page.result.clone().unwrap();
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["resync_required"], false);
    let first_last_seq = first["events"][0]["seq"].as_u64().unwrap();
    let second_page = client
        .call(
            Request::new(
                methods::EVENT_REPLAY,
                json!({ "after_seq": first_last_seq, "limit": 10 }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let second = second_page.result.unwrap();
    let second_events = second["events"].as_array().unwrap();
    assert!(!second_events.is_empty());
    assert!(second_events[0]["seq"].as_u64().unwrap() > first_last_seq);

    let set_retention = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "events.retention_max_rows",
            "100",
        ],
        None,
    )
    .await;
    let _ = set_retention.expect_ok();

    for batch_index in 0..2 {
        let count = if batch_index == 0 { 100 } else { 5 };
        let operations: Vec<Value> = (0..count)
            .map(|index| {
                json!({
                    "method": "host.create",
                    "params": {
                        "name": format!("bulk-{batch_index}-{index}"),
                        "hostname": "127.0.0.1",
                        "username": "u"
                    }
                })
            })
            .collect();
        let response = client
            .call(
                Request::new(methods::BATCH_EXECUTE, json!({ "operations": operations })),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        assert_eq!(response.result.unwrap()["failed"], 0);
    }

    let pruned = client
        .call(
            Request::new(
                methods::EVENT_REPLAY,
                json!({ "after_seq": 0, "limit": 10, "topics": ["host.*"] }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let pruned_value = pruned.result.unwrap();
    assert_eq!(pruned_value["resync_required"], true);
    let oldest = pruned_value["oldest_available_seq"].as_u64().unwrap();
    assert!(oldest > 1);
    assert_eq!(pruned_value["events"].as_array().unwrap().len(), 10);

    let cursor = (oldest - 1).to_string();
    let cli_events = run_cli(
        &dir,
        &[
            "--json",
            "events",
            "--after-seq",
            &cursor,
            "--limit",
            "3",
            "--topic",
            "host.*",
        ],
        None,
    )
    .await;
    assert_eq!(cli_events.code, Some(0), "stderr: {}", cli_events.stderr);
    let lines: Vec<Value> = cli_events
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3, "stdout: {}", cli_events.stdout);
    assert!(lines.iter().all(|event| event["topic"] == "host.created"));
    assert!(lines[0]["seq"].as_u64().unwrap() > oldest - 1);
    assert!(lines[0]["seq"].as_u64().unwrap() < lines[1]["seq"].as_u64().unwrap());

    let gap = run_cli(
        &dir,
        &[
            "--json",
            "events",
            "--after-seq",
            "0",
            "--limit",
            "1",
            "--topic",
            "host.*",
        ],
        None,
    )
    .await;
    assert_eq!(gap.code, Some(5));
    let gap_json = gap.json.as_ref().unwrap();
    assert_eq!(gap_json["error"]["code"], "conflict");
    assert_eq!(gap_json["error"]["details"]["resync_required"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_requests_and_connection_in_flight_backpressure() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let credential = import_credential(&dir, "ssh-password", "Concurrency", &server.password).await;
    let host_name = unique_name("conc-host");
    let port = server.port.to_string();
    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            &host_name,
            "--hostname",
            "127.0.0.1",
            "--port",
            &port,
            "--username",
            &server.username,
            "--known-hosts",
            server.known_hosts_path.to_str().unwrap(),
            "--host-key-policy",
            "accept_new",
            "--credential-ref",
            &credential,
        ],
        None,
    )
    .await;
    let host_id = host.result()["id"].as_str().unwrap().to_owned();

    let paths = AppPaths::resolve(Some(dir.path()), None).unwrap();
    let client = Arc::new(
        IpcClient::connect(&paths, "concurrency-test")
            .await
            .unwrap(),
    );

    let mut health_tasks = Vec::new();
    for _ in 0..120 {
        let client = client.clone();
        health_tasks.push(tokio::spawn(async move {
            client
                .call(
                    Request::new(methods::SYSTEM_HEALTH, json!({})),
                    Duration::from_secs(5),
                )
                .await
        }));
    }
    for task in health_tasks {
        let response = task.await.unwrap().unwrap();
        assert_eq!(response.result.unwrap()["status"], "ok");
    }

    let started = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--command",
            "sleep 5",
            "--no-wait",
        ],
        None,
    )
    .await;
    let operation_id = started.expect_ok()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let begin = Instant::now();
    let mut wait_tasks = Vec::new();
    for _ in 0..40 {
        let client = client.clone();
        let operation_id = operation_id.clone();
        wait_tasks.push(tokio::spawn(async move {
            client
                .call_raw(
                    Request::new(
                        methods::OPERATION_WAIT,
                        json!({ "id": operation_id, "timeout_ms": 250 }),
                    ),
                    Duration::from_secs(5),
                )
                .await
        }));
    }
    for task in wait_tasks {
        let response = task.await.unwrap().unwrap();
        assert!(!response.ok);
        assert_eq!(
            response.error.unwrap().code,
            ErrorCode::Timeout,
            "saturated connection must still return structured responses"
        );
    }
    assert!(
        begin.elapsed() < Duration::from_secs(4),
        "backpressured wait cohort took too long: {:?}",
        begin.elapsed()
    );
    let cancelled = run_cli(
        &dir,
        &["--json", "operation", "cancel", &operation_id],
        None,
    )
    .await;
    assert_eq!(cancelled.expect_ok()["result"]["status"], "cancelled");
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_ux_host_resolution_status_audit_settings_and_network_rendering() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;

    let shared_tag = unique_name("shared");
    let only_tag = unique_name("vps");
    let name_a = format!("VPS 192.0.2.10 {}", unique_name(""));
    let name_b = format!("VPS 192.0.2.11 {}", unique_name(""));
    let created_a = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            &name_a,
            "--hostname",
            "192.0.2.10",
            "--username",
            "root",
            "--tag",
            &shared_tag,
            "--tag",
            &only_tag,
        ],
        None,
    )
    .await;
    let host_a = created_a.result()["id"].as_str().unwrap().to_owned();
    let created_b = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            &name_b,
            "--hostname",
            "192.0.2.11",
            "--username",
            "root",
            "--tag",
            &shared_tag,
        ],
        None,
    )
    .await;
    let host_b = created_b.result()["id"].as_str().unwrap().to_owned();

    let bad_timeout = run_cli(&dir, &["--json", "--ipc-timeout-ms", "0", "status"], None).await;
    assert_eq!(bad_timeout.code, Some(2));
    assert_eq!(
        bad_timeout.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
    let quiet_json = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &name_a,
            "--command",
            "echo quiet-json",
            "--quiet",
        ],
        None,
    )
    .await;
    assert_eq!(quiet_json.code, Some(2));
    assert_eq!(
        quiet_json.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
    let quiet_detach = run_cli(
        &dir,
        &[
            "exec",
            "--host",
            &name_a,
            "--command",
            "echo quiet-detach",
            "--quiet",
            "--detach",
        ],
        None,
    )
    .await;
    assert_eq!(quiet_detach.code, Some(2));
    assert!(quiet_detach.stderr.contains("validation_failed"));

    let by_name = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "exec",
            "--host",
            &name_a,
            "--command",
            "echo name",
        ],
        None,
    )
    .await;
    assert_eq!(by_name.expect_ok()["result"]["host_id"], host_a);
    let by_hostname = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "exec",
            "--host",
            "192.0.2.10",
            "--command",
            "echo hostname",
        ],
        None,
    )
    .await;
    assert_eq!(by_hostname.expect_ok()["result"]["host_id"], host_a);
    let only_ref = format!("tag:{only_tag}");
    let by_tag = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "exec",
            "--host",
            &only_ref,
            "--command",
            "echo tag",
        ],
        None,
    )
    .await;
    assert_eq!(by_tag.expect_ok()["result"]["host_id"], host_a);

    let shared_ref = format!("tag:{shared_tag}");
    let ambiguous = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "exec",
            "--host",
            &shared_ref,
            "--command",
            "echo ambiguous",
        ],
        None,
    )
    .await;
    assert_eq!(ambiguous.code, Some(5));
    let ambiguous_json = ambiguous.json.as_ref().unwrap();
    let error = &ambiguous_json["error"];
    assert_eq!(error["code"], "conflict");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains(&host_a), "{message}");
    assert!(message.contains(&host_b), "{message}");
    assert!(message.contains("Use a host ID"), "{message}");
    assert_eq!(error["details"]["candidates"].as_array().unwrap().len(), 2);

    let multi = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "exec",
            "--hosts",
            &shared_ref,
            "--command",
            "echo multi",
        ],
        None,
    )
    .await;
    let multi_value = multi.expect_ok();
    let results = multi_value["result"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for result in results {
        assert_eq!(result["ok"], true);
        assert_eq!(result["preview"]["dry_run"], true);
    }

    let exported = run_cli(&dir, &["--json", "host", "export", "--host", &name_a], None).await;
    let exported_hosts = exported.expect_ok()["result"]["hosts"].as_array().unwrap();
    assert_eq!(exported_hosts.len(), 1);
    assert_eq!(exported_hosts[0]["id"], host_a);

    let endpoint = AppPaths::resolve(Some(dir.path()), None)
        .unwrap()
        .endpoint
        .display();
    let status = run_cli(&dir, &["--json", "status"], None).await;
    let status_value = status.expect_ok();
    assert_eq!(status_value["result"]["endpoint"], endpoint);
    assert_eq!(status_value["result"]["status"], "ok");
    assert_eq!(status_value["result"]["hosts_total"], 2);
    assert_eq!(status_value["result"]["sessions_total"], 0);
    let health = run_cli(&dir, &["--json", "health"], None).await;
    assert_eq!(health.expect_ok()["result"]["endpoint"], endpoint);
    let health_text = run_cli(&dir, &["health"], None).await;
    assert_eq!(health_text.code, Some(0));
    assert!(
        health_text.stdout.contains("Endpoint:"),
        "{}",
        health_text.stdout
    );
    assert!(
        health_text.stdout.contains(&endpoint),
        "{}",
        health_text.stdout
    );
    let status_text = run_cli(&dir, &["status"], None).await;
    assert_eq!(status_text.code, Some(0));
    assert!(
        status_text.stdout.contains("Endpoint:"),
        "{}",
        status_text.stdout
    );
    assert!(
        status_text.stdout.contains("Hosts: 2"),
        "{}",
        status_text.stdout
    );
    assert!(
        status_text.stdout.contains("Sessions:"),
        "{}",
        status_text.stdout
    );

    let changed = run_cli(
        &dir,
        &[
            "--json",
            "settings",
            "set",
            "transfer.chunk_size_bytes",
            "65536",
        ],
        None,
    )
    .await;
    assert_eq!(changed.expect_ok()["result"]["value"], 65536);
    let shown = run_cli(
        &dir,
        &["--json", "settings", "show", "transfer.chunk_size_bytes"],
        None,
    )
    .await;
    assert_eq!(shown.expect_ok()["result"]["value"], 65536);

    let audit_json = run_cli(&dir, &["--json", "audit", "list", "--limit", "20"], None).await;
    let audit_items = audit_json.result()["items"].as_array().unwrap();
    assert!(!audit_items.is_empty());
    let audit_human = run_cli(&dir, &["audit", "list", "--limit", "20"], None).await;
    assert_eq!(audit_human.code, Some(0));
    let timestamp_token = audit_human
        .stdout
        .lines()
        .find(|line| line.contains("settings.set"))
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("audit row with timestamp");
    assert!(
        timestamp_token.ends_with("+00:00") || timestamp_token.ends_with('Z'),
        "timestamp was truncated: {timestamp_token}"
    );
    assert!(!timestamp_token.contains('…'));

    let network_text = run_cli(&dir, &["network", "status"], None).await;
    assert_eq!(
        network_text.code,
        Some(0),
        "stderr: {}",
        network_text.stderr
    );
    assert!(
        network_text.stdout.contains("Network:"),
        "{}",
        network_text.stdout
    );
    assert!(
        network_text.stdout.contains("runtime:"),
        "{}",
        network_text.stdout
    );
    assert!(
        network_text.stdout.contains("seq:"),
        "{}",
        network_text.stdout
    );
    assert!(!network_text.stdout.trim_start().starts_with('{'));
    let network_json = run_cli(&dir, &["--json", "network", "status"], None).await;
    let snapshot = network_json.result();
    assert!(snapshot.get("runtime").is_some());
    assert!(snapshot.get("seq").is_some());

    let test_host_name = unique_name("host-test");
    let test_host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            &test_host_name,
            "--hostname",
            "127.0.0.1",
            "--port",
            "1",
            "--username",
            "root",
            "--connect-timeout-ms",
            "1000",
        ],
        None,
    )
    .await;
    let test_host_id = test_host.result()["id"].as_str().unwrap().to_owned();
    let host_test = run_cli(&dir, &["--json", "host", "test", &test_host_id], None).await;
    let test_operation = host_test.expect_ok()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let invalid_logs = run_cli(
        &dir,
        &["--json", "operation", "logs", &test_operation],
        None,
    )
    .await;
    assert_eq!(invalid_logs.code, Some(2));
    assert_eq!(
        invalid_logs.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
}
