//! Shared virtual-LAN protocol, identity, transport, and virtual-interface
//! primitives used by the node runtime, daemon, agent, and self-hosted server.

pub mod crypto;
pub mod protocol;
pub mod rate_limit;
pub mod transport;
pub mod tun;
pub mod udp_mux;
pub mod vip;
