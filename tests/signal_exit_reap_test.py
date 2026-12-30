"""Drive the kernel's signal exit decision against both wait/cleanup orders, and
the queue of exits that the fault-exit thread runs."""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


def item(source, signature):
    start = source.index(signature)
    end = '\n' + signature[:len(signature) - len(signature.lstrip())] + '}'
    return source[start:source.index(end, start) + len(end)]


QUEUE_MODEL = r'''
#![allow(dead_code)]
extern crate alloc;
extern crate self as spin;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static REFUSE: Cell<bool> = const { Cell::new(false) };
    static LEVELS: Cell<usize> = const { Cell::new(0) };
    static RAN: RefCell<Vec<(u64, i32)>> = const { RefCell::new(Vec::new()) };
}
struct Heap;
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.get() { core::ptr::null_mut() } else { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) { System.dealloc(at, layout) }
}
#[global_allocator]
static HEAP: Heap = Heap;

pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}
macro_rules! trace_count { ($($argument:tt)*) => {}; }
pub(crate) use trace_count;
fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }
fn wake_fault_exit_daemon() {}
mod scheduler { pub const MAX_CPUS: usize = 8; }
mod task {
    pub mod fallible {
        #[derive(Debug)] pub struct NoMemory;
        pub fn keep_queue_room<T>(_: &mut std::collections::VecDeque<T>, _: usize) -> bool { true }
    }
    pub mod park {
        pub struct Braked;
        impl Braked { pub fn new() -> Self { crate::LEVELS.set(crate::LEVELS.get() + 1); Self } }
        impl Drop for Braked { fn drop(&mut self) { crate::LEVELS.set(crate::LEVELS.get() - 1); } }
    }
}
mod arch_impl { pub mod aarch64 { pub mod percpu {
    pub struct Aarch64PerCpu;
    impl Aarch64PerCpu { pub fn cpu_id() -> u64 { 0 } }
} } }
#[derive(Clone, Copy)]
pub struct Pid(u64);
impl Pid { fn as_u64(self) -> u64 { self.0 } }
mod process {
    pub struct Manager;
    impl Manager { pub fn find_process_by_thread(&self, tid: u64) -> Option<(crate::Pid, ())> { Some((crate::Pid(tid), ())) } }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut Manager) -> R) -> Option<R> { Some(f(&mut Manager)) }
}
mod tracing { pub mod providers { pub mod process { pub fn trace_process_exit(_: u16, _: u16) {} } } }
mod signal {
    pub mod constants { pub const SIGSEGV: u32 = 11; }
    pub mod delivery { pub fn terminate_thread_group_peers(_: crate::Pid, _: i32) { assert_eq!(crate::LEVELS.get(), 1); } }
}
mod syscall { pub mod thread_end { pub fn settle_ended(_: crate::Pid) {} } }
struct ProcessScheduler;
impl ProcessScheduler {
    // Closes descriptors, whose locks a system call takes with interrupts masked.
    fn handle_thread_exit(tid: u64, exit_code: i32) {
        assert_eq!(LEVELS.get(), 1, "the exit can be switched away with a pipe's lock held");
        RAN.with_borrow_mut(|ran| ran.push((tid, exit_code)));
    }
}
@QUEUE@
@EXITS@

#[test]
fn every_exit_runs_once_without_memory() {
    const THREADS: u64 = 300;
    RAN.with_borrow_mut(|ran| ran.reserve(2 * THREADS as usize));
    reserve_fault_exit_room(THREADS as usize).unwrap();
    REFUSE.set(true);
    // The room comes back: a second generation of threads needs no more.
    for first in [1, 1 + THREADS] {
        for tid in first..first + THREADS { defer_fault_exit(tid, -7); }
        // A second fault exit for a thread that waits in the overflow list.
        defer_fault_exit(first + THREADS - 1, -7);
        assert!(fault_exits_pending());
        drain_deferred_fault_sigsegv_exits();
        assert!(!fault_exits_pending());
        assert_eq!(LEVELS.get(), 0);
    }
    REFUSE.set(false);
    let expected: Vec<_> = (1..=2 * THREADS).map(|tid| (tid, -7)).collect();
    assert_eq!(RAN.take(), expected);
}
'''


