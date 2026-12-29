//! WSL discovery and lifecycle control for Linux Skein daemons.
//!
//! The Windows GUI never starts a WSL distro just by listing it. Explicit
//! start/connect actions install the bundled Linux sidecars when needed,
//! launch a detached daemon bound to 127.0.0.1, and verify the authenticated
//! IPC connection through WSL's localhost forwarding.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use skein_ipc::{Endpoint, IpcClient};
use skein_types::{
    ErrorCode, Health, Request, SkeinError, SkeinResult, rpc::methods, version::VERSION,
};

const WSL_EXE: &str = "wsl.exe";
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(12);
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(90);
const START_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
const DATA_DIR_EXPR: &str = r#"${XDG_DATA_HOME:-$HOME/.local/share}/skein"#;

const PROBE_SCRIPT: &str = r#"DATA="${XDG_DATA_HOME:-$HOME/.local/share}/skein"
BIN="$HOME/.local/bin/skein-daemon"
printf 'data=%s\n' "$DATA"
if [ -x "$BIN" ]; then
  printf 'installed=1\n'
  VERSION=$("$BIN" --version 2>/dev/null | head -n 1 | awk '{print $NF}')
  printf 'version=%s\n' "$VERSION"
else
  printf 'installed=0\n'
fi
ENDPOINT=""
if [ -f "$DATA/run/wsl-ipc.endpoint" ]; then
  ENDPOINT=$(head -n 1 "$DATA/run/wsl-ipc.endpoint" 2>/dev/null)
fi
printf 'endpoint=%s\n' "$ENDPOINT"
PID=""
if [ -f "$DATA/daemon.lock" ]; then
  CANDIDATE=$(tr -cd '0-9' < "$DATA/daemon.lock" 2>/dev/null)
  if [ -n "$CANDIDATE" ] && kill -0 "$CANDIDATE" 2>/dev/null && tr '\0' ' ' < "/proc/$CANDIDATE/cmdline" 2>/dev/null | grep -q 'skein-daemon'; then
    PID="$CANDIDATE"
  fi
fi
printf 'pid=%s\n' "$PID"
"#;

const STOP_SCRIPT: &str = r#"DATA="${XDG_DATA_HOME:-$HOME/.local/share}/skein"
PID=""
if [ -f "$DATA/daemon.lock" ]; then
  CANDIDATE=$(tr -cd '0-9' < "$DATA/daemon.lock" 2>/dev/null)
  if [ -n "$CANDIDATE" ] && kill -0 "$CANDIDATE" 2>/dev/null && tr '\0' ' ' < "/proc/$CANDIDATE/cmdline" 2>/dev/null | grep -q 'skein-daemon'; then
    PID="$CANDIDATE"
  fi
fi
if [ -n "$PID" ]; then
  kill -TERM "$PID" 2>/dev/null || true
  INDEX=0
  while kill -0 "$PID" 2>/dev/null && [ "$INDEX" -lt 50 ]; do
    sleep 0.1
    INDEX=$((INDEX + 1))
  done
  if kill -0 "$PID" 2>/dev/null; then
    kill -KILL "$PID" 2>/dev/null || true
  fi
  printf 'stopped=1\n'
else
  printf 'stopped=0\n'
fi
rm -f "$DATA/run/wsl-ipc.endpoint"
"#;

const TOKEN_SCRIPT: &str = r#"DATA="${XDG_DATA_HOME:-$HOME/.local/share}/skein"
TOKEN="$DATA/run/ipc.token"
if [ ! -f "$TOKEN" ]; then
  exit 3
fi
cat "$TOKEN"
"#;

