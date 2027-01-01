#![feature(allocator_api)]

#[cfg(test)]
extern crate alloc;

#[cfg(test)]
mod inline_entry;

#[cfg(test)]
mod arch_impl {
    pub mod aarch64 {
        pub mod constants {
            pub const SGI_RESCHEDULE: u32 = 0;
        }

        pub mod switch_save {
            pub fn is_saving(tid: u64) -> bool {
                tid == 1 && crate::SAVING_CPU.get().is_some()
            }
        }

        pub mod cpu {
            pub unsafe fn disable_interrupts() {}
        }
    }
}

#[cfg(test)]
#[path = "../../../kernel/src/task/window_pin.rs"]
pub mod window_pin;

#[cfg(test)]
mod task {
    pub use crate::window_pin;
    pub use crate::fallible;
    pub mod park {
        pub fn arrive_timeout(_: &mut crate::queue::Thread) {
            panic!("fixture has no timed I/O wait");
        }
    }

    pub mod scheduler {
        pub fn expire_signal_timers_arm64() {}

        /// The window wait's yield: a resched at the model CPU's next tick.
        pub fn yield_current() {
            crate::reclaim_busy_window_check::yield_current();
        }
    }

    pub mod thread {
        pub static CPU_PINS_STAMPED: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        pub enum TimerPop {
            WakeTimeSet,
            WakeTimeCleared,
        }
    }
}

#[cfg(test)]
#[allow(dead_code)] // The fixture expires deadlines and reserves room only.
#[path = "../../../kernel/src/task/scheduler/deadline_heap.rs"]
mod deadline_heap;

#[cfg(test)]
mod queue;

/// No thread of the fixture is stalled.
#[cfg(test)]
mod pressure {
    pub fn queued(_: usize, publish: impl FnOnce() -> (u64, u64)) -> (u64, u64) {
        publish()
    }
    pub fn watched() -> bool {
        false
    }
    pub fn runs(_: usize, _: u8, _: bool) {}
}

#[cfg(test)]
#[allow(dead_code)] // The list of terminated threads uses two items of it.
#[path = "../../../kernel/src/task/fallible.rs"]
pub mod fallible;

#[cfg(test)]
#[path = "../../../kernel/src/task/scheduler/retired.rs"]
mod retired;

#[cfg(test)]
mod retired_check;

#[cfg(test)]
mod reclaim_check;

#[cfg(test)]
#[allow(dead_code)] // The host fixture only drives publication and drain.
#[path = "../../../kernel/src/task/wake_inbox.rs"]
mod wake_inbox;

#[cfg(test)]
#[path = "../../../kernel/src/arch_impl/aarch64/preempt_window.rs"]
mod preempt_window;

#[cfg(test)]
#[path = "../../../kernel/src/task/preempt_window_witness.rs"]
mod preempt_window_witness;

#[cfg(test)]
mod preempt_window_witness_check;

#[cfg(test)]
#[path = "../../../kernel/src/task/scheduler/placement.rs"]
mod placement;

#[cfg(test)]
mod placement_check;

#[cfg(test)]
use queue::current_cpu_id_raw;

#[cfg(test)]
use std::{
    cell::Cell,
    sync::atomic::{AtomicU32, AtomicU64},
};

#[cfg(test)]
static SCHEDULER_HELD: [AtomicU32; queue::MAX_CPUS] =
    [const { AtomicU32::new(0) }; queue::MAX_CPUS];
#[cfg(test)]
static PINNED_HOLDS_OUTSTANDING: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(test)]
static QUEUED_CPUS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static PINNED_WAKES_DELIVERED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static SAVING_CPU: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(test)]
fn send_deferred_sgis(_: usize) {}

/// The fixture has no interrupts to mask (`Dispatch::has_ready_work`).
#[cfg(test)]
fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Off, as under the scheduler's locks: `current_thread_id` asks the run queue.
#[cfg(test)]
fn arch_interrupts_enabled() -> bool {
    false
}

#[cfg(test)]
mod thread {
    #[derive(PartialEq)]
    pub enum ThreadPrivilege {
        User,
    }
}

#[cfg(test)]
mod per_cpu_aarch64 {
    pub struct Current {
        pub id: u64,
        pub privilege: crate::thread::ThreadPrivilege,
    }
    pub fn current_thread() -> Option<&'static mut Current> {
        None
    }
}

#[cfg(test)]
fn note_pinned_hold(_: u64, _: usize) {
    panic!("fixture has no held timer wake");
}

#[cfg(test)]
#[path = "../../../kernel/src/task/reclaim_busy_window.rs"]
mod reclaim_busy_window;

#[cfg(test)]
mod reclaim_busy_window_check;

/// The window wait's halt: one tick of the model CPU.
#[cfg(test)]
fn arch_halt_with_interrupts() {
    reclaim_busy_window_check::halt_until_tick();
}

#[cfg(test)]
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        let now = crate::reclaim_busy_window_check::now_ns();
        (now / 1_000_000_000, now % 1_000_000_000)
    }
}

/// None of the threads here is the loopback pump.
#[cfg(test)]
mod net {
    pub fn loopback_pump_tid() -> u64 {
        0
    }
}

#[cfg(test)]
mod tracing {
    pub fn trace_timestamp() -> u64 {
        0
    }
}
