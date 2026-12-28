//! Virtual IPv4 subnet validation and deterministic address allocation.

use std::collections::HashSet;
use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use skein_types::{SkeinError, SkeinResult};

pub const MIN_PREFIX_LEN: u8 = 16;
pub const MAX_PREFIX_LEN: u8 = 30;

#[derive(Debug, Clone)]
pub struct VirtualIpPool {
    net: Ipv4Net,
}

impl VirtualIpPool {
    pub fn parse(cidr: &str) -> SkeinResult<Self> {
        let net: Ipv4Net = cidr.trim().parse().map_err(|error| {
            SkeinError::validation(format!("invalid virtual CIDR `{cidr}`: {error}"))
        })?;
        if net.prefix_len() < MIN_PREFIX_LEN || net.prefix_len() > MAX_PREFIX_LEN {
            return Err(SkeinError::validation(format!(
                "virtual CIDR prefix must be between /{MIN_PREFIX_LEN} and /{MAX_PREFIX_LEN}"
            )));
        }
        let network = net.network();
        if network.is_loopback()
            || network.is_link_local()
            || network.is_multicast()
            || network.is_unspecified()
        {
            return Err(SkeinError::validation(
                "virtual CIDR must not use loopback, link-local, multicast, or unspecified space",
            ));
        }
        Ok(Self { net })
    }

    pub fn cidr(&self) -> String {
        self.net.to_string()
    }

    pub fn contains(&self, address: Ipv4Addr) -> bool {
        self.net.contains(&address)
            && address != self.net.network()
            && address != self.net.broadcast()
    }

    pub fn validate_assignment(&self, address: Ipv4Addr) -> SkeinResult<()> {
        if !self.contains(address) {
            return Err(SkeinError::validation(format!(
                "virtual IP {address} is not a usable host address in {}",
                self.net
            )));
        }
        Ok(())
    }

    /// Allocates the lowest free usable host address, preserving `preferred`
    /// when it is valid and unused.
    pub fn allocate(
        &self,
        used: &HashSet<Ipv4Addr>,
        preferred: Option<Ipv4Addr>,
    ) -> SkeinResult<Ipv4Addr> {
        if let Some(preferred) = preferred {
            self.validate_assignment(preferred)?;
            if !used.contains(&preferred) {
                return Ok(preferred);
            }
        }
        let start = u32::from(self.net.network()).saturating_add(1);
        let end = u32::from(self.net.broadcast());
        for raw in start..end {
            let candidate = Ipv4Addr::from(raw);
            if !used.contains(&candidate) {
                return Ok(candidate);
            }
        }
        Err(SkeinError::conflict(format!(
            "virtual subnet {} has no free host addresses",
            self.net
        )))
    }

    pub fn host_count(&self) -> u32 {
        let network = u32::from(self.net.network());
        let broadcast = u32::from(self.net.broadcast());
        broadcast.saturating_sub(network).saturating_sub(1)
    }

    pub fn prefix_len(&self) -> u8 {
        self.net.prefix_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_lowest_free_and_preserves_preferred() {
        let pool = VirtualIpPool::parse("10.88.0.0/29").unwrap();
        let mut used = HashSet::new();
        let first = pool.allocate(&used, None).unwrap();
        assert_eq!(first, Ipv4Addr::new(10, 88, 0, 1));
        used.insert(first);
        let second = pool.allocate(&used, None).unwrap();
        assert_eq!(second, Ipv4Addr::new(10, 88, 0, 2));
        assert_eq!(
            pool.allocate(&used, Some(Ipv4Addr::new(10, 88, 0, 6)))
                .unwrap(),
            Ipv4Addr::new(10, 88, 0, 6)
        );
        assert!(
            pool.allocate(&used, Some(Ipv4Addr::new(10, 88, 0, 7)))
                .is_err()
        );
        assert!(
            pool.allocate(&used, Some(Ipv4Addr::new(10, 88, 0, 0)))
                .is_err()
        );
        assert!(
            pool.allocate(&used, Some(Ipv4Addr::new(192, 168, 1, 5)))
                .is_err()
        );
    }

    #[test]
    fn rejects_default_and_tiny_subnets() {
        assert!(VirtualIpPool::parse("0.0.0.0/0").is_err());
        assert!(VirtualIpPool::parse("10.0.0.0/8").is_err());
        assert!(VirtualIpPool::parse("10.0.0.0/31").is_err());
        assert!(VirtualIpPool::parse("127.0.0.0/24").is_err());
        assert!(VirtualIpPool::parse("169.254.0.0/24").is_err());
    }
}
