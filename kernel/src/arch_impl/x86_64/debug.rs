//! The processor's debug registers DR0 to DR3, DR6, and DR7, for a thread whose
//! tracer watches addresses (`ptrace::watch`, `docs/users/ptrace.md`).
//!
//! Each CPU has them for whatever runs on it. They are written where a CPU's
//! current thread changes (`load_incoming`), when the thread that comes or the
//! one that leaves has some, and where a thread that is already there is about
//! to go back to Ring 3 (`syscall::ptrace::report`).
//!
//! Every address in them is the user's. A load or a store that the kernel makes
//! there for the program traps in the kernel, and so does one that the program
//! makes with a load of SS just before SYSCALL or INT, which holds the trap back
//! until the kernel's first instruction: on the user's stack, and with the user's
//! GS. So #DB has a stack of its own (`gdt::DEBUG_IST_INDEX`), and from Ring 0 its
//! handler does no more than reset DR6 (`interrupts::debug_handler`).
//!
//! Source: Intel SDM vol. 3, chapter 19 (the registers), and 6.8.3 (SS); and the
//! runs on Linux of `userspace/programs/src/debug_cases.rs`.

use crate::process::ptrace::watch::QUIET;
use crate::signal::ThreadSignals;
use crate::task::scheduler::MAX_CPUS;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// RFLAGS.RF: the next instruction runs, though the thread is to stop at it.
pub const RESUME: u64 = 1 << 16;

/// DR7 with nothing on: bit 10 is always 1.
const OFF: u64 = 1 << 10;

/// Whether DR7 has anything on. Each CPU uses its own, with interrupts masked.
static LOADED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// Each CPU, once, before it runs a program: firmware may have left something.
pub fn init_cpu(cpu: usize) {
    write_control(OFF);
    take_status();
    LOADED[cpu].store(false, Relaxed);
}

/// The thread that CPU `cpu`, this one, is about to run, as its current thread
/// changes to it. Interrupts are masked.
#[inline(always)]
pub fn load_incoming(cpu: usize, thread: &ThreadSignals) {
    if LOADED[cpu].load(Relaxed) | thread.debug.any() {
        load_on(cpu, thread);
    }
}

/// Load what `thread`, which runs here, is watched for. If it is moved
/// meanwhile, its next CPU has loaded the same.
pub fn load(thread: &ThreadSignals) {
    crate::arch_without_interrupts(|| load_on(crate::per_cpu::cpu_id(), thread));
}

#[cold]
#[inline(never)]
fn load_on(cpu: usize, thread: &ThreadSignals) {
    let watch = thread.debug.slots();
    if watch.is_none() && !LOADED[cpu].load(Relaxed) {
        return;
    }
    // Off first, so that no address is on with another's length.
    write_control(OFF);
    if let Some(watch) = watch {
        let (places, control) = watch.armed();
        // SAFETY: linear addresses of the user's (`Watch::set`), off until the
        // control is written.
        unsafe {
            asm!("mov dr0, {}", "mov dr1, {}", "mov dr2, {}", "mov dr3, {}",
                in(reg) places[0], in(reg) places[1], in(reg) places[2], in(reg) places[3],
                options(nomem, nostack, preserves_flags));
        }
        write_control(OFF | control);
    }
    LOADED[cpu].store(watch.is_some(), Relaxed);
}

/// Why the processor trapped (DR6), which it adds to and never takes back. This
/// touches neither GS nor memory.
#[inline(always)]
pub fn take_status() -> u64 {
    let status: u64;
    // SAFETY: reads and resets a status register.
    unsafe {
        asm!("mov {}, dr6", out(reg) status, options(nomem, nostack, preserves_flags));
        asm!("mov dr6, {}", in(reg) QUIET, options(nomem, nostack, preserves_flags));
    }
    status
}

fn write_control(control: u64) {
    // SAFETY: nothing is on but what `Watch::armed` gives, which is for user
    // addresses, and not for the debug registers themselves (DR7.GD).
    unsafe { asm!("mov dr7, {}", in(reg) control, options(nomem, nostack, preserves_flags)) };
}
