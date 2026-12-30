#![cfg(target_os = "linux")]

//! Real SSH/SFTP node deployment test: provision a temporary user + sshd,
//! call daemon RPC `node.deploy`, verify upload/checksum/enrollment/service
//! startup, online registration, operation cancellation, and audit hygiene.

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde_json::{Value, json};
use skein_daemon::{DaemonConfig, spawn_daemon};
use skein_ipc::{AppPaths, IpcClient};
use skein_network::crypto::generate_enrollment_token;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{AdminClient, ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{Request, ServerRole, rpc::methods};
use tempfile::TempDir;
use tokio::net::{TcpListener as TokioTcpListener, TcpStream};
use tokio::process::{Child, Command};

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn claim_port(port: u16) -> bool {
    ALLOCATED_PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(port)
}

fn free_dual_port() -> u16 {
    for _ in 0..200 {
        let udp = UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() && claim_port(port) {
            return port;
        }
    }
    panic!("no free dual port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free tcp port");
}

fn unique_name(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}{:x}", nanos as u64)
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn generate_key(path: &Path) {
    let status = std::process::Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-f",
            path.to_str().unwrap(),
            "-N",
            "",
        ])
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen failed");
    set_mode(path, 0o600);
}

fn render_sshd_config(
    port: u16,
    host_key: &Path,
    pid_file: &Path,
    username: &str,
    per_source_penalties: bool,
) -> String {
    let per_source_penalties = if per_source_penalties {
        "PerSourcePenalties no\n"
    } else {
        ""
    };
    format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile .ssh/authorized_keys\nPasswordAuthentication yes\nPubkeyAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nPermitRootLogin no\nAllowTcpForwarding yes\nSubsystem sftp internal-sftp\nStrictModes yes\nAllowUsers {username}\n{per_source_penalties}LogLevel ERROR\n",
        host_key.display(),
        pid_file.display()
    )
}

fn write_sshd_config(
    sshd: &Path,
    config_path: &Path,
    port: u16,
    host_key: &Path,
    pid_file: &Path,
    username: &str,
) {
    let fallback = render_sshd_config(port, host_key, pid_file, username, false);
    let candidate = render_sshd_config(port, host_key, pid_file, username, true);
    std::fs::write(config_path, candidate).unwrap();
    set_mode(config_path, 0o600);
    let supported = std::process::Command::new(sshd)
        .args(["-T", "-f", config_path.to_str().unwrap()])
        .output()
        .expect("run sshd -T to probe PerSourcePenalties support")
        .status
        .success();
    if !supported {
        // OpenSSH < 9.8 rejects PerSourcePenalties (and has no per-source
        // penalties to disable); 9.8+ keeps `no` so failed authentication
        // attempts in tests are not delayed by the default penalty.
        std::fs::write(config_path, fallback).unwrap();
        set_mode(config_path, 0o600);
    }
}

fn sshd_start_error(port: u16, status: &str, stderr_path: &Path) -> String {
    let stderr = std::fs::read_to_string(stderr_path)
        .unwrap_or_else(|error| format!("<failed to read {}: {error}>", stderr_path.display()));
    let stderr = stderr.trim_end();
    let stderr = if stderr.is_empty() { "<empty>" } else { stderr };
    format!(
        "sshd port {port} did not open ({status})\nsshd stderr ({}):\n{stderr}",
        stderr_path.display()
    )
}

async fn wait_port_open(port: u16, child: &mut Child, stderr_path: &Path) -> Result<(), String> {
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(sshd_start_error(
                    port,
                    &format!("sshd {status}"),
                    stderr_path,
                ));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(sshd_start_error(
                    port,
                    &format!("failed to query sshd status: {error}"),
                    stderr_path,
                ));
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = match child.try_wait() {
        Ok(Some(status)) => format!("sshd {status}"),
        Ok(None) => "sshd still running after 4s".to_owned(),
        Err(error) => format!("failed to query sshd status: {error}"),
    };
    Err(sshd_start_error(port, &status, stderr_path))
}

