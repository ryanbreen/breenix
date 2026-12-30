//! The real ext2 writeback service (`writeback.rs`, `mapped_service.rs`) with
//! the real wait for a shrink (`mod.rs`, `reclaim.rs`), on one thread: a wait
//! for work that only this thread does never ends, and fails here.
extern crate alloc;
extern crate self as spin;

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

pub struct Once<T>(OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self { Self(OnceLock::new()) }
    pub fn call_once(&self, f: impl FnOnce() -> T) -> &T { self.0.get_or_init(f) }
}

static IDLE: &str = "service reached its idle wait";
static STUCK: &str = "the service waits for work that only it does";

thread_local! {
    static HELD: Cell<bool> = const { Cell::new(false) };
    static PAUSES: Cell<usize> = const { Cell::new(0) };
    static REFUSES: Cell<bool> = const { Cell::new(false) };
    static KILLED: Cell<bool> = const { Cell::new(false) };
    static SECTIONS: Cell<usize> = const { Cell::new(0) };
    static SERVICE: Cell<Option<fn()>> = const { Cell::new(None) };
    static EVENTS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}
fn event(what: &'static str) { EVENTS.with_borrow_mut(|events| events.push(what)); }

mod task {
    pub mod thread {
        pub enum ThreadState { BlockedOnIO }
        pub struct KillCustody;
        impl KillCustody {
            pub fn try_enter() -> Option<Self> { crate::SECTIONS.set(crate::SECTIONS.get() + 1); Some(Self) }
        }
        impl Drop for KillCustody { fn drop(&mut self) { crate::SECTIONS.set(crate::SECTIONS.get() - 1); } }
    }
    pub mod waitqueue {
        use super::thread::ThreadState;
        #[allow(dead_code)]
        pub enum PrepareOutcome { Mismatch, PublishFailed, OutOfMemory, Queued }
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self { Self }
            pub fn notify_all_deferred(&self) {}
            pub fn begin_wait_if(&self, _state: ThreadState, deadline: Option<u64>,
                                 condition: impl FnOnce() -> bool) -> PrepareOutcome {
                assert!(!crate::HELD.get(), "a wait with the mount's guard");
                // `Thread::must_not_sleep`.
                if crate::KILLED.get() && crate::SECTIONS.get() == 0 { return PrepareOutcome::PublishFailed; }
                if !condition() { return PrepareOutcome::Mismatch; }
                if deadline.is_none() { std::panic::panic_any(crate::IDLE); }
                crate::PAUSES.set(crate::PAUSES.get() + 1);
                if crate::PAUSES.get() > 100 { std::panic::panic_any(crate::STUCK); }
                PrepareOutcome::Mismatch
            }
            pub fn leave(&self) {}
        }
        pub fn schedule_current_wait() {}
    }
    pub mod kthread {
        /// The test runs it on its own thread.
        pub fn kthread_run(entry: fn(), _name: &str) -> Result<(), ()> { crate::SERVICE.set(Some(entry)); Ok(()) }
    }
    pub mod scheduler {
        #[allow(dead_code)]
        pub fn yield_current() {}
    }
    pub mod park {
        pub struct Braked;
        impl Braked { pub fn new() -> Self { Self } }
    }
}

mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) { (0, 0) }
}

mod memory {
    pub mod file_map { pub const EVICT_BUDGET: usize = 64; }
}

mod ext2 {
    use crate::{event, HELD, REFUSES};
    use alloc::{collections::BTreeMap, sync::{Arc, Weak}};
    use reclaim::PendingShrink;

    #[path = "@ROOT@/kernel/src/fs/ext2/writeback.rs"]
    pub mod writeback;
    #[path = "@ROOT@/kernel/src/fs/ext2/mapped_service.rs"]
    mod mapped_service;
    use mapped_service::service_mapped_writeback;
    mod volume { pub fn release_retired() {} }

    const RECLAIM_BUDGET: usize = 1024;

    mod reclaim {
        use super::{Arc, Ext2Fs, Weak};
        pub enum ReclaimError { Barrier, Retry, NoMemory }
        /// Pointers that are detached, and freed after a barrier.
        pub struct Reclaim;
        impl Reclaim {
            fn finish(&mut self, fs: &mut Ext2Fs, _ino: u32, _budget: &mut usize) -> Result<bool, ReclaimError> {
                if fs.unreadable { return Err(ReclaimError::Retry); }
                if fs.crowded { return Err(ReclaimError::NoMemory); }
                if !crate::EVENTS.with_borrow(|events| events.contains(&"barrier")) { return Err(ReclaimError::Barrier); }
                crate::event("shrunk");
                Ok(true)
            }
        }
        @PENDING@
        // `finish_shrink` uses the rest.
        #[allow(dead_code)]
        @PENDING_IMPL@
    }

    // The stand-ins take only the outcomes that this pass comes to.
    #[allow(dead_code)]
    @FINALIZE@
    @MERGE@

    #[derive(Clone, Copy)]
    pub struct MountPin;
    impl MountPin { fn verify(self, _fs: &Ext2Fs) -> Result<(), &'static str> { Ok(()) } }
    pub struct Device;
    impl Device { fn has_room(&self) -> bool { true } }
    pub struct Stopped;
    impl Stopped { fn is_set(&self) -> bool { false } }
    pub struct Barrier;
    impl Barrier {
        fn wait(self) -> Result<(), &'static str> {
            assert!(!HELD.get(), "a barrier with the mount's guard");
            if REFUSES.get() { event("refused"); return Err("Failed to flush"); }
            event("barrier");
            Ok(())
        }
    }

