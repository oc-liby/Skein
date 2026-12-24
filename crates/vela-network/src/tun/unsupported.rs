use std::sync::Arc;

use async_trait::async_trait;
use vela_types::{VelaError, VelaResult, network::VirtualInterfaceState};

use super::{VirtualInterface, VirtualInterfaceOptions};

pub async fn create(_options: VirtualInterfaceOptions) -> VelaResult<Arc<dyn VirtualInterface>> {
    Err(VelaError::unavailable(
        "virtual network interfaces are not supported on this platform",
    ))
}

pub struct UnsupportedInterface;

#[async_trait]
impl VirtualInterface for UnsupportedInterface {
    fn state(&self) -> VirtualInterfaceState {
        VirtualInterfaceState::default()
    }

    async fn read_packet(&self, _buffer: &mut [u8]) -> VelaResult<usize> {
        Err(VelaError::unavailable("virtual interface is unavailable"))
    }

    async fn write_packet(&self, _packet: &[u8]) -> VelaResult<()> {
        Err(VelaError::unavailable("virtual interface is unavailable"))
    }

    async fn close(&self) -> VelaResult<()> {
        Ok(())
    }
}
