#!/usr/bin/env python3
"""Run the production admission loop with controlled publication progress.

The normal host adapter compiles cfg(test), which drives commit_due inline
for a mount with no worker thread and would hide a self-wait in the kernel
worker. Compile the actual methods without cfg(test); the fixture's waits
reject a wait by the worker, which no publisher could end. Only the mount,
the dirty limit's pool and the device surroundings are modeled
(docs/plans/e3-page-cache.md 11.4, 11.5): the worker past the limit
publishes its own generation, a foreground writer waits for the limit's
progress and never publishes, with or without a worker running.
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def extract_method(source, name):
    start = source.index(f'    fn {name}(')
    brace = source.index('{', start)
    depth = 1
    end = brace + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


def admission():
    source = (ROOT / 'kernel/src/fs/breenfs/vfs.rs').read_text()
    return '\n'.join(extract_method(source, name) for name in (
        'mutation_admission_lock', 'foreground_lock', 'admit', 'worker_publish', 'is_worker',
    ))


class Admission(unittest.TestCase):
    def test_worker_publishes_before_waiting_for_dirty_room(self):
        harness = r'''
use std::cell::{Cell, RefCell, RefMut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
const BLOCK_SIZE: usize = 4096;
// limit 2048 pages, background 1024: today's 40 MiB host fixture.
const LIMIT: u64 = 2048;
const EPOCH: u64 = 17;
const CALLER: u64 = 1;
const EAGAIN: u64 = 11;
#[derive(Debug, PartialEq, Eq)] struct Errno(u64);
trait Wait {}
impl Wait for () {}
type MountGuard<'a, T> = RefMut<'a, T>;
struct Limits { limit: u64, background: u64 }
impl Limits {
    fn mount_background(&self, writers: u64) -> u64 { self.background / writers }
}
struct Progress { state: RefCell<Option<Rc<Lock<MountState<()>>>>>, worker: Cell<u64>, waits: Cell<usize> }
impl Progress {
    fn epoch(&self) -> u64 { EPOCH }
    fn wait(&self, observed: u64, deadline: Option<u64>) -> Result<(), Errno> {
        assert_ne!(self.worker.get(), CALLER, "the worker waited for its own generation");
        assert_eq!(observed, EPOCH);
        assert_eq!(deadline, None);
        // The worker's install releases the generation's pages.
        self.state.borrow().as_ref().unwrap().lock().dirty_bytes = 0;
        self.waits.set(self.waits.get() + 1);
        Ok(())
    }
}
struct Queue;
impl Queue { fn idle(&self) -> bool { true } }
struct Pool { progress: Progress, queue: Queue, charged: Cell<u64>, throttles: Cell<usize> }
impl Pool {
    fn limits(&self) -> Limits { Limits { limit: LIMIT, background: LIMIT / 2 } }
    fn writers(&self) -> u64 { 1 }
    fn try_charge(&self, _: &DirtyMount, pages: u64, limit: u64) -> bool {
        let fits = self.charged.get() + pages <= limit;
        if fits { self.charged.set(self.charged.get() + pages); }
        fits
    }
    // A mapped admission's no-check charge (E3-8b, docs/plans/e3-page-cache.md 11.5).
    fn charge_unchecked(&self, _: &DirtyMount, pages: u64) { self.charged.set(self.charged.get() + pages); }
    fn note_throttle(&self) { self.throttles.set(self.throttles.get() + 1); }
    fn ask_all(&self) {}
}
struct QueueTicket;
impl QueueTicket {
    fn enter(_: &'static Pool) -> Option<QueueTicket> { Some(QueueTicket) }
    fn turn(&self) -> bool { true }
    fn depart(self) {}
}
struct DirtyMount { pool: &'static Pool }
impl DirtyMount { fn pool(&self) -> &'static Pool { self.pool } }
struct MountState<W> {
    dirty_bytes: u64,
    dirty_in_flight: u64,
    dirty_charge: Rc<DirtyMount>,
    _wait: std::marker::PhantomData<W>,
}
impl<W> MountState<W> {
    fn writable(&self) -> Result<(), Errno> { Ok(()) }
    // The generation bytes a publication could release: the model's open
    // generation (it has no frozen one).
    fn charged(&self) -> u64 { self.dirty_bytes }
    fn settle_dirty(&mut self, _: bool) {
        self.dirty_in_flight = 0;
        self.dirty_charge.pool.charged.set(self.dirty_bytes.div_ceil(BLOCK_SIZE as u64));
    }
}
struct Lock<T>(RefCell<T>);
impl<T> Lock<T> {
    fn lock(&self) -> RefMut<'_, T> { self.0.borrow_mut() }
    fn lock_interruptible(&self) -> Result<RefMut<'_, T>, Errno> { Ok(self.lock()) }
}
#[derive(Clone, Copy)]
enum CostOp { Foreground, Writeback }
enum CostPhase { Wait, MountExclusion, Publication }
struct Costs;
impl Costs { fn span(&self, _: CostOp, _: CostPhase) {} }
struct Worker;
impl Worker {
    fn wake(&self) {}
}
// No wait on the mount's commit signal: admission waits on the dirty
// limit's progress channel only.
struct Signal {
    pressure: AtomicBool,
    requested: AtomicBool,
    worker: Worker,
    detached: bool,
}
struct Inner<W> {
    state: Rc<Lock<MountState<W>>>,
    signal: Signal,
    costs: Costs,
    worker: AtomicU64,
    worker_deferred: AtomicBool,
}
struct BreenFs<W> { inner: Inner<W>, commits: Cell<usize>, pool: &'static Pool }
fn monotonic_ns() -> u64 { 0 }
fn thread_token() -> u64 { CALLER }
impl<W: Wait> BreenFs<W> {
    fn materialized<'a>(&self, state: MountGuard<'a, MountState<W>>) -> MountGuard<'a, MountState<W>> {
        state
    }
    fn commit_generation(&self, _: u64) -> Result<bool, Errno> {
        assert!(self.inner.signal.requested.load(Ordering::Acquire));
        assert_eq!(self.commits.replace(1), 0, "retried admission without waiting");
        let owns_publication = !self.inner.signal.detached;
        if owns_publication {
            self.inner.state.lock().dirty_bytes = 0;
        }
        Ok(owns_publication)
    }
    ADMISSION
}
fn fixture(worker: u64, detached: bool) -> BreenFs<()> {
    let pool: &'static Pool = Box::leak(Box::new(Pool {
        progress: Progress { state: RefCell::new(None), worker: Cell::new(worker), waits: Cell::new(0) },
        queue: Queue, charged: Cell::new(0), throttles: Cell::new(0),
    }));
    // One page below the limit: a 64-page charge does not fit.
    let state = Rc::new(Lock(RefCell::new(MountState {
        dirty_bytes: (LIMIT - 1) * BLOCK_SIZE as u64,
        dirty_in_flight: 0,
        dirty_charge: Rc::new(DirtyMount { pool }),
        _wait: std::marker::PhantomData,
    })));
    // The progress channel's install empties this mount's open generation.
    *pool.progress.state.borrow_mut() = Some(Rc::clone(&state));
    BreenFs { inner: Inner {
        state,
        signal: Signal {
            pressure: AtomicBool::new(false),
            requested: AtomicBool::new(false),
            worker: Worker,
            detached,
        },
        costs: Costs,
        worker: AtomicU64::new(worker),
        worker_deferred: AtomicBool::new(false),
    }, commits: Cell::new(0), pool }
}
fn main() {
    let fs = fixture(CALLER, false);
    let admitted = fs.admit(64 * 4096, CostOp::Writeback).unwrap();
    assert_eq!(admitted.dirty_in_flight, 64);
    assert!(fs.pool.charged.get() <= LIMIT);
    drop(admitted);
    assert_eq!(fs.commits.get(), 1);
    assert_eq!(fs.pool.progress.waits.get(), 0);

    let fs = fixture(CALLER, true);
    assert_eq!(fs.admit(64 * 4096, CostOp::Writeback).err(), Some(Errno(EAGAIN)));
    assert!(fs.inner.worker_deferred.load(Ordering::Acquire));
    assert_eq!(fs.commits.get(), 1);
    assert_eq!(fs.pool.progress.waits.get(), 0);

    // A foreground writer with a worker running, and with none: it waits for
    // the dirty limit's progress, once, and never publishes.
    for worker in [CALLER + 1, 0] {
        let fs = fixture(worker, true);
        let admitted = fs.admit(64 * 4096, CostOp::Foreground).unwrap();
        assert_eq!(admitted.dirty_in_flight, 64);
        drop(admitted);
        assert!(fs.pool.charged.get() <= LIMIT);
        assert_eq!(fs.commits.get(), 0);
        assert_eq!(fs.pool.progress.waits.get(), 1);
        assert_eq!(fs.pool.throttles.get(), 1);
    }
}
'''.replace('    ADMISSION', admission())
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'admission.rs'
            binary = Path(directory) / 'admission'
            source.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', str(source), '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == '__main__':
    unittest.main()
