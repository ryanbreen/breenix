#!/usr/bin/env python3
"""DEV-141(2)(4), DEV-144(2)(b): a thread a kill has terminated is never published blocked.

Phase 2's threads suite ended with a reclaim receipt queued for 5 s and three
32-page kernel stacks held (failure 4 of
~/Library/Caches/fastr-rollout/2026-12-01/phase2-report-2.md). The serial of
that boot names the cause: three threads of the process `signals/sigkill-threads`
SIGKILLed were dispatched in kernel mode during the terminals suite, two suites
later, and found their row gone (`[TTBR_GONE_K] tid=15498`, 15500, 15501). They
had outlived their process's exit, blocked, not terminated.

The interleaving, on two CPUs:
  1. a kill claims the victim while it runs in user mode (`claim_for_kill`);
  2. the kill terminates it (`set_terminated`) while it still runs on its CPU;
  3. before the exit kick reaches that CPU, the victim enters a syscall, finds
     itself claimed and parks for the termination to switch it away
     (`park_core::enter_syscall`, the `KILL_CLAIM_WITHDRAWN` wait). The park's
     publication, `block_current_for_io_publish`, wrote `BlockedOnIO` over
     `Terminated`.
The claim is never withdrawn, so nothing wakes that wait but another kill's
withdrawal somewhere in the system. Until then the thread is a live,
non-terminated thread: its kernel stack stays allocated (the scheduler reaps
terminated threads only), and its cached page-table root keeps its process's
reclaim receipt blocked (`any_cached_ttbr0_matches` skips terminated threads
only).

This test compiles the production code of each step out of
kernel/src/task/thread.rs and kernel/src/task/scheduler.rs against stand-in
`Thread` and `Scheduler` types holding the fields that code reads, and drives
the steps in that fixed order on one host thread. Two controls keep it honest: a
live thread still blocks and still holds its receipt, and a thread a SIGKILL is
pending for is still refused. A source check requires every block primitive of
the current thread, on both architectures, to apply the same refusal.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


def function(source, name):
    return block(source, "fn " + name + "(")


thread_rs = (ROOT / "kernel/src/task/thread.rs").read_text()
scheduler_rs = (ROOT / "kernel/src/task/scheduler.rs").read_text()
rq_rs = (ROOT / "kernel/src/task/scheduler/rq.rs").read_text()

# The block primitives that publish the current thread blocked. Each must
# refuse a terminated thread the way the one this test drives does.
PRIMITIVES = [
    (scheduler_rs, "block_current_inner"),
    (scheduler_rs, "block_current_for_signal_with_context"),
    (scheduler_rs, "block_current_for_child_exit"),
    (scheduler_rs, "block_current_for_timer"),
    (scheduler_rs, "block_current_for_io_publish"),
    (scheduler_rs, "block_current_for_compositor"),
    (rq_rs, "block_current"),
]
def definitions(source, name):
    """Every definition of `fn name(`: CurrentSched's wrappers share the names."""
    marker, start, found = "fn " + name + "(", 0, []
    while (at := source.find(marker, start)) >= 0:
        found.append(block(source[at:], marker))
        start = at + len(marker)
    return found


missing = []
for source, name in PRIMITIVES:
    # The definition that writes the blocked state; a wrapper delegates to one.
    publishing = [body for body in definitions(source, name) if re.search(r"state = ThreadState::Blocked", body)]
    if not publishing:
        sys.exit(f"{name} no longer publishes a blocked state; revisit this test")
    if any("refuses_block()" not in body for body in publishing):
        missing.append(name)

constants = "\n".join(re.findall(r"const (?:KILL_CLAIMED|KILL_PENDING|CUSTODY_COUNT):[^;]+;", thread_rs))
state_enum = "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n" + block(thread_rs, "pub enum ThreadState {")
# A tree without the refusal predicate still runs the interleaving, through
# whatever its publication checks, so the behavior is measured either way.
names = ["claim_for_kill", "mark_kill_pending", "must_not_sleep", "set_terminated", "set_copy_terminated"]
if "fn refuses_block(" in thread_rs:
    names.append("refuses_block")
thread_fns = [function(thread_rs, name) for name in names]
publish = function(scheduler_rs, "block_current_for_io_publish").replace(
    "super::lockup::site_pc()", "crate::lockup::site_pc()")