struct TestSshServer {
    root: PathBuf,
    home: PathBuf,
    port: u16,
    username: String,
    password: String,
    known_hosts_path: PathBuf,
    config_path: PathBuf,
    child: Option<Child>,
    process_group: Option<i32>,
    cleaned: bool,
}

impl TestSshServer {
    async fn start() -> Self {
        assert_eq!(
            unsafe { libc::geteuid() },
            0,
            "requires root for temporary user"
        );
        assert!(Path::new("/usr/sbin/sshd").exists());
        let _ = std::fs::create_dir_all("/run/sshd");
        let root = PathBuf::from("/tmp").join(unique_name("skein-deploy-ssh-"));
        std::fs::create_dir_all(&root).unwrap();
        set_mode(&root, 0o755);
        let home = root.join("home");
        let dot_ssh = home.join(".ssh");
        std::fs::create_dir_all(&dot_ssh).unwrap();
        set_mode(&home, 0o700);
        set_mode(&dot_ssh, 0o700);
        let username: String = unique_name("vd").chars().take(20).collect();
        let password = format!("SkeinDeploy-{}!", unique_name("pw"));
        assert!(
            std::process::Command::new("useradd")
                .args([
                    "-M",
                    "-d",
                    home.to_str().unwrap(),
                    "-s",
                    "/bin/sh",
                    &username,
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("chown")
                .args([
                    "-R",
                    &format!("{username}:{username}"),
                    home.to_str().unwrap()
                ])
                .status()
                .unwrap()
                .success()
        );
        use std::io::Write as _;
        let mut chpasswd = std::process::Command::new("chpasswd")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        chpasswd
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{username}:{password}\n").as_bytes())
            .unwrap();
        assert!(chpasswd.wait().unwrap().success());
        let authorized_keys = dot_ssh.join("authorized_keys");
        std::fs::write(&authorized_keys, "").unwrap();
        set_mode(&authorized_keys, 0o600);
        assert!(
            std::process::Command::new("chown")
                .args([
                    &format!("{username}:{username}"),
                    authorized_keys.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );
        let host_key = root.join("host_key_ed25519");
        generate_key(&host_key);
        let port = free_tcp_port();
        let config_path = root.join("sshd_config");
        let pid_file = root.join("sshd.pid");
        write_sshd_config(
            Path::new("/usr/sbin/sshd"),
            &config_path,
            port,
            &host_key,
            &pid_file,
            &username,
        );
        let mut server = Self {
            root: root.clone(),
            home,
            port,
            username,
            password,
            known_hosts_path: root.join("known_hosts"),
            config_path,
            child: None,
            process_group: None,
            cleaned: false,
        };
        server.start_sshd().await;
        server
    }

    async fn start_sshd(&mut self) {
        let stderr_path = self.root.join("sshd.stderr.log");
        let _ = std::fs::remove_file(&stderr_path);
        let stderr = std::fs::File::create(&stderr_path).expect("create sshd stderr log");
        let mut command = Command::new("/usr/sbin/sshd");
        command
            .args(["-D", "-e", "-f", self.config_path.to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .process_group(0);
        let child = command.spawn().expect("spawn sshd");
        self.process_group = child.id().map(|pid| pid as i32);
        self.child = Some(child);
        let result = {
            let child = self.child.as_mut().expect("sshd child");
            wait_port_open(self.port, child, &stderr_path).await
        };
        if let Err(error) = result {
            panic!("{error}");
        }
    }

    async fn cleanup(mut self) {
        self.stop().await;
        self.cleaned = true;
        let _ = std::process::Command::new("userdel")
            .arg(&self.username)
            .status();
        let _ = std::fs::remove_dir_all(&self.root);
    }

    async fn stop(&mut self) {
        if let Some(pid) = self.process_group.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = std::process::Command::new("pkill")
            .args(["-u", &self.username])
            .status();
        let _ = std::process::Command::new("pkill")
            .args(["-f", self.config_path.to_str().unwrap()])
            .status();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        let _ = std::process::Command::new("pkill")
            .args(["-u", &self.username])
            .status();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl Drop for TestSshServer {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if let Some(pid) = self.process_group.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = std::process::Command::new("pkill")
            .args(["-u", &self.username])
            .status();
        std::thread::sleep(Duration::from_millis(100));
        let _ = std::process::Command::new("userdel")
            .arg(&self.username)
            .status();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn rpc(client: &IpcClient, method: &str, params: Value, timeout: Duration) -> Value {
    let response = client
        .call(Request::new(method, params), timeout)
        .await
        .unwrap_or_else(|error| panic!("{method} failed: {error}"));
    response.result.unwrap_or(Value::Null)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_deploy_uploads_enrolls_starts_cancels_and_audits() {
    let ssh = TestSshServer::start().await;
    let temp = TempDir::new().unwrap();
    let server_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "deploy".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_port}")
            .parse::<SocketAddr>()
            .unwrap(),
        relay_listen: Some(
            format!("127.0.0.1:{relay_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(
            format!("127.0.0.1:{admin_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        metrics_listen: Some(
            format!("127.0.0.1:{metrics_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        health_listen: Some(
            format!("127.0.0.1:{health_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "deploy-net".to_owned(),
        cidr: "10.92.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut config = load_config(Path::new(&init.config_path), true).unwrap();
    config.rollout.drain_timeout_s = 1;
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let network_id = config.network.network_id.clone();
    let store = ServerStore::open(&paths.database).unwrap();
    let (token_id, enrollment_token, token_hash) = generate_enrollment_token();
    store
        .create_enrollment_token(&EnrollmentTokenRecord {
            token_id,
            token_hash,
            network_id: network_id.clone(),
            tenant_id: "tenant-deploy".to_owned(),
            node_name: Some("deployed-node".to_owned()),
            max_uses: 1,
            uses: 0,
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            revoked: false,
            created_at: Utc::now(),
        })
        .unwrap();

    let daemon_dir = TempDir::new().unwrap();
    let daemon = spawn_daemon(DaemonConfig::resolve(Some(daemon_dir.path()), None).unwrap())
        .await
        .unwrap();
    let app_paths = AppPaths::resolve(Some(daemon_dir.path()), None).unwrap();
    let client = IpcClient::connect(&app_paths, "m3-deploy-test")
        .await
        .unwrap();

    // Credential + SSH host.
    let credential = rpc(
        &client,
        methods::CREDENTIAL_IMPORT,
        json!({
            "kind": "ssh_password",
            "label": "deploy ssh password",
            "secret": ssh.password.clone(),
        }),
        Duration::from_secs(10),
    )
    .await;
    let credential_ref = credential["id"].as_str().unwrap().to_owned();
    let host = rpc(
        &client,
        methods::HOST_CREATE,
        json!({
            "name": "deploy-target",
            "hostname": "127.0.0.1",
            "port": ssh.port,
            "username": ssh.username,
            "credential_ref": credential_ref,
            "known_hosts_path": ssh.known_hosts_path.display().to_string(),
            "host_key_policy": "accept_new",
            "connect_timeout_ms": 10000,
            "keepalive_interval_s": 5,
            "keepalive_max_misses": 2,
        }),
        Duration::from_secs(10),
    )
    .await;
    let host_id = host["id"].as_str().unwrap().to_owned();

    let agent_binary = PathBuf::from(env!("CARGO_BIN_EXE_skein-agent"));
    let binary_bytes = std::fs::metadata(&agent_binary).unwrap().len();
    let deployed = rpc(
        &client,
        methods::NODE_DEPLOY,
        json!({
            "host_id": host_id,
            "network_id": network_id.clone(),
            "node_name": "deployed-node",
            "coordination_url": format!("quic://127.0.0.1:{coord_port}"),
            "relay_url": format!("quic://127.0.0.1:{relay_port}"),
            "ca_cert_pem": ca_pem.clone(),
            "enrollment_token": enrollment_token.clone(),
            "agent_binary_path": agent_binary.display().to_string(),
            "service_mode": "user_process",
            "direct_mode": "relay_only",
            "enable_tun": false,
            "force_install": true,
        }),
        Duration::from_secs(10),
    )
    .await;
    let deploy_operation_id = deployed["id"].as_str().unwrap().to_owned();
    assert_eq!(deployed["kind"], "node.deploy");

    let finished = rpc(
        &client,
        methods::OPERATION_WAIT,
        json!({ "id": deploy_operation_id, "timeout_ms": 60000 }),
        Duration::from_secs(70),
    )
    .await;
    assert_eq!(
        finished["status"], "succeeded",
        "deploy failed: {finished:#}"
    );
    let result = &finished["result"];
    assert_eq!(result["installed"], true);
    assert_eq!(result["started"], true);
    assert_eq!(result["service_mode"], "user_process");
    assert_eq!(result["binary_bytes"].as_u64(), Some(binary_bytes));
    let expected_remote_bin = format!("{}/.local/bin/skein-agent", ssh.home.display());
    assert_eq!(
        result["remote_binary_path"].as_str(),
        Some(expected_remote_bin.as_str())
    );

    // Files on the target host are real and the one-time token was deleted.
    let remote_bin = ssh.home.join(".local/bin/skein-agent");
    let remote_config = ssh.home.join(".config/skein-agent/config.json");
    let remote_ca = ssh.home.join(".config/skein-agent/ca.crt");
    let remote_token = ssh.home.join(".config/skein-agent/.enroll-token");
    let remote_enrolled = ssh.home.join(".local/share/skein-agent/enrolled.json");
    assert!(remote_bin.is_file());
    assert!(remote_config.is_file());
    assert!(remote_ca.is_file());
    assert!(remote_enrolled.is_file());
    assert!(
        !remote_token.exists(),
        "enrollment token file must be removed after enrollment"
    );
    let remote_config_text = std::fs::read_to_string(&remote_config).unwrap();
    assert!(!remote_config_text.contains(&enrollment_token));
    assert!(remote_config_text.contains(&format!("quic://127.0.0.1:{coord_port}")));
    let remote_enrolled_text = std::fs::read_to_string(&remote_enrolled).unwrap();
    assert!(remote_enrolled_text.contains("deployed-node"));
    let remote_binary_sha = hex::encode({
        use sha2::{Digest, Sha256};
        Sha256::digest(std::fs::read(&remote_bin).unwrap())
    });
    assert_eq!(
        result["binary_sha256"].as_str(),
        Some(remote_binary_sha.as_str())
    );

    // The deployed regular Agent enrolled and became online at coordination.
    let admin_url = format!("https://127.0.0.1:{admin_port}");
    let admin_cert = paths.admin_cert.display().to_string();
    let admin_key = paths.admin_key.display().to_string();
    let admin_ca = paths.admin_ca_cert.display().to_string();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut online_node = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(nodes) =
            AdminClient::list_nodes(&admin_url, &admin_cert, &admin_key, &admin_ca).await
        {
            online_node = nodes.into_iter().find(|node| {
                node.node_name == "deployed-node" && node.online && node.virtual_ip.is_some()
            });
            if online_node.is_some() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        online_node.is_some(),
        "deployed node did not become online at coordination"
    );

    // Cancellation: a host that accepts TCP but never speaks SSH keeps the
    // operation in connecting; operation.cancel must transition it to cancelled.
    let hanging_listener = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
    let hanging_port = hanging_listener.local_addr().unwrap().port();
    let held_streams: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
    let hold = Arc::clone(&held_streams);
    let hanging_task = tokio::spawn(async move {
        while let Ok((stream, _)) = hanging_listener.accept().await {
            hold.lock().unwrap().push(stream);
        }
    });
    let hanging_host = rpc(
        &client,
        methods::HOST_CREATE,
        json!({
            "name": "hanging-target",
            "hostname": "127.0.0.1",
            "port": hanging_port,
            "username": ssh.username,
            "credential_ref": credential["id"],
            "known_hosts_path": ssh.root.join("hang_known_hosts").display().to_string(),
            "host_key_policy": "accept_new",
            "connect_timeout_ms": 60000,
        }),
        Duration::from_secs(10),
    )
    .await;
    let hanging_deploy = rpc(
        &client,
        methods::NODE_DEPLOY,
        json!({
            "host_id": hanging_host["id"],
            "network_id": network_id.clone(),
            "node_name": "cancel-node",
            "coordination_url": format!("quic://127.0.0.1:{coord_port}"),
            "relay_url": format!("quic://127.0.0.1:{relay_port}"),
            "ca_cert_pem": ca_pem.clone(),
            "enrollment_token": "skein_enroll_cancel_test_token",
            "agent_binary_path": agent_binary.display().to_string(),
            "service_mode": "files_only",
            "enable_tun": false,
            "force_install": true,
        }),
        Duration::from_secs(10),
    )
    .await;
    let cancel_id = hanging_deploy["id"].as_str().unwrap().to_owned();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let cancelled = rpc(
        &client,
        methods::OPERATION_CANCEL,
        json!({ "id": cancel_id }),
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");
    let cancel_lookup = rpc(
        &client,
        methods::OPERATION_GET,
        json!({ "id": cancel_id }),
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(cancel_lookup["status"], "cancelled");
    hanging_task.abort();
    held_streams.lock().unwrap().clear();

    // Audit contains node.deploy but never the enrollment token or password.
    let audits = rpc(
        &client,
        methods::AUDIT_LIST,
        json!({ "limit": 500 }),
        Duration::from_secs(10),
    )
    .await;
    assert!(
        audits["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["method"] == "node.deploy" && item["outcome"] == "success")
    );
    let audit_text = audits.to_string();
    assert!(!audit_text.contains(&enrollment_token));
    assert!(!audit_text.contains(&ssh.password));

    // The enrollment token is never persisted anywhere under the daemon data dir.
    let token_bytes = enrollment_token.as_bytes();
    fn scan_dir(root: &Path, needle: &[u8]) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan_dir(&path, needle);
            } else if let Ok(bytes) = std::fs::read(&path) {
                assert!(
                    !contains_bytes(&bytes, needle),
                    "enrollment token leaked into {}",
                    path.display()
                );
            }
        }
    }
    scan_dir(daemon_dir.path(), token_bytes);

    ssh.cleanup().await;
    daemon.shutdown().await.unwrap();
    server.shutdown().await;
}

#[test]
fn sshd_config_uses_per_source_penalties_only_when_supported() {
    let temp = TempDir::new().unwrap();
    let config_path = temp.path().join("sshd_config");
    let host_key = temp.path().join("host_key_ed25519");
    let pid_file = temp.path().join("sshd.pid");

    let legacy = temp.path().join("sshd-legacy");
    std::fs::write(
        &legacy,
        "#!/bin/sh\nif grep -q PerSourcePenalties \"$3\"; then\n  echo 'Bad configuration option: PerSourcePenalties' >&2\n  exit 255\nfi\nexit 0\n",
    )
    .unwrap();
    set_mode(&legacy, 0o755);
    write_sshd_config(&legacy, &config_path, 2222, &host_key, &pid_file, "deploy");
    let config = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        !config.contains("PerSourcePenalties"),
        "legacy sshd rejected PerSourcePenalties but config kept it:\n{config}"
    );
    assert!(config.contains("Port 2222\n"));
    assert!(config.contains("LogLevel ERROR\n"));

    let modern = temp.path().join("sshd-modern");
    std::fs::write(&modern, "#!/bin/sh\nexit 0\n").unwrap();
    set_mode(&modern, 0o755);
    write_sshd_config(&modern, &config_path, 2222, &host_key, &pid_file, "deploy");
    let config = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        config.contains("PerSourcePenalties no\n"),
        "modern sshd supports PerSourcePenalties but config omitted it:\n{config}"
    );
}
