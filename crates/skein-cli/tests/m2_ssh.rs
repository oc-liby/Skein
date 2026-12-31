#![cfg(target_os = "linux")]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use skein_ipc::IpcClient;
use skein_types::EventEnvelope;
use support::{
    CliResult, TestSshAgent, TestSshServer, assert_secret_absent_in_tree, run_cli, start_daemon,
    unique_name,
};
use tempfile::TempDir;
use tokio::sync::broadcast;

async fn run_cli_strings(dir: &TempDir, args: &[String], stdin: Option<&str>) -> CliResult {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(dir, &refs, stdin).await
}

async fn import_password(dir: &TempDir, label: &str, password: &str) -> String {
    let result = run_cli(
        dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-password",
            "--label",
            label,
        ],
        Some(password),
    )
    .await;
    result.result()["id"].as_str().unwrap().to_owned()
}

async fn create_host(
    dir: &TempDir,
    server: &TestSshServer,
    name: &str,
    credential_ref: Option<&str>,
    known_hosts_path: Option<&Path>,
    host_key_policy: &str,
    extra_args: &[&str],
) -> String {
    let known_hosts = known_hosts_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| server.known_hosts_path.clone());
    let mut args = vec![
        "--json".to_owned(),
        "host".to_owned(),
        "create".to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        "--hostname".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        server.port.to_string(),
        "--username".to_owned(),
        server.username.clone(),
        "--known-hosts".to_owned(),
        known_hosts.display().to_string(),
        "--host-key-policy".to_owned(),
        host_key_policy.to_owned(),
        "--connect-timeout-ms".to_owned(),
        "5000".to_owned(),
        "--keepalive-interval-s".to_owned(),
        "5".to_owned(),
        "--keepalive-max-misses".to_owned(),
        "2".to_owned(),
        "--reconnect-max-attempts".to_owned(),
        "20".to_owned(),
        "--reconnect-initial-delay-ms".to_owned(),
        "100".to_owned(),
        "--reconnect-max-delay-ms".to_owned(),
        "200".to_owned(),
    ];
    if let Some(credential_ref) = credential_ref {
        args.push("--credential-ref".to_owned());
        args.push(credential_ref.to_owned());
    }
    args.extend(extra_args.iter().map(|value| (*value).to_owned()));
    let result = run_cli_strings(dir, &args, None).await;
    result.result()["id"].as_str().unwrap().to_owned()
}

async fn wait_for_operation(
    dir: &TempDir,
    operation_id: &str,
    timeout_ms: &str,
) -> serde_json::Value {
    let result = run_cli(
        dir,
        &[
            "--json",
            "operation",
            "wait",
            operation_id,
            "--wait-timeout-ms",
            timeout_ms,
        ],
        None,
    )
    .await;
    result.result().clone()
}