#[derive(Debug, Clone, Serialize)]
pub struct WslOverview {
    pub supported: bool,
    pub available: bool,
    pub version: String,
    pub distributions: Vec<WslDistributionStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WslDistributionStatus {
    pub name: String,
    pub state: String,
    pub wsl_version: Option<u8>,
    pub is_default: bool,
    pub running: bool,
    pub installed: Option<bool>,
    pub installed_version: Option<String>,
    pub version_matches: Option<bool>,
    pub client_running: bool,
    pub endpoint: Option<String>,
    pub pid: Option<u32>,
    pub data_dir: Option<String>,
    pub message: Option<String>,
}

pub struct WslConnection {
    pub distribution: String,
    pub endpoint: Endpoint,
    pub token: Vec<u8>,
    pub data_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WslDistributionEntry {
    name: String,
    state: String,
    wsl_version: Option<u8>,
    is_default: bool,
}

impl WslDistributionEntry {
    fn running(&self) -> bool {
        self.state == "running"
    }
}

#[derive(Debug, Default)]
struct ProbeResult {
    data_dir: String,
    installed: bool,
    installed_version: Option<String>,
    client_running: bool,
    endpoint: Option<Endpoint>,
    pid: Option<u32>,
}

struct LinuxBinaries {
    daemon: PathBuf,
    cli: PathBuf,
}

pub fn discover() -> WslOverview {
    if !cfg!(windows) {
        return WslOverview {
            supported: false,
            available: false,
            version: VERSION.to_owned(),
            distributions: Vec::new(),
            error: Some("WSL discovery is only available on Windows".to_owned()),
        };
    }
    let entries = match list_distributions() {
        Ok(entries) => entries,
        Err(error) => {
            return WslOverview {
                supported: true,
                available: false,
                version: VERSION.to_owned(),
                distributions: Vec::new(),
                error: Some(error.message),
            };
        }
    };
    let mut distributions = Vec::with_capacity(entries.len());
    for entry in entries {
        distributions.push(status_for_entry(entry));
    }
    WslOverview {
        supported: true,
        available: true,
        version: VERSION.to_owned(),
        distributions,
        error: None,
    }
}

pub async fn start_client(distribution: &str) -> SkeinResult<WslDistributionStatus> {
    ensure_windows()?;
    let requested = validate_distribution_name(distribution)?;
    let name = tokio::task::spawn_blocking(move || resolve_distribution(&requested))
        .await
        .map_err(task_error)??;

    let check_name = name.clone();
    let existing =
        tokio::task::spawn_blocking(move || -> SkeinResult<(ProbeResult, Option<Vec<u8>>)> {
            ensure_installed_sync(&check_name)?;
            let probe = probe_distribution(&check_name)?;
            let token = if probe.client_running {
                read_remote_token_sync(&check_name).ok()
            } else {
                None
            };
            Ok((probe, token))
        })
        .await
        .map_err(task_error)??;

    if let (Some(endpoint), Some(token)) = (existing.0.endpoint.clone(), existing.1)
        && verify_endpoint(&endpoint, &token).await.is_ok()
    {
        return discover_one(&name).await;
    }

    let launch_name = name.clone();
    let endpoint = tokio::task::spawn_blocking(move || -> SkeinResult<Endpoint> {
        if probe_distribution(&launch_name)?.client_running {
            stop_client_sync(&launch_name)?;
        }
        let endpoint = pick_loopback_endpoint()?;
        launch_daemon_sync(&launch_name, &endpoint)?;
        Ok(endpoint)
    })
    .await
    .map_err(task_error)??;

    let deadline = Instant::now() + START_TIMEOUT;
    let mut last_error: Option<SkeinError> = None;
    loop {
        let probe_name = name.clone();
        let observed =
            tokio::task::spawn_blocking(move || -> SkeinResult<(ProbeResult, Vec<u8>)> {
                let probe = probe_distribution(&probe_name)?;
                let token = read_remote_token_sync(&probe_name)?;
                Ok((probe, token))
            })
            .await
            .map_err(task_error);
        match observed {
            Ok(Ok((probe, token)))
                if probe.client_running && probe.endpoint.as_ref() == Some(&endpoint) =>
            {
                match verify_endpoint(&endpoint, &token).await {
                    Ok(_) => return discover_one(&name).await,
                    Err(error) => last_error = Some(error),
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => last_error = Some(error),
            Err(error) => last_error = Some(error),
        }
        if Instant::now() >= deadline {
            return Err(SkeinError::new(
                ErrorCode::Unavailable,
                format!(
                    "WSL 发行版 {name} 的 Linux 客户端未能就绪；请查看发行版内 ~/.local/share/skein/run/daemon-launch.log"
                ),
            )
            .with_retryable(true)
            .with_details(json!({
                "distribution": name,
                "endpoint": endpoint.display(),
                "last_error": last_error.as_ref().map(|error| json!({
                    "code": error.code,
                    "message": error.message,
                })),
            })));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn stop_client(distribution: &str) -> SkeinResult<WslDistributionStatus> {
    ensure_windows()?;
    let requested = validate_distribution_name(distribution)?;
    tokio::task::spawn_blocking(move || {
        let entry = resolve_entry(&requested)?;
        if entry.running() {
            stop_client_sync(&entry.name)?;
        }
        Ok(status_for_entry(entry))
    })
    .await
    .map_err(task_error)?
}

pub async fn prepare_connection(distribution: &str) -> SkeinResult<WslConnection> {
    let status = start_client(distribution).await?;
    let endpoint_text = status.endpoint.as_deref().ok_or_else(|| {
        SkeinError::new(
            ErrorCode::Unavailable,
            format!(
                "WSL 发行版 {} 的 Linux 客户端已运行，但没有可用的 loopback TCP 端点",
                status.name
            ),
        )
        .with_retryable(true)
    })?;
    let endpoint = Endpoint::parse(endpoint_text)?;
    let name = status.name.clone();
    let token = tokio::task::spawn_blocking(move || read_remote_token_sync(&name))
        .await
        .map_err(task_error)??;
    verify_endpoint(&endpoint, &token).await?;
    Ok(WslConnection {
        distribution: status.name,
        endpoint,
        token,
        data_dir: status
            .data_dir
            .unwrap_or_else(|| "~/.local/share/skein".to_owned()),
    })
}

pub fn translate_path(distribution: &str, path: &str, to_wsl: bool) -> SkeinResult<String> {
    ensure_windows()?;
    let requested = validate_distribution_name(distribution)?;
    let entry = resolve_entry(&requested)?;
    let path = path.trim();
    if path.is_empty() {
        return Err(SkeinError::validation("path to translate cannot be empty"));
    }
    let mut command = wsl_command();
    command
        .arg("-d")
        .arg(&entry.name)
        .arg("--exec")
        .arg("wslpath")
        .arg(if to_wsl { "-a" } else { "-w" })
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = wait_with_timeout(
        spawn_command(command, "wslpath")?,
        COMMAND_TIMEOUT,
        "wslpath",
    )?;
    if !output.status.success() {
        return Err(SkeinError::unavailable(format!(
            "无法转换路径 {}: {}",
            path,
            summarize_stderr(&output.stderr)
        )));
    }
    let translated = decode_wsl_text(&output.stdout).trim().to_owned();
    if translated.is_empty() {
        return Err(SkeinError::unavailable(format!(
            "wslpath 未返回 {} 的转换结果",
            path
        )));
    }
    Ok(translated)
}

async fn discover_one(name: &str) -> SkeinResult<WslDistributionStatus> {
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        let entry = resolve_entry(&name)?;
        Ok(status_for_entry(entry))
    })
    .await
    .map_err(task_error)?
}

fn status_for_entry(entry: WslDistributionEntry) -> WslDistributionStatus {
    let mut status = WslDistributionStatus {
        name: entry.name.clone(),
        state: entry.state.clone(),
        wsl_version: entry.wsl_version,
        is_default: entry.is_default,
        running: entry.running(),
        installed: None,
        installed_version: None,
        version_matches: None,
        client_running: false,
        endpoint: None,
        pid: None,
        data_dir: None,
        message: None,
    };
    if !entry.running() {
        return status;
    }
    match probe_distribution(&entry.name) {
        Ok(probe) => {
            status.data_dir = (!probe.data_dir.is_empty()).then_some(probe.data_dir);
            status.installed = Some(probe.installed);
            status.installed_version = probe.installed_version.clone();
            status.version_matches =
                Some(probe.installed && probe.installed_version.as_deref() == Some(VERSION));
            status.client_running = probe.client_running;
            status.endpoint = if probe.client_running {
                probe.endpoint.map(|endpoint| endpoint.display())
            } else {
                None
            };
            status.pid = probe.pid;
        }
        Err(error) => {
            status.message = Some(error.message);
        }
    }
    status
}

fn ensure_installed_sync(distro: &str) -> SkeinResult<()> {
    let probe = probe_distribution(distro)?;
    if probe.installed && probe.installed_version.as_deref() == Some(VERSION) {
        return Ok(());
    }
    let binaries = locate_linux_binaries()?;
    install_remote_binary(distro, "skein-daemon", &binaries.daemon)?;
    install_remote_binary(distro, "skein", &binaries.cli)?;
    let probe = probe_distribution(distro)?;
    if probe.installed && probe.installed_version.as_deref() == Some(VERSION) {
        return Ok(());
    }
    Err(SkeinError::new(
        ErrorCode::Unavailable,
        format!(
            "Linux 客户端安装后未通过校验（期望版本 {VERSION}，检测到 {}）",
            probe.installed_version.as_deref().unwrap_or("未安装")
        ),
    ))
}

fn install_remote_binary(distro: &str, remote_name: &str, source: &Path) -> SkeinResult<()> {
    let bytes = fs::read(source).map_err(|error| {
        SkeinError::unavailable(format!(
            "无法读取 Linux 客户端文件 {}: {error}",
            source.display()
        ))
    })?;
    if !is_linux_x64_elf(&bytes) {
        return Err(SkeinError::validation(format!(
            "Linux 客户端文件 {} 不是 x86_64 ELF 可执行文件",
            source.display()
        )));
    }
    let script = install_script(remote_name);
    let mut command = wsl_command();
    command
        .arg("-d")
        .arg(distro)
        .arg("--exec")
        .arg("bash")
        .arg("-lc")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_command(command, "install Linux client")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| SkeinError::internal("WSL install process has no stdin"))?;
    if let Err(error) = stdin.write_all(&bytes).and_then(|_| stdin.flush()) {
        drop(stdin);
        let detail = wait_with_timeout(child, Duration::from_secs(5), "Linux client install")
            .map(|output| summarize_stderr(&output.stderr))
            .unwrap_or_default();
        return Err(SkeinError::unavailable(format!(
            "无法向 WSL 传输 {remote_name}: {error}; {detail}"
        )));
    }
    drop(stdin);
    let output = wait_with_timeout(child, INSTALL_TIMEOUT, "Linux client install")?;
    if !output.status.success() {
        return Err(SkeinError::unavailable(format!(
            "安装 Linux 客户端 {remote_name} 失败: {}",
            summarize_stderr(&output.stderr)
        )));
    }
    Ok(())
}

fn install_script(remote_name: &str) -> String {
    let quoted_name = shell_single_quote(remote_name);
    format!(
        "set -e; BIN_DIR=\"$HOME/.local/bin\"; mkdir -p \"$BIN_DIR\"; NAME={quoted_name}; TMP=\"$BIN_DIR/.${{NAME}}.tmp.$$\"; cat > \"$TMP\"; chmod 0755 \"$TMP\"; mv -f \"$TMP\" \"$BIN_DIR/$NAME\"\n"
    )
}

fn launch_daemon_sync(distro: &str, endpoint: &Endpoint) -> SkeinResult<()> {
    let endpoint_text = endpoint.display();
    endpoint.as_tcp()?;
    let endpoint_literal = shell_single_quote(&endpoint_text);
    let script = format!(
        "set -e\n\
         DATA={DATA_DIR_EXPR}\n\
         BIN=\"$HOME/.local/bin/skein-daemon\"\n\
         ENDPOINT={endpoint_literal}\n\
         mkdir -p \"$DATA/run\"\n\
         chmod 700 \"$DATA\" \"$DATA/run\" 2>/dev/null || true\n\
         printf '%s\\n' \"$ENDPOINT\" > \"$DATA/run/wsl-ipc.endpoint\"\n\
         chmod 600 \"$DATA/run/wsl-ipc.endpoint\"\n\
         LOG=\"$DATA/run/daemon-launch.log\"\n\
         if command -v setsid >/dev/null 2>&1; then\n\
           nohup setsid \"$BIN\" --data-dir \"$DATA\" --ipc \"$ENDPOINT\" --metrics-listen off >>\"$LOG\" 2>&1 </dev/null &\n\
         else\n\
           nohup \"$BIN\" --data-dir \"$DATA\" --ipc \"$ENDPOINT\" --metrics-listen off >>\"$LOG\" 2>&1 </dev/null &\n\
         fi\n\
         disown 2>/dev/null || true\n\
         sleep 0.1\n"
    );
    let output = run_script(distro, &script, START_TIMEOUT)?;
    if !output.status.success() {
        return Err(SkeinError::unavailable(format!(
            "启动 WSL Linux 客户端失败: {}",
            summarize_stderr(&output.stderr)
        )));
    }
    Ok(())
}

fn stop_client_sync(distro: &str) -> SkeinResult<()> {
    let output = run_script(distro, STOP_SCRIPT, STOP_TIMEOUT)?;
    if !output.status.success() {
        return Err(SkeinError::unavailable(format!(
            "停止 WSL Linux 客户端失败: {}",
            summarize_stderr(&output.stderr)
        )));
    }
    Ok(())
}

fn probe_distribution(distro: &str) -> SkeinResult<ProbeResult> {
    let output = run_script(distro, PROBE_SCRIPT, PROBE_TIMEOUT)?;
    if !output.status.success() {
        return Err(SkeinError::unavailable(format!(
            "探测 WSL 发行版 {distro} 失败: {}",
            summarize_stderr(&output.stderr)
        )));
    }
    Ok(parse_probe_output(&decode_wsl_text(&output.stdout)))
}

fn read_remote_token_sync(distro: &str) -> SkeinResult<Vec<u8>> {
    let output = run_script(distro, TOKEN_SCRIPT, PROBE_TIMEOUT)?;
    if !output.status.success() {
        return Err(
            SkeinError::unavailable(format!("WSL 发行版 {distro} 尚未创建 IPC token"))
                .with_retryable(true),
        );
    }
    parse_token_hex(&decode_wsl_text(&output.stdout))
}

pub async fn verify_endpoint(endpoint: &Endpoint, token: &[u8]) -> SkeinResult<Health> {
    let client_name = format!("skein-gui-wsl-probe/{VERSION}");
    let client = tokio::time::timeout(
        Duration::from_secs(2),
        IpcClient::connect_with_token(endpoint, token, client_name),
    )
    .await
    .map_err(|_| {
        SkeinError::new(ErrorCode::Timeout, "连接 WSL Linux 客户端超时").with_retryable(true)
    })??;
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        client.call(
            Request::new(methods::SYSTEM_HEALTH, json!({})),
            Duration::from_secs(3),
        ),
    )
    .await
    .map_err(|_| {
        SkeinError::new(ErrorCode::Timeout, "WSL Linux 客户端健康检查超时").with_retryable(true)
    })??;
    let value = response
        .result
        .ok_or_else(|| SkeinError::internal("WSL system.health returned no result"))?;
    serde_json::from_value(value)
        .map_err(|error| SkeinError::internal(format!("invalid WSL health result: {error}")))
}

fn pick_loopback_endpoint() -> SkeinResult<Endpoint> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| {
        SkeinError::unavailable(format!("无法选择 WSL loopback IPC 端口: {error}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| SkeinError::internal(format!("无法读取临时端口: {error}")))?
        .port();
    drop(listener);
    Endpoint::parse(&format!("tcp://127.0.0.1:{port}"))
}

fn list_distributions() -> SkeinResult<Vec<WslDistributionEntry>> {
    let mut command = wsl_command();
    command
        .arg("-l")
        .arg("-v")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = wait_with_timeout(
        spawn_command(command, "wsl -l -v")?,
        LIST_TIMEOUT,
        "wsl -l -v",
    )?;
    if !output.status.success() {
        return Err(SkeinError::new(
            ErrorCode::Unavailable,
            format!("无法发现 WSL 发行版: {}", summarize_stderr(&output.stderr)),
        ));
    }
    Ok(parse_wsl_distributions(&decode_wsl_text(&output.stdout)))
}

fn resolve_distribution(name: &str) -> SkeinResult<String> {
    Ok(resolve_entry(name)?.name)
}

fn resolve_entry(name: &str) -> SkeinResult<WslDistributionEntry> {
    let entries = list_distributions()?;
    entries
        .into_iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            SkeinError::new(ErrorCode::NotFound, format!("没有找到 WSL 发行版 `{name}`"))
        })
}

fn wsl_command() -> Command {
    let mut command = Command::new(WSL_EXE);
    command.env("WSL_UTF8", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn spawn_command(mut command: Command, label: &str) -> SkeinResult<Child> {
    command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SkeinError::new(
                ErrorCode::Unavailable,
                format!("未找到 WSL：无法执行 {label}"),
            )
        } else {
            SkeinError::unavailable(format!("无法执行 {label}: {error}"))
        }
    })
}

fn run_script(distro: &str, script: &str, timeout: Duration) -> SkeinResult<Output> {
    let mut command = wsl_command();
    command
        .arg("-d")
        .arg(distro)
        .arg("--exec")
        .arg("bash")
        .arg("-lc")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn_command(command, "WSL shell")?;
    wait_with_timeout(child, timeout, "WSL shell")
}

fn wait_with_timeout(mut child: Child, timeout: Duration, label: &str) -> SkeinResult<Output> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child.wait_with_output().map_err(|error| {
                    SkeinError::internal(format!("无法读取 {label} 输出: {error}"))
                });
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SkeinError::new(
                    ErrorCode::Timeout,
                    format!("{label} 执行超时（{} 秒）", timeout.as_secs()),
                )
                .with_retryable(true));
            }
            Err(error) => {
                return Err(SkeinError::internal(format!("无法等待 {label}: {error}")));
            }
        }
    }
}

