//! Kernel-to-userspace clock ABI, versioned by its auxiliary vector tag.

use core::sync::atomic::{AtomicI64, AtomicU64};

/// Calibration is immutable after publication. The sequence protects the
/// realtime fields. A frequency of 0 selects the syscall.
#[repr(C)]
pub(crate) struct ClockPage {
    pub(crate) frequency: u64,
    pub(crate) monotonic_base_ticks: u64,
    pub(crate) sequence: AtomicU64,
    pub(crate) realtime_seconds: AtomicI64,
    pub(crate) realtime_nanos: AtomicU64,
    pub(crate) slew_start: AtomicU64,
    pub(crate) slew_delta: AtomicI64,
    pub(crate) rate: AtomicI64,
}
