//! Typed, prefixed resource identifiers.
//!
//! IDs use UUIDv7 encoded as 32 lowercase hex characters with a resource
//! prefix, for example `host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70`. Prefixing
//! prevents accidental cross-resource misuse in CLI arguments and IPC payloads.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} identifier: {value}")]
pub struct IdParseError {
    pub kind: &'static str,
    pub value: String,
}

macro_rules! prefixed_id {
    ($name:ident, $prefix:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;

            /// Generates a new time-sortable UUIDv7-backed identifier.
            pub fn new() -> Self {
                let raw = Uuid::now_v7().simple().to_string();
                Self(format!("{}_{}", $prefix, raw))
            }

            /// Parses and canonicalizes an identifier in `prefix_<32 hex>` form.
            pub fn parse(value: &str) -> Result<Self, IdParseError> {
                let Some(rest) = value.strip_prefix(concat!($prefix, "_")) else {
                    return Err(IdParseError {
                        kind: stringify!($name),
                        value: value.to_owned(),
                    });
                };
                if rest.len() != 32 || !rest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(IdParseError {
                        kind: stringify!($name),
                        value: value.to_owned(),
                    });
                }
                Ok(Self(format!("{}_{}", $prefix, rest.to_ascii_lowercase())))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = IdParseError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::parse(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdParseError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::parse(&value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::parse(&raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

prefixed_id!(
    HostId,
    "host",
    "Stable identifier for an SSH host configuration."
);
prefixed_id!(GroupId, "grp", "Stable identifier for a host group.");
prefixed_id!(
    OperationId,
    "op",
    "Stable identifier for an asynchronous operation."
);
prefixed_id!(
    RequestId,
    "req",
    "Client-generated request correlation identifier."
);
prefixed_id!(EventId, "evt", "Stable identifier for an emitted event.");
prefixed_id!(
    SessionId,
    "ses",
    "Stable identifier for an authenticated local IPC session."
);
prefixed_id!(
    SubscriptionId,
    "sub",
    "Identifier for an active event subscription on one IPC connection."
);
prefixed_id!(AuditId, "aud", "Stable identifier for an audit record.");
prefixed_id!(
    CredentialRef,
    "cred",
    "Opaque reference to a secret held outside the configuration database."
);
prefixed_id!(NetworkId, "net", "Identifier for a virtual-LAN network.");
prefixed_id!(NodeId, "node", "Identifier for a Skein node/agent.");
prefixed_id!(
    NetworkGroupId,
    "ngrp",
    "Stable identifier for a network-scoped mesh group."
);
prefixed_id!(
    NetworkServerId,
    "nsrv",
    "Stable identifier for a saved coordination server configuration."
);
prefixed_id!(
    VirtualIpId,
    "vip",
    "Identifier for an allocated virtual IP."
);
prefixed_id!(
    ForwardId,
    "fwd",
    "Identifier for a service-level P2P forward."
);
prefixed_id!(
    ServiceId,
    "svc",
    "Identifier for a forwarded service definition."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_prefixed_and_sortable() {
        let first = HostId::new();
        let second = HostId::new();
        assert!(first.as_str().starts_with("host_"));
        assert_eq!(first.as_str().len(), 5 + 32);
        assert!(first < second, "UUIDv7 identifiers should be time-sortable");
    }

    #[test]
    fn wrong_prefix_is_rejected() {
        let host_id = HostId::new();
        assert!(GroupId::parse(host_id.as_str()).is_err());
        assert!(HostId::parse("host_not-a-uuid").is_err());
    }

    #[test]
    fn json_round_trip_is_strict() {
        let ref_id = CredentialRef::parse("cred_0193C5E0D4B27F3A8B1C5E9F6A2D4B70").unwrap();
        let encoded = serde_json::to_string(&ref_id).unwrap();
        assert_eq!(
            encoded, "\"cred_0193c5e0d4b27f3a8b1c5e9f6a2d4b70\"",
            "parsing must canonicalize hex to lowercase"
        );
        let decoded: CredentialRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, ref_id);
        assert!(serde_json::from_str::<CredentialRef>("\"password\"").is_err());
    }
}