fn locate_linux_binaries() -> SkeinResult<LinuxBinaries> {
    let mut candidates = Vec::new();
    if let Some(explicit) = env::var_os("SKEIN_LINUX_SIDECAR_DIR")
        .filter(|value| !value.is_empty())
        .or_else(|| env::var_os("VELA_LINUX_SIDECAR_DIR").filter(|value| !value.is_empty()))
    {
        candidates.push(PathBuf::from(explicit));
    }
    if let Ok(current) = env::current_exe()
        && let Some(parent) = current.parent()
    {
        candidates.push(parent.join("linux"));
        candidates.push(parent.join("resources").join("linux"));
        candidates.push(parent.join("Resources").join("linux"));
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tauri-resources")
            .join("linux"),
    );
    for directory in candidates {
        let daemon = directory.join("skein-daemon");
        let cli = directory.join("skein");
        if daemon.is_file() && cli.is_file() {
            return Ok(LinuxBinaries { daemon, cli });
        }
    }
    Err(SkeinError::new(
        ErrorCode::Unavailable,
        "未找到随包的 Linux 客户端二进制（linux/skein-daemon、linux/skein）；请运行 scripts/stage-linux-sidecars.ps1 或安装完整发布包",
    ))
}

fn ensure_windows() -> SkeinResult<()> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(SkeinError::new(
            ErrorCode::Unavailable,
            "WSL 控制仅在 Windows 桌面端可用",
        ))
    }
}

