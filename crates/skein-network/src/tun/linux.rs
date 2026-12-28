//! Linux TUN implementation using `/dev/net/tun` and `iproute2`.

use std::ffi::CString;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use ipnet::Ipv4Net;
use skein_types::{ErrorCode, SkeinError, SkeinResult, network::VirtualInterfaceState};
use tokio::io::unix::AsyncFd;
use tokio::process::Command as AsyncCommand;

use super::{VirtualInterface, VirtualInterfaceOptions};

const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
const IFF_TUN: libc::c_short = 0x0001;
const IFF_NO_PI: libc::c_short = 0x1000;

#[repr(C)]
struct IfReq {
    ifr_name: [libc::c_char; libc::IFNAMSIZ],
    ifr_flags: libc::c_short,
    _padding: [u8; 22],
}

pub async fn create(options: VirtualInterfaceOptions) -> SkeinResult<Arc<dyn VirtualInterface>> {
    if !tun_available() {
        return Err(SkeinError::new(
            ErrorCode::PermissionDenied,
            "/dev/net/tun is unavailable; install/load the tun module or grant CAP_NET_ADMIN",
        ));
    }
    let name = options.interface_name.trim().to_owned();
    let cidr = options.cidr;
    let ip = options.local_virtual_ip;

    ensure_interface_absent(&name).await?;
    ensure_no_conflicting_route(cidr, &name).await?;

    let fd = open_tun_device(&name)?;
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    // SAFETY: `file` owns the valid TUN fd for the entire lifetime of the AsyncFd.
    let async_fd = unsafe { AsyncFd::register(file) }.map_err(|error| {
        SkeinError::internal(format!("cannot register TUN fd with tokio: {error}"))
    })?;
    let iface = Arc::new(LinuxTun {
        name: name.clone(),
        local_ip: ip,
        cidr,
        mtu: options.mtu,
        metric: options.metric,
        fd: async_fd,
        closed: AtomicBool::new(false),
    });

    // Configure only the host address (/32) and the virtual subnet route so
    // the kernel never installs or changes a default route.
    let setup = async {
        run_ip(&["link", "set", "dev", &name, "mtu", &options.mtu.to_string()]).await?;
        run_ip(&["addr", "add", &format!("{ip}/32"), "dev", &name]).await?;
        run_ip(&["link", "set", "dev", &name, "up"]).await?;
        run_ip(&[
            "route",
            "add",
            &cidr.to_string(),
            "dev",
            &name,
            "metric",
            &options.metric.to_string(),
        ])
        .await?;
        Ok::<(), SkeinError>(())
    }
    .await;

    if let Err(error) = setup {
        iface.cleanup_sync();
        return Err(error);
    }
    Ok(iface)
}

pub fn tun_available() -> bool {
    std::path::Path::new("/dev/net/tun").exists()
}

fn open_tun_device(name: &str) -> SkeinResult<libc::c_int> {
    let path = CString::new("/dev/net/tun").expect("static path has no NUL");
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        return Err(map_os_error("open /dev/net/tun", error));
    }
    let mut request = IfReq {
        ifr_name: [0; libc::IFNAMSIZ],
        ifr_flags: IFF_TUN | IFF_NO_PI,
        _padding: [0; 22],
    };
    for (slot, byte) in request.ifr_name.iter_mut().zip(name.as_bytes()) {
        *slot = *byte as libc::c_char;
    }
    let result = unsafe { libc::ioctl(fd, TUNSETIFF as _, &mut request) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(map_os_error("configure TUN interface", error));
    }
    Ok(fd)
}

fn map_os_error(context: &str, error: std::io::Error) -> SkeinError {
    match error.raw_os_error() {
        Some(libc::EPERM) | Some(libc::EACCES) => SkeinError::new(
            ErrorCode::PermissionDenied,
            format!("{context}: {error} (CAP_NET_ADMIN or root is required)"),
        ),
        _ => SkeinError::unavailable(format!("{context}: {error}")),
    }
}

