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
}

pub mod ipc {
    pub mod fd {
        /// A published descriptor table.
        pub struct FdTableRef;
    }
}

pub mod time {
    /// The monotonic clock, held at its epoch.
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, 0)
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

/// Unarmed POSIX timers.
pub mod timers {
    use crate::signal::types::{SigInfo, ThreadSignals};
    use alloc::sync::Arc;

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

    #[derive(Default)]
    pub struct PosixTimers;

    impl PosixTimers {
        pub fn take_next_due(&self, _thread: &ThreadSignals) -> Option<(u32, SigInfo, bool, Arc<TimerSignal>)> {
            None
        }
        pub fn try_disarm_all(&self) {}
        pub fn is_active(&self) -> bool {
            false
        }
    }
}
