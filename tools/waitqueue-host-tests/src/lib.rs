//! Host model of the kernel's event queue (E2.1, brief B1).
//!
//! `event_queue` is the production file, compiled here unchanged. `model` is
//! a recording scheduler behind the queue's `Hooks` seam. The tests drive the
//! production queue through the interleavings of a waiter's and a waker's
//! steps, enumerated by `model::interleavings`, and assert brief B1's
//! requirements. `socket_wait` does the same for the wait of blocking socket
//! calls (`kernel/src/socket/wait.rs`); the modules after it stand in for the
//! parts of the kernel that file names.

extern crate alloc;

#[path = "../../../kernel/src/task/event_queue.rs"]
pub mod event_queue;

pub mod model;

#[cfg(test)]
mod budget;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod socket_wait;

#[cfg(test)]
#[path = "."]
mod socket {
    pub mod object {
        use crate::event_queue::{EventQueue, PrepareOutcome};
        use crate::socket_wait::MACHINE;
        use crate::task::thread::ThreadState;
        use std::cell::Cell;

        /// `task::waitqueue::WaitQueue` on the recording scheduler.
        #[derive(Default)]
        pub struct WaitQueue(EventQueue);

        impl WaitQueue {
            pub fn begin_wait_if(
                &self,
                state: ThreadState,
                wake_time_ns: Option<u64>,
                cond: impl FnOnce() -> bool,
            ) -> PrepareOutcome {
                assert_eq!(state, ThreadState::BlockedOnIO);
                MACHINE.with(|machine| self.0.prepare_checked(&machine.model, wake_time_ns, cond))
            }

            pub fn leave(&self) {
                MACHINE.with(|machine| self.0.finish(&machine.model));
            }

            pub fn contains(&self, tid: u64) -> bool {
                MACHINE.with(|machine| self.0.contains(&machine.model, tid))
            }
        }

        #[derive(Default)]
        pub struct SocketCommon {
            seq: Cell<u64>,
            pub wq: WaitQueue,
        }

        impl SocketCommon {
            pub fn seq(&self) -> u64 {
                self.seq.get()
            }

            /// The order of the kernel's `notify`: the count, then the queue.
            pub fn notify(&self) {
                self.seq.set(self.seq.get() + 1);
                MACHINE.with(|machine| self.wq.0.wake_all(&machine.model));
            }
        }

        #[derive(Default)]
        pub struct Socket {
            pub common: SocketCommon,
            /// The protocol's state: what a check finds.
            pub ready: Cell<Option<u32>>,
        }
    }

    #[path = "../../../kernel/src/socket/wait.rs"]
    pub mod wait;
}

#[cfg(test)]
#[path = "../../test-support/oom_once.rs"]
mod oom_once;
#[cfg(test)]
mod memory {
    pub(crate) use crate::oom_once as oom;
}

#[cfg(test)]
mod syscall {
    use crate::socket_wait::{reach, Point, MACHINE};

    pub mod errno {
        pub const ESRCH: i32 = 3;
        pub const EINTR: i32 = 4;
        pub const EAGAIN: i32 = 11;
        pub const ENOMEM: i32 = 12;
        pub const RESTART_CALL: i32 = 512;
    }

    /// `check_signals_for_eintr` would not see the stop.
    pub fn check_signals_for_restartable_wait() -> Option<i32> {
        reach(Point::BeforeSleep);
        MACHINE.with(|machine| machine.signal.get() || machine.stopped.get()).then_some(512)
    }
}

#[cfg(test)]
mod task {
    pub mod thread {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ThreadState {
            Running,
            BlockedOnIO,
        }
    }

    pub mod waitqueue {
        pub use crate::event_queue::PrepareOutcome;
    }

    pub mod scheduler {
        use super::thread::ThreadState;
        use crate::model::State;
        use crate::socket_wait::MACHINE;

        pub struct Thread {
            pub state: ThreadState,
        }

        pub struct Current(Thread);

        impl Current {
            pub fn current_thread_mut(&mut self) -> Option<&mut Thread> {
                Some(&mut self.0)
            }
        }

        pub fn with_current<R>(look: impl FnOnce(&mut Current) -> R) -> Option<R> {
            let state = MACHINE.with(|machine| match machine.model.state(10) {
                State::Blocked { .. } => ThreadState::BlockedOnIO,
                State::Running | State::Runnable(_) => ThreadState::Running,
            });
            Some(look(&mut Current(Thread { state })))
        }

        pub fn yield_current() {}
    }

    pub mod park {
        use crate::socket_wait::MACHINE;

        pub fn release_for_sleep() -> u32 {
            MACHINE.with(|machine| machine.levels.replace(0))
        }

        pub fn retake_after_sleep(released: u32) {
            MACHINE.with(|machine| machine.levels.set(released));
        }
    }
}

#[cfg(test)]
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, crate::socket_wait::MACHINE.with(|machine| machine.now_ns.get()))
    }
}

#[cfg(test)]
mod tracing {
    pub mod providers {
        pub mod counters {
            pub struct Counter;
            impl Counter {
                pub fn increment(&self) {}
            }
            pub static RECV_WAIT_STILL_BLOCKED_TRUE: Counter = Counter;
            pub static RECV_WAIT_STILL_BLOCKED_FALSE: Counter = Counter;
        }
    }
}

#[cfg(test)]
fn arch_halt_while_blocked() {
    socket_wait::sleep();
}
