//! Windows Wintun virtual interface code path.
//!
//! `wintun.dll` is embedded at build time when staged via
//! `scripts/fetch-wintun.ps1` (or `SKEIN_WINTUN_DLL`). On first TUN use the
//! verified DLL bytes are extracted to `<data-dir>/runtime/wintun-<hash>.dll`
//! and loaded from that absolute path, so a single `skein-agent.exe` works
//! without a sidecar DLL. Debug builds without staged DLL fall back to a
//! sibling/search-path DLL for development only.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use async_trait::async_trait;
use ipnet::Ipv4Net;
use sha2::{Digest, Sha256};
use skein_types::{ErrorCode, SkeinError, SkeinResult, network::VirtualInterfaceState};
use tokio::sync::mpsc;

use super::{VirtualInterface, VirtualInterfaceOptions};

type Handle = *mut c_void;
const WAIT_OBJECT_0: u32 = 0;
const WINTUN_SESSION_CAPACITY: u32 = 0x10_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POWERSHELL_UTF8_PREAMBLE: &str = "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}; ";

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/wintun_embedded.rs"));
}

fn embedded_wintun_bytes() -> Option<&'static [u8]> {
    if !embedded::WINTUN_EMBEDDED {
        return None;
    }
    let payload = embedded::WINTUN_BLOB.strip_prefix(super::WINTUN_EMBEDDED_MARKER)?;
    if payload.len() < 64 || &payload[..2] != b"MZ" {
        return None;
    }
    Some(payload)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: Handle) -> i32;
    fn GetLastError() -> u32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
}

type CreateAdapterFn = unsafe extern "system" fn(*const u16, *const u16, *const u8) -> Handle;
type CloseAdapterFn = unsafe extern "system" fn(Handle);
type StartSessionFn = unsafe extern "system" fn(Handle, u32) -> Handle;
type EndSessionFn = unsafe extern "system" fn(Handle);
type ReceivePacketFn = unsafe extern "system" fn(Handle, *mut u32) -> *mut u8;
type ReleasePacketFn = unsafe extern "system" fn(Handle, *mut u8);
type AllocatePacketFn = unsafe extern "system" fn(Handle, u32) -> *mut u8;
type SendPacketFn = unsafe extern "system" fn(Handle, *mut u8);
type GetReadWaitEventFn = unsafe extern "system" fn(Handle) -> Handle;

struct WintunApi {
    module: Handle,
    create_adapter: CreateAdapterFn,
    close_adapter: CloseAdapterFn,
    start_session: StartSessionFn,
    end_session: EndSessionFn,
    receive_packet: ReceivePacketFn,
    release_receive_packet: ReleasePacketFn,
    allocate_send_packet: AllocatePacketFn,
    send_packet: SendPacketFn,
    get_read_wait_event: GetReadWaitEventFn,
}

// Function pointers into a loaded DLL are immutable and thread-safe; the
// Wintun packet ring itself supports concurrent read/write from two threads.
unsafe impl Send for WintunApi {}
unsafe impl Sync for WintunApi {}

impl Drop for WintunApi {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe {
                FreeLibrary(self.module);
            }
        }
    }
}

macro_rules! load_symbol {
    ($module:expr, $name:literal, $ty:ty) => {{
        let raw = concat!($name, "\0");
        let pointer = unsafe { GetProcAddress($module, raw.as_ptr()) };
        if pointer.is_null() {
            unsafe {
                FreeLibrary($module);
            }
            return Err(SkeinError::unavailable(format!(
                "wintun.dll does not export {}",
                $name
            )));
        }
        unsafe { std::mem::transmute::<*mut c_void, $ty>(pointer) }
    }};
}

