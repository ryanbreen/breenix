extern crate alloc;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::{Cell, RefCell},
    ptr::null_mut,
};

thread_local! {
    static EXHAUSTED: Cell<bool> = const { Cell::new(false) };
    static WORDS: RefCell<[u32; 5]> = const { RefCell::new([1, 4, 6, 8, 10]) };
    static WOKEN: Cell<u64> = const { Cell::new(0) };
}

struct Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if EXHAUSTED.get() {
            null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static HEAP: Heap = Heap;

mod errno {
    pub const ENOMEM: i32 = 12;
    pub const EPERM: i32 = 1;
    pub const ESRCH: i32 = 3;
    pub const EAGAIN: i32 = 11;
    pub const EINVAL: i32 = 22;
    pub const EDEADLK: i32 = 35;
    pub const ETIMEDOUT: i32 = 110;
}

mod task {
    pub mod scheduler {
        pub struct Sched {
            pub inherited: u8,
            pub realtime_sleep: bool,
        }

        impl Sched {
            pub fn rank(&self) -> u8 {
                1
            }

            pub fn current_thread_mut(&mut self) -> Option<&mut Self> {
                Some(self)
            }

            pub fn block_current_for_io_with_timeout(&mut self, _: Option<u64>) -> bool {
                true
            }
        }

        pub fn sched_policy(_: u64) -> Option<Sched> {
            Some(Sched { inherited: 0, realtime_sleep: false })
        }

        pub fn update_sched_boost(tid: u64, update: impl FnOnce(&mut Sched)) -> Option<Sched> {
            let mut sched = sched_policy(tid)?;
            update(&mut sched);
            Some(sched)
        }

        pub fn thread_fate(_: u64) -> Option<(bool, bool, bool)> {
            Some((false, false, false))
        }

        pub fn with_current<T>(f: impl FnOnce(&mut Sched) -> T) -> Option<T> {
            Some(f(&mut sched_policy(1)?))
        }

        pub fn wake_waitqueue_thread(tid: u64) {
            crate::WOKEN.set(tid);
        }
    }
}

mod syscall {
    pub mod userptr {
        pub fn cmpxchg_user_u32(index: u64, expected: u32, new: u32) -> Result<u32, u64> {
            Ok(crate::WORDS.with_borrow_mut(|words| {
                let word = &mut words[index as usize];
                let seen = *word;
                if seen == expected {
                    *word = new;
                }
                seen
            }))
        }
    }
}

#[allow(dead_code)] // The fixture drives only the PI paths and the append they use.
#[path = STAGING_PATH]
mod staging;

#[allow(dead_code)] // Non-PI table fields and unused operations in the extracted source.
mod futex {
    use super::{errno::ENOMEM, staging::push_reserved, EXHAUSTED, WOKEN, WORDS};
    use alloc::{collections::VecDeque, vec::Vec};

    #[derive(Clone, Copy)]
    enum Deadline {
        Never,
        Realtime(u64),
    }

    impl Deadline {
        fn reached(&self) -> bool {
            false
        }

        fn wake_ns(&self) -> Option<u64> {
            None
        }
    }

    fn read_pi_word(index: u64) -> Result<u32, u64> {
        Ok(WORDS.with_borrow(|words| words[index as usize]))
    }

    fn monotonic_ns() -> u64 {
        0
    }

    // PI_TABLE

    #[test]
    fn pi_unlock_hands_off_with_heap_exhausted() {
        let mut table = FutexTable::new();
        // Start with a full owner index and accumulate five outstanding grants.
        table.pi_owned.0 = Vec::with_capacity(5);
        for (index, waiter) in [(0, 2), (0, 3), (1, 5), (2, 7), (3, 9), (4, 11)] {
            assert!(matches!(
                table.pi_attempt((0, index), index, waiter, false, Deadline::Never),
                PiAttempt::Blocked
            ));
        }

        for (index, owner, waiter, more) in [
            (0, 1, 2, true),
            (1, 4, 5, false),
            (2, 6, 7, false),
            (3, 8, 9, false),
            (4, 10, 11, false),
            (0, 2, 3, false),
        ] {
            // The second unlock of key zero follows its first waiter's return.
            if owner == 2 {
                assert!(table.pi_granted.remove(&owner).is_some());
            }
            EXHAUSTED.set(true);
            let result = table.pi_unlock((0, index), index, owner);
            EXHAUSTED.set(false);

            assert_eq!(result, Ok(()), "unlock of key {index} by {owner}");
            assert_eq!(read_pi_word(index), Ok(waiter as u32 | if more { FUTEX_WAITERS } else { 0 }));
            assert_eq!(WOKEN.get(), waiter);
            assert!(table.pi_waiting.get(&waiter).is_none());
            assert!(table.pi_granted.get(&waiter).is_some());
        }
    }
}
