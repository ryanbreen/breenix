"""The x86-64 thread index finds each thread, and reads little to do it.

`scheduler/rq/index.rs` is compiled whole. Thread IDs go round its table many
times, as on a machine that has started many programs, beside threads that
stay. Every lookup and every scan is compared with a plain map.
"""

import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r"""
extern crate alloc;

mod signal { #[derive(Default)] pub struct ThreadSignals; }
mod task {
    pub mod wake_inbox {
        pub struct WakeNode(pub u64);
        impl WakeNode {
            pub fn tid(&self) -> u64 { self.0 }
            pub fn close(&self) -> bool { false }
        }
    }
    pub mod thread {
        use std::sync::Arc;
        #[derive(Clone, Copy, PartialEq)]
        pub enum ThreadPrivilege { Kernel, User }
        pub struct ThreadWake { pub node: super::wake_inbox::WakeNode }
        pub struct Thread {
            pub id: u64,
            pub state: super::scheduler::ThreadState,
            pub privilege: ThreadPrivilege,
            pub cached_ttbr0: u64,
            pub owner_pid: Option<u64>,
            pub signal_timers: Option<Arc<u8>>,
            pub sched: super::scheduler::SchedPolicy,
            pub wake: Option<Arc<ThreadWake>>,
            pub signals: Box<crate::signal::ThreadSignals>,
        }
        impl Thread {
            pub fn id(&self) -> u64 { self.id }
            pub fn join_timers(&self) {}
        }
    }
    pub mod scheduler {
        pub use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
        /// The atomic of the slots' keys, which counts how often it is read.
        pub struct AtomicU64(std::sync::atomic::AtomicU64);
        thread_local! { pub static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
        impl AtomicU64 {
            pub const fn new(value: u64) -> Self { Self(std::sync::atomic::AtomicU64::new(value)) }
            pub fn load(&self, order: Ordering) -> u64 {
                READ.with(|read| read.set(read.get() + 1));
                self.0.load(order)
            }
        }
        impl std::ops::Deref for AtomicU64 {
            type Target = std::sync::atomic::AtomicU64;
            fn deref(&self) -> &Self::Target { &self.0 }
        }
        pub use super::thread::Thread;
        #[derive(Clone, Copy, PartialEq)]
        pub enum ThreadState { Ready, Terminated }
        #[derive(Clone, Copy)]
        pub struct SchedPolicy {
            pub policy: u8, pub priority: u8, pub inherited: u8, pub ceiling: u8,
            pub reset_on_fork: bool, pub pi_exited: bool,
        }
        impl SchedPolicy {
            pub const DEFAULT: Self = Self {
                policy: 0, priority: 0, inherited: 0, ceiling: 0, reset_on_fork: false, pi_exited: false,
            };
        }
        pub fn release_held_place(_: bool) {}
        pub mod rq {
            use super::*;
            mod index { @INDEX@ }
            use index::*;
            use std::collections::BTreeMap;
            use std::sync::Arc;
            use crate::task::{thread::{ThreadPrivilege, ThreadWake}, wake_inbox::WakeNode};

            fn thread(id: u64) -> Box<Thread> {
                Box::new(Thread {
                    id, state: ThreadState::Ready, privilege: ThreadPrivilege::User,
                    cached_ttbr0: id * 4096, owner_pid: Some(id), signal_timers: None,
                    sched: SchedPolicy::DEFAULT, wake: Some(Arc::new(ThreadWake { node: WakeNode(id) })),
                    signals: Default::default(),
                })
            }

            /// What a scan reads is what the map holds, and so is each slot.
            fn compare(threads: &BTreeMap<u64, Box<Thread>>) {
                let mut read: Vec<_> = slots_in_use().map(|slot| slot.key.load(Ordering::Acquire) - 1).collect();
                read.sort_unstable();
                assert_eq!(read, threads.keys().copied().collect::<Vec<_>>(), "a scan");
                for (&tid, thread) in threads {
                    let slot = find(tid).expect("a thread that is there");
                    assert!(std::ptr::eq(slot.thread.load(Ordering::Acquire), &**thread));
                    assert_eq!(slot.root.load(Ordering::Acquire), tid * 4096);
                }
            }

            /// How many slots a lookup of `tid` reads: `find` loads each one's key once.
            fn slots_read(tid: u64) -> usize {
                READ.with(|read| read.set(0));
                let _ = find(tid);
                READ.with(|read| read.get())
            }

            pub fn run() {
                let mut threads = BTreeMap::new();
                let mut add = |threads: &mut BTreeMap<_, _>, tid| {
                    let mut new = thread(tid);
                    insert(&mut new, 0);
                    threads.insert(tid, new);
                };
                // The kernel's threads, which stay.
                for tid in 0..60 { add(&mut threads, tid); }
                let mut random = 1u64;
                for tid in 60..20_000 {
                    assert!(find(tid).is_none(), "a thread that is not there yet");
                    add(&mut threads, tid);
                    random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    // Up to 40 programs at a time, which end in any order.
                    while threads.len() > 60 + (random >> 40) as usize % 40 {
                        let gone = *threads.keys().nth(60 + (random >> 33) as usize % (threads.len() - 60)).unwrap();
                        remove(gone);
                        assert!(find(gone).is_none(), "a thread that is gone");
                        threads.remove(&gone);
                    }
                    if tid % 97 == 0 { compare(&threads); }
                }
                compare(&threads);
                // Every slot has been used, so no lookup ends at an empty one.
                assert!(INDEX.iter().all(|slot| slot.key.load(Ordering::Acquire) != EMPTY));
                let absent = 1_000_000..1_000_000 + INDEX.len() as u64;
                let most = threads.keys().copied().chain(absent).map(slots_read).max().unwrap();
                assert!((1..=101).contains(&most), "a lookup reads {most} slots with no more than 100 threads");

                // A bomb: the table nearly full, and then empty of it again.
                for tid in 20_000..23_800 { add(&mut threads, tid); }
                compare(&threads);
                for tid in 20_000..23_800 { remove(tid); threads.remove(&tid); }
                compare(&threads);

                // Several processors at once, in the same part of the table.
                std::thread::scope(|scope| {
                    for cpu in 0..4u64 {
                        scope.spawn(move || for round in 0..5_000u64 {
                            let tid = 30_000 + (round % 8) * 4096 + cpu * 100_000 * 4096;
                            let mut new = thread(tid);
                            insert(&mut new, cpu as usize);
                            assert!(find(tid).is_some_and(|slot| std::ptr::eq(slot.thread.load(Ordering::Acquire), &*new)));
                            assert!(slots_in_use().any(|slot| slot.key.load(Ordering::Acquire) == tid + 1), "a scan misses a thread");
                            remove(tid);
                            assert!(find(tid).is_none());
                        });
                    }
                });
                compare(&threads);
            }
        }
    }
}
fn main() { task::scheduler::rq::run(); }
"""


class X86ThreadIndex(unittest.TestCase):
    def test_each_thread_is_found_and_a_scan_reads_those_that_are_there(self):
        index = (ROOT / "kernel/src/task/scheduler/rq/index.rs").read_text()
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "index.rs"
            path.write_text(HARNESS.replace("@INDEX@", index))
            subprocess.run(["rustc", "--edition=2021", "-O", "-C", "debug-assertions", "-A", "warnings",
                            "-o", folder + "/index", path], check=True)
            run = subprocess.run([folder + "/index"], capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
