//! Execute the production staging allocator with controlled frame and process services.
extern crate alloc;
use std::{cell::{Cell, RefCell}, collections::BTreeMap, sync::{Arc, atomic::Ordering}};

const PAGE: usize = 4096;
const MEMORY_QUOTA: u64 = 256 << 20;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;

#[derive(Default)]
struct Proc { quota: quota::Quota }
#[derive(Default)]
struct Core { procs: BTreeMap<u64, Proc> }
impl Core {
    fn create_proc(&mut self, tgid: u64) -> Result<&mut Proc, i64> {
        Ok(self.procs.entry(tgid).or_default())
    }
}
thread_local! {
    static CORE: RefCell<Core> = RefCell::new(Core::default());
    static LIMITS: Arc<Limits> = Arc::new(Limits::default());
    static FAIL_FRAMES: Cell<bool> = const { Cell::new(false) };
}
fn with_core<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    Some(CORE.with(|c| f(&mut c.borrow_mut())))
}
#[derive(Default)]
pub struct Limits { held: Cell<u64>, ceiling: Cell<u64> }
impl Limits {
    fn release_gpu_bytes(&self, bytes: u64) { self.held.set(self.held.get().checked_sub(bytes).unwrap()); }
}
mod process {
    pub mod limits { pub type Limits = crate::Limits; }
}
/// The address space of process 1, whose RLIMIT_AS the reservation is checked
/// against (E2.8 moved the check from the row to its address space).
mod memory {
    pub mod address_space {
        use crate::*;
        pub struct AddressSpace { limits: Arc<Limits> }
        pub fn space_of(pid: u64) -> Option<Arc<AddressSpace>> {
            (pid == 1).then(|| Arc::new(AddressSpace { limits: LIMITS.with(Arc::clone) }))
        }
        pub fn reserve_gpu_bytes(space: &AddressSpace, bytes: u64) -> Option<Arc<Limits>> {
            let next = space.limits.held.get() + bytes;
            if next > space.limits.ceiling.get() { return None; }
            space.limits.held.set(next);
            Some(space.limits.clone())
        }
    }
}
struct Pages { bytes: u64 }
impl Pages {
    fn new(frames: usize) -> Option<Self> {
        if FAIL_FRAMES.with(Cell::get) { return None; }
        Some(Self { bytes: (frames * PAGE) as u64 })
    }
}
mod tracing {
    pub mod providers {
        pub mod gpu {
            use std::sync::atomic::{AtomicU64, Ordering};
            pub static GPU_RESOURCE_BYTES: AtomicU64 = AtomicU64::new(0);
            pub fn gauge(counter: &AtomicU64, delta: i64) {
                counter.fetch_add(delta as u64, Ordering::Relaxed);
            }
        }
    }
}
#[path = "../kernel/src/gpu/quota.rs"]
mod quota;
#[path = "../kernel/src/gpu/staging.rs"]
mod staging;

fn setup(bytes: u64, limit: u64) {
    with_core(|c| { c.procs.clear(); c.create_proc(1).unwrap().quota.held.store(bytes, Ordering::Relaxed); });
    LIMITS.with(|l| { l.held.set(0); l.ceiling.set(limit); });
    FAIL_FRAMES.with(|f| f.set(false));
}
fn held() -> (u64, u64) {
    (with_core(|c| c.create_proc(1).unwrap().quota.held.load(Ordering::Relaxed)).unwrap(), LIMITS.with(|l| l.held.get()))
}
#[test]
fn quota_refusal_preserves_resource_bytes_and_never_reserves_process_memory() {
    setup(MEMORY_QUOTA - PAGE as u64, u64::MAX);
    assert!(matches!(staging::Staging::new(1, PAGE + 1), Err(ENOMEM)));
    assert_eq!(held(), (MEMORY_QUOTA - PAGE as u64, 0));
}
#[test]
fn staging_counts_rounded_bytes_while_held_and_releases_both_charges() {
    let base = MEMORY_QUOTA - 3 * PAGE as u64;
    setup(base, u64::MAX);
    let first = staging::Staging::new(1, PAGE + 1).unwrap();
    assert_eq!(first.pages.bytes, 2 * PAGE as u64);
    assert_eq!(held(), (base + 2 * PAGE as u64, 2 * PAGE as u64));
    let second = staging::Staging::new(1, 1).unwrap();
    assert_eq!(held(), (MEMORY_QUOTA, 3 * PAGE as u64));
    assert!(matches!(staging::Staging::new(1, 1), Err(ENOMEM)));
    assert_eq!(held(), (MEMORY_QUOTA, 3 * PAGE as u64));
    drop(first);
    assert_eq!(held(), (base + PAGE as u64, PAGE as u64));
    drop(second);
    assert_eq!(held(), (base, 0));
}
#[test]
fn process_limit_and_frame_failure_roll_back_the_quota() {
    setup(8192, 0);
    assert!(matches!(staging::Staging::new(1, 1), Err(ENOMEM)));
    assert_eq!(held(), (8192, 0));
    LIMITS.with(|l| l.ceiling.set(u64::MAX));
    FAIL_FRAMES.with(|f| f.set(true));
    assert!(matches!(staging::Staging::new(1, 1), Err(ENOMEM)));
    assert_eq!(held(), (8192, 0));
    FAIL_FRAMES.with(|f| f.set(false));
    drop(staging::Staging::new(1, 1).unwrap());
    assert_eq!(held(), (8192, 0));
}

#[test]
fn concurrent_upload_staging_cannot_escape_the_process_budget() {
    const UPLOAD: usize = 64 << 20;
    let base = MEMORY_QUOTA - 2 * UPLOAD as u64;
    setup(base, u64::MAX);
    let first = staging::Staging::new(1, UPLOAD).unwrap();
    let second = staging::Staging::new(1, UPLOAD).unwrap();
    assert_eq!(held(), (MEMORY_QUOTA, 2 * UPLOAD as u64));
    assert!(matches!(staging::Staging::new(1, UPLOAD), Err(ENOMEM)));
    assert_eq!(held(), (MEMORY_QUOTA, 2 * UPLOAD as u64));
    drop(first);
    let replacement = staging::Staging::new(1, UPLOAD).unwrap();
    drop(second);
    drop(replacement);
    assert_eq!(held(), (base, 0));
}

#[test]
fn copy_release_cannot_inflate_the_resource_baseline() {
    let quota = quota::Quota::default();
    let resource = quota::QuotaCharge::try_new(&quota, 262_144, false).unwrap();
    let copy = quota::QuotaCharge::try_new(&quota, 4096, true).unwrap();
    // Reproduce COUNTERS' old interleaving: its first load precedes a concurrent
    // copy release and its second follows it. No resource was created or freed.
    let held_before_release = quota.held.load(Ordering::Acquire);
    drop(copy);
    let copies_after_release = quota.copies.load(Ordering::Acquire);
    assert_eq!(held_before_release - copies_after_release, 266_240);
    assert_eq!(quota.resource_bytes(), 262_144);
    // Non-copy staging and target charges still count, and drop releases them.
    let staging = quota::QuotaCharge::try_new(&quota, 4096, false).unwrap();
    assert_eq!(quota.resource_bytes(), 266_240);
    drop(staging);
    assert_eq!(quota.resource_bytes(), 262_144);
    drop(resource);
    assert_eq!(quota.resource_bytes(), 0);
    assert_eq!(quota.held.load(Ordering::Acquire), 0);
}