async fn run_ip(args: &[&str]) -> SkeinResult<String> {
    let output = AsyncCommand::new("ip")
        .args(args)
        .output()
        .await
        .map_err(|error| SkeinError::unavailable(format!("run `ip`: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(
            if stderr.contains("Operation not permitted") || stderr.contains("Permission denied") {
                SkeinError::new(
                    ErrorCode::PermissionDenied,
                    format!("ip {} failed: {stderr}", args.join(" ")),
                )
            } else {
                SkeinError::unavailable(format!("ip {} failed: {stderr}", args.join(" ")))
            },
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn ensure_interface_absent(name: &str) -> SkeinResult<()> {
    let output = AsyncCommand::new("ip")
        .args(["link", "show", "dev", name])
        .output()
        .await
        .map_err(|error| SkeinError::unavailable(format!("check interface {name}: {error}")))?;
    if output.status.success() {
        return Err(SkeinError::conflict(format!(
            "interface {name} already exists; another virtual-LAN runtime may be active"
        )));
    }
    Ok(())
}

async fn ensure_no_conflicting_route(cidr: Ipv4Net, name: &str) -> SkeinResult<()> {
    let output = AsyncCommand::new("ip")
        .args(["route", "show", "exact", &cidr.to_string()])
        .output()
        .await
        .map_err(|error| SkeinError::unavailable(format!("inspect route table: {error}")))?;
    if !output.status.success() {
        return Err(SkeinError::unavailable("cannot inspect existing routes"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.contains(&format!("dev {name}")) {
            return Err(SkeinError::conflict(format!(
                "virtual subnet {cidr} already has a route outside {name}: {line}"
            )));
        }
    }
    Ok(())
}

struct LinuxTun {
    name: String,
    local_ip: Ipv4Addr,
    cidr: Ipv4Net,
    mtu: u16,
    metric: u32,
    fd: AsyncFd<std::fs::File>,
    closed: AtomicBool,
}

impl LinuxTun {
    fn cleanup_sync(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = Command::new("ip")
            .args(["route", "del", &self.cidr.to_string(), "dev", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("ip")
            .args([
                "addr",
                "del",
                &format!("{}/32", self.local_ip),
                "dev",
                &self.name,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("ip")
            .args(["link", "set", "dev", &self.name, "down"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

impl Drop for LinuxTun {
    fn drop(&mut self) {
        self.cleanup_sync();
    }
}

#[async_trait]
impl VirtualInterface for LinuxTun {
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
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Err(SkeinError::unavailable("virtual interface is closed"));
            }
            let mut guard = self.fd.readable().await.map_err(|error| {
                SkeinError::unavailable(format!("wait for TUN readability: {error}"))
            })?;
            let result = guard.try_io(|inner| {
                let fd = inner.get_ref().as_raw_fd();
                let count = unsafe {
                    libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len())
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            });
            match result {
                Ok(Ok(len)) => return Ok(len),
                Ok(Err(error)) => {
                    if error.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(SkeinError::unavailable(format!("read TUN packet: {error}")));
                }
                Err(_would_block) => continue,
            }
        }
    }

    async fn write_packet(&self, packet: &[u8]) -> SkeinResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(SkeinError::unavailable("virtual interface is closed"));
        }
        loop {
            let mut guard = self.fd.writable().await.map_err(|error| {
                SkeinError::unavailable(format!("wait for TUN writability: {error}"))
            })?;
            let result = guard.try_io(|inner| {
                let fd = inner.get_ref().as_raw_fd();
                let count = unsafe {
                    libc::write(fd, packet.as_ptr().cast::<libc::c_void>(), packet.len())
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            });
            match result {
                Ok(Ok(len)) if len == packet.len() => return Ok(()),
                Ok(Ok(len)) => {
                    return Err(SkeinError::internal(format!(
                        "partial TUN write: {len}/{} bytes",
                        packet.len()
                    )));
                }
                Ok(Err(error)) => {
                    if error.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(SkeinError::unavailable(format!(
                        "write TUN packet: {error}"
                    )));
                }
                Err(_would_block) => continue,
            }
        }
    }

    async fn close(&self) -> SkeinResult<()> {
        self.cleanup_sync();
        Ok(())
    }
}
