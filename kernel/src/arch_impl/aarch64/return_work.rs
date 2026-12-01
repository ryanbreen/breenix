//! The return path's pending-work word (gap plan M3, F3; E9.3's deferred
//! work extended to the return path).
//!
//! The syscall return (`syscall_entry.S`) and the IRQ return (`boot.S`) call
//! `check_need_resched_and_switch_arm64`. Work that the return path owes only
//! sometimes is announced here by its producer, and the return path tests
//! the word with one load: a clear word skips that work, and the return does
//! not write the word.
//!
//! The word is per CPU, in a cache line of its own, so a return reads a line
//! that only producers of work for that CPU write.
//! - A fault exit (`FAULT_EXITS`) may be drained by any CPU's return, as
//!   before this word: its producer posts the bit to each CPU's word
//!   (`post_all`), and the first return to take it drains the 8 rings.
//! - A deferred requeue (`REQUEUE`) is stored and taken by the same CPU
//!   (`post`).
//!
//! Ordering. A producer publishes its work (a ring slot's compare-exchange,
//! the overflow list under its lock, or a Release store), then sets the bit
//! with a Release `fetch_or`. The return path's `pending` is a Relaxed load:
//! it only decides whether to call `take`. `take` is an AcqRel `fetch_and`; a
//! read-modify-write reads the latest value of the word, so when it finds
//! the bit it reads a value at or after the producer's Release `fetch_or` in
//! the word's modification order, synchronizes with it, and the work it then
//! looks for is visible. A bit set after `pending`'s load stays set and is
//! found by this CPU's next return. A bit set after `take` names work
//! published after the take, so the next return finds it too: the consumer
//! clears the bit before it looks for the work, not after.

use core::sync::atomic::{AtomicU32, Ordering};

use super::constants::MAX_CPUS;

/// A fault exit (`process_task::defer_fault_exit`) or a fatal exit left on
/// its row (`process_task::note_unqueued_fatal_exit`) is waiting for
/// `drain_deferred_fault_sigsegv_exits`.
pub const FAULT_EXITS: u32 = 1 << 0;
/// A switch that could not stage its frame stored a deferred requeue for this
/// CPU's next exception (`context_switch::DEFERRED_REQUEUE`).
pub const REQUEUE: u32 = 1 << 1;

#[repr(C, align(64))]
struct Slot(AtomicU32);

static WORK: [Slot; MAX_CPUS] = [const { Slot(AtomicU32::new(0)) }; MAX_CPUS];

/// Announce `bits` to `cpu`'s next return, after publishing the work they
/// name. A CPU number out of range is ignored.
#[inline]
pub fn post(cpu: usize, bits: u32) {
    if let Some(slot) = WORK.get(cpu) {
        slot.0.fetch_or(bits, Ordering::Release);
    }
}

/// Announce `bits` to each CPU's next return, after publishing the work
/// they name: work any CPU's return may do. A CPU that is not online keeps
/// the bit until it first returns, and then finds the work already done.
#[inline]
pub fn post_all(bits: u32) {
    for slot in &WORK {
        slot.0.fetch_or(bits, Ordering::Release);
    }
}

/// The return path's test: the bits pending on `cpu`, by one load.
#[inline(always)]
pub fn pending(cpu: usize) -> u32 {
    match WORK.get(cpu) {
        Some(slot) => slot.0.load(Ordering::Relaxed),
        None => 0,
    }
}

/// Take `bits` from `cpu`'s word, before looking for the work they name;
/// returns the ones that were set.
#[inline]
pub fn take(cpu: usize, bits: u32) -> u32 {
    match WORK.get(cpu) {
        Some(slot) => slot.0.fetch_and(!bits, Ordering::AcqRel) & bits,
        None => 0,
    }
}
