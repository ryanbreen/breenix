#!/usr/bin/env python3
"""Drive libc's actual blocking write-lock path with a fixed handoff."""

import os
from pathlib import Path
import subprocess
import tempfile

LIBC = Path(__file__).resolve().parents[1]
PTHREAD = LIBC / "src/pthread.rs"

HARNESS = r"""
#![allow(dead_code)]

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering::{Acquire, Relaxed, Release}};

const EAGAIN: i32 = 11;
const EBUSY: i32 = 16;
const EINVAL: i32 = 22;
const EDEADLK: i32 = 35;
const ENOTSUP: i32 = 95;
const PAGE: usize = 4096;

mod nr {
    pub const SCHED_GETSCHEDULER: u64 = 1;
    pub const SCHED_GETPARAM: u64 = 2;
}

mod raw {
    pub unsafe fn syscall1(nr: u64, _: u64) -> u64 {
        assert_eq!(nr, super::nr::SCHED_GETSCHEDULER);
        super::POLICY_QUERIES += 1;
        1 // SCHED_FIFO
    }

    pub unsafe fn syscall2(nr: u64, _: u64, out: u64) -> u64 {
        assert_eq!(nr, super::nr::SCHED_GETPARAM);
        super::POLICY_QUERIES += 1;
        *(out as *mut i32) = 4;
        0
    }
}

struct Thread {
    id: AtomicU32,
    rwlock_priority: AtomicU32,
    reads: *mut ReadBlock,
}

struct Lock(AtomicU32);

impl Lock {
    const fn new() -> Self { Self(AtomicU32::new(0)) }

    fn lock(&self) {
        assert_eq!(self.0.swap(1, Acquire), 0);
    }

    fn unlock(&self) {
        assert_eq!(self.0.swap(0, Release), 1);
    }
}

static mut THREAD: *mut Thread = null_mut();
static mut LOCK: *mut Rwlock = null_mut();
static mut POLICY_QUERIES: u32 = 0;
static mut WAITS: u32 = 0;

unsafe fn current() -> *mut Thread { THREAD }
unsafe fn map(_: usize, _: u64) -> *mut u8 { unreachable!() }
unsafe fn wake(_: &AtomicU32, _: u32) { unreachable!() }
fn valid_time(_: &[i64; 2]) -> bool { unreachable!() }

unsafe fn deadline_wait(seq: &AtomicU32, value: u32, _: *const i64, _: i32) -> i32 {
    assert_eq!((*LOCK).gate.0.load(Relaxed), 0);
    assert_eq!((*LOCK).readers, 1);
    assert_eq!((*LOCK).writers_waiting, 1);
    assert!(!(*LOCK).writers.is_null());
    assert_eq!(seq.load(Relaxed), value);
    // Run the other thread's release at the point the writer would park.
    (*LOCK).readers = 0;
    seq.fetch_add(1, Release);
    WAITS += 1;
    0
}

#[test]
fn contended_write_lock_does_not_query_scheduling_policy() {
    let mut thread = Thread {
        id: AtomicU32::new(3),
        rwlock_priority: AtomicU32::new(4),
        reads: null_mut(),
    };
    let mut lock = Rwlock {
        gate: Lock::new(),
        readers: 1,
        writer: 0,
        writers_waiting: 0,
        writers: null_mut(),
        sequence: AtomicU32::new(0),
    };
    unsafe {
        THREAD = &mut thread;
        LOCK = &mut lock;
        let (waits, queries) = (WAITS, POLICY_QUERIES);
        assert_eq!(pthread_rwlock_wrlock(LOCK.cast()), 0);
        let waits = WAITS - waits;
        assert_eq!(waits, 1);
        assert_eq!(lock.writer, 3);
        assert_eq!(lock.writers_waiting, 0);
        assert!(lock.writers.is_null());
        let queries = POLICY_QUERIES - queries;
        assert_eq!(queries, 0,"the queued writer queried kernel scheduling policy");
    }
}

#[test]
fn stale_priority_is_queried_once_per_thread() {
    let mut thread = Thread {
        id: AtomicU32::new(3),
        rwlock_priority: AtomicU32::new(UNKNOWN_PRIORITY | 7),
        reads: null_mut(),
    };
    let mut lock = Rwlock {
        gate: Lock::new(),
        readers: 1,
        writer: 0,
        writers_waiting: 0,
        writers: null_mut(),
        sequence: AtomicU32::new(0),
    };
    unsafe {
        THREAD = &mut thread;
        LOCK = &mut lock;
        let before = POLICY_QUERIES;
        assert_eq!(pthread_rwlock_wrlock(LOCK.cast()), 0);
        let first = POLICY_QUERIES - before;
        // The mock kernel reports SCHED_FIFO priority 4.
        assert_eq!(first, 2);
        assert_eq!(thread.rwlock_priority.load(Relaxed), 4);
        lock.writer = 0;
        lock.readers = 1;
        assert_eq!(pthread_rwlock_wrlock(LOCK.cast()), 0);
        let second = POLICY_QUERIES - before - first;
        assert_eq!(second, 0, "the cached priority was queried again");
    }
}
"""


def main():
    pthread = PTHREAD.read_text()
    start = pthread.index("#[repr(C)]\n#[derive(Clone, Copy)]\nstruct ReadHold")
    end = pthread.index('#[no_mangle]\npub unsafe extern "C" fn pthread_rwlock_unlock', start)
    with tempfile.TemporaryDirectory(prefix="libc-rwlock-") as tmp:
        source = Path(tmp) / "rwlock.rs"
        binary = Path(tmp) / "rwlock"
        # The handoff is mocked above. The complete acquire and queue paths
        # below are the same functions linked into libc on both architectures.
        source.write_text(HARNESS + pthread[start:end])
        subprocess.run(
            [os.environ.get("RUSTC", "rustc"), "--edition=2021", "--test", "-Dwarnings",
             str(source), "-o", str(binary)],
            cwd=LIBC, check=True,
        )
        # The cases share the mock kernel's counters.
        return subprocess.run([str(binary), "--test-threads=1"], check=False).returncode


if __name__ == "__main__":
    raise SystemExit(main())
