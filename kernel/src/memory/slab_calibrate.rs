//! The slab hit's unit costs, for the forecast of plan section 24.9 (feature
//! `slab_calibrate`, ARM64). It runs once on the boot CPU before the boot's
//! last line, in a kernel built without `testing`, `boot_tests` or `profile`,
//! whose IRQ-mask openings keep no tally (the lesson of ledger line 786).
//! Each cost is the fastest of eight rounds of `ROUND` calls, so a round an
//! interrupt landed in does not count:
//! - harness: an empty call, the loop's own cost;
//! - mask: one `arch_without_interrupts` opening around an empty closure;
//! - lock: one uncontended acquire and release of the slab layer's `SpinLock`,
//!   the per-CPU magazine lock type;
//! - pair: one `KernelSmall::take` and `give` of a 64-byte object, both hits.
//!
//! The line is `[SLAB_CAL:harness_ps=:mask_ps=:lock_ps=:pair_ps=:round=]`,
//! in picoseconds per call.

use core::alloc::Layout;

use super::kmem::{KernelSmall, Small};
use super::slab_cache::SpinLock;

const ROUND: u64 = 256;

fn now() -> u64 {
    let value: u64;
    // SAFETY: an instruction barrier and a counter read have no side effects.
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack)) };
    value
}

fn fastest(run: &dyn Fn()) -> u64 {
    (0..8)
        .map(|_| {
            let begin = now();
            for _ in 0..ROUND {
                run();
            }
            now().wrapping_sub(begin)
        })
        .min()
        .unwrap_or(0)
}

/// Time the four costs and print them.
pub fn run() {
    static LOCK: SpinLock<u64> = SpinLock::new(0);
    let layout = Layout::from_size_align(64, 8).expect("a 64-byte layout");
    // Warm this CPU's magazine for the class, so the pair's take is a hit.
    if let Ok(object) = KernelSmall.take(layout, true) {
        // SAFETY: the object was just taken with this layout.
        unsafe { KernelSmall.give(object, layout) };
    }
    let harness = fastest(&|| core::hint::black_box(()));
    let mask = fastest(&|| crate::arch_without_interrupts(|| core::hint::black_box(())));
    let lock = fastest(&|| {
        *LOCK.lock() += 1;
    });
    let pair = fastest(&|| {
        if let Ok(object) = KernelSmall.take(layout, true) {
            core::hint::black_box(object);
            // SAFETY: the object was just taken with this layout.
            unsafe { KernelSmall.give(object, layout) };
        }
    });
    let hz = crate::arch_impl::aarch64::timer::frequency_hz().max(1);
    let ps = |ticks: u64| (ticks as u128 * 1_000_000_000_000 / (hz as u128 * ROUND as u128)) as u64;
    crate::serial_println!(
        "[SLAB_CAL:harness_ps={}:mask_ps={}:lock_ps={}:pair_ps={}:round={}]",
        ps(harness),
        ps(mask),
        ps(lock),
        ps(pair),
        ROUND
    );
}