fn load_wintun(runtime_dir: &Path) -> SkeinResult<Arc<WintunApi>> {
    let module = if let Some(bytes) = embedded_wintun_bytes() {
        let dll_path = release_wintun_dll(runtime_dir, bytes)?;
        load_library_absolute(&dll_path)?
    } else {
        load_development_wintun()?
    };
    if module.is_null() {
        return Err(SkeinError::unavailable(format!(
            "cannot load wintun.dll (GetLastError={})",
            unsafe { GetLastError() }
        )));
    }
    let create_adapter = load_symbol!(module, "WintunCreateAdapter", CreateAdapterFn);
    let close_adapter = load_symbol!(module, "WintunCloseAdapter", CloseAdapterFn);
    let start_session = load_symbol!(module, "WintunStartSession", StartSessionFn);
    let end_session = load_symbol!(module, "WintunEndSession", EndSessionFn);
    let receive_packet = load_symbol!(module, "WintunReceivePacket", ReceivePacketFn);
    let release_receive_packet =
        load_symbol!(module, "WintunReleaseReceivePacket", ReleasePacketFn);
    let allocate_send_packet = load_symbol!(module, "WintunAllocateSendPacket", AllocatePacketFn);
    let send_packet = load_symbol!(module, "WintunSendPacket", SendPacketFn);
    let get_read_wait_event = load_symbol!(module, "WintunGetReadWaitEvent", GetReadWaitEventFn);
    Ok(Arc::new(WintunApi {
        module,
        create_adapter,
        close_adapter,
        start_session,
        end_session,
        receive_packet,
        release_receive_packet,
        allocate_send_packet,
        send_packet,
        get_read_wait_event,
    }))
}

fn release_wintun_dll(runtime_dir: &Path, bytes: &[u8]) -> SkeinResult<PathBuf> {
    if bytes.len() < 64 || &bytes[..2] != b"MZ" {
        return Err(SkeinError::internal(
            "embedded wintun.dll is not a valid Windows PE image",
        ));
    }
    let base = std::path::absolute(runtime_dir).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot resolve Wintun runtime directory {}: {error}",
            runtime_dir.display()
        ))
    })?;
    let directory = base.join("runtime");
    std::fs::create_dir_all(&directory).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot create Wintun runtime directory {}: {error}",
            directory.display()
        ))
    })?;
    let digest = Sha256::digest(bytes);
    let short = hex::encode(&digest[..8]);
    let target = directory.join(format!("wintun-{short}.dll"));
    if std::fs::read(&target).ok().as_deref() != Some(bytes) {
        let temp = directory.join(format!("wintun-{short}.dll.tmp-{}", std::process::id()));
        std::fs::write(&temp, bytes).map_err(|error| {
            SkeinError::unavailable(format!(
                "cannot write embedded wintun.dll to {}: {error}",
                temp.display()
            ))
        })?;
        if let Err(error) = std::fs::rename(&temp, &target) {
            let existing_matches = std::fs::read(&target).ok().as_deref() == Some(bytes);
            let _ = std::fs::remove_file(&temp);
            if !existing_matches {
                return Err(SkeinError::unavailable(format!(
                    "cannot install embedded wintun.dll at {}: {error}",
                    target.display()
                )));
            }
        }
    }
    Ok(target)
}

fn widen_library_path(path: &Path) -> SkeinResult<Vec<u16>> {
    let absolute = std::path::absolute(path).map_err(|error| {
        SkeinError::unavailable(format!(
            "cannot resolve Wintun DLL path {}: {error}",
            path.display()
        ))
    })?;
    Ok(absolute
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect())
}

fn load_library_absolute(path: &Path) -> SkeinResult<Handle> {
    let wide = widen_library_path(path)?;
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(SkeinError::unavailable(format!(
            "cannot load wintun.dll from {} (GetLastError={})",
            path.display(),
            unsafe { GetLastError() }
        )));
    }
    Ok(module)
}

fn load_development_wintun() -> SkeinResult<Handle> {
    if let Ok(current) = std::env::current_exe()
        && let Some(sibling) = current.parent().map(|parent| parent.join("wintun.dll"))
        && sibling.is_file()
    {
        return load_library_absolute(&sibling);
    }
    let library_name: Vec<u16> = std::ffi::OsStr::new("wintun.dll")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let module = unsafe { LoadLibraryW(library_name.as_ptr()) };
    if module.is_null() {
        return Err(SkeinError::unavailable(format!(
            "this build does not embed wintun.dll and no wintun.dll was loadable (GetLastError={}); rebuild with wintun.dll staged via scripts/fetch-wintun.ps1 or SKEIN_WINTUN_DLL",
            unsafe { GetLastError() }
        )));
    }
    Ok(module)
}

