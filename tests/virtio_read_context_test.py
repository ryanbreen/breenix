#!/usr/bin/env python3
"""E24 ledger 520(r): force pending SIGKILL during an ARM request-gate wait.

Compile the production gate, kill-custody atomic transitions and no-sleep
predicate. Since E2.4 the gate waits on `park::wait`, whose publication is the
scheduler's `block_current_for_io_publish`; the park double applies that
predicate at publication, and the device owner releases the gate at the
modeled park, without a timing race.
"""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from virtio_read_cause_test import block, ROOT


def function(source, name):
    return block(source, source.index('fn ' + name + '('))


class VirtioReadContext(unittest.TestCase):
    def test_pending_kill_does_not_become_device_read_failure(self):
        source = (ROOT / 'kernel/src/drivers/virtio/block_mmio.rs').read_text()
        thread = (ROOT / 'kernel/src/task/thread.rs').read_text()
        gate = '\n'.join(block(source, source.index(head)) for head in (
            'struct BlockMmioRequestGate', "struct BlockMmioRequestGuard<'a>",
            'impl BlockMmioRequestGate', "impl BlockMmioRequestGuard<'_>",
            "impl Drop for BlockMmioRequestGuard<'_>"))
        constants = '\n'.join(re.findall(r'const (?:KILL_CLAIMED|KILL_PENDING|CUSTODY_COUNT):[^;]+;', thread))
        predicate = function(thread, 'must_not_sleep')
        custody = function(thread, 'try_enter') + function(thread, 'empty')
        custody_drop = block(thread, thread.index('impl Drop for KillCustody'))
        errors = '\n'.join(re.findall(
            r'const (?:NOT_SLEEPABLE_ERROR|EARLY_BOOT_BUSY_ERROR|PUBLICATION_REFUSED_ERROR): &str = [^;]+;', source))
        self.assertEqual(errors.count('const '), 3, 'the gate error constants moved')
        # The gate reports a refused waiter with the read-failure module's
        # reason (94d7d2bfa, #3384 review).
        failure = (ROOT / 'kernel/src/block/read_failure.rs').read_text()
        waiter = re.search(r'pub const WAITER_NO_MEMORY: &str = [^;]+;', failure)
        self.assertIsNotNone(waiter, 'WAITER_NO_MEMORY moved')
        errors += '\n' + waiter.group(0)
        killed = re.search(r'pub const KILLED_ERROR: &str = [^;]+;', failure)
        self.assertIsNotNone(killed, 'KILLED_ERROR moved')
        errors += '\nmod block { pub mod read_failure { ' + killed.group(0) + ' } }'
        # The model's refusal is the production scheduler's actual predicate,
        # reached from park's publication: `refuses_block`, which applies
        # `must_not_sleep` to a thread that is not terminated (DEV-141(2)(4)).
        scheduler = (ROOT / 'kernel/src/task/scheduler.rs').read_text()
        self.assertIn('if thread.refuses_block()', function(scheduler, 'block_current_for_io_publish'))
        self.assertIn('self.must_not_sleep()', function(thread, 'refuses_block'))
        waitqueue = (ROOT / 'kernel/src/task/waitqueue.rs').read_text()
        self.assertIn('publish_unless(', function(waitqueue, 'publish_blocked'))
        self.assertIn('block_current_for_io_publish', function(waitqueue, 'publish_unless'))
        harness = r'''
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
#[path = "@LINE@"] pub mod line;
mod sync { pub use crate::line; }
#[path = "@BLK_QUEUE@"] mod blk_queue;
use blk_queue::{request_type, RangeTable, Request};
use line::Place;
use std::pin::{pin, Pin};
const MAX_ADMITTED: usize = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum IoContext { Sleepable, EarlyBoot }
const BLOCK_MMIO_WEDGED_ERROR: &str = "Block MMIO device wedged after an abandoned request";
mod spin {
    pub struct Mutex<T>(std::sync::Mutex<T>);
    impl<T> Mutex<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }
struct AdmissionWait;
impl AdmissionWait {
    const fn new() -> Self { Self }
    fn wait(&self, _: Option<&KillCustody>, _: impl FnOnce() -> bool) -> bool { panic!("the read used write admission") }
    fn wake_all(&self) {}
}
static THREAD: Thread = Thread { kill_custody: AtomicU64::new(1) };
struct Thread { kill_custody: AtomicU64 }
impl Thread { @PREDICATE@ }
@CUSTODY_STRUCT@
impl KillCustody { @CUSTODY@ }
@CUSTODY_DROP@
mod per_cpu {
    pub fn current_thread() -> Option<&'static crate::Thread> { Some(&crate::THREAD) }
    pub fn context_count() -> u32 { 1 }
}
use per_cpu as per_cpu_aarch64;
mod arch_impl { pub mod aarch64 { pub mod timer_interrupt {
    pub fn is_initialized() -> bool { true }
} } }
mod task {
    pub mod thread {
        pub type KillCustody = crate::KillCustody;
        #[derive(PartialEq, Eq)] pub enum ThreadState { BlockedOnIO }
    }
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(73) } }
    pub mod park {
        pub use crate::IoContext;
        #[derive(Debug)] pub enum WaitEnd { Condition, Woken, Killed, NoMemory }
        pub enum WaitMode { Uninterruptible }
        pub fn io_context() -> Result<IoContext, ()> { Ok(IoContext::Sleepable) }
        /// park_core::wait's order: the condition under the queue, then
        /// publication, which the scheduler refuses when the thread must not
        /// sleep, then the sleep.
        pub fn wait(_: &crate::WaitQueue, mut done: impl FnMut() -> bool, _: Option<u64>, _: WaitMode)
            -> Result<WaitEnd, ()> {
            let mut parked = false;
            loop {
                if done() { return Ok(if parked { WaitEnd::Woken } else { WaitEnd::Condition }); }
                if crate::THREAD.must_not_sleep() { return Ok(WaitEnd::Killed); }
                crate::PARKS.fetch_add(1, crate::Ordering::Relaxed);
                parked = true;
                // Completion of the other owner's already-issued overlapping write.
                crate::GATE.release(crate::OWNER.load(crate::Ordering::Relaxed));
            }
        }
    }
}
struct WaitQueue;
impl WaitQueue {
    const fn new() -> Self { Self }
    fn notify_all(&self) {}
    fn try_notify_from_irq(&self, _: u32) -> u32 { 0 }
}
// The model's gate is not one of REQUEST_GATES, so it has no started writes.
const MAX_BLOCK_DEVICES: usize = 1;
static REQUEST_GATES: [BlockMmioRequestGate; MAX_BLOCK_DEVICES] = [const { BlockMmioRequestGate::new() }; MAX_BLOCK_DEVICES];
fn release_returned_writes(_: usize) { unreachable!("the model's gate has no device") }
static PARKS: AtomicU32 = AtomicU32::new(0);
static OWNER: AtomicUsize = AtomicUsize::new(0);
static GATE: BlockMmioRequestGate = BlockMmioRequestGate::new();
fn main() {
    // A syscall has custody count 1. A concurrent SIGKILL marks it pending
    // while another request still owns the sectors this read covers. No
    // media failure occurs.
    THREAD.kill_custody.store(KILL_PENDING | 1, Ordering::Release);
    let owner = pin!(Place::new(Request { start: 0, end: 8, kind: request_type::OUT }));
    OWNER.store(GATE.attempt(owner.as_ref()).expect("the other owner's write"), Ordering::Relaxed);
    let place = pin!(Place::new(Request { start: 4, end: 12, kind: request_type::IN }));
    let result = GATE.admit(place.as_ref());
    let guard = match result {
        Ok(guard) => guard,
        Err(reason) => panic!("context refusal would latch metadata device-read: {reason}"),
    };
    assert_eq!(guard.io, IoContext::Sleepable);
    assert_eq!(PARKS.load(Ordering::Relaxed), 1);
    assert!(!THREAD.must_not_sleep(), "request ownership lost its nested custody");
    // The read is issued once only after the gate is acquired. The nested
    // guard also spans its completion wait. It changes no preemption count.
    assert_eq!(per_cpu::context_count(), 1);
    drop(guard);
    assert!(THREAD.must_not_sleep(), "SIGKILL was cleared rather than deferred");
    assert_eq!(THREAD.kill_custody.load(Ordering::Acquire), KILL_PENDING | 1);
    assert!(!GATE.is_busy(), "the read's range was not released");
}
'''.replace('@PREDICATE@', predicate).replace('@CUSTODY_DROP@', custody_drop).replace('@CUSTODY@', custody)
        harness = harness.replace('@CUSTODY_STRUCT@', block(thread, thread.index('pub struct KillCustody')))
        harness = harness.replace('@LINE@', str(ROOT / 'kernel/src/sync/line.rs'))
        harness = harness.replace('@BLK_QUEUE@', str(ROOT / 'kernel/src/drivers/virtio/blk_queue.rs'))
        # Unused production helpers and doubles are expected in this one-path model.
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'model.rs').write_text(constants + '\n' + errors + '\n' + gate + '\n' + harness)
            subprocess.run(['rustc', '--edition=2021', '-Adead_code',
                            str(path / 'model.rs'), '-o', str(path / 'model')], check=True, timeout=45)
            subprocess.run([str(path / 'model')], check=True, timeout=5)


if __name__ == '__main__':
    unittest.main()
