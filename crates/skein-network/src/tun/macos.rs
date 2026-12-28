//! macOS utun implementation.
//!
//! The code path is compile-checked on macOS targets and uses the standard
//! `com.apple.net.utun_control` kernel control plus `/sbin/ifconfig` and
//! `/sbin/route`. Runtime verification on a macOS host is tracked as a known
//! limitation until exercised in a macOS CI runner.

use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use ipnet::Ipv4Net;
use skein_types::{ErrorCode, SkeinError, SkeinResult, network::VirtualInterfaceState};
use tokio::io::unix::AsyncFd;
use tokio::process::Command;

use super::{VirtualInterface, VirtualInterfaceOptions};

const AF_SYSTEM: libc::c_int = 32;
const AF_SYS_CONTROL: u16 = 2;
const SYSPROTO_CONTROL: libc::c_int = 2;
const UTUN_OPT_IFNAME: libc::c_int = 2;
const CTLIOCGINFO: libc::c_ulong = 0xc064_4e03;
const UTUN_CONTROL_NAME: &str = "com.apple.net.utun_control";

#[repr(C)]
struct CtlInfo {
    ctl_id: u32,
    ctl_name: [u8; 96],
}

#[repr(C)]
struct SockaddrCtl {
    sc_len: u8,
    sc_family: u8,
    ss_sysaddr: u16,
    sc_id: u32,
    sc_unit: u32,
    sc_reserved: [u32; 5],
}

pub async fn create(options: VirtualInterfaceOptions) -> SkeinResult<Arc<dyn VirtualInterface>> {
    let (fd, kernel_name) = open_utun()?;
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    // SAFETY: `file` owns the valid utun fd for the entire lifetime of the AsyncFd.
    let async_fd = unsafe { AsyncFd::register(file) }.map_err(|error| {
        SkeinError::internal(format!("cannot register utun fd with tokio: {error}"))
    })?;
    let interface_name = options.interface_name.clone();

    let setup = async {
        let netmask = prefix_to_netmask(options.cidr.prefix_len());
        run_tool(
            "/sbin/ifconfig",
            &[
                &kernel_name,
                "inet",
                &options.local_virtual_ip.to_string(),
                &options.local_virtual_ip.to_string(),
                "netmask",
                &netmask,
                "mtu",
                &options.mtu.to_string(),
                "up",
            ],
        )
        .await?;
        run_tool(
            "/sbin/route",
            &[
                "-n",
                "add",
                "-net",
                &options.cidr.to_string(),
                "-interface",
                &kernel_name,
            ],
        )
        .await?;
        Ok::<(), SkeinError>(())
    }
    .await;

    if let Err(error) = setup {
        let _ = Command::new("/sbin/route")
            .args([
                "-n",
                "delete",
                "-net",
                &options.cidr.to_string(),
                "-interface",
                &kernel_name,
            ])
            .status()
            .await;
        let _ = Command::new("/sbin/ifconfig")
            .args([&kernel_name, "down"])
            .status()
            .await;
        return Err(error);
    }

    Ok(Arc::new(MacOsUtun {
        name: interface_name,
        kernel_name,
        local_ip: options.local_virtual_ip,
        cidr: options.cidr,
        mtu: options.mtu,
        metric: options.metric,
        fd: async_fd,
        closed: AtomicBool::new(false),
    }))
}

