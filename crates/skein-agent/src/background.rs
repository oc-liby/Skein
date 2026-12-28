//! Background-process helpers for the single-binary Agent.
//!
//! The Agent keeps all mutable state under one data directory. Background runs
//! redirect stdio to `<data_dir>/logs/agent.log`, record the child PID in
//! `<data_dir>/agent.pid`, and stop gracefully when `<data_dir>/agent.stop`
//! appears or the process receives a termination signal.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
pub const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[cfg(windows)]
pub const fn background_creation_flags() -> u32 {
    DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
}

/// Clear `HANDLE_FLAG_INHERIT` on the launcher's standard handles so the
/// detached background process cannot keep a caller's stdout/stderr pipe open
/// after the short-lived launcher exits.
#[cfg(windows)]
pub fn detach_standard_handles_from_inheritance() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if !handle.is_null() && handle as isize != -1 {
            // SAFETY: standard handles are valid kernel handles owned by this
            // process; clearing the inherit flag does not close them.
            unsafe {
                SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Resolve the per-user/default Agent data directory without requiring a
/// config file. An explicit `--data-dir` or config `data_dir` always wins.
pub fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(program_data) =
            std::env::var_os("ProgramData").filter(|value| !value.is_empty())
        {
            return PathBuf::from(program_data).join("Skein").join("Agent");
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(local).join("Skein").join("Agent");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Skein")
                .join("Agent");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(xdg).join("skein-agent");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("skein-agent");
        }
    }
    std::env::temp_dir().join("skein-agent")
}

/// Human-readable default data directory for exported start-command notes.
pub const fn display_data_dir(platform: &str) -> &'static str {
    match platform.as_bytes() {
        b"windows" => r"C:\ProgramData\Skein\Agent",
        b"macos" => "~/Library/Application Support/Skein/Agent",
        _ => "~/.local/share/skein-agent",
    }
}

pub fn log_file(data_dir: &Path) -> PathBuf {
    data_dir.join("logs").join("agent.log")
}

pub fn pid_file(data_dir: &Path) -> PathBuf {
    data_dir.join("agent.pid")
}

pub fn stop_file(data_dir: &Path) -> PathBuf {
    data_dir.join("agent.stop")
}

pub fn prepare_log_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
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

pub fn write_pid(path: &Path, pid: u32) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{pid}\n"))
}

pub fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0)
}

pub fn remove_pid_if_matches(path: &Path, pid: u32) {
    if read_pid(path) == Some(pid) {
        let _ = fs::remove_file(path);
    }
}

pub fn clear_stale_pid(path: &Path) -> Option<u32> {
    let Some(pid) = read_pid(path) else {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        return None;
    };
    if process_alive(pid) {
        Some(pid)
    } else {
        let _ = fs::remove_file(path);
        None
    }
}

pub fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !process_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 performs only kernel-level existence/permission checks.
    let result = unsafe { libc::kill(pid as i32, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: handles returned by OpenProcess are closed below; pointers are valid.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0_u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

#[cfg(unix)]
pub fn terminate_process(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: SIGKILL is only used after the graceful stop-file wait times out.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) == 0 }
}

#[cfg(windows)]
pub fn terminate_process(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    if pid == 0 {
        return false;
    }
    // SAFETY: handles returned by OpenProcess are closed below.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = TerminateProcess(handle, 1) != 0;
        CloseHandle(handle);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_paths_are_derived_from_data_dir() {
        let root = Path::new("agent-data");
        assert_eq!(log_file(root), root.join("logs").join("agent.log"));
        assert_eq!(pid_file(root), root.join("agent.pid"));
        assert_eq!(stop_file(root), root.join("agent.stop"));
        assert_eq!(display_data_dir("windows"), r"C:\ProgramData\Skein\Agent");
        assert_eq!(display_data_dir("linux"), "~/.local/share/skein-agent");
    }

    #[test]
    fn pid_file_round_trips_and_stale_values_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let path = pid_file(directory.path());
        write_pid(&path, 4242).unwrap();
        assert_eq!(read_pid(&path), Some(4242));
        remove_pid_if_matches(&path, 9999);
        assert_eq!(read_pid(&path), Some(4242));
        remove_pid_if_matches(&path, 4242);
        assert_eq!(read_pid(&path), None);
        fs::write(&path, "not-a-pid").unwrap();
        assert_eq!(read_pid(&path), None);
        assert_eq!(clear_stale_pid(&path), None);
        assert!(!path.exists());
    }

    #[test]
    fn log_file_is_created_with_parent_directory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("nested")
            .join("logs")
            .join("agent.log");
        let mut file = prepare_log_file(&path).unwrap();
        use std::io::Write as _;
        writeln!(file, "hello").unwrap();
        assert!(path.is_file());
    }

    #[cfg(windows)]
    #[test]
    fn background_child_is_detached_and_windowless() {
        let flags = background_creation_flags();
        assert_ne!(flags & DETACHED_PROCESS, 0);
        assert_ne!(flags & CREATE_NO_WINDOW, 0);
        assert_ne!(flags & CREATE_NEW_PROCESS_GROUP, 0);
    }
}
