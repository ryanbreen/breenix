//! The production System V state, segments and semaphore sets, under
//! stand-ins for what `ipc/sysv/mod.rs` gives them: the caller, the clock and
//! each object's sleepers.
#[path = "../../../kernel/src/ipc/sysv/sem.rs"]
pub mod sem;
#[path = "../../../kernel/src/ipc/sysv/shm.rs"]
pub mod shm;
#[path = "../../../kernel/src/ipc/sysv/state.rs"]
pub mod state;

use crate::fs::permissions::Credentials;
use crate::ipc::wait::{IpcDeadline, WaitEnd};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::cell::{Cell, RefCell};

pub(crate) fn access_granted(perm: &state::IpcPerm, cred: &Credentials, wanted: u32) -> bool {
    perm.permits(cred.euid, cred.has(crate::capability::IPC_OWNER), |gid| cred.in_group(gid), wanted)
}

pub(crate) fn get_granted(perm: &state::IpcPerm, cred: &Credentials, flags: u32) -> bool {
    perm.permits_get(cred.euid, cred.has(crate::capability::IPC_OWNER), |gid| cred.in_group(gid), flags)
}

pub(crate) fn control_granted(perm: &state::IpcPerm, cred: &Credentials) -> bool {
    perm.owned_by(cred.euid) || cred.has(crate::capability::SYS_ADMIN)
}

pub(crate) struct Caller {
    pub cred: Credentials,
    pub pid: i32,
    pub row: u64,
}

/// Every call is in the initial IPC namespace.
impl Caller {
    pub fn sem(&self) -> &crate::irq_safe_mutex::IrqSafeMutex<sem::SemTable> {
        &sem::SYSV_SEM
    }
    pub fn shm(&self) -> &crate::irq_safe_mutex::IrqSafeMutex<shm::Segments> {
        &shm::SYSV_SHM
    }
}

/// The fixture's current row, as effective user `EUID`: root unless a test
/// sets it.
pub(crate) fn caller() -> Result<Caller, u64> {
    let row = crate::CURRENT.with(|c| c.get());
    let cred = Credentials { euid: EUID.with(Cell::get), egid: 0, groups: vec![], umask: 0 };
    Ok(Caller { cred, pid: row as i32, row })
}

/// The fixture's real user and its RLIMIT_MEMLOCK.
pub(crate) fn lock_allowance() -> Result<(u32, u64), u64> {
    Ok((0, LOCK_LIMIT.with(Cell::get)))
}

pub(crate) fn now() -> i64 {
    if let Some(other) = BEFORE_NOW.take() {
        other();
    }
    crate::ACTIVITY_TIME.with(|t| t.get())
}

pub(crate) fn wake_deferred() {}

pub(crate) fn semop_finished(_: &Caller) {}

thread_local! {
    pub static EUID: Cell<u32> = const { Cell::new(0) };
    pub static LOCK_LIMIT: Cell<u64> = const { Cell::new(0) };
    /// What another process does before the next reading of the clock.
    pub static BEFORE_NOW: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    /// Whether growing a set's queue of sleepers is refused.
    pub static REFUSE_SLEEPER_ROOM: Cell<bool> = const { Cell::new(false) };
    /// How a registered sleep ends.
    pub static SLEEP_ENDS: Cell<WaitEnd> = const { Cell::new(WaitEnd::Interrupted(4)) };
    /// Semaphore (set, number) whose GETNCNT is read each time the call
    /// reaches the queue with the table unlocked, and what was read.
    pub static WATCHED: Cell<Option<(i32, usize)>> = const { Cell::new(None) };
    pub static SEEN_NCNT: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The watched semaphore's GETNCNT, as another thread would read it now.
fn watch() {
    if let Some((id, num)) = WATCHED.with(Cell::get) {
        let table = sem::SYSV_SEM.lock();
        let ncnt = table.ids.get(id).map_or(0, |e| e.obj.set.counts(num).0);
        SEEN_NCNT.with(|seen| seen.borrow_mut().push(ncnt));
    }
}

/// A set's sleepers: the wait queue is modelled by its registered count and
/// its room, and registering past the room grows it, which can be refused,
/// as the kernel's queue allocates its entry then.
pub(crate) struct Waiters {
    changes: AtomicU64,
    removed: AtomicBool,
    registered: AtomicUsize,
    room: AtomicUsize,
}

impl Waiters {
    pub fn new() -> Result<Arc<Waiters>, i32> {
        Arc::try_new(Waiters {
            changes: AtomicU64::new(0),
            removed: AtomicBool::new(false),
            registered: AtomicUsize::new(0),
            room: AtomicUsize::new(0),
        })
        .map_err(|_| 12)
    }
    pub fn seen(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }
    pub fn note_change(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
    }
    pub fn note_removed(&self) {
        self.removed.store(true, Ordering::SeqCst);
        self.note_change();
    }
    pub fn is_removed(&self) -> bool {
        self.removed.load(Ordering::SeqCst)
    }
    pub fn gone(slept: &Option<Arc<Waiters>>, found: Option<&Arc<Waiters>>) -> bool {
        slept.as_ref().is_some_and(|w| w.is_removed() || found.is_none_or(|f| !Arc::ptr_eq(w, f)))
    }
    pub fn wake(&self) {}
    /// Room for `sleepers` registrations beyond those registered now, as
    /// `WaitQueue::try_reserve_waiters` grows the kernel's list.
    pub fn try_reserve(&self, sleepers: usize) -> bool {
        watch();
        let wanted = self.registered.load(Ordering::SeqCst) + sleepers;
        if self.room.load(Ordering::SeqCst) >= wanted {
            return true;
        }
        if REFUSE_SLEEPER_ROOM.with(Cell::get) {
            return false;
        }
        self.room.store(wanted, Ordering::SeqCst);
        true
    }
    /// Register, sleep until the script ends it, and unregister.
    pub fn wait(&self, seen: u64, _deadline: &IpcDeadline) -> WaitEnd {
        watch();
        if self.seen() != seen || self.is_removed() {
            return WaitEnd::Woken;
        }
        if self.registered.load(Ordering::SeqCst) == self.room.load(Ordering::SeqCst) {
            if REFUSE_SLEEPER_ROOM.with(Cell::get) {
                return WaitEnd::Interrupted(12);
            }
            self.room.fetch_add(1, Ordering::SeqCst);
        }
        self.registered.fetch_add(1, Ordering::SeqCst);
        let end = SLEEP_ENDS.with(Cell::get);
        self.registered.fetch_sub(1, Ordering::SeqCst);
        end
    }
}
