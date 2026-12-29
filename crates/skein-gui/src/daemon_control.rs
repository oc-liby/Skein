//! Desktop lifecycle for the local daemon: locating binaries, checking and
//! starting the managed service or a direct process, cross-platform login
//! autostart, and tray status updates.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use skein_ipc::{AppPaths, IpcClient};
use skein_types::{ErrorCode, Request, SkeinError, SkeinResult, rpc::methods};
use tauri::menu::{CheckMenuItem, MenuItem};
use tauri::tray::TrayIcon;
use tauri::{AppHandle, Manager};

use crate::AppState;

#[cfg(windows)]
const DEFAULT_AUTOSTART_NAME: &str = "Skein";
#[cfg(target_os = "macos")]
const MACOS_LAUNCH_AGENT_LABEL: &str = "dev.skein.daemon";
#[cfg(target_os = "macos")]
const MACOS_AUTOSTART_LABEL: &str = "dev.skein.ssh-manager.autostart";
#[cfg(windows)]
const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_LAUNCH_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct DaemonLaunchStatus {
    pub running: bool,
    pub version: Option<String>,
    pub service_installed: bool,
    pub service_active: bool,
    pub launch_mode: String,
    pub binary_path: Option<String>,
    pub autostart_enabled: bool,
    pub autostart_supported: bool,
    pub data_dir: String,
    pub endpoint: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStartResult {
    pub started: bool,
    pub already_running: bool,
    pub launch_mode: String,
    pub pid: Option<u32>,
    pub binary_path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutostartStatus {
    pub enabled: bool,
    pub supported: bool,
    pub path: String,
    pub message: Option<String>,
}

pub struct TrayHandles {
    pub tray: TrayIcon,
    pub status: MenuItem<tauri::Wry>,
    pub start_daemon: MenuItem<tauri::Wry>,
    pub autostart: CheckMenuItem<tauri::Wry>,
}

struct LifecycleProbe {
    service_installed: bool,
    service_active: bool,
    binary: Option<PathBuf>,
    autostart: Option<AutostartStatus>,
}

pub async fn daemon_launch_status(paths: &AppPaths) -> DaemonLaunchStatus {
    let running = endpoint_reachable(paths).await;
    let version = if running {
        probe_daemon_version(paths).await
    } else {
        None
    };
    let probe = tokio::task::spawn_blocking(|| {
        let (service_installed, service_active) = service_state();
        LifecycleProbe {
            service_installed,
            service_active,
            binary: locate_daemon_binary(),
            autostart: autostart_status().ok(),
        }
    })
    .await
    .unwrap_or(LifecycleProbe {
        service_installed: false,
        service_active: false,
        binary: None,
        autostart: None,
    });
    build_launch_status(paths, running, version, probe)
}

fn build_launch_status(
    paths: &AppPaths,
    running: bool,
    version: Option<String>,
    probe: LifecycleProbe,
) -> DaemonLaunchStatus {
    let LifecycleProbe {
        service_installed,
        service_active,
        binary,
        autostart,
    } = probe;
    let default_data_dir = using_default_data_dir(paths);
    let launch_mode = if running {
        "running"
    } else if service_installed && default_data_dir {
        "service"
    } else if binary.is_some() {
        "direct"
    } else {
        "unavailable"
    };
    let message = if running {
        None
    } else if launch_mode == "unavailable" {
        Some(
            "skein-daemon was not found on PATH, next to the GUI, or as an installed service"
                .to_owned(),
        )
    } else if launch_mode == "direct" && !default_data_dir {
        Some(
            "Using a custom data directory; the desktop app will launch skein-daemon directly"
                .to_owned(),
        )
    } else {
        None
    };
    DaemonLaunchStatus {
        running,
        version,
        service_installed,
        service_active,
        launch_mode: launch_mode.to_owned(),
        binary_path: binary.map(|path| path.display().to_string()),
        autostart_enabled: autostart.as_ref().is_some_and(|status| status.enabled),
        autostart_supported: autostart.as_ref().is_some_and(|status| status.supported),
        data_dir: paths.data_dir.display().to_string(),
        endpoint: paths.endpoint.display(),
        message,
    }
}

async fn probe_daemon_version(paths: &AppPaths) -> Option<String> {
    let client = tokio::time::timeout(
        Duration::from_millis(750),
        IpcClient::connect(paths, "skein-gui-local-version"),
    )
    .await
    .ok()?
    .ok()?;
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        client.call(
            Request::new(methods::SYSTEM_HEALTH, json!({})),
            Duration::from_secs(2),
        ),
    )
    .await
    .ok()?
    .ok()?;
    response.result?.get("version")?.as_str().map(str::to_owned)
}

pub async fn start_daemon(paths: &AppPaths) -> SkeinResult<DaemonStartResult> {
    if endpoint_reachable(paths).await {
        return Ok(DaemonStartResult {
            started: false,
            already_running: true,
            launch_mode: "running".to_owned(),
            pid: read_lock_pid(&paths.lock_path),
            binary_path: locate_daemon_binary().map(|path| path.display().to_string()),
            message: "Skein daemon is already running".to_owned(),
        });
    }

    if using_default_data_dir(paths) {
        let service_installed = tokio::task::spawn_blocking(|| service_state().0)
            .await
            .unwrap_or(false);
        let started = if service_installed {
            tokio::task::spawn_blocking(start_installed_service)
                .await
                .unwrap_or(false)
        } else {
            false
        };
        if started && wait_for_endpoint(paths, Duration::from_secs(6)).await {
            return Ok(DaemonStartResult {
                started: true,
                already_running: false,
                launch_mode: "service".to_owned(),
                pid: read_lock_pid(&paths.lock_path),
                binary_path: locate_daemon_binary().map(|path| path.display().to_string()),
                message: "Skein daemon started through the installed system service".to_owned(),
            });
        }
    }

    let binary = locate_daemon_binary().ok_or_else(|| {
        SkeinError::new(
            ErrorCode::Unavailable,
            "skein-daemon was not found; install the Skein package or set SKEIN_DAEMON_BIN",
        )
    })?;
    let binary_for_spawn = binary.clone();
    let paths_for_spawn = paths.clone();
    let child_pid = tokio::task::spawn_blocking(move || {
        spawn_daemon_process(&paths_for_spawn, &binary_for_spawn)
    })
    .await
    .map_err(|error| SkeinError::internal(format!("daemon spawn task failed: {error}")))??;

    if wait_for_endpoint(paths, Duration::from_secs(8)).await {
        return Ok(DaemonStartResult {
            started: true,
            already_running: false,
            launch_mode: "direct".to_owned(),
            pid: read_lock_pid(&paths.lock_path).or(Some(child_pid)),
            binary_path: Some(binary.display().to_string()),
            message: "Skein daemon started".to_owned(),
        });
    }

    let log_path = paths.data_dir.join("run").join("daemon-launch.log");
    let log_path_for_read = log_path.clone();
    let log_tail = tokio::task::spawn_blocking(move || read_log_tail(&log_path_for_read))
        .await
        .unwrap_or_default();
    let mut error = SkeinError::new(
        ErrorCode::Unavailable,
        format!(
            "Skein daemon did not become ready at {}; inspect {}",
            paths.endpoint.display(),
            log_path.display()
        ),
    )
    .with_retryable(true)
    .with_details(serde_json::json!({
        "binary": binary.display().to_string(),
        "data_dir": paths.data_dir.display().to_string(),
        "log_path": log_path.display().to_string(),
    }));
    if !log_tail.is_empty() {
        error = error.with_details(serde_json::json!({
            "log_tail": log_tail,
        }));
    }
    Err(error)
}

fn spawn_daemon_process(paths: &AppPaths, binary: &Path) -> SkeinResult<u32> {
    fs::create_dir_all(paths.data_dir.join("run")).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create Skein runtime directory {}: {error}",
            paths.data_dir.join("run").display()
        ))
    })?;

    let log_path = paths.data_dir.join("run").join("daemon-launch.log");
    let log_handle = prepare_launch_log(&log_path).ok();
    let (stdout, stderr) = match &log_handle {
        Some(file) => (
            Stdio::from(file.try_clone().map_err(|error| {
                SkeinError::unavailable(format!("cannot prepare daemon log: {error}"))
            })?),
            Stdio::from(file.try_clone().map_err(|error| {
                SkeinError::unavailable(format!("cannot prepare daemon log: {error}"))
            })?),
        ),
        None => (Stdio::null(), Stdio::null()),
    };

    let mut command = Command::new(binary);
    command
        .arg("--data-dir")
        .arg(&paths.data_dir)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    detach(&mut command);

    let child = command.spawn().map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot start Skein daemon at {}: {error}",
            binary.display()
        ))
    })?;
    let child_pid = child.id();
    spawn_reaper(child);
    Ok(child_pid)
}

