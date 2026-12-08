//! The kernel's BreenFS checksum loops offer the scheduler a preemption point
//! (`kernel/src/fs/breenfs/preempt.rs`). Firmware boot services run one
//! thread, so the point is empty here.

pub(super) fn preemption_point() {}