pub async fn create(options: VirtualInterfaceOptions) -> SkeinResult<Arc<dyn VirtualInterface>> {
    let api = load_wintun(&options.runtime_dir)?;
    ensure_no_conflicting_route(&options.interface_name, &options.cidr).await?;
    // Store native handles as integers so they do not make the async state
    // machine non-Send across the PowerShell route/interface await points.
    let adapter = create_adapter(&api, &options.interface_name)? as usize;
    let session =
        unsafe { (api.start_session)(adapter as Handle, WINTUN_SESSION_CAPACITY) } as usize;
    if session == 0 {
        unsafe { (api.close_adapter)(adapter as Handle) };
        return Err(SkeinError::unavailable(
            "WintunStartSession failed; the Wintun driver may not be installed",
        ));
    }
    let read_event = unsafe { (api.get_read_wait_event)(session as Handle) } as usize;
    if read_event == 0 {
        unsafe {
            (api.end_session)(session as Handle);
            (api.close_adapter)(adapter as Handle);
        }
        return Err(SkeinError::unavailable(
            "WintunGetReadWaitEvent returned no event",
        ));
    }
    if let Err(error) = configure_interface(&options).await {
        unsafe {
            (api.end_session)(session as Handle);
            (api.close_adapter)(adapter as Handle);
        }
        return Err(error);
    }

    let closed = Arc::new(AtomicBool::new(false));
    let (packet_tx, packet_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let reader = spawn_reader(
        Arc::clone(&api),
        session,
        read_event,
        Arc::clone(&closed),
        packet_tx,
    );
    Ok(Arc::new(WindowsTun {
        name: options.interface_name,
        local_ip: options.local_virtual_ip,
        cidr: options.cidr,
        mtu: options.mtu,
        metric: options.metric,
        api,
        adapter,
        session,
        closed,
        reader: Mutex::new(Some(reader)),
        packets: tokio::sync::Mutex::new(packet_rx),
        cleaned: AtomicBool::new(false),
    }))
}

fn create_adapter(api: &WintunApi, name: &str) -> SkeinResult<Handle> {
    let display: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let tunnel_type: Vec<u16> = std::ffi::OsStr::new("Skein")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let adapter =
        unsafe { (api.create_adapter)(display.as_ptr(), tunnel_type.as_ptr(), std::ptr::null()) };
    if adapter.is_null() {
        return Err(SkeinError::unavailable(format!(
            "WintunCreateAdapter failed (GetLastError={}); run with administrator privileges",
            unsafe { GetLastError() }
        )));
    }
    Ok(adapter)
}

async fn ensure_no_conflicting_route(name: &str, cidr: &Ipv4Net) -> SkeinResult<()> {
    let script = format!(
        "$routes = @(Get-NetRoute -AddressFamily IPv4 -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.DestinationPrefix -eq '{}' -and $_.InterfaceAlias -ne '{}' }}); \
         if ($routes.Count -gt 0) {{ Write-Error 'SKEIN_ROUTE_CONFLICT'; exit 3 }}; exit 0",
        cidr, name
    );
    run_powershell(&script).await?;
    Ok(())
}

async fn configure_interface(options: &VirtualInterfaceOptions) -> SkeinResult<()> {
    let script = configure_interface_script(options);
    run_powershell(&script).await.map(|_| ())
}

fn configure_interface_script(options: &VirtualInterfaceOptions) -> String {
    let name = &options.interface_name;
    format!(
        "$ErrorActionPreference='Stop'; \
         New-NetIPAddress -InterfaceAlias '{name}' -IPAddress '{}' -PrefixLength 32 | Out-Null; \
         Set-NetIPInterface -InterfaceAlias '{name}' -InterfaceMetric {} -AddressFamily IPv4; \
         Set-NetIPInterface -InterfaceAlias '{name}' -AddressFamily IPv4 -NlMtuBytes {}; \
         New-NetRoute -DestinationPrefix '{}' -InterfaceAlias '{name}' -RouteMetric {} -PolicyStore ActiveStore | Out-Null",
        options.local_virtual_ip, options.metric, options.mtu, options.cidr, options.metric
    )
}

fn powershell_script(script: &str) -> String {
    format!("{POWERSHELL_UTF8_PREAMBLE}{script}")
}

fn decode_powershell_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (text, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(&bytes[2..]);
        return text.into_owned();
    }
    let (text, _, _) = encoding_rs::GBK.decode(bytes);
    text.into_owned()
}