pub fn update_tray_status(app: &AppHandle, connected: bool, state: &str, daemon_pid: Option<u32>) {
    let Some(app_state) = app.try_state::<AppState>() else {
        return;
    };
    let guard = app_state
        .tray
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(handles) = guard.as_ref() else {
        return;
    };
    let status_label = if connected {
        match daemon_pid {
            Some(pid) => format!("守护进程：在线（PID {pid}）"),
            None => "守护进程：在线".to_owned(),
        }
    } else if state == "connecting" || state == "reconnecting" {
        "守护进程：连接中".to_owned()
    } else {
        "守护进程：离线".to_owned()
    };
    let _ = handles.status.set_text(status_label);
    let _ = handles.start_daemon.set_enabled(!connected);
    let _ = handles.start_daemon.set_text(if connected {
        "守护进程运行中"
    } else {
        "启动守护进程"
    });
    let autostart_enabled = autostart_status()
        .map(|status| status.enabled)
        .unwrap_or(false);
    let _ = handles.autostart.set_checked(autostart_enabled);
    let _ = handles.tray.set_tooltip(Some(if connected {
        "Skein SSH Manager — 在线"
    } else {
        "Skein SSH Manager — 离线"
    }));
}

pub fn autostart_status() -> SkeinResult<AutostartStatus> {
    let Some(_path) = autostart_path()? else {
        return Ok(AutostartStatus {
            enabled: false,
            supported: false,
            path: "unsupported".to_owned(),
            message: Some("login autostart is not supported on this platform".to_owned()),
        });
    };
    #[cfg(target_os = "linux")]
    {
        let enabled = _path.is_file()
            && fs::read_to_string(&_path)
                .map(|contents| !contents.lines().any(|line| line.trim() == "Hidden=true"))
                .unwrap_or(false);
        Ok(AutostartStatus {
            enabled,
            supported: true,
            path: _path.display().to_string(),
            message: None,
        })
    }
    #[cfg(target_os = "macos")]
    {
        Ok(AutostartStatus {
            enabled: _path.is_file(),
            supported: true,
            path: _path.display().to_string(),
            message: Some("changes take effect at the next login".to_owned()),
        })
    }
    #[cfg(windows)]
    {
        let output = console_command("reg.exe")
            .args(["query", WINDOWS_RUN_KEY, "/v", DEFAULT_AUTOSTART_NAME])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                SkeinError::unavailable(format!("cannot query Windows autostart state: {error}"))
            })?;
        Ok(AutostartStatus {
            enabled: output.status.success(),
            supported: true,
            path: format!("{WINDOWS_RUN_KEY}\\{DEFAULT_AUTOSTART_NAME}"),
            message: None,
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Ok(AutostartStatus {
            enabled: false,
            supported: false,
            path: "unsupported".to_owned(),
            message: Some("login autostart is not supported on this platform".to_owned()),
        })
    }
}