class SignalExitReap(unittest.TestCase):
    def test_deferred_signal_exit_releases_all_row_resources(self):
        signal = (ROOT / 'kernel/src/signal/delivery.rs').read_text()
        process = (ROOT / 'kernel/src/process/process.rs').read_text()
        manager = (ROOT / 'kernel/src/process/manager.rs').read_text()
        lookup = item(manager, '    pub fn find_process_by_thread(').removesuffix(
            '\n    }'
        ).rsplit('self.processes', 1)[1]
        model = r'''
use std::cell::Cell;
use std::rc::Rc;

extern crate self as log;
macro_rules! debug { ($($argument:tt)*) => {}; }
pub(crate) use debug;
macro_rules! trace_count { ($($argument:tt)*) => {}; }
pub(crate) use trace_count;

type ProcessId = u64;
struct Thread { id: u64 }
impl Thread { fn id(&self) -> u64 { self.id } }
#[derive(Default)]
struct ThreadSignals { row_reaped: core::sync::atomic::AtomicBool }
#[derive(Default)]
struct SignalState { thread: ThreadSignals }
struct Process {
    main_thread: Option<Thread>,
    signals: SignalState,
    terminated: bool,
    reaped: Option<(ProcessId, i32)>,
    dirs: Option<(Rc<()>, Rc<()>)>,
    files: Option<Rc<()>>,
    mappings: Option<Rc<()>>,
    free_gaps: Option<Rc<()>>,
}
impl Process {
    fn is_terminated(&self) -> bool { self.terminated }
    fn is_tombstone(&self) -> bool { self.reaped.is_some() }
    fn terminate(&mut self, _: i32) {
        self.files.take();
        self.terminated = true;
    }
    @CLAIM_REAP@
}

enum SignalDefaultAction { Terminate, CoreDump, Stop, Continue, Ignore }
fn default_action(sig: u32) -> SignalDefaultAction {
    match sig {
        15 => SignalDefaultAction::Terminate,
        11 => SignalDefaultAction::CoreDump,
        19 => SignalDefaultAction::Stop,
        18 => SignalDefaultAction::Continue,
        _ => SignalDefaultAction::Ignore,
    }
}
type ParentNotification = ();
fn notify_parent_of_termination(_: &Process) -> Option<ParentNotification> { Some(()) }
@FATAL_EXIT_CODE@
fn signal_death_exit_code(_: &Process, sig: u32) -> i32 { fatal_exit_code(sig).unwrap() }
mod ipc { pub mod sysv { pub fn row_dying_locked(_: &mut crate::Process) {} } }
mod task {
    pub mod scheduler { pub fn terminate_thread(_: u64) {} }
    pub mod process_task {
        pub fn defer_fault_exit(_: u64, code: i32) { crate::QUEUED.set(Some(code)); }
    }
}
thread_local! {
    static QUEUED: Cell<Option<i32>> = const { Cell::new(None) };
}
@RESULT@
@DELIVER@

fn clean_up(processes: &mut [(ProcessId, Process)], thread_id: u64) {
    // Use the worker's thread lookup predicate. The effects below model
    // handle_thread_exit's cwd/root release, fd close and address space retirement.
    let pid = processes @LOOKUP@ .map(|(pid, _)| pid);
    if let Some(pid) = pid {
        let process = &mut processes.iter_mut().find(|(id, _)| id == &pid).unwrap().1;
        process.dirs.take();
        process.files.take();
        process.mappings.take();
        process.free_gaps.take();
        process.terminated = true;
    }
}

#[test]
fn both_orderings_release_every_resource() {
    let mut failures = vec![];
    for (sig, status) in [(15, -15), (11, -11)] {
        for reap_first in [false, true] {
            let resources = ["cwd", "root", "open files", "mappings", "free-gap index"];
            let [cwd, root, files, mappings, free_gaps] = resources.map(|_| Rc::new(()));
            let refs = [&cwd, &root, &files, &mappings, &free_gaps].map(Rc::downgrade);
            let mut rows = [(2, Process {
                main_thread: Some(Thread { id: 3 }), signals: SignalState::default(),
                terminated: false, reaped: None,
                dirs: Some((cwd, root)), files: Some(files),
                mappings: Some(mappings), free_gaps: Some(free_gaps),
            })];
            deliver_default_action(&mut rows[0].1, sig);
            if reap_first { rows[0].1.claim_reap(1, status); }
            assert_eq!(QUEUED.take(), Some(status), "the deferred worker must receive the exit");
            clean_up(&mut rows, 3);
            if rows[0].1.reaped.is_none() { assert!(rows[0].1.claim_reap(1, status)); }
            assert!(!rows[0].1.claim_reap(1, status));
            let held: Vec<_> = resources.into_iter().zip(refs)
                .filter_map(|(name, held)| held.upgrade().is_some().then_some(name)).collect();
            if !held.is_empty() {
                failures.push(format!("signal={sig} reap_first={reap_first}: {held:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "row retained resources: {}", failures.join("\n"));
}
'''
        for marker, source in {
            'CLAIM_REAP': item(process, '    pub(crate) fn claim_reap('),
            'LOOKUP': lookup,
            'FATAL_EXIT_CODE': item(signal, 'pub fn fatal_exit_code('),
            'RESULT': item(signal, 'pub enum DeliverResult'),
            'DELIVER': item(signal, 'fn deliver_default_action('),
        }.items():
            model = model.replace(f'@{marker}@', source)
        for arch, other in (('aarch64', 'x86_64'), ('x86_64', 'aarch64')):
            with self.subTest(arch=arch):
                run_rust(self, model.replace(f'target_arch = "{arch}"', 'all()').replace(
                    f'target_arch = "{other}"', 'any()'
                ))


    def test_no_fault_exit_is_lost_or_switched_away(self):
        """The queue of deferred fault exits, compiled from the kernel, with a
        heap that refuses once the threads are admitted. A caller ends the
        thread whatever becomes of the exit, so a lost one leaves a parent
        waiting for ever."""
        source = (ROOT / 'kernel/src/task/process_task.rs').read_text()
        start = source.index('const DEFERRED_FAULT_EXIT_SLOTS')
        queue = source[start:source.index('/// Wake the fault-exit thread', start)]
        start = source.index('const FAULT_EXIT_STATUS_SHIFT')
        exits = source[start:source.index('/// The kernel thread that runs deferred fault exits', start)]
        model = QUEUE_MODEL.replace('@QUEUE@', queue).replace('@EXITS@', exits)
        for other in ('aarch64', 'x86_64'):
            model = model.replace(f'target_arch = "{other}"', 'all()' if other == 'aarch64' else 'any()')
        run_rust(self, model)


if __name__ == '__main__':
    unittest.main()
