//! What /proc/locks says of fcntl(2)'s locks and of those who sleep for one
//! (`kernel/src/fs/locks.rs`), with a sleep that runs `ASLEEP` and ends by a signal.
#![allow(dead_code, irrefutable_let_patterns)]
#![feature(allocator_api)]
extern crate alloc;

use std::cell::Cell;

#[path = "../../../kernel/src/syscall/errno.rs"]
mod kernel_errno;
#[path = "../../../kernel/src/fs/lock_rows.rs"]
mod lock_rows;
#[path = "../../../kernel/src/fs/locks.rs"]
mod locks;

thread_local! {
    static THREAD: Cell<u64> = const { Cell::new(0) };
    /// How often the table was taken.
    static HOLDS: Cell<usize> = const { Cell::new(0) };
    static ASLEEP: Cell<Option<fn()>> = const { Cell::new(None) };
}

fn arch_without_interrupts<R>(run: impl FnOnce() -> R) -> R {
    HOLDS.set(HOLDS.get() + 1);
    run()
}

mod syscall {
    pub mod errno {
        pub use crate::kernel_errno::*;
    }
    pub mod blocking_io {
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        pub fn wait_prepared(_: &WaitQueue, _: PrepareOutcome) -> Result<(), i32> {
            let asleep = crate::ASLEEP.get().unwrap();
            asleep();
            Err(super::errno::EINTR)
        }
    }
}

mod task {
    pub mod thread {
        #[derive(PartialEq)]
        pub enum ThreadState {
            BlockedOnIO,
            Terminated,
        }
    }
    pub mod scheduler {
        pub struct Thread {
            pub state: super::thread::ThreadState,
        }
        pub fn current_thread_id() -> Option<u64> {
            Some(crate::THREAD.get())
        }
        pub fn with_thread_mut<R>(_: u64, run: impl FnOnce(&mut Thread) -> R) -> Option<R> {
            Some(run(&mut Thread { state: super::thread::ThreadState::BlockedOnIO }))
        }
    }
    pub mod waitqueue {
        pub struct PrepareOutcome;
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self {
                Self
            }
            pub fn begin_wait_if(&self, _: super::thread::ThreadState, _: Option<u64>, _: impl FnOnce() -> bool) -> PrepareOutcome {
                PrepareOutcome
            }
            pub fn has_waiters(&self) -> bool {
                false
            }
            pub fn notify_all(&self) {}
            pub fn notify_all_deferred(&self) {}
            pub fn take_waiter(&self, _: u64) {}
        }
    }
}

mod process {
    pub fn process_manager_held_on_current_cpu() -> bool {
        false
    }
}

mod ipc {
    pub struct File {
        pub mount_id: usize,
        pub inode_num: u64,
    }
    pub enum FdKind {
        RegularFile(File),
    }
}

use locks::{FileKey, LockKind, Range};

const FILE: FileKey = FileKey { mount_id: 1, inode: 2 };
const HELD: i64 = 600;
const SLEEPERS: u64 = 600;

/// The bytes from 10 times `first` on, `length` of them.
fn bytes(first: i64, length: i64) -> Range {
    Range { start: first * 10, end: first * 10 + length - 1 }
}

fn lock(owner: u64, range: Range, wait: bool) -> Result<(), i32> {
    THREAD.set(owner);
    locks::set(FILE, owner, Some(LockKind::Write), range, wait)
}

/// Each row: the owner, the range, and whether it waits.
fn rows() -> Vec<(u64, i64, i64, bool)> {
    let rows = locks::snapshot().unwrap();
    rows.iter().map(|(_, row, waits)| (row.owner, row.range.start, row.range.end, *waits)).collect()
}

/// Owner 1000 and the next ones sleep, each in the sleep of the one before. Two and two wait
/// for the same lock, the later locks first, and the last one looks.
fn next_sleeper() {
    let owner = THREAD.get() + 1;
    if owner < 1000 + SLEEPERS {
        let place = HELD - 1 - (owner as i64 - 1000) / 2;
        assert_eq!(lock(owner, bytes(place, 2), true), Err(kernel_errno::EINTR));
        return;
    }
    HOLDS.set(0);
    let rows = rows();
    let holds = HOLDS.get();
    let mut expected = Vec::new();
    for place in 0..HELD {
        let range = bytes(place, 5);
        expected.push((place as u64 % 2, range.start, range.end, false));
        let first = 1000 + (HELD - 1 - place) as u64 * 2;
        for owner in [first, first + 1].into_iter().filter(|owner| *owner < 1000 + SLEEPERS) {
            expected.push((owner, range.start, range.start + 1, true));
        }
    }
    assert!(rows == expected, "{rows:?}");
    // 600 of each, 256 in a part: nobody waits for the table while all of them are compared.
    assert_eq!(holds, 6);
}

/// One sleeps for a part of a lock that grows then, and is behind the whole one.
fn behind_a_lock_that_grows() {
    lock(1, Range { start: 5, end: 9 }, false).unwrap();
    lock(1, Range { start: 20, end: 24 }, false).unwrap();
    lock(1, Range { start: 10, end: 19 }, false).unwrap();
    assert_eq!(rows(), [(1, 0, 24, false), (7, 0, 3, true)]);
}

#[test]
fn each_sleeper_is_behind_the_lock_in_its_way() {
    for place in 0..HELD {
        lock(place as u64 % 2, bytes(place, 5), false).unwrap();
    }
    ASLEEP.set(Some(next_sleeper));
    THREAD.set(999);
    next_sleeper();
    // Each took itself away when its sleep ended.
    assert!(rows().iter().all(|(_, _, _, waits)| !waits));
    for owner in 0..2 {
        locks::release_file(owner, FILE);
    }

    lock(1, Range { start: 0, end: 4 }, false).unwrap();
    ASLEEP.set(Some(behind_a_lock_that_grows));
    assert_eq!(lock(7, Range { start: 0, end: 3 }, true), Err(kernel_errno::EINTR));
    locks::release_file(1, FILE);
    assert_eq!(rows(), []);

    // A circle is still found.
    lock(1, bytes(1, 1), false).unwrap();
    lock(2, bytes(2, 1), false).unwrap();
    lock(3, bytes(3, 1), false).unwrap();
    ASLEEP.set(Some(|| {
        ASLEEP.set(Some(|| {
            assert_eq!(lock(3, bytes(2, 1), true), Err(kernel_errno::EDEADLK));
            let waiting: Vec<_> = rows().into_iter().filter(|row| row.3).map(|row| row.0).collect();
            assert_eq!(waiting, [1, 2]);
        }));
        assert_eq!(lock(2, bytes(1, 1), true), Err(kernel_errno::EDEADLK));
        assert_eq!(lock(2, bytes(3, 1), true), Err(kernel_errno::EINTR));
    }));
    assert_eq!(lock(1, bytes(2, 1), true), Err(kernel_errno::EINTR));
}