pub fn set_autostart(enabled: bool) -> SkeinResult<AutostartStatus> {
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = enabled;
        return autostart_status();
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let path = autostart_path()?.ok_or_else(|| {
            SkeinError::new(
                ErrorCode::Unavailable,
                "login autostart is not supported on this platform",
            )
        })?;
        #[cfg(target_os = "linux")]
        {
            if enabled {
                let executable = current_executable()?;
                let contents = linux_autostart_entry(&executable);
                write_private_file(&path, contents.as_bytes(), false)?;
            } else if path.exists() {
                fs::remove_file(&path).map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot remove autostart entry {}: {error}",
                        path.display()
                    ))
                })?;
            }
        }
        #[cfg(target_os = "macos")]
        {
            if enabled {
                let executable = current_executable()?;
                let contents = macos_launch_agent(&executable);
                write_private_file(&path, contents.as_bytes(), false)?;
            } else if path.exists() {
                fs::remove_file(&path).map_err(|error| {
                    SkeinError::unavailable(format!(
                        "cannot remove LaunchAgent {}: {error}",
                        path.display()
                    ))
                })?;
            }
        }
        #[cfg(windows)]
        {
            if enabled {
                let executable = current_executable()?;
                let command = format!("\"{}\" --minimized", executable.display());
                let status = console_command("reg.exe")
                    .args([
                        "add",
                        WINDOWS_RUN_KEY,
                        "/v",
                        DEFAULT_AUTOSTART_NAME,
                        "/t",
                        "REG_SZ",
                        "/d",
                        &command,
                        "/f",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|error| {
                        SkeinError::unavailable(format!("cannot enable Windows autostart: {error}"))
                    })?;
                if !status.success() {
                    return Err(SkeinError::unavailable(
                        "reg.exe failed to enable Windows autostart",
                    ));
                }
            } else {
                let status = console_command("reg.exe")
                    .args([
                        "delete",
                        WINDOWS_RUN_KEY,
                        "/v",
                        DEFAULT_AUTOSTART_NAME,
                        "/f",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|error| {
                        SkeinError::unavailable(format!(
                            "cannot disable Windows autostart: {error}"
                        ))
                    })?;
                let _ = (status, &path);
            }
        }
        autostart_status()
    }
}

