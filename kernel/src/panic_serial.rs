//! Terminal ownership of the UART. Normal writers enter only for a hardware
//! store (or one FIFO burst), with interrupts masked. Never cover a UART
//! poll, formatting, queue operation or lock acquisition with an admission.
use core::sync::atomic::{AtomicU64, Ordering};

const CLOSED: u64 = 1 << 63;
static WRITERS: AtomicU64 = AtomicU64::new(0);
static OWNER: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
fn tag() -> u64 {
    use crate::arch_impl::x86_64::apic;
    // Before LAPIC setup only the boot processor can write.
    if apic::active() {
        apic::id() as u64 + 1
    } else {
        1
    }
}

#[cfg(target_arch = "aarch64")]
fn tag() -> u64 {
    let mpidr: u64;
    unsafe {
        core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags));
    }
    mpidr | (1 << 63)
}

/// Called with local interrupts masked. Only the owner returns to emit
/// the panic record and handle reset.
pub fn claim_or_park() {
    if !claim() {
        loop {
            #[cfg(target_arch = "x86_64")]
            x86_64::instructions::hlt();
            #[cfg(target_arch = "aarch64")]
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack));
            }
        }
    }
}

/// The first panic closes admission for good. Only already admitted port
/// stores can delay publication, even if a peer stranded a serial lock.
fn claim() -> bool {
    if WRITERS.fetch_or(CLOSED, Ordering::AcqRel) & CLOSED != 0 {
        return false;
    }
    while WRITERS.load(Ordering::Acquire) != CLOSED {
        core::hint::spin_loop();
    }
    OWNER.store(tag(), Ordering::Release);
    true
}

pub(crate) fn closed() -> bool {
    WRITERS.load(Ordering::Acquire) & CLOSED != 0
}

pub(crate) fn owns() -> bool {
    OWNER.load(Ordering::Acquire) == tag()
}

#[inline]
pub(crate) fn write(store: impl FnOnce()) {
    if WRITERS
        .fetch_update(Ordering::Acquire, Ordering::Relaxed, |n| {
            (n & CLOSED == 0).then_some(n + 1)
        })
        .is_ok()
    {
        store();
        WRITERS.fetch_sub(1, Ordering::Release);
    } else if owns() {
        store();
    }
}
