//! The whole-call trace (ruling DEV-310(5)): one timestamped record per point
//! a syscall, fault or IRQ passes during a capture, so the time from one EL0
//! instruction to the next can be split end to end on the Mac
//! (`scripts/profile/calltrace_report.py`).
//!
//! The points, in the order a syscall passes them:
//!
//! - `HANDLER_ENTER`: the first Rust instruction of the syscall exception
//!   (`rust_syscall_handler_aarch64`), after the assembly saved the frame;
//! - `SCOPE_ENTER`: the profiler's own syscall scope has opened;
//! - `BODY_ENTER` and `BODY_EXIT`: around the call that implements the syscall
//!   number, with `MARK` points between them in the mmap body;
//! - `SCOPE_EXIT`: the profiler's syscall scope has closed;
//! - `HANDLER_EXIT`: `rust_syscall_handler_aarch64` returns to the assembly,
//!   which then runs the reschedule check and the TTBR0 check;
//! - `RETURN`: the last kernel work before the registers are restored and the
//!   ERET (`note_return`), on each return to EL0 whatever the exception.
//!
//! Faults (`FAULT_ENTER`, `FAULT_EXIT`) and IRQs (`IRQ_ENTER`, `IRQ_EXIT`)
//! are recorded on each CPU, so a window that one of them interrupts can say
//! so. The scheduler's hand-offs (`SPAWN` to `IDLE_WAKE`) are recorded too, so
//! a thread's time between two CPUs can be split. Each record's timestamp is read before the record is made, so a record's
//! own cost lands in the segment after its point. `CAL_A` and `CAL_B` follow
//! an mmap's `HANDLER_ENTER` back to back: their gaps are what one record
//! costs, for the report to take out.
//!
//! The ring is the futex trace's kind: a slot is claimed with `NEXT` under the
//! capture gate, and reset and dump run with no capture live.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{current_ids, now, this_cpu, write_on, Window, GATE};

pub(crate) const HANDLER_ENTER: u16 = 1;
pub(crate) const SCOPE_ENTER: u16 = 2;
pub(crate) const BODY_ENTER: u16 = 3;
pub(crate) const BODY_EXIT: u16 = 4;
pub(crate) const SCOPE_EXIT: u16 = 5;
pub(crate) const HANDLER_EXIT: u16 = 6;
pub(crate) const RETURN: u16 = 7;
pub(crate) const FAULT_ENTER: u16 = 8;
pub(crate) const FAULT_EXIT: u16 = 9;
pub(crate) const IRQ_ENTER: u16 = 10;
pub(crate) const IRQ_EXIT: u16 = 11;
pub(crate) const CAL_A: u16 = 12;
pub(crate) const CAL_B: u16 = 13;
/// Scheduler hand-offs (DEV-328(3)), recorded on the CPU that does each:
/// a new thread queued (`number` its tid, `value` the CPU whose queue took
/// it); a woken thread queued (the same);
/// an SGI sent (`number` the SGI, `value` the target CPU); an IRQ taken
/// (`number` its INTID); a switch (`number` the incoming tid, `value` the
/// outgoing tid); the idle loop's WFI entered and left.
pub(crate) const SPAWN: u16 = 14;
pub(crate) const WAKE: u16 = 15;
pub(crate) const SGI: u16 = 16;
pub(crate) const IRQ_ID: u16 = 17;
pub(crate) const SWITCH: u16 = 18;
pub(crate) const IDLE_WFI: u16 = 19;
pub(crate) const IDLE_WAKE: u16 = 20;
/// The idle loop's own steps: the top of each pass, the end of a poll
/// (`value` whether it saw work), a scheduling pass it starts (`value` 1
/// when a reschedule was asked for), and a pass that chose to stay idle; and
/// a task-context scheduling pass that found its run-queue lock busy.
pub(crate) const IDLE_TOP: u16 = 21;
pub(crate) const IDLE_POLL_END: u16 = 22;
pub(crate) const IDLE_SCHED: u16 = 23;
pub(crate) const SCHED_STAYED: u16 = 24;
pub(crate) const DISPATCH_BUSY: u16 = 25;
/// The end of each step of the idle loop's deferred reclamation (`value` the
/// step, 1 to 5 in `run_deferred_reclamation`'s order) and of its notice
/// writes (6).
pub(crate) const IDLE_STEP: u16 = 26;
/// `MARK + stage` for a stage inside a syscall body.
pub(crate) const MARK: u16 = 32;

const CAPACITY: usize = 1 << 17;

#[derive(Clone, Copy)]
#[repr(C)]
struct Event {
    ts: u64,
    value: u64,
    tid: u32,
    pid: u32,
    point: u16,
    cpu: u16,
    number: u32,
}

impl Event {
    const ZERO: Self = Self { ts: 0, value: 0, tid: 0, pid: 0, point: 0, cpu: 0, number: 0 };
}

struct Events(UnsafeCell<[Event; CAPACITY]>);

// SAFETY: a writer claims a unique slot with NEXT and writes only that slot,
// under the capture gate; dump and reset run after stop has drained the
// writers, under the control token.
unsafe impl Sync for Events {}

static EVENTS: Events = Events(UnsafeCell::new([Event::ZERO; CAPACITY]));
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Record `point` with a syscall number or fault kind and one value.
#[inline(always)]
pub(crate) fn record(point: u16, number: u32, value: u64) {
    let ts = now();
    let generation = GATE.live();
    if generation == 0 {
        return;
    }
    let cpu = this_cpu();
    write_on(cpu, generation, |_| {
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        if index >= CAPACITY {
            return;
        }
        let (tid, pid) = current_ids();
        let event = Event {
            ts,
            value,
            tid: tid as u32,
            pid: pid as u32,
            point,
            cpu: cpu as u16,
            number,
        };
        // SAFETY: index is in range and this writer owns the slot.
        unsafe { EVENTS.0.get().cast::<Event>().add(index).write(event) };
    });
}

/// A syscall's first Rust instruction: its number and first two arguments.
/// An mmap's is followed by the two calibration records.
#[inline(always)]
pub(crate) fn handler_enter(number: u64, arg0: u64, arg1: u64) {
    if GATE.live() == 0 {
        return;
    }
    record(HANDLER_ENTER, number as u32, arg1);
    if crate::syscall::SyscallNumber::from_u64(number) == Some(crate::syscall::SyscallNumber::Mmap) {
        record(CAL_A, number as u32, arg0);
        record(CAL_B, number as u32, arg0);
    }
}

/// Stage `stage` of a syscall body.
#[inline(always)]
pub(crate) fn mark(stage: u16) {
    record(MARK + stage, 0, 0);
}

pub(super) fn reset() {
    NEXT.store(0, Ordering::Relaxed);
}

pub(super) fn dump(window: &mut Window<'_>) {
    let total = NEXT.load(Ordering::Relaxed);
    let kept = total.min(CAPACITY);
    window.u64(kept as u64);
    window.u64((total - kept) as u64);
    // SAFETY: the first `kept` slots have been written, the control token
    // excludes writers, and Event has no padding.
    unsafe { window.raw(EVENTS.0.get().cast(), kept * core::mem::size_of::<Event>()) };
}
