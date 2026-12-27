//! Stand-ins for the kernel items `signal/types.rs` names, under the paths it
//! names them by. The rules the tests check do not read them.

pub mod memory {
    pub mod slab {
        use alloc::boxed::Box;
        use core::ops::{Deref, DerefMut};

        /// The handler-table slab, which on the host has no objects, so
        /// `SignalState::try_new` takes its heap path.
        pub struct SlabCache;

        impl SlabCache {
            pub fn alloc(&self) -> Option<*mut u8> {
                None
            }
        }

        pub static SIGNAL_HANDLERS_SLAB: SlabCache = SlabCache;

        /// A heap box with the kernel `SlabBox`'s constructors.
        pub struct SlabBox<T>(Box<T>);

        impl<T> SlabBox<T> {
            /// # Safety
            /// Unreached on the host: the host slab has no objects.
            pub unsafe fn from_slab(_ptr: *mut T, _slab: &'static SlabCache) -> Self {
                unreachable!("the host slab has no objects")
            }

            pub fn from_box(b: Box<T>) -> Self {
                Self(b)
            }
        }

        impl<T: Clone> SlabBox<T> {
            pub fn try_clone(&self) -> Result<Self, alloc::alloc::AllocError> {
                Ok(Self(Box::new((*self.0).clone())))
            }
        }

        impl<T> Deref for SlabBox<T> {
            type Target = T;
            fn deref(&self) -> &T {
                &self.0
            }
        }

        impl<T> DerefMut for SlabBox<T> {
            fn deref_mut(&mut self) -> &mut T {
                &mut self.0
            }
        }
    }
}

pub mod task {
    pub mod lockup {
        /// The command name a thread's lockup report carries.
        #[derive(Default)]
        pub struct CommandName;
    }
    pub mod thread {
        /// The CPU time that a process's threads are charged.
        #[derive(Default)]
        pub struct CpuAccount;

        impl CpuAccount {
            pub fn split_ns(&self) -> (u64, u64) {
                (0, 0)
            }
        }
    }
}

pub mod ipc {
    pub mod fd {
        /// A published descriptor table.
        pub struct FdTableRef;
    }
}

pub mod time {
    thread_local! {
        /// The monotonic clock, at its epoch until a test moves it.
        pub static NOW_NS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    }

    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (NOW_NS.get() / 1_000_000_000, NOW_NS.get() % 1_000_000_000)
    }

    pub mod timer {
        pub const MS_PER_TICK: u64 = 1;
    }

    pub mod tsc {
        pub fn read_tsc() -> u64 {
            0
        }

        pub fn frequency_hz() -> u64 {
            1
        }
    }
}

/// POSIX timers without clocks, which count what is read of them.
pub mod timers {
    use crate::signal::types::{SigInfo, ThreadSignals};
    use alloc::{sync::Arc, vec::Vec};

    pub const SI_TIMER: i32 = -2;

    /// A POSIX timer's signal, which counts the times it was discarded.
    #[derive(Default)]
    pub struct TimerSignal {
        pub discards: core::sync::atomic::AtomicUsize,
    }

    impl TimerSignal {
        pub fn discard(&self) {
            self.discards.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        pub fn overrun(&self) -> i32 {
            0
        }
        pub fn deliver(&self) -> i32 {
            0
        }
    }

    pub struct Now;

    impl Now {
        pub fn read(_process_cpu: u64) -> Self {
            Self
        }
    }

    pub fn retry_job_control() {}

    /// Timers that expire at the next pass: the thread that each names, and its
    /// signal.
    #[derive(Default)]
    pub struct PosixTimers {
        pub due: spin::Mutex<Vec<(Option<u64>, u32)>>,
        /// Timers that are not armed.
        pub idle: core::sync::atomic::AtomicUsize,
    }

    std::thread_local! {
        /// Timers read by looks through whole tables.
        pub static TIMERS_READ: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    impl PosixTimers {
        pub fn take_next_due(&self, _thread: &ThreadSignals) -> Option<(u32, SigInfo, bool, Arc<TimerSignal>)> {
            None
        }
        pub fn try_disarm_all(&self) {
            self.due.lock().clear();
        }
        pub fn is_active(&self) -> bool {
            !self.due.lock().is_empty() || self.look()
        }
        pub fn count(&self) -> usize {
            self.due.lock().len() + self.idle.load(core::sync::atomic::Ordering::Relaxed)
        }
        /// A look through the table as the kernel's makes one, which finds nothing.
        fn look(&self) -> bool {
            TIMERS_READ.set(TIMERS_READ.get() + self.count());
            false
        }
        pub fn counts_cpu(&self) -> bool {
            self.is_active() && self.look()
        }
        pub fn next_check_ns(&self, _now: &Now) -> u64 {
            self.look();
            u64::MAX
        }
        pub fn expire<'a>(&self, _now: &Now, mut pick: impl FnMut(Option<u64>, u32) -> Option<&'a ThreadSignals>) -> bool {
            // One look for the due timers, and one to count the armed again.
            self.look();
            self.look();
            let mut due = false;
            for (thread, sig) in self.due.lock().drain(..) {
                if let Some(recipient) = pick(thread, sig) {
                    let mask = crate::signal::constants::sig_mask(sig);
                    recipient.posix_pending.fetch_or(mask, core::sync::atomic::Ordering::Release);
                    due = true;
                }
            }
            due
        }
    }
}