cached = block(scheduler_rs, "fn any_cached_ttbr0_matches<")
# The reaper frees a thread's kernel stack only once the thread reads Terminated.
reap = function(scheduler_rs, "reclaim_terminated_threads")
if "thread.state != ThreadState::Terminated" not in reap:
    sys.exit("Scheduler::reclaim_terminated_threads no longer keys on Terminated; revisit this test")

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs)]
use core::cmp::Reverse;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const MAX_CPUS: usize = 4;
@@CONSTANTS@@

@@STATE@@

/// No thread here is stalled for a disk or for memory.
mod pressure { pub fn ended(_: &()) {} }
#[derive(Default)]
pub struct Signals { usage: () }
mod time { pub fn get_cpu_ticks() -> u64 { 0 } }
mod lockup { pub fn site_pc() -> u64 { 0 } }
mod task { pub mod scheduler { pub fn note_thread_terminated(_: &crate::Thread) {} pub fn leave_to_reclaim() {} } }

pub struct TimerPopRecord { deadline_ns: u64 }
impl TimerPopRecord { fn armed(deadline_ns: u64) -> Self { Self { deadline_ns } } }
pub struct Wake { cpu: AtomicUsize, terminated: AtomicBool }
pub struct WaitSite;
impl WaitSite { fn clear(&self) {} }

pub struct Thread {
    id: u64,
    pub state: ThreadState,
    pub wake: Option<Wake>,
    pub kill_custody: AtomicU64,
    pub wait_site: WaitSite,
    pub realtime_sleep: bool,
    pub wake_time_ns: Option<u64>,
    pub timer_pop: Option<TimerPopRecord>,
    pub blocked_in_syscall: bool,
    pub owner_pid: Option<u64>,
    pub cached_ttbr0: u64,
    signals: Signals,
}

impl Thread {
    fn new(id: u64, owner_pid: u64, root: u64) -> Self {
        Self {
            id,
            state: ThreadState::Running,
            wake: Some(Wake { cpu: AtomicUsize::new(0), terminated: AtomicBool::new(false) }),
            kill_custody: AtomicU64::new(0),
            wait_site: WaitSite,
            realtime_sleep: false,
            wake_time_ns: None,
            timer_pop: None,
            blocked_in_syscall: false,
            owner_pid: Some(owner_pid),
            cached_ttbr0: root,
            signals: Signals::default(),
        }
    }
    fn id(&self) -> u64 { self.id }
    fn charge_cpu(&mut self, _now: u64) {}
    fn stop_timer_cpu(&mut self) {}
    fn set_load(&mut self, _active: bool) {}
    fn block_timer_cpu(&mut self) {}
    fn publish_wait(&mut self, _pc: u64, _queue: u64) {}
}

impl Thread {
@@THREAD_FNS@@
}

struct CpuState { current_thread: Option<u64> }

pub struct Scheduler {
    cpu_state: [CpuState; MAX_CPUS],
    threads: Vec<Box<Thread>>,
    per_cpu_queues: [VecDeque<u64>; MAX_CPUS],
    deadlines: Vec<(usize, Reverse<(u64, u64)>)>,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            cpu_state: core::array::from_fn(|_| CpuState { current_thread: None }),
            threads: Vec::new(),
            per_cpu_queues: core::array::from_fn(|_| VecDeque::new()),
            deadlines: Vec::new(),
        }
    }
    /// The host thread is CPU 0: the victim's CPU.
    fn current_cpu_id() -> usize { 0 }
    fn get_thread_mut(&mut self, id: u64) -> Option<&mut Thread> {
        self.threads.iter_mut().find(|thread| thread.id == id).map(|thread| &mut **thread)
    }
    fn get_thread(&self, id: u64) -> Option<&Thread> {
        self.threads.iter().find(|thread| thread.id == id).map(|thread| &**thread)
    }
    fn push_deadline(&mut self, cpu: usize, entry: Reverse<(u64, u64)>) { self.deadlines.push((cpu, entry)); }
    fn publish_timer_deadline(&mut self) {}
}

impl Scheduler {
@@PUBLISH@@

@@CACHED@@
}

