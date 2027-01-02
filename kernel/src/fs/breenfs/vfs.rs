//! BreenFS operations at the VFS boundary (design 1.1, 2.3 and 2.5).
use super::preempt::preemption_point;
#[path = "node_events.rs"]
mod node_events;
use node_events::{Events, NodeEvents, Stamps, TouchedTimes};
#[path = "mutation_cost.rs"]
mod mutation_cost;
#[path = "dirty_pool.rs"]
mod dirty_pool;
use dirty_pool::{DirtyMount, DirtyPool, Part, Turn};
use crate::sync::line::Place;
#[path = "vfs_admission.rs"]
mod admission;
#[path = "vfs_acl.rs"]
mod acl_xattr;
#[path = "fallocate.rs"]
mod fallocate;
use admission::reaches_background;

// Host checks: the default fixture's `limit` and write part, in bytes.
#[cfg(test)]
const HOST_DIRTY_LIMIT: u64 = dirty_pool::HOST_DIRTYABLE / 5 * BLOCK_SIZE as u64;
#[cfg(test)]
const HOST_WRITE_PART: usize = (HOST_DIRTY_LIMIT / 2) as usize;

/// The dirty limit's counters for `/proc/breenix/pagecache` (docs/plans/
/// e3-page-cache.md 16): frames charged, `limit`, `background` and the
/// writers' throttle waits. Atomic reads only.
#[cfg(not(test))]
pub fn dirty_limit_counts() -> [u64; 4] {
    let pool = DirtyPool::kernel();
    let limits = pool.limits();
    [pool.count.charged(), limits.limit, limits.background, pool.throttle_waits()]
}
use mutation_cost::{Costs, Op as CostOp, Phase as CostPhase};
/// A profile-only cost span (`mutation_cost`'s profile phases): an empty
/// guard in a kernel built without the `profile` feature.
#[cfg(any(test, feature = "profile"))]
macro_rules! piece {
    ($fs:expr, $op:ident, $phase:ident) => {
        Some($fs.inner.costs.span(CostOp::$op, CostPhase::$phase))
    };
}
#[cfg(not(any(test, feature = "profile")))]
macro_rules! piece {
    ($fs:expr, $op:ident, $phase:ident) => {
        NoPiece
    };
}
#[cfg(not(any(test, feature = "profile")))]
struct NoPiece;
use super::{
    abi::*,
    scrub::{self, Scrub},
    commit::{Committer, FrozenCommit, PublicationError},
    checkpoint::{self, Credits, Workspace},
    deferred::{Capacity, EditCredit, EditQueue},
    commit_policy::{CommitPolicy, COMMIT_INTERVAL_NS},
    commit_signal::{monotonic_ns, CommitSignal},
    dirty::DirtyPages,
    format::{self, Inode, Root, Superblock, Time, BLOCK_SIZE},
    mount_lock::{MountGuard, MountLock},
    node_cache::{
        metadata_ram_bytes, thread_token, CacheBudget, CacheCharge, CachedNodeStore, DecodedNodes, Held,
        NodeFetcher, Wanted,
    },
    ops::{self, DeferredRun, Files, ReadError},
    ordered::{OrderedMap, OrderedSet},
    recover,
    reserve::{Estimate, Grant, Ledger, Operation, SingleRoot, Stock},
    space::PendingSummary,
};
use crate::{
    block::{
        cache::{BufferCache, Wait, WriteGroup},
        claims::{Claim, Extent, Refused},
        BlockDevice, BlockError,
    },
    fs::{attrs::InodeAttrs, errno::Errno, vfs::{path_cache::{AttrSnapshot, PathCache, TouchVersion}, *}},
    memory::file_map::{FillBatch, FillPage, GenFrame, MapState, MapWeak, RemovedFrom},
    syscall::errno::*,
};
use alloc::{
    boxed::Box,
    collections::VecDeque,
    sync::{Arc, Weak},
    vec::Vec,
};
// The host checks below take alloc's maps from this module.
#[cfg(test)]
use alloc::collections::{BTreeMap, BTreeSet};
use core::{cell::Cell, ops::Deref, sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}};
use spin::Mutex;

#[path = "overlay.rs"]
mod overlay;

#[cfg(test)]
pub mod measurement {
    use alloc::vec::Vec;
    std::thread_local! {
        static COMMITS: core::cell::Cell<[u64; 3]> = const { core::cell::Cell::new([0; 3]) };
        static EVENTS: core::cell::RefCell<Option<Vec<Event>>> = const { core::cell::RefCell::new(None) };
        static MATERIALIZED: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        static WRITE_PART: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnMut()>>> =
            const { core::cell::RefCell::new(None) };
        static PART_COPY: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnMut()>>> =
            const { core::cell::RefCell::new(None) };
        static WORKER_SCOPE: core::cell::Cell<Option<fn(bool)>> = const { core::cell::Cell::new(None) };
        static REFUSED_RECEIPT: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        static SYNC_TIMEOUT: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnOnce()>>> =
            const { core::cell::RefCell::new(None) };
    }
    pub fn mount_excluded() -> bool {
        super::super::mount_lock::held_by_current_thread() != 0
    }
    /// Run `hook` once on this thread when a sync's receipt wait next reaches
    /// its deadline, with no mount lock held, before the sync returns.
    pub fn on_sync_timeout(hook: alloc::boxed::Box<dyn FnOnce()>) {
        SYNC_TIMEOUT.with(|slot| *slot.borrow_mut() = Some(hook));
    }
    pub(super) fn sync_timed_out() {
        if let Some(hook) = SYNC_TIMEOUT.with(|slot| slot.borrow_mut().take()) { hook(); }
    }
    /// Refuse this thread's `nth` next sync receipt (0 turns it off).
    pub fn refuse_receipt(nth: usize) { REFUSED_RECEIPT.with(|n| n.set(nth)); }
    pub(super) fn receipt_refused() -> bool {
        REFUSED_RECEIPT.with(|n| match n.get() {
            0 => false,
            1 => { n.set(0); true }
            nth => { n.set(nth - 1); false }
        })
    }
    std::thread_local! {
        static LANDING_REFUSED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    /// While set, `front_landed` on this thread is refused its grant, as
    /// a full volume or a refused grant-list allocation refuses it.
    pub fn refuse_landing_grant(refused: bool) { LANDING_REFUSED.with(|cell| cell.set(refused)); }
    pub(super) fn landing_refused() -> bool { LANDING_REFUSED.with(core::cell::Cell::get) }
    std::thread_local! {
        static WORKER_START_REFUSED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    /// While `refused`, `init_service` on this thread fails to start the
    /// mount's worker, as a refused kthread_run does in the kernel.
    pub fn refuse_worker_start(refused: bool) {
        WORKER_START_REFUSED.with(|cell| cell.set(refused));
    }
    pub(super) fn worker_start_refused() -> bool {
        WORKER_START_REFUSED.with(core::cell::Cell::get)
    }
    std::thread_local! {
        static WORKER_STAYS: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    /// While `stays`, a stop on this thread finds the commit worker still in
    /// a pass, as on a disk that is slow.
    pub fn keep_worker_busy(stays: bool) { WORKER_STAYS.with(|cell| cell.set(stays)); }
    pub(super) fn worker_stays() -> bool { WORKER_STAYS.with(core::cell::Cell::get) }
    std::thread_local! {
        static PRICING_REFUSED: core::cell::Cell<Option<super::ops::Error>> = const { core::cell::Cell::new(None) };
    }
    /// While `Some(error)`, each trial on this thread that prices the
    /// deletion of orphans unlinked while open fails with `error`, as its
    /// private copy does when the heap cannot hold it: plain ENOMEM, or a
    /// transaction map's refused node as a metadata allocation failure
    /// (#3572 review).
    pub fn refuse_pricing(refusal: Option<super::ops::Error>) {
        PRICING_REFUSED.with(|cell| cell.set(refusal));
    }
    pub(super) fn pricing_refused() -> Option<super::ops::Error> {
        PRICING_REFUSED.with(core::cell::Cell::get)
    }
    std::thread_local! {
        static PRICING_LISTINGS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        static PRICING_READ_FAILURE: core::cell::Cell<Option<super::ops::Error>> =
            const { core::cell::Cell::new(None) };
    }
    /// While `Some(error)`, each listing on this thread of the orphans whose
    /// deletion waits to be priced fails with `error`, as a read of one of
    /// their items does on a device error or an admission timeout
    /// (DEV-265(2a)).
    pub fn fail_pricing_reads(failure: Option<super::ops::Error>) {
        PRICING_READ_FAILURE.with(|cell| cell.set(failure));
    }
    /// How many such listings, each of which reads the listed orphans'
    /// items, this thread has started.
    pub fn pricing_listings() -> usize {
        PRICING_LISTINGS.with(core::cell::Cell::get)
    }
    pub(super) fn pricing_listing() -> Option<super::ops::Error> {
        PRICING_LISTINGS.with(|cell| cell.set(cell.get() + 1));
        PRICING_READ_FAILURE.with(core::cell::Cell::get)
    }
    std::thread_local! {
        static SERVICE_REFUSALS: core::cell::Cell<(usize, usize)> = const { core::cell::Cell::new((0, 0)) };
    }
    /// Of the publications on this thread that have a cleanup step to take,
    /// the next `after` take it and the `count` after those do not, as a
    /// step whose grant the volume's FREE cannot cover yet is refused
    /// (DEV-357(3e)).
    pub fn refuse_service_steps(after: usize, count: usize) {
        SERVICE_REFUSALS.with(|cell| cell.set((after, count)));
    }
    pub(super) fn service_step_refused() -> bool {
        SERVICE_REFUSALS.with(|cell| match cell.get() {
            (0, 0) => false,
            (0, count) => { cell.set((0, count - 1)); true }
            (after, count) => { cell.set((after - 1, count)); false }
        })
    }
    std::thread_local! {
        static SNAPSHOT_SYNC: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnMut()>>> =
            const { core::cell::RefCell::new(None) };
        static SNAPSHOT_SYNCED: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnMut()>>> =
            const { core::cell::RefCell::new(None) };
    }
    /// Run `hook` on this thread each time a snapshot request has written the
    /// volume out and is about to look whether it is still as written, with no
    /// mount lock held (#3544).
    pub fn on_snapshot_synced(hook: Option<alloc::boxed::Box<dyn FnMut()>>) {
        SNAPSHOT_SYNCED.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn snapshot_synced() {
        SNAPSHOT_SYNCED.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() { hook(); }
        });
    }
    /// Run `hook` on this thread each time a snapshot creation is about to
    /// sync, with no mount lock held: what it changes, that sync publishes
    /// (#3572 review).
    pub fn on_snapshot_sync(hook: Option<alloc::boxed::Box<dyn FnMut()>>) {
        SNAPSHOT_SYNC.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn snapshot_syncing() {
        let hook = SNAPSHOT_SYNC.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook();
            SNAPSHOT_SYNC.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() { *slot = Some(hook); }
            });
        }
    }
    /// Run `hook` on this thread as each write part copies its bytes into its
    /// pages, under the part's mount exclusion.
    pub fn on_part_copy(hook: Option<alloc::boxed::Box<dyn FnMut()>>) {
        PART_COPY.with(|slot| *slot.borrow_mut() = hook);
    }
    /// Run `hook(true)` as each worker pass on this thread starts and
    /// `hook(false)` as it ends (`as_worker`), including the passes a host
    /// foreground caller drives in place of the worker thread
    /// (tools/breenfs-sim puts those on the worker's timeline).
    /// A plain function, so the thread-local needs no destructor: a first
    /// access must not register one with std, which allocates and would add
    /// an allocation point to the host checks' sweeps (see the idle-set note
    /// of #3590).
    pub fn on_worker_scope(hook: Option<fn(bool)>) {
        WORKER_SCOPE.with(|slot| slot.set(hook));
    }
    fn worker_scope(begin: bool) {
        if let Some(hook) = WORKER_SCOPE.with(core::cell::Cell::get) { hook(begin); }
    }
    pub(super) fn part_copied() {
        let hook = PART_COPY.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook();
            PART_COPY.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() { *slot = Some(hook); }
            });
        }
    }
    std::thread_local! {
        // The flag has no destructor, so the reservation path reads it
        // without registering one: that registration allocates, and the
        // allocation sweeps (frozen_review e1_15b) refuse each allocation.
        static CREATE_BUSY: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        static BUSY_CREATE: core::cell::RefCell<Option<alloc::boxed::Box<dyn FnOnce()>>> =
            const { core::cell::RefCell::new(None) };
    }
    /// The next create reservation on this thread finds the release view
    /// busy once, and `hook` runs with no mount lock held before the create
    /// takes the lock again: a check can act inside a create's retry
    /// (#3618 review).
    pub fn busy_create(hook: alloc::boxed::Box<dyn FnOnce()>) {
        BUSY_CREATE.with(|slot| *slot.borrow_mut() = Some(hook));
        CREATE_BUSY.with(|busy| busy.set(true));
    }
    pub(super) fn create_busy() -> bool {
        CREATE_BUSY.with(core::cell::Cell::get)
    }
    /// Run `run` while this thread holds the whole inode-cache budget its
    /// mounts charge (#3624).
    pub fn with_inode_budget_full<R>(run: impl FnOnce() -> R) -> R {
        let held = super::charge_inode_heap(super::INODE_HEAP_CAP, super::INODE_HEAP_CAP)
            .expect("this thread's inode-cache budget is free");
        let result = run();
        drop(held);
        result
    }
    pub(super) fn create_readmitting() {
        if !CREATE_BUSY.with(|busy| busy.replace(false)) {
            return;
        }
        let hook = BUSY_CREATE.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook { hook(); }
    }
    /// Run `hook` on this thread after each part of a split write that leaves
    /// more to admit, with no mount lock held (paired generations T-A3).
    pub fn on_write_part(hook: Option<alloc::boxed::Box<dyn FnMut()>>) {
        WRITE_PART.with(|slot| *slot.borrow_mut() = hook);
    }
    pub(super) fn write_part_done() {
        let hook = WRITE_PART.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook();
            WRITE_PART.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() { *slot = Some(hook); }
            });
        }
    }
    /// Replayed changes and refreshed inodes since the last take (x11c M2).
    pub fn take_materialized() -> u64 { MATERIALIZED.with(|n| n.replace(0)) }
    /// The checkpoint's phase, for the simulator's per-call split (design
    /// 6.1): 0 no checkpoint, 1 frozen (freeze to install), 2 installed with its
    /// replay or refresh pending.
    static PHASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    pub(super) fn phase(phase: u64) { PHASE.store(phase, core::sync::atomic::Ordering::Relaxed); }
    pub fn checkpoint_phase() -> u64 { PHASE.load(core::sync::atomic::Ordering::Relaxed) }
    /// Who replays N+1's record after an install, per mount (design 6.1).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    #[repr(u8)]
    pub enum ReplayMode {
        /// The worker, without the mount lock, at the end of the publication.
        Away = 0,
        /// Holders' shares under the mount lock, as before 6.1 and as a D8
        /// funded mount still does: the simulator's A/B baseline.
        Shares = 1,
        /// The worker's replay, left to a later `replay_away` call, so a
        /// check can act inside the window or refuse its allocations.
        Deferred = 2,
    }
    pub fn set_replay_mode<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, mode: ReplayMode) {
        fs.inner.replay_mode.store(mode as u8, core::sync::atomic::Ordering::Release);
    }
    pub(super) fn replay_mode<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> ReplayMode {
        match fs.inner.replay_mode.load(core::sync::atomic::Ordering::Acquire) {
            1 => ReplayMode::Shares,
            2 => ReplayMode::Deferred,
            _ => ReplayMode::Away,
        }
    }
    /// The worker's off-lock replay (`replay_off_lock`), as its freeze loop
    /// runs it.
    pub fn replay_away<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> Result<(), crate::fs::errno::Errno> {
        fs.replay_off_lock()
    }
    pub(super) fn materialized() { MATERIALIZED.with(|n| n.set(n.get() + 1)); }
    // Host-only observations for coordinator E24 ledger 544. Disabled unless
    // the cost replay explicitly takes events; no guest code is generated.
    #[derive(Debug)]
    pub enum Event {
        Refresh { objects: Vec<u64>, visited: Vec<u64>, indexed_at_entry: Vec<u64> },
        Admission { attempts: Vec<Attempt>, pressure: Vec<bool> },
    }
    #[derive(Debug)]
    pub struct Attempt { pub error: Option<i32>, pub refusal: Option<[u64; 5]> }
    pub fn take_events() -> Vec<Event> {
        EVENTS.with(|rows| rows.replace(Some(Vec::new())).unwrap_or_default())
    }
    fn enabled() -> bool { EVENTS.with(|rows| rows.borrow().is_some()) }
    fn record(event: Event) {
        EVENTS.with(|rows| { if let Some(rows) = rows.borrow_mut().as_mut() { rows.push(event); } });
    }
    pub(super) struct Refresh(Option<(Vec<u64>, Vec<u64>, Vec<u64>)>);
    impl Refresh {
        pub(super) fn new(objects: &[u64], is_indexed: impl Fn(u64) -> bool) -> Self {
            Self(enabled().then(|| {
                // Coordinator 551: snapshot indexed membership independently
                // of the subsequent loop that records actual refresh visits.
                let indexed_at_entry = objects.iter().enumerate()
                    .filter(|(index, ino)| !objects[..*index].contains(ino) && is_indexed(**ino))
                    .map(|(_, &ino)| ino).collect();
                (objects.to_vec(), Vec::new(), indexed_at_entry)
            }))
        }
        pub(super) fn visit(&mut self, ino: u64) {
            if let Some((_, visited, _)) = &mut self.0 { visited.push(ino); }
        }
    }
    impl Drop for Refresh {
        fn drop(&mut self) {
            if let Some((objects, visited, indexed_at_entry)) = self.0.take() {
                record(Event::Refresh { objects, visited, indexed_at_entry });
            }
        }
    }
    pub(super) struct Admission(Option<(Vec<Attempt>, Vec<bool>)>);
    impl Admission {
        pub(super) fn new() -> Self {
            Self(enabled().then(|| {
                super::super::reserve::observation::take();
                (Vec::new(), Vec::new())
            }))
        }
        pub(super) fn attempt(&mut self, error: Option<i32>) {
            if let Some((attempts, _)) = &mut self.0 {
                attempts.push(Attempt { error, refusal: super::super::reserve::observation::take() });
            }
        }
        pub(super) fn pressure(&mut self, published: bool) {
            if let Some((_, pressure)) = &mut self.0 { pressure.push(published); }
        }
    }
    impl Drop for Admission {
        fn drop(&mut self) {
            if let Some((attempts, pressure)) = self.0.take() { record(Event::Admission { attempts, pressure }); }
        }
    }
    pub(super) fn prepared(reservation: bool, dirty: bool) {
        COMMITS.with(|cell| { let mut n = cell.get(); n[0] += u64::from(reservation);
            n[1] += u64::from(dirty); cell.set(n); });
    }
    pub(super) fn published() {
        COMMITS.with(|cell| { let mut n = cell.get(); n[2] += 1; cell.set(n); });
    }
    pub fn heap_live() -> isize { super::dirty_heap_bound::live() }
    /// Run `run` with this thread's `nth` next allocation of `size` bytes
    /// refused, for a host test of an allocation-failure path.
    pub fn fail_allocation<T>(size: usize, nth: usize, run: impl FnOnce() -> T) -> T {
        super::dirty_heap_bound::fail_allocation(size, nth, run)
    }
    /// As `fail_allocation`, also reporting whether `run` reached the
    /// refused allocation (tools/breenfs-sim's named fault sites).
    pub fn refuse_allocation<T>(size: usize, nth: usize, run: impl FnOnce() -> T) -> (T, bool) {
        super::dirty_heap_bound::refuse_allocation(size, nth, run)
    }
    pub fn take_work() -> [u64; 3] { COMMITS.with(|n| n.replace([0; 3])) }
    /// Fix the frames `fs`'s dirty limit is relative to (docs/plans/
    /// e3-page-cache.md 11.4): `limit` is a fifth of them and `background` a
    /// tenth.
    /// The capacities of the mount's reusable buffers: the short-write join
    /// buffer and the journal record buffer (DEV-357(3f)).
    pub fn kept_buffers<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> (usize, usize) {
        let state = fs.inner.state.lock();
        (state.write_join.capacity(), state.files.journal.as_ref().map_or(0, |journal| journal.bytes.capacity()))
    }
    /// The shells and spares the open transaction's edit pool keeps.
    pub fn edit_pool_kept<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> usize {
        fs.inner.state.lock().files.files.pool_kept()
    }
    /// The NodeState entries the mount keeps, and the spare chunks its map
    /// keeps for later inserts.
    pub fn node_states<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> (usize, usize) {
        let state = fs.inner.state.lock();
        (state.nodes.len(), state.nodes.spare_chunks())
    }
    pub fn fix_dirtyable<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, frames: u64) {
        fs.inner.state.lock().dirty_charge.pool().fix_dirtyable(frames);
    }
    /// The limits follow the frames charged, as the kernel's do: `frames`
    /// less the pool's charge (tools/breenfs-sim).
    pub fn dirtyable_follows_charge<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, follow: bool) {
        fs.inner.state.lock().dirty_charge.pool().follow_charge(follow);
    }
    pub fn follow_checkpoint_frames<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>,
        frames: std::sync::Arc<core::sync::atomic::AtomicU64>,
    ) {
        fs.inner.state.lock().dirty_charge.pool().follow_checkpoint_frames(frames);
    }
    /// Vary the hard admission limit and background trigger independently.
    pub fn set_dirty_limit_factors<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>, limit_multiplier: u64, background_divisor: u64,
    ) {
        fs.inner.state.lock().dirty_charge.pool().set_limit_factors(limit_multiplier, background_divisor);
    }
    /// The mount's journal region (start block, blocks), when it has one.
    pub fn journal_region<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> Option<(u64, u64)> {
        fs.inner.state.lock().journal.as_ref().map(|journal| (journal.start, journal.blocks))
    }
    /// The names the front end's overlay holds (design 7).
    pub fn front_names<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> usize {
        fs.inner.state.lock().files.front.as_ref().map_or(0, |front| front.len().0)
    }
    /// The journal's next entry: its virtual position and sequence number.
    pub fn journal_head<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> Option<(u64, u64)> {
        fs.inner.state.lock().journal.as_ref().map(|journal| (journal.head(), journal.next_seq()))
    }
    /// A check's thread runs `fs`'s worker passes: admission waits for them
    /// instead of standing in for the worker.
    pub fn host_worker<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, running: bool) {
        fs.inner.host_worker.store(running, core::sync::atomic::Ordering::Release);
    }
    /// A check's thread runs `fs`'s worker passes and sync waits for them as
    /// the kernel's does, rather than driving a pass itself
    /// (tools/breenfs-sim's overlapped worker).
    pub fn sync_waits_for_worker<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, waits: bool) {
        fs.inner.host_sync_waits.store(waits, core::sync::atomic::Ordering::Release);
    }
    /// `to` charges `from`'s dirty limit from now on; `to` holds no charge.
    pub fn share_dirty_pool<W: crate::block::cache::Wait + 'static>(
        from: &super::BreenFs<W>, to: &super::BreenFs<W>,
    ) {
        let pool = alloc::sync::Arc::clone(from.inner.state.lock().dirty_charge.pool());
        let mut state = to.inner.state.lock();
        assert_eq!(state.dirty_charge.charge.charged(), 0, "the mount already holds a charge");
        *to.inner.write_pool.lock() = pool.clone();
        state.dirty_charge = super::DirtyMount::new(pool, to.inner.signal.clone()).unwrap();
    }
    /// How often writers parked on `fs`'s dirty limit.
    pub fn throttle_waits<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> u64 {
        fs.inner.state.lock().dirty_charge.pool().throttle_waits()
    }
    /// The frames charged to `fs`'s dirty limit, by the mounts sharing it.
    pub fn dirty_charged<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> u64 {
        fs.inner.state.lock().dirty_charge.pool().count.charged()
    }
    /// The most frames ever charged to `fs`'s dirty limit at once.
    pub fn dirty_peak<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> u64 {
        fs.inner.state.lock().dirty_charge.pool().peak()
    }
    pub fn scrub_step<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>, budget: usize,
    ) -> Result<bool, crate::fs::errno::Errno> {
        fs.scrub_pass(budget).map(|pass| pass.running)
    }
    pub fn publication_waiter<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>,
    ) -> alloc::sync::Arc<super::super::commit::FsyncWaiter> {
        fs.inner.state.lock().committer.as_mut().unwrap().waiter().expect("host fsync receipt")
    }
    pub fn service<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>,
    ) -> Result<bool, crate::fs::errno::Errno> {
        as_worker(fs, || fs.commit_due(0))
    }
    /// A thread's turn as the mount's commit worker, until it is dropped.
    struct Turn<'a>(&'a core::sync::atomic::AtomicUsize, usize);
    impl<'a> Turn<'a> {
        /// None while another thread has it: a mount has one worker.
        fn take<W: crate::block::cache::Wait + 'static>(fs: &'a super::BreenFs<W>) -> Option<Self> {
            use core::sync::atomic::Ordering::{AcqRel, Acquire};
            let me = super::thread_token();
            let previous = match fs.inner.worker.compare_exchange(0, me, AcqRel, Acquire) {
                Ok(previous) => previous,
                Err(owner) if owner == me => me,
                Err(_) => return None,
            };
            Some(Self(&fs.inner.worker, previous))
        }
        fn run<T>(self, run: impl FnOnce() -> T) -> T {
            worker_scope(true);
            let was = super::i7::set_worker(true);
            let result = run();
            super::i7::set_worker(was);
            worker_scope(false);
            result
        }
    }
    impl Drop for Turn<'_> {
        fn drop(&mut self) { self.0.store(self.1, core::sync::atomic::Ordering::Release); }
    }
    /// Run `run` as the mount's commit worker, as its kthread runs each pass,
    /// once no other thread is that worker.
    pub fn as_worker<W: crate::block::cache::Wait + 'static, T>(
        fs: &super::BreenFs<W>, run: impl FnOnce() -> T,
    ) -> T {
        loop {
            if let Some(turn) = Turn::take(fs) { return turn.run(run); }
            std::thread::yield_now();
        }
    }
    /// `as_worker` while another thread is the worker, which the check holds at
    /// one place meanwhile. For what a pass does that finds a generation
    /// another publisher has.
    pub fn as_second_worker<W: crate::block::cache::Wait + 'static, T>(
        fs: &super::BreenFs<W>, run: impl FnOnce() -> T,
    ) -> T {
        let first = fs.inner.worker.swap(super::thread_token(), core::sync::atomic::Ordering::AcqRel);
        Turn(&fs.inner.worker, first).run(run)
    }
    /// A pass of the worker on the thread that waits for it, or Ok(false) while
    /// another thread is the worker.
    pub(super) fn stand_in<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>,
    ) -> Result<bool, crate::fs::errno::Errno> {
        Turn::take(fs).map_or(Ok(false), |turn| turn.run(|| fs.commit_due(super::monotonic_ns())))
    }
    pub fn service_at<W: crate::block::cache::Wait + 'static>(
        fs: &super::BreenFs<W>, now_ns: u64,
    ) -> Result<(bool, bool), crate::fs::errno::Errno> {
        let observed = fs.inner.signal.worker.epoch();
        as_worker(fs, || fs.commit_due(now_ns)).map(|worked| (worked, fs.inner.signal.worker.epoch() != observed))
    }
    /// The address of the mount's state lock, as its lock events name it
    /// (tools/breenfs-sim tells it from the device's publication lock).
    pub fn state_lock<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> usize {
        &fs.inner.state as *const _ as usize
    }
    /// The worker's wake epoch: a change asks the worker for a pass, as the
    /// kernel worker's wait sees it (tools/breenfs-sim schedules passes).
    pub fn worker_epoch<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> u64 {
        fs.inner.signal.worker.epoch()
    }
    /// The mount's commit signal, by the address its `CommitWait` events
    /// carry, and its waiters' epoch: a parked caller's wake, as the kernel's
    /// wait sees it (tools/breenfs-sim resumes the parked foreground there).
    pub fn waiter_signal<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> usize {
        alloc::sync::Arc::as_ptr(&fs.inner.signal) as usize
    }
    pub fn waiter_epoch<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> u64 {
        fs.inner.signal.epoch()
    }
    /// tools/breenfs-sim `land-once`: ask the worker for a checkpoint
    /// without waiting for it, as a front-end request does.
    pub fn request_checkpoint<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) {
        fs.inner.signal.requested.store(true, core::sync::atomic::Ordering::Release);
        fs.inner.signal.worker.wake();
    }
    /// The durable generation, whether a generation is frozen, and the
    /// records the open generation's replay log holds.
    pub fn publication<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> (u64, bool, usize) {
        let state = fs.inner.state.lock();
        (state.durable.generation, state.pending.is_some(), state.files.log.as_ref().map_or(0, super::ReplayLog::len))
    }
    /// Whether N+1's replay onto installed N is pending with N's front-end
    /// list not yet in the open view: the window a settle can meet.
    pub fn landing_open<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> bool {
        let state = fs.inner.state.lock();
        state.replaying() && state.files.front_installed.is_some() && state.files.front_frozen_unapplied()
    }
    /// Park on the mount's commit signal until its waiters' epoch moves past
    /// `observed`, as a caller waiting for a publication does.
    pub fn await_waiters<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, observed: u64) -> Result<(), crate::fs::errno::Errno> {
        fs.inner.signal.wait(observed, None)
    }
    /// The reservation ledger as an admission refusal reports it: blocks
    /// charged, the open generation's grant blocks, durable free blocks and
    /// the global reserve.
    pub fn ledger<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>) -> [u64; 4] {
        let state = fs.inner.state.lock();
        [state.reservations.charged(), state.grants.blocks, state.durable.free_blocks, state.durable.global_reserve]
    }
    /// Reserve `blocks` on the mount's ledger and drop the grant unreleased,
    /// as an operation that leaked its grant would (DEV-363(3b)).
    pub fn leak_grant<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, blocks: u64) {
        let mut state = fs.inner.state.lock();
        let free = state.durable.free_blocks;
        let grant = state.reservations.reserve(free, blocks, super::Operation::Allocate);
        core::mem::forget(grant.ok().expect("room for the leaked grant"));
    }
    /// When the kernel worker's wait after a pass ends with no wake: the
    /// deadline its loop computes (`init_service`), at `now_ns`.
    pub fn worker_deadline<W: crate::block::cache::Wait + 'static>(fs: &super::BreenFs<W>, now_ns: u64) -> u64 {
        let state = fs.inner.state.lock();
        if state.failed || state.publication_blocked() || fs.inner.mounted_root.device.publication_held() {
            now_ns.saturating_add(super::COMMIT_INTERVAL_NS)
        } else {
            state.policy.deadline()
        }
    }
}

/// When a refused publication step may run again (DEV-88(3)): once memory
/// became available after the refusal, which a page-daemon pass or the end of
/// the zones' pressure shows, rather than on a timer or at each caller.
mod memory {
    use crate::memory::oom_score::Tried;
    /// The last refusal of a step that has not succeeded since.
    #[derive(Clone, Copy, Default)]
    pub(super) struct Refused {
        /// The reclaim epoch at the refusal.
        pub(super) epoch: u64,
        /// Whether more was set aside for the step (`ran_out`).
        pub(super) more: bool,
        /// What was so at the last request for a process to end, if one was made.
        pub(super) asked: Option<Tried>,
    }
    /// The reclaim epoch to record at a refusal.
    #[cfg(not(test))]
    pub(super) fn epoch() -> u64 {
        crate::memory::file_map::page_daemon_passes()
    }
    /// Whether a refused step may retry; a step with no refusal recorded runs.
    #[cfg(not(test))]
    pub(super) fn ready(refused: Option<Refused>) -> bool {
        refused.is_none_or(|refused| refused.epoch != epoch()
            || !crate::memory::frame_allocator::zone_stats().iter().any(|zone| zone.pressure))
    }
    /// Whether pages go to swap through the filesystem `mount`, so that they,
    /// and every fault that needs a page, can wait for its commit.
    #[cfg(not(test))]
    pub(super) fn serves_swap(mount: usize) -> bool {
        use crate::memory::swap;
        swap::in_a_file() && crate::block::loops::serves_swap(mount, swap::is_loop_area)
    }
    /// A commit that swap waits for (`Paging`) was refused memory, for the first time
    /// or once more since `last`. It needs more than is set aside, so more is set
    /// aside before its next try, or others could take what comes free until then.
    /// From the second refusal on, a process has to end as well, as swap can bring no
    /// memory. The first request gives way to one free frame, or to memory on its
    /// way (`oom_score::turn`). The refused commit has given its own back, so that
    /// frame can be there each time. So a later request insists: a process ends
    /// unless one has since the request before, or more memory is free than at that
    /// one, or at this one if others took some. The commit then tries with it first
    /// (`oom_score::Tried::may_try`).
    pub(super) fn ran_out(last: Option<Refused>) -> Refused {
        set_more_aside();
        let asked = last.map(|last| {
            // Before the commit's next try, which that one can help.
            let free = free_frames();
            let tried = Tried::after(last.asked, endings(), free);
            end_a_process(last.asked.map(|asked| Tried { free: asked.free.min(free), ..asked }));
            tried
        });
        Refused { epoch: epoch(), more: true, asked }
    }
    #[cfg(not(test))]
    pub(super) use crate::memory::swap::set_enough_aside;
    #[cfg(not(test))]
    use crate::memory::{frame_allocator::free_frames, oom::endings, swap::set_more_aside};
    #[cfg(not(test))]
    fn end_a_process(insist: Option<Tried>) {
        let _ = crate::memory::oom::end_a_process(insist);
    }
    // The host has no page daemon: memory is available again unless a check
    // holds it short (`hold`).
    #[cfg(test)]
    std::thread_local! {
        static HELD: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        /// Whether this thread's commits are of a filesystem that serves swap.
        pub(super) static SERVES_SWAP: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
        /// Each request for a process to end, and the processes that have ended.
        pub(super) static ASKED: core::cell::RefCell<alloc::vec::Vec<Option<Tried>>> =
            const { core::cell::RefCell::new(alloc::vec::Vec::new()) };
        pub(super) static ENDINGS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        /// The free frames.
        pub(super) static FREE: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        /// What is set aside for swap, in MiB.
        pub(super) static ASIDE: core::cell::Cell<usize> = const { core::cell::Cell::new(4) };
    }
    #[cfg(test)]
    pub(super) fn serves_swap(_mount: usize) -> bool { SERVES_SWAP.with(core::cell::Cell::get) }
    #[cfg(test)]
    fn set_more_aside() { ASIDE.with(|aside| aside.set(aside.get() * 2)); }
    #[cfg(test)]
    pub(super) fn set_enough_aside() { ASIDE.with(|aside| aside.set(4)); }
    #[cfg(test)]
    fn endings() -> u64 { ENDINGS.with(core::cell::Cell::get) }
    #[cfg(test)]
    fn free_frames() -> u64 { FREE.with(core::cell::Cell::get) }
    #[cfg(test)]
    fn end_a_process(insist: Option<Tried>) { ASKED.with(|asked| asked.borrow_mut().push(insist)); }
    #[cfg(test)]
    pub(super) fn epoch() -> u64 { 0 }
    #[cfg(test)]
    pub(super) fn ready(refused: Option<Refused>) -> bool {
        refused.is_none() || !HELD.with(core::cell::Cell::get)
    }
    /// Model memory that stays short after a refusal (host checks only).
    #[cfg(test)]
    pub(super) fn hold(held: bool) {
        HELD.with(|cell| cell.set(held));
    }
}

/// I7's named exceptions (design §7, ruling DEV-53): the tree-edit paths that
/// may still wait on the device under the mount state lock until E5 closes
/// the list. A scope names the path for the host I7 guard; in the kernel it
/// is an empty type.
mod i7 {
    #[cfg(test)]
    std::thread_local! {
        static SCOPES: core::cell::RefCell<alloc::vec::Vec<&'static str>> =
            const { core::cell::RefCell::new(alloc::vec::Vec::new()) };
        static WORKER: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    // Host checks share one process: each record names its device.
    #[cfg(test)]
    static PUBLISHERS: spin_raw::Mutex<alloc::vec::Vec<
        (usize, std::thread::ThreadId, bool), std::alloc::System,
    >> = spin_raw::Mutex::new(alloc::vec::Vec::new_in(std::alloc::System));

    #[must_use]
    pub(super) struct Exception(());
    #[inline]
    pub(super) fn exception(name: &'static str) -> Exception {
        #[cfg(test)]
        SCOPES.with(|scopes| scopes.borrow_mut().push(name));
        #[cfg(not(test))]
        let _ = name;
        Exception(())
    }
    impl Drop for Exception {
        #[inline]
        fn drop(&mut self) {
            #[cfg(test)]
            SCOPES.with(|scopes| { scopes.borrow_mut().pop(); });
        }
    }
    /// A scope inside an exception where device requests are not excepted.
    #[inline]
    pub(super) fn strict() -> Exception {
        exception("")
    }
    /// Host checks: the innermost exception scope on this thread.
    #[cfg(test)]
    pub(super) fn current() -> Option<&'static str> {
        SCOPES.with(|scopes| scopes.borrow().last().copied()).filter(|name| !name.is_empty())
    }
    /// Host checks: this thread stands in for a mount's commit worker.
    #[cfg(test)]
    pub(super) fn set_worker(worker: bool) -> bool {
        WORKER.with(|cell| cell.replace(worker))
    }
    #[cfg(test)]
    pub(super) fn is_worker() -> bool {
        WORKER.with(core::cell::Cell::get)
    }
    /// Host checks: a thread took the publication exclusion of the device
    /// with this identity.
    #[inline]
    pub(super) fn publisher(device: usize) {
        #[cfg(test)]
        PUBLISHERS.lock().push((device, std::thread::current().id(), is_worker()));
        #[cfg(not(test))]
        let _ = device;
    }
    /// Host checks: the threads that took the device's publication
    /// exclusion, and whether each stood in for the commit worker when it did.
    #[cfg(test)]
    pub(super) fn take_publishers(device: usize) -> alloc::vec::Vec<(std::thread::ThreadId, bool)> {
        let mut all = PUBLISHERS.lock();
        let mut taken = alloc::vec::Vec::new();
        all.retain(|&(identity, thread, worker)| {
            if identity == device {
                taken.push((thread, worker));
                false
            } else {
                true
            }
        });
        taken
    }
}

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/failed_mount_teardown.rs"]
mod failed_mount_teardown;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/dirty_heap_bound.rs"]
pub(crate) mod dirty_heap_bound;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/mapped_writeback.rs"]
mod mapped_writeback;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/metadata_admission.rs"]
mod metadata_admission;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/outstanding_grants.rs"]
mod outstanding_grants;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/publication_trigger.rs"]
mod publication_trigger;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/incremental_files_view.rs"]
mod incremental_files_view;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/publication_phases.rs"]
pub(super) mod publication_phases;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/publication_cost.rs"]
pub(super) mod publication_cost;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/metadata_cache.rs"]
mod metadata_cache;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/metadata_failure.rs"]
mod metadata_failure;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/waiter_memory.rs"]
mod waiter_memory;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/frozen_generation.rs"]
mod frozen_generation;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/frozen_review.rs"]
mod frozen_review;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/nomem_latch.rs"]
mod nomem_latch;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/full_memory.rs"]
mod full_memory;

#[cfg(test)]
#[path = "d2_edit_cost.rs"]
mod d2_edit_cost;

#[cfg(test)]
#[path = "d2_publication.rs"]
mod d2_publication;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/ordered_map.rs"]
mod ordered_map;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/search_fingers.rs"]
mod search_fingers;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/extent_runs.rs"]
mod extent_runs;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/many_extents.rs"]
mod many_extents;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/fill_interface.rs"]
mod fill_interface;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/readahead_checks.rs"]
mod readahead_checks;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/file_cache.rs"]
mod file_cache;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/worker_wakes.rs"]
mod worker_wakes;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/storage_needs.rs"]
mod storage_needs;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/w2_fs_needs.rs"]
mod w2_fs_needs;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/bad_block.rs"]
mod bad_block;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/busy_snapshot.rs"]
mod busy_snapshot;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/dirty_frames.rs"]
mod dirty_frames;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/read_cache.rs"]
mod read_cache;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/free_space.rs"]
mod free_space;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/recovery_step.rs"]
mod recovery_step;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/staging_tree.rs"]
pub(super) mod staging_tree;

#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/clone_reservation.rs"]
mod clone_reservation;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/lock_order.rs"]
mod lock_order;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/dirty_limit_checks.rs"]
mod dirty_limit_checks;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/stacked_mounts.rs"]
mod stacked_mounts;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/fsync_growth.rs"]
mod fsync_growth;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/orphan_growth.rs"]
mod orphan_growth;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/orphan_cleanup_bound.rs"]
mod orphan_cleanup_bound;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/write_space_pool.rs"]
mod write_space_pool;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/killed_commit.rs"]
mod killed_commit;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/directory_cookies.rs"]
mod directory_cookies;
#[cfg(test)]
#[path = "../../../../tools/breenfs-host-tests/src/full_disk.rs"]
mod full_disk;

use crate::fs::{attrs::{posix_acl, Kgid, Kuid}, permissions::Credentials, vfs::xattr::ENODATA};

// Shared across cache/wait implementations and both boot and explicit mounts.
// Admission releases the registry lock before recovery I/O.
static WRITABLE_OWNERS: crate::irq_safe_mutex::IrqSafeMutex<Vec<(usize, Extent)>> =
    crate::irq_safe_mutex::IrqSafeMutex::new(Vec::new());

// The short registry lock protects weak device references, not device I/O.
static MOUNTED_DEVICES: Mutex<Vec<Weak<DeviceMounts>>> = Mutex::new(Vec::new());
struct DeviceMounts {
    identity: usize,
    roots: Mutex<Vec<u64>>,
    // Roots a snapshot delete or rename is changing (design 7.3a). A
    // constructor or generation view that would select one fails with EBUSY,
    // as it waited during the old `selection` hold. The marker is set and
    // cleared under the writer's state lock and is held across no I/O.
    selection: Mutex<Vec<u64>>,
    // Serialises the device's publishers: commit workers, and a mount's
    // constructor while its recovery may publish (design 7.3a). It is not a
    // MountLock, and foreground operations of a published mount do not take
    // it: readers pin their generation instead (7.1).
    publication: PublishToken,
    // The newest superblock a publisher wrote, which read-only mounts follow.
    published: Mutex<Option<Superblock>>,
    // Generations pinned by readers that released their mount's state lock,
    // with their counts, oldest first (E2 design 7.1). The device's mounts
    // share it, read-only mounts included; preparation promotes
    // PENDING space only up to the oldest pin.
    pins: Mutex<Vec<(u64, u32)>>,
    // The oldest pin, or u64::MAX, written under `pins` for the transactions'
    // allocation-time promotion.
    oldest_pin: Arc<AtomicU64>,
    // Readers past PASS_HOLD passes on any of the device's mounts (design
    // 7.2 step 4). The writer's freeze does not start while any is held.
    read_holds: AtomicU32,
    // The writable mount's commit signal, which a hold's release wakes.
    writer: Mutex<Option<Weak<CommitSignal>>>,
    // The writable mount, which a read-only mount asks to publish its
    // journal's entries as a checkpoint before it reads one (DEV-356(4)(ii)).
    publisher: Mutex<Option<Weak<dyn Publisher>>>,
    // Read-only mounts that read this device's checkpoints. While any is
    // live, a journalled writer's fsync publishes a checkpoint instead of
    // an entry, so no reader misses an acknowledged change (design 3.1).
    beside_readers: AtomicU32,
}
/// A writable mount, as a read-only mount of its device sees it.
trait Publisher: Send + Sync {
    /// Install a checkpoint holding each change the writer acknowledged.
    fn publish(self: Arc<Self>) -> Result<(), Errno>;
}
impl<W: Wait + 'static> Publisher for Mount<W> {
    fn publish(self: Arc<Self>) -> Result<(), Errno> {
        // A writer being frozen or frozen holds its commit worker until its
        // thaw, so a read-only mount beside it is refused rather than left
        // waiting for a checkpoint. The hold keeps a freeze from starting
        // until the checkpoint lands.
        let fs = BreenFs { inner: self };
        let Some(_hold) = fs.inner.freeze.enter_unless_freezing()? else {
            return Err(Errno(EBUSY));
        };
        fs.sync_generation(None, false)
    }
}
/// A read-only mount counted in `DeviceMounts::beside_readers`.
struct BesideReader(Arc<DeviceMounts>);
impl BesideReader {
    fn claim(device: &Arc<DeviceMounts>) -> Self {
        device.beside_readers.fetch_add(1, Ordering::SeqCst);
        Self(device.clone())
    }
}
impl Drop for BesideReader {
    fn drop(&mut self) {
        self.0.beside_readers.fetch_sub(1, Ordering::SeqCst);
    }
}
/// The device's publication exclusion (design 7.3a).
struct PublishToken(MountLock<()>);
impl PublishToken {
    /// A commit worker's publication on the device with this identity.
    fn publish(&self, device: usize) -> MountGuard<'_, ()> {
        i7::publisher(device);
        self.0.lock()
    }
    /// A constructor's recovery, before its mount is published (I7's
    /// unpublished-mount exception): recovery can publish orphan reclamation.
    fn recover(&self) -> MountGuard<'_, ()> {
        self.0.lock()
    }
}
/// A root a delete or rename is changing (design 7.3a); dropped once its
/// change is durable.
struct Selecting {
    device: Arc<DeviceMounts>,
    id: u64,
}
impl Drop for Selecting {
    fn drop(&mut self) {
        self.device.selection.lock().retain(|&id| id != self.id);
    }
}
/// A reader's pin on one generation of a device (E2 design 7.1): blocks that
/// generation reaches are not reused while the pin lives.
struct GenerationPin {
    device: Arc<DeviceMounts>,
    generation: u64,
}
impl Drop for GenerationPin {
    fn drop(&mut self) {
        let mut pins = self.device.pins.lock();
        if let Ok(index) = pins.binary_search_by_key(&self.generation, |&(generation, _)| generation) {
            pins[index].1 -= 1;
            if pins[index].1 == 0 {
                pins.remove(index);
            }
        }
        self.device.oldest_pin.store(pins.first().map_or(u64::MAX, |&(generation, _)| generation), Ordering::SeqCst);
    }
}
impl DeviceMounts {
    /// Pin `generation`. The caller holds its mount's state lock, at whose
    /// durable generation `generation` is, or protects selection of an
    /// unpublished successor. No preparation can free a block the pinned
    /// generation reaches (design 7.1).
    fn pin(self: &Arc<Self>, generation: u64) -> Result<GenerationPin, Errno> {
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::GenerationPin);
        let mut pins = self.pins.lock();
        match pins.binary_search_by_key(&generation, |&(pinned, _)| pinned) {
            Ok(index) => pins[index].1 += 1,
            Err(index) => {
                pins.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                pins.insert(index, (generation, 1));
            }
        }
        self.oldest_pin.store(pins[0].0, Ordering::SeqCst);
        Ok(GenerationPin { device: self.clone(), generation })
    }
    /// A read-only mount's pin (design 7.1, review M2 on #3310). Its state
    /// lock does not exclude the writer, so the writer may be generations
    /// ahead of the view. The blocks the newest published generation P
    /// reaches are released at P+1 or later, and a release at R is promoted
    /// by a transaction at R+2 or later: at P+3 at the earliest, which opens
    /// only after P+1 installs, and that install moves `published` under this
    /// lock. So a pin of P taken under `published` precedes the preparations
    /// that could free P's blocks. `generation` is pinned only while it is P;
    /// otherwise the caller gets no pin and passes again from P.
    fn pin_published(self: &Arc<Self>, generation: u64) -> Result<Option<GenerationPin>, Errno> {
        let published = self.published.lock();
        if published.as_ref().is_some_and(|sb| sb.generation > generation) {
            return Ok(None);
        }
        self.pin(generation).map(Some)
    }
    /// The newest published superblock, or `durable` if it is as new, with
    /// its generation pinned, for a read-only mount's walk with the lock
    /// released (design 7.3a).
    fn pin_newest(self: &Arc<Self>, durable: &Superblock) -> Result<(Superblock, GenerationPin), Errno> {
        let published = self.published.lock();
        let sb = published.as_ref().filter(|sb| sb.generation > durable.generation)
            .unwrap_or(durable).clone();
        let pin = self.pin(sb.generation)?;
        Ok((sb, pin))
    }
    /// Take a reader's publication hold (design 7.2 step 4).
    fn hold_publication(&self) -> PublicationHold<'_> {
        self.read_holds.fetch_add(1, Ordering::SeqCst);
        PublicationHold(self)
    }
    fn publication_held(&self) -> bool {
        self.read_holds.load(Ordering::SeqCst) != 0
    }
    /// Mark root `id` as changing. EBUSY if another change holds it.
    fn select(self: &Arc<Self>, id: u64) -> Result<Selecting, Errno> {
        let mut selection = self.selection.lock();
        if selection.contains(&id) {
            return Err(Errno(EBUSY));
        }
        selection.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        selection.push(id);
        Ok(Selecting { device: self.clone(), id })
    }
    /// EBUSY while a delete or rename is changing root `id`.
    fn selectable(&self, id: u64) -> Result<(), Errno> {
        if self.selection.lock().contains(&id) { Err(Errno(EBUSY)) } else { Ok(()) }
    }
    /// The bound `promote_pending` applies: the oldest pinned generation, or
    /// `u64::MAX` when no reader holds a pin.
    fn reuse_bound(&self) -> u64 {
        self.oldest_pin.load(Ordering::SeqCst)
    }
    fn get(identity: usize) -> Result<Arc<Self>, Errno> {
        let mut devices = MOUNTED_DEVICES.lock();
        devices.retain(|device| device.strong_count() != 0);
        if let Some(device) = devices.iter().filter_map(Weak::upgrade)
            .find(|device| device.identity == identity)
        {
            return Ok(device);
        }
        let device = Arc::try_new(Self {
            identity,
            roots: Mutex::new(Vec::new()),
            selection: Mutex::new(Vec::new()),
            publication: PublishToken(MountLock::uncounted(())),
            published: Mutex::new(None),
            pins: Mutex::new(Vec::new()),
            oldest_pin: Arc::try_new(AtomicU64::new(u64::MAX)).map_err(|_| Errno(ENOMEM))?,
            read_holds: AtomicU32::new(0),
            writer: Mutex::new(None),
            publisher: Mutex::new(None),
            beside_readers: AtomicU32::new(0),
        }).map_err(|_| Errno(ENOMEM))?;
        devices.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        devices.push(Arc::downgrade(&device));
        Ok(device)
    }
}
struct MountedRoot {
    device: Arc<DeviceMounts>,
    id: u64,
}
impl MountedRoot {
    fn claim(device: Arc<DeviceMounts>, id: u64) -> Result<Self, Errno> {
        {
            let mut roots = device.roots.lock();
            roots.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            roots.push(id);
        }
        Ok(Self { device, id })
    }
}
impl Drop for MountedRoot {
    fn drop(&mut self) {
        let mut roots = self.device.roots.lock();
        if let Some(index) = roots.iter().position(|&id| id == self.id) {
            roots.swap_remove(index);
        }
    }
}

/// The staging tree attached to a writer (paired generations 3.1). The claim
/// makes delete and rename of its root return EBUSY until detach drops it.
struct Staging {
    id: u64,
    _claim: MountedRoot,
}

const _: () = assert!(ops::TREE_TAGS == crate::fs::vfs::TREE_BITS);

fn staged(ino: u64) -> bool {
    ino & ops::TREE_TAGS == ops::STAGING_TREE
}

/// The one writer of a device's sectors. Two loop devices of one file have one
/// identity and an extent each, and two partitions that share sectors have an
/// identity each.
struct WritableOwner((usize, Extent));
impl WritableOwner {
    fn claim(device: &dyn BlockDevice) -> Result<Self, Errno> {
        let owner = (device.identity(), device.extent());
        let mut owners = WRITABLE_OWNERS.lock();
        // Reject an existing writer before allocating or entering recovery.
        if owners.iter().any(|(identity, extent)| *identity == owner.0 || extent.overlaps(&owner.1)) {
            return Err(Errno(EBUSY));
        }
        owners.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        owners.push(owner);
        Ok(Self(owner))
    }
}
impl Drop for WritableOwner {
    fn drop(&mut self) {
        let mut owners = WRITABLE_OWNERS.lock();
        if let Some(index) = owners.iter().position(|owner| *owner == self.0) {
            owners.swap_remove(index);
        }
    }
}

/// Clones retain the same mount and transaction exclusion.
pub struct BreenFs<W: Wait + 'static> {
    inner: Arc<Mount<W>>,
}
fn storage_record(details: core::fmt::Arguments<'_>) {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    crate::serial_println!("\n{}", details);
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    log::info!("{}", details);
}

struct Mount<W: Wait + 'static> {
    events: Arc<NodeEvents>,
    path_cache: Arc<PathCache>,
    costs: Costs,
    /// Host checks: the dirty pool this mount charges, read by
    /// `write_part_bytes` without the state lock, as the kernel reads its
    /// one pool; `share_dirty_pool` replaces it.
    #[cfg(test)]
    write_pool: Mutex<Arc<DirtyPool>>,
    state: MountLock<MountState<W>>,
    // Why the mount failed. A list of mounts reads it without the state lock,
    // which a tree edit can hold while it reads a node.
    failure: Arc<spin::Once<(&'static str, i32)>>,
    device: Arc<dyn BlockDevice>,
    owner: Option<WritableOwner>,
    data: Box<DataBlocks>,
    cache: Cache<W>,
    decoded: Arc<DecodedNodes>,
    id: usize,
    root_id: u64,
    mounted_root: MountedRoot,
    default_root: Option<MountedRoot>,
    // A read-only mount that reads the device's checkpoints beside a writer.
    _beside: Option<BesideReader>,
    frozen: bool,
    writable: bool,
    // ROOT_FREEZE (paired generations 3.3): written under MountLock. An
    // overlay append checks it under live exclusion; mapping refusal and
    // touch() can read it without either lock.
    root_frozen: AtomicBool,
    // FIFREEZE (fsfreeze(8)): mutators enter it first; while it is frozen the
    // commit worker skips its passes and sync() returns without writing.
    freeze: crate::fs::vfs::freeze::FreezeGate,
    // `FileSystem::sync_flags`.
    sync: core::sync::atomic::AtomicU32,
    // Booted-tree changes counted without MountLock: FIFO writes' time
    // stamps and queued namespace edits. Both contribute to ROOT_EPOCH.
    root_unlocked_changes: AtomicU64,
    stopping: Stopping,
    signal: Arc<CommitSignal>,
    scrub_signal: Arc<CommitSignal>,
    // The open generation, read by touch() without the mount exclusion; the
    // freeze advances it (E24 coordinator 601(2)).
    generation: AtomicU64,
    // Install left N+1's replay or N's per-file cleanup to the next holder.
    materialize: AtomicBool,
    deferred_admission: AtomicBool,
    overlay: spin::Once<Arc<overlay::Overlay>>,
    // The commit worker's thread (node_cache::thread_token), recorded when it
    // starts, and 0 when no worker runs. Admission branches on it (design 7.3).
    worker: core::sync::atomic::AtomicUsize,
    // The worker's admission found another publisher owning the detached
    // generation and returned EAGAIN; its pass keeps the mappings dirty.
    worker_deferred: AtomicBool,
    // Host checks: a check's thread runs this mount's worker passes, so
    // admission waits for it instead of standing in (`measurement::host_worker`).
    #[cfg(test)]
    host_worker: AtomicBool,
    // Host checks: sync waits for that thread instead of driving a pass
    // (`measurement::sync_waits_for_worker`).
    #[cfg(test)]
    host_sync_waits: AtomicBool,
    // Host checks and the simulator: who replays after an install
    // (`measurement::ReplayMode`).
    #[cfg(test)]
    replay_mode: core::sync::atomic::AtomicU8,
    mapping_passes: AtomicU64,
    mapping_pages_evicted: AtomicU64,
    mapping_requests_dropped: AtomicU64,
    // Device flushes the journal's entry writes issued and saw succeed
    // (`journal::JournalState::write`), read without the mount lock by the
    // mutation-cost row (DEV-363(3a)).
    journal_flushes: AtomicU64,
    bounce: BouncePool,
    #[cfg(any(feature = "breenfs_commit_window", feature = "breenfs_corrupt_inject"))]
    commit_faults: Option<super::commit::faults::Faults>,
    /// Keeps device-node writers off the disk. Last, so it outlives `device`
    /// and the cached blocks `state` drops.
    _claim: Claim,
}
#[cfg(not(test))]
struct ReportCount(Option<usize>);
#[cfg(not(test))]
impl core::fmt::Display for ReportCount {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0 {
            Some(count) => write!(f, "{count}"),
            None => f.write_str("unavailable"),
        }
    }
}
enum Cache<W: Wait + 'static> {
    Shared(Arc<BufferCache<W>>),
    Kernel(&'static BufferCache<W>),
}
impl<W: Wait> Cache<W> {
    fn buffers(&self) -> &BufferCache<W> {
        match self {
            Self::Shared(cache) => cache,
            Self::Kernel(cache) => cache,
        }
    }
    fn store(
        &self,
        device: Arc<dyn BlockDevice>,
        sb: &Superblock,
        decoded: &Arc<DecodedNodes>,
    ) -> CachedNodeStore<'static, W> {
        match self {
            Self::Shared(cache) => CachedNodeStore::new_owned(cache.clone(), device, sb, decoded.clone()),
            Self::Kernel(cache) => CachedNodeStore::with_device(cache, device, sb, decoded.clone()),
        }
    }
}
enum MountFailure {
    Other(Errno),
    Publication(PublicationError),
}

impl From<Errno> for MountFailure {
    fn from(error: Errno) -> Self { Self::Other(error) }
}

impl From<PublicationError> for MountFailure {
    fn from(error: PublicationError) -> Self { Self::Publication(error) }
}

struct Deferred {
    workspace: Arc<Workspace>,
    // PR 2's funded write slice. Namespace records own their own credits.
    credits: Option<Arc<Credits>>,
    installed_retry: bool,
}
impl Deferred {
    // One certified namespace edit or page-write slice in the open
    // generation, plus an independent grant for an already frozen batch.
    // The tree addresses and 16 KiB scratch encodings are charged at the
    // full create envelope. Index room includes both FREE orderings, DEAD,
    // PENDING and the one-root continuing view.
    const NODES: usize = 162;
    const WORKSPACE_FLOOR: usize = Self::NODES * super::format::NODE_SIZE * 8;
    const WORKSPACE_CEILING: usize = 32 * 1024 * 1024;

    fn new(ram: usize) -> Result<Self, Errno> {
        let bytes = (ram / 64)
            .clamp(Self::WORKSPACE_FLOOR, Self::WORKSPACE_CEILING);
        let workspace = Workspace::new(bytes & !7, ram / 8).map_err(|_| Errno(ENOMEM))?;
        Ok(Self {
            workspace: Arc::try_new(workspace).map_err(|_| Errno(ENOMEM))?,
            credits: None,
            installed_retry: false,
        })
    }

    fn fund() -> Result<Arc<Credits>, Errno> {
        Self::fund_for_nodes(Self::NODES)
    }

    fn fund_for_nodes(nodes: usize) -> Result<Arc<Credits>, Errno> {
        // One 24-byte Vec directory slot per chunk is enough for even a
        // single retained record per chunk. Start with the maximum SPACE
        // leaf slots, allow three changes per address in both funded
        // batches, and cover doubling of the directories' capacity.
        const LEAF_RECORDS: usize = (super::format::NODE_SIZE - 48) / 21;
        let directory = (LEAF_RECORDS + 2 * 3 * nodes)
            * 2 * core::mem::size_of::<Vec<()>>();
        // Each address can split a FREE run into two. Reserve enough
        // possible chunks in both the start and the length ordering.
        let chunks = (2 * nodes + 1) * 2;
        let classes = [
            (128, 40),
            (512, 40),
            (1024, chunks),
            (2048, 40),
            (8192, 16),
            (16384, 6),
            (32768, 4),
            (directory, 4),
        ];
        let credit = Credits::new(&classes).map_err(|_| Errno(ENOMEM))?;
        Arc::try_new(credit).map_err(|_| Errno(ENOMEM))
    }
}

/// What a stop of a loop mount found when it staged its mapped pages.
#[derive(Default)]
struct StopFound {
    // It wrote stores that no call before it had written.
    staged: bool,
    // The volume had no space for a page.
    refused: bool,
    // Nor did the commits that were waited for give it any.
    full: bool,
}
/// The thread that stops a mount (`stop_mount`), and its deadline.
#[derive(Default)]
struct Stopping {
    thread: core::sync::atomic::AtomicUsize,
    deadline: AtomicU64,
    // Its refused reservations do not wait (`stage_in_rounds`).
    full: AtomicBool,
}
struct StoppingHold<'a>(&'a Stopping);
impl Stopping {
    /// EBUSY while another thread is in.
    fn enter(&self, deadline: u64) -> Result<StoppingHold<'_>, Errno> {
        self.thread.compare_exchange(0, thread_token(), Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Errno(EBUSY))?;
        self.deadline.store(deadline, Ordering::Release);
        Ok(StoppingHold(self))
    }
}
impl Drop for StoppingHold<'_> {
    fn drop(&mut self) {
        self.0.full.store(false, Ordering::Release);
        self.0.thread.store(0, Ordering::Release);
    }
}
/// Holds the exact gate while legacy admission drops and reacquires MountLock.
struct ExactAdmission<'a, W: Wait + 'static>(&'a BreenFs<W>);
impl<W: Wait + 'static> Drop for ExactAdmission<'_, W> {
    fn drop(&mut self) {
        let mut live = self.0.inner.overlay.get().expect("exact gate mount").live.lock();
        if live.queue.exact_ready() { live.queue.end_exact(); } else { live.queue.cancel_exact(); }
        drop(live);
        self.0.inner.signal.wake_waiters();
    }
}

/// The locked part of a journal fsync ended with its answer (a miss: take a
/// checkpoint), or reserved a slot for the entry it encoded.
enum JournalStep {
    Done(Option<Result<super::journal::Flushed, Errno>>),
    // The slot, the entry's own blocks and its run area (M2 5a).
    Write(super::journal::Slot, Vec<u8>, Vec<u8>),
}

struct MountState<W: Wait + 'static> {
    files: OpenFiles<W>,
    deferred: Option<Deferred>,
    path_cache: Arc<PathCache>,
    // N's next view as installed, while N+1's scratch changes await replay.
    // It is the seed of `next_files`, which the replay leaves unchanged
    // (DEV-88(3)).
    replay_seed: Option<FilesView<W>>,
    // The copy of the seed the replay applies N+1's record to. Each holder
    // of the exclusion replays a bounded share (x11c M2). A refusal drops
    // it; the replay starts again from the seed once memory frees. Boxed:
    // a view moved by value costs the commit worker's frames 5 KiB a copy
    // (tests/arm64_breenfs_boot_stack_test.py).
    next_files: Option<Box<FilesView<W>>>,
    // A preparation trim keeps st_blocks uncached until the scratch-view swap.
    publication_trim: Option<u64>,
    // The next record of the log the replay applies to `next_files`.
    replay_cursor: ReplayCursor,
    // The commit worker owns the replay (design 6.1): it takes `next_files`
    // and N+1's records and replays them without this lock, so holders do
    // no replay share. Set at install, cleared at the swap or a failure.
    replay_away: bool,
    // N+1's records the worker took out of the log, oldest first, parked
    // here after a refusal: a restart applies them again before the log
    // (DEV-88(3)). Empty while the worker holds them, or with no refusal.
    replay_segments: [ReplayLog; REPLAY_ROUNDS],
    // Frozen N whose preparation the heap refused, unchanged since its
    // freeze, until memory frees (DEV-88(3)). Its receipts keep waiting.
    parked: Option<Box<FrozenGeneration<W>>>,
    // Short data writes share one join buffer. Frozen N borrows it until install.
    write_join: Vec<u8>,
    // The last refused publication step, whose memory epoch a retry waits to
    // see change (`memory::ready`).
    memory_wait: Option<memory::Refused>,
    // Refused publication steps since mount. Install clears `memory_wait`;
    // this count lets a caller that waited see that one happened (review C2).
    memory_waits: u64,
    // Installed N's pages, readable until that replay completes: the
    // scratch view does not hold N's drained extents.
    installed: Option<Arc<FrozenPages>>,
    // The scratch view and N's pages, once replaced: the commit worker drops
    // them outside the exclusion.
    stale_views: Option<StaleViews<W>>,
    // Inodes whose NodeState and VNode attributes a published generation
    // changed outside the exclusion: refreshed a bounded share per holder.
    refresh: OrderedSet<u64>,
    committer: Option<Committer>,
    // BreenFS v2 (design 3.2): the journal region and its head, on a writable
    // mount of a volume with incompat JOURNAL.
    journal: Option<super::journal::JournalState>,
    durable: Superblock,
    // FREE COW units of `durable`, for the D10-1R contract while the open
    // view is a scratch fork without a FREE index.
    durable_units: u64,
    durable_pending: Option<PendingSummary>,
    failed: bool,
    /// `Mount::failure`, set once.
    failure: Arc<spin::Once<(&'static str, i32)>>,
    // A block could not be read, named as `failure` will name it, and changes
    // wait: the mount admits no more of them, and the commit worker writes
    // those out before the mount fails (`write_out`, design 2.7).
    damaged: Option<&'static str>,
    metadata_error: Option<super::btree::ReadFailure>,
    read_refusal_reported: bool,
    scrub: Option<Scrub>,
    // The walk's progress while a batch runs with the lock released.
    scrub_progress: Option<ScrubStatus>,
    scrub_state: u32,
    mount: usize,
    closed: bool,
    // How often a stop closed admission. One that is refused opens it again.
    stops: u64,
    nodes: OrderedMap<u64, NodeState>,
    overlay: Option<Arc<overlay::Overlay>>,
    // The cache index (docs/plans/e3-page-cache.md 4.2): each opened file's
    // cache by inode, kept while it holds pages after its last VNode goes,
    // so a later open finds them. An entry leaves once its cache is idle
    // with no VNode, when the inode loses its last link, at an observer's
    // adoption of a newer generation, and at teardown.
    caches: CacheIndex,
    // Where the next bounded sweep of `caches` for emptied entries starts.
    cache_sweep: u64,
    events: Arc<NodeEvents>,
    retained_events: Events,
    retained_batches: u64,
    retaining_for_sync: usize,
    reservation_pressure: bool,
    // The orphans the open view held at the last freeze, or fewer once the
    // reclaim that freeze prepared lowered the count (`ORPHAN_BACKLOG`).
    orphan_floor: usize,
    // A namespace edit woke the worker for the orphan backlog since then.
    orphans_asked: bool,
    // The open generation's custody (601(2)); freeze moves each whole.
    touches: OrderedMap<u64, Arc<TouchedTimes>>,
    dirty: OrderedMap<u64, GenPages>,
    dirty_nodes: OrderedSet<u64>,
    dirty_bytes: u64,
    // True only before the open transaction's first filesystem change.
    fresh: bool,
    // The last generation that may hold a change. Two empty ones follow it,
    // which make the blocks that it released FREE, and then none (`rest`).
    last_changed: u64,
    // The snapshot catalogue; a change reserves its entry first (review C6).
    roots: OrderedMap<u64, (Vec<u8>, u32)>,
    dead_remaining: u64,
    skip_reap: bool,
    reap_shutdown: bool,
    inodes: InodeCache,
    policy: CommitPolicy,
    mapping_retry_ns: u64,
    // The frozen generation's pages while it is in flight: readers look
    // here after the open generation and before the published view.
    pending: Option<Arc<FrozenPages>>,
    reservations: SharedLedger,
    grants: Grants,
    metadata_reserved: u64,
    // The share of `metadata_reserved` that is the scratch fork's estimate
    // of the front-end lists a settle applied there (`front_materialize`):
    // the frozen list's debt, which N's publication does and N's grants
    // carry, and the open list's at the fork's per-orphan estimate, whose
    // work the open list's front-end grants priced. The open generation's
    // edits are not charged it; it leaves the reserved count when N's
    // changes land, and `front_landed` charges what N's installed trees
    // still say is owed.
    fork_reserved: u64,
    // The blocks of the open generation's replay-priced grants above what
    // their edits added to `metadata_reserved`: `finish_metadata` keeps such
    // a grant whole for the replay's copies on N's view, which `front_landed`
    // then finds in the landed debt (#3628 review).
    replay_held: u64,
    // The shortfall `front_landed` was refused a grant for, which the open
    // generation's next front-end grant collects (`front_owed`).
    landed_short: u64,
    first_write_space: u64,
    // SPACE funded independently of the FS allocations the scratch log owes.
    replay_space: u64,
    drain_growth: u64,
    // The attached staging tree and its MountedRoot claim (3.1).
    staging: Option<Staging>,
    // Some while a no-wait pass runs (design 7.2): the inodes it read whose
    // touch stamps are pending, applied after the pass (ruling DEV-53(2)).
    pass_touches: Option<Vec<u64>>,
    // The pass reads pending stamps and leaves them, as an edit would cost a
    // paused mount's snapshot request its round (`passes`).
    peeks_touches: bool,
    // A read-only mount's pass that could not open the newest published view
    // from memory (design 7.3a): that view's superblock. The pass's misses
    // are that view's reads, so its pin is of that generation.
    observing: Option<Superblock>,
    // Namespace changes this mount's readers can see: metadata edits
    // (finish_metadata), the front end's creates, unlinks and renames, and a
    // read-only mount's adopted publications. A readdir reply that spans
    // passes tells by it that one landed between them (#3625 review M1).
    metadata_edits: u64,
    // The blocks of the files the open generation deletes or cuts, which
    // statfs publishes before it counts (`publish_entries`).
    released: u64,
    // The same of the frozen generation, until it is durable.
    releasing: u64,
    // Roots a queued delete or rename changes, with the generation that
    // carries the change (design 7.3a). Each mark lives until that
    // generation installs, or until the mount fails and stops publishing,
    // whatever the syscall that made it returns (review M7).
    marked: Vec<(u64, Selecting)>,
    // Changes the booted tree admitted since this mount (3.3).
    root_epoch: u64,
    signal: Arc<CommitSignal>,
    // This mount's charge of the dirty limit (docs/plans/e3-page-cache.md
    // 11.5), moved only under this exclusion.
    dirty_charge: Arc<DirtyMount>,
    // The pages the exclusion's holder charged at its admission that are
    // not yet dirty: its write publishes them, and a later settle drops them.
    dirty_in_flight: u64,
}
// The kept caches one share of the node notifications sweeps (`retain_open`).
const CACHE_SWEEP: usize = 8;
// Host checks: refuse this thread's growth of a mount's cache index, as a
// refused allocation would.
#[cfg(test)]
pub(super) mod cache_index_growth {
    use core::cell::Cell;
    std::thread_local! {
        static REFUSED: Cell<bool> = const { Cell::new(false) };
        static MOVED: Cell<u64> = const { Cell::new(0) };
    }
    /// The index entries this thread's index updates moved since the last
    /// call: the cost of an insert or a removal.
    pub fn take_moved() -> u64 {
        MOVED.with(|moved| moved.replace(0))
    }
    pub(super) fn moved(entries: usize) {
        MOVED.with(|moved| moved.set(moved.get() + entries as u64));
    }
    /// Run `run` with this thread's cache-index growth refused.
    pub fn refusing<T>(run: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset { fn drop(&mut self) { REFUSED.with(|refused| refused.set(false)); } }
        REFUSED.with(|refused| refused.set(true));
        let _reset = Reset;
        run()
    }
    pub(super) fn refused() -> bool {
        REFUSED.with(Cell::get)
    }
}
// One file incarnation's cache in the mount's cache index (4.2).
struct RetainedCache {
    incarnation: u64,
    map: MapState,
}
// The mount's cache index (4.2): entries by inode in the fallible ordered
// map (`OrderedMap`), whose room `reserve` sets aside before the open or
// create that records an entry changes anything. An insert or removal moves
// at most a chunk of entries, so the idle caches of directories leaving the
// index at each close and returning at each open cost the same beside many
// kept caches as beside a few.
#[derive(Default)]
struct CacheIndex(OrderedMap<u64, RetainedCache>);
impl CacheIndex {
    fn get(&self, ino: &u64) -> Option<&RetainedCache> {
        self.0.get(ino)
    }
    fn contains_key(&self, ino: &u64) -> bool {
        self.0.contains_key(ino)
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }
    fn remove(&mut self, ino: &u64) -> Option<RetainedCache> {
        #[cfg(test)]
        let before = super::ordered::measurement::moved();
        let removed = self.0.remove(ino);
        #[cfg(test)]
        cache_index_growth::moved((super::ordered::measurement::moved() - before) as usize);
        removed
    }
    fn retain(&mut self, mut keep: impl FnMut(&u64, &RetainedCache) -> bool) {
        self.0.retain(|ino, kept| keep(ino, kept));
    }
    // The entries from inode `from` on.
    fn from(&self, from: u64) -> impl Iterator<Item = (&u64, &RetainedCache)> {
        self.0.range(from..)
    }
    // Room for one more entry, or ENOMEM.
    fn reserve(&mut self) -> Result<(), Errno> {
        if self.0.reserved() != 0 {
            return Ok(());
        }
        #[cfg(test)]
        if cache_index_growth::refused() {
            return Err(Errno(ENOMEM));
        }
        self.0.reserve_inserts(1).map_err(|_| Errno(ENOMEM))
    }
    // Record `kept` for `ino`, replacing an entry, in room `reserve` made.
    // With no room reserved the entry is not recorded, rather than grown
    // into: the cache then lives only as long as its VNodes, as it did
    // before the index.
    fn insert(&mut self, ino: u64, kept: RetainedCache) {
        if let Some(slot) = self.0.get_mut(&ino) {
            *slot = kept;
            return;
        }
        if self.0.reserved() == 0 {
            return;
        }
        #[cfg(test)]
        let before = super::ordered::measurement::moved();
        self.0.insert_reserved(ino, kept);
        #[cfg(test)]
        cache_index_growth::moved((super::ordered::measurement::moved() - before) as usize);
    }
}
// Mapping pins are held separately until cache retirement or stopped-service
// teardown. Dirty pages are per generation, in MountState.dirty.
#[derive(Default)]
struct NodeState {
    node: Weak<VNode>,
    links: u32,
    // A linked inode keeps its cache until dirty data is durable and clean
    // pages can be evicted. An orphan is owned only by its remaining users.
    mapped: Option<Arc<VNode>>,
    touched: Option<Arc<TouchedTimes>>,
    // A write admitted in parts (N2) holds other writes and resizes of this
    // file off between its parts.
    splitting: bool,
    close_settled: bool,
    // The last inode of a directory removed while someone holds it (rmdir(2)).
    // The tree no longer has it: a directory gets no ORPHAN item
    // (docs/fs/breenfs-format.md F5), so recovery sees a plain rmdir. Its
    // holders' attribute calls read this, and `prune_node` drops it with the
    // entry after the last close.
    removed: Option<Box<Inode>>,
}
impl NodeState {
    fn with_vnode<R>(&self, overlay: Option<&overlay::Overlay>, read: impl FnOnce(&Weak<VNode>) -> R) -> Option<R> {
        if let Some(overlay) = overlay {
            let pins = overlay.pins.lock();
            return pins.for_owner(self.touched.as_ref()?).map(read);
        }
        Some(read(&self.node))
    }

    fn vnode(&self, overlay: Option<&overlay::Overlay>) -> Option<Arc<VNode>> {
        self.with_vnode(overlay, Weak::upgrade).flatten()
    }

    fn vnode_count(&self, overlay: Option<&overlay::Overlay>) -> usize {
        self.with_vnode(overlay, Weak::strong_count).unwrap_or(0)
    }
}
/// One generation's dirty pages for one file (E24 coordinator 601(2)).
#[derive(Default)]
struct GenPages {
    pages: DirtyPages,
    // fallocate(2) KEEP_SIZE can reserve zero pages beyond visible EOF.
    allocated_end: u64,
    // The file's page cache, whose frames `pages` shares (E3-8): adoption
    // cleans them there once the generation is durable and adopted.
    cache: Option<MapWeak>,
    reserved_metadata: u64,
    uncopied: Option<Uncopied>,
    // This generation truncated the file while an older generation was
    // frozen: that generation's pages from this index on are not its bytes.
    hide_frozen_from: Option<u64>,
}

/// The nodes of older generations on a file's paths, counted for a write
/// (design 2.8). The edits of the open generation only take nodes out of that
/// count, so it stays a bound for the file's later writes, which then do not
/// walk the file's paths again. An install, or a scratch view's end, puts other
/// trees under the open generation: `base` is the durable generation, and
/// whether the view was a scratch one.
#[derive(Clone, Copy)]
struct Uncopied {
    nodes: u64,
    base: (u64, bool),
}
struct DataGrant {
    uncopied: Option<Uncopied>,
    grant: Grant,
    metadata: u64,
    first_write_space: u64,
    funded_debt: u64,
    replay_space: Option<u64>,
    drain_growth: u64,
}
struct MetadataGrant {
    grant: Grant,
    replay_space: Option<u64>,
}
impl From<Grant> for MetadataGrant {
    fn from(grant: Grant) -> Self { Self { grant, replay_space: None } }
}
#[derive(Debug)]
struct DeniedGrant {
    charged: u64,
    /// The cleanup service's part of it.
    service: u64,
    request: u64,
    /// The blocks the request asked for above what it could have.
    short: u64,
    /// Whether the operation gives back what it takes, or more.
    gives_back: bool,
    /// How many grants had ended (`Ledger::ended`).
    ended: u64,
}
impl DeniedGrant {
    fn new(ledger: &Ledger, request: u64, limit: u64, operation: Operation) -> Self {
        Self { charged: ledger.charged(), service: ledger.service_charged(), request, short: request.saturating_sub(limit),
            gives_back: !matches!(operation, Operation::Allocate | Operation::CreateRoot), ended: ledger.ended() }
    }
}
#[derive(Debug)]
enum AdmissionError {
    Denied(DeniedGrant),
    ReleaseViewBusy,
    Other(Errno),
}
impl From<Errno> for AdmissionError {
    fn from(error: Errno) -> Self { Self::Other(error) }
}
impl From<AdmissionError> for Errno {
    fn from(error: AdmissionError) -> Self { error.errno() }
}
impl AdmissionError {
    fn errno(&self) -> Errno {
        match self {
            Self::Denied(_) => Errno(ENOSPC),
            Self::ReleaseViewBusy => Errno(EAGAIN),
            Self::Other(error) => *error,
        }
    }
}
/// A frozen generation's pages, immutable and readable without exclusion.
struct FrozenPages {
    nodes: OrderedMap<u64, GenPages>,
    bytes: u64,
    // The generation these pages are (docs/plans/e3-page-cache.md 11.1).
    generation: u64,
}
impl FrozenPages {
    /// The generation is durable and the open view has adopted it (11.2):
    /// the cache pages its maps share become clean, so they stay cached and
    /// reclaim may take them. Runs with no mount lock held.
    fn adopt(&self) {
        for (_, node) in &self.nodes {
            preemption_point();
            if let Some(cache) = node.cache.as_ref().and_then(MapWeak::upgrade) {
                cache.adopt_generation(self.generation, node.pages.frames());
            }
        }
    }
}
/// The reservation ledger, shared by foreground admission and the frozen
/// generation's publication (design 2.8: admission counts both generations'
/// grants until install). Each operation is a few comparisons under a spin
/// lock; no caller yields or waits while holding it.
// Changing methods take `&mut self`, as Ledger's do: each holder of a handle
// (the mount state or one frozen generation) changes it as its owner would.
#[derive(Clone)]
struct SharedLedger(Arc<Mutex<Ledger>>);
impl SharedLedger {
    fn outstanding(&self) -> u64 { self.0.lock().outstanding() }
    fn available(&self, free_blocks: u64) -> u64 { self.0.lock().available(free_blocks) }
    fn reserve(&mut self, free_blocks: u64, blocks: u64, operation: Operation)
        -> Result<Grant, DeniedGrant> {
        let mut ledger = self.0.lock();
        ledger.reserve(free_blocks, blocks, operation)
            .map_err(|_| DeniedGrant::new(&ledger, blocks, ledger.limit(free_blocks, operation), operation))
    }
    fn available_single_root(&self, free_blocks: u64, contract: SingleRoot) -> u64 {
        self.0.lock().available_single_root(free_blocks, contract)
    }
    #[cfg(test)]
    fn release_single_root(&self, free_blocks: u64, contract: SingleRoot) -> u64 {
        self.0.lock().release_single_root(free_blocks, contract)
    }
    fn single_root_hold(&self, contract: SingleRoot) -> u64 {
        self.0.lock().single_root_hold(contract)
    }
    fn charged(&self) -> u64 {
        self.0.lock().charged()
    }

    /// statfs's ledger inputs from one lock hold, for the state row: G,
    /// charged, the cleanup service's part of charged, and H when the
    /// volume holds one ROOT.
    fn space_inputs(&self, contract: Option<SingleRoot>) -> (u64, u64, u64, Option<u64>) {
        let ledger = self.0.lock();
        (ledger.global_reserve(), ledger.charged(), ledger.service_charged(),
            contract.map(|c| ledger.single_root_hold(c)))
    }
    fn to_service(&mut self, grant: Grant) -> Grant { self.0.lock().to_service(grant) }
    fn reserve_single_root(&mut self, free_blocks: u64, contract: SingleRoot, blocks: u64, operation: Operation)
        -> Result<Grant, DeniedGrant> {
        let mut ledger = self.0.lock();
        ledger.reserve_single_root(free_blocks, contract, blocks, operation)
            .map_err(|_| DeniedGrant::new(&ledger, blocks, ledger.limit_single_root(free_blocks, contract, operation), operation))
    }
    fn settle(&mut self, grant: &mut Grant, blocks: u64) -> Result<(), super::space::Error> {
        self.0.lock().settle(grant, blocks)
    }
    fn release(&mut self, grant: Grant) { self.0.lock().release(grant) }
    fn retire(&mut self, grants: &Grants) { self.0.lock().retire(grants.blocks, grants.service) }
    fn release_retired(&mut self, grant: Grant) { self.0.lock().release_retired(grant) }
}
/// One generation's retained grants and their total, so install can retire
/// the total without walking the list (x11c M3), and the cleanup service's
/// share of it.
#[derive(Default)]
struct Grants {
    list: Vec<Grant>,
    blocks: u64,
    service: u64,
}
impl Grants {
    fn try_reserve(&mut self, additional: usize) -> Result<(), alloc::collections::TryReserveError> {
        self.list.try_reserve(additional)
    }
    fn push(&mut self, grant: Grant) {
        self.blocks += grant.blocks();
        if grant.is_service() { self.service += grant.blocks(); }
        self.list.push(grant);
    }
    fn is_empty(&self) -> bool { self.list.is_empty() }
    // The x1 guard (outstanding_grants.rs) plants and removes a grant.
    #[cfg(test)]
    fn pop(&mut self) -> Option<Grant> {
        let grant = self.list.pop()?;
        self.blocks -= grant.blocks();
        if grant.is_service() { self.service -= grant.blocks(); }
        Some(grant)
    }
    /// Recount the totals after the grants were settled in place.
    fn recount(&mut self) {
        self.blocks = self.list.iter().map(Grant::blocks).sum();
        self.service = self.list.iter().filter(|grant| grant.is_service()).map(Grant::blocks).sum();
    }
}
impl IntoIterator for Grants {
    type Item = Grant;
    type IntoIter = alloc::vec::IntoIter<Grant>;
    fn into_iter(self) -> Self::IntoIter { self.list.into_iter() }
}
type FilesView<W> = Files<'static, CachedNodeStore<'static, W>>;
// The replaced scratch view, installed N's pages and the replay's seed.
type StaleViews<W> = (FilesView<W>, Option<Arc<FrozenPages>>, Option<FilesView<W>>);
/// The commits after its first refusal for which a request without room waits for the
/// end of a frozen generation or of a scratch view, whatever it waited for in them. A
/// change that is made on such a view is made again on the trees that the publication
/// leaves, and reserves several times what it takes there. Other writers can
/// begin the next one each time.
const SCRATCH_WAITS: u64 = 8;
/// Replayed changes plus refreshed inodes per holder of the exclusion after an
/// install (x11c M2). A holder's own call records at most a few changes, so
/// the replay still gains on the record.
const MATERIALIZE_STEPS: usize = 8;
/// Segments of N+1's record the commit worker takes and replays without the
/// mount lock before the swap (design 6.1).
const REPLAY_ROUNDS: usize = 4;
/// Records the worker replays under one hold once its rounds end: a log at
/// most this long is not taken for another round. The holders' shares had
/// the same bound (`MATERIALIZE_STEPS`).
const REPLAY_TAIL: usize = MATERIALIZE_STEPS;
/// Count `n` in the profile kernel's checkpoint-cause slot `slot`
/// (`profile::SF_*`, DEV-330(2)); a no-op in other builds.
#[inline(always)]
fn cause_count(slot: usize, n: u64) {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::work_add(crate::profile::WORK_SF + slot, n);
    #[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
    let _ = (slot, n);
}
/// The `SF_*` slot numbers, which only the profile kernel exports.
mod cause {
    pub const RQ_RING: usize = 0;
    pub const RQ_FULL: usize = 1;
    pub const RQ_FRONT: usize = 2;
    pub const RQ_GRANTS: usize = 3;
    pub const RQ_CLOSE: usize = 4;
    pub const RQ_TRIM: usize = 5;
    pub const RQ_PUBLISH: usize = 6;
    pub const RQ_SYNC: usize = 7;
    pub const FSYNC_GEN: usize = 8;
    pub const ENTRY: usize = 9;
    pub const ENTRY_RECORDS: usize = 10;
    pub const ENTRY_BLOCKS: usize = 11;
    pub const ORPHANS: usize = 12;
    pub const CANCEL: usize = 13;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    pub const TAKEN: usize = 14;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    const _: () = {
        use crate::profile as p;
        assert!(RQ_RING == p::SF_RQ_RING && RQ_FULL == p::SF_RQ_FULL && RQ_FRONT == p::SF_RQ_FRONT
            && RQ_GRANTS == p::SF_RQ_GRANTS && RQ_CLOSE == p::SF_RQ_CLOSE && RQ_TRIM == p::SF_RQ_TRIM
            && RQ_PUBLISH == p::SF_RQ_PUBLISH && RQ_SYNC == p::SF_RQ_SYNC && FSYNC_GEN == p::SF_FSYNC_GEN
            && ENTRY == p::SF_ENTRY && ENTRY_RECORDS == p::SF_ENTRY_RECORDS && ENTRY_BLOCKS == p::SF_ENTRY_BLOCKS
            && ORPHANS == p::SF_ORPHANS && CANCEL == p::SF_CANCEL && TAKEN == p::SF_TAKEN);
    };
}
/// Orphans past the floor at which an fsync's journal entry asks the worker
/// for a checkpoint (DEV-302(4)). Only checkpoint preparation reclaims an
/// orphan; until then its ORPHAN and INODE items stay in the FS tree that
/// lookups and directory reads descend. With the journal, fsync no
/// longer checkpoints, and an unlink-heavy load left tens of thousands of
/// orphans in the tree until the 5 s interval.
const ORPHAN_BACKLOG: usize = 1024;
/// Orphans past the floor at which an unlink asks for the checkpoint itself,
/// for loads that do not fsync. Higher than `ORPHAN_BACKLOG`, so a burst of
/// unlinks is not interrupted by checkpoints a following fsync can ask for.
const ORPHAN_LIMIT: usize = 16 * 1024;
/// What the open generation has to write when its interval ends (#4563).
enum Rest {
    /// Nothing, and the blocks released before are FREE: no commit.
    Idle,
    /// Nothing, but released blocks still wait for a generation to pass.
    Promotes,
    /// More node notifications than one share are left to look at.
    More,
    /// A change, or work that a publication does.
    Changed,
}
/// The shares of node notifications that one pass looks at before it
/// publishes without knowing whether it has to.
const REST_SHARES: usize = 1024;
/// Maximum detached node notifications processed per retain-open hold (E24 607).
pub(crate) const RETAIN_OPEN_STEPS: usize = 8;
/// The front end's bound on one generation's deferred changes (design 7,
/// 4.2): at it, a create or unlink waits for the next freeze, which moves
/// the list to the frozen generation, and then takes the front path again.
/// 32,768 (rig check 14): at 16,384 the request at half froze a 10,000-file
/// create burst at file 8,192, and the checkpoint wrote and then replayed
/// the deletion of files an unlink in the same burst would have cancelled.
const FRONT_MAX: usize = 32768;
/// Deferred changes at which the front end asks for a checkpoint: half the
/// bound, so the list rarely reaches it while a checkpoint runs.
const FRONT_REQUEST: usize = FRONT_MAX / 2;
/// Tree items a create changes (INODE, DIR_ENTRY, DIR_INDEX, the parent's
/// INODE) and an unlink (those, the victim's INODE and its ORPHAN item).
const FRONT_CREATE_KEYS: u64 = 4;
const FRONT_UNLINK_KEYS: u64 = 5;
/// Tree items a rename changes (DEV-306): each directory's DIR_ENTRY
/// bucket, DIR_INDEX item and INODE, and the file's INODE; and a replaced
/// file's INODE and ORPHAN item.
const FRONT_RENAME_KEYS: u64 = 7;
const FRONT_REPLACED_KEYS: u64 = 2;
// New inode numbers a front-end create prices together (`front_grant`).
const FRONT_INODE_RUN: u64 = 64;
/// New keys per split of a node at one level, at worst: a 16 KiB node
/// holds about 200 of a create's items at 80 bytes, half of that after a
/// split, and an unlink adds one ORPHAN item; 16 leaves a wide margin.
const FRONT_KEYS_PER_SPLIT: u64 = 16;
/// What a front-end operation did: finished, declined with the exclusion,
/// or found the deferred list at FRONT_MAX (`MountState::front_full`).
enum FrontStep<'a, W: Wait + 'static> {
    Done(Result<(), Errno>),
    Declined(MountGuard<'a, MountState<W>>),
    Full(MountGuard<'a, MountState<W>>),
}
/// The open generation's Files view (E24 coordinator 597/601). Normally it is
/// the mount's transaction. While generation N is frozen, N+1 runs on a
/// scratch fork of N's frozen view (`log` is Some): its changes describe N+1
/// to foreground readers, allocate no real block, and are recorded. After N
/// is installed the log is replayed, in order and with identical results, on
/// N's published view; N's preparation never changes what N+1 reads.
struct OpenFiles<W: Wait + 'static> {
    files: FilesView<W>,
    log: Option<ReplayLog>,
    replay_bounds: Option<ReplayBounds>,
    // BreenFS v2 (design 2.3): the open generation's changes since the last
    // journal entry, encoded as journal records. Some only on a mount with
    // a journal region.
    journal: Option<JournalRecords>,
    // BreenFS v2 front end (design 7): the open generation's namespace and
    // inode changes held ahead of the B-trees, and those changes in order,
    // which the checkpoint applies to its preparation copy. Some only on a
    // writable journalled mount with `front::FEATURE` on.
    front: Option<super::front::Namespace>,
    front_deferred: Vec<Change>,
    // Entries of `front_deferred` a cancellation emptied (`Cancelled`),
    // which the list's bound does not count (design 7.2).
    front_cancelled: usize,
    // A frozen generation N carries front-end changes. The open view is the
    // scratch fork of N's frozen view until N's install (and N+1's replay
    // after it) swaps N's next view in, and the fork lacks them. Settling
    // applies `front_frozen` to the fork first, unrecorded, since N's next
    // view holds them already; `front_frozen_applied` counts those applied.
    front_in_flight: bool,
    front_frozen: Option<Arc<Vec<Change>>>,
    front_frozen_applied: usize,
    // Tree items the open generation's deferred changes edit, the objects
    // whose items they are and the tree nodes those objects' key ranges
    // span, which its front-end grants are priced on
    // (`MountState::front_grant`), and the keys of the frozen generation's
    // list, which the same checkpoint tree grows by first.
    front_keys: u64,
    front_space: u64,
    front_objects: OrderedSet<u64>,
    front_nodes: OrderedSet<u64>,
    // New inode numbers whose items the bound priced together, one walk per
    // FRONT_INODE_RUN creates (`MountState::front_grant`).
    front_inodes: core::ops::Range<u64>,
    front_frozen_keys: u64,
    // A generation installed while N+1's replay was pending: its overlay
    // entries leave once the open view holds them (`MountState::materialize`).
    front_installed: Option<u64>,
}
/// Encoded journal records not yet in an entry (design 2.3), with their
/// record numbers (design 3.7): `bytes` holds records `first..first +
/// records`.
struct JournalRecords {
    bytes: Vec<u8>,
    records: u32,
    first: u64,
    // An encoding was refused: the buffer has lost a change made since the
    // last entry. The next freeze drops the buffer and starts a gap.
    refused: bool,
    // Changes no entry holds are in checkpoint generation `gap_generation`
    // and later ones: entries can be written only once it is durable. A
    // record number cannot mark the gap, since a refusal with no record
    // numbered since the durable checkpoint leaves the next checkpoint
    // naming the same first record (review round 3).
    gap_generation: u64,
    // The last freeze's first record number not in its checkpoint, and the
    // buffer's length then: at that checkpoint's install the bytes before it
    // are no longer needed. Cleared once an entry took the buffer.
    mark: Option<(u64, usize)>,
}
impl JournalRecords {
    /// An empty buffer whose next record is numbered `first`.
    fn starting(first: u64) -> Self {
        Self { bytes: Vec::new(), records: 0, first, refused: false, gap_generation: 0, mark: None }
    }
    /// The next record's number.
    fn next(&self) -> u64 {
        self.first + u64::from(self.records)
    }
    /// Whether an entry written now holds the changes since the durable
    /// checkpoint, generation `durable`, without a gap.
    fn usable(&self, durable: u64) -> bool {
        !self.refused && self.gap_generation <= durable
    }
    /// Checkpoint `generation` freezes: its first record number not
    /// contained, and the mark its install trims to. A refused buffer is
    /// dropped here, and entries wait until this checkpoint is durable.
    fn freeze(&mut self, generation: u64) -> u64 {
        let first_out = self.next();
        if self.refused {
            self.bytes.clear();
            self.records = 0;
            self.first = first_out;
            self.refused = false;
            self.gap_generation = generation;
        }
        self.mark = Some((first_out, self.bytes.len()));
        first_out
    }
    /// The checkpoint frozen at the mark is durable: drop the records it
    /// contains that no entry took.
    fn retire(&mut self, durable: u64) {
        let Some((first_out, length)) = self.mark.take() else { return };
        if first_out != durable || first_out < self.first {
            return;
        }
        self.bytes.drain(..length);
        self.records -= (first_out - self.first) as u32;
        self.first = first_out;
    }
    /// An entry holds each buffered record.
    fn taken(&mut self) {
        self.first = self.next();
        self.bytes.clear();
        self.records = 0;
        self.mark = None;
    }
    fn push(&mut self, record: &super::journal_apply::Record<'_>) {
        if self.refused { return; }
        let before = self.bytes.len();
        let mut writer = super::journal::Writer::new(&mut self.bytes);
        record.encode(&mut writer);
        if writer.failed {
            self.bytes.truncate(before);
            self.refused = true;
            return;
        }
        self.records += 1;
    }
}
impl Change {
    /// The journal record of this change (design 2.3). Open-inode state is
    /// not durable and has no record: after a crash no file is open.
    fn journal(&self, records: &mut JournalRecords) {
        use super::journal_apply::Record;
        let record = match *self {
            Self::Inode { ino, before, after } => Record::Inode { ino, before, after },
            Self::Touch { .. } | Self::Open { .. } | Self::Retain(_) | Self::Vanished { .. } | Self::Cancelled
                | Self::Born { .. } => return,
            Self::Snapshot { ref name, read_only, id } => Record::Snapshot { name, read_only, id },
            Self::CreateRoot { ref name, at, id } => Record::CreateRoot { name, at, id },
            Self::RenameRoot { ref from, ref to } => Record::RenameRoot { from, to },
            Self::DeleteRoot { ref name } => Record::DeleteRoot { name },
            Self::Setattr { ino, ref attrs, at } => Record::Setattr { ino, attrs: attrs.clone(), at },
            Self::Create { dir, ref name, inode, ref target, at, ino } => {
                Record::Create { dir, name, inode, target: target.as_deref(), at, ino }
            }
            Self::Link { ino, dir, ref name, at } => Record::Link { ino, dir, name, at },
            Self::Remove { dir, ref name, directory, at } => Record::Remove { dir, name, directory, at },
            Self::Rename { from_dir, ref from, to_dir, ref to, at } => Record::Rename { from_dir, from, to_dir, to, at },
            Self::Exchange { from_dir, ref from, to_dir, ref to, at } => Record::Exchange { from_dir, from, to_dir, to, at },
            Self::Trim { ino, size } => Record::Trim { ino, size },
            Self::TrimStep { ino } => Record::TrimStep { ino },
            Self::Xattr { ino, ref name, ref value, at } => Record::Xattr { ino, name, value: value.as_deref(), at },
        };
        records.push(&record);
    }
}
/// Records per replay page: 15 × 256 bytes is one 3,840-byte heap block.
const REPLAY_PAGE_RECORDS: usize = 15;
const _: () = assert!(REPLAY_PAGE_RECORDS * core::mem::size_of::<Change>() <= 4096 - 8);
/// What `replay_rounds` hands back at its swap: the hold that applied the
/// last record, and the log's tail, the segments and N's front-end list,
/// dropped after that hold is released.
struct ReplaySwap<'a, W: Wait + 'static> {
    guard: MountGuard<'a, MountState<W>>,
    tail: Option<ReplayLog>,
    segments: [ReplayLog; REPLAY_ROUNDS],
    front: Option<Arc<Vec<Change>>>,
}

/// N+1's recorded changes, oldest first (E24 coordinator 764, k2). Records
/// live in fixed pages, each its own fallible allocation, so a long frozen
/// window asks the heap for one page at a time instead of doubling a single
/// buffer (17,825,792 bytes at 65,536 records). The page table adds one
/// 32-byte entry per page. Callers reserve before they change the open
/// view: a refused page returns ENOMEM before the view changes, and
/// `push_back` then fills reserved room without allocating.
struct ReplayLog {
    pages: VecDeque<VecDeque<Change>>,
    len: usize,
    // Set by the first record, so N's preparation can tell without the
    // mount exclusion whether N+1 has changes to replay (DEV-88(3)).
    recorded: Option<Arc<AtomicBool>>,
}
impl ReplayLog {
    const fn new() -> Self { Self { pages: VecDeque::new(), len: 0, recorded: None } }
    fn watched(recorded: Arc<AtomicBool>) -> Self { Self { recorded: Some(recorded), ..Self::new() } }
    fn len(&self) -> usize { self.len }
    fn is_empty(&self) -> bool { self.len == 0 }
    /// The records logged so far, as a log of their own, oldest first. The
    /// page table moves and no memory is allocated; this log keeps its watch
    /// and takes its next record into a new page (design 6.1).
    fn take_records(&mut self) -> ReplayLog {
        ReplayLog { pages: core::mem::take(&mut self.pages), len: core::mem::replace(&mut self.len, 0), recorded: None }
    }
    fn iter(&self) -> impl Iterator<Item = &Change> + Clone {
        self.pages.iter().flatten()
    }
    /// Room for `additional` (at most one page) more records in the last page.
    fn make_room(&mut self, additional: usize) -> Result<(), ops::Error> {
        debug_assert!(additional <= REPLAY_PAGE_RECORDS);
        if self.pages.back().is_some_and(|page| page.capacity() - page.len() >= additional) {
            return Ok(());
        }
        self.pages.try_reserve(1).map_err(|_| ops::Error::ENOMEM)?;
        let mut page = VecDeque::new();
        page.try_reserve_exact(REPLAY_PAGE_RECORDS).map_err(|_| ops::Error::ENOMEM)?;
        self.pages.push_back(page);
        Ok(())
    }
    fn push_back(&mut self, change: Change) {
        // Each caller made room before it changed the open view (E1-15). A
        // record past that room is a defect; it still takes a page if the
        // heap has one, as before, and is fatal only if it does not.
        debug_assert!(self.pages.back().is_some_and(|page| page.len() < page.capacity()),
            "replay record without a reservation");
        if self.pages.back().is_none_or(|page| page.len() == page.capacity()) {
            self.make_room(1).expect("replay record without a reservation");
        }
        if let Some(page) = self.pages.back_mut() {
            page.push_back(change);
        }
        self.len += 1;
        if let Some(recorded) = &self.recorded { recorded.store(true, Ordering::Release); }
    }
    /// The record at `cursor`. Replay reads the log in place and keeps it
    /// whole until it completes, so a refused replay can start again from
    /// its first record (DEV-88(3)). A page can end short of its capacity
    /// when `make_room` asked for more than its remaining room.
    fn get(&self, cursor: ReplayCursor) -> Option<&Change> {
        let (page, record) = self.skip_spent(cursor);
        self.pages.get(page)?.get(record)
    }
    fn next(&self, cursor: ReplayCursor) -> ReplayCursor {
        let (page, record) = self.skip_spent(cursor);
        ReplayCursor { page, record: record + 1 }
    }
    /// The records from `cursor` on, oldest first.
    fn iter_from(&self, cursor: ReplayCursor) -> impl Iterator<Item = &Change> + Clone {
        let (page, record) = self.skip_spent(cursor);
        self.pages.range(page.min(self.pages.len())..).enumerate()
            .flat_map(move |(i, records)| records.range(if i == 0 { record.min(records.len()) } else { 0 }..))
    }
    /// The cursor `count` records after `cursor`.
    fn advance(&self, cursor: ReplayCursor, count: usize) -> ReplayCursor {
        (0..count).fold(cursor, |cursor, _| self.next(cursor))
    }
    fn skip_spent(&self, ReplayCursor { mut page, mut record }: ReplayCursor) -> (usize, usize) {
        while self.pages.get(page).is_some_and(|records| record >= records.len()) && page + 1 < self.pages.len() {
            page += 1;
            record = 0;
        }
        (page, record)
    }
}
/// What one replay share left.
enum Replayed {
    Done,
    More,
    Failed(ops::Error),
}
/// The next record of the log a replay applies.
#[derive(Clone, Copy, Default)]
struct ReplayCursor {
    page: usize,
    record: usize,
}
struct ReplayBounds {
    frozen_root: format::BlockPtr,
    root_growth: Option<super::btree::RootGrowth>,
    growing_edits: u64,
    space_growth_bytes: u64,
}
impl<W: Wait + 'static> Deref for OpenFiles<W> {
    type Target = FilesView<W>;
    fn deref(&self) -> &Self::Target { &self.files }
}
/// One recorded open-generation change, replayed through the same Files call.
enum Change {
    // Fields this change set; the replay keeps the published view's others
    // (N's drained nblocks and applied touches).
    Inode { ino: u64, before: Inode, after: Inode },
    Touch { ino: u64, older: Stamps, open: Stamps },
    Open { ino: u64, open: bool },
    Retain(ops::Inodes),
    Snapshot { name: Vec<u8>, read_only: bool, id: u64 },
    CreateRoot { name: Vec<u8>, at: Time, id: u64 },
    RenameRoot { from: Vec<u8>, to: Vec<u8> },
    DeleteRoot { name: Vec<u8> },
    Setattr { ino: u64, attrs: ops::SetAttr, at: Time },
    Create { dir: u64, name: Vec<u8>, inode: Inode, target: Option<Vec<u8>>, at: Time, ino: u64 },
    Link { ino: u64, dir: u64, name: Vec<u8>, at: Time },
    Remove { dir: u64, name: Vec<u8>, directory: bool, at: Time },
    Rename { from_dir: u64, from: Vec<u8>, to_dir: u64, to: Vec<u8>, at: Time },
    Exchange { from_dir: u64, from: Vec<u8>, to_dir: u64, to: Vec<u8>, at: Time },
    Trim { ino: u64, size: u64 },
    // A batch of a pending trim, run before the file grows (DEV-97(3)).
    TrimStep { ino: u64 },
    Xattr { ino: u64, name: Vec<u8>, value: Option<Vec<u8>>, at: Time },
    // A front-end create its unlink cancelled in the open generation (design
    // 7.2), in the create's place, and a cancelled file's inode edit. Only
    // in deferred lists and the replay log: the journal keeps the create's
    // and the unlink's records, which replay to the same state.
    Vanished { dir: u64, ino: u64, at: Time },
    Cancelled,
    // A front-end create whose inode edits were folded into it (design 7.3):
    // the create, storing the inode the edits left (`after`). Only in
    // deferred lists and the replay log: the journal keeps the create's and
    // each edit's records.
    Born { dir: u64, name: Vec<u8>, at: Time, ino: u64, after: Inode },
}
impl Change {
    // Read in place: a refused replay starts again from the log's first
    // record on a fresh copy of N's installed view (DEV-88(3)). Settling the
    // front end replays onto the open view itself, which has no copy to drop,
    // so each arm plans its edit before its first change
    // (`Files::staged_whole`): a refusal leaves the view as it was, and the
    // change in its list.
    fn replay<W: Wait + 'static>(&self, files: &mut FilesView<W>) -> Result<(), ops::Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _stage = crate::profile::Stage::enter(self.profile_tag());
        match *self {
            Self::Inode { ino, ref before, ref after } => {
                // N's drain can map pages past a size N+1 shrank to, so N+1's
                // Trim, replayed here, can leave a trim N+1's view did not
                // hold. A growth past it finishes it first, batch by batch,
                // as finish_trim does in the open view (review C1).
                if after.size > before.size {
                    while files.pending_trim(ino).is_some_and(|recorded| after.size > recorded) {
                        files.trim_step(ino)?;
                    }
                }
                let mut inode = files.stored_inode(ino)?;
                merge_inode(&mut inode, before, after);
                store_inode(files, ino, inode)
            }
            Self::Touch { ino, older, open } => apply_inode_touches(files, ino, older, open).map(|_| ()),
            Self::Open { ino, open } => files.set_inode_open(ino, open),
            Self::Retain(ref inodes) => files.retain_open_set(inodes.clone()),
            Self::Snapshot { ref name, read_only, id } => {
                if files.snapshot(name, read_only)? == id { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::CreateRoot { ref name, at, id } => {
                if files.create_empty_root(name, at)? == id { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::RenameRoot { ref from, ref to } => files.rename_root(from, to),
            Self::DeleteRoot { ref name } => files.delete_root(name),
            Self::Setattr { ino, ref attrs, at } => files.setattr(ino, attrs, at),
            Self::Create { dir, ref name, inode, ref target, at, ino } => {
                let created = files.create_node_prepared(dir, name, inode, target.as_deref(), at, |_, _| Ok(()))?;
                if created == ino { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::Link { ino, dir, ref name, at } => files.link(ino, dir, name, at),
            Self::Remove { dir, ref name, directory: true, at } => files.rmdir(dir, name, at),
            Self::Remove { dir, ref name, directory: false, at } => files.unlink(dir, name, at),
            Self::Rename { from_dir, ref from, to_dir, ref to, at } => files.rename(from_dir, from, to_dir, to, at),
            Self::Exchange { from_dir, ref from, to_dir, ref to, at } => files.exchange(from_dir, from, to_dir, to, at),
            Self::Trim { ino, size } => {
                // The published view's extents decide nblocks, including N's.
                // N's preparation may have run batches of an earlier trim;
                // this batch continues from what it left (DEV-97(3)).
                files.staged_whole(|files| {
                    let nblocks = files.trim(ino, size)?;
                    let mut inode = files.stored_inode(ino)?;
                    inode.nblocks = nblocks;
                    files.put_inode(ino, inode)
                })
            }
            // N's preparation may have run batches already; this one trims what is left.
            Self::TrimStep { ino } => files.trim_step(ino).map(|_| ()),
            Self::Xattr { ino, ref name, ref value, at } => files.apply_xattr(ino, name, value.as_deref(), at),
            Self::Vanished { dir, ino, at } => files.front_vanished(dir, ino, at),
            Self::Cancelled => Ok(()),
            Self::Born { dir, ref name, at, ino, after } => files.create_born(dir, name, ino, at, after),
        }
    }
}
/// The most removals `replay_removals` replays as one batch: its staged
/// list (about five edits each) is searched linearly by the batch's reads.
const REMOVAL_BATCH: usize = 64;
/// Replay the run of removals that starts `changes` (at most REMOVAL_BATCH)
/// as one batch (`Files::remove_batch`, DEV-316(3)), and return how many it
/// replayed. 0 means the caller replays the next change on its own: the
/// run is shorter than two, or the batch refused with the view unchanged.
/// A refusal after smaller batches made a leading part returns that part.
fn replay_removals<'c, W: Wait + 'static>(
    files: &mut FilesView<W>,
    changes: impl Iterator<Item = &'c Change>,
) -> Result<usize, ops::Error> {
    let mut removals = Vec::new();
    for change in changes.take(REMOVAL_BATCH) {
        let Change::Remove { dir, ref name, directory, at } = *change else { break };
        if removals.try_reserve(1).is_err() {
            break;
        }
        removals.push(ops::Removal { dir, name, directory, at });
    }
    if removals.len() < 2 {
        return Ok(0);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _stage = crate::profile::Stage::enter(crate::profile::TAG_REPLAY_UNLINK);
    files.remove_batch(&removals)
}
/// Replay the run of front-end creates (`Born`, and `Create` of an empty
/// regular file) that starts `changes`, at
/// most REMOVAL_BATCH, as one batch (`Files::create_batch`, DEV-318(2)), and
/// return how many it replayed, 0 as `replay_removals` returns it.
fn replay_births<'c, W: Wait + 'static>(
    files: &mut FilesView<W>,
    changes: impl Iterator<Item = &'c Change>,
) -> Result<usize, ops::Error> {
    let mut births = Vec::new();
    for change in changes.take(REMOVAL_BATCH) {
        // A plain create of an empty regular file (an open with O_CREAT and
        // no write) joins the run as well (rig check 14).
        let birth = match *change {
            Change::Born { dir, ref name, at, ino, after } => ops::Birth { dir, name, ino, at, after, plain: false },
            Change::Create { dir, ref name, inode, target: None, at, ino } if inode.mode & 0o170000 == 0o100000 =>
                ops::Birth { dir, name, ino, at, after: inode, plain: true },
            _ => break,
        };
        if births.try_reserve(1).is_err() {
            break;
        }
        births.push(birth);
    }
    if births.len() < 2 {
        return Ok(0);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let _stage = crate::profile::Stage::enter(crate::profile::TAG_REPLAY_CREATE);
    files.create_batch(&births)
}
/// Replay the run of removals or creates that starts `changes` as one batch
/// (`replay_removals`, `replay_births`), and return how many it replayed:
/// 0 when the caller replays the next change on its own.
fn replay_batch<'c, W: Wait + 'static>(
    files: &mut FilesView<W>,
    changes: impl Iterator<Item = &'c Change> + Clone,
) -> Result<usize, ops::Error> {
    match replay_removals(files, changes.clone())? {
        0 => replay_births(files, changes),
        batched => Ok(batched),
    }
}
/// Replay the first of `changes`, or the batch it starts (`replay_batch`),
/// and return how many it replayed: 0 only when `changes` is empty.
fn replay_next<'c, W: Wait + 'static>(
    files: &mut FilesView<W>,
    changes: impl Iterator<Item = &'c Change> + Clone,
) -> Result<usize, ops::Error> {
    let Some(first) = changes.clone().next() else { return Ok(0) };
    let batched = replay_batch(files, changes)?;
    if batched == 0 {
        first.replay(files)?;
    }
    Ok(batched.max(1))
}
#[cfg(all(target_arch = "aarch64", feature = "profile"))]
impl Change {
    /// The profile's stage tag for this change's replay (DEV-316(3)).
    fn profile_tag(&self) -> u32 {
        use crate::profile::{TAG_REPLAY_CREATE, TAG_REPLAY_OTHER, TAG_REPLAY_RMDIR, TAG_REPLAY_UNLINK};
        match self {
            Self::Remove { directory: true, .. } => TAG_REPLAY_RMDIR,
            Self::Remove { .. } => TAG_REPLAY_UNLINK,
            Self::Create { .. } | Self::Born { .. } | Self::Vanished { .. } => TAG_REPLAY_CREATE,
            _ => TAG_REPLAY_OTHER,
        }
    }
}
// nblocks is derived from extents; only preparation and truncation set it.
fn merge_inode(current: &mut Inode, before: &Inode, after: &Inode) {
    macro_rules! merge {
        ($($field:ident),*) => { $(if after.$field != before.$field { current.$field = after.$field; })* };
    }
    merge!(mode, nlink, uid, gid, size, parent, rdev, next_index, created_generation, flags, acl,
        atime, mtime, ctime, btime);
}
impl<W: Wait + 'static> OpenFiles<W> {
    /// Room for `records` changes, taken before the open view changes. An
    /// operation that records twice reserves both at admission.
    fn make_room(&mut self, records: usize) -> Result<(), ops::Error> {
        self.log.as_mut().map_or(Ok(()), |log| log.make_room(records))
    }
    /// The recorded copy of a name or value, taken before the view changes.
    fn copy(&self, bytes: &[u8]) -> Result<Vec<u8>, ops::Error> {
        let mut copy = Vec::new();
        if self.log.is_some() || self.journal.is_some() {
            copy.try_reserve_exact(bytes.len()).map_err(|_| ops::Error::ENOMEM)?;
            copy.extend_from_slice(bytes);
        }
        Ok(copy)
    }
    /// A generation that will not be installed has no view to replay into.
    fn detach_replay(&mut self) -> Option<ReplayLog> {
        self.replay_bounds = None;
        self.log.take()
    }
    fn record(&mut self, change: impl FnOnce() -> Change) {
        if self.log.is_none() && self.journal.is_none() { return; }
        let change = change();
        if let Some(journal) = self.journal.as_mut() { change.journal(journal); }
        self.log_change(change);
    }
    /// N+1's replay record of `change`, while a generation is frozen; the
    /// room was reserved (`make_room`).
    fn log_change(&mut self, change: Change) {
        let Some(log) = self.log.as_mut() else { return; };
        if let Some(bounds) = self.replay_bounds.as_mut() {
            match &change {
                Change::Create { target, .. } => {
                    bounds.growing_edits = bounds.growing_edits.saturating_add(3 + u64::from(target.is_some()));
                }
                Change::Born { .. } => bounds.growing_edits = bounds.growing_edits.saturating_add(3),
                Change::Inode { .. } | Change::Open { .. } | Change::Retain(_) | Change::Vanished { .. } | Change::Cancelled => (),
                // The tighter bound covers simple creates and first writes.
                // Other mutations can alter their replay paths and debt.
                _ => self.replay_bounds = None,
            }
        }
        log.push_back(change);
    }
    // BreenFS v2 front end (design 7). Reads below take the overlay first;
    // method resolution prefers them to FilesView's through Deref.
    fn front_inode(&self, ino: u64) -> Option<Inode> {
        self.front.as_ref()?.inode(ino)
    }
    /// The deferred changes a checkpoint applies (`Cancelled` excluded).
    fn front_live(&self) -> usize {
        self.front_deferred.len() - self.front_cancelled
    }
    /// Whether the front end holds changes the open view's tree lacks.
    fn front_pending(&self) -> bool {
        !self.front_deferred.is_empty() || self.front_frozen_unapplied()
    }
    fn front_frozen_unapplied(&self) -> bool {
        self.front_in_flight && self.front_frozen.as_ref().is_some_and(|list| self.front_frozen_applied < list.len())
    }
    /// N's front-end changes are in the open view's tree (`front_in_flight`).
    fn front_landed(&mut self) {
        self.front_frozen_keys = 0;
        self.front_in_flight = false;
        self.front_frozen = None;
        self.front_frozen_applied = 0;
    }
    /// A mutation that edits the tree directly needs the tree to hold each
    /// earlier change: the caller settled the front end first.
    fn front_guard(&self) -> Result<(), ops::Error> {
        if self.front_pending() { Err(ops::Error::EIO) } else { Ok(()) }
    }
    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, ops::Error> {
        if let Some(front) = &self.front {
            match front.name(dir, name) {
                super::front::Name::Present(ino) => return Ok(ino),
                super::front::Name::Absent => return Err(ops::Error::ENOENT),
                super::front::Name::Unknown => {}
            }
        }
        self.files.lookup(dir, name)
    }
    fn stored_inode(&self, ino: u64) -> Result<Inode, ops::Error> {
        match self.front_inode(ino) {
            Some(inode) => Ok(inode),
            None => self.files.stored_inode(ino),
        }
    }
    fn inode(&self, ino: u64) -> Result<Inode, ops::Error> {
        match self.front_inode(ino) {
            Some(inode) if inode.nlink == 0 && !self.files.inode_open(ino) => Err(ops::Error::ENOENT),
            Some(inode) => Ok(inode),
            None => self.files.inode(ino),
        }
    }
    /// Room for an operation's overlay entries and deferred changes, taken
    /// before it changes anything.
    fn front_reserve(&mut self, names: usize, inodes: usize) -> Result<(), ops::Error> {
        self.front.as_mut().ok_or(ops::Error::EINVAL)?.reserve(names, inodes).map_err(|_| ops::Error::ENOMEM)?;
        self.front_deferred.try_reserve(1).map_err(|_| ops::Error::ENOMEM)
    }
    /// A change the overlay already shows: its journal record now, its tree
    /// edit at the checkpoint (or at materialization). The room was reserved.
    fn front_defer(&mut self, change: Change) {
        self.front_journal(&change);
        self.front_deferred.push(change);
    }
    /// A front-end change's journal record, timed and counted by kind for
    /// the simulator's attribution, whether the change is deferred or
    /// folded into a deferred create (#3635 review).
    fn front_journal(&mut self, change: &Change) {
        #[cfg(test)]
        let (start, kind) = (mutation_cost::now(), match change {
            Change::Create { .. } => 0,
            Change::Inode { .. } => 1,
            Change::Remove { .. } => 2,
            _ => 3,
        });
        if let Some(journal) = self.journal.as_mut() { change.journal(journal); }
        #[cfg(test)]
        {
            use super::front::counters::{add, JOURNAL_N, JOURNAL_NS};
            add(&JOURNAL_NS[kind], mutation_cost::now().saturating_sub(start));
            add(&JOURNAL_N[kind], 1);
        }
    }
    /// Room for an inode edit of `ino`, which the overlay holds, taken
    /// before anything changes: the overlay's entry, and a deferred-list
    /// slot unless the edit folds into the file's create (#3635 review).
    /// A write takes it before its page edit, which no step undoes.
    fn front_reserve_edit(&mut self, ino: u64) -> Result<(), ops::Error> {
        self.front.as_mut().ok_or(ops::Error::EINVAL)?.reserve(0, 1).map_err(|_| ops::Error::ENOMEM)?;
        if self.front_born_alone(ino).is_none() {
            self.front_deferred.try_reserve(1).map_err(|_| ops::Error::ENOMEM)?;
        }
        Ok(())
    }
    /// A name's inode number for a front-end operation that checked the
    /// directory under the same lock: the overlay, then the tree's bucket.
    fn front_lookup(&self, dir: u64, name: &[u8]) -> Result<u64, ops::Error> {
        if let Some(front) = &self.front {
            match front.name(dir, name) {
                super::front::Name::Present(ino) => return Ok(ino),
                super::front::Name::Absent => return Err(ops::Error::ENOENT),
                super::front::Name::Unknown => {}
            }
        }
        self.files.lookup_entry(dir, name)
    }
    /// A create's name check through the front end: the overlay, then one
    /// read of the tree's bucket for a name the overlay does not hold.
    fn front_vacant(&self, dir: u64, name: &[u8]) -> Result<(), ops::Error> {
        let front = self.front.as_ref().ok_or(ops::Error::EINVAL)?;
        let removed = match front.name(dir, name) {
            super::front::Name::Present(_) => return Err(ops::Error::EEXIST),
            super::front::Name::Absent => true,
            super::front::Name::Unknown => false,
        };
        self.files.front_vacant(dir, name, removed)
    }
    /// A front-end rename's room check in the destination name's bucket.
    fn front_rename_room(&self, from: (u64, &[u8]), to: (u64, &[u8])) -> Result<(), ops::Error> {
        self.files.front_rename_room(from, to)
    }
    /// A regular file's create through the front end, after `front_vacant`
    /// under the same mount lock: the checks the tree edit makes, then the
    /// overlay takes the name, the inode and the parent's new size and
    /// times. `parent` is the directory's inode as read under that lock.
    /// `prepare` runs before any change.
    #[allow(clippy::too_many_arguments)]
    fn front_create(
        &mut self,
        dir: u64,
        name: &[u8],
        mut parent: Inode,
        inode: Inode,
        at: Time,
        prepare: impl FnOnce(u64, Inode) -> Result<(), ops::Error>,
    ) -> Result<u64, ops::Error> {
        let local = self.front_next_inode();
        if parent.mode & 0o170000 != 0o040000 || parent.nlink == 0 {
            return Err(ops::Error::ENOTDIR);
        }
        let (ino, birth) = self.files.front_birth(dir, inode, at, local)?;
        let index = parent.next_index;
        parent.next_index = parent.next_index.checked_add(1).ok_or(ops::Error::EMLINK)?;
        parent.size = parent.size.checked_add(1).ok_or(ops::Error::EIO)?;
        parent.mtime = at;
        parent.ctime = at;
        let key = super::front::Namespace::name_key(dir, name).map_err(|_| ops::Error::ENOMEM)?;
        let copy = self.copy(name)?;
        self.front_reserve(1, 2)?;
        prepare(ino, birth)?;
        let (position, record) = (self.front_deferred.len(), self.journal.as_ref().map_or(0, JournalRecords::next));
        let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
        front.set_name(key, Some(ino), index, inode.mode);
        front.set_born(ino, birth, position, record);
        front.set_inode(dir, parent);
        front.take_inode(0, local);
        super::front::counters::add(&super::front::counters::CREATES, 1);
        self.front_defer(Change::Create { dir, name: copy, inode, target: None, at, ino });
        Ok(ino)
    }
    /// A non-directory's last unlink through the front end: the overlay
    /// takes the name's removal, the victim's nlink 0 and the parent's new
    /// size and times. The caller checked the victim (closed, one link).
    /// `inode` and `parent` are the victim's and the directory's inodes as
    /// read under the same mount lock.
    #[allow(clippy::too_many_arguments)]
    fn front_unlink(&mut self, dir: u64, name: &[u8], victim: u64, mut inode: Inode, mut parent: Inode, at: Time)
        -> Result<(), ops::Error>
    {
        if inode.nlink != 1 || inode.mode & 0o170000 == 0o040000 {
            return Err(ops::Error::EINVAL);
        }
        super::ops::valid_name(name)?;
        inode.nlink = 0;
        inode.ctime = at;
        parent.size = parent.size.checked_sub(1).ok_or(ops::Error::EIO)?;
        parent.mtime = at;
        parent.ctime = at;
        let key = super::front::Namespace::name_key(dir, name).map_err(|_| ops::Error::ENOMEM)?;
        let copy = self.copy(name)?;
        self.front_reserve(1, 2)?;
        let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
        front.set_name(key, None, 0, 0);
        front.set_inode(victim, inode);
        front.set_inode(dir, parent);
        super::front::counters::add(&super::front::counters::UNLINKS, 1);
        self.front_defer(Change::Remove { dir, name: copy, directory: false, at });
        Ok(())
    }
    /// Where `ino`'s create sits in the deferred list, when an edit of it
    /// can be folded into that create (design 7.3): the overlay's birth is
    /// current, so the list keeps its indices, and no edit of the file was
    /// deferred after the create. A rename ends the birth, so no later
    /// change in the list touches the file's inode.
    fn front_born_alone(&self, ino: u64) -> Option<usize> {
        let birth = self.front.as_ref()?.birth(ino)?;
        if birth.edits() != Some(&[]) {
            return None;
        }
        match self.front_deferred.get(birth.create)? {
            Change::Create { ino: created, target: None, .. } | Change::Born { ino: created, .. } if *created == ino =>
                Some(birth.create),
            _ => None,
        }
    }
    /// Whether a journal entry took the record of `victim`'s current birth
    /// (the profile kernel's `SF_TAKEN` count, DEV-330(2)).
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    fn front_create_taken(&self, victim: u64) -> bool {
        let Some(birth) = self.front.as_ref().and_then(|front| front.birth(victim)) else { return false };
        birth.edits().is_some() && self.journal.as_ref().is_some_and(|records| birth.record < records.first)
    }
    /// Whether `victim`'s last unlink cancels its create (design 7.2): the
    /// open generation's front end created it, its create and inode edits
    /// are still in the deferred list at the indices the overlay noted, and
    /// the record buffer was not refused. A journal entry that took the
    /// create's record does not prevent it (DEV-330(2)): the journal keeps
    /// the create, its edits and the unlink's Remove in order, so a
    /// recovery from any prefix of the entries reaches that prefix's state,
    /// and the checkpoint that applies `Vanished` contains the create, its
    /// edits and the Remove, so no replay after it runs them.
    fn front_cancellable(&self, victim: u64) -> bool {
        let Some(birth) = self.front.as_ref().and_then(|front| front.birth(victim)) else { return false };
        birth.edits().is_some() && self.journal.as_ref().is_some_and(|records| !records.refused)
    }
    /// A last unlink that cancels the file's create (`front_cancellable`):
    /// the create's place in the deferred list takes `Vanished` (the
    /// directory's index and times and the inode number advance as the
    /// create's did), the file's inode edits become `Cancelled`, and the
    /// unlink defers only the directory's inode change, so the checkpoint
    /// writes no inode, entry or orphan for the file. The journal takes the
    /// unlink's record as usual: with the create's record still unwritten,
    /// a replay applies both or neither. The caller checked the victim as
    /// for `front_unlink`.
    #[allow(clippy::too_many_arguments)]
    fn front_cancel(&mut self, dir: u64, name: &[u8], victim: u64, mut inode: Inode, mut after: Inode, at: Time)
        -> Result<(), ops::Error>
    {
        if inode.nlink != 1 || inode.mode & 0o170000 == 0o040000 {
            return Err(ops::Error::EINVAL);
        }
        super::ops::valid_name(name)?;
        let before = after;
        inode.nlink = 0;
        inode.ctime = at;
        after.size = after.size.checked_sub(1).ok_or(ops::Error::EIO)?;
        after.mtime = at;
        after.ctime = at;
        let birth = self.front.as_ref().and_then(|front| front.birth(victim)).ok_or(ops::Error::EIO)?;
        let edits = birth.edits().ok_or(ops::Error::EIO)?;
        let created_at = match self.front_deferred.get(birth.create) {
            Some(Change::Create { dir: created_in, name: created, ino, at, target: None, .. }
                | Change::Born { dir: created_in, name: created, ino, at, .. })
                if *ino == victim && *created_in == dir && created[..] == *name => *at,
            _ => return Err(ops::Error::EIO),
        };
        if edits.iter().any(|&index| !matches!(self.front_deferred.get(index),
            Some(Change::Inode { ino, .. } | Change::Touch { ino, .. }) if *ino == victim))
        {
            return Err(ops::Error::EIO);
        }
        let key = super::front::Namespace::name_key(dir, name).map_err(|_| ops::Error::ENOMEM)?;
        let copy = self.copy(name)?;
        self.front_reserve(1, 2)?;
        for &index in edits {
            self.front_deferred[index] = Change::Cancelled;
        }
        self.front_deferred[birth.create] = Change::Vanished { dir, ino: victim, at: created_at };
        let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
        front.set_name(key, None, 0, 0);
        front.set_inode(victim, inode);
        front.end_birth(victim);
        front.set_inode(dir, after);
        super::front::counters::add(&super::front::counters::UNLINKS, 1);
        super::front::counters::add(&super::front::counters::CANCELLED, 1);
        if let Some(journal) = self.journal.as_mut() {
            Change::Remove { dir, name: copy, directory: false, at }.journal(journal);
        }
        self.front_cancelled += edits.len();
        // Neither `Vanished` nor this change moves the directory's size, so
        // the tree's size is right after each change. The unlink sets the
        // directory's times only; an inode change of the same directory at
        // the list's end takes them instead of a new entry, since a merge of
        // the two sets the same fields to the same values.
        let times = |previous: Inode| Inode { mtime: at, ctime: at, ..previous };
        match self.front_deferred.last_mut() {
            Some(Change::Inode { ino, after: last, .. }) if *ino == dir => *last = times(*last),
            _ => self.front_deferred.push(Change::Inode { ino: dir, before, after: times(before) }),
        }
        Ok(())
    }
    /// An inode's attribute change through the front end (DEV-306): the
    /// overlay takes the changed inode and the deferred list an inode edit,
    /// as for an inode the overlay already holds, so the change leaves the
    /// deferred list deferred. The caller checked the inode under the same
    /// lock.
    fn front_setattr(&mut self, ino: u64, attrs: &ops::SetAttr, at: Time) -> Result<(), ops::Error> {
        let before = self.stored_inode(ino)?;
        let mut after = before;
        super::ops::apply_attrs(&mut after, attrs, at)?;
        self.front_put_inode(ino, before, after)
    }
    /// A non-directory's rename through the front end (DEV-306), after the
    /// caller's checks under the same lock: the overlay takes both names,
    /// both directories' sizes, index and times, the file's ctime and a
    /// replaced file's last link, as `ops::rename` changes them; the tree
    /// edit waits for the checkpoint. `victim` is a replaced name's closed,
    /// singly linked file. Neither file's create can be cancelled after
    /// this: the rename's change follows the create in the list.
    #[allow(clippy::too_many_arguments)]
    fn front_rename(
        &mut self,
        (from_dir, from): (u64, &[u8]),
        (to_dir, to): (u64, &[u8]),
        source: u64,
        mut inode: Inode,
        mut from_parent: Inode,
        to_parent: Inode,
        victim: Option<(u64, Inode)>,
        at: Time,
    ) -> Result<(), ops::Error> {
        if inode.mode & 0o170000 == 0o040000 || victim.is_some_and(|(ino, _)| ino == source) {
            return Err(ops::Error::EINVAL);
        }
        super::ops::valid_name(from)?;
        super::ops::valid_name(to)?;
        from_parent.size = from_parent.size.checked_sub(1).ok_or(ops::Error::EIO)?;
        from_parent.mtime = at;
        from_parent.ctime = at;
        let mut to_parent = if to_dir == from_dir { from_parent } else { to_parent };
        let victim = match victim {
            Some((ino, mut replaced)) => {
                if replaced.nlink != 1 || replaced.mode & 0o170000 == 0o040000 {
                    return Err(ops::Error::EINVAL);
                }
                replaced.nlink = 0;
                replaced.ctime = at;
                to_parent.size = to_parent.size.checked_sub(1).ok_or(ops::Error::EIO)?;
                Some((ino, replaced))
            }
            None => None,
        };
        let index = to_parent.next_index;
        to_parent.next_index = to_parent.next_index.checked_add(1).ok_or(ops::Error::EMLINK)?;
        to_parent.size = to_parent.size.checked_add(1).ok_or(ops::Error::EIO)?;
        to_parent.mtime = at;
        to_parent.ctime = at;
        inode.ctime = at;
        let from_key = super::front::Namespace::name_key(from_dir, from).map_err(|_| ops::Error::ENOMEM)?;
        let to_key = super::front::Namespace::name_key(to_dir, to).map_err(|_| ops::Error::ENOMEM)?;
        let (from_copy, to_copy) = (self.copy(from)?, self.copy(to)?);
        self.front_reserve(2, 4)?;
        let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
        front.set_name(from_key, None, 0, 0);
        front.set_name(to_key, Some(source), index, inode.mode);
        front.set_inode(source, inode);
        front.end_birth(source);
        if let Some((ino, replaced)) = victim {
            front.set_inode(ino, replaced);
            front.end_birth(ino);
        }
        if to_dir != from_dir {
            front.set_inode(from_dir, from_parent);
        }
        front.set_inode(to_dir, to_parent);
        super::front::counters::add(&super::front::counters::RENAMES, 1);
        self.front_defer(Change::Rename { from_dir, from: from_copy, to_dir, to: to_copy, at });
        Ok(())
    }
    /// A directory listing through the overlay (design 7): the tree's
    /// entries whose names the overlay does not hold, then the overlay's
    /// present names in index order. A front-end create takes the parent's
    /// next index, and a tree edit settles the front end first, so each
    /// overlay entry's index follows each listed tree entry's and the
    /// cookies (index + 1) stay ordered.
    fn front_read_directory(
        &self,
        dir: u64,
        mut cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<Result<u64, Errno>, ops::Error> {
        let Some(front) = self.front.as_ref().filter(|front| front.names_in(dir)) else {
            return read_directory(self, dir, cookie, sink);
        };
        let start = cookie;
        let mut outcome = Ok(true);
        self.files.visit_directory_names(dir, start, &mut |next, ino, kind, name| {
            if front.name(dir, name) != super::front::Name::Unknown {
                return true;
            }
            let accepted = record_kind(kind).and_then(|kind| sink(DirName { ino, kind, name }, next));
            match accepted {
                Ok(true) => { cookie = next; true }
                result => { outcome = result; false }
            }
        })?;
        match outcome {
            Ok(true) => (),
            Ok(false) => return Ok(Ok(cookie)),
            Err(error) => return Ok(Err(error)),
        }
        // The base walk has checked the directory. At or beyond the visible
        // parent's next index there are no front names to collect. Recheck
        // the index on each call so a create after EOF is visible.
        if start > 2 && front.inode(dir).is_some_and(|inode| start >= inode.next_index) {
            return Ok(Ok(cookie));
        }
        let mut added = Vec::new();
        added.try_reserve_exact(front.entries(dir).count()).map_err(|_| ops::Error::ENOMEM)?;
        added.extend(front.entries(dir).filter(|&(_, _, index, _)| index >= start.max(2)));
        added.sort_unstable_by_key(|&(_, _, index, _)| index);
        for (name, ino, index, file_type) in added {
            // The name's own type bits: the create's, which no edit changes.
            let kind = match kind(file_type) {
                Ok(kind) => kind,
                Err(error) => return Ok(Err(error)),
            };
            match sink(DirName { ino, kind, name }, index + 1) {
                Ok(true) => cookie = index + 1,
                Ok(false) => break,
                Err(error) => return Ok(Err(error)),
            }
        }
        Ok(Ok(cookie))
    }
    /// An inode the overlay holds is stored there, with its record. An edit
    /// of a file whose create the deferred list still holds, with no edit of
    /// it deferred since, is folded into that create (design 7.3): the list
    /// keeps one change per file a create, a write and a close make, rather
    /// than two, and the journal still takes the edit's own record.
    fn front_put_inode(&mut self, ino: u64, before: Inode, inode: Inode) -> Result<(), ops::Error> {
        self.front_reserve_edit(ino)?;
        if let Some(index) = self.front_born_alone(ino) {
            let entry = &mut self.front_deferred[index];
            match entry {
                Change::Born { after, .. } => *after = inode,
                Change::Create { dir, name, at, .. } => {
                    let born = Change::Born { dir: *dir, name: core::mem::take(name), at: *at, ino, after: inode };
                    *entry = born;
                }
                _ => return Err(ops::Error::EIO),
            }
            self.front.as_mut().ok_or(ops::Error::EINVAL)?.set_inode(ino, inode);
            super::front::counters::add(&super::front::counters::INODE_EDITS, 1);
            super::front::counters::add(&super::front::counters::FOLDED_EDITS, 1);
            self.front_journal(&Change::Inode { ino, before, after: inode });
            return Ok(());
        }
        let position = self.front_deferred.len();
        let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
        front.set_inode(ino, inode);
        front.note_edit(ino, position);
        super::front::counters::add(&super::front::counters::INODE_EDITS, 1);
        self.front_defer(Change::Inode { ino, before, after: inode });
        Ok(())
    }
    /// The first part of a settle: a frozen generation's list, applied to
    /// the scratch fork unrecorded (N's next view holds it already). The
    /// list leaves its indices: no create is cancelled after a settle.
    fn front_apply_frozen(&mut self) -> Result<(), ops::Error> {
        if let Some(front) = self.front.as_mut() { front.forget_births(); }
        if let Some(frozen) = self.front_frozen.clone() {
            if self.front_in_flight && self.front_frozen_applied < frozen.len() {
                // Before N's install the fork needs the list; after it (a
                // replay pending) N's next view holds it already.
                let landing = self.front_installed.is_some();
                use super::front::counters::{add, FROZEN_EARLY, FROZEN_LANDING};
                add(if landing { &FROZEN_LANDING } else { &FROZEN_EARLY }, 1);
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let mut lap = crate::profile::Lap::start();
                while self.front_frozen_applied < frozen.len() {
                    preemption_point();
                    // A run of removals goes as one batch.
                    self.front_frozen_applied += replay_next(&mut self.files, frozen[self.front_frozen_applied..].iter())?;
                }
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::WORK_FM + if landing { crate::profile::FM_LANDING } else { crate::profile::FM_EARLY });
            }
        }
        Ok(())
    }
    /// Apply the deferred changes to the open view's tree, in order. The
    /// caller holds no frozen generation and no pending replay, so the tree
    /// holds each change before them. A refusal leaves the applied prefix
    /// applied and dropped from the list; the overlay still describes the
    /// rest, so a later call continues.
    fn front_materialize(&mut self) -> Result<(), ops::Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut total = crate::profile::Lap::start();
        let result = self.front_materialize_timed();
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        total.lap(crate::profile::WORK_FM_TOTAL);
        result
    }
    fn front_materialize_timed(&mut self) -> Result<(), ops::Error> {
        self.front_apply_frozen()?;
        // While N is frozen, N+1's replay record takes each change, as a tree
        // edit's own record would; its journal record is written already.
        // The log reserves at most a page at a time (`ReplayLog::make_room`),
        // so the list goes a page at a time: room, then the page's changes.
        // Neither conversion of the list allocates.
        let mut list = VecDeque::from(core::mem::take(&mut self.front_deferred));
        let mut applied = 0;
        let mut result = Ok(());
        while !list.is_empty() && result.is_ok() {
            // With no replay log the list needs no room: one pass takes it.
            let page = if self.log.is_some() { list.len().min(REPLAY_PAGE_RECORDS) } else { list.len() };
            if let Err(error) = self.make_room(page) {
                result = Err(error);
                break;
            }
            let mut left = page;
            while left > 0 {
                // A run of removals or creates goes as one batch, then is
                // logged in order.
                match replay_batch(&mut self.files, list.iter().take(left)) {
                    Ok(0) => {}
                    Ok(batched) => {
                        for change in list.drain(..batched) {
                            self.log_change(change);
                        }
                        applied += batched;
                        left -= batched;
                        continue;
                    }
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
                left -= 1;
                let Some(change) = list.pop_front() else { break; };
                preemption_point();
                if let Err(error) = change.replay(&mut self.files) {
                    list.push_front(change);
                    result = Err(error);
                    break;
                }
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _stage = crate::profile::Stage::enter(change.profile_tag());
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let mut lap = crate::profile::ReplayLap::start();
                self.log_change(change);
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::DR_LOG);
                applied += 1;
            }
        }
        self.front_cancelled = list.iter().filter(|change| matches!(change, Change::Cancelled)).count();
        self.front_deferred = Vec::from(list);
        super::front::counters::add(&super::front::counters::MATERIALIZED_CHANGES, applied as u64);
        result?;
        super::front::counters::add(&super::front::counters::MATERIALIZED, 1);
        if let Some(front) = self.front.as_mut() { front.clear(); }
        // The open transaction holds them now; their grants stay retained.
        self.front_priced_reset();
        Ok(())
    }
    /// The inode number the front end's next create takes (`front_create`).
    fn front_next_inode(&self) -> u64 {
        let tree = self.files.next_local_inode();
        self.front.as_ref().map_or(tree, |front| front.peek_inode(0, tree))
    }
    /// A new pricing for the front end: the tree holds the changes priced
    /// so far (a settle), or a freeze moved them to the frozen generation.
    fn front_priced_reset(&mut self) {
        self.front_keys = 0;
        self.front_space = 0;
        self.front_objects.clear();
        self.front_nodes.clear();
        self.front_inodes = 0..0;
    }
    /// Whether this generation's front-end bound priced `ino`'s items: an
    /// object it walked, or a new inode in the priced run.
    fn front_priced(&self, ino: u64) -> bool {
        self.front_inodes.contains(&ino) || self.front_objects.contains(&ino)
    }
    pub(super) fn put_inode(&mut self, ino: u64, inode: Inode) -> Result<(), ops::Error> {
        self.replay_bounds = None;
        self.put_reserved_inode(ino, inode)
    }
    fn put_reserved_inode(&mut self, ino: u64, inode: Inode) -> Result<(), ops::Error> {
        self.make_room(1)?;
        let before = self.replay_before(ino)?;
        self.put_recorded_inode(ino, before, inode)
    }
    /// The stored inode N+1's replay record compares against, while a
    /// generation is frozen. A caller that edits pages reads it before that
    /// edit, so a refused copy returns before the edit (E1-15 review C4).
    fn replay_before(&self, ino: u64) -> Result<Option<Inode>, ops::Error> {
        if self.log.is_some() || self.journal.is_some() { self.stored_inode(ino).map(Some) } else { Ok(None) }
    }
    /// Store `inode` with the replay record `before` names; the room for the
    /// record is the caller's.
    fn put_recorded_inode(&mut self, ino: u64, before: Option<Inode>, inode: Inode) -> Result<(), ops::Error> {
        if self.front_inode(ino).is_some() {
            return self.front_put_inode(ino, before.ok_or(ops::Error::EIO)?, inode);
        }
        self.make_room(1)?;
        store_inode(&mut self.files, ino, inode)?;
        if let Some(before) = before { self.record(|| Change::Inode { ino, before, after: inode }); }
        Ok(())
    }
    /// Plan and reserve the edit storing `inode`, before a page edit that
    /// it follows (review C2). The record's room is the caller's.
    /// The stored bytes are planned exactly, so the edit draws its value from the plan.
    fn prepare_inode(&mut self, ino: u64, inode: Inode) -> Result<ops::Prepared, ops::Error> {
        if self.front_inode(ino).is_some() {
            // The overlay stores it (`put_prepared_inode`): an empty plan,
            // and the overlay's room for it.
            self.front_reserve_edit(ino)?;
            return self.files.prepare(|_| Ok(())).map(|((), prepared)| prepared);
        }
        self.files.prepare(|files| files.put_inode(ino, inode)).map(|((), prepared)| prepared)
    }
    /// Store the inode `prepare_inode` planned, with the replay record `before` names.
    fn put_prepared_inode(&mut self, ino: u64, before: Option<Inode>, inode: Inode, prepared: ops::Prepared)
        -> Result<(), ops::Error> {
        if self.front_inode(ino).is_some() {
            self.files.apply_prepared(prepared)?;
            return self.front_put_inode(ino, before.ok_or(ops::Error::EIO)?, inode);
        }
        self.make_room(1)?;
        self.files.apply_prepared(prepared)?;
        if let Some(before) = before { self.record(|| Change::Inode { ino, before, after: inode }); }
        Ok(())
    }
    /// Plan and reserve a shrink's first trim batch past `size`, its TRIM
    /// item when extents remain past the batch, and the edit storing `inode`
    /// with the trimmed nblocks, before the page edit they follow (review C2,
    /// DEV-97(3)). Returns the inode the plan stores. The records' room is
    /// the caller's.
    fn prepare_trim(&mut self, ino: u64, size: u64, mut inode: Inode)
        -> Result<(Inode, ops::Prepared), ops::Error> {
        self.front_guard()?;
        self.files.prepare(|files| {
            inode.nblocks = files.trim(ino, size)?;
            files.put_inode(ino, inode)?;
            Ok(inode)
        })
    }
    /// One batch of `ino`'s pending trim as its own unit, planned and
    /// reserved before its first change, with its replay record (DEV-97(3)).
    /// Returns whether the trim is still pending.
    fn trim_step(&mut self, ino: u64) -> Result<bool, ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let more = self.files.trim_step(ino)?;
        self.record(|| Change::TrimStep { ino });
        Ok(more)
    }
    /// Apply what `prepare_trim` planned, with its trim record and the
    /// inode record `before` names.
    fn put_prepared_trim(&mut self, ino: u64, size: u64, before: Option<Inode>, inode: Inode,
        prepared: ops::Prepared) -> Result<(), ops::Error> {
        self.make_room(2)?;
        self.files.apply_prepared(prepared)?;
        self.record(|| Change::Trim { ino, size });
        if let Some(before) = before { self.record(|| Change::Inode { ino, before, after: inode }); }
        Ok(())
    }
    fn record_touches(&mut self, ino: u64, older: Stamps, open: Stamps) -> Result<bool, ops::Error> {
        if let Some(before) = self.front_inode(ino) {
            let mut inode = before;
            let mut changed = touched_inode(&mut inode, older);
            changed |= touched_inode(&mut inode, open);
            if changed {
                self.front_reserve(0, 1)?;
                let position = self.front_deferred.len();
                let front = self.front.as_mut().ok_or(ops::Error::EINVAL)?;
                front.set_inode(ino, inode);
                front.note_edit(ino, position);
                if let Some(journal) = self.journal.as_mut() {
                    journal.push(&super::journal_apply::Record::Times {
                        ino, atime: inode.atime, mtime: inode.mtime, ctime: inode.ctime,
                    });
                }
                self.front_deferred.push(Change::Touch { ino, older, open });
            }
            return Ok(changed);
        }
        self.make_room(1)?;
        let changed = apply_inode_touches(&mut self.files, ino, older, open)?;
        if changed {
            // The journal keeps the times the touch left (design 2.3).
            if let Some(journal) = self.journal.as_mut() {
                match self.files.stored_inode(ino) {
                    Ok(inode) => journal.push(&super::journal_apply::Record::Times {
                        ino, atime: inode.atime, mtime: inode.mtime, ctime: inode.ctime,
                    }),
                    Err(_) => journal.refused = true,
                }
            }
            self.record(|| Change::Touch { ino, older, open });
        }
        Ok(changed)
    }
    fn set_inode_open(&mut self, ino: u64, open: bool) -> Result<(), ops::Error> {
        self.make_room(1)?;
        self.files.set_inode_open(ino, open)?;
        self.record(|| Change::Open { ino, open });
        Ok(())
    }
    #[cfg(test)]
    fn retain_open_inodes(&mut self, inodes: BTreeSet<u64>) {
        if self.log.is_some() {
            self.make_room(1).expect("host replay page");
            let mut set = OrderedSet::new();
            for &ino in &inodes { set.try_insert(ino).expect("host open-inode copy"); }
            self.record(|| Change::Retain(Arc::new(set)));
        }
        self.files.retain_open_inodes(inodes).expect("host open-inode snapshot");
    }
    fn snapshot(&mut self, name: &[u8], read_only: bool) -> Result<u64, ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        let id = self.files.snapshot(name, read_only)?;
        self.record(|| Change::Snapshot { name: copy, read_only, id });
        Ok(id)
    }
    fn create_empty_root(&mut self, name: &[u8], at: Time) -> Result<u64, ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        let id = self.files.create_empty_root(name, at)?;
        self.record(|| Change::CreateRoot { name: copy, at, id });
        Ok(id)
    }
    fn rename_root(&mut self, from: &[u8], to: &[u8]) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let from_copy = self.copy(from)?;
        let to_copy = self.copy(to)?;
        self.files.rename_root(from, to)?;
        self.record(|| Change::RenameRoot { from: from_copy, to: to_copy });
        Ok(())
    }
    fn delete_root(&mut self, name: &[u8]) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        self.files.delete_root(name)?;
        self.record(|| Change::DeleteRoot { name: copy });
        Ok(())
    }
    fn setattr(&mut self, ino: u64, attrs: &ops::SetAttr, at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        self.files.setattr(ino, attrs, at)?;
        self.record(|| Change::Setattr { ino, attrs: attrs.clone(), at });
        Ok(())
    }
    fn create_node_prepared(
        &mut self,
        dir: u64,
        name: &[u8],
        inode: Inode,
        target: Option<&[u8]>,
        at: Time,
        prepare: impl FnOnce(u64, Inode) -> Result<(), ops::Error>,
    ) -> Result<u64, ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        let target_copy = target.map(|bytes| self.copy(bytes)).transpose()?;
        let ino = self.files.create_node_prepared(dir, name, inode, target, at, prepare)?;
        self.record(|| Change::Create { dir, name: copy, inode, target: target_copy, at, ino });
        Ok(ino)
    }
    fn link(&mut self, ino: u64, dir: u64, name: &[u8], at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        self.files.link(ino, dir, name, at)?;
        self.record(|| Change::Link { ino, dir, name: copy, at });
        Ok(())
    }
    fn rmdir(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        self.files.rmdir(dir, name, at)?;
        self.record(|| Change::Remove { dir, name: copy, directory: true, at });
        Ok(())
    }
    fn unlink(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        self.files.unlink(dir, name, at)?;
        self.record(|| Change::Remove { dir, name: copy, directory: false, at });
        Ok(())
    }
    fn rename(&mut self, from_dir: u64, from: &[u8], to_dir: u64, to: &[u8], at: Time)
        -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let (from_copy, to_copy) = (self.copy(from)?, self.copy(to)?);
        self.files.rename(from_dir, from, to_dir, to, at)?;
        self.record(|| Change::Rename { from_dir, from: from_copy, to_dir, to: to_copy, at });
        Ok(())
    }
    fn exchange(&mut self, from_dir: u64, from: &[u8], to_dir: u64, to: &[u8], at: Time)
        -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let (from_copy, to_copy) = (self.copy(from)?, self.copy(to)?);
        self.files.exchange(from_dir, from, to_dir, to, at)?;
        self.record(|| Change::Exchange { from_dir, from: from_copy, to_dir, to: to_copy, at });
        Ok(())
    }
    fn xattr(&mut self, ino: u64, name: &[u8], value: Option<&[u8]>, at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(1)?;
        let copy = self.copy(name)?;
        let value_copy = value.map(|bytes| self.copy(bytes)).transpose()?;
        self.files.apply_xattr(ino, name, value, at)?;
        self.record(|| Change::Xattr { ino, name: copy, value: value_copy, at });
        Ok(())
    }
    /// Store or remove `ino`'s ACL attributes, and its inode as `apply` leaves
    /// it, as one planned operation: a refusal changes nothing, so the mode
    /// and the ACL never disagree.
    fn set_acls<'e>(&mut self, ino: u64, edits: impl Iterator<Item = (Option<&'e [u8]>, &'static [u8])> + Clone,
        apply: impl FnOnce(&mut Inode), at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        self.make_room(3)?;
        let mut changes = [None, None];
        for (slot, (value, name)) in changes.iter_mut().zip(edits.clone()) {
            let value = value.map(|bytes| self.copy(bytes)).transpose()?;
            *slot = Some(Change::Xattr { ino, name: self.copy(name)?, value, at });
        }
        let (before, after) = self.files.staged_whole(|files| {
            for (value, name) in edits {
                files.apply_xattr(ino, name, value, at)?;
            }
            let before = files.inode(ino)?;
            let mut after = before;
            apply(&mut after);
            files.put_inode(ino, after)?;
            Ok((before, after))
        })?;
        self.replay_bounds = None;
        for change in changes.into_iter().flatten() { self.record(|| change); }
        self.record(|| Change::Inode { ino, before, after });
        Ok(())
    }
    /// Replace `ino`'s inode flags and set its ctime (ioctl_iflags(2)). The
    /// journal and N+1's replay carry it as an INODE record.
    fn set_flags(&mut self, ino: u64, flags: u32, at: Time) -> Result<(), ops::Error> {
        self.front_guard()?;
        let mut inode = self.inode(ino)?;
        inode.flags = flags;
        inode.ctime = at;
        self.put_inode(ino, inode)
    }
}
// The VNode pin queues its final release without mount locking or I/O.
struct NodePin<W: Wait + 'static> {
    mount: Arc<Mount<W>>,
    touched: Arc<TouchedTimes>,
    // The VNode's cache, which the mount's cache index may outlive it with.
    cache: MapWeak,
    // A candidate that never joined the overlay table has no close to
    // settle. Only locked opens also own a transaction open-inode entry.
    interned: AtomicBool,
    attached: AtomicBool,
    orphaned: AtomicBool,
}
impl<W: Wait + 'static> Drop for NodePin<W> {
    fn drop(&mut self) {
        if let Some(overlay) = self.mount.overlay.get() {
            if !self.interned.load(Ordering::Relaxed) {
                return;
            }
            let released = overlay.pins.lock().remove(&self.touched);
            drop(released);
            if !self.attached.load(Ordering::Relaxed) {
                return;
            }
        }
        self.mount.events.push(&self.touched);
        // Settle the close promptly when it leaves cleanup work or dirty
        // cache pages. The worker owns the transaction and the cache index.
        if self.orphaned.load(Ordering::Acquire) || self.cache.alive_dirty() {
            self.mount.signal.released.store(true, Ordering::Release);
            self.mount.signal.worker.wake();
        }
    }
}
const INODE_HEAP_CAP: usize = 2 * 1024 * 1024;
const INODES_PER_CHUNK: usize = 64;
#[cfg(any(target_os = "none", target_os = "breenix"))]
static INODE_HEAP: CacheBudget = CacheBudget::new();

#[cfg(not(any(target_os = "none", target_os = "breenix")))]
static HOST_INODE_HEAPS: Mutex<Vec<(u64, Weak<CacheBudget>)>> = Mutex::new(Vec::new());

#[cfg(not(any(target_os = "none", target_os = "breenix")))]
fn forget_inode_heap(budget: &CacheBudget) {
    let mut heaps = HOST_INODE_HEAPS.lock();
    // A concurrent charge may already have installed a new budget for the
    // same thread. Remove only the reference to the one being destroyed.
    heaps.retain(|(_, weak)| !core::ptr::eq(weak.as_ptr(), budget));
    if heaps.is_empty() {
        *heaps = Vec::new();
    }
}

/// The system-wide inode-cache budget. A host test thread has one of its own,
/// as the decoded-node budget does, so a check's mount caches its inodes
/// whatever the mounts of the checks beside it hold (#3624).
#[cfg(any(target_os = "none", target_os = "breenix"))]
fn charge_inode_heap(bytes: usize, limit: usize) -> Option<CacheCharge> {
    INODE_HEAP.charge(bytes, limit)
}
#[cfg(not(any(target_os = "none", target_os = "breenix")))]
fn charge_inode_heap(bytes: usize, limit: usize) -> Option<CacheCharge> {
    extern crate std;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::thread_local! {
        static OWNER: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    let owner = OWNER.with(|id| *id);
    let existing = HOST_INODE_HEAPS.lock().iter()
        .filter(|(id, _)| *id == owner)
        .find_map(|(_, budget)| budget.upgrade());
    let budget = if let Some(budget) = existing {
        budget
    } else {
        // No TLS destructor to register: that can allocate infallibly in an
        // OOM sweep. Only this thread can create a budget for its owner ID.
        // Allocate outside the lock: an Arc refusal drops its argument.
        let budget = Arc::try_new(CacheBudget::new(Some(forget_inode_heap))).ok()?;
        let mut heaps = HOST_INODE_HEAPS.lock();
        heaps.try_reserve(1).ok()?;
        heaps.push((owner, Arc::downgrade(&budget)));
        budget
    };
    CacheCharge::shared(&budget, bytes, limit)
}

type InodeSlot = Option<(u64, Inode)>;

// Direct indexing avoids linear scans. Allocate groups of slots as touched so
// a mount with a few active inodes needs only a small part of its RAM budget.
struct InodeCache {
    limit: usize,
    pages: Vec<Option<InodeCacheChunk>>,
    table_charge: Option<CacheCharge>,
}

struct InodeCacheChunk {
    slots: Vec<InodeSlot>,
    _charge: CacheCharge,
}

impl InodeCache {
    fn new(ram: usize) -> Self {
        Self { limit: (ram / 256).min(INODE_HEAP_CAP), pages: Vec::new(), table_charge: None }
    }

    fn index(&self, ino: u64) -> (usize, usize) {
        // Fold in the namespace tag used for an included default tree.
        let slots = self.pages.len() * INODES_PER_CHUNK;
        let index = ((ino ^ (ino >> 32)) % slots as u64) as usize;
        (index / INODES_PER_CHUNK, index % INODES_PER_CHUNK)
    }

    fn get(&self, ino: u64) -> Option<Inode> {
        if self.pages.is_empty() {
            return None;
        }
        let (page, slot) = self.index(ino);
        self.pages[page].as_ref()?.slots[slot]
            .filter(|&(cached, _)| cached == ino)
            .map(|(_, inode)| inode)
    }

    fn insert(&mut self, ino: u64, inode: Inode) {
        let chunk_bytes = INODES_PER_CHUNK * core::mem::size_of::<InodeSlot>();
        let table_slot = core::mem::size_of::<Option<InodeCacheChunk>>();
        if self.table_charge.is_none() {
            let count = self.limit / (chunk_bytes + table_slot);
            if count == 0 {
                return;
            }
            let Some(charge) = charge_inode_heap(count * table_slot, self.limit) else { return };
            if self.pages.try_reserve_exact(count).is_err() {
                return;
            }
            self.pages.resize_with(count, || None);
            self.table_charge = Some(charge);
        }
        let (page, slot) = self.index(ino);
        let page = &mut self.pages[page];
        if page.is_none() {
            let Some(charge) = charge_inode_heap(chunk_bytes, self.limit) else { return };
            let mut slots = Vec::new();
            if slots.try_reserve_exact(INODES_PER_CHUNK).is_err() {
                return;
            }
            slots.resize(INODES_PER_CHUNK, None);
            *page = Some(InodeCacheChunk { slots, _charge: charge });
        }
        if let Some(page) = page {
            page.slots[slot] = Some((ino, inode));
        }
    }

    fn invalidate(&mut self, ino: u64) {
        if self.pages.is_empty() {
            return;
        }
        let (page, slot) = self.index(ino);
        if let Some(page) = &mut self.pages[page] {
            if page.slots[slot].is_some_and(|(cached, _)| cached == ino) {
                page.slots[slot] = None;
            }
        }
    }

    fn clear(&mut self) {
        self.pages.fill_with(|| None);
    }

    /// Give back the chunks and their table; the next insert sizes the
    /// table again.
    fn release(&mut self) {
        self.pages = Vec::new();
        self.table_charge = None;
    }

    fn any(&self, matches: impl Fn(u64) -> bool) -> bool {
        self.pages.iter().flatten().flat_map(|page| page.slots.iter())
            .any(|slot| slot.is_some_and(|(ino, _)| matches(ino)))
    }

    /// Visit each cached inode once; `keep` returning false drops it.
    /// Bounded by the cache's RAM budget (at most INODE_HEAP_CAP).
    fn retain(&mut self, mut keep: impl FnMut(u64) -> bool) -> usize {
        let mut dropped = 0;
        for slot in self.pages.iter_mut().flatten().flat_map(|page| page.slots.iter_mut()) {
            if slot.is_some_and(|(ino, _)| !keep(ino)) {
                *slot = None;
                dropped += 1;
            }
        }
        dropped
    }
}
impl<W: Wait> MountState<W> {
    /// Record a refused publication or replay step: a retry waits for the memory
    /// epoch to move. One of a commit that swap waits for must not wait for good.
    fn wait_for_memory(&mut self) { self.wait_to_retry(Errno(ENOMEM)) }
    /// `wait_for_memory` for a step that `refusal` ended. Only a shortage of
    /// memory has more set aside.
    fn wait_to_retry(&mut self, refusal: Errno) {
        let last = self.memory_wait;
        self.memory_wait = Some(if refusal == Errno(ENOMEM) && crate::task::park::paging() && memory::ready(last) {
            memory::ran_out(last)
        } else {
            memory::Refused { epoch: memory::epoch(), ..last.unwrap_or_default() }
        });
        self.memory_waits += 1;
    }
    /// The step went through.
    fn memory_came(&mut self) {
        if self.memory_wait.take().is_some_and(|refused| refused.more) {
            memory::set_enough_aside();
        }
    }
    /// Whether a publication waits for memory now, and the refusals so far.
    fn memory_waiting(&self) -> (bool, u64) {
        (self.parked.is_some() || self.memory_wait.is_some(), self.memory_waits)
    }
    fn read_only(&self) -> bool {
        self.damaged.is_some() || self.publishes_no_more()
    }
    fn publishes_no_more(&self) -> bool {
        self.closed || self.failed || self.committer.as_ref().is_none_or(Committer::read_only)
    }
    fn writable(&self) -> Result<(), Errno> {
        if self.read_only() {
            Err(Errno(EROFS))
        } else {
            Ok(())
        }
    }
    /// `writable`, for an operation of `cost`: the writeback of a mapping's
    /// stores goes on while a damaged mount writes out what waits.
    fn admits(&self, cost: CostOp) -> Result<(), Errno> {
        if matches!(cost, CostOp::Writeback) && !self.publishes_no_more() {
            return Ok(());
        }
        self.writable()
    }
    /// Whether a change made in memory still waits for a publication, stores
    /// through mappings aside.
    fn unpublished(&self) -> bool {
        !self.fresh || self.dirty_bytes != 0 || self.pending.is_some() || self.parked.is_some() || self.replaying()
    }
    /// A read met a metadata node that cannot be read, or the writeback of a
    /// mapping a block of its file, and has changed nothing. Whether the mount
    /// fails only once what waits is written out: that may be other files' data,
    /// and all of it good (#3052).
    fn writes_out_first(&mut self, branch: &'static str) -> bool {
        if self.damaged.is_some() && !self.failed {
            return true;
        }
        let waits = self.unpublished()
            || self.with_caches(|caches| caches.from(0).any(|(_, kept)| kept.map.has_dirty()));
        // A closing mount's worker runs until its last generation is durable.
        if !waits || self.failed || self.committer.as_ref().is_none_or(Committer::read_only)
            || self.overlay.is_some() || self.files.poisoned()
            || !self.signal.started.load(Ordering::Acquire)
        {
            return false;
        }
        self.damaged = Some(branch);
        self.reap_shutdown = true;
        log::error!("[breenfs] failure branch={} generation={}; read-only once the pending changes are written out",
            branch, self.durable.generation);
        self.signal.requested.store(true, Ordering::Release);
        self.signal.wake_all();
        true
    }
    /// Admit one change to `ino`'s tree (paired generations 3.3). A change to
    /// the booted tree (tag 0) advances the epoch, or is refused with EROFS
    /// while the root is frozen. The flag is written only under this mount
    /// exclusion, so each change is either counted in a frozen epoch or refused.
    fn root_change(&mut self, ino: u64, frozen: &AtomicBool) -> Result<(), Errno> {
        if self.files.tag(ino) != 0 {
            return Ok(());
        }
        if frozen.load(Ordering::Acquire) {
            return Err(Errno(EROFS));
        }
        self.root_epoch += 1;
        Ok(())
    }
    /// A staged node in use beyond the mount's own mapping pin.
    fn staged_in_use(&self) -> bool {
        self.nodes.range(ops::STAGING_TREE..ops::DEFAULT_TREE).any(|(_, entry)| {
            entry.splitting || entry.vnode_count(self.overlay.as_deref()) > usize::from(entry.mapped.is_some())
        })
    }
    /// Any per-inode state of the staging tag: NodeStates (whose VNodes carry
    /// the mapping cache), touches, refreshes, dirty pages or cached inodes.
    fn staged_state(&self) -> bool {
        let range = ops::STAGING_TREE..ops::DEFAULT_TREE;
        self.nodes.range(range.clone()).next().is_some()
            || self.touches.range(range.clone()).next().is_some()
            || self.refresh.range(range.clone()).next().is_some()
            || self.dirty.range(range.clone()).next().is_some()
            || self.dirty_nodes.range(range).next().is_some()
            || self.inodes.any(staged)
    }
    /// Remove the staging tag's per-inode state after its tree is excluded.
    /// Returns the mapping pins, which the caller drops outside the exclusion.
    fn forget_staged(&mut self) -> Result<Vec<Arc<VNode>>, Errno> {
        let range = ops::STAGING_TREE..ops::DEFAULT_TREE;
        let mut pins = Vec::new();
        let count = self.nodes.range(range.clone()).filter(|(_, entry)| entry.mapped.is_some()).count();
        pins.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        while let Some((&ino, _)) = self.nodes.range(range.clone()).next() {
            if let Some(pin) = self.nodes.remove(&ino).and_then(|entry| entry.mapped) {
                pins.push(pin);
            }
        }
        self.touches.retain(|&ino, _| !staged(ino));
        self.refresh.retain(|&ino| !staged(ino));
        self.inodes.retain(|ino| !staged(ino));
        self.with_caches_mut(|caches| caches.retain(|&ino, _| !staged(ino)));
        Ok(pins)
    }
    /// The open generation: one past the published, and one more while a
    /// frozen generation is in flight (E24 coordinator 601(3)).
    fn open_generation(&self) -> u64 {
        self.durable.generation + 1 + u64::from(self.pending.is_some())
    }
    fn publication_blocked(&self) -> bool {
        self.pending.is_some() || self.retaining_for_sync != 0
    }
    fn apply_touches(&mut self, ino: u64) -> Result<(), Errno> {
        // A timestamp refresh can edit a private tree before returning.
        #[cfg(not(test))]
        let _custody = crate::task::thread::KillCustody::try_enter().ok_or(Errno(EINTR))?;
        preemption_point();
        // Its own handle, so a refused edit below can give the stamps back.
        let Some(touched) = self.nodes.get(&ino).and_then(|entry| entry.touched.clone())
        else {
            self.touches.remove(&ino);
            return Ok(());
        };
        let generation = self.open_generation();
        if self.files.log.is_some() && !self.failed
            && self.committer.as_ref().is_some_and(|committer| !committer.read_only())
        {
            // Publication can move a stamp from the atomic slots into the
            // frozen sample, so check the slots first and then the sample.
            if !touched.pending() && !touched.pending_frozen(generation - 1) {
                self.touches.remove(&ino);
                return Ok(());
            }
            // A refused replay record leaves the stamps pending and queued.
            self.files.make_room(1).map_err(errno)?;
        }
        self.touches.remove(&ino);
        let (older, open) = touched.take_pending(generation, self.files.log.is_some());
        if (older.is_empty() && open.is_empty())
            || self.failed
            || self.committer.as_ref().is_none_or(Committer::read_only)
        {
            return Ok(());
        }
        let result = self.files.record_touches(ino, older, open);
        let refused = result.is_err();
        let edited = match result {
            Ok(false) => Ok(()),
            // Nothing is changed yet: a read of the node that failed, as any.
            Err(error) if !self.files.poisoned() => self.observed(Err(error)),
            result => self.edited(&[ino], result).map(|_| ()),
        };
        // A refusal that left the mount writable is a planned store's ENOMEM or
        // failed read before its first change (DEV-275(2)). Give the stamps back and
        // queue the inode again, so the next lookup or publication applies
        // them (review M2). If the queue refuses, the stamps still wait in
        // the slots, and this inode's next lookup applies them.
        if refused && !self.failed {
            touched.restore(self.open_generation(), open, generation - 1, older);
            let _ = self.touches.try_insert(ino, touched);
        }
        edited
    }
    /// The older generation's pages the open one reads through: frozen N's
    /// while in flight, installed N's until N+1's replay completes.
    fn frozen_pages(&self) -> Option<&Arc<FrozenPages>> {
        self.pending.as_ref().or(self.installed.as_ref())
    }
    /// Page `index` as the open generation sees it: its own dirty page, else
    /// the frozen generation's unless the open one truncated it away.
    fn page(&self, ino: u64, index: u64) -> Option<&[u8]> {
        let open = self.dirty.get(&ino);
        if let Some(page) = open.and_then(|node| node.pages.get(index)) {
            return Some(page);
        }
        if open.and_then(|node| node.hide_frozen_from).is_some_and(|from| index >= from) {
            return None;
        }
        self.frozen_pages()?.nodes.get(&ino)?.pages.get(index)
    }
    /// Page indexes visible through `page`, for st_blocks of unwritten data:
    /// the open and the frozen generation's ascending indexes, merged
    /// without a copy (E1-15).
    fn page_indexes(&self, ino: u64) -> impl Iterator<Item = u64> + '_ {
        let open = self.dirty.get(&ino);
        let hidden = open.and_then(|node| node.hide_frozen_from).unwrap_or(u64::MAX);
        let frozen = self.frozen_pages().and_then(|p| p.nodes.get(&ino));
        let open = open.into_iter().flat_map(|node| node.pages.indexes());
        let frozen = frozen.into_iter().flat_map(|node| node.pages.indexes())
            .filter(move |&i| i < hidden);
        Self::merge_page_indexes(open, frozen)
    }
    fn merge_page_indexes(
        left: impl Iterator<Item = u64>, right: impl Iterator<Item = u64>,
    ) -> impl Iterator<Item = u64> {
        let mut left = left.peekable();
        let mut right = right.peekable();
        core::iter::from_fn(move || match (left.peek().copied(), right.peek().copied()) {
            (Some(a), Some(b)) if a < b => left.next(),
            (Some(a), Some(b)) if a == b => { right.next(); left.next() }
            (Some(_), Some(_)) | (None, _) => right.next(),
            (Some(_), None) => left.next(),
        })
    }
    fn inode(&mut self, ino: u64) -> Result<Inode, Errno> {
        self.inode_retaining(ino, true)
    }
    /// `inode` without its share of the node notifications, for a front-end
    /// operation's directory: the operation takes its one share where it
    /// needs it (unlink before the victim's open check, create when it
    /// opens the new file), and a directory's attributes do not depend on
    /// the open set.
    fn directory_inode(&mut self, ino: u64) -> Result<Inode, Errno> {
        self.inode_retaining(ino, false)
    }
    fn inode_retaining(&mut self, ino: u64, retain: bool) -> Result<Inode, Errno> {
        let mut peeked = None;
        if self.pass_touches.is_some() {
            // A no-wait pass edits no tree (ruling DEV-53(2)). Its operation
            // applies these pending stamps in a separate step after the pass.
            let generation = self.open_generation();
            let pending = self.nodes.get(&ino).and_then(|entry| entry.touched.as_ref())
                .is_some_and(|touched| touched.pending() || touched.pending_frozen(generation - 1));
            if pending && self.peeks_touches {
                // As in `apply_touches`, only a view that was forked before N
                // applied its times lacks N's.
                let frozen = self.files.log.is_some().then(|| generation - 1);
                peeked = self.nodes.get(&ino).and_then(|entry| entry.touched.as_ref())
                    .map(|touched| touched.peek(frozen));
            } else if let Some(touches) = self.pass_touches.as_mut().filter(|touches| pending && !touches.contains(&ino)) {
                touches.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                touches.push(ino);
            }
        } else {
            self.apply_touches(ino)?;
        }
        // VNode drops do no I/O or mount locking. Refresh the writer's open
        // snapshot here so a closed orphan cannot be opened again by inode.
        // A refused share stays queued; the final-close check below covers it.
        if retain {
            let _ = self.retain_open();
        }
        // Preparation can change the stored block count and deferred times.
        // After install, the bounded refresh removes those entries. A holder
        // reading ahead of its refresh share bypasses the cache for that inode.
        let refreshing = self.refresh.contains(&ino);
        let mut inode = if let Some(inode) = self.inodes.get(ino).filter(|_| !refreshing) {
            inode
        } else {
            let result = self.files.inode(ino);
            let inode = self.observed(result)?;
            if !refreshing {
                self.inodes.insert(ino, inode);
            }
            inode
        };
        // A final-close notification may still be in a later retention share.
        if inode.nlink == 0 && self.nodes.get(&ino).is_none_or(|node| node.vnode_count(self.overlay.as_deref()) == 0) {
            return Err(Errno(ENOENT));
        }
        if let Some((older, open)) = peeked {
            touched_inode(&mut inode, older);
            touched_inode(&mut inode, open);
        }
        Ok(inode)
    }
    fn attrs(&mut self, ino: u64) -> Result<NodeAttrs, Errno> {
        let mut inode = self.inode(ino)?;
        let node = self.nodes.get(&ino).and_then(|entry| entry.vnode(self.overlay.as_deref()));
        inode.nblocks = self.blocks(ino, node.as_deref(), &inode)?;
        attributes(ino, inode)
    }
    /// The blocks that stat(2) counts: those stored, and one for each page that waits for
    /// its own, in either generation or stored through a mapping. Those count from the
    /// first store on, as on Linux, before a write-back takes their pages.
    fn blocks(&mut self, ino: u64, node: Option<&VNode>, inode: &Inode) -> Result<u64, Errno> {
        if let Some(blocks) = self.blocks_at_hand(ino, node, inode) {
            return Ok(blocks);
        }
        let stores = node.filter(|node| node.map.has_dirty()).into_iter()
            .flat_map(|node| node.map.dirty_indexes(0, inode.size.div_ceil(BLOCK_SIZE as u64)));
        let result = self.files.unmapped(ino, Self::merge_page_indexes(self.page_indexes(ino), stores));
        Ok(inode.nblocks + self.observed(result)?)
    }
    /// `blocks` where no page has to be looked at: the file has only those of the open
    /// generation.
    fn blocks_at_hand(&self, ino: u64, node: Option<&VNode>, inode: &Inode) -> Option<u64> {
        let others = inode.nblocks != 0 || node.is_some_and(|node| node.map.has_dirty())
            || self.frozen_pages().is_some_and(|frozen| frozen.nodes.contains_key(&ino));
        (!others).then(|| self.dirty.get(&ino).map_or(0, |open| open.pages.bytes() / BLOCK_SIZE as u64))
    }
    /// The last inode of a removed directory that someone still holds.
    fn removed(&mut self, ino: u64) -> Option<&mut Inode> {
        let entry = self.nodes.get_mut(&ino)?;
        if entry.vnode_count(self.overlay.as_deref()) == 0 {
            return None;
        }
        entry.removed.as_deref_mut()
    }
    /// The node of a removed directory that someone still holds.
    fn removed_node(&mut self, ino: u64) -> Option<Arc<VNode>> {
        self.removed(ino)?;
        self.nodes.get(&ino)?.vnode(self.overlay.as_deref())
    }
    /// An attribute change through a removed directory's holder. ENOENT for
    /// any other inode the tree does not hold.
    fn set_removed(&mut self, ino: u64, attrs: &SetAttr) -> Result<(), Errno> {
        let inode = self.removed(ino).ok_or(Errno(ENOENT))?;
        if attrs.expected.is_some_and(|expected| {
            expected != InodeAttrs::new(inode.mode, inode.uid, inode.gid).with_acl(inode.acl as u8)
        }) {
            return Err(Errno(EAGAIN));
        }
        ops::apply_attrs(inode, &inode_changes(*attrs), now()).map_err(errno)
    }
    fn directory(&mut self, ino: u64) -> Result<NodeAttrs, Errno> {
        let attrs = self.attrs(ino)?;
        if attrs.kind != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        Ok(attrs)
    }
    fn regular(&mut self, ino: u64) -> Result<Inode, Errno> {
        let inode = self.inode(ino)?;
        match kind(inode.mode)? {
            NodeKind::Regular => Ok(inode),
            NodeKind::Directory => Err(Errno(EISDIR)),
            _ => Err(Errno(EINVAL)),
        }
    }
    /// Whether the open view holds `backlog` orphans past the floor, which
    /// first follows the count down to what the last reclaim left; and the
    /// orphans it holds.
    fn orphan_backlog(&mut self, backlog: usize) -> (bool, usize) {
        let held = self.files.files.orphans_held();
        self.orphan_floor = self.orphan_floor.min(held);
        (held >= self.orphan_floor.saturating_add(backlog), held)
    }
    /// Ask the worker for the checkpoint that reclaims the orphans once
    /// `backlog` of them gathered. Returns whether this asked.
    fn ask_for_orphans(&mut self, backlog: usize) -> bool {
        if self.orphans_asked || !self.orphan_backlog(backlog).0 {
            return false;
        }
        self.orphans_asked = true;
        cause_count(cause::ORPHANS, 1);
        self.signal.worker.wake();
        true
    }
    /// Whether `ino`, which loses a name, is open: whether anyone uses its VNode,
    /// now. A file that is only kept for its next open is let go of first, and
    /// no longer counts. The open set, which decides whether the edit leaves an
    /// orphan, hears of a close through a queue, so it gets the answer here. A
    /// refusal is ENOMEM, before the edit.
    fn victim_open(&mut self, ino: u64) -> Result<bool, Errno> {
        self.path_cache.forget_closed(ino);
        let open = self.nodes.get(&ino).is_some_and(|node| node.vnode_count(self.overlay.as_deref()) != 0);
        if !open && self.files.inode_open(ino) {
            self.files.set_inode_open(ino, false).map_err(errno)?;
        }
        Ok(open)
    }

    /// One bounded share of the node notifications. ENOMEM means a replay
    /// page was refused; the untaken notifications stay queued for a later
    /// share, which callers other than sync may leave to the next holder.
    fn retain_open(&mut self) -> Result<(), Errno> {
        #[cfg(test)] let _phase = publication_phases::Phase::new("retain_open");
        // Only opens, touches and final releases change this snapshot. The
        // atomic queue owns no VNode and cannot keep an inode open itself.
        let mut batch = core::mem::take(&mut self.retained_events);
        if batch.is_empty() {
            batch = self.events.take();
        }
        let mut result = Ok(());
        for _ in 0..RETAIN_OPEN_STEPS {
            if batch.is_empty() { break; }
            if let Err(error) = self.files.make_room(1) {
                result = Err(errno(error));
                break;
            }
            // Room for the event's touch entry, before the open set changes.
            if self.touches.reserve_inserts(1).is_err() {
                result = Err(Errno(ENOMEM));
                break;
            }
            let Some(times) = batch.next() else { break; };
            preemption_point();
            #[cfg(test)] publication_phases::visit(0);
            let Some(node) = self.nodes.get_mut(&times.ino) else { continue; };
            if node.touched.as_ref().is_none_or(|current| !Arc::ptr_eq(current, &times)) { continue; }
            let open = node.vnode_count(self.overlay.as_deref()) != 0;
            // The overlay's locked opens mark the inode open when they attach.
            // A touch and the destructor can both report a closed VNode.
            if self.overlay.is_none() || (!open && !node.close_settled) {
                if let Err(error) = self.files.set_inode_open(times.ino, open) {
                    self.events.push(&times);
                    result = Err(errno(error));
                    break;
                }
                if self.overlay.is_some() {
                    node.close_settled = true;
                    if !open && node.links == 0 {
                        cause_count(cause::RQ_CLOSE, 1);
                        self.signal.requested.store(true, Ordering::Release);
                        self.signal.worker.wake();
                    }
                }
            }
            if times.pending() { self.touches.insert_reserved(times.ino, times.clone()); }
            let unlinked = node.links == 0;
            if !open && unlinked { self.inodes.invalidate(times.ino); }
            if !open { self.release_cache(times.ino, unlinked); }
            self.prune_node(times.ino);
        }
        if batch.is_empty() {
            self.retained_batches += 1;
        }
        self.retained_events = batch;
        // Caches reclaim emptied leave the index a few at a time.
        self.cache_sweep = self.sweep_caches(self.cache_sweep, CACHE_SWEEP);
        result
    }
    /// What a publication by the interval alone would write. A read of a
    /// file that was read before leaves a time of access that relatime does
    /// not store: such a stamp is dropped here, as a publication drops it.
    fn rest(&mut self) -> Rest {
        if self.unpublished() || self.files.front_pending() || !self.grants.is_empty() || !self.marked.is_empty()
            || self.files.has_service_work() || self.files.reclaims_orphans() || self.files.prices_deferred_orphans()
            || (self.dead_remaining != 0 && !self.reap_shutdown)
            || self.journal.as_ref().is_some_and(super::journal::JournalState::holds_entries)
            || self.committer.as_ref().is_none_or(Committer::scrub_waits)
            || self.retain_open().is_err()
        {
            return Rest::Changed;
        }
        // One publication then stores the times of all of them.
        if !self.retained_events.is_empty() || !self.events.is_empty() {
            return Rest::More;
        }
        let generation = self.open_generation();
        for _ in 0..RETAIN_OPEN_STEPS {
            let Some((&ino, touched)) = self.touches.first_key_value() else { break; };
            let touched = touched.clone();
            let mut stamps = touched.take(generation);
            let late = touched.take_unsampled(generation - 1);
            stamps.access = stamps.access.max(late.access);
            stamps.modify = stamps.modify.max(late.modify);
            // Times that neither cache holds are a publication's to read.
            let changes = !stamps.is_empty() && (stamps.modify != 0 || {
                let cached = self.inodes.get(ino).and_then(|inode| attributes(ino, inode).ok()).map(|attrs| attrs.times);
                let times = cached.or_else(|| {
                    let node = self.nodes.get(&ino)?.vnode(self.overlay.as_deref())?;
                    let times = *node.times.lock();
                    Some(times)
                });
                times.is_none_or(|times| times.read_refreshes(stamp(stamp_time(stamps.access))))
            });
            if changes {
                touched.restore(generation, stamps, generation - 1, Stamps::default());
                return Rest::Changed;
            }
            self.touches.remove(&ino);
            self.prune_node(ino);
        }
        if !self.touches.is_empty() {
            return Rest::More;
        }
        match self.durable_pending.and_then(PendingSummary::census) {
            Some((blocks, oldest)) if blocks == 0 || oldest > self.last_changed => Rest::Idle,
            _ => Rest::Promotes,
        }
    }
    fn with_caches<R>(&self, use_index: impl FnOnce(&CacheIndex) -> R) -> R {
        match &self.overlay {
            Some(overlay) => use_index(&overlay.kept.lock()),
            None => use_index(&self.caches),
        }
    }

    fn with_caches_mut<R>(&mut self, use_index: impl FnOnce(&mut CacheIndex) -> R) -> R {
        match &self.overlay {
            Some(overlay) => use_index(&mut overlay.kept.lock()),
            None => use_index(&mut self.caches),
        }
    }

    /// The last VNode of `ino` went (4.2): its cache leaves the index when
    /// the inode has no link left, since nothing can open it again, or when
    /// the cache holds nothing a later open could use. Otherwise its pages
    /// stay for the next open, until reclaim takes them. A failed mount keeps
    /// no closed file's cache, since its dirty pages can never be written
    /// back and no later open should see them.
    /// claim-lint:ok: tools/breenfs-host-tests/src/file_cache.rs unlink_then_the_last_close_drops_every_page.
    fn release_cache(&mut self, ino: u64, unlinked: bool) {
        let discard = unlinked || self.failed;
        self.with_caches_mut(|caches| {
            if caches.get(&ino).is_some_and(|kept| discard || kept.map.idle()) {
                caches.remove(&ino);
            }
        });
    }
    /// After an unlink or a rename over `ino` with no VNode open: an inode
    /// that lost its last link (or is gone) takes its kept cache with it.
    /// The inode is read only for an inode whose cache is kept.
    fn forget_unlinked_cache(&mut self, ino: u64) {
        if !self.with_caches(|caches| caches.contains_key(&ino))
            || self.nodes.get(&ino).is_some_and(|n| n.vnode_count(self.overlay.as_deref()) != 0)
        {
            return;
        }
        if self.files.inode(ino).map_or(true, |inode| inode.nlink == 0) {
            self.with_caches_mut(|caches| caches.remove(&ino));
        }
    }
    /// Drop the kept caches that no VNode holds and that hold nothing a
    /// later open could use: reclaim emptied them. At most `CACHE_SWEEP`
    /// entries are looked at, from `from` on; returns where the next sweep
    /// starts. Allocates nothing.
    /// claim-lint:ok: kernel/src/fs/breenfs/vfs.rs sweep_caches, MapState::idle and MapState::holders.
    fn sweep_caches(&mut self, from: u64, budget: usize) -> u64 {
        self.with_caches_mut(|caches| Self::sweep_cache_index(caches, from, budget))
    }

    /// Test control's cache release (`release_caches`): file pages are a
    /// cache of storage, kept for a closed file's next open (4.2) as an
    /// inactive ext2 inode's are until its finalize pass evicts them. Evict
    /// the clean pages that no binding or population holds, the pages
    /// reclaim may take, from each node's cache and each kept cache, then
    /// drop the index entries left idle. Called with the mount lock, which
    /// population and mutation take before a cache's own lock. The VNodes
    /// it reached go to `reached`, for the caller to drop after the lock.
    fn release_kept_caches(&mut self, reached: &mut Vec<Arc<VNode>>) {
        let mut budget = usize::MAX;
        if reached.try_reserve(self.nodes.len()).is_ok() {
            for entry in self.nodes.values() {
                preemption_point();
                if let Some(node) = entry.vnode(self.overlay.as_deref()) {
                    node.map.evict(&mut budget);
                    reached.push(node);
                }
            }
        }
        self.with_caches_mut(|caches| {
            for (_, kept) in caches.from(0) {
                preemption_point();
                kept.map.evict(&mut budget);
            }
            let mut next = 0;
            loop {
                next = Self::sweep_cache_index(caches, next, CACHE_SWEEP);
                if next == 0 { break; }
            }
        });
    }

    fn sweep_cache_index(caches: &mut CacheIndex, from: u64, budget: usize) -> u64 {
        let mut next = 0;
        let mut idle = [0u64; CACHE_SWEEP];
        let mut count = 0;
        for (&ino, kept) in caches.from(from).take(budget.min(CACHE_SWEEP)) {
            next = ino.saturating_add(1);
            if kept.map.holders() == 1 && kept.map.idle() {
                idle[count] = ino;
                count += 1;
            }
        }
        if caches.from(next).next().is_none() {
            next = 0;
        }
        for ino in &idle[..count] {
            caches.remove(ino);
        }
        next
    }
    // A generation's pages are custody of that generation, not of NodeState:
    // keep the entry only while the open generation holds pages or a touch.
    // An inode the open-inode set still holds with no VNode left has its
    // final release queued: `retain_open` takes that event only through this
    // entry, and only then marks the inode closed, so its orphan becomes
    // reclaimable (DEV-264(3)). Install's refresh must not prune it first.
    fn prune_node(&mut self, ino: u64) {
        let scratch = self.files.log.is_some().then(|| self.open_generation() - 1);
        if self.nodes.get(&ino).is_some_and(|node| node.vnode_count(self.overlay.as_deref()) == 0
            && !self.files.inode_open(ino)
            && !node.splitting && !self.dirty.contains_key(&ino)
            && !node.touched.as_ref().is_some_and(|times| {
                times.pending() || scratch.is_some_and(|generation| times.pending_frozen(generation))
            })) {
            self.nodes.remove(&ino);
            self.touches.remove(&ino);
        }
    }
    /// One bounded share of what an install left (E24 coordinator 601(4),
    /// x11c M2): replay up to MATERIALIZE_STEPS of N+1's recorded changes onto
    /// N's published view, oldest first, then refresh the VNodes and
    /// NodeStates N's preparation changed. Until the replay completes, the
    /// open view stays N+1's scratch view and installed N's pages stay
    /// readable, so a holder sees N+1 as it stands. The replaced scratch
    /// view and N's pages go to the commit worker, which drops them outside
    /// the exclusion. Returns true once the replay and the refresh are done.
    fn materialize(&mut self) -> bool {
        // Replay completes previously accepted edits. A syscall helping with
        // replay must retain their custody through any cold metadata reads.
        #[cfg(not(test))]
        let Some(_custody) = crate::task::thread::KillCustody::try_enter() else {
            return false;
        };
        let mut steps = 0;
        if self.replay_seed.is_some() {
            // The worker replays without this lock (design 6.1); the refresh
            // follows its swap.
            if self.replay_away {
                return false;
            }
            let _replay = i7::exception("replay");
            match self.replay_share(&mut steps) {
                Replayed::Done => {
                    // Constant moves: N's next view with N+1's changes
                    // becomes the open view.
                    if let Some(next) = self.next_files.take() {
                        self.memory_came();
                        self.publication_trim = None;
                        self.forget_front_inodes();
                        if let (Some(generation), Some(namespace)) = (self.files.front_installed.take(), self.files.front.as_mut()) {
                            namespace.installed(generation);
                        }
                        let scratch = core::mem::replace(&mut self.files.files, *next);
                        self.files.log = None;
                        self.files.replay_bounds = None;
                        self.front_landed();
                        // Each install is preceded by a freeze, which takes this slot.
                        self.stale_views = Some((scratch, self.installed.take(), self.replay_seed.take()));
                    }
                }
                Replayed::More => return false,
                Replayed::Failed(error) => self.replay_failed(error),
            }
            // Installed N's pages leave the charge with the replay (11.5).
            self.settle_dirty(true);
        }
        let _refresh = i7::exception("refresh");
        while steps < MATERIALIZE_STEPS {
            preemption_point();
            let Some(ino) = self.refresh.pop_first() else { break; };
            self.inodes.invalidate(ino);
            steps += 1;
            #[cfg(test)] measurement::materialized();
            if let Some(node) = self.nodes.get(&ino).and_then(|entry| entry.vnode(self.overlay.as_deref())) {
                if let Ok(inode) = self.files.inode(ino) {
                    node.resized(inode.size);
                    if let Ok(attrs) = attributes(ino, inode) { *node.times.lock() = attrs.times; }
                }
            }
            self.prune_node(ino);
        }
        !self.replaying() && self.refresh.is_empty()
    }
    /// Whether N+1's record still awaits replay onto installed N.
    fn replaying(&self) -> bool {
        self.replay_seed.is_some()
    }
    /// The worker holds N+1's replay onto installed N (design 6.1) and N's
    /// front-end list is not in the open view, which its swap brings: a
    /// settle waits for that swap. The worker runs that replay right after
    /// the install, under the mount lock the waiting settle dropped. A replay a
    /// refusal parked (`memory_wait`) runs again only at a later pass, which
    /// a reader's publication hold can delay, so it is not waited on: the
    /// settle applies the list to the fork, as before.
    fn landing_away(&self) -> bool {
        self.replay_away && self.replaying() && self.memory_wait.is_none()
            && self.files.front_installed.is_some() && self.files.front_frozen_unapplied()
    }
    /// A replay that failed other than for memory fails the mount. The next
    /// view contains only the replay prefix that succeeded.
    fn replay_failed(&mut self, error: ops::Error) {
        self.publication_trim = None;
        if let Some(next) = self.next_files.take().map(|next| *next).or_else(|| self.replay_seed.take()) {
            self.path_cache.invalidate_view();
            let scratch = core::mem::replace(&mut self.files.files, next);
            self.files.log = None;
            self.files.replay_bounds = None;
            self.stale_views = Some((scratch, self.installed.take(), self.replay_seed.take()));
        }
        self.inodes.clear();
        self.record_metadata(error);
        self.fail("replay-open-generation", Errno(EIO));
    }
    /// Replay up to the rest of `MATERIALIZE_STEPS` records onto the seed's
    /// copy, making the copy first if a refusal dropped it.
    fn replay_share(&mut self, steps: &mut usize) -> Replayed {
        if let Some(credit) = self.deferred.as_ref().and_then(|deferred| deferred.credits.clone()) {
            return credit.run(|| self.replay_funded(steps));
        }
        if self.next_files.is_none() {
            // A refused replay dropped its copy. Start again from N's
            // installed view once memory freed, rather than at each hold.
            if !memory::ready(self.memory_wait) { return Replayed::More; }
            let Some(seed) = self.replay_seed.as_ref() else { return Replayed::More; };
            match seed.restart_copy(seed.store().sibling()).and_then(|copy| Box::try_new(copy).map_err(|_| ops::Error::ENOMEM)) {
                Ok(copy) => {
                    self.next_files = Some(copy);
                    self.replay_cursor = ReplayCursor::default();
                }
                Err(error) => {
                    let Some(refusal) = refusal(error) else { return Replayed::Failed(error) };
                    self.wait_to_retry(refusal);
                    return Replayed::More;
                }
            }
        }
        let (Some(next), Some(log)) = (self.next_files.as_mut(), self.files.log.as_ref()) else {
            return Replayed::Done;
        };
        while *steps < MATERIALIZE_STEPS {
            preemption_point();
            if log.get(self.replay_cursor).is_none() { return Replayed::Done; }
            // A run of removals goes as one batch, within the share's steps.
            match replay_next(&mut **next, log.iter_from(self.replay_cursor).take(MATERIALIZE_STEPS - *steps)) {
                Ok(replayed) => {
                    *steps += replayed;
                    #[cfg(test)] for _ in 0..replayed { measurement::materialized(); }
                    self.replay_cursor = log.advance(self.replay_cursor, replayed);
                }
                // DEV-88(3): the copy holds a prefix of the replay and perhaps
                // part of a change. N's installed view and N+1's record are
                // unchanged: drop the copy outside the exclusion and replay
                // the whole record again when memory frees. A read that was
                // refused before the device took it goes the same way.
                Err(error) => {
                    let Some(refusal) = refusal(error) else { return Replayed::Failed(error) };
                    let copy = self.next_files.take();
                    self.wait_to_retry(refusal);
                    if self.stale_views.is_none() {
                        self.stale_views = copy.map(|copy| (*copy, None, None));
                    }
                    return Replayed::More;
                }
            }
        }
        if log.get(self.replay_cursor).is_some() { Replayed::More } else { Replayed::Done }
    }
    fn replay_funded(&mut self, steps: &mut usize) -> Replayed {
        let Some(seed) = self.replay_seed.as_mut() else { return Replayed::Done };
        let mut attempt = match self.next_files.take() {
            Some(attempt) => attempt,
            // The box comes first: restart_journaled moves the seed's
            // transaction state into the attempt, which only
            // restore_journal gives back.
            None => match Box::try_new_uninit() {
                Ok(slot) => match seed.restart_journaled(seed.store().sibling()) {
                    Ok(attempt) => Box::write(slot, attempt),
                    Err(error) => return Replayed::Failed(error),
                },
                Err(_) => return Replayed::Failed(ops::Error::ENOMEM),
            },
        };
        let Some(log) = self.files.log.as_ref() else { return Replayed::Done };
        while log.get(self.replay_cursor).is_some() {
            if *steps == MATERIALIZE_STEPS {
                self.next_files = Some(attempt);
                return Replayed::More;
            }
            preemption_point();
            // A run of removals goes as one batch, within the share's steps.
            match replay_next(&mut *attempt, log.iter_from(self.replay_cursor).take(MATERIALIZE_STEPS - *steps)) {
                Ok(replayed) => {
                    *steps += replayed;
                    self.replay_cursor = log.advance(self.replay_cursor, replayed);
                }
                Err(error) => {
                    if let Err(restore) = seed.restore_journal(&mut *attempt) { return Replayed::Failed(restore); }
                    return Replayed::Failed(error);
                }
            }
        }
        attempt.finish_journal();
        self.next_files = Some(attempt);
        Replayed::Done
    }
    fn fail(&mut self, branch: &'static str, failure: impl Into<MountFailure>) {
        if self.failure.is_completed() { return; }
        self.path_cache.invalidate_view();
        let (error, publication) = match failure.into() {
            MountFailure::Other(error) => (error, None),
            MountFailure::Publication(error) => (Errno(EIO), Some(error)),
        };
        self.failure.call_once(|| (branch, error.0));
        self.failed = true;
        // The latched mount's pages keep their bytes until unmount but leave
        // the dirty count, so no other mount's writer waits on them (11.5).
        self.settle_dirty(false);
        // The open generation, and the frozen one if any, will not be
        // published: each file whose changes they hold sees EIO once from an
        // fsync through each description that predates this (docs/plans/
        // e3-page-cache.md 11.6). A file's changes include its metadata
        // edits, which raise its last change and hold no dirty page, and
        // stores through shared mappings, which only the cache's DIRTY tags
        // hold until the mapped writeback stages them. Allocates nothing.
        // claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs each_description_sees_a_failed_generation_once, a_description_sees_a_failed_metadata_change_once and a_mapped_store_on_a_latched_mount_is_not_reported_durable.
        let durable = self.durable.generation;
        let frozen = self.pending.as_ref().map(|pages| &pages.nodes);
        self.with_caches(|caches| {
            for (ino, kept) in caches.from(0) {
                if kept.map.last_change() > durable
                    || kept.map.has_dirty()
                    || self.dirty.contains_key(ino)
                    || self.dirty_nodes.contains(ino)
                    || frozen.is_some_and(|nodes| nodes.contains_key(ino))
                {
                    kept.map.note_wb_err();
                }
            }
        });
        if let Some(failure) = publication {
            log::error!("[breenfs] failure branch={} errno={} generation={} mount={} substep={:?} block_error={:?} {}; latched read-only",
                branch, error.0, self.durable.generation, self.mount, failure.step, failure.block_error, LastRefusal);
        } else if let Some(failure) = self.metadata_error {
            log::error!("[breenfs] failure branch={} errno={} generation={} metadata_cause={} metadata_node={} {}; latched read-only",
                branch, error.0, self.durable.generation, failure.cause, failure.addr, LastRefusal);
        } else {
            log::error!("[breenfs] failure branch={} errno={} generation={} {}; latched read-only",
                branch, error.0, self.durable.generation, LastRefusal);
        }
        if let Some(committer) = self.committer.as_mut() {
            committer.fail();
        }
        // procfs renders the registry's flags, rather than calling back into
        // the mount under the registry lock. Host adapters have no registry.
        #[cfg(not(test))]
        let _ = crate::fs::vfs::mount::remount_read_only(self.mount);
        self.signal.mappings.store(true, Ordering::Release);
        self.signal.wake_all();
    }
    fn observed<T>(&mut self, result: Result<T, ops::Error>) -> Result<T, Errno> {
        if let Err(error) = result.as_ref() { self.record_metadata(*error); }
        if result.as_ref().is_err_and(|error| latches_on_read(*error)) && !self.writes_out_first("observed-metadata") {
            self.fail("observed-metadata", Errno(EIO));
        }
        result.map_err(errno)
    }
    fn record_metadata(&mut self, error: ops::Error) {
        // A pass's deferred read is not a metadata failure (design 7.2).
        if matches!(error, ops::Error::Metadata(super::btree::ReadFailure {
            cause: super::btree::ReadCause::Deferred, ..
        })) {
            return;
        }
        if !self.failure.is_completed() && self.damaged.is_none() {
            self.metadata_error = match error {
                ops::Error::Metadata(failure) => Some(failure),
                _ => None,
            };
            if let Some(failure) = self.metadata_error {
                if context_refused(failure.cause) && !self.read_refusal_reported {
                    self.read_refusal_reported = true;
                    log::error!("[breenfs] metadata read refused errno={} metadata_cause={} metadata_node={}",
                        EAGAIN, failure.cause, failure.addr);
                }
            }
        }
    }
    fn read_result<T>(&mut self, result: Result<T, ReadError>) -> Result<T, Errno> {
        match result {
            Ok(value) => Ok(value),
            Err(ReadError::Metadata(error)) => self.observed(Err(error)),
            Err(ReadError::Device(error)) => Err(read_cause_errno(error.into())),
            Err(ReadError::Data) => Err(Errno(EIO)),
        }
    }
    /// A step after a page edit failed. No step undoes a page edit, so the
    /// mount fails rather than keep bytes no inode edit accounts for
    /// (E1-15 review C4).
    fn after_pages<T>(&mut self, branch: &'static str, result: Result<T, Errno>) -> Result<T, Errno> {
        match result {
            Ok(value) => Ok(value),
            Err(_) => {
                self.fail(branch, Errno(EIO));
                Err(Errno(EIO))
            }
        }
    }
    fn edited<T>(&mut self, objects: &[u64], result: Result<T, ops::Error>) -> Result<T, Errno> {
        #[cfg(test)]
        let mut refresh = measurement::Refresh::new(objects, |ino| self.nodes.get(&ino).is_some());
        #[cfg(test)]
        super::btree::measurement::refresh_call();
        if result.is_ok() { self.fresh = false; }
        // An edit that failed before its first change left the transaction as
        // it was. The mount fails only for what such an edit found on the
        // disk. No memory, no space, a limit, and a read that was refused or
        // whose wait for its turn ended are errors of this call alone
        // (docs/fs/breenfs-read-only.md).
        if let Err(error) = result.as_ref() {
            self.record_metadata(*error);
            if latches_on_read(*error) {
                self.fail("edited", Errno(EIO));
            }
        }
        // An error after the operation's first change poisoned the open
        // transaction (Files::whole). Fail now, so no reader sees the part
        // that ran, and report the latch rather than a retryable ENOMEM.
        let partial = result.is_err() && self.files.poisoned();
        if partial {
            self.fail("edited-partial", Errno(EIO));
        }
        // Refresh only inodes this edit can change. Closed dirty entries stay
        // indexed until publication, without making later edits scan them.
        let _refresh = i7::exception("refresh");
        let generation = self.open_generation();
        for (index, &ino) in objects.iter().enumerate() {
            if objects[..index].contains(&ino) { continue; }
            self.path_cache.invalidate_attrs(ino);
            self.inodes.invalidate(ino);
            let Some(entry) = self.nodes.get_mut(&ino) else { continue; };
            #[cfg(test)]
            {
                super::btree::measurement::mutation(7, 1);
                refresh.visit(ino);
            }
            preemption_point();
            if let Some(node) = entry.vnode(self.overlay.as_deref()) {
                if let Ok(inode) = self.files.inode(ino) {
                    entry.links = inode.nlink;
                    if inode.nlink == 0 {
                        self.path_cache.forget_closed(ino);
                    }
                    if self.overlay.is_some() && inode.nlink == 0 {
                        let pin = node.pin::<NodePin<W>>().expect("BreenFS node");
                        pin.orphaned.store(true, Ordering::Release);
                    }
                    node.resized(inode.size);
                    let value = attributes(ino, inode)?;
                    *node.times.lock() = value.times;
                    // Directories have no dirty file pages to merge into
                    // st_blocks. Reuse the refreshed inode in the resident
                    // path record when no deferred touch or refresh is owed.
                    if result.is_ok() && value.kind == NodeKind::Directory && value.nlink != 0
                        && !staged(ino) && !self.refresh.contains(&ino)
                    {
                        if let Some(clock) = &entry.touched {
                            let touch = TouchVersion::capture(clock.clone());
                            if !clock.pending() && !clock.pending_frozen(generation - 1) {
                                self.path_cache.replace_attrs(ino, Some(AttrSnapshot {
                                    value, touch: Some(touch), cacheable: true,
                                }));
                            }
                        }
                    }
                }
            }
        }
        if result.is_ok() {
            // The generation that last changed each object's file (docs/plans/
            // e3-page-cache.md 11.6), for fsync's shortcut.
            self.with_caches(|caches| {
                for ino in objects {
                    if let Some(kept) = caches.get(ino) {
                        kept.map.note_change(generation);
                    }
                }
            });
            // Wake the worker only for a request an edit raised (the
            // reservation trigger in finish_metadata). An edit makes no other
            // freeze condition true: the interval, the `background` share
            // (admission), fsync and pressure each wake it where raised. A
            // wake when no freeze condition holds switches a sleeping worker
            // in beside the editor for a pass that freezes no generation
            // (DEV-130(2)).
            if self.signal.requested.load(Ordering::Acquire) {
                self.signal.worker.wake();
            }
        }
        result.map_err(|error| if partial { Errno(EIO) } else { errno(error) })
    }
    /// Dirty pages plus the private data of the generation being published:
    /// the bytes this mount's charge of the dirty limit holds (docs/plans/
    /// e3-page-cache.md 11.5). The generation's maps hold the frames a
    /// write's copy-on-write gave it and the mapped writeback's own copies.
    fn charged(&self) -> u64 {
        self.dirty_bytes + self.frozen_pages().map_or(0, |p| p.bytes)
    }
    /// Settle this mount's charge to the frames its dirty data holds, plus,
    /// with `in_flight`, the pages its holder's admission charged that its
    /// write has not dirtied yet. A latched mount holds 0 frames (11.5): its
    /// pages cannot be cleaned before unmount, so they leave the global count.
    fn settle_dirty(&mut self, in_flight: bool) {
        if !in_flight || self.failed {
            self.dirty_in_flight = 0;
        }
        let held = if self.failed { 0 } else {
            self.charged().div_ceil(BLOCK_SIZE as u64) + self.dirty_in_flight
        };
        self.dirty_charge.settle(held);
    }
    /// Admission already includes the mounted ROOT update. Add any other
    /// accumulated debt that previous grants did not retain, such as COW
    /// from applying an atime before opening or statting a file.
    fn unpaid_metadata(&mut self, paths: &super::txn::ReservationPaths, space: u64) -> Result<(u64, u64), Errno> {
        let root_update = Estimate {
            space_changes: 3,
            space_height: paths.space_height,
            space_nodes: paths.space_nodes,
            ..Estimate::default()
        };
        let root_update = Self::metadata_blocks(root_update, space)?;
        let result = self.metadata_debt(space, false);
        let debt = self.observed(result)?;
        Ok((debt, debt.saturating_sub(self.metadata_reserved.max(root_update))))
    }
    /// The open transaction's debt; `settled` once an edit has happened,
    /// when it reads no node (Files::settled_metadata_debt).
    fn metadata_debt(&self, space: u64, settled: bool) -> Result<u64, ops::Error> {
        if space == 0 {
            return if settled { self.files.settled_metadata_debt() } else { self.files.metadata_debt() };
        }
        let estimate = if settled { self.files.settled_metadata_estimate()? } else { self.files.metadata_estimate()? };
        Self::metadata_blocks(estimate, space).map_err(|_| ops::Error::ENOSPC)
    }
    /// Settle the front end (`OpenFiles::front_materialize`). The debt the
    /// frozen generation's list adds to the scratch fork is N's: it counts
    /// as reserved until N's changes land (`fork_reserved`), so the
    /// open generation's next tree edit is not charged it (DEV-307(4)).
    ///
    /// The open list's own changes, applied on the fork, are counted the
    /// same way (DEV-308(3)). The fork prices each of their orphans at the
    /// per-orphan estimate, 72 blocks a level-one unlink, because N's
    /// preparation can still add nodes to the trees the cleanup will run
    /// on; the front end's grants, which stay retained, priced that work on
    /// the nodes it can copy. Charged to the tree edit that settled (bbench's
    /// rmdir of its sample directory), it held 0.9-1.0 M blocks of grant
    /// while N prepared, and creates were refused space until N installed.
    fn front_materialize(&mut self) -> Result<(), ops::Error> {
        if self.files.front_frozen_unapplied() {
            let before = self.metadata_debt(self.replay_space, true);
            let applied = self.files.front_apply_frozen();
            self.fork_owes(before);
            applied?;
        }
        let before = self.files.files.is_scratch().then(|| self.metadata_debt(self.replay_space, true));
        self.forget_front_inodes();
        let applied = self.files.front_materialize();
        if let Some(before) = before {
            self.fork_owes(before);
        }
        applied
    }
    /// The overlay is about to drop inodes, whose cached copies go with them.
    /// An overlay inode set while a generation was frozen has the nblocks from
    /// before that generation's drain: the tree has the right count, and an
    /// edit of an overlay inode leaves it alone (`merge_inode`). An edit made
    /// after the drop stores the cached inode whole, so a copy left behind
    /// would put the old count into the tree, and the file's next drain would
    /// fail the mount when it subtracts the blocks it replaces.
    fn forget_front_inodes(&mut self) {
        for ino in self.files.front.iter().flat_map(|front| front.inodes()) {
            self.inodes.invalidate(ino);
        }
    }
    /// Count the rise of the fork's debt since `before` as reserved and as
    /// the fork's share (`fork_reserved`).
    fn fork_owes(&mut self, before: Result<u64, ops::Error>) {
        if let (Ok(before), Ok(after)) = (before, self.metadata_debt(self.replay_space, true)) {
            let owed = after.saturating_sub(before);
            self.metadata_reserved = self.metadata_reserved.saturating_add(owed);
            self.fork_reserved = self.fork_reserved.saturating_add(owed);
        }
    }
    /// N's front-end changes are in the open view's tree, which is N's next
    /// view now: the fork's share leaves the reserved count. An open-generation
    /// edit of a node N's list had already copied on the fork was priced
    /// without that node, and N+1's replay copied it in N+1's own
    /// transaction (#3628 review Minor), so the shortfall against the
    /// landed debt, up to the share, is charged here; N+1 does not freeze
    /// with grants short of it. The shortfall is measured against what N+1
    /// holds for that debt: the reserved count and the replay-priced grants'
    /// blocks above it (`replay_held`), which priced the replay's copies on
    /// N's view (#3628 review). Refused, the shortfall is recorded
    /// (`landed_short`) for N+1's next front-end grant to collect; a tree
    /// edit's admission collects it through the reserved count.
    /// The landed debt is priced as an admission prices it, with the
    /// orphans' cleanup under N's installed trees' topology bound, since
    /// the share holds the open list's orphans at the fork's per-orphan
    /// estimate. When that walk's read is refused, landing charges no grant:
    /// the settled estimate would record the per-orphan price as the
    /// orphans' (`OrphanReach.priced`), which a later walk keeps, and the
    /// next admission would be refused space for it (#3633 review).
    fn front_landed(&mut self) {
        self.files.front_landed();
        let share = core::mem::take(&mut self.fork_reserved);
        self.metadata_reserved = self.metadata_reserved.saturating_sub(share);
        if share == 0 {
            return;
        }
        let Ok(debt) = self.metadata_debt(self.replay_space, false) else { return; };
        let short = self.uncovered(debt).min(share);
        if short == 0 {
            return;
        }
        #[cfg(test)]
        let refused = measurement::landing_refused();
        #[cfg(not(test))]
        let refused = false;
        let grant = match self.grants.try_reserve(1) {
            Ok(()) if !refused => self.reserve_blocks(short, Operation::Allocate).ok(),
            _ => None,
        };
        match grant {
            Some(grant) => {
                self.grants.push(grant);
                self.metadata_reserved += short;
            }
            None => self.landed_short = short,
        }
    }
    /// The part of the open transaction's `debt` the open generation's grants
    /// do not hold: neither the reserved count nor the replay-priced grants'
    /// blocks above it.
    fn uncovered(&self, debt: u64) -> u64 {
        debt.saturating_sub(self.metadata_reserved.saturating_add(self.replay_held))
    }
    /// What a front-end grant adds for a landing shortfall `front_landed` was
    /// refused (`landed_short`): what of it the open debt still leaves
    /// uncovered, since a tree edit's admission since then may have
    /// collected it. A refused read of the debt adds 0 blocks and leaves the
    /// shortfall for the next grant.
    fn front_owed(&mut self) -> u64 {
        if self.landed_short == 0 {
            return 0;
        }
        match self.metadata_debt(self.replay_space, false) {
            Ok(debt) => {
                let owed = self.uncovered(debt).min(self.landed_short);
                if owed == 0 { self.landed_short = 0; }
                owed
            }
            Err(_) => 0,
        }
    }
    fn metadata_blocks(estimate: Estimate, space: u64) -> Result<u64, Errno> {
        let total = estimate.blocks().map_err(|_| Errno(ENOSPC))?;
        if space == 0 { return Ok(total); }
        let fs = Estimate { space_changes: 0, ..estimate }.blocks().map_err(|_| Errno(ENOSPC))?;
        Ok(total.saturating_sub(space).max(fs))
    }
    /// Bound replay from the frozen root and the older generation's SPACE
    /// topology. Scratch-private paths do not imply private installed paths.
    fn replay_cost(&mut self, paths: &super::txn::ReservationPaths) -> Result<Option<(u64, u64)>, Errno> {
        let Some(bounds) = self.files.replay_bounds.as_ref() else { return Ok(None); };
        let Some(nodes) = super::btree::shallow_space_bound(paths.space_height, paths.space_nodes,
            bounds.space_growth_bytes) else { return Ok(None); };
        let growth = bounds.root_growth.map_or_else(|| self.files.root_growth(bounds.frozen_root), Ok);
        let edits = bounds.growing_edits;
        let growth = self.observed(growth)?;
        self.files.replay_bounds.as_mut().expect("scratch replay bounds").root_growth = Some(growth);
        // Keep the installed tree's design 2.8 SPACE allowance in the
        // scratch generation's grants through replay.
        Ok(Some((growth.level_after(edits).max(paths.fs_height), 4 * (2 * nodes + 1))))
    }
    fn reserve_blocks(&mut self, blocks: u64, operation: Operation) -> Result<Grant, AdmissionError> {
        match self.single_root(operation) {
            Some(contract) => self.reservations.reserve_single_root(self.durable.free_blocks, contract, blocks, operation),
            None => self.reservations.reserve(self.durable.free_blocks, blocks, operation),
        }
        .map_err(AdmissionError::Denied)
    }
    /// The D10-1R contract for `operation` (DEV-240(2), DEV-250): admission
    /// on a volume holding one ROOT, root creation included, and the deletion
    /// that would leave it with one (DEV-241). Other volumes keep main's
    /// exact gate. Counter arithmetic only.
    fn single_root(&self, operation: Operation) -> Option<SingleRoot> {
        let contract = match self.roots.len() {
            1 => true,
            2 => operation == Operation::DeleteSnapshot,
            _ => false,
        };
        if !contract {
            return None;
        }
        // A scratch fork allocates fake addresses, not FREE blocks: its
        // grants stay unspent against the installed stock.
        let (blocks, units) = self.files.live_free().unwrap_or((self.durable.free_blocks, self.durable_units));
        // An unpriceable geometry gets an unreachable floor (ENOSPC).
        let (space_height, _) = self.files.files.space_geometry();
        let mut fs_height = u64::from(self.files.root_pointer().level);
        // The room kept back is for both trees with a level below the root as
        // soon as SPACE has one: an FS root of a few large files still is a
        // leaf, and would raise the floor R when it splits on a full volume.
        if matches!(operation, Operation::Allocate | Operation::CreateRoot | Operation::InPlace) && space_height != 0 {
            fs_height = fs_height.max(1);
        }
        let floor = super::reserve::single_root_floor(fs_height, space_height)
            .unwrap_or(Stock { blocks: u64::MAX, units: u64::MAX });
        Some(SingleRoot { live: Stock { blocks, units }, floor })
    }
    /// The installed cut of a one-ROOT volume holds fewer units than H.
    fn below_hold(&self) -> bool {
        self.single_root(Operation::Allocate).is_some_and(|contract| {
            self.durable_units < self.reservations.single_root_hold(contract)
        })
    }

    /// The room kept back from new data and new names, in blocks (design 2.8).
    fn kept_back(&self) -> u64 {
        self.single_root(Operation::Allocate).map_or(self.durable.global_reserve,
            |contract| 4 * self.reservations.single_root_hold(contract))
    }
    /// What new data can have now, in blocks.
    fn room_for_data(&self) -> u64 {
        let free = self.durable.free_blocks;
        match self.single_root(Operation::Allocate) {
            Some(contract) => self.reservations.available_single_root(free, contract),
            None => self.reservations.available(free),
        }
    }
    /// The blocks that a small change reserves beside its data on trees that
    /// the open generation has not changed: the first bytes of an empty file
    /// (`reserve_data_and`), or a new name (`reserve_create`, with a symbolic
    /// link's target). Counter arithmetic only.
    fn small_change(&self) -> u64 {
        let height = u64::from(self.files.root_pointer().level);
        let (space_height, space_nodes) = self.files.files.space_geometry();
        4 * ((6 * height + 10).max(10 * height + 3) + 2 * space_nodes + space_height)
    }
    /// The free blocks, and those that new data can have, as statfs reports
    /// them: with the blocks that finished deletes give back as the next two
    /// commits end, for which a write that needs them waits
    /// (`reserve_with_pressure`), without what holds no COW node, and without
    /// `room_beside`. So as long as a block is offered, a small file can be
    /// written.
    fn room(&self, bound: u64) -> (u64, u64) {
        let free = self.durable.free_blocks.saturating_add(self.durable_pending.map_or(0, |pending| pending.returning(bound)));
        let pieces = self.single_root(Operation::Allocate)
            .map_or(0, |contract| contract.live.blocks.saturating_sub(4 * contract.live.units));
        (free, free.saturating_sub(self.kept_back()).saturating_sub(self.reservations.charged()).saturating_sub(pieces)
            .saturating_sub(self.room_beside(bound)))
    }
    /// What `room` does not offer for data: what the next small change reserves
    /// beside it, and what the two commits take of the blocks that they give back.
    /// On a volume with one ROOT, where room is counted in nodes, these blocks count as
    /// the nodes that they make.
    fn room_beside(&self, bound: u64) -> u64 {
        let (height, nodes) = self.files.files.space_geometry();
        let taken = self.durable_pending.map_or(0, |pending| {
            let blocks = pending.returning(bound);
            let usable = if self.single_root(Operation::Allocate).is_some() { pending.returning_in_nodes(bound) } else { blocks };
            blocks - usable + usable.min(pending.commits_take(height, nodes))
        });
        self.small_change() + taken
    }
    /// `reserve_data` for a write. When there is no room for new data, a
    /// write over blocks that this file alone holds may still use the room
    /// kept back: its generation gives back what it takes (`carve_run`).
    fn reserve_write(&mut self, ino: u64, offset: u64, length: usize, empty_file: bool) -> Result<DataGrant, AdmissionError> {
        let denied = match self.reserve_data(ino, offset, length, Operation::Allocate, empty_file) {
            Err(AdmissionError::Denied(denied)) => denied,
            reserved => return reserved,
        };
        let block = BLOCK_SIZE as u64;
        let (start, end) = (offset / block * block, (offset + length as u64).div_ceil(block) * block);
        let owned = self.files.owns_blocks(ino, start, end, |index| self.page(ino, index).is_some());
        if !self.observed(owned)? { return Err(AdmissionError::Denied(denied)); }
        self.reserve_data(ino, offset, length, Operation::InPlace, false)
    }

    /// Settle the same edits against a private copy before changing
    /// namespace, metadata or page-cache state. The release is admitted
    /// only when the settled post-image of the open generation still covers
    /// a floor at its own geometry (DEV-250(2b), DEV-241): R0, which a
    /// writable mount needs, when the release frees its blocks or their
    /// first batch, and R when all of them wait for a later step (an open
    /// file, or the nodes of a deleted ROOT), which the rest of R funds.
    /// A closed file whose whole deletion does not fit goes to the cleanup
    /// service, with its first step in this post-image. So a volume between
    /// R0 and R, where recovery can leave it, still deletes files (#3576).
    #[inline(never)]
    fn trial_release(
        &mut self,
        bound: u64,
        edit: impl Fn(&mut FilesView<W>) -> Result<(), ops::Error>,
    ) -> Result<FilesView<W>, AdmissionError> {
        if self.files.log.is_some() || self.dirty_bytes != 0 {
            return Err(AdmissionError::ReleaseViewBusy);
        }
        for bounded in [false, true] {
            let trial = self.files.admission_copy(self.files.store().sibling());
            let mut trial = self.observed(trial)?;
            let waiting = trial.waiting_releases();
            let result = (|| {
                edit(&mut trial)?;
                let mut step = None;
                if bounded && !trial.serve_closed_orphans() { return Ok(false); }
                trial.prepare_commit_trimming(bound, bounded.then_some(&mut step), ops::TRIM_BATCH)?;
                let (blocks, units) = trial.free_capacity();
                let floor = if trial.waiting_releases() > waiting {
                    trial.single_root_floor()
                } else {
                    trial.single_root_service_floor()
                };
                Ok(floor.is_ok_and(|floor| Stock { blocks, units }.covers(floor)))
            })();
            match result {
                Ok(true) => return Ok(trial),
                Ok(false) | Err(ops::Error::ENOSPC) => {}
                Err(error) => { self.observed(Err(error))?; }
            }
        }
        // A refusal, like main's: the pressure path waits for any
        // publication that can promote PENDING, then revalidates
        // (DEV-250(2d)). The trials edited private copies, so the
        // namespace, metadata and page cache are as they were.
        Err(AdmissionError::Denied(DeniedGrant::new(&self.reservations.0.lock(), 0, 0, Operation::Unlink)))
    }

    /// The live transaction takes ownership of the exact metadata image.
    fn settle_release(
        &mut self,
        operation: Operation,
        bound: u64,
        edit: impl Fn(&mut FilesView<W>) -> Result<(), ops::Error>,
    ) -> Result<(), AdmissionError> {
        self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        let trial = self.trial_release(bound, edit)?;
        let blocks = trial.admission_allocated().saturating_sub(self.files.admission_allocated());
        let grant = self.reservations.reserve(self.durable.free_blocks, blocks, operation)
            .map_err(|_| Errno(ENOSPC))?;
        self.grants.push(grant);
        self.metadata_reserved = self.metadata_reserved.saturating_add(blocks);
        self.metadata_edits = self.metadata_edits.wrapping_add(1);
        self.files.files = trial;
        // The trial edited the trees, not the journal records, so no journal
        // entry holds this release: the next fsync takes a checkpoint.
        if let Some(records) = self.files.journal.as_mut() { records.refused = true; }
        Ok(())
    }

    /// A release whose estimate the R floor refuses on a one-ROOT volume is
    /// settled privately instead (DEV-250(2b)). Far above R the estimate is
    /// granted and the release runs main's path. While the open generation
    /// retains grants, the refusal stands instead: the pressure path
    /// publishes them, as on main, and the release retries against a
    /// settled ledger (DEV-250(2d)).
    fn release_settles(&self, operation: Operation, result: &Result<impl Sized, AdmissionError>) -> bool {
        matches!(result, Err(AdmissionError::Denied(_)))
            && self.grants.is_empty()
            && self.single_root(operation).is_some()
    }

    /// Called with mutation admission held, before publishing dirty pages or
    /// inode changes. Clean mapped blocks also need fresh COW allocations.
    fn reserve_data(
        &mut self,
        ino: u64,
        offset: u64,
        length: usize,
        operation: Operation,
        empty_file: bool,
    ) -> Result<DataGrant, AdmissionError> {
        self.reserve_data_and(ino, offset, length, operation, empty_file, 0, false)
    }
    /// A shrink's reservation: its tail page's, and its first trim batch's
    /// at the price later batches pay, so the space that admits the shrink
    /// admits its continuations (review M7).
    fn reserve_shrink(&mut self, ino: u64, floor: u64, mapped_tail: bool, checked: bool) -> Result<DataGrant, AdmissionError> {
        // The file's own paths only: the orphan object's path is not read
        // under the mount lock, where a cold node would wait for I/O
        // (lock_order). Its uncopied nodes are priced at the most a path has,
        // the root's level plus one, so the price is no lower than the
        // worker's for the same batch.
        let result = self.files.batch_paths(ino, floor, ops::TRIM_BATCH, false);
        let (mut paths, _) = self.observed(result)?;
        paths.uncopied_fs_nodes = paths.uncopied_fs_nodes.checked_add(paths.fs_height + 1).ok_or(Errno(ENOSPC))?;
        let batch = trim_batch_estimate(&paths, ops::TRIM_BATCH).ok_or(Errno(ENOSPC))?
            .blocks().map_err(|_| Errno(ENOSPC))?;
        self.reserve_data_and(ino, floor, usize::from(mapped_tail), Operation::Truncate, false, batch, checked)
    }
    /// `reserve_data`, with `extra` blocks for edits planned outside the
    /// file's data paths.
    fn reserve_data_and(
        &mut self,
        ino: u64,
        offset: u64,
        length: usize,
        operation: Operation,
        empty_file: bool,
        extra: u64,
        checked: bool,
    ) -> Result<DataGrant, AdmissionError> {
        self.nodes.get(&ino).ok_or(Errno(EIO))?;
        // The open generation's pages only: a page copied from a frozen
        // generation is a new page of this one and needs its own block.
        let open = self.dirty.get(&ino);
        let (new_pages, pages, runs) = match open {
            Some(node) => node.pages.reservation_runs(offset, length),
            None => DirtyPages::default().reservation_runs(offset, length),
        };
        let reserved_metadata = open.map_or(0, |node| node.reserved_metadata);
        if self.files.front_priced(ino) && self.files.front_inode(ino).is_some() {
            return self.front_data_grant(new_pages, pages, extra, operation);
        }
        // A first write that fits in page 0 of an empty file, whatever its
        // byte count, is one data block and one EXTENT: the pricing below
        // holds for it as for a single byte (DEV-285).
        let first_write = empty_file && offset == 0 && (1..=BLOCK_SIZE).contains(&length) && open.is_none();
        let base = (self.durable.generation, self.files.log.is_some());
        let known = open.and_then(|node| node.uncopied).filter(|known| known.base == base);
        let result = match known {
            Some(known) => self.files.reservation_paths_with(ino, Some(known.nodes)),
            None => self.files.reservation_paths(ino),
        };
        let paths = self.observed(result)?;
        let uncopied = Some(Uncopied { nodes: paths.uncopied_fs_nodes, base });
        let replay = if first_write { self.replay_cost(&paths)? } else { None };
        let space = replay.map_or(self.replay_space, |(_, space)| space);
        let (funded_debt, unpaid) = self.unpaid_metadata(&paths, space)?;
        if first_write && (self.files.log.is_none() || replay.is_some()) {
            // One data block and one EXTENT without boundary slices. The
            // foreground INODE edit can copy two nodes at each old level
            // below the root and the root itself. The extent may use a
            // different path. The two same-size INODE updates during drain
            // already have a private path, but can each rebalance with an
            // older sibling per level. Any levels grown since admission
            // belong to this transaction. Include a full split cascade.
            let fs_height = replay.map_or(paths.fs_height, |(height, _)| height);
            let fs_nodes = 6 * fs_height + 9;
            let metadata = 4 * fs_nodes;
            // Design 2.8 bounds the SPACE fixpoint for the whole open
            // transaction. Retain the base topology once, plus growth for
            // the added REF; later files share the same pending fixpoint.
            let first_write_space = self.first_write_space.max(
                replay.map_or(4 * (2 * paths.space_nodes + paths.space_height), |(_, space)| space));
            let blocks = (1 + metadata + 4 + (first_write_space - self.first_write_space))
                .checked_add(unpaid).and_then(|blocks| blocks.checked_add(extra)).ok_or(Errno(ENOSPC))?;
            self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            let grant = self.reserve_blocks(blocks, operation)?;
            return Ok(DataGrant { uncopied, grant, metadata: metadata + 4, first_write_space, funded_debt,
                replay_space: replay.map(|(_, space)| space), drain_growth: 1 });
        }
        // The drain edits an EXTENT item for each run of dirty pages, and the
        // INODE item. Each edit may split a node at every level, make a new
        // root, and copy the siblings that a split or a merge touches: four
        // nodes a level, as in `metadata_estimate`.
        // In place, a run also replaces the items of the data run it cuts, up
        // to 256 neighbours, which reach two leaves more.
        let carved = if operation == Operation::InPlace { 2 * runs * (paths.fs_height + 1) } else { 0 };
        let fs_levels = runs.checked_add(1)
            .and_then(|n| n.checked_mul(4 * (paths.fs_height + 2)))
            .and_then(|n| n.checked_add(carved))
            .ok_or(Errno(ENOSPC))?;
        // The file's nodes that its runs and its INODE item can reach. New
        // data is priced as if each page were a run, with the two leaves
        // that the neighbours of a data run it cuts can reach.
        let reached = if operation == Operation::InPlace { 3 * runs + 1 } else { 5 * pages + 1 };
        let uncopied_fs_nodes = paths.uncopied_fs_nodes.min(reached.saturating_mul(paths.fs_height + 1));
        let copies = uncopied_fs_nodes.checked_add(fs_levels).ok_or(Errno(ENOSPC))?;
        let shared = paths.shared_copy_changes(copies).ok_or(Errno(ENOSPC))?;
        let space_changes = copies.checked_add(pages)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_mul(3))
            .and_then(|n| n.checked_add(shared))
            .ok_or(Errno(ENOSPC))?;
        let estimate = Estimate {
            data_blocks: pages,
            uncopied_fs_nodes,
            fs_levels,
            space_changes,
            space_height: paths.space_height,
            space_nodes: paths.space_nodes,
        };
        let metadata = estimate.blocks().map_err(|_| Errno(ENOSPC))? - pages;
        let blocks = new_pages.checked_add(metadata.saturating_sub(reserved_metadata))
            .and_then(|blocks| blocks.checked_add(unpaid))
            .and_then(|blocks| blocks.checked_add(extra))
            .ok_or(Errno(ENOSPC))?;
        if blocks != 0 {
            self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        }
        // durable.free_blocks includes the allocations covered by both the
        // publishing generation and the open generation. Do not debit them
        // a second time before asking the ledger for a grant.
        let grant = if checked {
            self.reservations.reserve(self.durable.free_blocks, blocks, operation).map_err(AdmissionError::Denied)
        } else {
            self.reserve_blocks(blocks, operation)
        };
        grant.map(|grant| DataGrant { uncopied, grant, metadata, first_write_space: self.first_write_space, funded_debt,
                replay_space: None, drain_growth: pages.saturating_mul(511) })
    }
    /// The open generation's dirty entry for `ino` and room to record it as
    /// dirty, taken before a data change, so `finish_data` makes no heap
    /// request.
    fn reserve_dirty(&mut self, ino: u64) -> Result<(), Errno> {
        self.dirty.try_get_or_insert_with(ino, GenPages::default).map_err(|_| Errno(ENOMEM))?;
        self.dirty_nodes.reserve_inserts(1).map_err(|_| Errno(ENOMEM))
    }
    /// Record the frames a write through the page cache published as the
    /// open generation's pages of `ino` (E3-8), in the room the write's
    /// preparation reserved (`reserve_dirty`, `DirtyPages::reserve_shares`).
    /// Allocates nothing; the entry the preparation made is still there,
    /// since the exclusion has been held since.
    /// claim-lint:ok: kernel/src/fs/breenfs/vfs.rs write_part and resize, which reserve the entry and its room before publishing.
    fn share_pages(&mut self, ino: u64, written: impl Iterator<Item = (u64, GenFrame)>) {
        let Some(open) = self.dirty.get_mut(&ino) else {
            self.fail("write-pages", Errno(EIO));
            return;
        };
        let before = open.pages.bytes();
        for (index, frame) in written {
            open.pages.insert_shared(index, frame);
        }
        self.dirty_bytes = self.dirty_bytes - before + open.pages.bytes();
        // The pages the admission charged are dirty now (11.5).
        self.settle_dirty(false);
    }
    fn finish_data(&mut self, ino: u64, reservation: DataGrant, result: Result<(), Errno>) -> Result<(), Errno> {
        let DataGrant { uncopied, grant, metadata, first_write_space, funded_debt, replay_space, drain_growth } = reservation;
        if result.is_ok() {
            self.nodes.get(&ino).ok_or(Errno(EIO))?;
            self.first_write_space = first_write_space;
            self.drain_growth = self.drain_growth.saturating_add(drain_growth);
            if let Some(space) = replay_space { self.replay_space = space; }
            else { self.files.replay_bounds = None; }
            // reserve_dirty made the entry and the set's room before the edit.
            let node = self.dirty.get_mut(&ino).ok_or(Errno(EIO))?;
            node.reserved_metadata = node.reserved_metadata.max(metadata);
            node.uncopied = uncopied.or(node.uncopied);
            self.dirty_nodes.insert_reserved(ino);
            if grant.blocks() != 0 { self.grants.push(grant); }
            else { self.reservations.release(grant); }
            // Credit only the existing debt measured and funded at admission.
            self.metadata_reserved = self.metadata_reserved.max(funded_debt);
        } else {
            // DirtyPages prepares its pages before changing the dirty map.
            self.reservations.release(grant);
        }
        result
    }
    /// Whether the front end takes an operation (design 7.1), or the cause
    /// it declines (`front::counters::DECLINES`); no answer with it off.
    fn front_admits(&self) -> Option<Result<(), usize>> {
        self.files.front.as_ref()?;
        Some(if self.failed || self.damaged.is_some() {
            Err(3)
        } else if self.overlay.is_some() {
            Err(4)
        } else if self.roots.len() != 1 {
            Err(5)
        } else if self.staging.is_some() {
            Err(6)
        } else if self.files.files.includes_tagged_tree() {
            Err(7)
        } else {
            Ok(())
        })
    }
    /// The deferred list's bound counts the changes a checkpoint applies,
    /// not the emptied entries (`Cancelled`), and caps the list at twice it.
    fn front_full(&self) -> bool {
        self.files.front_live() >= FRONT_MAX || self.files.front_deferred.len() >= 2 * FRONT_MAX
    }
    /// The front end's grant for one operation (BreenFS v2 design 7.1). A
    /// checkpoint applies the generation's deferred changes in one
    /// preparation transaction, which copies each FS node at most once, and
    /// the tree does not change under the open generation's deferred keys.
    /// The generation's keys therefore cost at most the earlier-generation
    /// nodes whose key ranges can hold their objects' items (each object's
    /// nodes found once per generation, by a walk of its key range), plus a
    /// split per FRONT_KEYS_PER_SPLIT new keys at each level for this list
    /// and the frozen one applied first, with the SPACE changes of those
    /// copies. Each operation is granted the increase of that bound.
    /// `born`, a create's new inode number, is priced with the next
    /// FRONT_INODE_RUN numbers in one walk when the priced run does not hold
    /// it and ends where it starts (the numbers are handed out in order);
    /// otherwise it is walked as one more object. A landing shortfall
    /// `front_landed` was refused is collected first (`front_owed`), so a
    /// generation with no tree edit after its landing does not freeze
    /// short of it (#3628 review).
    fn front_grant(&mut self, keys: u64, objects: &[u64], born: Option<u64>, operation: Operation)
        -> Result<Grant, AdmissionError>
    {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _stage = crate::profile::Stage::enter(crate::profile::TAG_FRONT_GRANT);
        let mut fresh = Vec::new();
        let (run, single) = match born {
            Some(ino) if self.files.front_priced(ino) => (None, None),
            Some(ino) if self.files.front_inodes.is_empty() || self.files.front_inodes.end == ino =>
                (Some((ino, ino.saturating_add(FRONT_INODE_RUN - 1))), None),
            other => (None, other),
        };
        let walked = {
            let files = &self.files;
            objects.iter().chain(single.iter()).filter(|object| !files.front_priced(**object))
                .map(|&object| (object, object))
                .chain(run)
                .try_for_each(|range| {
                    files.files.front_object_nodes(range, &mut |addr| {
                        if !files.front_nodes.contains(&addr) {
                            if fresh.try_reserve(1).is_err() {
                                return false;
                            }
                            fresh.push(addr);
                        }
                        true
                    })
                })
        };
        self.observed(walked)?;
        fresh.sort_unstable();
        fresh.dedup();
        let new_objects = objects.iter().chain(single.iter()).filter(|object| !self.files.front_priced(**object)).count();
        self.files.front_nodes.reserve_inserts(fresh.len()).map_err(|_| Errno(ENOMEM))?;
        self.files.front_objects.reserve_inserts(new_objects).map_err(|_| Errno(ENOMEM))?;
        let (before_keys, before_nodes) = (self.files.front_keys, self.files.front_nodes.len() as u64);
        let after_keys = before_keys.checked_add(keys).ok_or(Errno(ENOSPC))?;
        let after_nodes = before_nodes + fresh.len() as u64;
        let space = self.files.front_space;
        let blocks = self.front_budget(after_keys, after_nodes, space)?
            .saturating_sub(self.front_budget(before_keys, before_nodes, space)?);
        // A landing shortfall is the generation's whatever this operation
        // does, so it is a grant of its own, retained now; a refusal sends
        // the operation to the full path, whose admission collects it.
        let owed = self.front_owed();
        self.grants.try_reserve(1 + usize::from(owed != 0)).map_err(|_| Errno(ENOMEM))?;
        if owed != 0 {
            let collected = self.reserve_blocks(owed, Operation::Allocate)?;
            self.grants.push(collected);
            self.metadata_reserved += owed;
            self.landed_short = 0;
        }
        let grant = self.reserve_blocks(blocks, operation)?;
        // The grant is given: the objects and nodes are this generation's.
        for addr in fresh { self.files.front_nodes.insert_reserved(addr); }
        for &object in objects.iter().chain(single.iter()) { self.files.front_objects.insert_reserved(object); }
        if let Some((first, last)) = run {
            let start = if self.files.front_inodes.is_empty() { first } else { self.files.front_inodes.start };
            self.files.front_inodes = start..last.saturating_add(1);
        }
        self.files.front_keys = after_keys;
        super::front::counters::add(&super::front::counters::PRICED_NODES, after_nodes - before_nodes);
        Ok(grant)
    }
    /// A data write to `ino`, whose create this generation's front end holds
    /// and priced (`front_grant`): `new_pages` pages the write adds to the
    /// `pages` the generation holds for the file. The checkpoint inserts
    /// their EXTENTs in the same preparation as the create, on nodes the
    /// create's grant priced, so the write adds its keys and its
    /// allocation's SPACE changes to the generation's bound and is granted
    /// that increase and its data blocks. The pages the generation already
    /// held are in the bound from their own writes: adding them again made a
    /// stream's k-th write pay for k writes' keys (rig check 8).
    fn front_data_grant(&mut self, new_pages: u64, pages: u64, extra: u64, operation: Operation)
        -> Result<DataGrant, AdmissionError>
    {
        // At worst each new page is an EXTENT item of its own. The other two
        // keys are a second item for an extent that the write cuts in two,
        // and the INODE item. SPACE has three changes for each data run
        // allocated (`Estimate::space_changes`), and for one that is replaced.
        let keys = new_pages.saturating_add(2);
        let space = new_pages.saturating_add(1).saturating_mul(3);
        let nodes = self.files.front_nodes.len() as u64;
        let (before_keys, before_space) = (self.files.front_keys, self.files.front_space);
        let (after_keys, after_space) = (before_keys.saturating_add(keys), before_space.saturating_add(space));
        let metadata = self.front_budget(after_keys, nodes, after_space)?
            .saturating_sub(self.front_budget(before_keys, nodes, before_space)?);
        let blocks = new_pages.checked_add(metadata).and_then(|b| b.checked_add(extra)).ok_or(Errno(ENOSPC))?;
        self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        let grant = self.reserve_blocks(blocks, operation)?;
        self.files.front_keys = after_keys;
        self.files.front_space = after_space;
        Ok(DataGrant { uncopied: None, grant, metadata: 0, first_write_space: self.first_write_space, funded_debt: 0,
            replay_space: Some(self.replay_space), drain_growth: pages.saturating_mul(511) })
    }
    /// The blocks the generation's first `keys` deferred keys can need, with
    /// `nodes` earlier-generation nodes on their objects' key ranges and
    /// `space` SPACE changes of data allocation.
    fn front_budget(&self, keys: u64, nodes: u64, space: u64) -> Result<u64, Errno> {
        if keys == 0 {
            return Ok(0);
        }
        let height = u64::from(self.files.root_pointer().level) + 1;
        let (space_height, space_nodes) = self.files.files.space_geometry();
        // A split per FRONT_KEYS_PER_SPLIT new keys at each level, and one
        // more, for this list and the frozen one the checkpoint applies first.
        let added = keys.saturating_add(self.files.front_frozen_keys);
        let growth = (height + 1).saturating_mul(1 + added / FRONT_KEYS_PER_SPLIT);
        let nodes = nodes.saturating_add(growth);
        Estimate {
            data_blocks: 0,
            uncopied_fs_nodes: nodes,
            fs_levels: 0,
            space_changes: nodes.saturating_mul(6).saturating_add(3).saturating_add(space),
            space_height,
            space_nodes,
        }
        .blocks()
        .map_err(|_| Errno(ENOSPC))
    }
    /// Ask for a checkpoint once the deferred changes reach FRONT_REQUEST,
    /// or when the open generation's grants pass half the space above the
    /// reserve (`open_grants_due`).
    fn front_requests_publication(&self) {
        if self.files.front_live() >= FRONT_REQUEST || self.open_grants_due() {
            cause_count(cause::RQ_FRONT, 1);
            self.signal.requested.store(true, Ordering::Release);
        }
    }
    fn reserve_create(&mut self, dir: u64, inline: bool) -> Result<MetadataGrant, AdmissionError> {
        if self.files.log.is_some() && self.files.replay_bounds.is_none() {
            return self.reserve_metadata(&[dir], 5, true, false, Operation::Allocate).map(Into::into);
        }
        let result = self.files.reservation_paths(dir);
        let paths = self.observed(result)?;
        if self.files.log.is_some() {
            if let Some((height, space)) = self.replay_cost(&paths)? {
                let current = self.files.metadata_estimate();
                let current = Self::metadata_blocks(self.observed(current)?, space)?;
                let edits = 4 + u64::from(inline);
                let blocks = 4 * (2 * height.max(1) * edits + 3) + space - self.replay_space;
                let blocks = blocks.checked_add(current.saturating_sub(self.metadata_reserved))
                    .ok_or(Errno(ENOSPC))?;
                self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                let grant = self.reserve_blocks(blocks, Operation::Allocate)?;
                return Ok(MetadataGrant { grant, replay_space: Some(space) });
            }
            return self.reserve_metadata(&[dir], 5, true, false, Operation::Allocate).map(Into::into);
        }
        // Grow INODE, DIR_ENTRY, DIR_INDEX (and INLINE for a symlink), and
        // replace the parent INODE. Below the original root, an edit can
        // copy the target and either copy a sibling or split the target.
        // The original root copies once if needed and can split once.
        // The new root and both children of that split have room for the
        // remaining create edits, and those nodes belong to this generation.
        let edits = 4 + u64::from(inline);
        let fs_nodes = 2 * paths.fs_height * edits + 2 + u64::from(!paths.private_fs_root);
        // Settlement prices queued orphan cleanup at the resulting root
        // height. Growing a level adds twelve FS nodes per orphan to that
        // estimate and can increase its SPACE charge too.
        // Its FS nodes and the nodes whose SPACE changes it prices differ
        // under the cleanup's topology bound (DEV-286(c)).
        let result = self.files.orphan_growth_paths(dir, 3 + usize::from(inline));
        let (growth, growth_changes) = self.observed(result)?;
        let changed_nodes = fs_nodes.checked_add(growth_changes).ok_or(Errno(ENOSPC))?;
        let fs_nodes = fs_nodes.checked_add(growth).ok_or(Errno(ENOSPC))?;
        let shared = paths.shared_copy_changes(changed_nodes).ok_or(Errno(ENOSPC))?;
        let estimate = Estimate {
            fs_levels: fs_nodes,
            // Up to two deferred records per FS allocation and the ROOT
            // update, and the references copies of shared nodes take.
            // Include each in the remaining-debt calculation.
            space_changes: (6 * changed_nodes + 3).checked_add(shared).ok_or(Errno(ENOSPC))?,
            space_height: paths.space_height,
            space_nodes: paths.space_nodes,
            ..Estimate::default()
        };
        self.reserve_namespace(estimate, Operation::Allocate).map(Into::into)
    }
    /// Reserve COW paths and structural edits before a namespace mutation.
    /// Each item edit allows a split/merge path, its COW siblings and a new
    /// root. Small calls retain separate item, sibling and root-transition
    /// paths as conservative commit headroom.
    fn reserve_metadata(
        &mut self,
        objects: &[u64],
        edits: u64,
        new_inode: bool,
        orphans: bool,
        operation: Operation,
    ) -> Result<Grant, AdmissionError> {
        let result = self.files.metadata_reservation_paths(objects, new_inode, orphans);
        let mut paths = self.observed(result)?;
        // An edit copies at most four nodes of each level, whatever else the
        // objects hold.
        paths.uncopied_fs_nodes = paths.uncopied_fs_nodes.min(edits.max(3).saturating_mul(4 * (paths.fs_height + 2)));
        let estimate = metadata_estimate(&paths, edits).ok_or(Errno(ENOSPC))?;
        // The objects share one tree (metadata_reservation_paths).
        let tree = objects.iter().copied().min().unwrap_or(2);
        let estimate = self.with_orphan_growth(estimate, tree, edits)?;
        self.reserve_namespace(estimate, operation)
    }
    /// One batch of changes to `ino`'s extents from `start` on, as its
    /// pending trim's next, priced as the worker prices it (review M7).
    fn reserve_trim_batch(&mut self, ino: u64, start: u64) -> Result<Grant, AdmissionError> {
        let result = self.files.trim_paths(ino, start, ops::TRIM_BATCH, false);
        let (paths, _) = self.observed(result)?;
        let estimate = trim_batch_estimate(&paths, ops::TRIM_BATCH).ok_or(Errno(ENOSPC))?;
        let estimate = self.with_orphan_growth(estimate, ino, 3)?;
        self.reserve_namespace(estimate, Operation::Truncate)
    }
    /// Settlement prices the open transaction's queued orphan cleanup at the
    /// resulting root height (Transaction::metadata_estimate): an edit that
    /// adds a level to `tree`'s root adds twelve FS nodes per queued orphan
    /// (one under the cleanup's topology bound, DEV-286(c)) and three SPACE
    /// changes for each of the twelve. Add them to `estimate` wherever its
    /// `edits` item edits can grow that root, so finish_metadata does not
    /// find the debt above the grant (DEV-273(2)). Nothing when none is
    /// queued.
    /// claim-lint:ok: tools/breenfs-host-tests/src/orphan_growth.rs checks a link and a create during a publication that add a root level.
    fn with_orphan_growth(&mut self, estimate: Estimate, tree: u64, edits: u64) -> Result<Estimate, Errno> {
        let result = self.files.orphan_growth_paths(tree, usize::try_from(edits).map_err(|_| Errno(ENOSPC))?);
        let (nodes, changed_nodes) = self.observed(result)?;
        Ok(Estimate {
            fs_levels: estimate.fs_levels.checked_add(nodes).ok_or(Errno(ENOSPC))?,
            space_changes: changed_nodes.checked_mul(3).and_then(|changes| changes.checked_add(estimate.space_changes))
                .ok_or(Errno(ENOSPC))?,
            ..estimate
        })
    }
    fn reserve_namespace(&mut self, estimate: Estimate, operation: Operation) -> Result<Grant, AdmissionError> {
        let result = self.files.metadata_estimate();
        let current = self.observed(result)?;
        let combined = Estimate {
            data_blocks: current.data_blocks,
            fs_levels: estimate.fs_levels.checked_add(current.fs_levels).ok_or(Errno(ENOSPC))?,
            // The namespace estimate already has room for the mounted ROOT
            // update. Apply the SPACE cap to the combined changes once.
            space_changes: estimate.space_changes.checked_add(current.space_changes - 3)
                .ok_or(Errno(ENOSPC))?,
            ..estimate
        };
        let combined = Self::metadata_blocks(combined, self.replay_space)?;
        let standalone = estimate.blocks().map_err(|_| Errno(ENOSPC))?;
        let blocks = standalone.max(combined.saturating_sub(self.metadata_reserved));
        self.grants.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        self.reserve_blocks(blocks, operation)
    }
    /// Whether retained grants pass half the space that changes in place may
    /// use, so that a full volume does not publish after each edit. On a
    /// journalled mount (BreenFS v2 design 6, #3588) only the open
    /// generation's grants count: a frozen generation's grants settle at its
    /// own install, and counting them asks for a checkpoint after each edit
    /// while one runs, which cascades.
    fn open_grants_due(&self) -> bool {
        let trigger = self.durable.free_blocks.saturating_sub(self.kept_back() / 2) / 2;
        let retained = if self.journal.is_some() { self.grants.blocks } else { self.reservations.outstanding() };
        retained > trigger
    }
    fn finish_metadata<T>(&mut self, objects: &[u64], reservation: impl Into<MetadataGrant>, result: Result<T, ops::Error>) -> Result<T, Errno> {
        let MetadataGrant { mut grant, replay_space } = reservation.into();
        if result.is_ok() {
            self.metadata_edits = self.metadata_edits.wrapping_add(1);
            // durable.free_blocks still includes private allocations. Keep
            // those and the work publication still owes, once per transaction;
            // return unused worst-case paths (E24 ledger 509(n)).
            let space = replay_space.unwrap_or(self.replay_space);
            let debt = self.metadata_debt(space, true);
            let mut retained = match debt {
                Ok(debt) => debt.saturating_sub(self.metadata_reserved),
                Err(error) if latches_on_read(error) => {
                    self.reservations.release(grant);
                    return self.edited(objects, Err(error));
                }
                // The change is made and what it owes is not known now: keep
                // all that was granted for it.
                Err(_) => grant.blocks(),
            };
            if retained > grant.blocks() {
                // The change owes more than was foreseen. It is made, so the
                // rest has to be had now, or the generation that holds it may
                // not fit on the disk.
                let more = self.grants.try_reserve(2).ok()
                    .and_then(|()| self.reserve_blocks(retained - grant.blocks(), Operation::Truncate).ok());
                let Some(more) = more else {
                    self.reservations.release(grant);
                    self.fail("unfunded-edit", Errno(ENOSPC));
                    return self.edited(objects, Err(ops::Error::ENOSPC));
                };
                self.metadata_reserved += more.blocks();
                retained -= more.blocks();
                self.grants.push(more);
            }
            // `retained` is at most the grant, so this cannot be refused.
            if replay_space.is_none() {
                let _ = self.reservations.settle(&mut grant, retained);
            }
            // The real replay may copy different paths. Keep its FS bound
            // until publication, even if the scratch edit used fewer nodes.
            self.replay_space = space;
            self.first_write_space = self.first_write_space.max(space);
            self.metadata_reserved += retained;
            if replay_space.is_some() {
                self.replay_held = self.replay_held.saturating_add(grant.blocks() - retained);
            }
            if grant.blocks() != 0 { self.grants.push(grant); }
            else { self.reservations.release(grant); }
            // E24 coordinator ledger 558(x2): request background publication
            // before retained reservations force foreground admission to flush.
            if self.open_grants_due() {
                cause_count(cause::RQ_GRANTS, 1);
                self.signal.requested.store(true, Ordering::Release);
            }
        } else { self.reservations.release(grant); }
        self.edited(objects, result)
    }
}
/// What a sync waits on: its receipt, or, when the heap refused one, the
/// open generation it would have named (E1-15 review M4).
enum SyncReceipt {
    Waiter(Arc<super::commit::FsyncWaiter>),
    Generation(u64),
}
/// Generation N from freeze to install, owned by its publication (E24
/// coordinator 597/601). Preparation runs on it without mount exclusion and
/// may yield anywhere (ruling 488); foreground state is not reachable from it.
/// Passes after which a reader holds publication off (design 7.2 step 4).
/// A commit that moves the block a pass is reading costs that reader one more
/// pass. The host check publishes one such commit for every pass of its
/// reader, which then finishes within this many passes and one more.
const PASS_HOLD: u32 = 4;

/// The directory entries one readdir pass collects before the sink sees them
/// (design 7.2 step 5), counted as name bytes plus READDIR_RECORD_OVERHEAD.
/// A getdents64 record takes at least that many bytes, so a reply buffer of
/// up to this size is filled from one pass.
const READDIR_PASS_BYTES: usize = 64 * 1024;
const READDIR_RECORD_OVERHEAD: usize = 24;
/// Records a pass's batch has room for before it grows, with 16 name bytes each.
const READDIR_BATCH_START: usize = 128;

/// One read-only operation's work in a no-wait pass (design 7.2).
trait PassOp<W: Wait + 'static> {
    type Output;
    /// Runs under the mount state lock with the mount's stores in no-wait
    /// mode. Its result is discarded when the pass needed the device.
    fn pass(&mut self, fs: &BreenFs<W>, state: &mut MountState<W>) -> Result<Self::Output, Errno>;
    /// The pass recorded data runs to read with the lock released.
    fn wants_data(&self) -> bool {
        false
    }
    /// Read the recorded data runs, with the lock released and the durable
    /// generation pinned.
    fn fetch_data(&mut self, _fs: &BreenFs<W>) -> Result<(), Errno> {
        Ok(())
    }
    /// The result reports timestamps, so once the read's pending stamps are
    /// applied it is computed again.
    fn reflects_touches(&self) -> bool {
        false
    }
    /// The pass reads through the front end's overlay (design 7) and needs
    /// no settled tree.
    fn front_aware(&self) -> bool {
        false
    }
    /// The caller can do without the answer: a node that cannot be read is no
    /// failure of the mount.
    fn optional(&self) -> bool {
        false
    }
}

/// The inode whose access time a read, which has its data, wants to move. It
/// comes from its node, which the edit needs, not from the inode cache.
struct ReadInode(u64);
impl<W: Wait + 'static> PassOp<W> for ReadInode {
    type Output = ();
    fn pass(&mut self, _: &BreenFs<W>, state: &mut MountState<W>) -> Result<(), Errno> {
        state.files.inode(self.0).map(|_| ()).map_err(errno)
    }
    fn front_aware(&self) -> bool {
        true
    }
    fn optional(&self) -> bool {
        true
    }
}

/// An operation whose passes read only metadata.
struct Plain<F> {
    run: F,
    reflects_touches: bool,
    // Its reads take the front end's overlay (design 7), so its passes need
    // no settled tree.
    front_aware: bool,
}
impl<W, T, F> PassOp<W> for Plain<F>
where
    W: Wait + 'static,
    F: FnMut(&BreenFs<W>, &mut MountState<W>) -> Result<T, Errno>,
{
    type Output = T;
    fn pass(&mut self, fs: &BreenFs<W>, state: &mut MountState<W>) -> Result<T, Errno> {
        (self.run)(fs, state)
    }
    fn reflects_touches(&self) -> bool {
        self.reflects_touches
    }
    fn front_aware(&self) -> bool {
        self.front_aware
    }
}
fn metadata<W, T, F>(run: F) -> Plain<F>
where
    W: Wait + 'static,
    F: FnMut(&BreenFs<W>, &mut MountState<W>) -> Result<T, Errno>,
{
    Plain { run, reflects_touches: false, front_aware: false }
}
/// `metadata` for a pass whose reads go through the overlay-aware ones
/// (`OpenFiles::lookup`, `inode`, `MountState::attrs`, `open_locked`).
fn front_metadata<W, T, F>(run: F) -> Plain<F>
where
    W: Wait + 'static,
    F: FnMut(&BreenFs<W>, &mut MountState<W>) -> Result<T, Errno>,
{
    Plain { run, reflects_touches: false, front_aware: true }
}

/// A reader's hold on its device's publication (design 7.2 step 4). It is
/// counted on the device, so a read-only mount's reader holds off the writer
/// on another mount; its release wakes that writer's commit worker, whose
/// freeze waited for it.
struct PublicationHold<'a>(&'a DeviceMounts);
impl Drop for PublicationHold<'_> {
    fn drop(&mut self) {
        self.0.read_holds.fetch_sub(1, Ordering::SeqCst);
        let writer = self.0.writer.lock().as_ref().and_then(Weak::upgrade);
        if let Some(signal) = writer {
            signal.wake_all();
        }
    }
}

/// Clean runs a read or fill recorded or copied to its destination. A pass
/// keeps the bytes when it reaches the same file range, blocks and checksums.
/// The next pass drops the runs the previous pass did not reach, because that
/// pass may have overwritten their bytes with another run, dirty data or a
/// hole. That holds whether or not the pass fetched: a read-only pass that
/// loses the pin race passes again without fetching.
#[derive(Default)]
struct Fills {
    done: Vec<(DeferredRun, bool)>,
    reusable: usize,
    wanted: Vec<DeferredRun>,
}
impl Fills {
    /// A pass begins: drop the runs the previous pass did not reach, clear
    /// the reached marks and the recorded runs.
    fn restart(&mut self) {
        self.done.retain(|(_, reached)| *reached);
        self.reusable = self.done.len();
        for (_, reached) in &mut self.done {
            *reached = false;
        }
        self.wanted.clear();
    }
    fn filled(&mut self, run: &DeferredRun) -> bool {
        // Runs already copied in this pass precede the one being visited.
        let Some((_, reached)) = self.done[..self.reusable].iter_mut().find(|(done, _)| done == run) else {
            return false;
        };
        *reached = true;
        true
    }

    fn want(&mut self, run: DeferredRun) -> Result<(), ReadError> {
        self.wanted.try_reserve(1).map_err(|_| ReadError::Device(BlockError::OutOfMemory))?;
        self.wanted.push(run);
        Ok(())
    }

    /// Read the runs the pass recorded, with the lock released, straight
    /// into `buf`, which holds the file's bytes from `off`.
    fn fetch<W: Wait + 'static>(&mut self, fs: &BreenFs<W>, buf: &mut [u8], off: u64) -> Result<(), Errno> {
        for run in self.wanted.drain(..) {
            preemption_point();
            let blocks = read_run(fs.inner.data.as_ref(), &run)?;
            let skip = (run.lo - run.first) as usize;
            let take = (run.hi - run.lo) as usize;
            let at = (run.lo - off) as usize;
            buf[at..at + take].copy_from_slice(&blocks[skip..skip + take]);
            self.done.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            self.done.push((run, true));
        }
        Ok(())
    }
}
struct PassFills<'f> {
    fills: &'f mut Fills,
}
impl ops::Deferral for PassFills<'_> {
    fn filled(&mut self, run: &DeferredRun, _: &mut [u8]) -> bool {
        self.fills.filled(run)
    }
    fn want(&mut self, run: DeferredRun) -> Result<(), ReadError> {
        self.fills.want(run)
    }
}

/// What a data edit's no-wait attempt (design 7.3a row 1) found cold: the
/// nodes and runs its partly covered pages need, and the pages read for it
/// with the lock released. An attempt uses a staged page only while the
/// file's extent still names the same blocks with the same checksums, so a
/// commit between the read and the retake makes it stage again.
#[derive(Default)]
struct Staged {
    pages: Vec<(DeferredRun, Vec<u8>)>,
    wanted: Vec<DeferredRun>,
    nodes: Wanted,
    held: Held,
}
impl Staged {
    fn needs_io(&self) -> bool {
        !self.wanted.is_empty() || !self.nodes.is_empty()
    }
}
struct StagedFills<'f> {
    staged: &'f mut Staged,
}
impl ops::Deferral for StagedFills<'_> {
    fn filled(&mut self, run: &DeferredRun, out: &mut [u8]) -> bool {
        let Some((_, bytes)) = self.staged.pages.iter().find(|(staged, _)| staged == run) else {
            return false;
        };
        out.copy_from_slice(bytes);
        true
    }
    fn want(&mut self, run: DeferredRun) -> Result<(), ReadError> {
        self.staged.wanted.try_reserve(1).map_err(|_| ReadError::Device(BlockError::OutOfMemory))?;
        self.staged.wanted.push(run);
        Ok(())
    }
}

/// Read a deferred run's blocks into `blocks`, which holds them exactly, with
/// the lock released, and check them against their REF checksums: a fill's
/// run (E3-4), whose failure is its pages' outcome rather than the fill's.
fn read_run_into(device: &dyn BlockDevice, run: &DeferredRun, blocks: &mut [u8]) -> Result<(), ReadError> {
    device.read_blocks(run.phys, run.crcs().len(), blocks).map_err(ReadError::Device)?;
    let corrupt = blocks.chunks_exact(BLOCK_SIZE).zip(run.crcs())
        .position(|(block, expected)| super::crc32c::checksum(block) != *expected);
    #[cfg(feature = "breenfs_corrupt_inject")]
    if let Some(n) = corrupt {
        crate::serial_println!("\n[breenfs] corrupt-read block={} result=ReadError::Data", run.phys + n as u64);
    }
    match corrupt {
        Some(_) => Err(ReadError::Data),
        None => Ok(()),
    }
}

/// Read a deferred run's blocks with the lock released and check them
/// against their REF checksums (design 7.2 step 2).
fn read_run(device: &dyn BlockDevice, run: &DeferredRun) -> Result<Vec<u8>, Errno> {
    let length = run.crcs().len() * BLOCK_SIZE;
    let mut blocks = Vec::new();
    blocks.try_reserve_exact(length).map_err(|_| Errno(ENOMEM))?;
    blocks.resize(length, 0);
    device.read_blocks(run.phys, run.crcs().len(), &mut blocks).map_err(|error| read_cause_errno(error.into()))?;
    let corrupt = blocks.chunks_exact(BLOCK_SIZE).zip(run.crcs())
        .position(|(block, expected)| super::crc32c::checksum(block) != *expected);
    #[cfg(feature = "breenfs_corrupt_inject")]
    if let Some(n) = corrupt {
        crate::serial_println!("\n[breenfs] corrupt-read block={} result=ReadError::Data", run.phys + n as u64);
    }
    if corrupt.is_some() {
        return Err(Errno(EIO));
    }
    Ok(blocks)
}

/// A read-only mount's file read in passes (design 7.2). Each byte comes
/// from one source: the open generation's page, the frozen generation's, or
/// the Files view, which zeroes the gaps between extents itself. A
/// read-only mount takes no mapped store, so no cache page is newer than
/// those (E3-7 removed the overlay of cache pages).
struct ReadOp<'b> {
    ino: u64,
    off: u64,
    buf: &'b mut [u8],
    fills: Fills,
}
impl<W: Wait + 'static> PassOp<W> for ReadOp<'_> {
    type Output = usize;
    fn pass(&mut self, fs: &BreenFs<W>, state: &mut MountState<W>) -> Result<usize, Errno> {
        self.fills.restart();
        let (ino, off) = (self.ino, self.off);
        let size = state.regular(ino)?.size;
        if off >= size || self.buf.is_empty() {
            return Ok(0);
        }
        let length = (size - off).min(self.buf.len() as u64) as usize;
        let mut done = 0;
        while done < length {
            let pos = off + done as u64;
            let index = pos / BLOCK_SIZE as u64;
            let within = (pos % BLOCK_SIZE as u64) as usize;
            let take = (length - done).min(BLOCK_SIZE - within);
            // Newest first: the open generation's page, then the frozen
            // generation's, then the open Files view (E24 coordinator 597).
            if let Some(page) = state.page(ino, index) {
                self.buf[done..done + take].copy_from_slice(&page[within..within + take]);
                done += take;
            } else {
                // Keep a clean run together so Files resolves each extent's
                // REF once, even when a read spans several blocks.
                let mut end = done + take;
                while end < length {
                    let next = off + end as u64;
                    if state.page(ino, next / BLOCK_SIZE as u64).is_some() { break; }
                    end += (length - end).min(BLOCK_SIZE);
                }
                let mut deferral = PassFills {
                    fills: &mut self.fills,
                };
                let result = state.files.read_runs(
                    fs.inner.data.as_ref(), ino, pos, &mut self.buf[done..end], &mut |_, _| {},
                    Some(&mut deferral),
                );
                state.read_result(result)?;
                done = end;
            }
        }
        if !self.fills.wanted.is_empty() {
            return Ok(0);
        }
        Ok(length)
    }
    fn wants_data(&self) -> bool {
        !self.fills.wanted.is_empty()
    }
    fn fetch_data(&mut self, fs: &BreenFs<W>) -> Result<(), Errno> {
        self.fills.fetch(fs, self.buf, self.off)
    }
}

/// A generation view's file read (design 7.2): the projected root's clean
/// runs, read as the writer's reads are.
struct ViewRead<'b> {
    id: u64,
    closed: ops::Inodes,
    ino: u64,
    off: u64,
    buf: &'b mut [u8],
    fills: Fills,
}
impl<W: Wait + 'static> PassOp<W> for ViewRead<'_> {
    type Output = usize;
    fn pass(&mut self, fs: &BreenFs<W>, state: &mut MountState<W>) -> Result<usize, Errno> {
        self.fills.restart();
        let (ino, off) = (self.ino, self.off);
        let buf = &mut *self.buf;
        let mut deferral = PassFills {
            fills: &mut self.fills,
        };
        let result = state.files.files.with_read_root(self.id, &self.closed, |files| {
            files.read_runs(fs.inner.data.as_ref(), ino, off, buf, &mut |_, _| {}, Some(&mut deferral))
        });
        let result = state.observed(result)?;
        let read = state.read_result(result)?;
        if !self.fills.wanted.is_empty() {
            return Ok(0);
        }
        // The bytes past `read` are not the file's: they are left as the
        // caller gave them (E3-7, docs/plans/e3-page-cache.md 7.1).
        Ok(read)
    }
    fn wants_data(&self) -> bool {
        !self.fills.wanted.is_empty()
    }
    fn fetch_data(&mut self, fs: &BreenFs<W>) -> Result<(), Errno> {
        self.fills.fetch(fs, self.buf, self.off)
    }
}

/// The clean runs a fill's passes recorded, read or failed to read (E3-4 in
/// E2 design 7.2). A run read with the lock released was copied straight
/// into the batch's frames; a later pass that reaches the same run (file
/// range, device blocks and checksums) keeps those bytes. Runs a pass did
/// not reach are forgotten, because that pass may have written other bytes
/// over them. A run whose read failed (its device error, or no error for a
/// failed CRC) fails its pages in each later pass that reaches it, so the
/// passes end.
#[derive(Default)]
struct FrameFills {
    runs: Fills,
    failed: Vec<(DeferredRun, Option<BlockError>)>,
}
impl FrameFills {
    /// Read the runs the pass recorded, with the lock released, from `data`
    /// into `bounce` and from there into `pages`' frames.
    fn fetch(&mut self, data: &DataBlocks, pages: &mut FillBatch, bounce: &mut Vec<u8>) -> Result<(), Errno> {
        let base = pages.first() * BLOCK_SIZE as u64;
        let len = pages.len() * BLOCK_SIZE;
        for run in self.runs.wanted.drain(..) {
            preemption_point();
            let length = run.crcs().len() * BLOCK_SIZE;
            if bounce.len() < length {
                bounce.try_reserve_exact(length - bounce.len()).map_err(|_| Errno(ENOMEM))?;
                bounce.resize(length, 0);
            }
            match read_run_into(data, &run, &mut bounce[..length]) {
                Ok(()) => {
                    let skip = (run.lo - run.first) as usize;
                    let take = (run.hi - run.lo) as usize;
                    let mut frames = Frames { pages: &mut *pages, from: 0, len };
                    ops::ReadTarget::copy_in(&mut frames, (run.lo - base) as usize, &bounce[skip..skip + take]);
                    self.runs.done.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                    self.runs.done.push((run, true));
                }
                Err(error) => {
                    let cause = match error {
                        ReadError::Device(error) => Some(error),
                        _ => None,
                    };
                    self.failed.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                    self.failed.push((run, cause));
                }
            }
        }
        Ok(())
    }
}
struct FrameDeferral<'f> {
    fills: &'f mut FrameFills,
}
impl ops::Deferral for FrameDeferral<'_> {
    fn filled(&mut self, run: &DeferredRun, _: &mut [u8]) -> bool {
        self.fills.runs.filled(run)
    }
    fn want(&mut self, run: DeferredRun) -> Result<(), ReadError> {
        if let Some((_, cause)) = self.fills.failed.iter().find(|(failed, _)| *failed == run) {
            return Err(cause.map_or(ReadError::Data, ReadError::Device));
        }
        self.fills.runs.want(run)
    }
}

/// A fill's passes (E3-4, docs/plans/e3-page-cache.md 6.2, in E2 design
/// 7.2): each pass fills the batch again from the start under the mount
/// lock, from the dirty layers, resident blocks and the runs read before;
/// the runs it could not take are read with the lock released. `view` is a
/// snapshot's root and closed inodes; without one the fill reads the open
/// view.
struct FillOp<'b> {
    ino: u64,
    view: Option<(u64, ops::Inodes)>,
    pages: &'b mut FillBatch,
    bounce: &'b mut Vec<u8>,
    fills: FrameFills,
}
impl<W: Wait + 'static> PassOp<W> for FillOp<'_> {
    type Output = ();
    fn pass(&mut self, fs: &BreenFs<W>, state: &mut MountState<W>) -> Result<(), Errno> {
        let FillOp { ino, view, pages, bounce, fills } = self;
        let ino = *ino;
        fills.runs.restart();
        pages.forget_outcomes();
        let data = &*fs.inner.data;
        let mut deferral = FrameDeferral { fills };
        if let Some((id, closed)) = view {
            let offset = pages.first().saturating_mul(BLOCK_SIZE as u64);
            let len = pages.len() * BLOCK_SIZE;
            let result = state.files.files.with_read_root(*id, closed, |files| {
                files.read_target(data, ino, offset, &mut Frames { pages: &mut **pages, from: 0, len },
                    &mut **bounce, Some(&mut deferral))
            });
            let result = state.observed(result)?;
            state.read_result(result)?;
            return Ok(());
        }
        let size = state.regular(ino)?.size;
        let (first, block) = (pages.first(), BLOCK_SIZE as u64);
        // Pages at or past EOF stay unreported: EIO.
        let count = size.div_ceil(block).saturating_sub(first).min(pages.len() as u64) as usize;
        let mut n = 0;
        while n < count {
            let offset = (first + n as u64) * block;
            if let Some(page) = state.page(ino, first + n as u64) {
                pages.copy_in(n, 0, &page[..(size - offset).min(block) as usize]);
                pages.report(n, FillPage::Data);
                n += 1;
                continue;
            }
            // A run of pages no dirty layer holds is one read of the extents.
            let mut end = n + 1;
            while end < count && state.page(ino, first + end as u64).is_none() {
                end += 1;
            }
            let len = (size - offset).min(((end - n) * BLOCK_SIZE) as u64) as usize;
            let mut target = Frames { pages: &mut **pages, from: n, len };
            let result = state.files.read_target(data, ino, offset, &mut target, &mut **bounce, Some(&mut deferral));
            let read = state.read_result(result)?;
            // Below the inode's size and past the open view's EOF, `read`
            // returns 00 bytes too.
            if read < len {
                ops::ReadTarget::hole(&mut target, read, len - read);
            }
            n = end;
        }
        Ok(())
    }
    fn wants_data(&self) -> bool {
        !self.fills.runs.wanted.is_empty()
    }
    fn fetch_data(&mut self, fs: &BreenFs<W>) -> Result<(), Errno> {
        self.fills.fetch(&fs.inner.data, self.pages, self.bounce)
    }
}

struct FreezeStorage<W: Wait + 'static> {
    generation: Box<core::mem::MaybeUninit<FrozenGeneration<W>>>,
    recorded: Arc<AtomicBool>,
    pages: Arc<FrozenPages>,
    // N's front-end list, shared with the open view (`OpenFiles::front_frozen`).
    front: Arc<Vec<Change>>,
}

struct FrozenGeneration<W: Wait + 'static> {
    credits: Option<Arc<Credits>>,
    deferred_prefix: Option<u64>,
    reader_base: Option<overlay::BaseSlot>,
    // N's Files view as frozen, which preparation leaves unchanged
    // (DEV-88(3)): a refused preparation is dropped and the next one is
    // copied from this seed.
    seed: FilesView<W>,
    // The copy this preparation changes, until a refusal drops it. On
    // success it returns here as the next view for install.
    files: Option<FilesView<W>>,
    // Whether N+1 recorded a change to replay (the replay log's flag).
    recorded: Arc<AtomicBool>,
    // N's front-end changes (design 7), which each preparation attempt
    // applies to its copy before anything else; read in place, so a refused
    // attempt applies them again to the next copy.
    front: Arc<Vec<Change>>,
    commit: FrozenCommit,
    write_join: Vec<u8>,
    // Shared with readers through MountState.pending until install.
    pages: Arc<FrozenPages>,
    dirty_nodes: OrderedSet<u64>,
    touches: OrderedMap<u64, Arc<TouchedTimes>>,
    grants: Grants,
    ledger: SharedLedger,
    // N may reap deleted snapshots: the preparation reaps if its ledger
    // grants the work.
    reap: bool,
    // A generation of a damaged mount. Work that can wait for the next mount
    // could meet the bad node, which would cost this one everything. Set at the
    // freeze, or once such work has met it (`leaves_extras_out`).
    last: bool,
    single_root: bool,
    below_hold: bool,
    // No room for new data was left at the freeze (`Files::set_thrift`).
    thrift: bool,
    // Memory is short, so that a larger batch of the cleanup could be refused
    // each time N is prepared: the smallest one runs.
    narrow: bool,
    unchanged: bool,
    free_blocks: u64,
    // A journalled (BreenFS v2) mount's generation: its grants settle to its
    // prepared allocation before its writes (`settle_prepared`).
    journalled: bool,
}
/// What one successful preparation built alongside the next Files view.
struct Preparation<W: Wait + 'static> {
    prepared: Arc<super::commit::PreparedCommit>,
    durable_pending: PendingSummary,
    dead_remaining: u64,
    reap: Option<Grant>,
    // The ledger's grant for this generation's trim batch (DEV-97(3)).
    trim: Option<Grant>,
    // The ledger's grant for deleting the orphans unlinked while open that
    // fit above R in this generation (DEV-261(3)).
    reclaim: Option<Grant>,
    // Inodes whose notifications preparation consumed, and a trimmed file:
    // refreshed or pruned after install.
    touched: Vec<u64>,
    trimmed: Option<u64>,
    // A copy of the next view for N+1's replay, when N+1 had changes (DEV-88(3)).
    replay: Option<Box<FilesView<W>>>,
}
/// The step a preparation stopped at, and why.
type PreparationError = (&'static str, Errno);
impl<W: Wait + 'static> FrozenGeneration<W> {
    /// A cleanup-service grant (trim, orphan step or reap). On a volume
    /// holding one ROOT, `floor` is the service floor R0 (DEV-257(1)).
    fn reserve_service(&mut self, blocks: u64, operation: Operation, live: (u64, u64),
        floor: Result<Stock, super::space::Error>) -> Option<Grant> {
        let grant = if self.single_root {
            let floor = floor.ok()?;
            let contract = SingleRoot { live: Stock { blocks: live.0, units: live.1 }, floor };
            self.ledger.reserve_single_root(self.free_blocks, contract, blocks, operation).ok()
        } else {
            self.ledger.reserve(self.free_blocks, blocks, operation).ok()
        }?;
        Some(self.ledger.to_service(grant))
    }

    /// Apply each inode's deferred times from N's slot (601(2)). The slot
    /// stays whole, so a restarted preparation applies the same times.
    fn apply_touches(&self, files: &mut FilesView<W>) -> Result<Vec<u64>, PreparationError> {
        let mut touched = Vec::new();
        touched.try_reserve_exact(self.touches.len()).map_err(|_| ("apply-touches", Errno(ENOMEM)))?;
        for (&ino, stamps) in &self.touches {
            preemption_point();
            #[cfg(test)] publication_phases::visit(0);
            let mut stamps = stamps.for_publication(self.commit.generation());
            if self.below_hold {
                // Atime is optional here. It cannot spend the COW unit
                // that lets a depleted writable mount release user data.
                stamps.access = 0;
            }
            if !stamps.is_empty() {
                match apply_inode_touches(files, ino, Stamps::default(), stamps) {
                    // Times alone: the file's own node is the bad one.
                    Err(error) if self.last && latches_on_read(error) => continue,
                    applied => applied.map_err(|error| ("apply-touches", step_errno(error)))?,
                };
                touched.push(ino);
            }
        }
        Ok(touched)
    }
    // Readers keep the frozen pages until install (597): drain them in place
    // into the preparation's private extents.
    // Each run is written, and its copy freed, soon after it is placed
    // (DEV-312(3)); `stream` keeps the write in flight through preparation.
    fn drain_dirty(
        &self,
        files: &mut FilesView<W>,
        device: &dyn BlockDevice,
        stream: &mut super::commit::WriteStream<'_, W>,
        joined: &mut Vec<u8>,
    ) -> Result<(), Errno> {
        #[cfg(test)] let _phase = publication_phases::Phase::new("drain_dirty");
        files.record_placed(true);
        files.set_thrift(self.thrift);
        let drained = self.drain_each(files, device, stream, joined);
        files.set_thrift(false);
        files.record_placed(false);
        drained
    }
    fn drain_each(
        &self,
        files: &mut FilesView<W>,
        device: &dyn BlockDevice,
        stream: &mut super::commit::WriteStream<'_, W>,
        joined: &mut Vec<u8>,
    ) -> Result<(), Errno> {
        for &ino in &self.dirty_nodes {
            preemption_point();
            #[cfg(test)] publication_phases::visit(0);
            let Some(node) = self.pages.nodes.get(&ino) else { continue; };
            if node.pages.bytes() == 0 { continue; }
            let size = match files.inode(ino) {
                Ok(inode) => inode.size,
                // Closed orphans are reclaimed by preparation below.
                Err(ops::Error::ENOENT) => continue,
                Err(e) => return Err(step_errno(e)),
            };
            // Each run's drain changes only the inode's nblocks.
            node.pages.stage_runs_shared(size.max(node.allocated_end), |offset, length, fill| {
                // KEEP_SIZE reserves the whole run, but mapped stores beyond
                // EOF must stay private to memory. RunFill zeroes the rest.
                let visible = size.saturating_sub(offset).min(length as u64) as usize;
                files.drain_filled(device, ino, offset, length, &|out| {
                    out.put_fill(visible, fill);
                }, self.credits.is_some()).map_err(step_errno)?;
                stream.write_placed(files, joined).map_err(step_errno)
            })?;
        }
        Ok(())
    }
}
/// The kernel allocator's last refusal, heap or frame, for the latch line
/// (DEV-275(2)(b)): its cause, context and request size, so a latch that a
/// memory refusal reached names which layer refused and why. It is the
/// allocator's last refusal, not necessarily this edit's. Host adapters
/// have no kernel allocator and print the literal token. claim-lint:ok:
/// kernel/src/fs/breenfs/vfs.rs `LastRefusal::fmt` writes `kmem_cause=none`.
struct LastRefusal;
impl core::fmt::Display for LastRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        #[cfg(all(any(target_os = "none", target_os = "breenix"), not(test)))]
        {
            use crate::memory::kmem::AllocError;
            if let Some((cause, ctx, size)) = crate::memory::kmem::last_failure() {
                write!(f, "kmem_cause={}", cause.name())?;
                match cause {
                    AllocError::NoFrames { zone, order } => write!(f, " kmem_zone={zone} kmem_order={order}")?,
                    AllocError::NoVa { window } => write!(f, " kmem_window={window}")?,
                    AllocError::Refused => {}
                }
                return write!(f, " kmem_ctx={} kmem_size={size}", ctx.name());
            }
        }
        write!(f, "kmem_cause=none")
    }
}
/// The last waiting reclaim pass an allocation ran
/// (`file_map::last_allocation_pass`) and the page cache's inactive and
/// active list lengths per zone now, for the ENOMEM line (DEV-275(3)).
/// Host adapters have no kernel page cache and print the literal token.
/// claim-lint:ok: kernel/src/fs/breenfs/vfs.rs `LastPass::fmt` writes `pass=none`.
struct LastPass;
impl core::fmt::Display for LastPass {
    #[cfg(all(any(target_os = "none", target_os = "breenix"), not(test)))]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [want, looked, freed, kept] = crate::memory::file_map::last_allocation_pass();
        write!(f, "pass_want={want} pass_looked={looked} pass_freed={freed} pass_kept={kept} lru=")?;
        for (zone, &[inactive, active]) in crate::memory::file_map::lru_lengths().iter().enumerate() {
            write!(f, "{}{inactive}/{active}", if zone == 0 { "" } else { "," })?;
        }
        Ok(())
    }
    #[cfg(not(all(any(target_os = "none", target_os = "breenix"), not(test))))]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "pass=none")
    }
}
/// Report an ENOMEM a write or an fsync hands its caller, the first 16 per
/// boot: the allocator's last refusal and the last waiting pass, so a
/// refusal with clean cache names its layer and what reclaim found
/// (DEV-275(3)). Written only on that failure.
fn report_nomem(op: &str, ino: u64) {
    static REPORTED: AtomicU32 = AtomicU32::new(0);
    if REPORTED.fetch_add(1, Ordering::Relaxed) < 16 {
        log::warn!("[breenfs] {op} ENOMEM ino={ino} {LastRefusal} {LastPass}");
    }
}
fn apply_inode_touches<W: Wait + 'static>(
    files: &mut FilesView<W>, ino: u64, older: Stamps, open: Stamps,
) -> Result<bool, ops::Error> {
    let mut inode = match files.inode(ino) {
        Ok(inode) => inode,
        // A final touch can race the reclaim of a closed orphan.
        Err(ops::Error::ENOENT) => return Ok(false),
        Err(error) => return Err(error),
    };
    // Replay the same touch operations over the installed inode. Inherited
    // stamps already applied there are normally no-ops.
    let mut changed = touched_inode(&mut inode, older);
    changed |= touched_inode(&mut inode, open);
    // Planned before its first change: a refused allocation is ENOMEM with
    // the stamps still pending, not a latched mount (DEV-275(2)).
    if changed { store_inode(files, ino, inode)?; }
    Ok(changed)
}
/// Store `inode` as an operation of its own: planned, with what the plan
/// needs reserved, before the edit's first change (`Files::prepare`), so a
/// memory refusal leaves the transaction unchanged and healthy
/// (DEV-275(2)). `Files::put_inode` alone is the step inside a larger
/// operation, and a refusal inside its tree edit poisons the transaction.
fn store_inode<W: Wait + 'static>(files: &mut FilesView<W>, ino: u64, inode: Inode) -> Result<(), ops::Error> {
    files.staged_whole(|files| files.put_inode(ino, inode))
}
/// The touch stamp of a time: nanoseconds since 1970, plus 1.
fn time_stamp(at: Time) -> u64 {
    (at.seconds.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(u64::from(at.nanos)).saturating_add(1)
}
/// The time of a touch stamp.
fn stamp_time(stamp: u64) -> Time {
    let at = stamp - 1;
    Time { seconds: (at / 1_000_000_000) as i64, nanos: (at % 1_000_000_000) as u32 }
}
/// Apply touch stamps (`stamp_time`; 0 means no stamp). True if changed.
fn touched_inode(inode: &mut Inode, Stamps { access, modify }: Stamps) -> bool {
    let before = *inode;
    if modify != 0 {
        inode.mtime = stamp_time(modify);
        inode.ctime = inode.mtime;
    }
    if access != 0 {
        let at = stamp_time(access);
        if inode.flags & crate::fs::attrs::inode_flags::NOATIME == 0 && needs_atime_update(inode, at) {
            inode.atime = at;
        }
    }
    *inode != before
}
impl<W: Wait + 'static> Clone for BreenFs<W> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<W: Wait + 'static> BreenFs<W> {
    /// A read of `node`. relatime (mount(2)) keeps an access time that is after
    /// the file's last change and less than a day old. The node knows its times,
    /// so nearly every read ends here, without the mount. The rare other one is
    /// an ordinary edit, and done when the read returns: nothing of it waits for
    /// a stat, the close, or a publication.
    fn touch_read(&self, node: &VNode) {
        let (sec, nsec) = crate::time::get_real_time_ns();
        let at = Timestamp { sec, nsec: nsec as u32 };
        let times = *node.times.lock();
        if !self.inner.writable || (at.sec, at.nsec) <= (times.atime.sec, times.atime.nsec) || !times.read_refreshes(at) {
            return;
        }
        // As in `touch`: a freeze suspends the access times. A refusal leaves
        // the time as it is, for the next read.
        if let Some(_frozen) = self.inner.freeze.try_enter() {
            let _ = self.record_read(node.ino, time(at));
        }
    }

    fn record_read(&self, ino: u64, at: Time) -> Result<(), Errno> {
        // The device is read here, before the edit holds the mount.
        self.passes(&mut ReadInode(ino))?;
        let _mutation = i7::exception("mutation");
        let mut state = self.foreground_lock_raw()?;
        #[cfg(not(test))]
        let _custody = crate::task::thread::KillCustody::try_enter().ok_or(Errno(EINTR))?;
        state.writable()?;
        // As in a publication: an access time takes no space of a volume that
        // needs it to release user data.
        if state.below_hold() {
            return Ok(());
        }
        if state.inode(ino)?.flags & crate::fs::attrs::inode_flags::NOATIME != 0 {
            return Ok(());
        }
        let access = Stamps { access: time_stamp(at), modify: 0 };
        match state.files.record_touches(ino, Stamps::default(), access) {
            Ok(false) => Ok(()),
            // Nothing is changed yet, and the read can do without the time.
            Err(error) if !state.files.poisoned() => Err(errno(error)),
            result => state.edited(&[ino], result).map(|_| ()),
        }
    }

    /// `found` in the tree, or what `held` finds of a removed directory that
    /// someone still holds, which the tree no longer has.
    fn or_removed<T>(
        &self,
        found: Result<T, Errno>,
        held: impl FnOnce(&mut MountState<W>) -> Option<Result<T, Errno>>,
    ) -> Result<T, Errno> {
        if !matches!(found, Err(Errno(ENOENT))) { return found; }
        held(&mut *self.inner.state.lock_interruptible()?).unwrap_or(found)
    }

    pub(crate) fn read_attrs(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        self.passes(&mut Plain {
            run: |_: &Self, state: &mut MountState<W>| state.attrs(ino),
            reflects_touches: true,
            front_aware: true,
        })
    }

    fn read_attr_snapshot(&self, ino: u64) -> Result<AttrSnapshot, Errno> {
        self.passes(&mut Plain {
            run: |_: &Self, state: &mut MountState<W>| {
                let touch = state.nodes.get(&ino).and_then(|node| node.touched.as_ref())
                    .map(|clock| TouchVersion::capture(clock.clone()));
                let value = state.attrs(ino)?;
                // A touch since the pass that applied the pending ones is in
                // `touch` and not in `value`: the next stat applies it.
                let applied = state.pass_touches.as_ref().is_none_or(|touches| !touches.contains(&ino));
                // A shrink invalidated this inode when it hid frozen pages.
                // The drain can turn those pages into extents that survive
                // the replayed trim's first batch, changing st_blocks.
                let cacheable = applied && state.publication_trim != Some(ino)
                    && !(state.frozen_pages().is_some_and(|pages| pages.nodes.contains_key(&ino))
                        && state.dirty.get(&ino).is_some_and(|open| open.hide_frozen_from.is_some()));
                Ok(AttrSnapshot { value, touch, cacheable })
            },
            reflects_touches: true,
            front_aware: true,
        })
    }

    /// Recovery is read-only: no abandoned-slot erasure, repair or orphan work.
    pub fn mount(
        device: Arc<dyn BlockDevice>,
        cache: Arc<BufferCache<W>>,
        mount: usize,
        root_id: u64,
    ) -> Result<Arc<Self>, Errno> {
        Self::mount_with(device, Cache::Shared(cache), mount, root_id, None, false, None, false)
    }
    /// Writable recovery repairs the rings before opening the first transaction.
    /// The caller starts the per-mount worker through init_service().
    pub fn mount_writable(
        device: Arc<dyn BlockDevice>,
        cache: Arc<BufferCache<W>>,
        mount: usize,
        root_id: u64,
    ) -> Result<Arc<Self>, Errno> {
        Self::mount_with(device, Cache::Shared(cache), mount, root_id, None, true, None, false)
    }
    /// Writable kernel mounts borrow the system cache, as read mounts do.
    pub fn mount_writable_cached(
        device: Arc<dyn BlockDevice>,
        cache: &'static BufferCache<W>,
        mount: usize,
        root_id: u64,
    ) -> Result<Arc<Self>, Errno> {
        Self::mount_with(device, Cache::Kernel(cache), mount, root_id, None, true, Some("root"), false)
    }
    pub fn mount_boot(
        device: Arc<dyn BlockDevice>,
        cache: &'static BufferCache<W>,
        mount: usize,
        path: &str,
        writable: bool,
    ) -> Result<Arc<Self>, Errno> {
        let name = match path { "/" => "root", "/home" => "home", other => other };
        Self::mount_with(device, Cache::Kernel(cache), mount, 1, None, writable, Some(name), false)
    }
    /// Recover the selected OS and the default tree's data under one writer.
    pub(crate) fn mount_persistent_cached(
        device: Arc<dyn BlockDevice>,
        cache: &'static BufferCache<W>,
        mount: usize,
        name: &[u8],
    ) -> Result<Arc<Self>, Errno> {
        Self::mount_with(device, Cache::Kernel(cache), mount, 1, Some(name), true, Some("root"), true)
    }

    pub(crate) fn default_root_inode(&self) -> u64 {
        debug_assert!(self.inner.default_root.is_some());
        ops::DEFAULT_TREE | 2
    }

    /// Pin the selected root after recovery, using the mounted Files view
    /// and cache even when recovery opened it read-only.
    pub fn generation_view(&self, id: usize, name: &[u8]) -> Result<Arc<dyn FileSystem>, Errno> {
        let device = &self.inner.mounted_root.device;
        let state = self.foreground_lock()?;
        if state.committer.is_some() {
            state.writable()?;
        }
        let root_id = state.roots.iter().find(|(_, (root, _))| root == name)
            .map(|(&id, _)| id).ok_or(Errno(ENOENT))?;
        device.selectable(root_id)?;
        let root = Arc::try_new(GenerationRoot {
            mount: id,
            mounted: MountedRoot::claim(device.clone(), root_id)?,
            closed_inodes: Arc::try_new(OrderedSet::new()).map_err(|_| Errno(ENOMEM))?,
        }).map_err(|_| Errno(ENOMEM))?;
        let view = Arc::try_new(GenerationView { writer: self.clone(), root })
            .map_err(|_| Errno(ENOMEM))?;
        Ok(view)
    }
    /// Explicit mounts use the same root-data parser with either cache owner.
    pub fn mount_named(
        device: Arc<dyn BlockDevice>, cache: Arc<BufferCache<W>>, mount: usize,
        data: Option<&[u8]>, writable: bool,
    ) -> Result<Arc<Self>, Errno> {
        let name = super::mount_args::parse_root(data).map_err(|e| Errno(e as i32))?;
        Self::mount_with(device, Cache::Shared(cache), mount, 1, name, writable, None, false)
    }
    pub fn mount_named_cached(
        device: Arc<dyn BlockDevice>, cache: &'static BufferCache<W>, mount: usize,
        data: Option<&[u8]>, writable: bool,
    ) -> Result<Arc<Self>, Errno> {
        let name = super::mount_args::parse_root(data).map_err(|e| Errno(e as i32))?;
        Self::mount_with(device, Cache::Kernel(cache), mount, 1, name, writable, None, false)
    }
    /// Install a checkpoint when the journal holds entries no checkpoint
    /// contains (DEV-356(4)(i)). Space is counted in checkpoints: FREE, the
    /// PENDING census and the open generation's grants describe the last
    /// one, while an fsync since then is only a journal entry. A remount
    /// replays those entries into a checkpoint before it counts, so the
    /// space report publishes them the same way first. A failed or closed
    /// mount has no entries to publish: its last checkpoint is what it holds.
    /// A frozen mount must not write: its freezer's sync published the
    /// entries written before the freeze, and an fsync waits for the thaw.
    /// A freeze still starting may fail before that sync, so the report
    /// waits for it to hold or fail. Otherwise the report holds the gate
    /// before it looks for entries, so a freeze waits for its checkpoint.
    ///
    /// The room of a file just deleted counts too, from RELEASED blocks on:
    /// its delete is published first, whether its generation is open or the
    /// worker has just taken it, and whether it was closed before or since,
    /// with the steps that a cut in batches still owes, up to PUBLISHED_STEPS
    /// of them. A closed file that no publication could take yet (DEV-266(2))
    /// is asked for once.
    fn publish_entries(&self) -> Result<(), Errno> {
        const RELEASED: u64 = 256;
        const PUBLISHED_STEPS: usize = 64;
        let hold = self.inner.freeze.enter_unless_frozen()?;
        for step in 0..PUBLISHED_STEPS {
            let (entries, released) = {
                let mut state = self.inner.state.lock();
                // A close is known to the open set only once it is taken from
                // its queue. One that no page was left for is the worker's.
                if !state.failed && !state.closed && state.committer.is_some() {
                    state = self.retain_queued(state, CostOp::Foreground, None).0;
                }
                let live = !state.failed && !state.closed;
                (live && state.journal.as_ref().is_some_and(super::journal::JournalState::holds_entries),
                    live && state.committer.is_some()
                        && (state.released.saturating_add(state.releasing) >= RELEASED || state.files.has_service_work()
                            || state.files.reclaims_orphans() || step == 0 && state.files.prices_deferred_orphans()))
            };
            match (&hold, entries, released) {
                (_, false, false) => break,
                (Some(_), ..) => self.sync_generation(None, false)?,
                // Entries a frozen mount still holds stay unpublished until the
                // thaw, and the state row marks them.
                (None, true, _) => return Err(Errno(EBUSY)),
                (None, ..) => break,
            }
        }
        Ok(())
    }
    /// Query for snapshot deletion admission; shutdown alone retains custody.
    pub fn check_root_unmounted(&self, root_id: u64) -> Result<(), Errno> {
        if self.inner.mounted_root.device.roots.lock().contains(&root_id) {
            Err(Errno(EBUSY))
        } else {
            Ok(())
        }
    }
    /// Serve writable root `name` beside the booted tree, under this writer
    /// (docs/metal/paired-generations.md 3.1). Returns its root inode.
    pub fn attach_staging(&self, name: &[u8]) -> Result<u64, Errno> {
        let hold = &self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let device = &self.inner.mounted_root.device;
        let (mut lost, mut pause) = (0, None);
        loop {
            // Share the committed tree, as SNAPSHOT_CREATE does, and end as
            // it does while other programs change the volume.
            if pause.is_some() { self.publish_open_generation()?; } else { self.sync_mount()?; }
            #[cfg(test)] measurement::snapshot_synced();
            let (_exact, mut state) = self.exact_mutation_lock(CostOp::Create, || self.foreground_lock())?;
            state.writable()?;
            if !state.fresh || state.pending.is_some() || state.replaying()
                || state.files.log.is_some()
            {
                drop(state);
                self.hold_writers(&mut lost, &mut pause, hold)?;
                continue;
            }
            if state.staging.is_some() {
                return Err(Errno(EBUSY));
            }
            let (&id, &(_, flags)) = state.roots.iter().find(|(_, (root, _))| root == name)
                .ok_or(Errno(ENOENT))?;
            if id == 1 || id == self.inner.root_id {
                return Err(Errno(EBUSY));
            }
            if flags & SNAPSHOT_READ_ONLY != 0 {
                return Err(Errno(EROFS));
            }
            // Another mount or view holds this root, or a previous
            // attachment's per-inode state was not purged.
            self.check_root_unmounted(id)?;
            device.selectable(id)?;
            if state.staged_state() {
                return Err(Errno(EBUSY));
            }
            let claim = MountedRoot::claim(device.clone(), id)?;
            state.files.files.include_staging_tree(id).map_err(errno)?;
            // Read the draft's root directory now, so an unreadable one is
            // refused here rather than at the first lookup after a mount
            // reports success. Read past `observed`: a draft's damage does
            // not latch the booted writer failed.
            let root = state.files.inode(ops::STAGING_TREE | 2);
            if let Err(error) = root.map_err(errno).and_then(|inode| match inode.mode & 0o170000 {
                0o040000 => Ok(()),
                _ => Err(Errno(ENOTDIR)),
            }) {
                // The attach has made no change yet: drop the draft's indexed
                // orphans and trims with it, so the error is the read's and
                // no staged work outlives the attach (review C3).
                state.files.files.abandon_staging_tree().map_err(errno)?;
                let pins = state.forget_staged()?;
                drop(state);
                drop(pins);
                return Err(error);
            }
            state.staging = Some(Staging { id, _claim: claim });
            return Ok(ops::STAGING_TREE | 2);
        }
    }
    /// Commit and release the staging tree after its last mount was taken,
    /// so no path reaches it (3.1). Refused with EBUSY, leaving the tree
    /// attached and claimed, while a staged node is still in use.
    pub fn detach_staging(&self) -> Result<(), Errno> {
        let _mutation = i7::exception("mutation");
        // A staged orphan is reclaimed by the commit after its last close.
        for _ in 0..3 {
            {
                let mut state = self.foreground_lock()?;
                if state.staging.is_none() {
                    return Err(Errno(EINVAL));
                }
                // Apply the queued closes, so the open-inode snapshot the
                // commit reclaims orphans against is current.
                while {
                    state.retain_open()?;
                    !state.retained_events.is_empty()
                } {}
                if state.staged_in_use() {
                    return Err(Errno(EBUSY));
                }
            }
            self.sync()?;
            let mut state = self.foreground_lock()?;
            if !state.fresh || state.pending.is_some() || state.replaying()
                || state.files.log.is_some()
            {
                continue;
            }
            if state.staged_in_use() {
                return Err(Errno(EBUSY));
            }
            let staged_dirty = state.dirty.range(ops::STAGING_TREE..ops::DEFAULT_TREE).next().is_some()
                || state.nodes.range(ops::STAGING_TREE..ops::DEFAULT_TREE)
                    .any(|(_, entry)| entry.mapped.as_ref().is_some_and(|node| node.map.has_dirty()));
            if staged_dirty {
                continue;
            }
            match state.files.files.exclude_staging_tree() {
                Ok(_) => (),
                Err(ops::Error::EBUSY) => continue,
                Err(error) => return Err(errno(error)),
            }
            let pins = match state.forget_staged() {
                Ok(pins) => pins,
                Err(error) => {
                    // Keep serving the tree rather than leave stale state.
                    let id = state.staging.as_ref().map_or(0, |staging| staging.id);
                    state.files.files.include_staging_tree(id).map_err(errno)?;
                    return Err(error);
                }
            };
            state.staging = None;
            drop(state);
            drop(pins);
            return Ok(());
        }
        Err(Errno(EBUSY))
    }
    /// The epoch with the booted tree's writable shared mappings and files
    /// with unwritten mapped stores (3.3, DEV-44).
    fn root_epoch(&self, state: &MountState<W>) -> RootEpoch {
        let changes = self.inner.root_unlocked_changes.load(Ordering::SeqCst);
        let mut epoch = RootEpoch { epoch: state.root_epoch + changes, writable_mappings: 0, dirty_files: 0 };
        for (&ino, entry) in &state.nodes {
            if state.files.tag(ino) != 0 {
                continue;
            }
            if let Some(node) = entry.vnode(state.overlay.as_deref()).or_else(|| entry.mapped.clone()) {
                // A loop device's writes would fail while the freeze holds, and
                // a mount on the device with them.
                epoch.writable_mappings += (node.map.writable_shared() + node.map.disks()) as u64;
                epoch.dirty_files += u64::from(node.map.has_dirty());
            }
        }
        epoch
    }
    /// Freeze the booted tree and return the epoch at that instant (E2).
    /// DEV-44(2a): refused with EBUSY, and the counts filled in, while a
    /// booted-tree file has a writable shared mapping or mapped stores not
    /// yet written back. Those stores change the file without admission, so
    /// they would be in neither E2 nor a refusal.
    /// Also returns the flag's previous value, for `restore_root_frozen`.
    fn root_freeze(&self) -> Result<(RootEpoch, bool), (Errno, RootEpoch)> {
        let busy = |epoch: RootEpoch| epoch.writable_mappings != 0 || epoch.dirty_files != 0;
        {
            let state = self.foreground_lock().map_err(|error| (error, RootEpoch::default()))?;
            let epoch = self.root_epoch(&state);
            if epoch.writable_mappings != 0 {
                return Err((Errno(EBUSY), epoch));
            }
        }
        // Write back, and so count, the stores of the booted tree's mappings
        // already gone. Other trees' mappings are not frozen and their
        // writeback errors (a full /var) do not refuse this freeze.
        self.sync_mappings_of(None, |ino| ino & ops::TREE_TAGS == 0)
            .map_err(|error| (error, RootEpoch::default()))?;
        let state = self.foreground_lock().map_err(|error| (error, RootEpoch::default()))?;
        if let Err(error) = state.writable() {
            return Err((error, self.root_epoch(&state)));
        }
        // Raise the flag before counting: a binding counted after this read
        // sees the flag and is refused (MapInner::gain_writable_shared), and
        // so does a FIFO stamp (touch(), whose count and flag read pair with
        // this store and root_epoch's load; the four accesses are SeqCst).
        // The existing MountLock -> overlay order also makes the flag
        // transition indivisible with a deferred edit's final admission.
        let was = {
            let _live = self.inner.overlay.get().map(|readers| readers.live.lock());
            self.inner.root_frozen.swap(true, Ordering::SeqCst)
        };
        let epoch = self.root_epoch(&state);
        if busy(epoch) {
            self.inner.root_frozen.store(was, Ordering::Release);
            return Err((Errno(EBUSY), epoch));
        }
        Ok((epoch, was))
    }
    /// sync(2)'s work, without the freeze gate: for the freezer, whose freeze
    /// is starting, and for a caller that already holds the gate.
    fn sync_mount(&self) -> Result<(), Errno> {
        let target = self.inner.overlay.get()
            .and_then(|readers| readers.live.lock().required_generation(None));
        self.sync_mappings(None)?;
        self.sync_generation(None, false)?;
        if let Some(target) = target {
            self.wait_for_deferred_generation(target, CostOp::Fsync)?;
        }
        Ok(())
    }
    /// FIFREEZE's refusal: a store through a writable shared mapping enters
    /// no admission, so a freeze could not halt it (fsfreeze(8) halts
    /// writers). EBUSY while a file of the mount has one. The gate already
    /// reads as not thawed: a binding counted after this read sees that and
    /// is refused (`refuses_shared_write`, `MapInner::gain_writable_shared`).
    fn freeze_mappings(&self) -> Result<(), Errno> {
        self.refuse_nodes(|node| node.map.writable_shared() != 0)
    }
    /// EBUSY if `busy` holds for a file in use.
    fn refuse_nodes(&self, busy: impl Fn(&VNode) -> bool) -> Result<(), Errno> {
        let state = self.foreground_lock()?;
        let found = state.nodes.values().any(|entry| {
            entry.vnode(state.overlay.as_deref()).or_else(|| entry.mapped.clone())
                .is_some_and(|node| busy(&node))
        });
        if found { Err(Errno(EBUSY)) } else { Ok(()) }
    }
    /// An orderly shutdown of the machine ends a freeze first: the mount's
    /// final commit has to write.
    fn thaw_for_stop(&self) {
        if self.inner.freeze.thaw().is_ok() {
            self.inner.signal.worker.wake();
        }
    }
    /// Undo a freeze whose caller could not be given E2. Taken under the
    /// exclusion admission reads the flag under, when it can be.
    fn restore_root_frozen(&self, was: bool) {
        let _state = self.foreground_lock();
        self.inner.root_frozen.store(was, Ordering::Release);
    }
    /// Thaw, reporting the epoch first: a caller that cannot receive it
    /// (EFAULT) leaves the root frozen. A frozen epoch does not move, so the
    /// value reported is the one at the thaw.
    fn root_thaw(&self, report: &dyn Fn(&RootEpoch) -> Result<(), Errno>) -> Result<(), Errno> {
        let epoch = {
            let state = self.foreground_lock()?;
            self.root_epoch(&state)
        };
        report(&epoch)?;
        let _state = self.foreground_lock()?;
        self.inner.root_frozen.store(false, Ordering::Release);
        Ok(())
    }
    fn mount_with(
        device: Arc<dyn BlockDevice>,
        cache: Cache<W>,
        mount: usize,
        root_id: u64,
        root_name: Option<&[u8]>,
        writable: bool,
        boot_name: Option<&str>,
        with_default: bool,
    ) -> Result<Arc<Self>, Errno> {
        let boot = boot_name.is_some();
        if writable && device.is_read_only() {
            return Err(Errno(EROFS));
        }
        // Each write below runs to its end, also for a killed caller.
        let device = crate::block::held::hold(device).map_err(|_| Errno(ENOMEM))?;
        let report = |details: core::fmt::Arguments<'_>| Self::mount_receipt(device.as_ref(), boot, details);
        // A failed constructor drops this guard, including failures after
        // recovery. Successful mounts retain it through shutdown/restart until
        // unmount releases the last mount reference (including a pinned VNode).
        let owner = if writable {
            Some(WritableOwner::claim(device.as_ref())?)
        } else {
            None
        };
        // Before recovery, which writes: a device node open for writing is a
        // second writer too.
        let claim = Claim::mount(device.extent()).map_err(|refused| Errno(match refused {
            Refused::Busy => EBUSY,
            Refused::NoMemory => ENOMEM,
        }))?;
        let mounts = DeviceMounts::get(device.identity())?;
        // BreenFS v2 (design 3.1, DEV-356(4)(ii)): a read-only mount reads
        // checkpoints, and a live writer's fsyncs are journal entries. The
        // reader is counted before it reads a superblock, so each fsync the
        // writer starts from here on publishes a checkpoint instead.
        let beside = (!writable).then(|| BesideReader::claim(&mounts));
        let mut asked = false;
        // Held through root selection and its claim: a delete cannot publish
        // the removal of the root this constructor selects meanwhile, and a
        // delete already under way has marked it (design 7.3a).
        let mut publication = mounts.publication.recover();
        // Orphan reclamation commits while other mounts of the device may
        // be reading: within their pins, publishing each generation.
        let publish = |sb: &Superblock| *mounts.published.lock() = Some(sb.clone());
        let recovered = loop {
            let readers = recover::Readers { reuse_bound: &mounts.oldest_pin, published: &publish };
            let recovered = recover::recover_detailed(device.as_ref(), writable, Some(readers)).map_err(|failure| {
                report(format_args!("breenfs {}", failure));
                recovery_errno(failure.error)
            })?;
            // The writer's entries since its checkpoint are in no superblock:
            // it publishes them first, without this constructor's hold on
            // the device's publication, and the superblock is read again.
            if beside.is_some() && !asked && recovered.superblock.incompat & format::INCOMPAT_JOURNAL != 0 {
                let publisher = mounts.publisher.lock().as_ref().and_then(Weak::upgrade);
                if let Some(publisher) = publisher {
                    drop(publication);
                    publisher.publish()?;
                    asked = true;
                    publication = mounts.publication.recover();
                    continue;
                }
            }
            break recovered;
        };
        let mut recovery = recovered.recovery;
        let no_space = recovered.unwritable == Some(recover::Unwritable::Space);
        let finish = |fs: Arc<Self>, recovery: recover::Recovery| {
            let name: &dyn core::fmt::Display = match &boot_name {
                Some(name) => name,
                None => &mount,
            };
            storage_record(format_args!("[breenfs] mount={} selected={} repair={} replay={} records={}",
                name, recovery.selected, u8::from(recovery.repair), u8::from(recovery.replay), recovery.records));
            if recovery.deleted {
                storage_record(format_args!("[breenfs] freed deleted files that were still open at the last shutdown, on {name}"));
            }
            if no_space {
                storage_record(format_args!("[breenfs] {name} is read-only: it has too little free space for a change \
                    that survives a power cut. Its files can be read. Copy them to another volume, and make this one again."));
            }
            Ok(fs)
        };
        let durable = recovered.superblock;
        let writable = writable && recovered.unwritable.is_none();
        let owner = owner.filter(|_| writable);
        // Recovery can publish orphan reclamation even if root selection fails.
        *mounts.published.lock() = Some(durable.clone());
        // A live writer that could not be asked to publish (its mount is
        // being dropped) may hold entries no superblock names: refused, so
        // no reader misses them (DEV-298(3f)).
        if !writable && !asked && durable.incompat & format::INCOMPAT_JOURNAL != 0
            && mounts.writer.lock().as_ref().is_some_and(|writer| writer.strong_count() != 0)
        {
            return Err(Errno(EBUSY));
        }
        if !writable {
            if let Some((overlay, replayed, records)) = Self::replay_read_only(&device, &mounts, &durable)? {
                drop(publication);
                let overlay_mounts = DeviceMounts::get(overlay.identity())?;
                let overlay_publication = overlay_mounts.publication.recover();
                *overlay_mounts.published.lock() = Some(replayed.clone());
                // The replayed view follows no writer: it is not counted.
                drop(beside);
                recovery.replay = true;
                recovery.records = records;
                let fs = Self::mount_recovered(overlay, cache, mount, root_id, root_name, writable, boot, with_default,
                    owner, claim, None, &overlay_mounts, overlay_publication, replayed)?;
                return finish(fs, recovery);
            }
        }
        let fs = Self::mount_recovered(
            device, cache, mount, root_id, root_name, writable, boot, with_default, owner, claim, beside, &mounts, publication,
            durable,
        )?;
        finish(fs, recovery)
    }
    /// A read-only mount's journal replay (design 3.1, review Minor 7 on
    /// #3594): the entries that apply on top of `durable` are replayed and
    /// committed into a `MemoryOverlay`, which the mount then reads. The
    /// device is not written. `durable` stays pinned on the device for the
    /// overlay's life, since the overlay reads its blocks through. There is no
    /// overlay without a journal, with no entry to apply, or while a writer is live
    /// (its own recovery replayed; readers follow its checkpoints).
    fn replay_read_only(
        device: &Arc<dyn BlockDevice>,
        mounts: &Arc<DeviceMounts>,
        durable: &Superblock,
    ) -> Result<Option<(Arc<dyn BlockDevice>, Superblock, u64)>, Errno> {
        if durable.incompat & format::INCOMPAT_JOURNAL == 0
            || mounts.writer.lock().as_ref().is_some_and(|writer| writer.strong_count() != 0)
        {
            return Ok(None);
        }
        let overlay = Arc::try_new(super::journal_apply::MemoryOverlay::new(device.clone()))
            .map_err(|_| Errno(ENOMEM))?;
        let (replayed, done) = super::journal_apply::replay(overlay.as_ref(), durable.clone()).map_err(commit_errno)?;
        if done.entries == 0 {
            return Ok(None);
        }
        let pin = mounts.pin(durable.generation)?;
        overlay.hold(Box::try_new(pin).map_err(|_| Errno(ENOMEM))?);
        Ok(Some((overlay, replayed, done.records)))
    }
    fn mount_receipt(device: &dyn BlockDevice, boot: bool, details: core::fmt::Arguments<'_>) {
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if boot {
            crate::fs::vfs::root_mount_receipt(Some(device), details);
        }
        #[cfg(not(any(target_os = "none", target_os = "breenix")))]
        let _ = (device, boot, details);
    }
    /// The mount after recovery. Kept out of line: the boot root mount runs
    /// on the 64 KiB boot stack, and this frame (the mount state built in
    /// place) must not sit under recovery and its cleanup service.
    #[inline(never)]
    fn mount_recovered(
        device: Arc<dyn BlockDevice>,
        cache: Cache<W>,
        mount: usize,
        root_id: u64,
        root_name: Option<&[u8]>,
        writable: bool,
        boot: bool,
        with_default: bool,
        owner: Option<WritableOwner>,
        claim: Claim,
        beside: Option<BesideReader>,
        mounts: &Arc<DeviceMounts>,
        publication: MountGuard<'_, ()>,
        durable: Superblock,
    ) -> Result<Arc<Self>, Errno> {
        let report = |details: core::fmt::Arguments<'_>| Self::mount_receipt(device.as_ref(), boot, details);
        let ram = metadata_ram_bytes();
        // D8 activation follows overlay readers and the remaining producers.
        // It also needs rule 6 of docs/devices/loop-devices.md kept: a write holds
        // the mount's one exact-edit gate as it waits at the dirty limit, and a
        // loop device's worker needs that gate.
        const DEFERRED_ADMISSION: bool = false;
        // The queue and exact producers share the live reservation ledger
        // (DEV-217(2)'s competing-allocation and durable-reopen check).
        const SHARED_SPACE_FUNDING: bool = true;
        // D10 owns the recovery space contract required for activation (DEV-223).
        // D10-1R wires it only while a volume holds one ROOT (DEV-240(2)), so
        // this stays false until activation also gates deferral per volume.
        const RECOVERY_SPACE_CONTRACT: bool = false;
        const _: () = assert!(
            !DEFERRED_ADMISSION || (SHARED_SPACE_FUNDING && RECOVERY_SPACE_CONTRACT)
        );
        let deferred = if writable && DEFERRED_ADMISSION { Deferred::new(ram).ok() } else { None };
        let decoded = Arc::try_new(DecodedNodes::new(ram)).map_err(|_| Errno(ENOMEM))?;
        let store = cache.store(device.clone(), &durable, &decoded);
        let block = durable.space_root.addr;
        let roots = recover::space_items(&store, &durable).map_err(|error| {
            report(format_args!("stage=breenfs-node-cache space_root={} expected=readable-roots found={:?}", block, error));
            recovery_errno(error)
        })?;
        let durable_pending = PendingSummary::from_items(&roots).ok();
        let mut selected = None;
        for (key, bytes) in roots.iter().filter(|(key, _)| key.item_type == format::ROOT) {
            let root = Root::decode(bytes).map_err(|error| {
                report(format_args!("stage=breenfs-root-decode space_root={} expected=ROOT-item found={:?}", block, error));
                root_decode_errno(error)
            })?;
            if root_name.map_or(key.offset == root_id, |name| root.name == name) {
                selected = Some((key.offset, root.flags & 1 != 0));
                break;
            }
        }
        let (root_id, frozen) = selected.ok_or_else(|| {
            report(format_args!("stage=breenfs-root-select space_root={} expected=root-{} found=absent", block, root_id));
            Errno(ENOENT)
        })?;
        let mut files = Files::new(store, &durable, root_id, writable).map_err(|error| {
            let block = match error {
                ops::Error::Metadata(failure) => failure.addr,
                _ => block,
            };
            report(format_args!("stage=breenfs-files-view block={} expected=valid-files-view found={:?}", block, error));
            errno(error)
        })?;
        files.set_reuse_bound(mounts.oldest_pin.clone());
        // Recovery has finished: the exposed writer's publications place a
        // commit's nodes together (DEV-264(3), DEV-271).
        files.place_nodes_together();
        let mounted_root = MountedRoot::claim(mounts.clone(), root_id)?;
        mounts.selectable(root_id)?;
        let default_root = if with_default {
            files.include_default_tree().map_err(errno)?;
            Some(MountedRoot::claim(mounts.clone(), 1)?)
        } else {
            None
        };
        drop(publication);
        // Recovery leaves pending trims, and on a one-ROOT volume the orphans
        // it found (DEV-251(1)), to this writer's publications, which park
        // and retry a refused batch (review M6): ask for the first.
        let trims_pending = writable && files.has_service_work();
        let dead_remaining = roots.iter().filter(|(key, _)| key.item_type == format::DEAD).count() as u64;
        let mut catalogue = OrderedMap::new();
        for (key, bytes) in roots.into_iter().filter(|(key, _)| key.item_type == format::ROOT) {
            let root = Root::decode(&bytes).map_err(|error| {
                report(format_args!("stage=breenfs-root-index space_root={} expected=ROOT-item found={:?}", block, error));
                root_decode_errno(error)
            })?;
            catalogue.put(key.offset, (root.name, root.flags)).map_err(|_| Errno(ENOMEM))?;
        }
        let roots = catalogue;
        let mut committer = writable.then(|| Committer::new(durable.clone()));
        // BreenFS v2 (design 3.2): recovery replayed and checkpointed any
        // entries, so the journal starts empty on top of `durable`. A
        // staging or default tree keeps the checkpoint path (design 11).
        let journal = committer.as_mut().and_then(|committer| {
            let fields = committer.durable_journal()?;
            (super::journal_apply::feature() && !with_default && root_name.is_none()).then(|| {
                committer.set_journal(fields);
                (super::journal::JournalState::new(fields.start, fields.blocks, fields.seq, fields.head), fields.record)
            })
        });
        let (journal, first_record) = journal.map_or((None, None), |(journal, record)| (Some(journal), Some(record)));
        let data = Box::try_new(DataBlocks {
            device: device.clone(),
            blocks: durable.total_blocks,
        })
        .map_err(|_| Errno(ENOMEM))?;
        let signal = Arc::try_new(CommitSignal::new()).map_err(|_| Errno(ENOMEM))?;
        let scrub_signal = Arc::try_new(CommitSignal::new()).map_err(|_| Errno(ENOMEM))?;
        let dirty_charge = DirtyMount::new(DirtyPool::for_mount()?, signal.clone())?;
        let events = Arc::try_new(NodeEvents::default()).map_err(|_| Errno(ENOMEM))?;
        let path_cache = Arc::try_new(PathCache::new(mount)).map_err(|_| Errno(ENOMEM))?;
        let ledger = Arc::try_new(Mutex::new(Ledger::new(durable.global_reserve)))
            .map_err(|_| Errno(ENOMEM))?;
        let generation = AtomicU64::new(durable.generation + 1);
        let durable_units = files.free_capacity().1;
        let mounted_generation = durable.generation;
        // The front end needs the journal: its changes reach the device only
        // as journal records until a checkpoint applies them (design 7).
        let front_namespace = (first_record.is_some() && deferred.is_none() && super::front::enabled())
            .then(|| super::front::Namespace::new(durable.generation + 1));
        // Allocate first so the compiler can build the enlarged publication
        // state in its final storage instead of passing a Mount by value to
        // Arc::try_new on the early boot stack.
        let mut inner = Arc::<Mount<W>>::try_new_uninit().map_err(|_| Errno(ENOMEM))?;
        let failure = Arc::try_new(spin::Once::new()).map_err(|_| Errno(ENOMEM))?;
        Arc::get_mut(&mut inner).expect("new mount storage is unique").write(Mount {
            events: events.clone(),
            path_cache: path_cache.clone(),
            costs: Costs::new(),
            #[cfg(test)]
            write_pool: Mutex::new(dirty_charge.pool().clone()),
            state: MountLock::new(MountState {
                deferred,
                files: OpenFiles {
                    files, log: None, replay_bounds: None,
                    front: front_namespace,
                    front_deferred: Vec::new(),
                    front_cancelled: 0,
                    front_in_flight: false,
                    front_frozen: None,
                    front_frozen_applied: 0,
                    front_keys: 0,
                    front_space: 0,
                    front_objects: OrderedSet::default(),
                    front_nodes: OrderedSet::default(),
                    front_inodes: 0..0,
                    front_frozen_keys: 0,
                    front_installed: None,
                    journal: first_record.map(JournalRecords::starting),
                },
                path_cache,
                replay_seed: None,
                next_files: None,
                publication_trim: None,
                replay_cursor: ReplayCursor::default(),
                replay_away: false,
                replay_segments: [const { ReplayLog::new() }; REPLAY_ROUNDS],
                parked: None,
                write_join: Vec::new(),
                memory_wait: None,
                memory_waits: 0,
                installed: None,
                stale_views: None,
                refresh: OrderedSet::new(),
                committer,
                journal,
                reservations: SharedLedger(ledger),
                grants: Grants::default(),
                metadata_reserved: 0,
                fork_reserved: 0,
                replay_held: 0,
                landed_short: 0,
                released: 0,
                releasing: 0,
                first_write_space: 0,
                replay_space: 0,
                drain_growth: 0,
                staging: None,
                pass_touches: None,
                peeks_touches: false,
                observing: None,
                metadata_edits: 0,
                marked: Vec::new(),
                root_epoch: 0,
                durable,
                durable_units,
                durable_pending,
                failed: false,
                failure: failure.clone(),
                damaged: None,
                metadata_error: None,
                read_refusal_reported: false,
                scrub: None,
                scrub_progress: None,
                scrub_state: SCRUB_IDLE,
                mount,
                closed: false,
                stops: 0,
                nodes: OrderedMap::new(),
                overlay: None,
                caches: CacheIndex::default(),
                cache_sweep: 0,
                events,
                retained_events: Events::default(),
                retained_batches: 0,
                retaining_for_sync: 0,
                reservation_pressure: false,
                orphan_floor: 0,
                orphans_asked: false,
                touches: OrderedMap::new(),
                dirty: OrderedMap::new(),
                dirty_nodes: OrderedSet::new(),
                dirty_bytes: 0,
                fresh: true,
                last_changed: mounted_generation,
                roots,
                dead_remaining,
                skip_reap: false,
                reap_shutdown: false,
                policy: CommitPolicy::new(monotonic_ns()),
                mapping_retry_ns: 0,
                pending: None,
                signal: signal.clone(),
                dirty_charge,
                dirty_in_flight: 0,
                inodes: InodeCache::new(ram),
            }),
            failure,
            device,
            owner,
            data,
            cache,
            decoded,
            id: mount,
            root_id,
            mounted_root,
            default_root,
            _beside: beside,
            frozen,
            root_frozen: AtomicBool::new(false),
            freeze: crate::fs::vfs::freeze::FreezeGate::new(),
            sync: core::sync::atomic::AtomicU32::new(0),
            root_unlocked_changes: AtomicU64::new(0),
            stopping: Stopping::default(),
            writable,
            signal,
            scrub_signal,
            generation,
            materialize: AtomicBool::new(false),
            deferred_admission: AtomicBool::new(writable && DEFERRED_ADMISSION),
            overlay: spin::Once::new(),
            worker: core::sync::atomic::AtomicUsize::new(0),
            worker_deferred: AtomicBool::new(false),
            #[cfg(test)]
            host_worker: AtomicBool::new(false),
            #[cfg(test)]
            host_sync_waits: AtomicBool::new(false),
            #[cfg(test)]
            replay_mode: core::sync::atomic::AtomicU8::new(0),
            mapping_passes: AtomicU64::new(0),
            mapping_pages_evicted: AtomicU64::new(0),
            mapping_requests_dropped: AtomicU64::new(0),
            journal_flushes: AtomicU64::new(0),
            bounce: BouncePool::new(),
            #[cfg(any(feature = "breenfs_commit_window", feature = "breenfs_corrupt_inject"))]
            commit_faults: super::commit::faults::Faults::for_mount(boot && writable),
            _claim: claim,
        });
        // SAFETY: the unique allocation was initialized above.
        let inner = unsafe { inner.assume_init() };
        if writable && DEFERRED_ADMISSION {
            let mut state = inner.state.lock();
            if state.deferred.is_some() {
                let readers = Self::new_overlay(&inner, &mut state)?;
                inner.overlay.call_once(|| readers);
            }
        }
        if writable {
            // Readers' publication holds on the device wake this worker.
            *mounts.writer.lock() = Some(Arc::downgrade(&inner.signal));
            let writer: Weak<Mount<W>> = Arc::downgrade(&inner);
            let publisher: Weak<dyn Publisher> = writer;
            *mounts.publisher.lock() = Some(publisher);
        }
        if trims_pending {
            cause_count(cause::RQ_TRIM, 1);
            inner.signal.requested.store(true, Ordering::Release);
        }
        Arc::try_new(Self { inner }).map_err(|_| Errno(ENOMEM))
    }
    #[cfg(not(test))]
    fn mapping_descriptor_counts<const N: usize>(&self, inodes: &[Option<u64>; N]) -> Option<[(usize, usize); N]> {
        use crate::ipc::fd::{FdKind, FdTable};

        // Scan each shared table once. Report unavailable if the snapshot is
        // contended or exceeds its bounds, so partial counts cannot imply a close.
        const MAX_ROWS: usize = 128;
        const MAX_DESCRIPTIONS: usize = 256;
        let mut descriptions = Vec::new();
        descriptions.try_reserve_exact(MAX_DESCRIPTIONS).ok()?;
        let mut tables: [Option<&FdTable>; MAX_ROWS] = [None; MAX_ROWS];
        let mut table_count = 0;
        let mut counts = [(0, 0); N];
        let manager = crate::process::try_manager()?;
        for (index, (_, process)) in manager.as_ref()?.iter_processes().enumerate() {
            if index == MAX_ROWS { return None; }
            let table = &process.fd_table;
            if tables[..table_count].iter().flatten().any(|known| known.is_same_table(table)) {
                continue;
            }
            tables[table_count] = Some(table);
            table_count += 1;
            for kind in table.kinds() {
                let FdKind::RegularFile(file) = kind else { continue };
                if file.mount_id != self.inner.id { continue; }
                let Some(slot) = inodes.iter().position(|ino| *ino == Some(file.inode_num)) else { continue };
                counts[slot].0 += 1;
                let identity = Arc::as_ptr(file);
                if !descriptions.contains(&identity) {
                    if descriptions.len() == MAX_DESCRIPTIONS { return None; }
                    descriptions.push(identity);
                    counts[slot].1 += 1;
                }
            }
        }
        Some(counts)
    }
    fn mutation_lock(&self, op: CostOp) -> MountGuard<'_, MountState<W>> {
        let _wait = self.inner.costs.span(op, CostPhase::Wait);
        if matches!(op, CostOp::Commit) {
            return self.inner.state.lock();
        }
        let _wait = self.inner.costs.span(CostOp::Foreground, CostPhase::MountExclusion);
        self.materialized(self.inner.state.lock())
    }
    /// Settle the front end (design 7) before a tree edit or read that needs
    /// the tree to hold the deferred changes: apply a frozen generation's changes to
    /// the scratch fork, then the open generation's own (`front_materialize`).
    /// Between N's install and the worker's swap (design 6.1, land once),
    /// N's next view holds N's list already: wait for the swap's wake, as a
    /// `ReleaseViewBusy` caller does, rather than apply the list to the fork
    /// the swap discards.
    fn front_settled<'a>(&'a self, mut state: MountGuard<'a, MountState<W>>) -> Result<MountGuard<'a, MountState<W>>, Errno> {
        loop {
            if !state.files.front_pending() || state.failed || self.is_worker() {
                return Ok(state);
            }
            if !state.landing_away() {
                break;
            }
            let observed = self.inner.signal.epoch();
            drop(state);
            super::front::counters::add(&super::front::counters::LANDING_WAITS, 1);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let mut lap = crate::profile::Lap::start();
            // The swap wakes the waiters; a refusal that parks the replay
            // wakes them too (`replay_off_lock`), and the next pass here
            // applies the list instead.
            self.mutation_wait(CostOp::Foreground, observed, None)?;
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_FM + crate::profile::FM_WAIT);
            state = self.foreground_lock_raw()?;
        }
        let result = state.front_materialize();
        state.edited(&[], result)?;
        Ok(state)
    }
    /// The deferred list is at FRONT_MAX: wait for the next publication
    /// event, by which a freeze has moved the list or the worker is closer
    /// to one, without settling the front end.
    fn front_await_freeze(&self, state: MountGuard<'_, MountState<W>>, cost: CostOp) -> Result<(), Errno> {
        super::front::counters::add(&super::front::counters::WAITS, 1);
        let observed = self.inner.signal.epoch();
        drop(state);
        #[cfg(feature = "profile")]
        let _site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::FrontFull);
        self.await_publication(cost, observed)
    }
    /// Run a read-only operation in no-wait passes (design 7.2). Each pass
    /// runs under the state lock with the mount's stores in no-wait mode. A
    /// pass that needed the device pins the durable generation, releases the
    /// lock, reads what it recorded and passes again from the current root;
    /// after PASS_HOLD passes it holds publication off. Pending touch stamps
    /// are applied after a complete pass, as an edit of their own. While a
    /// snapshot request holds the writers back they stay pending, and the
    /// pass only reads them.
    fn passes<O: PassOp<W>>(&self, op: &mut O) -> Result<O::Output, Errno> {
        let mut held = Held::default();
        let mut passes = 0;
        let mut touched = false;
        let mut hold = None;
        loop {
            let mut state = if op.front_aware() { self.foreground_lock_raw()? } else { self.foreground_lock()? };
            let device = &self.inner.mounted_root.device;
            if passes >= PASS_HOLD && hold.is_none() {
                hold = Some(device.hold_publication());
            }
            state.pass_touches = Some(Vec::new());
            state.peeks_touches = self.inner.freeze.is_paused();
            self.inner.decoded.begin_pass(core::mem::take(&mut held));
            // A read-only mount answers from the writer's newest publication,
            // the only generation its pass can pin in time (review M2).
            let opened = if self.inner.writable { Ok(()) } else { self.observe_publication(&mut state) };
            // The operation's data runs are this pass's only if it ran. A pass
            // that stopped opening a newer view leaves the previous pass's
            // runs recorded; that view may not name them, so they are not read.
            let ran = opened.is_ok();
            let result = opened.and_then(|()| op.pass(self, &mut state));
            let wants_data = ran && op.wants_data();
            let (wanted, kept) = self.inner.decoded.end_pass();
            held = kept;
            let touches = state.pass_touches.take().unwrap_or_default();
            if wanted.is_empty() && !wants_data {
                if result.is_err() || touched || touches.is_empty() {
                    return result;
                }
                touched = true;
                {
                    let _edit = i7::exception("apply_touches");
                    for ino in touches {
                        state.apply_touches(ino)?;
                    }
                }
                if !op.reflects_touches() {
                    return result;
                }
                continue;
            }
            // A writable mount's durable generation is the newest published,
            // and its state lock excludes the install that moves it.
            let pin = if self.inner.writable {
                device.pin(state.durable.generation)?
            } else {
                let generation = state.observing.as_ref().map_or(state.durable.generation, |sb| sb.generation);
                match device.pin_published(generation)? {
                    Some(pin) => pin,
                    None => {
                        // A newer generation was published: pass from it.
                        drop(state);
                        passes += 1;
                        continue;
                    }
                }
            };
            // A read-only mount's misses while it opens a newer view are that
            // view's reads: fetch them through a store of that view, whose
            // cache keyspace is its own. The installed view's cache can hold
            // an address the newer trees reuse (review M3 on #3310).
            let observed = state.observing.take()
                .map(|sb| self.inner.cache.store(self.inner.device.clone(), &sb, &self.inner.decoded));
            let fetcher = (!wanted.is_empty()).then(|| {
                observed.as_ref().unwrap_or_else(|| state.files.files.store()).fetcher(wanted.ceiling())
            });
            drop(state);
            if let Some(fetcher) = fetcher {
                self.fetch_nodes(&fetcher, &wanted, &mut held, op.optional())?;
            }
            if wants_data {
                op.fetch_data(self)?;
            }
            drop(observed);
            drop(pin);
            passes += 1;
        }
    }
    /// readdir in batches (design 7.2 step 5). `walk` visits entries from a
    /// cookie in one pass. A pass collects its entries and the sink sees them
    /// only once the pass completes: a pass that ends in NeedsIo discards its
    /// batch, so a reply repeats no entry and each batch is one generation's.
    /// A sink that takes a whole batch gets the next one, which continues
    /// from the batch's last cookie, if no metadata edit landed since the
    /// reply's first batch; otherwise the call returns at the batch
    /// boundary, so one reply is one generation's (review M6 on #3310).
    /// A batch keeps its names back to back in one buffer and lends each to
    /// the sink, so a pass makes no allocation per entry. The second result is
    /// whether the walk came to the directory's end.
    fn readdir_in_passes(
        &self,
        front_aware: bool,
        mut cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
        mut walk: impl FnMut(&mut MountState<W>, u64, &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>)
            -> Result<u64, Errno>,
    ) -> Result<(u64, bool), Errno> {
        let mut first = None;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        loop {
            let start = cookie;
            let mut pass = Plain {
                run: |_: &Self, state: &mut MountState<W>| {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::WORK_DENTS_W_ENTER);
                let mut batch: Vec<(u64, NodeKind, u64, usize)> = Vec::new();
                let mut names = Vec::new();
                let mut bytes = 0;
                let mut more = false;
                let end = walk(state, start, &mut |entry, next| {
                    let size = entry.name.len() + READDIR_RECORD_OVERHEAD;
                    if !batch.is_empty() && bytes + size > READDIR_PASS_BYTES {
                        more = true;
                        return Ok(false);
                    }
                    bytes += size;
                    // The first entry reserves room for a typical directory's
                    // batch, so it and its names grow a few times at most. A
                    // pass that finds no entry (an empty directory or EOF)
                    // reserves no batch.
                    if batch.capacity() == 0 {
                        batch.try_reserve(READDIR_BATCH_START).map_err(|_| Errno(ENOMEM))?;
                        names.try_reserve(READDIR_BATCH_START * 16).map_err(|_| Errno(ENOMEM))?;
                    }
                    batch.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                    names.try_reserve(entry.name.len()).map_err(|_| Errno(ENOMEM))?;
                    names.extend_from_slice(entry.name);
                    batch.push((entry.ino, entry.kind, next, entry.name.len()));
                    Ok(true)
                })?;
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::WORK_DENTS_W_WALK);
                Ok((batch, names, end, more, state.metadata_edits))
                },
                reflects_touches: false,
                front_aware,
            };
            let (batch, names, end, more, edits) = self.passes(&mut pass)?;
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_DENTS_W_LEAVE);
            if first.is_some_and(|first| first != edits) {
                return Ok((cookie, false));
            }
            first = Some(edits);
            let mut at = 0;
            for (ino, kind, next, len) in batch {
                let name = &names[at..at + len];
                at += len;
                if !sink(DirName { ino, kind, name }, next)? {
                    return Ok((cookie, false));
                }
                cookie = next;
            }
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_DENTS_W_SINK);
            if !more {
                return Ok((end, true));
            }
            cookie = end;
        }
    }
    /// Read what a pass recorded, with the mount lock released and the
    /// durable generation pinned, through the view that recorded it into
    /// the operation's held set (design 7.2 step 2). BlockDevice is
    /// synchronous, so submitting and parking on the completion is one
    /// ordinary cached read (ruling DEV-53(3)).
    fn fetch_nodes(&self, fetcher: &NodeFetcher<'static, W>, wanted: &Wanted, held: &mut Held, optional: bool) -> Result<(), Errno> {
        let failed = |error: super::btree::Error| if optional { errno(error.into()) } else { self.fetch_failed(error) };
        for &ptr in &wanted.nodes {
            preemption_point();
            let node = fetcher.read_node(ptr).map_err(failed)?;
            held.hold(ptr, node).map_err(|_| Errno(ENOMEM))?;
        }
        for &(addr, ceiling) in &wanted.raw {
            let bytes = fetcher.get(addr).map_err(failed)?;
            held.hold_raw(addr, ceiling, bytes).map_err(|_| Errno(ENOMEM))?;
        }
        Ok(())
    }
    /// A node read with the lock released failed: account for it as the same
    /// read under the lock did, which can close writable admission (design 2.7).
    fn fetch_failed(&self, error: super::btree::Error) -> Errno {
        let mut state = self.inner.state.lock();
        state.observed::<()>(Err(error.into())).err().unwrap_or(Errno(EIO))
    }
    /// A read-only mount follows the writer's publications (design 7.3a): the
    /// newest published superblock replaces its view inside the pass. The
    /// pass's pin, not publication exclusion, keeps the view's blocks.
    fn observe_publication(&self, state: &mut MountState<W>) -> Result<(), Errno> {
        state.observing = None;
        let published = self.inner.mounted_root.device.published.lock().clone();
        if let Some(sb) = published.filter(|sb| sb.generation > state.durable.generation) {
            // An observer can skip generations without seeing the writer's
            // overwritten ranges or changed inode set. Start from its new view.
            self.inner.decoded.clear();
            let store = self.inner.cache.store(self.inner.device.clone(), &sb, &self.inner.decoded);
            let result = Files::new(store, &sb, self.inner.root_id, false);
            if result.is_err() {
                // The pass's misses, if any, are this view's reads.
                state.observing = Some(sb.clone());
            }
            let files = state.observed(result)?;
            state.inodes.clear();
            let units = files.free_capacity().1;
            state.files.files = state.edited(&[], Ok(files))?;
            state.durable = sb;
            state.durable_units = units;
            // The new view is a namespace change for this mount's readers.
            state.metadata_edits = state.metadata_edits.wrapping_add(1);
            // A population that filled from the old view merges after this:
            // mark its claim so it fills again from the new one (E3 plan 6.1a).
            for entry in state.nodes.values() {
                if let Some(node) = entry.vnode(state.overlay.as_deref()) {
                    node.map.mark_populations();
                }
            }
            // The pages read from the older view are not the new view's
            // bytes (E3 plan 4.2): a kept cache no VNode holds goes whole,
            // and an open file drops the clean pages no binding needs.
            state.with_caches_mut(|caches| caches.retain(|_, kept| {
                if kept.map.holders() == 1 {
                    return false;
                }
                kept.map.drop_unbound_clean();
                true
            }));
        }
        Ok(())
    }

    fn check_durable_roots(&self, generation: Option<u64>) -> Result<(), Errno> {
        #[cfg(all(target_arch = "x86_64", not(test)))]
        crate::drivers::watchdog::root_probe_waiting(self.inner.device.hardware_disk());
        // Pin the durable generation under the state lock and probe it with
        // the lock released (design 7.3a). The pin keeps its nodes from
        // reuse. Its superblock's ring slot can be rewritten once two later
        // commits publish, so a failed probe is repeated, up to three times,
        // while the durable generation keeps moving.
        let mut attempts = 0;
        loop {
            let (durable, pin) = self.pin_view(&*self.inner.state.lock_interruptible()?)?;
            let result = self.probe_or_progress(&durable, generation);
            drop(pin);
            attempts += 1;
            if result.is_ok() || attempts == 3
                || self.view_generation(&*self.inner.state.lock_interruptible()?) == durable.generation
            {
                return result;
            }
        }
    }
    /// The generation a walk with the lock released reads, pinned (design
    /// 7.3a): the mount's durable generation, or on a read-only mount the
    /// device's newest publication, the only one it can pin in time (review
    /// M2 on #3310).
    fn pin_view(&self, state: &MountState<W>) -> Result<(Superblock, GenerationPin), Errno> {
        let device = &self.inner.mounted_root.device;
        if self.inner.writable {
            Ok((state.durable.clone(), device.pin(state.durable.generation)?))
        } else {
            device.pin_newest(&state.durable)
        }
    }
    /// The generation `pin_view` would pin now.
    fn view_generation(&self, state: &MountState<W>) -> u64 {
        let published = (!self.inner.writable)
            .then(|| self.inner.mounted_root.device.published.lock().as_ref().map(|sb| sb.generation))
            .flatten();
        published.map_or(state.durable.generation, |newest| newest.max(state.durable.generation))
    }
    /// One probe of `sb`, with the x86 watchdog's starved-admission rule.
    fn probe_or_progress(&self, sb: &Superblock, generation: Option<u64>) -> Result<(), Errno> {
        #[cfg(all(not(test), target_arch = "x86_64"))]
        let progress = match self.inner.device.hardware_disk() {
            Some(crate::block::HardwareDisk::Ahci(port)) => {
                Some((port, crate::drivers::ahci::completed_io(port)))
            }
            _ => None,
        };
        let result = self.probe_durable_roots(sb, generation);
        // A probe starved at admission can defer verification for this round
        // if the same disk completed another command during the probe.
        #[cfg(all(not(test), target_arch = "x86_64"))]
        return crate::drivers::watchdog_round::allow_progress_on_admission_timeout(
            result,
            Errno(ETIMEDOUT),
            || progress.is_some_and(|(port, before)| crate::drivers::ahci::completed_io(port) != before),
        );
        #[cfg(any(test, not(target_arch = "x86_64")))]
        result
    }

    fn probe_durable_roots(&self, sb: &Superblock, generation: Option<u64>) -> Result<(), Errno> {
        use super::{btree, commit};

        let device = self.inner.device.as_ref();
        let mut superblock_error = Errno(EIO);
        #[cfg(all(target_arch = "x86_64", not(test)))]
        crate::drivers::watchdog::root_probe_reading(false);
        let has_superblock = (0..2).any(|ring| {
            let slot = commit::slot_block(sb.total_blocks, ring, sb.slot);
            let bytes = match commit::read(device, slot, BLOCK_SIZE) {
                Ok(bytes) => bytes,
                Err(commit::Error::BlockRead(BlockError::AhciRead(
                    crate::block::read_failure::AhciReadError::AdmissionTimeout,
                ))) => {
                    superblock_error = Errno(ETIMEDOUT);
                    return false;
                }
                Err(_) => return false,
            };
            let mut expected = sb.clone();
            expected.ring = ring;
            Superblock::decode(&bytes) == Ok(expected)
        });
        if !has_superblock {
            return Err(superblock_error);
        }

        #[cfg(all(target_arch = "x86_64", not(test)))]
        crate::drivers::watchdog::root_probe_reading(true);
        let store = commit::DeviceStore(device);
        // Each point lookup verifies the on-disk parent pointers and CRCs.
        // Both trees used by the namespace must have valid durable roots.
        let default = self.inner.default_root.as_ref().map(|root| root.id);
        for id in [Some(self.inner.root_id), default, generation].into_iter().flatten() {
            let root = ops::persisted_root(&store, sb, id).map_err(errno)?;
            let bytes = btree::search(&store, root.root, ops::key(2, format::INODE, 0))
                .map_err(|error| errno(error.into()))?
                .ok_or(Errno(EIO))?;
            let inode = ops::decode_inode(&bytes).map_err(|_| Errno(EIO))?;
            if inode.mode & 0o170000 != 0o040000 || inode.parent != 2 || inode.nlink < 2 {
                return Err(Errno(EIO));
            }
        }
        Ok(())
    }
    // Install sets the flag and the last share clears it, both under the
    // exclusion: the flag is set while replay or refresh remains (x11c M2).
    // Out of line: its frame (the replay's constant moves) would otherwise
    // sit under the worker's replay rounds (`replay_off_lock`).
    #[inline(never)]
    fn materialized<'a>(&self, mut state: MountGuard<'a, MountState<W>>) -> MountGuard<'a, MountState<W>> {
        if self.inner.materialize.load(Ordering::Acquire) && state.materialize() {
            self.inner.materialize.store(false, Ordering::Release);
            #[cfg(test)] measurement::phase(0);
        }
        state
    }
    fn mutation_wait(&self, op: CostOp, observed: u64, deadline: Option<u64>) -> Result<(), Errno> {
        let _wait = self.inner.costs.span(op, CostPhase::Wait);
        let deadline = match deadline {
            None => self.stop_limit()?,
            given => given,
        };
        self.inner.signal.wait(observed, deadline)
    }
    /// The freeze gate, for the calls a loop device's worker makes.
    fn enter_file_change(&self) -> Result<crate::fs::vfs::freeze::WriteHold<'_>, Errno> {
        if crate::block::stacked::is_worker(thread_token()) {
            self.inner.freeze.enter_worker()
        } else {
            self.inner.freeze.enter()
        }
    }
    /// An msync enters no gate, so it waits here for the end of a pause: a
    /// snapshot request could lose a round to each generation that it asks for,
    /// and to the stores that it stages. The commit worker goes on, as the request
    /// waits for its publications, and so does a loop device's worker, which is
    /// inside the gate: the pause waits for it.
    fn wait_out_pause(&self) -> Result<(), Errno> {
        if self.is_worker() || crate::block::stacked::is_worker(thread_token()) {
            return Ok(());
        }
        self.inner.freeze.wait_for_pause()
    }
    /// The deadline of the caller's waits while it stops this mount; other
    /// callers have no deadline. A wait for the dirty limit or for space can
    /// then be one for the filesystem with the device's file, which can be
    /// frozen. ETIMEDOUT once it has passed.
    fn stop_limit(&self) -> Result<Option<u64>, Errno> {
        if self.inner.stopping.thread.load(Ordering::Acquire) != thread_token() {
            return Ok(None);
        }
        let deadline = self.inner.stopping.deadline.load(Ordering::Acquire);
        if monotonic_ns() >= deadline { Err(Errno(ETIMEDOUT)) } else { Ok(Some(deadline)) }
    }
    fn check_node(&self, node: &VNode) -> Result<(), Errno> {
        if node.mount != self.inner.id
            || node
                .pin::<NodePin<W>>()
                .is_none_or(|pin| !Arc::ptr_eq(&pin.mount, &self.inner))
        {
            return Err(Errno(EXDEV));
        }
        Ok(())
    }
    /// What a read's queued readahead window holds `node` by: the canonical
    /// VNode, kept alive through worker readahead.
    fn readahead_hold(&self, node: &VNode) -> Option<Arc<VNode>> {
        match self.inner.overlay.get() {
            Some(overlay) => overlay.pins.lock().get((node.ino, node.incarnation)),
            None => node.share().ok(),
        }
    }
    /// A VNode for `ino`, sharing `cached`, the cache its index kept, when
    /// there is one (docs/plans/e3-page-cache.md 4.2).
    fn new_node(&self, ino: u64, inode: Inode, epoch: u64, cached: Option<MapState>) -> Result<Arc<VNode>, Errno> {
        let fs = Arc::try_new(self.clone()).map_err(|_| Errno(ENOMEM))?;
        let map = match cached {
            Some(map) => map,
            None => MapState::new(inode.size, epoch, fs.clone())?,
        };
        let pin = Arc::try_new(NodePin {
            mount: self.inner.clone(),
            touched: Arc::try_new(TouchedTimes::new(ino)).map_err(|_| Errno(ENOMEM))?,
            cache: map.downgrade(),
            interned: AtomicBool::new(false),
            attached: AtomicBool::new(false),
            orphaned: AtomicBool::new(false),
        })
        .map_err(|_| Errno(ENOMEM))?;
        let times = attributes(ino, inode)?.times;
        let node = VNode::with_map(self.inner.id, ino, inode.created_generation, inode.size, times, fs, map, pin)?;
        Arc::try_new(node).map_err(|_| Errno(ENOMEM))
    }
    fn open_locked(&self, state: &mut MountState<W>, ino: u64, known: Option<&Inode>) -> Result<Arc<VNode>, Errno> {
        // A caller can pass the inode it resolved in this same mount-lock
        // hold, so validation and open use one view of its size and identity.
        let inode = match known {
            Some(inode) => *inode,
            None => state.inode(ino)?,
        };
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::BeforeOpenPin);
        if let Some(node) = state.nodes.get(&ino).and_then(|n| n.vnode(state.overlay.as_deref()))
            .filter(|node| state.overlay.is_none() || node.incarnation == inode.created_generation)
        {
            // A completed resize or write can predate this mapping transfer.
            // Faults must see that size before an unbound VNode is mapped.
            node.map.resync_unbound(inode.size);
            return Ok(node);
        }
        // While N is frozen this open is one of N+1's records: refuse it
        // with ENOMEM before any VNode exists if its page is refused.
        state.files.make_room(1).map_err(errno)?;
        // Room for this open's cache-index and node entries, before any VNode exists.
        state.with_caches_mut(CacheIndex::reserve)?;
        state.nodes.reserve_inserts(1).map_err(|_| Errno(ENOMEM))?;
        let make_node = |state: &mut MountState<W>| {
            // Reuse a kept cache only for the same incarnation (E3 4.2).
            let cached = state.with_caches_mut(|caches| match caches.get(&ino) {
                Some(kept) if kept.incarnation == inode.created_generation => Some(kept.map.clone()),
                Some(_) => {
                    caches.remove(&ino);
                    None
                }
                None => None,
            });
            let fresh = cached.is_none();
            let node = self.new_node(ino, inode, state.durable.generation, cached)?;
            if fresh {
                // The inode may have changed in a generation not yet durable
                // before this cache existed (docs/plans/e3-page-cache.md 11.6).
                node.map.note_change(state.open_generation());
            }
            Ok::<_, Errno>(node)
        };
        let overlay = self.inner.overlay.get();
        let node = if let Some(overlay) = overlay {
            let mut pins = overlay.pins.lock();
            if let Some(node) = pins.get((ino, inode.created_generation)) {
                node
            } else {
                pins.reserve()?;
                let node = make_node(state)?;
                pins.insert::<W>(&node);
                node
            }
        } else {
            make_node(state)?
        };
        if overlay.is_some() {
            state.files.set_inode_open(ino, true).map_err(errno)?;
        }
        // Every write and resize since the cache was kept went through a
        // VNode sharing it, so its size is the inode's; a cache that saw
        // another size drops its unbound pages.
        // claim-lint:ok: open_locked and open_deferred reuse the existing MapState.
        node.map.resync_unbound(inode.size);
        state.with_caches_mut(|caches| {
            caches.insert(ino, RetainedCache { incarnation: inode.created_generation, map: node.map.clone() });
        });
        let entry = state.nodes.try_get_or_insert_with(ino, NodeState::default).map_err(|_| Errno(ENOMEM))?;
        entry.links = inode.nlink;
        let pin = node.pin::<NodePin<W>>().ok_or(Errno(EIO))?;
        if overlay.is_some() {
            pin.attached.store(true, Ordering::Relaxed);
            entry.close_settled = false;
        } else {
            entry.node = Arc::downgrade(&node);
        }
        let touched = &pin.touched;
        // The times of an open that ended are not in the tree yet.
        if let Some(ended) = entry.touched.replace(touched.clone()).filter(|ended| !Arc::ptr_eq(ended, touched)) {
            let generation = state.open_generation();
            let (older, open) = ended.take_pending(generation, state.files.log.is_some());
            touched.record_latest(generation, older);
            touched.record_latest(generation, open);
            if touched.pending() { self.inner.events.push(touched); }
        }
        if self.inner.writable && !staged(ino) {
            state.path_cache.opened(ino, TouchVersion::capture(touched.clone()));
        }
        if overlay.is_none() {
            state.files.set_inode_open(ino, true).map_err(errno)?;
        }
        // A refused share stays queued for the next holder.
        let _ = state.retain_open();
        Ok(node)
    }
    // A lockless open can predate destructive admission without having
    // joined Files' open set. Once the binding is hidden (or legacy mode
    // excludes lockless opens), attach the pin before writing the ORPHAN.
    fn retain_namespace_victim(&self, state: &mut MountState<W>, ino: u64, inode: Inode)
        -> Result<Option<Arc<VNode>>, Errno>
    {
        let Some(readers) = self.inner.overlay.get() else { return Ok(None) };
        let pin = readers.pins.lock().get((ino, inode.created_generation));
        if pin.is_some() { self.open_locked(state, ino, None)?; }
        Ok(pin)
    }
    /// What the holder of the empty directory `victim` keeps when `name` in
    /// `dir` ceases to name it, or None when nobody holds it. Allocated before
    /// the first change, so a refusal is ENOMEM.
    fn kept_directory(state: &mut MountState<W>, dir: u64, name: &[u8], victim: u64, inode: Inode)
        -> Result<Option<(Box<Inode>, Box<RemovedFrom>)>, Errno>
    {
        let held = match &state.overlay {
            Some(readers) => readers.pins.lock().has_open((victim, inode.created_generation)),
            None => state.nodes.get(&victim).is_some_and(|entry| entry.vnode_count(None) != 0),
        };
        if !held {
            return Ok(None);
        }
        let last = Inode { nlink: 0, acl: 0, ctime: now(), ..inode };
        let last = Box::try_new(last).map_err(|_| Errno(ENOMEM))?;
        let place = state.inode(dir)?.created_generation;
        // The caller found `name` through the parent's node.
        let node = |ino| state.nodes.get(&ino).and_then(|entry| entry.vnode(state.overlay.as_deref()));
        let parent = node(dir).filter(|parent| node(victim).is_none_or(|victim| victim.map.keeps_above(&parent.map)));
        let from = RemovedFrom::new(dir, place, name, parent.map(|parent| parent as Arc<_>))
            .ok_or(Errno(ENOMEM))?;
        Ok(Some((last, from)))
    }
    /// Give the holder of `victim`, which is removed now, what
    /// `kept_directory` made. The returned node drops outside the mount lock.
    fn keep_directory(state: &mut MountState<W>, victim: u64, (last, from): (Box<Inode>, Box<RemovedFrom>))
        -> Option<Arc<VNode>>
    {
        let entry = state.nodes.get_mut(&victim)?;
        entry.links = 0;
        entry.removed = Some(last);
        // `..` still leads to the parent for whoever holds it.
        let holder = entry.vnode(state.overlay.as_deref())?;
        holder.map.set_removed(from);
        Some(holder)
    }
    fn remove_entry(
        &self,
        dir: u64,
        name: &[u8],
        directory: bool,
        check: impl Fn(NodeAttrs, u64, InodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let _mutation = i7::exception("mutation");
        let cost = if directory { CostOp::Rmdir } else { CostOp::Unlink };
        let _operation = self.inner.costs.span(cost, CostPhase::Operation);
        let _exact;
        let state = if self.inner.overlay.get().is_some() {
            let edit = if directory { overlay::Edit::Rmdir(&check) } else { overlay::Edit::Unlink(&check) };
            match self.admit_namespace(dir, name, edit, None)? {
                Ok(_) => return Ok(()),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else if !directory && !staged(dir) {
            loop {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let mut lap = crate::profile::Lap::start();
                let state = {
                    let _wait = self.inner.costs.span(cost, CostPhase::Wait);
                    self.foreground_lock_raw()?
                };
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::WORK_RE_LOCK);
                let step = self.front_unlink(state, dir, name, &check)?;
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                lap.lap(crate::profile::WORK_RE_FRONT);
                match step {
                    FrontStep::Done(result) => return result,
                    FrontStep::Declined(state) => break self.front_settled(state)?,
                    FrontStep::Full(state) => self.front_await_freeze(state, cost)?,
                }
            }
        } else {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let mut lap = crate::profile::Lap::start();
            let state = self.mutation_admission_lock(cost)?;
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_RE_LOCK);
            state
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        state.writable()?;
        let (mut state, (grant, victim, pin, removed, released)) = self.reserve_with_pressure(cost, state, || self.mutation_admission_lock(cost), |state| {
            let parent = state.directory(dir)?;
            let result = state.files.lookup(dir, name);
            let victim = state.observed(result)?;
            let inode = state.inode(victim)?;
            let victim_kind = kind(inode.mode)?;
            if !directory && victim_kind == NodeKind::Directory {
                return Err(Errno(EISDIR).into());
            }
            check(parent, victim, InodeAttrs::new(inode.mode, inode.uid, inode.gid))?;
            crate::fs::attrs::inode_flags::may_change(inode.flags).map_err(Errno)?;
            if inode.nlink == 1 { state.victim_open(victim)?; }
            let mut removed = None;
            if directory && victim_kind == NodeKind::Directory {
                if inode.size != 0 {
                    return Err(Errno(ENOTEMPTY).into());
                }
                state.path_cache.invalidate_name(dir, name, true);
                removed = Self::kept_directory(state, dir, name, victim, inode)?;
            }
            state.root_change(dir, &self.inner.root_frozen)?;
            let pin = if removed.is_some() || !directory && inode.nlink == 1 {
                self.retain_namespace_victim(state, victim, inode)?
            } else { None };
            let operation = if directory { Operation::Rmdir } else { Operation::Unlink };
            let estimated = state.reserve_metadata(&[dir, victim], 5, false, !directory, operation);
            let grant = if state.release_settles(operation, &estimated) {
                let bound = self.inner.mounted_root.device.reuse_bound();
                state.settle_release(operation, bound, |files| {
                    if directory { files.rmdir(dir, name, now()) } else { files.unlink(dir, name, now()) }
                })?;
                None
            } else {
                Some(estimated?)
            };
            Ok((grant, victim, pin, removed, inode.nblocks))
        })?;
        state.released = state.released.saturating_add(released);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_RE_RESERVE);
        let _edit = self.inner.costs.span(cost, CostPhase::Edit);
        if !directory {
            state.path_cache.invalidate_name(dir, name, false);
        }
        if let Some(grant) = grant {
            let result = if directory {
                state.files.rmdir(dir, name, now())
            } else {
                state.files.unlink(dir, name, now())
            };
            state.finish_metadata(&[dir, victim], grant, result)?;
        } else {
            state.edited(&[dir, victim], Ok(()))?;
        }
        if !directory {
            state.ask_for_orphans(ORPHAN_LIMIT);
        }
        let holder = removed.and_then(|kept| Self::keep_directory(&mut state, victim, kept));
        let orphan = Self::take_orphan_cache_pin(&mut state, victim);
        state.forget_unlinked_cache(victim);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_RE_EDIT);
        drop(state);
        drop(orphan);
        drop(holder);
        drop(pin);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_RE_RELEASE);
        Ok(())
    }
    /// A regular file's create and open through the front end (design 7):
    /// the overlay takes the namespace change and the journal its record; the
    /// tree edit waits for the checkpoint. Declined, with the exclusion, when
    /// the front end is off or its constant grant is refused, so the caller
    /// takes the tree path.
    fn front_create_open<'a>(
        &'a self,
        mut state: MountGuard<'a, MountState<W>>,
        dir: u64,
        name: &[u8],
        check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<FrontStep<'a, W>, Errno> {
        let check_piece = piece!(self, Create, FrontCheck);
        match state.front_admits() {
            Some(Ok(())) => (),
            Some(Err(cause)) => {
                super::front::counters::decline(cause);
                return Ok(FrontStep::Declined(state));
            }
            None => return Ok(FrontStep::Declined(state)),
        }
        if state.front_full() {
            return Ok(FrontStep::Full(state));
        }
        // The name before EROFS, as on the tree path.
        match state.files.front_vacant(dir, name) {
            Ok(()) => state.writable()?,
            Err(ops::Error::EEXIST) => return Err(Errno(EEXIST)),
            // A full bucket, a bad name or a read error: the tree path
            // reports it in its own order of checks.
            Err(_) => {
                super::front::counters::decline(0);
                return Ok(FrontStep::Declined(state));
            }
        }
        let parent = state.directory_inode(dir)?;
        let directory = attributes(dir, parent)?;
        if directory.kind != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        let attrs = check(directory)?;
        drop(check_piece);
        let grant = {
            let _reservation = self.inner.costs.span(CostOp::Create, CostPhase::Reservation);
            let born = state.files.front_next_inode();
            match state.front_grant(FRONT_CREATE_KEYS, &[dir], Some(born), Operation::Allocate) {
                Ok(grant) => grant,
                Err(_) => {
                    super::front::counters::decline(1);
                    return Ok(FrontStep::Declined(state));
                }
            }
        };
        let room_piece = piece!(self, Create, FrontRoom);
        if let Err(error) = state.with_caches_mut(CacheIndex::reserve)
            .and_then(|()| state.nodes.reserve_inserts(1).map_err(|_| Errno(ENOMEM)))
            .and_then(|()| state.files.files.reserve_open().map_err(errno))
            .and_then(|()| state.files.make_room(1).map_err(errno))
        {
            state.reservations.release(grant);
            return Err(error);
        }
        drop(room_piece);
        let mut prepared = None;
        let mut preparation_error = None;
        let epoch = state.durable.generation;
        let _edit = self.inner.costs.span(CostOp::Create, CostPhase::Edit);
        let namespace_piece = piece!(self, Create, FrontNamespace);
        let result = state.files.front_create(
            dir,
            name,
            parent,
            Inode { mode: 0o100000 | (attrs.mode & 0o7777), uid: attrs.uid.number(), gid: attrs.gid.number(), ..Inode::default() },
            now(),
            |ino, inode| {
                let _node_piece = piece!(self, Create, FrontNode);
                let result = self.new_node(ino, inode, epoch, None).and_then(|node| {
                    prepare(node.clone())?;
                    prepared = Some((node, inode));
                    Ok(())
                });
                result.map_err(|e| {
                    preparation_error = Some(e);
                    ops::Error::EIO
                })
            },
        );
        drop(namespace_piece);
        if let Some(e) = preparation_error {
            state.reservations.release(grant);
            return Err(e);
        }
        let ino = match result {
            Ok(ino) => ino,
            Err(error) => {
                state.reservations.release(grant);
                return Err(errno(error));
            }
        };
        let signal_piece = piece!(self, Create, FrontSignal);
        state.grants.push(grant);
        state.metadata_edits = state.metadata_edits.wrapping_add(1);
        // The new number is above each number handed out before (the
        // counter only rises), so no cache holds it: only the directory is
        // refreshed.
        state.edited(&[dir], Ok(()))?;
        state.front_requests_publication();
        drop(signal_piece);
        let (node, inode) = prepared.ok_or(Errno(EIO))?;
        let _finish_piece = piece!(self, Create, FrontFinish);
        Ok(FrontStep::Done(self.finish_create_open(state, dir, name, ino, node, inode, parent.created_generation, None)))
    }
    /// A created file's caches, node state, open entry and path-cache entry,
    /// after its namespace change (the tree's or the front end's).
    #[allow(clippy::too_many_arguments)]
    fn finish_create_open(
        &self,
        mut state: MountGuard<'_, MountState<W>>,
        dir: u64,
        name: &[u8],
        ino: u64,
        node: Arc<VNode>,
        inode: Inode,
        parent_incarnation: u64,
        pinned: Option<(&Arc<overlay::Overlay>, overlay::PinSlot)>,
    ) -> Result<(), Errno> {
        // A new incarnation: any cache an earlier one of the number left is
        // not its. The room was reserved above, under this lock.
        state.with_caches_mut(|caches| {
            caches.insert(ino, RetainedCache { incarnation: node.incarnation, map: node.map.clone() });
        });
        // The open generation made this inode, so fsync's shortcut must not
        // read the new cache as durable (docs/plans/e3-page-cache.md 11.6).
        node.map.note_change(state.open_generation());
        let entry = state.nodes.try_get_or_insert_with(ino, NodeState::default).map_err(|_| Errno(ENOMEM))?;
        entry.links = inode.nlink;
        let pin = node.pin::<NodePin<W>>().ok_or(Errno(EIO))?;
        if let Some((overlay, slot)) = pinned {
            slot.install::<W>(&mut overlay.pins.lock(), &node);
            pin.attached.store(true, Ordering::Relaxed);
            entry.close_settled = false;
        } else {
            entry.node = Arc::downgrade(&node);
        }
        let touched = &pin.touched;
        entry.touched = Some(touched.clone());
        state.files.set_inode_open(ino, true).map_err(errno)?;
        // A refused share stays queued for the next holder.
        let _ = state.retain_open();
        let publication = (!staged(dir))
            .then(|| self.inner.path_cache.capture_created(dir, parent_incarnation, name, ino))
            .flatten()
            .zip(attributes(ino, inode).ok())
            .map(|(created, value)| {
                let touch = Some(TouchVersion::capture(touched.clone()));
                (created, AttrSnapshot { value, touch, cacheable: true })
            });
        drop(state);
        if let Some((created, snapshot)) = publication {
            created.publish(name, &node, snapshot);
        }
        Ok(())
    }
    /// A closed non-directory's last unlink through the front end (design
    /// 7): the overlay takes the removal and the journal its record; the
    /// tree edit, and with it the release, waits for the checkpoint, so the
    /// unlink does not park on a frozen generation's install. Declined, with
    /// the exclusion, for an open file, another link, a pending trim, the
    /// front end off or its grant refused.
    fn front_unlink<'a>(
        &'a self,
        mut state: MountGuard<'a, MountState<W>>,
        dir: u64,
        name: &[u8],
        check: &dyn Fn(NodeAttrs, u64, InodeAttrs) -> Result<(), Errno>,
    ) -> Result<FrontStep<'a, W>, Errno> {
        let check_piece = piece!(self, Unlink, FrontCheck);
        match state.front_admits() {
            Some(Ok(())) => (),
            Some(Err(cause)) => {
                super::front::counters::decline(cause);
                return Ok(FrontStep::Declined(state));
            }
            None => return Ok(FrontStep::Declined(state)),
        }
        if state.front_full() {
            return Ok(FrontStep::Full(state));
        }
        state.writable()?;
        // A directory has no dirty pages, so its attributes are its inode's.
        let parent_inode = state.directory_inode(dir)?;
        let parent = attributes(dir, parent_inode)?;
        if parent.kind != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        let victim = match state.files.front_lookup(dir, name) {
            Ok(victim) => victim,
            Err(ops::Error::ENOENT) => return Err(Errno(ENOENT)),
            Err(_) => {
                super::front::counters::decline(0);
                return Ok(FrontStep::Declined(state));
            }
        };
        // The operation's one share of the node notifications, before the
        // victim's open check reads the open set.
        let inode = state.inode(victim)?;
        if kind(inode.mode)? == NodeKind::Directory {
            return Err(Errno(EISDIR));
        }
        check(parent, victim, InodeAttrs::new(inode.mode, inode.uid, inode.gid))?;
        crate::fs::attrs::inode_flags::may_change(inode.flags).map_err(Errno)?;
        if inode.nlink != 1 || state.victim_open(victim)? || state.files.pending_trim(victim).is_some() {
            super::front::counters::decline(2);
            return Ok(FrontStep::Declined(state));
        }
        state.root_change(dir, &self.inner.root_frozen)?;
        drop(check_piece);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        if state.files.front_create_taken(victim) {
            cause_count(cause::TAKEN, 1);
        }
        // A file this open generation's front end created, with its birth
        // current: the unlink cancels the create and needs no grant (design
        // 7.2), whether or not an entry took the create's record.
        if state.files.front_cancellable(victim) {
            cause_count(cause::CANCEL, 1);
            let _edit = self.inner.costs.span(CostOp::Unlink, CostPhase::Edit);
            let namespace_piece = piece!(self, Unlink, FrontNamespace);
            state.path_cache.invalidate_name(dir, name, false);
            state.files.front_cancel(dir, name, victim, inode, parent_inode, now()).map_err(errno)?;
            state.metadata_edits = state.metadata_edits.wrapping_add(1);
            drop(namespace_piece);
            let signal_piece = piece!(self, Unlink, FrontSignal);
            state.edited(&[dir, victim], Ok(()))?;
            drop(signal_piece);
            let _finish_piece = piece!(self, Unlink, FrontFinish);
            let orphan = Self::take_orphan_cache_pin(&mut state, victim);
            state.forget_unlinked_cache(victim);
            drop(state);
            drop(orphan);
            return Ok(FrontStep::Done(Ok(())));
        }
        let grant = {
            let _reservation = self.inner.costs.span(CostOp::Unlink, CostPhase::Reservation);
            match state.front_grant(FRONT_UNLINK_KEYS, &[dir, victim, ops::ORPHAN_OBJECT], None, Operation::Unlink) {
                Ok(grant) => grant,
                Err(_) => {
                    super::front::counters::decline(1);
                    return Ok(FrontStep::Declined(state));
                }
            }
        };
        let _edit = self.inner.costs.span(CostOp::Unlink, CostPhase::Edit);
        let namespace_piece = piece!(self, Unlink, FrontNamespace);
        state.path_cache.invalidate_name(dir, name, false);
        if let Err(error) = state.files.front_unlink(dir, name, victim, inode, parent_inode, now()) {
            state.reservations.release(grant);
            return Err(errno(error));
        }
        state.metadata_edits = state.metadata_edits.wrapping_add(1);
        state.released = state.released.saturating_add(inode.nblocks);
        drop(namespace_piece);
        let signal_piece = piece!(self, Unlink, FrontSignal);
        state.grants.push(grant);
        state.edited(&[dir, victim], Ok(()))?;
        state.front_requests_publication();
        drop(signal_piece);
        let _finish_piece = piece!(self, Unlink, FrontFinish);
        let orphan = Self::take_orphan_cache_pin(&mut state, victim);
        state.forget_unlinked_cache(victim);
        drop(state);
        drop(orphan);
        Ok(FrontStep::Done(Ok(())))
    }
    /// An attribute change through the front end (DEV-306): the overlay
    /// takes the changed inode, so a chmod or chown of a file the open
    /// generation did not touch does not first apply the deferred list
    /// under the mount lock. Declined, with the exclusion, as `front_unlink`
    /// is, and for a pending trim.
    fn front_setattr<'a>(
        &'a self,
        mut state: MountGuard<'a, MountState<W>>,
        ino: u64,
        attrs: &SetAttr,
    ) -> Result<FrontStep<'a, W>, Errno> {
        match state.front_admits() {
            Some(Ok(())) => (),
            Some(Err(cause)) => {
                super::front::counters::decline(cause);
                return Ok(FrontStep::Declined(state));
            }
            None => return Ok(FrontStep::Declined(state)),
        }
        if state.front_full() {
            return Ok(FrontStep::Full(state));
        }
        state.writable()?;
        let current = match state.attrs(ino) {
            Err(Errno(ENOENT)) => return state.set_removed(ino, attrs).map(|()| FrontStep::Done(Ok(()))),
            current => current?,
        };
        if attrs.expected.is_some_and(|expected| current.attrs != expected) {
            return Err(Errno(EAGAIN));
        }
        if state.files.pending_trim(ino).is_some() {
            super::front::counters::decline(2);
            return Ok(FrontStep::Declined(state));
        }
        state.root_change(ino, &self.inner.root_frozen)?;
        let grant = {
            let _reservation = self.inner.costs.span(CostOp::Setattr, CostPhase::Reservation);
            match state.front_grant(1, &[ino], None, Operation::InPlace) {
                Ok(grant) => grant,
                Err(_) => {
                    super::front::counters::decline(1);
                    return Ok(FrontStep::Declined(state));
                }
            }
        };
        let _edit = self.inner.costs.span(CostOp::Setattr, CostPhase::Edit);
        if let Err(error) = state.files.front_setattr(ino, &inode_changes(*attrs), now()) {
            state.reservations.release(grant);
            return Err(errno(error));
        }
        state.grants.push(grant);
        state.edited(&[ino], Ok(()))?;
        state.front_requests_publication();
        Ok(FrontStep::Done(Ok(())))
    }
    /// A non-directory's rename through the front end (DEV-306): the overlay
    /// takes both names and the journal its record, so a rename in a quiet
    /// directory does not apply the deferred list under the mount lock.
    /// Declined, with the exclusion, for a directory, an exchange, a rename
    /// onto the same file, a replaced file that is open, linked twice or
    /// trimming, and as `front_unlink` is.
    fn front_rename<'a>(
        &'a self,
        mut state: MountGuard<'a, MountState<W>>,
        (from_dir, from): (u64, &[u8]),
        (to_dir, to): (u64, &[u8]),
        mode: RenameMode,
        check: &RenameCheck<'_>,
    ) -> Result<FrontStep<'a, W>, Errno> {
        match state.front_admits() {
            Some(Ok(())) => (),
            Some(Err(cause)) => {
                super::front::counters::decline(cause);
                return Ok(FrontStep::Declined(state));
            }
            None => return Ok(FrontStep::Declined(state)),
        }
        if mode == RenameMode::Exchange || staged(from_dir) || staged(to_dir) {
            return Ok(FrontStep::Declined(state));
        }
        if state.front_full() {
            return Ok(FrontStep::Full(state));
        }
        state.writable()?;
        let from_inode = state.directory_inode(from_dir)?;
        let to_inode = state.directory_inode(to_dir)?;
        let parent = attributes(from_dir, from_inode)?;
        let dest_parent = attributes(to_dir, to_inode)?;
        if parent.kind != NodeKind::Directory || dest_parent.kind != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        let source = match state.files.front_lookup(from_dir, from) {
            Ok(ino) => ino,
            Err(ops::Error::ENOENT) => return Err(Errno(ENOENT)),
            Err(_) => {
                super::front::counters::decline(0);
                return Ok(FrontStep::Declined(state));
            }
        };
        let dest = match state.files.front_lookup(to_dir, to) {
            Ok(ino) => Some(ino),
            Err(ops::Error::ENOENT) => None,
            Err(_) => {
                super::front::counters::decline(0);
                return Ok(FrontStep::Declined(state));
            }
        };
        // The operation's one share of the node notifications, before the
        // replaced file's open check reads the open set.
        let inode = state.inode(source)?;
        let source_attrs = state.attrs(source)?;
        let victim = match dest {
            Some(ino) => Some((ino, state.inode(ino)?, state.attrs(ino)?)),
            None => None,
        };
        check(parent, dest_parent, source_attrs, victim.map(|(_, _, attrs)| attrs))?;
        if mode == RenameMode::NoReplace && victim.is_some() {
            return Err(Errno(EEXIST));
        }
        let victim_open = match victim {
            Some((ino, ..)) if ino != source => state.victim_open(ino)?,
            _ => false,
        };
        let declined = source_attrs.kind == NodeKind::Directory || victim.is_some_and(|(ino, replaced, attrs)| {
            ino == source || attrs.kind == NodeKind::Directory || replaced.nlink != 1
                || victim_open
                || state.files.pending_trim(ino).is_some()
        });
        if declined || state.files.front_rename_room((from_dir, from), (to_dir, to)).is_err() {
            super::front::counters::decline(2);
            return Ok(FrontStep::Declined(state));
        }
        state.root_change(from_dir, &self.inner.root_frozen)?;
        let mut objects = [from_dir, to_dir, source, ops::ORPHAN_OBJECT, 0];
        let count = match victim {
            Some((ino, ..)) => {
                objects[4] = ino;
                5
            }
            None => 3,
        };
        let keys = FRONT_RENAME_KEYS + if victim.is_some() { FRONT_REPLACED_KEYS } else { 0 };
        let grant = {
            let _reservation = self.inner.costs.span(CostOp::Rename, CostPhase::Reservation);
            match state.front_grant(keys, &objects[..count], None, Operation::InPlace) {
                Ok(grant) => grant,
                Err(_) => {
                    super::front::counters::decline(1);
                    return Ok(FrontStep::Declined(state));
                }
            }
        };
        let _edit = self.inner.costs.span(CostOp::Rename, CostPhase::Edit);
        state.path_cache.invalidate_name(from_dir, from, true);
        state.path_cache.invalidate_name(to_dir, to, true);
        let replaced = victim.map(|(ino, replaced, _)| (ino, replaced));
        if let Err(error) = state.files.front_rename(
            (from_dir, from), (to_dir, to), source, inode, from_inode, to_inode, replaced, now(),
        ) {
            state.reservations.release(grant);
            return Err(errno(error));
        }
        // A namespace change for a readdir reply spanning passes, as the
        // front end's create and unlink are (#3625 review M1).
        state.metadata_edits = state.metadata_edits.wrapping_add(1);
        state.grants.push(grant);
        state.released = state.released.saturating_add(replaced.map_or(0, |(_, inode)| inode.nblocks));
        let mut edited = [from_dir, to_dir, source, 0];
        let edited_count = match replaced {
            Some((ino, _)) => {
                edited[3] = ino;
                4
            }
            None => 3,
        };
        state.edited(&edited[..edited_count], Ok(()))?;
        state.front_requests_publication();
        let orphan = replaced.and_then(|(ino, _)| Self::take_orphan_cache_pin(&mut state, ino));
        if let Some((ino, _)) = replaced {
            state.forget_unlinked_cache(ino);
        }
        drop(state);
        drop(orphan);
        Ok(FrontStep::Done(Ok(())))
    }
    /// Release the namespace's cache pin after a successful last-link edit.
    /// The returned pin drops outside mount exclusion, where it may free the
    /// entire file cache. Descriptors and bindings retain the orphan until
    /// their own last release.
    fn take_orphan_cache_pin(state: &mut MountState<W>, ino: u64) -> Option<Arc<VNode>> {
        let entry = state.nodes.get_mut(&ino)?;
        if entry.links == 0 { entry.mapped.take() } else { None }
    }
    /// Resident dirty-page bytes charged to this mount, including closed files
    /// awaiting commit. Available to the mount's commit-pressure policy.
    pub fn dirty_bytes(&self) -> u64 {
        let state = self.inner.state.lock();
        state.charged()
    }
    /// Host checks: whether a commit worker serves this mount, a pass in
    /// progress or a check's worker thread (`measurement::host_worker`).
    #[cfg(test)]
    fn host_worker_runs(&self) -> bool {
        self.inner.worker.load(Ordering::Acquire) != 0 || self.inner.host_worker.load(Ordering::Acquire)
    }
    /// `init_service` could not start the worker: admission stays as shutdown
    /// left it, closed on a refused unmount, and the service stays stopped, so
    /// a retried unmount tears the mount down and a retried restart starts it.
    fn worker_refused(&self) -> Result<(), Errno> {
        let mut state = self.inner.state.lock();
        for entry in state.nodes.values_mut() {
            entry.mapped = None;
        }
        self.inner.signal.stop.store(true, Ordering::Release);
        self.inner.signal.started.store(false, Ordering::Release);
        drop(state);
        self.inner.signal.wake_waiters();
        Err(Errno(ENOMEM))
    }
    /// A foreground caller that needs a publication asks the commit worker
    /// for one and parks on commit progress with no lock held (design 7.3).
    /// It does not publish the generation itself (docs/plans/e3-page-cache.md
    /// 11.4): like fsync, it waits for the mount's worker.
    fn await_publication(&self, cost: CostOp, observed: u64) -> Result<(), Errno> {
        cause_count(cause::RQ_PUBLISH, 1);
        self.inner.signal.requested.store(true, Ordering::Release);
        self.inner.signal.worker.wake();
        // The host runs no worker thread unless a check runs one; stand in
        // for it, as sync_generation does.
        #[cfg(test)]
        if !self.host_worker_runs() {
            let _publication = self.inner.costs.span(cost, CostPhase::Publication);
            if measurement::stand_in(self)? {
                return Ok(());
            }
        }
        self.mutation_wait(cost, observed, None)
    }
    /// Admission for a change to one file's data. Other callers wait while a
    /// write admitted in parts holds the file (N2), so write(2) stays atomic
    /// with respect to writes and size changes of that file; `Split::Take`
    /// sets that mark and `Split::Held` is its owner's later part.
    fn admit_data(
        &self,
        ino: u64,
        incoming: u64,
        split: Split,
        cost: CostOp,
    ) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        loop {
            // Observed before the mark is read under the mount lock; clearing
            // it bumps the epoch under that lock, so the wake is not lost.
            let observed = self.inner.signal.epoch();
            let mut state = self.admit(incoming, cost)?;
            let marked = state.nodes.get(&ino).is_some_and(|node| node.splitting);
            if split == Split::Held || !marked {
                if split == Split::Take {
                    state.nodes.try_get_or_insert_with(ino, NodeState::default).map_err(|_| Errno(ENOMEM))?.splitting = true;
                }
                return Ok(state);
            }
            drop(state);
            self.mutation_wait(cost, observed, None)?;
        }
    }
    /// Admission that waits for the room which is on its way back. A refusal
    /// waits for the frozen generation, publishes the open one once, so the
    /// deletes that came before it are PENDING, and then, if what is PENDING
    /// covers what is short, waits for the commit that makes it FREE. After
    /// that the volume is full, ENOSPC, at the price a request has on the
    /// installed trees (`SCRATCH_WAITS`), unless a cut in batches still gives
    /// some back, or this change gives back what it takes and others like it
    /// hold the room and go on ending. A signal that ends the process ends the
    /// wait at the next commit.
    /// Reserve and validate again under the new lock: publication can change
    /// COW estimates, and another caller can change names, ownership or
    /// append offsets while the lock is dropped (E24 ledger 379(2), 509(n)).
    fn reserve_with_pressure<'a, T>(
        &'a self,
        cost: CostOp,
        mut state: MountGuard<'a, MountState<W>>,
        mut admit: impl FnMut() -> Result<MountGuard<'a, MountState<W>>, Errno>,
        mut reserve: impl FnMut(&mut MountState<W>) -> Result<T, AdmissionError>,
    ) -> Result<(MountGuard<'a, MountState<W>>, T), Errno> {
        #[cfg(test)]
        let mut admission = measurement::Admission::new();
        let create = matches!(cost, CostOp::Create);
        let mut readmit = || {
            if super::commit_signal::process_ends() {
                return Err(Errno(EINTR));
            }
            if create {
                // The entry lock already gave this create its replay share.
                // Both the scratch view and the materialized view admit edits.
                // A front-end create may have landed while this one waited
                // unlocked, and the tree edit needs it settled, as at entry
                // (#3618 review).
                #[cfg(test)]
                measurement::create_readmitting();
                let _wait = self.inner.costs.span(cost, CostPhase::Wait);
                self.front_settled(self.inner.state.lock_interruptible()?)
            } else {
                admit()
            }
        };
        // The generation this caller waits for, and whether that one makes
        // FREE what was PENDING rather than publishes what was open.
        let mut limit: Option<(u64, bool)> = None;
        // The generation from which a refusal decides whatever is under way.
        let mut views_end = None;
        // The room, and the grants that had ended, when it last had to wait.
        let (mut held, mut ended) = (0, 0);
        loop {
            state.admits(cost)?;
            state.protect_edit()?;
            let result = {
                let _reservation = self.inner.costs.span(cost, CostPhase::Reservation);
                #[cfg(test)]
                let busy = create && measurement::create_busy();
                #[cfg(not(test))]
                let busy = false;
                if busy { Err(AdmissionError::ReleaseViewBusy) } else { reserve(&mut state) }
            };
            #[cfg(test)]
            admission.attempt(result.as_ref().err().map(|error| error.errno().0));
            let denial = match result {
                Ok(grant) => return Ok((state, grant)),
                Err(AdmissionError::Denied(denial)) => denial,
                Err(AdmissionError::ReleaseViewBusy) => {
                    // A release needs real FREE placement. Wait for the
                    // frozen cut, help materialize its replay, or drain open
                    // dirty data, then revalidate the whole operation.
                    let observed = self.inner.signal.epoch();
                    let pending = state.pending.is_some();
                    // A replay the worker holds is not a holder's to help
                    // with (design 6.1): wait for its swap instead.
                    let can_replay = state.replaying() && !state.replay_away && memory::ready(state.memory_wait);
                    drop(state);
                    if self.is_worker() {
                        self.inner.worker_deferred.store(true, Ordering::Release);
                        return Err(Errno(EAGAIN));
                    }
                    #[cfg(feature = "profile")]
                    let site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::ReleaseBusy);
                    if pending {
                        self.mutation_wait(cost, observed, None)?;
                    } else if !can_replay {
                        self.await_publication(cost, observed)?;
                    }
                    #[cfg(feature = "profile")]
                    drop(site);
                    state = readmit()?;
                    continue;
                }
                Err(AdmissionError::Other(error)) => {
                    if error == Errno(ENOSPC) {
                        self.note_refusal(&state, cost, state.durable.generation, None);
                    }
                    return Err(error);
                }
            };
            if self.inner.stopping.full.load(Ordering::Acquire)
                && self.inner.stopping.thread.load(Ordering::Acquire) == thread_token() {
                return Err(Errno(ENOSPC));
            }
            let generation = state.durable.generation;
            let waits_for_view = generation < *views_end.get_or_insert(generation.saturating_add(SCRATCH_WAITS));
            if state.pending.is_some() && waits_for_view {
                // A frozen generation's releases and grants settle only at its
                // install. Wait for it before fixing this refusal's bound, and
                // ask for no other until then: the worker would begin that one
                // before this request can look at trees without a view.
                self.note_refusal(&state, cost, state.durable.generation.saturating_add(1), Some(denial));
                let observed = self.inner.signal.epoch();
                drop(state);
                if self.is_worker() {
                    // That install is this worker's own to make, in its loop.
                    self.inner.worker_deferred.store(true, Ordering::Release);
                    return Err(Errno(EAGAIN));
                }
                {
                    #[cfg(feature = "profile")]
                    let _site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::Space);
                    self.mutation_wait(cost, observed, None)?;
                }
                state = readmit()?;
                continue;
            }
            let last = {
                let _reservation = self.inner.costs.span(cost, CostPhase::Reservation);
                let next = generation.checked_add(1).ok_or(Errno(ENOSPC))?;
                match limit {
                    Some((last, _)) if generation < last => last,
                    // Not the price that decides.
                    _ if state.files.log.is_some() && waits_for_view => next,
                    // The open generation holds grants, and deletes whose
                    // blocks no commit counts yet (#3064).
                    None if !state.fresh || !state.grants.is_empty() => {
                        limit = Some((next, false));
                        next
                    }
                    passed => {
                        let pending = state.durable_pending.ok_or(Errno(EIO))?;
                        let coming = pending.returning(self.inner.mounted_root.device.reuse_bound());
                        // What the open generation was granted and does not use
                        // is back at its commit, but for the cleanup service's.
                        let granted = if denial.gives_back { denial.charged - denial.service }
                            else { state.grants.blocks - state.grants.service };
                        let room = state.durable.free_blocks.saturating_add(coming);
                        let promoted = passed.is_some_and(|(_, promoted)| promoted);
                        let hope = match promoted {
                            false => granted.saturating_add(coming),
                            true if denial.gives_back && denial.ended != ended => granted,
                            true => 0,
                        };
                        let cutting = state.files.has_service_work() && room > held;
                        if !cutting && (hope == 0 || denial.short > hope) {
                            self.note_refusal(&state, cost, generation, Some(denial));
                            return Err(Errno(ENOSPC));
                        }
                        (held, ended) = (room, denial.ended);
                        // A6 bounds release generations by this superblock's
                        // generation, including the detached publication's view.
                        // An already eligible range still needs a publication to
                        // enter durable.free_blocks, which admission uses (design 2.5).
                        let promotion = pending.promotion_generation().map_err(|_| Errno(EIO))?.unwrap_or(next);
                        if promotion > generation.saturating_add(2) { return Err(Errno(EIO)); }
                        let last = promotion.max(next);
                        limit = Some((last, true));
                        last
                    }
                }
            };
            self.note_refusal(&state, cost, last, Some(denial));
            let observed = self.inner.signal.epoch();
            // The worker can finish a backlog without spending another
            // create replay share or waiting on a mapping held by this caller.
            // Writeback still publishes directly: the worker can be its caller.
            if create && (state.replaying() || !state.refresh.is_empty()) {
                let waiter = state.committer.as_mut().ok_or(Errno(EIO))?
                    .try_waiter(|receipt| Arc::try_new(receipt).ok()).ok_or(Errno(ENOMEM))?;
                #[cfg(test)]
                let requested = !state.reservation_pressure;
                state.reservation_pressure = true;
                drop(state);
                let signal = &self.inner.signal;
                signal.worker.wake();
                #[cfg(feature = "profile")]
                let _site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::Space);
                loop {
                    let observed = signal.epoch();
                    if let Some(result) = waiter.result() {
                        result.map_err(|_| Errno(EIO))?;
                        break;
                    }
                    #[cfg(not(test))]
                    if !signal.started.load(Ordering::Acquire) { return Err(Errno(EIO)); }
                    self.mutation_wait(cost, observed, None)?;
                }
                #[cfg(test)]
                if requested { admission.pressure(true); }
                state = readmit()?;
                continue;
            }
            // A racing install may introduce a backlog. Stop the inline
            // attempt at that generation and revalidate admission first.
            let through = if create { state.durable.generation + 1 } else { last };
            if !self.is_worker() {
                // A foreground caller asks the worker for the publication and
                // parks on commit progress with no lock held (design 7.3).
                #[cfg(test)]
                let requested = !state.reservation_pressure;
                state.reservation_pressure = true;
                drop(state);
                {
                    #[cfg(feature = "profile")]
                    let _site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::Space);
                    self.await_publication(cost, observed)?;
                }
                #[cfg(test)]
                admission.pressure(requested);
                state = readmit()?;
                continue;
            }
            drop(state);
            // Do not service mappings recursively: a mapping writer can be the
            // caller. Detached publication and its wait hold no mount lock.
            let published = {
                let _publication = self.inner.costs.span(cost, CostPhase::Publication);
                self.commit_generation_up_to(monotonic_ns(), through, true)?
            };
            #[cfg(test)]
            admission.pressure(published);
            if !published {
                // Another publisher owns the detached generation: the worker
                // returns to its loop rather than park (design 7.3).
                self.inner.worker_deferred.store(true, Ordering::Release);
                return Err(Errno(EAGAIN));
            }
            state = readmit()?;
        }
    }
    /// E24 coordinator 621(y2): record the denial using the installed
    /// summary and the ledger snapshot taken at the admission decision.
    fn note_refusal(
        &self, state: &MountState<W>, cost: CostOp, release_generation: u64,
        denial: Option<DeniedGrant>,
    ) {
        let sb = &state.durable;
        if !self.inner.costs.refusal_wanted(sb.generation) {
            return;
        }
        let grants_next = state.grants.blocks;
        self.inner.costs.refusal(cost, &mutation_cost::Refusal {
            generation: sb.generation,
            release_generation,
            free: sb.free_blocks,
            reserve: sb.global_reserve,
            pending: state.durable_pending.and_then(PendingSummary::census),
            accounting: denial.map(|d| (d.charged.saturating_sub(grants_next), d.request)),
            grants_next,
        });
    }
    /// Finish `ino`'s pending trim before a change takes the file to `end`,
    /// past the size its TRIM item records (DEV-97(3)): the extents still to
    /// trim would otherwise come back into the file. Each batch is its own
    /// unit, with its own grant and replay record. A refusal returns before
    /// the change, with the batches already run kept. A retry admits
    /// `incoming`, the bytes the caller's change was admitted for, so the
    /// change keeps the charge for the pages it dirties (#3384 review).
    fn finish_trim<'a>(
        &'a self,
        cost: CostOp,
        mut state: MountGuard<'a, MountState<W>>,
        ino: u64,
        end: u64,
        split: Split,
        incoming: u64,
    ) -> Result<MountGuard<'a, MountState<W>>, Errno> {
        while let Some(recorded) = state.files.pending_trim(ino).filter(|&recorded| end > recorded) {
            // A write holds the raw lock (`mutation_admission_lock`), and the
            // batch edits the tree: settle the front end first (#3618 review).
            state = self.front_settled(state)?;
            let (mut next, grant) = self.reserve_with_pressure(
                cost, state, || self.admit_data(ino, incoming, split, cost), |state| {
                    state.root_change(ino, &self.inner.root_frozen)?;
                    state.reserve_trim_batch(ino, recorded)
                })?;
            if next.files.front_pending() && !self.is_worker() {
                // A front-end change landed while the reservation waited
                // unlocked: settle it before this batch's edit.
                next.reservations.release(grant);
                state = next;
                continue;
            }
            let _edit = self.inner.costs.span(cost, CostPhase::Edit);
            let result = next.files.trim_step(ino);
            next.finish_metadata(&[ino], grant, result)?;
            state = next;
        }
        Ok(state)
    }
    /// Write `bytes` under one admission. The caller admitted them.
    /// `check_flags` asks whether the inode's flags allow a write at `req.at`:
    /// true for a write's first part, which answers for the whole write. Its
    /// other parts have an offset even where it appends, and fallocate(2) has
    /// a rule of its own, which its caller checks.
    fn write_part(
        &self,
        cost: CostOp,
        state: MountGuard<'_, MountState<W>>,
        node: &VNode,
        req: WriteReq,
        bytes: WriteBytes<'_>,
        keep_size: bool,
        check_flags: bool,
    ) -> Result<WriteResult, WriteError> {
        let split = if state.nodes.get(&node.ino).is_some_and(|n| n.splitting) {
            Split::Held
        } else { Split::No };
        let mut staged = Staged::default();
        let mut admitted = state;
        // A write that has no room as a whole takes the part that has.
        let mut partly = false;
        loop {
        // An append, or a write that ends past a pending trim's recorded
        // size, finishes the trim first (DEV-97(3)). The file-size limit
        // comes first: a write that starts at it is refused for the limit,
        // so the caller raises SIGXFSZ, and one that crosses it ends there
        // (review M8).
        if !bytes.is_empty() {
            let start = match req.at {
                WriteAt::Offset(offset) => offset,
                at => at.offset(admitted.regular(node.ino)?.size)?,
            };
            if req.limit == u64::MAX || start < req.limit {
                let end = start.saturating_add(bytes.len() as u64).min(req.limit);
                admitted = self.finish_trim(cost, admitted, node.ino, end, split, touched_bytes(bytes.len()))?;
            }
        }
        let reserved = self.reserve_with_pressure(
            cost, admitted,
            || self.admit_data(node.ino, touched_bytes(bytes.len()), split, cost),
            |state| {
                let mut most = bytes.len() as u64;
                loop {
                let mut inode = state.regular(node.ino)?;
                if check_flags {
                    crate::fs::attrs::inode_flags::may_write(inode.flags, !matches!(req.at, WriteAt::Offset(_)))
                        .map_err(Errno)?;
                }
                let old_size = inode.size;
                let offset = req.at.offset(inode.size)?;
                if bytes.is_empty() || (req.limit != u64::MAX && offset >= req.limit) {
                    return Ok(((inode, old_size), offset, 0, None, None, None));
                }
                let length = (req.limit - offset).min(most) as usize;
                let end = offset.checked_add(length as u64)
                    .filter(|end| *end <= (1 << 63) - 4096).ok_or(Errno(EFBIG))?;
                let (grant, before, prepared) = if length == 0 { (None, None, None) } else {
                    // The inode record follows the page edit: reserve it, and
                    // read the inode its replay record compares against, first.
                    state.root_change(node.ino, &self.inner.root_frozen)?;
                    state.files.make_room(1).map_err(errno)?;
                    let before = state.files.replay_before(node.ino).map_err(errno)?;
                    let first_data = inode.size == 0 && inode.nblocks == 0;
                    // The inode this write stores, and its tree edit planned
                    // and reserved, before any page changes (review C2).
                    if !keep_size { inode.size = inode.size.max(end); }
                    inode.mtime = now();
                    inode.ctime = inode.mtime;
                    if req.clear_setid {
                        inode.mode &= !content_privilege(inode.mode);
                    }
                    let prepared = state.files.prepare_inode(node.ino, inode).map_err(errno)?;
                    let grant = match state.reserve_write(node.ino, offset, length, first_data) {
                        Err(AdmissionError::Denied(denied)) if partly => {
                            // What the refusal leaves room for, or half of it. It
                            // ends where a node could begin: what is free is
                            // counted in the ranges that hold one.
                            let unit = 4 * BLOCK_SIZE as u64;
                            let short = denied.short.saturating_mul(BLOCK_SIZE as u64);
                            let fits = (length as u64).saturating_sub(short).max(length as u64 / 2);
                            let end = (offset + fits) / unit * unit;
                            if end <= offset { return Err(AdmissionError::Denied(denied)); }
                            most = end - offset;
                            continue;
                        }
                        grant => grant?,
                    };
                    (Some(grant), before, Some(prepared))
                };
                return Ok(((inode, old_size), offset, length, grant, before, prepared));
                }
            },
        );
        let (mut state, ((inode, old_size), offset, length, grant, before, prepared)) = match reserved {
            Err(Errno(ENOSPC)) if !partly && bytes.len() > BLOCK_SIZE => {
                partly = true;
                admitted = self.admit_data(node.ino, touched_bytes(bytes.len()), split, cost)?;
                continue;
            }
            reserved => reserved?,
        };
        let _edit = self.inner.costs.span(cost, CostPhase::Edit);
        let Some(grant) = grant else {
            return if bytes.is_empty() {
                Ok(WriteResult { offset, bytes: 0, limited: false })
            } else { Err(WriteError::FileSizeLimit) };
        };
        // The host's isolated retry fixture predates the overlay. Ordinary
        // exact writes use legacy grants and preparation, including on an
        // overlay mount whose queued prefix has already drained.
        #[cfg(test)]
        let credits = if let Some(deferred) = state.deferred.as_ref().filter(|_| state.overlay.is_none()) {
            if deferred.credits.is_some() || !state.files.supports_funded_checkpoint()
                || state.durable.space_root.level != 0 || state.files.root_pointer().level != 0
                || offset % BLOCK_SIZE as u64 + length as u64 > BLOCK_SIZE as u64
            {
                state.reservations.release(grant.grant);
                return Err(Errno(ENOSPC).into());
            }
            match Deferred::fund() {
                Ok(credits) => Some(credits),
                Err(error) => {
                    state.reservations.release(grant.grant);
                    return Err(error.into());
                }
            }
        } else { None };
        // Bound holes need frames before file bytes change. Preparation can
        // allocate; completing a published write only copies into those frames.
        if node.map.prepare_write(offset, length).is_err() {
            state.reservations.release(grant.grant);
            return Err(Errno(ENOMEM).into());
        }
        // The write goes through the page cache (docs/plans/e3-page-cache.md
        // 7.2, 11.1; E3-8): every page, frame, tree node and dirty-map entry
        // its publication takes is prepared here, and the frozen generation's
        // copies of frames it shares, before any page changes. A page the
        // write only partly covers below the old EOF starts from its current
        // bytes: this generation's, the frozen one's, else the open view's.
        // claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_write_refused_a_frame_keeps_the_earlier_write.
        let block = BLOCK_SIZE as u64;
        let (first, last) = (offset / block, (offset + length as u64).div_ceil(block));
        let end = offset + length as u64;
        let partial = |index: u64| {
            let (start, stop) = (index * block, (index + 1) * block);
            start < old_size && (offset > start || end < stop)
        };
        #[cfg(any(test, feature = "profile"))]
        let pages_stage = self.inner.costs.span(cost, CostPhase::WritePages);
        let result = self.edit_pages(&mut state, node.ino, "write-read-metadata", &mut staged, |open, read| {
            open.cache.get_or_insert_with(|| node.map.downgrade());
            let pages = &open.pages;
            let write = node.map.prepare_cache_write(first, last, partial, |index, page| match pages.get(index) {
                Some(old) => {
                    page.copy_from_slice(old);
                    Ok(())
                }
                None => read(index * block, page),
            })?;
            open.pages.reserve_shares(first, write.len())?;
            Ok(write)
        });
        let result = result.and_then(|mut write| {
            if let Some(frozen) = state.pending.as_ref().and_then(|pages| pages.nodes.get(&node.ino)) {
                for index in first..last {
                    let shares = frozen.pages.frame(index)
                        .is_some_and(|slot| write.frame_at(index).is_some_and(|frame| slot.is(frame)));
                    if shares {
                        write.reserve_copy(index)?;
                    }
                }
            }
            Ok(write)
        });
        if staged.needs_io() {
            // No page changed; the grant goes back with the refusal.
            let _ = state.finish_data(node.ino, grant, result.map(|_| ()));
            self.stage(state, &mut staged)?;
            admitted = self.admit_data(node.ino, touched_bytes(bytes.len()), split, cost)?;
            continue;
        }
        let mut write = match result {
            Ok(write) => write,
            Err(error) => {
                state.finish_data(node.ino, grant, Err(error))?;
                return Err(Errno(EIO).into());
            }
        };
        #[cfg(any(test, feature = "profile"))]
        drop(pages_stage);
        #[cfg(any(test, feature = "profile"))]
        let inode_stage = self.inner.costs.span(cost, CostPhase::WriteInode);
        state.finish_data(node.ino, grant, Ok(()))?;
        #[cfg(test)]
        if let Some(credits) = credits {
            state.deferred.as_mut().expect("funded deferred mount").credits = Some(credits);
        }
        let open_generation = state.open_generation();
        let prepared = prepared.ok_or(Errno(EIO))?;
        let sizing = node.sizing();
        match state.files.put_prepared_inode(node.ino, before, inode, prepared) {
            Err(error) => {
                // The pages already hold the new bytes and no step undoes
                // that edit, so the inode edit's failure fails the mount. Its
                // memory was reserved above, so this is a storage failure or
                // a case planning missed.
                state.fail("write-inode", Errno(EIO));
                let _ = state.edited::<()>(&[node.ino], Err(error));
                drop(sizing);
                node.map.invalidate(offset, length as u64);
                return Err(Errno(EIO).into());
            }
            Ok(()) => {
                state.fresh = false;
                // This data write changes one inode. Keep its known result
                // instead of rereading the unrelated live VNodes (#3040).
                state.inodes.insert(node.ino, inode);
                sizing.publish(inode.size);
                *node.times.lock() = attributes(node.ino, inode)?.times;
                // No worker wake: admission already woke it if this write
                // brought the generation to its `background` share, and a
                // write makes no other freeze condition true (DEV-130(2)).
            }
        }
        #[cfg(any(test, feature = "profile"))]
        drop(inode_stage);
        #[cfg(any(test, feature = "profile"))]
        let copy_stage = self.inner.costs.span(cost, CostPhase::WriteCopy);
        // The frozen generation keeps its bytes for the frames this write
        // shares with it (11.2), before the EOF transition or the write
        // changes them.
        if let Some(frozen) = state.pending.as_ref().and_then(|pages| pages.nodes.get(&node.ino)) {
            for index in first..last {
                if let Some(slot) = frozen.pages.frame(index) {
                    write.give_copy(index, slot);
                }
            }
        }
        // Growth clears the old EOF tail before the new bytes are copied.
        drop(sizing);
        let written = write.publish(&node.map, open_generation, |index, page| {
            let (start, stop) = ((index * block).max(offset), ((index + 1) * block).min(end));
            bytes.copy_to(
                (start - offset) as usize,
                &mut page[(start - index * block) as usize..(stop - index * block) as usize],
            );
        });
        #[cfg(test)]
        measurement::part_copied();
        state.share_pages(node.ino, written);
        if keep_size && end > inode.size {
            let open = state.dirty.get_mut(&node.ino).expect("just shared pages");
            open.allocated_end = open.allocated_end.max(end);
            // Journal DATA records stop at EOF. Use a checkpoint for this cut.
            if let Some(records) = state.files.journal.as_mut() { records.refused = true; }
        }
        #[cfg(any(test, feature = "profile"))]
        drop(copy_stage);
        #[cfg(any(test, feature = "profile"))]
        let _attrs_stage = self.inner.costs.span(cost, CostPhase::WriteAttrs);
        let snapshot = if self.pathname_cache(node.ino).is_some() && state.publication_trim != Some(node.ino) {
            node.pin::<NodePin<W>>().and_then(|pin| {
                let touch = TouchVersion::capture(pin.touched.clone());
                if pin.touched.pending() || pin.touched.pending_frozen(open_generation - 1) {
                    return None;
                }
                let mut inode = inode;
                inode.nblocks = state.blocks_at_hand(node.ino, Some(node), &inode)?;
                let value = attributes(node.ino, inode).ok()?;
                Some(AttrSnapshot { value, touch: Some(touch), cacheable: true })
            })
        } else {
            None
        };
        state.path_cache.replace_attrs(node.ino, snapshot);
        // A store through a mapping since the count retired the older attributes.
        if node.map.has_dirty() {
            state.path_cache.invalidate_attrs(node.ino);
        }
        self.inner.costs.record_write(length);
        return Ok(WriteResult {
            offset,
            bytes: length,
            limited: length < bytes.len() && length as u64 == req.limit - offset,
        });
        }
    }
    /// The most bytes one write admits at a time (N2, docs/plans/
    /// e3-page-cache.md 11.5a): half of `limit`, so one part fills while the
    /// generation holding the previous part is published. At least a page.
    fn write_part_bytes(&self) -> usize {
        // A kernel mount charges the one pool; a host check's mount has
        // its own unless the check shares one.
        #[cfg(not(test))]
        let pages = DirtyPool::kernel().limits().part_pages();
        #[cfg(test)]
        let pages = self.inner.write_pool.lock().limits().part_pages();
        usize::try_from(pages.saturating_mul(BLOCK_SIZE as u64)).unwrap_or(usize::MAX)
    }
    /// N2, 11.5a: admit a call part by part so its dirty pages stay inside
    /// the limit, holding the file's mark from the first part to the last.
    /// The crash boundary is the part.
    fn write_split(&self, node: &VNode, req: WriteReq, bytes: WriteBytes<'_>, part: usize) -> Result<WriteResult, WriteError> {
        let first = self.admit_data(node.ino, touched_bytes(part.min(bytes.len())), Split::Take, CostOp::Write)?;
        let result = self.write_parts(first, node, req, bytes, part);
        let mut state = self.mutation_lock(CostOp::Write);
        if let Some(entry) = state.nodes.get_mut(&node.ino) {
            entry.splitting = false;
        }
        self.inner.signal.wake_waiters();
        result
    }
    /// The parts after the first, which `first` admitted with the mark set,
    /// each at most `part_bytes`. An error after some bytes are written
    /// returns those bytes, as write(2) reports a partial transfer.
    fn write_parts(
        &self,
        first: MountGuard<'_, MountState<W>>,
        node: &VNode,
        req: WriteReq,
        bytes: WriteBytes<'_>,
        part_bytes: usize,
    ) -> Result<WriteResult, WriteError> {
        let mut state = Some(first);
        let mut part = req;
        let mut start = None;
        let mut done = 0;
        loop {
            let end = (done + part_bytes).min(bytes.len());
            let written = match state.take() {
                Some(guard) => Ok(guard),
                None => self
                    .admit_data(node.ino, touched_bytes(end - done), Split::Held, CostOp::Write)
                    .map_err(WriteError::from),
            }
            .and_then(|guard| self.write_part(CostOp::Write, guard, node, part, bytes.slice(done..end), false, start.is_none()));
            let written = match (written, start) {
                (Ok(written), _) => written,
                (Err(error), None) => return Err(error),
                (Err(_), Some(offset)) => {
                    return Ok(WriteResult { offset, bytes: done, limited: false });
                }
            };
            let offset = *start.get_or_insert(written.offset);
            done += written.bytes;
            if written.limited || done == bytes.len() {
                return Ok(WriteResult { offset, bytes: done, limited: written.limited });
            }
            part.at = WriteAt::Offset(written.offset + written.bytes as u64);
            #[cfg(test)]
            measurement::write_part_done();
        }
    }
    /// One commit-worker pass. Preparation and opening G+1 are serialized;
    /// device publication and completion waits hold no mount lock.
    fn commit_due(&self, now_ns: u64) -> Result<bool, Errno> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _stage = crate::profile::Stage::enter(crate::profile::TAG_CHECKPOINT);
        preemption_point();
        // A VNode's last release left its cache dirty (`NodePin`): take the
        // queued node notifications, so its cache can leave the index. A
        // share that leaves more queued asks for another pass; a refused one
        // is retried at the next.
        if self.inner.signal.released.swap(false, Ordering::AcqRel) {
            let mut state = self.inner.state.lock();
            let drained = state.retain_open();
            if drained.is_err() || !state.retained_events.is_empty() {
                self.inner.signal.released.store(true, Ordering::Release);
                if drained.is_ok() {
                    self.inner.signal.worker.wake();
                }
            }
        }
        let (retry_ns, reservation_pressure, stops, serve) = {
            let mut state = self.inner.state.lock();
            // A charge a refused write took and did not publish ends here
            // (docs/plans/e3-page-cache.md 11.5).
            state.settle_dirty(false);
            if state.damaged.is_some() && !state.failed {
                drop(state);
                return self.write_out(now_ns);
            }
            // Mapped stores staged now would cost a snapshot request its round
            // (`hold_writers`). They wait for its end, unless memory is short.
            let serve = !self.inner.freeze.is_paused() || state.memory_wait.is_some();
            (state.mapping_retry_ns, state.reservation_pressure && !state.publication_blocked(), state.stops, serve)
        };
        if reservation_pressure && self.commit_generation(now_ns)? {
            return Ok(true);
        }
        if serve && now_ns >= retry_ns && self.inner.signal.mappings.swap(false, Ordering::AcqRel) {
            match self.service_mappings(now_ns) {
                Ok(worked) => return Ok(worked),
                Err(error) => {
                    let mut state = self.inner.state.lock();
                    // A file of this pass is damaged. The others go on.
                    if state.damaged.is_some() && !state.failed {
                        drop(state);
                        return self.write_out(now_ns);
                    }
                    // Shutdown can close admission while a service snapshot is in
                    // flight. Its own staged generation owns that final barrier.
                    // One that was refused has opened it again by now, and the
                    // mappings are still this worker's to write.
                    let deferred = error == Errno(EAGAIN)
                        && self.inner.worker_deferred.swap(false, Ordering::AcqRel)
                        || error == Errno(EROFS) && !state.failed && state.stops != stops;
                    // A read was refused, or its wait for its turn ended.
                    let refused = matches!(error, Errno(EINTR | EAGAIN | ETIMEDOUT));
                    if error == Errno(ENOMEM) || error == Errno(ENOSPC) || deferred || refused {
                        // Keep dirty custody. Defer ENOSPC to the next interval.
                        // Pressure publication wakes this worker and creates new
                        // PENDING metadata even if no data space becomes available;
                        // retrying on that wake would force commits indefinitely.
                        if error == Errno(ENOSPC) || (refused && !deferred) {
                            state.mapping_retry_ns = now_ns.saturating_add(COMMIT_INTERVAL_NS);
                        }
                        self.inner.signal.mappings.store(true, Ordering::Release);
                    } else if !state.closed || state.failed {
                        // One file's stores cannot go out: the rest of its last
                        // block is bad, say. What the other files hold can.
                        if state.writes_out_first("service-mappings") {
                            drop(state);
                            return self.write_out(now_ns);
                        }
                        state.fail("service-mappings", error);
                        return Err(error);
                    }
                }
            }
        }
        self.commit_generation(now_ns)
    }
    /// The last publication of a damaged mount: everything that waits for one,
    /// the stores through mappings included, and then the mount fails. A pass
    /// that cannot finish, because another publication is under way or memory
    /// is short, leaves the rest to the next one.
    #[inline(never)]
    fn write_out(&self, now_ns: u64) -> Result<bool, Errno> {
        // A generation that waits for memory comes first. It holds space that
        // the stores can need, and only this worker installs it.
        if self.inner.state.lock().parked.is_some() {
            self.commit_generation_up_to(now_ns, u64::MAX, true)?;
        }
        let staged = self.stage_what_can_be();
        self.inner.worker_deferred.store(false, Ordering::Release);
        let nodes = match staged {
            Err(Errno(ENOMEM)) => return Err(Errno(ENOMEM)),
            // A publication, or the replay after one, is in the stores' way.
            Err(Errno(EAGAIN)) => return self.commit_generation_up_to(now_ns, u64::MAX, true),
            Err(_) => return Ok(false),
            Ok(nodes) => nodes,
        };
        let target = {
            let state = self.inner.state.lock();
            if state.unpublished() { state.open_generation() } else { state.durable.generation }
        };
        let result = self.commit_generation_up_to(now_ns, target, true);
        let mut state = self.inner.state.lock();
        if state.failed {
            return Err(Errno(EIO));
        }
        if state.durable.generation < target {
            match result {
                Err(Errno(ENOMEM)) => return result,
                Ok(_) => return Ok(false),
                Err(_) => (),
            }
        }
        // The files whose stores are on the disk have no error to report.
        for node in &nodes {
            node.map.complete_writeback_through(0, u64::MAX, state.durable.generation);
        }
        let branch = state.damaged.unwrap_or("observed-metadata");
        state.fail(branch, Errno(EIO));
        Ok(true)
    }
    /// Stage the dirty pages of each mapping, but not those that the damage or
    /// a lack of space refuses. Memory or another publication can end this
    /// early, for a later pass. Returns the files.
    fn stage_what_can_be(&self) -> Result<Vec<Arc<VNode>>, Errno> {
        // Each refused page can cost a read that the disk retries for long. A
        // file with this many in a row is given up.
        const REFUSALS: usize = 64;
        let mut nodes = self.mapped_nodes(core::convert::identity)?;
        nodes.retain(|node| node.map.has_dirty());
        if nodes.is_empty() {
            return Ok(nodes);
        }
        let mut buffer = crate::memory::file_map::writeback_buffer().map_err(|_| Errno(ENOMEM))?;
        let sync = crate::memory::file_map::SyncMaps::new(&nodes);
        let mut stage = |node: &VNode, first, last| {
            match crate::memory::file_map::stage_range_with_buffer(node, first, last, &mut buffer) {
                Err(error @ Errno(ENOMEM | EAGAIN)) => Err(error),
                staged => Ok(staged.is_ok()),
            }
        };
        for node in &nodes {
            if stage(node, 0, u64::MAX)? {
                continue;
            }
            let (mut next, mut refused) = (0, 0);
            while let Some(page) = node.map.dirty_indexes(next, u64::MAX).next() {
                next = page + 1;
                if node.map.unstaged(page, next) == 0 || stage(node, page, next)? {
                    refused = 0;
                    continue;
                }
                refused += 1;
                if refused == REFUSALS {
                    break;
                }
            }
        }
        drop(sync);
        Ok(nodes)
    }
    /// Wait until a damaged mount has written out what waited, or `deadline`.
    fn await_write_out(&self, deadline: u64) {
        loop {
            let observed = self.inner.signal.epoch();
            {
                let state = self.inner.state.lock();
                if state.damaged.is_none() || state.failed || !self.inner.signal.started.load(Ordering::Acquire) {
                    return;
                }
            }
            #[cfg(test)]
            if !self.inner.host_sync_waits.load(Ordering::Acquire) {
                let _ = measurement::stand_in(self);
            }
            if monotonic_ns() >= deadline || self.mutation_wait(CostOp::Fsync, observed, Some(deadline)).is_err() {
                return;
            }
        }
    }
    fn service_mappings(&self, now_ns: u64) -> Result<bool, Errno> {
        self.inner.mapping_passes.fetch_add(1, Ordering::Relaxed);
        // A publication owns copies of staged bytes. Holding a whole
        // snapshot of VNodes across that I/O would keep even closed orphans
        // and their cache pages alive until the publication returns.
        let handles = self.mapped_nodes(|node| Arc::downgrade(&node))?;
        let mut budget = crate::memory::file_map::EVICT_BUDGET;
        let (blocked, parked) = {
            let state = self.inner.state.lock();
            (state.publication_blocked(), state.parked.is_some())
        };
        if parked {
            // A generation waits for memory, and holds space that stores can
            // need. This pass resumes it, and the next one stages the stores.
            self.inner.signal.mappings.store(true, Ordering::Release);
        }
        // While a foreign publication blocks staging, a retry can spend the
        // whole pass on frozen receipts. Give ready clean pages first use of
        // the budget in that case.
        let mut clean_left = blocked && self.retire_mappings(&handles, &mut budget);
        let mut more = false;
        let mut staged = Vec::new();
        staged.try_reserve(handles.len().min(budget)).map_err(|_| Errno(ENOMEM))?;
        for (index, handle) in handles.iter().enumerate() {
            preemption_point();
            if parked { break; }
            let Some(node) = handle.upgrade() else { continue };
            if !self.inner.state.lock().failed {
                let result = node.map.service_writeback_with(&node, &mut budget, |first, last, generation| {
                    staged.push((index, first, last));
                    if let Some(generation) = generation {
                        let state = self.inner.state.lock();
                        if generation == state.open_generation() {
                            cause_count(cause::RQ_PUBLISH, 1);
                            self.inner.signal.requested.store(true, Ordering::Release);
                        }
                    }
                    Ok(())
                });
                match result {
                    Ok(pending) => more |= pending,
                    Err(error) => {
                        // Earlier snapshots advanced their cursors but have no
                        // durable receipt yet. Keep them eligible for retry.
                        for &(index, _, _) in &staged {
                            if let Some(node) = handles[index].upgrade() {
                                node.map.request_writeback();
                            }
                        }
                        return Err(error);
                    }
                }
            }
        }
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::MappingsStaged);
        if !blocked {
            clean_left = self.retire_mappings(&handles, &mut budget);
        }
        // Keep the request visible while this pass publishes, including when
        // staging used the budget and eviction has yet to retire any pages.
        if clean_left {
            self.request_eviction();
        }
        // E24 ledger 558(x4): the pass joins its mapping snapshots into one
        // generation. Complete their dirty custody only after that barrier;
        // commit_due must not publish a second generation after this returns.
        let worked = if self.inner.state.lock().failed { false }
            else { self.commit_generation(now_ns)? };
        let mut deferred = false;
        for (index, first, last) in staged {
            preemption_point();
            if let Some(node) = handles[index].upgrade() {
                deferred |= self.complete_mapping(&node, first, last);
            }
        }
        let more_clean = self.retire_mappings(&handles, &mut budget);
        // Dirty receipts wait for the publication, but ready clean work can
        // make progress even before that publication installs.
        if more_clean || (more && !deferred) { self.request_eviction(); }
        if self.inner.state.lock().failed { Err(Errno(EIO)) } else { Ok(worked) }
    }
    fn retire_mappings(&self, handles: &[Weak<VNode>], budget: &mut usize) -> bool {
        let mut more = false;
        for handle in handles {
            preemption_point();
            if let Some(node) = handle.upgrade() {
                more |= self.retire_mapping(&node, budget);
            }
        }
        more
    }
    fn retire_mapping(&self, node: &Arc<VNode>, budget: &mut usize) -> bool {
        let mut more = false;
        // Population and mutation take the mount lock before MapState.
        let mut state = self.inner.state.lock();
        if state.failed {
            if let Some(entry) = state.nodes.get_mut(&node.ino) {
                let internal = 1 + usize::from(entry.mapped.is_some());
                if Arc::strong_count(node) == internal {
                    // No descriptor or binding can observe these pages.
                    // Failed storage cannot write them back; retire them
                    // under the ordinary page budget, reporting EIO below.
                    more |= node.map.discard_unobserved(budget);
                } else if node.map.eviction_pending() || node.map.unbound() {
                    // External handles now own the cache lifetime. Dropping
                    // the final descriptor must not leave a service cycle.
                    // A retaining cache's unbind requests no eviction, so
                    // the binding's absence is the signal too.
                    entry.mapped = None;
                }
            }
        }
        if node.map.eviction_pending() {
            let before = *budget;
            let clean_left = node.map.evict(budget);
            self.inner.mapping_pages_evicted.fetch_add((before - *budget) as u64, Ordering::Relaxed);
            if clean_left && !node.map.eviction_pending() {
                self.inner.mapping_requests_dropped.fetch_add(1, Ordering::Relaxed);
            }
            more |= clean_left;
        }
        // Clean pages need no service pin on a healthy mount: the cache index
        // keeps them (4.2). A failed mount discards an unobserved cache
        // whole first, since its dirty pages can never be written back.
        // claim-lint:ok: tools/breenfs-host-tests/src/metadata_failure.rs failed_mount_releases_clean_mapped_pages_after_final_unbind and failed_mount_releases_dirty_unobserved_pages_without_writeback.
        let released = if state.failed { !node.map.nonempty() } else { !node.map.needs_service() };
        if released {
            if let Some(entry) = state.nodes.get_mut(&node.ino) { entry.mapped = None; }
        }
        more
    }
    fn mapped_nodes<T>(&self, mut capture: impl FnMut(Arc<VNode>) -> T) -> Result<Vec<T>, Errno> {
        #[cfg(test)] let _phase = publication_phases::Phase::new("mappings");
        let state = self.inner.state.lock_interruptible()?;
        let mut handles = Vec::new();
        if state.closed || state.committer.is_none() {
            return Ok(handles);
        }
        handles.try_reserve(state.nodes.len()).map_err(|_| Errno(ENOMEM))?;
        for entry in state.nodes.values() {
            preemption_point();
            #[cfg(test)] publication_phases::visit(1);
            if let Some(node) = entry.vnode(state.overlay.as_deref()) {
                if entry.mapped.is_some() || node.map.has_dirty() || node.map.eviction_pending() || node.map.writeback_pending() {
                    handles.push(capture(node));
                }
            }
        }
        Ok(handles)
    }
    fn sync_mappings(&self, deadline: Option<u64>) -> Result<(), Errno> {
        self.sync_mappings_of(deadline, |_| true)
    }
    /// Write back the mappings of the files `ino` selects.
    fn sync_mappings_of(&self, deadline: Option<u64>, ino: impl Fn(u64) -> bool) -> Result<(), Errno> {
        if self.inner.state.lock_interruptible()?.failed { return Err(Errno(EIO)); }
        let mut nodes = self.mapped_nodes(core::convert::identity)?;
        nodes.retain(|node| ino(node.ino));
        // Shutdown stages snapshots without an unbounded foreground generation
        // wait; its final sync_generation below retains the supplied deadline.
        let mut buffer = if deadline.is_some() && nodes.iter().any(|n| n.map.has_dirty()) {
            crate::memory::file_map::writeback_buffer().map_err(|_| Errno(ENOMEM))?
        } else { Vec::new() };
        let _sync = crate::memory::file_map::SyncMaps::new(&nodes);
        for node in &nodes {
            if deadline.is_some_and(|limit| monotonic_ns() >= limit) {
                return Err(Errno(ETIMEDOUT));
            }
            if node.map.has_dirty() {
                if deadline.is_some() {
                    crate::memory::file_map::stage_range_with_buffer(node, 0, u64::MAX, &mut buffer)?;
                } else {
                    crate::memory::file_map::sync_range(node, 0, u64::MAX)?;
                }
            }
        }
        Ok(())
    }
    /// Stage the mapped pages at an orderly shutdown. True if the volume had
    /// no space for some, which are passed over. This ends 15 seconds before
    /// the deadline on a loop device, and 5 before it on a disk, whose time is
    /// shorter, so that the last commit has its time. On a disk the pages that
    /// are left then are passed over too. On a loop device it is
    /// ETIMEDOUT then if this call wrote some pages, so that the next can go on
    /// from there. If it only had pages refused, the next would end the same
    /// way, and a user's stores could refuse each shutdown.
    fn sync_mappings_that_fit(&self, deadline: u64) -> Result<bool, Errno> {
        let stopping = &self.inner.stopping;
        let stacked = self.inner.device.stacked();
        let commit = if stacked { 15_000_000_000 } else { 5_000_000_000 };
        stopping.deadline.store(deadline.saturating_sub(commit), Ordering::Release);
        stopping.full.store(true, Ordering::Release);
        let mut found = StopFound::default();
        let result = self.stage_in_rounds(&mut found);
        stopping.full.store(false, Ordering::Release);
        stopping.deadline.store(deadline, Ordering::Release);
        match result {
            Err(Errno(ETIMEDOUT)) if !stacked || found.full || found.refused && !found.staged => Ok(true),
            result => result.map(|()| found.full),
        }
    }
    /// Each round tries the dirty pages without a wait for space
    /// (`Stopping::full`), then waits once, for the commits that give space back.
    /// So the waits do not grow with the files or the pages. They end when three
    /// in a row have not let another page in. Overwriting the last block in use
    /// of an extent gives the extent back, so the pages that have blocks come
    /// before those in holes.
    fn stage_in_rounds(&self, found: &mut StopFound) -> Result<(), Errno> {
        const STALLED: usize = 3;
        // How many runs a round looks up the blocks of. It takes those after
        // them as they come, so that it gets to them in a second or two.
        const LOOKS: usize = 65_536;
        if self.inner.state.lock_interruptible()?.failed { return Err(Errno(EIO)); }
        let mut nodes = self.mapped_nodes(core::convert::identity)?;
        nodes.retain(|node| node.map.has_dirty());
        if nodes.is_empty() {
            return Ok(());
        }
        let mut buffer = crate::memory::file_map::writeback_buffer().map_err(|_| Errno(ENOMEM))?;
        let _sync = crate::memory::file_map::SyncMaps::new(&nodes);
        // Whether the pages have their space.
        let mut stage = |found: &mut StopFound, node: &VNode, first, last| {
            self.stop_limit()?;
            let unstaged = node.map.unstaged(first, last);
            let result = crate::memory::file_map::stage_range_with_buffer(node, first, last, &mut buffer);
            // A refused range can have got its first pages in.
            let left = if result.is_ok() { 0 } else { node.map.unstaged(first, last) };
            found.staged |= left < unstaged;
            match result {
                Err(Errno(ENOSPC)) => {
                    found.refused = true;
                    Ok(false)
                }
                staged => staged.map(|()| true),
            }
        };
        for allocated in [true, false] {
            let (mut fewest, mut stalled) = (usize::MAX, 0);
            loop {
                let (mut refused, mut wanted) = (0, None);
                let mut looks = if allocated { LOOKS } else { 0 };
                for node in &nodes {
                    let mut next = 0;
                    while let Some((first, last)) = self.dirty_run(node, next, &mut looks)? {
                        next = last;
                        if stage(found, node, first, last)? {
                            continue;
                        }
                        for index in node.map.dirty_indexes(first, last) {
                            if !stage(found, node, index, index + 1)? {
                                refused += 1;
                                wanted.get_or_insert((node, index));
                            }
                        }
                    }
                }
                let Some((node, index)) = wanted else {
                    found.full = false;
                    break;
                };
                stalled = if refused < fewest { 0 } else { stalled + 1 };
                fewest = fewest.min(refused);
                if stalled == STALLED {
                    found.full = true;
                    break;
                }
                self.inner.stopping.full.store(false, Ordering::Release);
                let waited = stage(found, node, index, index + 1);
                self.inner.stopping.full.store(true, Ordering::Release);
                waited?;
            }
        }
        Ok(())
    }
    /// The first dirty pages of `node` from page `next` on, at most 64: those
    /// that have blocks, as long as there are `looks` left, then any.
    fn dirty_run(&self, node: &VNode, mut next: u64, looks: &mut usize) -> Result<Option<(u64, u64)>, Errno> {
        const PAGES: u64 = 64;
        let block = BLOCK_SIZE as u64;
        let region = |page: u64, data: bool| {
            self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
                let mut size = state.regular(node.ino)?.size;
                if !data {
                    // The end of the run is enough: the file can go on for long.
                    size = size.min((page + PAGES) * block);
                }
                let result = state.files.seek_region(node.ino, size, page * block, data, core::iter::empty());
                state.observed(result)
            }))
        };
        while let Some(index) = node.map.dirty_indexes(next, u64::MAX).next() {
            self.stop_limit()?;
            if *looks == 0 {
                return Ok(Some((index, index + PAGES)));
            }
            *looks -= 1;
            let Some(data) = region(index, true)? else { break };
            next = data / block;
            if next <= index {
                let hole = region(index, false)?.map_or(index + 1, |end| end.div_ceil(block));
                return Ok(Some((index, hole.clamp(index + 1, index + PAGES))));
            }
        }
        Ok(None)
    }
    fn complete_mapping(&self, node: &VNode, first: u64, last: u64) -> bool {
        let state = self.inner.state.lock();
        if state.failed || !node.map.complete_writeback_through(first, last, state.durable.generation) {
            return false;
        }
        self.inner.signal.mappings.store(true, Ordering::Release);
        // Install, abandonment and leaving the sync retention window wake
        // the worker. Observe the blocker under the same lock as completion.
        if !state.publication_blocked() {
            self.inner.signal.worker.wake();
        }
        true
    }
    /// The ready write group for one publication. Its pressure callback asks
    /// this mount's worker for a commit when the cache runs short.
    fn write_group(&self) -> Result<WriteGroup, Errno> {
        let signal = self.inner.signal.clone();
        let request: Arc<dyn Fn() + Send + Sync> = Arc::try_new(move || {
            signal.pressure.store(true, Ordering::Release);
            signal.worker.wake();
        }).map_err(|_| Errno(ENOMEM))?;
        if self.inner.device.stacked() {
            // Not ready for a peer: the filesystem that holds this device's
            // file could be the one to submit it, and would wait for a write
            // to itself (docs/devices/loop-devices.md).
            return match WriteGroup::hold(self.inner.device.as_ref(), request) {
                WriteGroup::Refused => Err(Errno(ENOMEM)),
                group => Ok(group),
            };
        }
        WriteGroup::try_ready_hold(self.inner.device.clone(), request).map_err(|_| Errno(ENOMEM))
    }
    fn commit_generation(&self, now_ns: u64) -> Result<bool, Errno> {
        self.commit_generation_up_to(now_ns, u64::MAX, false)
    }
    fn commit_generation_up_to(&self, now_ns: u64, last: u64, force: bool) -> Result<bool, Errno> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _stage = crate::profile::Stage::enter(crate::profile::TAG_CHECKPOINT);
        // Swap waits for this if the area is a file here, behind a loop device
        // whose worker syncs it (docs/devices/swap.md).
        let _paging = memory::serves_swap(self.inner.id).then(crate::task::park::Paging::new);
        if !self.inner.deferred_admission.load(Ordering::Acquire) {
            return self.commit_generation_attempt(now_ns, last, force, false, None);
        }
        let workspace = {
            let state = self.inner.state.lock_interruptible()?;
            let Some(deferred) = state.deferred.as_ref() else {
                return Ok(false);
            };
            deferred.workspace.clone()
        };
        let Some(_workspace) = workspace.checkout() else { return Ok(false) };
        let (credits, protected, installed_retry, prefix) = {
            let state = self.inner.state.lock_interruptible()?;
            let parked = state.parked.as_ref().and_then(|batch| batch.credits.clone());
            let deferred = state.deferred.as_ref().expect("deferred mount");
            let prefix = self.inner.overlay.get().and_then(|readers| {
                let live = readers.live.lock();
                let record = live.queue.sealed().next().or_else(|| live.queue.open().next())
                    .map(overlay::Queued::attempt);
                record
            });
            let protected = parked.is_some() || state.memory_wait.is_some();
            let credits = parked.or_else(|| {
                prefix.as_ref().map(|record| record.credits.clone()).or_else(|| deferred.credits.clone())
            });
            (credits, protected, deferred.installed_retry, prefix)
        };
        let Some(credits) = credits else {
            return self.commit_generation_attempt(now_ns, last, force, false, None);
        };
        let attempt = |protected: bool| checkpoint::funded(protected.then_some(workspace.as_ref()), &credits, || {
            let result = self.commit_generation_attempt(now_ns, last, force, protected, prefix.as_ref());
            assert_eq!(workspace.free(), workspace.capacity(), "checkpoint scratch retained after attempt");
            result
        });
        let mut result = attempt(protected);
        if !protected && installed_retry && result == Err(Errno(ENOMEM)) {
            // A funded successor can fail before v1 freeze, on the
            // publication headers. Reuse the same admitted batch immediately.
            result = attempt(true);
        }
        drop(_workspace);
        self.inner.signal.wake_waiters();
        result
    }

    fn commit_generation_attempt(
        &self, now_ns: u64, last: u64, force: bool, protected: bool, prefix: Option<&overlay::Attempt>,
    ) -> Result<bool, Errno> {
        preemption_point();
        #[cfg(not(test))]
        crate::block::cache_kernel::assert_io_context();
        let _publication;
        let group;
        let prepared_slot;
        #[cfg(test)] let _cache_cleanup;
        // FREEZE (E24 coordinator 597, 601): the first of the publication's two
        // mount-exclusion sections. Pointer, map and queue moves only: no tree
        // or cache traversal, no allocation of file data and no yield. Or
        // RESUME frozen N, whose preparation the heap refused (DEV-88(3)).
        let mut empty_freeze = None;
        let mut shares = 0;
        let frozen = loop {
            let mut guard = {
                let _wait = self.inner.costs.span(CostOp::Commit, CostPhase::Wait);
                self.inner.state.lock_interruptible()?
            };
            if guard.parked.is_some() {
                if guard.failed {
                    // The mount failed while N waited for memory: N's
                    // receipts learn it, as for any abandoned generation.
                    let Some(parked) = guard.parked.take() else { return Err(Errno(EIO)); };
                    drop(guard);
                    return self.abandon(parked, "parked", Errno(EIO));
                }
                // Retry once memory became available after the refusal.
                if !protected && !memory::ready(guard.memory_wait) {
                    return Err(Errno(ENOMEM));
                }
                let _excluded = self.inner.costs.span(CostOp::Commit, CostPhase::MountExcluded);
                match self.publication_storage() {
                    Ok(storage) => (group, prepared_slot) = storage,
                    Err(error) => {
                        guard.wait_for_memory();
                        return Err(error);
                    }
                }
                _publication = self.inner.costs.span(CostOp::Commit, CostPhase::Publication);
                #[cfg(test)] { _cache_cleanup = publication_phases::CacheCleanup::new(); }
                let Some(parked) = guard.parked.take() else { return Err(Errno(EIO)); };
                break parked;
            }
            // A clean mapping pass can reach here during another publication.
            // It cannot start a freeze section until that publication installs.
            // A reader's publication hold (design 7.2 step 4) also waits here:
            // its release wakes the worker.
            if guard.retaining_for_sync != 0 || (guard.pending.is_some() && !guard.failed)
                || self.inner.mounted_root.device.publication_held()
            {
                return Ok(false);
            }
            if guard.durable.generation >= last && !guard.failed {
                return Ok(false);
            }
            // 583(x10): start after acquisition; stop before releasing this
            // guard. Excludes acquisition and everything after the guard.
            let _excluded = self.inner.costs.span(CostOp::Commit, CostPhase::MountExcluded);
            if guard.stale_views.is_some() {
                Self::drop_stale_views(guard, _excluded);
                continue;
            }
            let state = &mut *guard;
            if state.failed {
                return Err(Errno(EIO));
            }
            if state.committer.is_none() {
                return Ok(false);
            }
            if state.replay_away {
                // This worker's own replay, parked by a refusal (design 6.1).
                drop(_excluded);
                drop(guard);
                self.replay_off_lock()?;
                continue;
            }
            if state.replaying() || !state.refresh.is_empty() {
                // Finish one share per hold before freezing. Account for it
                // separately from the two publication sections.
                drop(_excluded);
                let _replay = self.inner.costs.span(CostOp::Foreground, CostPhase::MountExclusion);
                let guard = self.materialized(guard);
                // A replay that waits for memory makes no progress here.
                if guard.replaying() && guard.next_files.is_none() {
                    return Err(Errno(ENOMEM));
                }
                drop(guard);
                continue;
            }
            if let Some(readers) = self.inner.overlay.get() {
                let mut live = readers.live.lock();
                let seq = live.queue.sealed().next().or_else(|| live.queue.open().next())
                    .map(|queued| queued.record.seq);
                if seq != prefix.map(|queued| queued.record.seq) || live.provisional {
                    return Ok(false);
                }
                // An empty checkpoint can still advance the generation.
                // Prevent a new admission from assigning the same birth.
                if seq.is_none() {
                    live.provisional = true;
                    empty_freeze = Some(overlay::Provisional::for_empty_freeze(readers, &self.inner.signal));
                }
            }
            let fsync = self.inner.signal.requested.swap(false, Ordering::AcqRel);
            let pressure = self.inner.signal.pressure.swap(false, Ordering::AcqRel);
            let reservation_pressure = core::mem::take(&mut state.reservation_pressure);
            // The background threshold (docs/plans/e3-page-cache.md 11.4): the
            // open generation reached this mount's share of `background`, or a
            // throttled writer asked each mount holding dirty pages to freeze.
            let asked = state.dirty_charge.take_ask();
            let background = {
                let pool = state.dirty_charge.pool();
                let share = pool.limits().mount_background(pool.writers());
                state.dirty_bytes != 0 && (asked != 0 || reaches_background(state.dirty_bytes, share))
            };
            // An ask stays until the freeze that answers it.
            let held = state.orphan_backlog(ORPHAN_LIMIT).1;
            let orphans = state.orphans_asked;
            if !state.policy.due(now_ns, background, fsync || force || reservation_pressure, pressure, orphans) {
                return Ok(false);
            }
            // Nothing but the interval asks: a volume at rest is not written
            // (#4563), and the next interval begins here.
            let asked_for = background || fsync || force || reservation_pressure || pressure || orphans || prefix.is_some();
            match if asked_for { Rest::Changed } else { state.rest() } {
                Rest::Idle => {
                    state.policy = CommitPolicy::new(now_ns);
                    return Ok(false);
                }
                Rest::More if shares < REST_SHARES => {
                    shares += 1;
                    drop(_excluded);
                    drop(guard);
                    empty_freeze = None;
                    continue;
                }
                Rest::Promotes => {}
                Rest::More | Rest::Changed => state.last_changed = state.open_generation(),
            }
            // The write group with its pressure callback, and the shared slot
            // of the prepared commit, are fixed-size allocations of this
            // publication. Refused here, before the freeze, the generation
            // stays open and the requests that made it due are kept for the
            // retry (E1-15). The freeze takes the copy preparation edits
            // before it moves any map (DEV-88(3)), so it refuses the same way.
            let refused = |state: &mut MountState<W>, refusal| {
                if fsync { self.inner.signal.requested.store(true, Ordering::Release); }
                if pressure { self.inner.signal.pressure.store(true, Ordering::Release); }
                // A throttled writer's ask, too (#3384 review).
                state.dirty_charge.ask(asked);
                state.reservation_pressure |= reservation_pressure;
                state.wait_to_retry(refusal);
                Err(Errno(ENOMEM))
            };
            if !protected && !memory::ready(state.memory_wait) {
                return refused(state, Errno(ENOMEM));
            }
            match self.publication_storage() {
                Ok(storage) => (group, prepared_slot) = storage,
                Err(error) => return refused(state, error),
            }
            _publication = self.inner.costs.span(CostOp::Commit, CostPhase::Publication);
            #[cfg(feature = "profile")]
            mutation_cost::freeze(mutation_cost::Freeze {
                deadline: now_ns >= state.policy.deadline(),
                background,
                requested: fsync,
                front_request: state.files.front_live() >= FRONT_REQUEST,
                grants_due: state.open_grants_due(),
                reservation_pressure,
                pressure,
                orphans,
                moved: state.files.front_live() as u64,
                dirty_bytes: state.dirty_bytes,
            });
            #[cfg(test)] { _cache_cleanup = publication_phases::CacheCleanup::new(); }
            #[cfg(test)]
            measurement::prepared(force || reservation_pressure, pressure);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_FREEZE);
            if let Err(error) = self.apply_deferred_prefix(state, prefix) {
                if runs_again(error) { return refused(state, error); }
                self.latch_overlay();
                state.fail("deferred-namespace", error);
                return Err(Errno(EIO));
            }
            // This checkpoint's preparation reclaims the closed orphans held
            // now; the backlog counts from them.
            let floor = core::mem::replace(&mut state.orphan_floor, held);
            state.orphans_asked = false;
            match self.freeze(state, now_ns, prefix) {
                Ok(frozen) => {
                    if empty_freeze.is_some() {
                        self.inner.overlay.get().expect("empty deferred freeze").live.lock().empty_frozen = true;
                    }
                    #[cfg(test)] measurement::phase(1);
                    break frozen;
                }
                // freeze refuses only before any map moves (review C3): the
                // generation is still open, as after a refused write group.
                Err(refusal) if runs_again(refusal) => {
                    state.orphan_floor = floor;
                    state.orphans_asked = orphans;
                    return refused(state, refusal);
                }
                Err(error) => {
                    self.latch_overlay();
                    state.fail("freeze", error);
                    return Err(Errno(EIO));
                }
            }
        };
        drop(empty_freeze);
        // A create or unlink refused by a full front-end list waits for this
        // move of the list (`front_await_freeze`), not for N's install.
        if !frozen.front.is_empty() {
            self.inner.signal.wake_waiters();
        }
        let published = self.finish_publication(frozen, group, prepared_slot, protected);
        // N+1's record, replayed by this worker without the mount lock
        // (design 6.1), once the publication's frames have returned: under
        // write_and_install they stacked past the worker's 128 KiB
        // (tests/arm64_breenfs_boot_stack_test.py). A refusal parks it for
        // the next pass's freeze loop.
        #[cfg(test)]
        let deferred = measurement::replay_mode(self) == measurement::ReplayMode::Deferred;
        #[cfg(not(test))]
        let deferred = false;
        if published.is_ok() && !deferred && self.replay_off_lock() == Err(Errno(ENOMEM)) {
            self.inner.signal.worker.wake();
        }
        published
    }

    // The views a completed replay replaced have large values of their own.
    // Drop them outside the exclusion and before this publication starts.
    #[inline(never)]
    fn drop_stale_views(mut guard: MountGuard<'_, MountState<W>>, excluded: mutation_cost::Span<'_>) {
        let stale = guard.stale_views.take().expect("replaced views under mount exclusion");
        drop(excluded);
        drop(guard);
        // The open view has adopted installed N, so N's cache pages become
        // clean (docs/plans/e3-page-cache.md 11.2).
        if let Some(installed) = stale.1.as_ref() {
            installed.adopt();
        }
        drop(stale);
    }

    // The prepared result holds full Files views. Keep its slot out of the
    // frame that calls freeze and forks the open view (#3567).
    #[inline(never)]
    fn finish_publication(
        &self,
        mut frozen: Box<FrozenGeneration<W>>,
        group: WriteGroup,
        prepared_slot: Arc<core::mem::MaybeUninit<super::commit::PreparedCommit>>,
        protected: bool,
    ) -> Result<bool, Errno> {
        // PREPARE frozen N without mount exclusion; its steps may yield (488).
        // Foreground callers keep running on N+1 and read frozen N's pages.
        preemption_point();
        // The drain writes N's data as it stages each run; the writes stay
        // in flight through preparation (DEV-312(3)). A refused preparation
        // waits for each chain it started before it parks or abandons N.
        let mut stream = super::commit::WriteStream::new(self.inner.cache.buffers(), self.inner.device.as_ref());
        let mut prepared = self.prepare_frozen(&mut frozen, prepared_slot, &mut stream);
        if prepared.is_err() {
            // Its result does not matter: N is prepared again, parked, or abandoned.
            let _ = stream.finish();
        }
        if let Err((branch, Errno(EIO))) = prepared {
            if self.leaves_extras_out(&mut frozen, branch) {
                stream = super::commit::WriteStream::new(self.inner.cache.buffers(), self.inner.device.as_ref());
                prepared = match Arc::<super::commit::PreparedCommit>::try_new_uninit() {
                    Ok(slot) => self.prepare_frozen(&mut frozen, slot, &mut stream),
                    Err(_) => Err((branch, Errno(ENOMEM))),
                };
                if prepared.is_err() {
                    let _ = stream.finish();
                }
            }
        }
        let prepared = match prepared {
            Ok(prepared) => prepared,
            // DEV-88(3): only the preparation's copy is lost.
            Err((_, refusal)) if runs_again(refusal) && !protected => return self.park(frozen, refusal),
            Err((branch, error)) => return self.abandon(frozen, branch, error),
        };
        self.settle_prepared(&mut frozen, prepared.prepared.superblock());
        self.write_and_install(frozen, group, prepared, protected, &mut stream)
    }

    /// Frozen N's preparation could not read metadata, at a step with work that
    /// can wait for the next mount: file times, or the cleanup. Whether to
    /// prepare N once more without that work, so that it costs no file what N
    /// holds (#3052). The mount then counts as damaged and fails after its last
    /// write-out.
    fn leaves_extras_out(&self, frozen: &mut FrozenGeneration<W>, branch: &'static str) -> bool {
        if frozen.last || !matches!(branch, "apply-touches" | "prepare-reap") {
            return false;
        }
        frozen.last = self.mutation_lock(CostOp::Commit).writes_out_first(branch);
        frozen.reap &= !frozen.last;
        frozen.last
    }

    /// BreenFS v2 (DEV-299(3b)): once N is prepared, its allocation is known.
    /// N+1 takes FREE blocks in its own preparation, after N installs (a
    /// freeze waits while `pending` is set), so N's grants beyond the FREE
    /// blocks N's superblock consumes
    /// are released now, before N's writes and flush, and a caller refused
    /// space while N was frozen retries at once instead of at N's install.
    fn settle_prepared(&self, frozen: &mut FrozenGeneration<W>, prepared: &Superblock) {
        if frozen.credits.is_some() || !frozen.journalled {
            return;
        }
        let mut keep = frozen.free_blocks.saturating_sub(prepared.free_blocks);
        if keep >= frozen.grants.blocks {
            return;
        }
        let mut settled = 0;
        for grant in frozen.grants.list.iter_mut() {
            let blocks = grant.blocks().min(keep);
            keep -= blocks;
            settled += grant.blocks() - blocks;
            if frozen.ledger.settle(grant, blocks).is_err() {
                return;
            }
        }
        frozen.grants.recount();
        super::front::counters::add(&super::front::counters::SETTLED_BLOCKS, settled);
        self.inner.signal.wake_waiters();
    }
    // The install can hold both the successor and retired views. Allocate
    // those stack slots only once preparation and its trial views are gone.
    #[inline(never)]
    fn write_and_install(
        &self,
        mut frozen: Box<FrozenGeneration<W>>,
        group: WriteGroup,
        preparation: Preparation<W>,
        protected: bool,
        stream: &mut super::commit::WriteStream<'_, W>,
    ) -> Result<bool, Errno> {
        let mut next = frozen.files.take().expect("successful preparation has a next view");
        let trims_remaining = next.has_service_work();
        let Preparation {
            replay: replay_copy, prepared, durable_pending, dead_remaining, reap, trim, reclaim,
            touched, trimmed: trimmed_inode,
        } = preparation;
        // prepare_frozen reserved this room before it took any of the grants.
        let trimmed = trim.is_some();
        {
            // The block cache holds no file data (docs/plans/e3-page-cache.md
            // 14), so N's data blocks have no stale copy to retire there.
            let _cleanup = self.inner.costs.span(CostOp::Commit, CostPhase::Cleanup);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_RETIRE);
            // G+2 reuse cannot overlap a node reachable by the live N-1 view.
            // Retire older decodings that these writes can overwrite, including
            // nodes whose four-block range is only partially reused for data.
            if frozen.credits.is_some() {
                self.inner.decoded.retire_overwritten_untracked(&prepared);
            } else {
                self.inner.decoded.retire_overwritten(&prepared);
            }
        }
        preemption_point();
        let publication = {
            let _wait = self.inner.costs.span(CostOp::Commit, CostPhase::Wait);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_PUBLISH);
            self.inner.mounted_root.device.publication.publish(self.inner.mounted_root.device.identity)
        };
        #[cfg(any(feature = "breenfs_commit_window", feature = "breenfs_corrupt_inject"))]
        let armed = self.inner.commit_faults.as_ref().and_then(|faults| {
            faults.armed_inode(|ino| frozen.pages.nodes.get(&ino)
                .is_some_and(|node| node.pages.get(1).is_some())).map(|ino| (faults, ino))
        });
        #[cfg(feature = "breenfs_corrupt_inject")]
        let injection = armed.and_then(|(faults, ino)| {
            let injection = faults.injection()?;
            // The probe appends record 2 as a separate block after receipt 1.
            let block = next.extents(ino).ok()?.into_iter().find_map(|(key, extent)| {
                let index = (BLOCK_SIZE as u64).checked_sub(key.offset)? / BLOCK_SIZE as u64;
                (index < u64::from(extent.num_blocks))
                    .then_some(extent.phys_start + u64::from(extent.extent_offset) + index)
            })?;
            Some((injection, block))
        });
        let mut temporary_join = Vec::new();
        let result = {
            let _write = self.inner.costs.span(CostOp::Commit, CostPhase::WriteCached);
            prepared.write_streamed(
                self.inner.cache.buffers(),
                &self.inner.costs.device(self.inner.device.as_ref()),
                &group,
                if frozen.credits.is_some() { &mut temporary_join } else { &mut frozen.write_join },
                stream,
                #[cfg(feature = "breenfs_commit_window")]
                armed.and_then(|(faults, _)| faults.selected_window()),
                #[cfg(feature = "breenfs_corrupt_inject")]
                injection,
            )
        };
        // No memory for a write, or its wait for its turn ended, before a
        // superblock names anything of N: nothing on the disk has changed for
        // a reader, so N is prepared and written again later.
        let again = result.err().filter(|error| error.runs_again() && !protected && frozen.credits.is_none());
        if let Some(error) = again {
            let _ = stream.finish();
            for grant in [trim, reclaim, reap].into_iter().flatten() { frozen.ledger.release(grant); }
            self.inner.decoded.finish_adoption(&prepared);
            drop((next, replay_copy, prepared, publication));
            // What this attempt staged would refuse the next one its blocks.
            drop(group);
            self.inner.cache.buffers().discard_abandoned(self.inner.device.identity());
            let refusal = if error.block_error == BlockError::OutOfMemory { ENOMEM } else { EAGAIN };
            return self.park(frozen, Errno(refusal));
        }
        let reap = {
            let reaped = reap.is_some();
            for grant in [trim, reclaim, reap].into_iter().flatten() { frozen.grants.push(grant); }
            reaped
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _install = crate::profile::Step::enter(crate::profile::CK_INSTALL);
        let sb = prepared.superblock().clone();
        let mut next_base = frozen.reader_base.take().map(|slot| {
            let live = self.inner.overlay.get().expect("deferred namespace mount").live.lock();
            let installed = frozen.deferred_prefix.unwrap_or(live.base.installed);
            drop(live);
            slot.finish(&next, &sb, installed)
        });
        if frozen.credits.is_some() {
            // The continuing view is still private. Drop attempt-only storage
            // before taking the install exclusion.
            next.store_mut().clear_pending();
            next.discard_preparation_caches();
            next.finish_journal();
        }
        let installed_units = next.free_capacity().1;
        let mut refresh = core::mem::take(&mut frozen.dirty_nodes);
        // One point per touched inode: the set is transaction-sized (488).
        for ino in touched {
            preemption_point();
            refresh.insert_reserved(ino);
        }
        let mut retired_base = None;
        // INSTALL (601(4)): the second exclusion section. Swap the published
        // view to N and drop the frozen layer's reference: constant work.
        let (retired, abandoned_replay, adopted) = {
            let mut guard = self.mutation_lock(CostOp::Commit);
            // 583(x10): start after acquisition; stop before releasing this
            // guard. Excludes acquisition and everything after the guard.
            let _excluded = self.inner.costs.span(CostOp::Commit, CostPhase::MountExcluded);
            let _completion = self.inner.costs.span(CostOp::Commit, CostPhase::Completion);
            #[cfg(test)] let _phase = publication_phases::Phase::new("completion");
            let state = &mut *guard;
            if result.is_ok() {
                #[cfg(test)]
                measurement::published();
                // Dirty-page drainage preserves the visible block count.
                // A touch already retires its snapshot at the producer, and
                // the scratch read applies that stamp before it can refill.
                // Invalidate the one preparation trim here so a stat can
                // help adopt it. Scratch reads cannot refill it meanwhile.
                if let Some(ino) = trimmed_inode {
                    state.path_cache.invalidate_attrs(ino);
                }
                state.publication_trim = trimmed_inode;
                // N is durable: the ring's entries before N's position and the
                // buffered records N contains are no longer needed (design 3.7).
                if let Some(installed) = state.committer.as_mut().map(|committer| committer.install(&sb)) {
                    if let Some(journal) = state.journal.as_mut() {
                        journal.retire(installed);
                    }
                    if let Some(records) = state.files.journal.as_mut() {
                        records.retire(sb.journal_record);
                    }
                }
                state.write_join = core::mem::take(&mut frozen.write_join);
                state.memory_came();
                // Retain the encoding for deferred adoption, but the
                // installed views must read a cache miss from the device.
                prepared.mark_installed();
                if frozen.credits.is_some() {
                    state.deferred.as_mut().expect("funded checkpoint").installed_retry |= protected;
                }
                let replay = state.files.log.as_ref().is_some_and(|log| !log.is_empty());
                // The installed free count excludes N's allocations. Change
                // readers' capacity and both grant sets under the same gate.
                if let Some(base) = next_base.take() {
                    let readers = self.inner.overlay.get().expect("deferred namespace mount");
                    let mut live = readers.live.lock();
                    retired_base = Some(live.install(base, frozen.deferred_prefix));
                    frozen.ledger.retire(&frozen.grants);
                    // A legacy exact caller can drop MountLock for pressure
                    // and continue against the transaction after this install.
                    live.legacy &= replay || live.queue.exact_ready();
                    live.empty_frozen = false;
                } else {
                    frozen.ledger.retire(&frozen.grants);
                }
                state.durable = sb.clone();
                state.durable_units = installed_units;
                state.marked.retain(|&(generation, _)| generation > sb.generation);
                state.durable_pending = Some(durable_pending);
                state.releasing = 0;
                *self.inner.mounted_root.device.published.lock() = Some(sb.clone());
                // The publication keeps its own reference: no page is freed here.
                let installed_pages = state.pending.take();
                state.dead_remaining = dead_remaining;
                // Empty: the freeze ran after the previous materialization.
                state.refresh = refresh;
                let retired = if replay {
                    // Holders replay N+1's record a bounded share at a time
                    // (x11c M2) onto a copy of N's next view, which stays
                    // the seed of a restarted replay (DEV-88(3)); until then
                    // the scratch view reads N's pages.
                    state.installed = installed_pages;
                    // The scratch view lacks N's front-end changes until the
                    // replay swaps N's next view in (`materialize`).
                    state.files.front_installed = Some(frozen.commit.generation());
                    state.replay_seed = Some(next);
                    state.next_files = replay_copy;
                    state.replay_cursor = ReplayCursor::default();
                    // The worker replays the record without this lock once
                    // the install's hold ends (design 6.1); a funded
                    // checkpoint's holders keep their shares. With no copy
                    // (N+1 recorded its first change after the preparation)
                    // the worker makes it from the seed at its first hold.
                    state.replay_away = state.deferred.is_none();
                    #[cfg(test)]
                    { state.replay_away &= measurement::replay_mode(self) != measurement::ReplayMode::Shares; }
                    None
                } else {
                    // N+1 made no change while N was frozen: N's next view is
                    // N+1's view as it stands.
                    state.forget_front_inodes();
                    if let Some(namespace) = state.files.front.as_mut() {
                        namespace.installed(frozen.commit.generation());
                    }
                    state.publication_trim = None;
                    state.files.log = None;
                    state.files.replay_bounds = None;
                    let scratch = core::mem::replace(&mut state.files.files, next);
                    state.front_landed();
                    Some((scratch, replay_copy))
                };
                self.inner.materialize.store(true, Ordering::Release);
                #[cfg(test)] measurement::phase(2);
                // N is durable: with no replay pending its pages leave the
                // charge now, and wake the writers it throttled (11.5).
                state.settle_dirty(false);
                if reap && state.dead_remaining != 0 && !state.reap_shutdown {
                    cause_count(cause::RQ_TRIM, 1);
                    self.inner.signal.requested.store(true, Ordering::Release);
                }
                // The worker runs the next trim batch in the next generation
                // (DEV-97(3)). A refused grant waits for a later generation;
                // a closed mount leaves the trim to the next mount.
                if trimmed && trims_remaining && !state.closed {
                    cause_count(cause::RQ_TRIM, 1);
                    self.inner.signal.requested.store(true, Ordering::Release);
                }
                // With no replay pending the open view is N's view now.
                (retired, None, !replay)
            } else {
                self.latch_overlay();
                state.fail("publish", result.unwrap_err());
                if let Some(committer) = state.committer.as_mut() {
                    committer.abandon();
                }
                // N is not installed, so N+1's record has no view to replay
                // into (764 k2). The scratch view still serves reads.
                (Some((next, replay_copy)), state.files.detach_replay(), false)
            }
        };
        drop(publication);
        drop(retired_base);
        drop(next_base);
        // After the exclusion, on the worker, in this order (601(4)): wake N's
        // receipts, then release N's grants.
        frozen.commit.wake(result.map_err(|_| super::commit::Error::EIO));
        {
            let _cleanup = self.inner.costs.span(CostOp::Commit, CostPhase::Cleanup);
            let installed = result.is_ok();
            for grant in core::mem::take(&mut frozen.grants) {
                preemption_point();
                #[cfg(test)] publication_phases::visit(3);
                if installed { frozen.ledger.release_retired(grant); } else { frozen.ledger.release(grant); }
            }
        }
        drop(retired);
        drop(abandoned_replay);
        // N is durable and the open view adopted it at install: its cache
        // pages become clean (docs/plans/e3-page-cache.md 11.2). With a replay
        // pending they wait for it (the stale views' drop above).
        if adopted {
            frozen.pages.adopt();
        }
        let funded = frozen.credits.is_some();
        drop(frozen);
        preemption_point();
        self.inner.signal.wake_all();
        if result.is_ok() && !funded {
            self.inner.decoded.adopt_committed(&prepared);
        } else {
            self.inner.decoded.finish_adoption(&prepared);
        }
        result.map(|_| true).map_err(|_| Errno(EIO))
    }
    /// The commit worker's replay of N+1's record onto installed N (design
    /// 6.1): take the copy and the records logged so far in a short hold,
    /// replay them with no lock, again while the log grew past
    /// `REPLAY_TAIL`, then apply the rest and swap the copy in under one
    /// hold, and refresh in `MATERIALIZE_STEPS` shares. Ok when the replay
    /// is not the worker's or is done; ENOMEM when a refusal parked it.
    #[inline(never)]
    fn replay_off_lock(&self) -> Result<(), Errno> {
        let swap = match self.replay_rounds() {
            Ok(Some(swap)) => swap,
            Ok(None) => return Ok(()),
            Err(error) => {
                // Parked until memory frees: a settle waiting for the swap
                // (`landing_away`) applies N's list to the fork instead.
                self.inner.signal.wake_waiters();
                return Err(error);
            }
        };
        self.swap_replayed(swap);
        // N's refresh in bounded shares, on this worker rather than at the
        // foreground's next acquisitions.
        loop {
            preemption_point();
            let guard = self.materialized(self.inner.state.lock());
            if guard.failed || !self.inner.materialize.load(Ordering::Acquire) {
                return Ok(());
            }
        }
    }
    /// The completion's constant moves in the hold that applied the last
    /// record, then the replaced views dropped outside it. Out of line, so
    /// the views it takes are not in `replay_off_lock`'s frame.
    #[inline(never)]
    fn swap_replayed(&self, swap: ReplaySwap<'_, W>) {
        let ReplaySwap { guard, tail, segments, front } = swap;
        let mut guard = self.materialized(guard);
        let stale = guard.stale_views.take();
        drop(guard);
        drop(tail);
        drop(segments);
        drop(front);
        self.drop_stale(stale);
        self.inner.signal.wake_waiters();
    }
    /// `replay_off_lock`'s rounds: the copy and the segments live in this
    /// frame, apart from the swap's `materialized` (the worker's stack,
    /// tests/arm64_breenfs_boot_stack_test.py). It returns the hold that
    /// applied the last record when the replay is done, and no hold when the
    /// replay was not the worker's or the mount failed.
    #[inline(never)]
    fn replay_rounds(&self) -> Result<Option<ReplaySwap<'_, W>>, Errno> {
        let mut segments = [const { ReplayLog::new() }; REPLAY_ROUNDS];
        let (mut copy, mut used, front) = {
            let mut guard = self.inner.state.lock();
            let state = &mut *guard;
            if !state.replay_away {
                return Ok(None);
            }
            if state.failed {
                self.fail_away(guard, None, segments, None);
                return Ok(None);
            }
            let copy = match state.next_files.take() {
                Some(copy) => copy,
                // No copy (a refusal dropped it, or N+1's first change came
                // after the preparation): start from N's installed view once
                // memory frees, as a holder's share does.
                None => {
                    if !memory::ready(state.memory_wait) {
                        return Err(Errno(ENOMEM));
                    }
                    let restarted = match state.replay_seed.as_ref() {
                        Some(seed) => seed.restart_copy(seed.store().sibling())
                            .and_then(|copy| Box::try_new(copy).map_err(|_| ops::Error::ENOMEM)),
                        None => Err(ops::Error::EIO),
                    };
                    match restarted {
                        Ok(copy) => copy,
                        Err(error) => {
                            if let Some(refusal) = refusal(error) {
                                state.wait_to_retry(refusal);
                                return Err(Errno(ENOMEM));
                            }
                            self.fail_away(guard, None, segments, Some(error));
                            return Ok(None);
                        }
                    }
                }
            };
            core::mem::swap(&mut segments, &mut state.replay_segments);
            // N's front-end list (thousands of records): the completion
            // drops the mount's reference under the lock, and this one goes
            // after the lock is released.
            let front = state.files.front_frozen.clone();
            (copy, segments.iter().take_while(|segment| !segment.is_empty()).count(), front)
        };
        // Segments a refused attempt parked are applied again first.
        for index in 0..used {
            if let Err(error) = Self::replay_records(&segments[index], &mut *copy) {
                return self.replay_refused(copy, segments, error).map(|()| None);
            }
        }
        // After the rounds, the rest is applied from a cursor into the log,
        // at most REPLAY_TAIL records a hold. It stays in the log, so a
        // refused attempt still restarts from the seed and the log's first record.
        let mut cursor: Option<ReplayCursor> = None;
        loop {
            let mut guard = self.inner.state.lock();
            let state = &mut *guard;
            if state.failed {
                self.fail_away(guard, Some(copy), segments, None);
                return Ok(None);
            }
            let pending = state.files.log.as_ref().map_or(0, ReplayLog::len);
            if cursor.is_none() && pending > REPLAY_TAIL && used < REPLAY_ROUNDS {
                // Another round without the lock.
                if let Some(log) = state.files.log.as_mut() {
                    segments[used] = log.take_records();
                }
                drop(guard);
                used += 1;
                if let Err(error) = Self::replay_records(&segments[used - 1], &mut *copy) {
                    return self.replay_refused(copy, segments, error).map(|()| None);
                }
                continue;
            }
            let (tail, more) = {
                let _replay = i7::exception("replay");
                let mut at = cursor.unwrap_or_default();
                let mut result = Ok(());
                let mut more = false;
                if let Some(log) = state.files.log.as_ref() {
                    let mut steps = 0;
                    while steps < REPLAY_TAIL && log.get(at).is_some() {
                        preemption_point();
                        // A run of removals goes as one batch, within the tail.
                        match replay_next(&mut *copy, log.iter_from(at).take(REPLAY_TAIL - steps)) {
                            Ok(replayed) => {
                                steps += replayed;
                                #[cfg(test)] for _ in 0..replayed { measurement::materialized(); }
                                at = log.advance(at, replayed);
                            }
                            Err(error) => {
                                result = Err(error);
                                break;
                            }
                        }
                    }
                    more = log.get(at).is_some();
                }
                cursor = Some(at);
                (result, more)
            };
            if let Err(error) = tail {
                if let Some(refusal) = refusal(error) {
                    // The rest stays in the log; the segments are parked.
                    state.replay_segments = segments;
                    state.wait_to_retry(refusal);
                    drop(guard);
                    drop(copy);
                    return Err(Errno(ENOMEM));
                }
                self.fail_away(guard, Some(copy), segments, Some(error));
                return Ok(None);
            }
            if more {
                drop(guard);
                continue;
            }
            // The swap, in the hold that applied the last record: the
            // completion's constant moves (`materialize`'s Done branch), which
            // the caller makes in this hold.
            let tail = state.files.log.as_mut().map(ReplayLog::take_records);
            state.next_files = Some(copy);
            state.replay_away = false;
            state.replay_cursor = ReplayCursor::default();
            return Ok(Some(ReplaySwap { guard, tail, segments, front }));
        }
    }
    /// Apply `log`'s records to `copy`, oldest first.
    fn replay_records(log: &ReplayLog, copy: &mut FilesView<W>) -> Result<(), ops::Error> {
        let mut records = log.iter();
        loop {
            preemption_point();
            // A run of removals goes as one batch.
            let replayed = replay_next(copy, records.clone())?;
            if replayed == 0 {
                return Ok(());
            }
            #[cfg(test)] for _ in 0..replayed { measurement::materialized(); }
            records.nth(replayed - 1);
        }
    }
    /// An off-lock round failed. For memory, or a refused read: drop the copy
    /// and park the segments, so the next pass restarts from N's installed view
    /// and applies the record again from its start (DEV-88(3)). Otherwise as
    /// `fail_away`.
    fn replay_refused(&self, copy: Box<FilesView<W>>, segments: [ReplayLog; REPLAY_ROUNDS], error: ops::Error) -> Result<(), Errno> {
        let Some(refusal) = refusal(error) else {
            self.fail_away(self.inner.state.lock(), Some(copy), segments, Some(error));
            return Ok(());
        };
        drop(copy);
        let mut state = self.inner.state.lock();
        if state.failed {
            self.fail_away(state, None, segments, None);
            return Ok(());
        }
        state.replay_segments = segments;
        state.wait_to_retry(refusal);
        Err(Errno(ENOMEM))
    }
    /// End a worker-held replay that cannot finish. With `error` on a
    /// healthy mount, the replayed prefix (or N's view) becomes the open
    /// view and the mount fails, as a holder's failed share does. On a
    /// mount that failed meanwhile, the replay is abandoned and the scratch
    /// view keeps serving reads, as when an install fails (764 k2).
    /// Everything replaced is dropped outside the lock.
    fn fail_away(
        &self,
        mut guard: MountGuard<'_, MountState<W>>,
        copy: Option<Box<FilesView<W>>>,
        segments: [ReplayLog; REPLAY_ROUNDS],
        error: Option<ops::Error>,
    ) {
        let state = &mut *guard;
        state.replay_away = false;
        let parked = core::mem::replace(&mut state.replay_segments, [const { ReplayLog::new() }; REPLAY_ROUNDS]);
        let mut abandoned = None;
        let mut copy = copy;
        match error {
            Some(error) if !state.failed => {
                if let Some(copy) = copy.take() {
                    state.next_files = Some(copy);
                }
                state.replay_failed(error);
                state.settle_dirty(true);
            }
            _ => abandoned = Some((state.next_files.take(), state.replay_seed.take(), state.files.detach_replay())),
        }
        let stale = state.stale_views.take();
        drop(guard);
        drop((copy, segments, parked, abandoned));
        self.drop_stale(stale);
        self.inner.signal.wake_all();
    }
    /// Drop replaced views outside the exclusion; installed N's cache pages
    /// become clean (`drop_stale_views`).
    #[inline(never)]
    fn drop_stale(&self, stale: Option<StaleViews<W>>) {
        if let Some(stale) = stale {
            if let Some(installed) = stale.1.as_ref() {
                installed.adopt();
            }
            drop(stale);
        }
    }
    /// The write group with its pressure callback and the shared slot of the
    /// prepared commit: one publication attempt's fixed-size allocations.
    /// The device's admission queue too: a mount reads outside admission, so
    /// its first commit may be the device's first admission, and a refusal
    /// inside write_cached would fail the mount (#3392 review).
    fn publication_storage(&self) -> Result<(WriteGroup, Arc<core::mem::MaybeUninit<super::commit::PreparedCommit>>), Errno> {
        checkpoint::persistent(|| self.inner.cache.buffers().reserve_admission(self.inner.device.as_ref()))
            .map_err(|_| Errno(ENOMEM))?;
        let group = self.write_group()?;
        let slot = Arc::<super::commit::PreparedCommit>::try_new_uninit().map_err(|_| Errno(ENOMEM))?;
        Ok((group, slot))
    }
    /// Prepare frozen N on a copy of its seed (DEV-88(3)): touches, the dirty
    /// drain, orphan reclaim and reaping, settlement, the node encoding and
    /// N's next view. These steps edit the copy and leave the seed, N's pages
    /// and N's slot as frozen,
    /// so a refusal drops only the copy, and a later attempt copies the seed
    /// again. The copy the first attempt uses was taken before the freeze.
    /// Out of line (DEV-269, #3567): keep the restart and preparation locals
    /// separate from the write and install frame.
    #[inline(never)]
    fn prepare_frozen(
        &self,
        frozen: &mut FrozenGeneration<W>,
        slot: Arc<core::mem::MaybeUninit<super::commit::PreparedCommit>>,
        stream: &mut super::commit::WriteStream<'_, W>,
    ) -> Result<Preparation<W>, PreparationError> {
        let funded = frozen.credits.is_some();
        let mut files = match frozen.files.take() {
            Some(files) => files,
            None => {
                let store = self.inner.cache.store(self.inner.device.clone(), frozen.commit.durable(), &self.inner.decoded);
                let attempt = if funded { frozen.seed.restart_journaled(store) } else { frozen.seed.restart_copy(store) };
                attempt.map_err(|error| ("restart-preparation", step_errno(error)))?
            }
        };
        let result = self.prepare_attempt(frozen, &mut files, slot, stream);
        match result {
            Ok(prepared) => {
                frozen.files = Some(files);
                Ok(prepared)
            }
            Err(error) => {
                if funded {
                    frozen.seed.restore_journal(&mut files).map_err(|_| ("rollback-indexes", Errno(EIO)))?;
                }
                Err(error)
            }
        }
    }

    // Keep the trial and replay-copy stack slots separate from the frame
    // that restarts the preparation view and handles rollback.
    #[inline(never)]
    fn prepare_attempt(
        &self,
        frozen: &mut FrozenGeneration<W>,
        files: &mut FilesView<W>,
        slot: Arc<core::mem::MaybeUninit<super::commit::PreparedCommit>>,
        stream: &mut super::commit::WriteStream<'_, W>,
    ) -> Result<Preparation<W>, PreparationError> {
        files.begin_preparation();
        {
            // Timed as apply-touches only when there is a list: tests key on that
            // phase marking the touch drain.
            let _front = (!frozen.front.is_empty()).then(|| self.inner.costs.span(CostOp::Commit, CostPhase::ApplyTouches));
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let mut lap = crate::profile::Lap::start();
            let mut next = 0;
            while next < frozen.front.len() {
                preemption_point();
                // A run of removals goes as one batch.
                next += replay_next(files, frozen.front[next..].iter()).map_err(|error| ("front-apply", step_errno(error)))?;
            }
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_CK_REPLAY);
            super::front::counters::add(&super::front::counters::APPLIED_CHANGES, frozen.front.len() as u64);
            if !frozen.front.is_empty() {
                super::front::counters::add(&super::front::counters::CHECKPOINT_LISTS, 1);
            }
        }
        let mut touched = {
            let _touches = self.inner.costs.span(CostOp::Commit, CostPhase::ApplyTouches);
            #[cfg(test)] let _phase = publication_phases::Phase::new("apply_touches");
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _step = crate::profile::Step::enter(crate::profile::CK_TOUCHES);
            frozen.apply_touches(files)?
        };
        // Install refreshes the dirty inodes and these: room for them now.
        checkpoint::persistent(|| frozen.dirty_nodes.reserve_inserts(touched.len())).map_err(|_| ("apply-touches", Errno(ENOMEM)))?;
        {
            let _drain = self.inner.costs.span(CostOp::Commit, CostPhase::DrainDirty);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _stage = crate::profile::Step::tagged(crate::profile::TAG_DRAIN, crate::profile::CK_DRAIN);
            // A funded checkpoint keeps the mount's buffer out of its workspace.
            let mut own = Vec::new();
            let mut joined = core::mem::take(&mut frozen.write_join);
            let buffer = if frozen.credits.is_some() { &mut own } else { &mut joined };
            let drained = frozen.drain_dirty(files, self.inner.data.as_ref(), stream, buffer);
            frozen.write_join = joined;
            drained.map_err(|error| ("drain-dirty", error))?;
        }
        // ROOT removal is its own durable operation. The next policy-due
        // generation starts reaping, with at most REAP_PER_COMMIT nodes.
        let mut reap = None;
        // A pending trim runs one batch per generation, as reaping does, when
        // the ledger grants the batch's blocks; a refused grant leaves the
        // trim pending for a later generation (DEV-97(3)). On a one-ROOT
        // volume an orphan found at mount takes the same slot, one batch per
        // generation (DEV-251(1)). Trims, orphan steps and reaps are the
        // cleanup service, admitted against R0 (DEV-257(1)).
        let mut trim = None;
        let mut trimmed = None;
        // DEV-261(3): on a one-ROOT volume, the orphans unlinked while open
        // and closed since are deleted in this generation when that fits
        // above R, as a closed file's unlink is; otherwise the bounded
        // service owns them. On a volume holding more ROOTs, a closed orphan
        // no release priced is deleted only when it fits main's exact gate,
        // and otherwise stays recorded (DEV-266(2)). A funded publication
        // leaves them, as it leaves the service's steps, to the next
        // unfunded one.
        let mut reclaim = None;
        let reaped = (|| -> Result<u64, ops::Error> {
            let _prepare = self.inner.costs.span(CostOp::Commit, CostPhase::PrepareReap);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _stage = crate::profile::Step::tagged(crate::profile::TAG_REAP, crate::profile::CK_REAP);
            #[cfg(test)] let _phase = publication_phases::Phase::new("prepare_reap");
            // Releases a pinned reader can still reach stay PENDING (design 7.1).
            let bound = self.inner.mounted_root.device.reuse_bound();
            let services = frozen.credits.is_none() && !frozen.last;
            if services && files.prices_deferred_orphans() && frozen.grants.try_reserve(1).is_ok() {
                reclaim = deferred_orphans_fit(frozen, files, bound);
            }
            let steps = services && files.has_service_work();
            #[cfg(test)]
            let steps = steps && !measurement::service_step_refused();
            let mut items = ops::TRIM_BATCH;
            if steps && frozen.grants.try_reserve(1 + usize::from(frozen.reap) + usize::from(reclaim.is_some())).is_ok() {
                for batch in ops::SERVICE_BATCHES {
                    if frozen.narrow && batch != ops::TRIM_BATCH { continue; }
                    let Some((paths, found)) = files.next_trim_paths(batch)? else { break };
                    // A smaller batch takes most of them.
                    if found <= batch / 2 && batch != ops::TRIM_BATCH { continue; }
                    let blocks = trim_batch_estimate(&paths, found).ok_or(ops::Error::ENOSPC)?.blocks()
                        .map_err(|_| ops::Error::ENOSPC)?;
                    // Only the smallest may take the volume below R, where a
                    // change of its user has to wait or is refused.
                    let floor = if batch == ops::TRIM_BATCH { files.single_root_service_floor() } else { files.single_root_floor() };
                    trim = frozen.reserve_service(blocks, Operation::Truncate, files.free_capacity(), floor);
                    items = batch;
                    if trim.is_some() { break; }
                }
                if trim.is_none() && frozen.single_root {
                    trim = settled_service(frozen, files, bound)?;
                }
            }
            let batch = trim.is_some().then_some(&mut trimmed);
            // Below the hold, or while the only work is a mount-time orphan
            // the service could not take, a fence that only advances the
            // reuse generation does not spend a COW unit replacing an
            // identical ROOT record. A cut the service cannot step from keeps
            // its stock (DEV-222(2), DEV-257(1)).
            let unchanged = (frozen.below_hold || files.next_recovered_orphan().is_some())
                && frozen.unchanged && touched.is_empty() && trim.is_none() && !files.reclaims_orphans();
            let fs_height = u64::from(files.root_pointer().level);
            let txn = if unchanged {
                files.prepare_fence(bound)?
            } else {
                files.prepare_commit_trimming(bound, batch, items)?
            };
            // Install refreshes the trimmed file's cached inode, whose
            // nblocks the batch changed.
            if let Some(ino) = trimmed {
                touched.try_reserve(1).map_err(|_| ops::Error::ENOMEM)?;
                touched.push(ino);
                checkpoint::persistent(|| frozen.dirty_nodes.reserve_inserts(touched.len())).map_err(|_| ops::Error::ENOMEM)?;
            }
            if frozen.reap {
                // Reaping is optional: admission refusal changes no trees
                // and must not discard already acknowledged dirty writes.
                if frozen.grants.try_reserve(1 + usize::from(trim.is_some()) + usize::from(reclaim.is_some())).is_ok() {
                    let blocks = txn.reap_reservation_blocks()?;
                    let (height, _) = txn.space_geometry();
                    reap = frozen.reserve_service(blocks, Operation::DeleteSnapshot,
                        txn.free_capacity(), super::reserve::single_root_service_floor(fs_height, height));
                }
                if reap.is_some() {
                    for _ in 0..super::txn::REAP_PER_COMMIT {
                        preemption_point();
                        if txn.reap_step()?.is_none() { break; }
                    }
                }
            }
            Ok(txn.dead_count())
        })();
        let rest = reaped.map_err(|error| ("prepare-reap", step_errno(error))).and_then(|dead_remaining| {
            let prepared = {
                let _prepare = self.inner.costs.span(CostOp::Commit, CostPhase::PrepareFiles);
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _stage = crate::profile::Step::tagged(crate::profile::TAG_PREPARE_FILES, crate::profile::CK_FILES);
                frozen.commit.prepare_settled_files(self.inner.device.as_ref(), files)
            };
            let prepared = match prepared {
                Ok(prepared) => {
                    let mut slot = slot;
                    Arc::get_mut(&mut slot).expect("the prepared slot is unshared").write(prepared);
                    // SAFETY: the write above initialized the slot's only value.
                    unsafe { slot.assume_init() }
                }
                Err(error) => return Err(("prepare-files", commit_errno(error))),
            };
            let durable_pending = files.pending_summary();
            // N's next view, built here on the copy; install only swaps it in.
            let sb = prepared.superblock();
            let store = self
                .inner
                .cache
                .store(self.inner.device.clone(), sb, &self.inner.decoded)
                .with_pending(&prepared);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let next_step = crate::profile::Step::enter(crate::profile::CK_NEXT_VIEW);
            {
                let _next = self.inner.costs.span(CostOp::Commit, CostPhase::NextFilesView);
                files.next_generation(store, sb).map_err(|error| ("open-next-generation", step_errno(error)))?;
            }
            // N+1's record replays onto a copy of the next view, so a refused
            // replay restarts from the view as installed (DEV-88(3)). The copy
            // is taken here, outside the exclusion, when N+1 has changes.
            let replay = frozen.recorded.load(Ordering::Acquire);
            let replay_copy = if replay && frozen.credits.is_none() {
                Some(files.restart_copy(files.store().sibling())
                    .and_then(|copy| Box::try_new(copy).map_err(|_| ops::Error::ENOMEM))
                    .map_err(|error| ("open-next-generation", step_errno(error)))?)
            } else { None };
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            drop(next_step);
            Ok(Preparation {
                prepared, durable_pending, dead_remaining, reap: reap.take(), trim: trim.take(),
                reclaim: reclaim.take(), touched, trimmed, replay: replay_copy,
            })
        });
        match rest {
            Ok(prepared) => Ok(prepared),
            Err(error) => {
                if let Some(grant) = reap { frozen.ledger.release(grant); }
                if let Some(grant) = trim { frozen.ledger.release(grant); }
                if let Some(grant) = reclaim { frozen.ledger.release(grant); }
                Err(error)
            }
        }
    }
    fn begin_deferred_exact(&self, cost: CostOp) -> Result<Option<ExactAdmission<'_, W>>, Errno> {
        let Some(readers) = self.inner.overlay.get() else { return Ok(None) };
        loop {
            let observed = self.inner.signal.epoch();
            {
                let mut live = readers.live.lock();
                if live.failed {
                    return Err(Errno(EROFS));
                }
                // The worker cannot drain a prefix by waiting on itself.
                // Leave a writeback snapshot eligible for the next pass.
                let worker = matches!(cost, CostOp::Writeback) && self.is_worker();
                if !live.provisional && (!worker || live.queue.is_empty()) && live.queue.begin_exact() {
                    return Ok(Some(ExactAdmission(self)));
                }
                if worker {
                    self.inner.worker_deferred.store(true, Ordering::Release);
                    return Err(Errno(EAGAIN));
                }
            }
            self.mutation_wait(cost, observed, None)?;
        }
    }

    fn exact_mutation_lock<'a>(
        &'a self,
        cost: CostOp,
        legacy_lock: impl FnOnce() -> Result<MountGuard<'a, MountState<W>>, Errno>,
    ) -> Result<(Option<ExactAdmission<'a, W>>, MountGuard<'a, MountState<W>>), Errno> {
        let exact = self.begin_deferred_exact(cost)?;
        let state = if exact.is_some() { self.drain_deferred()? } else { legacy_lock()? };
        Ok((exact, state))
    }

    /// Both data mutators need an installed inode and an attached open
    /// entry before taking the file cache's exclusive I/O lock.
    fn begin_exact_file_edit(
        &self,
        ino: u64,
        cost: CostOp,
    ) -> Result<Option<(ExactAdmission<'_, W>, Arc<VNode>)>, Errno> {
        let Some(exact) = self.begin_deferred_exact(cost)? else { return Ok(None) };
        let mut state = self.drain_deferred()?;
        let attached = self.open_locked(&mut state, ino, None)?;
        Ok(Some((exact, attached)))
    }

    fn drain_deferred(&self) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        let readers = self.inner.overlay.get().expect("exact gate mount");
        loop {
            let observed = self.inner.signal.epoch();
            let state = self.mutation_admission_lock(CostOp::Create)?;
            state.writable()?;
            {
                let mut live = readers.live.lock();
                if live.queue.exact_ready() {
                    // The legacy mutator works on the live transaction. PR 4
                    // integrates its post-images with the overlay.
                    live.legacy = true;
                    return Ok(state);
                }
            }
            drop(state);
            self.await_publication(CostOp::Create, observed)?;
        }
    }

    fn wait_for_deferred_generation(&self, generation: u64, cost: CostOp) -> Result<(), Errno> {
        loop {
            let observed = self.inner.signal.epoch();
            {
                let state = self.mutation_admission_lock(cost)?;
                if state.durable.generation >= generation {
                    return Ok(());
                }
                if state.failed {
                    return Err(Errno(EIO));
                }
            }
            self.await_publication(cost, observed)?;
        }
    }

    fn apply_deferred_prefix(
        &self, state: &mut MountState<W>, prefix: Option<&overlay::Attempt>,
    ) -> Result<(), Errno> {
        let Some(queued) = prefix else { return Ok(()); };
        let record = &queued.record;
        let readers = self.inner.overlay.get().expect("deferred namespace mount");
        let sealed = {
            let mut live = readers.live.lock();
            if live.applied == Some(record.seq) { return Ok(()); }
            let sealed = live.queue.seal();
            assert_eq!(live.queue.sealed().next().map(|queued| queued.record.seq), Some(record.seq));
            sealed
        };
        if sealed {
            #[cfg(test)]
            super::preempt::context::observe(super::preempt::context::Event::DeferredSealed);
        }
        let _victim_pin = checkpoint::persistent(|| match &record.action {
            overlay::Action::Unlink if record.child.nlink == 0 => {
                self.retain_namespace_victim(state, record.ino, record.child)
            }
            overlay::Action::Rename(rename) if rename.victim.nlink == 0 => {
                self.retain_namespace_victim(state, rename.replaced, rename.victim)
            }
            _ => Ok(None),
        })?;
        let result = checkpoint::persistent(|| match &record.action {
            overlay::Action::Create => {
                let birth = record.birth_with_data.unwrap_or(record.child);
                state.files.files.apply_birth(record.dir, record.name(), record.ino, birth, record.child)
            }
            overlay::Action::Link => state.files.link(
                record.ino, record.dir, record.name(), record.child.ctime,
            ),
            overlay::Action::Setattr(attrs, at) => state.files.setattr(record.ino, attrs, *at),
            overlay::Action::Unlink => {
                if state.files.lookup(record.dir, record.name())? != record.ino {
                    return Err(ops::Error::EIO);
                }
                state.files.unlink(record.dir, record.name(), record.child.ctime)
            }
            overlay::Action::Rmdir => {
                if state.files.lookup(record.dir, record.name())? != record.ino {
                    return Err(ops::Error::EIO);
                }
                state.files.rmdir(record.dir, record.name(), record.parent.ctime)
            }
            overlay::Action::Rename(rename) => {
                if state.files.lookup(rename.from_dir, rename.from())? != record.ino
                    || state.files.lookup(record.dir, record.name())? != rename.replaced
                {
                    return Err(ops::Error::EIO);
                }
                state.files.rename(rename.from_dir, rename.from(), record.dir, record.name(), record.child.ctime)
            }
        });
        if let Err(error) = result {
            state.record_metadata(error);
            return Err(step_errno(error));
        }
        match &record.action {
            overlay::Action::Unlink | overlay::Action::Rmdir => {
                state.path_cache.invalidate_name(record.dir, record.name(), matches!(record.action, overlay::Action::Rmdir));
                state.edited(&[record.dir, record.ino], Ok(()))?;
                let pin = Self::take_orphan_cache_pin(state, record.ino);
                state.forget_unlinked_cache(record.ino);
                drop(pin);
            }
            overlay::Action::Rename(rename) => {
                state.path_cache.invalidate_name(rename.from_dir, rename.from(), true);
                state.path_cache.invalidate_name(record.dir, record.name(), true);
                state.edited(&[rename.from_dir, record.dir, record.ino, rename.replaced], Ok(()))?;
                let pin = Self::take_orphan_cache_pin(state, rename.replaced);
                state.forget_unlinked_cache(rename.replaced);
                drop(pin);
            }
            _ => (),
        }
        readers.live.lock().applied = Some(record.seq);
        Ok(())
    }

    /// The heap refused frozen N's preparation (DEV-88(3)), or a request of N's
    /// was refused before the device took it. Drop the copy and keep N,
    /// unchanged since its freeze, for a retry once memory frees. N's
    /// receipts keep waiting and the mount stays writable.
    fn park(&self, mut frozen: Box<FrozenGeneration<W>>, refusal: Errno) -> Result<bool, Errno> {
        // Before `wait_to_retry` looks at what is free.
        drop(frozen.files.take());
        frozen.narrow |= refusal == Errno(ENOMEM);
        {
            let mut state = self.mutation_lock(CostOp::Commit);
            state.wait_to_retry(refusal);
            state.parked = Some(frozen);
        }
        // Waiters re-check; the worker is left to its retry delay, since a
        // wake would run it again at once (review M9).
        self.inner.signal.wake_waiters();
        Err(Errno(ENOMEM))
    }
    /// Freeze the open generation N into its publication (E24 coordinator
    /// 597/601). Called inside the freeze section: every step is a move, a
    /// swap or a fixed-size allocation, except the copy of N's space and
    /// Files state that N's preparation edits (DEV-88(3)), which is taken
    /// before anything moves.
    #[inline(never)]
    fn freeze(
        &self, state: &mut MountState<W>, now_ns: u64, prefix: Option<&overlay::Attempt>,
    ) -> Result<Box<FrozenGeneration<W>>, Errno> {
        // The refusable steps precede the receipt transfer, so a refusal
        // leaves each fsync waiter with the committer, whose failure wakes it.
        // Keep N's two Files views in the same allocation through freeze,
        // publication and a possible park, off the worker's kernel stack.
        let storage = checkpoint::persistent(|| {
            let generation = Box::try_new_uninit().map_err(|_| Errno(ENOMEM))?;
            let recorded = Arc::try_new(AtomicBool::new(false)).map_err(|_| Errno(ENOMEM))?;
            let pages = Arc::try_new(FrozenPages { nodes: OrderedMap::new(), bytes: 0, generation: 0 })
                .map_err(|_| Errno(ENOMEM))?;
            let front = Arc::try_new(Vec::new()).map_err(|_| Errno(ENOMEM))?;
            Ok::<_, Errno>(FreezeStorage { generation, recorded, pages, front })
        })?;
        // 601(1): N's transaction moves out whole; N+1 gets a scratch fork,
        // and N's preparation a copy of N's unfrozen state (DEV-88(3)).
        let store = self.inner.cache.store(self.inner.device.clone(), &state.durable, &self.inner.decoded);
        let preparation = self.inner.cache.store(self.inner.device.clone(), &state.durable, &self.inner.decoded);
        let reader_base = self.inner.overlay.get().map(|_| {
            overlay::BaseSlot::new(&self.inner.mounted_root.device, state.open_generation())
        }).transpose()?;
        let funded = prefix.is_some() || state.deferred.as_ref().is_some_and(|deferred| deferred.credits.is_some());
        let views = if funded {
            (checkpoint::persistent(|| state.files.files.fork(store)).map_err(step_errno)?, None)
        } else {
            let (scratch, files) = state.files.files.fork_restartable(store, preparation).map_err(step_errno)?;
            (scratch, Some(files))
        };
        self.finish_freeze(state, now_ns, prefix, storage, reader_base, views)
    }

    // Transfer the receipts and assemble the frozen view only after the fork
    // returns. The seed and the heap-slot initializer belong to this frame.
    #[inline(never)]
    fn finish_freeze(
        &self,
        state: &mut MountState<W>,
        now_ns: u64,
        prefix: Option<&overlay::Attempt>,
        FreezeStorage { generation, recorded, mut pages, mut front }: FreezeStorage<W>,
        reader_base: Option<overlay::BaseSlot>,
        (scratch, files): (FilesView<W>, Option<FilesView<W>>),
    ) -> Result<Box<FrozenGeneration<W>>, Errno> {
        // BreenFS v2 (design 3.7): N holds each change made so far. Its
        // superblock names the first record number it does not contain and
        // the ring position and entry number of the next entry, which holds
        // the buffered records (those N contains are skipped on top of N).
        // N's dirty pages that no entry holds go in the next entry, so an
        // fsync before N installs is durable on top of N-1 as well.
        if let Some(journal) = state.journal.as_mut() {
            let generation = state.committer.as_ref().map_or(0, Committer::open_generation);
            let record = state.files.journal.as_mut().map_or(0, |records| records.freeze(generation));
            let fields = format::JournalFields { start: journal.start, blocks: journal.blocks,
                seq: journal.next_seq(), head: journal.head(), record };
            journal.frozen_logged = false;
            state.committer.as_mut().ok_or(Errno(EIO))?.set_journal(fields);
        }
        // 601(3): the receipt boundary moves here.
        let commit = state.committer.as_mut().ok_or(Errno(EIO))?.freeze().map_err(|_| Errno(EIO))?;
        let seed = core::mem::replace(&mut state.files.files, scratch);
        state.files.log = Some(ReplayLog::watched(recorded.clone()));
        // The freeze runs with no replay pending, so N-1's list has landed.
        *Arc::get_mut(&mut front).ok_or(Errno(EIO))? = core::mem::take(&mut state.files.front_deferred);
        state.files.front_cancelled = 0;
        if !front.is_empty() {
            super::front::counters::add(&super::front::counters::FROZEN_LISTS, 1);
            state.files.front_in_flight = true;
            state.files.front_frozen = Some(front.clone());
            state.files.front_frozen_applied = 0;
        }
        // N's front-end grants move with N's grants.
        state.files.front_frozen_keys = state.files.front_keys;
        state.files.front_priced_reset();
        if let Some(namespace) = state.files.front.as_mut() {
            namespace.advance(commit.generation() + 1);
        }
        // 601(2): N's pages and touches move whole; N+1 starts with empty maps.
        let frozen = Arc::get_mut(&mut pages).ok_or(Errno(EIO))?;
        frozen.nodes = core::mem::take(&mut state.dirty);
        frozen.bytes = core::mem::take(&mut state.dirty_bytes);
        frozen.generation = commit.generation();
        let dirty_blocks = frozen.bytes / BLOCK_SIZE as u64;
        state.pending = Some(pages.clone());
        let reap = !core::mem::take(&mut state.skip_reap)
            && files.is_some() && !state.closed && !state.reap_shutdown && state.dead_remaining != 0;
        let growing_edits = core::mem::take(&mut state.drain_growth);
        let thrift = state.room_for_data() == 0;
        state.files.replay_bounds = state.durable_pending.and_then(PendingSummary::census)
            .filter(|_| !reap && !thrift && !seed.has_orphans() && !seed.has_trims() && !seed.includes_default_tree()
                && !seed.includes_staging_tree())
            .map(|(pending, _)| {
                // N can allocate at most durable FREE plus eligible PENDING.
                // A four-block node's REF costs 21 slot + 16 value bytes.
                // A data REF costs at most that plus 4 bytes per page, with
                // at most one REF per dirty page. Allocation replaces or
                // consumes a FREE record. Release and promotion replace a
                // REF or a PENDING record with an item of no larger size.
                // Snapshot creation can add one ROOT (21 + 65 + 255).
                let allocation_budget = state.durable.free_blocks.saturating_add(pending)
                    .min(state.durable.total_blocks);
                let node_bytes = allocation_budget / 4 * 37;
                ReplayBounds { frozen_root: seed.root_pointer(), root_growth: None, growing_edits,
                    space_growth_bytes: node_bytes + dirty_blocks * 41 + 341 }
            });
        state.metadata_reserved = 0;
        state.fork_reserved = 0;
        state.replay_held = 0;
        state.landed_short = 0;
        state.releasing = core::mem::take(&mut state.released);
        state.first_write_space = 0;
        state.replay_space = 0;
        let unchanged = state.fresh && dirty_blocks == 0;
        state.fresh = true;
        state.policy = CommitPolicy::new(now_ns);
        // SeqCst: touch() pairs this store with its slot record (x11c M4).
        self.inner.generation.store(commit.generation() + 1, Ordering::SeqCst);
        Ok(Box::write(generation, FrozenGeneration {
            credits: prefix.map(|record| record.credits.clone())
                .or_else(|| state.deferred.as_mut().and_then(|deferred| deferred.credits.take())),
            deferred_prefix: prefix.map(|queued| queued.record.seq),
            reader_base,
            seed,
            files,
            recorded,
            front,
            commit,
            write_join: core::mem::take(&mut state.write_join),
            pages,
            dirty_nodes: core::mem::take(&mut state.dirty_nodes),
            touches: core::mem::take(&mut state.touches),
            // 601(1): admission counts N's grants with N+1's until install.
            grants: core::mem::take(&mut state.grants),
            ledger: state.reservations.clone(),
            reap,
            last: state.damaged.is_some(),
            narrow: state.memory_wait.is_some(),
            single_root: state.roots.len() == 1,
            below_hold: state.below_hold(),
            thrift,
            unchanged,
            free_blocks: state.durable.free_blocks,
            journalled: state.journal.is_some(),
        }))
    }
    /// Frozen N failed before install: fail the mount, N+1's receipts with
    /// it, then N's receipts and grants after the exclusion.
    fn abandon(&self, mut frozen: Box<FrozenGeneration<W>>, branch: &'static str, error: Errno) -> Result<bool, Errno> {
        let abandoned_replay = {
            let mut state = self.mutation_lock(CostOp::Commit);
            let _excluded = self.inner.costs.span(CostOp::Commit, CostPhase::MountExcluded);
            self.latch_overlay();
            state.fail(branch, error);
            state.marked.clear();
            if let Some(committer) = state.committer.as_mut() {
                committer.abandon();
            }
            // N will not be installed, so N+1's record has no view to replay
            // into (764 k2). Left attached, each later open and close on the
            // latched mount grew it (ledger 763). The scratch view and N's
            // pages still serve reads. The pages are freed after the exclusion.
            state.files.detach_replay()
        };
        drop(abandoned_replay);
        frozen.commit.wake(Err(super::commit::Error::EIO));
        for grant in frozen.grants {
            preemption_point();
            frozen.ledger.release(grant);
        }
        self.inner.signal.wake_all();
        Err(if branch == "prepare-reap" { error } else { Errno(EIO) })
    }
    /// BreenFS v2 fsync (design 3.2): one journal entry holding the records
    /// since the last entry and the bytes of each page changed since then,
    /// written to the region and followed by one flush. An `Option` miss when the
    /// journal cannot serve this fsync; the caller then takes a checkpoint.
    /// Success carries the `Flushed` witness the fsync acknowledges with.
    ///
    /// Group commit (design 3.8): the entry is built and its place reserved
    /// under the mount lock, then written and flushed without it. One entry
    /// is in flight at a time; an fsync that finds one waits for it and then
    /// writes the next, which holds the changes made meanwhile, so the
    /// fsyncs that arrive during one entry's write share the next.
    fn journal_sync(&self, node: &VNode) -> Option<Result<super::journal::Flushed, Errno>> {
        use super::journal::fallback::{self as reason, note};
        if node.map.has_dirty() {
            if super::journal_apply::feature() { note(reason::MAPPED_DIRTY); }
            return None;
        }
        loop {
            let guard = match self.mutation_admission_lock(CostOp::Fsync) {
                Ok(guard) => guard,
                Err(error) => return Some(Err(error)),
            };
            if guard.journal.as_ref()?.writing() {
                let epoch = self.inner.signal.epoch();
                drop(guard);
                if let Err(error) = self.inner.signal.wait(epoch, None) {
                    return Some(Err(error));
                }
                continue;
            }
            let (slot, entry, runs) = match self.journal_entry(guard, node) {
                JournalStep::Done(result) => return result,
                JournalStep::Write(slot, entry, runs) => (slot, entry, runs),
            };
            let written = super::journal::JournalState::write(self.inner.device.as_ref(), &slot, &entry, &runs,
                &self.inner.journal_flushes);
            drop(entry);
            drop(runs);
            let refused = matches!(&written, Err(super::commit::Error::BlockRead(error)) if super::btree::ReadCause::from(*error).refused());
            let mut guard = self.mutation_lock(CostOp::Fsync);
            let state = &mut *guard;
            let completed = state.journal.as_mut().map(|journal| journal.complete(slot, written));
            self.inner.signal.wake_waiters();
            let flushed = match completed {
                Some(Ok(flushed)) => flushed,
                // The ring has no whole entry here, so what follows this place
                // would not be replayed. The mount goes on without the journal
                // until a checkpoint holds the entry's changes (`usable`).
                // This fsync takes one.
                _ if refused && state.files.journal.is_some() => {
                    if let Some(records) = state.files.journal.as_mut() { records.refused = true; }
                    if let Some(journal) = state.journal.as_mut() { journal.fallbacks += 1; }
                    note(reason::ALLOCATION);
                    return None;
                }
                _ => {
                    state.fail("journal-append", Errno(EIO));
                    return Some(Err(Errno(EIO)));
                }
            };
            if state.journal.as_ref().is_some_and(|journal| journal.wants_checkpoint(0)) {
                cause_count(cause::RQ_RING, 1);
                self.inner.signal.requested.store(true, Ordering::Release);
                drop(guard);
                self.inner.signal.worker.wake();
            } else {
                // The entry left the orphans to a checkpoint: ask for it at
                // this sync point once they gathered (DEV-302(4)).
                state.ask_for_orphans(ORPHAN_BACKLOG);
            }
            return Some(Ok(flushed));
        }
    }
    /// The locked part of `journal_sync`: check the journal can serve the
    /// fsync, encode the entry and reserve its place. The records and pages
    /// it holds are then no longer pending.
    fn journal_entry(&self, mut guard: MountGuard<'_, MountState<W>>, node: &VNode) -> JournalStep {
        use super::journal::{self, Writer};
        use super::journal_apply::{page_extent, Record};
        use super::journal::fallback::{self as reason, note};
        let state = &mut *guard;
        if state.journal.is_none() { return JournalStep::Done(None) }
        let touched = state.nodes.get(&node.ino).and_then(|entry| entry.touched.as_ref())
            .is_some_and(|times| times.pending());
        let unusable = [
            (state.failed, reason::FAILED),
            (state.overlay.is_some(), reason::OVERLAY),
            (touched, reason::PENDING_TIMES),
            (!state.committer.as_ref().is_some_and(|c| !c.read_only()), reason::COMMITTER),
            (!state.files.journal.as_ref().is_some_and(|records| records.usable(state.durable.generation)),
                reason::RECORDS_FAILED),
            // A read-only mount of this device reads checkpoints only.
            (self.inner.mounted_root.device.beside_readers.load(Ordering::SeqCst) != 0, reason::READERS),
        ];
        let fallback = |state: &mut MountState<W>, why: usize| {
            note(why);
            if let Some(journal) = state.journal.as_mut() { journal.fallbacks += 1; }
            JournalStep::Done(None)
        };
        if let Some(&(_, why)) = unusable.iter().find(|(bad, _)| *bad) {
            return fallback(state, why);
        }
        let MountState { dirty, files, journal, durable, pending, .. } = state;
        let journal = journal.as_mut().expect("journal checked above");
        let records = files.journal.as_ref().expect("records checked above");
        let mut payload = Vec::new();
        if payload.try_reserve(records.bytes.len() + 256).is_err() {
            return fallback(state, reason::ALLOCATION);
        }
        payload.extend_from_slice(&records.bytes);
        let (first_record, named) = (records.first, records.records);
        let mut data = 0usize;
        let mut pages = 0u32;
        let mut writer = Writer::new(&mut payload);
        // The frozen checkpoint's pages that no entry holds come first, so a
        // later version of the same page in the open generation supersedes
        // them at replay (design 4.1).
        let frozen = pending.as_ref().filter(|_| !journal.frozen_logged);
        let layers = frozen.map(|pages| (true, &pages.nodes)).into_iter().chain(core::iter::once((false, &*dirty)));
        let newer: &OrderedMap<u64, GenPages> = dirty;
        // DEV-297(5c) (`journal_apply::per_file`, on by default): the fsynced
        // file's pages and those of each file a buffered rename moved.
        let only = if super::journal_apply::per_file() {
            let found = super::journal_apply::entry_files(node.ino, &records.bytes,
                |dir, name| files.lookup(dir, name).ok());
            let Some(found) = found else { return fallback(state, reason::ALLOCATION) };
            Some(found)
        } else {
            None
        };
        // The pages this entry logs, in layer order (the frozen layer's first,
        // so a later version in the open generation supersedes it at replay).
        // Up to INLINE_DATA_MAX bytes they go inline as DATA records; beyond
        // it, up to OUT_OF_LINE_MAX, each page is one block of the run area
        // after the entry and a DATA_REF record carrying that block's CRC
        // (M2 5a, design 3.3).
        let mut logged: Vec<(u64, u64, Time, Time, &[u8])> = Vec::new();
        let mut failed = false;
        let files_of = layers.flat_map(|(from_frozen, layer)| layer.iter().map(move |(ino, open)| (from_frozen, ino, open)));
        'files: for (from_frozen, &ino, open) in files_of {
            if !open.pages.has_unlogged() { continue; }
            if only.as_ref().is_some_and(|only| !only.contains(&ino)) { continue; }
            let inode = match files.inode(ino) {
                Ok(inode) => inode,
                Err(ops::Error::ENOENT) => continue,
                Err(_) => { failed = true; break; }
            };
            // An unlinked file's bytes do not outlive a crash.
            if inode.nlink == 0 { continue; }
            for page in open.pages.unlogged() {
                // A newer frame supersedes N's even if an earlier entry
                // already logged it. A shrink hides N's pages beyond its
                // cut even after the file grows back over them as holes.
                if from_frozen && newer.get(&ino).is_some_and(|open| {
                    open.pages.frame(page).is_some() || open.hide_frozen_from.is_some_and(|cut| page >= cut)
                }) {
                    continue;
                }
                let offset = page * BLOCK_SIZE as u64;
                let len = page_extent(offset, inode.size);
                let Some(bytes) = open.pages.get(page).filter(|_| len != 0) else { continue };
                data += len;
                if logged.try_reserve(1).is_err() { failed = true; break 'files; }
                logged.push((ino, offset, inode.mtime, inode.ctime, &bytes[..len]));
                if data > journal::OUT_OF_LINE_MAX { break 'files; }
            }
        }
        if failed {
            return fallback(state, reason::RECORDS_FAILED);
        }
        if data > journal::OUT_OF_LINE_MAX {
            return fallback(state, reason::TOO_LARGE);
        }
        let out_of_line = data > journal::INLINE_DATA_MAX;
        let mut runs = Vec::new();
        if out_of_line && runs.try_reserve_exact(logged.len() * BLOCK_SIZE).is_err() {
            return fallback(state, reason::ALLOCATION);
        }
        for &(ino, offset, mtime, ctime, bytes) in &logged {
            if out_of_line {
                let block = (runs.len() / BLOCK_SIZE) as u32;
                let start = runs.len();
                runs.extend_from_slice(bytes);
                runs.resize(start + BLOCK_SIZE, 0);
                let crc = super::crc32c::checksum(&runs[start..]);
                Record::DataRef { ino, offset, mtime, ctime, len: bytes.len() as u32, block, crc }.encode(&mut writer);
            } else {
                Record::Data { ino, offset, mtime, ctime, bytes }.encode(&mut writer);
            }
            pages += 1;
        }
        drop(logged);
        if writer.failed {
            return fallback(state, reason::RECORDS_FAILED);
        }
        if named + pages == 0 {
            // Each change is already in a flushed entry, and no entry is in flight.
            if only.is_none() { journal.frozen_logged = true; }
            return JournalStep::Done(Some(Ok(journal.flushed())));
        }
        let run_blocks = (runs.len() / BLOCK_SIZE) as u64;
        if !journal.fits(journal::entry_blocks(payload.len()) + run_blocks) {
            cause_count(cause::RQ_FULL, 1);
            self.inner.signal.requested.store(true, Ordering::Release);
            self.inner.signal.worker.wake();
            return fallback(state, reason::REGION_FULL);
        }
        let Some(entry) = journal::encode_entry(durable.fs_uuid, first_record, journal.next_seq(),
            self.inner.root_id, (named + pages, pages), &payload, run_blocks) else { return fallback(state, reason::ALLOCATION) };
        let Some(slot) = journal.reserve_entry(journal::entry_blocks(payload.len()) + run_blocks) else {
            return fallback(state, reason::REGION_FULL);
        };
        if only.is_none() { journal.frozen_logged = true; }
        cause_count(cause::ENTRY, 1);
        cause_count(cause::ENTRY_RECORDS, u64::from(named));
        cause_count(cause::ENTRY_BLOCKS, journal::entry_blocks(payload.len()) + run_blocks);
        if let Some(records) = files.journal.as_mut() { records.taken(); }
        match &only {
            None => for open in dirty.values_mut() { open.pages.logged(); },
            Some(only) => for ino in only {
                if let Some(open) = dirty.get_mut(ino) { open.pages.logged(); }
            },
        }
        JournalStep::Write(slot, entry, runs)
    }
    /// Finish any detached batch and one snapshot of the producer queue.
    /// Later arrivals can wait for another caller. Keep the generation open
    /// until these touches and closes join it.
    fn retain_queued<'a>(&'a self, mut state: MountGuard<'a, MountState<W>>, cost: CostOp, deadline: Option<u64>)
        -> (MountGuard<'a, MountState<W>>, Result<(), Errno>)
    {
        let target = state.retained_batches + if state.retained_events.is_empty() { 1 } else { 2 };
        state.retaining_for_sync += 1;
        let mut waited = false;
        let result = loop {
            {
                let _retain = self.inner.costs.span(cost, CostPhase::RetainOpen);
                if let Err(error) = state.retain_open() { break Err(error); }
            }
            if state.retained_batches >= target {
                break Ok(());
            }
            drop(state);
            waited = true;
            preemption_point();
            state = self.mutation_lock(cost);
            if state.failed {
                break Err(Errno(EIO));
            }
            if deadline.is_some_and(|limit| monotonic_ns() >= limit) {
                break Err(Errno(ETIMEDOUT));
            }
            #[cfg(not(test))]
            if crate::task::thread::current_wait_must_unwind() {
                break Err(Errno(EINTR));
            }
            if state.retained_batches >= target {
                break Ok(());
            }
        };
        state.retaining_for_sync -= 1;
        if waited && state.retaining_for_sync == 0 {
            // A pass of the worker that came meanwhile started no commit.
            self.inner.signal.wake_all();
        }
        (state, result)
    }
    fn sync_generation(&self, deadline: Option<u64>, closing: bool) -> Result<(), Errno> {
        let receipt = {
            let mut state = self.mutation_admission_lock(CostOp::Fsync)?;
            if state.failed {
                return Err(Errno(EIO));
            }
            if state.closed && !closing {
                return if self.inner.signal.stop.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err(Errno(EBUSY))
                };
            }
            if state.committer.is_none() {
                return Ok(());
            }
            // The queued touches and closes join this receipt's generation.
            let retained;
            (state, retained) = self.retain_queued(state, CostOp::Fsync, deadline);
            if let Err(error) = retained {
                drop(state);
                // Pressure callers can retry a publication when retention ends.
                self.inner.signal.wake_all();
                return Err(error);
            }
            let committer = state.committer.as_mut().ok_or(Errno(EIO))?;
            if committer.read_only() {
                return Err(Errno(EIO));
            }
            let generation = committer.open_generation();
            let receipt = committer.try_waiter(|receipt| {
                #[cfg(test)]
                if measurement::receipt_refused() { return None; }
                Arc::try_new(receipt).ok()
            });
            cause_count(cause::RQ_SYNC, 1);
            self.inner.signal.requested.store(true, Ordering::Release);
            // A refused receipt waits for the durable generation instead
            // (E1-15 review M4). A caller that changed the open generation
            // before this sync, as a snapshot request does, must not learn
            // ENOMEM for a change the next commit publishes.
            receipt.map_or(SyncReceipt::Generation(generation), SyncReceipt::Waiter)
        };
        self.inner.signal.worker.wake();
        loop {
            let observed = self.inner.signal.epoch();
            if let Some(result) = self.sync_result(&receipt) {
                return result;
            }
            if deadline.is_some_and(|limit| monotonic_ns() >= limit) {
                #[cfg(test)]
                measurement::sync_timed_out();
                return Err(Errno(ETIMEDOUT));
            }
            // Host conformance drives the same worker pass explicitly. Kernel
            // callers only sleep; the mount's commit kthread performs the I/O
            // and retries a pass that returned ENOMEM.
            #[cfg(test)]
            if !self.inner.host_sync_waits.load(Ordering::Acquire) {
                if let Err(error) = measurement::stand_in(self) {
                    if error != Errno(ENOMEM) { return Err(error); }
                }
            }
            if self.sync_result(&receipt).is_none() {
                self.mutation_wait(CostOp::Fsync, observed, deadline)?;
            }
        }
    }
    /// The outcome a sync's receipt reports, once it has one.
    fn sync_result(&self, receipt: &SyncReceipt) -> Option<Result<(), Errno>> {
        match receipt {
            SyncReceipt::Waiter(waiter) => waiter.result().map(|result| result.map_err(|_| Errno(EIO))),
            SyncReceipt::Generation(generation) => {
                let state = self.inner.state.lock();
                if state.failed {
                    return Some(Err(Errno(EIO)));
                }
                if state.durable.generation >= *generation {
                    return Some(Ok(()));
                }
                // An earlier publication may have taken the request.
                cause_count(cause::RQ_SYNC, 1);
                self.inner.signal.requested.store(true, Ordering::Release);
                drop(state);
                self.inner.signal.worker.wake();
                None
            }
        }
    }
    // A batch pins its durable generation under the state lock and walks it
    // with the lock released (design 7.3a). The pin keeps the generation's
    // blocks from reuse; the lock is retaken only to record progress.
    fn scrub_pass(&self, budget: usize) -> Result<ScrubPass, Errno> {
        const OVER: ScrubPass = ScrubPass { running: false, bytes: 0, reads: 0 };
        let signal = &self.inner.scrub_signal;
        let (root, generation, mut walk, pin) = {
            let mut state = self.inner.state.lock();
            if state.scrub_state != SCRUB_RUNNING {
                return Ok(OVER);
            }
            if state.closed || signal.stop.load(Ordering::Acquire) {
                state.scrub_state = SCRUB_CANCELLED;
                #[cfg(test)]
                signal.started.store(false, Ordering::Release);
                return Ok(OVER);
            }
            let (sb, pin) = self.pin_view(&state)?;
            let walk = state.scrub.take().ok_or(Errno(EIO))?;
            state.scrub_progress = Some(scrub_progress(&walk));
            (sb.space_root, sb.generation, walk, pin)
        };
        let reads = walk.reads();
        let result = walk.step(&super::commit::DeviceStore(self.inner.device.as_ref()),
            root, generation, budget);
        let reads = walk.reads() - reads;
        drop(pin);
        let completion = walk.completion();
        let mut state = self.inner.state.lock();
        state.scrub = Some(walk);
        state.scrub_progress = None;
        if state.scrub_state != SCRUB_RUNNING {
            // Stopped or restarted while the batch walked unlocked.
            return Ok(OVER);
        }
        match result {
            Err(error) => {
                state.scrub_state = SCRUB_FAILED;
                #[cfg(test)]
                signal.started.store(false, Ordering::Release);
                Err(errno(error.into()))
            }
            Ok(bytes) => {
                if let Some(done) = completion {
                    state.scrub_state = SCRUB_DONE;
                    if !state.read_only() {
                        if let Some(committer) = state.committer.as_mut() {
                            committer.record_scrub(done.generation, done.errors);
                        }
                    }
                    #[cfg(test)]
                    signal.started.store(false, Ordering::Release);
                }
                Ok(ScrubPass { running: completion.is_none(), bytes, reads })
            }
        }
    }
    fn start_scrub(&self) -> Result<(), Errno> {
        let signal = &self.inner.scrub_signal;
        {
            let mut state = self.inner.state.lock();
            if state.closed || signal.started.swap(true, Ordering::AcqRel) {
                return Err(Errno(EBUSY));
            }
            state.scrub = Some(Scrub::new());
            state.scrub_state = SCRUB_RUNNING;
            signal.stop.store(false, Ordering::Release);
        }
        #[cfg(not(test))]
        {
            let mount = Arc::downgrade(&self.inner);
            let signal = signal.clone();
            // The requests of the whole disk, whichever filesystem makes them. A
            // loop device's file is on a disk that this one says nothing about.
            let device = &self.inner.device;
            let disk = if device.stacked() {
                None
            } else {
                crate::block::stats::of(device.extent().disk, 0)
            };
            if crate::task::kthread::kthread_run(move || {
                let mut pace = scrub::Pace::new(monotonic_ns());
                let mut begun = None;
                'service: loop {
                    let Some(inner) = mount.upgrade() else { break; };
                    let fs = Self { inner };
                    // Match the commit worker's I/O context on both arches.
                    // As the commit worker, a park::Braked pass (E2.2, design §3.2).
                    let braked = crate::task::park::Braked::new();
                    let pass = fs.scrub_pass(pace.budget());
                    drop(fs);
                    drop(braked);
                    let Ok(ScrubPass { running: true, bytes, reads }) = pass else { break; };
                    let before = core::mem::replace(&mut begun, disk.map(|disk| disk.begun()));
                    // Anything but the scrub's own requests since the pass before
                    // is someone else's. Nor is a disk idle that nothing counts.
                    let others = before.zip(begun).is_none_or(|(before, now)| now - before != reads);
                    // Spurious wakes cannot consume the next batch.
                    let deadline = pace.after(monotonic_ns(), bytes, others);
                    while !signal.stop.load(Ordering::Acquire) && monotonic_ns() < deadline {
                        let observed = signal.epoch();
                        if !signal.stop.load(Ordering::Acquire)
                            && signal.wait(observed, Some(deadline)).is_err()
                        {
                            break 'service;
                        }
                    }
                }
                signal.started.store(false, Ordering::Release);
                signal.wake_waiters();
            }, "breenfs-scrub").is_err() {
                let mut state = self.inner.state.lock();
                state.scrub_state = SCRUB_FAILED;
                self.inner.scrub_signal.started.store(false, Ordering::Release);
                self.inner.scrub_signal.wake_waiters();
                return Err(Errno(ENOMEM));
            }
        }
        Ok(())
    }
    fn stop_mount(&self, removal: Option<&str>, deadline: u64) -> Result<(), Errno> {
        // Once shutdown changes admission it must finish its barrier even
        // if SIGKILL arrives, as with the other lock-owning kernel sections.
        #[cfg(not(test))]
        let _custody = crate::task::thread::KillCustody::try_enter().ok_or(Errno(EINTR))?;
        // EBUSY while another thread stops this mount.
        let _stopping = self.inner.stopping.enter(deadline)?;
        let before = {
            let mut state = self.inner.state.lock();
            if state.closed {
                // A stop that ended, whose caller then refused the unmount.
                let ended = self.inner.signal.stop.load(Ordering::Acquire) && !self.inner.signal.started.load(Ordering::Acquire)
                    && !self.inner.scrub_signal.started.load(Ordering::Acquire);
                if !ended { return Err(Errno(EBUSY)); }
                Some(if state.failed { Err(Errno(EIO)) } else { Ok(()) })
            } else {
                // Mapping writeback can request commits before admission closes.
                // Those shutdown generations must not perform background reclamation.
                state.reap_shutdown = true;
                None
            }
        };
        // The machine goes down.
        let last = removal.is_none();
        let stopped = match before {
            Some(result) => Ok(result),
            None => self.stop_service(last, deadline),
        };
        // Each step that cannot end now comes here, and the mount goes on whole
        // until it is asked to stop again: with its changes, its worker, and
        // its mappings. Only a scrub that ran stays canceled.
        let result = match stopped {
            Ok(result) => result,
            Err(error) => {
                let mut state = self.inner.state.lock();
                state.closed = false;
                // As `writes_out_first` left it for a damaged volume.
                state.reap_shutdown = state.damaged.is_some();
                drop(state);
                // The worker found no mapping to serve while this was closed.
                self.request_eviction();
                return Err(match error {
                    Errno(ETIMEDOUT) if self.inner.device.stacked() => Errno(EBUSY),
                    // `unmount::stop_for_good` asks again after this one.
                    Errno(EINTR) if last => Errno(EAGAIN),
                    error => error,
                });
            }
        };
        // Drop service-owned VNodes before VFS checks external mount custody.
        // A live binding still owns its VNode; init_service re-pins it if the
        // caller refuses unmount and resumes this mount.
        let (kept, failed) = {
            let mut state = self.inner.state.lock();
            for entry in state.nodes.values_mut() {
                entry.mapped = None;
            }
            // The kept caches hold this mount's filesystem (4.2).
            (state.with_caches_mut(core::mem::take), state.failed)
        };
        drop(kept);
        // What a failed commit staged would refuse the blocks of the device's
        // next mount, as the device and its cache outlive this one.
        if self.inner.writable && (self.inner.device.stacked() || failed) {
            self.inner.cache.buffers().discard_abandoned(self.inner.device.identity());
        }
        teardown_result(removal, result)
    }
    /// The steps of `stop_mount`: write everything out, close admission, and
    /// end the scrub and the worker. What became of the last changes, once
    /// nothing of the mount runs; or why that cannot be now, which leaves what
    /// was set to the caller.
    fn stop_service(&self, last: bool, deadline: u64) -> Result<Result<(), Errno>, Errno> {
        let stacked = self.inner.device.stacked();
        // Writeback uses mutation admission, so stage before closing it.
        // Pages without space are lost when the machine goes down, whatever
        // this does. The rest is committed first.
        let mut full = false;
        // The freeze wrote everything out, and nothing changed since.
        let frozen = !last && self.inner.freeze.is_frozen();
        let mapped = if frozen {
            Ok(())
        } else if last {
            self.sync_mappings_that_fit(deadline).map(|passed_over| full = passed_over)
        } else {
            self.sync_mappings(Some(deadline))
        };
        if frozen {
            let mut state = self.inner.state.lock();
            if let Some(branch) = state.damaged {
                state.fail(branch, Errno(EIO));
            }
        } else {
            if mapped == Err(Errno(EIO)) {
                self.inner.state.lock().writes_out_first("shutdown-sync");
            }
            self.await_write_out(deadline);
        }
        // Only what the disk said fails the volume, and the time that its
        // disk did not keep as the machine goes down. After any other error
        // the pages are dirty still, for the next try. The time can also pass
        // while the filesystem that holds a loop device's file is frozen or
        // short of memory.
        match mapped {
            Ok(()) | Err(Errno(EIO)) => {}
            Err(Errno(ETIMEDOUT)) if last && !stacked => {}
            Err(error) => return Err(error),
        }
        // Close mutation admission before requesting the final generation.
        // The worker remains live until that generation's receipt completes.
        let (waited_before, waits_before) = {
            let mut state = self.inner.state.lock();
            state.closed = true;
            state.stops += 1;
            state.memory_waiting()
        };
        self.stop_scrub(deadline)?;
        let result = if frozen { Ok(()) } else { mapped.and_then(|()| self.sync_generation(Some(deadline), true)) };
        if let Err(error) = result {
            let mut state = self.inner.state.lock();
            // N can install between the sync's deadline and this lock, which
            // clears the parked slot and the memory wait (review C2): the
            // timeout was spent waiting for memory if N waited when the sync
            // began, a step was refused during it, or N waits now.
            let (waiting, waits) = state.memory_waiting();
            let waited = waited_before || waiting || waits != waits_before;
            // An allocation refusal is not a storage failure (DEV-79(3b),
            // review C7): the sync's retention was refused, or its deadline
            // passed while N waits for memory. Report ENOMEM, so the caller
            // can retry teardown, as after a refused writeback above.
            let late = error == Errno(ETIMEDOUT);
            // Nor is it one that an unmount had too little time. It is asked
            // for again, and the mount goes on until then. Only as the machine
            // goes down is what the disk did not take in time lost.
            if !state.failed && error != Errno(EIO) && (!late || waited || !last) {
                return Err(if late && waited { Errno(ENOMEM) } else { error });
            }
            state.fail("shutdown-sync", error);
        }
        // The last generation is settled, perhaps just in time. The worker of a
        // loop mount gets some more to end its pass.
        self.stop_worker(if stacked { monotonic_ns().saturating_add(10_000_000_000) } else { deadline })?;
        // A generation parked for memory still holds receipts and grants
        // (review C7). No worker is left that prepares it again.
        let parked = self.inner.state.lock().parked.take();
        if let Some(parked) = parked {
            let _ = self.abandon(parked, "parked", Errno(EIO));
        }
        Ok(if full { result.and(Err(Errno(ENOSPC))) } else { result })
    }
    /// End the commit worker. After an error it goes on as before.
    fn stop_worker(&self, mut deadline: u64) -> Result<(), Errno> {
        let signal = &self.inner.signal;
        signal.end_worker();
        #[cfg(test)]
        if !measurement::worker_stays() { signal.started.store(false, Ordering::Release); }
        while signal.started.load(Ordering::Acquire) {
            let observed = signal.epoch();
            let waited = if monotonic_ns() >= deadline {
                Err(Errno(ETIMEDOUT))
            } else if signal.started.load(Ordering::Acquire) {
                signal.wait(observed, Some(deadline))
            } else {
                Ok(())
            };
            if let Err(error) = waited {
                if signal.keep_worker() { return Err(error); }
                // It is past its last pass and ends without the disk.
                deadline = u64::MAX;
                preemption_point();
            }
        }
        Ok(())
    }
    fn stop_scrub(&self, deadline: u64) -> Result<(), Errno> {
        let signal = &self.inner.scrub_signal;
        signal.stop.store(true, Ordering::Release);
        signal.wake_waiters();
        #[cfg(test)]
        self.scrub_pass(super::format::NODE_SIZE)?;
        while signal.started.load(Ordering::Acquire) {
            let observed = signal.epoch();
            if monotonic_ns() >= deadline { return Err(Errno(ETIMEDOUT)); }
            if signal.started.load(Ordering::Acquire) {
                signal.wait(observed, Some(deadline))?;
            }
        }
        Ok(())
    }
    fn scrub_status(&self) -> ScrubStatus {
        let state = self.inner.state.lock();
        let mut status = ScrubStatus {
            state: state.scrub_state,
            last_scrub_generation: state.durable.last_scrub_generation,
            last_scrub_errors: state.durable.last_scrub_errors,
            ..ScrubStatus::default()
        };
        // A batch walking with the lock released left its progress here.
        let progress = state.scrub.as_ref().map(scrub_progress).or(state.scrub_progress);
        if let Some(progress) = progress {
            status.bytes_scanned = progress.bytes_scanned;
            status.errors = progress.errors;
            status.bad = progress.bad;
            status.bad_count = progress.bad_count;
        }
        status
    }
    /// fsync (docs/plans/e3-page-cache.md 11.6). A file with no mapped
    /// stores whose last change is durable returns at once and joins no
    /// generation. Through a description (`seen`, the writeback error
    /// sequence it last saw), a failed generation that held the file's
    /// changes is reported once, and a description opened after the
    /// failure is not blamed for it. On a failed mount, a file whose cache
    /// still holds dirty pages returns EIO through any description: those
    /// stores, including ones made through a writable binding after the
    /// latch, can no longer reach the disk.
    /// claim-lint:ok: tools/breenfs-host-tests/src/dirty_frames.rs a_mapped_store_on_a_latched_mount_is_not_reported_durable.
    fn fsync_seen(&self, node: &VNode, seen: Option<&AtomicU64>) -> Result<(), Errno> {
        let _operation = self.inner.costs.span(CostOp::Fsync, CostPhase::Operation);
        self.check_node(node)?;
        let report = |result: Result<(), Errno>| {
            let Some(seen) = seen else { return result };
            let now = node.map.wb_err_seq();
            if seen.swap(now, Ordering::AcqRel) != now {
                return Err(Errno(EIO));
            }
            result
        };
        let (clean, deferred_target) = {
            let state = self.mutation_admission_lock(CostOp::Fsync)?;
            if state.failed && state.overlay.is_none() {
                let lost = seen.is_none() || node.map.has_dirty();
                return report(if lost { Err(Errno(EIO)) } else { Ok(()) });
            }
            let durable = state.durable.generation;
            let touched = if state.overlay.is_some() {
                node.pin::<NodePin<W>>().is_some_and(|pin| pin.touched.pending())
            } else {
                state.nodes.get(&node.ino).and_then(|entry| entry.touched.as_ref())
                    .is_some_and(|times| times.pending())
            };
            let queued = self.inner.overlay.get().map(|readers| {
                let live = readers.live.lock();
                (live.required_generation(Some(node.ino)), live.failed)
            });
            let target = queued.and_then(|(target, _)| target);
            let changed = touched || node.map.has_dirty() || node.map.last_change() > durable
                || target.is_some();
            if state.failed {
                let lost = if queued.is_some_and(|(_, failed)| failed) {
                    changed
                } else {
                    seen.is_none() || node.map.has_dirty()
                };
                return report(if lost { Err(Errno(EIO)) } else { Ok(()) });
            }
            (!changed, target)
        };
        if clean {
            return report(Ok(()));
        }
        let result = match self.journal_sync(node) {
            // The journal path succeeds only on its Flushed witness (design 3.5).
            Some(result) => result.map(super::journal::Flushed::acknowledge),
            None if node.map.has_dirty() => crate::memory::file_map::sync_range(node, 0, u64::MAX),
            None => {
                cause_count(cause::FSYNC_GEN, 1);
                self.sync_generation(None, false)
            }
        };
        report(result.and_then(|()| {
            if let Some(target) = deferred_target {
                self.wait_for_deferred_generation(target, CostOp::Fsync)?;
            }
            Ok(())
        }))
    }
    /// Change the open generation's pages of `ino` (E24 coordinator 601(2)).
    /// A page the change only partly covers starts from the frozen
    /// generation's copy when one is visible, else from the open generation's
    /// Files view; a frozen page is copied, not changed.
    ///
    /// The page reads are a no-wait pass (design 7.3a row 1): a page that is
    /// neither in memory nor in `staged` is recorded there and the edit
    /// fails with EAGAIN before it changes the dirty map (DirtyPages
    /// prepares its pages first). The caller then stages it (`stage`) and repeats
    /// its admission.
    fn edit_pages<T>(
        &self,
        state: &mut MountState<W>,
        ino: u64,
        branch: &'static str,
        staged: &mut Staged,
        edit: impl FnOnce(&mut GenPages, &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>) -> Result<T, Errno>,
    ) -> Result<T, Errno> {
        // These reads stay outside the I7 exceptions, inside a mutation's.
        let _strict = i7::strict();
        state.nodes.try_get_or_insert_with(ino, NodeState::default).map_err(|_| Errno(ENOMEM))?;
        state.reserve_dirty(ino)?;
        let dirty_before = state.dirty_bytes;
        let mut bad_metadata = None;
        let result = {
            let MountState { files, dirty, dirty_bytes, pending, installed, .. } = state;
            let open = dirty.get_mut(&ino).ok_or(Errno(EIO))?;
            let before = open.pages.bytes();
            let hidden = open.hide_frozen_from;
            let frozen = pending.as_ref().or(installed.as_ref()).and_then(|pages| pages.nodes.get(&ino));
            let decoded = &self.inner.decoded;
            let mut read = |off: u64, page: &mut [u8]| -> Result<(), Errno> {
                let index = off / BLOCK_SIZE as u64;
                if let Some(old) = frozen.filter(|_| hidden.is_none_or(|from| index < from))
                    .and_then(|frozen| frozen.pages.get(index))
                {
                    page.copy_from_slice(old);
                    return Ok(());
                }
                decoded.begin_pass(core::mem::take(&mut staged.held));
                let mut deferral = StagedFills {
                    staged: &mut *staged,
                };
                let result = files.read_runs(self.inner.data.as_ref(), ino, off, page, &mut |_, _| {},
                    Some(&mut deferral));
                let (wanted, held) = decoded.end_pass();
                staged.held = held;
                staged.nodes.append(wanted).map_err(|_| Errno(ENOMEM))?;
                if staged.needs_io() {
                    return Err(Errno(EAGAIN));
                }
                result.map_err(|error| {
                    match error {
                        ReadError::Metadata(error) => {
                            bad_metadata = Some(error);
                            errno(error)
                        }
                        ReadError::Device(error) => read_cause_errno(error.into()),
                        ReadError::Data => Errno(EIO),
                    }
                })?;
                Ok(())
            };
            let result = edit(open, &mut read);
            *dirty_bytes = *dirty_bytes - before + open.pages.bytes();
            result
        };
        // Pages a truncation dropped leave the charge; the holder's admitted
        // pages stay charged until its write publishes them (11.5).
        if state.dirty_bytes < dirty_before {
            state.settle_dirty(true);
        }
        if let Some(error) = bad_metadata {
            state.record_metadata(error);
            if latches_on_read(error) && !state.writes_out_first(branch) { state.fail(branch, Errno(EIO)); }
        }
        result
    }
    /// Whether an extent of `ino` covers byte `floor`, read as a no-wait
    /// pass (design 7.3a row 1, review M5 on #3310): the lookup is not a
    /// tree edit. A cold node it needs gives no answer, and `staged` then
    /// records the node for `stage`.
    fn tail_backed(
        &self,
        state: &mut MountState<W>,
        ino: u64,
        floor: u64,
        staged: &mut Staged,
    ) -> Result<Option<bool>, Errno> {
        let _strict = i7::strict();
        self.inner.decoded.begin_pass(core::mem::take(&mut staged.held));
        // One lookup at the tail block, not the file's extent list (review M4).
        // The pass also reads each node that the shrink's trim batch reads
        // after it under the mount lock (lock_order).
        let result = state.files.read_batch(ino, floor).and_then(|_| state.files.backs(ino, floor));
        let (wanted, held) = self.inner.decoded.end_pass();
        staged.held = held;
        if !wanted.is_empty() {
            staged.nodes.append(wanted).map_err(|_| Errno(ENOMEM))?;
            return Ok(None);
        }
        Ok(Some(state.observed(result)?))
    }
    /// After an edit refused for a cold page (design 7.3a row 1): pin the
    /// durable generation, release the lock, and read the nodes and pages the
    /// edit needs into `staged`, checked against their REF checksums.
    fn stage(&self, state: MountGuard<'_, MountState<W>>, staged: &mut Staged) -> Result<(), Errno> {
        let pin = self.inner.mounted_root.device.pin(state.durable.generation)?;
        let nodes = core::mem::take(&mut staged.nodes);
        let fetcher = state.files.files.store().fetcher(nodes.ceiling());
        drop(state);
        self.fetch_nodes(&fetcher, &nodes, &mut staged.held, false)?;
        for run in core::mem::take(&mut staged.wanted) {
            preemption_point();
            let blocks = read_run(self.inner.data.as_ref(), &run)?;
            let skip = (run.lo - run.first) as usize;
            let take = (run.hi - run.lo) as usize;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(take).map_err(|_| Errno(ENOMEM))?;
            bytes.extend_from_slice(&blocks[skip..skip + take]);
            staged.pages.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            staged.pages.push((run, bytes));
        }
        drop(pin);
        Ok(())
    }
    /// A snapshot request or a staging attach found the volume changed again
    /// since it wrote it out, for the `lost`th time. After a few it holds the
    /// other writers back, so that it ends however busy they are (#3544).
    /// `hold` is its own admission.
    fn hold_writers<'a>(
        &'a self, lost: &mut u32, pause: &mut Option<crate::fs::vfs::freeze::Pause<'a>>,
        hold: &crate::fs::vfs::freeze::WriteHold<'_>,
    ) -> Result<(), Errno> {
        // Most requests win the first round. These give a busy one its chance
        // without a wait for anyone.
        const PATIENCE: u32 = 3;
        *lost += 1;
        if *lost > PATIENCE && pause.is_none() {
            *pause = self.inner.freeze.pause(hold)?;
        }
        Ok(())
    }
    fn snapshot_request(&self, request: &SnapshotRequest, create: bool) -> Result<(), Errno> {
        // It waits out a freeze, as the other changes of a volume do (`ioctl`).
        let hold = &self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let name = snapshot_name(request)?;
        let empty = request.flags == SNAPSHOT_EMPTY;
        if (!create && request.flags != 0)
            || (create && !matches!(request.flags, 0 | SNAPSHOT_READ_ONLY | SNAPSHOT_EMPTY))
        {
            return Err(Errno(EINVAL));
        }
        // Mutation permission precedes any fsync-class work on a read mount.
        self.foreground_lock()?.writable()?;
        let (mut lost, mut pause) = (0, None);
        if create {
            // The closed orphans owed at the request, in inode order, the
            // first of them that may still be owed, the live tree and free
            // stock the last publication left while some were, and how many
            // publications in a row have left them as they were.
            let mut owed: Option<Vec<u64>> = None;
            let mut next = 0;
            let mut last_volume = None;
            let mut unchanged = 0;
            loop {
                #[cfg(test)] measurement::snapshot_syncing();
                // The first rounds took the mapped stores made before the
                // request. Others, made since, are not waited for.
                if pause.is_some() { self.publish_open_generation()?; } else { self.sync_mount()?; }
                #[cfg(test)] measurement::snapshot_synced();
                let (_exact, mut state) = self.exact_mutation_lock(CostOp::Create, || self.foreground_lock())?;
                state.writable()?;
                // A writer may have won admission after the receipt. Close
                // that generation too: sharing a tree already private in G
                // would let subsequent writes change the snapshot's contents.
                // Snapshot the materialized view, not a scratch one (x11c M2).
                if !state.fresh || state.pending.is_some() || state.replaying() {
                    drop(state);
                    self.hold_writers(&mut lost, &mut pause, hold)?;
                    continue;
                }
                // A second ROOT waits for the closed orphans a one-ROOT
                // volume still owes outside main's reclaim (#3572 review):
                // the snapshot would keep the closed files, and the volume
                // would then reclaim each only when its whole deletion fits
                // (DEV-266(2)).
                // DEV-265(2b): it waits only for those owed at the request,
                // listed after the first sync has applied the closes made
                // before it, so orphans closed later cannot extend the wait.
                // The list is read from in-core flags once; each later check
                // looks up from the first that may still be owed, in inode
                // order, which is the order the service takes them in, so
                // the whole wait makes about one lookup per listed orphan
                // and per publication, and reads no item. A publication that
                // leaves the live tree and the free stock as they were made
                // no progress, but one alone does not end the wait
                // (DEV-357(3e)): the cleanup service steps only when FREE
                // covers its grant, and a step's releases reach FREE only
                // through the reuse quarantine, at the second checkpoint
                // after the one that released them. A publication between
                // can find the next step unfunded while the following one
                // funds it. So the request ends with ENOSPC when the volume
                // has stayed as it was for as many publications as that
                // quarantine lasts: by then the service's releases have
                // reached FREE, and on a quiet mount no later publication
                // would step either (the volume is at its floor). Space a
                // reader's pin holds stays PENDING past that wait; it waits
                // on the reader, not the service. Otherwise the request
                // keeps waiting; it has no EAGAIN return.
                if owed.is_none() {
                    let listed = state.files.owed_orphans();
                    owed = Some(state.observed(listed)?);
                }
                let list = owed.as_deref().unwrap_or_default();
                while next < list.len() && !state.files.owes_orphan(list[next]) { next += 1; }
                if next < list.len() {
                    // Space::promote: a release at R reaches FREE at R + 2.
                    const QUARANTINE: u32 = 2;
                    let volume = (state.files.root_pointer(), state.files.free_capacity());
                    unchanged = if last_volume == Some(volume) { unchanged + 1 } else { 0 };
                    if unchanged >= QUARANTINE {
                        return Err(Errno(ENOSPC));
                    }
                    last_volume = Some(volume);
                    drop(state);
                    continue;
                }
                state.protect_edit()?;
                // The root table's copy of the name, and its entry, come
                // before the change (review C6).
                let owned = format::copied(name).map_err(|_| Errno(ENOMEM))?;
                state.roots.reserve_inserts(1).map_err(|_| Errno(ENOMEM))?;
                let edits = if empty { 2 } else { 1 };
                let grant = match state.reserve_metadata(&[2], edits, false, false, Operation::CreateRoot) {
                    Ok(grant) => grant,
                    // Space the reuse quarantine holds reaches FREE at a later
                    // checkpoint. Wait for it as any metadata admission does,
                    // with the same publication bound (DEV-357(3e)); the wait
                    // unlocks the mount, so the request starts over unless
                    // what it checked above still holds.
                    Err(AdmissionError::Denied(_)) => {
                        let (relocked, grant) = self.reserve_with_pressure(CostOp::Create, state,
                            || self.mutation_admission_lock(CostOp::Create),
                            |state| state.reserve_metadata(&[2], edits, false, false, Operation::CreateRoot))?;
                        state = relocked;
                        while next < list.len() && !state.files.owes_orphan(list[next]) { next += 1; }
                        if !state.fresh || state.pending.is_some() || state.replaying() || next < list.len() {
                            state.reservations.release(grant);
                            drop(state);
                            self.hold_writers(&mut lost, &mut pause, hold)?;
                            continue;
                        }
                        state.roots.reserve_inserts(1).map_err(|_| Errno(ENOMEM))?;
                        grant
                    }
                    Err(error) => return Err(error.into()),
                };
                let result = if empty {
                    state.files.create_empty_root(name, now())
                } else {
                    state.files.snapshot(name, request.flags & SNAPSHOT_READ_ONLY != 0)
                };
                let id = state.finish_metadata(&[], grant, result)?;
                state.roots.insert_reserved(id, (owned, request.flags & SNAPSHOT_READ_ONLY));
                drop(state);
                drop(pause);
                return self.sync_after_change();
            }
        }
        // Under the state lock the delete marks its root and hands the mark
        // to the generation that carries the removal; it syncs with no lock
        // held, and the install clears the mark (7.3a, review M7).
        loop {
            let (_exact, mut state) = self.exact_mutation_lock(CostOp::Unlink, || self.foreground_lock())?;
            state.writable()?;
            let id = state.roots.iter().find(|(_, (root, _))| root == name)
                .map(|(&id, _)| id).ok_or(Errno(ENOENT))?;
            if state.roots.len() == 2 && (!state.fresh || state.pending.is_some() || state.replaying()) {
                drop(state);
                self.publish_open_generation()?;
                #[cfg(test)] measurement::snapshot_synced();
                self.hold_writers(&mut lost, &mut pause, hold)?;
                continue;
            }
            let selecting = self.inner.mounted_root.device.select(id)?;
            self.check_root_unmounted(id)?;
            state.protect_edit()?;
            state.marked.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            if state.roots.len() == 2 {
                state.settle_release(Operation::DeleteSnapshot,
                    self.inner.mounted_root.device.reuse_bound(), |files| files.delete_root(name))?;
                state.edited(&[], Ok(()))?;
            } else {
                let grant = state.reserve_metadata(&[2], 1, false, false, Operation::DeleteSnapshot)?;
                let result = state.files.delete_root(name);
                state.finish_metadata(&[], grant, result)?;
            }
            state.roots.remove(&id);
            state.skip_reap = true;
            let generation = state.open_generation();
            state.marked.push((generation, selecting));
            break;
        }
        drop(pause);
        self.sync_after_change()
    }
    /// Publish the open generation, and the deferred generation it needs,
    /// without writing back dirty mappings. The last-snapshot delete waits
    /// for this before its settled trial: main's delete only published the
    /// generation, and a mapping's writeback can need an ordinary grant the
    /// deletion does not (#3542 review).
    fn publish_open_generation(&self) -> Result<(), Errno> {
        let target = self.inner.overlay.get()
            .and_then(|readers| readers.live.lock().required_generation(None));
        self.sync_generation(None, false)?;
        if let Some(target) = target {
            self.wait_for_deferred_generation(target, CostOp::Fsync)?;
        }
        Ok(())
    }
    /// The sync after a snapshot change. The change is made, so a refused
    /// retention or publication waits for memory and syncs again: ENOMEM
    /// would report a change that happened as one refused (review M11).
    /// fsync waiters wait the same way (DEV-88(3)).
    fn sync_after_change(&self) -> Result<(), Errno> {
        // One page-daemon period, as the commit worker waits (init_service).
        const MEMORY_RETRY_NS: u64 = 200_000_000;
        loop {
            match self.sync_generation(None, false) {
                Err(Errno(ENOMEM)) => {}
                result => return result,
            }
            // A fatal signal ends the wait, as in sync_generation's own loop.
            #[cfg(not(test))]
            if crate::task::thread::current_wait_must_unwind() {
                return Err(Errno(EINTR));
            }
            let observed = self.inner.signal.epoch();
            self.inner.signal.wait(observed, Some(monotonic_ns().saturating_add(MEMORY_RETRY_NS)))?;
        }
    }
    fn snapshot_rename(&self, request: &SnapshotRename) -> Result<(), Errno> {
        let _mutation = i7::exception("mutation");
        if request.from.flags != 0 || request.to.flags != 0 {
            return Err(Errno(EINVAL));
        }
        let from = snapshot_name(&request.from)?;
        let to = snapshot_name(&request.to)?;
        // As a delete does: the mark lives until the rename's generation
        // installs (review M7).
        {
            let (_exact, mut state) = self.exact_mutation_lock(CostOp::Rename, || self.foreground_lock())?;
            state.writable()?;
            let (&id, (_, flags)) = state.roots.iter().find(|(_, (name, _))| name == from)
                .ok_or(Errno(ENOENT))?;
            let flags = *flags;
            let selecting = self.inner.mounted_root.device.select(id)?;
            self.check_root_unmounted(id)?;
            state.protect_edit()?;
            state.marked.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            let owned = format::copied(to).map_err(|_| Errno(ENOMEM))?;
            let grant = state.reserve_metadata(&[2], 1, false, false, Operation::InPlace)?;
            let result = state.files.rename_root(from, to);
            state.finish_metadata(&[], grant, result)?;
            // The entry exists, so the replacement makes no heap request.
            state.roots.insert_reserved(id, (owned, flags));
            let generation = state.open_generation();
            state.marked.push((generation, selecting));
        }
        self.sync_after_change()
    }

    fn snapshot_next(&self, cursor: u64) -> Result<SnapshotNext, Errno> {
        let state = self.foreground_lock()?;
        let mut next = SnapshotNext {
            id: 0,
            root: SnapshotRequest { flags: 0, name_len: 0, name: [0; 256] },
        };
        if let Some((&id, (name, flags))) = state.roots.range(
            (core::ops::Bound::Excluded(cursor), core::ops::Bound::Unbounded),
        ).next() {
            next.id = id;
            next.root.flags = *flags;
            next.root.name_len = name.len() as u32;
            next.root.name[..name.len()].copy_from_slice(name);
        }
        Ok(next)
    }

    fn snapshot_status(&self) -> Result<SnapshotStatus, Errno> {
        // Read the current durable SPACE tree even on a frozen reader mounted
        // before the writer's latest snapshot or reaper generation.
        // Pin that generation under the state lock and read it with the
        // lock released (design 7.3a).
        // The copy and the pin are one step under `published` (review M2).
        let (sb, _pin) = self.inner.mounted_root.device.pin_newest(&self.foreground_lock()?.durable)?;
        let store = CachedNodeStore::new(self.inner.cache.buffers(), self.inner.device.as_ref(), &sb)
            .map_err(|_| Errno(ENOMEM))?;
        // A refused node copy reads as NodeRead(Allocation), and recovery's
        // own mapping reports it, with a refused buffer, as ENOMEM (review M5).
        let items = recover::space_items(&store, &sb).map_err(recovery_errno)?;
        Ok(SnapshotStatus {
            root_id: self.inner.root_id,
            flags: if self.inner.frozen { SNAPSHOT_READ_ONLY } else { 0 },
            roots: items.iter().filter(|(key, _)| key.item_type == format::ROOT).count()
                .try_into().map_err(|_| Errno(EOVERFLOW))?,
            dead_remaining: items.iter().filter(|(key, _)| key.item_type == format::DEAD).count() as u64,
        })
    }
}
/// One pass of a scrub: whether the scrub goes on, and what the pass asked of
/// the disk.
#[cfg_attr(test, allow(dead_code))] // Only the kernel's kthread paces the passes.
struct ScrubPass {
    running: bool,
    bytes: usize,
    reads: u64,
}

/// A scrub walk's counts and bad blocks, as SCRUB_STATUS reports them.
fn scrub_progress(walk: &Scrub) -> ScrubStatus {
    let mut status = ScrubStatus {
        bytes_scanned: walk.blocks().saturating_mul(BLOCK_SIZE as u64),
        errors: walk.errors(),
        ..ScrubStatus::default()
    };
    for (slot, bad) in status.bad.iter_mut().zip(walk.bad()) {
        *slot = BadBlock { block: bad.address,
            kind: match bad.kind { scrub::Kind::Node => BAD_NODE, scrub::Kind::Data => BAD_DATA },
            reserved: 0 };
        status.bad_count += 1;
    }
    status
}
fn snapshot_name(request: &SnapshotRequest) -> Result<&[u8], Errno> {
    let length = request.name_len as usize;
    if !(1..=255).contains(&length) {
        return Err(Errno(EINVAL));
    }
    let name = &request.name[..length];
    if name == b"." || name == b".." || name.contains(&0) || name.contains(&b'/') || name.contains(&b',') {
        return Err(Errno(EINVAL));
    }
    Ok(name)
}

/// Serialize both truncate and fallocate with cache readers and writers.
/// Drain a deferred birth before taking the I/O lock, then acquire the
/// mount lock inside the edit (E3 plan 7.3 and 15).
fn resize<W: Wait + 'static>(
    fs: &BreenFs<W>,
    node: &VNode,
    edit: impl FnOnce() -> Result<(), Errno>,
) -> Result<(), Errno> {
    let _mutation = i7::exception("mutation");
    let _operation = fs.inner.costs.span(CostOp::Resize, CostPhase::Operation);
    fs.check_node(node)?;
    let _exact = fs.begin_exact_file_edit(node.ino, CostOp::Resize)?;
    let _io = node.map.io_exclusive();
    refuse_disk_file(node)?;
    edit()
}

/// The file of a loop device that can be written is changed only by the
/// device's worker. Another writer would hold the I/O lock as it waits at the
/// dirty limit, which can be for the filesystem on the device, whose commit
/// waits for the worker to take that lock. ETXTBSY is what write-opens and
/// truncations of a running image get (open(2), truncate(2)). The caller
/// holds the I/O lock exclusive.
pub(super) fn refuse_disk_file(node: &VNode) -> Result<(), Errno> {
    if node.map.backs_disk() && !crate::block::stacked::is_worker(thread_token()) {
        return Err(Errno(ETXTBSY));
    }
    Ok(())
}

impl<W: Wait + 'static> FileSystem for BreenFs<W> {
    /// Each operation plans its transaction, and asks for its memory, before the
    /// first change.
    fn refuses_unchanged(&self) -> bool { true }
    fn stacked(&self) -> bool {
        self.inner.device.stacked()
    }
    fn disk(&self) -> Option<usize> {
        Some(self.inner.device.extent().disk)
    }
    fn ioctl(&self, node: &VNode, request: u64, arg: u64) -> Result<u64, Errno> {
        self.check_node(node)?;
        // The requests that change the volume wait out a freeze. A snapshot
        // request enters the gate itself.
        let _frozen = if matches!(request, SNAPSHOT_RENAME | ROOT_FREEZE) {
            Some(self.inner.freeze.enter()?)
        } else {
            None
        };
        match request {
            #[cfg(any(feature = "breenfs_commit_window", feature = "breenfs_corrupt_inject"))]
            super::commit::faults::abi::ARM_PUBLICATION => {
                let faults = self.inner.commit_faults.as_ref().ok_or(Errno(ENOTTY))?;
                return Ok(faults.arm(node.ino, arg));
            }
            SNAPSHOT_CREATE | SNAPSHOT_DELETE => {
                let value = crate::syscall::userptr::copy_from_user(arg as *const SnapshotRequest)
                    .map_err(|error| Errno(error as i32))?;
                self.snapshot_request(&value, request == SNAPSHOT_CREATE)?;
            }
            SNAPSHOT_RENAME => {
                let value = crate::syscall::userptr::copy_from_user(arg as *const SnapshotRename)
                    .map_err(|error| Errno(error as i32))?;
                self.snapshot_rename(&value)?;
            }
            SNAPSHOT_NEXT => {
                let value = crate::syscall::userptr::copy_from_user(arg as *const SnapshotNext)
                    .map_err(|error| Errno(error as i32))?;
                crate::syscall::userptr::copy_to_user(arg as *mut SnapshotNext, &self.snapshot_next(value.id)?)
                    .map_err(|error| Errno(error as i32))?;
            }
            SNAPSHOT_STATUS => {
                crate::syscall::userptr::copy_to_user(arg as *mut SnapshotStatus, &self.snapshot_status()?)
                    .map_err(|error| Errno(error as i32))?;
            }
            ROOT_EPOCH | ROOT_FREEZE | ROOT_THAW => {
                if request != ROOT_EPOCH
                    && !crate::fs::permissions::Credentials::current(false)
                        .map_err(|error| Errno(error as i32))?.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First)
                {
                    return Err(Errno(EPERM));
                }
                let report = |epoch: &RootEpoch| {
                    crate::syscall::userptr::copy_to_user(arg as *mut RootEpoch, epoch)
                        .map_err(|error| Errno(error as i32))
                };
                // The flag changes only for a caller that is given the
                // result: an unwritable output (EFAULT) leaves it as it was.
                match request {
                    ROOT_EPOCH => report(&self.foreground_lock().map(|state| self.root_epoch(&state))?)?,
                    ROOT_THAW => self.root_thaw(&report)?,
                    _ => {
                        report(&RootEpoch::default())?;
                        match self.root_freeze() {
                            Ok((epoch, was)) => {
                                if let Err(error) = report(&epoch) {
                                    self.restore_root_frozen(was);
                                    return Err(error);
                                }
                            }
                            // A refusal still reports what blocked it (DEV-44).
                            Err((error, epoch)) => {
                                report(&epoch)?;
                                return Err(error);
                            }
                        }
                    }
                }
            }
            SCRUB_START => self.start_scrub()?,
            SCRUB_CANCEL => {
                self.inner.scrub_signal.stop.store(true, Ordering::Release);
                self.inner.scrub_signal.wake_waiters();
            }
            SCRUB_STATUS => {
                crate::syscall::userptr::copy_to_user(arg as *mut ScrubStatus, &self.scrub_status())
                    .map_err(|error| Errno(error as i32))?;
            }
            _ => return Err(Errno(ENOTTY)),
        }
        Ok(0)
    }
    fn kind(&self) -> Result<&'static str, Errno> {
        Ok("breenfs")
    }
    fn root(&self) -> Result<u64, Errno> {
        Ok(2)
    }
    fn statfs(&self) -> Result<StatFs, Errno> {
        self.publish_entries()?;
        let state = self.foreground_lock()?;
        let sb = &state.durable;
        let (free_blocks, available_blocks) = state.room(self.inner.mounted_root.device.reuse_bound());
        Ok(StatFs {
            magic: u64::from_le_bytes(*b"BREENFSS"),
            block_size: BLOCK_SIZE as u64,
            blocks: sb.total_blocks,
            free_blocks,
            available_blocks,
            inodes: 0,
            free_inodes: 0,
            max_name_len: 255,
            flags: MountFlags {
                read_only: state.read_only(),
                ..MountFlags::default()
            },
        })
    }
    fn sync_flags(&self) -> u32 {
        self.inner.sync.load(Ordering::Relaxed)
    }
    fn remount(&self, read_only: bool, data: &[u8]) -> Result<(), Errno> {
        let sync = crate::fs::vfs::mount_request::sync_flags(data)?;
        if !read_only && self.read_only()? {
            return Err(Errno(EROFS));
        }
        self.inner.sync.store(sync, Ordering::Relaxed);
        Ok(())
    }
    fn sync(&self) -> Result<(), Errno> {
        // A frozen mount wrote out its dirty state at its freeze: it has no
        // change to write and must not write. A freeze still starting may
        // fail before its own sync, so the sync waits for it to hold or fail.
        // A sync that starts holds the gate, so a freeze waits for it rather
        // than parking its receipt.
        let Some(_hold) = self.inner.freeze.enter_unless_frozen()? else {
            return Ok(());
        };
        self.sync_mount()
    }
    fn check_live(&self) -> Result<(), Errno> {
        self.check_durable_roots(None)
    }
    fn init_service(&self) -> Result<(), Errno> {
        {
            let mut state = self.inner.state.lock();
            state.reap_shutdown = false;
            if state.failed || state.committer.as_ref().is_none_or(Committer::read_only) {
                state.closed = false;
                return Ok(());
            }
            if self.inner.signal.started.swap(true, Ordering::AcqRel) {
                state.closed = false;
                return Ok(());
            }
            self.inner.signal.begin_worker();
            // Admission reopens below, once the worker runs: a writer does
            // not commit (docs/plans/e3-page-cache.md 11.4), so a writable
            // mount with no worker would leave it waiting (#3384 review).
            // A refused unmount can restart a stopped service with bindings.
            let overlay = state.overlay.clone();
            for entry in state.nodes.values_mut() {
                if let Some(node) = entry.vnode(overlay.as_deref()).filter(|node| entry.links != 0 && node.map.needs_service()) {
                    entry.mapped = Some(node);
                }
            }
        }
        // Host checks: the kernel's refused kthread_run below.
        #[cfg(test)]
        if measurement::worker_start_refused() {
            return self.worker_refused();
        }
        #[cfg(not(test))]
        {
            // A pass the heap refused looks again after one page-daemon period
            // (DAEMON_PERIOD_NS); its publication retries only once memory::ready.
            const ALLOCATION_RETRY_NS: u64 = 200_000_000;
            // Reclaim for the clean pages this mount's caches keep (E3 12.4).
            crate::memory::file_map::start_page_daemon();
            let mount = Arc::downgrade(&self.inner);
            let signal = self.inner.signal.clone();
            if crate::task::kthread::kthread_run(
                move || {
                    // Admission learns it is the worker from this record, not
                    // from a caller's flag (design 7.3).
                    if let Some(inner) = mount.upgrade() {
                        inner.worker.store(thread_token(), Ordering::Release);
                    }
                    loop {
                        let observed = signal.worker.epoch();
                        if signal.worker_ends() {
                            break;
                        }
                        let Some(inner) = mount.upgrade() else {
                            break;
                        };
                        // A frozen mount publishes no generation until its thaw,
                        // which wakes this loop (fsfreeze(8)). A pass begun while
                        // a freeze starts ends before FIFREEZE returns.
                        if !inner.freeze.begin_pass() {
                            drop(inner);
                            if signal.worker.wait(observed, None).is_err() {
                                break;
                            }
                            continue;
                        }
                        let fs = Self { inner };
                        // A park::Braked pass (E2.2, design §3.2): the worker keeps its CPU except
                        // while it sleeps, as a syscall does, and its waits are sleepable.
                        let braked = crate::task::park::Braked::new();
                        let result = fs.commit_due(monotonic_ns());
                        fs.inner.freeze.end_pass();
                        // A refused allocation leaves N open or frozen and unchanged
                        // (E1-15, DEV-88(3)): the pass waits for memory, below.
                        let refused = result == Err(Errno(ENOMEM));
                        let (failed, deadline) = {
                            let state = fs.inner.state.lock();
                            // A past transaction deadline cannot make progress
                            // while publication is blocked. Wait for its wake,
                            // with the ordinary interval as a retry bound.
                            // A reader's publication hold also blocks the freeze;
                            // its release wakes this loop (design 7.2 step 4).
                            let held = fs.inner.mounted_root.device.publication_held();
                            (state.failed, if refused && !state.failed {
                                monotonic_ns().saturating_add(ALLOCATION_RETRY_NS)
                            } else if state.failed || state.publication_blocked() || held {
                                monotonic_ns().saturating_add(COMMIT_INTERVAL_NS)
                            } else { state.policy.deadline() })
                        };
                        drop(fs);
                        drop(braked);
                        if result.is_err() && !failed && !refused {
                            // DEV-278: an exit while the mount is not
                            // stopping leaves its fsync waiters parked, so
                            // the reason is written out.
                            if !signal.stop.load(Ordering::Acquire) {
                                log::error!("[breenfs] commit worker exits: pass errno={} failed=0",
                                    result.err().map_or(0, |error| error.0));
                            }
                            break;
                        }
                        if let Err(error) = signal.worker.wait(observed, Some(deadline)) {
                            if !signal.stop.load(Ordering::Acquire) {
                                log::error!("[breenfs] commit worker exits: wait errno={} failed={} must_unwind={}",
                                    error.0, u8::from(failed), u8::from(crate::task::thread::current_wait_must_unwind()));
                            }
                            break;
                        }
                    }
                    if let Some(inner) = mount.upgrade() {
                        inner.worker.store(0, Ordering::Release);
                    }
                    signal.started.store(false, Ordering::Release);
                    signal.wake_waiters();
                },
                "breenfs-commit",
            )
            .is_err()
            {
                return self.worker_refused();
            }
        }
        self.inner.state.lock().closed = false;
        Ok(())
    }
    fn freeze(&self) -> Result<(), Errno> {
        if !self.inner.writable {
            return Err(Errno(EOPNOTSUPP));
        }
        self.inner.freeze.freeze(|| self.freeze_mappings(), || self.sync_mount())
    }
    fn thaw(&self) -> Result<(), Errno> {
        if !self.inner.writable {
            return Err(Errno(EOPNOTSUPP));
        }
        self.inner.freeze.thaw()?;
        self.inner.signal.worker.wake();
        Ok(())
    }
    fn posix_acl(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, posix_acl::Acl)>, Errno> {
        self.stored_acl(ino, default)
    }
    fn inherit_acls(&self, dir: u64, ino: u64, bits: u32) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        self.apply_inherited_acls(dir, ino, bits)
    }
    fn end_staged(&self) -> Result<(), Errno> {
        self.detach_staging()
    }
    fn shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.stop_mount(Some(name), deadline)
    }
    fn requested_shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.thaw_for_stop();
        let result = self.stop_mount(None, deadline);
        if self.inner.owner.is_some() {
            let generation = self.inner.state.lock().durable.generation;
            match result {
                Ok(()) => storage_record(format_args!(
                    "[shutdown] {} breenfs generation={} result=committed", name, generation)),
                Err(error) => storage_record(format_args!(
                    "[shutdown] {} breenfs generation={} result=failed errno={}", name, generation, error.0)),
            }
        }
        result
    }
    fn report(
        &self,
        report: Report,
        name: &str,
        text: &mut alloc::string::String,
    ) -> Result<(), Errno> {
        if matches!(report, Report::State) {
            use core::fmt::Write;
            let text = &mut format::Appender(text);
            // The counts describe a checkpoint, as statfs's do. A refused
            // publication (an I/O failure latches the mount; an interrupted
            // wait does not) still writes the row, from the last checkpoint:
            // `journal_unpublished=1` marks that it leaves entries out.
            let published = self.publish_entries();
            let state = self.inner.state.lock();
            let unpublished = published.is_err()
                && state.journal.as_ref().is_some_and(super::journal::JournalState::holds_entries);
            let pending_bytes = state.frozen_pages().map_or(0, |p| p.bytes);
            // These counts describe the installed SPACE tree (E24 coordinator
            // 567). Reporting must also work if metadata reads are failing.
            let pending = state.durable_pending.and_then(PendingSummary::census);
            let pending_blocks: &dyn core::fmt::Display = match &pending {
                Some((blocks, _)) => blocks,
                None => &"unavailable",
            };
            write!(
                text,
                "{} breenfs durable_generation={} dirty_bytes={} read_only={} last_scrub_generation={} last_scrub_errors={} free_blocks={} pending_blocks={} journal_unpublished={}",
                name,
                state.durable.generation,
                state.dirty_bytes + pending_bytes,
                u8::from(state.read_only()),
                state.durable.last_scrub_generation,
                state.durable.last_scrub_errors,
                state.durable.free_blocks,
                pending_blocks,
                u8::from(unpublished)
            )
            .map_err(|_| Errno(ENOMEM))?;
            // statfs's inputs (DEV-357(3a)): f_bfree is free + pending, and
            // f_bavail is that less charged and less what is kept back: G,
            // or on a volume holding one ROOT (D10-1R) 4 * hold_units and
            // the free blocks that hold no node (live_free - 4 * free_units),
            // and less beside_blocks, but not below 0 (`room_beside`).
            // service_blocks is the cleanup service's part of charged
            // (DEV-363(3b)).
            let contract = state.single_root(Operation::Allocate);
            let (reserve, charged, service, hold) = state.reservations.space_inputs(contract);
            write!(text, " reserve_blocks={} charged_blocks={} service_blocks={} beside_blocks={}",
                reserve, charged, service, state.room_beside(self.inner.mounted_root.device.reuse_bound()))
                .map_err(|_| Errno(ENOMEM))?;
            match contract.zip(hold) {
                Some((contract, hold)) => writeln!(
                    text,
                    " single_root=1 live_free_blocks={} free_units={} hold_units={}",
                    contract.live.blocks,
                    contract.live.units,
                    hold
                ),
                None => writeln!(text, " single_root=0"),
            }
            .map_err(|_| Errno(ENOMEM))?;
            if let Some(failure) = state.metadata_error {
                writeln!(text, "metadata_cause={} metadata_node={}", failure.cause, failure.addr)
                    .map_err(|_| Errno(ENOMEM))?;
            }
            drop(state);
            self.inner.costs.report(self.inner.id, self.inner.root_id, text).map_err(|_| Errno(ENOMEM))?;
        }
        Ok(())
    }
    #[cfg(not(test))]
    fn report_mapping_cache(&self, text: &mut alloc::string::String) -> Result<(), Errno> {
        use core::fmt::Write;
        let text = &mut format::Appender(text);

        const LIMIT: usize = 16;
        struct Row {
            ino: u64,
            pages: usize,
            cache: crate::memory::file_map::CacheRetention,
            pins: usize,
            links: u32,
            service_pin: bool,
            frozen: u64,
            installed: u64,
            stale: u64,
            open: u64,
        }
        let mut largest: [Option<(usize, Arc<VNode>)>; LIMIT] = [const { None }; LIMIT];
        let mut rows = [const { None }; LIMIT];
        let (durable, open, worker, queued) = {
            let state = self.inner.state.lock();
            for entry in state.nodes.values() {
                preemption_point();
                let Some(node) = entry.vnode(state.overlay.as_deref()) else { continue };
                let pages = node.map.cache_pages();
                if pages == 0 { continue; }
                let slot = largest.partition_point(|row| row.as_ref().is_some_and(|(held, _)| *held >= pages));
                if slot < LIMIT {
                    largest[slot..].rotate_right(1);
                    largest[slot] = Some((pages, node));
                }
            }
            // The layer counts below describe the private copies of mapped data.
            let layer_pages = |layer: Option<&Arc<FrozenPages>>, ino| {
                layer.and_then(|layer| layer.nodes.get(&ino))
                    .map_or(0, |node| node.pages.bytes() / BLOCK_SIZE as u64)
            };
            for (row, slot) in rows.iter_mut().zip(largest.iter()) {
                preemption_point();
                let Some((pages, node)) = slot else { break };
                let ino = node.ino;
                let Some(entry) = state.nodes.get(&ino) else { continue };
                *row = Some(Row {
                    ino,
                    pages: *pages,
                    cache: node.map.cache_retention(),
                    pins: Arc::strong_count(node) - 1, // Exclude this report.
                    links: entry.links,
                    service_pin: entry.mapped.is_some(),
                    frozen: layer_pages(state.pending.as_ref(), ino),
                    installed: layer_pages(state.installed.as_ref(), ino),
                    stale: layer_pages(state.stale_views.as_ref().and_then(|(_, pages, _)| pages.as_ref()), ino),
                    open: state.dirty.get(&ino).map_or(0, |node| node.pages.bytes() / BLOCK_SIZE as u64),
                });
            }
            (
                state.durable.generation, state.open_generation(),
                u8::from(self.inner.signal.started.load(Ordering::Acquire)),
                u8::from(self.inner.signal.mappings.load(Ordering::Acquire)),
            )
        };
        drop(largest);
        let inodes: [_; LIMIT] = core::array::from_fn(|slot| rows[slot].as_ref().map(|row| row.ino));
        let descriptors = self.mapping_descriptor_counts(&inodes);
        let passes = self.inner.mapping_passes.load(Ordering::Relaxed);
        let evicted = self.inner.mapping_pages_evicted.load(Ordering::Relaxed);
        let dropped = self.inner.mapping_requests_dropped.load(Ordering::Relaxed);
        writeln!(text, "durable={durable} open={open} worker={worker} queued={queued} view_frame_refs=0 worker_passes={passes} pages_evicted={evicted} requests_dropped_with_pages_left={dropped}")
            .map_err(|_| Errno(ENOMEM))?;
        for (slot, row) in rows.into_iter().enumerate() {
            let Some(Row { ino, pages, cache, pins, links, service_pin, frozen, installed, stale, open }) = row else { break };
            let service_pin = usize::from(service_pin);
            writeln!(text, "ino={ino} pages={pages} bindings={} dirty={} staged={} staged_first={} staged_last={} pins={pins} service_pin={service_pin} frozen_pages={frozen} installed_pages={installed} stale_pages={stale} open_pages={open} nlink={links} open_fds={} binding_pins={} descriptor_pins={} other_pins={}",
                cache.bindings, cache.dirty, cache.staged, cache.first_generation, cache.last_generation,
                ReportCount(descriptors.map(|counts| counts[slot].0)), cache.bindings,
                ReportCount(descriptors.map(|counts| counts[slot].1)),
                ReportCount(descriptors.map(|counts| pins.saturating_sub(service_pin + cache.bindings + counts[slot].1)))).map_err(|_| Errno(ENOMEM))?;
        }
        Ok(())
    }
    fn mutation_costs(&self, name: &str, text: &mut alloc::string::String) -> Result<(), Errno> {
        use core::fmt::Write;
        let text = &mut format::Appender(text);
        writeln!(text, "{name} breenfs mutation_costs=1 write_bytes={}", self.inner.costs.write_bytes()).map_err(|_| Errno(ENOMEM))?;
        // Its own line: readers of the row above parse write_bytes as its last field.
        // A mount without a journal, as that of a persistent install is, flushes at
        // its checkpoints alone, so each of its fsyncs is in the second count only.
        let journal = self.inner.journal_flushes.load(Ordering::Relaxed);
        writeln!(text, "{name} breenfs journal_flushes={journal}").map_err(|_| Errno(ENOMEM))?;
        writeln!(text, "{name} breenfs device_flushes={}", journal + self.inner.costs.flushes()).map_err(|_| Errno(ENOMEM))?;
        self.inner.costs.report(self.inner.id, self.inner.root_id, text).map_err(|_| Errno(ENOMEM))
    }
    fn failure(&self) -> Option<(&'static str, i32)> {
        self.inner.failure.get().copied()
    }
    fn read_only(&self) -> Result<bool, Errno> {
        // Mount status describes the current latch without advancing replay.
        Ok(self.inner.state.lock_interruptible()?.read_only())
    }
    /// Without the state lock, so a failure is shown once it is declared (`damaged` comes first).
    fn shows_read_only(&self) -> Result<bool, Errno> {
        Ok(!self.inner.writable || self.failure().is_some())
    }
    fn max_file_size(&self) -> Result<u64, Errno> {
        Ok((1 << 63) - 4096)
    }
    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        let attrs = match self.read_deferred(ino, |view, store| attributes(ino, view.inode(store, ino)?)) {
            Some(attrs) => attrs,
            None => match self.pathname_cache(ino) {
                Some(cache) => cache.getattr(ino, || self.read_attr_snapshot(ino)),
                None => self.read_attrs(ino),
            },
        };
        self.or_removed(attrs, |state| state.removed(ino).map(|inode| attributes(ino, *inode)))
    }
    fn getattr_for_directory_open(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        if self.inner.overlay.get().is_some() { return self.getattr(ino); }
        match self.pathname_cache(ino).and_then(|cache| cache.attrs_for_directory_open(ino)) {
            Some(attrs) => Ok(attrs),
            None => self.or_removed(self.read_attrs(ino), |state| state.removed(ino).map(|inode| attributes(ino, *inode))),
        }
    }
    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        let opened = match self.open_deferred(ino, None) {
            Some(opened) => opened,
            None => self.passes(&mut front_metadata(|fs: &Self, state: &mut MountState<W>| fs.open_locked(state, ino, None))),
        };
        self.or_removed(opened, |state| state.removed_node(ino).map(Ok))
    }
    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> {
        if let Some(found) = self.read_deferred(dir, |view, store| view.lookup(store, dir, name)) { return found; }
        self.passes(&mut front_metadata(|_: &Self, state: &mut MountState<W>| {
            let result = state.files.lookup(dir, name);
            state.observed(result)
        }))
    }
    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        self.check_node(dir)?;
        if let Some(opened) = self.open_deferred(dir.ino, Some(name)) { return opened; }
        self.passes(&mut front_metadata(|fs: &Self, state: &mut MountState<W>| {
            let result = state.files.lookup(dir.ino, name);
            let ino = state.observed(result)?;
            fs.open_locked(state, ino, None)
        }))
    }
    fn pathname_cache(&self, ino: u64) -> Option<&PathCache> {
        // A read-only observer must check for a new publication on storage
        // access. The staging tree's opens are serialized with its detach.
        (self.inner.writable && self.inner.overlay.get().is_none() && !staged(ino)).then_some(&self.inner.path_cache)
    }
    fn hold_directory(&self, node: Arc<VNode>) -> Result<Arc<VNode>, Errno> {
        let Some(overlay) = self.inner.overlay.get() else { return Ok(node) };
        self.check_node(&node)?;
        let held = overlay.pins.lock().hold_directory(&node)?;
        // Register before revalidating. A removal that already passed its
        // commit check wins, and a later one observes the hold under pins.
        self.getattr(node.ino)?;
        Ok(held)
    }
    fn release_path_pins(&self) -> Result<(), Errno> {
        if self.inner.writable {
            let mut state = self.foreground_lock()?;
            while {
                state.retain_open()?;
                !state.retained_events.is_empty() || !state.events.is_empty()
            } {}
        }
        Ok(())
    }
    fn release_caches(&self) -> Result<(), Errno> {
        // Each is a cache of what storage holds: the inode chunks stay
        // allocated after their slots empty, the decoded nodes stay within
        // their budget, and file pages stay for the next read or open
        // (e3-page-cache 4.2), until this release.
        // The mount's reusable buffers keep their high-water capacity: the
        // short-write join buffer after its first use, and the journal
        // record buffer after a checkpoint retires its records (DEV-357(3f)).
        // An empty one holds no live bytes and is allocated again on demand;
        // a frozen generation borrowing the join buffer leaves it empty here.
        let mut reached = Vec::new();
        {
            let mut state = self.inner.state.lock();
            state.inodes.release();
            state.release_kept_caches(&mut reached);
            if state.write_join.is_empty() {
                state.write_join = Vec::new();
            }
            // A closed file's NodeState stays until a later pass prunes it:
            // the close finds its pages dirty, and the refresh after the
            // second checkpoint prunes it. Its Weak<VNode> keeps the closed
            // VNode's allocation. Prune each entry `prune_node` finds unused.
            let mut next = Some(0);
            while let Some(ino) = next.and_then(|from| state.nodes.range(from..).next().map(|(&ino, _)| ino)) {
                preemption_point();
                state.prune_node(ino);
                next = ino.checked_add(1);
            }
            // The NodeState map keeps spare chunks for later inserts, which
            // allocate again (fallibly) once they are gone.
            state.nodes.release_spare();
            if let Some(journal) = state.files.journal.as_mut().filter(|journal| journal.bytes.is_empty()) {
                journal.bytes = Vec::new();
            }
            // Between operations the open transaction's edit pool keeps the
            // shells and spares its last plans sized (DEV-359(3)(c)).
            state.files.files.release_idle_pool();
        }
        drop(reached);
        self.inner.decoded.clear();
        Ok(())
    }
    fn touch(&self, node: &VNode, read: bool) {
        if !self.inner.writable || self.check_node(node).is_err() {
            return;
        }
        // fsfreeze(8): a freeze suspends time updates. A pause suspends those of
        // reads only: a FIFO write changed the file, and nobody makes its times
        // up later. Nonblocking, as FIFO callers need; the hold ends with this
        // record.
        let gate = &self.inner.freeze;
        let Some(_frozen) = (if read { gate.try_enter() } else { gate.try_enter_paused() }) else {
            return;
        };
        let Some(pin) = node.pin::<NodePin<W>>() else {
            return;
        };
        // A FIFO write's mtime and ctime change the booted tree with no
        // admission (3.3). Count it, then read the freeze: either the freeze
        // counts it in E2 or it sees the freeze and is refused, as on a
        // read-only mount, returning its count.
        if !read && node.ino & ops::TREE_TAGS == 0 {
            self.inner.root_unlocked_changes.fetch_add(1, Ordering::SeqCst);
            if self.inner.root_frozen.load(Ordering::SeqCst) {
                self.inner.root_unlocked_changes.fetch_sub(1, Ordering::SeqCst);
                return;
            }
        }
        // FIFO callers can hold PM and stream locks: record only atomics here.
        // The clock itself takes no lock. In whole seconds, a read within the
        // second of a change would not be after it.
        let stamp = time_stamp(now());
        let mut generation = self.inner.generation.load(Ordering::SeqCst);
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::Touch);
        // A freeze between that load and the record can let N's preparation
        // take N's slot before this stamp lands (x11c M4). Re-read after each
        // record: if a freeze moved the generation, record into the open
        // generation's slot too. The freeze's store, these loads and the slot
        // store and take are SeqCst, so either the take saw this stamp or the
        // re-read sees the new generation. A stamp recorded in two slots
        // carries the same time each time it is applied.
        loop {
            pin.touched.record(generation, read, stamp);
            let current = self.inner.generation.load(Ordering::SeqCst);
            if current == generation { break; }
            generation = current;
        }
        self.inner.events.push(&pin.touched);
        pin.touched.invalidate_cache();
        PathCache::touch_invalidated();
    }
    fn parent(&self, dir: u64) -> Result<u64, Errno> {
        if let Some(parent) = self.read_deferred(dir, |view, store| Ok(view.directory(store, dir)?.parent)) {
            return parent;
        }
        // The front end's operations (regular-file creates, last unlinks and
        // those files' inode edits) leave a directory's kind and parent as
        // they are, and its overlay holds the directory's newer size and
        // times, so a readdir's `..` needs no settled tree (design 7.1).
        self.passes(&mut front_metadata(|_: &Self, state: &mut MountState<W>| {
            state.directory(dir)?;
            Ok(state.inode(dir)?.parent)
        }))
    }
    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.readdir_names(dir, cookie, &mut |entry, next| sink(entry.try_to_owned()?, next))
    }
    fn readdir_names(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        if let Some(next) = self.readdir_deferred(dir, cookie, sink) { return next; }
        self.readdir_in_passes(true, cookie, sink, |state, start, collect| {
            let result = state.files.front_read_directory(dir, start, collect);
            state.observed(result)?
        }).map(|(next, _)| next)
    }
    /// The parent is in the inode that the entries' walk reads in any case.
    fn list(
        &self,
        dir: u64,
        pos: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<(u64, bool), Errno> {
        if self.has_deferred_readers(dir) {
            return crate::fs::vfs::file::list_dots_first(self, dir, pos, sink);
        }
        self.readdir_in_passes(true, pos, sink, |state, start, collect| {
            if start < 2 {
                let inode = state.inode(dir)?;
                if kind(inode.mode)? != NodeKind::Directory {
                    return Err(Errno(ENOTDIR));
                }
                for (entry, next) in crate::fs::vfs::file::dots(dir, inode.parent, start) {
                    collect(entry, next)?;
                }
            }
            let result = state.files.front_read_directory(dir, start.max(2), collect);
            state.observed(result)?
        })
    }

    fn seek_region(&self, node: &VNode, start: u64, data: bool) -> Result<u64, Errno> {
        self.check_node(node)?;
        let ino = node.ino;
        self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
            let size = state.regular(ino)?.size;
            // A shared store is readable before writeback stages it in a generation.
            let block = BLOCK_SIZE as u64;
            let mapped = node.map.dirty_indexes(start / block, size.div_ceil(block));
            let pages = MountState::<W>::merge_page_indexes(state.page_indexes(ino), mapped);
            let result = state.files.seek_region(ino, size, start, data, pages);
            state.observed(result)?.ok_or(Errno(ENXIO))
        }))
    }
    fn map_extents(&self, node: &VNode, start: u64, limit: usize) -> Result<(u32, Vec<FileExtent>), Errno> {
        self.check_node(node)?;
        let ino = node.ino;
        let runs = self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
            let size = state.regular(ino)?.size;
            let block = BLOCK_SIZE as u64;
            let mapped = node.map.dirty_indexes(start / block, size.div_ceil(block));
            let pages = MountState::<W>::merge_page_indexes(state.page_indexes(ino), mapped);
            let result = state.files.mapping(ino, size, start, pages, limit, file_extent);
            state.observed(result)
        }))?;
        Ok((BLOCK_SIZE as u32, runs))
    }
    /// E3-7 (docs/plans/e3-page-cache.md 7.1, 7.3): a writable mount reads
    /// through the file's cache, under its I/O lock and no mount lock while
    /// the pages are cached; a miss fills through `fill`. A read-only mount
    /// reads in passes: its view can move to another writer's newer
    /// generation, which its passes adopt before they read (4.2).
    fn read(&self, node: &VNode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_atime(node, off, buf, true)
    }
    fn read_atime(&self, node: &VNode, off: u64, buf: &mut [u8], atime: bool) -> Result<usize, Errno> {
        self.check_node(node)?;
        let length = if self.inner.writable {
            crate::memory::file_map::read_cached(node, off, buf, |node| self.readahead_hold(node))?
        } else {
            self.passes(&mut ReadOp { ino: node.ino, off, buf, fills: Fills::default() })?
        };
        // An empty read, or one at or past EOF, leaves atime alone.
        if atime && length != 0 {
            self.touch_read(node);
        }
        Ok(length)
    }
    /// On a writable mount one read under the file's I/O lock. A read-only
    /// mount changes no file.
    fn read_pieces(&self, node: &VNode, off: u64, pieces: &mut [Vec<u8>], atime: bool) -> Result<usize, Errno> {
        self.check_node(node)?;
        let mut length = 0;
        if self.inner.writable {
            let mut target = Pieces(pieces);
            length = crate::memory::file_map::read_cached_into(node, off, &mut target, |node| self.readahead_hold(node))?.bytes;
        } else {
            for piece in pieces {
                let at = off + length as u64;
                match self.passes(&mut ReadOp { ino: node.ino, off: at, buf: piece, fills: Fills::default() }) {
                    Ok(read) => length += read,
                    Err(_) if length != 0 => break,
                    Err(error) => return Err(error),
                }
                if length % piece.len().max(1) != 0 {
                    break;
                }
            }
        }
        if atime && length != 0 {
            self.touch_read(node);
        }
        Ok(length)
    }
    /// A writable mount's `read` straight into `target`
    /// (docs/plans/seq-read-zero-copy-20261207.md). A read-only mount reads in
    /// passes into a buffer and declines.
    fn read_direct(&self, node: &VNode, off: u64, target: &mut dyn ReadTarget) -> Option<Result<DirectRead, Errno>> {
        if !self.inner.writable {
            return None;
        }
        Some((|| {
            self.check_node(node)?;
            let read = crate::memory::file_map::read_cached_into(node, off, target, |node| self.readahead_hold(node))?;
            if read.bytes != 0 {
                self.touch_read(node);
            }
            Ok(read)
        })())
    }
    fn cache_policy(&self) -> CachePolicy {
        CachePolicy::Native
    }
    /// E3-4 (docs/plans/e3-page-cache.md 6.2-6.4) in no-wait passes (E2
    /// design 7.2, `FillOp`). Each page comes from the open generation's
    /// dirty page, else the frozen generation's, as `read` resolves them
    /// until E3-8; the other pages come from the open view's extents, read
    /// from the device with the mount lock released, not through the block
    /// cache (section 14), into the mount's bounce buffer, which this fill
    /// owns until its last copy into a frame (6.4). The last pass's report
    /// is the fill's.
    fn fill(&self, node: &VNode, _: &dyn MappingIo, pages: &mut FillBatch) -> Result<(), Errno> {
        self.check_node(node)?;
        let mut bounce = self.inner.bounce.take()?;
        // Filling the shared cache (including readahead) has no open
        // description. Charge atime to the read or mmap that requested it.
        self.passes(&mut FillOp { ino: node.ino, view: None, pages, bounce: bounce.bytes(), fills: FrameFills::default() })
    }
    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno> {
        self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
            state.inode(ino)?;
            let result = state.files.readlink(ino);
            state.observed(result)
        }))
    }
    fn fsync(&self, node: &VNode, _: bool) -> Result<(), Errno> {
        let _frozen = self.enter_file_change()?;
        let result = self.fsync_seen(node, None);
        if result == Err(Errno(ENOMEM)) { report_nomem("fsync", node.ino); }
        result
    }
    fn fsync_description(&self, node: &VNode, _: bool, seen: &AtomicU64) -> Result<(), Errno> {
        let _frozen = self.enter_file_change()?;
        let result = self.fsync_seen(node, Some(seen));
        if result == Err(Errno(ENOMEM)) { report_nomem("fsync", node.ino); }
        result
    }
    fn request_eviction(&self) {
        self.inner.signal.mappings.store(true, Ordering::Release);
        self.inner.signal.worker.wake();
    }
    /// DEV-44(2a): while ROOT_FREEZE holds, no booted-tree file gains a
    /// writable shared mapping. Booted-tree inode numbers carry no tag bit.
    fn refuses_shared_write(&self, node: &VNode) -> bool {
        (node.ino & ops::TREE_TAGS == 0 && self.inner.root_frozen.load(Ordering::Acquire))
            || self.inner.freeze.is_freezing()
    }
    fn mapping_io(&self, node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        self.check_node(node)?;
        // The mapping's writeback and close paths use the materialized inode
        // and its open entry. Wait for an admitted birth before attaching it.
        let birth = self.inner.overlay.get()
            .and_then(|readers| readers.live.lock().birth_generation(node.ino));
        if let Some(generation) = birth {
            self.wait_for_deferred_generation(generation, CostOp::Fsync)?;
        }
        // Read-only reads in no-wait passes (review M5 on #3310).
        let (size, opened, writable) = self.passes(&mut metadata(|fs: &Self, state: &mut MountState<W>| {
            let inode = state.regular(node.ino)?;
            // A failed writable mount must still flush through sync's EIO path.
            Ok((inode.size, fs.open_locked(state, node.ino, Some(&inode))?, state.committer.is_some()))
        }))?;
        let transfer = Mapping {
            fs: self.clone(),
            node: opened,
            size,
            writable,
            staged_generation: Cell::new(None),
        };
        Ok(Box::try_new(transfer).map_err(|_| Errno(ENOMEM))?)
    }
    fn try_publish_lazy_private(
        &self,
        node: &Arc<VNode>,
        bind: &mut dyn FnMut(bool) -> Result<(), Errno>,
    ) -> Result<bool, Errno> {
        if !self.inner.writable || self.inner.overlay.get().is_some() {
            return Ok(false);
        }
        self.check_node(node)?;
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(11);
        #[cfg(not(test))]
        let _gate = node.map.allow_mapping_binding().map_err(Errno)?;
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(12);
        let mut state = self.foreground_lock_raw()?;
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(13);
        // A front-end inode overrides the materialized inode cache.
        if state.refresh.contains(&node.ino) || state.files.front_inode(node.ino).is_some() {
            return Ok(false);
        }
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(14);
        let Some(inode) = state.inodes.get(node.ino) else { return Ok(false) };
        if inode.created_generation != node.incarnation || kind(inode.mode)? != NodeKind::Regular {
            return Ok(false);
        }
        state.writable()?;
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(15);
        let Some(entry) = state.nodes.get_mut(&node.ino) else { return Ok(false) };
        if entry.node.as_ptr() != Arc::as_ptr(node) {
            return Ok(false);
        }
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(16);
        node.map.resync_unbound(inode.size);
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(17);
        bind(inode.flags & crate::fs::attrs::inode_flags::APPEND != 0)?;
        self.pin_mapping(entry, node);
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(18);
        drop(state);
        #[cfg(feature = "profile")]
        crate::profile::calltrace::mark(19);
        Ok(true)
    }
    fn setattr(&self, ino: u64, attrs: SetAttr) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Setattr, CostPhase::Operation);
        let _exact;
        let state = if self.inner.overlay.get().is_some() {
            match self.admit_namespace(ino, &[], overlay::Edit::Setattr(attrs), None)? {
                Ok(_) => return Ok(()),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else if !staged(ino) {
            loop {
                let state = {
                    let _wait = self.inner.costs.span(CostOp::Setattr, CostPhase::Wait);
                    self.foreground_lock_raw()?
                };
                match self.front_setattr(state, ino, &attrs)? {
                    FrontStep::Done(result) => return result,
                    FrontStep::Declined(state) => break self.front_settled(state)?,
                    FrontStep::Full(state) => self.front_await_freeze(state, CostOp::Setattr)?,
                }
            }
        } else {
            self.mutation_admission_lock(CostOp::Setattr)?
        };
        state.writable()?;
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Setattr, state, || self.mutation_admission_lock(CostOp::Setattr), |state| {
            let current = match state.attrs(ino) {
                Err(Errno(ENOENT)) => {
                    state.set_removed(ino, &attrs)?;
                    return Ok(None);
                }
                current => current?,
            };
            if attrs
                .expected
                .is_some_and(|expected| current.attrs != expected)
            {
                return Err(Errno(EAGAIN).into());
            }
            state.root_change(ino, &self.inner.root_frozen)?;
            Ok(Some(state.reserve_metadata(&[ino], 1, false, false, Operation::InPlace)?))
        })?;
        let Some(grant) = grant else { return Ok(()) };
        let _edit = self.inner.costs.span(CostOp::Setattr, CostPhase::Edit);
        let result = state.files.setattr(
            ino,
            &inode_changes(attrs),
            now(),
        );
        state.finish_metadata(&[ino], grant, result)
    }
    fn inode_flags(&self) -> u32 {
        format::INODE_FLAGS_KNOWN
    }
    /// The low half of the generation in which the inode was made.
    fn version(&self, node: &VNode) -> Result<u32, Errno> {
        Ok(node.incarnation as u32)
    }
    fn write_checks_flags(&self) -> bool { true }
    fn set_inode_flags(&self, ino: u64, expected: u32, flags: u32) -> Result<(), Errno> {
        if flags & !format::INODE_FLAGS_KNOWN != 0 {
            return Err(Errno(EINVAL));
        }
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Setattr, CostPhase::Operation);
        let lock = || self.mutation_admission_lock(CostOp::Setattr);
        let (_exact, state) = self.exact_mutation_lock(CostOp::Setattr, lock)?;
        if state.committer.is_none() {
            return Err(Errno(EROFS));
        }
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Setattr, state, lock, |state| {
            state.writable()?;
            if state.inode(ino)?.flags != expected {
                return Err(Errno(EAGAIN).into());
            }
            state.root_change(ino, &self.inner.root_frozen)?;
            Ok(state.reserve_metadata(&[ino], 1, false, false, Operation::InPlace)?)
        })?;
        let _edit = self.inner.costs.span(CostOp::Setattr, CostPhase::Edit);
        let result = state.files.set_flags(ino, flags, now());
        state.finish_metadata(&[ino], grant, result)
    }
    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno> {
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Create, CostPhase::Operation);
        let (attrs, bits, rdev, target) = match node {
            NewNode::Regular { attrs } => (attrs, 0o100000, 0, None),
            NewNode::Directory { attrs } => (attrs, 0o040000, 0, None),
            NewNode::Symlink { attrs, target } => (attrs, 0o120000, 0, Some(target)),
            NewNode::CharDevice { attrs, rdev } => (attrs, 0o020000, rdev, None),
            NewNode::BlockDevice { attrs, rdev } => (attrs, 0o060000, rdev, None),
            NewNode::Fifo { attrs } => (attrs, 0o010000, 0, None),
            NewNode::Socket { attrs } => (attrs, 0o140000, 0, None),
        };
        let inode = Inode {
            mode: bits | (attrs.mode & 0o7777),
            uid: attrs.uid.number(),
            gid: attrs.gid.number(),
            rdev,
            ..Inode::default()
        };
        let _exact;
        let state = if self.inner.overlay.get().is_some() {
            match self.admit_namespace(dir, name, overlay::Edit::Create(inode, target.is_none()), None)? {
                Ok(ino) => return Ok(ino),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else {
            self.mutation_admission_lock(CostOp::Create)?
        };
        state.writable()?;
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Create, state, || self.mutation_admission_lock(CostOp::Create), |state| {
            state.root_change(dir, &self.inner.root_frozen)?;
            state.reserve_create(dir, target.is_some())
        })?;
        let _edit = self.inner.costs.span(CostOp::Create, CostPhase::Edit);
        let result = state.files.create_node_prepared(
            dir,
            name,
            inode,
            target,
            now(),
            |_, _| Ok(()),
        );
        state.finish_metadata(&[dir], grant, result)
    }
    fn create_open(
        &self,
        dir: u64,
        name: &[u8],
        kind: NodeKind,
        check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Create, CostPhase::Operation);
        let _exact;
        let mut state = if self.inner.overlay.get().is_some() {
            match self.admit_namespace(dir, name, overlay::Edit::CreateOpen(kind, check), Some(prepare))? {
                Ok(_) => return Ok(()),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else if kind == NodeKind::Regular && !staged(dir) {
            loop {
                let state = {
                    let _wait = self.inner.costs.span(CostOp::Create, CostPhase::Wait);
                    self.foreground_lock_raw()?
                };
                match self.front_create_open(state, dir, name, check, prepare)? {
                    FrontStep::Done(result) => return result,
                    FrontStep::Declined(state) => {
                        #[cfg(test)]
                        super::preempt::context::observe(super::preempt::context::Event::FrontDeclined);
                        break self.front_settled(state)?;
                    }
                    FrontStep::Full(state) => self.front_await_freeze(state, CostOp::Create)?,
                }
            }
        } else {
            self.mutation_admission_lock(CostOp::Create)?
        };
        if let Err(read_only) = state.writable() {
            // An existing name reports EEXIST before EROFS: a latched mount
            // resets its pathname cache view, so an O_CREAT open of an
            // existing file reaches here through the probe.
            return match state.files.lookup(dir, name) {
                Ok(_) => Err(Errno(EEXIST)),
                Err(ops::Error::ENOENT) => Err(read_only),
                Err(error) => state.observed(Err(error)),
            };
        }
        let (mut state, (attrs, bits, grant, parent_incarnation)) = self.reserve_with_pressure(CostOp::Create, state, || self.mutation_admission_lock(CostOp::Create), |state| {
            match state.files.lookup(dir, name) {
                Ok(_) => return Err(Errno(EEXIST).into()),
                Err(ops::Error::ENOENT) => (),
                Err(e) => return state.observed(Err(e)).map_err(Into::into),
            }
            let parent = state.inode(dir)?;
            let directory = attributes(dir, parent)?;
            if directory.kind != NodeKind::Directory {
                return Err(Errno(ENOTDIR).into());
            }
            let attrs = check(directory)?;
            let bits = match kind {
                NodeKind::Regular => 0o100000,
                NodeKind::Socket => 0o140000,
                _ => return Err(Errno(EOPNOTSUPP).into()),
            };
            // The create and its open are two replay records while N is frozen.
            state.files.make_room(2).map_err(errno)?;
            state.root_change(dir, &self.inner.root_frozen)?;
            let grant = state.reserve_create(dir, false)?;
            Ok((attrs, bits, grant, parent.created_generation))
        })?;
        // Room for the new file's cache-index, node and open-set entries,
        // before the namespace edit (review M2).
        let overlay = self.inner.overlay.get();
        let mut slot = None;
        if let Err(error) = state.with_caches_mut(CacheIndex::reserve)
            .and_then(|()| state.nodes.reserve_inserts(1).map_err(|_| Errno(ENOMEM)))
            .and_then(|()| state.files.files.reserve_open().map_err(errno))
            .and_then(|()| {
                slot = overlay.map(|overlay| overlay::PinSlot::reserve(&overlay.pins)).transpose()?;
                Ok(())
            })
        {
            state.reservations.release(grant.grant);
            return Err(error);
        }
        let mut prepared = None;
        let mut preparation_error = None;
        let epoch = state.durable.generation;
        let _edit = self.inner.costs.span(CostOp::Create, CostPhase::Edit);
        let result = state.files.create_node_prepared(
            dir,
            name,
            Inode {
                mode: bits | (attrs.mode & 0o7777),
                uid: attrs.uid.number(),
                gid: attrs.gid.number(),
                ..Inode::default()
            },
            None,
            now(),
            |ino, inode| {
                let result = self.new_node(ino, inode, epoch, None).and_then(|node| {
                    prepare(node.clone())?;
                    prepared = Some((node, inode));
                    Ok(())
                });
                result.map_err(|e| {
                    preparation_error = Some(e);
                    ops::Error::EIO
                })
            },
        );
        if let Some(e) = preparation_error {
            state.reservations.release(grant.grant);
            return Err(e);
        }
        let ino = state.finish_metadata(&[dir], grant, result)?;
        let (node, inode) = prepared.ok_or(Errno(EIO))?;
        self.finish_create_open(state, dir, name, ino, node, inode, parent_incarnation, overlay.zip(slot))
    }
    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Link, CostPhase::Operation);
        let _exact;
        let state = if self.inner.overlay.get().is_some() {
            match self.admit_namespace(dir, name, overlay::Edit::Link(ino, check), None)? {
                Ok(_) => return Ok(()),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else {
            self.mutation_admission_lock(CostOp::Link)?
        };
        state.writable()?;
        if state.files.tag(ino) != state.files.tag(dir) {
            return Err(Errno(EXDEV));
        }
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Link, state, || self.mutation_admission_lock(CostOp::Link), |state| {
            let parent = state.directory(dir)?;
            let source = state.attrs(ino)?;
            if source.kind == NodeKind::Directory {
                return Err(Errno(EPERM).into());
            }
            check(parent, source)?;
            state.root_change(dir, &self.inner.root_frozen)?;
            let grant = state.reserve_metadata(&[ino, dir], 4, false, false, Operation::Allocate)?;

            Ok(grant)
        })?;
        let _edit = self.inner.costs.span(CostOp::Link, CostPhase::Edit);
        let result = state.files.link(ino, dir, name, now());
        state.finish_metadata(&[ino, dir], grant, result)
    }
    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        self.remove_entry(dir, name, which.directory, |parent, victim, attrs| {
            if which.expected != victim || which.owner != attrs.uid || which.parent != parent.attrs {
                return Err(Errno(EAGAIN));
            }
            swap_files::may_unlink(self.inner.id, victim)
        })
    }
    fn unlink_file(
        &self, dir: u64, name: &[u8], check: &dyn Fn(NodeAttrs, InodeAttrs) -> Result<(), Errno>,
    ) -> Option<Result<(), Errno>> {
        self.pathname_cache(dir)?;
        let _frozen = match self.inner.freeze.enter() {
            Ok(hold) => hold,
            Err(error) => return Some(Err(error)),
        };
        match self.remove_entry(dir, name, false, |parent, victim, owner| {
            check(parent, owner)?;
            swap_files::may_unlink(self.inner.id, victim)
        }) {
            // The ordinary walk handles directory covers and the VFS retry.
            Err(Errno(EISDIR | EAGAIN)) => None,
            result => Some(result),
        }
    }
    fn rename(
        &self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        mode: RenameMode,
        check: &RenameCheck<'_>,
    ) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Rename, CostPhase::Operation);
        let _exact;
        let state = if self.inner.overlay.get().is_some() {
            match self.admit_namespace(to_dir, to, overlay::Edit::Rename(from_dir, from, mode, check), None)? {
                Ok(_) => return Ok(()),
                Err(gate) => _exact = gate,
            }
            self.drain_deferred()?
        } else if !staged(from_dir) && !staged(to_dir) {
            loop {
                let state = {
                    let _wait = self.inner.costs.span(CostOp::Rename, CostPhase::Wait);
                    self.foreground_lock_raw()?
                };
                match self.front_rename(state, (from_dir, from), (to_dir, to), mode, check)? {
                    FrontStep::Done(result) => return result,
                    FrontStep::Declined(state) => break self.front_settled(state)?,
                    FrontStep::Full(state) => self.front_await_freeze(state, CostOp::Rename)?,
                }
            }
        } else {
            self.mutation_admission_lock(CostOp::Rename)?
        };
        state.writable()?;
        if state.files.tag(from_dir) != state.files.tag(to_dir) {
            return Err(Errno(EXDEV));
        }
        let exchange = mode == RenameMode::Exchange;
        let (mut state, (grant, objects, replaced, pin, removed)) = self.reserve_with_pressure(CostOp::Rename, state, || self.mutation_admission_lock(CostOp::Rename), |state| {
            let parent = state.directory(from_dir)?;
            let dest_parent = state.directory(to_dir)?;
            let result = state.files.lookup(from_dir, from);
            let source = state.observed(result)?;
            let source = state.attrs(source)?;
            let dest = match state.files.lookup(to_dir, to) {
                Ok(ino) => Some(state.attrs(ino)?),
                Err(ops::Error::ENOENT) => None,
                Err(e) => return state.observed(Err(e)).map_err(Into::into),
            };
            // renameat2(2): RENAME_EXCHANGE needs both names.
            if exchange && dest.is_none() {
                return Err(Errno(ENOENT).into());
            }
            check(parent, dest_parent, source, dest)?;
            if mode == RenameMode::NoReplace && dest.is_some() {
                return Err(Errno(EEXIST).into());
            }
            if let Some(dest) = dest.filter(|dest| dest.ino != source.ino && dest.nlink == 1) {
                state.victim_open(dest.ino)?;
            }
            let mut objects = Vec::new();
            objects.try_reserve_exact(4).map_err(|_| Errno(ENOMEM))?;
            objects.extend_from_slice(&[from_dir, to_dir, source.ino]);
            if let Some(dest) = dest { objects.push(dest.ino); }
            state.root_change(from_dir, &self.inner.root_frozen)?;
            if exchange {
                // Two removals and two additions; neither inode loses a link.
                let grant = state.reserve_metadata(&objects, 16, false, false, Operation::InPlace)?;
                return Ok((Some(grant), objects, None, None, None));
            }
            // An empty directory that another one replaces is removed as by
            // rmdir(2). The edit refuses one that is not empty.
            let mut removed = None;
            if let Some(dest) = dest.filter(|dest| {
                dest.ino != source.ino && dest.kind == NodeKind::Directory && source.kind == NodeKind::Directory
            }) {
                let inode = state.inode(dest.ino)?;
                if inode.size == 0 {
                    removed = Self::kept_directory(state, to_dir, to, dest.ino, inode)?;
                }
            }
            let pin = if let Some(dest) = dest.filter(|dest| {
                removed.is_some() || state.overlay.is_some() && dest.ino != source.ino && dest.nlink == 1
            }) {
                let inode = state.inode(dest.ino)?;
                self.retain_namespace_victim(state, dest.ino, inode)?
            } else { None };
            // Replacing a name releases a file (DEV-250(2b)): on one ROOT it
            // has the same settled trial an unlink takes when its estimate
            // is refused.
            let operation = Operation::InPlace;
            let estimated = state.reserve_metadata(&objects, 12, false, dest.is_some(), operation);
            let grant = if dest.is_some() && state.release_settles(operation, &estimated) {
                let bound = self.inner.mounted_root.device.reuse_bound();
                state.settle_release(operation, bound, |files| files.rename(from_dir, from, to_dir, to, now()))?;
                None
            } else {
                Some(estimated?)
            };

            Ok((grant, objects, dest.map(|dest| dest.ino), pin, removed))
        })?;
        let _edit = self.inner.costs.span(CostOp::Rename, CostPhase::Edit);
        state.path_cache.invalidate_name(from_dir, from, true);
        state.path_cache.invalidate_name(to_dir, to, true);
        match grant {
            Some(grant) => {
                let result = if exchange {
                    state.files.exchange(from_dir, from, to_dir, to, now())
                } else {
                    state.files.rename(from_dir, from, to_dir, to, now())
                };
                state.finish_metadata(&objects, grant, result)?;
            }
            None => state.edited(&objects, Ok(()))?,
        }
        if replaced.is_some() {
            state.ask_for_orphans(ORPHAN_LIMIT);
        }
        let holder = replaced.zip(removed).and_then(|(ino, kept)| Self::keep_directory(&mut state, ino, kept));
        let orphan = replaced.and_then(|ino| Self::take_orphan_cache_pin(&mut state, ino));
        if let Some(ino) = replaced {
            state.forget_unlinked_cache(ino);
        }
        drop(state);
        drop(orphan);
        drop(holder);
        drop(pin);
        Ok(())
    }
    fn write_from(&self, node: &VNode, req: WriteReq, bytes: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        let _frozen = self.enter_file_change()?;
        // The work runs in a closure so an ENOMEM it returns is reported (`report_nomem`).
        let result = (|| -> Result<WriteResult, WriteError> {
            let _mutation = i7::exception("mutation");
            let _operation = self.inner.costs.span(CostOp::Write, CostPhase::Operation);
            #[cfg(any(test, feature = "profile"))]
            let entry = self.inner.costs.span(CostOp::Write, CostPhase::WriteEntry);
            self.check_node(node)?;
            if let Some(bytes) = bytes.as_slice() {
                if let Some(written) = self.write_deferred_birth(node, req, bytes)? {
                    return Ok(written);
                }
            }
            let _exact = self.begin_exact_file_edit(node.ino, CostOp::Write)?;
            // From the first part to the last, before the mount lock (E3 plan
            // 7.3, 15): a read through the cache sees the write whole or not at
            // all.
            // claim-lint:ok: tools/breenfs-host-tests/src/read_cache.rs a_read_sees_all_of_a_concurrent_two_page_write_or_none.
            let _io = node.map.io_exclusive();
            refuse_disk_file(node)?;
            let part = self.write_part_bytes();
            #[cfg(any(test, feature = "profile"))]
            drop(entry);
            if bytes.len() <= part {
                #[cfg(any(test, feature = "profile"))]
                let admit = self.inner.costs.span(CostOp::Write, CostPhase::WriteAdmit);
                let state = self.admit_data(node.ino, touched_bytes(bytes.len()), Split::No, CostOp::Write)?;
                #[cfg(any(test, feature = "profile"))]
                drop(admit);
                let written = self.write_part(CostOp::Write, state, node, req, bytes, false, true)?;
                if written.limited || written.bytes == bytes.len() { return Ok(written); }
                // A volume near its end took a part: the rest goes on from
                // there, and an error then reports what was written.
                let rest = WriteReq { at: WriteAt::Offset(written.offset + written.bytes as u64), ..req };
                let rest = self.write_split(node, rest, bytes.slice(written.bytes..bytes.len()), part);
                return Ok(match rest {
                    Ok(rest) => WriteResult { bytes: written.bytes + rest.bytes, limited: rest.limited, ..written },
                    Err(_) => written,
                });
            }
            self.write_split(node, req, bytes, part)
        })();
        if matches!(result, Err(WriteError::Filesystem(Errno(ENOMEM)))) { report_nomem("write", node.ino); }
        result
    }
    fn fallocate(&self, node: &VNode, mode: u32, offset: u64, len: u64, clear_setid: bool) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        resize(self, node, || self.allocate_range(node, mode, offset, len, clear_setid))
    }
    fn resize(
        &self,
        node: &VNode,
        size: u64,
        clear_setid: bool,
        check: &dyn Fn(NodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let _frozen = self.inner.freeze.enter()?;
        resize(self, node, || {
        // Shrinking can keep one zeroed partial tail page.
        let mut admitted = self.admit_data(node.ino, BLOCK_SIZE as u64, Split::No, CostOp::Resize)?;
        let mut staged = Staged::default();
        loop {
        // Growing past a pending trim's recorded size finishes the trim
        // first (DEV-97(3)); a shrink continues it from its own first batch.
        admitted = self.finish_trim(CostOp::Resize, admitted, node.ino, size, Split::No, BLOCK_SIZE as u64)?;
        let (mut state, (inode, mapped_tail, planned, before)) = self.reserve_with_pressure(
            CostOp::Resize, admitted, || self.admit_data(node.ino, BLOCK_SIZE as u64, Split::No, CostOp::Resize), |state| {
                let inode = state.regular(node.ino)?;
                check(state.attrs(node.ino)?)?;
                if size > (1 << 63) - 4096 {
                    return Err(Errno(EFBIG).into());
                }
                let floor = size / BLOCK_SIZE as u64 * BLOCK_SIZE as u64;
                let mapped_tail = if size < inode.size && size % BLOCK_SIZE as u64 != 0 {
                    // A frozen generation's tail page is copied into this one.
                    let index = floor / BLOCK_SIZE as u64;
                    let frozen = state.dirty.get(&node.ino).is_none_or(|open| open.pages.get(index).is_none())
                        && state.page(node.ino, index).is_some();
                    frozen || match self.tail_backed(state, node.ino, floor, &mut staged)? {
                        Some(backed) => backed,
                        // The reservations come after this: stage the cold nodes and retry.
                        None => return Ok((inode, false, None, None)),
                    }
                } else { false };
                // Shrinking records the trim and the inode; growing, the inode.
                state.root_change(node.ino, &self.inner.root_frozen)?;
                state.files.make_room(if size < inode.size { 2 } else { 1 }).map_err(errno)?;
                // The inode replay record's comparison copy precedes the page edit.
                let before = state.files.replay_before(node.ino).map_err(errno)?;
                // The inode edit, and a shrink's extent trim with its
                // reference changes, are planned and reserved here, before
                // the page edit (review C2). A shrink's nblocks follows its
                // trim, so the plan computes the inode it stores.
                let mut changed = inode;
                changed.size = size;
                changed.mtime = now();
                changed.ctime = changed.mtime;
                if clear_setid {
                    changed.mode &= !content_privilege(changed.mode);
                }
                let prepared = if size < inode.size {
                    state.files.prepare_trim(node.ino, size, changed).map_err(errno)?
                } else {
                    (changed, state.files.prepare_inode(node.ino, changed).map_err(errno)?)
                };
                let grant = if size < inode.size {
                    let estimated = state.reserve_shrink(node.ino, floor, mapped_tail, false);
                    if state.release_settles(Operation::Truncate, &estimated) {
                        // The settled first batch covers R; later batches
                        // are the cleanup service's, under the same floor.
                        state.trial_release(self.inner.mounted_root.device.reuse_bound(),
                            |files| files.preview_shrink(node.ino, changed, mapped_tail))?;
                        state.reserve_shrink(node.ino, floor, mapped_tail, true)?
                    } else {
                        estimated?
                    }
                } else {
                    state.reserve_data(node.ino, floor, usize::from(mapped_tail), Operation::InPlace, false)?
                };
                Ok((inode, mapped_tail, Some((grant, prepared)), before))
            },
        )?;
        if staged.needs_io() {
            self.stage(state, &mut staged)?;
            admitted = self.admit_data(node.ino, BLOCK_SIZE as u64, Split::No, CostOp::Resize)?;
            continue;
        }
        let _edit = self.inner.costs.span(CostOp::Resize, CostPhase::Edit);
        let Some((grant, (changed, prepared))) = planned else { return Ok(()); };
        if node.map.prepare_resize(inode.size, size).is_err() {
            state.reservations.release(grant.grant);
            return Err(Errno(ENOMEM));
        }
        let shrinking = size < inode.size;
        let block = BLOCK_SIZE as u64;
        let (tail, within) = (size / block, (size % block) as usize);
        let mut tail_write = None;
        if shrinking {
            // The frozen generation shares the cache's frame of the new last
            // page: the shrink gives it a copy before it zeroes that frame's
            // tail (11.2, 7.5).
            let frozen_tail = within != 0 && node.map.cached_frame(tail).is_some_and(|frame| {
                state.pending.as_ref().and_then(|pages| pages.nodes.get(&node.ino))
                    .and_then(|frozen| frozen.pages.frame(tail))
                    .is_some_and(|slot| slot.is(frame))
            });
            let result = self.edit_pages(&mut state, node.ino, "resize-read-metadata", &mut staged, |open, read| {
                // The kept part of a mapped or dirty partial last page is this
                // generation's, zeroed past the new EOF; it goes through the
                // page cache (E3-8), prepared before anything changes.
                let write = if within != 0 && (mapped_tail || frozen_tail || open.pages.get(tail).is_some()) {
                    open.cache.get_or_insert_with(|| node.map.downgrade());
                    let pages = &open.pages;
                    let mut write = node.map.prepare_cache_write(tail, tail + 1, |_| true, |index, page| {
                        match pages.get(index) {
                            Some(old) => {
                                page.copy_from_slice(old);
                                Ok(())
                            }
                            None => read(index * block, page),
                        }
                    })?;
                    // The frozen generation's copy is taken here, before the
                    // dirty map is trimmed, so a refused frame leaves the map whole.
                    if frozen_tail {
                        write.reserve_copy(tail)?;
                    }
                    open.pages.reserve_shares(tail, 1)?;
                    Some(write)
                } else {
                    None
                };
                open.pages.truncate(size);
                open.allocated_end = open.allocated_end.min(size);
                // A frozen generation's pages past the new EOF are not this
                // generation's bytes, even if the file grows again (601(2)).
                // Hide them only once the shrink succeeded: a failed one
                // changes no visible page (x11c C1).
                let end = size.div_ceil(BLOCK_SIZE as u64);
                open.hide_frozen_from = Some(open.hide_frozen_from.map_or(end, |from| from.min(end)));
                Ok(write)
            });
            if staged.needs_io() {
                // No page changed; the grant goes back with the refusal.
                let _ = state.finish_data(node.ino, grant, result.map(|_| ()));
                self.stage(state, &mut staged)?;
                admitted = self.admit_data(node.ino, BLOCK_SIZE as u64, Split::No, CostOp::Resize)?;
                continue;
            }
            match result {
                Ok(write) => {
                    tail_write = write;
                    state.finish_data(node.ino, grant, Ok(()))?;
                }
                Err(error) => {
                    state.finish_data(node.ino, grant, Err(error))?;
                    return Err(Errno(EIO));
                }
            }
        } else {
            if let Err(error) = state.reserve_dirty(node.ino) {
                state.reservations.release(grant.grant);
                return Err(error);
            }
            state.finish_data(node.ino, grant, Ok(()))?;
        }
        state.files.replay_bounds = None;
        if shrinking { state.released = state.released.saturating_add(inode.nblocks); }
        let inode = changed;
        // The frozen generation's copies below come before the cache's new size.
        let sizing = node.sizing();
        let result = if shrinking {
            state.files.put_prepared_trim(node.ino, size, before, inode, prepared)
        } else {
            state.files.put_prepared_inode(node.ino, before, inode, prepared)
        };
        let result = state.edited(&[node.ino], result);
        let result = if shrinking { state.after_pages("resize-inode", result) } else { result };
        if result.is_ok() {
            // Keep the edit's known result, as a write does: edited's refresh
            // skips a VNode whose inode it cannot read back, and the cache
            // transition below follows the VNode's size (review M1).
            state.inodes.insert(node.ino, inode);
            sizing.publish(inode.size);
            *node.times.lock() = attributes(node.ino, inode)?.times;
        }
        let open_generation = state.open_generation();
        if let (Some(write), Some(frozen)) = (tail_write.as_mut(), state.pending.as_ref().and_then(|pages| pages.nodes.get(&node.ino))) {
            if let Some(slot) = frozen.pages.frame(tail) {
                write.give_copy(tail, slot);
            }
        }
        drop(sizing);
        match tail_write {
            Some(write) if result.is_ok() => {
                let written = write.publish(&node.map, open_generation, |_, page| page[within..].fill(0));
                state.share_pages(node.ino, written);
            }
            _ => node.map.note_change(open_generation),
        }
        return result;
        }
        })
    }
    fn writeback_pages(
        &self,
        node: &VNode,
        page: u64,
        bytes: &[u8],
        io: &dyn MappingIo,
    ) -> Result<(), Errno> {
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Writeback, CostPhase::Operation);
        self.check_node(node)?;
        let mapping = io.as_any().downcast_ref::<Mapping<W>>().ok_or(Errno(EIO))?;
        if !Arc::ptr_eq(&mapping.fs.inner, &self.inner)
            || mapping.node.ino != node.ino
            || mapping.node.incarnation != node.incarnation
        {
            return Err(Errno(EXDEV));
        }
        mapping.staged_generation.set(None);
        self.wait_out_pause()?;
        let _exact = self.begin_exact_file_edit(node.ino, CostOp::Writeback)?;
        let block = BLOCK_SIZE as u64;
        let base = page.checked_mul(block).ok_or(Errno(EFBIG))?;
        let last = page + (bytes.len() as u64).div_ceil(block);
        let mut cursor = page;
        // The caller can reuse its mapped-page snapshot after this call. Only
        // this private copy enters the dirty map and later CRC calculation.
        let mut bounce = Vec::new();
        bounce
            .try_reserve_exact(bytes.len())
            .map_err(|_| Errno(ENOMEM))?;
        bounce.extend_from_slice(bytes);
        let mut admitted = self.admit(touched_bytes(bounce.len()), CostOp::Writeback)?;
        let mut staged = Staged::default();
        loop {
        let (mut state, run) = self.reserve_with_pressure(
            CostOp::Writeback, admitted, || self.admit(touched_bytes(bounce.len()), CostOp::Writeback), |state| {
                if !mapping.writable {
                    return Err(Errno(EROFS).into());
                }
                let mut inode = state.regular(node.ino)?;
                // A punch may have retired part of this snapshot before
                // admission. Only stage contiguous pages still held dirty.
                let mut dirty = node.map.dirty_indexes(cursor, last);
                let Some(first) = dirty.next() else { return Ok(None) };
                let mut stop = first + 1;
                for index in dirty {
                    if index != stop { break; }
                    stop += 1;
                }
                let offset = first * block;
                let start = (offset - base) as usize;
                let length = inode.size.saturating_sub(offset).min((stop - first) * block)
                    .min((bounce.len() - start) as u64) as usize;
                if length == 0 { return Ok(None); }
                state.root_change(node.ino, &self.inner.root_frozen)?;
                state.files.make_room(1).map_err(errno)?;
                // The inode replay record's comparison copy precedes the page edit.
                let before = state.files.replay_before(node.ino).map_err(errno)?;
                // The inode edit is planned and reserved before the page edit (review C2).
                inode.mtime = now();
                inode.ctime = inode.mtime;
                let prepared = state.files.prepare_inode(node.ino, inode).map_err(errno)?;
                let grant = state.reserve_write(node.ino, offset, length, false)?;
                Ok(Some((inode, first, stop, offset, start, length, grant, before, prepared)))
            },
        )?;
        let _edit = self.inner.costs.span(CostOp::Writeback, CostPhase::Edit);
        let Some((inode, first, stop, offset, start, length, grant, before, prepared)) = run else { return Ok(()) };
        // A write may have completed since the caller's snapshot, or while a
        // refused attempt staged its EOF page with the lock released. It
        // copied its bytes into the mapped pages under this lock, so take
        // those pages' bytes now (review C1 on #3310).
        let run = &mut bounce[start..start + length];
        node.map.refresh_writeback(first, run);
        let result = self.edit_pages(&mut state, node.ino, "writeback-read-metadata", &mut staged, |open, read| {
            open.cache.get_or_insert_with(|| node.map.downgrade());
            open.pages.write(offset, run, read)
        });
        if result.is_ok() {
            node.map.disown(first, stop);
            node.map.note_change(state.open_generation());
        }
        if staged.needs_io() {
            // No page changed; the grant goes back with the refusal.
            let _ = state.finish_data(node.ino, grant, result);
            self.stage(state, &mut staged)?;
            admitted = self.admit(touched_bytes(bounce.len()), CostOp::Writeback)?;
            continue;
        }
        state.finish_data(node.ino, grant, result)?;
        state.files.replay_bounds = None;
        let result = state.files.put_prepared_inode(node.ino, before, inode, prepared);
        let result = state.edited(&[node.ino], result);
        state.after_pages("writeback-inode", result)?;
        mapping.staged_generation.set(Some(state.open_generation()));
        if stop == last { return Ok(()); }
        drop(state);
        cursor = stop;
        staged = Staged::default();
        admitted = self.admit(touched_bytes(bounce.len()), CostOp::Writeback)?;
        }
    }
    fn clear_mapping_privilege(&self, node: &VNode) -> Result<(), Errno> {
        // The shared write mapping this clear precedes is refused with EBUSY
        // while a freeze holds or starts (`refuses_shared_write`); the clear is
        // refused with it, before it changes the inode.
        let _frozen = self.inner.freeze.enter_unless_freezing()?.ok_or(Errno(EBUSY))?;
        let _mutation = i7::exception("mutation");
        let _operation = self.inner.costs.span(CostOp::Setattr, CostPhase::Operation);
        self.check_node(node)?;
        let (_exact, mut state) = self.exact_mutation_lock(CostOp::Setattr, || self.mutation_admission_lock(CostOp::Setattr))?;
        state.writable()?;
        let mut inode = state.regular(node.ino)?;
        if inode.mode & content_privilege(inode.mode) == 0 {
            return Ok(());
        }
        state.protect_edit()?;
        // Only a shared write mapping clears these bits here. While the root
        // is frozen that mapping is refused with EBUSY (DEV-44(2a)), so this
        // edit's refusal is too, rather than root_change's EROFS.
        state.root_change(node.ino, &self.inner.root_frozen)
            .map_err(|error| if error == Errno(EROFS) { Errno(EBUSY) } else { error })?;
        let _edit = self.inner.costs.span(CostOp::Setattr, CostPhase::Edit);
        inode.mode &= !content_privilege(inode.mode);
        inode.ctime = now();
        let result = state.files.put_inode(node.ino, inode);
        state.edited(&[node.ino], result)
    }
    fn xattr_as(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        let (name, value, mode) = match op {
            Xattr::Set { name, value, mode } => (name, Some(value), mode),
            Xattr::Remove { name } => (name, None, XattrSet::Replace),
            _ => {
                let bytes = self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
                    let inode = state.inode(ino)?;
                    let attrs = attributes(ino, inode)?.attrs;
                    let acl = if acl_xattr::needs_access(attrs, cred) {
                        let result = state.files.files.xattr_value::<ops::Error>(ino, posix_acl::ACCESS_NAME);
                        acl_xattr::decode(state.observed(result)?)?
                    } else {
                        None
                    };
                    xattr::check(&op, attrs, acl.as_ref(), cred)?;
                    let result = read_xattr(&state.files.files, ino, attrs, &op, cred);
                    state.observed(result)
                }))?;
                return xattr::copy(op, &bytes);
            }
        };
        let _frozen = self.inner.freeze.enter()?;
        if xattr::is_acl(name) {
            return self.set_acl_xattr(ino, name, value, mode, cred);
        }
        let _operation = self.inner.costs.span(CostOp::Xattr, CostPhase::Operation);
        let _mutation = i7::exception("mutation");
        let lock = || self.mutation_admission_lock(CostOp::Xattr);
        let (_exact, state) = self.exact_mutation_lock(CostOp::Xattr, lock)?;
        if state.committer.is_none() { return Err(Errno(EROFS)); }
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Xattr, state, lock, |state| {
            state.writable()?;
            let inode = state.inode(ino)?;
            let attrs = attributes(ino, inode)?.attrs;
            let acl = if acl_xattr::needs_access(attrs, cred) {
                let result = state.files.files.xattr_value::<ops::Error>(ino, posix_acl::ACCESS_NAME);
                acl_xattr::decode(state.observed(result)?)?
            } else {
                None
            };
            xattr::check(&op, attrs, acl.as_ref(), cred)?;
            let result = state.files.xattr_value(ino, name);
            let old = state.observed(result)?;
            match mode {
                XattrSet::Create if old.is_some() => return Err(Errno(EEXIST).into()),
                XattrSet::Replace if old.is_none() => return Err(Errno(ENODATA).into()),
                _ => (),
            }
            state.root_change(ino, &self.inner.root_frozen)?;
            let edits = ops::xattr_edits_for(old.as_ref().map_or(0, Vec::len), value.map_or(0, <[u8]>::len));
            let operation = if value.is_some() { Operation::Allocate } else { Operation::RemoveXattr };
            let estimated = state.reserve_metadata(&[ino], edits, false, false, operation);
            if value.is_none() && state.release_settles(Operation::RemoveXattr, &estimated) {
                state.settle_release(Operation::RemoveXattr, self.inner.mounted_root.device.reuse_bound(),
                    |files| files.xattr(ino, name, None, now()))?;
                return Ok(None);
            }
            Ok(Some(estimated?))
        })?;
        let _edit = self.inner.costs.span(CostOp::Xattr, CostPhase::Edit);
        if let Some(grant) = grant {
            let result = state.files.xattr(ino, name, value, now());
            state.finish_metadata(&[ino], grant, result)?;
        } else {
            state.edited(&[ino], Ok(()))?;
        }
        Ok(0)
    }
}
struct GenerationRoot {
    mount: usize,
    mounted: MountedRoot,
    closed_inodes: ops::Inodes,
}

/// Different root and VNode identity, with the same on-disk owner and Files
/// transaction as the writable default root.
struct GenerationView<W: Wait + 'static> {
    writer: BreenFs<W>,
    root: Arc<GenerationRoot>,
}

impl<W: Wait + 'static> GenerationView<W> {
    /// A read of the projected root, in the writer's no-wait passes
    /// (design 7.2).
    fn read_files<T>(
        &self,
        mut read: impl FnMut(&Files<'static, CachedNodeStore<'static, W>>) -> Result<T, ReadError>,
    ) -> Result<T, Errno> {
        let (id, closed) = (self.root.mounted.id, &self.root.closed_inodes);
        self.writer.passes(&mut metadata(|_: &BreenFs<W>, state: &mut MountState<W>| {
            let result = state.files.files.with_read_root(id, closed, |files| read(files));
            let result = state.observed(result)?;
            state.read_result(result)
        }))
    }

    fn check_node(&self, node: &VNode) -> Result<(), Errno> {
        if node.pin::<GenerationRoot>().is_some_and(|pin| core::ptr::eq(pin, self.root.as_ref())) {
            Ok(())
        } else {
            Err(Errno(EXDEV))
        }
    }
}

impl<W: Wait + 'static> FileSystem for GenerationView<W> {
    fn stacked(&self) -> bool {
        self.writer.stacked()
    }
    fn disk(&self) -> Option<usize> {
        self.writer.disk()
    }
    fn kind(&self) -> Result<&'static str, Errno> {
        self.writer.kind()
    }
    fn root(&self) -> Result<u64, Errno> {
        self.writer.root()
    }
    fn statfs(&self) -> Result<StatFs, Errno> {
        let mut stats = self.writer.statfs()?;
        stats.flags.read_only = true;
        Ok(stats)
    }
    fn sync(&self) -> Result<(), Errno> {
        self.writer.sync()
    }
    fn check_live(&self) -> Result<(), Errno> {
        self.writer.check_durable_roots(Some(self.root.mounted.id))
    }
    fn init_service(&self) -> Result<(), Errno> {
        self.writer.init_service()
    }
    /// The freeze is the writer's, whichever mount it was asked through.
    fn thaw(&self) -> Result<(), Errno> {
        self.writer.thaw()
    }
    fn shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.writer.shutdown(name, deadline)
    }
    fn requested_shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.writer.requested_shutdown(name, deadline)
    }
    fn report(&self, report: Report, name: &str, text: &mut alloc::string::String) -> Result<(), Errno> {
        self.writer.report(report, name, text)
    }
    fn report_mapping_cache(&self, text: &mut alloc::string::String) -> Result<(), Errno> {
        self.writer.report_mapping_cache(text)
    }
    fn mutation_costs(&self, name: &str, text: &mut alloc::string::String) -> Result<(), Errno> {
        self.writer.mutation_costs(name, text)
    }
    fn failure(&self) -> Option<(&'static str, i32)> {
        self.writer.failure()
    }
    fn read_only(&self) -> Result<bool, Errno> {
        Ok(true)
    }
    fn max_file_size(&self) -> Result<u64, Errno> {
        self.writer.max_file_size()
    }
    fn seek_region(&self, node: &VNode, start: u64, data: bool) -> Result<u64, Errno> {
        self.check_node(node)?;
        let ino = node.ino;
        self.read_files(|files| {
            let size = files.inode(ino)?.size;
            files.seek_region(ino, size, start, data, core::iter::empty())
        })?.ok_or(Errno(ENXIO))
    }
    fn map_extents(&self, node: &VNode, start: u64, limit: usize) -> Result<(u32, Vec<FileExtent>), Errno> {
        self.check_node(node)?;
        let ino = node.ino;
        let runs = self.read_files(|files| {
            let size = files.inode(ino)?.size;
            files.mapping(ino, size, start, core::iter::empty(), limit, file_extent)
        })?;
        Ok((BLOCK_SIZE as u32, runs))
    }
    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        let inode = self.read_files(|files| Ok(files.inode(ino)?))?;
        attributes(ino, inode)
    }
    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        let inode = self.read_files(|files| Ok(files.inode(ino)?))?;
        let fs = Arc::try_new(Self { writer: self.writer.clone(), root: self.root.clone() })
            .map_err(|_| Errno(ENOMEM))?;
        Arc::try_new(VNode::new(
            self.root.mount, ino, inode.created_generation, inode.size,
            attributes(ino, inode)?.times, fs, inode.created_generation, self.root.clone(),
        )?).map_err(|_| Errno(ENOMEM))
    }
    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> {
        self.read_files(|files| Ok(files.lookup(dir, name)?))
    }
    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        self.check_node(dir)?;
        self.open(self.lookup(dir.ino, name)?)
    }
    fn touch(&self, _: &VNode, _: bool) {}
    fn parent(&self, dir: u64) -> Result<u64, Errno> {
        let inode = self.read_files(|files| Ok(files.inode(dir)?))?;
        if kind(inode.mode)? != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        Ok(inode.parent)
    }
    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.readdir_names(dir, cookie, &mut |entry, next| sink(entry.try_to_owned()?, next))
    }
    fn readdir_names(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        let (id, closed) = (self.root.mounted.id, &self.root.closed_inodes);
        self.writer.readdir_in_passes(false, cookie, sink, |state, start, collect| {
            let result = state.files.files.with_read_root(id, closed, |files| -> Result<_, ReadError> {
                Ok(read_directory(files, dir, start, collect)?)
            });
            let result = state.observed(result)?;
            state.read_result(result)?
        }).map(|(next, _)| next)
    }
    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno> {
        self.read_files(|files| Ok(files.readlink(ino)?))
    }
    fn cache_policy(&self) -> CachePolicy {
        CachePolicy::Native
    }
    /// A snapshot's fill (E3-4): its view's extents, in the writer mount's
    /// no-wait passes, read from the device through the writer mount's bounce
    /// buffer. A snapshot has no dirty pages.
    fn fill(&self, node: &VNode, _: &dyn MappingIo, pages: &mut FillBatch) -> Result<(), Errno> {
        self.check_node(node)?;
        let mut bounce = self.writer.inner.bounce.take()?;
        let view = Some((self.root.mounted.id, self.root.closed_inodes.clone()));
        self.writer.passes(&mut FillOp { ino: node.ino, view, pages, bounce: bounce.bytes(), fills: FrameFills::default() })
    }
    fn read(&self, node: &VNode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.check_node(node)?;
        self.writer.passes(&mut ViewRead {
            id: self.root.mounted.id,
            closed: self.root.closed_inodes.clone(),
            ino: node.ino,
            off,
            buf,
            fills: Fills::default(),
        })
    }
    fn fsync(&self, node: &VNode, _: bool) -> Result<(), Errno> {
        self.check_node(node)
    }
    fn mapping_io(&self, node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        self.check_node(node)?;
        let attr = self.getattr(node.ino)?;
        match attr.kind {
            NodeKind::Regular => {}
            NodeKind::Directory => return Err(Errno(EISDIR)),
            _ => return Err(Errno(EINVAL)),
        }
        Ok(Box::try_new(Mapping {
            fs: self.writer.clone(),
            node: self.open(node.ino)?,
            size: attr.size,
            writable: false,
            staged_generation: Cell::new(None),
        }).map_err(|_| Errno(ENOMEM))?)
    }
    fn setattr(&self, _: u64, _: SetAttr) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn inode_flags(&self) -> u32 {
        format::INODE_FLAGS_KNOWN
    }
    fn set_inode_flags(&self, _: u64, _: u32, _: u32) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn version(&self, node: &VNode) -> Result<u32, Errno> {
        Ok(node.incarnation as u32)
    }
    fn create(&self, _: u64, _: &[u8], _: NewNode<'_>) -> Result<u64, Errno> {
        Err(Errno(EROFS))
    }
    fn create_open(
        &self, _: u64, _: &[u8], _: NodeKind,
        _: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        _: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn link(&self, _: u64, _: u64, _: &[u8], _: &LinkCheck<'_>) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn remove(&self, _: u64, _: &[u8], _: Remove) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn rename(&self, _: u64, _: &[u8], _: u64, _: &[u8], _: RenameMode, _: &RenameCheck<'_>) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn write_from(&self, _: &VNode, _: WriteReq, _: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        Err(Errno(EROFS).into())
    }
    fn resize(&self, _: &VNode, _: u64, _: bool, _: &dyn Fn(NodeAttrs) -> Result<(), Errno>) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn writeback_pages(&self, _: &VNode, _: u64, _: &[u8], _: &dyn MappingIo) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn clear_mapping_privilege(&self, _: &VNode) -> Result<(), Errno> {
        Err(Errno(EROFS))
    }
    fn posix_acl(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, posix_acl::Acl)>, Errno> {
        let (marker, name) = if default {
            (posix_acl::DEFAULT, posix_acl::DEFAULT_NAME)
        } else {
            (posix_acl::ACCESS, posix_acl::ACCESS_NAME)
        };
        // The inode and its ACL in one read, so the two agree.
        let (inode, bytes) = self.read_files(|files| {
            let inode = files.inode(ino)?;
            if u32::from(marker) & inode.acl == 0 {
                return Ok((inode, None));
            }
            Ok((inode, files.xattr_value::<ReadError>(ino, name)?))
        })?;
        let attrs = attributes(ino, inode)?.attrs;
        Ok(acl_xattr::decode(bytes)?.map(|acl| (attrs, acl)))
    }
    fn xattr_as(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        if matches!(op, Xattr::Set { .. } | Xattr::Remove { .. }) { return Err(Errno(EROFS)); }
        let attrs = self.getattr(ino)?.attrs;
        let acl = if acl_xattr::needs_access(attrs, cred) {
            self.posix_acl(ino, false)?.map(|(_, acl)| acl)
        } else {
            None
        };
        xattr::check(&op, attrs, acl.as_ref(), cred)?;
        let bytes = self.read_files(|files| read_xattr(files, ino, attrs, &op, cred))?;
        xattr::copy(op, &bytes)
    }
}

fn read_directory<S: super::btree::NodeStore>(
    files: &Files<'_, S>,
    dir: u64,
    mut cookie: u64,
    sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
) -> Result<Result<u64, Errno>, ops::Error> {
    let mut outcome = Ok(());
    files.visit_directory_names(dir, cookie, &mut |next, ino, kind, name| {
        let accepted = record_kind(kind).and_then(|kind| sink(DirName { ino, kind, name }, next));
        match accepted {
            Ok(true) => { cookie = next; true }
            Ok(false) => false,
            Err(error) => { outcome = Err(error); false }
        }
    })?;
    Ok(outcome.map(|()| cookie))
}

fn read_xattr<S: super::btree::NodeStore, E: From<ops::Error>>(
    files: &Files<'_, S>, ino: u64, attrs: InodeAttrs, op: &Xattr<'_>, cred: Option<&Credentials>,
) -> Result<Vec<u8>, E> {
    match op {
        Xattr::Get { name, .. } if xattr::is_acl(name) => acl_xattr::read_acl(files, ino, attrs, name),
        Xattr::Get { name, .. } => files.xattr_value::<E>(ino, name)?.ok_or_else(|| ops::Error::ENODATA.into()),
        Xattr::List { .. } => files.xattr_list(ino, |name| xattr::visible(name, cred)),
        _ => Err(ops::Error::EINVAL.into()),
    }
}


// Match the content-change policy in fs/ext2/mod.rs::content_privilege.
fn content_privilege(mode: u32) -> u32 {
    0o4000 | if mode & 0o0010 != 0 { 0o2000 } else { 0 }
}
// Same relatime predicate as fs/ext2/inode.rs::needs_atime_update, using
// BreenFS's full timestamp precision. A read changes neither mtime nor ctime.
fn needs_atime_update(inode: &Inode, now: Time) -> bool {
    let atime = (inode.atime.seconds, inode.atime.nanos);
    let now = (now.seconds, now.nanos);
    now > atime
        && (atime <= (inode.mtime.seconds, inode.mtime.nanos)
            || atime <= (inode.ctime.seconds, inode.ctime.nanos)
            || now >= (inode.atime.seconds.saturating_add(86400), inode.atime.nanos))
}
fn now() -> Time {
    let (seconds, nanos) = crate::time::get_real_time_ns();
    Time { seconds, nanos: nanos as u32 }
}
fn time(t: Timestamp) -> Time {
    Time {
        seconds: t.sec,
        nanos: t.nsec,
    }
}

fn inode_changes(attrs: SetAttr) -> ops::SetAttr {
    ops::SetAttr {
        mode: attrs.mode.map(u32::from),
        uid: attrs.uid.map(Kuid::number),
        gid: attrs.gid.map(Kgid::number),
        atime: attrs.atime.map(time),
        mtime: attrs.mtime.map(time),
    }
}

// The mount's file data in filesystem block units, read straight from the
// device, since the block cache keeps metadata only (docs/plans/e3-page-cache.md
// 14). Commit writes use the raw device.
struct DataBlocks {
    device: Arc<dyn BlockDevice>,
    blocks: u64,
}
impl BlockDevice for DataBlocks {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        if block >= self.blocks || bytes.len() != BLOCK_SIZE {
            return Err(BlockError::OutOfBounds);
        }
        let sector = self.device.block_size();
        if sector == 0 || BLOCK_SIZE % sector != 0 {
            return Err(BlockError::IoError);
        }
        let start = block
            .checked_mul((BLOCK_SIZE / sector) as u64)
            .ok_or(BlockError::OutOfBounds)?;
        self.device.read_blocks(start, BLOCK_SIZE / sector, bytes)
    }
    /// One device request for `count` consecutive data blocks.
    fn read_blocks(&self, block: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        let length = count.checked_mul(BLOCK_SIZE).ok_or(BlockError::OutOfBounds)?;
        if block.checked_add(count as u64).is_none_or(|end| end > self.blocks) || bytes.len() < length {
            return Err(BlockError::OutOfBounds);
        }
        let sector = self.device.block_size();
        if sector == 0 || BLOCK_SIZE % sector != 0 {
            return Err(BlockError::IoError);
        }
        let start = block
            .checked_mul((BLOCK_SIZE / sector) as u64)
            .ok_or(BlockError::OutOfBounds)?;
        self.device.read_blocks(start, length / sector, &mut bytes[..length])
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.blocks
    }
    fn flush(&self) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
}
// Fill bounce buffers (docs/plans/e3-page-cache.md 6.4). A fill owns one as
// a token from its device read through its last copy into a frame, so no
// other fill can reuse it between a run's CRC check and that copy. A fill
// reads its runs with the mount lock released (E2 design 7.2), so fills can
// overlap: the pool keeps one buffer, a fill that finds it empty allocates
// its own, and the pool keeps one.
struct BouncePool(Mutex<Option<Vec<u8>>>);
struct Bounce<'a> {
    pool: &'a BouncePool,
    bytes: Vec<u8>,
}
impl BouncePool {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }
    fn take(&self) -> Result<Bounce<'_>, Errno> {
        // Not in the match itself, whose value would keep the pool's lock while the
        // new buffer waits for memory, and other fills spin on that lock.
        let kept = self.0.lock().take();
        let bytes = match kept {
            Some(bytes) => bytes,
            None => {
                // One block-layer request: the most a fill's run reads at once.
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(crate::block::cache::RUN_BYTES).map_err(|_| Errno(ENOMEM))?;
                bytes.resize(crate::block::cache::RUN_BYTES, 0);
                bytes
            }
        };
        Ok(Bounce { pool: self, bytes })
    }
}
impl Bounce<'_> {
    fn bytes(&mut self) -> &mut Vec<u8> {
        &mut self.bytes
    }
}
impl Drop for Bounce<'_> {
    fn drop(&mut self) {
        let mut slot = self.pool.0.lock();
        if slot.is_none() {
            *slot = Some(core::mem::take(&mut self.bytes));
        }
    }
}

/// The page pieces of `[at, at + len)` in a target whose byte 0 is the start
/// of batch page `from`: (batch page, offset in it, offset in the range, length).
fn page_pieces(from: usize, at: usize, len: usize) -> impl Iterator<Item = (usize, usize, usize, usize)> {
    let mut pos = at;
    let end = at + len;
    core::iter::from_fn(move || {
        (pos < end).then(|| {
            let within = pos % BLOCK_SIZE;
            let take = (BLOCK_SIZE - within).min(end - pos);
            let piece = (from + pos / BLOCK_SIZE, within, pos - at, take);
            pos += take;
            piece
        })
    })
}

/// A fill batch's frames as the target of a clean read (E3-4): the read's
/// byte 0 is the start of batch page `from`, and it covers `len` bytes. Each
/// page's report is the outcome of its bytes.
struct Frames<'a> {
    pages: &'a mut FillBatch,
    from: usize,
    len: usize,
}
impl Frames<'_> {
    fn report(&mut self, at: usize, len: usize, outcome: FillPage) {
        for (n, ..) in page_pieces(self.from, at, len) {
            self.pages.report(n, outcome);
        }
    }
}
impl ops::ReadTarget for Frames<'_> {
    fn len(&self) -> usize {
        self.len
    }
    fn contiguous(&mut self, at: usize, len: usize) -> Option<&mut [u8]> {
        let within = at % BLOCK_SIZE;
        (within + len <= BLOCK_SIZE)
            .then(|| &mut self.pages.page_mut(self.from + at / BLOCK_SIZE)[within..within + len])
    }
    fn wrote(&mut self, at: usize, len: usize) {
        self.report(at, len, FillPage::Data);
    }
    fn copy_in(&mut self, at: usize, bytes: &[u8]) {
        for (n, within, from, take) in page_pieces(self.from, at, bytes.len()) {
            self.pages.copy_in(n, within, &bytes[from..from + take]);
            self.pages.report(n, FillPage::Data);
        }
    }
    fn hole(&mut self, at: usize, len: usize) {
        for (n, within, _, take) in page_pieces(self.from, at, len) {
            self.pages.page_mut(n)[within..within + take].fill(0);
            self.pages.report(n, FillPage::Hole);
        }
    }
    fn failed(&mut self, at: usize, len: usize, error: ReadError) -> Result<(), ReadError> {
        let errno = match error {
            ReadError::Metadata(error) => return Err(ReadError::Metadata(error)),
            ReadError::Device(error) => read_cause_errno(error.into()),
            ReadError::Data => Errno(EIO),
        };
        self.report(at, len, FillPage::Error(errno));
        Ok(())
    }
}

impl<W: Wait> Drop for Mount<W> {
    fn drop(&mut self) {
        self.signal.wake_all();
        drop(self.owner.take());
    }
}

// The transfer retains a VNode, keeping unlinked extents alive. Publication
// holds the mount guard before entering the caller's mapping critical section.
struct Mapping<W: Wait + 'static> {
    fs: BreenFs<W>,
    node: Arc<VNode>,
    size: u64,
    writable: bool,
    staged_generation: Cell<Option<u64>>,
}
impl<W: Wait + 'static> BreenFs<W> {
    fn pin_mapping(&self, entry: &mut NodeState, node: &Arc<VNode>) {
        if entry.links != 0 {
            entry.mapped = Some(node.clone());
        }
        // A store or unbind wakes the worker for new work. Wake it here
        // only if work was already pending (DEV-286 6).
        self.inner.signal.mappings.store(true, Ordering::Release);
        if node.map.writeback_pending() || node.map.eviction_pending() {
            self.inner.signal.worker.wake();
        }
    }
}
impl<W: Wait + 'static> MappingIo for Mapping<W> {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, Errno> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length).map_err(|_| Errno(ENOMEM))?;
        bytes.resize(length, 0);
        let read = self.node.filesystem.read(&self.node, offset, &mut bytes)?;
        // A read cut short by a truncate returns only the bytes it read, so
        // population can tell it from file bytes of 00.
        bytes.truncate(read);
        Ok(bytes)
    }
    fn read_into(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno> {
        self.node.filesystem.read(&self.node, offset, bytes)
    }
    fn needs_flush(&self) -> bool {
        self.writable
    }
    fn staged_writeback_generation(&self) -> Option<u64> {
        self.staged_generation.get()
    }
    fn sync(&self, first: u64, last: u64) -> Result<(), Errno> {
        if !self.writable {
            return Ok(());
        }
        // A clean range asks for a generation too.
        self.fs.wait_out_pause()?;
        // The open generation contains this range's staged writeback (or a
        // successor if it already committed). sync joins its receipt and waits
        // for the final flush, outside the mount lock.
        self.fs.sync_generation(None, false)?;
        self.fs.complete_mapping(&self.node, first, last);
        Ok(())
    }
    fn publish(&self, bind: &mut dyn FnMut(bool) -> Result<(), Errno>) -> Result<(), Errno> {
        let mut state = self.fs.foreground_lock()?;
        if self.writable {
            state.writable()?;
        }
        let append_only = state.inode(self.node.ino)?.flags & crate::fs::attrs::inode_flags::APPEND != 0;
        bind(append_only)?;
        if self.writable {
            let entry = state.nodes.get_mut(&self.node.ino).ok_or(Errno(EIO))?;
            self.fs.pin_mapping(entry, &self.node);
        }
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Split {
    No,
    Take,
    Held,
}
// The most dirty bytes a call over `len` bytes can add: the pages it spans at
// its worst alignment.
fn touched_bytes(len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    ((len as u64).div_ceil(BLOCK_SIZE as u64) + 1) * BLOCK_SIZE as u64
}
fn attributes(ino: u64, i: Inode) -> Result<NodeAttrs, Errno> {
    Ok(NodeAttrs {
        ino,
        kind: kind(i.mode)?,
        attrs: InodeAttrs::new(i.mode, i.uid, i.gid).with_acl(i.acl as u8),
        nlink: u64::from(i.nlink),
        size: i.size,
        blocks: i
            .nblocks
            .checked_mul((BLOCK_SIZE / 512) as u64)
            .ok_or(Errno(EIO))?,
        rdev: i.rdev,
        times: NodeTimes {
            atime: stamp(i.atime),
            mtime: stamp(i.mtime),
            ctime: stamp(i.ctime),
            btime: Some(stamp(i.btime)),
        },
        flags: i.flags,
    })
}
fn file_extent(logical: u64, physical: Option<u64>, length: u64) -> FileExtent {
    FileExtent { logical, physical, length, flags: 0 }
}
fn stamp(t: Time) -> Timestamp {
    Timestamp {
        sec: t.seconds,
        nsec: t.nanos,
    }
}
fn kind(mode: u32) -> Result<NodeKind, Errno> {
    match mode & 0o170000 {
        0o100000 => Ok(NodeKind::Regular),
        0o040000 => Ok(NodeKind::Directory),
        0o120000 => Ok(NodeKind::Symlink),
        0o020000 => Ok(NodeKind::CharDevice),
        0o060000 => Ok(NodeKind::BlockDevice),
        0o010000 => Ok(NodeKind::Fifo),
        0o140000 => Ok(NodeKind::Socket),
        _ => Err(Errno(EIO)),
    }
}
fn record_kind(value: u8) -> Result<NodeKind, Errno> {
    match value {
        1 => Ok(NodeKind::Regular),
        2 => Ok(NodeKind::Directory),
        3 => Ok(NodeKind::CharDevice),
        4 => Ok(NodeKind::BlockDevice),
        5 => Ok(NodeKind::Fifo),
        6 => Ok(NodeKind::Socket),
        7 => Ok(NodeKind::Symlink),
        _ => Err(Errno(EIO)),
    }
}
// Called only after mutation admission closes and the commit worker stops.
// Only ordinary mount removal may discard an irrecoverably failed writer.
fn teardown_result(removal: Option<&str>, result: Result<(), Errno>) -> Result<(), Errno> {
    let Some(name) = removal else { return result };
    match result {
        Err(Errno(EIO)) => {
            log::error!(
                "[shutdown] {} breenfs failed read-only; uncommitted changes may be lost",
                name
            );
            Ok(())
        }
        other => other,
    }
}

fn latches_on_read(error: ops::Error) -> bool {
    use super::btree::ReadCause;
    errno(error) == Errno(EIO) && !read_cause(error).is_some_and(|cause|
        cause.pre_issue() || matches!(cause, ReadCause::Driver(failure) if failure.pre_issue()))
}

fn read_cause(error: ops::Error) -> Option<super::btree::ReadCause> {
    match error {
        ops::Error::Metadata(failure) => Some(failure.cause),
        ops::Error::DataRead(error) => Some(error.into()),
        _ => None,
    }
}

/// Why a step of a publication or of a replay runs again later: ENOMEM for no
/// memory, and EAGAIN for a read that was refused, or whose wait for its turn
/// ended, before the device took it. None for what the device or the disk said.
fn refusal(error: ops::Error) -> Option<Errno> {
    if errno(error) == Errno(ENOMEM) { return Some(Errno(ENOMEM)); }
    read_cause(error).is_some_and(|cause| cause.refused()).then_some(Errno(EAGAIN))
}

/// `errno` for such a step: `runs_again` tells from it what `refusal` said.
fn step_errno(error: ops::Error) -> Errno {
    refusal(error).unwrap_or_else(|| errno(error))
}

fn runs_again(error: Errno) -> bool { matches!(error, Errno(ENOMEM | EAGAIN)) }

/// The calling thread's own state refused the read, not the device.
fn context_refused(cause: super::btree::ReadCause) -> bool {
    use super::btree::ReadCause;
    matches!(cause, ReadCause::Driver(failure) if failure.context_refused()) || cause == ReadCause::KillClaimed
}

fn read_cause_errno(cause: super::btree::ReadCause) -> Errno {
    use crate::block::read_failure::AhciReadError;
    use super::btree::ReadCause;
    Errno(match cause {
        ReadCause::Allocation => ENOMEM,
        ReadCause::Ahci(AhciReadError::Interrupted) => EINTR,
        ReadCause::Ahci(AhciReadError::WaitPublication) => EAGAIN,
        ReadCause::Ahci(AhciReadError::AdmissionTimeout) => ETIMEDOUT,
        // The read gate could not allocate the read's waiter (#3384 review).
        ReadCause::Driver(failure) if failure.memory_refused() => ENOMEM,
        cause if context_refused(cause) => EAGAIN,
        // A no-wait pass's deferral; its operation reads and passes again.
        ReadCause::Deferred => EAGAIN,
        _ => EIO,
    })
}

/// A ROOT record that cannot be decoded is corrupt, unless the heap refused
/// the copy of its name (review M5).
fn root_decode_errno(error: format::Error) -> Errno {
    if error == format::Error::NoMemory { Errno(ENOMEM) } else { Errno(EIO) }
}

fn recovery_errno(error: super::commit::Error) -> Errno {
    match error {
        super::commit::Error::BlockRead(error) => read_cause_errno(error.into()),
        _ => errno(error.into()),
    }
}

/// A preparation's commit-step error: `refusal`'s for one that leaves frozen N
/// to retry (DEV-88(3)); EIO for the rest.
fn commit_errno(error: super::commit::Error) -> Errno {
    match error {
        super::commit::Error::BlockRead(error) => refusal(ops::Error::DataRead(error)),
        super::commit::Error::NodeRead(failure) => refusal(ops::Error::Metadata(failure)),
        _ => None,
    }.unwrap_or(Errno(EIO))
}
/// The blocks `edits` item edits on `paths` can need, each with a split
/// path, its COW siblings and a new root (`reserve_metadata`'s estimate).
fn metadata_estimate(paths: &super::txn::ReservationPaths, edits: u64) -> Option<Estimate> {
    let fs_levels = edits.max(3).checked_mul(4 * (paths.fs_height + 2))?;
    let copies = paths.uncopied_fs_nodes.checked_add(fs_levels)?;
    let shared = paths.shared_copy_changes(copies)?;
    Some(Estimate {
        data_blocks: 0,
        uncopied_fs_nodes: paths.uncopied_fs_nodes,
        fs_levels,
        space_changes: copies.checked_mul(3)?.checked_add(shared)?,
        space_height: paths.space_height,
        space_nodes: paths.space_nodes,
    })
}
/// DEV-227(1a): a cleanup-service step the gross estimate refuses on a
/// volume holding one ROOT is settled on a private copy of the preparation
/// and admitted when that post-image still covers the service floor R0 at
/// its own geometry (DEV-257(1)). The grant is the blocks the copy
/// allocated, through main's release gate. At or below R0 no step can keep
/// R0, and no copy is made.
fn settled_service<W: Wait + 'static>(
    frozen: &mut FrozenGeneration<W>,
    files: &FilesView<W>,
    bound: u64,
) -> Result<Option<Grant>, ops::Error> {
    let Ok(floor) = files.single_root_service_floor() else { return Ok(None) };
    if files.free_capacity().1 <= floor.units {
        return Ok(None);
    }
    let mut trial = files.admission_copy(files.store().sibling())?;
    let mut batch = None;
    trial.prepare_commit_trimming(bound, Some(&mut batch), ops::TRIM_BATCH)?;
    let (blocks, units) = trial.free_capacity();
    let Ok(after) = trial.single_root_service_floor() else { return Ok(None) };
    if batch.is_none() || !(Stock { blocks, units }).covers(after) {
        return Ok(None);
    }
    let spent = trial.admission_allocated().saturating_sub(files.admission_allocated());
    Ok(frozen.ledger.reserve(frozen.free_blocks, spent, Operation::Truncate).ok()
        .map(|grant| frozen.ledger.to_service(grant)))
}
/// DEV-261(3): the deletions of the orphans unlinked while open and closed
/// since, settled on private copies of the preparation as `trial_release`
/// settles a release, and priced into `files`. A set of them goes in this
/// generation when a copy that deletes exactly that set still covers R at
/// its own geometry and main's release gate grants the blocks the copy
/// allocated; the bounded service owns the rest. The price is the settled
/// one, not the per-orphan estimate, which does not grow with a file's
/// extents.
///
/// #3572 review: the set is the longest prefix, fewest EXTENT and XATTR
/// items first (the items the deletion removes), that fits, so one
/// expensive orphan no longer sends the rest of its batch to the service.
/// The whole batch is tried first, then a binary search over the prefix
/// length, at most one copy per halving. Each set taken is settled whole, so
/// the order picks which orphans go in one commit, and R is checked on the
/// settled set.
///
/// DEV-265(2a): pricing is optional work and cannot fail the commit that
/// asked for it. The floor comes first: at or below R no deletion can keep
/// R, so no orphan item is read and no copy is made. Any failure of the
/// listing or of a trial (ENOMEM in any form, a read error, an admission
/// timeout on a cold leaf) ends the search as "does not fit": the orphans
/// outside the longest prefix whose trial fitted go to the service, and the
/// generation goes on.
///
/// DEV-266(2): a volume holding more than one ROOT has no bounded service
/// and no R, so its closed orphans, those the service would own on one ROOT
/// included, are priced here the same way against main's exact release gate
/// alone. The orphans outside the set that fits are not attempted: they stay
/// recorded and owed, holding their space, and a later publication prices
/// them again; once the volume is back to one ROOT, the rules above take
/// them.
fn deferred_orphans_fit<W: Wait + 'static>(
    frozen: &mut FrozenGeneration<W>,
    files: &mut FilesView<W>,
    bound: u64,
) -> Option<Grant> {
    let mut order = Vec::new();
    let mut taken = None;
    let live = files.free_capacity();
    let floor = files.single_root_floor();
    let room = !frozen.single_root || floor.is_ok_and(|floor| live.1 > floor.units);
    if room {
        let listed = (|| {
            #[cfg(test)]
            if let Some(error) = measurement::pricing_listing() { return Err(error); }
            files.deferred_orphans_by_items()
        })();
        order = listed.unwrap_or_default();
        // `fits` is the longest prefix known to fit, `refused` the
        // shortest known not to.
        let (mut fits, mut refused) = (0, order.len() + 1);
        let mut best = None;
        while !order.is_empty() && refused - fits > 1 {
            let take = if refused == order.len() + 1 { order.len() } else { (fits + refused) / 2 };
            match settled_deferred(frozen, files, &order[..take], bound, live, floor) {
                Ok(Some(spent)) => {
                    fits = take;
                    best = Some(spent);
                }
                Ok(None) => refused = take,
                Err(_) => break,
            }
        }
        if let Some(spent) = best {
            // The search left the ledger as it found it.
            taken = frozen.reserve_service(spent, Operation::Unlink, live, floor).map(|grant| (fits, grant));
        }
    }
    let take = taken.as_ref().map_or(0, |(take, _)| *take);
    files.price_deferred_orphans(&order[..take]);
    taken.map(|(_, grant)| grant)
}
/// The blocks a copy of `files` allocates deleting the deferred orphans in
/// `take`, when main's release gate would grant them and, on a volume
/// holding one ROOT, the copy still covers R; the check returns its grant at
/// once. An empty result is a set that does not fit, a copy that ran out of
/// space included; an error is a trial that could not be settled.
fn settled_deferred<W: Wait + 'static>(
    frozen: &mut FrozenGeneration<W>,
    files: &FilesView<W>,
    take: &[(u64, u64)],
    bound: u64,
    live: (u64, u64),
    floor: Result<Stock, super::space::Error>,
) -> Result<Option<u64>, ops::Error> {
    let mut trial = (|| {
        #[cfg(test)]
        if let Some(error) = measurement::pricing_refused() { return Err(error); }
        files.pricing_copy(files.store().sibling())
    })()?;
    trial.price_deferred_orphans(take);
    match trial.prepare_commit_trimming(bound, None, ops::TRIM_BATCH) {
        Ok(_) => {}
        Err(ops::Error::ENOSPC) => return Ok(None),
        Err(error) => return Err(error),
    }
    if frozen.single_root {
        let (blocks, units) = trial.free_capacity();
        let Ok(after) = trial.single_root_floor() else { return Ok(None) };
        if !(Stock { blocks, units }).covers(after) {
            return Ok(None);
        }
    }
    let spent = trial.admission_allocated().saturating_sub(files.admission_allocated());
    let Some(grant) = frozen.reserve_service(spent, Operation::Unlink, live, floor) else { return Ok(None) };
    frozen.ledger.release(grant);
    Ok(Some(spent))
}
/// The blocks one batch of a trim, of at most `items`, can need. The batch edits
/// neighboring EXTENT items, the INODE item, and the TRIM item, so its FS paths
/// are priced as three edits, with the nodes `paths` counted. In SPACE, the run
/// of each item it takes out loses a reference, which changes at most two items:
/// the REF, and the DEAD or FREE item when that was the last one. The two runs
/// more are for the extent that the new end cuts.
fn trim_batch_estimate(paths: &super::txn::ReservationPaths, items: usize) -> Option<Estimate> {
    let mut estimate = metadata_estimate(paths, 3)?;
    estimate.space_changes = estimate.space_changes.checked_add(2 * (items.max(ops::TRIM_BATCH) as u64 + 2))?;
    Some(estimate)
}
fn errno(error: ops::Error) -> Errno {
    Errno(match error {
        ops::Error::Metadata(failure) => return read_cause_errno(failure.cause),
        ops::Error::DataRead(error) => return read_cause_errno(error.into()),
        ops::Error::EIO => EIO,
        ops::Error::EROFS => EROFS,
        ops::Error::EBUSY => EBUSY,
        ops::Error::EPERM => EPERM,
        ops::Error::ENOTEMPTY => ENOTEMPTY,
        ops::Error::ENOENT => ENOENT,
        ops::Error::ENODATA => ENODATA,
        ops::Error::EEXIST => EEXIST,
        ops::Error::ENOTDIR => ENOTDIR,
        ops::Error::EISDIR => EISDIR,
        ops::Error::EINVAL => EINVAL,
        ops::Error::EFBIG => EFBIG,
        ops::Error::EMLINK => EMLINK,
        ops::Error::ENAMETOOLONG => ENAMETOOLONG,
        ops::Error::ENOSPC => ENOSPC,
        ops::Error::ENOMEM => ENOMEM,
    })
}

crate::syscall::plain_data::plain_data! {
    SnapshotRequest { flags, name_len, name }
    SnapshotRename { from, to }
    SnapshotNext { id, root }
}
