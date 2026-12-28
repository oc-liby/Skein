//! Platform-specific local IPC transports with one shared async surface.

use skein_types::SkeinResult;
#[cfg(unix)]
use skein_types::{ErrorCode, SkeinError};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{LocalListener, LocalStream, prepare_endpoint};
#[cfg(windows)]
pub use windows::{LocalListener, LocalStream, prepare_endpoint};

/// Kernel-reported identity of the local IPC peer where the platform exposes
/// it. Unix checks the peer UID; Windows relies on the per-user named pipe and
/// the mutual HMAC token handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    pub description: String,
}

pub fn current_effective_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        Some(unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub fn ensure_peer_allowed(peer: &PeerIdentity) -> SkeinResult<()> {
    #[cfg(unix)]
    {
        let daemon_uid = current_effective_uid().ok_or_else(|| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "cannot determine daemon effective UID",
            )
        })?;
        let peer_uid = peer.uid.ok_or_else(|| {
            SkeinError::new(
                ErrorCode::AuthFailed,
                "IPC peer credentials are unavailable; refusing connection",
            )
        })?;
        if peer_uid != daemon_uid {
            return Err(SkeinError::new(
                ErrorCode::AuthFailed,
                format!("IPC peer uid {peer_uid} does not match daemon uid {daemon_uid}"),
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = peer;
    }
    Ok(())
}