async fn poll_session_read(
    dir: &TempDir,
    session_id: &str,
    offset: &mut u64,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    let mut captured = String::new();
    loop {
        let offset_text = offset.to_string();
        let read = run_cli(
            dir,
            &[
                "--json",
                "session",
                "read",
                session_id,
                "--offset",
                &offset_text,
                "--max-bytes",
                "65536",
            ],
            None,
        )
        .await;
        let value = read.result();
        *offset = value["next_offset"].as_u64().unwrap();
        captured.push_str(value["data"].as_str().unwrap());
        if captured.contains(needle) {
            return captured;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {needle:?} in session {session_id}; captured={captured:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_read_contains(
    dir: &TempDir,
    session_id: &str,
    needle: &str,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let read = run_cli(
            dir,
            &[
                "--json",
                "session",
                "read",
                session_id,
                "--max-bytes",
                "65536",
            ],
            None,
        )
        .await;
        let value = read.result().clone();
        if value["data"].as_str().unwrap().contains(needle) {
            return value;
        }
        if Instant::now() >= deadline {
            panic_needing(needle, &value);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn panic_needing(needle: &str, value: &Value) -> ! {
    panic!("timed out waiting for {needle:?}; last read: {value}");
}

async fn wait_session_status(
    dir: &TempDir,
    session_id: &str,
    expected: &str,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let response = run_cli(dir, &["--json", "session", "get", session_id], None).await;
        if let Some(value) = response
            .json
            .as_ref()
            .and_then(|body| body.get("result"))
            .cloned()
            && value["status"] == expected
        {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("session {session_id} did not reach status {expected}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn drain_events(receiver: &mut broadcast::Receiver<EventEnvelope>) -> Vec<EventEnvelope> {
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut events = Vec::new();
    loop {
        match receiver.try_recv() {
            Ok(event) => events.push(event),
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    events
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn password_exec_structured_output_async_cancel_timeout_and_truncation() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let credential = import_password(&dir, "SSH password", &server.password).await;
    let host_id = create_host(
        &dir,
        &server,
        "Password host",
        Some(&credential),
        None,
        "accept_new",
        &[
            "--ssh-kex",
            "curve25519-sha256",
            "--ssh-cipher",
            "chacha20-poly1305@openssh.com",
            "--ssh-mac",
            "hmac-sha2-256-etm@openssh.com",
            "--ssh-host-key",
            "ssh-ed25519",
        ],
    )
    .await;

    let exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--command",
            "printf 'stdout-value'; printf 'stderr-value' >&2; exit 7",
        ],
        None,
    )
    .await;
    assert_eq!(
        exec.code,
        Some(7),
        "remote exit status must be mirrored by exec\nstdout: {}\nstderr: {}",
        exec.stdout,
        exec.stderr
    );
    let exec_json = exec.json.as_ref().expect("expected JSON output");
    assert_eq!(exec_json["ok"], true);
    let exec_value = exec_json;
    assert!(
        exec_value["operation_id"]
            .as_str()
            .unwrap()
            .starts_with("op_")
    );
    let operation = &exec_value["result"];
    assert_eq!(operation["kind"], "exec");
    assert_eq!(operation["status"], "succeeded");
    let result = &operation["result"];
    assert_eq!(result["exit_status"], 7);
    assert_eq!(result["stdout"], "stdout-value");
    assert_eq!(result["stderr"], "stderr-value");
    assert_eq!(result["stdout_bytes"], 12);
    assert_eq!(result["stderr_bytes"], 12);
    assert_eq!(result["stdout_truncated"], false);
    assert_eq!(result["stderr_truncated"], false);
    assert_eq!(result["truncated"], false);
    assert!(result["duration_ms"].as_u64().is_some());
    assert!(!exec.stdout.contains(&server.password));
    assert!(!exec.stderr.contains(&server.password));

    let quiet = run_cli(
        &dir,
        &[
            "exec",
            "--host",
            &host_id,
            "--command",
            "printf quiet-out; printf quiet-err >&2; exit 4",
            "--quiet",
        ],
        None,
    )
    .await;
    assert_eq!(quiet.code, Some(4));
    assert_eq!(quiet.stdout, "quiet-out");
    assert_eq!(quiet.stderr, "quiet-err");

    let raw = run_cli(
        &dir,
        &[
            "exec",
            "--host",
            &host_id,
            "--command",
            "printf raw-output",
            "--raw",
        ],
        None,
    )
    .await;
    assert_eq!(raw.code, Some(0));
    assert_eq!(raw.stdout, "raw-output");
    assert!(raw.stderr.is_empty());

    let escaped = run_cli(
        &dir,
        &[
            "exec",
            "--host",
            &host_id,
            "--shell-escape",
            "--",
            "printf",
            "%s\\n",
            "hello world",
        ],
        None,
    )
    .await;
    assert_eq!(escaped.code, Some(0), "stderr: {}", escaped.stderr);
    assert!(escaped.stdout.contains("hello world"), "{}", escaped.stdout);

    let idempotent_args = [
        "--json",
        "--idempotency-key",
        "exec-idempotent-1",
        "exec",
        "--host",
        &host_id,
        "--command",
        "printf idempotent-exec",
    ];
    let idem_first = run_cli(&dir, &idempotent_args, None).await;
    let first_operation_id = idem_first.expect_ok()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let idem_replay = run_cli(&dir, &idempotent_args, None).await;
    let idem_value = idem_replay.expect_ok();
    assert_eq!(idem_value["operation_id"], first_operation_id);
    assert_eq!(idem_value["meta"]["idempotent_replay"], true);
    let replayed_operation = wait_for_operation(&dir, &first_operation_id, "3000").await;
    assert_eq!(replayed_operation["status"], "succeeded");
    assert_eq!(replayed_operation["result"]["stdout"], "idempotent-exec");

    let known_hosts = std::fs::read_to_string(&server.known_hosts_path).unwrap();
    assert!(known_hosts.contains(&format!("[127.0.0.1]:{}", server.port)));

    let async_exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--detach",
            "--command",
            "sleep 30",
        ],
        None,
    )
    .await;
    let async_value = async_exec.expect_ok();
    let operation_id = async_value["operation_id"].as_str().unwrap().to_owned();
    let still_running = run_cli(
        &dir,
        &[
            "--json",
            "operation",
            "wait",
            &operation_id,
            "--wait-timeout-ms",
            "150",
        ],
        None,
    )
    .await;
    assert_eq!(still_running.code, Some(7));
    assert_eq!(
        still_running.json.as_ref().unwrap()["error"]["code"],
        "timeout"
    );
    let cancelled = run_cli(&dir, &["--json", "operation", "kill", &operation_id], None).await;
    assert_eq!(cancelled.result()["status"], "cancelled");
    let final_operation = wait_for_operation(&dir, &operation_id, "3000").await;
    assert_eq!(final_operation["status"], "cancelled");

    let detached = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--detach",
            "--command",
            "printf detached-output",
        ],
        None,
    )
    .await;
    let detached_id = detached.expect_ok()["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let detached_final = wait_for_operation(&dir, &detached_id, "3000").await;
    assert_eq!(detached_final["status"], "succeeded");
    let logs = run_cli(&dir, &["operation", "logs", &detached_id], None).await;
    assert_eq!(logs.code, Some(0));
    assert_eq!(logs.stdout, "detached-output");
    assert!(logs.stderr.is_empty(), "stderr: {}", logs.stderr);
    let logs_json = run_cli(&dir, &["--json", "operation", "logs", &detached_id], None).await;
    assert_eq!(
        logs_json.expect_ok()["result"]["result"]["stdout"],
        "detached-output"
    );

    let started = Instant::now();
    let timed_out = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--exec-timeout-ms",
            "300",
            "--wait-timeout-ms",
            "5000",
            "--command",
            "sleep 30",
        ],
        None,
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "timed-out exec should terminate promptly"
    );
    assert_eq!(
        timed_out.code,
        Some(7),
        "timeout must use existing exit code 7"
    );
    let timed_out_json = timed_out.json.as_ref().expect("expected JSON output");
    assert_eq!(timed_out_json["ok"], true);
    let timed_out_value = timed_out_json;
    let timed_out_operation = &timed_out_value["result"];
    assert_eq!(timed_out_operation["status"], "failed");
    assert_eq!(timed_out_operation["error"]["code"], "timeout");

    let truncated = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--max-output-bytes",
            "1024",
            "--command",
            "yes x | head -c 4096",
        ],
        None,
    )
    .await;
    let truncated_value = truncated.expect_ok();
    let truncated_result = &truncated_value["result"]["result"];
    assert_eq!(truncated_result["stdout_truncated"], true);
    assert_eq!(truncated_result["stderr_truncated"], false);
    assert_eq!(truncated_result["truncated"], true);
    assert_eq!(truncated_result["stdout_bytes"], 4096);
    assert_eq!(truncated_result["stdout"].as_str().unwrap().len(), 1024);

    let batch_tag = unique_name("batch");
    let host_a = create_host(
        &dir,
        &server,
        "Batch host A",
        Some(&credential),
        None,
        "accept_new",
        &["--tag", &batch_tag],
    )
    .await;
    let host_b = create_host(
        &dir,
        &server,
        "Batch host B",
        Some(&credential),
        None,
        "accept_new",
        &["--tag", &batch_tag],
    )
    .await;
    let hosts_ref = format!("tag:{batch_tag}");
    let multi = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--hosts",
            &hosts_ref,
            "--command",
            "printf multi-ok",
        ],
        None,
    )
    .await;
    assert_eq!(multi.code, Some(0), "stderr: {}", multi.stderr);
    let multi_value = multi.expect_ok();
    assert_eq!(multi_value["result"]["ok"], true);
    let results = multi_value["result"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for result in results {
        assert_eq!(result["ok"], true, "{result:#}");
        assert_eq!(result["operation"]["result"]["stdout"], "multi-ok");
    }
    let human = run_cli(
        &dir,
        &[
            "exec",
            "--hosts",
            &hosts_ref,
            "--command",
            "printf multi-human",
        ],
        None,
    )
    .await;
    assert_eq!(human.code, Some(0), "stderr: {}", human.stderr);
    assert!(
        human
            .stdout
            .contains(&format!("Host: {hosts_ref} ({host_a})")),
        "{}",
        human.stdout
    );
    assert!(
        human
            .stdout
            .contains(&format!("Host: {hosts_ref} ({host_b})")),
        "{}",
        human.stdout
    );
    assert_eq!(human.stdout.matches("multi-human").count(), 2);

    assert_secret_absent_in_tree(dir.path(), server.password.as_bytes());

    daemon.shutdown().await.unwrap();
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_returns_after_command_exits_with_detached_background_process() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let credential = import_password(&dir, "Background exec password", &server.password).await;
    let host_id = create_host(
        &dir,
        &server,
        "Background exec host",
        Some(&credential),
        None,
        "accept_new",
        &[],
    )
    .await;

    let started = Instant::now();
    let inherited_fd = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--wait-timeout-ms",
            "5000",
            "--command",
            "setsid nohup sleep 30 & echo inherited-fd",
        ],
        None,
    )
    .await;
    let inherited_value = inherited_fd.expect_ok();
    let inherited_operation = &inherited_value["result"];
    assert_eq!(inherited_operation["status"], "succeeded");
    assert_eq!(inherited_operation["result"]["stdout"], "inherited-fd\n");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "exec waited for a detached background process: {:?}",
        started.elapsed()
    );

    let redirected = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &host_id,
            "--wait-timeout-ms",
            "5000",
            "--command",
            "setsid nohup sleep 30 >/dev/null 2>&1 </dev/null & echo redirected",
        ],
        None,
    )
    .await;
    let redirected_value = redirected.expect_ok();
    let redirected_operation = &redirected_value["result"];
    assert_eq!(redirected_operation["status"], "succeeded");
    assert_eq!(redirected_operation["result"]["stdout"], "redirected\n");

    daemon.shutdown().await.unwrap();
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_connect_timeout_and_algorithm_config_validation() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let silent_server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
            if held.len() == 1 {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    });

    let port_text = port.to_string();
    let known_hosts = dir.path().join("timeout_known_hosts");
    let known_hosts_text = known_hosts.display().to_string();
    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Silent server",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port_text,
            "--username",
            "nobody",
            "--known-hosts",
            &known_hosts_text,
            "--connect-timeout-ms",
            "500",
        ],
        None,
    )
    .await;
    let host_id = host.result()["id"].as_str().unwrap().to_owned();
    let started = Instant::now();
    let timed_out = run_cli(&dir, &["--json", "session", "open", &host_id], None).await;
    assert_eq!(timed_out.code, Some(7));
    assert_eq!(timed_out.json.as_ref().unwrap()["error"]["code"], "timeout");
    assert!(started.elapsed() < Duration::from_secs(4));

    for (flag, value, name) in [
        ("--ssh-kex", "not-a-real-kex", "Bad kex"),
        ("--ssh-cipher", "clear", "Bad cipher"),
        ("--ssh-mac", "none", "Bad mac"),
        ("--ssh-host-key", "not-a-real-key", "Bad host key alg"),
        ("--host-key-pin", "MD5:deadbeef", "Bad pin"),
    ] {
        let invalid = run_cli(
            &dir,
            &[
                "--json",
                "host",
                "create",
                "--name",
                name,
                "--hostname",
                "127.0.0.1",
                "--username",
                "nobody",
                flag,
                value,
            ],
            None,
        )
        .await;
        assert_eq!(invalid.code, Some(2), "case {flag}={value}");
        assert_eq!(
            invalid.json.as_ref().unwrap()["error"]["code"],
            "validation_failed"
        );
    }

    silent_server.abort();
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_key_encrypted_key_agent_and_bad_password_authentication() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let agent = TestSshAgent::start(&server.root, &server.client_key_path).await;
    let daemon = start_daemon(&dir, Some(agent.socket().to_path_buf())).await;

    let key_text = server.client_private_key();
    let key_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-private-key",
            "--label",
            "Deploy key",
        ],
        Some(&key_text),
    )
    .await;
    let key_metadata = key_import.result().clone();
    let key_credential = key_metadata["id"].as_str().unwrap().to_owned();
    assert_eq!(key_metadata["kind"], "ssh_private_key");
    assert!(
        key_metadata["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:")
    );
    assert!(!key_import.stdout.contains("OPENSSH PRIVATE KEY"));

    let key_host = create_host(
        &dir,
        &server,
        "Key host",
        Some(&key_credential),
        None,
        "accept_new",
        &[],
    )
    .await;
    let key_exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &key_host,
            "--command",
            "printf key-auth-ok",
        ],
        None,
    )
    .await;
    let key_exec_value = key_exec.expect_ok();
    assert_eq!(key_exec_value["result"]["status"], "succeeded");
    assert_eq!(key_exec_value["result"]["result"]["stdout"], "key-auth-ok");

    let agent_host = create_host(&dir, &server, "Agent host", None, None, "accept_new", &[]).await;
    let agent_exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &agent_host,
            "--command",
            "printf agent-auth-ok",
        ],
        None,
    )
    .await;
    let agent_exec_value = agent_exec.expect_ok();
    assert_eq!(agent_exec_value["result"]["status"], "succeeded");
    assert_eq!(
        agent_exec_value["result"]["result"]["stdout"],
        "agent-auth-ok"
    );

    let passphrase = format!("key-passphrase-{}", unique_name("p"));
    let encrypted_key_path = server.add_encrypted_client_key(&passphrase);
    let encrypted_key = std::fs::read_to_string(&encrypted_key_path).unwrap();
    let envelope = serde_json::json!({
        "private_key": encrypted_key,
        "passphrase": passphrase,
    })
    .to_string();
    let encrypted_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-private-key",
            "--label",
            "Encrypted key",
        ],
        Some(&envelope),
    )
    .await;
    let encrypted_metadata = encrypted_import.result().clone();
    let encrypted_credential = encrypted_metadata["id"].as_str().unwrap().to_owned();
    assert!(
        encrypted_metadata["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:")
    );
    assert!(!encrypted_import.stdout.contains(&passphrase));
    assert!(!encrypted_import.stdout.contains("OPENSSH PRIVATE KEY"));

    let encrypted_host = create_host(
        &dir,
        &server,
        "Encrypted key host",
        Some(&encrypted_credential),
        None,
        "accept_new",
        &[],
    )
    .await;
    let encrypted_exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--host",
            &encrypted_host,
            "--command",
            "printf encrypted-key-ok",
        ],
        None,
    )
    .await;
    let encrypted_exec_value = encrypted_exec.expect_ok();
    assert_eq!(encrypted_exec_value["result"]["status"], "succeeded");
    assert_eq!(
        encrypted_exec_value["result"]["result"]["stdout"],
        "encrypted-key-ok"
    );

    let wrong_password = format!("wrong-{}", unique_name("pw"));
    let wrong_credential = import_password(&dir, "Wrong password", &wrong_password).await;
    let wrong_host = create_host(
        &dir,
        &server,
        "Wrong password host",
        Some(&wrong_credential),
        Some(&server.root.join("wrong_known_hosts")),
        "accept_new",
        &[],
    )
    .await;
    let failed_open = run_cli(&dir, &["--json", "session", "open", &wrong_host], None).await;
    assert_eq!(failed_open.code, Some(4));
    let failed_json = failed_open.json.as_ref().unwrap();
    assert_eq!(failed_json["ok"], false);
    assert_eq!(failed_json["error"]["code"], "auth_failed");
    assert!(!failed_open.stdout.contains(&wrong_password));
    assert!(!failed_open.stderr.contains(&wrong_password));

    assert_secret_absent_in_tree(dir.path(), b"OPENSSH PRIVATE KEY");
    assert_secret_absent_in_tree(dir.path(), passphrase.as_bytes());
    assert_secret_absent_in_tree(dir.path(), wrong_password.as_bytes());

    daemon.shutdown().await.unwrap();
    agent.cleanup().await;
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_sessions_events_resize_encoding_ring_and_exec_on_session() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let key_text = server.client_private_key();
    let key_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-private-key",
            "--label",
            "PTY key",
        ],
        Some(&key_text),
    )
    .await;
    let key_credential = key_import.result()["id"].as_str().unwrap().to_owned();
    let host_id = create_host(
        &dir,
        &server,
        "PTY host",
        Some(&key_credential),
        None,
        "accept_new",
        &["--encoding", "utf-8"],
    )
    .await;

    let client = IpcClient::connect(&daemon.paths, "m2-pty-events")
        .await
        .unwrap();
    let (_subscription, mut event_rx) = client
        .subscribe_events(vec!["session.*".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();

    let dry_open = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "session",
            "open",
            &host_id,
            "--cols",
            "80",
            "--rows",
            "24",
        ],
        None,
    )
    .await;
    let dry_session = dry_open.result().clone();
    assert_eq!(dry_session["status"], "created");
    assert!(dry_session["id"].as_str().unwrap().starts_with("ses_"));
    let empty_list = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(empty_list.result()["items"].as_array().unwrap().is_empty());

    let open_args = [
        "--json",
        "--idempotency-key",
        "pty-open-1",
        "session",
        "open",
        &host_id,
        "--cols",
        "80",
        "--rows",
        "24",
        "--buffer-bytes",
        "65536",
    ];
    let opened = run_cli(&dir, &open_args, None).await;
    let session_one = opened.result().clone();
    let session_id = session_one["id"].as_str().unwrap().to_owned();
    assert_eq!(session_one["status"], "connected");
    assert!(
        session_one["host_key_fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:")
    );
    let replayed = run_cli(&dir, &open_args, None).await;
    let replayed_value = replayed.expect_ok();
    assert_eq!(replayed_value["result"]["id"], session_id);
    assert_eq!(replayed_value["meta"]["idempotent_replay"], true);

    let sent = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "printf 'pty-marker-%s\\n' $((6*7))\n",
        ],
        None,
    )
    .await;
    assert_eq!(sent.result()["sent"], true);
    let mut offset = 0_u64;
    poll_session_read(
        &dir,
        &session_id,
        &mut offset,
        "pty-marker-42",
        Duration::from_secs(5),
    )
    .await;

    let resized = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "resize",
            &session_id,
            "--cols",
            "100",
            "--rows",
            "30",
        ],
        None,
    )
    .await;
    assert_eq!(resized.result()["cols"], 100);
    assert_eq!(resized.result()["rows"], 30);
    run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "stty size\n",
        ],
        None,
    )
    .await;
    poll_session_read(
        &dir,
        &session_id,
        &mut offset,
        "30 100",
        Duration::from_secs(5),
    )
    .await;

    let second_open = run_cli(
        &dir,
        &[
            "--json", "session", "open", &host_id, "--cols", "80", "--rows", "24",
        ],
        None,
    )
    .await;
    let second_id = second_open.result()["id"].as_str().unwrap().to_owned();
    run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &second_id,
            "--data",
            "printf 'second-only-marker\\n'\n",
        ],
        None,
    )
    .await;
    let mut second_offset = 0_u64;
    poll_session_read(
        &dir,
        &second_id,
        &mut second_offset,
        "second-only-marker",
        Duration::from_secs(5),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let offset_text = offset.to_string();
    let first_read = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "read",
            &session_id,
            "--offset",
            &offset_text,
            "--max-bytes",
            "65536",
        ],
        None,
    )
    .await;
    let first_data = first_read.result()["data"].as_str().unwrap();
    assert!(!first_data.contains("second-only-marker"));

    let session_exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--session",
            &session_id,
            "--command",
            "printf exec-on-session",
        ],
        None,
    )
    .await;
    let session_exec_value = session_exec.expect_ok();
    assert_eq!(session_exec_value["result"]["status"], "succeeded");
    assert_eq!(
        session_exec_value["result"]["result"]["stdout"],
        "exec-on-session"
    );
    let still_connected = run_cli(&dir, &["--json", "session", "get", &session_id], None).await;
    assert_eq!(still_connected.result()["status"], "connected");

    let gbk_open = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "open",
            &host_id,
            "--encoding",
            "gbk",
            "--buffer-bytes",
            "4096",
            "--cols",
            "120",
            "--rows",
            "40",
        ],
        None,
    )
    .await;
    let gbk_session = gbk_open.result().clone();
    let gbk_id = gbk_session["id"].as_str().unwrap().to_owned();
    assert_eq!(gbk_session["encoding"], "gbk");

    run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &gbk_id,
            "--data",
            "printf '\\304\\343\\272\\303\\n'\n",
        ],
        None,
    )
    .await;
    let mut gbk_offset = 0_u64;
    poll_session_read(
        &dir,
        &gbk_id,
        &mut gbk_offset,
        "你好",
        Duration::from_secs(5),
    )
    .await;

    run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &gbk_id,
            "--data",
            "i=0; while [ $i -lt 200 ]; do printf '0123456789abcdef0123456789abcdef'; i=$((i+1)); done; printf 'RINGEND\\n'\n",
        ],
        None,
    )
    .await;
    let ring_read = wait_read_contains(&dir, &gbk_id, "RINGEND", Duration::from_secs(5)).await;
    assert!(ring_read["oldest_offset"].as_u64().unwrap() > 0);
    assert!(ring_read["latest_offset"].as_u64().unwrap() > 4096);
    let partial = run_cli(
        &dir,
        &["--json", "session", "read", &gbk_id, "--max-bytes", "512"],
        None,
    )
    .await;
    assert_eq!(partial.result()["truncated"], true);
    let expired = run_cli(
        &dir,
        &["--json", "session", "read", &gbk_id, "--offset", "0"],
        None,
    )
    .await;
    assert_eq!(expired.code, Some(5));
    assert_eq!(expired.json.as_ref().unwrap()["error"]["code"], "conflict");
    assert!(
        expired.json.as_ref().unwrap()["error"]["details"]["oldest_offset"]
            .as_u64()
            .unwrap()
            > 0
    );

    for id in [&second_id, &session_id, &gbk_id] {
        let closed = run_cli(&dir, &["--json", "session", "close", id], None).await;
        assert_eq!(closed.result()["status"], "closed");
    }
    let final_list = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(final_list.result()["items"].as_array().unwrap().is_empty());

    let events = drain_events(&mut event_rx).await;
    let status_events: Vec<_> = events
        .iter()
        .filter(|event| event.topic == "session.status")
        .collect();
    assert!(!status_events.is_empty());
    assert!(status_events.iter().all(|event| !event.ephemeral));
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["status"] == "connected"
    }));
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["status"] == "closed"
    }));
    let output_events: Vec<_> = events
        .iter()
        .filter(|event| event.topic == "session.output")
        .collect();
    assert!(!output_events.is_empty());
    assert!(output_events.iter().all(|event| event.ephemeral));
    assert!(output_events.iter().all(|event| {
        event.payload["seq"].as_u64().is_some()
            && event.payload["offset"].as_u64().is_some()
            && event.payload["bytes"].as_u64().is_some()
            && event.payload["data"].is_string()
    }));
    assert!(output_events.iter().any(|event| {
        event.payload["data"]
            .as_str()
            .unwrap_or("")
            .contains("pty-marker-42")
    }));
    assert!(output_events.iter().any(|event| {
        event.resource_id.as_deref() == Some(gbk_id.as_str())
            && event.payload["data"]
                .as_str()
                .unwrap_or("")
                .contains("你好")
    }));
    assert!(!events.iter().any(|event| {
        serde_json::to_string(event)
            .unwrap()
            .contains("OPENSSH PRIVATE KEY")
    }));

    drop(client);
    daemon.shutdown().await.unwrap();
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_reconnect_and_host_key_policy_verification() {
    let mut server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let key_text = server.client_private_key();
    let key_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-private-key",
            "--label",
            "Reconnect key",
        ],
        Some(&key_text),
    )
    .await;
    let key_credential = key_import.result()["id"].as_str().unwrap().to_owned();
    let reconnect_host = create_host(
        &dir,
        &server,
        "Reconnect host",
        Some(&key_credential),
        None,
        "accept_new",
        &[],
    )
    .await;

    let client = IpcClient::connect(&daemon.paths, "m2-reconnect-events")
        .await
        .unwrap();
    let (_subscription, mut event_rx) = client
        .subscribe_events(vec!["session.status".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();

    let opened = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "open",
            &reconnect_host,
            "--cols",
            "80",
            "--rows",
            "24",
        ],
        None,
    )
    .await;
    let session_id = opened.result()["id"].as_str().unwrap().to_owned();
    wait_session_status(&dir, &session_id, "connected", Duration::from_secs(2)).await;

    server.stop_sshd().await;
    wait_session_status(&dir, &session_id, "reconnecting", Duration::from_secs(2)).await;
    server.restart_sshd().await;
    let recovered =
        wait_session_status(&dir, &session_id, "connected", Duration::from_secs(6)).await;
    assert!(
        recovered["reconnect_attempts"].as_u64().unwrap() >= 1,
        "session should record reconnect attempts: {recovered}"
    );

    run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "printf 'reconnect-ok\\n'\n",
        ],
        None,
    )
    .await;
    let mut offset = 0_u64;
    poll_session_read(
        &dir,
        &session_id,
        &mut offset,
        "reconnect-ok",
        Duration::from_secs(5),
    )
    .await;
    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(closed.result()["status"], "closed");

    let events = drain_events(&mut event_rx).await;
    let status_events: Vec<_> = events
        .iter()
        .filter(|event| event.topic == "session.status")
        .collect();
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["status"] == "reconnecting"
            && event.payload["reason"] == "SSH connection lost"
    }));
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["status"] == "connected"
            && event.payload["reason"] == "reconnected"
    }));

    let strict_host = create_host(
        &dir,
        &server,
        "Strict host",
        Some(&key_credential),
        Some(&server.root.join("strict_empty_known_hosts")),
        "strict",
        &[],
    )
    .await;
    let strict_result = run_cli(&dir, &["--json", "session", "open", &strict_host], None).await;
    assert_eq!(strict_result.code, Some(4));
    assert_eq!(
        strict_result.json.as_ref().unwrap()["error"]["code"],
        "host_key_unknown"
    );

    let wrong_pin = format!("SHA256:{}", "A".repeat(43));
    let bad_pin_host = create_host(
        &dir,
        &server,
        "Bad pin host",
        Some(&key_credential),
        Some(&server.root.join("bad_pin_known_hosts")),
        "accept_new",
        &["--host-key-pin", &wrong_pin],
    )
    .await;
    let bad_pin_result = run_cli(&dir, &["--json", "session", "open", &bad_pin_host], None).await;
    assert_eq!(bad_pin_result.code, Some(4));
    assert_eq!(
        bad_pin_result.json.as_ref().unwrap()["error"]["code"],
        "host_key_mismatch"
    );

    let fingerprint = server.host_key_fingerprint();
    let pinned_host = create_host(
        &dir,
        &server,
        "Pinned host",
        Some(&key_credential),
        Some(&server.root.join("pinned_known_hosts")),
        "strict",
        &["--host-key-pin", &fingerprint],
    )
    .await;
    let pinned_open = run_cli(&dir, &["--json", "session", "open", &pinned_host], None).await;
    let pinned_session = pinned_open.result()["id"].as_str().unwrap().to_owned();
    run_cli(&dir, &["--json", "session", "close", &pinned_session], None).await;

    server.replace_host_key_and_restart().await;
    let changed_result = run_cli(&dir, &["--json", "session", "open", &reconnect_host], None).await;
    assert_eq!(changed_result.code, Some(4));
    assert_eq!(
        changed_result.json.as_ref().unwrap()["error"]["code"],
        "host_key_mismatch"
    );

    drop(client);
    daemon.shutdown().await.unwrap();
    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_exhaustion_marks_session_failed_and_closeable() {
    let mut server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let key_text = server.client_private_key();
    let key_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-private-key",
            "--label",
            "Exhaustion key",
        ],
        Some(&key_text),
    )
    .await;
    let key_credential = key_import.result()["id"].as_str().unwrap().to_owned();
    let host_id = create_host(
        &dir,
        &server,
        "Exhaustion host",
        Some(&key_credential),
        None,
        "accept_new",
        &[],
    )
    .await;
    let updated = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &host_id,
            "--reconnect-max-attempts",
            "1",
            "--reconnect-initial-delay-ms",
            "50",
            "--reconnect-max-delay-ms",
            "50",
        ],
        None,
    )
    .await;
    assert_eq!(updated.result()["reconnect_max_attempts"], 1);

    let opened = run_cli(&dir, &["--json", "session", "open", &host_id], None).await;
    let session_id = opened.result()["id"].as_str().unwrap().to_owned();
    server.stop_sshd().await;
    let failed = wait_session_status(&dir, &session_id, "failed", Duration::from_secs(3)).await;
    assert!(failed["last_error"].as_str().is_some());

    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(closed.result()["status"], "closed");
    let list = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(list.result()["items"].as_array().unwrap().is_empty());

    daemon.shutdown().await.unwrap();
    server.cleanup().await;
}
