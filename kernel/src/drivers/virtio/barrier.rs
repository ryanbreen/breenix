//! Barriers for memory a virtio device reads and writes. The device is an
//! observer in the outer-shareable domain.

/// Stores before it reach the device before stores after it.
#[inline(always)]
pub fn write() {
    // SAFETY: a barrier only orders memory accesses.
    unsafe { core::arch::asm!("dmb oshst", options(nostack, preserves_flags)) }
}

/// Loads before it complete before loads after it.
#[inline(always)]
pub fn read() {
    // SAFETY: as in `write`.
    unsafe { core::arch::asm!("dmb oshld", options(nostack, preserves_flags)) }
}

/// Accesses before it complete before those after it start, device-register
/// stores included.
///
/// It goes between a store that the device must see and a look at what the device
/// stored, or one side can miss the other: between a new `avail.idx` and the
/// device's notification suppression (Virtio 1.2, 2.7.13.4.1), and between a request
/// for interrupts and the second look at `used.idx` (2.7.14).
///
/// Without VIRTIO_F_ORDER_PLATFORM, which no driver here accepts, the device
/// counts as one more CPU (section 6), and a full barrier of the inner-shareable
/// domain would do. This one also holds for a device outside that domain.
#[inline(always)]
pub fn full() {
    // SAFETY: as in `write`.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) }
}
