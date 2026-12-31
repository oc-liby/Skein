//! Shared end-to-end test helpers for the CLI integration suites.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
use std::sync::{LazyLock, Mutex};
#[cfg(target_os = "linux")]
use std::time::Duration;

use serde_json::Value;
use skein_daemon::vault::VaultBackendPreference;
use skein_daemon::{DaemonConfig, RunningDaemon, spawn_daemon};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
#[cfg(target_os = "linux")]
use tokio::net::TcpStream;
#[cfg(target_os = "linux")]
use tokio::process::Child;
use tokio::process::Command;

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct CliResult {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub json: Option<Value>,
}

impl CliResult {
    pub fn expect_ok(&self) -> &Value {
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

    pub fn result(&self) -> &Value {
        &self.expect_ok()["result"]
    }
}

pub async fn start_daemon(dir: &TempDir, agent_socket: Option<PathBuf>) -> RunningDaemon {
    let mut config = DaemonConfig::resolve(Some(dir.path()), None).unwrap();
    config.vault_backend = VaultBackendPreference::EncryptedFile;
    config.agent_socket = agent_socket;
    spawn_daemon(config).await.unwrap()
}

pub async fn run_cli_bytes(dir: &TempDir, args: &[&str], stdin: Option<&[u8]>) -> CliResult {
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
        pipe.write_all(input).await.unwrap();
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

pub async fn run_cli(dir: &TempDir, args: &[&str], stdin: Option<&str>) -> CliResult {
    run_cli_bytes(dir, args, stdin.map(str::as_bytes)).await
}

pub fn assert_secret_absent_in_tree(root: &Path, secret: &[u8]) {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    for path in files {
        if is_runtime_lock_file(&path) {
            continue;
        }
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        assert!(
            !bytes.windows(secret.len()).any(|window| window == secret),
            "secret leaked into {}",
            path.display()
        );
    }
}

fn is_runtime_lock_file(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("daemon.lock" | "node.lock" | "gui.lock")
    )
}

fn collect_files(root: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_files(&path, output);
        } else if file_type.is_file() {
            output.push(path);
        }
    }
}

pub fn unique_name(prefix: &str) -> String {
    let counter = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Keep every component instead of XORing the counter into truncated nanos:
    // concurrent tests must not be able to derive the same user name or path.
    format!(
        "{prefix}{:x}{:x}{:x}",
        std::process::id(),
        nanos as u64,
        counter
    )
}

#[cfg(target_os = "linux")]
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
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile .ssh/authorized_keys\nPasswordAuthentication yes\nPubkeyAuthentication yes\nKbdInteractiveAuthentication no\nUsePAM no\nPermitRootLogin no\nAllowTcpForwarding yes\nSubsystem sftp internal-sftp\nStrictModes yes\nAllowUsers {username}\n{per_source_penalties}LogLevel VERBOSE\n",
        host_key.display(),
        pid_file.display()
    )
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
pub struct TestSshServer {
    pub root: PathBuf,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub host_key_path: PathBuf,
    pub client_key_path: PathBuf,
    pub known_hosts_path: PathBuf,
    config_path: PathBuf,
    child: Option<Child>,
    process_group: Option<i32>,
    cleaned: bool,
}

