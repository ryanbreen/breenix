//! The processor's debug registers, for a thread that a debugger steps or
//! watches (`docs/users/ptrace.md`).
//!
//! Each CPU has them for whatever runs on it, so they are loaded where a CPU's
//! current thread changes (`load_incoming`), and where a thread that is already
//! there is about to go back to EL0 (`syscall::ptrace::report`). A thread
//! without a debugger loads nothing, and takes nothing back that the thread
//! before it left: a trap that is not its own takes that back (`stray`), before
//! an instruction of its own has run. Nothing is armed for EL1 (MDSCR_EL1.KDE).
//!
//! Source: Arm's descriptions of the registers that this names (DDI 0601), and
//! runs in a guest of the cases in `userspace/programs/src/debug_cases.rs`.

use crate::process::ptrace::slots::{Kind, ROOM};
use crate::signal::ThreadSignals;
use core::arch::asm;

/// SPSR_EL1.SS: the thread runs one instruction, and then traps, while
/// MDSCR_EL1.SS is set.
pub const SPSR_STEP: u64 = 1 << 21;

const MDSCR_STEP: u64 = 1;
/// MDSCR_EL1.MDE: breakpoints and watchpoints trap.
const MDSCR_SLOTS: u64 = 1 << 15;

/// How many breakpoints, or watchpoints, a CPU has, and its debug
/// architecture's version, as ID_AA64DFR0_EL1 gives them.
pub fn slots_of(kind: Kind) -> usize {
    let shift = match kind {
        Kind::Break => 12,
        Kind::Watch => 20,
    };
    ((features() >> shift & 0xf) as usize + 1).min(ROOM)
}

pub fn version() -> u32 {
    features() as u32 & 0xf
}

fn features() -> u64 {
    let features: u64;
    // SAFETY: reads an identification register.
    unsafe { asm!("mrs {}, id_aa64dfr0_el1", out(reg) features, options(nomem, nostack, preserves_flags)) };
    features
}

/// Each CPU, once, before it runs a program: its debug registers have no reset
/// value, and the OS lock holds their traps back until it is cleared.
pub fn init_cpu() {
    set_control(0);
    for kind in [Kind::Break, Kind::Watch] {
        (0..slots_of(kind)).for_each(|slot| write_slot(kind, slot, [0; 2]));
    }
    // SAFETY: clears the OS lock; nothing is armed.
    unsafe { asm!("msr osdlr_el1, xzr", "msr oslar_el1, xzr", "isb", options(nomem, nostack, preserves_flags)) };
}

/// The thread that this CPU is about to run, as its current-thread pointer
/// changes to it.
#[inline(always)]
pub fn load_incoming(thread: &ThreadSignals) {
    if thread.debug.any() {
        load(thread);
    }
}

/// Load what `thread`'s debugger asked for into this CPU, on which it runs. If
/// it is moved meanwhile, its next CPU has loaded the same.
#[cold]
#[inline(never)]
pub fn load(thread: &ThreadSignals) {
    let slots = thread.debug.slots();
    if let Some(slots) = slots {
        for kind in [Kind::Break, Kind::Watch] {
            (0..slots_of(kind)).for_each(|slot| write_slot(kind, slot, slots.get(kind, slot)));
        }
    }
    let step = if thread.debug.stepped() { MDSCR_STEP } else { 0 };
    set_control(step | if slots.is_some() { MDSCR_SLOTS } else { 0 });
}

/// A trap that the running thread's debugger did not ask for: what another
/// thread left on this CPU, or this one before its tracer let it go.
pub fn stray(thread: Option<&ThreadSignals>) {
    match thread {
        Some(thread) => load(thread),
        None => set_control(0),
    }
}

fn set_control(value: u64) {
    // SAFETY: debug exceptions at EL0 alone; the caller returns there by an
    // ERET, which synchronizes.
    unsafe { asm!("msr mdscr_el1, {}", "isb", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

macro_rules! slot_registers {
    ($kind:expr, $slot:expr, $address:expr, $control:expr, $($n:literal)*) => {
        // SAFETY: a slot that the CPU has (`slots_of`), whose control matches
        // EL0 alone (`ptrace::slots`).
        unsafe {
            match ($kind, $slot) {
                $((Kind::Break, $n) => asm!(
                    concat!("msr dbgbcr", $n, "_el1, xzr"), "isb",
                    concat!("msr dbgbvr", $n, "_el1, {}"), concat!("msr dbgbcr", $n, "_el1, {}"),
                    in(reg) $address, in(reg) $control, options(nomem, nostack, preserves_flags)),
                (Kind::Watch, $n) => asm!(
                    concat!("msr dbgwcr", $n, "_el1, xzr"), "isb",
                    concat!("msr dbgwvr", $n, "_el1, {}"), concat!("msr dbgwcr", $n, "_el1, {}"),
                    in(reg) $address, in(reg) $control, options(nomem, nostack, preserves_flags)),)*
                _ => {}
            }
        }
    };
}

fn write_slot(kind: Kind, slot: usize, [address, control]: [u64; 2]) {
    slot_registers!(kind, slot, address, control, 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15);
}
