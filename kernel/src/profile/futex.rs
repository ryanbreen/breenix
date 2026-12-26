//! One entry per futex syscall during a profile capture. The dump reader
//! groups entries by ELF symbol after accounting for executable mappings.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{current_ids, now, write, Window, GATE};
use crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame;
use crate::syscall::SyscallResult;

const CAPACITY: usize = 96 << 10;
const QUEUED: u32 = 1;
const COMPLETED: u32 = 2;

#[derive(Clone, Copy)]
#[repr(C)]
struct Event {
    ts: u64,
    pc: u64,
    lr: u64,
    result: i64,
    pid: u32,
    op: u32,
    flags: u32,
    reserved: u32,
}

impl Event {
    const ZERO: Self = Self { ts: 0, pc: 0, lr: 0, result: 0, pid: 0, op: 0, flags: 0, reserved: 0 };
}

struct Events(UnsafeCell<[Event; CAPACITY]>);

// SAFETY: entry claims a unique slot with NEXT. Only that syscall updates
// the slot. All writes use the capture gate, and dump and reset run after
// stop has drained all writers and under the control token.
unsafe impl Sync for Events {}

static EVENTS: Events = Events(UnsafeCell::new([Event::ZERO; CAPACITY]));
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// The entry this syscall owns. The slot may be recycled after stop, so the
/// token must use its original generation even if the syscall slept.
pub(crate) struct FutexCall {
    generation: u64,
    index: usize,
}

impl FutexCall {
    pub(crate) fn enter(frame: &Aarch64ExceptionFrame, op: u32) -> Option<Self> {
        let generation = GATE.live();
        let mut call = None;
        write(generation, |_| {
            let index = NEXT.fetch_add(1, Ordering::Relaxed);
            if index >= CAPACITY {
                return;
            }
            // ELR points after SVC. The report uses LR only at known leaf
            // syscall wrappers, where it still names the wrapper's caller.
            let event = Event {
                ts: now(),
                pc: frame.elr.saturating_sub(4),
                lr: frame.x30.saturating_sub(4),
                pid: current_ids().1 as u32,
                op,
                ..Event::ZERO
            };
            // SAFETY: index is in range and the writer owns this slot.
            unsafe { EVENTS.0.get().cast::<Event>().add(index).write(event) };
            call = Some(Self { generation, index });
        });
        call
    }

    fn update(&self, f: impl FnOnce(&mut Event)) {
        write(self.generation, |_| {
            // SAFETY: the token owns this slot in the live capture, and
            // its syscall updates it synchronously on a single thread.
            f(unsafe { &mut *EVENTS.0.get().cast::<Event>().add(self.index) });
        });
    }

    pub(crate) fn queued(&self) {
        self.update(|event| event.flags |= QUEUED);
    }

    pub(crate) fn complete(&self, result: &SyscallResult) {
        self.update(|event| {
            event.result = match result {
                SyscallResult::Ok(count) => *count as i64,
                SyscallResult::Err(errno) => -(*errno as i64),
            };
            event.flags |= COMPLETED;
        });
    }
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