#[cfg(target_os = "linux")]
impl TestSshServer {
    pub async fn start() -> Self {
        assert!(
            unsafe { libc::geteuid() } == 0,
            "real sshd integration tests require root to create a temporary user"
        );
        assert!(
            Path::new("/usr/sbin/sshd").exists(),
            "real sshd integration tests require /usr/sbin/sshd"
        );
        let _ = std::fs::create_dir_all("/run/sshd");

        let root = PathBuf::from("/tmp").join(unique_name("skein-ssh-"));
        std::fs::create_dir_all(&root).unwrap();
        set_mode(&root, 0o755);
        let home = root.join("home");
        let dot_ssh = home.join(".ssh");
        std::fs::create_dir_all(&dot_ssh).unwrap();
        set_mode(&home, 0o700);
        set_mode(&dot_ssh, 0o700);

        let username = unique_name("vl");
        assert!(
            username.len() <= 32,
            "temporary SSH username exceeds Linux limit: {username}"
        );
        let password = format!("SkeinTest-{}!", unique_name("pw"));
        let status = std::process::Command::new("useradd")
            .args([
                "-M",
                "-d",
                home.to_str().unwrap(),
                "-s",
                "/bin/sh",
                &username,
            ])
            .status()
            .expect("run useradd");
        assert!(status.success(), "useradd failed");

        let status = std::process::Command::new("chown")
            .args([
                "-R",
                &format!("{username}:{username}"),
                home.to_str().unwrap(),
            ])
            .status()
            .expect("run chown");
        assert!(status.success(), "chown failed");

        let mut chpasswd = std::process::Command::new("chpasswd")
            .stdin(Stdio::piped())
            .spawn()
            .expect("spawn chpasswd");
        use std::io::Write as _;
        chpasswd
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{username}:{password}\n").as_bytes())
            .unwrap();
        assert!(chpasswd.wait().unwrap().success(), "chpasswd failed");

        let host_key_path = root.join("host_key_ed25519");
        generate_key(&host_key_path, None);
        let client_key_path = root.join("client_key_ed25519");
        generate_key(&client_key_path, None);
        let authorized_keys = dot_ssh.join("authorized_keys");
        std::fs::copy(client_key_path.with_extension("pub"), &authorized_keys).unwrap();
        let status = std::process::Command::new("chown")
            .args([
                &format!("{username}:{username}"),
                authorized_keys.to_str().unwrap(),
            ])
            .status()
            .expect("run chown authorized_keys");
        assert!(status.success());
        set_mode(&authorized_keys, 0o600);

        let port = free_port();
        let config_path = root.join("sshd_config");
        let known_hosts_path = root.join("skein_known_hosts");
        let mut server = Self {
            root,
            port,
            username,
            password,
            host_key_path,
            client_key_path,
            known_hosts_path,
            config_path,
            child: None,
            process_group: None,
            cleaned: false,
        };
        server.write_config();
        server.start_sshd().await;
        server
    }

    pub fn host_key_fingerprint(&self) -> String {
        let output = std::process::Command::new("ssh-keygen")
            .args([
                "-lf",
                &format!("{}.pub", self.host_key_path.display()),
                "-E",
                "sha256",
            ])
            .output()
            .expect("run ssh-keygen -lf");
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        text.split_whitespace()
            .nth(1)
            .expect("fingerprint field")
            .to_owned()
    }

    pub fn client_private_key(&self) -> String {
        std::fs::read_to_string(&self.client_key_path).unwrap()
    }

