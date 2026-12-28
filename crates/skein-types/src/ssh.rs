//! SSH verification, algorithm, and reconnect preferences stored on hosts.

use serde::{Deserialize, Serialize};

pub const DEFAULT_RECONNECT_ENABLED: bool = true;
pub const DEFAULT_RECONNECT_MAX_ATTEMPTS: u32 = 5;
pub const DEFAULT_RECONNECT_INITIAL_DELAY_MS: u32 = 500;
pub const DEFAULT_RECONNECT_MAX_DELAY_MS: u32 = 30_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKeyPolicy {
    /// Require an existing known_hosts entry or explicit pin.
    Strict,
    /// Trust on first use: record unknown keys in Skein's known_hosts store,
    /// while still rejecting any later key change.
    #[default]
    AcceptNew,
    /// Accept unknown keys without recording them. Existing pins and
    /// known_hosts mismatches are still rejected.
    Insecure,
}

impl HostKeyPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::AcceptNew => "accept_new",
            Self::Insecure => "insecure",
        }
    }
}

/// Ordered SSH algorithm preferences. Empty lists keep russh's secure defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshAlgorithmPreferences {
    pub kex: Vec<String>,
    pub ciphers: Vec<String>,
    pub macs: Vec<String>,
    pub host_key_algorithms: Vec<String>,
}

impl SshAlgorithmPreferences {
    pub fn is_empty(&self) -> bool {
        self.kex.is_empty()
            && self.ciphers.is_empty()
            && self.macs.is_empty()
            && self.host_key_algorithms.is_empty()
    }
}
