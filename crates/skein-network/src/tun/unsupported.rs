use std::sync::Arc;

use async_trait::async_trait;
use skein_types::{SkeinError, SkeinResult, network::VirtualInterfaceState};

use super::{VirtualInterface, VirtualInterfaceOptions};

pub async fn create(_options: VirtualInterfaceOptions) -> SkeinResult<Arc<dyn VirtualInterface>> {
    Err(SkeinError::unavailable(
        "virtual network interfaces are not supported on this platform",
    ))
}

pub struct UnsupportedInterface;

#[async_trait]
impl VirtualInterface for UnsupportedInterface {
    fn state(&self) -> VirtualInterfaceState {
        VirtualInterfaceState::default()
    }

    async fn read_packet(&self, _buffer: &mut [u8]) -> SkeinResult<usize> {
        Err(SkeinError::unavailable("virtual interface is unavailable"))
    }

    async fn write_packet(&self, _packet: &[u8]) -> SkeinResult<()> {
        Err(SkeinError::unavailable("virtual interface is unavailable"))
    }

    async fn close(&self) -> SkeinResult<()> {
        Ok(())
    }
}