fn open_utun() -> SkeinResult<(libc::c_int, String)> {
    let fd = unsafe { libc::socket(AF_SYSTEM, libc::SOCK_DGRAM, SYSPROTO_CONTROL) };
    if fd < 0 {
        return Err(SkeinError::new(
            ErrorCode::PermissionDenied,
            format!(
                "cannot open macOS utun socket: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    let mut info = CtlInfo {
        ctl_id: 0,
        ctl_name: [0; 96],
    };
    let control = UTUN_CONTROL_NAME.as_bytes();
    info.ctl_name[..control.len()].copy_from_slice(control);
    let result = unsafe { libc::ioctl(fd, CTLIOCGINFO as _, &mut info) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(SkeinError::new(
            ErrorCode::PermissionDenied,
            format!("cannot resolve utun kernel control: {error}"),
        ));
    }
    for unit in 0_u32..256 {
        let address = SockaddrCtl {
            sc_len: std::mem::size_of::<SockaddrCtl>() as u8,
            sc_family: AF_SYSTEM as u8,
            ss_sysaddr: AF_SYS_CONTROL,
            sc_id: info.ctl_id,
            sc_unit: unit + 1,
            sc_reserved: [0; 5],
        };
        let connected = unsafe {
            libc::connect(
                fd,
                (&address as *const SockaddrCtl).cast::<libc::sockaddr>(),
                std::mem::size_of::<SockaddrCtl>() as libc::socklen_t,
            )
        };
        if connected == 0 {
            let mut name = [0_u8; 64];
            let mut len = name.len() as libc::socklen_t;
            let got = unsafe {
                libc::getsockopt(
                    fd,
                    SYSPROTO_CONTROL,
                    UTUN_OPT_IFNAME,
                    name.as_mut_ptr().cast::<libc::c_void>(),
                    &mut len,
                )
            };
            if got == 0 {
                let end = name
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(name.len());
                let kernel_name = String::from_utf8_lossy(&name[..end]).into_owned();
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags >= 0 {
                    let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
                }
                let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                if fd_flags >= 0 {
                    let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) };
                }
                return Ok((fd, kernel_name));
            }
        }
    }
    unsafe { libc::close(fd) };
    Err(SkeinError::unavailable(
        "no free macOS utun unit is available",
    ))
}

fn prefix_to_netmask(prefix: u8) -> String {
    let mask = if prefix == 0 {
        0_u32
    } else {
        u32::MAX << (32 - u32::from(prefix.min(32)))
    };
    Ipv4Addr::from(mask).to_string()
}

async fn run_tool(program: &str, args: &[&str]) -> SkeinResult<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|error| SkeinError::unavailable(format!("run {program}: {error}")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.to_ascii_lowercase().contains("exists") {
        return Err(SkeinError::conflict(format!(
            "{program} {} failed: {stderr}",
            args.join(" ")
        )));
    }
    Err(SkeinError::new(
        ErrorCode::PermissionDenied,
        format!("{program} {} failed: {stderr}", args.join(" ")),
    ))
}

struct MacOsUtun {
    name: String,
    kernel_name: String,
    local_ip: Ipv4Addr,
    cidr: Ipv4Net,
    mtu: u16,
    metric: u32,
    fd: AsyncFd<std::fs::File>,
    closed: AtomicBool,
}

impl MacOsUtun {
    fn cleanup_sync(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = std::process::Command::new("/sbin/route")
            .args([
                "-n",
                "delete",
                "-net",
                &self.cidr.to_string(),
                "-interface",
                &self.kernel_name,
            ])
            .status();
        let _ = std::process::Command::new("/sbin/ifconfig")
            .args([&self.kernel_name, "down"])
            .status();
    }
}

impl Drop for MacOsUtun {
    fn drop(&mut self) {
        self.cleanup_sync();
    }
}

#[async_trait]
impl VirtualInterface for MacOsUtun {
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
        let mut framed = vec![0_u8; buffer.len() + 4];
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Err(SkeinError::unavailable("utun interface is closed"));
            }
            let mut guard = self.fd.readable().await.map_err(|error| {
                SkeinError::unavailable(format!("wait for utun readability: {error}"))
            })?;
            let result = guard.try_io(|inner| {
                let fd = inner.get_ref().as_raw_fd();
                let count = unsafe {
                    libc::read(fd, framed.as_mut_ptr().cast::<libc::c_void>(), framed.len())
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            });
            match result {
                Ok(Ok(len)) if len >= 4 => {
                    let payload = &framed[4..len];
                    let copy_len = payload.len().min(buffer.len());
                    buffer[..copy_len].copy_from_slice(&payload[..copy_len]);
                    return Ok(copy_len);
                }
                Ok(Ok(_)) => {
                    return Err(SkeinError::internal("truncated utun packet header"));
                }
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(Err(error)) => {
                    return Err(SkeinError::unavailable(format!(
                        "read utun packet: {error}"
                    )));
                }
                Err(_would_block) => continue,
            }
        }
    }

    async fn write_packet(&self, packet: &[u8]) -> SkeinResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(SkeinError::unavailable("utun interface is closed"));
        }
        let mut framed = Vec::with_capacity(packet.len() + 4);
        framed.extend_from_slice(&[0, 0, 0, libc::AF_INET as u8]);
        framed.extend_from_slice(packet);
        loop {
            let mut guard = self.fd.writable().await.map_err(|error| {
                SkeinError::unavailable(format!("wait for utun writability: {error}"))
            })?;
            let result = guard.try_io(|inner| {
                let fd = inner.get_ref().as_raw_fd();
                let count = unsafe {
                    libc::write(fd, framed.as_ptr().cast::<libc::c_void>(), framed.len())
                };
                if count < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            });
            match result {
                Ok(Ok(len)) if len == framed.len() => return Ok(()),
                Ok(Ok(len)) => {
                    return Err(SkeinError::internal(format!(
                        "partial utun write: {len}/{} bytes",
                        framed.len()
                    )));
                }
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(Err(error)) => {
                    return Err(SkeinError::unavailable(format!(
                        "write utun packet: {error}"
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