fn task_error(error: tokio::task::JoinError) -> SkeinError {
    SkeinError::internal(format!("WSL background task failed: {error}"))
}

fn validate_distribution_name(raw: &str) -> SkeinResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 128
        || trimmed.starts_with('-')
        || trimmed.chars().any(|character| character.is_control())
    {
        return Err(SkeinError::validation("invalid WSL distribution name"));
    }
    Ok(trimmed.to_owned())
}

fn decode_wsl_text(bytes: &[u8]) -> String {
    let decoded = if bytes.starts_with(&[0xff, 0xfe]) {
        decode_utf16(&bytes[2..], true)
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        decode_utf16(&bytes[2..], false)
    } else if bytes.len() >= 4 && looks_like_utf16(bytes) {
        let little_endian = bytes
            .iter()
            .skip(1)
            .step_by(2)
            .filter(|byte| **byte == 0)
            .count()
            >= bytes.iter().step_by(2).filter(|byte| **byte == 0).count();
        decode_utf16(bytes, little_endian)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    decoded.trim_start_matches('\u{feff}').replace('\0', "")
}

fn looks_like_utf16(bytes: &[u8]) -> bool {
    let zeroes = bytes.iter().filter(|byte| **byte == 0).count();
    zeroes * 4 >= bytes.len() * 2
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| {
            if little_endian {
                u16::from_le_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_be_bytes([chunk[0], chunk[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

fn parse_wsl_distributions(text: &str) -> Vec<WslDistributionEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let (is_default, body) = if let Some(rest) = line.trim_start().strip_prefix('*') {
            (true, rest.trim_start())
        } else {
            (false, line.trim_start())
        };
        if body.trim().is_empty() || is_wsl_header(body) {
            continue;
        }
        let columns = split_wsl_columns(body);
        let (name, state, version) = if columns.len() >= 3 {
            (
                columns[0].trim(),
                columns[1].trim(),
                columns[columns.len() - 1].trim(),
            )
        } else {
            let tokens: Vec<&str> = body.split_whitespace().collect();
            if tokens.len() < 3 {
                continue;
            }
            (tokens[0], tokens[1], tokens[tokens.len() - 1])
        };
        if name.is_empty() {
            continue;
        }
        let Some(parsed_version) = version
            .parse::<u8>()
            .ok()
            .filter(|version| matches!(version, 1 | 2))
        else {
            continue;
        };
        entries.push(WslDistributionEntry {
            name: name.to_owned(),
            state: normalize_wsl_state(state),
            wsl_version: Some(parsed_version),
            is_default,
        });
    }
    entries
}

fn is_wsl_header(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.split_whitespace().next() == Some("name")
        || body.trim_start().starts_with("名称")
        || lower.contains("version") && lower.contains("state")
}

fn split_wsl_columns(body: &str) -> Vec<&str> {
    let mut columns = Vec::new();
    let mut start = None;
    let mut whitespace_run = 0_usize;
    for (index, character) in body.char_indices() {
        if character.is_whitespace() {
            whitespace_run += 1;
            if whitespace_run >= 2
                && let Some(column_start) = start.take()
            {
                columns.push(body[column_start..index].trim());
            }
        } else {
            if start.is_none() {
                start = Some(index);
            }
            whitespace_run = 0;
        }
    }
    if let Some(column_start) = start {
        columns.push(body[column_start..].trim());
    }
    columns
        .into_iter()
        .filter(|column| !column.is_empty())
        .collect()
}

fn normalize_wsl_state(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("running") || raw.contains("正在运行") || raw.contains("运行中") {
        "running".to_owned()
    } else if lower.contains("stopped") || raw.contains("已停止") || raw.contains("停止") {
        "stopped".to_owned()
    } else {
        lower
    }
}

fn parse_probe_output(text: &str) -> ProbeResult {
    let mut values = HashMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.trim().split_once('=') {
            values.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    let installed = values.get("installed").is_some_and(|value| value == "1");
    let installed_version = values
        .get("version")
        .filter(|value| !value.is_empty())
        .cloned();
    let endpoint = values
        .get("endpoint")
        .filter(|value| !value.is_empty())
        .and_then(|value| Endpoint::parse(value).ok())
        .filter(|endpoint| matches!(endpoint, Endpoint::Tcp(_)));
    let pid = values
        .get("pid")
        .and_then(|value| value.parse::<u32>().ok());
    ProbeResult {
        data_dir: values.get("data").cloned().unwrap_or_default(),
        installed,
        installed_version,
        client_running: pid.is_some(),
        endpoint,
        pid,
    }
}

fn parse_token_hex(raw: &str) -> SkeinResult<Vec<u8>> {
    let token = raw.trim();
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(SkeinError::new(
            ErrorCode::AuthFailed,
            "WSL IPC token must be 64 hexadecimal characters",
        ));
    }
    hex::decode(token)
        .map_err(|_| SkeinError::new(ErrorCode::AuthFailed, "WSL IPC token is not valid hex"))
}

fn is_linux_x64_elf(bytes: &[u8]) -> bool {
    bytes.len() >= 20
        && bytes[..4] == [0x7f, b'E', b'L', b'F']
        && bytes[4] == 2
        && bytes[5] == 1
        && u16::from_le_bytes([bytes[18], bytes[19]]) == 0x3e
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn summarize_stderr(stderr: &[u8]) -> String {
    let text = decode_wsl_text(stderr);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "WSL 未返回错误详情".to_owned()
    } else {
        trimmed.chars().take(500).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utf8_wsl_distribution_table() {
        let entries = parse_wsl_distributions(
            "  NAME      STATE           VERSION\n* kali      Running         2\n  Ubuntu-24.04 Stopped      2\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            WslDistributionEntry {
                name: "kali".to_owned(),
                state: "running".to_owned(),
                wsl_version: Some(2),
                is_default: true,
            }
        );
        assert_eq!(entries[1].name, "Ubuntu-24.04");
        assert_eq!(entries[1].state, "stopped");
        assert!(!entries[1].is_default);
    }

    #[test]
    fn decodes_utf16_wsl_output_with_aliases() {
        let text = "  NAME    STATE    VERSION\n* kali    Running  2\n";
        let mut bytes = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = decode_wsl_text(&bytes);
        let entries = parse_wsl_distributions(&decoded);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "kali");
        assert_eq!(entries[0].state, "running");
    }

    #[test]
    fn parses_probe_output_and_validates_loopback_endpoint() {
        let probe = parse_probe_output(
            "data=/root/.local/share/skein\ninstalled=1\nversion=0.1.0\nendpoint=tcp://127.0.0.1:43127\npid=123\n",
        );
        assert!(probe.installed);
        assert_eq!(probe.installed_version.as_deref(), Some("0.1.0"));
        assert_eq!(
            probe.endpoint,
            Some(Endpoint::Tcp("127.0.0.1:43127".parse().unwrap()))
        );
        assert_eq!(probe.pid, Some(123));
        assert!(probe.client_running);

        let unsafe_probe = parse_probe_output("endpoint=tcp://0.0.0.0:43127\n");
        assert_eq!(unsafe_probe.endpoint, None);
    }

    #[test]
    fn validates_linux_sidecar_elf_header_and_tokens() {
        let mut elf = vec![0_u8; 32];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[18] = 0x3e;
        assert!(is_linux_x64_elf(&elf));
        elf[18] = 0x3d;
        assert!(!is_linux_x64_elf(&elf));

        let token = "ab".repeat(32);
        assert_eq!(parse_token_hex(&format!("{token}\n")).unwrap().len(), 32);
        assert!(parse_token_hex("not-a-token").is_err());
    }

    #[test]
    fn quotes_shell_values_and_builds_install_script() {
        let script = install_script("skein-daemon");
        assert!(script.contains("mv -f \"$TMP\" \"$BIN_DIR/$NAME\""));
        let quoted = shell_single_quote("a'b");
        assert_eq!(quoted, "'a'\\''b'");
    }

    #[test]
    fn rejects_unsafe_distribution_names() {
        assert_eq!(validate_distribution_name(" kali ").unwrap(), "kali");
        for invalid in ["", "-kali", "kali\nrm -rf /"] {
            assert!(validate_distribution_name(invalid).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a WSL distribution and staged Linux sidecars"]
    fn real_wsl_client_lifecycle() {
        let distro = env::var("SKEIN_TEST_WSL_DISTRO").unwrap_or_else(|_| "kali".to_owned());
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        runtime.block_on(async {
            let overview = discover();
            assert!(overview.available, "{:?}", overview.error);
            assert!(
                overview
                    .distributions
                    .iter()
                    .any(|distribution| distribution.name.eq_ignore_ascii_case(&distro))
            );

            let started = start_client(&distro).await.expect("start WSL client");
            assert!(started.installed == Some(true));
            assert_eq!(started.installed_version.as_deref(), Some(VERSION));
            assert!(started.client_running);
            let endpoint = started.endpoint.expect("WSL endpoint");
            assert!(endpoint.starts_with("tcp://127.0.0.1:"));

            let connection = prepare_connection(&distro)
                .await
                .expect("prepare WSL connection");
            let health = verify_endpoint(&connection.endpoint, &connection.token)
                .await
                .expect("verify WSL endpoint");
            assert_eq!(health.version, VERSION);

            let local_data = tempfile::tempdir().expect("local data dir");
            let local_paths =
                skein_ipc::AppPaths::resolve(Some(local_data.path()), None).expect("local paths");
            let bridge = crate::bridge::DaemonBridge::new(local_paths);
            let switched = bridge
                .switch_to_wsl(
                    connection.distribution.clone(),
                    connection.endpoint.clone(),
                    connection.token.clone(),
                    connection.data_dir.clone(),
                )
                .await;
            assert_eq!(switched.target_kind, "wsl");
            assert_eq!(switched.distribution.as_deref(), Some(distro.as_str()));
            let outcome = bridge
                .call(crate::bridge::BridgeRpcRequest {
                    method: methods::SYSTEM_HEALTH.to_owned(),
                    params: json!({}),
                    dry_run: false,
                    idempotency_key: None,
                    timeout_ms: Some(5_000),
                })
                .await
                .expect("bridge RPC through WSL daemon");
            assert_eq!(outcome.result["version"], VERSION);
            let local = bridge.switch_to_local().await;
            assert_eq!(local.target_kind, "local");
            assert!(local.distribution.is_none());

            let linux_path =
                translate_path(&distro, r"C:\Windows", true).expect("translate to WSL");
            assert!(linux_path.starts_with("/mnt/c/"), "{linux_path}");
            let windows_path =
                translate_path(&distro, &linux_path, false).expect("translate to Windows");
            assert!(
                windows_path.to_ascii_lowercase().starts_with(r"c:\windows"),
                "{windows_path}"
            );

            let stopped = stop_client(&distro).await.expect("stop WSL client");
            assert!(!stopped.client_running);
        });
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a WSL distribution and staged Linux sidecars"]
    fn real_wsl_configuration_sync() {
        use crate::wsl_share::{WslSyncDirection, WslSyncOptions, sync};
        use skein_daemon::vault::VaultBackendPreference;
        use skein_daemon::{DaemonConfig, spawn_daemon};
        use std::time::Duration;

        let distro = env::var("SKEIN_TEST_WSL_DISTRO").unwrap_or_else(|_| "kali".to_owned());
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        runtime.block_on(async {
            let connection = prepare_connection(&distro)
                .await
                .expect("prepare WSL connection");
            let local_data = tempfile::tempdir().expect("local data dir");
            let mut config =
                DaemonConfig::resolve(Some(local_data.path()), None).expect("daemon config");
            config.vault_backend = VaultBackendPreference::EncryptedFile;
            let local_paths = config.paths.clone();
            let local_daemon = spawn_daemon(config).await.expect("start local daemon");
            let local = IpcClient::connect(&local_paths, format!("skein-gui-sync-test/{VERSION}"))
                .await
                .expect("connect local daemon");

            let suffix = crate::wsl_share::random_hex(6).expect("random suffix");
            let credential_response = local
                .call(
                    Request::new(
                        methods::CREDENTIAL_IMPORT,
                        json!({
                            "kind": "ssh_password",
                            "label": format!("wsl-sync-{suffix}"),
                            "secret": "test-secret-value-for-sync",
                        }),
                    ),
                    Duration::from_secs(30),
                )
                .await
                .expect("import local credential");
            let credential_id = credential_response.result.unwrap()["id"]
                .as_str()
                .expect("credential id")
                .to_owned();
            let host_name = format!("wsl-sync-host-{suffix}");
            local
                .call(
                    Request::new(
                        methods::HOST_CREATE,
                        json!({
                            "name": host_name,
                            "hostname": "example.test",
                            "username": "root",
                            "credential_ref": credential_id,
                        }),
                    ),
                    Duration::from_secs(30),
                )
                .await
                .expect("create local host");

            let result = sync(
                &local_paths,
                &distro,
                WslSyncOptions {
                    credentials: true,
                    hosts: true,
                    servers: false,
                    direction: WslSyncDirection::ToWsl,
                },
            )
            .await
            .expect("sync local config to WSL");
            assert!(result.credentials_imported >= 1);
            assert!(result.hosts_created >= 1);

            let wsl_client = IpcClient::connect_with_token(
                &connection.endpoint,
                &connection.token,
                format!("skein-gui-sync-verify/{VERSION}"),
            )
            .await
            .expect("connect WSL daemon");
            let credentials = wsl_client
                .call(
                    Request::new(methods::CREDENTIAL_LIST, json!({})),
                    Duration::from_secs(10),
                )
                .await
                .expect("list WSL credentials");
            assert!(
                credentials.result.unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == credential_id)
            );
            let hosts = wsl_client
                .call(
                    Request::new(methods::HOST_LIST, json!({ "limit": 200, "offset": 0 })),
                    Duration::from_secs(10),
                )
                .await
                .expect("list WSL hosts");
            assert!(
                hosts.result.unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| {
                        item["name"] == host_name && item["credential_ref"] == credential_id
                    })
            );

            drop(local);
            drop(wsl_client);
            local_daemon.shutdown().await.expect("stop local daemon");
            let stopped = stop_client(&distro).await.expect("stop WSL client");
            assert!(!stopped.client_running);
        });
    }
}
