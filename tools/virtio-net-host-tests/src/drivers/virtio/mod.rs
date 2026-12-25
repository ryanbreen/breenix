//! The kernel's virtio-net MMIO driver files, mounted unchanged.
#[path = "../../../../../kernel/src/drivers/virtio/mmio.rs"]
pub mod mmio;
#[path = "../../../../../kernel/src/drivers/virtio/barrier.rs"]
mod barrier;
#[path = "../../../../../kernel/src/drivers/virtio/net_mmio.rs"]
pub mod net_mmio;
#[path = "../../../../../kernel/src/drivers/virtio/net_tx_queue.rs"]
pub mod net_tx_queue;