    pub struct Ext2Fs {
        mount_pin: MountPin,
        device: Device,
        stopped: Stopped,
        unreadable: bool,
        crowded: bool,
        shrink_reclaims: BTreeMap<u32, PendingShrink>,
    }
    impl Ext2Fs {
        fn barrier(&self) -> Barrier { Barrier }
        pub fn finalize_metadata(&mut self) -> Finalize {
            let mut budget = RECLAIM_BUDGET;
            self.finalize_shrinks(&mut budget)
        }
        @SHRINKS@
        pub fn mapped_writeback_handles(&self) -> Result<Vec<Handle>, &'static str> {
            Ok(vec![Handle { object: Object { map: Map } }])
        }
        fn queue(&mut self, owner: Weak<()>) {
            event("queued");
            self.shrink_reclaims.insert(12, PendingShrink::new(reclaim::Reclaim, owner));
            // As the end of the caller's ticket does.
            writeback::request();
        }
    }

    pub struct MountSlot(core::cell::UnsafeCell<Option<Ext2Fs>>);
    // SAFETY: the tests run on one thread, one after the other.
    unsafe impl Sync for MountSlot {}
    static SLOT: MountSlot = MountSlot(core::cell::UnsafeCell::new(None));
    pub fn mount_slots() -> impl Iterator<Item = &'static MountSlot> { [&SLOT].into_iter() }

    pub struct Ext2WriteGuard { slot: &'static MountSlot }
    impl core::ops::Deref for Ext2WriteGuard {
        type Target = Option<Ext2Fs>;
        // SAFETY: one guard exists at a time (`fs_write_raw`).
        fn deref(&self) -> &Option<Ext2Fs> { unsafe { &*self.slot.0.get() } }
    }
    impl core::ops::DerefMut for Ext2WriteGuard {
        // SAFETY: as in `deref`.
        fn deref_mut(&mut self) -> &mut Option<Ext2Fs> { unsafe { &mut *self.slot.0.get() } }
    }
    impl Drop for Ext2WriteGuard { fn drop(&mut self) { HELD.set(false); } }
    pub fn fs_write_raw(slot: &'static MountSlot) -> Result<Ext2WriteGuard, &'static str> {
        assert!(!HELD.replace(true), "the guard is taken twice");
        Ok(Ext2WriteGuard { slot })
    }
    impl Ext2WriteGuard {
        @WAIT@
    }
    @SYNC_GUARD@
    @AFTER_BARRIER@

    pub fn service_orphans(_slot: &'static MountSlot) -> Finalize { Finalize::Idle }
    pub fn write_held(_slot: &'static MountSlot, _due: bool) -> bool { false }

    pub struct Handle { pub object: Object }
    pub struct Object { pub map: Map }
    pub struct Map;
    impl Map {
        /// A page of another file is dirty: `DataFile::open` takes the guard so.
        /// The caller of a truncate was killed after the service's look at them.
        pub fn service_writeback(&self, _handle: &Handle, _budget: &mut usize) -> Result<bool, &'static str> {
            if !crate::EVENTS.with_borrow(|events| events.contains(&"queued")) {
                fs_write_raw(&SLOT)?.as_mut().ok_or("no mount")?.queue(Weak::new());
            }
            drop(fs_sync_guard(&SLOT)?);
            event("page");
            Ok(false)
        }
    }

    /// How the service ends with a new mount, and what it did.
    pub fn serve(change: impl FnOnce(&mut Ext2Fs)) -> (&'static str, Vec<&'static str>) {
        crate::PAUSES.set(0);
        let mut fs = Ext2Fs {
            mount_pin: MountPin, device: Device, stopped: Stopped,
            unreadable: false, crowded: false, shrink_reclaims: BTreeMap::new(),
        };
        change(&mut fs);
        *fs_write_raw(&SLOT).unwrap() = Some(fs);
        writeback::init().unwrap();
        writeback::request_orphan();
        writeback::held_back(true);
        let service = crate::SERVICE.get().expect("the service was started");
        let ended = std::panic::catch_unwind(service).expect_err("the service loop returned");
        (*ended.downcast_ref::<&str>().expect("a check of the stand-ins failed"), crate::EVENTS.take())
    }
    pub fn unreadable(fs: &mut Ext2Fs) { fs.unreadable = true; }
    pub fn crowded(fs: &mut Ext2Fs) { fs.crowded = true; }
    /// Somebody still works on a shrink, for as long as what this gives lives.
    pub fn owned(fs: &mut Ext2Fs) -> Arc<()> {
        let owner = Arc::new(());
        fs.queue(Arc::downgrade(&owner));
        owner
    }
}

/// A mapped page is written whatever shrink the service meets.
fn main() {
    // It does the shrink that the page waits for.
    let (ended, events) = ext2::serve(|_| {});
    assert_eq!((ended, &events[..4]), (IDLE, &["queued", "barrier", "shrunk", "page"][..]));
    // One that cannot go on holds no page up. The service tries it again, and
    // here without an end.
    for change in [ext2::unreadable, ext2::crowded] {
        let (ended, events) = ext2::serve(change);
        assert_eq!((ended, &events[..2]), (STUCK, &["queued", "page"][..]));
    }
    REFUSES.set(true);
    let (ended, events) = ext2::serve(|_| {});
    assert_eq!((ended, &events[..3]), (STUCK, &["queued", "refused", "page"][..]));
    REFUSES.set(false);
    // A system call that works on its own needs no service, and is waited for.
    let mut owner = None;
    let (ended, events) = ext2::serve(|fs| owner = Some(ext2::owned(fs)));
    assert_eq!((ended, &events[..]), (STUCK, &["queued"][..]));
    // A system call that is killed sleeps through its pause, and then ends.
    PAUSES.set(0);
    KILLED.set(true);
    ext2::writeback::pause(1_000_000);
    assert_eq!(PAUSES.get(), 1);
}
