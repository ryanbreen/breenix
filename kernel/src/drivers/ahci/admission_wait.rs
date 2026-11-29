//! Allocation-free retry shared by the block drivers' write admission paths.

use crate::irq_safe_mutex::IrqState;
use crate::task::{park, thread};

/// Let the current slot or range owner run before the caller retries. The
/// caller has classified itself as sleepable and released its driver locks.
/// False means the thread can no longer publish a wait.
pub(crate) fn pause_write_admission() -> bool {
    if thread::current_wait_must_unwind() {
        return false;
    }
    let irqs = IrqState::save_and_mask();
    let released = park::release_baseline();
    park::retry_pause();
    // The halt enables interrupts. Restore the entry mask (including the
    // x86 syscall's cleared IF) before returning to the driver.
    // SAFETY: the saved IRQ state is restored below.
    unsafe { crate::arch_disable_interrupts() };
    park::retake_baseline(released);
    irqs.restore();
    true
}
