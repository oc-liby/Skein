#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Skein's native desktop shell. It owns the tray icon and window while all
//! product state stays in the long-running daemon reached through local IPC.

mod bridge;
mod daemon_control;
mod update;
mod window_state;
mod wsl;
mod wsl_share;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bridge::{BridgeRpcRequest, BridgeStatus, DaemonBridge, RpcOutcome};
use daemon_control::{
    AutostartStatus, DaemonLaunchStatus, DaemonStartResult, TrayHandles, autostart_status,
    daemon_launch_status, set_autostart, start_daemon, update_tray_status,
};
use fs2::FileExt;
use serde::Deserialize;
use skein_ipc::AppPaths;
use skein_types::{SkeinError, SkeinResult};
use tauri::{
    AppHandle, Manager, RunEvent, WindowEvent,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use window_state::WindowStateStore;
use wsl::{WslDistributionStatus, WslOverview};
use wsl_share::{WslSyncOptions, WslSyncResult};

const ACTIVATION_FILE: &str = "gui.activate";
const INSTANCE_LOCK_FILE: &str = "gui.lock";
const MAX_EXPORT_FILE_BYTES: usize = 64 * 1024 * 1024;

pub struct AppState {
    bridge: Arc<DaemonBridge>,
    window_state: WindowStateStore,
    activation_path: PathBuf,
    tray: Mutex<Option<TrayHandles>>,
    update_lock: tokio::sync::Mutex<()>,
    _instance_lock: Option<File>,
}

struct InstanceGuard {
    _file: File,
    activation_path: PathBuf,
}

enum InstanceAcquisition {
    Primary(InstanceGuard),
    AlreadyRunning,
}

#[derive(Debug, Clone, Deserialize)]
struct SaveExportRequest {
    file_name: String,
    contents: String,
}

#[tauri::command]
async fn bridge_rpc(
    state: tauri::State<'_, AppState>,
    request: BridgeRpcRequest,
) -> Result<RpcOutcome, SkeinError> {
    state.bridge.call(request).await
}

#[tauri::command]
fn bridge_status(state: tauri::State<'_, AppState>) -> BridgeStatus {
    state.bridge.status()
}

#[tauri::command]
fn bridge_reconnect(state: tauri::State<'_, AppState>) -> BridgeStatus {
    state.bridge.request_reconnect();
    state.bridge.status()
}

#[tauri::command]
async fn daemon_control_status(
    state: tauri::State<'_, AppState>,
) -> Result<DaemonLaunchStatus, SkeinError> {
    let paths = state.bridge.paths().clone();
    Ok(daemon_launch_status(&paths).await)
}

#[tauri::command]
async fn daemon_start(state: tauri::State<'_, AppState>) -> Result<DaemonStartResult, SkeinError> {
    let paths = state.bridge.paths().clone();
    let bridge = state.bridge.clone();
    let result = start_daemon(&paths).await?;
    if result.started || result.already_running {
        bridge.request_reconnect();
    }
    Ok(result)
}

#[tauri::command]
async fn wsl_status() -> Result<WslOverview, SkeinError> {
    tauri::async_runtime::spawn_blocking(wsl::discover)
        .await
        .map_err(|error| SkeinError::internal(format!("WSL discovery task failed: {error}")))
}

#[tauri::command]
async fn wsl_start(distribution: String) -> Result<WslDistributionStatus, SkeinError> {
    wsl::start_client(&distribution).await
}

#[tauri::command]
async fn wsl_stop(
    state: tauri::State<'_, AppState>,
    distribution: String,
) -> Result<WslDistributionStatus, SkeinError> {
    let status = wsl::stop_client(&distribution).await?;
    if state.bridge.is_wsl_target()
        && state
            .bridge
            .target_distribution()
            .is_some_and(|current| current.eq_ignore_ascii_case(&status.name))
    {
        state.bridge.switch_to_local().await;
    }
    Ok(status)
}

#[tauri::command]
async fn wsl_connect(
    state: tauri::State<'_, AppState>,
    distribution: String,
) -> Result<BridgeStatus, SkeinError> {
    let connection = wsl::prepare_connection(&distribution).await?;
    let name = connection.distribution.clone();
    let _ = state
        .bridge
        .switch_to_wsl(
            connection.distribution,
            connection.endpoint,
            connection.token,
            connection.data_dir,
        )
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let status = state.bridge.status();
        if status.daemon_connected
            && status.target_kind == "wsl"
            && status.distribution.as_deref() == Some(name.as_str())
        {
            return Ok(status);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tauri::command]
async fn wsl_disconnect(state: tauri::State<'_, AppState>) -> Result<BridgeStatus, SkeinError> {
    Ok(state.bridge.switch_to_local().await)
}

#[tauri::command]
async fn wsl_sync(
    state: tauri::State<'_, AppState>,
    distribution: String,
    options: WslSyncOptions,
) -> Result<WslSyncResult, SkeinError> {
    let paths = state.bridge.paths().clone();
    wsl_share::sync(&paths, &distribution, options).await
}

#[tauri::command]
async fn autostart_get() -> Result<AutostartStatus, SkeinError> {
    tauri::async_runtime::spawn_blocking(autostart_status)
        .await
        .map_err(|error| SkeinError::internal(format!("autostart task failed: {error}")))?
}

#[tauri::command]
async fn autostart_set(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<AutostartStatus, SkeinError> {
    let status = tauri::async_runtime::spawn_blocking(move || set_autostart(enabled))
        .await
        .map_err(|error| SkeinError::internal(format!("autostart task failed: {error}")))??;
    let bridge_status = state.bridge.status();
    update_tray_status(
        &app,
        bridge_status.daemon_connected,
        &bridge_status.state,
        bridge_status.daemon_pid,
    );
    Ok(status)
}

#[tauri::command]
fn save_export_file(app: AppHandle, request: SaveExportRequest) -> Result<String, SkeinError> {
    let file_name = sanitize_export_file_name(&request.file_name)?;
    if request.contents.len() > MAX_EXPORT_FILE_BYTES {
        return Err(SkeinError::validation(
            "export file exceeds the 64 MiB size limit",
        ));
    }
    let directory = app
        .path()
        .download_dir()
        .or_else(|_| app.path().app_data_dir())
        .map_err(|error| {
            SkeinError::unavailable(format!("cannot resolve an export directory: {error}"))
        })?;
    fs::create_dir_all(&directory).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create export directory {}: {error}",
            directory.display()
        ))
    })?;
    let path = unique_export_path(&directory, &file_name);
    write_export_file(&path, request.contents.as_bytes()).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot write export file {}: {error}",
            path.display()
        ))
    })?;
    Ok(path.display().to_string())
}