const ROOT: u64 = 0x4_5000_0000;
const VICTIM: u64 = 15498;
const OWNER: u64 = 13025;

/// The victim running on CPU 0, in user mode, with its process's root cached.
fn running_victim() -> Scheduler {
    let mut sched = Scheduler::new();
    sched.threads.push(Box::new(Thread::new(VICTIM, OWNER, ROOT)));
    sched.cpu_state[0].current_thread = Some(VICTIM);
    sched
}

/// The victim's park publication: `park_core::wait` on the claim queue reaches
/// it through `waitqueue::publish_blocked`.
fn publish_park(sched: &mut Scheduler) -> Option<u64> {
    #[cfg(target_arch = "aarch64")]
    { sched.block_current_for_io_publish(None, 7) }
    #[cfg(not(target_arch = "aarch64"))]
    { sched.block_current_for_io_publish(None) }
}

fn receipt_blocked(sched: &Scheduler) -> bool {
    sched.any_cached_ttbr0_matches(|cached| cached == ROOT)
}

#[test]
fn a_terminated_victim_parking_stays_terminated() {
    let mut sched = running_victim();
    // 1. A kill on another CPU claims the victim, in user mode with no section open.
    assert!(sched.get_thread(VICTIM).unwrap().claim_for_kill(), "the kill could not claim a thread in user mode");
    // 2. The kill terminates it while it still runs here.
    sched.get_thread_mut(VICTIM).unwrap().set_terminated();
    // 3. The victim enters a syscall: claimed, its custody does not open, and it parks.
    let claimed = sched.get_thread(VICTIM).unwrap().kill_custody.load(Ordering::Acquire) & KILL_CLAIMED != 0;
    assert!(claimed, "the victim is no longer claimed, so it would not park");
    let published = publish_park(&mut sched);
    let state = sched.get_thread(VICTIM).unwrap().state;
    assert_eq!(published, None, "a terminated thread was published blocked (state {state:?})");
    assert_eq!(state, ThreadState::Terminated, "the park overwrote Terminated");
    // The reaper can free its kernel stack, and its receipt is not held by it.
    assert!(!receipt_blocked(&sched), "the terminated victim still holds its process's reclaim receipt");
    assert!(sched.deadlines.is_empty() && sched.per_cpu_queues.iter().all(VecDeque::is_empty));
}

#[test]
fn a_live_thread_still_blocks_and_holds_its_receipt() {
    let mut sched = running_victim();
    assert_eq!(publish_park(&mut sched), Some(VICTIM), "an ordinary thread was refused its wait");
    assert_eq!(sched.get_thread(VICTIM).unwrap().state, ThreadState::BlockedOnIO);
    assert!(sched.get_thread(VICTIM).unwrap().blocked_in_syscall);
    assert!(receipt_blocked(&sched), "a live thread caching the root must hold the receipt");
}

#[test]
fn a_thread_with_a_pending_sigkill_is_still_refused() {
    let mut sched = running_victim();
    // Inside its syscall's own section, with SIGKILL left pending (a deferred kill).
    sched.get_thread(VICTIM).unwrap().kill_custody.store(1, Ordering::Release);
    sched.get_thread(VICTIM).unwrap().mark_kill_pending();
    assert_eq!(publish_park(&mut sched), None, "a thread a SIGKILL is pending for was put to sleep");
    assert_eq!(sched.get_thread(VICTIM).unwrap().state, ThreadState::Running);
}
'''

harness = (harness.replace("@@CONSTANTS@@", constants)
           .replace("@@STATE@@", state_enum)
           .replace("@@THREAD_FNS@@", "\n".join(thread_fns).replace("super::scheduler::pressure", "crate::pressure"))
           .replace("@@PUBLISH@@", publish)
           .replace("@@CACHED@@", cached))

with tempfile.TemporaryDirectory(prefix="breenix-terminated-block-") as tmp:
    test = Path(tmp) / "terminated_block.rs"
    test.write_text(harness)
    binary = Path(tmp) / "terminated_block"
    env = dict(os.environ, CARGO_BUILD_JOBS="4")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=env, check=True)
    behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

if missing:
    print("FAIL: these block primitives can publish a terminated current thread blocked "
          "(no Thread::refuses_block check): " + ", ".join(missing))
sys.exit(1 if behavior or missing else 0)
