//! The kernel's virtio-net driver files, mounted unchanged. `pci_x86` stands in
//! for the PCI transport of the x86-64 one.
#[path = "../../../../../kernel/src/drivers/virtio/mmio.rs"]
pub mod mmio;
#[path = "../../../../../kernel/src/drivers/virtio/barrier.rs"]
mod barrier;
#[path = "../../../../../kernel/src/drivers/virtio/net_mmio.rs"]
pub mod net_mmio;
#[path = "../../../../../kernel/src/drivers/virtio/net_tx_queue.rs"]
pub mod net_tx_queue;
#[path = "../../../../../kernel/src/drivers/virtio/net_offload.rs"]
pub mod net_offload;
#[path = "../../../../../kernel/src/drivers/virtio/net_legacy.rs"]
pub mod net_legacy;
#[allow(dead_code, unused_imports)]
#[path = "../../../../../kernel/src/drivers/virtio/queue.rs"]
mod queue;
#[allow(dead_code)]
#[path = "../../../../../kernel/src/drivers/virtio/blk_queue.rs"]
mod blk_queue;
pub mod pci_x86;
