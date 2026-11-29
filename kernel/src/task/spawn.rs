//! Thread spawning functionality
//!
//! This module provides the ability to create new kernel threads.
//!
//! This module supports both x86_64 and AArch64 architectures with
//! appropriate cfg guards for architecture-specific functionality.

use super::thread::Thread;
use alloc::boxed::Box;

// On x86_64, ThreadPrivilege is the same for both thread and stack modules
#[cfg(target_arch = "x86_64")]
use super::thread::ThreadPrivilege;

// On ARM64, there are two ThreadPrivilege types:
// - task::thread::ThreadPrivilege for Thread::new(), CpuContext::new()
// - memory::arch_stub::ThreadPrivilege for memory::stack functions
// We import the thread one as the main type and use the stack one explicitly
#[cfg(target_arch = "aarch64")]
use super::thread::ThreadPrivilege;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::ThreadPrivilege as StackThreadPrivilege;

// Architecture-specific imports for VirtAddr
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::VirtAddr;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Default stack size for threads (64 KB)
#[allow(dead_code)]
const DEFAULT_STACK_SIZE: usize = 64 * 1024;

/// Convert thread::ThreadPrivilege to stack's ThreadPrivilege (ARM64 only)
/// This is needed because memory::stack uses arch_stub::ThreadPrivilege on ARM64
#[cfg(target_arch = "aarch64")]
fn to_stack_privilege(privilege: ThreadPrivilege) -> StackThreadPrivilege {
    match privilege {
        ThreadPrivilege::Kernel => StackThreadPrivilege::Kernel,
        ThreadPrivilege::User => StackThreadPrivilege::User,
    }
}

/// Spawn a new kernel thread
#[allow(dead_code)]
pub fn spawn_thread(name: &str, entry_point: fn()) -> Result<u64, &'static str> {
    spawn_thread_with_privilege(name, entry_point, ThreadPrivilege::Kernel)
}

/// Spawn a new thread with specified privilege
#[allow(dead_code)]
pub fn spawn_thread_with_privilege(
    name: &str,
    entry_point: fn(),
    privilege: ThreadPrivilege,
) -> Result<u64, &'static str> {
    // Allocate a stack for the thread with appropriate privilege
    // On ARM64, we need to convert the ThreadPrivilege type for the stack module
    #[cfg(target_arch = "x86_64")]
    let stack = crate::memory::stack::allocate_stack_with_privilege(DEFAULT_STACK_SIZE, privilege)?;
    #[cfg(target_arch = "aarch64")]
    let stack = crate::memory::stack::allocate_stack_with_privilege(
        DEFAULT_STACK_SIZE,
        to_stack_privilege(privilege),
    )?;

    // Allocate TLS for the thread (x86_64 only for now)
    #[cfg(target_arch = "x86_64")]
    let tls_block = {
        let thread_id =
            crate::tls::allocate_thread_tls().map_err(|_| "Failed to allocate thread TLS")?;
        crate::tls::get_thread_tls_block(thread_id).ok_or("Failed to get TLS block")?
    };

    // ARM64: TLS not yet implemented, use placeholder
    #[cfg(target_arch = "aarch64")]
    let tls_block = VirtAddr::new(0);

    // Everything the thread and its admission need is allocated before it
    // is published (E1-13), so a refusal returns with nothing published.
    let admission = super::scheduler::reserve_admission(privilege)
        .map_err(|_| "no room to admit the thread")?;
    let name_copy = super::fallible::try_string(name).map_err(|_| "out of memory")?;
    let thread = Thread::new(
        name_copy,
        entry_point,
        stack.top(),
        stack.bottom(),
        tls_block,
        privilege,
    )?;

    let tid = thread.id();

    // The thread runs on this stack, and a spawned thread has no owner that
    // returns its stack when it ends: it is kept rather than freed under the
    // thread.
    core::mem::forget(stack);

    // Add to scheduler
    super::scheduler::spawn_admitted(thread, admission);

    log::info!("Spawned thread '{}' with ID {}", name, tid);

    Ok(tid)
}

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
