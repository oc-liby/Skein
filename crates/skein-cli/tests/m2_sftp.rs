#![cfg(target_os = "linux")]

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use skein_ipc::{AppPaths, IpcClient};
use support::{CliResult, TestSshServer, run_cli, start_daemon, unique_name};
use tempfile::TempDir;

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
    credential: &str,
) -> String {
    let args = vec![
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
        server.known_hosts_path.display().to_string(),
        "--host-key-policy".to_owned(),
        "accept_new".to_owned(),
        "--credential-ref".to_owned(),
        credential.to_owned(),
        "--connect-timeout-ms".to_owned(),
        "5000".to_owned(),
    ];
    run_cli_strings(dir, &args, None).await.result()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn pattern_bytes(len: usize) -> Vec<u8> {
    let mut state = 0x1234_5678_9abc_def0_u64;
    let mut output = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        output.push((state & 0xff) as u8);
    }
    output
}

async fn wait_operation_status(
    dir: &TempDir,
    operation_id: &str,
    expected: &str,
    timeout: Duration,
) -> serde_json::Value {
    let deadline = Instant::now() + timeout;
    loop {
        let response = run_cli(dir, &["--json", "operation", "get", operation_id], None).await;
        let operation = response.result().clone();
        if operation["status"] == expected {
            return operation;
        }
        if Instant::now() >= deadline {
            panic!("operation {operation_id} did not reach {expected}; last={operation}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_binary_empty_verify_max_size_session_target_and_dry_run() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let credential = import_password(&dir, "SFTP password", &server.password).await;
    let host_id = create_host(&dir, &server, "SFTP host", &credential).await;

    let local_dir = dir.path().join("local");
    std::fs::create_dir_all(&local_dir).unwrap();
    let remote_dir = server.root.join("home");
    let binary = pattern_bytes(256 * 1024 + 123);
    let local_binary = local_dir.join("binary.bin");
    std::fs::write(&local_binary, &binary).unwrap();
    let remote_binary = remote_dir.join("binary.bin");

    let put = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            local_binary.display().to_string(),
            remote_binary.display().to_string(),
        ],
        None,
    )
    .await;
    let put_operation = put.expect_ok()["result"].clone();
    assert_eq!(put_operation["status"], "succeeded");
    let put_result = &put_operation["result"];
    assert_eq!(put_result["direction"], "put");
    assert_eq!(put_result["file_bytes"], binary.len() as u64);
    assert_eq!(put_result["transferred_bytes"], binary.len() as u64);
    assert_eq!(put_result["resumed_bytes"], 0);
    assert_eq!(put_result["verified_by"], "sha256");
    let sha256 = put_result["sha256"].as_str().unwrap().to_owned();
    assert_eq!(sha256.len(), 64);
    assert_eq!(std::fs::read(&remote_binary).unwrap(), binary);

    let local_download = local_dir.join("downloaded.bin");
    let get = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            remote_binary.display().to_string(),
            local_download.display().to_string(),
        ],
        None,
    )
    .await;
    let get_operation = get.expect_ok()["result"].clone();
    assert_eq!(get_operation["status"], "succeeded");
    assert_eq!(get_operation["result"]["direction"], "get");
    assert_eq!(get_operation["result"]["sha256"], sha256);
    assert_eq!(get_operation["result"]["verified_by"], "sha256");
    assert_eq!(std::fs::read(&local_download).unwrap(), binary);

    let local_empty = local_dir.join("empty.bin");
    std::fs::write(&local_empty, []).unwrap();
    let remote_empty = remote_dir.join("empty.bin");
    let empty_put = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            local_empty.display().to_string(),
            remote_empty.display().to_string(),
        ],
        None,
    )
    .await;
    let empty_put_value = empty_put.expect_ok()["result"].clone();
    assert_eq!(empty_put_value["status"], "succeeded");
    assert_eq!(empty_put_value["result"]["file_bytes"], 0);
    assert_eq!(
        empty_put_value["result"]["sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let local_empty_download = local_dir.join("empty-downloaded.bin");
    let empty_get = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            remote_empty.display().to_string(),
            local_empty_download.display().to_string(),
        ],
        None,
    )
    .await;
    let empty_get_value = empty_get.expect_ok()["result"].clone();
    assert_eq!(empty_get_value["status"], "succeeded");
    assert_eq!(empty_get_value["result"]["file_bytes"], 0);
    assert_eq!(
        std::fs::read(&local_empty_download).unwrap(),
        Vec::<u8>::new()
    );

    let session = run_cli(&dir, &["--json", "session", "open", &host_id], None)
        .await
        .result()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_local = local_dir.join("session.bin");
    let session_data = b"session-sftp-bytes";
    std::fs::write(&session_local, session_data).unwrap();
    let session_remote = remote_dir.join("session.bin");
    let session_put = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--session".to_owned(),
            session.clone(),
            session_local.display().to_string(),
            session_remote.display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(session_put.expect_ok()["result"]["status"], "succeeded");
    let session_get_local = local_dir.join("session-downloaded.bin");
    let session_get = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--session".to_owned(),
            session.clone(),
            session_remote.display().to_string(),
            session_get_local.display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(session_get.expect_ok()["result"]["status"], "succeeded");
    assert_eq!(std::fs::read(&session_get_local).unwrap(), session_data);
    let closed = run_cli(&dir, &["--json", "session", "close", &session], None).await;
    assert_eq!(closed.expect_ok()["result"]["status"], "closed");

    let rejected = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--max-bytes".to_owned(),
            "1024".to_owned(),
            local_binary.display().to_string(),
            remote_dir.join("too-big.bin").display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(rejected.code, Some(2));
    assert_eq!(
        rejected.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
    assert!(!remote_dir.join("too-big.bin").exists());

    let dry_remote = remote_dir.join("dry-run.bin");
    let dry_run = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "--dry-run".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            local_binary.display().to_string(),
            dry_remote.display().to_string(),
        ],
        None,
    )
    .await;
    let dry_value = dry_run.expect_ok();
    assert_eq!(dry_value["result"]["dry_run"], true);
    assert_eq!(dry_value["result"]["local_size_bytes"], binary.len() as u64);
    assert!(!dry_remote.exists());

    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_list_sorted_entries_truncation_session_dry_run_and_errors() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let credential = import_password(&dir, "List password", &server.password).await;
    let host_id = create_host(&dir, &server, "List host", &credential).await;

    let remote_home = server.root.join("home");
    let browse_dir = remote_home.join("browse");
    std::fs::create_dir_all(browse_dir.join("zeta-empty-dir")).unwrap();
    std::fs::create_dir_all(browse_dir.join("Alpha-dir")).unwrap();
    let beta_file = browse_dir.join("Beta.txt");
    let zeta_file = browse_dir.join("zeta.txt");
    std::fs::write(&beta_file, b"beta").unwrap();
    std::fs::write(&zeta_file, b"zeta!").unwrap();

    let listed = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            browse_dir.display().to_string(),
        ],
        None,
    )
    .await;
    let listing = listed.expect_ok()["result"].clone();
    assert_eq!(
        listing["path"],
        std::fs::canonicalize(&browse_dir)
            .unwrap()
            .display()
            .to_string()
    );
    assert_eq!(listing["total_entries"], 4);
    assert_eq!(listing["returned_entries"], 4);
    assert_eq!(listing["max_entries"], 500);
    assert_eq!(listing["truncated"], false);
    let entries = listing["entries"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["Alpha-dir", "zeta-empty-dir", "Beta.txt", "zeta.txt"]
    );
    assert_eq!(entries[0]["type"], "directory");
    assert!(
        entries[0]["permissions_text"]
            .as_str()
            .is_some_and(|mode| mode.starts_with('d') && mode.len() == 10)
    );
    assert!(entries[0]["mtime"].as_str().is_some());
    assert_eq!(entries[2]["type"], "file");
    assert_eq!(entries[2]["size"], 4);
    assert!(
        entries[2]["permissions_text"]
            .as_str()
            .is_some_and(|mode| mode.starts_with('-') && mode.len() == 10)
    );
    assert_eq!(
        entries[2]["path"],
        std::fs::canonicalize(&beta_file)
            .unwrap()
            .display()
            .to_string()
    );

    let limited = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--max-entries".to_owned(),
            "2".to_owned(),
            browse_dir.display().to_string(),
        ],
        None,
    )
    .await;
    let limited_listing = limited.expect_ok()["result"].clone();
    assert_eq!(limited_listing["total_entries"], 4);
    assert_eq!(limited_listing["returned_entries"], 2);
    assert_eq!(limited_listing["max_entries"], 2);
    assert_eq!(limited_listing["truncated"], true);
    let limited_names: Vec<&str> = limited_listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(limited_names, vec!["Alpha-dir", "zeta-empty-dir"]);

    let home_listing = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
        ],
        None,
    )
    .await;
    assert_eq!(
        home_listing.expect_ok()["result"]["path"],
        std::fs::canonicalize(&remote_home)
            .unwrap()
            .display()
            .to_string()
    );

    let session = run_cli(&dir, &["--json", "session", "open", &host_id], None)
        .await
        .result()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_listing = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "list".to_owned(),
            "--session".to_owned(),
            session.clone(),
            "--max-entries".to_owned(),
            "2".to_owned(),
            browse_dir.display().to_string(),
        ],
        None,
    )
    .await;
    let session_listing_value = session_listing.expect_ok()["result"].clone();
    assert_eq!(session_listing_value["truncated"], true);
    assert_eq!(session_listing_value["returned_entries"], 2);
    assert!(session_listing_value["session_id"].is_string());
    let closed = run_cli(&dir, &["--json", "session", "close", &session], None).await;
    assert_eq!(closed.expect_ok()["result"]["status"], "closed");

    let dry_run = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "--dry-run".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "/path/that/is/not/checked/without/connecting".to_owned(),
        ],
        None,
    )
    .await;
    let preview = dry_run.expect_ok()["result"].clone();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(
        preview["path"],
        "/path/that/is/not/checked/without/connecting"
    );

    let not_directory = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            beta_file.display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(not_directory.code, Some(2));
    let not_directory_json = not_directory.json.as_ref().unwrap();
    assert_eq!(not_directory_json["error"]["code"], "validation_failed");
    assert_eq!(
        not_directory_json["error"]["details"]["reason"],
        "remote_path_not_directory"
    );

    let missing = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "ls".to_owned(),
            "--host".to_owned(),
            host_id,
            browse_dir.join("missing").display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(missing.code, Some(3));
    assert_eq!(missing.json.as_ref().unwrap()["error"]["code"], "not_found");

    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_progress_cancel_and_resume() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let credential = import_password(&dir, "Resume password", &server.password).await;
    let host_id = create_host(&dir, &server, "Resume host", &credential).await;

    let local = dir.path().join(format!("{}.bin", unique_name("resume")));
    let data = pattern_bytes(2 * 1024 * 1024);
    std::fs::write(&local, &data).unwrap();
    let remote = server.root.join("home").join("resume.bin");
    let sidecar = PathBuf::from(format!("{}.skein-part", remote.display()));

    let paths = AppPaths::resolve(Some(dir.path()), None).unwrap();
    let client = IpcClient::connect(&paths, "sftp-test").await.unwrap();
    let (_subscription, mut events) = client
        .subscribe_events(vec!["sftp.progress".to_owned()], Duration::from_secs(5))
        .await
        .unwrap();

    let start = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--no-wait".to_owned(),
            "--chunk-bytes".to_owned(),
            "4096".to_owned(),
            "--rate-limit-bps".to_owned(),
            "262144".to_owned(),
            "--resume".to_owned(),
            local.display().to_string(),
            remote.display().to_string(),
        ],
        None,
    )
    .await;
    let start_value = start.expect_ok();
    let operation_id = start_value["operation_id"].as_str().unwrap().to_owned();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_progress = false;
    loop {
        while let Ok(event) = events.try_recv() {
            if event.topic == "sftp.progress" {
                assert!(event.ephemeral);
                assert_eq!(event.payload["operation_id"], operation_id);
                assert_eq!(event.payload["direction"], "put");
                saw_progress = true;
            }
        }
        let sidecar_ready = std::fs::metadata(&sidecar)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false);
        if saw_progress && sidecar_ready {
            break;
        }
        if Instant::now() >= deadline {
            panic!("SFTP progress/sidecar did not appear before timeout");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let cancelled = run_cli(
        &dir,
        &["--json", "operation", "cancel", &operation_id],
        None,
    )
    .await;
    let cancelled_value = cancelled.expect_ok()["result"].clone();
    assert_eq!(cancelled_value["status"], "cancelled");
    wait_operation_status(&dir, &operation_id, "cancelled", Duration::from_secs(2)).await;
    assert!(
        !remote.exists(),
        "final remote file must not appear after cancel"
    );
    let partial = std::fs::metadata(&sidecar).unwrap();
    assert!(partial.len() > 0 && partial.len() < data.len() as u64);

    let resumed = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            "--resume".to_owned(),
            local.display().to_string(),
            remote.display().to_string(),
        ],
        None,
    )
    .await;
    let resumed_value = resumed.expect_ok()["result"].clone();
    assert_eq!(resumed_value["status"], "succeeded");
    assert!(
        resumed_value["result"]["resumed_bytes"].as_u64().unwrap() > 0,
        "resume must reuse the validated remote prefix: {resumed_value}"
    );
    assert_eq!(resumed_value["result"]["file_bytes"], data.len() as u64);
    assert_eq!(std::fs::read(&remote).unwrap(), data);
    assert!(
        !sidecar.exists(),
        "resume sidecar must be installed and removed"
    );

    let download = dir.path().join("download-resume.bin");
    let download_sidecar = PathBuf::from(format!("{}.skein-part", download.display()));
    let prefix_len = 512 * 1024;
    std::fs::write(&download_sidecar, &data[..prefix_len]).unwrap();
    let downloaded = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--verify".to_owned(),
            "sha256".to_owned(),
            "--resume".to_owned(),
            remote.display().to_string(),
            download.display().to_string(),
        ],
        None,
    )
    .await;
    let downloaded_value = downloaded.expect_ok()["result"].clone();
    assert_eq!(downloaded_value["status"], "succeeded");
    assert_eq!(
        downloaded_value["result"]["resumed_bytes"],
        prefix_len as u64
    );
    assert_eq!(downloaded_value["result"]["file_bytes"], data.len() as u64);
    assert_eq!(std::fs::read(&download).unwrap(), data);
    assert!(!download_sidecar.exists());

    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_recursive_put_get_preserves_empty_directories_and_uses_host_name() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let credential = import_password(&dir, "Recursive SFTP password", &server.password).await;
    let host_name = "Recursive SFTP host";
    let host_id = create_host(&dir, &server, host_name, &credential).await;

    let local_root = dir.path().join("recursive-source");
    std::fs::create_dir_all(local_root.join("empty")).unwrap();
    std::fs::create_dir_all(local_root.join("sub/deep")).unwrap();
    std::fs::write(local_root.join("root.txt"), b"root").unwrap();
    std::fs::write(local_root.join("sub/deep/nested.txt"), b"nested").unwrap();
    std::fs::write(local_root.join("sub/second.txt"), b"second").unwrap();
    let remote_root = server
        .root
        .join("home")
        .join(unique_name("recursive-upload"));
    let put = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            host_id.clone(),
            "--recursive".to_owned(),
            local_root.display().to_string(),
            remote_root.display().to_string(),
        ],
        None,
    )
    .await;
    let put_value = put.expect_ok()["result"].clone();
    assert_eq!(put_value["ok"], true);
    assert_eq!(put_value["direction"], "put");
    assert_eq!(put_value["files"], 3);
    assert_eq!(put_value["directories"], 4);
    assert_eq!(
        std::fs::read(remote_root.join("root.txt")).unwrap(),
        b"root"
    );
    assert_eq!(
        std::fs::read(remote_root.join("sub/deep/nested.txt")).unwrap(),
        b"nested"
    );
    assert!(remote_root.join("empty").is_dir());

    let local_download = dir.path().join("recursive-download");
    let get = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--host".to_owned(),
            host_name.to_owned(),
            "--recursive".to_owned(),
            remote_root.display().to_string(),
            local_download.display().to_string(),
        ],
        None,
    )
    .await;
    let get_value = get.expect_ok()["result"].clone();
    assert_eq!(get_value["ok"], true);
    assert_eq!(get_value["direction"], "get");
    assert_eq!(get_value["files"], 3);
    assert_eq!(get_value["directories"], 4);
    assert_eq!(
        std::fs::read(local_download.join("root.txt")).unwrap(),
        b"root"
    );
    assert_eq!(
        std::fs::read(local_download.join("sub/deep/nested.txt")).unwrap(),
        b"nested"
    );
    assert_eq!(
        std::fs::read(local_download.join("sub/second.txt")).unwrap(),
        b"second"
    );
    assert!(local_download.join("empty").is_dir());

    let malicious_name = "..\\escape.txt";
    std::fs::write(remote_root.join(malicious_name), b"escape").unwrap();
    let unsafe_download = dir.path().join("recursive-unsafe");
    let unsafe_get = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "get".to_owned(),
            "--host".to_owned(),
            host_name.to_owned(),
            "--recursive".to_owned(),
            remote_root.display().to_string(),
            unsafe_download.display().to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(unsafe_get.code, Some(2));
    assert_eq!(
        unsafe_get.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );
    assert!(!dir.path().join("escape.txt").exists());
    assert!(!unsafe_download.join(malicious_name).exists());

    server.cleanup().await;
}