async fn endpoint_reachable(paths: &AppPaths) -> bool {
    tokio::time::timeout(
        Duration::from_millis(750),
        IpcClient::connect(paths, "skein-gui-probe"),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .is_some()
}

async fn wait_for_endpoint(paths: &AppPaths, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if endpoint_reachable(paths).await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn using_default_data_dir(paths: &AppPaths) -> bool {
    skein_ipc::default_data_dir()
        .map(|default| default == paths.data_dir)
        .unwrap_or(false)
}

fn read_lock_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn locate_daemon_binary() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("SKEIN_DAEMON_BIN")
        .filter(|value| !value.is_empty())
        .or_else(|| env::var_os("VELA_DAEMON_BIN").filter(|value| !value.is_empty()))
    {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }

    let names = [
        if cfg!(windows) {
            "skein-daemon.exe"
        } else {
            "skein-daemon"
        },
        "skein-daemon",
    ];
    if let Ok(current) = env::current_exe() {
        let mut directories = Vec::new();
        if let Some(parent) = current.parent() {
            directories.push(parent.to_path_buf());
            if cfg!(target_os = "macos")
                && let Some(contents) = parent.parent()
            {
                directories.push(contents.join("Resources"));
                directories.push(contents.join("Helpers"));
            }
            if let Some(prefix) = parent.parent() {
                directories.push(prefix.join("bin"));
            }
        }
        for directory in directories {
            for name in names {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    let path_var = env::var_os("PATH")?;
    for directory in env::split_paths(&path_var) {
        for name in names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn prepare_launch_log(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(path)
        .map(|meta| meta.len() > MAX_LAUNCH_LOG_BYTES)
        .unwrap_or(false)
    {
        let rotated = path.with_extension("log.1");
        let _ = fs::rename(path, rotated);
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

fn read_log_tail(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let mut buffer = Vec::new();
    let _ = file.read_to_end(&mut buffer);
    let start = buffer.len().saturating_sub(2_048);
    String::from_utf8_lossy(&buffer[start..]).trim().to_owned()
}

fn spawn_reaper(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and only detaches the child from
        // the desktop session so closing the GUI does not terminate the daemon.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
}

fn console_command(program: &str) -> Command {
    let mut command = Command::new(program);
    hide_console_window(&mut command);
    command
}

#[cfg(windows)]
fn hide_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut Command) {}

fn current_executable() -> SkeinResult<PathBuf> {
    env::current_exe().map_err(|error| {
        SkeinError::unavailable(format!("cannot resolve the Skein executable path: {error}"))
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(target_os = "linux")]
fn autostart_path() -> SkeinResult<Option<PathBuf>> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".config")));
    Ok(base.map(|directory| directory.join("autostart").join("skein.desktop")))
}

#[cfg(target_os = "macos")]
fn autostart_path() -> SkeinResult<Option<PathBuf>> {
    Ok(home_dir().map(|home| {
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{MACOS_AUTOSTART_LABEL}.plist"))
    }))
}

#[cfg(windows)]
fn autostart_path() -> SkeinResult<Option<PathBuf>> {
    Ok(Some(PathBuf::from(WINDOWS_RUN_KEY)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn autostart_path() -> SkeinResult<Option<PathBuf>> {
    Ok(None)
}

#[cfg(target_os = "linux")]
fn linux_autostart_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Skein\n\
         Comment=Skein SSH Manager\n\
         Exec={} --minimized\n\
         TryExec={}\n\
         Icon=dev.skein.ssh-manager\n\
         Terminal=false\n\
         Categories=Network;RemoteAccess;\n\
         X-GNOME-Autostart-enabled=true\n",
        desktop_exec_quote(&executable.display().to_string()),
        executable.display()
    )
}

#[cfg(any(target_os = "linux", test))]
fn desktop_exec_quote(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 2);
    output.push('"');
    for character in value.chars() {
        match character {
            '%' => output.push_str("%%"),
            '"' | '`' | '$' | '\\' => {
                output.push('\\');
                output.push(character);
            }
            _ => output.push(character),
        }
    }
    output.push('"');
    output
}

#[cfg(target_os = "macos")]
fn macos_launch_agent(executable: &Path) -> String {
    let program = xml_escape(&executable.display().to_string());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>Label</key><string>{MACOS_AUTOSTART_LABEL}</string>\n\
           <key>ProgramArguments</key>\n\
           <array>\n\
             <string>{program}</string>\n\
             <string>--minimized</string>\n\
           </array>\n\
           <key>RunAtLoad</key><true/>\n\
           <key>ProcessType</key><string>Interactive</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_private_file(path: &Path, contents: &[u8], private: bool) -> SkeinResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot create autostart directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if private { 0o600 } else { 0o644 });
    }
    let mut file = options.open(&temp).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot write autostart file {}: {error}",
            temp.display()
        ))
    })?;
    file.write_all(contents).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot write autostart file {}: {error}",
            temp.display()
        ))
    })?;
    file.sync_all().map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot flush autostart file {}: {error}",
            temp.display()
        ))
    })?;
    drop(file);
    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&temp, path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot install autostart file {}: {error}",
            path.display()
        ))
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn command_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn service_state() -> (bool, bool) {
    let user_unit = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".config")))
        .map(|config| {
            config
                .join("systemd")
                .join("user")
                .join("skein-daemon.service")
        });
    let system_unit = PathBuf::from("/etc/systemd/system/skein-daemon.service");
    let user_installed = user_unit.as_ref().is_some_and(|path| path.is_file());
    let system_installed = system_unit.is_file();
    let installed = user_installed || system_installed;
    let active = (user_installed
        && command_succeeds("systemctl", &["--user", "is-active", "skein-daemon"]))
        || (system_installed && command_succeeds("systemctl", &["is-active", "skein-daemon"]));
    (installed, active)
}