async fn run_powershell(script: &str) -> SkeinResult<String> {
    let script = powershell_script(script);
    let mut command = tokio::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env_remove("PSModulePath")
        .creation_flags(CREATE_NO_WINDOW);
    let output = command
        .output()
        .await
        .map_err(|error| SkeinError::unavailable(format!("run powershell: {error}")))?;
    if output.status.success() {
        return Ok(decode_powershell_output(&output.stdout));
    }
    let stderr = decode_powershell_output(&output.stderr).trim().to_owned();
    if stderr.contains("SKEIN_ROUTE_CONFLICT") || output.status.code() == Some(3) {
        return Err(SkeinError::conflict(format!(
            "virtual subnet route conflicts with an existing interface: {stderr}"
        )));
    }
    let stderr_lower = stderr.to_ascii_lowercase();
    if stderr_lower.contains("access is denied")
        || stderr_lower.contains("administrator")
        || stderr_lower.contains("拒绝访问")
        || stderr_lower.contains("管理员")
    {
        return Err(SkeinError::new(
            ErrorCode::PermissionDenied,
            format!("configuring Wintun requires elevation: {stderr}"),
        ));
    }
    Err(SkeinError::unavailable(format!(
        "Wintun interface configuration failed: {stderr}"
    )))
}

fn spawn_reader(
    api: Arc<WintunApi>,
    session: usize,
    read_event: usize,
    closed: Arc<AtomicBool>,
    packets: mpsc::UnboundedSender<Vec<u8>>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        while !closed.load(Ordering::Relaxed) {
            let wait = unsafe { WaitForSingleObject(read_event as Handle, 100) };
            if wait != WAIT_OBJECT_0 {
                continue;
            }
            loop {
                let mut size = 0_u32;
                let packet = unsafe { (api.receive_packet)(session as Handle, &mut size) };
                if packet.is_null() {
                    break;
                }
                let bytes = unsafe { std::slice::from_raw_parts(packet, size as usize) }.to_vec();
                unsafe { (api.release_receive_packet)(session as Handle, packet) };
                if packets.send(bytes).is_err() {
                    return;
                }
                if closed.load(Ordering::Relaxed) {
                    return;
                }
            }
        }
    })
}

struct WindowsTun {
    name: String,
    local_ip: Ipv4Addr,
    cidr: Ipv4Net,
    mtu: u16,
    metric: u32,
    api: Arc<WintunApi>,
    adapter: usize,
    session: usize,
    closed: Arc<AtomicBool>,
    reader: Mutex<Option<JoinHandle<()>>>,
    packets: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    cleaned: AtomicBool,
}

impl WindowsTun {
    fn cleanup_route_sync(&self) {
        if self.cleaned.swap(true, Ordering::SeqCst) {
            return;
        }
        let script = format!(
            "$ErrorActionPreference='SilentlyContinue'; \
             Remove-NetRoute -DestinationPrefix '{}' -InterfaceAlias '{}' -Confirm:$false; \
             Remove-NetIPAddress -InterfaceAlias '{}' -IPAddress '{}' -Confirm:$false",
            self.cidr, self.name, self.name, self.local_ip
        );
        let mut command = std::process::Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env_remove("PSModulePath");
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = command.status();
    }

    fn stop_thread_and_adapter(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.reader.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        unsafe {
            (self.api.end_session)(self.session as Handle);
            (self.api.close_adapter)(self.adapter as Handle);
        }
    }
}

impl Drop for WindowsTun {
    fn drop(&mut self) {
        self.cleanup_route_sync();
        self.stop_thread_and_adapter();
    }
}