#[tauri::command]
fn open_in_folder(path: String) -> Result<(), SkeinError> {
    let folder = resolve_folder_target(Path::new(&path))?;
    let mut command = if cfg!(target_os = "windows") {
        let mut command = std::process::Command::new("explorer.exe");
        command.arg(&folder);
        command
    } else if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("open");
        command.arg(&folder);
        command
    } else {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(&folder);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map_err(|error| {
        SkeinError::unavailable(format!("cannot open folder {}: {error}", folder.display()))
    })?;
    Ok(())
}

fn resolve_folder_target(path: &Path) -> SkeinResult<PathBuf> {
    if !path.is_absolute() {
        return Err(SkeinError::validation("folder path must be absolute"));
    }
    if !path.exists() {
        return Err(SkeinError::not_found(format!(
            "folder path does not exist: {}",
            path.display()
        )));
    }
    if path.is_dir() {
        return Ok(path.to_path_buf());
    }
    path.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| SkeinError::validation("path has no parent directory"))
}

fn sanitize_export_file_name(raw: &str) -> SkeinResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
    {
        return Err(SkeinError::validation("invalid export file name"));
    }
    if !trimmed
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(SkeinError::validation(
            "export file name may only contain ASCII letters, digits, '.', '_' and '-'",
        ));
    }
    Ok(trimmed.to_owned())
}

fn unique_export_path(directory: &Path, file_name: &str) -> PathBuf {
    let candidate = directory.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, extension) = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, extension),
        _ => (file_name, ""),
    };
    for index in 1..=9_999 {
        let name = if extension.is_empty() {
            format!("{stem}-{index}")
        } else {
            format!("{stem}-{index}.{extension}")
        };
        let candidate = directory.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    directory.join(format!(
        "{stem}-{}-{}.{extension}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ))
}

fn write_export_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn is_lock_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

fn acquire_single_instance(data_dir: &Path) -> SkeinResult<InstanceAcquisition> {
    fs::create_dir_all(data_dir).map_err(|error| {
        SkeinError::internal(format!(
            "cannot create GUI data directory {}: {error}",
            data_dir.display()
        ))
    })?;
    let lock_path = data_dir.join(INSTANCE_LOCK_FILE);
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&lock_path).map_err(|error| {
        SkeinError::internal(format!("cannot open {}: {error}", lock_path.display()))
    })?;
    let activation_path = data_dir.join(ACTIVATION_FILE);
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.set_len(0);
            let _ = write!(file, "{}", std::process::id());
            let _ = file.sync_all();
            write_activation_signal(&activation_path, "primary");
            Ok(InstanceAcquisition::Primary(InstanceGuard {
                _file: file,
                activation_path,
            }))
        }
        Err(error) if is_lock_contended(&error) => {
            write_activation_signal(&activation_path, "activate");
            Ok(InstanceAcquisition::AlreadyRunning)
        }
        Err(error) => Err(SkeinError::internal(format!(
            "cannot acquire GUI instance lock {}: {error}",
            lock_path.display()
        ))),
    }
}

