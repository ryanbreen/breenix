//! Host build of BreenFS dirty-limit admission (`vfs_admission.rs`) without
//! cfg(test). The kernel's cfg(test) path drives commit_due inline for a mount
//! with no worker thread, which would hide a self-wait in the kernel worker.
//! Only the mount, the dirty limit's pool and the device surroundings are
//! modeled (docs/plans/e3-page-cache.md 11.4, 11.5): the worker past the limit
//! publishes its own generation, and a foreground writer waits for the
//! limit's progress without publishing, with or without a worker running.
use std::cell::{Cell, RefCell, RefMut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[path = "@ROOT@/kernel/src/fs/breenfs/vfs_admission.rs"]
mod admission;
#[allow(dead_code)] // The pool here has no line: nobody comes before the writer.
#[path = "@ROOT@/kernel/src/sync/line.rs"]
mod line;
use line::Place;
use std::pin::Pin;

// The caller is no loop device's worker, and does not stop the mount
// (docs/devices/loop-devices.md).
mod block {
    pub mod stacked { pub fn is_worker(_: usize) -> bool { false } }
}

const BLOCK_SIZE: usize = 4096;
// limit 2048 pages, background 1024: the 40 MiB host fixture.
const LIMIT: u64 = 2048;
const EPOCH: u64 = 17;
const CALLER: usize = 1;
const EAGAIN: u64 = 11;
#[derive(Debug, PartialEq, Eq)]
struct Errno(u64);
trait Wait {}
impl Wait for () {}
type MountGuard<'a, T> = RefMut<'a, T>;

struct Limits { limit: u64, background: u64 }
impl Limits {
    fn mount_background(&self, writers: u64) -> u64 { self.background / writers }
}
struct Progress { state: RefCell<Option<Rc<Lock<MountState<()>>>>>, worker: Cell<usize>, waits: Cell<usize> }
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
thread_local! { static PROGRESS: Cell<Option<&'static Progress>> = const { Cell::new(None) }; }
/// Where the writer sleeps: until the pool's progress.
struct Room;
impl Room {
    fn epoch(&self) -> u64 { PROGRESS.get().unwrap().epoch() }
    fn wait(&self, observed: u64, deadline: Option<u64>) -> Result<(), Errno> { PROGRESS.get().unwrap().wait(observed, deadline) }
}
struct Part { room: Room }
impl Part { fn new(_: u64) -> Part { Part { room: Room } } }
struct Turn<'a>(std::marker::PhantomData<&'a Place<Part>>);
impl<'a> Turn<'a> { fn new(_: &Pool, _: Pin<&'a Place<Part>>) -> Turn<'a> { Turn(std::marker::PhantomData) } }
struct Charged(Cell<u64>);
impl Charged { fn charged(&self) -> u64 { self.0.get() } }
struct Pool { progress: Progress, count: Charged, throttles: Cell<usize> }
impl Pool {
    fn limits(&self) -> Limits { Limits { limit: LIMIT, background: LIMIT / 2 } }
    fn writers(&self) -> u64 { 1 }
    fn try_charge(&self, _: &DirtyMount, pages: u64, limit: u64) -> bool {
        let fits = self.count.charged() + pages <= limit;
        if fits { self.count.0.set(self.count.charged() + pages); }
        fits
    }
    fn note_throttle(&self) { self.throttles.set(self.throttles.get() + 1); }
    fn ask_all(&self, _: u64) {}
    fn charge(&self, mount: &DirtyMount, pages: u64, limit: u64, _: Pin<&Place<Part>>) -> bool { self.try_charge(mount, pages, limit) }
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
    fn admits(&self, _: CostOp) -> Result<(), Errno> { Ok(()) }
    fn settle_dirty(&mut self, _: bool) {
        self.dirty_in_flight = 0;
        self.dirty_charge.pool.count.0.set(self.dirty_bytes.div_ceil(BLOCK_SIZE as u64));
    }
}
struct Lock<T>(RefCell<T>);
impl<T> Lock<T> {
    fn lock(&self) -> RefMut<'_, T> { self.0.borrow_mut() }
    fn lock_interruptible(&self) -> Result<RefMut<'_, T>, Errno> { Ok(self.lock()) }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CostOp { Foreground, Writeback, Write, Fsync }
enum CostPhase { Wait, MountExclusion, Publication }
struct Costs;
impl Costs { fn span(&self, _: CostOp, _: CostPhase) {} }
struct Worker;
impl Worker { fn wake(&self) {} }
// No wait on the mount's commit signal: admission waits on the dirty
// limit's progress channel only.
struct Signal { pressure: AtomicBool, requested: AtomicBool, worker: Worker, detached: bool }
struct Inner<W> {
    state: Rc<Lock<MountState<W>>>,
    signal: Signal,
    costs: Costs,
    worker: AtomicUsize,
    worker_deferred: AtomicBool,
}
struct BreenFs<W> { inner: Inner<W>, commits: Cell<usize>, settles: Cell<usize>, pool: &'static Pool }
fn monotonic_ns() -> u64 { 0 }
fn thread_token() -> usize { CALLER }
mod cause { pub const RQ_PUBLISH: usize = 3; }
fn cause_count(slot: usize, n: u64) { assert_eq!((slot, n), (cause::RQ_PUBLISH, 1)); }

impl<W: Wait + 'static> BreenFs<W> {
    fn stop_limit(&self) -> Result<Option<u64>, Errno> { Ok(None) }
    fn materialized<'a>(&self, state: MountGuard<'a, MountState<W>>) -> MountGuard<'a, MountState<W>> {
        state
    }
    /// vfs.rs settles the front end; this mount has no deferred changes.
    fn front_settled<'a>(&'a self, state: MountGuard<'a, MountState<W>>) -> Result<MountGuard<'a, MountState<W>>, Errno> {
        self.settles.set(self.settles.get() + 1);
        Ok(state)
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
}

fn fixture(worker: usize, detached: bool) -> BreenFs<()> {
    let pool: &'static Pool = Box::leak(Box::new(Pool {
        progress: Progress { state: RefCell::new(None), worker: Cell::new(worker), waits: Cell::new(0) },
        count: Charged(Cell::new(0)), throttles: Cell::new(0),
    }));
    PROGRESS.set(Some(&pool.progress));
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
        worker: AtomicUsize::new(worker),
        worker_deferred: AtomicBool::new(false),
    }, commits: Cell::new(0), settles: Cell::new(0), pool }
}

