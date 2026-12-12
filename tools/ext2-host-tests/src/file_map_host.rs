//! The parent `kernel/src/memory/file_map_disk.rs` expects: a `MapState` whose
//! `state` holds the mapping's disk-write sequence and durable epoch. The
//! methods themselves are the kernel's, built from that file.
use alloc::sync::Arc;
use core::sync::atomic::AtomicU64;
pub(crate) use core::sync::atomic::Ordering;

#[path = "../../../kernel/src/memory/file_map_disk.rs"]
mod file_map_disk;

pub struct DiskState {
    disk_write_seq: AtomicU64,
    disk_epoch: AtomicU64,
}

pub struct MapState {
    state: DiskState,
}

impl MapState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { state: DiskState { disk_write_seq: AtomicU64::new(0), disk_epoch: AtomicU64::new(0) } })
    }

    /// The mapping's page-state retirement after a barrier; the transfer
    /// checks hold no cached pages.
    pub fn complete_writeback(&self, _first: u64, _last: u64) {}
}
