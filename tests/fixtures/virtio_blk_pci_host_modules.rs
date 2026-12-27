pub(crate) use crate::{blk_queue, blk_wait, scsi_command};
pub mod blk_config {}
pub mod queue {
    pub use crate::queue_layout::*;
    pub struct Virtqueue;
}
pub mod status {
    pub const DRIVER_OK: u8 = 4;
    pub const DEVICE_NEEDS_RESET: u8 = 64;
}
pub struct VirtioDevice;
impl VirtioDevice {
    pub fn read_status(&self) -> u8 {
        unreachable!()
    }
    pub fn notify_queue(&self, _: u16) {
        unreachable!()
    }
    pub fn read_isr(&self) -> u8 {
        unreachable!()
    }
}
pub mod pci_transport {
    pub struct VirtioPciDevice;
    impl VirtioPciDevice {
        pub fn read_status(&self) -> u8 {
            if crate::ABORT.load(crate::Ordering::SeqCst) {
                0
            } else {
                super::status::DRIVER_OK
            }
        }
        pub fn notify_queue_fast(&self, _: u32) {
            super::block::host_cases::device_take();
        }
        pub fn read_interrupt_status(&self) -> u32 {
            1
        }
    }
}
#[path = "../../kernel/src/drivers/virtio/pci_x86.rs"]
pub mod pci_x86;
#[path = "../../kernel/src/drivers/virtio/block.rs"]
pub mod block;
