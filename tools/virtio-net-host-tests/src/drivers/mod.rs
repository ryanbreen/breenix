//! The kernel's driver directory, as `crate::drivers` names it.
pub mod virtio;

pub mod pci {
    /// The one function on the bus of the fake machine.
    #[derive(Clone)]
    pub struct Device;
    impl Device {
        pub fn claim(&self, _driver: &'static str) {}
    }
    pub fn find_virtio_net_devices() -> Result<Vec<Device>, &'static str> {
        Ok(vec![Device])
    }
}
