//! Local IPC transport, framing, authentication, and client for Skein.
//!
//! The default channel is a Unix domain socket or Windows named pipe. A
//! loopback-only `tcp://127.0.0.1:<port>` transport is available for a Windows
//! GUI connecting to a Linux daemon inside WSL; it never binds a non-loopback
//! interface. Peers authenticate with a per-data-directory 256-bit token using
//! a mutual HMAC-SHA256 challenge/response before any RPC frame flows.

pub mod client;
pub mod frame;
pub mod handshake;
pub mod paths;
pub mod transport;

#[cfg(windows)]
mod windows_security;

pub use client::{DEFAULT_REQUEST_TIMEOUT, IpcClient};
pub use frame::{FRAME_HEADER_LEN, FRAME_MAGIC, Frame, FrameKind, read_frame, write_frame};
pub use handshake::{
    AUTH_SCHEME, ClientHandshake, InstanceInfo, ServerHandshake, client_handshake,
    negotiate_version, server_handshake,
};
pub use paths::{
    AppPaths, Endpoint, default_data_dir, load_or_create_token, read_token,
    remove_runtime_endpoint, runtime_endpoint_path, write_runtime_endpoint,
};
pub use transport::{
    LocalListener, LocalStream, PeerIdentity, current_effective_uid, ensure_peer_allowed,
    prepare_endpoint,
};
