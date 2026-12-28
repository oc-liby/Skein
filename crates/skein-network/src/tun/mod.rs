//! Virtual network interface abstraction and platform implementations.
//!
//! Linux uses a real `/dev/net/tun` device with a host route scoped strictly
//! to the virtual CIDR. Windows uses Wintun via dynamic loading, and macOS
//! uses utun. No implementation ever installs a default route.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::Ipv4Net;
use skein_types::{SkeinError, SkeinResult, network::VirtualInterfaceState};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod unsupported;
#[cfg(target_os = "windows")]
mod windows;

pub const DEFAULT_INTERFACE_NAME: &str = "skein0";
pub const DEFAULT_MTU: u16 = 1380;
pub const DEFAULT_INTERFACE_METRIC: u32 = 5300;
pub const MAX_INTERFACE_NAME_LEN: usize = 15;
/// Marker written immediately before the embedded `wintun.dll` bytes. The
/// daemon checks the exported Agent binary for this marker before allowing a
/// Windows single-file export.
pub const WINTUN_EMBEDDED_MARKER: &[u8] = b"SKEIN-WINTUN-EMBEDDED-V1\n";

pub fn binary_contains_embedded_wintun(bytes: &[u8]) -> bool {
    let marker_len = WINTUN_EMBEDDED_MARKER.len();
    bytes.windows(marker_len + 2).any(|window| {
        window.starts_with(WINTUN_EMBEDDED_MARKER) && &window[marker_len..marker_len + 2] == b"MZ"
    })
}

#[derive(Debug, Clone)]
pub struct VirtualInterfaceOptions {
    pub interface_name: String,
    pub local_virtual_ip: Ipv4Addr,
    pub cidr: Ipv4Net,
    pub mtu: u16,
    pub metric: u32,
    /// Per-node data directory used for runtime-extracted platform assets
    /// (currently the embedded Wintun DLL on Windows).
    pub runtime_dir: PathBuf,
}

impl VirtualInterfaceOptions {
    pub fn validate(&self) -> SkeinResult<()> {
        let name = self.interface_name.trim();
        if name.is_empty()
            || name.len() > MAX_INTERFACE_NAME_LEN
            || name
                .bytes()
                .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        {
            return Err(SkeinError::validation(format!(
                "interface_name must be 1-{MAX_INTERFACE_NAME_LEN} ASCII alphanumeric, '-' or '_' characters"
            )));
        }
        if self.mtu < 576 || self.mtu > 9000 {
            return Err(SkeinError::validation(
                "virtual interface MTU must be between 576 and 9000",
            ));
        }
        if self.metric == 0 {
            return Err(SkeinError::validation(
                "virtual interface route metric must be greater than zero",
            ));
        }
        if !self.cidr.contains(&self.local_virtual_ip)
            || self.local_virtual_ip == self.cidr.network()
            || self.local_virtual_ip == self.cidr.broadcast()
        {
            return Err(SkeinError::validation(format!(
                "local virtual IP {} is not a usable host in {}",
                self.local_virtual_ip, self.cidr
            )));
        }
        Ok(())
    }
}

#[async_trait]
pub trait VirtualInterface: Send + Sync {
    fn state(&self) -> VirtualInterfaceState;
    async fn read_packet(&self, buffer: &mut [u8]) -> SkeinResult<usize>;
    async fn write_packet(&self, packet: &[u8]) -> SkeinResult<()>;
    async fn close(&self) -> SkeinResult<()>;
}

pub async fn create(options: VirtualInterfaceOptions) -> SkeinResult<Arc<dyn VirtualInterface>> {
    options.validate()?;
    #[cfg(target_os = "linux")]
    {
        linux::create(options).await
    }
    #[cfg(target_os = "windows")]
    {
        windows::create(options).await
    }
    #[cfg(target_os = "macos")]
    {
        macos::create(options).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        unsupported::create(options).await
    }
}

/// True when the current process can bind a TUN device without privilege
/// escalation. Used for diagnostics and honest capability reporting.
pub fn tun_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::tun_available()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_embedded_wintun_marker_blob() {
        let mut blob = WINTUN_EMBEDDED_MARKER.to_vec();
        blob.extend_from_slice(b"MZ");
        blob.extend_from_slice(&[0_u8; 128]);
        assert!(binary_contains_embedded_wintun(&blob));
        assert!(!binary_contains_embedded_wintun(b"plain-agent-binary"));
        let mut wrong = WINTUN_EMBEDDED_MARKER.to_vec();
        wrong.extend_from_slice(b"XX");
        assert!(!binary_contains_embedded_wintun(&wrong));
    }
}
