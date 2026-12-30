//! Host checks for the virtio-blk request queue (E4.1), compiled from the
//! kernel's own file: several chains in flight over fragmented frames, returned
//! out of order across index wrap, with exact data, descriptor credits and
//! per-head status; a stopped queue that keeps an abandoned chain's memory and
//! completes no chain a stale used entry names; and the same-range ordering.
//! Virtio-scsi's commands and answers are checked here too.
#![cfg(test)]
extern crate alloc;

#[path = "../../../kernel/src/drivers/virtio/blk_queue.rs"]
mod blk_queue;
#[allow(dead_code)] // The commands that find the disks.
#[path = "../../../kernel/src/drivers/virtio/scsi_command.rs"]
mod scsi_command;

#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;

mod sync {
    pub use crate::line;
    pub use spin::Mutex as IrqSpinLock;
}

mod device;
mod queue_checks;
mod scsi_checks;
