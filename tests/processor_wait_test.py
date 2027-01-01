"""The wait of a thread for a processor (`ThreadUsage::delays[0]`, which TASKSTATS reports)
begins when the thread becomes ready, and only then.

The code that changes a thread's state is compiled on the host from the tree, against a counter
that the cases move: `Thread::{set_ready, await_processor, set_load, block_timer_cpu,
update_timer_cpu}`, the clock of `Thread::set_running`, `ThreadSignals::{start_run, charge_run}`,
`ThreadUsage::dispatched`, and `usage::set_active`.
"""
from pathlib import Path
import re
import unittest

from arm64_lean_return_test import CONTEXT_SWITCH, SCHEDULER, THREAD, TYPES, item, read
from suite_collection_test import run_rust

USAGE = 'kernel/src/task/usage.rs'
RUN_QUEUES = 'kernel/src/task/scheduler/rq.rs'

MODEL = r'''
#![allow(dead_code)]
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

thread_local! { static NOW: Cell<u64> = const { Cell::new(0) }; }
fn at(ticks: u64) { NOW.with(|now| now.set(1_000 + ticks)); }

mod tsc {
    pub fn read_tsc() -> u64 { crate::NOW.with(|now| now.get()) }
    pub fn frequency_hz() -> u64 { 1_000_000_000 }
}
fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }

@CONSTS@

#[derive(Default)]
pub struct ThreadUsage {
    pub load: AtomicU64,
    pub blocked_out: AtomicBool,
    pub delays: [[AtomicU64; 2]; 4],
    pub ready_at: AtomicU64,
}
impl ThreadUsage {
@DISPATCHED@
}

#[derive(Default)]
pub struct ThreadSignals {
    pub usage: ThreadUsage,
    pub cpu_clock: AtomicU64,
    pub in_user: AtomicBool,
    kernel_mark: AtomicU64,
    kernel_charged: AtomicU64,
    charging: AtomicBool,
    pub user_ns: AtomicU64,
    pub system_ns: AtomicU64,
}
impl ThreadSignals {
@SIGNAL_METHODS@
}

mod usage {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// No sample of the load is due here.
    static DUE: (AtomicU64,) = (AtomicU64::new(u64::MAX),);
    fn past_due(word: u64, _: bool) -> u64 { word }
@SET_ACTIVE@
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadState { Running, Ready, Blocked, BlockedOnTimer, BlockedOnIO, Terminated }
use ThreadState::*;

#[derive(Default)]
pub struct CpuAccount { pub user_ns: AtomicU64, pub system_ns: AtomicU64 }
struct WaitSite;
impl WaitSite { fn clear(&self) {} }

pub struct Thread {
    signals: ThreadSignals,
    cpu_account: Option<CpuAccount>,
    wait_site: WaitSite,
    state: ThreadState,
    uninterruptible_io: bool,
}

impl Thread {
@THREAD_METHODS@

    fn account_mode(&self, _: bool) {}

    /// It runs from `ticks` on, by the statements of `Thread::set_running` that concern a clock.
    fn runs(&mut self, ticks: u64) {
        at(ticks);
        self.signals.usage.blocked_out.store(false, Ordering::Relaxed);
        self.set_load(true);
        self.state = Running;
@SET_RUNNING_CLOCK@
    }

    /// It stops at `ticks` for what `state` says.
    fn blocks(&mut self, ticks: u64, state: ThreadState) {
        at(ticks);
        self.block_timer_cpu();
        self.state = state;
    }

    fn ready(&mut self, ticks: u64) {
        at(ticks);
        self.set_ready();
    }

    /// The waits for a processor up to now, and their ticks.
    fn waited(&self) -> [u64; 2] {
        self.signals.usage.delays[0].each_ref().map(|n| n.load(Ordering::Relaxed))
    }
}

fn running() -> Thread {
    let mut thread = Thread {
        signals: ThreadSignals::default(), cpu_account: None, wait_site: WaitSite, state: Ready, uninterruptible_io: false,
    };
    thread.runs(0);
    thread
}

#[test]
fn a_wait_for_anything_else_is_no_wait_for_a_processor() {
    // A disk, for which the thread stays a load, a pipe, a timer, and a stop by a signal.
    for (state, disk) in [(BlockedOnIO, true), (BlockedOnIO, false), (BlockedOnTimer, false), (Blocked, false)] {
        for wakes in [Thread::set_ready as fn(&mut Thread), |thread| { thread.state = Ready; thread.await_processor() }] {
            let mut thread = running();
            thread.uninterruptible_io = disk;
            thread.blocks(100, state);
            at(5_000);
            wakes(&mut thread);
            thread.uninterruptible_io = false;
            thread.runs(5_000);
            assert_eq!(thread.waited()[1], 0, "{state:?}, disk {disk}");
            // One that runs again without having been ready, as one whose wait was over before it
            // gave up its processor.
            thread.blocks(5_100, state);
            thread.runs(9_000);
            assert_eq!(thread.waited(), [1, 0], "{state:?}, disk {disk}");
        }
    }
}

#[test]
fn a_queue_behind_another_thread_gives_its_length() {
    let mut thread = running();
    // Another takes its turn for 50.
    thread.ready(100);
    thread.runs(150);
    assert_eq!(thread.waited(), [1, 50]);
    // It wakes behind one that runs for 30 more. Nobody restarts its wait.
    thread.blocks(200, BlockedOnIO);
    thread.ready(1_000);
    thread.ready(1_020);
    thread.runs(1_030);
    assert_eq!(thread.waited(), [2, 80]);
    // A signal stops it in the queue, and lets it go on behind one that runs for 7.
    thread.ready(1_100);
    thread.blocks(1_110, Blocked);
    thread.ready(6_000);
    thread.runs(6_007);
    assert_eq!(thread.waited(), [3, 87]);
}
'''


