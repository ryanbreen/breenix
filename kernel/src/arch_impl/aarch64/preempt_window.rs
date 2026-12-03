//! Where an interrupted preempt-count window resumes
//! (docs/plans/phase3-gap-plan-20261201.md section 23.4).
//!
//! The ARM64 count is read and written by two out-of-line routines in
//! `percpu.rs`. Each has a window, from its first instruction through its
//! commit instruction, that makes no store before the commit. An IRQ or FIQ
//! is taken on an instruction boundary, and its ELR names the first
//! instruction that did not complete (Arm ARM D1, the preferred return
//! address of an asynchronous exception). So an ELR inside a window means the
//! commit has not run, and resuming at the window's start repeats only
//! register work and a load. `handle_irq` applies this before the switch
//! decision, so a thread switched out inside a window starts it again on the
//! CPU it next runs on, and re-reads that CPU's `TPIDR_EL1`.
//!
//! Dependency-free: a pure function of the address and the windows.

/// One window: its first instruction and its commit instruction, inclusive.
#[derive(Clone, Copy)]
pub struct Window {
    pub start: u64,
    pub commit: u64,
}

/// The address an interrupted context at `elr` resumes at: the start of the
/// window that holds `elr`, or `elr` itself outside the windows.
#[inline(always)]
pub fn restart_point(elr: u64, windows: &[Window]) -> u64 {
    for window in windows {
        if elr >= window.start && elr <= window.commit {
            return window.start;
        }
    }
    elr
}