#[async_trait]
impl VirtualInterface for WindowsTun {
    fn state(&self) -> VirtualInterfaceState {
        let closed = self.closed.load(Ordering::SeqCst);
        VirtualInterfaceState {
            present: !closed,
            interface_name: if closed {
                None
            } else {
                Some(self.name.clone())
            },
            up: !closed,
            local_virtual_ip: if closed {
                None
            } else {
                Some(self.local_ip.to_string())
            },
            virtual_cidr: if closed {
                None
            } else {
                Some(self.cidr.to_string())
            },
            mtu: if closed { None } else { Some(self.mtu) },
            metric: if closed { None } else { Some(self.metric) },
            routes_installed: !closed,
        }
    }

    async fn read_packet(&self, buffer: &mut [u8]) -> SkeinResult<usize> {
        let mut receiver = self.packets.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(SkeinError::unavailable("Wintun interface is closed"));
        }
        match receiver.recv().await {
            Some(packet) => {
                if packet.len() > buffer.len() {
                    return Err(SkeinError::internal(format!(
                        "Wintun packet {} bytes exceeds buffer {}",
                        packet.len(),
                        buffer.len()
                    )));
                }
                buffer[..packet.len()].copy_from_slice(&packet);
                Ok(packet.len())
            }
            None => Err(SkeinError::unavailable("Wintun reader stopped")),
        }
    }

    async fn write_packet(&self, packet: &[u8]) -> SkeinResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(SkeinError::unavailable("Wintun interface is closed"));
        }
        let size = u32::try_from(packet.len())
            .map_err(|_| SkeinError::validation("packet too large for Wintun"))?;
        let target = unsafe { (self.api.allocate_send_packet)(self.session as Handle, size) };
        if target.is_null() {
            return Err(SkeinError::unavailable(
                "Wintun send ring is full; packet dropped",
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(packet.as_ptr(), target, packet.len());
            (self.api.send_packet)(self.session as Handle, target);
        }
        Ok(())
    }

    async fn close(&self) -> SkeinResult<()> {
        self.cleanup_route_sync();
        if !self.closed.swap(true, Ordering::SeqCst) {
            let handle = self.reader.lock().ok().and_then(|mut guard| guard.take());
            if let Some(handle) = handle
                && let Err(error) = tokio::task::spawn_blocking(move || {
                    let _ = handle.join();
                })
                .await
            {
                tracing::warn!(%error, "failed to join Wintun reader");
            }
            unsafe {
                (self.api.end_session)(self.session as Handle);
                (self.api.close_adapter)(self.adapter as Handle);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_options() -> VirtualInterfaceOptions {
        VirtualInterfaceOptions {
            interface_name: "Skein".to_owned(),
            local_virtual_ip: "10.233.0.2".parse().expect("test local ip"),
            cidr: "10.233.0.0/24".parse().expect("test cidr"),
            mtu: 1380,
            metric: 5300,
            runtime_dir: std::env::temp_dir().join("skein-wintun-test"),
        }
    }

    fn test_pe_bytes() -> Vec<u8> {
        let mut bytes = vec![0_u8; 512];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes
    }

    #[test]
    fn embedded_wintun_releases_to_data_runtime_dir_without_exe_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = test_pe_bytes();
        let first = release_wintun_dll(directory.path(), &bytes).unwrap();
        assert!(first.is_absolute());
        let expected_dir = std::path::absolute(directory.path())
            .unwrap()
            .join("runtime");
        assert_eq!(first.parent(), Some(expected_dir.as_path()));
        assert_eq!(std::fs::read(&first).unwrap(), bytes);
        let second = release_wintun_dll(directory.path(), &bytes).unwrap();
        assert_eq!(second, first, "same embedded DLL must reuse its path");
    }

    #[test]
    fn embedded_wintun_load_path_is_absolute_and_null_terminated() {
        let directory = tempfile::tempdir().unwrap();
        let dll_path = release_wintun_dll(directory.path(), &test_pe_bytes()).unwrap();
        let wide = widen_library_path(&dll_path).unwrap();
        assert_eq!(wide.last().copied(), Some(0));
        let decoded = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        let decoded_path = PathBuf::from(decoded);
        assert!(decoded_path.is_absolute());
        assert_eq!(decoded_path, std::path::absolute(&dll_path).unwrap());
    }

    #[test]
    fn missing_embedded_wintun_bytes_fail_explicitly() {
        let directory = tempfile::tempdir().unwrap();
        let error = release_wintun_dll(directory.path(), &[]).unwrap_err();
        assert!(error.message.contains("wintun"));
    }

    #[test]
    fn staged_embedded_wintun_blob_is_extracted_from_the_binary() {
        let Some(bytes) = embedded_wintun_bytes() else {
            return;
        };
        assert!(bytes.len() > 100_000, "unexpected embedded Wintun size");
        assert_eq!(&bytes[..2], b"MZ");
        let directory = tempfile::tempdir().unwrap();
        let released = release_wintun_dll(directory.path(), bytes).unwrap();
        assert_eq!(std::fs::read(&released).unwrap(), bytes);
        let mut blob = crate::tun::WINTUN_EMBEDDED_MARKER.to_vec();
        blob.extend_from_slice(bytes);
        assert!(crate::tun::binary_contains_embedded_wintun(&blob));
    }

    #[test]
    fn configure_interface_uses_set_netipinterface_mtu_for_windows_10() {
        let script = configure_interface_script(&test_options());
        assert!(script.contains(
            "Set-NetIPInterface -InterfaceAlias 'Skein' -AddressFamily IPv4 -NlMtuBytes 1380"
        ));
        assert!(script.contains(
            "Set-NetIPInterface -InterfaceAlias 'Skein' -InterfaceMetric 5300 -AddressFamily IPv4"
        ));
        assert!(script.contains(
            "New-NetIPAddress -InterfaceAlias 'Skein' -IPAddress '10.233.0.2' -PrefixLength 32"
        ));
        assert!(script.contains(
            "New-NetRoute -DestinationPrefix '10.233.0.0/24' -InterfaceAlias 'Skein' -RouteMetric 5300 -PolicyStore ActiveStore"
        ));
        assert!(!script.contains("Set-NetAdapter"));
        assert!(!script.contains("-MtuSize"));
    }

    #[test]
    fn powershell_script_enables_utf8_output_encoding() {
        let script = powershell_script("Write-Output 'ok'");
        assert!(script.starts_with(POWERSHELL_UTF8_PREAMBLE));
        assert!(script.contains("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8"));
    }

    #[test]
    fn every_powershell_spawn_suppresses_console_windows() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        let source = include_str!("windows.rs");
        let spawns = source
            .lines()
            .filter(|line| line.contains("process::Command::new(\"powershell.exe\")"))
            .count();
        let hidden = source
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                trimmed == ".creation_flags(CREATE_NO_WINDOW);"
                    || trimmed == "command.creation_flags(CREATE_NO_WINDOW);"
            })
            .count();
        assert_eq!(
            spawns, 2,
            "update the hidden-console test when adding spawns"
        );
        assert_eq!(
            hidden, spawns,
            "every powershell spawn must use CREATE_NO_WINDOW"
        );
    }

    #[test]
    fn powershell_output_decodes_utf8_and_gbk_fallback() {
        let expected = "Wintun 配置失败：拒绝访问";
        assert_eq!(decode_powershell_output(expected.as_bytes()), expected);
        let (gbk, _, had_errors) = encoding_rs::GBK.encode(expected);
        assert!(!had_errors);
        assert_eq!(decode_powershell_output(&gbk), expected);
    }

    #[tokio::test]
    async fn powershell_error_output_keeps_chinese_text() {
        let error =
            run_powershell("$ErrorActionPreference='Stop'; throw 'Wintun 配置失败：拒绝访问'")
                .await
                .expect_err("throwing script must fail");
        let text = error.to_string();
        assert!(text.contains("Wintun 配置失败：拒绝访问"), "{text}");
        assert!(!text.contains('\u{FFFD}'), "{text}");
    }

    #[tokio::test]
    async fn route_conflict_check_succeeds_when_no_route_exists() {
        let cidr: Ipv4Net = "203.0.113.0/24".parse().expect("test cidr");
        ensure_no_conflicting_route("Skein", &cidr)
            .await
            .expect("no conflict should be reported for an unused test subnet");
    }
}
