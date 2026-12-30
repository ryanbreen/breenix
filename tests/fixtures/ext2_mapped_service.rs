//! Host build of the real ext2 writeback service loop (`writeback.rs`) and its
//! mapped-data pass (`mapped_service.rs`). The device stand-in checks, while a
//! data write is in flight, that a namespace operation can take the mount.
extern crate alloc;
extern crate self as spin;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

/// `spin::Once` as writeback.rs's init uses it.
pub struct Once<T>(OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self { Self(OnceLock::new()) }
    pub fn call_once(&self, f: impl FnOnce() -> T) -> &T { self.0.get_or_init(f) }
}

static CREATED: AtomicBool = AtomicBool::new(false);
static DATA_WRITES: AtomicUsize = AtomicUsize::new(0);
static IDLE: &str = "service reached its idle wait";

mod task {
    pub mod thread {
        pub enum ThreadState { BlockedOnIO }
        pub struct KillCustody;
        impl KillCustody { pub fn try_enter() -> Option<Self> { Some(Self) } }
    }
    pub mod waitqueue {
        use super::thread::ThreadState;
        // writeback.rs matches the other outcomes; the stand-in returns one.
        #[allow(dead_code)]
        pub enum PrepareOutcome { Mismatch, PublishFailed, OutOfMemory, Queued }
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self { Self }
            pub fn notify_all_deferred(&self) {}
            /// A timed pause returns at once; the untimed idle wait ends the run.
            pub fn begin_wait_if(&self, _state: ThreadState, deadline: Option<u64>,
                                           _condition: impl FnOnce() -> bool) -> PrepareOutcome {
                if deadline.is_none() { std::panic::panic_any(crate::IDLE); }
                PrepareOutcome::Mismatch
            }
            pub fn leave(&self) {}
        }
        pub fn schedule_current_wait() {}
    }
    pub mod kthread {
        /// Run the service on the calling thread.
        pub fn kthread_run(entry: fn(), _name: &str) -> Result<(), ()> { entry(); Ok(()) }
    }
    pub mod scheduler {
        // Called from writeback.rs only on x86_64 hosts.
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
    use std::sync::{RwLock, RwLockWriteGuard};
    use std::sync::atomic::Ordering;

    #[path = "@ROOT@/kernel/src/fs/ext2/writeback.rs"]
    pub mod writeback;
    #[path = "@ROOT@/kernel/src/fs/ext2/mapped_service.rs"]
    mod mapped_service;
    use mapped_service::service_mapped_writeback;
    /// No mount of this pass is gone with its filesystem still held.
    mod volume { pub fn release_retired() {} }

    pub type MountSlot = RwLock<Option<Ext2Fs>>;
    pub static ROOT: MountSlot = RwLock::new(Some(Ext2Fs));
    static HOME: MountSlot = RwLock::new(None);

    // writeback.rs matches these results too; this pass's stand-ins are idle.
    #[allow(dead_code)]
    pub enum Finalize { Idle, More, Barrier, Retry }

    /// None of these stand-ins asks for a barrier.
    pub fn after_barrier(_guard: RwLockWriteGuard<'static, Option<Ext2Fs>>, outcome: Finalize) -> Finalize { outcome }

    pub fn service_orphans(_slot: &'static MountSlot) -> Finalize { Finalize::Idle }
    pub fn write_held(_slot: &'static MountSlot, _due: bool) -> bool { false }

    /// A mount has much to write.
    pub fn held_back() { writeback::held_back(true); }

    /// The kernel's ext2 callers reach this through `super::writeback`.
    pub fn request_orphan() { writeback::request_orphan(); }

    pub fn mount_slots() -> impl Iterator<Item = &'static MountSlot> { [&ROOT, &HOME].into_iter() }
    pub fn fs_write_raw(slot: &'static MountSlot) -> Result<RwLockWriteGuard<'static, Option<Ext2Fs>>, &'static str> {
        Ok(slot.write().unwrap())
    }

    pub struct Ext2Fs;
    impl Ext2Fs {
        pub fn finalize_metadata(&mut self) -> Finalize { Finalize::Idle }
        pub fn mapped_writeback_handles(&self) -> Result<Vec<Handle>, &'static str> {
            Ok(vec![Handle { object: Object { map: Map } }])
        }
    }
    pub struct Handle { pub object: Object }
    pub struct Object { pub map: Map }
    pub struct Map;
    impl Map {
        /// The data request is in flight until this returns: try_write is
        /// the admission point of a concurrent namespace operation.
        pub fn service_writeback(&self, _handle: &Handle, budget: &mut usize) -> Result<bool, &'static str> {
            assert_eq!(*budget, crate::memory::file_map::EVICT_BUDGET);
            crate::DATA_WRITES.fetch_add(1, Ordering::SeqCst);
            let created = ROOT.try_write().is_ok();
            crate::CREATED.store(created, Ordering::SeqCst);
            Ok(false)
        }
    }
}

#[test]
fn mapped_data_write_runs_without_the_namespace_guard() {
    // The orphan request also sets PENDING; its commit window is a timed pause.
    ext2::request_orphan();
    ext2::held_back();
    let outcome = std::panic::catch_unwind(|| ext2::writeback::init());
    let reason = outcome.expect_err("the service loop returned");
    assert_eq!(reason.downcast_ref::<&str>(), Some(&IDLE));
    assert_eq!(DATA_WRITES.load(Ordering::SeqCst), 1, "service did not reach mapped data I/O");
    assert!(CREATED.load(Ordering::SeqCst), "namespace create could not complete during data I/O");
}