fn worker_publishes_its_own_generation_past_the_limit() {
    let fs = fixture(CALLER, false);
    let admitted = fs.admit(64 * 4096, CostOp::Writeback).unwrap();
    assert_eq!(admitted.dirty_in_flight, 64);
    assert!(fs.pool.count.charged() <= LIMIT);
    drop(admitted);
    assert_eq!(fs.commits.get(), 1);
    assert_eq!(fs.pool.progress.waits.get(), 0);
    assert!(fs.inner.signal.pressure.load(Ordering::Acquire), "admission past the share did not wake the worker");
}

fn worker_stops_when_another_publisher_owns_the_generation() {
    let fs = fixture(CALLER, true);
    assert_eq!(fs.admit(64 * 4096, CostOp::Writeback).err(), Some(Errno(EAGAIN)));
    assert!(fs.inner.worker_deferred.load(Ordering::Acquire));
    assert_eq!(fs.commits.get(), 1);
    assert_eq!(fs.pool.progress.waits.get(), 0);
}

fn foreground_writer_waits_for_progress_and_never_publishes() {
    // With a worker running, and without one: it waits for the dirty limit's
    // progress once, without publishing. Foreground admission settles the
    // front end; data writes and fsync take the exclusion unsettled.
    for cost in [CostOp::Foreground, CostOp::Write, CostOp::Fsync] {
        for worker in [CALLER + 1, 0] {
            let fs = fixture(worker, true);
            let admitted = fs.admit(64 * 4096, cost).unwrap();
            assert_eq!(admitted.dirty_in_flight, 64);
            drop(admitted);
            assert!(fs.pool.count.charged() <= LIMIT);
            assert_eq!(fs.commits.get(), 0, "{cost:?}");
            assert_eq!(fs.pool.progress.waits.get(), 1, "{cost:?}");
            assert_eq!(fs.pool.throttles.get(), 1, "{cost:?}");
            assert_eq!(fs.settles.get(), if cost == CostOp::Foreground { 2 } else { 0 }, "{cost:?}");
        }
    }
}

// Built without --test, so admission's cfg(test) host stand-ins stay out.
fn main() {
    worker_publishes_its_own_generation_past_the_limit();
    worker_stops_when_another_publisher_owns_the_generation();
    foreground_writer_waits_for_progress_and_never_publishes();
    println!("3 admission cases passed");
}