fn write_activation_signal(path: &Path, prefix: &str) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let payload = format!("{prefix}:{}:{nanos}\n", std::process::id());
    let _ = fs::write(path, payload);
}

fn spawn_activation_watcher(app: AppHandle, activation_path: PathBuf) {
    tauri::async_runtime::spawn(async move {
        let mut seen = tokio::fs::read_to_string(&activation_path)
            .await
            .unwrap_or_default();
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            interval.tick().await;
            if let Ok(current) = tokio::fs::read_to_string(&activation_path).await
                && current != seen
            {
                seen = current;
                show_main_window(&app);
            }
        }
    });
}

fn save_window_state(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Some(window) = app.get_webview_window("main") {
            state.window_state.capture(&window);
        }
        state.window_state.flush();
    }
}

fn main() {
    let paths = match AppPaths::resolve(None, None) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("skein-gui: cannot resolve Skein paths: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = paths.ensure_directories() {
        eprintln!("skein-gui: cannot prepare Skein directories: {error}");
        std::process::exit(1);
    }

    let (instance_lock, activation_path) = match acquire_single_instance(&paths.data_dir) {
        Ok(InstanceAcquisition::Primary(guard)) => (Some(guard._file), guard.activation_path),
        Ok(InstanceAcquisition::AlreadyRunning) => return,
        Err(error) => {
            eprintln!("skein-gui: single-instance guard failed: {error}");
            (None, paths.data_dir.join(ACTIVATION_FILE))
        }
    };

    let bridge = Arc::new(DaemonBridge::new(paths.clone()));
    let window_state = WindowStateStore::load(&paths.data_dir);
    let app_state = AppState {
        bridge: bridge.clone(),
        window_state: window_state.clone(),
        activation_path,
        tray: Mutex::new(None),
        update_lock: tokio::sync::Mutex::new(()),
        _instance_lock: instance_lock,
    };
    let start_minimized = std::env::args_os().any(|argument| argument == "--minimized");

    let builder = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            bridge_rpc,
            bridge_status,
            bridge_reconnect,
            save_export_file,
            open_in_folder,
            daemon_control_status,
            daemon_start,
            wsl_status,
            wsl_start,
            wsl_stop,
            wsl_connect,
            wsl_disconnect,
            wsl_sync,
            autostart_get,
            autostart_set,
            update::update_config_get,
            update::update_config_set,
            update::update_check,
            update::update_download,
            update::update_install
        ])
        .setup(move |app| {
            let handle = app.handle().clone();

            if let Some(window) = app.get_webview_window("main") {
                window_state.apply(&window);
                if start_minimized {
                    let _ = window.hide();
                }
            }

            let status_item = MenuItem::with_id(
                app,
                "daemon-status",
                "守护进程：连接中",
                false,
                None::<&str>,
            )?;
            let show = MenuItem::with_id(app, "show", "显示 Skein", true, None::<&str>)?;
            let start_daemon_item =
                MenuItem::with_id(app, "start-daemon", "启动守护进程", true, None::<&str>)?;
            let reconnect =
                MenuItem::with_id(app, "reconnect", "重新连接守护进程", true, None::<&str>)?;
            let autostart_enabled = autostart_status()
                .map(|status| status.enabled)
                .unwrap_or(false);
            let autostart = CheckMenuItem::with_id(
                app,
                "toggle-autostart",
                "开机自启",
                true,
                autostart_enabled,
                None::<&str>,
            )?;
            let reset_window =
                MenuItem::with_id(app, "reset-window", "重置窗口位置", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出 Skein", true, None::<&str>)?;
            let separator_top = PredefinedMenuItem::separator(app)?;
            let separator_bottom = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(
                app,
                &[
                    &status_item,
                    &separator_top,
                    &show,
                    &start_daemon_item,
                    &reconnect,
                    &autostart,
                    &reset_window,
                    &separator_bottom,
                    &quit,
                ],
            )?;

            let mut tray = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip("Skein SSH Manager — 离线")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "start-daemon" => {
                        show_main_window(app);
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let Some(state) = app.try_state::<AppState>() else {
                                return;
                            };
                            let paths = state.bridge.paths().clone();
                            let bridge = state.bridge.clone();
                            match start_daemon(&paths).await {
                                Ok(_) => bridge.request_reconnect(),
                                Err(error) => {
                                    eprintln!(
                                        "skein-gui: failed to start daemon: [{}] {}",
                                        error.code, error.message
                                    );
                                }
                            }
                        });
                    }
                    "reconnect" => {
                        if let Some(state) = app.try_state::<AppState>() {
                            state.bridge.request_reconnect();
                        }
                        show_main_window(app);
                    }
                    "toggle-autostart" => {
                        let enabled = !autostart_status()
                            .map(|status| status.enabled)
                            .unwrap_or(false);
                        if let Err(error) = set_autostart(enabled) {
                            eprintln!(
                                "skein-gui: failed to update autostart: [{}] {}",
                                error.code, error.message
                            );
                        }
                        if let Some(state) = app.try_state::<AppState>() {
                            let bridge_status = state.bridge.status();
                            update_tray_status(
                                app,
                                bridge_status.daemon_connected,
                                &bridge_status.state,
                                bridge_status.daemon_pid,
                            );
                        }
                    }
                    "reset-window" => {
                        if let (Some(state), Some(window)) =
                            (app.try_state::<AppState>(), app.get_webview_window("main"))
                        {
                            state.window_state.reset(&window);
                        }
                        show_main_window(app);
                    }
                    "quit" => {
                        save_window_state(app);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            let tray = tray.build(app)?;
            app.state::<AppState>()
                .tray
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .replace(TrayHandles {
                    tray,
                    status: status_item,
                    start_daemon: start_daemon_item,
                    autostart,
                });

            bridge.spawn_event_supervisor(handle.clone());

            let activation_path = app.state::<AppState>().activation_path.clone();
            spawn_activation_watcher(handle.clone(), activation_path);

            let flush_store = window_state.clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(2));
                loop {
                    interval.tick().await;
                    flush_store.flush();
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if let Some(state) = window.try_state::<AppState>() {
                    state.window_state.capture(window);
                    state.window_state.flush();
                }
                let _ = window.hide();
                api.prevent_close();
            }
            WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
                if let Some(state) = window.try_state::<AppState>() {
                    state.window_state.capture(window);
                }
            }
            _ => {}
        });

    let app = builder
        .build(tauri::generate_context!())
        .expect("failed to build Skein desktop shell");
    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { .. } | RunEvent::Exit => save_window_state(app_handle),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_file_names_are_strictly_sanitized() {
        assert_eq!(
            sanitize_export_file_name("skein-hosts-2026-12-21.json").unwrap(),
            "skein-hosts-2026-12-21.json"
        );
        assert!(sanitize_export_file_name("../escape.json").is_err());
        assert!(sanitize_export_file_name("bad name.json").is_err());
        assert!(sanitize_export_file_name("").is_err());
        assert!(sanitize_export_file_name("a/b.json").is_err());
    }

    #[test]
    fn unique_export_path_avoids_overwriting() {
        let dir = std::env::temp_dir().join(format!(
            "skein-export-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let first = unique_export_path(&dir, "hosts.json");
        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("hosts.json")
        );
        fs::write(&first, b"{}").expect("write first export");
        let second = unique_export_path(&dir, "hosts.json");
        assert_eq!(
            second.file_name().and_then(|name| name.to_str()),
            Some("hosts-1.json")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_single_instance_lock_contention() {
        let dir = tempfile::tempdir().expect("temp dir");
        let lock_path = dir.path().join(INSTANCE_LOCK_FILE);
        let first = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock");
        first.try_lock_exclusive().expect("first lock");
        let second = OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open second handle");
        let error = second.try_lock_exclusive().expect_err("second lock fails");
        assert!(is_lock_contended(&error));
        assert!(!is_lock_contended(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied"
        )));
    }

    #[test]
    fn folder_target_must_be_existing_absolute_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(
            resolve_folder_target(dir.path()).expect("existing directory"),
            dir.path()
        );
        let file = dir.path().join("agent.exe");
        fs::write(&file, b"fake").expect("write file");
        assert_eq!(
            resolve_folder_target(&file).expect("file parent"),
            dir.path()
        );
        assert!(resolve_folder_target(Path::new("relative/path")).is_err());
        assert!(resolve_folder_target(&dir.path().join("missing")).is_err());
    }
}