#[cfg(target_os = "linux")]
fn start_installed_service() -> bool {
    let user_unit = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".config")))
        .map(|config| {
            config
                .join("systemd")
                .join("user")
                .join("skein-daemon.service")
        });
    if user_unit.as_ref().is_some_and(|path| path.is_file()) {
        return command_succeeds("systemctl", &["--user", "start", "skein-daemon"]);
    }
    if Path::new("/etc/systemd/system/skein-daemon.service").is_file() {
        return command_succeeds("systemctl", &["start", "skein-daemon"]);
    }
    false
}

#[cfg(target_os = "macos")]
fn service_state() -> (bool, bool) {
    let agent = home_dir().map(|home| {
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist"))
    });
    let daemon =
        PathBuf::from("/Library/LaunchDaemons").join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist"));
    let agent_installed = agent.as_ref().is_some_and(|path| path.is_file());
    let daemon_installed = daemon.is_file();
    let installed = agent_installed || daemon_installed;
    let uid = unsafe { libc::getuid() };
    let active = (agent_installed
        && command_succeeds(
            "launchctl",
            &["print", &format!("gui/{uid}/{MACOS_LAUNCH_AGENT_LABEL}")],
        ))
        || (daemon_installed
            && command_succeeds(
                "launchctl",
                &["print", &format!("system/{MACOS_LAUNCH_AGENT_LABEL}")],
            ));
    (installed, active)
}