class ProcessorWait(unittest.TestCase):
    def test_waits_begin_when_a_thread_becomes_ready(self):
        thread, types, usage = read(THREAD), read(TYPES), read(USAGE)
        set_running = item(thread, '    pub fn set_running(&mut self) {')
        start = 'crate::arch_without_interrupts(|| self.signals.start_run(false));'
        parts = {
            '@CONSTS@': re.search(r'^const KERNEL_OPEN: u64 = [^;]*;$', types, re.M).group(),
            '@DISPATCHED@': item(types, '    fn dispatched(&self, now: u64) {'),
            '@SIGNAL_METHODS@': '\n'.join(item(types, signature) for signature in (
                '    fn open_kernel_stretch(', '    fn kernel_ticks_at(', '    fn begin_charge(', '    fn end_charge(',
                '    pub(crate) fn start_run(', '    pub(crate) fn charge_run(', '    fn ticks_ns(')),
            '@SET_ACTIVE@': item(usage, 'pub fn set_active('),
            '@THREAD_METHODS@': '\n'.join(item(thread, signature) for signature in (
                '    fn update_timer_cpu(&self, stop: bool) {', '    pub fn stop_timer_cpu(&self) {',
                '    pub fn set_load(&self, active: bool) {', '    pub fn await_processor(&self) {',
                '    pub fn block_timer_cpu(&self) {', '    pub fn set_ready(&mut self) {')),
            '@SET_RUNNING_CLOCK@': set_running[set_running.index(start):set_running.rindex('}')],
        }
        code = MODEL
        for name, text in parts.items():
            code = code.replace(name, text)
        for path in ('crate::time::tsc::', 'super::usage::', 'crate::signal::types::ThreadUsage'):
            code = code.replace(path, {'crate::time::tsc::': 'crate::tsc::', 'super::usage::': 'usage::'}.get(
                path, 'crate::ThreadUsage'))
        run_rust(self, code)

    def test_who_makes_a_thread_ready_by_hand_says_so(self):
        """Each store of `Ready` beside `set_ready` is followed by `await_processor`."""
        for path in (SCHEDULER, RUN_QUEUES, CONTEXT_SWITCH):
            source = read(path)
            stores = list(re.finditer(r'(\w+)\.state = (?:\w+::)*ThreadState::Ready;', source))
            self.assertTrue(stores, path)
            for store in stores:
                line = source.count('\n', 0, store.start()) + 1
                self.assertIn(f'{store[1]}.await_processor();', source[store.end():store.end() + 300], f'{path}:{line}')


if __name__ == '__main__':
    unittest.main()
