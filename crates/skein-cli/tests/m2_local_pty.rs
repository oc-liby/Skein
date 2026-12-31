mod support;

use std::time::{Duration, Instant};

use serde_json::Value;
use skein_ipc::IpcClient;
use skein_types::EventEnvelope;
use support::{CliResult, run_cli, start_daemon};
use tempfile::TempDir;
use tokio::sync::broadcast;

async fn run_cli_owned(dir: &TempDir, args: &[String], stdin: Option<&str>) -> CliResult {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(dir, &refs, stdin).await
}

async fn wait_status(dir: &TempDir, session_id: &str, expected: &str, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let result = run_cli(dir, &["--json", "session", "get", session_id], None).await;
        let session = result.result().clone();
        if session["status"] == expected {
            return session;
        }
        if Instant::now() >= deadline {
            panic!("session {session_id} did not reach {expected}; last={session}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_read_contains(
    dir: &TempDir,
    session_id: &str,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    let mut offset = 0_u64;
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
        offset = value["next_offset"].as_u64().unwrap();
        captured.push_str(value["data"].as_str().unwrap());
        if captured.contains(needle) {
            return captured;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {needle:?} in session {session_id}; captured={captured:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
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

fn explicit_command(marker: &str) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        (
            "cmd.exe".to_owned(),
            vec!["/C".to_owned(), format!("echo {marker}")],
        )
    }
    #[cfg(not(windows))]
    {
        (
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), format!("printf '%s\\n' {marker}")],
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_pty_explicit_command_idempotency_audit_and_cleanup() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;
    let client = IpcClient::connect(&daemon.paths, "m2-local-pty-explicit")
        .await
        .unwrap();
    let (_subscription, mut event_rx) = client
        .subscribe_events(vec!["session.*".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();

    let dry = run_cli(
        &dir,
        &["--json", "--dry-run", "session", "open", "--local"],
        None,
    )
    .await;
    let dry_session = dry.result().clone();
    assert_eq!(dry_session["kind"], "local");
    assert_eq!(dry_session["status"], "created");
    assert!(dry_session.get("host_id").is_none());
    assert!(!dry_session["shell"].as_str().unwrap().is_empty());
    let empty = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(empty.result()["items"].as_array().unwrap().is_empty());

    let marker = format!("SKEIN_LOCAL_PTY_{}", std::process::id());
    let (shell, shell_args) = explicit_command(&marker);
    let mut open_args = vec![
        "--json".to_owned(),
        "--idempotency-key".to_owned(),
        "local-open-explicit".to_owned(),
        "session".to_owned(),
        "open".to_owned(),
        "--local".to_owned(),
        "--shell".to_owned(),
        shell.clone(),
        "--".to_owned(),
    ];
    open_args.extend(shell_args);

    let opened = run_cli_owned(&dir, &open_args, None).await;
    let opened_value = opened.expect_ok().clone();
    let session = opened_value["result"].clone();
    assert_eq!(session["kind"], "local");
    assert_eq!(session["status"], "connected");
    assert_eq!(session["shell"], shell);
    assert!(session.get("host_id").is_none());
    assert!(session.get("credential_ref").is_none());
    assert!(session.get("host_key_fingerprint").is_none());
    let session_id = session["id"].as_str().unwrap().to_owned();

    let replayed = run_cli_owned(&dir, &open_args, None).await;
    let replayed_value = replayed.expect_ok().clone();
    assert_eq!(replayed_value["result"]["id"], session_id);
    assert_eq!(replayed_value["meta"]["idempotent_replay"], true);

    wait_read_contains(&dir, &session_id, &marker, Duration::from_secs(15)).await;
    let closed = wait_status(&dir, &session_id, "closed", Duration::from_secs(15)).await;
    assert_eq!(closed["kind"], "local");
    assert!(closed["closed_at"].is_string());
    assert!(closed.get("last_error").is_none());

    let events = drain_events(&mut event_rx).await;
    let status_events: Vec<_> = events
        .iter()
        .filter(|event| event.topic == "session.status")
        .collect();
    assert!(status_events.iter().all(|event| !event.ephemeral));
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["kind"] == "local"
            && event.payload["session"]["status"] == "connected"
            && event.payload["reason"] == "opened"
    }));
    assert!(status_events.iter().any(|event| {
        event.payload["session"]["id"] == session_id
            && event.payload["session"]["status"] == "closed"
            && event.payload["reason"] == "shell_exit"
    }));
    let output_events: Vec<_> = events
        .iter()
        .filter(|event| event.topic == "session.output")
        .collect();
    assert!(!output_events.is_empty());
    assert!(output_events.iter().all(|event| event.ephemeral));
    assert!(output_events.iter().any(|event| {
        event.payload["data"]
            .as_str()
            .unwrap_or("")
            .contains(&marker)
    }));

    let audit = run_cli(
        &dir,
        &[
            "--json",
            "audit",
            "list",
            "--method",
            "session.open",
            "--limit",
            "50",
        ],
        None,
    )
    .await;
    let audit_items = audit.expect_ok()["result"]["items"]
        .as_array()
        .unwrap()
        .clone();
    let open_entry = audit_items
        .iter()
        .find(|entry| entry["details"]["shell"] == shell)
        .expect("session.open audit entry for local shell");
    assert_eq!(open_entry["details"]["kind"], "local");
    assert!(open_entry["details"]["host_id"].is_null());
    assert_eq!(open_entry["details"]["shell"], shell);

    let closed_result = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(closed_result.result()["status"], "closed");
    let after_close = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(after_close.result()["items"].as_array().unwrap().is_empty());
    let missing = run_cli(&dir, &["--json", "session", "get", &session_id], None).await;
    assert_eq!(missing.code, Some(3));
    assert_eq!(missing.json.as_ref().unwrap()["error"]["code"], "not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_pty_interactive_input_resize_and_channel_rejections() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;
    let client = IpcClient::connect(&daemon.paths, "m2-local-pty-interactive")
        .await
        .unwrap();
    let (_subscription, mut event_rx) = client
        .subscribe_events(vec!["session.*".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };

    let opened = run_cli(
        &dir,
        &[
            "--json", "session", "open", "--local", "--shell", shell, "--cols", "80", "--rows",
            "24",
        ],
        None,
    )
    .await;
    let session = opened.result().clone();
    let session_id = session["id"].as_str().unwrap().to_owned();
    assert_eq!(session["kind"], "local");
    assert_eq!(session["cols"], 80);
    assert_eq!(session["rows"], 24);

    let (command, marker) = if cfg!(windows) {
        ("echo LOCAL_^PTY_OK\r\n", "LOCAL_PTY_OK")
    } else {
        ("printf 'LOCAL_%s\\n' PTY_OK\n", "LOCAL_PTY_OK")
    };
    let sent = run_cli(
        &dir,
        &["--json", "session", "send", &session_id, "--data", command],
        None,
    )
    .await;
    assert_eq!(sent.result()["sent"], true);
    wait_read_contains(&dir, &session_id, marker, Duration::from_secs(15)).await;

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
    let events = drain_events(&mut event_rx).await;
    assert!(events.iter().any(|event| {
        event.topic == "session.resized"
            && event.resource_id.as_deref() == Some(session_id.as_str())
            && event.payload["cols"] == 100
            && event.payload["rows"] == 30
    }));

    let exec = run_cli(
        &dir,
        &[
            "--json",
            "exec",
            "--session",
            &session_id,
            "--command",
            "echo rejected",
        ],
        None,
    )
    .await;
    assert_eq!(exec.code, Some(2));
    let exec_json = exec.json.as_ref().unwrap();
    assert_eq!(exec_json["error"]["code"], "invalid_request");
    assert!(
        exec_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("local shell")
    );

    let local_file = dir.path().join("sftp-local.txt");
    std::fs::write(&local_file, "local shell has no SFTP").unwrap();
    let sftp = run_cli(
        &dir,
        &[
            "--json",
            "sftp",
            "put",
            "--session",
            &session_id,
            local_file.to_str().unwrap(),
            "/tmp/skein-local-sftp.txt",
            "--no-wait",
        ],
        None,
    )
    .await;
    assert_eq!(sftp.code, Some(2));
    assert_eq!(
        sftp.json.as_ref().unwrap()["error"]["code"],
        "invalid_request"
    );
    let sftp_list = run_cli(
        &dir,
        &["--json", "sftp", "ls", "--session", &session_id, "/tmp"],
        None,
    )
    .await;
    assert_eq!(sftp_list.code, Some(2));
    assert_eq!(
        sftp_list.json.as_ref().unwrap()["error"]["code"],
        "invalid_request"
    );

    let exit = if cfg!(windows) { "exit\r\n" } else { "exit\n" };
    let sent_exit = run_cli(
        &dir,
        &["--json", "session", "send", &session_id, "--data", exit],
        None,
    )
    .await;
    assert_eq!(sent_exit.result()["sent"], true);
    wait_status(&dir, &session_id, "closed", Duration::from_secs(15)).await;
    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(closed.result()["status"], "closed");
    let list = run_cli(&dir, &["--json", "session", "list"], None).await;
    assert!(list.result()["items"].as_array().unwrap().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_read_strip_ansi_keeps_next_offset_and_prints_hint() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let opened = run_cli(
        &dir,
        &["--json", "session", "open", "--local", "--shell", "/bin/sh"],
        None,
    )
    .await;
    let session_id = opened.result()["id"].as_str().unwrap().to_owned();
    let sent = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "send",
            &session_id,
            "--data",
            "printf '\\033[31mred\\033[0m\\n'\n",
        ],
        None,
    )
    .await;
    sent.expect_ok();
    let captured = wait_read_contains(&dir, &session_id, "red", Duration::from_secs(10)).await;
    assert!(captured.contains("\u{1b}[31m"), "captured: {captured:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let raw = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "read",
            &session_id,
            "--offset",
            "0",
            "--max-bytes",
            "65536",
        ],
        None,
    )
    .await;
    let raw_value = raw.result().clone();
    let stripped = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "read",
            &session_id,
            "--offset",
            "0",
            "--max-bytes",
            "65536",
            "--strip-ansi",
        ],
        None,
    )
    .await;
    let stripped_value = stripped.result().clone();
    let stripped_data = stripped_value["data"].as_str().unwrap();
    assert!(!stripped_data.contains('\u{1b}'), "{stripped_data:?}");
    assert!(stripped_data.contains("red"), "{stripped_data:?}");
    assert_eq!(stripped_value["next_offset"], raw_value["next_offset"]);
    assert!(stripped_value["bytes"].as_u64().unwrap() < raw_value["bytes"].as_u64().unwrap());

    let human = run_cli(
        &dir,
        &[
            "session",
            "read",
            &session_id,
            "--offset",
            "0",
            "--max-bytes",
            "65536",
            "--strip-ansi",
        ],
        None,
    )
    .await;
    assert_eq!(human.code, Some(0));
    assert!(!human.stdout.contains('\u{1b}'), "{:?}", human.stdout);
    assert!(human.stdout.contains("red"), "{:?}", human.stdout);
    assert!(
        human.stderr.contains("next_offset:"),
        "stderr: {}",
        human.stderr
    );
    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    closed.expect_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_pty_default_shell_and_validation() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;

    let missing = dir.path().join("missing-cwd");
    let invalid_cwd = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "open",
            "--local",
            "--cwd",
            missing.to_str().unwrap(),
        ],
        None,
    )
    .await;
    assert_eq!(invalid_cwd.code, Some(2));
    assert_eq!(
        invalid_cwd.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let file_cwd = dir.path().join("not-a-directory");
    std::fs::write(&file_cwd, "x").unwrap();
    let file_cwd_result = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "open",
            "--local",
            "--cwd",
            file_cwd.to_str().unwrap(),
        ],
        None,
    )
    .await;
    assert_eq!(file_cwd_result.code, Some(2));
    assert_eq!(
        file_cwd_result.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let bad_encoding = run_cli(
        &dir,
        &[
            "--json",
            "session",
            "open",
            "--local",
            "--encoding",
            "no-such-encoding",
        ],
        None,
    )
    .await;
    assert_eq!(bad_encoding.code, Some(2));
    assert_eq!(
        bad_encoding.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let conflict = run_cli(
        &dir,
        &[
            "session",
            "open",
            "host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "--local",
        ],
        None,
    )
    .await;
    assert_eq!(conflict.code, Some(2));

    let opened = run_cli(&dir, &["--json", "session", "open", "--local"], None).await;
    let session = opened.result().clone();
    assert_eq!(session["kind"], "local");
    assert_eq!(session["encoding"], "utf-8");
    if cfg!(windows) {
        assert_eq!(session["shell"], "powershell.exe");
    } else {
        assert!(!session["shell"].as_str().unwrap().is_empty());
    }
    let session_id = session["id"].as_str().unwrap().to_owned();

    let (command, marker, exit) = if cfg!(windows) {
        (
            "Write-Output ('SKEIN_' + 'DEFAULT_OK')\r\n",
            "SKEIN_DEFAULT_OK",
            "exit\r\n",
        )
    } else {
        (
            "printf 'SKEIN_%s\\n' DEFAULT_OK\n",
            "SKEIN_DEFAULT_OK",
            "exit\n",
        )
    };
    let sent = run_cli(
        &dir,
        &["--json", "session", "send", &session_id, "--data", command],
        None,
    )
    .await;
    assert_eq!(sent.result()["sent"], true);
    wait_read_contains(&dir, &session_id, marker, Duration::from_secs(20)).await;

    let sent_exit = run_cli(
        &dir,
        &["--json", "session", "send", &session_id, "--data", exit],
        None,
    )
    .await;
    assert_eq!(sent_exit.result()["sent"], true);
    wait_status(&dir, &session_id, "closed", Duration::from_secs(15)).await;
    let closed = run_cli(&dir, &["--json", "session", "close", &session_id], None).await;
    assert_eq!(closed.result()["status"], "closed");
}
