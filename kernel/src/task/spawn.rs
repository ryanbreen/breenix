//! An idle thread for the scheduler, on both architectures. Kernel threads are
//! made by `kthread_run`.

use super::thread::{Thread, ThreadPrivilege};
use alloc::boxed::Box;

// Architecture-specific imports for VirtAddr
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::VirtAddr;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Create the idle thread
/// The idle thread runs when no other threads are ready
#[allow(dead_code)]
pub fn create_idle_thread() -> Box<Thread> {
    // Idle thread uses the current stack and TLS (kernel main thread)
    // It doesn't need its own stack since it's already running

    // Get TLS base (x86_64 only for now)
    #[cfg(target_arch = "x86_64")]
    let tls_base = crate::tls::current_tls_base();

    // ARM64: TLS not yet implemented
    #[cfg(target_arch = "aarch64")]
    let tls_base = 0u64;

    // The boot thread becomes the idle thread before PID 1 runs: a refusal
    // stops the boot (plan 7.4).
    let thread = Thread::new(
        super::fallible::try_string("idle").expect("boot: idle thread name"),
        idle_thread_fn,
        VirtAddr::new(0), // Will be set to current RSP/SP
        VirtAddr::new(0), // Will be set appropriately
        VirtAddr::new(tls_base),
        ThreadPrivilege::Kernel,
    )
    .expect("boot: idle thread");
    let mut thread = Box::try_new(thread).expect("boot: idle thread box");

    // Mark idle thread as already running. The id stays the one `Thread::new`
    // allocated: 0 is the no-thread sentinel and is never a live thread id.
    thread.state = super::thread::ThreadState::Running;

    thread
}

/// Idle thread function - runs when nothing else is ready
#[allow(dead_code)]
fn idle_thread_fn() {
    loop {
        // #772: this loop parks on a raw `enable_and_hlt`/`wfi` rather than on
        // `crate::arch_halt_with_interrupts`, so the park count the revisit
        // oracle reads is bumped here by hand -- once, covering both arches.
        // This is the idle thread, so what it bumps is the idle thread's own
        // count; the split that consumes it compares a thread's count against
        // a stamp taken from that same thread, so an idle park cannot perturb
        // another thread's reading. `crate::arch_halt` says the same at more
        // length.
        crate::per_cpu::note_wait_loop_park();

        // Enable interrupts and halt until next interrupt
        // Architecture-specific implementation
        #[cfg(target_arch = "x86_64")]
        {
            x86_64::instructions::interrupts::enable_and_hlt();
        }

        #[cfg(target_arch = "aarch64")]
        {
            // ARM64: enable interrupts and wait for interrupt (WFI)
            // SAFETY: This is the idle thread - we want to halt until an interrupt
            unsafe {
                // Clear DAIF.I to enable IRQs, then wait for interrupt
                crate::arch_impl::aarch64::irq_mask_account::closing();
                core::arch::asm!(
                    "msr daifclr, #3", // Clear IRQ+FIQ mask (enable interrupts)
                    "wfi",             // Wait For Interrupt
                    options(nomem, nostack)
                );
            }
        }

        // Check if there are any ready threads
        if let Some(has_work) = super::scheduler::with_scheduler(|s| s.has_runnable_threads()) {
            if has_work {
                // Yield to let scheduler pick a ready thread
                super::scheduler::yield_current();
            }
        }
    }
}

/// Initialize the threading subsystem
#[allow(dead_code)]
pub fn init() {
    // Create and set up the idle thread
    let idle_thread = create_idle_thread();

    // Initialize the scheduler with the idle thread
    super::scheduler::init(idle_thread);

    log::info!("Threading subsystem initialized");
}