    pub fn add_encrypted_client_key(&self, passphrase: &str) -> PathBuf {
        let path = self.root.join(unique_name("client_encrypted_"));
        generate_key(&path, Some(passphrase));
        let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
        let authorized_keys = self.root.join("home").join(".ssh").join("authorized_keys");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&authorized_keys)
            .unwrap();
        use std::io::Write as _;
        file.write_all(public.as_bytes()).unwrap();
        drop(file);
        let status = std::process::Command::new("chown")
            .args([
                &format!("{}:{}", self.username, self.username),
                authorized_keys.to_str().unwrap(),
            ])
            .status()
            .expect("run chown authorized_keys");
        assert!(status.success());
        set_mode(&authorized_keys, 0o600);
        path
    }

    pub async fn stop_sshd(&mut self) {
        if let Some(pid) = self.process_group.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        signal_user_processes(&self.username);
        let _ = std::process::Command::new("pkill")
            .args(["-f", self.config_path.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        wait_port_closed(self.port).await;
        wait_user_processes_gone(&self.username).await;
    }

    pub async fn restart_sshd(&mut self) {
        self.write_config();
        self.start_sshd().await;
    }

    pub async fn replace_host_key_and_restart(&mut self) {
        self.stop_sshd().await;
        let replacement = self.root.join("host_key_replacement_ed25519");
        generate_key(&replacement, None);
        self.host_key_path = replacement;
        self.restart_sshd().await;
    }

    pub async fn cleanup(mut self) {
        self.stop_sshd().await;
        self.cleaned = true;
        remove_temp_user(&self.username).await;
        let _ = std::fs::remove_dir_all(&self.root);
    }

    fn write_config(&self) {
        write_sshd_config(
            Path::new("/usr/sbin/sshd"),
            &self.config_path,
            self.port,
            &self.host_key_path,
            &self.root.join("sshd.pid"),
            &self.username,
        );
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
        let pid = child.id().expect("sshd pid") as i32;
        self.process_group = Some(pid);
        self.child = Some(child);
        let result = {
            let child = self.child.as_mut().expect("sshd child");
            wait_port_open(self.port, child, &stderr_path).await
        };
        if let Err(error) = result {
            panic!("{error}");
        }
    }
}

#[cfg(target_os = "linux")]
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
        signal_user_processes(&self.username);
        let _ = std::process::Command::new("pkill")
            .args(["-f", self.config_path.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        remove_temp_user_blocking(&self.username);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(target_os = "linux")]
fn user_account_exists(username: &str) -> bool {
    std::process::Command::new("id")
        .args(["-u", username])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn signal_user_processes(username: &str) {
    let _ = std::process::Command::new("pkill")
        .args(["-KILL", "-u", username])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "linux")]
fn user_has_processes(username: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-u", username])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
async fn wait_user_processes_gone(username: &str) {
    for _ in 0..100 {
        if !user_has_processes(username) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(target_os = "linux")]
async fn remove_temp_user(username: &str) {
    if !user_account_exists(username) {
        return;
    }
    signal_user_processes(username);
    wait_user_processes_gone(username).await;
    for _ in 0..20 {
        if matches!(
            Command::new("userdel").arg(username).status().await,
            Ok(status) if status.success()
        ) {
            return;
        }
        if !user_account_exists(username) {
            return;
        }
        signal_user_processes(username);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(target_os = "linux")]
fn remove_temp_user_blocking(username: &str) {
    if !user_account_exists(username) {
        return;
    }
    signal_user_processes(username);
    for _ in 0..100 {
        if !user_has_processes(username) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    for _ in 0..20 {
        if matches!(
            std::process::Command::new("userdel").arg(username).status(),
            Ok(status) if status.success()
        ) {
            return;
        }
        if !user_account_exists(username) {
            return;
        }
        signal_user_processes(username);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
pub struct TestSshAgent {
    socket: PathBuf,
    child: Child,
    process_group: Option<i32>,
}

#[cfg(target_os = "linux")]
impl TestSshAgent {
    pub async fn start(root: &Path, private_key: &Path) -> Self {
        let socket = root.join("ssh-agent.sock");
        let mut command = Command::new("ssh-agent");
        command
            .args(["-a", socket.to_str().unwrap(), "-D"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = command.spawn().expect("spawn ssh-agent");
        let process_group = child.id().map(|pid| pid as i32);
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(socket.exists(), "ssh-agent socket was not created");
        let status = Command::new("ssh-add")
            .arg(private_key)
            .env("SSH_AUTH_SOCK", &socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .expect("run ssh-add");
        assert!(status.success(), "ssh-add failed");
        Self {
            socket,
            child,
            process_group,
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub async fn cleanup(mut self) {
        if let Some(pid) = self.process_group.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
    }
}

#[cfg(target_os = "linux")]
impl Drop for TestSshAgent {
    fn drop(&mut self) {
        if let Some(pid) = self.process_group.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn generate_key(path: &Path, passphrase: Option<&str>) {
    let status = std::process::Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-f",
            path.to_str().unwrap(),
            "-N",
            passphrase.unwrap_or(""),
        ])
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen failed");
    set_mode(path, 0o600);
}

#[cfg(target_os = "linux")]
fn free_port() -> u16 {
    static ALLOCATED_PORTS: LazyLock<Mutex<std::collections::HashSet<u16>>> =
        LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));
    for _ in 0..200 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let inserted = ALLOCATED_PORTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(port);
        if inserted {
            return port;
        }
    }
    panic!("no free TCP port");
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
async fn wait_port_closed(port: u16) {
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(target_os = "linux")]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