#[cfg(target_os = "macos")]
fn start_installed_service() -> bool {
    let uid = unsafe { libc::getuid() };
    let agent = home_dir().map(|home| {
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist"))
    });
    if agent.as_ref().is_some_and(|path| path.is_file()) {
        return command_succeeds(
            "launchctl",
            &[
                "kickstart",
                "-k",
                &format!("gui/{uid}/{MACOS_LAUNCH_AGENT_LABEL}"),
            ],
        );
    }
    command_succeeds(
        "launchctl",
        &[
            "kickstart",
            "-k",
            &format!("system/{MACOS_LAUNCH_AGENT_LABEL}"),
        ],
    )
}

#[cfg(windows)]
fn service_state() -> (bool, bool) {
    match console_command("sc.exe")
        .args(["query", "SkeinDaemon"])
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            (true, text.contains("RUNNING") || text.contains(" 4 "))
        }
        _ => (false, false),
    }
}

#[cfg(windows)]
fn start_installed_service() -> bool {
    console_command("sc.exe")
        .args(["start", "SkeinDaemon"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn service_state() -> (bool, bool) {
    (false, false)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn start_installed_service() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_desktop_exec_paths_and_marks_minimized_start() {
        let quoted = desktop_exec_quote("/opt/Skein App/$bin");
        assert_eq!(quoted, "\"/opt/Skein App/\\$bin\"");
        #[cfg(target_os = "linux")]
        {
            let entry = linux_autostart_entry(Path::new("/opt/Skein App/skein-gui"));
            assert!(entry.contains("Type=Application"));
            assert!(entry.contains("--minimized"));
            assert!(entry.contains("Exec=\"/opt/Skein App/skein-gui\" --minimized"));
        }
    }

    #[test]
    fn escapes_xml_for_launch_agent_paths() {
        assert_eq!(
            xml_escape("/Applications/Skein & <Co>/\"bin\""),
            "/Applications/Skein &amp; &lt;Co&gt;/&quot;bin&quot;"
        );
    }

    #[test]
    fn quotes_percent_and_reads_lock_pid() {
        assert_eq!(
            desktop_exec_quote("/tmp/100%/skein-gui"),
            "\"/tmp/100%%/skein-gui\""
        );
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("daemon.lock");
        std::fs::write(&lock, "4242\n").unwrap();
        assert_eq!(read_lock_pid(&lock), Some(4242));
    }

    #[test]
    fn console_commands_keep_the_program_name() {
        assert_eq!(console_command("reg.exe").get_program(), "reg.exe");
        assert_eq!(console_command("sc.exe").get_program(), "sc.exe");
    }

    #[cfg(windows)]
    #[test]
    fn windows_console_commands_all_suppress_console_windows() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        let source = include_str!("daemon_control.rs");
        let raw_reg = ["Command::new(", "\"reg.exe\"", ")"].concat();
        let raw_sc = ["Command::new(", "\"sc.exe\"", ")"].concat();
        assert!(!source.contains(raw_reg.as_str()));
        assert!(!source.contains(raw_sc.as_str()));
        assert!(source.contains("console_command(\"reg.exe\")"));
        assert!(source.contains("console_command(\"sc.exe\")"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn starts_real_daemon_and_reaches_ipc() {
        let Some(current) = std::env::current_exe().ok() else {
            return;
        };
        let Some(daemon) = current
            .ancestors()
            .skip(1)
            .map(|directory| directory.join("skein-daemon"))
            .find(|candidate| candidate.is_file())
        else {
            eprintln!(
                "skipping GUI daemon start test: skein-daemon is not built next to any test ancestor"
            );
            return;
        };
        // SAFETY: no other test in this binary reads SKEIN_DAEMON_BIN concurrently.
        unsafe {
            std::env::set_var("SKEIN_DAEMON_BIN", &daemon);
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path()), None).unwrap();
        let result = start_daemon(&paths).await.expect("start daemon");
        assert!(result.started || result.already_running);
        assert!(endpoint_reachable(&paths).await);

        if let Some(pid) = read_lock_pid(&paths.lock_path) {
            // SAFETY: pid was read from this test's dedicated daemon lock file.
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while endpoint_reachable(&paths).await && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!endpoint_reachable(&paths).await);
    }
}
